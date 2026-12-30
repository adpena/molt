//! Async future, promise, cancellation, and sleep primitives.
//!
//! This module owns the shared awaitable core used by asyncio combinators,
//! I/O futures, threads, processes, and async generators.

use super::*;
use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::runtime_flags::{self, RuntimeFlag};
use molt_codegen_abi::{
    AnextDefaultPayload, AnextDefaultPhase, AsyncSleepPayload, AsyncSleepPhase, IoWaitPayload,
    IoWaitPhase, PromiseCompletion, PromisePayload,
};

const ASYNC_SLEEP_YIELD_SECS: f64 = 0.000_001;
const ASYNC_SLEEP_YIELD_SENTINEL: f64 = -1.0;

pub(crate) fn molt_future_poll_fn_attached_body(_py: &crate::PyToken<'_>, future_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(future_bits);
        let Some(ptr) = obj.as_ptr() else {
            if runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_AWAITABLE) {
                eprintln!(
                    "Molt awaitable debug: bits=0x{:x} type={}",
                    future_bits,
                    object_type_name(_py, TypeNameForm::TpName, obj.bits())
                );
            }
            raise_exception::<()>(_py, BuiltinExc::TypeError, "object is not awaitable");
            return 0;
        };
        unsafe {
            let _gil = GilGuard::new();
            let poll_fn_addr = crate::object::object_poll_fn(ptr);
            if poll_fn_addr == 0 {
                if runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_AWAITABLE) {
                    let mut class_name = None;
                    if object_type_id(ptr) == TYPE_ID_OBJECT {
                        let class_bits = object_class_bits(ptr);
                        if class_bits != 0 {
                            class_name =
                                Some(class_type_name(_py, TypeNameForm::TpName, class_bits));
                        }
                    }
                    eprintln!(
                        "Molt awaitable debug: bits=0x{:x} type={} class={} poll=0x0 state={} size={}",
                        future_bits,
                        object_type_name(_py, TypeNameForm::TpName, obj.bits()),
                        class_name.as_deref().unwrap_or("-"),
                        crate::object::object_state(ptr),
                        crate::object::total_size_from_header(ptr)
                    );
                }
                raise_exception::<()>(_py, BuiltinExc::TypeError, "object is not awaitable");
                return 0;
            }
            poll_fn_addr
        }
    })
}

pub(crate) fn molt_future_poll_attached_body(_py: &crate::PyToken<'_>, future_bits: u64) -> i64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let caller = current_task_ptr();
        // An exception injected at an await continuation belongs to its caller.
        // Do not execute or terminalize the child merely to deliver that error.
        let injected = maybe_ptr_from_bits(future_bits)
            .and_then(|child| crate::async_rt::awaitable::direct_exception_before_poll(_py, child));
        let result = injected.unwrap_or_else(|| poll_future_value(_py, future_bits));
        if !caller.is_null()
            && let Some(child) = maybe_ptr_from_bits(future_bits)
            && child != caller
        {
            unsafe {
                if result == pending_bits_i64() && !exception_pending(_py) {
                    if crate::object::aux_header::object_frame_awaited_bits(caller) != future_bits {
                        inc_ref_bits(_py, future_bits);
                        crate::object::aux_header::object_replace_frame_awaited_owned(
                            _py,
                            caller,
                            future_bits,
                        );
                    }
                    await_waiter_register(_py, caller, child);
                    let flags = (*header_from_obj_ptr(caller)).load_synchronized_flags();
                    if flags & (HEADER_FLAG_BLOCK_ON | HEADER_FLAG_SPAWN_RETAIN) != 0 {
                        let target = resolve_sleep_target(_py, child);
                        let _ = sleep_register_impl(_py, caller, target);
                    }
                } else {
                    // Completion, including an early host-stream completion,
                    // retires only the deadline owned by this awaited edge.
                    // The owned edge survives removal of the wake subscription
                    // by a completion published inside this poll. Another
                    // child's wait must survive an unrelated poll.
                    if crate::object::aux_header::object_frame_awaited_bits(caller) == future_bits {
                        crate::async_rt::scheduler::cancel_task_sleep(_py, caller);
                        crate::object::aux_header::object_replace_frame_awaited_owned(
                            _py, caller, 0,
                        );
                        await_waiter_clear(_py, caller);
                    }
                }
            }
        }
        result
    })
}

/// Which terminal value, if any, a subsequent poll is allowed to observe.
enum PollCompletion {
    Replay,
    Coroutine,
    AsyncGeneratorOperation,
    Delegate,
}

impl PollCompletion {
    fn for_awaitable(bits: u64) -> Self {
        use crate::async_rt::{awaitable, generators};

        if generators::is_native_coroutine_bits(bits) {
            Self::Coroutine
        } else if generators::is_asyncgen_awaitable_bits(bits) {
            Self::AsyncGeneratorOperation
        } else if awaitable::is_coroutine_wrapper_bits(bits) {
            Self::Delegate
        } else {
            Self::Replay
        }
    }
}

