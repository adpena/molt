//! Per-thread runtime state: CPython's `PyThreadState` list (HF-1034).
//!
//! Each runtime keeps one reference-counted `ThreadState` per attached
//! thread, as CPython 3.13 keeps `interp->threads`. A state owns its thread's
//! eval-breaker word and its asynchronous exception (`PyThreadState.async_exc`).
//! `bind_execution_state` lends the word to compiled code through the thread
//! record, so generated code reads its own thread's word and nothing else.
//!
//! The registered main thread (the pending-call authority's identity, which
//! also runs Python signal handlers) shares the runtime word, which signal
//! delivery and C pending calls already hold: those producers stay
//! async-signal-safe and allocation-free. Every other thread has its own word.
//!
//! Producers reach another thread's word only inside the notifier admission
//! window (`signal_ext::admit_notifier`); `detach` and `clear_for_teardown`
//! wait for admitted notifiers before they release a state.
//! `docs/design/foundation/inline_async_work_poll.md` owns the routing table.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Mutex};

use molt_codegen_abi::PendingWorkKind;

use super::pending_work::PendingWork;

pub(crate) struct ThreadState {
    ident: u64,
    work: Arc<PendingWork>,
    /// Owned Python operand, including values whose raw bits are zero.
    async_exception: Mutex<Option<u64>>,
}

impl ThreadState {
    pub(crate) fn word(&self) -> &PendingWork {
        &self.work
    }

    /// CPython `PyThreadState_SetAsyncExc` for this thread: store `exception`
    /// (an owned reference; `None` clears) and request service. Returns the
    /// replaced reference, which the caller releases.
    pub(crate) fn set_async_exception(&self, exception: Option<u64>) -> Option<u64> {
        let previous = std::mem::replace(&mut *self.async_exception.lock().unwrap(), exception);
        if exception.is_some() {
            // The slot is published before the bit, as `PendingWork` requires.
            self.work.request(PendingWorkKind::AsyncException);
        }
        previous
    }

    /// Take this thread's asynchronous exception (an owned reference).
    pub(crate) fn take_async_exception(&self) -> Option<u64> {
        self.async_exception.lock().unwrap().take()
    }

    pub(crate) fn has_async_exception(&self) -> bool {
        self.async_exception.lock().unwrap().is_some()
    }
}

/// One runtime's thread states.
pub(crate) struct ThreadStates {
    entries: Mutex<Vec<Arc<ThreadState>>>,
}

impl ThreadStates {
    pub(crate) const fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }

    /// The state of `ident`, created on its first attach. `runtime_word`
    /// becomes the word of the registered main thread.
    pub(crate) fn attach(
        &self,
        ident: u64,
        owns_runtime_word: bool,
        runtime_word: &Arc<PendingWork>,
    ) -> Arc<ThreadState> {
        let mut entries = self.entries.lock().unwrap();
        if let Some(state) = entries.iter().find(|state| state.ident == ident) {
            return Arc::clone(state);
        }
        let state = Arc::new(ThreadState {
            ident,
            work: if owns_runtime_word {
                Arc::clone(runtime_word)
            } else {
                Arc::new(PendingWork::new())
            },
            async_exception: Mutex::new(None),
        });
        entries.push(Arc::clone(&state));
        state
    }

    pub(crate) fn find(&self, ident: u64) -> Option<Arc<ThreadState>> {
        let entries = self.entries.lock().unwrap();
        entries.iter().find(|state| state.ident == ident).cloned()
    }

    fn remove(&self, ident: u64) -> Option<Arc<ThreadState>> {
        let mut entries = self.entries.lock().unwrap();
        let index = entries.iter().position(|state| state.ident == ident)?;
        Some(entries.swap_remove(index))
    }

    fn drain(&self) -> Vec<Arc<ThreadState>> {
        std::mem::take(&mut *self.entries.lock().unwrap())
    }
}

// ── The GIL holder's word ─────────────────────────────────────────────────

