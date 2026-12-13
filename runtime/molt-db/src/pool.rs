//! Connection pool primitives for Molt DB integrations.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A value is either idle, leased or being created. Reserve capacity in
/// the same critical section as observing an empty idle list.
pub(super) struct PoolState<T> {
    idle: Vec<T>,
    allocated: usize,
    limit: usize,
}

pub(super) enum Checkout<T> {
    Reuse(T),
    Create,
}

impl<T> PoolState<T> {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            idle: Vec::new(),
            allocated: 0,
            limit: limit.max(1),
        }
    }

    pub(super) fn checkout(&mut self) -> Option<Checkout<T>> {
        if let Some(item) = self.idle.pop() {
            Some(Checkout::Reuse(item))
        } else if self.allocated < self.limit {
            self.allocated += 1;
            Some(Checkout::Create)
        } else {
            None
        }
    }

    pub(super) fn finish(&mut self, item: Option<T>) {
        if let Some(item) = item {
            self.idle.push(item);
        } else {
            self.allocated -= 1;
        }
    }

    pub(super) fn allocated(&self) -> usize {
        self.allocated
    }
    pub(super) fn idle_count(&self) -> usize {
        self.idle.len()
    }
}

/// A bounded pool for reusable connection-like objects.
pub struct Pool<T> {
    factory: Box<dyn Fn() -> T + Send + Sync>,
    state: Mutex<PoolState<T>>,
    available: Condvar,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AcquireError {
    Timeout,
    Cancelled,
}

/// A pooled value that returns to the pool on drop.
pub struct Pooled<T> {
    pool: Arc<Pool<T>>,
    value: Option<T>,
}

impl<T> Pool<T> {
    pub fn new<F>(max: usize, factory: F) -> Arc<Self>
    where
        F: Fn() -> T + Send + Sync + 'static,
    {
        Arc::new(Self {
            factory: Box::new(factory),
            state: Mutex::new(PoolState::new(max)),
            available: Condvar::new(),
        })
    }

    pub fn acquire(self: &Arc<Self>, timeout: Option<Duration>) -> Option<Pooled<T>> {
        self.checkout(timeout, None).ok()
    }

    pub fn acquire_with_cancel<F>(
        self: &Arc<Self>,
        timeout: Option<Duration>,
        mut cancel_check: F,
    ) -> Result<Pooled<T>, AcquireError>
    where
        F: FnMut() -> bool,
    {
        self.checkout(timeout, Some(&mut cancel_check))
    }

    fn checkout(
        self: &Arc<Self>,
        timeout: Option<Duration>,
        mut cancel: Option<&mut dyn FnMut() -> bool>,
    ) -> Result<Pooled<T>, AcquireError> {
        let deadline = timeout.map(|limit| Instant::now() + limit);
        loop {
            if cancel.as_mut().is_some_and(|check| check()) {
                return Err(AcquireError::Cancelled);
            }
            let mut state = self.state.lock().unwrap();
            if let Some(reservation) = state.checkout() {
                drop(state);
                // Own the slot even while an unwinding factory has no value.
                let mut lease = Pooled {
                    pool: Arc::clone(self),
                    value: None,
                };
                lease.value = Some(match reservation {
                    Checkout::Reuse(value) => value,
                    Checkout::Create => (self.factory)(),
                });
                return Ok(lease);
            }
            let remaining = deadline.map(|limit| limit.saturating_duration_since(Instant::now()));
            if remaining == Some(Duration::ZERO) {
                return Err(AcquireError::Timeout);
            }
            let wait = if cancel.is_some() {
                let poll = Duration::from_millis(5);
                Some(remaining.map_or(poll, |left| left.min(poll)))
            } else {
                remaining
            };
            if let Some(wait) = wait {
                drop(self.available.wait_timeout(state, wait).unwrap());
                if deadline.is_some_and(|limit| Instant::now() >= limit) {
                    return Err(AcquireError::Timeout);
                }
            } else {
                drop(self.available.wait(state).unwrap());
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

impl<T> Pooled<T> {
    pub fn into_inner(mut self) -> T {
        self.value
            .take()
            .expect("Pooled value missing (already released)")
    }

    pub fn discard(mut self) {
        drop(self.value.take());
    }
}

impl<T> AsRef<T> for Pooled<T> {
    fn as_ref(&self) -> &T {
        self.value
            .as_ref()
            .expect("Pooled value missing (already released)")
    }
}

impl<T> Drop for Pooled<T> {
    fn drop(&mut self) {
        self.pool.state.lock().unwrap().finish(self.value.take());
        // The selected waiter could expire or cancel without checking out.
        self.pool.available.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_reuses_connections() {
        let pool = Pool::new(2, || 7usize);
        let first = pool.acquire(None).expect("first");
        let second = pool.acquire(None).expect("second");
        assert_eq!(pool.in_flight(), 2);
        drop(first);
        assert_eq!(pool.idle_count(), 1);
        drop(second);
        assert_eq!(pool.idle_count(), 2);
    }

    #[test]
    fn pool_timeout() {
        let pool = Pool::new(1, || 42usize);
        let _guard = pool.acquire(None).expect("guard");
        let result = pool.acquire(Some(Duration::from_millis(10)));
        assert!(result.is_none());
    }

    #[test]
    fn pool_cancelled_acquire() {
        let pool = Pool::new(1, || 7usize);
        let _guard = pool.acquire(None).expect("guard");
        let result = pool.acquire_with_cancel(None, || true);
        assert_eq!(result.err(), Some(AcquireError::Cancelled));
    }

    #[test]
    fn pool_timeout_with_cancel_api() {
        let pool = Pool::new(1, || 42usize);
        let _guard = pool.acquire(None).expect("guard");
        let result = pool.acquire_with_cancel(Some(Duration::from_millis(10)), || false);
        assert_eq!(result.err(), Some(AcquireError::Timeout));
    }

    #[test]
    fn pool_discard_allows_recreate() {
        let pool = Pool::new(1, || 7usize);
        let guard = pool.acquire(None).expect("guard");
        guard.discard();
        let next = pool.acquire(Some(Duration::from_millis(10)));
        assert_eq!(next.unwrap().into_inner(), 7);
        assert_eq!(pool.in_flight(), 0);
        assert!(pool.acquire(Some(Duration::ZERO)).is_some());
    }
}