// All completion/cache/error paths return through the caller's continuation
// publication above. Scheduler wake subscriptions are separate from ownership.
fn poll_future_value(_py: &PyToken<'_>, future_bits: u64) -> i64 {
    let obj = obj_from_bits(future_bits);
    let Some(ptr) = obj.as_ptr() else {
        if runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_AWAITABLE) {
            eprintln!(
                "Molt awaitable debug: poll bits=0x{:x} type={}",
                future_bits,
                object_type_name(_py, TypeNameForm::TpName, obj.bits())
            );
        }
        raise_exception::<i64>(_py, BuiltinExc::TypeError, "object is not awaitable");
        return 0;
    };
    unsafe {
        let header = header_from_obj_ptr(ptr);
        let poll_fn_addr = crate::object::object_poll_fn(ptr);
        if poll_fn_addr == 0 {
            if runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_AWAITABLE) {
                let mut class_name = None;
                if object_type_id(ptr) == TYPE_ID_OBJECT {
                    let class_bits = object_class_bits(ptr);
                    if class_bits != 0 {
                        class_name = Some(class_type_name(_py, TypeNameForm::TpName, class_bits));
                    }
                }
                eprintln!(
                    "Molt awaitable debug: poll bits=0x{:x} type={} class={} poll=0x0 state={} size={}",
                    future_bits,
                    object_type_name(_py, TypeNameForm::TpName, obj.bits()),
                    class_name.as_deref().unwrap_or("-"),
                    crate::object::object_state(ptr),
                    crate::object::total_size_from_header(ptr)
                );
            }
            raise_exception::<i64>(_py, BuiltinExc::TypeError, "object is not awaitable");
            return 0;
        }
        if ((*header).load_synchronized_flags() & HEADER_FLAG_TASK_DONE) != 0 {
            match PollCompletion::for_awaitable(future_bits) {
                PollCompletion::Coroutine => {
                    return raise_exception::<i64>(
                        _py,
                        BuiltinExc::RuntimeError,
                        "cannot reuse already awaited coroutine",
                    );
                }
                PollCompletion::AsyncGeneratorOperation => {
                    let message =
                        crate::async_rt::generators::asyncgen_awaitable_reuse_message(_py, ptr);
                    return raise_exception::<i64>(_py, BuiltinExc::RuntimeError, message);
                }
                // A coroutine wrapper delegates reuse to its wrapped coroutine.
                PollCompletion::Delegate => {}
                PollCompletion::Replay => {
                    if let Some(result_bits) = task_result_get(_py, ptr) {
                        return result_bits as i64;
                    }
                    let cached_exception =
                        crate::object::aux_header::task_raised_exception(PtrSlot(ptr));
                    if let Some(exc_ptr) = cached_exception {
                        let exc_bits = MoltObject::from_ptr(exc_ptr.0).bits();
                        inc_ref_bits(_py, exc_bits);
                        let raised = molt_raise_attached_body(_py, exc_bits);
                        dec_ref_bits(_py, exc_bits);
                        return raised as i64;
                    }
                    return MoltObject::none().bits() as i64;
                }
            }
        }
        if ((*header).load_metadata_flags() & HEADER_FLAG_COROUTINE) != 0
            && crate::object::object_state(ptr) == 0
            && task_cancel_pending(ptr)
        {
            task_take_cancel_pending(ptr);
            task_mark_done(_py, ptr);
            return raise_cancelled_with_message::<i64>(_py, ptr);
        }
        let res = crate::poll_future_with_task_stack(_py, ptr, poll_fn_addr);

        if trace_task_result() {
            eprintln!(
                "molt task_result poll ptr=0x{:x} res=0x{:x} pending={} done_before=false",
                ptr as usize,
                res as u64,
                res == pending_bits_i64()
            );
        }
        if promise_trace_enabled() && poll_fn_addr == promise_poll_fn_addr() {
            let state = crate::object::object_state(ptr);
            eprintln!(
                "molt async trace: promise_poll task=0x{:x} state={} res=0x{:x}",
                ptr as usize, state, res as u64
            );
        }
        if task_cancel_pending(ptr) {
            task_take_cancel_pending(ptr);
            return raise_cancelled_with_message::<i64>(_py, ptr);
        }
        let current_task = current_task_ptr();
        if !current_task.is_null() {
            let current_cancelled = task_cancel_pending(current_task);
            if current_cancelled {
                task_take_cancel_pending(current_task);
                return raise_cancelled_with_message::<i64>(_py, current_task);
            }
        }
        let awaited_exception = if res != pending_bits_i64() && ptr != current_task {
            crate::object::aux_header::task_raised_exception(PtrSlot(ptr)).map(|exc_ptr| {
                let bits = MoltObject::from_ptr(exc_ptr.0).bits();
                inc_ref_bits(_py, bits);
                bits
            })
        } else {
            None
        };
        let poll_pending = exception_pending(_py) || awaited_exception.is_some();
        if res != pending_bits_i64() {
            let replay = matches!(
                PollCompletion::for_awaitable(future_bits),
                PollCompletion::Replay
            );
            if !poll_pending {
                crate::task_last_exception_drop(_py, ptr);
                // The caller owns the returned value. Retain a second owner
                // only when another poll can actually read it.
                if replay {
                    task_result_store(_py, ptr, res as u64);
                }
            } else if replay {
                task_result_drop(_py, ptr);
            }
            task_mark_done(_py, ptr);
        }
        if res != pending_bits_i64() && poll_pending && ptr != current_task {
            if let Some(exc_bits) = awaited_exception {
                let raised = molt_raise_attached_body(_py, exc_bits);
                dec_ref_bits(_py, exc_bits);
                return raised as i64;
            } else {
                let task_scope = crate::CurrentTaskScope::enter(_py, ptr);
                let prev_task = task_scope.previous();
                let exc_bits = if exception_pending(_py) {
                    molt_exception_last_pending_attached_body(_py)
                } else {
                    MoltObject::none().bits()
                };
                if debug_current_task() && prev_task.is_null() {
                    let current = crate::CURRENT_TASK.with(|cell| cell.get());
                    if !current.is_null() {
                        eprintln!(
                            "molt task trace: generators restore null current=0x{:x} task=0x{:x}",
                            current as usize, ptr as usize
                        );
                    }
                }
                drop(task_scope);
                if !obj_from_bits(exc_bits).is_none() {
                    let raised = molt_raise_attached_body(_py, exc_bits);
                    dec_ref_bits(_py, exc_bits);
                    return raised as i64;
                }
            }
        }
        if res != pending_bits_i64() && !task_has_token(_py, ptr) {
            crate::builtins::exceptions::activation_exception_state_drop(_py, ptr);
        }
        res
    }
}

pub(crate) fn cancel_future_task(_py: &PyToken<'_>, task_ptr: *mut u8, msg_bits: Option<u64>) {
    if task_ptr.is_null() {
        return;
    }
    if async_trace_enabled() {
        eprintln!(
            "molt async trace: cancel_future task=0x{:x}",
            task_ptr as usize
        );
    }
    match msg_bits {
        Some(bits) => task_cancel_message_set(_py, task_ptr, bits),
        None => task_cancel_message_clear(_py, task_ptr),
    }
    task_set_cancel_pending(task_ptr);
    let awaited_ptr = {
        let waiting_map = task_waiting_on(_py).lock().unwrap();
        waiting_map.get(&PtrSlot(task_ptr)).map(|val| val.0)
    };
    if let Some(awaited_ptr) = awaited_ptr {
        if async_trace_enabled() {
            eprintln!(
                "molt async trace: cancel_future_waiting task=0x{:x} awaited=0x{:x}",
                task_ptr as usize, awaited_ptr as usize
            );
        }
        if !awaited_ptr.is_null() {
            let sleep_target = resolve_sleep_target(_py, awaited_ptr);
            if !sleep_target.is_null() {
                let poll_fn = crate::object::object_poll_fn(sleep_target);
                #[cfg(molt_has_net_io)]
                if poll_fn == io_wait_poll_fn_addr()
                    && let Some(poller) = runtime_state(_py).io_poller.get()
                {
                    poller.cancel_waiter(sleep_target);
                }
                #[cfg(not(molt_has_net_io))]
                let _ = poll_fn;
            }
        }
    }
    await_waiter_clear(_py, task_ptr);
    unsafe {
        let _header = header_from_obj_ptr(task_ptr);
        let poll_fn = crate::object::object_poll_fn(task_ptr);
        if poll_fn == thread_poll_fn_addr() {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(state) = thread_task_state(_py, task_ptr) {
                state.cancelled.store(true, AtomicOrdering::Release);
                state.condvar.notify_all();
            }
        }
        if poll_fn == process_poll_fn_addr()
            && let Some(state) = process_task_state(_py, task_ptr)
        {
            state.cancel_wait();
        }
        #[cfg(molt_has_net_io)]
        if poll_fn == io_wait_poll_fn_addr()
            && let Some(poller) = runtime_state(_py).io_poller.get()
        {
            poller.cancel_waiter(task_ptr);
        }
    }
    let waiter_count = wake_await_waiters(_py, task_ptr);
    if async_trace_enabled() {
        eprintln!(
            "molt async trace: cancel_future_waiters task=0x{:x} count={}",
            task_ptr as usize, waiter_count
        );
    }
    wake_task_ptr(_py, task_ptr);
}