/// The word of the thread that holds the GIL, or null. The GIL is one process
/// mutex, so isolates share this route (HF-1034: a holder inside an isolate
/// must see a drop request).
#[cfg(not(target_arch = "wasm32"))]
static GIL_HOLDER_WORD: AtomicPtr<PendingWork> = AtomicPtr::new(std::ptr::null_mut());

/// Publish the bound word while holding the GIL. Rebinding does not serve a
/// waiter's request. The pointer operations share the notifier admission order
/// so a waiter admitted after withdrawal cannot see a retired allocation.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn publish_gil_holder(tls: &super::ExecutionTls) {
    GIL_HOLDER_WORD.store(
        tls.pending_work_ptr.get() as *mut PendingWork,
        Ordering::SeqCst,
    );
}

/// Taking the GIL serves any stale request on the acquiring thread's word.
/// Clear it before publication so a request to the newly published holder
/// cannot be erased by the acquisition.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn acquire_gil_holder(tls: &super::ExecutionTls) {
    let word = tls.pending_work_ptr.get() as *const PendingWork;
    if let Some(word) = unsafe { word.as_ref() } {
        word.take(PendingWorkKind::GilDropRequest);
    }
    publish_gil_holder(tls);
}

/// Withdraw this thread's word before it releases the GIL.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn withdraw_gil_holder(tls: &super::ExecutionTls) {
    let word = tls.pending_work_ptr.get() as *mut PendingWork;
    if !word.is_null() {
        let _ = GIL_HOLDER_WORD.compare_exchange(
            word,
            std::ptr::null_mut(),
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }
}

/// Ask the GIL holder to hand the GIL over at its next poll (CPython
/// `SET_GIL_DROP_REQUEST`). The admission window keeps the word alive.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_gil_drop() {
    crate::builtins::signal_ext::admit_notifier(|| {
        let word = GIL_HOLDER_WORD.load(Ordering::SeqCst);
        if let Some(word) = unsafe { word.as_ref() } {
            word.request(PendingWorkKind::GilDropRequest);
        }
    });
}

/// Remove `word` from the GIL holder route before its state is released.
fn withdraw_word(word: &PendingWork) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let word = std::ptr::from_ref(word).cast_mut();
        let _ = GIL_HOLDER_WORD.compare_exchange(
            word,
            std::ptr::null_mut(),
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }
    #[cfg(target_arch = "wasm32")]
    let _ = word;
}

// ── This thread ──────────────────────────────────────────────────────────

/// This thread's state in `state`, attached on first use. The thread record
/// caches it by the runtime's serial, which no other runtime reuses.
pub(crate) fn attach_current(
    tls: &super::ExecutionTls,
    state: &super::runtime_state::RuntimeState,
) -> *const ThreadState {
    let serial = state.serial();
    let cached = tls.thread_state.get();
    if !cached.is_null() && tls.thread_state_serial.get() == serial {
        return cached;
    }
    let ident = crate::concurrency::current_thread_id();
    let attached = state
        .thread_states
        .attach(ident, owns_runtime_word(), &state.pending_work);
    // The registry holds the reference; the record borrows it until detach.
    let pointer = Arc::as_ptr(&attached);
    tls.thread_state.set(pointer);
    tls.thread_state_serial.set(serial);
    pointer
}

/// The registered main thread polls the runtime word: it alone services the
/// main-only work that arrives there (signals, C pending calls).
fn owns_runtime_word() -> bool {
    molt_cpython_abi::api::pending_calls::current_thread_is_main()
}

/// This thread's attached state, if its custody is bound.
pub(crate) fn current<'a>(py: &'a crate::PyToken<'_>) -> Option<&'a ThreadState> {
    let tls = py.execution_tls();
    let state = tls.bound_state.get();
    if state.is_null() {
        return None;
    }
    // SAFETY: a bound runtime's registry holds the state until this thread
    // detaches, which clears the record first.
    let serial = unsafe { &*state }.serial();
    (tls.thread_state_serial.get() == serial)
        .then(|| unsafe { tls.thread_state.get().as_ref() })
        .flatten()
}

