//! The user lock orders registration and notification. A release hook can
//! notify before the caller parks, so the wake belongs to one registration.
//! No user code runs under the queue or waiter mutex. The queue borrows
//! registrations weakly so unwinding cannot strand a waiter or its owner.

use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use crate::builtins::threading_helpers::{ThreadTimeoutPolicy, parse_thread_timeout};
use crate::object::native_handle::{native_handle_arc, native_handle_new};
use crate::{BuiltinExc, MoltObject, PyToken, obj_from_bits, raise_exception};

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct WaitId(u64);

#[derive(Default)]
struct WaitQueue {
    next: u64,
    registered: BTreeMap<WaitId, Weak<ConditionWait>>,
}

#[derive(Default)]
pub(crate) struct MoltCondition {
    queue: Mutex<WaitQueue>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum WaitState {
    Registered,
    Notified,
    Waiting,
    Woken,
    Finished,
}

pub(crate) struct ConditionWait {
    owner: Arc<MoltCondition>,
    id: WaitId,
    state: Mutex<WaitState>,
    #[cfg(not(target_arch = "wasm32"))]
    ready: Condvar,
}

impl MoltCondition {
    fn register(self: &Arc<Self>) -> Option<Arc<ConditionWait>> {
        let mut queue = self.queue.lock().unwrap();
        let id = WaitId(queue.next);
        queue.next = queue.next.checked_add(1)?;
        let waiter = Arc::new(ConditionWait {
            owner: Arc::clone(self),
            id,
            state: Mutex::new(WaitState::Registered),
            #[cfg(not(target_arch = "wasm32"))]
            ready: Condvar::new(),
        });
        queue.registered.insert(id, Arc::downgrade(&waiter));
        Some(waiter)
    }

    fn notify(&self, mut count: usize) {
        while count != 0 {
            // Release the queue before touching a waiter. It may concurrently
            // time out or drop its handle and need to remove its registration.
            let next = self.queue.lock().unwrap().registered.pop_first();
            let Some((_, waiter)) = next else {
                return;
            };
            if let Some(waiter) = waiter.upgrade()
                && waiter.notify()
            {
                count -= 1;
            }
        }
    }

    fn unlink(&self, id: WaitId) {
        self.queue.lock().unwrap().registered.remove(&id);
    }
}

impl ConditionWait {
    fn notify(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        match *state {
            WaitState::Registered => *state = WaitState::Notified,
            WaitState::Waiting => {
                *state = WaitState::Woken;
                self.wake();
            }
            _ => return false,
        }
        true
    }

    fn wait(&self, timeout: Option<Duration>) -> Option<bool> {
        let mut state = self.state.lock().unwrap();
        match *state {
            WaitState::Registered => *state = WaitState::Waiting,
            WaitState::Notified => {
                *state = WaitState::Finished;
                return Some(true);
            }
            _ => return None,
        }
        let mut state = self.park(state, timeout);
        let notified = *state == WaitState::Woken;
        let timed_out = *state == WaitState::Waiting;
        *state = WaitState::Finished;
        drop(state);
        if timed_out {
            self.owner.unlink(self.id);
        }
        Some(notified)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn park<'a>(
        &'a self,
        state: MutexGuard<'a, WaitState>,
        timeout: Option<Duration>,
    ) -> MutexGuard<'a, WaitState> {
        match timeout {
            Some(wait) if wait.is_zero() => state,
            Some(wait) => {
                self.ready
                    .wait_timeout_while(state, wait, |state| *state == WaitState::Waiting)
                    .unwrap()
                    .0
            }
            None => self
                .ready
                .wait_while(state, |state| *state == WaitState::Waiting)
                .unwrap(),
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn park<'a>(
        &'a self,
        mut state: MutexGuard<'a, WaitState>,
        timeout: Option<Duration>,
    ) -> MutexGuard<'a, WaitState> {
        // The unthreaded guest retains the existing spin-and-timeout transport.
        let timer = timeout.map(|duration| (std::time::Instant::now(), duration));
        while *state == WaitState::Waiting
            && !timer.is_some_and(|(start, duration)| start.elapsed() >= duration)
        {
            drop(state);
            std::hint::spin_loop();
            state = self.state.lock().unwrap();
        }
        state
    }

    fn wake(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.ready.notify_one();
    }