fn sleep_register_impl(_py: &PyToken<'_>, task_ptr: *mut u8, future_ptr: *mut u8) -> bool {
    if async_trace_enabled() || sleep_trace_enabled() {
        eprintln!(
            "molt async trace: sleep_register_impl_enter task=0x{:x} future=0x{:x}",
            task_ptr as usize, future_ptr as usize
        );
    }
    if future_ptr.is_null() {
        if async_trace_enabled() || sleep_trace_enabled() {
            eprintln!("molt async trace: sleep_register_impl_fail future_null");
        }
        return false;
    }
    let mut resolved_task = task_ptr;
    if resolved_task.is_null() {
        resolved_task = await_waiters(_py)
            .lock()
            .unwrap()
            .get(&PtrSlot(future_ptr))
            .and_then(|list| list.first().copied())
            .map(|waiter| waiter.0)
            .unwrap_or(std::ptr::null_mut());
    }
    if resolved_task.is_null() {
        if async_trace_enabled() || sleep_trace_enabled() {
            eprintln!(
                "molt async trace: sleep_register_impl_fail task_null task=0x{:x} future=0x{:x}",
                task_ptr as usize, future_ptr as usize
            );
        }
        return false;
    }
    let task_ptr = resolved_task;
    let _header = unsafe { header_from_obj_ptr(future_ptr) };
    let poll_fn = crate::object::object_poll_fn(future_ptr);
    #[cfg(target_arch = "wasm32")]
    if poll_fn == process_poll_fn_addr() {
        // A host may publish exit only when polled. A scheduled process future
        // owns its own retry; an inline process future borrows its scheduled
        // awaiter. Never give both the child and its waiter a retry timer for
        // the same host operation. Native process workers publish wakes.
        let flags = unsafe { (*_header).load_synchronized_flags() };
        let owner = if flags & (HEADER_FLAG_BLOCK_ON | HEADER_FLAG_SPAWN_RETAIN) != 0 {
            future_ptr
        } else {
            task_ptr
        };
        return crate::async_rt::host_progress::register_host_progress_retry(_py, owner);
    }
    let is_sleep = poll_fn == async_sleep_poll_fn_addr();
    if !is_sleep && !crate::async_rt::poll::is_io_wait_poll_fn(poll_fn) {
        if async_trace_enabled() || sleep_trace_enabled() {
            eprintln!(
                "molt async trace: sleep_register_impl_fail poll_fn=0x{:x}",
                poll_fn
            );
        }
        return false;
    }
    let initial_state = if is_sleep {
        AsyncSleepPhase::Initial.word()
    } else {
        IoWaitPhase::Initial as i64
    };
    if crate::object::object_state(future_ptr) == initial_state {
        if async_trace_enabled() || sleep_trace_enabled() {
            eprintln!("molt async trace: sleep_register_impl_fail state=0");
        }
        return false;
    }
    let payload_bytes = unsafe { crate::object::object_payload_size(future_ptr) };
    let deadline_obj = if is_sleep {
        let delay = AsyncSleepPayload::DELAY_OR_DEADLINE;
        if !delay.fits(payload_bytes) {
            return false;
        }
        obj_from_bits(unsafe { delay.address(future_ptr.cast()).read() })
    } else {
        let Some(deadline) = (unsafe { IoWaitPayload::timeout_bits(future_ptr, payload_bytes) })
        else {
            return false;
        };
        obj_from_bits(deadline)
    };
    if !is_sleep && deadline_obj.is_none() {
        // I/O waits without a timeout rely on the poller to wake the task.
        return true;
    }
    let Some(deadline_secs) = to_f64(deadline_obj) else {
        if async_trace_enabled() || sleep_trace_enabled() {
            eprintln!("molt async trace: sleep_register_impl_fail deadline_nan");
        }
        return false;
    };
    if !deadline_secs.is_finite() {
        if async_trace_enabled() || sleep_trace_enabled() {
            eprintln!(
                "molt async trace: sleep_register_impl_fail deadline_secs={}",
                deadline_secs
            );
        }
        return false;
    }
    if is_sleep && deadline_secs < 0.0 {
        if async_trace_enabled() || sleep_trace_enabled() {
            eprintln!(
                "molt async trace: sleep_register_yield task=0x{:x}",
                task_ptr as usize
            );
        }
        let task_header = unsafe { header_from_obj_ptr(task_ptr) };
        if unsafe { ((*task_header).load_synchronized_flags() & HEADER_FLAG_BLOCK_ON) != 0 } {
            let deadline =
                Instant::now() + Duration::from_secs_f64(ASYNC_SLEEP_YIELD_SECS.max(0.0));
            runtime_state(_py)
                .sleep_queue()
                .register_blocking(_py, task_ptr, deadline);
            return true;
        }
        runtime_state(_py).scheduler().defer_task_ptr(_py, task_ptr);
        return true;
    }
    if deadline_secs <= 0.0 {
        if async_trace_enabled() || sleep_trace_enabled() {
            eprintln!(
                "molt async trace: sleep_register_immediate task=0x{:x} deadline_secs={}",
                task_ptr as usize, deadline_secs
            );
        }
        if is_sleep {
            let deadline =
                Instant::now() + Duration::from_secs_f64(ASYNC_SLEEP_YIELD_SECS.max(0.0));
            let task_header = unsafe { header_from_obj_ptr(task_ptr) };
            if unsafe { ((*task_header).load_synchronized_flags() & HEADER_FLAG_BLOCK_ON) != 0 } {
                runtime_state(_py)
                    .sleep_queue()
                    .register_blocking(_py, task_ptr, deadline);
                return true;
            }
            crate::async_rt::scheduler::register_task_sleep(_py, task_ptr, deadline);
            return true;
        }
        wake_task_ptr(_py, task_ptr);
        return true;
    }
    let deadline = instant_from_monotonic_secs(_py, deadline_secs);
    if deadline <= Instant::now() {
        if async_trace_enabled() || sleep_trace_enabled() {
            eprintln!(
                "molt async trace: sleep_register_immediate_elapsed task=0x{:x}",
                task_ptr as usize
            );
        }
        if is_sleep {
            let deadline =
                Instant::now() + Duration::from_secs_f64(ASYNC_SLEEP_YIELD_SECS.max(0.0));
            let task_header = unsafe { header_from_obj_ptr(task_ptr) };
            if unsafe { ((*task_header).load_synchronized_flags() & HEADER_FLAG_BLOCK_ON) != 0 } {
                runtime_state(_py)
                    .sleep_queue()
                    .register_blocking(_py, task_ptr, deadline);
                return true;
            }
            crate::async_rt::scheduler::register_task_sleep(_py, task_ptr, deadline);
            return true;
        }
        wake_task_ptr(_py, task_ptr);
        return true;
    }
    let task_header = unsafe { header_from_obj_ptr(task_ptr) };
    if unsafe { ((*task_header).load_synchronized_flags() & HEADER_FLAG_BLOCK_ON) != 0 } {
        runtime_state(_py)
            .sleep_queue()
            .register_blocking(_py, task_ptr, deadline);
        return true;
    }
    crate::async_rt::scheduler::register_task_sleep(_py, task_ptr, deadline);
    true
}