/// The word this thread's compiled code polls: its own when custody is bound,
/// else `runtime_word` (no compiled code runs here to poll a word of its own).
/// Producers (`request_on_current`) and the service resolve the same word.
pub(crate) fn current_word(runtime_word: &PendingWork) -> &PendingWork {
    let word = super::execution_tls().pending_work_ptr.get() as *const PendingWork;
    // SAFETY: a bound word lives in a registry state until this thread
    // detaches, which unbinds first.
    unsafe { word.as_ref() }.unwrap_or(runtime_word)
}

/// Request `kind` on the word this thread polls (`current_word`).
pub(crate) fn request_on_current(kind: PendingWorkKind, runtime_word: &PendingWork) {
    current_word(runtime_word).request(kind);
}

/// Invalidate a retiring thread's binding while its word is still owned.
/// Teardown can call back into compiled code and quiescence can suspend and
/// reacquire the GIL. The bound runtime's word remains valid through both.
fn rebind_retiring_current(tls: &super::ExecutionTls, state: &super::runtime_state::RuntimeState) {
    if tls.thread_state_serial.get() != state.serial() {
        return;
    }
    tls.thread_state.set(std::ptr::null());
    tls.thread_state_serial.set(0);
    if std::ptr::eq(tls.bound_state.get(), state) {
        tls.pending_work_ptr
            .set(state.pending_work.word_ptr() as u64);
        #[cfg(not(target_arch = "wasm32"))]
        if tls.gil_depth.get() > 0 {
            publish_gil_holder(tls);
        }
    }
}

/// GC and pool retirement belong to the runtime. Its main poll must see any
/// work that the departing scheduler has yet to service.
fn retire_word(removed: &ThreadState, runtime_word: &PendingWork) {
    withdraw_word(removed.word());
    crate::builtins::signal_ext::quiesce_notifiers();
    if !std::ptr::eq(removed.word(), runtime_word) {
        for kind in [
            PendingWorkKind::GarbageCollection,
            PendingWorkKind::PoolRetirement,
        ] {
            if removed.word().take(kind) {
                runtime_word.request(kind);
            }
        }
    }
}

/// This thread leaves `state`, releasing its unraised asynchronous exception.
pub(crate) fn detach_current(py: &crate::PyToken<'_>, state: &super::runtime_state::RuntimeState) {
    rebind_retiring_current(py.execution_tls(), state);
    let ident = crate::concurrency::current_thread_id();
    if let Some(removed) = state.thread_states.remove(ident) {
        release(py, removed, &state.pending_work);
    }
}

/// A thread whose last lease ended leaves `state` when its thread state holds
/// no Python object, so borrowing threads do not accumulate states. The
/// main thread keeps its state; a state holding an unraised asynchronous
/// exception stays until teardown, which holds the GIL to release it.
pub(crate) fn detach_idle(tls: &super::ExecutionTls, state: &super::runtime_state::RuntimeState) {
    if tls.thread_state_serial.get() != state.serial() {
        return;
    }
    if owns_runtime_word() {
        return;
    }
    let ident = crate::concurrency::current_thread_id();
    let Some(current) = (unsafe { tls.thread_state.get().as_ref() }) else {
        return;
    };
    if current.has_async_exception() {
        return;
    }
    rebind_retiring_current(tls, state);
    if let Some(removed) = state.thread_states.remove(ident) {
        retire_word(&removed, &state.pending_work);
    }
}

fn release(py: &crate::PyToken<'_>, removed: Arc<ThreadState>, runtime_word: &PendingWork) {
    retire_word(&removed, runtime_word);
    if let Some(bits) = removed.take_async_exception() {
        crate::dec_ref_bits(py, bits);
    }
}