    fn cancel(&self) {
        let mut state = self.state.lock().unwrap();
        let linked = matches!(*state, WaitState::Registered | WaitState::Waiting);
        if *state == WaitState::Waiting {
            self.wake();
        }
        *state = WaitState::Finished;
        drop(state);
        if linked {
            self.owner.unlink(self.id);
        }
    }
}

impl Drop for ConditionWait {
    fn drop(&mut self) {
        if matches!(
            *self.state.get_mut().unwrap(),
            WaitState::Registered | WaitState::Waiting
        ) {
            self.owner.unlink(self.id);
        }
    }
}

pub(crate) fn molt_condition_new_attached_body(py: &PyToken<'_>) -> u64 {
    let bits = native_handle_new(py, Arc::new(MoltCondition::default()));
    if bits == 0 {
        return MoltObject::none().bits();
    }
    bits
}

pub(crate) fn molt_condition_register_attached_body(py: &PyToken<'_>, condition: u64) -> u64 {
    let Some(condition) = native_handle_arc::<MoltCondition>(condition) else {
        return raise_exception(py, BuiltinExc::TypeError, "invalid condition handle");
    };
    let Some(waiter) = condition.register() else {
        return raise_exception(py, BuiltinExc::OverflowError, "too many condition waits");
    };
    let bits = native_handle_new(py, waiter);
    if bits == 0 {
        return MoltObject::none().bits();
    }
    bits
}

pub(crate) fn molt_condition_wait_registered_attached_body(
    py: &PyToken<'_>,
    waiter: u64,
    timeout: u64,
) -> u64 {
    let Some(waiter) = native_handle_arc::<ConditionWait>(waiter) else {
        return raise_exception(py, BuiltinExc::TypeError, "invalid condition wait handle");
    };
    let timeout = match parse_thread_timeout(py, timeout, ThreadTimeoutPolicy::Condition) {
        Ok(timeout) => timeout,
        Err(error) => {
            waiter.cancel();
            return error;
        }
    };
    let result = {
        #[cfg(not(target_arch = "wasm32"))]
        let _release = crate::GilReleaseGuard::suspend();
        waiter.wait(timeout)
    };
    match result {
        Some(notified) => MoltObject::from_bool(notified).bits(),
        None => raise_exception(py, BuiltinExc::RuntimeError, "condition wait already used"),
    }
}

pub(crate) fn molt_condition_cancel_wait_attached_body(py: &PyToken<'_>, waiter: u64) -> u64 {
    let Some(waiter) = native_handle_arc::<ConditionWait>(waiter) else {
        return raise_exception(py, BuiltinExc::TypeError, "invalid condition wait handle");
    };
    waiter.cancel();
    MoltObject::none().bits()
}

pub(crate) fn molt_condition_notify_attached_body(
    py: &PyToken<'_>,
    condition: u64,
    count: u64,
) -> u64 {
    let Some(condition) = native_handle_arc::<MoltCondition>(condition) else {
        return raise_exception(py, BuiltinExc::TypeError, "invalid condition handle");
    };
    let Some(count) = crate::to_i64(obj_from_bits(count)) else {
        return raise_exception(py, BuiltinExc::TypeError, "notify count must be an integer");
    };
    if count > 0 {
        condition.notify(usize::try_from(count).unwrap_or(usize::MAX));
    }
    MoltObject::none().bits()
}

include!("../../attached_exports_generated/concurrency/locks/condition.rs");

#[cfg(test)]
mod tests {
    use super::{Arc, Duration, MoltCondition};

    #[test]
    fn condition_registration_keeps_early_notifications_and_skips_abandoned_waits() {
        let condition = Arc::new(MoltCondition::default());
        drop(condition.register().unwrap());
        assert!(condition.queue.lock().unwrap().registered.is_empty());
        let cancelled = condition.register().unwrap();
        cancelled.cancel();
        assert_eq!(cancelled.wait(Some(Duration::ZERO)), None);
        let first = condition.register().unwrap();
        let second = condition.register().unwrap();
        let third = condition.register().unwrap();

        condition.notify(2);

        assert_eq!(first.wait(Some(Duration::ZERO)), Some(true));
        assert_eq!(first.wait(Some(Duration::ZERO)), None);
        assert_eq!(second.wait(Some(Duration::ZERO)), Some(true));
        assert_eq!(third.wait(Some(Duration::ZERO)), Some(false));
        assert!(condition.queue.lock().unwrap().registered.is_empty());
    }
}