/// # Safety
/// - `future_bits` must be a valid pointer to a Molt future.
pub(crate) unsafe fn molt_future_cancel_attached_body(
    _py: &crate::PyToken<'_>,
    future_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(task_ptr) = resolve_task_ptr(future_bits) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "object is not awaitable");
        };
        cancel_future_task(_py, task_ptr, None);
        MoltObject::none().bits()
    })
}

/// # Safety
/// - `future_bits` must be a valid pointer to a Molt future.
pub(crate) unsafe fn molt_future_cancel_msg_attached_body(
    _py: &crate::PyToken<'_>,
    future_bits: u64,
    msg_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(task_ptr) = resolve_task_ptr(future_bits) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "object is not awaitable");
        };
        cancel_future_task(_py, task_ptr, Some(msg_bits));
        MoltObject::none().bits()
    })
}

/// # Safety
/// - `future_bits` must be a valid pointer to a Molt future.
pub(crate) unsafe fn molt_future_cancel_clear_attached_body(
    _py: &crate::PyToken<'_>,
    future_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(task_ptr) = resolve_task_ptr(future_bits) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "object is not awaitable");
        };
        task_cancel_message_clear(_py, task_ptr);
        let _ = task_take_cancel_pending(task_ptr);
        MoltObject::none().bits()
    })
}

/// # Safety
/// - `future_bits` must be a valid pointer to a Molt future.
pub(crate) unsafe fn molt_asyncio_task_cancel_apply_attached_body(
    _py: &crate::PyToken<'_>,
    future_bits: u64,
    msg_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(task_ptr) = resolve_task_ptr(future_bits) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "object is not awaitable");
        };
        if obj_from_bits(msg_bits).is_none() {
            cancel_future_task(_py, task_ptr, None);
        } else {
            cancel_future_task(_py, task_ptr, Some(msg_bits));
        }
        MoltObject::from_bool(true).bits()
    })
}

/// # Safety
/// - `tasks_bits` must be iterable and contain awaitables with `done()`/`cancel()`.
pub(crate) unsafe fn molt_asyncio_cancel_pending_attached_body(
    _py: &crate::PyToken<'_>,
    tasks_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let Some(task_tuple_bits) = tuple_from_iter_bits(_py, tasks_bits) else {
                return MoltObject::none().bits();
            };
            let Some(task_tuple_ptr) = obj_from_bits(task_tuple_bits).as_ptr() else {
                dec_ref_bits(_py, task_tuple_bits);
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "task collection must be awaitables",
                );
            };
            let task_count = crate::object::seq_access::len(task_tuple_ptr);
            let mut cancelled_count = 0i64;
            for idx in 0..task_count {
                let Some(task) = crate::object::seq_access::pin_item(_py, task_tuple_ptr, idx)
                else {
                    dec_ref_bits(_py, task_tuple_bits);
                    return raise_exception::<u64>(
                        _py,
                        BuiltinExc::RuntimeError,
                        "invalid task state",
                    );
                };
                let task_bits = task.bits();
                let Some(done) = asyncio_method_truthy(_py, task_bits, crate::NameId::Done) else {
                    dec_ref_bits(_py, task_tuple_bits);
                    return MoltObject::none().bits();
                };
                if done {
                    continue;
                }
                let out_bits = asyncio_call_method0(_py, task_bits, crate::NameId::Cancel);
                if exception_pending(_py) {
                    dec_ref_bits(_py, task_tuple_bits);
                    return MoltObject::none().bits();
                }
                let did_cancel = is_truthy(_py, obj_from_bits(out_bits));
                if !obj_from_bits(out_bits).is_none() {
                    dec_ref_bits(_py, out_bits);
                }
                if did_cancel {
                    cancelled_count += 1;
                }
            }
            dec_ref_bits(_py, task_tuple_bits);
            MoltObject::from_int(cancelled_count).bits()
        })
    }
}

pub(crate) fn molt_future_new_attached_body(
    _py: &crate::PyToken<'_>,
    poll_fn_addr: u64,
    closure_size: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = task_new_for_pending_invocation(
            _py,
            poll_fn_addr,
            closure_size,
            molt_codegen_abi::TaskRuntimeKind::Future.bits(),
        );
        if runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_AWAITABLE)
            && let Some(obj_ptr) = resolve_obj_ptr(obj_bits)
        {
            unsafe {
                eprintln!(
                    "Molt future init debug: bits=0x{:x} poll=0x{:x} size={}",
                    obj_bits,
                    poll_fn_addr,
                    crate::object::total_size_from_header(obj_ptr)
                );
            }
        }
        obj_bits
    })
}