/// Teardown: release every thread state. Returns whether any existed.
pub(crate) fn clear_for_teardown(
    py: &crate::PyToken<'_>,
    state: &super::runtime_state::RuntimeState,
) -> bool {
    rebind_retiring_current(py.execution_tls(), state);
    let drained = state.thread_states.drain();
    let changed = !drained.is_empty();
    for removed in drained {
        release(py, removed, &state.pending_work);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn requested(word: &PendingWork, kind: PendingWorkKind) -> bool {
        unsafe { &*word.word_ptr() }.load(Ordering::Relaxed) & kind.mask() != 0
    }

    #[test]
    fn the_main_thread_shares_the_runtime_word_and_others_do_not() {
        let runtime_word = Arc::new(PendingWork::new());
        let states = ThreadStates::new();
        let main = states.attach(1, true, &runtime_word);
        let worker = states.attach(2, false, &runtime_word);
        assert!(std::ptr::eq(main.word(), &*runtime_word));
        assert!(!std::ptr::eq(worker.word(), &*runtime_word));
        assert!(Arc::ptr_eq(
            &states.attach(2, false, &runtime_word),
            &worker
        ));
    }

    #[test]
    fn an_asynchronous_exception_arms_only_its_own_thread() {
        let runtime_word = Arc::new(PendingWork::new());
        let states = ThreadStates::new();
        let main = states.attach(1, true, &runtime_word);
        let worker = states.attach(2, false, &runtime_word);
        assert_eq!(worker.set_async_exception(Some(70)), None);
        assert!(requested(worker.word(), PendingWorkKind::AsyncException));
        assert!(!requested(main.word(), PendingWorkKind::AsyncException));
        assert_eq!(worker.set_async_exception(Some(71)), Some(70), "replaced");
        assert_eq!(worker.take_async_exception(), Some(71));
        assert_eq!(worker.take_async_exception(), None, "taken once");
        assert_eq!(main.set_async_exception(None), None);
        assert_eq!(worker.set_async_exception(Some(0)), None);
        assert_eq!(
            worker.take_async_exception(),
            Some(0),
            "zero is a Python operand"
        );
    }

    #[test]
    fn remove_and_drain_release_their_states() {
        let runtime_word = Arc::new(PendingWork::new());
        let states = ThreadStates::new();
        states.attach(1, true, &runtime_word);
        states.attach(2, false, &runtime_word);
        assert!(states.remove(2).is_some());
        assert!(states.remove(2).is_none(), "removed once");
        assert_eq!(states.drain().len(), 1);
        assert!(states.drain().is_empty());
    }
}

#[cfg(test)]
mod runtime_tests {
    use crate::BuiltinExc;
    use crate::builtins::exceptions::{
        clear_exception, exception_class_bits, exception_matches_kind,
        molt_async_work_poll_and_exception_pending_attached_body,
        molt_exception_last_attached_body,
    };

    /// `PyThreadState_SetAsyncExc` semantics: the exception rises at this
    /// thread's next poll, once, from this thread's own word.
    #[test]
    fn an_asynchronous_exception_rises_once_at_its_threads_next_poll() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(py, {
                let thread = super::current(py).expect("bound thread state");
                let polled = py.execution_tls().pending_work_ptr.get();
                assert_eq!(
                    polled,
                    thread.word().word_ptr() as u64,
                    "compiled code polls it"
                );
                let interrupt = exception_class_bits(py, BuiltinExc::KeyboardInterrupt);
                crate::inc_ref_bits(py, interrupt);
                assert_eq!(thread.set_async_exception(Some(interrupt)), None);
                assert_eq!(
                    molt_async_work_poll_and_exception_pending_attached_body(py),
                    1
                );
                let raised = molt_exception_last_attached_body(py);
                assert!(exception_matches_kind(
                    py,
                    raised,
                    BuiltinExc::KeyboardInterrupt
                ));
                crate::dec_ref_bits(py, raised);
                clear_exception(py);
                assert_eq!(
                    molt_async_work_poll_and_exception_pending_attached_body(py),
                    0
                );
                assert!(!thread.has_async_exception());
            });
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn departing_worker_rebinds_the_poller_and_hands_pending_runtime_work_to_main() {
        use super::{GIL_HOLDER_WORD, Ordering, PendingWorkKind};
        use crate::concurrency::execution::RuntimeExecutionGuard;

        let _test = crate::test_support::RuntimeTestTransaction::new();
        std::thread::spawn(|| {
            let guard = RuntimeExecutionGuard::enter_with_worker_cleanup();
            let py = guard.token();
            let state = crate::runtime_state(py);
            let tls = py.execution_tls();
            let retiring = state
                .thread_states
                .find(crate::concurrency::current_thread_id())
                .expect("worker state");
            let retired = std::ptr::from_ref(retiring.word()).cast_mut();
            assert_eq!(GIL_HOLDER_WORD.load(Ordering::SeqCst), retired);
            retiring.word().request(PendingWorkKind::GarbageCollection);
            retiring.word().request(PendingWorkKind::PoolRetirement);

            super::detach_current(py, state);
            assert!(super::current(py).is_none());
            assert_eq!(
                tls.pending_work_ptr.get(),
                state.pending_work.word_ptr() as u64
            );
            assert_ne!(GIL_HOLDER_WORD.load(Ordering::SeqCst), retired);
            drop(crate::GilReleaseGuard::suspend());
            assert_ne!(GIL_HOLDER_WORD.load(Ordering::SeqCst), retired);
            assert!(state.pending_work.take(PendingWorkKind::GarbageCollection));
            assert!(state.pending_work.take(PendingWorkKind::PoolRetirement));
            drop(guard);
            assert!(GIL_HOLDER_WORD.load(Ordering::SeqCst).is_null());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn asynchronous_exception_c_api_distinguishes_null_from_zero_and_rejects_nonclasses() {
        use molt_cpython_abi::abi_types::PyExc_KeyboardInterrupt;
        use molt_cpython_abi::api::errors::PyThreadState_SetAsyncExc;
        use molt_cpython_abi::api::numbers::PyFloat_FromDouble;
        use molt_cpython_abi::api::refcount::Py_DECREF;
        use std::os::raw::c_ulong;
        use std::ptr::null_mut;

        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(py, {
                #[allow(clippy::unnecessary_cast)]
                let ident = crate::concurrency::current_thread_id() as c_ulong;
                let interrupt = (&raw mut PyExc_KeyboardInterrupt).cast();
                assert_eq!(unsafe { PyThreadState_SetAsyncExc(0, interrupt) }, 0);
                assert_eq!(unsafe { PyThreadState_SetAsyncExc(ident, interrupt) }, 1);
                assert_eq!(unsafe { PyThreadState_SetAsyncExc(ident, null_mut()) }, 1);
                assert_eq!(
                    molt_async_work_poll_and_exception_pending_attached_body(py),
                    0
                );

                let zero = unsafe { PyFloat_FromDouble(0.0) };
                assert!(!zero.is_null());
                assert_eq!(unsafe { PyThreadState_SetAsyncExc(ident, zero) }, 1);
                unsafe { Py_DECREF(zero) };
                assert_eq!(
                    molt_async_work_poll_and_exception_pending_attached_body(py),
                    1
                );
                let raised = molt_exception_last_attached_body(py);
                assert!(exception_matches_kind(py, raised, BuiltinExc::SystemError));
                crate::dec_ref_bits(py, raised);
                clear_exception(py);
                assert_eq!(
                    molt_async_work_poll_and_exception_pending_attached_body(py),
                    0
                );
            });
        });
    }

    /// A drop request reaches the GIL holder's own word, and not after the
    /// holder withdrew it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_gil_drop_request_reaches_only_the_published_holder() {
        use molt_codegen_abi::PendingWorkKind;
        use std::sync::atomic::Ordering;
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(py, {
                let tls = py.execution_tls();
                let word = super::current(py).expect("bound thread state").word();
                let requested = || {
                    unsafe { &*word.word_ptr() }.load(Ordering::Relaxed)
                        & PendingWorkKind::GilDropRequest.mask()
                        != 0
                };
                super::publish_gil_holder(tls);
                super::request_gil_drop();
                assert!(requested());
                super::publish_gil_holder(tls);
                assert!(
                    requested(),
                    "rebinding must preserve a live waiter's request"
                );
                word.take(PendingWorkKind::GilDropRequest);
                super::withdraw_gil_holder(tls);
                super::request_gil_drop();
                assert!(!requested(), "a withdrawn holder sees no request");
                super::publish_gil_holder(tls);
            });
        });
    }
}
