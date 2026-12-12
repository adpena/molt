//! Async connection pool primitives for Molt DB integrations.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::{Instant, sleep};

use crate::pool::{Checkout, PoolState};

pub type FactoryFuture<T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send>>;

/// An async bounded pool for reusable connection-like objects.
pub struct AsyncPool<T> {
    factory: Box<dyn Fn() -> FactoryFuture<T> + Send + Sync>,
    state: Mutex<PoolState<T>>,
    available: Notify,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AsyncAcquireError {
    Timeout,
    Cancelled,
    Create(String),
}

#[derive(Clone)]
pub struct CancelToken {
    inner: Arc<CancelState>,
}

struct CancelState {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(CancelState {
                cancelled: AtomicBool::new(false),
                notify: Notify::new(),
            }),
        }
    }

    pub fn cancel(&self) {
        if !self.inner.cancelled.swap(true, Ordering::SeqCst) {
            self.inner.notify.notify_waiters();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        // Capture the broadcast epoch before reading the cancellation flag.
        let notified = self.inner.notify.notified();
        if !self.is_cancelled() {
            notified.await;
        }
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

/// A pooled async value that returns to the pool on drop.
pub struct AsyncPooled<T> {
    pool: Arc<AsyncPool<T>>,
    value: Option<T>,
}

impl<T> AsyncPool<T> {
    pub fn new<F, Fut, E>(max: usize, factory: F) -> Arc<Self>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
        E: std::fmt::Display,
    {
        let factory = Box::new(move || {
            let fut = factory();
            Box::pin(async move { fut.await.map_err(|err| err.to_string()) }) as FactoryFuture<T>
        });
        Arc::new(Self {
            factory,
            state: Mutex::new(PoolState::new(max)),
            available: Notify::new(),
        })
    }

    pub async fn acquire(
        self: &Arc<Self>,
        timeout: Option<Duration>,
        cancel: Option<&CancelToken>,
    ) -> Result<AsyncPooled<T>, AsyncAcquireError> {
        let deadline = timeout.map(|limit| Instant::now() + limit);
        loop {
            if let Some(token) = cancel
                && token.is_cancelled()
            {
                return Err(AsyncAcquireError::Cancelled);
            }
            // Register for broadcasts before observing capacity. Releases
            // can race this check or happen together before our first poll.
            let available = self.available.notified();
            let reservation = self.state.lock().unwrap().checkout();
            if let Some(reservation) = reservation {
                let mut lease = AsyncPooled {
                    pool: Arc::clone(self),
                    value: None,
                };
                lease.value = Some(match reservation {
                    Checkout::Reuse(value) => value,
                    Checkout::Create => {
                        (self.factory)().await.map_err(AsyncAcquireError::Create)?
                    }
                });
                return Ok(lease);
            }

            let wait = match deadline {
                None => None,
                Some(limit) => {
                    let now = Instant::now();
                    if now >= limit {
                        return Err(AsyncAcquireError::Timeout);
                    }
                    Some(limit - now)
                }
            };

            match (cancel, wait) {
                (Some(token), Some(duration)) => {
                    tokio::select! {
                        _ = available => {},
                        _ = token.cancelled() => return Err(AsyncAcquireError::Cancelled),
                        _ = sleep(duration) => return Err(AsyncAcquireError::Timeout),
                    }
                }
                (Some(token), None) => {
                    tokio::select! {
                        _ = available => {},
                        _ = token.cancelled() => return Err(AsyncAcquireError::Cancelled),
                    }
                }
                (None, Some(duration)) => {
                    tokio::select! {
                        _ = available => {},
                        _ = sleep(duration) => return Err(AsyncAcquireError::Timeout),
                    }
                }
                (None, None) => {
                    available.await;
                }
            }
        }
    }

    pub fn in_flight(&self) -> usize {
        self.state.lock().unwrap().allocated()
    }

    pub fn idle_count(&self) -> usize {
        self.state.lock().unwrap().idle_count()
    }
}

impl<T> AsyncPooled<T> {
    pub fn into_inner(mut self) -> T {
        self.value
            .take()
            .expect("AsyncPooled value missing (already released)")
    }

    pub fn discard(mut self) {
        drop(self.value.take());
    }
}

impl<T> AsRef<T> for AsyncPooled<T> {
    fn as_ref(&self) -> &T {
        self.value
            .as_ref()
            .expect("AsyncPooled value missing (already released)")
    }
}

impl<T> Drop for AsyncPooled<T> {
    fn drop(&mut self) {
        self.pool.state.lock().unwrap().finish(self.value.take());
        self.pool.available.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn async_pool_reuses_connections() {
        let pool = AsyncPool::new(2, || async { Ok::<_, std::io::Error>(7usize) });
        let first = pool.acquire(None, None).await.expect("first");
        let second = pool.acquire(None, None).await.expect("second");
        assert_eq!(pool.in_flight(), 2);
        drop(first);
        assert_eq!(pool.idle_count(), 1);
        drop(second);
        assert_eq!(pool.idle_count(), 2);
    }

    #[tokio::test]
    async fn async_pool_timeout() {
        let pool = AsyncPool::new(1, || async { Ok::<_, std::io::Error>(42usize) });
        let _guard = pool.acquire(None, None).await.expect("guard");
        let result = pool.acquire(Some(Duration::from_millis(5)), None).await;
        assert_eq!(result.err(), Some(AsyncAcquireError::Timeout));
    }

    #[tokio::test]
    async fn async_pool_cancelled() {
        let pool = AsyncPool::new(1, || async { Ok::<_, std::io::Error>(7usize) });
        let _guard = pool.acquire(None, None).await.expect("guard");
        let token = CancelToken::new();
        let mut waiter = std::pin::pin!(pool.acquire(None, Some(&token)));
        std::future::poll_fn(|cx| {
            assert!(waiter.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        token.cancel();
        assert_eq!(waiter.await.err(), Some(AsyncAcquireError::Cancelled));
        let result = pool.acquire(None, Some(&token)).await;
        assert_eq!(result.err(), Some(AsyncAcquireError::Cancelled));
    }

    #[tokio::test]
    async fn dropping_a_pending_factory_returns_its_reservation() {
        let pool = AsyncPool::new(1, std::future::pending::<Result<(), std::io::Error>>);
        {
            let mut pending = std::pin::pin!(pool.acquire(None, None));
            std::future::poll_fn(|cx| {
                assert!(pending.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            assert_eq!(pool.in_flight(), 1);
        }
        assert_eq!(pool.in_flight(), 0);
    }

    #[tokio::test]
    async fn async_pool_discard_allows_recreate() {
        let pool = AsyncPool::new(1, || async { Ok::<_, std::io::Error>(7usize) });
        let guard = pool.acquire(None, None).await.expect("guard");
        guard.discard();
        let next = pool.acquire(Some(Duration::from_millis(10)), None).await;
        assert_eq!(next.unwrap().into_inner(), 7);
        assert_eq!(pool.in_flight(), 0);
        assert!(pool.acquire(Some(Duration::ZERO), None).await.is_ok());
    }
}