pub(crate) fn molt_promise_new_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            promise_poll_fn_addr(),
            PromisePayload::BYTES as u64,
        );
        if promise_trace_enabled() {
            eprintln!("molt async trace: promise_new bits=0x{:x}", obj_bits);
        }
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a Molt promise future.
pub(crate) unsafe fn molt_promise_poll_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let ptr = ptr_from_bits(obj_bits);
            if ptr.is_null() {
                return MoltObject::none().bits() as i64;
            }
            if async_trace_enabled() || promise_trace_enabled() {
                let current = current_task_ptr();
                eprintln!(
                    "molt async trace: promise_poll task=0x{:x} state={} current=0x{:x}",
                    ptr as usize,
                    crate::object::object_state(ptr),
                    current as usize
                );
            }
            let payload = ptr.cast::<PromisePayload>();
            match PromiseCompletion::decode(crate::object::object_state(ptr)) {
                Some(PromiseCompletion::Pending) => pending_bits_i64(),
                Some(PromiseCompletion::Result) => {
                    let res_bits = (*payload).completion;
                    inc_ref_bits(_py, res_bits);
                    res_bits as i64
                }
                Some(PromiseCompletion::Exception) => {
                    let exc_bits = (*payload).completion;
                    let _ = molt_raise_attached_body(_py, exc_bits);
                    MoltObject::none().bits() as i64
                }
                None => MoltObject::none().bits() as i64,
            }
        })
    }
}

/// # Safety
/// - `future_bits` must be a valid pointer to a Molt promise future.
pub(crate) unsafe fn molt_promise_set_result_attached_body(
    _py: &crate::PyToken<'_>,
    future_bits: u64,
    result_bits: u64,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            if async_trace_enabled() || promise_trace_enabled() {
                eprintln!(
                    "molt async trace: promise_set_result_enter bits=0x{:x}",
                    future_bits
                );
            }
            let Some(task_ptr) = resolve_task_ptr(future_bits) else {
                if async_trace_enabled() || promise_trace_enabled() {
                    eprintln!("molt async trace: promise_set_result_fail reason=resolve");
                }
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "object is not awaitable");
            };
            if crate::object::object_poll_fn(task_ptr) != promise_poll_fn_addr() {
                if async_trace_enabled() || promise_trace_enabled() {
                    eprintln!(
                        "molt async trace: promise_set_result_fail reason=poll_fn poll=0x{:x}",
                        crate::object::object_poll_fn(task_ptr)
                    );
                }
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "object is not a promise");
            }
            if crate::object::object_state(task_ptr) != PromiseCompletion::Pending.word() {
                if async_trace_enabled() || promise_trace_enabled() {
                    eprintln!(
                        "molt async trace: promise_set_result_skip state={}",
                        crate::object::object_state(task_ptr)
                    );
                }
                return MoltObject::none().bits();
            }
            (*task_ptr.cast::<PromisePayload>()).completion = result_bits;
            inc_ref_bits(_py, result_bits);
            crate::object::object_set_state(task_ptr, PromiseCompletion::Result.word());
            if async_trace_enabled() || promise_trace_enabled() {
                eprintln!(
                    "molt async trace: promise_set_result task=0x{:x}",
                    task_ptr as usize
                );
            }
            let waiter_count = wake_await_waiters(_py, task_ptr);
            if async_trace_enabled() || promise_trace_enabled() {
                eprintln!(
                    "molt async trace: promise_wake task=0x{:x} waiters={}",
                    task_ptr as usize, waiter_count
                );
            }
            MoltObject::none().bits()
        })
    }
}

pub(crate) fn molt_async_sleep_attached_body(
    _py: &crate::PyToken<'_>,
    delay_bits: u64,
    result_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj_bits = molt_future_new_attached_body(
            _py,
            async_sleep_poll_fn_addr(),
            AsyncSleepPayload::BYTES as u64,
        );
        let Some(obj_ptr) = resolve_obj_ptr(obj_bits) else {
            return MoltObject::none().bits();
        };
        unsafe {
            obj_ptr
                .cast::<AsyncSleepPayload>()
                .write(AsyncSleepPayload {
                    delay_or_deadline: delay_bits,
                    result: result_bits,
                });
            inc_ref_bits(_py, delay_bits);
            inc_ref_bits(_py, result_bits);
        }
        obj_bits
    })
}

/// # Safety
/// - `obj_bits` must be a valid pointer if the runtime associates a future with it.
pub(crate) unsafe fn molt_async_sleep_poll_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let _obj_ptr = ptr_from_bits(obj_bits);
            if _obj_ptr.is_null() {
                return MoltObject::none().bits() as i64;
            }
            let task_ptr = current_task_ptr();
            if !task_ptr.is_null() && task_cancel_pending(task_ptr) {
                task_take_cancel_pending(task_ptr);
                return raise_cancelled_with_message::<i64>(_py, task_ptr);
            }
            let payload_bytes = crate::object::object_payload_size(_obj_ptr);
            let payload_ptr = _obj_ptr.cast::<AsyncSleepPayload>();
            let delay = AsyncSleepPayload::DELAY_OR_DEADLINE;
            if crate::object::object_state(_obj_ptr) == AsyncSleepPhase::Initial.word() {
                let delay_secs = if delay.fits(payload_bytes) {
                    let delay_bits = delay.address(payload_ptr).read();
                    let float_bits = molt_float_from_obj_attached_body(_py, delay_bits);
                    let _float_owner = obj_from_bits(float_bits)
                        .as_ptr()
                        .map(|pointer| crate::PtrDropGuard::new(_py, pointer));
                    if exception_pending(_py) {
                        return MoltObject::none().bits() as i64;
                    }
                    match crate::builtins::numbers::float_storage_value(_py, float_bits) {
                        Ok(Some(delay_secs)) => delay_secs,
                        Ok(None) => {
                            raise_exception::<()>(
                                _py,
                                BuiltinExc::SystemError,
                                "float conversion returned no float storage",
                            );
                            return MoltObject::none().bits() as i64;
                        }
                        Err(()) => return MoltObject::none().bits() as i64,
                    }
                } else {
                    0.0
                };
                let delay_secs = if delay_secs.is_finite() && delay_secs > 0.0 {
                    delay_secs
                } else {
                    0.0
                };
                let immediate = delay_secs <= 0.0;
                let displaced_delay = if delay.fits(payload_bytes) {
                    let deadline = if immediate {
                        ASYNC_SLEEP_YIELD_SENTINEL
                    } else {
                        crate::monotonic_now_secs(_py) + delay_secs
                    };
                    crate::object::payload_refs::exchange_owned(
                        _py,
                        _obj_ptr,
                        delay.byte_offset(),
                        MoltObject::from_float(deadline).bits(),
                    )
                } else {
                    MoltObject::none().bits()
                };
                // A delay finalizer may reenter this future. Publish both the
                // deadline and poll state before releasing its displaced owner.
                crate::object::object_set_state(_obj_ptr, AsyncSleepPhase::Registered.word());
                dec_ref_bits(_py, displaced_delay);
                if async_trace_enabled() || sleep_trace_enabled() {
                    eprintln!(
                        "molt async trace: async_sleep_init task=0x{:x} delay={} immediate={}",
                        task_ptr as usize, delay_secs, immediate
                    );
                }
                return pending_bits_i64();
            }

            if delay.fits(payload_bytes) {
                let deadline_obj = obj_from_bits(delay.address(payload_ptr).read());
                if let Some(deadline) = to_f64(deadline_obj)
                    && deadline.is_finite()
                    && deadline > 0.0
                    && crate::monotonic_now_secs(_py) < deadline
                {
                    return pending_bits_i64();
                }
            }

            let result_bits = if AsyncSleepPayload::RESULT.fits(payload_bytes) {
                AsyncSleepPayload::RESULT.address(payload_ptr).read()
            } else {
                MoltObject::none().bits()
            };
            inc_ref_bits(_py, result_bits);
            if async_trace_enabled() || sleep_trace_enabled() {
                eprintln!(
                    "molt async trace: async_sleep_ready task=0x{:x}",
                    task_ptr as usize
                );
            }
            result_bits as i64
        })
    }
}

/// # Safety
/// - `obj_bits` must be a valid pointer to a Molt future allocated with payload slots.
pub(crate) unsafe fn molt_anext_default_poll_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let _obj_ptr = ptr_from_bits(obj_bits);
            if _obj_ptr.is_null() {
                return MoltObject::none().bits() as i64;
            }
            let payload_bytes = crate::object::object_payload_size(_obj_ptr);
            if payload_bytes < AnextDefaultPayload::BYTES {
                return MoltObject::none().bits() as i64;
            }
            let payload = _obj_ptr.cast::<AnextDefaultPayload>();
            let raw_awaitable = (*payload).raw_awaitable;
            let default_bits = (*payload).default_value;
            if crate::object::object_state(_obj_ptr) == AnextDefaultPhase::Initial.word() {
                let await_bits = crate::molt_get_awaitable_attached_body(_py, raw_awaitable);
                if exception_pending(_py) {
                    // Conversion is not iteration: a StopAsyncIteration raised
                    // by __await__ must propagate, not select the default.
                    dec_ref_bits(_py, await_bits);
                    crate::object::payload_refs::clear_prefix::<{ AnextDefaultPayload::WORDS }>(
                        _py, _obj_ptr,
                    );
                    return MoltObject::none().bits() as i64;
                }
                (*payload).awaitable = await_bits;
                crate::object::object_set_state(_obj_ptr, AnextDefaultPhase::Awaiting.word());
            }
            let mut result = if exception_pending(_py) {
                MoltObject::none().bits() as i64
            } else {
                molt_future_poll_attached_body(_py, (*payload).awaitable)
            };
            if result == pending_bits_i64() && !exception_pending(_py) {
                return result;
            }
            if exception_pending(_py) {
                let exception = molt_exception_last_pending_attached_body(_py);
                if crate::builtins::exceptions::exception_matches_kind(
                    _py,
                    exception,
                    crate::BuiltinExc::StopAsyncIteration,
                ) {
                    molt_exception_clear_attached_body(_py);
                    dec_ref_bits(_py, result as u64);
                    inc_ref_bits(_py, default_bits);
                    result = default_bits as i64;
                }
                dec_ref_bits(_py, exception);
            }
            crate::object::payload_refs::clear_prefix::<{ AnextDefaultPayload::WORDS }>(
                _py, _obj_ptr,
            );
            result
        })
    }
}

/// # Safety
/// - `task_ptr` must be a valid Molt task pointer.
/// - `future_ptr` must be a valid Molt future pointer.
pub(crate) unsafe fn molt_sleep_register_attached_body(
    _py: &crate::PyToken<'_>,
    task_ptr: *mut u8,
    future_ptr: *mut u8,
) -> u64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            if task_ptr.is_null() || future_ptr.is_null() {
                return 0;
            }
            let header = header_from_obj_ptr(task_ptr);
            let flags = (*header).load_synchronized_flags();
            let is_block_on = (flags & HEADER_FLAG_BLOCK_ON) != 0;
            let is_spawned = (flags & HEADER_FLAG_SPAWN_RETAIN) != 0;
            if !is_block_on && !is_spawned {
                return 0;
            }
            let sleep_target = resolve_sleep_target(_py, future_ptr);
            if sleep_register_impl(_py, task_ptr, sleep_target) {
                1
            } else {
                0
            }
        })
    }
}

include!("../attached_exports_generated/async_rt/generators_async_future.rs");

#[cfg(test)]
mod sleep_payload_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static OWNER: AtomicU64 = AtomicU64::new(0);
    static CONVERSION_ERROR: AtomicU64 = AtomicU64::new(0);
    static CONVERSION_RESULT: AtomicU64 = AtomicU64::new(0);
    static RETIRED_PREFIX: AtomicU64 = AtomicU64::new(0);
    static FINALIZER_CALLS: AtomicU64 = AtomicU64::new(0);
    static OBSERVED_STATE: AtomicU64 = AtomicU64::new(0);
    static OBSERVED_SLOTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    static REENTRY_RESULT: AtomicU64 = AtomicU64::new(0);

    // RuntimeTestTransaction serializes these callbacks. Disarm their borrowed
    // pointers before releasing the transaction, including on a Rust assertion.
    struct CallbackScope;

    impl CallbackScope {
        fn new() -> Self {
            let scope = Self;
            scope.reset();
            scope
        }

        fn reset(&self) {
            OWNER.store(0, Ordering::Relaxed);
            CONVERSION_ERROR.store(0, Ordering::Relaxed);
            CONVERSION_RESULT.store(0, Ordering::Relaxed);
            RETIRED_PREFIX.store(0, Ordering::Relaxed);
            FINALIZER_CALLS.store(0, Ordering::Relaxed);
            OBSERVED_STATE.store(0, Ordering::Relaxed);
            for slot in &OBSERVED_SLOTS {
                slot.store(0, Ordering::Relaxed);
            }
            REENTRY_RESULT.store(0, Ordering::Relaxed);
        }
    }

    impl Drop for CallbackScope {
        fn drop(&mut self) {
            self.reset();
        }
    }

    extern "C" fn delay_float(__context: u64, _self: u64) -> u64 {
        let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

        let error = CONVERSION_ERROR.load(Ordering::Relaxed);
        if error != 0 {
            return crate::molt_exception_set_last_attached_body(__attached_py, error);
        }
        let result = CONVERSION_RESULT.load(Ordering::Relaxed);
        if result != 0 {
            return crate::with_attached_entry_nopanic!(__attached_py, py, {
                inc_ref_bits(py, result);
                result
            });
        }
        MoltObject::from_float(0.0).bits()
    }

    extern "C" fn delay_finalizer(__context: u64, _self: u64) -> u64 {
        let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

        crate::with_attached_entry_nopanic!(__attached_py, py, {
            // Consume the observation before any reentrant runtime call. The
            // callback records facts; assertions belong on the Rust test side
            // of the non-unwinding C ABI boundary.
            let owner = OWNER.swap(0, Ordering::Relaxed);
            if owner != 0 {
                let ptr = ptr_from_bits(owner);
                unsafe {
                    OBSERVED_STATE
                        .store(crate::object::object_state(ptr) as u64, Ordering::Relaxed);
                    let prefix = RETIRED_PREFIX.load(Ordering::Relaxed);
                    if prefix == 0 {
                        OBSERVED_SLOTS[0].store(*ptr.cast::<u64>(), Ordering::Relaxed);
                        // Reenter the same poll before replacing the deadline.
                        let result = molt_async_sleep_poll_attached_body(py, owner) as u64;
                        REENTRY_RESULT.store(result, Ordering::Relaxed);
                        dec_ref_bits(py, result);
                    } else {
                        for (offset, observed) in OBSERVED_SLOTS.iter().enumerate() {
                            observed.store(*ptr.cast::<u64>().add(offset), Ordering::Relaxed);
                        }
                    }
                    crate::object::payload_refs::store_borrowed(
                        py,
                        ptr,
                        0,
                        MoltObject::from_float(-2.0).bits(),
                    );
                }
                FINALIZER_CALLS.fetch_add(1, Ordering::Relaxed);
            }
            MoltObject::none().bits()
        })
    }

    fn delay_class(py: &PyToken<'_>) -> u64 {
        let name = dynamic_attr_name_bits(py, b"SleepPayloadDelay").unwrap();
        let class = crate::molt_class_new_attached_body(py, name);
        dec_ref_bits(py, name);
        crate::molt_class_set_base_attached_body(py, class, builtin_classes(py).object);
        for (name, address) in [
            (b"__float__".as_slice(), delay_float as *const ()),
            (b"__del__".as_slice(), delay_finalizer as *const ()),
        ] {
            let name = dynamic_attr_name_bits(py, name).unwrap();
            let function = crate::object::builders::alloc_test_function_obj(
                py,
                crate::provenance::abi::expose_function_address(address),
                1,
            );
            assert!(!function.is_null());
            unsafe { crate::object::layout::function_set_call_target_ptr(function, address) };
            let function = MoltObject::from_ptr(function).bits();
            crate::molt_set_attr_name_attached_body(py, class, name, function);
            dec_ref_bits(py, function);
            dec_ref_bits(py, name);
        }
        unsafe {
            crate::object::class_finish_definition(py, ptr_from_bits(class)).unwrap();
        }
        assert!(!exception_pending(py));
        class
    }

    fn delay_instance(py: &PyToken<'_>, class: u64) -> u64 {
        let size = unsafe {
            crate::object::layout::class_cached_layout_size(ptr_from_bits(class)).unwrap()
        };
        let instance = crate::object::builders::alloc_class_instance(py, size, class);
        assert!(!obj_from_bits(instance).is_none());
        unsafe { crate::object::gc::gc_publish_initialized(py, ptr_from_bits(instance)) };
        instance
    }

    fn owners(bits: u64) -> u64 {
        unsafe { (*header_from_obj_ptr(ptr_from_bits(bits))).ref_count_snapshot() as u64 }
    }

    #[test]
    fn payload_reference_sleep_conversion_releases_delay_and_heap_float_result_owners() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for delay in [
                MoltObject::from_ptr(crate::object::builders::alloc_string_nointern(py, b"0"))
                    .bits(),
                // The one float the heap still holds (HF-833): a NaN whose
                // payload overlaps the tag bits.
                crate::object::ops::float_result_bits(py, f64::from_bits(0x7ff9_0000_0000_0001)),
            ] {
                let before = owners(delay);
                assert_eq!(
                    before, 1,
                    "ownership regression requires a mortal allocation"
                );
                let future =
                    molt_async_sleep_attached_body(py, delay, MoltObject::from_int(41).bits());
                assert_eq!(owners(delay), before + 1);
                assert_eq!(
                    unsafe { molt_async_sleep_poll_attached_body(py, future) },
                    pending_bits_i64()
                );
                assert_eq!(owners(delay), before);
                assert_eq!(
                    unsafe { molt_async_sleep_poll_attached_body(py, future) } as u64,
                    MoltObject::from_int(41).bits()
                );
                dec_ref_bits(py, future);
                assert_eq!(owners(delay), before);
                dec_ref_bits(py, delay);
                assert!(!exception_pending(py));
            }
        });
    }

    #[test]
    fn sleep_conversion_reads_foreign_callback_float_and_retires_temporary_owner() {
        use molt_cpython_abi::abi_types::{PyFloat_Type, PyFloatObject};
        use molt_cpython_abi::api::{refcount::OwnedPyObject, typeobj};
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let native = OwnedPyObject::from_owned(typeobj::PyType_GenericAlloc(
                    &raw mut PyFloat_Type,
                    0,
                ));
                assert!(!native.as_ptr().is_null());
                assert!(
                    GLOBAL_BRIDGE
                        .molt_handle_for_pyobj(native.as_ptr())
                        .is_none()
                );
                (*native.as_ptr().cast::<PyFloatObject>()).ob_fval = 0.0;
                let result = GLOBAL_BRIDGE.molt_value_for_pyobj(native.as_ptr()).unwrap();
                let _result_owner = crate::PtrDropGuard::preserving(py, ptr_from_bits(result));
                assert_eq!(
                    crate::object::object_type_id(ptr_from_bits(result)),
                    crate::TYPE_ID_FOREIGN
                );
                let _callbacks = CallbackScope::new();
                CONVERSION_RESULT.store(result, Ordering::Relaxed);
                let class = delay_class(py);
                let _class_owner = crate::PtrDropGuard::preserving(py, ptr_from_bits(class));
                let delay = delay_instance(py, class);
                let _delay_owner = crate::PtrDropGuard::preserving(py, ptr_from_bits(delay));
                let future =
                    molt_async_sleep_attached_body(py, delay, MoltObject::from_int(41).bits());
                let _future_owner = crate::PtrDropGuard::preserving(py, ptr_from_bits(future));
                let native_refs = (*native.as_ptr()).refcount.get();
                let result_refs = owners(result);
                assert_eq!(
                    molt_async_sleep_poll_attached_body(py, future),
                    pending_bits_i64()
                );
                assert!(!exception_pending(py));
                assert_eq!(owners(result), result_refs);
                assert_eq!((*native.as_ptr()).refcount.get(), native_refs);
                assert_eq!(
                    molt_async_sleep_poll_attached_body(py, future) as u64,
                    MoltObject::from_int(41).bits()
                );
                assert!(!exception_pending(py));
            }
        });
    }

    #[test]
    fn payload_reference_sleep_conversion_preserves_exact_failure_and_unpublished_payload() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let _callbacks = CallbackScope::new();
            let class = delay_class(py);
            let delay = delay_instance(py, class);
            let future = molt_async_sleep_attached_body(py, delay, MoltObject::from_int(41).bits());
            let before = owners(delay);
            let raised =
                raise_exception::<u64>(py, BuiltinExc::ValueError, "delay conversion failed");
            dec_ref_bits(py, raised);
            let original =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
            crate::molt_exception_clear_attached_body(py);
            CONVERSION_ERROR.store(original, Ordering::Relaxed);
            let result = unsafe { molt_async_sleep_poll_attached_body(py, future) } as u64;
            assert!(obj_from_bits(result).is_none());
            let observed =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
            assert_eq!(observed, original);
            assert_eq!(owners(delay), before);
            unsafe {
                assert_eq!(crate::object::object_state(ptr_from_bits(future)), 0);
                assert_eq!(*ptr_from_bits(future).cast::<u64>(), delay);
            }
            CONVERSION_ERROR.store(0, Ordering::Relaxed);
            crate::molt_exception_clear_attached_body(py);
            for bits in [result, observed, original, future, delay, class] {
                dec_ref_bits(py, bits);
            }
            assert!(!exception_pending(py));
        });
    }

    #[test]
    fn payload_reference_sleep_publication_and_anext_retirement_precede_finalizer_reentry() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = delay_class(py);
            for retired_prefix in [0, 3] {
                let _callbacks = CallbackScope::new();
                RETIRED_PREFIX.store(retired_prefix, Ordering::Relaxed);
                let delay = delay_instance(py, class);
                let future = if retired_prefix == 0 {
                    molt_async_sleep_attached_body(py, delay, MoltObject::from_int(41).bits())
                } else {
                    let ready = molt_promise_new_attached_body(py);
                    assert!(!ptr_from_bits(ready).is_null());
                    unsafe {
                        molt_promise_set_result_attached_body(
                            py,
                            ready,
                            MoltObject::from_int(41).bits(),
                        )
                    };
                    assert!(!exception_pending(py));
                    let wrapper = molt_future_new_attached_body(
                        py,
                        anext_default_poll_fn_addr(),
                        (3 * std::mem::size_of::<u64>()) as u64,
                    );
                    let ptr = ptr_from_bits(wrapper);
                    assert!(!ptr.is_null());
                    unsafe {
                        crate::object::payload_refs::store_borrowed(py, ptr, 0, delay);
                        crate::object::payload_refs::store_borrowed(
                            py,
                            ptr,
                            std::mem::size_of::<u64>(),
                            MoltObject::from_int(99).bits(),
                        );
                        crate::object::payload_refs::store_owned(
                            py,
                            ptr,
                            2 * std::mem::size_of::<u64>(),
                            ready,
                        );
                        crate::object::object_set_state(ptr, 1);
                    }
                    wrapper
                };
                dec_ref_bits(py, delay);
                OWNER.store(future, Ordering::Relaxed);
                let result = unsafe {
                    if retired_prefix == 0 {
                        molt_async_sleep_poll_attached_body(py, future)
                    } else {
                        molt_anext_default_poll_attached_body(py, future)
                    }
                };
                assert_eq!(
                    result,
                    if retired_prefix == 0 {
                        pending_bits_i64()
                    } else {
                        MoltObject::from_int(41).bits() as i64
                    }
                );
                assert_eq!(FINALIZER_CALLS.load(Ordering::Relaxed), 1);
                assert_eq!(OBSERVED_STATE.load(Ordering::Relaxed), 1);
                if retired_prefix == 0 {
                    assert_eq!(
                        OBSERVED_SLOTS[0].load(Ordering::Relaxed),
                        MoltObject::from_float(ASYNC_SLEEP_YIELD_SENTINEL).bits()
                    );
                    assert_eq!(
                        REENTRY_RESULT.load(Ordering::Relaxed),
                        MoltObject::from_int(41).bits()
                    );
                } else {
                    for observed in &OBSERVED_SLOTS {
                        assert_eq!(observed.load(Ordering::Relaxed), MoltObject::none().bits());
                    }
                }
                assert_eq!(
                    unsafe { *ptr_from_bits(future).cast::<u64>() },
                    MoltObject::from_float(-2.0).bits()
                );
                OWNER.store(0, Ordering::Relaxed);
                dec_ref_bits(py, future);
                assert!(!exception_pending(py));
            }
            RETIRED_PREFIX.store(0, Ordering::Relaxed);
            dec_ref_bits(py, class);
        });
    }

    #[test]
    fn sleep_callback_observations_survive_bad_publication_and_disarm_after_unwind() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = delay_class(py);
            let delay = delay_instance(py, class);
            let future = molt_future_new_attached_body(
                py,
                anext_default_poll_fn_addr(),
                (3 * std::mem::size_of::<u64>()) as u64,
            );
            let ptr = ptr_from_bits(future);
            assert!(!ptr.is_null());
            let unexpected = MoltObject::from_int(73).bits();
            unsafe { crate::object::payload_refs::store_borrowed(py, ptr, 0, unexpected) };
            let failure = crate::test_support::catch_expected_unwind(|| {
                let _callbacks = CallbackScope::new();
                RETIRED_PREFIX.store(3, Ordering::Relaxed);
                OWNER.store(future, Ordering::Relaxed);
                let result = delay_finalizer(py.attached_context(), delay);
                dec_ref_bits(py, result);
                assert_eq!(OBSERVED_STATE.load(Ordering::Relaxed), 0);
                assert_eq!(OBSERVED_SLOTS[0].load(Ordering::Relaxed), unexpected);
                assert_eq!(OWNER.load(Ordering::Relaxed), 0);
                assert_eq!(FINALIZER_CALLS.load(Ordering::Relaxed), 1);
                // Leave both borrowed callback inputs armed when Rust unwinds.
                OWNER.store(future, Ordering::Relaxed);
                CONVERSION_ERROR.store(delay, Ordering::Relaxed);
                panic!("callback scope rollback control");
            });
            assert_eq!(
                failure
                    .expect_err("rollback control must unwind")
                    .downcast_ref::<&str>(),
                Some(&"callback scope rollback control")
            );
            assert_eq!(OWNER.load(Ordering::Relaxed), 0);
            assert_eq!(CONVERSION_ERROR.load(Ordering::Relaxed), 0);
            assert_eq!(RETIRED_PREFIX.load(Ordering::Relaxed), 0);
            for bits in [future, delay, class] {
                dec_ref_bits(py, bits);
            }
            assert_eq!(FINALIZER_CALLS.load(Ordering::Relaxed), 0);
            assert!(!exception_pending(py));
        });
    }
}
