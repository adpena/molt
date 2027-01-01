//! Concrete implementations of the `molt-lang-cpython-abi` `RuntimeHooks` vtable.
//!
//! Each hook acquires the GIL internally via `with_gil` — re-entrant and safe
//! whether called from within Molt's execution frame or from a bare C extension.

use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
mod contextvars;
mod extension_init;
#[cfg(test)]
pub(crate) use extension_init::with_test_module_publication;
mod gc_control;
mod inspection;
mod slice;
mod unicode;
#[cfg(all(feature = "cext_loader", not(target_arch = "wasm32")))]
pub(crate) use extension_init::execute_prepared_extension;
#[cfg(test)]
use extension_init::molt_cpython_abi_pyinit_module_to_bits;
pub use extension_init::molt_cpython_abi_run_static_extension_init;
#[cfg(test)]
pub(crate) use extension_init::molt_cpython_abi_run_static_extension_init_attached_body;
pub use extension_init::molt_native_forward_f32;
use extension_init::{hook_alloc_extension_module, hook_initialize_extension};

use std::sync::{Condvar, Mutex, Once};

use std::ffi::CStr;
use std::os::raw::c_int;
use std::ptr;

use molt_codegen_abi::{GilSuspensionToken, RetainedThreadDropToken, RuntimeExecutionToken};
use molt_cpython_abi::abi_types::{
    CGilState, MoltTypeTag, PyModuleDef, PyModuleDef_Type, PyObject, PyTypeObject,
};
#[cfg(test)]
use molt_cpython_abi::abi_types::{
    METH_FASTCALL, METH_KEYWORDS, METH_METHOD, METH_NOARGS, Py_ssize_t,
};
use molt_cpython_abi::api::cfunction::CFunctionConvention;
use molt_cpython_abi::api::errors::with_preserved_error;
use molt_cpython_abi::hooks::{AttributeAccess, AttributeMutation, DecodedHandleResult};
use molt_cpython_abi::{
    BorrowedHandleResult, EXCEPTION_SNAPSHOT_ARGS, EXCEPTION_SNAPSHOT_CAUSE,
    EXCEPTION_SNAPSHOT_CONTEXT, EXCEPTION_SNAPSHOT_DICT, EXCEPTION_SNAPSHOT_NOTES,
    EXCEPTION_SNAPSHOT_TRACEBACK, ExceptionSnapshot, MoltBufferView, OwnedHandleResult,
    RuntimeHooks,
};
use molt_obj_model::MoltObject;
use num_bigint::{BigInt, Sign};

use crate::builtins::containers::{dict_len, dict_next_entry, list_len, tuple_len};
use crate::builtins::numbers::{
    INT_BYTES_INVALID, bigint_from_bytes, bigint_from_f64_trunc, bigint_num_bits,
    bigint_ptr_from_bits, bigint_ref, int_bits_from_bigint, int_bits_from_i64, int_bits_from_i128,
    to_bigint,
};
#[cfg(test)]
use crate::concurrency::GilGuard;
use crate::concurrency::gil::with_gil;
use crate::concurrency::{GilReleaseGuard, RuntimeExecutionGuard, gil_owned_by_current_thread};
use crate::object::builders::{
    alloc_bytes, alloc_dict_with_pairs, alloc_list_filled, alloc_list_with_capacity,
    alloc_module_obj, alloc_string, alloc_tuple_uninitialized,
};
use crate::object::layout::{function_set_trampoline_ptr, module_dict_bits};
use crate::object::ops::{dict_get_in_place, dict_set_in_place};
use crate::object::type_ids::{
    TYPE_ID_BIGINT, TYPE_ID_BYTES, TYPE_ID_COMPLEX, TYPE_ID_DICT, TYPE_ID_FROZENSET, TYPE_ID_LIST,
    TYPE_ID_LIST_BOOL, TYPE_ID_LIST_INT, TYPE_ID_MODULE, TYPE_ID_SET, TYPE_ID_STRING,
    TYPE_ID_TUPLE,
};
use crate::object::{
    HEADER_FLAG_FUNC_VARIADIC_TRAMPOLINE, bytes_data, bytes_len, dec_ref_bits, header_from_obj_ptr,
    inc_ref_bits, object_type_id, string_bytes, string_len,
};

// ─── Hook implementations ─────────────────────────────────────────────────

#[cfg(test)]
mod gil_scope_tests;

struct AbiGilEnsureState {
    identity: u64,
    returned_state: CGilState,
    execution: RuntimeExecutionToken,
    suspension_depth: usize,
}

thread_local! {
    // These are ownership stacks, not cached execution facts. Explicit scopes
    // consume every entry; storage stays usable throughout late TLS callbacks.
    static ABI_GIL_ENSURE_STATE: std::mem::ManuallyDrop<std::cell::RefCell<Vec<AbiGilEnsureState>>> =
        const { std::mem::ManuallyDrop::new(std::cell::RefCell::new(Vec::new())) };
    static ABI_GIL_RELEASE_STATE: std::mem::ManuallyDrop<std::cell::RefCell<Vec<GilSuspensionToken>>> =
        const { std::mem::ManuallyDrop::new(std::cell::RefCell::new(Vec::new())) };
}

pub(crate) fn clear_abi_gil_tls_storage() {
    ABI_GIL_ENSURE_STATE.with(|slot| {
        let mut stack = slot.borrow_mut();
        if stack.is_empty() {
            *stack = Vec::new();
        }
    });
    ABI_GIL_RELEASE_STATE.with(|slot| {
        let mut stack = slot.borrow_mut();
        if stack.is_empty() {
            *stack = Vec::new();
        }
    });
}

#[inline]
fn owned_result_from_pending(bits: u64) -> OwnedHandleResult {
    with_gil(|py| {
        if crate::exception_pending(py) {
            // Every caller transfers an owned object result; failure sentinels
            // and inline values have no heap owner. A successful allocation may
            // coexist with a prior error. Retire that result without allowing
            // its finalizers to replace either raised-error channel.
            if MoltObject::from_bits(bits).is_ptr() {
                drop(crate::builtins::exceptions::ExceptionValue::adopt(py, bits));
            }
            OwnedHandleResult::error()
        } else {
            OwnedHandleResult::ok(bits)
        }
    })
}

fn gil_ensure_unit() -> CGilState {
    let returned_state = if gil_owned_by_current_thread() {
        CGilState::LOCKED
    } else {
        CGilState::UNLOCKED
    };
    ABI_GIL_ENSURE_STATE.with(|slot| slot.borrow_mut().reserve(1));
    let guard = RuntimeExecutionGuard::enter_foreign_callback();
    let suspension_depth = ABI_GIL_RELEASE_STATE.with(|slot| slot.borrow().len());
    let execution = guard.into_token();
    ABI_GIL_ENSURE_STATE.with(|slot| {
        slot.borrow_mut().push(AbiGilEnsureState {
            identity: crate::concurrency::execution::next_execution_identity(
                crate::state::execution_tls(),
            ),
            returned_state,
            execution,
            suspension_depth,
        })
    });
    returned_state
}

fn gil_leave_unit(release_state: CGilState) {
    assert!(
        gil_owned_by_current_thread(),
        "PyGILState_Release requires live GIL custody"
    );
    let suspension_depth = ABI_GIL_RELEASE_STATE.with(|slot| slot.borrow().len());
    let state = ABI_GIL_ENSURE_STATE.with(|slot| {
        let mut stack = slot.borrow_mut();
        let state = stack
            .last()
            .expect("PyGILState_Release without matching Ensure");
        assert_eq!(
            release_state, state.returned_state,
            "PyGILState_Release state does not match its Ensure"
        );
        assert_eq!(
            suspension_depth, state.suspension_depth,
            "PyGILState_Release crossed an unclosed SaveThread scope"
        );
        stack.pop().unwrap()
    });
    // SAFETY: this exact same-thread scope transfers and consumes one guard.
    drop(unsafe { RuntimeExecutionGuard::from_token(state.execution) });
}

fn gil_save_thread() {
    assert!(
        gil_owned_by_current_thread(),
        "PyEval_SaveThread requires current-thread GIL custody"
    );
    ABI_GIL_RELEASE_STATE.with(|slot| slot.borrow_mut().reserve(1));
    let suspension = GilReleaseGuard::suspend().into_token();
    ABI_GIL_RELEASE_STATE.with(|slot| slot.borrow_mut().push(suspension));
}

fn gil_restore_thread() {
    let suspension = ABI_GIL_RELEASE_STATE.with(|slot| {
        *slot
            .borrow()
            .last()
            .expect("PyEval_RestoreThread without matching PyEval_SaveThread")
    });
    // Validate and restore before consuming bridge bookkeeping, so a refused
    // restore cannot lose the dormant owner's matching suspension identity.
    drop(unsafe { GilReleaseGuard::from_token(suspension) });
    ABI_GIL_RELEASE_STATE.with(|slot| {
        assert_eq!(slot.borrow_mut().pop(), Some(suspension));
    });
}

unsafe extern "C" fn hook_gil_ensure() -> CGilState {
    let state = gil_ensure_unit();
    if !expose_cpython_types() {
        // Like Py_Initialize, Ensure cannot report allocation failure. Never
        // return foreign control with a partially prepared exported type.
        unsafe {
            molt_cpython_abi::api::memory::Py_FatalError(
                c"Molt C type readiness failed during PyGILState_Ensure".as_ptr(),
            )
        }
    }
    state
}

unsafe extern "C" fn hook_gil_leave(state: CGilState) {
    gil_leave_unit(state);
}

unsafe extern "C" fn hook_gil_release() {
    gil_save_thread();
}

unsafe extern "C" fn hook_gil_restore() {
    gil_restore_thread();
}

unsafe extern "C" fn hook_gil_check() -> c_int {
    c_int::from(gil_owned_by_current_thread())
}

unsafe extern "C" fn hook_operation_enter() -> u64 {
    RuntimeExecutionGuard::enter().into_token().into_abi()
}

unsafe extern "C" fn hook_operation_leave(token: u64) {
    // The internal operation returns its exact custody, without the worker
    // cleanup required when an embedding PyGILState boundary ends.
    drop(unsafe { RuntimeExecutionGuard::from_abi(token) });
}

unsafe extern "C" fn hook_foreign_execution_capture()
-> molt_cpython_abi::hooks::ForeignExecutionSnapshot {
    use molt_cpython_abi::hooks::{ForeignExecutionDomain, ForeignExecutionSnapshot};
    let tls = crate::state::execution_tls();
    let Some(state) = crate::state::runtime_state::runtime_state_for_gil_in(tls) else {
        return ForeignExecutionSnapshot::UNAVAILABLE;
    };
    #[cfg(not(target_arch = "wasm32"))]
    if tls.gil_depth.get() == 0 {
        return ForeignExecutionSnapshot::UNAVAILABLE;
    }
    // The current C record is authoritative for execution, including a
    // teardown phase borrowing its retained owner. The ordinary runtime
    // attachment-unit flag records ownership, not whether that C record is
    // current; a destruction phase intentionally owns no ordinary unit.
    let thread_state = unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() };
    if thread_state.is_null() {
        return ForeignExecutionSnapshot::UNAVAILABLE;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let suspension = tls.native_gil.suspension_token();
    #[cfg(target_arch = "wasm32")]
    let suspension = GilSuspensionToken::Logical;
    ForeignExecutionSnapshot {
        domain: ForeignExecutionDomain::AttachedRuntime,
        thread_record: std::ptr::from_ref(tls) as u64,
        runtime_identity: state.identity() as u64,
        thread_state: thread_state as u64,
        suspension: suspension.encode(),
        compiled_scope: tls.compiled_scope_top.get(),
        compiled_depth: tls.compiled_depth.get(),
        persistent_owner: tls.persistent_execution_owner.get(),
        public_depth: tls.public_gil_depth.get(),
        public_owns_persistent: tls.public_gil_owns_persistent.get(),
        gil_depth: tls.gil_depth.get(),
        lease_depth: tls.lease_depth.get(),
        shutdown_depth: tls.shutdown_drain_depth.get(),
        cext_depth: tls.cext_execution_depth.get(),
        ensure_scope: ABI_GIL_ENSURE_STATE
            .with(|slot| slot.borrow().last().map_or(0, |state| state.identity)),
        saved_scope: ABI_GIL_RELEASE_STATE.with(|slot| {
            slot.borrow()
                .last()
                .copied()
                .unwrap_or(GilSuspensionToken::Logical)
                .encode()
        }),
    }
}
unsafe extern "C" fn hook_foreign_execution_validate(
    expected: molt_cpython_abi::hooks::ForeignExecutionSnapshot,
) -> i32 {
    let current = unsafe { hook_foreign_execution_capture() };
    i32::from(
        expected.domain == molt_cpython_abi::hooks::ForeignExecutionDomain::AttachedRuntime
            && current == expected,
    )
}

unsafe extern "C" fn hook_runtime_is_initialized() -> c_int {
    c_int::from(crate::state::runtime_state::runtime_is_initialized())
}

unsafe extern "C" fn hook_thread_state_drop_enter(runtime_owner: u64) -> u64 {
    crate::concurrency::execution::enter_retained_thread_state_drop(runtime_owner)
        .map_or(0, RetainedThreadDropToken::into_abi)
}

unsafe extern "C" fn hook_thread_state_drop_cleanup() -> c_int {
    crate::with_gil_entry_nopanic!(py, {
        c_int::from(crate::state::clear_worker_thread_state(py))
    })
}

unsafe extern "C" fn hook_thread_state_drop_leave(token: u64) {
    let token = RetainedThreadDropToken::from_abi(token)
        .expect("invalid retained thread-state drop custody");
    unsafe { crate::concurrency::execution::leave_retained_thread_state_drop(token) };
}

unsafe extern "C" fn hook_attached_runtime_context() -> u32 {
    use molt_cpython_abi::hooks::AttachedRuntimeContextKind;

    let attached = unsafe { hook_attached_execution_context() };
    if attached == AttachedRuntimeContextKind::Detached as u32 {
        return attached;
    }
    // An attached isolate on the process-main thread does not own the
    // process-static C pending-call ring. The lifecycle remains the owner.
    if !crate::state::runtime_state::runtime_state_for_gil()
        .is_some_and(crate::state::runtime_state::owns_process_cpython_state)
    {
        return AttachedRuntimeContextKind::Detached as u32;
    }
    attached
}

unsafe fn hook_attached_execution_context() -> u32 {
    use molt_cpython_abi::hooks::AttachedRuntimeContextKind;

    if !crate::state::runtime_state::runtime_is_initialized() {
        return AttachedRuntimeContextKind::Detached as u32;
    }
    #[cfg(target_arch = "wasm32")]
    {
        if crate::concurrency::execution::current_thread_has_runtime_execution_custody() {
            AttachedRuntimeContextKind::WasmSingleThread as u32
        } else {
            AttachedRuntimeContextKind::Detached as u32
        }
    }
    #[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
    {
        if unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() }.is_null() {
            AttachedRuntimeContextKind::Detached as u32
        } else {
            AttachedRuntimeContextKind::NativeFreeThreaded as u32
        }
    }
    #[cfg(all(not(target_arch = "wasm32"), not(feature = "free-threaded")))]
    {
        if !unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() }.is_null() {
            AttachedRuntimeContextKind::NativeGil as u32
        } else {
            AttachedRuntimeContextKind::Detached as u32
        }
    }
}

unsafe extern "C" fn hook_check_signals() -> c_int {
    with_gil(crate::builtins::signal_ext::signal_check_signals)
}

unsafe extern "C" fn hook_set_interrupt(signum: c_int) -> c_int {
    // Async-signal-safe: no GIL, TLS, lock, or allocation on this lane.
    crate::builtins::signal_ext::signal_set_interrupt(i64::from(signum))
}

unsafe extern "C" fn hook_set_async_exc(
    thread_id: u64,
    exception_bits: u64,
    present: bool,
) -> c_int {
    with_gil(|py| {
        let Some(thread) = crate::runtime_state(py).thread_states.find(thread_id) else {
            return 0;
        };
        // The slot owns a reference; CPython's `Py_XNewRef(exc)`.
        let exception = present.then(|| {
            crate::inc_ref_bits(py, exception_bits);
            exception_bits
        });
        if let Some(replaced) = thread.set_async_exception(exception) {
            crate::dec_ref_bits(py, replaced);
        }
        1
    })
}

unsafe extern "C" fn hook_interrupt_occurred() -> c_int {
    with_gil(|py| c_int::from(crate::builtins::signal_ext::signal_interrupt_occurred(py)))
}

unsafe extern "C" fn hook_notify_pending_calls() {
    crate::builtins::signal_ext::notify_pending_calls();
}

unsafe extern "C" fn hook_pending_call_error(reason: u32) {
    use molt_cpython_abi::hooks::PendingCallErrorKind;

    if with_gil(crate::exception_pending) {
        drop(molt_cpython_abi::api::errors::take_current_error());
        return;
    }
    if transfer_pending_cpython_exception() {
        return;
    }
    let message = PendingCallErrorKind::from_abi(reason)
        .map(|kind| {
            kind.message()
                .to_str()
                .expect("static UTF-8 pending-call error")
        })
        .unwrap_or("invalid pending-call failure reason");
    with_gil(|_py| {
        let _ = crate::builtins::exceptions::raise_exception::<u64>(
            _py,
            BuiltinExc::SystemError,
            message,
        );
    });
}

unsafe extern "C" fn hook_alloc_str(data: *const u8, len: usize) -> u64 {
    if data.is_null() {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    with_gil(|_py| {
        let ptr = alloc_string(_py, bytes);
        if ptr.is_null() {
            0
        } else {
            // NaN-box the heap pointer so the bridge round-trip via
            // PyObject* -> trailing-bits read recovers a value the runtime's
            // `obj.as_ptr()` recognises as a heap pointer (see
            // `MoltObject::from_ptr` for the canonical encoding).
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

unsafe extern "C" fn hook_alloc_bytes(data: *const u8, len: usize) -> u64 {
    with_gil(|_py| {
        let ptr = if len == 0 {
            alloc_bytes(_py, &[])
        } else if data.is_null() {
            use crate::object::builders::{InlineBytesKind, alloc_inline_bytes_with_len};
            let ptr = alloc_inline_bytes_with_len(_py, len, InlineBytesKind::Bytes);
            if !ptr.is_null() {
                unsafe { bytes_data(ptr).cast_mut().write_bytes(0, len) };
            }
            ptr
        } else if len == 1 {
            crate::object::builders::canonical_bytes_character(_py, unsafe { *data })
        } else {
            alloc_bytes(_py, unsafe { std::slice::from_raw_parts(data, len) })
        };
        if ptr.is_null() {
            0
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

unsafe extern "C" fn hook_alloc_bytearray(data: *const u8, len: usize) -> u64 {
    with_gil(|py| {
        if len >= isize::MAX as usize {
            crate::builtins::exceptions::record_memory_error_without_allocation(py);
            return 0;
        }
        let ptr = if data.is_null() {
            crate::object::builders::alloc_bytearray_with_len(py, len)
        } else {
            crate::object::builders::alloc_bytearray(py, unsafe {
                std::slice::from_raw_parts(data, len)
            })
        };
        if ptr.is_null() {
            0
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

unsafe extern "C" fn hook_numeric_identity_new(bits: u64) -> OwnedHandleResult {
    with_gil(|py| {
        let value = MoltObject::from_bits(bits);
        let result = if let Some(integer) = value.as_int() {
            crate::builtins::numbers::bigint_bits(py, BigInt::from(integer))
        } else if let Some(float) = value.as_float() {
            crate::object::ops::alloc_heap_float(py, float)
        } else {
            return OwnedHandleResult::error();
        };
        if MoltObject::from_bits(result).is_ptr() {
            OwnedHandleResult::ok(result)
        } else {
            OwnedHandleResult::error()
        }
    })
}

unsafe extern "C" fn hook_scalar_payload_borrowed(
    bits: u64,
    kind: MoltTypeTag,
) -> BorrowedHandleResult {
    use crate::object::class_layout::{ScalarValueKind, scalar_value_bits};
    let kind = match kind {
        MoltTypeTag::Int => ScalarValueKind::Int,
        MoltTypeTag::Float => ScalarValueKind::Float,
        // Complex subclasses retain native complex storage, with no intrinsic word.
        MoltTypeTag::Complex => return BorrowedHandleResult::missing(),
        _ => {
            with_gil(|py| {
                crate::raise_exception::<()>(
                    py,
                    BuiltinExc::SystemError,
                    "invalid scalar payload kind",
                );
            });
            return BorrowedHandleResult::error();
        }
    };
    // The ABI observer admitted the receiver, which the caller holds for this
    // callback-free read. The sealed layout row, not the semantic class name, owns the field.
    let Some(payload) = scalar_value_bits(MoltObject::from_bits(bits), kind) else {
        return BorrowedHandleResult::missing();
    };
    let value = MoltObject::from_bits(payload);
    let valid = match kind {
        ScalarValueKind::Int => {
            value.as_int().is_some()
                || value
                    .as_ptr()
                    .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_BIGINT })
        }
        ScalarValueKind::Float => {
            value.as_float().is_some()
                || value
                    .as_ptr()
                    .is_some_and(|ptr| unsafe { object_type_id(ptr) == crate::TYPE_ID_FLOAT })
        }
    };
    if !valid {
        with_gil(|py| {
            crate::raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "invalid managed scalar payload",
            );
        });
        return BorrowedHandleResult::error();
    }
    BorrowedHandleResult::ok(payload)
}

unsafe extern "C" fn hook_float_payload(bits: u64, out: *mut f64) -> c_int {
    let Some(ptr) = MoltObject::from_bits(bits).as_ptr() else {
        return -1;
    };
    if out.is_null() || unsafe { object_type_id(ptr) } != crate::TYPE_ID_FLOAT {
        return -1;
    }
    unsafe { out.write(crate::object::ops::heap_float_value(ptr)) };
    0
}

// Integer constructors return boxed None on allocation failure internally.
// The ABI hook contract uses raw zero: no valid integer has those value bits.
// Translate the producer's sentinel once, without inspecting an incoming error.
#[inline]
fn integer_allocation_result(bits: u64) -> u64 {
    if MoltObject::from_bits(bits).is_none() {
        0
    } else {
        bits
    }
}

unsafe extern "C" fn hook_int_from_i64(value: i64) -> u64 {
    with_gil(|_py| integer_allocation_result(int_bits_from_i64(_py, value)))
}

unsafe extern "C" fn hook_int_from_u64(value: u64) -> u64 {
    with_gil(|_py| integer_allocation_result(int_bits_from_i128(_py, value as i128)))
}

unsafe extern "C" fn hook_int_from_bytes(
    data: *const u8,
    len: usize,
    little_endian: c_int,
    signed: c_int,
) -> u64 {
    #[cfg(all(
        feature = "l7-attestation-probe",
        not(target_arch = "wasm32"),
        not(miri)
    ))]
    crate::attestation_probe::record_numeric_hook();
    if data.is_null() && len != 0 {
        return 0;
    }
    let bytes = if len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    let value = bigint_from_bytes(bytes, little_endian != 0, signed != 0);
    with_gil(|_py| integer_allocation_result(int_bits_from_bigint(_py, value)))
}

unsafe extern "C" fn hook_int_from_digits(
    digits: *const u8,
    len: usize,
    base: u32,
    negative: c_int,
) -> u64 {
    #[cfg(all(
        feature = "l7-attestation-probe",
        not(target_arch = "wasm32"),
        not(miri)
    ))]
    crate::attestation_probe::record_numeric_hook();
    if digits.is_null() && len != 0 || !(2..=36).contains(&base) {
        return 0;
    }
    let digits = if len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(digits, len) }
    };
    let sign = if negative != 0 {
        Sign::Minus
    } else {
        Sign::Plus
    };
    let Some(value) = BigInt::from_radix_be(sign, digits, base) else {
        return 0;
    };
    with_gil(|_py| integer_allocation_result(int_bits_from_bigint(_py, value)))
}

unsafe extern "C" fn hook_int_from_f64_trunc(value: f64) -> u64 {
    if !value.is_finite() {
        return 0;
    }
    with_gil(|_py| {
        integer_allocation_result(int_bits_from_bigint(_py, bigint_from_f64_trunc(value)))
    })
}

unsafe extern "C" fn hook_int_sign(bits: u64) -> c_int {
    with_gil(|_py| {
        let obj = MoltObject::from_bits(bits);
        if let Some(value) = obj.as_int() {
            return value.signum() as c_int;
        }
        if let Some(value) = obj.as_bool() {
            return value as c_int;
        }
        bigint_ptr_from_bits(bits)
            .map(|ptr| unsafe { bigint_ref(ptr) }.sign())
            .map_or(0, |sign| match sign {
                Sign::Minus => -1,
                Sign::NoSign => 0,
                Sign::Plus => 1,
            })
    })
}

unsafe extern "C" fn hook_int_to_bytes(
    bits: u64,
    data: *mut u8,
    len: usize,
    little_endian: c_int,
    signed: c_int,
) -> c_int {
    #[cfg(all(
        feature = "l7-attestation-probe",
        not(target_arch = "wasm32"),
        not(miri)
    ))]
    crate::attestation_probe::record_numeric_hook();
    if len > isize::MAX as usize || data.is_null() && len != 0 {
        return INT_BYTES_INVALID;
    }
    with_gil(|_py| {
        let out = if len == 0 {
            &mut [][..]
        } else {
            unsafe { std::slice::from_raw_parts_mut(data, len) }
        };
        let Some(payload) = crate::builtins::numbers::index_integral_payload_bits(bits) else {
            return INT_BYTES_INVALID;
        };
        crate::builtins::numbers::integral_payload_to_bytes(
            payload,
            out,
            little_endian != 0,
            signed != 0,
            // Physical C-API layout projection belongs to the published 3.12
            // ABI, independently of the compiled Python target version.
            crate::builtins::numbers::EmptySignedBytes::AllowMinusOne,
        )
    })
}

unsafe extern "C" fn hook_int_num_bits(bits: u64, out: *mut usize) -> c_int {
    #[cfg(all(
        feature = "l7-attestation-probe",
        not(target_arch = "wasm32"),
        not(miri)
    ))]
    crate::attestation_probe::record_numeric_hook();
    if out.is_null() {
        return -1;
    }
    with_gil(|_py| {
        let inline;
        let value = if let Some(ptr) = bigint_ptr_from_bits(bits) {
            unsafe { bigint_ref(ptr) }
        } else {
            let Some(value) = to_bigint(MoltObject::from_bits(bits)) else {
                return -1;
            };
            inline = value;
            &inline
        };
        let Some(num_bits) = bigint_num_bits(value) else {
            return -1;
        };
        unsafe { *out = num_bits };
        0
    })
}

unsafe extern "C" fn hook_int_max_str_digits() -> usize {
    with_gil(crate::builtins::sys_ext::current_int_max_str_digits)
}

unsafe extern "C" fn hook_alloc_list() -> u64 {
    with_gil(|_py| {
        let ptr = alloc_list_with_capacity(_py, &[], 8);
        if ptr.is_null() {
            0
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

unsafe extern "C" fn hook_alloc_list_presized(len: usize) -> u64 {
    with_gil(|_py| {
        let ptr = alloc_list_filled(_py, len, MoltObject::none());
        if ptr.is_null() {
            0
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

#[inline]
fn is_list_type_id(type_id: u32) -> bool {
    matches!(type_id, TYPE_ID_LIST | TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL)
}

unsafe fn list_item_bits(ptr: *mut u8, i: usize) -> Option<u64> {
    match unsafe { object_type_id(ptr) } {
        TYPE_ID_LIST => unsafe { crate::object::seq_access::item(ptr, i) },
        TYPE_ID_LIST_INT => unsafe { crate::object::layout::list_int_vec_ref(ptr) }
            .as_slice()
            .get(i)
            .copied()
            .map(|value| MoltObject::from_int(value).bits()),
        TYPE_ID_LIST_BOOL => unsafe { crate::object::layout::list_bool_vec_ref(ptr) }
            .as_slice()
            .get(i)
            .copied()
            .map(|value| MoltObject::from_bool(value != 0).bits()),
        _ => None,
    }
}

unsafe extern "C" fn hook_list_append(
    list_bits: u64,
    item_bits: u64,
    item_ptr: *mut molt_cpython_abi::abi_types::PyObject,
) -> i32 {
    // Keep representation selection, promotion, allocation accounting, and
    // element refcounting in the runtime's single list-append authority.
    crate::with_gil_entry_nopanic!(py, {
        if crate::object::ops_list::list_append(py, list_bits, item_bits, item_ptr) {
            0
        } else {
            -1
        }
    })
}

unsafe extern "C" fn hook_list_reserve_additional(list_bits: u64, additional: usize) -> i32 {
    with_gil(|py| {
        let Some(ptr) = MoltObject::from_bits(list_bits).as_ptr() else {
            crate::raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "list capacity receiver is not a list",
            );
            return -1;
        };
        if !is_list_type_id(unsafe { object_type_id(ptr) }) {
            crate::raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "list capacity receiver is not a list",
            );
            return -1;
        }
        unsafe { crate::object::ops_list::promote_specialized_list_to_list(py, ptr) };
        if unsafe { object_type_id(ptr) } != TYPE_ID_LIST {
            return -1;
        }
        if unsafe { crate::object::list_mutation::reserve_additional(py, ptr, additional) } {
            0
        } else {
            -1
        }
    })
}

unsafe extern "C" fn hook_list_len(bits: u64) -> usize {
    let obj = MoltObject::from_bits(bits);
    let ptr = match obj.as_ptr() {
        Some(p) => p,
        None => return 0,
    };
    if !is_list_type_id(unsafe { object_type_id(ptr) }) {
        return 0;
    }
    unsafe { list_len(ptr) }
}

unsafe extern "C" fn hook_list_item(bits: u64, i: usize) -> BorrowedHandleResult {
    let obj = MoltObject::from_bits(bits);
    let ptr = match obj.as_ptr() {
        Some(p) => p,
        None => return BorrowedHandleResult::missing(),
    };
    unsafe { list_item_bits(ptr, i) }
        .map(BorrowedHandleResult::ok)
        .unwrap_or_else(BorrowedHandleResult::missing)
}

/// Indexed list store backing `PyList_SetItem`/`PyList_SET_ITEM`. Writes the
/// previous occupant's bits into `*out_old` (so the ABI can release the CPython
/// stolen-ref / `Py_SETREF` old reference) and returns 1 on success, 0 when `i`
/// is out of range or the object is not a list. O(1), allocation-free.
unsafe extern "C" fn hook_list_set(list_bits: u64, i: usize, val_bits: u64) -> OwnedHandleResult {
    let obj = MoltObject::from_bits(list_bits);
    let ptr = match obj.as_ptr() {
        Some(p) => p,
        None => return OwnedHandleResult::error(),
    };
    with_gil(|_py| {
        if !is_list_type_id(unsafe { object_type_id(ptr) }) {
            return OwnedHandleResult::error();
        }
        unsafe { crate::object::ops_list::promote_specialized_list_to_list(_py, ptr) };
        if unsafe { object_type_id(ptr) } != TYPE_ID_LIST {
            return OwnedHandleResult::error();
        }
        unsafe {
            crate::object::list_mutation::replace_one_transferring_displaced(_py, ptr, i, val_bits)
        }
        .map(OwnedHandleResult::ok)
        .unwrap_or_else(OwnedHandleResult::error)
    })
}

/// Insert before (clamped) index `where_` — routes to the runtime `PyList_Insert`
/// (`ins1`) authority so the shift semantics are the single source of truth.
unsafe extern "C" fn hook_list_insert(
    list_bits: u64,
    where_: isize,
    item_bits: u64,
    item_ptr: *mut molt_cpython_abi::abi_types::PyObject,
) -> i32 {
    let Some(ptr) = MoltObject::from_bits(list_bits).as_ptr() else {
        return -1;
    };
    with_gil(|py| {
        if !is_list_type_id(unsafe { object_type_id(ptr) }) {
            return -1;
        }
        unsafe { crate::object::ops_list::promote_specialized_list_to_list(py, ptr) };
        if unsafe {
            crate::object::ops_list::insert_at_native_index_with_projection(
                py,
                ptr,
                where_ as i64,
                item_bits,
                item_ptr,
            )
        } {
            0
        } else {
            -1
        }
    })
}

/// Sort in place — routes to the runtime `PyList_Sort` (comparison authority).
unsafe extern "C" fn hook_list_sort(list_bits: u64) -> i32 {
    crate::c_api::PyList_Sort(list_bits)
}

/// Reverse in place — routes to the runtime `PyList_Reverse` authority.
unsafe extern "C" fn hook_list_reverse(list_bits: u64) -> i32 {
    crate::c_api::PyList_Reverse(list_bits)
}

/// Replace `list[ilow:ihigh]` with the elements of `itemlist_bits` (a list/tuple,
/// or 0 to delete the slice), growing/shrinking the backing vector via
/// `Vec::splice`. The replacement is cloned before the mutable borrow so a
/// self-slice (`a[i:j] = a`) is safe. Replacement iteration and callbacks have
/// already completed before the caller snapshots the destination storage.
unsafe extern "C" fn hook_list_set_slice(
    list_bits: u64,
    ilow: isize,
    ihigh: isize,
    replacement: *const u64,
    replacement_len: usize,
    future_pointers: *const *mut molt_cpython_abi::abi_types::PyObject,
    future_len: usize,
) -> i32 {
    let ptr = match MoltObject::from_bits(list_bits).as_ptr() {
        Some(p) => p,
        None => return -1,
    };
    with_gil(|_py| {
        if !is_list_type_id(unsafe { object_type_id(ptr) }) {
            return -1;
        }
        let replacement = if replacement_len == 0 {
            &[][..]
        } else if replacement.is_null() {
            let _ = crate::raise_exception::<u64>(
                _py,
                BuiltinExc::SystemError,
                "NULL list slice replacement",
            );
            return -1;
        } else {
            unsafe { std::slice::from_raw_parts(replacement, replacement_len) }
        };
        unsafe { crate::object::ops_list::promote_specialized_list_to_list(_py, ptr) };
        if unsafe { object_type_id(ptr) } != TYPE_ID_LIST {
            return -1;
        }
        let n = unsafe { list_len(ptr) } as isize;
        let low = ilow.clamp(0, n) as usize;
        let high = ihigh.clamp(low as isize, n) as usize;
        let exact_projection = if future_pointers.is_null() {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts(future_pointers, future_len) })
        };
        if unsafe {
            crate::object::list_mutation::replace_range_with_projection(
                _py,
                ptr,
                low,
                high,
                replacement,
                exact_projection,
            )
        } {
            0
        } else {
            -1
        }
    })
}

unsafe extern "C" fn hook_list_mutate_indices(
    bits: u64,
    indices: *const usize,
    count: usize,
    replacement: *const u64,
    future: *const *mut molt_cpython_abi::abi_types::PyObject,
    future_len: usize,
) -> i32 {
    with_gil(|py| unsafe {
        let Some(ptr) = MoltObject::from_bits(bits).as_ptr() else {
            return -1;
        };
        if !is_list_type_id(object_type_id(ptr))
            || (count != 0 && indices.is_null())
            || future.is_null()
        {
            return -1;
        }
        crate::object::ops_list::promote_specialized_list_to_list(py, ptr);
        if object_type_id(ptr) != TYPE_ID_LIST {
            return -1;
        }
        let indices = if count == 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts(indices, count)
        };
        let future = std::slice::from_raw_parts(future, future_len);
        let changed = if replacement.is_null() {
            crate::object::list_mutation::remove_indices_with_projection(
                py,
                ptr,
                indices,
                Some(future),
            )
        } else {
            let items = std::slice::from_raw_parts(replacement, count);
            crate::object::list_mutation::replace_indices_with_projection(
                py,
                ptr,
                indices,
                items,
                Some(future),
            )
        };
        if changed { 0 } else { -1 }
    })
}

unsafe extern "C" fn hook_alloc_tuple(n: usize) -> u64 {
    with_gil(|_py| {
        let ptr = alloc_tuple_uninitialized(_py, n);
        if ptr.is_null() {
            0
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

unsafe extern "C" fn hook_tuple_set(
    bits: u64,
    i: usize,
    val_bits: u64,
    exact_pointer: *mut PyObject,
) -> OwnedHandleResult {
    let obj = MoltObject::from_bits(bits);
    let ptr = match obj.as_ptr() {
        Some(p) => p,
        None => return OwnedHandleResult::error(),
    };
    if unsafe { object_type_id(ptr) } != TYPE_ID_TUPLE {
        return OwnedHandleResult::error();
    }
    with_gil(|_py| {
        let val_bits = if exact_pointer.is_null() {
            crate::missing_bits(_py)
        } else {
            val_bits
        };
        match unsafe {
            if i < tuple_len(ptr) {
                crate::object::seq_access::replace_capi_item(_py, ptr, i, val_bits)
            } else {
                crate::builtins::structseq::replace_hidden_item(_py, ptr, i, val_bits)
            }
        } {
            Some(old_bits) if old_bits == crate::missing_bits(_py) => OwnedHandleResult::missing(),
            Some(old_bits) => OwnedHandleResult::ok(old_bits),
            None => OwnedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_tuple_len(bits: u64) -> usize {
    let obj = MoltObject::from_bits(bits);
    let ptr = match obj.as_ptr() {
        Some(p) => p,
        None => return 0,
    };
    if unsafe { object_type_id(ptr) } != TYPE_ID_TUPLE {
        return 0;
    }
    unsafe { tuple_len(ptr) }
}

unsafe extern "C" fn hook_tuple_hidden_len(bits: u64) -> usize {
    let Some(ptr) = MoltObject::from_bits(bits).as_ptr() else {
        return 0;
    };
    if unsafe { object_type_id(ptr) } != TYPE_ID_TUPLE {
        return 0;
    }
    with_gil(|py| unsafe { crate::builtins::structseq::hidden_len(py, ptr) })
}

unsafe extern "C" fn hook_tuple_hash_snapshot(bits: u64) -> molt_cpython_abi::abi_types::Py_hash_t {
    let Some(ptr) = MoltObject::from_bits(bits).as_ptr() else {
        return molt_cpython_abi::abi_types::C_SEQUENCE_HASH_UNSET;
    };
    debug_assert_eq!(unsafe { object_type_id(ptr) }, TYPE_ID_TUPLE);
    crate::object::ops_hash::tuple_cached_hash(ptr) as molt_cpython_abi::abi_types::Py_hash_t
}

unsafe extern "C" fn hook_tuple_item(bits: u64, i: usize) -> BorrowedHandleResult {
    let obj = MoltObject::from_bits(bits);
    let ptr = match obj.as_ptr() {
        Some(p) => p,
        None => return BorrowedHandleResult::missing(),
    };
    if unsafe { object_type_id(ptr) } != TYPE_ID_TUPLE {
        return BorrowedHandleResult::missing();
    }
    with_gil(|py| {
        unsafe {
            if i < tuple_len(ptr) {
                crate::object::seq_access::initialized_tuple_item(py, ptr, i)
            } else {
                crate::builtins::structseq::hidden_item(py, ptr, i)
                    .filter(|&bits| bits != crate::missing_bits(py))
            }
        }
        .map(BorrowedHandleResult::ok)
        .unwrap_or_else(BorrowedHandleResult::missing)
    })
}

unsafe extern "C" fn hook_structseq_new(class: u64) -> OwnedHandleResult {
    with_gil(|py| {
        owned_result_from_pending(crate::builtins::structseq::new_uninitialized(py, class))
    })
}

unsafe extern "C" fn hook_type_runtime_slots(pointer: *mut PyTypeObject) -> bool {
    with_gil(|py| {
        crate::runtime_state(py)
            .cpython
            .static_bindings
            .lock()
            .unwrap()
            .iter()
            .any(|binding| binding.pointer == pointer.cast() && binding.external_type.is_some())
    })
}

unsafe extern "C" fn hook_structseq_type_new(
    desc: *const molt_cpython_abi::abi_types::PyStructSequence_Desc,
    pointer: *mut PyTypeObject,
) -> OwnedHandleResult {
    with_gil(|py| unsafe {
        use crate::object::foreign::retire_native_reference;
        use molt_cpython_abi::abi_types::*;
        use molt_runtime_core::OwnedRuntimeValue;
        if !pointer.is_null() && (*pointer).ob_base.ob_base.refcount.get() != 0 {
            molt_cpython_abi::api::errors::PyErr_BadInternalCall();
            retire_native_reference(|| ());
            return OwnedHandleResult::error();
        }
        let bits = crate::builtins::structseq::from_c_description(py, desc, !pointer.is_null());
        let class = OwnedRuntimeValue::from_owned_bits(py.core_token(), bits);
        if crate::exception_pending(py) {
            return OwnedHandleResult::error();
        }
        if pointer.is_null() {
            return OwnedHandleResult::ok(class.into_bits());
        }
        let mut storage = match molt_cpython_abi::api::typeobj::ExternalStaticType::prepare(bits) {
            Ok(storage) => storage,
            Err(molt_cpython_abi::ErrorIndicatorSet) => {
                retire_native_reference(|| ());
                return OwnedHandleResult::error();
            }
        };
        // All allocations and metadata preparation precede caller-shell mutation.
        // The saved compact prefix owns no new references and is restored after
        // rollback has retired every temporary physical/runtime root.
        let saved = std::ptr::read(pointer);
        pointer.write(std::mem::zeroed());
        (*pointer).ob_base.ob_base.refcount.set(1);
        (*pointer).ob_base.ob_base.ob_type = &raw mut PyType_Type;
        (*pointer).tp_name = (*desc).name;
        (*pointer).tp_doc = (*desc).doc;
        (*pointer).tp_base = &raw mut PyTuple_Type;
        (*pointer).tp_flags = Py_TPFLAGS_DEFAULT
            | Py_TPFLAGS_HAVE_GC
            | Py_TPFLAGS_TUPLE_SUBCLASS
            | crate::object::class_storage::ClassSemanticPolicy::of(
                py,
                crate::obj_from_bits(bits).as_ptr().unwrap(),
            )
            .cpython_flags();
        storage.attach(pointer);
        let runtime = &crate::runtime_state(py).cpython;
        if let Err(error) = runtime.try_bind_static(py, pointer.cast(), bits, true, Some(storage)) {
            pointer.write(saved);
            match error {
                molt_cpython_abi::bridge::StaticBindingError::Capacity => {
                    crate::record_memory_error_without_allocation(py)
                }
                _ => {
                    crate::raise_exception::<u64>(
                        py,
                        BuiltinExc::SystemError,
                        "static struct-sequence identity is already bound",
                    );
                }
            }
            return OwnedHandleResult::error();
        }
        molt_cpython_abi::api::typeobj::reopen_static_type_runtime_roots(&[(pointer, false)]);
        if molt_cpython_abi::api::typeobj::PyType_Ready(pointer) < 0 {
            molt_cpython_abi::api::errors::with_preserved_error(|| {
                runtime.rollback_external_type(py, pointer, bits);
                pointer.write(saved);
            });
            retire_native_reference(|| ());
            return OwnedHandleResult::error();
        }
        OwnedHandleResult::ok(class.into_bits())
    })
}

unsafe extern "C" fn hook_mappingproxy_new(mapping: u64) -> OwnedHandleResult {
    with_gil(|py| {
        owned_result_from_pending(crate::builtins::types::mappingproxy_of_checked(py, mapping))
    })
}

unsafe extern "C" fn hook_alloc_dict() -> u64 {
    with_gil(|_py| {
        let ptr = alloc_dict_with_pairs(_py, &[]);
        if ptr.is_null() {
            0
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

unsafe extern "C" fn hook_dict_resolve(
    bits: u64,
    mode: molt_cpython_abi::hooks::DictResolve,
) -> BorrowedHandleResult {
    use molt_cpython_abi::hooks::DictResolve;
    with_gil(|py| {
        let result = match mode {
            DictResolve::Mutable => crate::object::ops::dict_backing_bits(py, bits),
            DictResolve::ReadOnly => crate::object::ops::dict_read_backing_bits(py, bits),
            DictResolve::MergeSource => unsafe {
                crate::object::mapping_merge::direct_dict(py, bits)
            },
        };
        match result {
            Ok(Some(bits)) => BorrowedHandleResult::ok(bits),
            Ok(None) => BorrowedHandleResult::missing(),
            Err(()) => BorrowedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_dict_mutate(
    dict_bits: u64,
    key_bits: u64,
    val_bits: u64,
    delete: u8,
    publish: Option<molt_cpython_abi::hooks::DictPublishCallback>,
    context: *mut std::ffi::c_void,
) -> i32 {
    with_gil(|py| {
        let Some(pointer) = MoltObject::from_bits(dict_bits).as_ptr() else {
            return -1;
        };
        if unsafe { object_type_id(pointer) } != TYPE_ID_DICT {
            return -1;
        }
        let retired = if delete != 0 {
            match unsafe { crate::object::ops::dict_del_deferred(py, pointer, key_bits) } {
                Ok(Some(retired)) => retired,
                Ok(None) => return 1,
                Err(()) => return -1,
            }
        } else {
            match unsafe { crate::object::ops::dict_set_deferred(py, pointer, key_bits, val_bits) }
            {
                Ok(retired) => retired,
                Err(()) => return -1,
            }
        };
        let status = publish.map_or(0, |publish| unsafe { publish(context) });
        drop(retired);
        status
    })
}

unsafe extern "C" fn hook_dict_set_with_hash(
    dict_bits: u64,
    key_bits: u64,
    val_bits: u64,
    hash: i64,
) -> i32 {
    with_gil(|py| {
        let Some(pointer) = MoltObject::from_bits(dict_bits).as_ptr() else {
            return -1;
        };
        if unsafe { object_type_id(pointer) } != TYPE_ID_DICT {
            return -1;
        }
        let stored = unsafe {
            crate::object::ops::dict_set_with_hash_in_place(
                py,
                pointer,
                key_bits,
                val_bits,
                hash as u64,
            )
        };
        if stored { 0 } else { -1 }
    })
}

unsafe extern "C" fn hook_dict_get(
    dict_bits: u64,
    key_bits: u64,
    hash_source: molt_cpython_abi::hooks::DictHashSource,
    hash: i64,
) -> BorrowedHandleResult {
    with_gil(|_py| {
        let obj = MoltObject::from_bits(dict_bits);
        let Some(ptr) = obj.as_ptr() else {
            return BorrowedHandleResult::missing();
        };
        if !crate::is_dict_storage_type(unsafe { object_type_id(ptr) }) {
            return BorrowedHandleResult::missing();
        }
        let value = match hash_source {
            molt_cpython_abi::hooks::DictHashSource::Compute => unsafe {
                dict_get_in_place(_py, ptr, key_bits)
            },
            molt_cpython_abi::hooks::DictHashSource::Supplied => unsafe {
                crate::object::ops::dict_get_with_hash_in_place(_py, ptr, key_bits, hash as u64)
            },
        };
        match value {
            Ok(Some(bits)) => BorrowedHandleResult::ok(bits),
            Ok(None) => BorrowedHandleResult::missing(),
            Err(()) => BorrowedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_dict_pop(dict_bits: u64, key_bits: u64) -> OwnedHandleResult {
    with_gil(|py| unsafe {
        let backing = match crate::object::ops::dict_backing_bits(py, dict_bits) {
            Ok(Some(bits)) => bits,
            Ok(None) => {
                crate::raise_exception::<()>(py, BuiltinExc::TypeError, "dict.pop expects dict");
                return OwnedHandleResult::error();
            }
            Err(()) => return OwnedHandleResult::error(),
        };
        let ptr = MoltObject::from_bits(backing).as_ptr().unwrap();
        match crate::object::ops::dict_del_deferred(py, ptr, key_bits) {
            Ok(Some(retired)) => {
                let [key, value] = retired.into_owned_storage();
                dec_ref_bits(py, key);
                OwnedHandleResult::ok(value)
            }
            Ok(None) => OwnedHandleResult::missing(),
            Err(()) => OwnedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_dict_len(bits: u64) -> usize {
    let obj = MoltObject::from_bits(bits);
    let ptr = match obj.as_ptr() {
        Some(p) => p,
        None => return 0,
    };
    if !crate::is_dict_storage_type(unsafe { object_type_id(ptr) }) {
        return 0;
    }
    unsafe { dict_len(ptr) }
}

unsafe extern "C" fn hook_dict_snapshot(
    bits: u64,
    output: *mut molt_cpython_abi::abi_types::DictViewState,
) -> i32 {
    crate::with_gil_entry_nopanic!(py, {
        if let Some(ptr) = MoltObject::from_bits(bits).as_ptr()
            && unsafe { object_type_id(ptr) } == TYPE_ID_DICT
            && !output.is_null()
        {
            unsafe { output.write(crate::builtins::containers::dict_view_state(ptr)) };
            return 0;
        }
        crate::raise_exception::<()>(py, BuiltinExc::SystemError, "invalid dictionary snapshot");
        -1
    })
}

/// Allocation-free physical dictionary cursor. A complete walk visits each
/// physical row at most once; output publication occurs only for a live row.
unsafe extern "C" fn hook_dict_next(
    dict_bits: u64,
    position: *mut usize,
    out_key: *mut u64,
    out_val: *mut u64,
    out_hash: *mut i64,
) -> i32 {
    if position.is_null() {
        return 0;
    }
    with_gil(|_py| unsafe {
        let Some(ptr) = MoltObject::from_bits(dict_bits).as_ptr() else {
            return 0;
        };
        if !crate::is_dict_storage_type(object_type_id(ptr)) {
            return 0;
        }
        let mut cursor = *position;
        let Some(row) = dict_next_entry(ptr, &mut cursor) else {
            return 0;
        };
        *position = cursor;
        if !out_key.is_null() {
            *out_key = row.key;
        }
        if !out_val.is_null() {
            *out_val = row.value;
        }
        if !out_hash.is_null() {
            let hash = row.hash.expect("a live dictionary row has a hash");
            *out_hash = hash.get() as i64;
        }
        1
    })
}

unsafe extern "C" fn hook_str_data(bits: u64, out_len: *mut usize) -> *const u8 {
    let obj = MoltObject::from_bits(bits);
    match obj.as_ptr() {
        None => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = 0;
                }
            }
            std::ptr::null()
        }
        Some(ptr) => {
            if unsafe { object_type_id(ptr) } != TYPE_ID_STRING {
                if !out_len.is_null() {
                    unsafe {
                        *out_len = 0;
                    }
                }
                return std::ptr::null();
            }
            let len = unsafe { string_len(ptr) };
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            unsafe { string_bytes(ptr) }
        }
    }
}

unsafe extern "C" fn hook_bytes_data(bits: u64, out_len: *mut usize) -> *const u8 {
    let obj = MoltObject::from_bits(bits);
    match obj.as_ptr() {
        None => {
            if !out_len.is_null() {
                unsafe {
                    *out_len = 0;
                }
            }
            std::ptr::null()
        }
        Some(ptr) => {
            if unsafe { object_type_id(ptr) } != TYPE_ID_BYTES {
                if !out_len.is_null() {
                    unsafe {
                        *out_len = 0;
                    }
                }
                return std::ptr::null();
            }
            let len = unsafe { bytes_len(ptr) };
            if !out_len.is_null() {
                unsafe {
                    *out_len = len;
                }
            }
            unsafe { bytes_data(ptr) }
        }
    }
}

unsafe extern "C" fn hook_bytes_commit(bits: u64, source: *const u8, len: usize) -> i32 {
    with_gil(|py| {
        let Some(ptr) = MoltObject::from_bits(bits).as_ptr() else {
            return -1;
        };
        if source.is_null()
            || unsafe { object_type_id(ptr) } != TYPE_ID_BYTES
            || unsafe { bytes_len(ptr) } != len
        {
            crate::raise_exception::<()>(
                py,
                crate::BuiltinExc::SystemError,
                "invalid bytes construction extent",
            );
            return -1;
        }
        unsafe { std::ptr::copy_nonoverlapping(source, bytes_data(ptr).cast_mut(), len) };
        0
    })
}

unsafe extern "C" fn hook_bytes_hash_snapshot(bits: u64) -> molt_cpython_abi::abi_types::Py_hash_t {
    let Some(ptr) = MoltObject::from_bits(bits).as_ptr() else {
        return molt_cpython_abi::abi_types::C_SEQUENCE_HASH_UNSET;
    };
    debug_assert_eq!(unsafe { object_type_id(ptr) }, TYPE_ID_BYTES);
    crate::object::object_state(ptr).wrapping_sub(1) as molt_cpython_abi::abi_types::Py_hash_t
}

unsafe extern "C" fn hook_bytes_hash_data(
    data: *const u8,
    len: usize,
) -> molt_cpython_abi::abi_types::Py_hash_t {
    with_gil(|py| {
        // An empty buffer may have a null pointer.
        let bytes = if len == 0 {
            &[]
        } else if data.is_null() {
            return molt_cpython_abi::abi_types::C_SEQUENCE_HASH_UNSET;
        } else {
            unsafe { std::slice::from_raw_parts(data, len) }
        };
        crate::object::ops_hash::hash_string_bytes(py, bytes)
            as molt_cpython_abi::abi_types::Py_hash_t
    })
}

unsafe extern "C" fn hook_bytearray_snapshot(
    bits: u64,
    output: *mut molt_cpython_abi::hooks::ByteArrayViewState,
) -> i32 {
    crate::with_gil_entry_nopanic!(py, {
        if let Some(ptr) = MoltObject::from_bits(bits).as_ptr()
            && unsafe { object_type_id(ptr) } == crate::TYPE_ID_BYTEARRAY
        {
            unsafe { output.write(crate::object::buffer_exports::bytearray_snapshot(ptr)) };
            return 0;
        }
        crate::raise_exception::<u64>(
            py,
            crate::BuiltinExc::TypeError,
            "bytearray object expected",
        );
        -1
    })
}

unsafe extern "C" fn hook_bytearray_resize(bits: u64, len: usize) -> i32 {
    crate::with_gil_entry_nopanic!(py, {
        if crate::object::buffer_exports::bytearray_resize(py, bits, len) {
            0
        } else {
            -1
        }
    })
}

unsafe extern "C" fn hook_buffer_acquire(bits: u64, out_view: *mut MoltBufferView) -> i32 {
    if out_view.is_null() {
        return -1;
    }
    unsafe { crate::c_api::acquire_physical_buffer(bits, out_view) }
}

unsafe extern "C" fn hook_buffer_release(view: *mut MoltBufferView) -> i32 {
    crate::with_gil_entry_nopanic!(__entry_py, {
        unsafe { crate::c_api::molt_buffer_release_attached_body(__entry_py, view) }
    })
}

unsafe extern "C" fn hook_descriptor_protocol(
    bits: u64,
) -> molt_cpython_abi::hooks::DescriptorProtocol {
    use molt_cpython_abi::hooks::DescriptorProtocol;
    with_gil(|py| unsafe {
        let get = match crate::builtins::attr::descriptor_has_get(py, bits) {
            Ok(get) => get,
            Err(()) => return DescriptorProtocol::Error,
        };
        let set = match crate::builtins::attr::descriptor_is_data(py, bits) {
            Ok(set) => set,
            Err(()) => return DescriptorProtocol::Error,
        };
        DescriptorProtocol::from_slots(get, set)
    })
}

unsafe extern "C" fn hook_descriptor_get(
    descriptor: u64,
    receiver: *const u64,
    owner: *const u64,
) -> OwnedHandleResult {
    with_gil(|py| unsafe {
        let get = match crate::builtins::attr::descriptor_has_get(py, descriptor) {
            Ok(get) => get,
            Err(()) => return OwnedHandleResult::error(),
        };
        if !get {
            return OwnedHandleResult::missing();
        }
        let result = crate::builtins::attr::descriptor_bind(
            py,
            descriptor,
            owner.as_ref().copied(),
            receiver.as_ref().copied(),
        );
        match result {
            Ok(Some(bits)) => OwnedHandleResult::ok(bits),
            Ok(None) => OwnedHandleResult::missing(),
            Err(()) => OwnedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_descriptor_set(
    descriptor: u64,
    receiver: u64,
    value: *const u64,
) -> molt_cpython_abi::hooks::DescriptorMutationStatus {
    use crate::builtins::attr::{DescriptorMutation, DescriptorMutationOutcome};
    use molt_cpython_abi::hooks::DescriptorMutationStatus;
    with_gil(|py| unsafe {
        let mutation = value.as_ref().map_or(DescriptorMutation::Delete, |&bits| {
            DescriptorMutation::Set(bits)
        });
        match crate::builtins::attr::descriptor_mutate(py, descriptor, receiver, mutation) {
            DescriptorMutationOutcome::Applied => DescriptorMutationStatus::Applied,
            DescriptorMutationOutcome::NotDescriptor => DescriptorMutationStatus::Missing,
            DescriptorMutationOutcome::Error => DescriptorMutationStatus::Error,
        }
    })
}

unsafe extern "C" fn hook_object_get_attr(
    obj_bits: u64,
    name_bits: u64,
    access: AttributeAccess,
    dictionary: *const u64,
    suppress: bool,
) -> OwnedHandleResult {
    with_gil(|py| {
        if access == AttributeAccess::Normal {
            if suppress {
                return match crate::lookup_attribute(py, obj_bits, name_bits) {
                    crate::AttributeLookup::Found(bits) => OwnedHandleResult::ok(bits),
                    crate::AttributeLookup::Missing => OwnedHandleResult::missing(),
                    crate::AttributeLookup::Error => OwnedHandleResult::error(),
                };
            }

            return match crate::builtins::attributes::get_attr_name(py, obj_bits, name_bits) {
                Ok(bits) => OwnedHandleResult::ok(bits),
                Err(()) => OwnedHandleResult::error(),
            };
        }
        let result = if let Some(dictionary) = unsafe { dictionary.as_ref().copied() } {
            unsafe {
                crate::builtins::attr::object_attr_lookup_with_dict(
                    py, obj_bits, name_bits, dictionary, suppress,
                )
                .into_result()
            }
        } else {
            crate::object::ops_builtins::object_getattribute(py, obj_bits, name_bits, suppress)
        };
        match result {
            Ok(Some(bits)) => OwnedHandleResult::ok(bits),
            Ok(None) if suppress => OwnedHandleResult::missing(),
            Ok(None) => {
                let name = crate::string_obj_to_owned(MoltObject::from_bits(name_bits))
                    .unwrap_or_else(|| "<attr>".to_owned());
                crate::builtins::attr::attr_error_with_obj(
                    py,
                    object_type_name(py, TypeNameForm::TpName100, obj_bits),
                    &name,
                    obj_bits,
                );
                OwnedHandleResult::error()
            }
            Err(()) => OwnedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_object_set_attr(
    obj_bits: u64,
    name_bits: u64,
    value_bits: u64,
    delete: bool,
    access: AttributeMutation,
) -> i32 {
    // Deletion is separate from the value payload: zero bits are float +0.0.
    let mutation = if delete {
        crate::builtins::attr::DescriptorMutation::Delete
    } else {
        crate::builtins::attr::DescriptorMutation::Set(value_bits)
    };
    with_gil(|py| {
        match crate::builtins::attributes::mutate_attr_name(
            py, obj_bits, name_bits, mutation, access,
        ) {
            Ok(()) => 0,
            Err(()) => -1,
        }
    })
}

/// `PyObject_Call` authority for bridge-managed Molt callables.
///
/// Routes through the runtime's single call authority (`molt_call_bind`):
/// compiled functions, types, bound methods, kwargs binding, and CPython-shaped
/// exceptions all live there. `args_bits` is a Molt tuple handle of positional
/// arguments (0 = none); `kwargs_bits` is a Molt dict handle (0 = none).
/// Returns a typed owned result, with failures left in the runtime pending
/// exception state for the ABI wrapper to translate.
unsafe extern "C" fn hook_object_call(
    callable_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> OwnedHandleResult {
    if args_bits == 0 {
        return unsafe { hook_object_call_with_pos(callable_bits, &[], kwargs_bits) };
    }
    let obj = MoltObject::from_bits(args_bits);
    let Some(ptr) = obj.as_ptr() else {
        return object_call_type_error("PyObject_Call args must be a tuple");
    };
    if unsafe { object_type_id(ptr) } != TYPE_ID_TUPLE {
        return object_call_type_error("PyObject_Call args must be a tuple");
    }
    // The immutable tuple keeps every borrowed positional handle alive while
    // the scoped reader transfers it into call-argument custody. The slice
    // cannot escape even though binding may invoke Python.
    unsafe {
        crate::object::seq_access::with_immutable_tuple_slice(ptr, |pos| {
            hook_object_call_with_pos(callable_bits, pos, kwargs_bits)
        })
    }
    .unwrap_or_else(|| object_call_type_error("PyObject_Call args must be a tuple"))
}

/// Borrowed flat vector ingress. The C caller keeps operands alive through
/// synchronous dispatch; span arithmetic is checked before constructing slices.
unsafe extern "C" fn hook_object_vectorcall(
    callable_bits: u64,
    values: *const u64,
    positional_count: usize,
    keyword_names: *const u64,
    keyword_count: usize,
) -> OwnedHandleResult {
    let Some(total) = positional_count.checked_add(keyword_count) else {
        return object_call_type_error("PyObject_Vectorcall argument span overflow");
    };
    let max_elements = isize::MAX as usize / std::mem::size_of::<u64>();
    if total > max_elements
        || keyword_count > max_elements
        || (total != 0 && values.is_null())
        || (keyword_count != 0 && keyword_names.is_null())
    {
        return object_call_type_error("PyObject_Vectorcall argument span is invalid");
    }
    let values = if total == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(values, total) }
    };
    let names = if keyword_count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(keyword_names, keyword_count) }
    };
    #[cfg(test)]
    cfunction_tests::record_vector_hook_entry();
    with_gil(|py| unsafe {
        let result = crate::call::bind::call_bind_capi_vector(
            py,
            callable_bits,
            &values[..positional_count],
            names,
            &values[positional_count..],
        );
        if crate::exception_pending(py) {
            crate::dec_ref_bits(py, result);
            OwnedHandleResult::error()
        } else {
            OwnedHandleResult::ok(result)
        }
    })
}

unsafe fn hook_object_call_with_pos(
    callable_bits: u64,
    pos: &[u64],
    kwargs_bits: u64,
) -> OwnedHandleResult {
    with_gil(|py| unsafe {
        if kwargs_bits != 0 {
            let Some(ptr) = MoltObject::from_bits(kwargs_bits).as_ptr() else {
                return object_call_type_error("PyObject_Call kwargs must be a dict");
            };
            if object_type_id(ptr) != TYPE_ID_DICT {
                return object_call_type_error("PyObject_Call kwargs must be a dict");
            }
        }
        let mapping = if kwargs_bits == 0 {
            MoltObject::none().bits()
        } else {
            kwargs_bits
        };
        let result = crate::call::bind::call_bind_capi(py, callable_bits, None, pos, mapping);
        if crate::exception_pending(py) {
            crate::dec_ref_bits(py, result);
            return OwnedHandleResult::error();
        }
        OwnedHandleResult::ok(result)
    })
}

/// Allocate a `TYPE_ID_FOREIGN` wrapper around a genuine C-extension `PyObject*`
/// crossing INTO compiled Python. The bridge caller takes the strong reference
/// custody; this hook only materializes the Molt heap wrapper.
unsafe extern "C" fn hook_foreign_new(c_ptr: usize) -> u64 {
    with_gil(|_py| crate::object::foreign::foreign_new(_py, c_ptr))
}

unsafe extern "C" fn hook_native_gc_allocate(address: usize) -> c_int {
    with_gil(|_py| {
        if !admit_process_cpython_state(_py) {
            return -1;
        }
        if crate::object::gc::native_gc_allocate(_py, address) {
            0
        } else {
            -1
        }
    })
}

unsafe extern "C" fn hook_native_gc_track(address: usize) -> c_int {
    with_gil(|_| {
        if unsafe { crate::object::gc::native_gc_track(address) } {
            0
        } else {
            -1
        }
    })
}

unsafe extern "C" fn hook_native_gc_untrack(address: usize) {
    with_gil(|_| crate::object::gc::native_gc_untrack(address));
}

unsafe extern "C" fn hook_native_gc_defer(
    address: usize,
    next: usize,
    restore_tracking: bool,
) -> c_int {
    with_gil(|_| {
        if crate::object::gc::native_gc_defer(address, next, restore_tracking) {
            0
        } else {
            -1
        }
    })
}

unsafe extern "C" fn hook_native_gc_resume(address: usize) -> usize {
    with_gil(|_| crate::object::gc::native_gc_resume(address))
}

unsafe extern "C" fn hook_native_gc_deallocate(address: usize) {
    with_gil(|_py| crate::object::gc::native_gc_deallocate(_py, address));
}

unsafe extern "C" fn hook_native_gc_is_tracked(address: usize) -> c_int {
    with_gil(|_| c_int::from(crate::object::gc::native_gc_is_tracked(address)))
}

unsafe extern "C" fn hook_native_gc_is_finalized(address: usize) -> c_int {
    with_gil(|_| c_int::from(crate::object::gc::native_gc_is_finalized(address)))
}

unsafe extern "C" fn hook_native_gc_claim_finalizer(address: usize) -> c_int {
    with_gil(|_| crate::object::gc::native_gc_claim_finalizer(address))
}

unsafe extern "C" fn hook_native_weakrefs_clear(address: usize) {
    with_gil(|py| crate::object::weakref::clear_native_weakrefs(py, address));
}

unsafe extern "C" fn hook_weakref_new(
    object: u64,
    callback: u64,
    proxy: bool,
) -> OwnedHandleResult {
    with_gil(|py| {
        owned_result_from_pending(if proxy {
            crate::builtins::weakref_type::molt_weakref_proxy_attached_body(py, object, callback)
        } else {
            crate::builtins::weakref_type::new_reference(py, object, callback)
        })
    })
}

unsafe extern "C" fn hook_weakref_check(bits: u64) -> c_int {
    with_gil(|_| c_int::from(crate::object::weakref::is_weak_handle(bits)))
}

unsafe extern "C" fn hook_weakref_referent(bits: u64) -> OwnedHandleResult {
    with_gil(
        |py| match crate::object::weakref::weakref_peek_owned(py, bits) {
            Ok(Some(referent)) => OwnedHandleResult::ok(referent),
            Ok(None) => OwnedHandleResult::missing(),
            Err(_) => OwnedHandleResult::error(),
        },
    )
}

unsafe extern "C" fn hook_gc_collect() -> isize {
    with_gil(|_py| {
        let outcome = unsafe { crate::object::gc::collect_cycles(_py) };
        match outcome.status {
            crate::object::gc::GcCollectStatus::Completed
            | crate::object::gc::GcCollectStatus::ReentrantNoop => {
                isize::try_from(outcome.collected).unwrap_or_else(|_| std::process::abort())
            }
            crate::object::gc::GcCollectStatus::ResourceError(_message) => {
                crate::record_memory_error_without_allocation(_py);
                -1
            }
            crate::object::gc::GcCollectStatus::CallbackError(message) => {
                if !crate::exception_pending(_py)
                    && unsafe { molt_cpython_abi::api::errors::PyErr_Occurred() }.is_null()
                {
                    let _ = crate::raise_exception::<i64>(_py, BuiltinExc::RuntimeError, message);
                }
                -1
            }
            crate::object::gc::GcCollectStatus::UnsupportedConcurrency => {
                let _ = crate::raise_exception::<i64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "cyclic GC requires a free-threaded stop-the-world guard",
                );
                -1
            }
        }
    })
}

unsafe extern "C" fn hook_gc_enable() -> c_int {
    with_gil(|_py| {
        let state = &crate::runtime_state(_py).gc;
        let previous = state.enabled();
        state.set_enabled(true);
        c_int::from(previous)
    })
}

unsafe extern "C" fn hook_gc_disable() -> c_int {
    with_gil(|_py| {
        let state = &crate::runtime_state(_py).gc;
        let previous = state.enabled();
        state.set_enabled(false);
        c_int::from(previous)
    })
}

unsafe extern "C" fn hook_gc_is_enabled() -> c_int {
    with_gil(|_py| c_int::from(crate::runtime_state(_py).gc.enabled()))
}

/// Raise a `TypeError` for a malformed `hook_object_call` argument shape and
/// return the hook's error sentinel (0).
fn object_call_type_error(message: &str) -> OwnedHandleResult {
    with_gil(|_py| {
        let _ = crate::raise_exception::<u64>(_py, BuiltinExc::TypeError, message);
    });
    OwnedHandleResult::error()
}

unsafe extern "C" fn hook_object_format(obj_bits: u64, spec_bits: u64) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(__entry_py, {
        let bits = crate::molt_format_builtin_attached_body(__entry_py, obj_bits, spec_bits);
        owned_result_from_pending(bits)
    })
}

unsafe extern "C" fn hook_unicode_format(format_bits: u64, args_bits: u64) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(py, {
        owned_result_from_pending(crate::object::ops_arith::native_slots::string_mod_slot(
            py.attached_context(),
            format_bits,
            args_bits,
        ))
    })
}

unsafe extern "C" fn hook_object_str(obj_bits: u64) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(__entry_py, {
        owned_result_from_pending(crate::molt_str_from_obj_attached_body(__entry_py, obj_bits))
    })
}

unsafe extern "C" fn hook_object_repr(obj_bits: u64) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(__entry_py, {
        owned_result_from_pending(crate::molt_repr_from_obj_attached_body(
            __entry_py, obj_bits,
        ))
    })
}

unsafe extern "C" fn hook_object_contains(container: u64, needle: u64) -> c_int {
    with_gil(|py| {
        let result = crate::builtins::exceptions::ExceptionValue::adopt(
            py,
            crate::molt_contains_attached_body(py, container, needle),
        );
        if crate::exception_pending(py) {
            return -1;
        }
        let truth = crate::is_truthy(py, MoltObject::from_bits(result.bits()));
        if crate::exception_pending(py) {
            -1
        } else {
            c_int::from(truth)
        }
    })
}

unsafe extern "C" fn hook_object_is_callable(bits: u64) -> c_int {
    crate::with_gil_entry_nopanic!(py, {
        crate::builtins::callable::molt_is_callable_bool_attached_body(py, bits)
    })
}

unsafe extern "C" fn hook_object_is_true(obj_bits: u64) -> c_int {
    with_gil(
        |py| match crate::object::ops::truth_value(py, MoltObject::from_bits(obj_bits)) {
            Ok(truth) => c_int::from(truth),
            Err(()) => -1,
        },
    )
}

unsafe extern "C" fn hook_object_get_iter(obj_bits: u64) -> OwnedHandleResult {
    with_gil(|py| {
        let bits = crate::molt_iter_attached_body(py, obj_bits);
        if crate::exception_pending(py) {
            dec_ref_bits(py, bits);
            return OwnedHandleResult::error();
        }
        if MoltObject::from_bits(bits).is_none() {
            crate::raise_not_iterable::<()>(py, obj_bits);
            return OwnedHandleResult::error();
        }
        OwnedHandleResult::ok(bits)
    })
}

unsafe extern "C" fn hook_object_get_item(obj_bits: u64, key_bits: u64) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(py, {
        match crate::object::ops::index_impl(py, obj_bits, key_bits, false, true) {
            Ok(bits) => OwnedHandleResult::ok(bits),
            Err(()) => OwnedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_object_supports_subscript(obj_bits: u64) -> c_int {
    with_gil(
        |py| match crate::object::ops::value_supports_mp_subscript(py, obj_bits) {
            Ok(present) => c_int::from(present),
            Err(()) => -1,
        },
    )
}

unsafe extern "C" fn hook_object_set_item(
    obj_bits: u64,
    key_bits: u64,
    value: *const u64,
) -> c_int {
    crate::with_gil_entry_nopanic!(__entry_py, {
        with_gil(|_| {
            let result = if value.is_null() {
                crate::object::ops::molt_del_index_attached_body(__entry_py, obj_bits, key_bits)
            } else {
                crate::object::ops::molt_store_index_attached_body(
                    __entry_py,
                    obj_bits,
                    key_bits,
                    unsafe { *value },
                )
            };
            // Statement operations return the borrowed receiver only on success.
            if result != MoltObject::none().bits() && result == obj_bits {
                0
            } else {
                -1
            }
        })
    })
}

unsafe extern "C" fn hook_iter_check(obj_bits: u64) -> c_int {
    with_gil(
        |py| match unsafe { crate::builtins::attr::is_iterator_bits(py, obj_bits) } {
            Ok(value) => c_int::from(value),
            Err(()) => -1,
        },
    )
}

unsafe extern "C" fn hook_iter_next(iter_bits: u64, exhausted: *mut c_int) -> OwnedHandleResult {
    with_gil(|py| {
        // Keep the completion payload: compiled-loop unboxed iteration discards
        // it, whereas PyIter_Send must return the exact StopIteration.value.
        let pair = crate::molt_iter_next_attached_body(py, iter_bits);
        if crate::exception_pending(py) {
            dec_ref_bits(py, pair);
            return OwnedHandleResult::error();
        }
        let decoded = MoltObject::from_bits(pair).as_ptr().and_then(|ptr| unsafe {
            (object_type_id(ptr) == TYPE_ID_TUPLE)
                .then(|| crate::object::seq_access::tuple_pair(ptr))
                .flatten()
        });
        let decoded = decoded.and_then(|(value, done)| {
            MoltObject::from_bits(done)
                .as_bool()
                .map(|done| (value, done))
        });
        let Some((value, done)) = decoded else {
            dec_ref_bits(py, pair);
            crate::raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "invalid runtime iterator result",
            );
            return OwnedHandleResult::error();
        };
        inc_ref_bits(py, value);
        dec_ref_bits(py, pair);
        unsafe { *exhausted = c_int::from(done) };
        OwnedHandleResult::ok(value)
    })
}

unsafe extern "C" fn hook_sequence_item(obj_bits: u64, index: isize) -> OwnedHandleResult {
    with_gil(|py| {
        owned_result_from_pending(crate::object::sequence_index::sequence_item_at_index(
            py,
            obj_bits,
            index as i64,
        ))
    })
}

unsafe extern "C" fn hook_sequence_check(obj_bits: u64) -> c_int {
    with_gil(|py| crate::object::ops::sequence_check_bits(py, obj_bits))
}

unsafe extern "C" fn hook_object_length_hint(obj_bits: u64, default: isize) -> isize {
    with_gil(|py| {
        let default_bits = int_bits_from_i64(py, default as i64);
        if crate::exception_pending(py) {
            dec_ref_bits(py, default_bits);
            return -1;
        }
        let result = crate::builtins::operator::molt_operator_length_hint_attached_body(
            py,
            obj_bits,
            default_bits,
        );
        dec_ref_bits(py, default_bits);
        let hint = if crate::exception_pending(py) {
            None
        } else {
            let hint = crate::builtins::numbers::index_i64_integral_bits(result)
                .and_then(|value| isize::try_from(value).ok());
            if hint.is_none() {
                crate::raise_exception::<()>(
                    py,
                    BuiltinExc::OverflowError,
                    "cannot fit length hint into an index-sized integer",
                );
            }
            hint
        };
        dec_ref_bits(py, result);
        hint.unwrap_or(-1)
    })
}

unsafe extern "C" fn hook_tuple_uses_length_hint() -> bool {
    with_gil(|py| {
        matches!(
            crate::object::iterable::tuple_length_hint_policy(py),
            crate::object::iterable::LengthHint::Consult
        )
    })
}

unsafe extern "C" fn hook_object_length(obj_bits: u64) -> isize {
    with_gil(|py| {
        let result = unsafe {
            molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                py.core_token(),
                crate::molt_len_attached_body(py, obj_bits),
            )
        };
        let length = if crate::exception_pending(py) {
            None
        } else {
            crate::object::ops_sys::coerce_length_result(py, result)
        };
        length.unwrap_or(-1)
    })
}

unsafe extern "C" fn hook_object_richcompare(op: i32, left: u64, right: u64) -> OwnedHandleResult {
    use molt_scalar::comparison::RichCompareOp;
    let Some(op) = RichCompareOp::from_i32(op) else {
        with_gil(|py| {
            crate::raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "invalid rich comparison operation",
            );
        });
        return OwnedHandleResult::error();
    };
    with_gil(|py| {
        match crate::object::ops_compare::compare_value_for_op(
            py,
            MoltObject::from_bits(left),
            MoltObject::from_bits(right),
            op,
        ) {
            crate::object::ops_compare::CompareValueOutcome::Value(bits) => {
                OwnedHandleResult::ok(bits)
            }
            crate::object::ops_compare::CompareValueOutcome::NotComparable => {
                OwnedHandleResult::ok(crate::builtins::methods::not_implemented_bits(py))
            }
            crate::object::ops_compare::CompareValueOutcome::Error => OwnedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_object_richcompare_builtin(
    declaring_class: u64,
    op: i32,
    left: u64,
    right: u64,
) -> OwnedHandleResult {
    use molt_scalar::comparison::RichCompareOp;
    with_gil(|py| {
        let Some(op) = RichCompareOp::from_i32(op) else {
            crate::raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "invalid rich comparison operation",
            );
            return OwnedHandleResult::error();
        };
        let Some(family) =
            crate::object::ops_compare::builtin_families::family_for_owner(py, declaring_class)
        else {
            crate::raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "invalid declaring comparison class",
            );
            return OwnedHandleResult::error();
        };
        match family.invoke_value(py, left, right, op) {
            crate::object::ops_compare::CompareValueOutcome::Value(bits) => {
                OwnedHandleResult::ok(bits)
            }
            crate::object::ops_compare::CompareValueOutcome::NotComparable => {
                OwnedHandleResult::ok(crate::builtins::methods::not_implemented_bits(py))
            }
            crate::object::ops_compare::CompareValueOutcome::Error => OwnedHandleResult::error(),
        }
    })
}

/// Resolve a borrowed dictionary entry from the interpreter-owned sys module.
/// The canonical module owns its readonly dictionary for this whole lifetime;
/// public imports may replace/delete their sys entry without releasing it.
fn sys_module_attr_borrowed(
    attr: &[u8],
    policy: molt_cpython_abi::hooks::SysLookupPolicy,
) -> BorrowedHandleResult {
    with_gil(|py| {
        let lookup = || unsafe {
            let Some(module) = crate::builtins::modules::ensure_interpreter_sys_module(py) else {
                return if crate::exception_pending(py) {
                    BorrowedHandleResult::error()
                } else {
                    BorrowedHandleResult::missing()
                };
            };
            let module_ptr = MoltObject::from_bits(module).as_ptr().unwrap();
            let Some(name) = crate::dynamic_attr_name_bits(py, attr) else {
                return BorrowedHandleResult::error();
            };
            let _name_owner =
                crate::PtrDropGuard::new(py, MoltObject::from_bits(name).as_ptr().unwrap());
            let value =
                crate::object::accessors::instance_attribute_lookup(py, module_ptr, name, None);
            match value {
                Ok(Some(bits)) => {
                    // This temporary owner came from the shared lookup. The
                    // interpreter namespace still owns the selected dictionary edge.
                    dec_ref_bits(py, bits);
                    BorrowedHandleResult::ok(bits)
                }
                Ok(None) => BorrowedHandleResult::missing(),
                Err(()) => BorrowedHandleResult::error(),
            }
        };
        if policy == molt_cpython_abi::hooks::SysLookupPolicy::PySysGetObject
            && crate::object::ops_sys::runtime_target_at_least(py, 3, 13)
        {
            let result = crate::builtins::exceptions::run_unraisable(
                py,
                MoltObject::none().bits(),
                Some("Exception ignored in PySys_GetObject()"),
                lookup,
            );
            // Reporting has consumed the lookup error. PySys_GetObject's ABI
            // boundary restores the detached incoming indicator afterward.
            match result.decode() {
                molt_cpython_abi::hooks::DecodedHandleResult::Error => {
                    BorrowedHandleResult::missing()
                }
                _ => result,
            }
        } else {
            lookup()
        }
    })
}

unsafe extern "C" fn hook_sys_get_object_borrowed(
    name_data: *const u8,
    name_len: usize,
    policy: molt_cpython_abi::hooks::SysLookupPolicy,
) -> BorrowedHandleResult {
    if name_data.is_null() {
        return BorrowedHandleResult::missing();
    }
    let name = match std::str::from_utf8(unsafe { std::slice::from_raw_parts(name_data, name_len) })
    {
        Ok(name) => name,
        Err(_) => return BorrowedHandleResult::missing(),
    };
    sys_module_attr_borrowed(name.as_bytes(), policy)
}

unsafe extern "C" fn hook_import_module_dict_borrowed() -> BorrowedHandleResult {
    with_gil(
        |py| match crate::builtins::module_table::module_dictionary(py) {
            Some(bits) => BorrowedHandleResult::ok(bits),
            None => BorrowedHandleResult::error(),
        },
    )
}

unsafe extern "C" fn hook_import_get_module(name_bits: u64) -> OwnedHandleResult {
    with_gil(|py| {
        use crate::builtins::module_table::{CachedModuleOutcome, ModuleImportPolicy};
        if crate::exception_pending(py) {
            return OwnedHandleResult::error();
        }
        let Some(dictionary) = crate::builtins::module_table::module_dictionary(py) else {
            return OwnedHandleResult::error();
        };
        let observed =
            match unsafe { dict_get_in_place(py, crate::ptr_from_bits(dictionary), name_bits) } {
                Ok(Some(bits)) => {
                    inc_ref_bits(py, bits);
                    bits
                }
                Ok(None) => return OwnedHandleResult::missing(),
                Err(()) => return OwnedHandleResult::error(),
            };
        // PyImport_GetModule accepts any hashable key. Only an actual string
        // can identify a registered initializer; the dictionary probe uses the
        // original key, including for target-version identity revalidation.
        // The ABI caller pins the immutable input key through the hook. A
        // borrowed UTF-8 view avoids a new String allocation on cache lookup;
        // arbitrary/non-UTF8 keys still use their original dictionary identity.
        let name = crate::obj_from_bits(name_bits)
            .as_ptr()
            .and_then(|pointer| unsafe {
                (object_type_id(pointer) == TYPE_ID_STRING)
                    .then(|| {
                        std::str::from_utf8(std::slice::from_raw_parts(
                            string_bytes(pointer),
                            string_len(pointer),
                        ))
                        .ok()
                    })
                    .flatten()
            });
        match crate::builtins::module_table::resolve_cached_module(
            py,
            crate::builtins::module_table::ModuleKey::of(name.unwrap_or("")),
            Some(name_bits),
            dictionary,
            observed,
            ModuleImportPolicy::CGetModule,
        ) {
            Ok(CachedModuleOutcome::Return(bits)) => OwnedHandleResult::ok(bits),
            Ok(CachedModuleOutcome::Missing) => OwnedHandleResult::missing(),
            Ok(CachedModuleOutcome::Reload) => unreachable!("cache-only import never loads"),
            Err(_) => OwnedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_eval_get_builtins_borrowed() -> BorrowedHandleResult {
    with_gil(|_py| {
        if let Some(frame_builtins) = crate::builtins::frames::frame_stack_active_builtins() {
            // CPython exposes f_builtins itself, including custom mappings and
            // explicit nonmappings. Protocol validation belongs to item lookup.
            if frame_builtins != 0 {
                return BorrowedHandleResult::ok(frame_builtins);
            }
            let _ = crate::raise_exception::<u64>(
                _py,
                BuiltinExc::SystemError,
                "active frame builtins namespace is unavailable",
            );
            return BorrowedHandleResult::error();
        }
        if let Some(dict_bits) = crate::builtins::module_table::interpreter_builtins_dictionary(_py)
        {
            BorrowedHandleResult::ok(dict_bits)
        } else {
            let _ = crate::raise_exception::<u64>(
                _py,
                BuiltinExc::SystemError,
                "interpreter builtins dictionary is unavailable",
            );
            BorrowedHandleResult::error()
        }
    })
}

unsafe extern "C" fn hook_method_new(function: u64, receiver: u64) -> OwnedHandleResult {
    with_gil(|py| {
        owned_result_from_pending(crate::builtins::functions::explicit_bound_method_new(
            py, function, receiver,
        ))
    })
}

unsafe extern "C" fn hook_method_part(
    method: u64,
    part: molt_cpython_abi::hooks::MethodPart,
) -> BorrowedHandleResult {
    let Some(ptr) = MoltObject::from_bits(method).as_ptr() else {
        return BorrowedHandleResult::error();
    };
    if unsafe { object_type_id(ptr) } != crate::TYPE_ID_BOUND_METHOD {
        return BorrowedHandleResult::error();
    }
    BorrowedHandleResult::ok(unsafe {
        match part {
            molt_cpython_abi::hooks::MethodPart::Function => crate::bound_method_func_bits(ptr),
            molt_cpython_abi::hooks::MethodPart::Receiver => crate::bound_method_self_bits(ptr),
        }
    })
}

unsafe extern "C" fn hook_classify_heap(bits: u64) -> MoltTypeTag {
    let obj = MoltObject::from_bits(bits);
    let ptr = match obj.as_ptr() {
        Some(p) => p,
        None => return MoltTypeTag::Other,
    };
    match unsafe { object_type_id(ptr) } {
        TYPE_ID_STRING => MoltTypeTag::Str,
        TYPE_ID_BYTES => MoltTypeTag::Bytes,
        crate::TYPE_ID_BYTEARRAY => MoltTypeTag::ByteArray,
        crate::TYPE_ID_MEMORYVIEW => MoltTypeTag::MemoryView,
        crate::TYPE_ID_SLICE => MoltTypeTag::Slice,
        crate::TYPE_ID_CODE => MoltTypeTag::Code,
        TYPE_ID_BIGINT => MoltTypeTag::Int,
        crate::TYPE_ID_FLOAT => MoltTypeTag::Float,
        TYPE_ID_COMPLEX => MoltTypeTag::Complex,
        TYPE_ID_LIST | TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL => MoltTypeTag::List,
        TYPE_ID_TUPLE => MoltTypeTag::Tuple,
        TYPE_ID_DICT => MoltTypeTag::Dict,
        TYPE_ID_SET => MoltTypeTag::Set,
        TYPE_ID_FROZENSET => MoltTypeTag::FrozenSet,
        crate::TYPE_ID_TYPE => MoltTypeTag::Type,
        // Callable storage is independent of semantic builtin/Python identity.
        // Both functions and bound methods have vector entry; classes and
        // arbitrary __call__ instances retain their non-vector carriers.
        crate::TYPE_ID_FUNCTION => MoltTypeTag::RuntimeCallable,
        crate::TYPE_ID_BOUND_METHOD => with_gil(|py| {
            let class = unsafe { crate::object_class_bits(ptr) };
            let builtins = crate::builtin_classes(py);
            if class == builtins.builtin_function_or_method || class == builtins.builtin_method {
                MoltTypeTag::RuntimeCallable
            } else {
                MoltTypeTag::BoundMethod
            }
        }),

        TYPE_ID_MODULE => MoltTypeTag::Module,
        crate::TYPE_ID_EXCEPTION => MoltTypeTag::Exception,
        crate::TYPE_ID_OBJECT => with_gil(|py| {
            let class = unsafe { crate::object_class_bits(ptr) };
            let builtins = crate::builtin_classes(py);
            if class == builtins.frame {
                MoltTypeTag::Frame
            } else if class == builtins.traceback {
                MoltTypeTag::Traceback
            } else {
                MoltTypeTag::Other
            }
        }),
        _ => MoltTypeTag::Other,
    }
}

unsafe extern "C" fn hook_object_hash(bits: u64) -> i64 {
    with_gil(|py| crate::object::ops::hash_bits_signed(py, bits))
}

unsafe extern "C" fn hook_complex_parts(bits: u64, real: *mut f64, imag: *mut f64) -> c_int {
    if real.is_null() || imag.is_null() {
        return -1;
    }
    let Some(ptr) = crate::builtins::numbers::complex_ptr_from_bits(bits) else {
        return -1;
    };
    let value = unsafe { crate::builtins::numbers::complex_parts(ptr) };
    unsafe {
        *real = value.re;
        *imag = value.im;
    }
    0
}

unsafe extern "C" fn hook_complex_from_doubles(real: f64, imag: f64) -> OwnedHandleResult {
    let bits = with_gil(|_py| crate::builtins::numbers::complex_bits(_py, real, imag));
    if MoltObject::from_bits(bits).is_ptr() {
        OwnedHandleResult::ok(bits)
    } else {
        OwnedHandleResult::error()
    }
}

unsafe extern "C" fn hook_inc_ref(bits: u64) {
    with_gil(|_py| inc_ref_bits(_py, bits));
}

unsafe extern "C" fn hook_dec_ref(bits: u64) {
    with_gil(|_py| dec_ref_bits(_py, bits));
}

unsafe extern "C" fn hook_ref_count(bits: u64) -> usize {
    MoltObject::from_bits(bits).as_ptr().map_or(0, |ptr| {
        let header = unsafe { header_from_obj_ptr(ptr) };
        unsafe { (*header).ref_count_snapshot() as usize }
    })
}

unsafe extern "C" fn hook_try_mark_abi_view(bits: u64, present: c_int) -> c_int {
    crate::gil_assert();
    let Some(ptr) = MoltObject::from_bits(bits).as_ptr() else {
        return 1;
    };
    let type_id = unsafe { object_type_id(ptr) };
    if present != 0 && matches!(type_id, TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL) {
        // A published PyListObject requires one stable generic storage
        // authority. Compact int/bool representations cannot retain an ABI
        // view because later promotion would otherwise replace their backing
        // allocation behind C's ob_item pointer.
        with_gil(|_py| unsafe {
            crate::object::ops_list::promote_specialized_list_to_list(_py, ptr)
        });
        if unsafe { object_type_id(ptr) } != TYPE_ID_LIST {
            return 0;
        }
    }
    let header = unsafe { header_from_obj_ptr(ptr) };
    unsafe {
        if present != 0 {
            if !(*header).try_set_flags_unless(
                crate::object::HEADER_FLAG_HAS_ABI_VIEW,
                crate::object::HEADER_FLAG_DEALLOCATING,
            ) {
                return 0;
            }
        } else {
            (*header).fetch_and_flags(!crate::object::HEADER_FLAG_HAS_ABI_VIEW);
        }
    }
    1
}

// ─── Module / C-extension support ────────────────────────────────────────

unsafe extern "C" fn hook_alloc_module(name_data: *const u8, name_len: usize) -> u64 {
    if name_data.is_null() {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(name_data, name_len) };
    with_gil(|_py| {
        let name_ptr = alloc_string(_py, bytes);
        if name_ptr.is_null() {
            return 0;
        }
        let name_bits = MoltObject::from_ptr(name_ptr).bits();
        let module_ptr = alloc_module_obj(_py, name_bits);
        // alloc_module_obj inc_ref's the name; drop the local reference.
        dec_ref_bits(_py, name_bits);
        if module_ptr.is_null() {
            return 0;
        }
        MoltObject::from_ptr(module_ptr).bits()
    })
}

unsafe extern "C" fn hook_warning_emit(message: u64, category: u64, stacklevel: i64) -> c_int {
    with_gil(|py| {
        if crate::builtins::warnings_ext::emit_warning_object(
            py,
            message,
            category,
            stacklevel,
            MoltObject::none().bits(),
        ) {
            0
        } else {
            -1
        }
    })
}

unsafe extern "C" fn hook_import_module(name_data: *const u8, name_len: usize) -> u64 {
    if name_data.is_null() || name_len == 0 {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(name_data, name_len) };
    let name_bits = with_gil(|_py| {
        let name_ptr = alloc_string(_py, bytes);
        if name_ptr.is_null() {
            return 0;
        }
        MoltObject::from_ptr(name_ptr).bits()
    });
    if MoltObject::from_bits(name_bits).as_ptr().is_none() {
        return 0;
    }
    // molt_module_import owns its own GIL entry and returns an owned module
    // reference; import failures stay in the runtime pending-exception state
    // so the ABI-side module-init diagnostics can drain the real error.
    let module_bits =
        with_gil(|py| crate::builtins::modules::molt_module_import_attached_body(py, name_bits));
    with_gil(|_py| dec_ref_bits(_py, name_bits));
    match MoltObject::from_bits(module_bits).as_ptr() {
        Some(_) => module_bits,
        None => 0,
    }
}

unsafe extern "C" fn hook_exception_pending() -> std::os::raw::c_int {
    with_gil(|_py| crate::exception_pending(_py) as std::os::raw::c_int)
}

unsafe extern "C" fn hook_report_unraisable(
    context_bits: u64,
    type_bits: u64,
    value_bits: u64,
    traceback_bits: u64,
    message: *const u8,
    message_len: usize,
    err_msg: *const u8,
    err_msg_len: usize,
    has_err_msg: c_int,
) {
    let message = if message.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(message, message_len) }
    };
    let err_msg = if has_err_msg != 0 {
        if err_msg.is_null() {
            Some("")
        } else {
            std::str::from_utf8(unsafe { std::slice::from_raw_parts(err_msg, err_msg_len) }).ok()
        }
    } else {
        None
    };
    let fallback = || {
        let text = std::str::from_utf8(message).unwrap_or("<non-UTF-8 C API exception>");
        eprintln!(
            "Exception ignored in C API callback (type=0x{type_bits:x}, context=0x{context_bits:x}): {text}"
        );
    };
    with_gil(|_py| {
        let owned_message_bits = if crate::obj_from_bits(value_bits).is_none() {
            let msg_ptr = crate::alloc_string(_py, message);
            if msg_ptr.is_null() {
                fallback();
                return;
            }
            Some(MoltObject::from_ptr(msg_ptr).bits())
        } else {
            None
        };
        let payload_bits = owned_message_bits.unwrap_or(value_bits);
        if crate::builtins::exceptions::exception_is_instance(_py, value_bits) {
            if !crate::obj_from_bits(traceback_bits).is_none() {
                let attached =
                    crate::builtins::exceptions::molt_exception_with_traceback_attached_body(
                        _py,
                        value_bits,
                        traceback_bits,
                    );
                if !crate::obj_from_bits(attached).is_none() {
                    crate::dec_ref_bits(_py, attached);
                }
            }
            crate::builtins::exceptions::report_captured_unraisable(
                _py,
                context_bits,
                value_bits,
                err_msg,
            );
            return;
        }
        let args_ptr = crate::alloc_tuple(_py, &[payload_bits]);
        if args_ptr.is_null() {
            if let Some(bits) = owned_message_bits {
                crate::dec_ref_bits(_py, bits);
            }
            fallback();
            return;
        }
        let args_bits = MoltObject::from_ptr(args_ptr).bits();
        let class_bits = if crate::obj_from_bits(type_bits).as_ptr().is_some() {
            type_bits
        } else {
            crate::exception_class_bits(_py, BuiltinExc::RuntimeError)
        };
        let exc_ptr = crate::alloc_exception_from_class_bits(_py, class_bits, args_bits);
        crate::dec_ref_bits(_py, args_bits);
        if let Some(bits) = owned_message_bits {
            crate::dec_ref_bits(_py, bits);
        }
        if exc_ptr.is_null() {
            fallback();
            return;
        }
        let exc_bits = MoltObject::from_ptr(exc_ptr).bits();
        if !crate::obj_from_bits(traceback_bits).is_none() {
            let attached = crate::builtins::exceptions::molt_exception_with_traceback_attached_body(
                _py,
                exc_bits,
                traceback_bits,
            );
            if !crate::obj_from_bits(attached).is_none() {
                crate::dec_ref_bits(_py, attached);
            }
        }
        crate::builtins::exceptions::report_captured_unraisable(
            _py,
            context_bits,
            exc_bits,
            err_msg,
        );
        crate::dec_ref_bits(_py, exc_bits);
    });
}

// ── Numeric protocol (PyNumber_*) ─────────────────────────────────────────
//
// The single numeric authority is the runtime's `PyNumber_*` compat functions
// (`crate::c_api::PyNumber_*`), which delegate to `molt_add`/`molt_pow`/etc.
// with arbitrary-precision int promotion, float coercion, operator-overload
// dispatch, and CPython-shaped exceptions. Each returns result handle bits or
// `0` with a pending runtime exception on error. These hooks are a thin routing
// layer; they perform NO arithmetic themselves.

fn runtime_exception_field(field: u32) -> Option<crate::builtins::exceptions::ExceptionFieldSlot> {
    use crate::builtins::exceptions::ExceptionFieldSlot;
    use molt_cpython_abi::ExceptionField;
    Some(match ExceptionField::from_abi(field)? {
        ExceptionField::Cause => ExceptionFieldSlot::Cause,
        ExceptionField::Context => ExceptionFieldSlot::Context,
        ExceptionField::Traceback => ExceptionFieldSlot::Traceback,
        ExceptionField::Args => ExceptionFieldSlot::Args,
    })
}

/// Canonical exception normalization for the C error indicator. The ABI has
/// already shaped `_PyErr_CreateException`'s args tuple; invoke the requested
/// managed class through the same call/bind authority as ordinary Python so
/// custom `__new__`/`__init__` and constructor validation remain authoritative.
unsafe extern "C" fn hook_exception_set_field(
    exception_bits: u64,
    field: u32,
    value_bits: u64,
    has_value: c_int,
) -> c_int {
    with_gil(|_py| {
        let Some(field) = runtime_exception_field(field) else {
            return -1;
        };
        let value_bits = if has_value == 0 {
            MoltObject::none().bits()
        } else {
            value_bits
        };
        crate::builtins::exceptions::exception_replace_field_bits(
            _py,
            exception_bits,
            field,
            value_bits,
        )
        .map_or(-1, |()| 0)
    })
}

unsafe extern "C" fn hook_exception_get_field(
    exception_bits: u64,
    field: u32,
) -> OwnedHandleResult {
    with_gil(|_py| {
        let Some(field) = runtime_exception_field(field) else {
            return OwnedHandleResult::error();
        };
        let Some(exception_ptr) = crate::obj_from_bits(exception_bits).as_ptr() else {
            return OwnedHandleResult::error();
        };
        if unsafe { crate::object_type_id(exception_ptr) } != crate::TYPE_ID_EXCEPTION {
            return OwnedHandleResult::error();
        }
        let value_bits = match field {
            crate::builtins::exceptions::ExceptionFieldSlot::Cause => unsafe {
                crate::exception_cause_bits(exception_ptr)
            },
            crate::builtins::exceptions::ExceptionFieldSlot::Context => unsafe {
                crate::exception_context_bits(exception_ptr)
            },
            crate::builtins::exceptions::ExceptionFieldSlot::Traceback => {
                let Some(traceback) =
                    crate::exception_materialize_traceback_bits(_py, exception_ptr)
                else {
                    return OwnedHandleResult::error();
                };
                traceback
            }
            crate::builtins::exceptions::ExceptionFieldSlot::Args => {
                let Some(args) = crate::exception_materialized_args_bits(_py, exception_ptr) else {
                    return OwnedHandleResult::error();
                };
                args
            }
            crate::builtins::exceptions::ExceptionFieldSlot::Dict
            | crate::builtins::exceptions::ExceptionFieldSlot::Notes => {
                unreachable!("runtime_exception_field admits only the public C exception fields")
            }
        };
        if !matches!(field, crate::builtins::exceptions::ExceptionFieldSlot::Args)
            && crate::obj_from_bits(value_bits).is_none()
        {
            return OwnedHandleResult::missing();
        }
        if crate::obj_from_bits(value_bits).is_none() {
            return OwnedHandleResult::error();
        }
        crate::inc_ref_bits(_py, value_bits);
        OwnedHandleResult::ok(value_bits)
    })
}

unsafe extern "C" fn hook_runtime_class_borrowed(value_bits: u64) -> BorrowedHandleResult {
    with_gil(|_py| {
        let class_bits = crate::builtins::type_ops::type_of_bits(_py, value_bits);
        // Class lookup is also used while matching an already-pending error;
        // a pre-existing exception does not invalidate a borrowed class edge.
        if class_bits == 0 {
            BorrowedHandleResult::error()
        } else {
            BorrowedHandleResult::ok(class_bits)
        }
    })
}

/// Return the immutable physical layout discriminator without materializing
/// any Python field or allocating a sidecar. The ABI bridge calls this for
/// both exception instances and their runtime class identities.
unsafe extern "C" fn hook_exception_layout_kind(exception_or_class_bits: u64) -> u8 {
    with_gil(|_py| unsafe {
        crate::builtins::exceptions::exception_layout_kind_from_bits(_py, exception_or_class_bits)
    })
}

/// Native `BaseExceptionGroup.__new__` admission through the runtime group
/// authority; the C allocator keeps the physical layout and field owners.
unsafe extern "C" fn hook_exception_group_admit(
    request: u32,
    type_name: *const std::os::raw::c_char,
    args_bits: u64,
    out: *mut molt_cpython_abi::hooks::ExceptionGroupAdmission,
) -> c_int {
    if out.is_null() {
        return -1;
    }
    let Some(request) = molt_cpython_abi::hooks::ExceptionGroupRequest::from_abi(request) else {
        return -1;
    };
    let name = if type_name.is_null() {
        &[][..]
    } else {
        unsafe { CStr::from_ptr(type_name) }.to_bytes()
    };
    with_gil(|_py| {
        let Some((admission, narrow)) = crate::builtins::exceptions::exception_group_admit_native(
            _py, request, name, args_bits,
        ) else {
            return -1;
        };
        unsafe { out.write(admission) };
        c_int::from(narrow)
    })
}

unsafe extern "C" fn hook_exception_snapshot(
    exception_bits: u64,
    out: *mut ExceptionSnapshot,
) -> c_int {
    if out.is_null() {
        return -1;
    }
    unsafe { out.write(ExceptionSnapshot::default()) };
    with_gil(|_py| {
        let Some(exception_ptr) = crate::obj_from_bits(exception_bits).as_ptr() else {
            return -1;
        };
        if unsafe { crate::object_type_id(exception_ptr) } != crate::TYPE_ID_EXCEPTION {
            return -1;
        }
        let Some(args) = crate::exception_materialized_args_bits(_py, exception_ptr) else {
            return -1;
        };
        if crate::obj_from_bits(args).is_none() {
            return -1;
        }
        let args = crate::builtins::exceptions::ExceptionValue::pin(_py, args);
        let Some(traceback) = crate::exception_materialize_traceback_bits(_py, exception_ptr)
        else {
            return -1;
        };
        let dict = unsafe { crate::exception_dict_bits(exception_ptr) };
        let notes = unsafe { crate::exception_notes_bits(exception_ptr) };
        let context = unsafe { crate::exception_context_bits(exception_ptr) };
        let cause = unsafe { crate::exception_cause_bits(exception_ptr) };
        let suppress =
            crate::obj_from_bits(unsafe { crate::exception_suppress_bits(exception_ptr) })
                .as_bool()
                .unwrap_or(false);
        let typed = unsafe {
            crate::builtins::exceptions::exception_capture_typed_snapshot(_py, exception_ptr)
        };
        let mut snapshot = ExceptionSnapshot {
            present_mask: EXCEPTION_SNAPSHOT_ARGS,
            typed_present_mask: typed.present_mask,
            layout_kind: typed.layout_kind as u8,
            suppress_context: u32::from(suppress),
            args: args.into_bits(),
            typed_handles: typed.handles,
            unicode_start: typed.unicode_start,
            unicode_end: typed.unicode_end,
            os_error_written: typed.os_error_written,
            ..ExceptionSnapshot::default()
        };
        for (mask, bits, slot) in [
            (EXCEPTION_SNAPSHOT_DICT, dict, &raw mut snapshot.dict),
            (EXCEPTION_SNAPSHOT_NOTES, notes, &raw mut snapshot.notes),
            (
                EXCEPTION_SNAPSHOT_TRACEBACK,
                traceback,
                &raw mut snapshot.traceback,
            ),
            (
                EXCEPTION_SNAPSHOT_CONTEXT,
                context,
                &raw mut snapshot.context,
            ),
            (EXCEPTION_SNAPSHOT_CAUSE, cause, &raw mut snapshot.cause),
        ] {
            let present = if mask == EXCEPTION_SNAPSHOT_NOTES {
                !crate::builtins::exceptions::exception_field_is_missing(bits)
            } else {
                !crate::obj_from_bits(bits).is_none()
            };
            if present {
                snapshot.present_mask |= mask;
                inc_ref_bits(_py, bits);
                unsafe { *slot = bits };
            }
        }
        unsafe { out.write(snapshot) };
        0
    })
}

unsafe extern "C" fn hook_exception_commit_snapshot(
    exception_bits: u64,
    snapshot: *const ExceptionSnapshot,
) -> c_int {
    if snapshot.is_null() {
        return -1;
    }
    let snapshot = unsafe { *snapshot };
    let Some(layout_kind) = snapshot.validated_layout(None) else {
        return -1;
    };
    let [dict, args, notes, traceback, context, cause] = snapshot.base_fields();
    // Notes accept every Python object, including None. The remaining common
    // fields normalize runtime None to absence and enforce their field types.
    if [dict, args, traceback, context, cause]
        .into_iter()
        .flatten()
        .any(|bits| crate::obj_from_bits(bits).is_none())
    {
        return -1;
    }
    let [dict, args, traceback, context, cause] = [dict, args, traceback, context, cause]
        .map(|bits| bits.unwrap_or(MoltObject::none().bits()));
    let notes = notes.unwrap_or_else(crate::builtins::exceptions::exception_field_missing_bits);
    with_gil(|_py| {
        let Some(exception_ptr) = crate::obj_from_bits(exception_bits).as_ptr() else {
            return -1;
        };
        if unsafe { crate::object_type_id(exception_ptr) } != crate::TYPE_ID_EXCEPTION {
            return -1;
        }
        if unsafe { crate::builtins::exceptions::exception_layout_kind(exception_ptr) }
            != layout_kind
        {
            return -1;
        }
        let valid_args = crate::obj_from_bits(args)
            .as_ptr()
            .is_some_and(|ptr| unsafe { crate::object_type_id(ptr) } == TYPE_ID_TUPLE);
        let valid_dict = crate::obj_from_bits(dict).is_none()
            || crate::obj_from_bits(dict)
                .as_ptr()
                .is_some_and(|ptr| unsafe { crate::object_type_id(ptr) } == TYPE_ID_DICT);
        let valid_chain = |bits: u64| {
            crate::obj_from_bits(bits).is_none()
                || crate::builtins::exceptions::exception_is_instance(_py, bits)
        };
        let valid_traceback = crate::obj_from_bits(traceback).is_none()
            || (crate::builtin_classes(_py).traceback != 0
                && crate::isinstance_bits(_py, traceback, crate::builtin_classes(_py).traceback));
        if !valid_args
            || !valid_dict
            || !valid_chain(context)
            || !valid_chain(cause)
            || !valid_traceback
        {
            return -1;
        }
        let typed = crate::builtins::exceptions::ExceptionTypedSnapshotState {
            layout_kind,
            present_mask: snapshot.typed_present_mask,
            handles: snapshot.typed_handles,
            unicode_start: snapshot.unicode_start,
            unicode_end: snapshot.unicode_end,
            os_error_written: snapshot.os_error_written,
        };
        // Nothing below this point can fail. Pin all new edges, publish every
        // public field as one GIL-serialized transaction, then release the old
        // graph. A rejected snapshot leaves the exception byte-for-byte intact.
        unsafe {
            crate::builtins::exceptions::exception_commit_snapshot_unchecked(
                _py,
                exception_ptr,
                [dict, args, notes, traceback, context, cause],
                snapshot.suppress_context != 0,
                &typed,
            )
        };
        0
    })
}

unsafe extern "C" fn hook_object_classinfo_match(
    operation: molt_cpython_abi::hooks::ClassInfoOperation,
    value: u64,
    classinfo: u64,
) -> c_int {
    with_gil(|py| {
        let matched = match operation {
            molt_cpython_abi::hooks::ClassInfoOperation::Instance => {
                crate::isinstance_runtime(py, value, classinfo)
            }
            molt_cpython_abi::hooks::ClassInfoOperation::Subclass => {
                crate::issubclass_runtime(py, value, classinfo)
            }
        };
        matched.map_or(-1, c_int::from)
    })
}

unsafe extern "C" fn hook_type_is_subtype(subclass_bits: u64, class_bits: u64) -> c_int {
    with_gil(|_py| c_int::from(crate::issubclass_bits(subclass_bits, class_bits)))
}

unsafe extern "C" fn hook_take_pending_exception(
    actual_class_bits: *mut u64,
    traceback_bits: *mut u64,
) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(__entry_py, {
        if actual_class_bits.is_null() || traceback_bits.is_null() {
            return OwnedHandleResult::error();
        }
        unsafe {
            *actual_class_bits = 0;
            *traceback_bits = 0;
        }
        let exception_bits =
            crate::builtins::exceptions::molt_exception_last_pending_attached_body(__entry_py);
        let Some(_) = crate::obj_from_bits(exception_bits).as_ptr() else {
            return OwnedHandleResult::error();
        };
        // Detach the original pending edge while lazily materializing traceback.
        // Any failure then leaves its new exact exception pending instead of being
        // mistaken for the original indicator or cleared at the end.
        let _ = crate::builtins::exceptions::molt_exception_clear_attached_body(__entry_py);
        let captured = with_gil(|_py| {
            let class = crate::builtins::exceptions::exception_class(_py, exception_bits)?;
            let trace = crate::builtins::exceptions::exception_traceback(_py, exception_bits)?;
            if crate::exception_pending(_py) {
                return None;
            }
            Some((class.into_bits(), trace.into_bits()))
        });
        let Some((class_bits, trace_bits)) = captured else {
            with_gil(|_py| crate::dec_ref_bits(_py, exception_bits));
            return OwnedHandleResult::error();
        };
        unsafe {
            *actual_class_bits = class_bits;
            *traceback_bits = if crate::obj_from_bits(trace_bits).is_none() {
                0
            } else {
                trace_bits
            };
        }
        OwnedHandleResult::ok(exception_bits)
    })
}

unsafe extern "C" fn hook_memory_error() {
    with_gil(crate::record_memory_error_without_allocation);
}

unsafe extern "C" fn hook_pending_exception_class() -> molt_cpython_abi::hooks::PendingExceptionClass
{
    with_gil(crate::builtins::exceptions::pending_exception_class)
}

unsafe extern "C" fn hook_clear_pending_exception() {
    crate::with_gil_entry_nopanic!(__entry_py, {
        let exception_bits =
            crate::builtins::exceptions::molt_exception_clear_attached_body(__entry_py);
        with_gil(|_py| {
            if !crate::obj_from_bits(exception_bits).is_none() {
                crate::dec_ref_bits(_py, exception_bits);
            }
        });
    })
}

unsafe extern "C" fn hook_with_saved_pending_exception(
    callback: molt_cpython_abi::hooks::SavedExceptionCallback,
    context: *mut std::ffi::c_void,
) {
    with_gil(|py| {
        crate::builtins::exceptions::with_saved_raised_exception(py, || {
            // The ABI trampoline catches unwind before crossing this C boundary.
            // Success restores the saved owner; failure selects the new state.
            unsafe { callback(context) == 0 }
        });
    });
}

unsafe extern "C" fn hook_handled_exception_get() -> OwnedHandleResult {
    with_gil(|_py| {
        let Some(bits) = crate::builtins::exceptions::exception_context_active_bits() else {
            return OwnedHandleResult::missing();
        };
        crate::inc_ref_bits(_py, bits);
        OwnedHandleResult::ok(bits)
    })
}

unsafe extern "C" fn hook_handled_exception_set(owned_exception_bits: u64) -> c_int {
    with_gil(|_py| {
        if owned_exception_bits == 0 {
            crate::builtins::exceptions::exception_context_set_abi(_py, MoltObject::none().bits());
            return 0;
        }
        // CPython deliberately accepts any PyObject here: this API directly
        // replaces the thread state's handled-value slot without validating
        // that the value is a BaseException instance.
        crate::builtins::exceptions::exception_context_set_abi(_py, owned_exception_bits);
        crate::dec_ref_bits(_py, owned_exception_bits);
        0
    })
}

/// Binary numeric op. `op` matches [`molt_cpython_abi::NumberBinaryOp`].
unsafe extern "C" fn hook_number_binary_op(
    op: u32,
    mode: u32,
    a_bits: u64,
    b_bits: u64,
) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(py, {
        use molt_cpython_abi::{NumberBinaryOp, NumberOperationMode};
        let Some(mode) = NumberOperationMode::from_abi(mode) else {
            return with_gil(|py| {
                crate::raise_exception::<u64>(
                    py,
                    BuiltinExc::SystemError,
                    "PyNumber binary op: unknown mode discriminant",
                );
                OwnedHandleResult::error()
            });
        };
        let bits = match NumberBinaryOp::from_abi(op) {
            Some(NumberBinaryOp::Add) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_Add(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_add_attached_body(py, a_bits, b_bits)
                }
            },
            Some(NumberBinaryOp::Subtract) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_Subtract(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_sub_attached_body(py, a_bits, b_bits)
                }
            },
            Some(NumberBinaryOp::Multiply) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_Multiply(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_mul_attached_body(py, a_bits, b_bits)
                }
            },
            Some(NumberBinaryOp::TrueDivide) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_TrueDivide(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_div_attached_body(py, a_bits, b_bits)
                }
            },
            Some(NumberBinaryOp::FloorDivide) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_FloorDivide(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_floordiv_attached_body(
                        py, a_bits, b_bits,
                    )
                }
            },
            Some(NumberBinaryOp::Remainder) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_Remainder(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_mod_attached_body(py, a_bits, b_bits)
                }
            },
            Some(NumberBinaryOp::Lshift) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_Lshift(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_lshift_attached_body(py, a_bits, b_bits)
                }
            },
            Some(NumberBinaryOp::Rshift) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_Rshift(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_rshift_attached_body(py, a_bits, b_bits)
                }
            },
            Some(NumberBinaryOp::And) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_And(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_bit_and_attached_body(py, a_bits, b_bits)
                }
            },
            Some(NumberBinaryOp::Or) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_Or(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_bit_or_attached_body(py, a_bits, b_bits)
                }
            },
            Some(NumberBinaryOp::Xor) => match mode {
                NumberOperationMode::Normal => crate::c_api::PyNumber_Xor(a_bits, b_bits),
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_bit_xor_attached_body(py, a_bits, b_bits)
                }
            },
            Some(NumberBinaryOp::MatrixMultiply) => match mode {
                NumberOperationMode::Normal => {
                    crate::c_api::PyNumber_MatrixMultiply(a_bits, b_bits)
                }
                NumberOperationMode::InPlace => {
                    crate::object::ops_arith::molt_inplace_matmul_attached_body(py, a_bits, b_bits)
                }
            },
            None => with_gil(|py| {
                crate::raise_exception::<u64>(
                    py,
                    BuiltinExc::SystemError,
                    "PyNumber binary op: unknown operation discriminant",
                )
            }),
        };
        owned_result_from_pending(bits)
    })
}

/// Unary numeric op. `op` matches [`molt_cpython_abi::NumberUnaryOp`].
unsafe extern "C" fn hook_number_unary_op(op: u32, a_bits: u64) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(__entry_py, {
        use molt_cpython_abi::NumberUnaryOp;
        let bits = match NumberUnaryOp::from_abi(op) {
            Some(NumberUnaryOp::Negative) => crate::c_api::PyNumber_Negative(a_bits),
            Some(NumberUnaryOp::Positive) => crate::c_api::PyNumber_Positive(a_bits),
            Some(NumberUnaryOp::Absolute) => crate::c_api::PyNumber_Absolute(a_bits),
            Some(NumberUnaryOp::Invert) => crate::c_api::PyNumber_Invert(a_bits),
            Some(NumberUnaryOp::Float) => {
                crate::molt_float_from_obj_attached_body(__entry_py, a_bits)
            }
            Some(NumberUnaryOp::Long) => crate::molt_int_from_obj_attached_body(
                __entry_py,
                a_bits,
                MoltObject::none().bits(),
                MoltObject::from_bool(false).bits(),
            ),
            Some(NumberUnaryOp::FloatAsDouble) => with_gil(|py| {
                crate::builtins::numbers::float_as_double(py, a_bits).map_or_else(
                    || MoltObject::none().bits(),
                    |value| crate::object::ops::float_result_bits(py, value),
                )
            }),
            Some(NumberUnaryOp::Index) => {
                with_gil(|py| crate::builtins::numbers::index_from_object(py, a_bits))
            }
            None => with_gil(|_py| {
                crate::raise_exception::<u64>(
                    _py,
                    BuiltinExc::SystemError,
                    "PyNumber unary op: unknown operation discriminant",
                )
            }),
        };
        owned_result_from_pending(bits)
    })
}

/// Ternary power `pow(base, exp, modulus)`. Only canonical None means two-arg
/// pow; zero bits are a present float modulus and retain normal type checking.
unsafe extern "C" fn hook_number_power(
    mode: u32,
    a_bits: u64,
    b_bits: u64,
    mod_bits: u64,
) -> OwnedHandleResult {
    let Some(mode) = molt_cpython_abi::NumberOperationMode::from_abi(mode) else {
        return with_gil(|py| {
            crate::raise_exception::<u64>(
                py,
                BuiltinExc::SystemError,
                "PyNumber power: unknown mode discriminant",
            );
            OwnedHandleResult::error()
        });
    };
    let bits = crate::object::ops_arith::number_power(
        a_bits,
        b_bits,
        mod_bits,
        mode == molt_cpython_abi::NumberOperationMode::InPlace,
    );
    owned_result_from_pending(bits)
}

unsafe extern "C" fn hook_target_python_version()
-> molt_obj_model::python_version::PythonVersionInfo {
    with_gil(|py| crate::object::ops_sys::runtime_target_python_info(crate::runtime_state(py)))
}

/// Dict copy/keys/values. `op` matches [`molt_cpython_abi::DictOp`]. Routes to
/// the runtime dict authority; returns 0 with a pending exception on error.
unsafe extern "C" fn hook_dict_op(op: u32, dict_bits: u64) -> u64 {
    crate::with_gil_entry_nopanic!(__entry_py, {
        use molt_cpython_abi::DictOp;
        match DictOp::from_abi(op) {
            Some(DictOp::MappingKeys) => crate::c_api::PyMapping_Keys(dict_bits),
            Some(DictOp::MappingValues) => crate::c_api::PyMapping_Values(dict_bits),
            Some(DictOp::MappingItems) => crate::c_api::PyMapping_Items(dict_bits),
            Some(DictOp::Copy) => crate::c_api::PyDict_Copy(dict_bits),
            Some(DictOp::Keys) => crate::c_api::PyDict_Keys(dict_bits),
            Some(DictOp::Values) => crate::c_api::PyDict_Values(dict_bits),
            Some(DictOp::Items) => crate::c_api::PyDict_Items(dict_bits),
            Some(DictOp::Clear) => {
                let result = crate::molt_dict_clear_attached_body(__entry_py, dict_bits);
                if with_gil(crate::exception_pending) {
                    0
                } else {
                    result
                }
            }
            None => with_gil(|_py| {
                crate::raise_exception::<u64>(
                    _py,
                    BuiltinExc::SystemError,
                    "PyDict op: unknown operation discriminant",
                )
            }),
        }
    })
}

unsafe extern "C" fn hook_set_op(op: u32, set_bits: u64) -> OwnedHandleResult {
    use molt_cpython_abi::SetOp;
    with_gil(|py| {
        let result = match SetOp::from_abi(op) {
            Some(SetOp::Pop) => crate::object::ops_set::set_pop(py, set_bits),
            Some(SetOp::Clear) => {
                if crate::c_api::PySet_Clear(set_bits) == 0 {
                    Ok(MoltObject::none().bits())
                } else {
                    Err(())
                }
            }
            None => {
                crate::raise_exception::<()>(
                    py,
                    BuiltinExc::SystemError,
                    "PySet op: unknown operation discriminant",
                );
                Err(())
            }
        };
        match result {
            Ok(bits) => OwnedHandleResult::ok(bits),
            Err(()) => OwnedHandleResult::error(),
        }
    })
}

// ── Set protocol (PySet_*) ────────────────────────────────────────────────
//
// These hooks route to the runtime set operations and their `PySet_*` compat
// entry points. The shared hash table owns deduplication, membership and
// mutation; the hooks transport each operation's explicit completion status.

/// One tagged constructor ingress for both mutable and frozen sets.
unsafe extern "C" fn hook_set_new(iterable: BorrowedHandleResult, frozen: bool) -> u64 {
    let iterable = match iterable.decode() {
        DecodedHandleResult::Ok(bits) => Some(bits),
        DecodedHandleResult::Missing => None,
        DecodedHandleResult::Error => return 0,
    };
    crate::c_api::new_set_from_iterable(iterable, frozen)
}

/// `PySet_Size(anyset)` — element count, or -1 with a pending exception.
unsafe extern "C" fn hook_set_size(set_bits: u64) -> c_int {
    // PySet_Size returns isize; the ABI hook narrows to c_int. A set never holds
    // more than isize::MAX elements, and the only out-of-band value is -1
    // (error), which round-trips through c_int unchanged.
    crate::c_api::PySet_Size(set_bits) as c_int
}

/// `PySet_Contains(anyset, key)` — 1 / 0 / -1.
unsafe extern "C" fn hook_set_contains(set_bits: u64, key_bits: u64) -> c_int {
    crate::c_api::PySet_Contains(set_bits, key_bits)
}

/// `PySet_Add(set, key)` — 0 on success, -1 on error.
unsafe extern "C" fn hook_set_add(set_bits: u64, key_bits: u64) -> c_int {
    crate::c_api::PySet_Add(set_bits, key_bits)
}

/// `PySet_Discard(set, key)` — 1 (removed) / 0 (absent) / -1 (error).
unsafe extern "C" fn hook_set_discard(set_bits: u64, key_bits: u64) -> c_int {
    crate::c_api::PySet_Discard(set_bits, key_bits)
}

/// dir() owns special lookup, result materialization and sorting for both
/// managed objects and existing foreign wrappers. Errors cross as owned status.
unsafe extern "C" fn hook_object_dir(obj_bits: u64) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(__entry_py, {
        owned_result_from_pending(crate::molt_dir_builtin_attached_body(__entry_py, obj_bits))
    })
}

unsafe extern "C" fn hook_bytes_join(separator_bits: u64, items_bits: u64) -> OwnedHandleResult {
    with_gil(|py| {
        owned_result_from_pending(crate::object::ops_bytes::molt_bytes_join_attached_body(
            py,
            separator_bits,
            items_bits,
        ))
    })
}

unsafe extern "C" fn hook_call_iter_new(
    callable_bits: u64,
    sentinel_bits: u64,
) -> OwnedHandleResult {
    with_gil(|py| {
        owned_result_from_pending(crate::object::ops_iter::call_iter_new(
            py,
            callable_bits,
            sentinel_bits,
        ))
    })
}

unsafe extern "C" fn hook_object_bytes(obj_bits: u64, special: bool) -> OwnedHandleResult {
    with_gil(|py| {
        owned_result_from_pending(crate::object::ops_bytes::bytes_from_object(
            py, obj_bits, special,
        ))
    })
}

unsafe extern "C" fn hook_memoryview_new(bits: u64) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(__entry_py, {
        owned_result_from_pending(
            crate::object::ops_memoryview::molt_memoryview_new_attached_body(__entry_py, bits),
        )
    })
}
unsafe extern "C" fn hook_memoryview_release(bits: u64) -> OwnedHandleResult {
    crate::with_gil_entry_nopanic!(__entry_py, {
        owned_result_from_pending(
            crate::object::ops_memoryview::molt_memoryview_release_attached_body(__entry_py, bits),
        )
    })
}
unsafe extern "C" fn hook_memoryview_from_buffer(
    view: *const MoltBufferView,
    format: *const std::ffi::c_char,
    lease: *const std::ffi::c_void,
    restricted: bool,
) -> OwnedHandleResult {
    with_gil(|py| {
        if view.is_null() {
            crate::raise_exception::<u64>(
                py,
                BuiltinExc::SystemError,
                "null memoryview descriptor",
            );
            return OwnedHandleResult::error();
        }
        let result = unsafe {
            crate::object::memoryview::from_native_descriptor(
                py,
                &*view,
                format,
                lease
                    .cast::<molt_cpython_abi::api::memory::MemoryViewLease>()
                    .as_ref()
                    .map(|lease| {
                        lease
                            .clone_with_policy::<crate::object::foreign::NativeReferenceRetirement>(
                            )
                    }),
            )
        };
        if restricted
            && !crate::exception_pending(py)
            && let Some(pointer) = MoltObject::from_bits(result).as_ptr()
        {
            unsafe {
                let view = &mut *crate::memoryview_ptr(pointer);
                view.kind = view.kind.restrict();
            }
        }
        owned_result_from_pending(result)
    })
}
unsafe extern "C" fn hook_memoryview_snapshot(
    bits: u64,
    output: *mut molt_cpython_abi::hooks::MemoryViewSnapshot,
) -> molt_cpython_abi::hooks::MemoryViewSnapshotStatus {
    use molt_cpython_abi::hooks::{MemoryViewSnapshot, MemoryViewSnapshotStatus};
    with_gil(|py| unsafe {
        let fail = |message| {
            if !output.is_null() {
                output.write(MemoryViewSnapshot::default());
            }
            if !crate::exception_pending(py) {
                crate::raise_exception::<u64>(py, BuiltinExc::SystemError, message);
            }
            MemoryViewSnapshotStatus::Error
        };
        if output.is_null() {
            return fail("null memoryview snapshot output");
        }
        let Some(ptr) = crate::obj_from_bits(bits).as_ptr() else {
            return fail("memoryview snapshot requires a memoryview");
        };
        if crate::object_type_id(ptr) != crate::TYPE_ID_MEMORYVIEW {
            return fail("memoryview snapshot requires a memoryview");
        }
        if crate::memoryview_released(ptr) {
            output.write(MemoryViewSnapshot::default());
            return MemoryViewSnapshotStatus::Released;
        }
        let Some(format_ptr) = crate::obj_from_bits(crate::memoryview_format_bits(ptr))
            .as_ptr()
            .filter(|ptr| crate::object_type_id(*ptr) == TYPE_ID_STRING)
        else {
            return fail("memoryview has no valid format");
        };
        let mut descriptor = MoltBufferView::default();
        if crate::object::ops_memoryview::molt_buffer_export_attached_body(
            py,
            bits,
            &raw mut descriptor,
        ) != 0
        {
            return fail("memoryview snapshot export failed");
        }
        let view = &*crate::memoryview_ptr(ptr);
        let Ok(exports) = isize::try_from(view.exports.count()) else {
            return fail("memoryview export count exceeds Py_ssize_t");
        };
        output.write(MemoryViewSnapshot {
            descriptor,
            native_base: view
                .native_lease
                .as_ref()
                .map_or(std::ptr::null_mut(), |lease| lease.owner()),
            format: crate::string_bytes(format_ptr),
            format_len: crate::string_len(format_ptr),
            exports,
            restricted: view.kind.restricted(),
        });
        MemoryViewSnapshotStatus::Live
    })
}

/// Read the existing declared callable identity without public attribute lookup,
/// executable-name guessing, or a second builtin symbol table. Native metadata
/// is read-only to Python; ordinary functions cannot acquire native kind/owner
/// identity by assigning __name__ or __objclass__.
pub(crate) unsafe fn builtin_slot_owner(
    py: &crate::PyToken<'_>,
    descriptor: u64,
    name: crate::NameId,
) -> Option<u64> {
    use crate::builtins::functions::native_callable::NativeCallableKind;
    use crate::object::function_metadata::FunctionMetadataField;
    let constructor = name == crate::NameId::DunderNew;
    unsafe {
        let function = crate::obj_from_bits(descriptor)
            .as_ptr()
            .filter(|p| object_type_id(*p) == crate::TYPE_ID_FUNCTION)?;
        let expected = if constructor {
            NativeCallableKind::Function
        } else {
            NativeCallableKind::WrapperDescriptor
        };
        if NativeCallableKind::from_class(py, crate::object_class_bits(function)) != Some(expected)
        {
            return None;
        }
        let name_bits = FunctionMetadataField::Name.load(function)?;
        let canonical = crate::runtime_state(py)
            .names
            .slot(name)
            .load(std::sync::atomic::Ordering::Acquire);
        if (canonical == 0 || name_bits != canonical)
            && crate::object::ops_format::with_string_bytes(
                crate::obj_from_bits(name_bits),
                crate::NameId::from_bytes,
            )
            .flatten()
                != Some(name)
        {
            return None;
        }
        let owner_field = if constructor {
            FunctionMetadataField::SelfValue
        } else {
            FunctionMetadataField::Owner
        };
        let owner = owner_field.load(function)?;
        // object construction also shares the existing executable identity
        // boundary used by the runtime constructor argument policy.
        if constructor
            && owner == crate::builtin_classes(py).object
            && !crate::call::type_policy::callable_matches_runtime_symbol(
                Some(descriptor),
                fn_key!(molt_object_new_bound),
            )
        {
            return None;
        }
        if crate::obj_from_bits(owner)
            .as_ptr()
            .is_some_and(|p| object_type_id(p) == crate::TYPE_ID_TYPE)
        {
            Some(owner)
        } else {
            None
        }
    }
}

unsafe extern "C" fn hook_builtin_slot_owner(descriptor: u64, name: u16) -> BorrowedHandleResult {
    let Some(name) = crate::NameId::from_raw(name) else {
        return BorrowedHandleResult::missing();
    };
    with_gil(|py| unsafe {
        match builtin_slot_owner(py, descriptor, name) {
            Some(owner) => BorrowedHandleResult::ok(owner),
            None => BorrowedHandleResult::missing(),
        }
    })
}

/// C type namespaces share the runtime declaration and raw MRO authorities.
unsafe extern "C" fn hook_type_metadata(
    type_bits: u64,
    field: molt_cpython_abi::hooks::TypeMetadataField,
) -> OwnedHandleResult {
    use molt_cpython_abi::hooks::TypeMetadataField;
    with_gil(|py| unsafe {
        let Some(class) = crate::obj_from_bits(type_bits)
            .as_ptr()
            .filter(|ptr| object_type_id(*ptr) == crate::TYPE_ID_TYPE)
        else {
            crate::raise_exception::<u64>(py, BuiltinExc::SystemError, "expected runtime type");
            return OwnedHandleResult::error();
        };
        let value = match field {
            TypeMetadataField::StructSequence => {
                let spec =
                    crate::object::class_storage::ClassReferenceSlot::StructSequence.load(class);
                if spec == 0 {
                    return OwnedHandleResult::missing();
                }
                crate::builtins::structseq::assert_spec_shape(spec);
                spec
            }
            TypeMetadataField::Name => crate::class_name_bits(class),
            TypeMetadataField::FullyQualifiedName => {
                let name = crate::builtins::classes::class_fully_qualified_name(py, type_bits);
                let ptr = crate::alloc_string(py, &name);
                if ptr.is_null() {
                    return OwnedHandleResult::error();
                }
                return OwnedHandleResult::ok(crate::MoltObject::from_ptr(ptr).bits());
            }
            TypeMetadataField::CName => {
                return match crate::object::class_storage::class_c_name_bits(py, class) {
                    Ok(name) => OwnedHandleResult::ok(name),
                    Err(()) => OwnedHandleResult::error(),
                };
            }
            TypeMetadataField::QualName => {
                let name = crate::class_qualname_bits(class);
                if name == 0 {
                    crate::class_name_bits(class)
                } else {
                    name
                }
            }
            TypeMetadataField::Bases | TypeMetadataField::Mro => {
                let tuple = if field == TypeMetadataField::Bases {
                    crate::class_bases_bits(class)
                } else {
                    crate::class_mro_bits(class)
                };
                if crate::obj_from_bits(tuple)
                    .as_ptr()
                    .is_none_or(|ptr| object_type_id(ptr) != TYPE_ID_TUPLE)
                {
                    crate::raise_exception::<u64>(
                        py,
                        BuiltinExc::SystemError,
                        "runtime type hierarchy is not sealed",
                    );
                    return OwnedHandleResult::error();
                }
                tuple
            }
            TypeMetadataField::NativeProtocolSlots => {
                let Some(protocols) = crate::object::class_storage::class_native_protocols(class)
                else {
                    return OwnedHandleResult::missing();
                };
                crate::MoltObject::from_int(protocols.bits() as i64).bits()
            }
            TypeMetadataField::SemanticFlags => {
                use crate::builtins::functions::native_callable::NativeCallableKind;
                let mut flags = crate::object::class_storage::ClassSemanticPolicy::of(py, class)
                    .cpython_flags()
                    | crate::object::class_storage::class_pattern_flags(class);
                if crate::object::class_storage::class_instances_are_tracked(class) {
                    flags |= molt_cpython_abi::abi_types::Py_TPFLAGS_HAVE_GC;
                }
                let bits = crate::MoltObject::from_ptr(class).bits();
                if bits == crate::builtin_classes(py).function
                    || NativeCallableKind::from_class(py, bits)
                        .is_some_and(NativeCallableKind::is_method_descriptor)
                {
                    flags |= molt_cpython_abi::abi_types::Py_TPFLAGS_METHOD_DESCRIPTOR;
                }
                crate::MoltObject::from_int(flags as i64).bits()
            }
            TypeMetadataField::CreationDoc => {
                let doc = crate::object::class_storage::ClassReferenceSlot::CreationDoc.load(class);
                if doc == 0 {
                    crate::raise_exception::<u64>(
                        py,
                        BuiltinExc::SystemError,
                        "runtime type creation documentation is not sealed",
                    );
                    return OwnedHandleResult::error();
                }
                if crate::obj_from_bits(doc).is_none() {
                    return OwnedHandleResult::missing();
                }
                doc
            }
            TypeMetadataField::NativeSubtype => {
                if !crate::object::native_base::makes_c_objects(class) {
                    return OwnedHandleResult::missing();
                }
                let policy = crate::object::layout::class_slot_policy(class)
                    .expect("a class over a C type captured its slots");
                let names = crate::object::class_layout::storage_slot_names(class);
                let names = crate::alloc_tuple(py, &names);
                if names.is_null() {
                    return OwnedHandleResult::error();
                }
                let names = crate::MoltObject::from_ptr(names).bits();
                let record = crate::alloc_tuple(
                    py,
                    &[
                        names,
                        crate::MoltObject::from_bool(policy.allows_dict).bits(),
                        crate::MoltObject::from_bool(policy.allows_weakref).bits(),
                    ],
                );
                crate::dec_ref_bits(py, names);
                return if record.is_null() {
                    OwnedHandleResult::error()
                } else {
                    OwnedHandleResult::ok(crate::MoltObject::from_ptr(record).bits())
                };
            }
            TypeMetadataField::PythonConstructor => {
                use crate::object::class_storage::ClassConstructor;
                if ClassConstructor::of(class) != ClassConstructor::Python {
                    return OwnedHandleResult::missing();
                }
                crate::MoltObject::from_bool(true).bits()
            }
            TypeMetadataField::SolidOwner => {
                match crate::object::class_layout::class_solid_owner(py, type_bits) {
                    Ok(owner) => owner,
                    Err(()) => return OwnedHandleResult::error(),
                }
            }
            TypeMetadataField::Base => {
                match crate::object::class_layout::class_best_base(py, class) {
                    Ok(Some(base)) => base.direct,
                    Ok(None) => return OwnedHandleResult::missing(),
                    Err(()) => return OwnedHandleResult::error(),
                }
            }
        };
        inc_ref_bits(py, value);
        OwnedHandleResult::ok(value)
    })
}

unsafe extern "C" fn hook_type_dict_borrowed(type_bits: u64) -> BorrowedHandleResult {
    with_gil(|py| unsafe {
        let Some(class) = crate::obj_from_bits(type_bits)
            .as_ptr()
            .filter(|ptr| object_type_id(*ptr) == crate::TYPE_ID_TYPE)
        else {
            crate::raise_exception::<u64>(py, BuiltinExc::SystemError, "expected runtime type");
            return BorrowedHandleResult::error();
        };
        if !crate::builtins::methods::publish_builtin_class_methods(py, type_bits) {
            return BorrowedHandleResult::error();
        }
        let dict = crate::class_dict_bits(class);
        if crate::obj_from_bits(dict)
            .as_ptr()
            .is_none_or(|ptr| object_type_id(ptr) != TYPE_ID_DICT)
        {
            crate::raise_exception::<u64>(
                py,
                BuiltinExc::SystemError,
                "runtime type has no namespace",
            );
            return BorrowedHandleResult::error();
        }
        BorrowedHandleResult::ok(dict)
    })
}

unsafe extern "C" fn hook_type_modified(type_bits: u64) {
    with_gil(|_py| unsafe {
        let class = crate::obj_from_bits(type_bits)
            .as_ptr()
            .filter(|&ptr| {
                object_type_id(ptr) == crate::TYPE_ID_TYPE
                    || crate::object::native_base::view(ptr).is_some()
            })
            .expect("type invalidation requires a live type");
        // Also advances the global MRO dependency epoch, invalidating inherited
        // observations and call/field/protocol caches through the same authority.
        crate::class_bump_layout_version(class);
    });
}

unsafe extern "C" fn hook_type_lookup_borrowed(
    type_bits: u64,
    name_bits: u64,
    search_mro: u8,
) -> BorrowedHandleResult {
    with_gil(|py| unsafe {
        let Some(class) = crate::obj_from_bits(type_bits)
            .as_ptr()
            .filter(|ptr| object_type_id(*ptr) == crate::TYPE_ID_TYPE)
        else {
            crate::raise_exception::<u64>(py, BuiltinExc::SystemError, "expected runtime type");
            return BorrowedHandleResult::error();
        };
        let value = if search_mro != 0 {
            crate::builtins::attr::class_namespace_lookup_mro(py, class, name_bits)
        } else {
            crate::builtins::attr::class_namespace_lookup_raw(py, class, name_bits)
        };
        match value {
            Ok(Some(value)) => BorrowedHandleResult::ok(value),
            Ok(None) => BorrowedHandleResult::missing(),
            Err(()) => BorrowedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_module_get_dict_borrowed(module_bits: u64) -> BorrowedHandleResult {
    with_gil(|_py| {
        let module_obj = MoltObject::from_bits(module_bits);
        let Some(module_ptr) = module_obj.as_ptr() else {
            let _ = crate::raise_exception::<u64>(
                _py,
                BuiltinExc::SystemError,
                "expected module object",
            );
            return BorrowedHandleResult::error();
        };
        if unsafe { object_type_id(module_ptr) } != TYPE_ID_MODULE {
            let _ = crate::raise_exception::<u64>(
                _py,
                BuiltinExc::SystemError,
                "expected module object",
            );
            return BorrowedHandleResult::error();
        }
        let dict_bits = unsafe { module_dict_bits(module_ptr) };
        let valid_dict = crate::obj_from_bits(dict_bits)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_DICT);
        if valid_dict {
            BorrowedHandleResult::ok(dict_bits)
        } else {
            let _ = crate::raise_exception::<u64>(
                _py,
                BuiltinExc::SystemError,
                "module object has no dictionary",
            );
            BorrowedHandleResult::error()
        }
    })
}

/// CPython import_add_module: an owned current public module, or a raw new
/// module published before its caller populates it. This operation neither
/// adopts a compiler LoaderNamespace nor requires sys bootstrap. Both
/// PyImport_AddModule and legacy extension replay use this primitive.
fn import_add_module_owned(
    py: &crate::PyToken<'_>,
    name_bits: u64,
    on_admitted: impl FnOnce(u64),
) -> Result<u64, u64> {
    let modules = crate::builtins::module_table::module_dictionary(py)
        .ok_or_else(|| MoltObject::none().bits())?;
    crate::inc_ref_bits(py, modules);
    let result = (|| {
        let Some(modules_ptr) = crate::obj_from_bits(modules).as_ptr() else {
            return Err(crate::raise_exception::<u64>(
                py,
                BuiltinExc::SystemError,
                "sys.modules is not a dictionary",
            ));
        };
        let existing = unsafe { dict_get_in_place(py, modules_ptr, name_bits) }
            .map_err(|()| MoltObject::none().bits())?;
        if let Some(bits) = existing
            && crate::obj_from_bits(bits)
                .as_ptr()
                .is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_MODULE)
        {
            crate::inc_ref_bits(py, bits);
            on_admitted(bits);
            return Ok(bits);
        }
        // Allocate a fresh physical module, independent of a surrounding
        // compiler execution context. Non-module public values are replaced.
        let ptr = alloc_module_obj(py, name_bits);
        if ptr.is_null() {
            return Err(MoltObject::none().bits());
        }
        let bits = MoltObject::from_ptr(ptr).bits();
        match unsafe { crate::object::ops::dict_set_deferred(py, modules_ptr, name_bits, bits) } {
            Ok(retired) => {
                on_admitted(bits);
                // The constructor owner pins the result while displaced
                // values are released outside the dictionary mutation.
                drop(retired);
                Ok(bits)
            }
            Err(()) => {
                crate::dec_ref_bits(py, bits);
                Err(MoltObject::none().bits())
            }
        }
    })();
    crate::dec_ref_bits(py, modules);
    result
}

unsafe extern "C" fn hook_import_add_module_borrowed(
    name_data: *const u8,
    name_len: usize,
) -> BorrowedHandleResult {
    if name_data.is_null() {
        return with_gil(|py| {
            let _ = crate::raise_exception::<u64>(
                py,
                BuiltinExc::SystemError,
                "PyImport_AddModule requires a module name",
            );
            BorrowedHandleResult::error()
        });
    }
    let name = unsafe { std::slice::from_raw_parts(name_data, name_len) };
    with_gil(|py| {
        let name_ptr = alloc_string(py, name);
        if name_ptr.is_null() {
            return BorrowedHandleResult::error();
        }
        let name_bits = MoltObject::from_ptr(name_ptr).bits();
        let result = import_add_module_owned(py, name_bits, |_| {});
        with_preserved_error(|| crate::dec_ref_bits(py, name_bits));
        match result {
            Ok(bits) => {
                // The C API borrows the dictionary's reference.
                crate::dec_ref_bits(py, bits);
                BorrowedHandleResult::ok(bits)
            }
            Err(_) => BorrowedHandleResult::error(),
        }
    })
}

unsafe extern "C" fn hook_module_set_attr(
    module_bits: u64,
    name_data: *const u8,
    name_len: usize,
    value_bits: u64,
) -> std::os::raw::c_int {
    if name_data.is_null() {
        return -1;
    }
    let module_obj = MoltObject::from_bits(module_bits);
    let Some(module_ptr) = module_obj.as_ptr() else {
        return -1;
    };
    if unsafe { object_type_id(module_ptr) } != TYPE_ID_MODULE {
        return -1;
    }
    let name_bytes = unsafe { std::slice::from_raw_parts(name_data, name_len) };
    with_gil(|_py| {
        if crate::exception_pending(_py) {
            return -1;
        }
        let dict_bits = unsafe { module_dict_bits(module_ptr) };
        let dict_obj = MoltObject::from_bits(dict_bits);
        let Some(dict_ptr) = dict_obj.as_ptr() else {
            return -1;
        };
        if unsafe { object_type_id(dict_ptr) } != TYPE_ID_DICT {
            return -1;
        }
        let name_str_ptr = alloc_string(_py, name_bytes);
        if name_str_ptr.is_null() {
            return -1;
        }
        let name_str_bits = MoltObject::from_ptr(name_str_ptr).bits();
        let completed = unsafe { dict_set_in_place(_py, dict_ptr, name_str_bits, value_bits) };
        // dict_set_in_place takes its own references on key+value.  Drop our
        // local key reference; the caller still owns the value.
        dec_ref_bits(_py, name_str_bits);
        if completed { 0 } else { -1 }
    })
}

// ── PyCFunction → Molt callable bridge ───────────────────────────────────
//
// CPython C extensions register functions as PyCFunction pointers with a
// METH_* flag bitmask describing the calling convention.  Molt's call
// dispatch uses fixed-arity native functions (TYPE_ID_FUNCTION) with a
// trampoline slot for variadic dispatch.
//
// The registry owns executable facts only. A traced closure retains its key,
// receiver, defining class and name. Both positional and keyword runtime calls
// use the same CFunctionConvention dispatcher as raw ABI objects.
//
unsafe extern "C" fn hook_module_capi_register(
    module_bits: u64,
    module_def_ptr: usize,
    module_state_size: u64,
    defer_state: bool,
    callbacks: molt_cpython_abi::hooks::ModuleGcCallbacks,
) -> i32 {
    crate::c_api::register_module_capi_with_callbacks(
        module_bits,
        module_def_ptr,
        module_state_size,
        defer_state,
        callbacks,
    )
}

unsafe extern "C" fn hook_module_capi_get_state(module_bits: u64) -> *mut u8 {
    crate::with_gil_entry_nopanic!(__entry_py, {
        crate::c_api::molt_module_capi_get_state_attached_body(__entry_py, module_bits)
    })
}
unsafe extern "C" fn hook_module_capi_get_def(module_bits: u64) -> usize {
    crate::with_gil_entry_nopanic!(__entry_py, {
        crate::c_api::molt_module_capi_get_def_attached_body(__entry_py, module_bits)
    })
}

unsafe extern "C" fn hook_module_state_add(module_bits: u64, module_def_ptr: usize) -> i32 {
    crate::with_gil_entry_nopanic!(__entry_py, {
        crate::c_api::molt_module_state_add_attached_body(__entry_py, module_bits, module_def_ptr)
    })
}

unsafe extern "C" fn hook_module_state_find(module_def_ptr: usize) -> BorrowedHandleResult {
    crate::with_gil_entry_nopanic!(__entry_py, {
        match crate::c_api::molt_module_state_find_attached_body(__entry_py, module_def_ptr) {
            0 => BorrowedHandleResult::missing(),
            bits => BorrowedHandleResult::ok(bits),
        }
    })
}

unsafe extern "C" fn hook_module_state_remove(module_def_ptr: usize) -> i32 {
    crate::with_gil_entry_nopanic!(__entry_py, {
        crate::c_api::molt_module_state_remove_attached_body(__entry_py, module_def_ptr)
    })
}

unsafe extern "C" fn hook_module_exec_begin(module_bits: u64, def: usize) -> i32 {
    crate::c_api::module_exec_begin(module_bits, def)
}

#[derive(Clone, Copy)]
struct CExtCallable {
    meth_target: *const (),
    flags: i32,
    self_is_null: bool,
    dispatch_kind: CFunctionConvention,
}

/// One immutable, traced runtime closure schema for every C calling convention.
/// The registry owns executable facts only; receiver, defining class and the
/// diagnostic name remain ordinary GC-visible Python edges.
struct CExtCallableContext {
    registry_id: u64,
    receiver: u64,
    defining_class: u64,
    name: u64,
}

impl CExtCallableContext {
    fn fields(&self) -> [u64; 4] {
        [
            self.registry_id,
            self.receiver,
            self.defining_class,
            self.name,
        ]
    }

    unsafe fn from_bits(bits: u64) -> Option<Self> {
        let tuple = MoltObject::from_bits(bits).as_ptr()?;
        unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(tuple, |fields| {
                let [registry_id, receiver, defining_class, name] = fields else {
                    return None;
                };
                Some(Self {
                    registry_id: *registry_id,
                    receiver: *receiver,
                    defining_class: *defining_class,
                    name: *name,
                })
            })
        }
        .flatten()
    }
}

// SAFETY: meth_target is transmuted back to the original
// PyCFunction signature inside the trampoline.  The pointer is guaranteed
// valid for the process lifetime by `loader::LOADED_EXTENSION_LIBRARIES`.
unsafe impl Send for CExtCallable {}
unsafe impl Sync for CExtCallable {}

fn with_cext_callable_registry<R>(read: impl FnOnce(&[CExtCallable]) -> R) -> R {
    // Never return a 'static borrow into a reclaimable runtime. Executable
    // records contain no object edges; the function's traced closure owns self.
    with_gil(|py| {
        let records = crate::runtime_state(py)
            .cpython
            .callables
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        read(&records)
    })
}

unsafe fn cext_bytes_from_raw<'a>(data: *const u8, len: u64) -> Result<&'a [u8], &'static str> {
    let len = usize::try_from(len).map_err(|_| "byte length does not fit in usize")?;
    if len == 0 {
        return Ok(&[]);
    }
    if data.is_null() {
        return Err("byte pointer must not be NULL when length is non-zero");
    }
    Ok(unsafe { std::slice::from_raw_parts(data, len) })
}

unsafe fn cext_optional_bytes_from_raw<'a>(
    data: *const u8,
    len: u64,
) -> Result<Option<&'a [u8]>, &'static str> {
    if data.is_null() && len == 0 {
        return Ok(None);
    }
    Ok(Some(unsafe { cext_bytes_from_raw(data, len)? }))
}

unsafe fn cext_set_str_attr(
    obj_bits: u64,
    attr_name: crate::NameId,
    value_bytes: &[u8],
) -> Result<(), &'static str> {
    crate::with_gil_entry_nopanic!(__entry_py, {
        let value_bits = unsafe { hook_alloc_str(value_bytes.as_ptr(), value_bytes.len()) };
        if value_bits == 0 {
            return Err("failed to allocate C extension function metadata string");
        }
        let name = attr_name.as_c_str().to_bytes();
        let rc = unsafe {
            crate::c_api::molt_object_setattr_bytes_attached_body(
                __entry_py,
                obj_bits,
                name.as_ptr(),
                name.len() as u64,
                value_bits,
            )
        };
        unsafe { hook_dec_ref(value_bits) };
        if rc != 0 {
            return Err("failed to attach C extension function metadata");
        }
        Ok(())
    })
}

unsafe fn cext_create_py_cfunction_bits(
    self_bits: u64,
    name_bytes: &[u8],
    method_addr: usize,
    method_flags: u32,
    doc_bytes: Option<&[u8]>,
) -> Result<u64, &'static str> {
    if name_bytes.is_empty() {
        return Err("PyMethodDef name must not be empty");
    }
    if method_addr == 0 {
        return Err("PyMethodDef method pointer must not be NULL");
    }
    let flags = i32::try_from(method_flags).map_err(|_| "PyMethodDef flags do not fit in c_int")?;
    if CFunctionConvention::from_flags(flags).is_none() {
        return Err("unsupported PyMethodDef flags for CPython ABI bridge");
    }
    let func_bits = unsafe {
        hook_register_c_function(
            method_addr as u64,
            flags,
            self_bits,
            false,
            MoltObject::none().bits(),
            name_bytes.as_ptr(),
            name_bytes.len(),
        )
    };
    if func_bits == 0 {
        return Err("failed to register PyMethodDef callback with CPython ABI bridge");
    }
    if let Some(doc_bytes) = doc_bytes
        && unsafe { cext_set_str_attr(func_bits, crate::NameId::DunderDoc, doc_bytes) }.is_err()
    {
        unsafe { hook_dec_ref(func_bits) };
        return Err("failed to attach PyMethodDef __doc__");
    }
    Ok(func_bits)
}

unsafe fn cext_attach_module_name(func_bits: u64, module_bits: u64) -> Result<(), &'static str> {
    crate::with_gil_entry_nopanic!(__entry_py, {
        let module_name_bits = crate::c_api::object_getattr_known_name(
            __entry_py,
            module_bits,
            crate::NameId::DunderName,
        );
        if MoltObject::from_bits(module_name_bits).is_none() {
            let _ = crate::molt_exception_clear_attached_body(__entry_py);
            return Ok(());
        }
        let module_attr = crate::NameId::DunderModule.as_c_str().to_bytes();
        let rc = unsafe {
            crate::c_api::molt_object_setattr_bytes_attached_body(
                __entry_py,
                func_bits,
                module_attr.as_ptr(),
                module_attr.len() as u64,
                module_name_bits,
            )
        };
        unsafe { hook_dec_ref(module_name_bits) };
        if rc != 0 {
            return Err("failed to attach PyMethodDef __module__");
        }
        Ok(())
    })
}

unsafe fn cext_add_py_cfunction_to_module(
    module_bits: u64,
    name_bytes: &[u8],
    method_addr: usize,
    method_flags: u32,
    doc_bytes: Option<&[u8]>,
) -> Result<(), &'static str> {
    let func_bits = unsafe {
        cext_create_py_cfunction_bits(
            module_bits,
            name_bytes,
            method_addr,
            method_flags,
            doc_bytes,
        )?
    };
    if let Err(message) = unsafe { cext_attach_module_name(func_bits, module_bits) } {
        unsafe { hook_dec_ref(func_bits) };
        return Err(message);
    }
    let rc = unsafe {
        hook_module_set_attr(
            module_bits,
            name_bytes.as_ptr(),
            name_bytes.len(),
            func_bits,
        )
    };
    unsafe { hook_dec_ref(func_bits) };
    if rc != 0 {
        return Err("failed to attach PyMethodDef callback to module");
    }
    Ok(())
}

/// # Safety
/// `name_ptr` must point to `name_len` readable bytes; `doc_ptr` must be null or
/// point to `doc_len` readable bytes. `method_addr` must be the address of a
/// valid C callable whose calling convention matches `method_flags`, and
/// `self_bits` must be a valid Molt object handle (or 0).
#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) unsafe fn molt_py_cfunction_create_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    name_ptr: *const u8,
    name_len: u64,
    method_addr: usize,
    method_flags: u32,
    doc_ptr: *const u8,
    doc_len: u64,
) -> u64 {
    molt_cpython_abi::bridge::molt_cpython_abi_init();
    if !register_cpython_hooks() {
        return MoltObject::none().bits();
    }
    with_gil(|_py| {
        let name_bytes = match unsafe { cext_bytes_from_raw(name_ptr, name_len) } {
            Ok(bytes) => bytes,
            Err(message) => {
                return crate::raise_exception::<u64>(_py, BuiltinExc::TypeError, message);
            }
        };
        let doc_bytes = match unsafe { cext_optional_bytes_from_raw(doc_ptr, doc_len) } {
            Ok(bytes) => bytes,
            Err(message) => {
                return crate::raise_exception::<u64>(_py, BuiltinExc::TypeError, message);
            }
        };
        match unsafe {
            cext_create_py_cfunction_bits(
                self_bits,
                name_bytes,
                method_addr,
                method_flags,
                doc_bytes,
            )
        } {
            Ok(bits) => bits,
            Err(message) => crate::raise_exception::<u64>(_py, BuiltinExc::TypeError, message),
        }
    })
}

/// # Safety
/// `name_ptr` must point to `name_len` readable bytes; `doc_ptr` must be null or
/// point to `doc_len` readable bytes. `method_addr` must be the address of a
/// valid C callable whose calling convention matches `method_flags`, and
/// `module_bits` must be a valid Molt module handle.
#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) unsafe fn molt_module_add_py_cfunction_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: u64,
    name_ptr: *const u8,
    name_len: u64,
    method_addr: usize,
    method_flags: u32,
    doc_ptr: *const u8,
    doc_len: u64,
) -> i32 {
    molt_cpython_abi::bridge::molt_cpython_abi_init();
    if !register_cpython_hooks() {
        return -1;
    }
    with_gil(|_py| {
        let name_bytes = match unsafe { cext_bytes_from_raw(name_ptr, name_len) } {
            Ok(bytes) => bytes,
            Err(message) => {
                return crate::raise_exception::<i32>(_py, BuiltinExc::TypeError, message);
            }
        };
        let doc_bytes = match unsafe { cext_optional_bytes_from_raw(doc_ptr, doc_len) } {
            Ok(bytes) => bytes,
            Err(message) => {
                return crate::raise_exception::<i32>(_py, BuiltinExc::TypeError, message);
            }
        };
        match unsafe {
            cext_add_py_cfunction_to_module(
                module_bits,
                name_bytes,
                method_addr,
                method_flags,
                doc_bytes,
            )
        } {
            Ok(()) => 0,
            Err(message) => crate::raise_exception::<i32>(_py, BuiltinExc::TypeError, message),
        }
    })
}

/// Publish the native failure before returning to Python. All native call,
/// attribute and descriptor paths share this error boundary. A malformed native
/// failure must produce SystemError rather than appear to be a missing value.
pub(crate) fn propagate_native_failure(py: &crate::PyToken<'_>, operation: &str) {
    if !transfer_pending_cpython_exception() && !crate::exception_pending(py) {
        crate::raise_exception::<()>(
            py,
            BuiltinExc::SystemError,
            &format!("{operation} failed without an exception"),
        );
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __molt_native_reference_complete() {
    transfer_pending_cpython_exception();
}

pub(crate) fn transfer_pending_cpython_exception() -> bool {
    let Some(error) = molt_cpython_abi::api::errors::take_current_error() else {
        return false;
    };
    let transferred = with_gil(|py| {
        use crate::builtins::exceptions::{
            ExceptionFieldSlot, ExceptionValue, exception_is_instance, exception_replace_field_bits,
        };
        let value = if error.value.is_null() {
            None
        } else {
            unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.molt_value_for_pyobj(error.value) }
                .map(|bits| ExceptionValue::adopt(py, bits))
        };
        let Some(value) = value else {
            if !crate::exception_pending(py) {
                crate::raise_exception::<()>(
                    py,
                    BuiltinExc::SystemError,
                    "C error indicator has no normalized exception instance",
                );
            }
            return false;
        };
        if !exception_is_instance(py, value.bits()) {
            crate::raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "C error indicator has no normalized exception instance",
            );
            return false;
        }
        let trace = if error.traceback.is_null() {
            Some(ExceptionValue::pin(py, MoltObject::none().bits()))
        } else {
            unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.molt_value_for_pyobj(error.traceback) }
                .map(|bits| ExceptionValue::adopt(py, bits))
        };
        let Some(trace) = trace else {
            if !crate::exception_pending(py) {
                crate::raise_exception::<()>(
                    py,
                    BuiltinExc::SystemError,
                    "C exception traceback projection failed",
                );
            }
            return false;
        };
        if let Err(message) = exception_replace_field_bits(
            py,
            value.bits(),
            ExceptionFieldSlot::Traceback,
            trace.bits(),
        ) {
            if !crate::exception_pending(py) {
                crate::raise_exception::<()>(py, BuiltinExc::SystemError, message);
            }
            return false;
        }
        // This is transport of an already-normalized C indicator, not a new
        // Python raise site. Preserve its context and traceback exactly.
        let bits = value.into_bits();
        let mut raised = Some(match crate::current_task_key() {
            Some(task) => crate::builtins::exceptions::RaisedSnapshot::Task(task, bits),
            None => crate::builtins::exceptions::RaisedSnapshot::Thread(bits),
        });
        crate::builtins::exceptions::resolve_raised(py, &mut raised);
        true
    });
    crate::object::foreign::retire_native_reference(|| drop(error));
    transferred || with_gil(crate::exception_pending)
}

fn cpython_error_is_pending() -> bool {
    !unsafe { molt_cpython_abi::api::errors::PyErr_Occurred() }.is_null()
        || with_gil(crate::exception_pending)
}

struct NativePendingSnapshot {
    c_error: Option<molt_cpython_abi::api::errors::OwnedCError>,
    runtime_error: Option<crate::builtins::exceptions::RaisedSnapshot>,
}

impl NativePendingSnapshot {
    fn has_error(&self) -> bool {
        self.c_error.is_some()
            || !matches!(
                self.runtime_error,
                None | Some(crate::builtins::exceptions::RaisedSnapshot::None)
            )
    }
}

fn take_native_pending_snapshot() -> NativePendingSnapshot {
    let c_error = molt_cpython_abi::api::errors::take_current_error();
    let runtime_error = with_gil(|py| Some(crate::builtins::exceptions::take_raised(py)));
    NativePendingSnapshot {
        c_error,
        runtime_error,
    }
}

fn restore_native_pending_snapshot(mut snapshot: NativePendingSnapshot) {
    // Discard any destructor/conversion failure produced while the original
    // channels were detached, then restore the exact originals in their
    // respective authorities.
    unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
    if let Some(error) = snapshot.c_error {
        molt_cpython_abi::api::errors::restore_current_error_exact(error);
    }
    with_gil(|py| {
        crate::builtins::exceptions::resolve_raised(py, &mut snapshot.runtime_error);
    });
}

fn raise_native_result_with_error(py: &crate::PyToken<'_>, message: &str) -> i64 {
    let _ = transfer_pending_cpython_exception();
    {
        let _py = py;
        crate::raise_exception::<i64>(_py, BuiltinExc::SystemError, message)
    }
}

unsafe fn cext_owned_pyobject_from_bits(bits: u64) -> *mut PyObject {
    unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.owned_handle_to_pyobj(bits) }
}

const CEXT_INLINE_INGRESS_CAPACITY: usize = 8;

/// Contiguous borrowed-view custody for one extension call.
///
/// The common NOARGS/O/short-FASTCALL paths stay entirely inline.  Larger
/// calls promote once to a contiguous heap vector because CPython FASTCALL
/// requires one pointer span; ownership and call-argument storage therefore
/// share the same allocation instead of maintaining parallel vectors.
struct CExtIngress {
    custody: molt_cpython_abi::hooks::ForeignExecutionGuard,
    inline: [*mut PyObject; CEXT_INLINE_INGRESS_CAPACITY],
    inline_len: usize,
    promoted: Vec<*mut PyObject>,
}

impl CExtIngress {
    fn new() -> Self {
        Self {
            custody: molt_cpython_abi::hooks::ForeignExecutionGuard::capture(),
            inline: [ptr::null_mut(); CEXT_INLINE_INGRESS_CAPACITY],
            inline_len: 0,
            promoted: Vec::new(),
        }
    }

    fn push_owned_view_checked(&mut self, view: *mut PyObject) -> Option<()> {
        debug_assert!(!view.is_null());
        if self.promoted.is_empty() && self.inline_len < self.inline.len() {
            self.inline[self.inline_len] = view;
            self.inline_len += 1;
            return Some(());
        }
        if self.promoted.is_empty() {
            self.promoted
                .try_reserve_exact(self.inline_len.saturating_add(1))
                .ok()?;
            self.promoted
                .extend_from_slice(&self.inline[..self.inline_len]);
        } else {
            self.promoted.try_reserve(1).ok()?;
        }
        self.promoted.push(view);
        Some(())
    }

    unsafe fn push_borrowed_bits(&mut self, bits: u64) -> Option<*mut PyObject> {
        let view =
            unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(bits) };
        if view.is_null() {
            return None;
        }
        if self.push_owned_view_checked(view).is_none() {
            unsafe { molt_cpython_abi::api::refcount::Py_DECREF(view) };
            return None;
        }
        Some(view)
    }

    fn arguments(&self, prefix_len: usize) -> &[*mut PyObject] {
        let owned = if self.promoted.is_empty() {
            &self.inline[..self.inline_len]
        } else {
            self.promoted.as_slice()
        };
        &owned[prefix_len..]
    }
}

impl Drop for CExtIngress {
    fn drop(&mut self) {
        self.custody.validate();
        crate::object::foreign::retire_native_reference(|| {
            let owned = if self.promoted.is_empty() {
                &self.inline[..self.inline_len]
            } else {
                self.promoted.as_slice()
            };
            for &view in owned {
                unsafe { molt_cpython_abi::api::refcount::Py_DECREF(view) };
            }
        });
    }
}

fn cext_ingress_failure(py: &crate::PyToken<'_>, message: &str) -> i64 {
    if cpython_error_is_pending() {
        let _ = transfer_pending_cpython_exception();
        0
    } else {
        {
            let _py = py;
            crate::raise_exception::<i64>(_py, BuiltinExc::SystemError, message)
        }
    }
}

/// Checked external-ingress trampoline for callers that do not already hold
/// Molt runtime execution custody. Signature matches Molt's
/// `extern "C" fn(closure_bits, args_ptr, args_len) -> i64`.
#[unsafe(no_mangle)]
pub extern "C" fn molt_cpython_abi_cext_call_trampoline(
    closure_bits: u64,
    args_ptr: u64,
    args_len: u64,
) -> i64 {
    let execution = RuntimeExecutionGuard::enter();
    molt_cpython_abi_cext_call_trampoline_inner(execution.token(), closure_bits, args_ptr, args_len)
}

/// Internal trampoline used by generated Molt call dispatch after the outer
/// execution boundary has established lifecycle, thread, and GIL custody.
///
/// Keeping this as a distinct symbol makes external ingress fail-safe without
/// charging every extension call for a redundant execution-boundary guard.
pub(crate) fn molt_cpython_abi_cext_call_trampoline_admitted_attached_body(
    _py: &crate::PyToken<'_>,
    closure_bits: u64,
    args_ptr: u64,
    args_len: u64,
) -> i64 {
    assert!(
        _py.execution_tls().cext_execution_depth.get() != 0,
        "admitted C extension trampoline requires active execution and thread-state custody"
    );
    molt_cpython_abi_cext_call_trampoline_inner(_py, closure_bits, args_ptr, args_len)
}

#[inline(always)]
fn molt_cpython_abi_cext_call_trampoline_inner(
    py: &crate::PyToken<'_>,
    closure_bits: u64,
    args_ptr: u64,
    args_len: u64,
) -> i64 {
    let Some(args_ptr) = crate::provenance::abi::const_ptr::<u64>(args_ptr) else {
        return {
            {
                crate::raise_exception::<i64>(
                    py,
                    BuiltinExc::SystemError,
                    "C extension argument address exceeds the active address space",
                )
            }
        };
    };
    let Some(args) = (unsafe { crate::provenance::abi::slice(args_ptr, args_len) }) else {
        return {
            {
                crate::raise_exception::<i64>(
                    py,
                    BuiltinExc::SystemError,
                    "C extension argument range is invalid for the active target",
                )
            }
        };
    };
    call_cext_context(
        py,
        closure_bits,
        CExtCallArguments::Vector {
            positional: args,
            names: &[],
            values: &[],
        },
    )
}

/// Recognize a published C wrapper by its typed runtime callable identity.
/// Callers must provide a live function object; public names are irrelevant.
pub(crate) unsafe fn is_cext_callable(function: *mut u8) -> bool {
    unsafe { crate::builtins::functions::CallableIdentity::of_function(function) }
        .is(fn_key!(molt_cpython_abi_cext_call_trampoline_admitted))
}

/// `m_self` and `ml_meth` of a published C function, and `None` for every other
/// function object.
pub(crate) unsafe fn cext_identity(
    function: *mut u8,
) -> Option<crate::builtins::functions::native_callable::NativeCallableIdentity> {
    unsafe {
        if !is_cext_callable(function) {
            return None;
        }
        let context =
            CExtCallableContext::from_bits(crate::function_execution_closure_bits(function))?;
        let id = usize::try_from(MoltObject::from_bits(context.registry_id).as_int()?).ok()?;
        let entry = with_cext_callable_registry(|records| records.get(id).copied())?;
        Some(
            crate::builtins::functions::native_callable::NativeCallableIdentity {
                receiver: (!entry.self_is_null).then_some(context.receiver),
                function: entry.meth_target as u64,
            },
        )
    }
}

/// The caller chooses its real carrier. The owner variant can retain dictionary
/// identity until the resolved C convention decides whether it needs a vector.
pub(crate) enum CExtCallArguments<'a, 'b, 'py> {
    Vector {
        positional: &'a [u64],
        names: &'a [u64],
        values: &'a [u64],
    },
    Owned(&'a mut crate::call::bind::CallArguments<'b, 'py>),
}

/// Bind runtime argument owners to the same C convention authority used by
/// PyObject_Call/vectorcall, without inventing a Python parameter signature.
/// Own exactly one invocation and acquire execution custody only if absent.
pub(crate) unsafe fn try_call_cext(
    py: &crate::PyToken<'_>,
    function: *mut u8,
    arguments: CExtCallArguments<'_, '_, '_>,
) -> Option<u64> {
    if !unsafe { is_cext_callable(function) } {
        return None;
    }
    let Some(_recursion) = crate::state::recursion::RecursionGuard::enter(py) else {
        return Some(MoltObject::none().bits());
    };
    let _frame = crate::builtins::frames::FrameInvocationGuard::for_function(py, function);
    Some(call_cext_context(
        py,
        unsafe { crate::function_execution_closure_bits(function) },
        arguments,
    ) as u64)
}

fn call_cext_context(
    py: &crate::PyToken<'_>,
    closure_bits: u64,
    arguments: CExtCallArguments<'_, '_, '_>,
) -> i64 {
    let Some(context) = (unsafe { CExtCallableContext::from_bits(closure_bits) }) else {
        return {
            {
                crate::raise_exception::<i64>(
                    py,
                    BuiltinExc::SystemError,
                    "C extension trampoline requires a complete callable context",
                )
            }
        };
    };
    let id_obj = MoltObject::from_bits(context.registry_id);
    let id = match id_obj.as_int() {
        Some(value) if value >= 0 => match usize::try_from(value) {
            Ok(value) => value,
            Err(_) => {
                return {
                    let _py = py;
                    {
                        crate::raise_exception::<i64>(
                            _py,
                            BuiltinExc::SystemError,
                            "C extension trampoline closure id exceeds the active address space",
                        )
                    }
                };
            }
        },
        _ => {
            return {
                let _py = py;
                {
                    crate::raise_exception::<i64>(
                        _py,
                        BuiltinExc::SystemError,
                        "C extension trampoline received non-int closure id",
                    )
                }
            };
        }
    };
    let entry = with_cext_callable_registry(|records| records.get(id).copied());
    let Some(entry) = entry else {
        return {
            let _py = py;
            {
                crate::raise_exception::<i64>(
                    _py,
                    BuiltinExc::SystemError,
                    "C extension callable registry id is out of range",
                )
            }
        };
    };

    let (args, keyword_names, keyword_values, mapping) = match arguments {
        CExtCallArguments::Vector {
            positional,
            names,
            values,
        } => (positional, names, values, None),
        CExtCallArguments::Owned(owner) => {
            if entry.dispatch_kind.uses_tuple_arguments()
                && let Some(mapping) = owner.capi_mapping()
            {
                (owner.positional(), &[][..], &[][..], Some(mapping))
            } else {
                let view = match unsafe { owner.unpacked_view() } {
                    Ok(view) => view,
                    Err(error) => return error as i64,
                };
                (view.pos, view.kw_names, view.kw_values, None)
            }
        }
    };
    if keyword_names.len() != keyword_values.len() {
        return {
            {
                crate::raise_exception::<i64>(
                    py,
                    BuiltinExc::SystemError,
                    "C extension keyword span mismatch",
                )
            }
        };
    }

    let mut ingress = CExtIngress::new();
    let (self_obj, mut prefix_len) =
        if entry.self_is_null || entry.flags & molt_cpython_abi::abi_types::METH_STATIC != 0 {
            (ptr::null_mut(), 0)
        } else {
            let Some(view) = (unsafe { ingress.push_borrowed_bits(context.receiver) }) else {
                return cext_ingress_failure(py, "failed to materialize C extension self view");
            };
            (view, 1)
        };

    let defining_class = if entry.dispatch_kind == CFunctionConvention::Method {
        let Some(class) = (unsafe { ingress.push_borrowed_bits(context.defining_class) }) else {
            return cext_ingress_failure(py, "failed to materialize C extension defining class");
        };
        prefix_len += 1;
        class.cast::<PyTypeObject>()
    } else {
        ptr::null_mut()
    };
    let arguments = if let Some(mapping) = mapping {
        // Tuple-based dictionary calls preserve the mapping object, including an
        // explicitly empty mapping. Its canonical C view shares that identity.
        let tuple_bits = {
            {
                let tuple = crate::object::builders::alloc_tuple(py, args);
                (!tuple.is_null()).then(|| MoltObject::from_ptr(tuple).bits())
            }
        };
        let Some(tuple_bits) = tuple_bits else {
            return cext_ingress_failure(py, "failed to allocate C extension positional tuple");
        };
        let tuple = unsafe { cext_owned_pyobject_from_bits(tuple_bits) };
        if tuple.is_null() {
            return cext_ingress_failure(py, "failed to materialize C extension positional tuple");
        }
        if ingress.push_owned_view_checked(tuple).is_none() {
            unsafe { molt_cpython_abi::api::refcount::Py_DECREF(tuple) };
            return cext_ingress_failure(py, "failed to retain C extension positional tuple");
        }
        let kwargs = if MoltObject::from_bits(mapping).is_none() {
            ptr::null_mut()
        } else {
            let Some(dict) = (unsafe { ingress.push_borrowed_bits(mapping) }) else {
                return cext_ingress_failure(
                    py,
                    "failed to materialize C extension keyword mapping",
                );
            };
            dict
        };
        molt_cpython_abi::api::cfunction::CFunctionArguments::Mapping {
            positional: tuple,
            keywords: kwargs,
        }
    } else {
        let kwnames = if keyword_names.is_empty() {
            ptr::null_mut()
        } else {
            let names_bits = {
                {
                    let tuple = crate::object::builders::alloc_tuple(py, keyword_names);
                    (!tuple.is_null()).then(|| MoltObject::from_ptr(tuple).bits())
                }
            };
            let Some(names_bits) = names_bits else {
                return cext_ingress_failure(py, "failed to allocate C extension keyword names");
            };
            let names = unsafe { cext_owned_pyobject_from_bits(names_bits) };
            if names.is_null() {
                return cext_ingress_failure(py, "failed to materialize C extension keyword names");
            }
            if ingress.push_owned_view_checked(names).is_none() {
                unsafe { molt_cpython_abi::api::refcount::Py_DECREF(names) };
                return cext_ingress_failure(py, "failed to retain C extension keyword names");
            }
            prefix_len += 1;
            names
        };
        for &arg_bits in args.iter().chain(keyword_values) {
            if unsafe { ingress.push_borrowed_bits(arg_bits) }.is_none() {
                return cext_ingress_failure(py, "failed to materialize C extension argument view");
            }
        }
        molt_cpython_abi::api::cfunction::CFunctionArguments::Vector(
            molt_cpython_abi::api::cfunction::VectorcallArguments {
                values: ingress.arguments(prefix_len),
                positional_count: args.len(),
                kwnames,
            },
        )
    };
    // The fixed positional vector is retained independently of any C object
    // the callback may mutate. Container calls still snapshot direct entries
    // before reentry, as they can lose their owners during the callback.
    let ingress_owns_operands = matches!(
        &arguments,
        molt_cpython_abi::api::cfunction::CFunctionArguments::Vector(vector)
            if vector.kwnames.is_null()
                && CFunctionConvention::from_fixed_positional_count(vector.positional_count as u64)
                    == Some(entry.dispatch_kind)
    );
    let operands = if ingress_owns_operands {
        None
    } else {
        let operands = match &arguments {
            molt_cpython_abi::api::cfunction::CFunctionArguments::Mapping {
                positional,
                keywords,
            } => unsafe {
                molt_cpython_abi::api::callback::CallbackOperands::from_tuple_dict(
                    [self_obj, defining_class.cast(), *positional, *keywords],
                    *positional,
                    *keywords,
                )
            },
            molt_cpython_abi::api::cfunction::CFunctionArguments::Vector(vector) => unsafe {
                molt_cpython_abi::api::callback::CallbackOperands::from_vector(
                    [
                        self_obj,
                        defining_class.cast(),
                        vector.kwnames,
                        ptr::null_mut(),
                    ],
                    vector.values,
                )
            },
        };
        let Some(operands) = operands else {
            return cext_ingress_failure(py, "failed to retain native callback operands");
        };
        Some(operands)
    };
    let name = || {
        crate::string_obj_to_owned(MoltObject::from_bits(context.name))
            .unwrap_or_else(|| "<C extension>".to_owned())
    };
    let result_pyobj = unsafe {
        if operands.is_none() {
            entry.dispatch_kind.invoke_with_custody(
                &ingress.custody,
                entry.meth_target,
                self_obj,
                defining_class,
                arguments,
                name,
            )
        } else {
            entry
                .dispatch_kind
                .invoke(entry.meth_target, self_obj, defining_class, arguments, name)
        }
    };

    // A C function is a callable: the shared callable completion authority
    // applies CPython's _Py_CheckFunctionResult, as for physical PyCFunction,
    // method-descriptor and slot-wrapper calls. NULL always carries an
    // exception, and a result returned with an exception set becomes a
    // SystemError whose cause and context are that exception.
    let result_pyobj = unsafe {
        match operands {
            Some(operands) => {
                operands.complete_callable_result(result_pyobj, "C extension function")
            }
            None => molt_cpython_abi::api::callback::complete_owned_vector_callable_result(
                &ingress.custody,
                ingress.arguments(0),
                result_pyobj,
                "C extension function",
            ),
        }
    };

    let pending = take_native_pending_snapshot();
    debug_assert_eq!(result_pyobj.is_null(), pending.has_error());
    drop(ingress);
    restore_native_pending_snapshot(pending);
    if result_pyobj.is_null() {
        let _ = transfer_pending_cpython_exception();
        return 0;
    }

    let result_bits =
        unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.molt_value_for_pyobj(result_pyobj) };
    let conversion_pending = take_native_pending_snapshot();
    let conversion_left_error = conversion_pending.has_error();
    unsafe { molt_cpython_abi::api::refcount::Py_DECREF(result_pyobj) };
    if let Some(bits) = result_bits
        && conversion_left_error
    {
        unsafe { hook_dec_ref(bits) };
    }
    restore_native_pending_snapshot(conversion_pending);
    match (result_bits, conversion_left_error) {
        (Some(bits), false) => bits as i64,
        (Some(_bits), true) => raise_native_result_with_error(
            py,
            "C extension result bridge returned a value with an exception set",
        ),
        (None, true) => {
            let _ = transfer_pending_cpython_exception();
            0
        }
        (None, false) => {
            let _py = py;
            {
                crate::raise_exception::<i64>(
                    _py,
                    BuiltinExc::SystemError,
                    "C extension returned an object that could not enter the bridge",
                )
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn molt_cpython_abi_cext_call_trampoline_baseline_attached_body(
    _py: &crate::PyToken<'_>,
    closure_bits: u64,
    args_ptr: u64,
    args_len: u64,
) -> i64 {
    let _gil_call = GilGuard::new();
    molt_cpython_abi_cext_call_trampoline_inner(_py, closure_bits, args_ptr, args_len)
}

unsafe extern "C" fn hook_register_c_function(
    meth_addr: u64,
    flags: std::os::raw::c_int,
    self_bits: u64,
    self_is_null: bool,
    defining_class_bits: u64,
    name_data: *const u8,
    name_len: usize,
) -> u64 {
    if meth_addr == 0 || name_data.is_null() {
        return 0;
    }
    let Some(dispatch_kind) = CFunctionConvention::from_flags(flags) else {
        return 0;
    };
    let Some(meth_target) = crate::provenance::abi::function_ptr(meth_addr) else {
        return 0;
    };
    if meth_target.is_null() {
        return 0;
    }
    let name_bytes = unsafe { std::slice::from_raw_parts(name_data, name_len) };
    with_gil(|_py| {
        if crate::exception_pending(_py) || !admit_process_cpython_state(_py) {
            return 0;
        }
        if (dispatch_kind == CFunctionConvention::Method)
            == MoltObject::from_bits(defining_class_bits).is_none()
        {
            crate::raise_exception::<u64>(
                _py,
                BuiltinExc::SystemError,
                "C extension defining class does not match its calling convention",
            );
            return 0;
        }
        if dispatch_kind == CFunctionConvention::Method
            && !MoltObject::from_bits(defining_class_bits)
                .as_ptr()
                .is_some_and(|class| unsafe {
                    if object_type_id(class) == crate::TYPE_ID_TYPE {
                        return true;
                    }
                    if object_type_id(class) != crate::TYPE_ID_FOREIGN {
                        return false;
                    }
                    let view = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .handle_to_borrowed_pyobj(defining_class_bits);
                    molt_cpython_abi::api::typeobj::PyType_Check(view) != 0
                })
        {
            crate::raise_exception::<u64>(
                _py,
                BuiltinExc::SystemError,
                "C extension defining class must be a type",
            );
            return 0;
        }
        let trampoline = fn_ref!(molt_cpython_abi_cext_call_trampoline_admitted);
        let raw_trampoline = trampoline.target;
        let func_ptr = crate::builtins::functions::alloc_runtime_function_obj(
            _py,
            trampoline,
            dispatch_kind.arity(),
        );
        if func_ptr.is_null() {
            return 0;
        }
        unsafe {
            // The trampoline word is always an executable address: this
            // CallFrame callable is its own trampoline.
            function_set_trampoline_ptr(
                _py,
                func_ptr,
                crate::provenance::abi::expose_function_address(raw_trampoline),
            );
            if dispatch_kind.is_variadic() {
                (*header_from_obj_ptr(func_ptr))
                    .fetch_or_flags(HEADER_FLAG_FUNC_VARIADIC_TRAMPOLINE);
            }

            let public_name = String::from_utf8_lossy(name_bytes);
            let receiver = (!self_is_null).then_some(self_bits);
            let resolve_owner = || -> Result<Option<u64>, ()> {
                use crate::object::class_layout::{
                    real_class_view, real_type_bits, try_is_real_instance,
                };
                let Some(bits) = receiver else {
                    return Ok(None);
                };
                if try_is_real_instance(_py, bits, crate::builtin_classes(_py).module)? {
                    return Ok(None);
                }
                let managed_class = MoltObject::from_bits(bits)
                    .as_ptr()
                    .is_some_and(|pointer| object_type_id(pointer) == crate::TYPE_ID_TYPE);
                if managed_class || real_class_view(bits)?.is_some() {
                    inc_ref_bits(_py, bits);
                    Ok(Some(bits))
                } else {
                    real_type_bits(_py, bits).map(Some)
                }
            };
            let owner = match resolve_owner() {
                Ok(owner) => owner,
                Err(()) => {
                    with_preserved_error(|| {
                        dec_ref_bits(_py, MoltObject::from_ptr(func_ptr).bits())
                    });
                    propagate_native_failure(_py, "native callable receiver type");
                    return 0;
                }
            };
            let owner_guard = owner.map(|bits| {
                crate::PtrDropGuard::new(
                    _py,
                    MoltObject::from_bits(bits)
                        .as_ptr()
                        .expect("owned callable class"),
                )
            });
            let spec = crate::builtins::functions::native_callable::NativeCallableSpec {
                kind: if dispatch_kind == CFunctionConvention::Method {
                    crate::builtins::functions::native_callable::NativeCallableKind::CMethod
                } else {
                    crate::builtins::functions::native_callable::NativeCallableKind::Function
                },
                owner,
                name: Some(
                    crate::builtins::functions::native_callable::NativeCallableName::External(
                        &public_name,
                    ),
                ),
                self_bits: None,
                cache: None,
                doc: None,
                text_signature: None,
                fixed_convention: None,
                identity: None,
            };
            let configured = crate::builtins::functions::native_callable::configure_native_callable(
                _py, func_ptr, spec,
            );
            // Configuration has retained its descriptor edge or copied the
            // qualified name. The C closure below separately owns self_bits.
            drop(owner_guard);
            if !configured {
                dec_ref_bits(_py, MoltObject::from_ptr(func_ptr).bits());
                return 0;
            }
            let name_str = alloc_string(_py, name_bytes);
            if name_str.is_null() {
                dec_ref_bits(_py, MoltObject::from_ptr(func_ptr).bits());
                return 0;
            }
            let name_bits = MoltObject::from_ptr(name_str).bits();
            // Preallocate every traced edge before claiming an executable
            // record. Filling the reserved integer slot cannot allocate or
            // call Python while holding the registry lock.
            let context = CExtCallableContext {
                registry_id: MoltObject::none().bits(),
                receiver: if self_is_null {
                    MoltObject::none().bits()
                } else {
                    self_bits
                },
                defining_class: defining_class_bits,
                name: name_bits,
            };
            let closure_ptr = crate::object::builders::alloc_tuple(_py, &context.fields());
            dec_ref_bits(_py, name_bits);
            if closure_ptr.is_null() {
                dec_ref_bits(_py, MoltObject::from_ptr(func_ptr).bits());
                return 0;
            }
            let closure_bits = MoltObject::from_ptr(closure_ptr).bits();
            // Only a fully initialized callable may claim a registry entry.
            // No Python allocation or callback occurs while the registry lock
            // is held; failed construction leaves no orphan callable entry.
            let mut registry = crate::runtime_state(_py)
                .cpython
                .callables
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if registry.try_reserve(1).is_err() {
                drop(registry);
                crate::record_memory_error_without_allocation(_py);
                dec_ref_bits(_py, closure_bits);
                dec_ref_bits(_py, MoltObject::from_ptr(func_ptr).bits());
                return 0;
            }
            let Some(closure) = u64::try_from(registry.len())
                .ok()
                .and_then(MoltObject::try_from_uint)
            else {
                drop(registry);
                dec_ref_bits(_py, closure_bits);
                dec_ref_bits(_py, MoltObject::from_ptr(func_ptr).bits());
                crate::raise_exception::<u64>(
                    _py,
                    BuiltinExc::OverflowError,
                    "extension callable registry exhausted",
                );
                return 0;
            };
            assert_eq!(
                crate::object::seq_access::replace_unique_item_owned(
                    closure_ptr,
                    0,
                    closure.bits()
                ),
                Some(MoltObject::none().bits()),
                "unpublished C extension closure lost exclusive ownership",
            );
            registry.push(CExtCallable {
                meth_target,
                flags,
                self_is_null,
                dispatch_kind,
            });
            drop(registry);
            crate::object::layout::function_set_closure_bits(
                _py,
                func_ptr,
                closure_bits,
                crate::FunctionCallAbi::OpaqueContextFirst,
            );
            dec_ref_bits(_py, closure_bits);
        }
        let func_bits = MoltObject::from_ptr(func_ptr).bits();
        if crate::exception_pending(_py) {
            dec_ref_bits(_py, func_bits);
            return 0;
        }
        func_bits
    })
}

// ─── Registration ─────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HookRegistrationState {
    Uninitialized,
    Initializing { owner: std::thread::ThreadId },
    Prepared,
    Readying { owner: std::thread::ThreadId },
    Ready,
    Retiring,
    Retired,
    Failed,
}

struct StaticRuntimeBinding {
    pointer: *mut PyObject,
    bits: u64,
    // Only factory-created external compact shells allocate extra protocols.
    external_type: Option<Box<molt_cpython_abi::api::typeobj::ExternalStaticType>>,
}

// SAFETY: the C shell has process lifetime. Runtime handle access/retirement
// requires the GIL and this runtime's lifecycle ownership.
unsafe impl Send for StaticRuntimeBinding {}

/// Runtime-instance CPython state. Only the immutable function-pointer vtable
/// and static C shell addresses are process-owned.
pub(crate) struct CpythonRuntimeState {
    registration: Mutex<HookRegistrationState>,
    ready: Condvar,
    static_bindings: Mutex<Vec<StaticRuntimeBinding>>,
    callables: Mutex<Vec<CExtCallable>>,
}

impl CpythonRuntimeState {
    pub(crate) fn new() -> Self {
        Self {
            registration: Mutex::new(HookRegistrationState::Uninitialized),
            ready: Condvar::new(),
            static_bindings: Mutex::new(Vec::new()),
            callables: Mutex::new(Vec::new()),
        }
    }

    unsafe fn bind_static_class(
        &self,
        py: &crate::PyToken<'_>,
        pointer: *mut PyObject,
        bits: u64,
        canonical_view: bool,
    ) {
        let class = crate::obj_from_bits(bits).as_ptr().expect("bound class");
        let semantic_flags = unsafe {
            crate::object::class_storage::ClassSemanticPolicy::of(py, class).cpython_flags()
        };
        unsafe {
            use molt_cpython_abi::abi_types::Py_TPFLAGS_HEAPTYPE;
            let ty = pointer.cast::<PyTypeObject>();
            assert_eq!(
                (*ty).tp_flags & Py_TPFLAGS_HEAPTYPE,
                semantic_flags & Py_TPFLAGS_HEAPTYPE,
                "bound C type allocation extent disagrees with runtime origin"
            );
            (*ty).tp_flags = ((*ty).tp_flags & !molt_cpython_abi::hooks::TYPE_SEMANTIC_FLAGS_MASK)
                | semantic_flags;
            // Version-gated and unconditional static types share one publication boundary.
            crate::object::class_storage::class_install_pattern_flags(class, (*ty).tp_flags);
        }
        unsafe { self.bind_static(py, pointer, bits, canonical_view) };
    }

    /// Own one runtime value behind a process-static C identity. Classes first
    /// publish their semantic flags through `bind_static_class`; singleton values
    /// use this same binding and teardown transaction without a type cast.
    unsafe fn bind_static(
        &self,
        py: &crate::PyToken<'_>,
        pointer: *mut PyObject,
        bits: u64,
        canonical_view: bool,
    ) {
        unsafe { self.try_bind_static(py, pointer, bits, canonical_view, None) }
            .expect("bootstrap static C object could not bind its runtime owner");
    }

    unsafe fn try_bind_static(
        &self,
        py: &crate::PyToken<'_>,
        pointer: *mut PyObject,
        bits: u64,
        canonical_view: bool,
        external_type: Option<Box<molt_cpython_abi::api::typeobj::ExternalStaticType>>,
    ) -> Result<(), molt_cpython_abi::bridge::StaticBindingError> {
        use molt_cpython_abi::bridge::StaticBindingError;
        let mut bindings = self.static_bindings.lock().unwrap();
        if bindings.iter().any(|binding| binding.pointer == pointer) {
            return Err(StaticBindingError::InvalidInput {
                address: pointer.addr(),
                bits,
            });
        }
        if bindings.try_reserve(1).is_err() {
            return Err(StaticBindingError::Capacity);
        }
        inc_ref_bits(py, bits);
        if let Err(error) = unsafe {
            molt_cpython_abi::bridge::GLOBAL_BRIDGE.bind_static_pyobj_to_runtime_handle(
                pointer,
                bits,
                canonical_view,
            )
        } {
            drop(bindings);
            dec_ref_bits(py, bits);
            return Err(error);
        }
        bindings.push(StaticRuntimeBinding {
            pointer,
            bits,
            external_type,
        });
        Ok(())
    }

    /// Roll back a not-yet-READY public factory publication. The binding stays
    /// live through root retirement so destructors see one canonical identity.
    unsafe fn rollback_external_type(
        &self,
        py: &crate::PyToken<'_>,
        pointer: *mut PyTypeObject,
        bits: u64,
    ) {
        unsafe {
            molt_cpython_abi::api::typeobj::retire_static_type_runtime_roots(&[(pointer, false)]);
        }
        let mut binding = {
            let mut bindings = self.static_bindings.lock().unwrap();
            let index = bindings
                .iter()
                .position(|binding| binding.pointer == pointer.cast() && binding.bits == bits)
                .expect("pending static type binding");
            bindings.remove(index)
        };
        unsafe {
            if let Some(storage) = &mut binding.external_type {
                storage.detach(pointer);
            }
            assert!(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE
                    .unbind_static_pyobj_from_runtime_handle(pointer.cast(), bits)
            );
            molt_cpython_abi::api::typeobj::reopen_static_type_runtime_roots(&[(pointer, false)]);
        }
        dec_ref_bits(py, bits);
        drop(binding);
    }

    /// Detach the runtime-backed fields of this runtime's process-static shells.
    /// Keep the exact bridge bindings and callable dispatch available while
    /// dropping those fields: C deallocators can reenter the old runtime.
    pub(crate) fn retire_static_roots(&self) {
        crate::gil_assert();
        let mut registration = self.registration.lock().unwrap();
        match *registration {
            HookRegistrationState::Uninitialized | HookRegistrationState::Retired => return,
            HookRegistrationState::Retiring => return,
            HookRegistrationState::Prepared
            | HookRegistrationState::Readying { .. }
            | HookRegistrationState::Ready
            | HookRegistrationState::Initializing { .. } => {
                *registration = HookRegistrationState::Retiring;
            }
            HookRegistrationState::Failed => panic!("retiring failed CPython bootstrap twice"),
        }
        drop(registration);
        let additional: Vec<_> = self
            .static_bindings
            .lock()
            .unwrap()
            .iter()
            .filter(|binding| binding.external_type.is_some())
            .map(|binding| (binding.pointer.cast::<PyTypeObject>(), false))
            .collect();
        unsafe { molt_cpython_abi::abi_types::retire_static_type_runtime_state(&additional) };
    }

    pub(crate) fn static_class_roots(&self) -> Vec<u64> {
        crate::gil_assert();
        self.static_bindings
            .lock()
            .unwrap()
            .iter()
            .filter_map(|binding| {
                crate::obj_from_bits(binding.bits)
                    .as_ptr()
                    .filter(|ptr| unsafe { object_type_id(*ptr) } == crate::TYPE_ID_TYPE)
                    .map(|_| binding.bits)
            })
            .collect()
    }

    /// Release exact static-object anchors only after the last permitted C
    /// callback drain. An isolate that never published these shells owns none.
    pub(crate) fn retire_static_bindings(&self, py: &crate::PyToken<'_>) {
        crate::gil_assert();
        let mut bindings = {
            let mut owned = self.static_bindings.lock().unwrap();
            std::mem::take(&mut *owned)
        };
        // Remove every ingress/reverse identity before releasing any anchor.
        // Reference destruction runs outside both the ownership and bridge locks.
        for binding in &mut bindings {
            if let Some(storage) = &mut binding.external_type {
                unsafe {
                    storage.detach(binding.pointer.cast());
                }
            }
            assert!(
                unsafe {
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .unbind_static_pyobj_from_runtime_handle(binding.pointer, binding.bits)
                },
                "static C shell lost its owning runtime binding before retirement"
            );
        }
        for binding in bindings {
            dec_ref_bits(py, binding.bits);
        }
        self.callables.lock().unwrap().clear();
        *self.registration.lock().unwrap() = HookRegistrationState::Retired;
        self.ready.notify_all();
    }
}

struct HookRegistrationGuard<'a> {
    runtime: &'a CpythonRuntimeState,
    owner: std::thread::ThreadId,
    committed: bool,
}

impl<'a> HookRegistrationGuard<'a> {
    fn begin(runtime: &'a CpythonRuntimeState) -> Option<Self> {
        let owner = std::thread::current().id();
        let mut state = runtime
            .registration
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            match *state {
                HookRegistrationState::Prepared
                | HookRegistrationState::Readying { .. }
                | HookRegistrationState::Ready
                | HookRegistrationState::Retiring => return None,
                HookRegistrationState::Retired => {
                    panic!("CPython bootstrap entered a retired runtime")
                }
                HookRegistrationState::Failed => panic!("CPython bootstrap previously failed"),
                HookRegistrationState::Initializing {
                    owner: active_owner,
                } if active_owner == owner => {
                    return None;
                }
                HookRegistrationState::Initializing { .. } => {
                    state = runtime
                        .ready
                        .wait(state)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                HookRegistrationState::Uninitialized => {
                    *state = HookRegistrationState::Initializing { owner };
                    return Some(Self {
                        runtime,
                        owner,
                        committed: false,
                    });
                }
            }
        }
    }

    fn commit(mut self) {
        let mut state = self
            .runtime
            .registration
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            *state,
            HookRegistrationState::Initializing { owner: self.owner },
            "CPython hook registration lost publication ownership"
        );
        *state = HookRegistrationState::Prepared;
        self.committed = true;
        self.runtime.ready.notify_all();
    }
}

impl Drop for HookRegistrationGuard<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        // A partial bootstrap must not leave any old shell fields or bridge
        // identities available to a future runtime. Roll back under the same
        // runtime's GIL custody before marking the transaction failed.
        self.runtime.retire_static_roots();
        with_gil(|py| self.runtime.retire_static_bindings(py));
        let mut state = self
            .runtime
            .registration
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state = HookRegistrationState::Failed;
        self.runtime.ready.notify_all();
    }
}

fn admit_process_cpython_state(py: &crate::PyToken<'_>) -> bool {
    if crate::state::runtime_state::owns_process_cpython_state(crate::runtime_state(py)) {
        return true;
    }
    crate::raise_exception::<u64>(
        py,
        BuiltinExc::RuntimeError,
        "process-static C extensions are not supported in an isolated runtime",
    );
    false
}

/// Publish each lazy Context type into its process-lived C shell once. The
/// runtime class cache remains its semantic authority; static_bindings owns the
/// ordinary retained C projection and participates in class retirement.
pub(crate) fn bind_context_class(
    py: &crate::PyToken<'_>,
    bits: u64,
    shape: crate::object::ObjectShapeId,
) -> bool {
    if bits == 0 || crate::exception_pending(py) {
        return false;
    }
    // Context semantics belong to every runtime. Only the process C-shell owner
    // publishes these optional ABI projections; isolated runtime classes must
    // not attempt to rebind process-static C identities.
    if !crate::state::runtime_state::owns_process_cpython_state(crate::runtime_state(py)) {
        return true;
    }
    if !prepare_cpython_hooks() {
        return false;
    }
    let pointer = match shape {
        crate::object::ObjectShapeId::Context => {
            (&raw mut molt_cpython_abi::abi_types::PyContext_Type).cast::<PyObject>()
        }
        crate::object::ObjectShapeId::ContextVar => {
            (&raw mut molt_cpython_abi::abi_types::PyContextVar_Type).cast::<PyObject>()
        }
        crate::object::ObjectShapeId::ContextToken => {
            (&raw mut molt_cpython_abi::abi_types::PyContextToken_Type).cast::<PyObject>()
        }
        _ => return true,
    };
    let runtime = &crate::runtime_state(py).cpython;
    if let Some(binding) = runtime
        .static_bindings
        .lock()
        .unwrap()
        .iter()
        .find(|binding| binding.pointer == pointer)
    {
        assert_eq!(
            binding.bits, bits,
            "Context C shell bound to a different owner"
        );
        return true;
    }
    unsafe {
        runtime.bind_static_class(py, pointer, bits, true);
    }
    true
}

/// Expose the process-static C type cohort at a C entry boundary. Exported
/// data symbols permit direct field reads, so extension and embedding entry
/// complete the cohort before giving control to foreign code.
pub fn register_cpython_hooks() -> bool {
    // A readiness callback can release the GIL. Retain the runtime independently
    // of that lock while another thread waits for the same exposure transaction.
    let _execution = RuntimeExecutionGuard::enter();
    if !prepare_cpython_hooks() {
        return false;
    }
    with_gil(|py| {
        let runtime = &crate::runtime_state(py).cpython;
        let owner = std::thread::current().id();
        loop {
            let mut state = runtime.registration.lock().unwrap();
            match *state {
                HookRegistrationState::Ready | HookRegistrationState::Retiring => return true,
                HookRegistrationState::Readying { owner: active } if active == owner => {
                    // Readiness itself uses bridge operations under this GIL.
                    // Extension initializers have an additional complete-state
                    // check before foreign code can observe this transaction.
                    return true;
                }
                HookRegistrationState::Readying { .. } => {
                    // A readiness callback can release the GIL. Do not wait
                    // with it held, preventing the owner from resuming.
                    drop(state);
                    let released = GilReleaseGuard::suspend();
                    let mut state = runtime.registration.lock().unwrap();
                    while matches!(*state, HookRegistrationState::Readying { .. }) {
                        state = runtime.ready.wait(state).unwrap();
                    }
                    drop(state);
                    drop(released);
                }
                HookRegistrationState::Prepared => {
                    *state = HookRegistrationState::Readying { owner };
                    drop(state);
                    let transaction = TypeReadinessGuard {
                        runtime,
                        owner,
                        committed: false,
                    };
                    if unsafe { molt_cpython_abi::abi_types::ready_exception_singleton_types() } < 0
                    {
                        return false;
                    }
                    transaction.commit();
                    return true;
                }
                HookRegistrationState::Initializing { .. } => {
                    drop(state);
                    crate::raise_exception::<u64>(
                        py,
                        BuiltinExc::RuntimeError,
                        "C type exposure during runtime hook publication",
                    );
                    return false;
                }
                HookRegistrationState::Uninitialized
                | HookRegistrationState::Retired
                | HookRegistrationState::Failed => {
                    unreachable!("C type exposure requires live prepared bindings")
                }
            }
        }
    })
}

struct TypeReadinessGuard<'a> {
    runtime: &'a CpythonRuntimeState,
    owner: std::thread::ThreadId,
    committed: bool,
}

impl TypeReadinessGuard<'_> {
    fn commit(mut self) {
        let mut state = self.runtime.registration.lock().unwrap();
        assert_eq!(
            *state,
            HookRegistrationState::Readying { owner: self.owner }
        );
        *state = HookRegistrationState::Ready;
        self.committed = true;
        self.runtime.ready.notify_all();
    }
}

impl Drop for TypeReadinessGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            // PyType_Ready owns each type's rollback. Completed parents stay
            // valid; a failed exposure retains hooks/bindings and can retry
            // without replacing the original exception or retiring a runtime.
            let mut state = self.runtime.registration.lock().unwrap();
            if matches!(*state, HookRegistrationState::Readying { owner } if owner == self.owner) {
                *state = HookRegistrationState::Prepared;
            }
            self.runtime.ready.notify_all();
        }
    }
}

/// Foreign code may read C type fields without returning through the bridge.
/// Refuse a reentrant foreign entry while the outer readiness transaction is
/// still constructing those fields; internal bridge operations remain usable.
pub(crate) fn expose_cpython_types() -> bool {
    if !register_cpython_hooks() {
        return false;
    }
    with_gil(|py| {
        let ready = matches!(
            *crate::runtime_state(py)
                .cpython
                .registration
                .lock()
                .unwrap(),
            HookRegistrationState::Ready
        );
        if !ready {
            crate::raise_exception::<u64>(
                py,
                BuiltinExc::RuntimeError,
                "C extension entry before type readiness completed",
            );
        }
        ready
    })
}

/// Publish lifecycle hooks and canonical shell identities during runtime
/// bootstrap. Physical type dictionaries are prepared only on C exposure.
pub(crate) fn prepare_cpython_hooks() -> bool {
    molt_cpython_abi::bridge::molt_cpython_abi_init();
    with_gil(|_py| {
        if !admit_process_cpython_state(_py) {
            return false;
        }
        let state = crate::runtime_state(_py);
        let runtime = &state.cpython;
        let Some(registration) = HookRegistrationGuard::begin(runtime) else {
            return true;
        };
        let builtins = crate::builtin_classes(_py);
        for (class_bits, type_object) in [
            (
                builtins.object,
                (&raw mut molt_cpython_abi::abi_types::PyBaseObject_Type).cast::<PyObject>(),
            ),
            (
                builtins.type_obj,
                (&raw mut molt_cpython_abi::abi_types::PyType_Type).cast::<PyObject>(),
            ),
            (
                builtins.none_type,
                (&raw mut molt_cpython_abi::abi_types::PyNone_Type).cast::<PyObject>(),
            ),
            (
                builtins.not_implemented_type,
                (&raw mut molt_cpython_abi::abi_types::PyNotImplemented_Type).cast::<PyObject>(),
            ),
            (
                builtins.ellipsis_type,
                (&raw mut molt_cpython_abi::abi_types::PyEllipsis_Type).cast::<PyObject>(),
            ),
            (
                builtins.int,
                (&raw mut molt_cpython_abi::abi_types::PyLong_Type).cast::<PyObject>(),
            ),
            (
                builtins.float,
                (&raw mut molt_cpython_abi::abi_types::PyFloat_Type).cast::<PyObject>(),
            ),
            (
                builtins.complex,
                (&raw mut molt_cpython_abi::abi_types::PyComplex_Type).cast::<PyObject>(),
            ),
            (
                builtins.bool,
                (&raw mut molt_cpython_abi::abi_types::PyBool_Type).cast::<PyObject>(),
            ),
            (
                builtins.str,
                (&raw mut molt_cpython_abi::abi_types::PyUnicode_Type).cast::<PyObject>(),
            ),
            (
                builtins.bytes,
                (&raw mut molt_cpython_abi::abi_types::PyBytes_Type).cast::<PyObject>(),
            ),
            (
                builtins.bytearray,
                (&raw mut molt_cpython_abi::abi_types::PyByteArray_Type).cast::<PyObject>(),
            ),
            (
                builtins.range,
                (&raw mut molt_cpython_abi::abi_types::PyRange_Type).cast::<PyObject>(),
            ),
            (
                crate::builtins::types::mappingproxy_class_bits(_py),
                (&raw mut molt_cpython_abi::abi_types::PyDictProxy_Type).cast::<PyObject>(),
            ),
            (
                builtins.list,
                (&raw mut molt_cpython_abi::abi_types::PyList_Type).cast::<PyObject>(),
            ),
            (
                builtins.tuple,
                (&raw mut molt_cpython_abi::abi_types::PyTuple_Type).cast::<PyObject>(),
            ),
            (
                builtins.dict,
                (&raw mut molt_cpython_abi::abi_types::PyDict_Type).cast::<PyObject>(),
            ),
            (
                builtins.set,
                (&raw mut molt_cpython_abi::abi_types::PySet_Type).cast::<PyObject>(),
            ),
            (
                builtins.frozenset,
                (&raw mut molt_cpython_abi::abi_types::PyFrozenSet_Type).cast::<PyObject>(),
            ),
            (
                builtins.slice,
                (&raw mut molt_cpython_abi::abi_types::PySlice_Type).cast::<PyObject>(),
            ),
            (
                builtins.memoryview,
                (&raw mut molt_cpython_abi::abi_types::PyMemoryView_Type).cast::<PyObject>(),
            ),
            (
                builtins.traceback,
                (&raw mut molt_cpython_abi::abi_types::PyTraceBack_Type).cast::<PyObject>(),
            ),
            (
                builtins.module,
                (&raw mut molt_cpython_abi::abi_types::PyModule_Type).cast::<PyObject>(),
            ),
            (
                builtins.generic_alias,
                (&raw mut molt_cpython_abi::abi_types::Py_GenericAliasType).cast::<PyObject>(),
            ),
            (
                crate::builtins::types::method_class(_py),
                (&raw mut molt_cpython_abi::abi_types::PyMethod_Type).cast::<PyObject>(),
            ),
            (
                builtins.builtin_function_or_method,
                (&raw mut molt_cpython_abi::abi_types::PyCFunction_Type).cast::<PyObject>(),
            ),
            (
                builtins.classmethod,
                (&raw mut molt_cpython_abi::abi_types::PyClassMethod_Type).cast::<PyObject>(),
            ),
            (
                builtins.staticmethod,
                (&raw mut molt_cpython_abi::abi_types::PyStaticMethod_Type).cast::<PyObject>(),
            ),
            (
                builtins.builtin_method,
                (&raw mut molt_cpython_abi::abi_types::PyCMethod_Type).cast::<PyObject>(),
            ),
        ] {
            unsafe {
                runtime.bind_static_class(_py, type_object, class_bits, true);
            }
        }
        if crate::object::ops_sys::runtime_target_at_least(_py, 3, 15) {
            unsafe {
                runtime.bind_static_class(
                    _py,
                    (&raw mut molt_cpython_abi::abi_types::PyFrozenDict_Type).cast::<PyObject>(),
                    builtins.frozendict,
                    true,
                )
            };
        }
        for (kind, exception) in molt_cpython_abi::abi_types::exc_singletons() {
            let class_bits = crate::exception_class_bits(_py, kind);
            if class_bits != 0 {
                unsafe { runtime.bind_static_class(_py, exception, class_bits, true) };
            }
        }
        // These heap singletons belong to the existing per-runtime canonical
        // pool. Bind them before any C callback can otherwise publish a FOREIGN
        // wrapper, and use the same reverse identity for managed result export.
        // Primary runtime startup reaches this boundary even without extensions.
        for (kind, pointer) in [
            (
                crate::object::builders::CanonicalSpecialSingleton::NotImplemented,
                &raw mut molt_cpython_abi::abi_types::Py_NotImplementedSentinel,
            ),
            (
                crate::object::builders::CanonicalSpecialSingleton::Ellipsis,
                &raw mut molt_cpython_abi::abi_types::Py_EllipsisObject,
            ),
        ] {
            let bits = crate::object::builders::canonical_special_singleton_bits(_py, kind);
            if crate::obj_from_bits(bits).is_none() {
                return false;
            }
            unsafe { runtime.bind_static(_py, pointer, bits, true) };
        }
        static INSTALL_PROCESS_HOOKS: Once = Once::new();
        INSTALL_PROCESS_HOOKS.call_once(|| {
            let hooks = RuntimeHooks {
                abi_magic: molt_cpython_abi::hooks::RUNTIME_HOOKS_ABI_MAGIC,
                abi_version: molt_cpython_abi::hooks::RUNTIME_HOOKS_ABI_VERSION,
                struct_size: std::mem::size_of::<RuntimeHooks>() as u32,
                abi_identity: molt_cpython_abi::hooks::RuntimeHookTableIdentity::CURRENT,
                gil_ensure: hook_gil_ensure,
                gil_leave: hook_gil_leave,
                gil_release: hook_gil_release,
                gil_restore: hook_gil_restore,
                gil_check: hook_gil_check,
                operation_enter: hook_operation_enter,
                operation_leave: hook_operation_leave,
                foreign_execution_capture: hook_foreign_execution_capture,
                foreign_execution_validate: hook_foreign_execution_validate,
                runtime_is_initialized: hook_runtime_is_initialized,
                thread_state_drop_enter: hook_thread_state_drop_enter,
                thread_state_drop_cleanup: hook_thread_state_drop_cleanup,
                thread_state_drop_leave: hook_thread_state_drop_leave,
                attached_runtime_context: hook_attached_runtime_context,
                pending_call_error: hook_pending_call_error,
                warning_emit: hook_warning_emit,
                memory_error: hook_memory_error,
                alloc_str: Some(hook_alloc_str),
                alloc_bytes: hook_alloc_bytes,
                alloc_bytearray: hook_alloc_bytearray,
                numeric_identity_new: Some(hook_numeric_identity_new),
                scalar_payload_borrowed: hook_scalar_payload_borrowed,
                float_payload: hook_float_payload,
                int_from_i64: hook_int_from_i64,
                int_from_u64: hook_int_from_u64,

                int_from_digits: hook_int_from_digits,
                int_from_f64_trunc: hook_int_from_f64_trunc,
                int_sign: hook_int_sign,

                int_from_bytes: hook_int_from_bytes,
                int_to_bytes: hook_int_to_bytes,
                int_num_bits: hook_int_num_bits,
                int_max_str_digits: hook_int_max_str_digits,
                complex_parts: hook_complex_parts,
                complex_from_doubles: hook_complex_from_doubles,
                alloc_list: hook_alloc_list,
                alloc_list_presized: hook_alloc_list_presized,
                list_append: hook_list_append,
                list_reserve_additional: hook_list_reserve_additional,
                list_mutate_indices: hook_list_mutate_indices,
                list_len: hook_list_len,
                list_item: hook_list_item,
                list_set: hook_list_set,
                list_insert: hook_list_insert,
                list_sort: hook_list_sort,
                list_reverse: hook_list_reverse,
                list_set_slice: hook_list_set_slice,
                alloc_tuple: Some(hook_alloc_tuple),
                tuple_set: Some(hook_tuple_set),
                tuple_len: Some(hook_tuple_len),
                tuple_hash_snapshot: hook_tuple_hash_snapshot,
                tuple_hidden_len: hook_tuple_hidden_len,
                structseq_type_new: hook_structseq_type_new,
                structseq_new: hook_structseq_new,
                type_runtime_slots: hook_type_runtime_slots,
                tuple_item: Some(hook_tuple_item),
                alloc_dict: hook_alloc_dict,
                mappingproxy_new: hook_mappingproxy_new,
                dict_resolve: hook_dict_resolve,
                dict_mutate: hook_dict_mutate,
                dict_set_with_hash: hook_dict_set_with_hash,
                dict_get: hook_dict_get,
                dict_pop: hook_dict_pop,
                dict_len: hook_dict_len,
                dict_snapshot: hook_dict_snapshot,
                dict_next: hook_dict_next,
                str_data: hook_str_data,
                unicode_new: unicode::hook_unicode_new,
                unicode_commit: unicode::hook_unicode_commit,
                unicode_intern: unicode::hook_unicode_intern,
                unicode_interning: unicode::hook_unicode_interning,
                unicode_encode: unicode::hook_unicode_encode,
                bytes_data: hook_bytes_data,
                bytes_commit: hook_bytes_commit,
                bytes_hash_snapshot: hook_bytes_hash_snapshot,
                bytes_hash_data: hook_bytes_hash_data,
                bytearray_snapshot: hook_bytearray_snapshot,
                bytearray_resize: hook_bytearray_resize,
                buffer_acquire: hook_buffer_acquire,
                buffer_release: hook_buffer_release,
                object_get_attr: hook_object_get_attr,
                type_dict_borrowed: hook_type_dict_borrowed,
                type_metadata: hook_type_metadata,
                builtin_slot_owner: hook_builtin_slot_owner,
                type_lookup_borrowed: hook_type_lookup_borrowed,
                type_modified: hook_type_modified,
                object_set_attr: hook_object_set_attr,
                descriptor_protocol: hook_descriptor_protocol,
                descriptor_get: hook_descriptor_get,
                descriptor_set: hook_descriptor_set,
                object_format: hook_object_format,
                unicode_format: hook_unicode_format,
                object_str: hook_object_str,
                object_repr: hook_object_repr,
                object_is_true: hook_object_is_true,
                object_length: hook_object_length,
                object_get_item: hook_object_get_item,
                object_supports_subscript: hook_object_supports_subscript,
                object_set_item: hook_object_set_item,
                object_get_iter: hook_object_get_iter,
                iter_check: hook_iter_check,
                iter_next: hook_iter_next,
                object_richcompare: hook_object_richcompare,
                object_richcompare_builtin: hook_object_richcompare_builtin,
                sys_get_object_borrowed: hook_sys_get_object_borrowed,
                import_module_dict_borrowed: hook_import_module_dict_borrowed,
                import_get_module: hook_import_get_module,
                eval_get_builtins_borrowed: hook_eval_get_builtins_borrowed,
                classify_heap: Some(hook_classify_heap),
                object_hash: hook_object_hash,
                inc_ref: hook_inc_ref,
                dec_ref: hook_dec_ref,
                ref_count: Some(hook_ref_count),
                try_mark_abi_view: hook_try_mark_abi_view,
                alloc_module: hook_alloc_module,
                alloc_extension_module: hook_alloc_extension_module,
                module_get_dict_borrowed: hook_module_get_dict_borrowed,
                import_add_module_borrowed: hook_import_add_module_borrowed,
                module_set_attr: hook_module_set_attr,
                module_capi_register: hook_module_capi_register,
                module_capi_get_state: hook_module_capi_get_state,
                module_capi_get_def: hook_module_capi_get_def,
                module_state_add: hook_module_state_add,
                module_state_find: hook_module_state_find,
                module_state_remove: hook_module_state_remove,
                module_exec_begin: hook_module_exec_begin,
                register_c_function: Some(hook_register_c_function),
                import_module: hook_import_module,
                initialize_extension: hook_initialize_extension,
                exception_pending: hook_exception_pending,
                pending_exception_class: hook_pending_exception_class,
                number_binary_op: hook_number_binary_op,
                number_unary_op: hook_number_unary_op,
                number_power: hook_number_power,
                target_python_version: hook_target_python_version,
                dict_op: hook_dict_op,
                set_op: hook_set_op,
                set_new: hook_set_new,
                set_size: hook_set_size,
                set_contains: hook_set_contains,
                set_add: hook_set_add,
                set_discard: hook_set_discard,
                object_dir: hook_object_dir,
                object_call: hook_object_call,
                object_vectorcall: hook_object_vectorcall,
                method_new: Some(hook_method_new),
                method_part: hook_method_part,
                code_inspection: inspection::hook_code_inspection,
                code_empty: inspection::hook_code_empty,
                code_from_metadata: inspection::hook_code_from_metadata,
                code_adaptive_bytes: inspection::hook_code_adaptive_bytes,
                code_class: inspection::hook_code_class,
                frame_create: inspection::hook_frame_create,
                frame_inspection: inspection::hook_frame_inspection,
                frame_thread_record: inspection::hook_frame_thread_record,
                frame_from_thread: inspection::hook_frame_from_thread,
                traceback_create: inspection::hook_traceback_create,
                traceback_inspection: inspection::hook_traceback_inspection,
                traceback_write_next: inspection::hook_traceback_write_next,
                traceback_print: inspection::hook_traceback_print,
                object_is_callable: hook_object_is_callable,
                foreign_new: hook_foreign_new,
                report_unraisable: hook_report_unraisable,
                exception_set_field: hook_exception_set_field,
                exception_get_field: hook_exception_get_field,
                runtime_class_borrowed: Some(hook_runtime_class_borrowed),
                exception_layout_kind: hook_exception_layout_kind,
                exception_snapshot: hook_exception_snapshot,
                exception_commit_snapshot: hook_exception_commit_snapshot,
                type_is_subtype: hook_type_is_subtype,
                object_classinfo_match: Some(hook_object_classinfo_match),
                take_pending_exception: hook_take_pending_exception,
                clear_pending_exception: hook_clear_pending_exception,
                with_saved_pending_exception: hook_with_saved_pending_exception,
                handled_exception_get: hook_handled_exception_get,
                handled_exception_set: hook_handled_exception_set,
                native_gc_allocate: Some(hook_native_gc_allocate),
                managed_gc_control: gc_control::hook_managed_gc_control,
                managed_gc_traverse: gc_control::hook_managed_gc_traverse,
                managed_gc_clear: gc_control::hook_managed_gc_clear,
                native_gc_track: hook_native_gc_track,
                native_gc_untrack: hook_native_gc_untrack,
                native_gc_defer: hook_native_gc_defer,
                native_gc_resume: hook_native_gc_resume,
                native_gc_deallocate: hook_native_gc_deallocate,
                native_gc_is_tracked: hook_native_gc_is_tracked,
                native_gc_is_finalized: hook_native_gc_is_finalized,
                native_gc_claim_finalizer: hook_native_gc_claim_finalizer,
                native_weakrefs_clear: hook_native_weakrefs_clear,
                weakref_new: hook_weakref_new,
                weakref_check: hook_weakref_check,
                weakref_referent: hook_weakref_referent,
                gc_collect: hook_gc_collect,
                gc_enable: hook_gc_enable,
                gc_disable: hook_gc_disable,
                gc_is_enabled: hook_gc_is_enabled,
                check_signals: hook_check_signals,
                set_interrupt: hook_set_interrupt,
                set_async_exc: hook_set_async_exc,
                interrupt_occurred: hook_interrupt_occurred,
                notify_pending_calls: hook_notify_pending_calls,
                sequence_check: hook_sequence_check,
                sequence_item: hook_sequence_item,
                object_length_hint: hook_object_length_hint,
                tuple_uses_length_hint: hook_tuple_uses_length_hint,
                exception_group_admit: hook_exception_group_admit,
                bytes_join: hook_bytes_join,
                call_iter_new: hook_call_iter_new,
                object_bytes: hook_object_bytes,
                memoryview_new: hook_memoryview_new,
                memoryview_release: hook_memoryview_release,
                memoryview_from_buffer: hook_memoryview_from_buffer,
                memoryview_snapshot: hook_memoryview_snapshot,
                slice_new: slice::hook_slice_new,
                slice_item: slice::hook_slice_item,
                object_contains: hook_object_contains,
                marshal_write: Some(crate::marshal::c_api::write),
                marshal_read: Some(crate::marshal::c_api::read),
                context_type_admit: contextvars::type_admit,
                context_new: contextvars::new,
                context_copy_current: contextvars::copy_current,
                context_copy: contextvars::copy,
                context_enter: contextvars::enter,
                context_exit: contextvars::exit,
                context_var_new: contextvars::var_new,
                context_var_get: contextvars::var_get,
                context_var_set: contextvars::var_set,
                context_var_reset: contextvars::var_reset,
            };
            // SAFETY: all fn pointers are valid for the process lifetime.
            let installed = unsafe { molt_cpython_abi::try_set_runtime_hooks(hooks) };
            assert!(
                installed,
                "CPython runtime hooks were registered by a second authority"
            );
        });
        unsafe { molt_cpython_abi::abi_types::prepare_builtin_static_type_runtime_state() };
        registration.commit();
        true
    })
}

#[cfg(test)]
mod allocation_tests;
#[cfg(test)]
mod buffer_semantics_tests;
#[cfg(test)]
mod cfunction_tests;
#[cfg(test)]
mod exception_group_admission_tests;
#[cfg(test)]
mod exception_rendering_tests;
#[cfg(test)]
mod generic_attributes_tests;
#[cfg(test)]
mod immortal_ownership_tests;
#[cfg(test)]
mod inquiry_tests;
#[cfg(test)]
mod keyword_binding_tests;
#[cfg(test)]
mod native_deallocation_tests;
#[cfg(test)]
mod native_lifecycle_tests;
#[cfg(test)]
mod native_list_tests;
#[cfg(test)]
mod native_namespace_tests;
#[cfg(test)]
mod native_raised_state_tests;
#[cfg(test)]
pub(crate) mod native_test_fixture;
#[cfg(test)]
mod native_weakref_tests;
#[cfg(test)]
mod pending_cleanup_tests;
#[cfg(test)]
mod readiness_tests;
#[cfg(test)]
mod semantic_retirement_tests;
#[cfg(test)]
mod slice_semantics_tests;
#[cfg(test)]
mod type_watcher_tests;

include!("attached_exports_generated/cpython_abi_hooks.rs");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RuntimeName;
    use crate::TYPE_ID_BYTEARRAY;
    use molt_cpython_abi::abi_types::{
        PyBaseExceptionObject, PyExc_AttributeError, PyExc_IndexError, PyExc_LookupError,
        PyExc_MemoryError, PyExc_RuntimeError, PyExc_TypeError, PyExc_UnicodeDecodeError,
        PyExc_UnicodeEncodeError, PyExc_ValueError, PyListObject, PyMethodDef, PyModuleDef_Base,
        PyModuleDef_Slot, PyObject, PyTypeObject,
    };
    use molt_cpython_abi::api::refcount::OwnedPyObject;
    use std::cell::UnsafeCell;
    use std::ffi::c_void;
    use std::os::raw::c_int;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize as TestAtomicUsize};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering as AtomicOrdering};
    use std::time::{Duration, Instant};

    static CANONICAL_EXEC_MODULE_BITS: AtomicU64 = AtomicU64::new(0);
    static CANONICAL_EXEC_MODULE_NAME_BITS: AtomicU64 = AtomicU64::new(0);
    static CANONICAL_EXEC_MODULE_VIEW: AtomicUsize = AtomicUsize::new(0);
    static CANONICAL_EXEC_SAW_PUBLICATION: AtomicBool = AtomicBool::new(false);
    static CANONICAL_EXEC_FAIL_ONCE: AtomicBool = AtomicBool::new(false);
    static PENDING_CALL_TEST_CALLBACKS: AtomicUsize = AtomicUsize::new(0);
    static SHUTDOWN_DRAIN_CEXT_CLOSURE_BITS: AtomicU64 = AtomicU64::new(0);
    static SHUTDOWN_DRAIN_CEXT_CALLBACKS: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn shutdown_drain_cext_reentry() {
        assert!(
            crate::concurrency::execution::current_thread_has_c_extension_execution_context(),
            "shutdown finalizer callback lost destruction execution custody"
        );
        assert!(!molt_cpython_abi::api::object::runtime_execution_thread_is_attached());
        let current = unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() };
        assert!(
            !current.is_null(),
            "the destruction phase owns a current C record"
        );
        let snapshot = unsafe { hook_foreign_execution_capture() };
        assert_eq!(
            snapshot.domain,
            molt_cpython_abi::hooks::ForeignExecutionDomain::AttachedRuntime
        );
        assert_eq!(snapshot.thread_state, current as u64);
        assert!(snapshot.gil_depth > 0 && snapshot.shutdown_depth > 0);
        let closure_bits = SHUTDOWN_DRAIN_CEXT_CLOSURE_BITS.swap(0, AtomicOrdering::AcqRel);
        let result = crate::with_gil_entry_nopanic!(__entry_py, {
            molt_cpython_abi_cext_call_trampoline_admitted_attached_body(
                __entry_py,
                closure_bits,
                0,
                0,
            )
        });
        assert!(MoltObject::from_bits(result as u64).is_none());
        with_gil(|py| dec_ref_bits(py, closure_bits));
        SHUTDOWN_DRAIN_CEXT_CALLBACKS.fetch_add(1, AtomicOrdering::AcqRel);
    }

    unsafe extern "C" fn pending_call_test_noop(_arg: *mut c_void) -> c_int {
        PENDING_CALL_TEST_CALLBACKS.fetch_add(1, AtomicOrdering::Relaxed);
        0
    }

    unsafe extern "C" fn pending_call_test_type_error(_arg: *mut c_void) -> c_int {
        unsafe {
            molt_cpython_abi::api::errors::PyErr_SetString(
                (&raw mut PyExc_TypeError).cast::<PyObject>(),
                c"exact pending-call callback TypeError".as_ptr(),
            )
        };
        -1
    }

    unsafe extern "C" fn pending_call_test_runtime_type_error(_arg: *mut c_void) -> c_int {
        PENDING_CALL_TEST_CALLBACKS.fetch_add(1, AtomicOrdering::Relaxed);
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::builtins::exceptions::raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "exact runtime pending-call TypeError",
            );
        });
        -1
    }

    fn borrowed_bits(result: BorrowedHandleResult) -> Option<u64> {
        match result.decode() {
            molt_cpython_abi::hooks::DecodedHandleResult::Ok(bits) => Some(bits),
            molt_cpython_abi::hooks::DecodedHandleResult::Missing
            | molt_cpython_abi::hooks::DecodedHandleResult::Error => None,
        }
    }

    #[test]
    fn exception_snapshot_commit_rejects_before_mutation_then_publishes_whole_state() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let exception_ptr = crate::builtins::exceptions::alloc_exception(
                _py,
                BuiltinExc::ValueError,
                "snapshot transaction",
            );
            assert!(!exception_ptr.is_null());
            let exception_bits = MoltObject::from_ptr(exception_ptr).bits();
            let before = unsafe {
                [
                    crate::exception_dict_bits(exception_ptr),
                    crate::exception_args_bits(exception_ptr),
                    crate::exception_notes_bits(exception_ptr),
                    crate::exception_trace_bits(exception_ptr),
                    crate::exception_context_bits(exception_ptr),
                    crate::exception_cause_bits(exception_ptr),
                    crate::exception_args_payload_bits(exception_ptr),
                    crate::exception_suppress_bits(exception_ptr),
                ]
            };
            let invalid_dict_ptr = alloc_string(_py, b"not a dict");
            let invalid_dict_bits = MoltObject::from_ptr(invalid_dict_ptr).bits();
            let invalid = ExceptionSnapshot {
                present_mask: EXCEPTION_SNAPSHOT_DICT | EXCEPTION_SNAPSHOT_ARGS,
                dict: invalid_dict_bits,
                args: before[1],
                ..ExceptionSnapshot::default()
            };
            assert_eq!(
                unsafe { hook_exception_commit_snapshot(exception_bits, &raw const invalid) },
                -1
            );
            let after_rejection = unsafe {
                [
                    crate::exception_dict_bits(exception_ptr),
                    crate::exception_args_bits(exception_ptr),
                    crate::exception_notes_bits(exception_ptr),
                    crate::exception_trace_bits(exception_ptr),
                    crate::exception_context_bits(exception_ptr),
                    crate::exception_cause_bits(exception_ptr),
                    crate::exception_args_payload_bits(exception_ptr),
                    crate::exception_suppress_bits(exception_ptr),
                ]
            };
            assert_eq!(
                after_rejection, before,
                "rejected commit mutated exception state"
            );
            dec_ref_bits(_py, invalid_dict_bits);

            let dict_ptr = alloc_dict_with_pairs(_py, &[]);
            let dict_bits = MoltObject::from_ptr(dict_ptr).bits();
            let valid = ExceptionSnapshot {
                present_mask: EXCEPTION_SNAPSHOT_DICT | EXCEPTION_SNAPSHOT_ARGS,
                suppress_context: 1,
                dict: dict_bits,
                args: before[1],
                ..ExceptionSnapshot::default()
            };
            assert_eq!(
                unsafe { hook_exception_commit_snapshot(exception_bits, &raw const valid) },
                0
            );
            assert_eq!(
                unsafe { crate::exception_dict_bits(exception_ptr) },
                dict_bits
            );
            assert!(
                crate::obj_from_bits(unsafe { crate::exception_suppress_bits(exception_ptr) })
                    .as_bool()
                    .unwrap_or(false)
            );
            dec_ref_bits(_py, dict_bits);
            dec_ref_bits(_py, exception_bits);
        });
    }

    #[test]
    fn exception_snapshot_roundtrips_layout_and_typed_fields_atomically() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let exception_ptr = crate::builtins::exceptions::alloc_exception(
                _py,
                BuiltinExc::AttributeError,
                "typed snapshot",
            );
            assert!(!exception_ptr.is_null());
            let exception_bits = MoltObject::from_ptr(exception_ptr).bits();
            let name_ptr = alloc_string(_py, b"before-name");
            let object_ptr = alloc_string(_py, b"before-object");
            assert!(!name_ptr.is_null() && !object_ptr.is_null());
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            let object_bits = MoltObject::from_ptr(object_ptr).bits();
            crate::builtins::exceptions::exception_typed_fields_replace_internal(
                _py,
                exception_bits,
                &[
                    (
                        molt_obj_model::ExceptionTypedField::AttributeErrorName,
                        name_bits,
                    ),
                    (
                        molt_obj_model::ExceptionTypedField::AttributeErrorObject,
                        object_bits,
                    ),
                ],
            )
            .expect("initialize typed AttributeError fields");
            dec_ref_bits(_py, name_bits);
            dec_ref_bits(_py, object_bits);

            let mut snapshot = ExceptionSnapshot::default();
            assert_eq!(
                unsafe { hook_exception_snapshot(exception_bits, &raw mut snapshot) },
                0
            );
            assert_eq!(
                snapshot.layout_kind,
                molt_obj_model::ExceptionLayoutKind::AttributeError as u8
            );
            assert_eq!(snapshot.typed_present_mask, 0b11);
            assert_ne!(snapshot.typed_handles[0], 0);
            assert_ne!(snapshot.typed_handles[1], 0);

            let mut invalid = snapshot;
            invalid.layout_kind = molt_obj_model::ExceptionLayoutKind::NameError as u8;
            assert_eq!(
                unsafe { hook_exception_commit_snapshot(exception_bits, &raw const invalid) },
                -1,
                "layout kind is immutable"
            );
            let unchanged = crate::builtins::exceptions::exception_typed_field_get(
                _py,
                exception_ptr,
                molt_obj_model::ExceptionTypedField::AttributeErrorName,
            )
            .expect("AttributeError.name descriptor")
            .expect("AttributeError.name before rejected commit");
            assert_eq!(
                crate::string_obj_to_owned(crate::obj_from_bits(unchanged)).as_deref(),
                Some("before-name")
            );
            dec_ref_bits(_py, unchanged);

            let replacement_ptr = alloc_string(_py, b"after-name");
            assert!(!replacement_ptr.is_null());
            let replacement_bits = MoltObject::from_ptr(replacement_ptr).bits();
            dec_ref_bits(_py, snapshot.typed_handles[1]);
            snapshot.typed_handles[1] = replacement_bits;
            assert_eq!(
                unsafe { hook_exception_commit_snapshot(exception_bits, &raw const snapshot) },
                0
            );
            let observed = crate::builtins::exceptions::exception_typed_field_get(
                _py,
                exception_ptr,
                molt_obj_model::ExceptionTypedField::AttributeErrorName,
            )
            .expect("AttributeError.name descriptor")
            .expect("AttributeError.name value");
            assert_eq!(
                crate::string_obj_to_owned(crate::obj_from_bits(observed)).as_deref(),
                Some("after-name")
            );
            dec_ref_bits(_py, observed);

            for bits in snapshot.present_handles() {
                dec_ref_bits(_py, bits);
            }
            dec_ref_bits(_py, exception_bits);
        });
    }

    #[test]
    fn raised_error_transfer_drains_superseded_channels_and_preserves_handled_state() {
        use molt_cpython_abi::api::{errors, refcount};
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        crate::with_gil_entry_nopanic!(py, {
            let first =
                crate::builtins::exceptions::alloc_exception(py, BuiltinExc::ValueError, "first");
            let second =
                crate::builtins::exceptions::alloc_exception(py, BuiltinExc::LookupError, "second");
            assert!(!first.is_null() && !second.is_null());
            let first_bits = MoltObject::from_ptr(first).bits();
            let second_bits = MoltObject::from_ptr(second).bits();
            unsafe {
                let first_view = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(first_bits);
                let second_view = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(second_bits);
                assert!(!first_view.is_null() && !second_view.is_null());
                errors::PyErr_SetHandledException(second_view);
                refcount::Py_INCREF(first_view);
                errors::PyErr_SetRaisedException(first_view);
                crate::test_support::restore_runtime_raised(py, second_bits);
                with_preserved_error(|| {
                    refcount::Py_INCREF(second_view);
                    errors::PyErr_SetRaisedException(second_view);
                    crate::test_support::restore_runtime_raised(py, first_bits);
                });
                assert_eq!(crate::exception_last_bits_noinc(py), Some(second_bits));
                let restored = errors::PyErr_GetRaisedException();
                let restored_owner = OwnedPyObject::from_owned(restored);
                assert_eq!(restored, first_view);
                drop(restored_owner);
                assert!(!crate::exception_pending(py));
                for operation in 0..4 {
                    refcount::Py_INCREF(first_view);
                    errors::PyErr_SetRaisedException(first_view);
                    crate::test_support::restore_runtime_raised(py, second_bits);
                    assert!(crate::exception_pending(py));
                    match operation {
                        0 => {
                            let value = errors::PyErr_GetRaisedException();
                            let value_owner = OwnedPyObject::from_owned(value);
                            assert_eq!(value, first_view);
                            drop(value_owner);
                        }
                        1 => {
                            let (mut class, mut value, mut traceback) =
                                (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
                            errors::PyErr_Fetch(&raw mut class, &raw mut value, &raw mut traceback);
                            let class_owner = OwnedPyObject::from_owned(class);
                            let value_owner = OwnedPyObject::from_owned(value);
                            let traceback_owner = OwnedPyObject::from_owned(traceback);
                            assert_eq!(value, first_view);
                            drop(class_owner);
                            drop(value_owner);
                            drop(traceback_owner);
                        }
                        2 => errors::PyErr_Clear(),
                        _ => errors::PyErr_SetRaisedException(ptr::null_mut()),
                    }
                    assert!(errors::PyErr_Occurred().is_null());
                    assert!(!crate::exception_pending(py));
                    let handled = errors::PyErr_GetHandledException();
                    let handled_owner = OwnedPyObject::from_owned(handled);
                    assert_eq!(handled, second_view);
                    drop(handled_owner);
                }
                crate::builtins::exceptions::molt_exception_set_last_attached_body(py, second_bits);
                let value = errors::PyErr_GetRaisedException();
                let value_owner = OwnedPyObject::from_owned(value);
                assert_eq!(
                    value, second_view,
                    "runtime-only raised error is transferred"
                );
                drop(value_owner);
                assert!(!crate::exception_pending(py));
                assert!(errors::PyErr_Occurred().is_null());
                errors::PyErr_SetHandledException(ptr::null_mut());
            }
            dec_ref_bits(py, first_bits);
            dec_ref_bits(py, second_bits);
        });
    }

    #[test]
    fn exception_rendering_managed_abi_uses_declaring_slots_and_owned_string_results() {
        use molt_cpython_abi::api::{errors, refcount, typeobj};
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        crate::with_gil_entry_nopanic!(py, {
            let key = crate::builtins::exceptions::alloc_exception(py, BuiltinExc::KeyError, "x");
            assert!(!key.is_null());
            let key_bits = MoltObject::from_ptr(key).bits();
            let view = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(key_bits) };
            assert!(!view.is_null());
            for (result, expected) in unsafe {
                [
                    (typeobj::PyObject_Str(view), "'x'"),
                    (typeobj::PyObject_Repr(view), "KeyError('x')"),
                    (errors::molt_native_exception_str(view), "x"),
                    (errors::molt_native_exception_repr(view), "KeyError('x')"),
                ]
            } {
                assert!(!result.is_null());
                let bits = GLOBAL_BRIDGE
                    .observed_handle_for_pyobj(result)
                    .unwrap()
                    .bits();
                assert_eq!(
                    crate::string_obj_to_owned(crate::obj_from_bits(bits)).as_deref(),
                    Some(expected)
                );
                unsafe { refcount::Py_DECREF(result) };
            }
            dec_ref_bits(py, key_bits);

            let argument = alloc_string(py, &[0xed, 0xa0, 0x80]);
            assert!(!argument.is_null());
            let argument_bits = MoltObject::from_ptr(argument).bits();
            let error = crate::builtins::exceptions::molt_exception_new_builtin_one_attached_body(
                py,
                u64::from(crate::ExcKind::from(crate::BuiltinExc::ValueError).code()),
                argument_bits,
            );
            dec_ref_bits(py, argument_bits);
            let view = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(error) };
            let rendered = unsafe { typeobj::PyObject_Str(view) };
            assert!(!rendered.is_null());
            let rendered_bits = GLOBAL_BRIDGE
                .observed_handle_for_pyobj(rendered)
                .unwrap()
                .bits();
            assert_eq!(
                rendered_bits, argument_bits,
                "single string args keep their string identity"
            );
            let replacement = crate::alloc_tuple(py, &[MoltObject::from_int(7).bits()]);
            let replacement_bits = MoltObject::from_ptr(replacement).bits();
            crate::builtins::exceptions::exception_replace_field_bits(
                py,
                error,
                crate::builtins::exceptions::ExceptionFieldSlot::Args,
                replacement_bits,
            )
            .unwrap();
            dec_ref_bits(py, replacement_bits);
            dec_ref_bits(py, error);
            let argument = crate::obj_from_bits(rendered_bits).as_ptr().unwrap();
            assert_eq!(
                unsafe {
                    std::slice::from_raw_parts(
                        crate::string_bytes(argument),
                        crate::string_len(argument),
                    )
                },
                &[0xed, 0xa0, 0x80]
            );
            unsafe { refcount::Py_DECREF(rendered) };
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn managed_type_name_observers_share_current_structural_metadata() {
        use molt_cpython_abi::api::{refcount, typeobj};
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        crate::with_gil_entry_nopanic!(py, {
            let name = MoltObject::from_ptr(alloc_string(py, b"Original")).bits();
            let class_bits = crate::molt_class_new_attached_body(py, name);
            let class = crate::obj_from_bits(class_bits)
                .as_ptr()
                .expect("class allocation");
            let base_result = crate::molt_class_set_base_attached_body(
                py,
                class_bits,
                crate::builtin_classes(py).object,
            );
            crate::dec_ref_bits(py, base_result);
            unsafe { crate::object::class_finish_definition(py, class) }
                .expect("complete the class before projecting its hierarchy");
            let view = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(class_bits) }
                .cast::<molt_cpython_abi::abi_types::PyTypeObject>();
            assert!(!view.is_null());
            let qualified = MoltObject::from_ptr(alloc_string(py, b"Outer.Q")).bits();
            assert!(unsafe { crate::class_set_qualname_bits(py, class, qualified) });
            let observed_name = unsafe { typeobj::PyType_GetName(view) };
            let observed_qualname = unsafe { typeobj::PyType_GetQualName(view) };
            assert_eq!(
                GLOBAL_BRIDGE
                    .observed_handle_for_pyobj(observed_name)
                    .unwrap()
                    .bits(),
                name
            );
            assert_eq!(
                GLOBAL_BRIDGE
                    .observed_handle_for_pyobj(observed_qualname)
                    .unwrap()
                    .bits(),
                qualified
            );
            unsafe {
                refcount::Py_DECREF(observed_name);
                refcount::Py_DECREF(observed_qualname);
            }
            {
                let raw = b"prefix.Renamed".as_slice();
                let renamed = MoltObject::from_ptr(alloc_string(py, raw)).bits();
                assert!(unsafe { crate::class_set_name_bits(py, class, renamed) });
                assert_eq!(
                    unsafe { std::ffi::CStr::from_ptr((*view).tp_name) }.to_bytes(),
                    raw
                );
                let observed = unsafe { typeobj::PyType_GetName(view) };
                assert_eq!(
                    GLOBAL_BRIDGE
                        .observed_handle_for_pyobj(observed)
                        .unwrap()
                        .bits(),
                    renamed
                );
                unsafe { refcount::Py_DECREF(observed) };
                dec_ref_bits(py, renamed);
            }
            let heap = view.cast::<molt_cpython_abi::abi_types::PyHeapTypeObject>();
            let previous_name = unsafe { crate::class_name_bits(class) };
            let previous_c_name = unsafe { (*view).tp_name };
            let previous_heap_name = unsafe { (*heap).ht_name };
            let invalid = MoltObject::from_ptr(alloc_string(py, &[0xed, 0xa0, 0x80])).bits();
            assert!(!unsafe { crate::class_set_name_bits(py, class, invalid) });
            assert!(crate::exception_pending(py));
            let exception =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
            assert!(crate::builtins::exceptions::exception_matches_kind(
                py,
                exception,
                crate::BuiltinExc::UnicodeEncodeError
            ));
            dec_ref_bits(py, exception);
            crate::molt_exception_clear_attached_body(py);
            assert_eq!(unsafe { crate::class_name_bits(class) }, previous_name);
            assert_eq!(unsafe { (*view).tp_name }, previous_c_name);
            assert_eq!(unsafe { (*heap).ht_name }, previous_heap_name);
            dec_ref_bits(py, invalid);
            for bits in [class_bits, name, qualified] {
                dec_ref_bits(py, bits);
            }
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn exception_snapshot_zero_fields_survive_bidirectional_physical_projection() {
        use crate::builtins::exceptions::{
            ExceptionFieldSlot, exception_field_is_missing, exception_field_missing_bits,
            exception_replace_field_bits, exception_typed_field_get,
            exception_typed_fields_replace_internal,
        };
        use molt_cpython_abi::abi_types::PyAttributeErrorObject;
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
        use molt_obj_model::ExceptionTypedField::{AttributeErrorName, AttributeErrorObject};

        let _guard = crate::test_support::RuntimeTestTransaction::new();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = crate::builtins::exceptions::alloc_exception(
                _py,
                BuiltinExc::AttributeError,
                "zero fields",
            );
            assert!(!ptr.is_null());
            let bits = MoltObject::from_ptr(ptr).bits();
            for value in [0.0f64.to_bits(), (-0.0f64).to_bits(), 0.0f64.to_bits()] {
                exception_typed_fields_replace_internal(
                    _py,
                    bits,
                    &[(AttributeErrorObject, value), (AttributeErrorName, value)],
                )
                .expect("publish typed zero fields");
                exception_replace_field_bits(_py, bits, ExceptionFieldSlot::Notes, value)
                    .expect("publish zero notes");
                let mut snapshot = ExceptionSnapshot::default();
                assert_eq!(
                    unsafe { hook_exception_snapshot(bits, &raw mut snapshot) },
                    0
                );
                assert_eq!(snapshot.typed_present_mask, 0b11);
                assert_ne!(snapshot.present_mask & EXCEPTION_SNAPSHOT_NOTES, 0);
                assert_eq!(snapshot.typed_handles[..2], [value, value]);
                assert_eq!(snapshot.notes, value);

                let view = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) }
                    .cast::<PyAttributeErrorObject>();
                assert!(!view.is_null());
                for field in unsafe { [(*view).obj, (*view).name, (*view).base.notes] } {
                    assert!(!field.is_null(), "present boxed zero became a NULL C field");
                    let observed = unsafe { GLOBAL_BRIDGE.molt_value_for_pyobj(field) }
                        .expect("physical field maps to a runtime value");
                    assert_eq!(observed, value);
                    dec_ref_bits(_py, observed);
                }
                assert!(GLOBAL_BRIDGE.commit_exception_view(bits));
                for name in [AttributeErrorObject, AttributeErrorName] {
                    let observed = exception_typed_field_get(_py, ptr, name)
                        .expect("typed descriptor")
                        .expect("present typed field");
                    assert_eq!(observed, value);
                    dec_ref_bits(_py, observed);
                }

                let mut malformed = snapshot;
                malformed.present_mask |= EXCEPTION_SNAPSHOT_DICT;
                malformed.dict = 0;
                assert_eq!(
                    unsafe { hook_exception_commit_snapshot(bits, &raw const malformed) },
                    -1,
                    "float zero cannot substitute for a dict"
                );
                assert_eq!(unsafe { crate::exception_notes_bits(ptr) }, value);

                // The inbound transaction must preserve the same payload even
                // after the runtime currently holds a different value.
                exception_replace_field_bits(
                    _py,
                    bits,
                    ExceptionFieldSlot::Notes,
                    MoltObject::from_int(42).bits(),
                )
                .unwrap();
                assert_eq!(
                    unsafe { hook_exception_commit_snapshot(bits, &raw const snapshot) },
                    0
                );
                assert_eq!(unsafe { crate::exception_notes_bits(ptr) }, value);
                assert!(GLOBAL_BRIDGE.refresh_exception_view(bits));
                for owned in snapshot.present_handles() {
                    dec_ref_bits(_py, owned);
                }
            }
            let none = MoltObject::none().bits();
            exception_typed_fields_replace_internal(
                _py,
                bits,
                &[(AttributeErrorObject, none), (AttributeErrorName, none)],
            )
            .unwrap();
            exception_replace_field_bits(_py, bits, ExceptionFieldSlot::Notes, none).unwrap();
            let view = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) }
                .cast::<PyAttributeErrorObject>();
            assert!(!view.is_null());
            assert!(unsafe {
                (*view).obj == &raw mut molt_cpython_abi::abi_types::Py_None
                    && (*view).name == &raw mut molt_cpython_abi::abi_types::Py_None
                    && (*view).base.notes == &raw mut molt_cpython_abi::abi_types::Py_None
            });
            assert!(GLOBAL_BRIDGE.commit_exception_view(bits));
            let mut snapshot = ExceptionSnapshot::default();
            assert_eq!(
                unsafe { hook_exception_snapshot(bits, &raw mut snapshot) },
                0
            );
            assert_eq!(snapshot.typed_present_mask, 0b11);
            assert_eq!(snapshot.typed_handles[..2], [none, none]);
            assert_ne!(snapshot.present_mask & EXCEPTION_SNAPSHOT_NOTES, 0);
            assert_eq!(snapshot.notes, none);
            let mut rejected = snapshot;
            rejected.layout_kind = molt_obj_model::ExceptionLayoutKind::Base as u8;
            assert_eq!(
                unsafe { hook_exception_commit_snapshot(bits, &raw const rejected) },
                -1
            );
            assert!(GLOBAL_BRIDGE.refresh_exception_view(bits));
            assert_eq!(
                unsafe { (*view).obj },
                &raw mut molt_cpython_abi::abi_types::Py_None
            );
            for owned in snapshot.present_handles() {
                dec_ref_bits(_py, owned);
            }
            for field in [AttributeErrorObject, AttributeErrorName] {
                crate::builtins::exceptions::exception_typed_field_delete(_py, bits, field)
                    .expect("typed descriptor")
                    .expect("delete typed field");
            }
            exception_replace_field_bits(
                _py,
                bits,
                ExceptionFieldSlot::Notes,
                exception_field_missing_bits(),
            )
            .unwrap();
            assert!(GLOBAL_BRIDGE.refresh_exception_view(bits));
            assert!(unsafe {
                (*view).obj.is_null() && (*view).name.is_null() && (*view).base.notes.is_null()
            });
            assert!(GLOBAL_BRIDGE.commit_exception_view(bits));
            assert!(exception_field_is_missing(unsafe {
                crate::exception_notes_bits(ptr)
            }));
            let mut absent = ExceptionSnapshot::default();
            assert_eq!(unsafe { hook_exception_snapshot(bits, &raw mut absent) }, 0);
            assert_eq!(absent.typed_present_mask, 0);
            assert_eq!(absent.present_mask & EXCEPTION_SNAPSHOT_NOTES, 0);
            assert_eq!(absent.notes, 0);
            for owned in absent.present_handles() {
                dec_ref_bits(_py, owned);
            }
            assert!(!crate::exception_pending(_py));
            dec_ref_bits(_py, bits);
        });
    }

    #[test]
    fn exception_snapshot_roundtrips_typed_scalars_without_handle_boxing() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let encoding_ptr = alloc_string(_py, b"utf-8");
            let object_ptr = alloc_string(_py, b"x");
            let reason_ptr = alloc_string(_py, b"typed scalar snapshot");
            assert!(!encoding_ptr.is_null() && !object_ptr.is_null() && !reason_ptr.is_null());
            let constructor_fields = [
                MoltObject::from_ptr(encoding_ptr).bits(),
                MoltObject::from_ptr(object_ptr).bits(),
                MoltObject::from_int(3).bits(),
                MoltObject::from_int(5).bits(),
                MoltObject::from_ptr(reason_ptr).bits(),
            ];
            let args_ptr = crate::alloc_tuple(_py, &constructor_fields);
            assert!(!args_ptr.is_null());
            for bits in [
                MoltObject::from_ptr(encoding_ptr).bits(),
                MoltObject::from_ptr(object_ptr).bits(),
                MoltObject::from_ptr(reason_ptr).bits(),
            ] {
                dec_ref_bits(_py, bits);
            }
            let class_bits = crate::builtins::exceptions::exception_class_bits(
                _py,
                BuiltinExc::UnicodeEncodeError,
            );
            let exception_ptr = crate::builtins::exceptions::alloc_exception_from_class_bits(
                _py,
                class_bits,
                MoltObject::from_ptr(args_ptr).bits(),
            );
            dec_ref_bits(_py, MoltObject::from_ptr(args_ptr).bits());
            assert!(!exception_ptr.is_null());
            let exception_bits = MoltObject::from_ptr(exception_ptr).bits();
            crate::builtins::exceptions::exception_typed_fields_replace_internal(
                _py,
                exception_bits,
                &[
                    (
                        molt_obj_model::ExceptionTypedField::UnicodeStart,
                        MoltObject::from_int(3).bits(),
                    ),
                    (
                        molt_obj_model::ExceptionTypedField::UnicodeEnd,
                        MoltObject::from_int(5).bits(),
                    ),
                ],
            )
            .expect("initialize UnicodeError scalar fields");

            let mut snapshot = ExceptionSnapshot::default();
            assert_eq!(
                unsafe { hook_exception_snapshot(exception_bits, &raw mut snapshot) },
                0
            );
            assert_eq!(
                snapshot.layout_kind,
                molt_obj_model::ExceptionLayoutKind::Unicode as u8
            );
            assert_eq!(snapshot.unicode_start, 3);
            assert_eq!(snapshot.unicode_end, 5);
            assert_ne!(snapshot.typed_handles[0], 0, "encoding stays a handle");
            assert_ne!(snapshot.typed_handles[1], 0, "object stays a handle");
            assert_eq!(snapshot.typed_handles[2], 0, "start is never boxed");
            assert_eq!(snapshot.typed_handles[3], 0, "end is never boxed");
            assert_ne!(snapshot.typed_handles[4], 0, "reason stays a handle");
            assert!(snapshot.typed_handles[5..].iter().all(|bits| *bits == 0));
            snapshot.unicode_start = 7;
            snapshot.unicode_end = 11;
            assert_eq!(
                unsafe { hook_exception_commit_snapshot(exception_bits, &raw const snapshot) },
                0
            );
            let start = crate::builtins::exceptions::exception_typed_field_get(
                _py,
                exception_ptr,
                molt_obj_model::ExceptionTypedField::UnicodeStart,
            )
            .expect("UnicodeError.start descriptor")
            .expect("UnicodeError.start value");
            let end = crate::builtins::exceptions::exception_typed_field_get(
                _py,
                exception_ptr,
                molt_obj_model::ExceptionTypedField::UnicodeEnd,
            )
            .expect("UnicodeError.end descriptor")
            .expect("UnicodeError.end value");
            assert_eq!(crate::obj_from_bits(start).as_int(), Some(7));
            assert_eq!(crate::obj_from_bits(end).as_int(), Some(11));
            dec_ref_bits(_py, start);
            dec_ref_bits(_py, end);
            for bits in snapshot.present_handles() {
                dec_ref_bits(_py, bits);
            }
            dec_ref_bits(_py, exception_bits);
        });
    }

    #[test]
    fn exception_landing_parent_projection_fully_initializes_fresh_child() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        crate::with_gil_entry_nopanic!(_py, {
            let child_ptr = crate::builtins::exceptions::alloc_exception(
                _py,
                BuiltinExc::ValueError,
                "fresh child",
            );
            let parent_ptr = crate::builtins::exceptions::alloc_exception(
                _py,
                BuiltinExc::RuntimeError,
                "parent",
            );
            assert!(!child_ptr.is_null() && !parent_ptr.is_null());
            let child_bits = MoltObject::from_ptr(child_ptr).bits();
            let parent_bits = MoltObject::from_ptr(parent_ptr).bits();
            for field in [
                crate::builtins::exceptions::ExceptionFieldSlot::Context,
                crate::builtins::exceptions::ExceptionFieldSlot::Cause,
            ] {
                crate::builtins::exceptions::exception_replace_field_bits(
                    _py,
                    parent_bits,
                    field,
                    child_bits,
                )
                .expect("install fresh exception child");
            }

            let parent_view = unsafe {
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(parent_bits)
            };
            assert!(!parent_view.is_null());
            let parent_view = parent_view.cast::<PyBaseExceptionObject>();
            let child_view = unsafe { (*parent_view).context };
            assert!(!child_view.is_null());
            assert_eq!(unsafe { (*parent_view).cause }, child_view);
            let child_view = child_view.cast::<PyBaseExceptionObject>();
            assert!(
                !unsafe { (*child_view).args }.is_null(),
                "a nested fresh exception must publish its mandatory args field"
            );
            assert_eq!(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE
                    .managed_handle_for_pyobj(unsafe { (*child_view).args }),
                Some(unsafe { crate::exception_args_bits(child_ptr) }),
                "the child physical args field must project its canonical runtime slot"
            );

            let none = MoltObject::none().bits();
            for field in [
                crate::builtins::exceptions::ExceptionFieldSlot::Context,
                crate::builtins::exceptions::ExceptionFieldSlot::Cause,
            ] {
                crate::builtins::exceptions::exception_replace_field_bits(
                    _py,
                    parent_bits,
                    field,
                    none,
                )
                .expect("clear child edge");
            }
            dec_ref_bits(_py, parent_bits);
            dec_ref_bits(_py, child_bits);
        });
    }

    #[test]
    fn exception_physical_c_owned_fields_retire_without_an_observation_roundtrip() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            use molt_cpython_abi::abi_types::{
                exception_layout_for_type, exception_typed_object_slot,
            };
            use molt_cpython_abi::api::refcount::{Py_INCREF, Py_XDECREF};
            use molt_obj_model::ExceptionTypedField;

            for (kind, typed_field) in [
                (crate::BuiltinExc::RuntimeError, None),
                (
                    crate::BuiltinExc::AttributeError,
                    Some(ExceptionTypedField::AttributeErrorName),
                ),
                (
                    crate::BuiltinExc::SystemExit,
                    Some(ExceptionTypedField::SystemExitCode),
                ),
                (
                    crate::BuiltinExc::StopIteration,
                    Some(ExceptionTypedField::StopIterationValue),
                ),
            ] {
                let exception =
                    crate::builtins::exceptions::alloc_exception(py, kind, "physical owner");
                assert!(!exception.is_null());
                let bits = MoltObject::from_ptr(exception).bits();
                let view = unsafe {
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits)
                }
                .cast::<PyBaseExceptionObject>();
                assert!(!view.is_null());
                // Foreign C-owned values make over-release and leaked physical
                // edges visible without relying on the managed ledger itself.
                let mut first =
                    PyObject::new(1, &raw mut molt_cpython_abi::abi_types::PyBaseObject_Type);
                let mut second =
                    PyObject::new(1, &raw mut molt_cpython_abi::abi_types::PyBaseObject_Type);
                unsafe {
                    let slot = if let Some(field) = typed_field {
                        let layout = exception_layout_for_type((*view).ob_base.ob_type).unwrap();
                        exception_typed_object_slot(view, layout, field).unwrap()
                    } else {
                        &raw mut (*view).notes
                    };
                    for incoming in [&raw mut first, &raw mut second, &raw mut second] {
                        Py_INCREF(incoming);
                        let old = std::mem::replace(&mut *slot, incoming);
                        Py_XDECREF(old);
                    }
                }
                assert_eq!(first.refcount.get(), 1);
                assert_eq!(second.refcount.get(), 2);
                // No observation/commit before terminal teardown: native
                // callbacks and failed initializers may exit on exactly this path.
                dec_ref_bits(py, bits);
                assert_eq!(first.refcount.get(), 1);
                assert_eq!(second.refcount.get(), 1);
                assert!(!crate::exception_pending(py));
            }
        });
    }

    #[test]
    fn exception_physical_c_only_cycle_is_collected_without_runtime_commit() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            let exception = crate::builtins::exceptions::alloc_exception(
                py,
                BuiltinExc::RuntimeError,
                "C cycle",
            );
            assert!(!exception.is_null());
            let bits = MoltObject::from_ptr(exception).bits();
            let view =
                unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) }
                    .cast::<PyBaseExceptionObject>();
            assert!(!view.is_null());
            unsafe {
                molt_cpython_abi::api::refcount::Py_INCREF(view.cast());
                let old = std::mem::replace(&mut (*view).notes, view.cast());
                molt_cpython_abi::api::refcount::Py_XDECREF(old);
            }
            dec_ref_bits(py, bits);
            assert!(unsafe { crate::object::gc::gc_is_tracked(exception) });
            unsafe { crate::object::gc::collect_cycles(py) };
            // Registry membership queries treat the retired address as opaque.
            assert!(!crate::object::gc::gc_membership_names(py, exception));
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn exception_landing_duplicate_physical_fields_release_once_at_parent_dealloc() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        crate::with_gil_entry_nopanic!(_py, {
            let child_ptr = crate::builtins::exceptions::alloc_exception(
                _py,
                BuiltinExc::ValueError,
                "shared child",
            );
            let parent_ptr = crate::builtins::exceptions::alloc_exception(
                _py,
                BuiltinExc::RuntimeError,
                "parent",
            );
            assert!(!child_ptr.is_null() && !parent_ptr.is_null());
            let child_bits = MoltObject::from_ptr(child_ptr).bits();
            let parent_bits = MoltObject::from_ptr(parent_ptr).bits();
            let child_baseline =
                unsafe { (*crate::header_from_obj_ptr(child_ptr)).ref_count_snapshot() };
            for field in [
                crate::builtins::exceptions::ExceptionFieldSlot::Context,
                crate::builtins::exceptions::ExceptionFieldSlot::Cause,
            ] {
                crate::builtins::exceptions::exception_replace_field_bits(
                    _py,
                    parent_bits,
                    field,
                    child_bits,
                )
                .expect("install shared child");
            }
            let parent_view = unsafe {
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(parent_bits)
            };
            assert!(!parent_view.is_null());
            let parent_view = parent_view.cast::<PyBaseExceptionObject>();
            let child_view = unsafe { (*parent_view).context };
            assert_eq!(unsafe { (*parent_view).cause }, child_view);
            assert_eq!(unsafe { (*child_view).refcount.get() }, 3);
            assert_eq!(
                unsafe { (*crate::header_from_obj_ptr(child_ptr)).ref_count_snapshot() },
                child_baseline + 3,
                "two runtime fields plus one canonical child view hold"
            );

            dec_ref_bits(_py, parent_bits);
            assert_eq!(unsafe { (*child_view).refcount.get() }, 1);
            assert_eq!(
                unsafe { (*crate::header_from_obj_ptr(child_ptr)).ref_count_snapshot() },
                child_baseline + 1,
                "parent dealloc must release both runtime and physical field occurrences"
            );
            dec_ref_bits(_py, child_bits);
        });
    }

    #[test]
    fn exception_landing_cyclic_projection_initializes_each_distinct_view_once() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        crate::with_gil_entry_nopanic!(_py, {
            let a_ptr =
                crate::builtins::exceptions::alloc_exception(_py, BuiltinExc::ValueError, "a");
            let b_ptr =
                crate::builtins::exceptions::alloc_exception(_py, BuiltinExc::TypeError, "b");
            assert!(!a_ptr.is_null() && !b_ptr.is_null());
            let a_bits = MoltObject::from_ptr(a_ptr).bits();
            let b_bits = MoltObject::from_ptr(b_ptr).bits();
            crate::builtins::exceptions::exception_replace_field_bits(
                _py,
                a_bits,
                crate::builtins::exceptions::ExceptionFieldSlot::Context,
                b_bits,
            )
            .expect("a -> b");
            crate::builtins::exceptions::exception_replace_field_bits(
                _py,
                b_bits,
                crate::builtins::exceptions::ExceptionFieldSlot::Context,
                a_bits,
            )
            .expect("b -> a");

            let a_view =
                unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(a_bits) };
            assert!(!a_view.is_null());
            let a_view = a_view.cast::<PyBaseExceptionObject>();
            let b_view = unsafe { (*a_view).context }.cast::<PyBaseExceptionObject>();
            assert!(!b_view.is_null());
            assert_eq!(unsafe { (*b_view).context }, a_view.cast::<PyObject>());
            assert!(!unsafe { (*a_view).args }.is_null());
            assert!(!unsafe { (*b_view).args }.is_null());

            let none = MoltObject::none().bits();
            for (owner, field) in [
                (
                    a_bits,
                    crate::builtins::exceptions::ExceptionFieldSlot::Context,
                ),
                (
                    b_bits,
                    crate::builtins::exceptions::ExceptionFieldSlot::Context,
                ),
            ] {
                crate::builtins::exceptions::exception_replace_field_bits(_py, owner, field, none)
                    .expect("clear cycle edge");
            }
            dec_ref_bits(_py, a_bits);
            dec_ref_bits(_py, b_bits);
        });
    }

    struct ForeignProxyMutation(UnsafeCell<usize>);

    unsafe impl Send for ForeignProxyMutation {}
    unsafe impl Sync for ForeignProxyMutation {}

    fn fetched_exception_args(value: *mut PyObject) -> Vec<RuntimeValue> {
        use molt_cpython_abi::api::{object, refcount::OwnedPyObject, sequences};
        unsafe {
            let args =
                OwnedPyObject::from_owned(object::PyObject_GetAttrString(value, c"args".as_ptr()));
            assert!(
                !args.as_ptr().is_null(),
                "normalized exception must expose args"
            );
            let count = sequences::PyTuple_Size(args.as_ptr());
            assert!(count >= 0, "exception args must be a tuple");
            (0..count)
                .map(|index| {
                    let item = sequences::PyTuple_GetItem(args.as_ptr(), index);
                    assert!(!item.is_null());
                    runtime_value(item)
                })
                .collect()
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum RuntimeValue {
        Bytes(Vec<u8>),
        Int(i64),
        Str(String),
    }

    fn runtime_value(value: *mut PyObject) -> RuntimeValue {
        use molt_cpython_abi::api::{errors, numbers, strings};
        unsafe {
            assert!(!value.is_null());
            if numbers::PyLong_Check(value) != 0 {
                let number = numbers::PyLong_AsLongLong(value);
                assert!(errors::PyErr_Occurred().is_null());
                return RuntimeValue::Int(number);
            }
            let mut length = 0;
            if strings::PyUnicode_Check(value) != 0 {
                let bytes = strings::PyUnicode_AsUTF8AndSize(value, &raw mut length);
                assert!(!bytes.is_null() && length >= 0);
                return RuntimeValue::Str(
                    String::from_utf8(
                        std::slice::from_raw_parts(bytes.cast(), length as usize).to_vec(),
                    )
                    .expect("Unicode fixture field must be valid UTF-8"),
                );
            }
            assert_ne!(
                strings::PyBytes_Check(value),
                0,
                "unexpected fixture field type"
            );
            let mut bytes = ptr::null_mut();
            assert_eq!(
                strings::PyBytes_AsStringAndSize(value, &raw mut bytes, &raw mut length),
                0
            );
            assert!(!bytes.is_null() && length >= 0);
            RuntimeValue::Bytes(std::slice::from_raw_parts(bytes.cast(), length as usize).to_vec())
        }
    }

    fn fetch_unicode_error(expected_type: *mut PyObject) -> (Vec<RuntimeValue>, Vec<RuntimeValue>) {
        let mut exc_type = ptr::null_mut();
        let mut exc_value = ptr::null_mut();
        unsafe {
            molt_cpython_abi::api::errors::PyErr_Fetch(
                &raw mut exc_type,
                &raw mut exc_value,
                ptr::null_mut(),
            )
        };
        let exc_type_owner = unsafe { OwnedPyObject::from_owned(exc_type) };
        let exc_value_owner = unsafe { OwnedPyObject::from_owned(exc_value) };
        assert!(std::ptr::eq(exc_type, expected_type));
        assert!(!exc_value.is_null());
        let args = fetched_exception_args(exc_value);
        let attrs = [c"encoding", c"object", c"start", c"end", c"reason"]
            .into_iter()
            .map(|name| unsafe {
                let attribute = molt_cpython_abi::api::refcount::OwnedPyObject::from_owned(
                    molt_cpython_abi::api::object::PyObject_GetAttrString(exc_value, name.as_ptr()),
                );
                assert!(
                    !attribute.as_ptr().is_null(),
                    "missing Unicode error attribute {name:?}"
                );
                runtime_value(attribute.as_ptr())
            })
            .collect::<Vec<_>>();
        drop(exc_type_owner);
        drop(exc_value_owner);
        (args, attrs)
    }

    fn assert_unicode_error(expected_type: *mut PyObject, expected: Vec<RuntimeValue>) {
        let (args, attrs) = fetch_unicode_error(expected_type);
        assert_eq!(
            args, expected,
            "Unicode error args lost CPython field shape"
        );
        assert_eq!(attrs, args, "Unicode error attributes drifted from args");
    }

    #[test]
    fn fetched_exception_assertion_unwind_retires_transferred_native_owner() {
        use molt_cpython_abi::api::{errors, sequences};
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            for inspect_attributes in [false, true] {
                let args = OwnedPyObject::from_owned(sequences::PyTuple_New(0));
                assert!(!args.as_ptr().is_null());
                let native = OwnedPyObject::from_owned(errors::molt_native_exception_new(
                    &raw mut PyExc_ValueError,
                    args.as_ptr(),
                    ptr::null_mut(),
                ));
                assert!(!native.as_ptr().is_null());
                let address = native.as_ptr().addr();
                assert!(crate::object::gc::native_gc_is_enrolled(address));
                errors::PyErr_SetRaisedException(native.into_ptr());
                let expected_type = if inspect_attributes {
                    (&raw mut PyExc_ValueError).cast::<PyObject>()
                } else {
                    (&raw mut PyExc_TypeError).cast::<PyObject>()
                };
                // Exercise the real helper's early identity assertion and its
                // later missing-attribute assertion with an actual C allocation.
                let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    fetch_unicode_error(expected_type)
                }));
                let failure = failure.expect_err("the deliberately incompatible fixture must fail");
                if inspect_attributes {
                    let message = failure
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| failure.downcast_ref::<&str>().copied())
                        .expect("assertion panic has a text payload");
                    assert!(
                        message.contains("missing Unicode error attribute"),
                        "{message}"
                    );
                    assert_eq!(
                        errors::PyErr_ExceptionMatches((&raw mut PyExc_AttributeError).cast()),
                        1,
                        "releasing transferred owners must preserve the inspection error"
                    );
                } else {
                    assert!(errors::PyErr_Occurred().is_null());
                    assert!(!crate::exception_pending(py));
                }
                // This is the canonical allocation observer, not a physical
                // refcount guess or an assumption about other live GC objects.
                assert!(
                    !crate::object::gc::native_gc_is_enrolled(address),
                    "assertion unwind leaked the transferred native exception"
                );
                errors::PyErr_Clear();
                assert!(!crate::exception_pending(py));
            }
        });
    }

    #[test]
    fn c_error_normalization_uses_cpython_argument_shapes() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        unsafe {
            molt_cpython_abi::api::errors::PyErr_SetObject(
                (&raw mut PyExc_TypeError).cast::<PyObject>(),
                &raw mut molt_cpython_abi::abi_types::Py_None,
            )
        };
        let mut exc_type = ptr::null_mut();
        let mut exc_value = ptr::null_mut();
        unsafe {
            molt_cpython_abi::api::errors::PyErr_Fetch(
                &mut exc_type,
                &mut exc_value,
                ptr::null_mut(),
            )
        };
        let exc_type_owner = unsafe { OwnedPyObject::from_owned(exc_type) };
        let exc_value_owner = unsafe { OwnedPyObject::from_owned(exc_value) };
        assert!(std::ptr::eq(
            exc_type,
            (&raw mut PyExc_TypeError).cast::<PyObject>()
        ));
        assert!(!exc_value.is_null());
        assert!(!std::ptr::eq(
            exc_value,
            &raw mut molt_cpython_abi::abi_types::Py_None
        ));
        let args = fetched_exception_args(exc_value);
        assert!(
            args.is_empty(),
            "expected zero exception args, got {args:?}"
        );
        drop(exc_type_owner);
        drop(exc_value_owner);

        let tuple_bits = with_gil(|_py| {
            let tuple_ptr = crate::alloc_tuple(
                _py,
                &[
                    MoltObject::from_int(11).bits(),
                    MoltObject::from_int(22).bits(),
                ],
            );
            assert!(!tuple_ptr.is_null());
            MoltObject::from_ptr(tuple_ptr).bits()
        });
        let tuple =
            unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.owned_handle_to_pyobj(tuple_bits) };
        assert!(!tuple.is_null());
        unsafe {
            molt_cpython_abi::api::errors::PyErr_SetObject(
                (&raw mut PyExc_ValueError).cast::<PyObject>(),
                tuple,
            );
            molt_cpython_abi::api::refcount::Py_DECREF(tuple);
        }
        exc_type = ptr::null_mut();
        exc_value = ptr::null_mut();
        unsafe {
            molt_cpython_abi::api::errors::PyErr_Fetch(
                &mut exc_type,
                &mut exc_value,
                ptr::null_mut(),
            )
        };
        let exc_type_owner = unsafe { OwnedPyObject::from_owned(exc_type) };
        let exc_value_owner = unsafe { OwnedPyObject::from_owned(exc_value) };
        assert!(std::ptr::eq(
            exc_type,
            (&raw mut PyExc_ValueError).cast::<PyObject>()
        ));
        assert_eq!(
            fetched_exception_args(exc_value),
            vec![RuntimeValue::Int(11), RuntimeValue::Int(22)]
        );
        drop(exc_type_owner);
        drop(exc_value_owner);
    }

    #[test]
    fn c_unicode_codec_errors_preserve_cpython_args_and_attributes() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        let decode_type = (&raw mut PyExc_UnicodeDecodeError).cast::<PyObject>();
        let encode_type = (&raw mut PyExc_UnicodeEncodeError).cast::<PyObject>();
        let decode = |encoding: &str, object: &[u8], start: i64, end: i64, reason: &str| {
            assert_unicode_error(
                decode_type,
                vec![
                    RuntimeValue::Str(encoding.to_owned()),
                    RuntimeValue::Bytes(object.to_vec()),
                    RuntimeValue::Int(start),
                    RuntimeValue::Int(end),
                    RuntimeValue::Str(reason.to_owned()),
                ],
            );
        };
        let encode = |encoding: &str, object: &str, start: i64, end: i64, reason: &str| {
            assert_unicode_error(
                encode_type,
                vec![
                    RuntimeValue::Str(encoding.to_owned()),
                    RuntimeValue::Str(object.to_owned()),
                    RuntimeValue::Int(start),
                    RuntimeValue::Int(end),
                    RuntimeValue::Str(reason.to_owned()),
                ],
            );
        };

        let invalid_start = [0xff_u8];
        assert!(
            unsafe {
                molt_cpython_abi::api::strings::PyUnicode_DecodeUTF8(
                    invalid_start.as_ptr().cast(),
                    invalid_start.len() as isize,
                    ptr::null(),
                )
            }
            .is_null()
        );
        decode("utf-8", &invalid_start, 0, 1, "invalid start byte");

        let invalid_continuation = [0xf0_u8, 0x9f, b'('];
        assert!(
            unsafe {
                molt_cpython_abi::api::strings::PyUnicode_FromStringAndSize(
                    invalid_continuation.as_ptr().cast(),
                    invalid_continuation.len() as isize,
                )
            }
            .is_null()
        );
        decode(
            "utf-8",
            &invalid_continuation,
            0,
            2,
            "invalid continuation byte",
        );

        let incomplete = [0xe2_u8, 0x82];
        assert!(
            unsafe {
                molt_cpython_abi::api::strings::PyUnicode_DecodeUTF8(
                    incomplete.as_ptr().cast(),
                    incomplete.len() as isize,
                    ptr::null(),
                )
            }
            .is_null()
        );
        decode("utf-8", &incomplete, 0, 2, "unexpected end of data");

        let invalid_ascii = [b'a', 0xff];
        assert!(
            unsafe {
                molt_cpython_abi::api::strings::PyUnicode_DecodeASCII(
                    invalid_ascii.as_ptr().cast(),
                    invalid_ascii.len() as isize,
                    ptr::null(),
                )
            }
            .is_null()
        );
        decode("ascii", &invalid_ascii, 1, 2, "ordinal not in range(128)");

        for (object, start, end, reason) in [
            (&[0xff, 0xfe, b'A'][..], 2, 3, "truncated data"),
            (
                &[0xff, 0xfe, 0x00, 0xd8][..],
                2,
                4,
                "unexpected end of data",
            ),
            (
                &[0xff, 0xfe, 0x00, 0xd8, b'A', 0x00][..],
                2,
                4,
                "illegal UTF-16 surrogate",
            ),
            (&[0xff, 0xfe, 0x00, 0xdc][..], 2, 4, "illegal encoding"),
        ] {
            let mut byteorder = 0;
            assert!(
                unsafe {
                    molt_cpython_abi::api::strings::PyUnicode_DecodeUTF16(
                        object.as_ptr().cast(),
                        object.len() as isize,
                        ptr::null(),
                        &raw mut byteorder,
                    )
                }
                .is_null()
            );
            assert_eq!(byteorder, -1);
            decode("utf-16-le", object, start, end, reason);
        }

        let text = "aé€z";
        let unicode = unsafe {
            molt_cpython_abi::api::strings::PyUnicode_FromStringAndSize(
                text.as_ptr().cast(),
                text.len() as isize,
            )
        };
        assert!(!unicode.is_null());

        assert!(
            unsafe { molt_cpython_abi::api::strings::PyUnicode_AsASCIIString(unicode) }.is_null()
        );
        encode("ascii", text, 1, 3, "ordinal not in range(128)");

        assert!(
            unsafe { molt_cpython_abi::api::strings::PyUnicode_AsLatin1String(unicode) }.is_null()
        );
        encode("latin-1", text, 2, 3, "ordinal not in range(256)");

        assert!(
            unsafe {
                molt_cpython_abi::api::strings::PyUnicode_AsEncodedString(
                    unicode,
                    c"ascii".as_ptr(),
                    ptr::null(),
                )
            }
            .is_null()
        );
        encode("ascii", text, 1, 3, "ordinal not in range(128)");

        assert!(
            unsafe {
                molt_cpython_abi::api::strings::PyUnicode_AsEncodedString(
                    unicode,
                    c"latin-1".as_ptr(),
                    ptr::null(),
                )
            }
            .is_null()
        );
        encode("latin-1", text, 2, 3, "ordinal not in range(256)");
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(unicode) };
    }

    #[test]
    fn c_error_normalization_preserves_subclass_instance_and_actual_type() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let index_handle = molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .molt_handle_for_pyobj((&raw mut PyExc_IndexError).cast::<PyObject>())
            .expect("IndexError singleton must be bound")
            .bits();
        let type_error_handle = molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .molt_handle_for_pyobj((&raw mut PyExc_TypeError).cast::<PyObject>())
            .expect("TypeError singleton must be bound")
            .bits();
        with_gil(|_py| {
            assert_eq!(
                crate::builtins::type_names::class_type_name(
                    _py,
                    crate::TypeNameForm::TpName,
                    index_handle
                ),
                "IndexError"
            );
            assert_eq!(
                crate::builtins::type_names::class_type_name(
                    _py,
                    crate::TypeNameForm::TpName,
                    type_error_handle
                ),
                "TypeError"
            );
        });
        unsafe {
            molt_cpython_abi::api::errors::PyErr_Clear();
            molt_cpython_abi::api::errors::PyErr_SetNone(
                (&raw mut PyExc_IndexError).cast::<PyObject>(),
            );
        }
        let mut original_type = ptr::null_mut();
        let mut original_value = ptr::null_mut();
        unsafe {
            molt_cpython_abi::api::errors::PyErr_Fetch(
                &mut original_type,
                &mut original_value,
                ptr::null_mut(),
            )
        };
        let original_type_owner = unsafe { OwnedPyObject::from_owned(original_type) };
        let original_value_owner = unsafe { OwnedPyObject::from_owned(original_value) };
        let normalized_detail = molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .molt_handle_for_pyobj(original_value)
            .map(|handle| {
                with_gil(|_py| {
                    crate::obj_from_bits(handle.bits())
                        .as_ptr()
                        .map(|exc_ptr| {
                            format!(
                                "{}: {}",
                                crate::builtins::type_names::class_type_name(
                                    _py,
                                    crate::TypeNameForm::TpName,
                                    unsafe { crate::object_class_bits(exc_ptr) }
                                ),
                                crate::format_exception_message(_py, exc_ptr)
                            )
                        })
                        .unwrap_or_else(|| "<inline error>".to_owned())
                })
            })
            .unwrap_or_else(|| "<foreign error>".to_owned());
        assert!(
            std::ptr::eq(
                original_type,
                (&raw mut PyExc_IndexError).cast::<PyObject>()
            ),
            "PyErr_SetNone normalized to {} {:p}, expected IndexError {:p}; value={:p}; detail={}",
            molt_cpython_abi::abi_types::exc_singleton_name(original_type)
                .unwrap_or("<non-singleton>"),
            original_type,
            (&raw mut PyExc_IndexError).cast::<PyObject>(),
            original_value,
            normalized_detail,
        );
        unsafe {
            molt_cpython_abi::api::errors::PyErr_SetObject(
                (&raw mut PyExc_LookupError).cast::<PyObject>(),
                original_value,
            );
            drop(original_type_owner);
        }
        let mut normalized_type = ptr::null_mut();
        let mut normalized_value = ptr::null_mut();
        unsafe {
            molt_cpython_abi::api::errors::PyErr_Fetch(
                &mut normalized_type,
                &mut normalized_value,
                ptr::null_mut(),
            )
        };
        let normalized_type_owner = unsafe { OwnedPyObject::from_owned(normalized_type) };
        let normalized_value_owner = unsafe { OwnedPyObject::from_owned(normalized_value) };
        assert!(std::ptr::eq(
            normalized_type,
            (&raw mut PyExc_IndexError).cast::<PyObject>()
        ));
        assert!(std::ptr::eq(normalized_value, original_value));
        drop(original_value_owner);
        drop(normalized_type_owner);
        drop(normalized_value_owner);
    }

    #[test]
    fn c_error_restore_and_managed_traceback_get_set_roundtrip_identity() {
        use molt_cpython_abi::abi_types::{PyFrameObject, PyTracebackObject};
        use molt_cpython_abi::api::{errors, mapping, object};

        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        unsafe {
            molt_cpython_abi::api::errors::PyErr_Clear();
            molt_cpython_abi::api::errors::PyErr_SetNone(
                (&raw mut PyExc_TypeError).cast::<PyObject>(),
            );
        }
        let mut exc_type = ptr::null_mut();
        let mut exc_value = ptr::null_mut();
        unsafe {
            molt_cpython_abi::api::errors::PyErr_Fetch(
                &mut exc_type,
                &mut exc_value,
                ptr::null_mut(),
            )
        };
        let exc_type_owner = unsafe { OwnedPyObject::from_owned(exc_type) };
        let exc_value_owner = unsafe { OwnedPyObject::from_owned(exc_value) };
        let frame = unsafe {
            let code = OwnedPyObject::from_owned(
                object::PyCode_NewEmpty(c"inspection.py".as_ptr(), c"inspection".as_ptr(), 19)
                    .cast(),
            );
            let globals = OwnedPyObject::from_owned(mapping::PyDict_New());
            assert!(!code.as_ptr().is_null() && !globals.as_ptr().is_null());
            let frame = OwnedPyObject::from_owned(
                object::PyFrame_New(
                    object::PyThreadState_Get(),
                    code.as_ptr().cast(),
                    globals.as_ptr(),
                    ptr::null_mut(),
                )
                .cast(),
            );
            assert_eq!(object::PyFrame_Check(frame.as_ptr()), 1);
            let position = frame.as_ptr().cast::<PyFrameObject>();
            assert_eq!(object::PyFrame_GetLineNumber(position), 19);
            let original_code = code.as_ptr();
            drop(code);
            let observed_code = OwnedPyObject::from_owned(object::PyFrame_GetCode(position).cast());
            assert_eq!(observed_code.as_ptr(), original_code);
            assert!(object::PyFrame_GetBack(position).is_null());
            errors::PyErr_SetRaisedException(object::Py_NewRef(exc_value));
            assert_eq!(object::PyTraceBack_Here(position), 0);
            assert_eq!(object::PyTraceBack_Here(position), 0);
            let raised = OwnedPyObject::from_owned(errors::PyErr_GetRaisedException());
            assert_eq!(raised.as_ptr(), exc_value);
            frame
        };
        let traceback = unsafe { errors::PyException_GetTraceback(exc_value) };
        let traceback_owner = unsafe { OwnedPyObject::from_owned(traceback) };
        assert!(!traceback.is_null());
        let public_view = traceback.cast::<PyTracebackObject>();
        unsafe {
            assert_eq!((*public_view).tb_frame.cast::<PyObject>(), frame.as_ptr());
            assert_eq!((*public_view).tb_lineno, 19);
            assert!(!(*public_view).tb_next.is_null());
            let old_next = ptr::replace(&raw mut (*public_view).tb_next, ptr::null_mut());
            molt_cpython_abi::api::refcount::Py_DECREF(old_next.cast());
            let bits = molt_cpython_abi::bridge::molt_capi_pyobj_to_handle(traceback);
            assert_ne!(bits, 0);
            with_gil(|py| {
                let next = crate::builtins::attributes::get_attr_name(
                    py,
                    bits,
                    crate::NameId::TbNext.bits(py),
                )
                .expect("direct C traceback replacement");
                assert!(MoltObject::from_bits(next).is_none());
                dec_ref_bits(py, next);
            });
        }
        assert_eq!(
            unsafe {
                molt_cpython_abi::api::errors::PyException_SetTraceback(exc_value, traceback)
            },
            0
        );
        let direct = unsafe { molt_cpython_abi::api::errors::PyException_GetTraceback(exc_value) };
        let direct_owner = unsafe { OwnedPyObject::from_owned(direct) };
        assert!(std::ptr::eq(direct, traceback));
        unsafe {
            drop(direct_owner);
            let restored_traceback_owner = OwnedPyObject::from_borrowed(traceback);
            molt_cpython_abi::api::errors::PyErr_Restore(
                exc_type_owner.into_ptr(),
                exc_value_owner.into_ptr(),
                restored_traceback_owner.into_ptr(),
            );
        }
        let mut fetched_type = ptr::null_mut();
        let mut fetched_value = ptr::null_mut();
        let mut fetched_traceback = ptr::null_mut();
        unsafe {
            molt_cpython_abi::api::errors::PyErr_Fetch(
                &mut fetched_type,
                &mut fetched_value,
                &mut fetched_traceback,
            )
        };
        let fetched_type_owner = unsafe { OwnedPyObject::from_owned(fetched_type) };
        let fetched_value_owner = unsafe { OwnedPyObject::from_owned(fetched_value) };
        let fetched_traceback_owner = unsafe { OwnedPyObject::from_owned(fetched_traceback) };
        assert!(std::ptr::eq(
            fetched_type,
            (&raw mut PyExc_TypeError).cast::<PyObject>()
        ));
        assert!(std::ptr::eq(fetched_value, exc_value));
        assert!(std::ptr::eq(fetched_traceback, traceback));
        drop(fetched_type_owner);
        drop(fetched_value_owner);
        drop(fetched_traceback_owner);
        drop(traceback_owner);
    }

    #[test]
    #[ignore = "process-global GIL custody stress; run as the sole selected test"]
    fn gil_custody_recursive_ensure_and_allow_threads_make_progress() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();

        let runtime_guard = GilGuard::new();
        crate::concurrency::gil::hold_runtime_gil(runtime_guard);

        let outer = unsafe { molt_cpython_abi::api::object::PyGILState_Ensure() };
        let inner = unsafe { molt_cpython_abi::api::object::PyGILState_Ensure() };
        assert_eq!(outer, CGilState::LOCKED);
        assert_eq!(inner, CGilState::LOCKED);
        assert_eq!(
            unsafe { molt_cpython_abi::api::object::PyGILState_Check() },
            1
        );
        unsafe { molt_cpython_abi::api::object::PyGILState_Release(inner) };
        unsafe { molt_cpython_abi::api::object::PyGILState_Release(outer) };

        const WORKERS: usize = 8;
        const ACQUISITIONS: usize = 2_000;
        let mutation = Arc::new(ForeignProxyMutation(UnsafeCell::new(0)));
        let active = Arc::new(TestAtomicUsize::new(0));
        let max_active = Arc::new(TestAtomicUsize::new(0));
        let started = Arc::new(TestAtomicUsize::new(0));
        let finished = Arc::new(TestAtomicUsize::new(0));
        let stop_watchdog = Arc::new(AtomicBool::new(false));

        let watchdog_finished = Arc::clone(&finished);
        let watchdog_stop = Arc::clone(&stop_watchdog);
        let watchdog = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !watchdog_stop.load(AtomicOrdering::Acquire) {
                assert!(
                    Instant::now() < deadline,
                    "GIL custody stress made no progress"
                );
                if watchdog_finished.load(AtomicOrdering::Acquire) == WORKERS {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });

        let mut workers = Vec::new();
        for _ in 0..WORKERS {
            let mutation = Arc::clone(&mutation);
            let active = Arc::clone(&active);
            let max_active = Arc::clone(&max_active);
            let started = Arc::clone(&started);
            let finished = Arc::clone(&finished);
            workers.push(std::thread::spawn(move || {
                started.fetch_add(1, AtomicOrdering::Release);
                for _ in 0..ACQUISITIONS {
                    let state = unsafe { molt_cpython_abi::api::object::PyGILState_Ensure() };
                    assert_eq!(
                        state,
                        CGilState::UNLOCKED,
                        "fresh worker acquisition must report unlocked"
                    );
                    let recursive = unsafe { molt_cpython_abi::api::object::PyGILState_Ensure() };
                    assert_eq!(
                        recursive,
                        CGilState::LOCKED,
                        "recursive Ensure must report locked"
                    );
                    unsafe { molt_cpython_abi::api::object::PyGILState_Release(recursive) };
                    let now = active.fetch_add(1, AtomicOrdering::AcqRel) + 1;
                    max_active.fetch_max(now, AtomicOrdering::AcqRel);
                    unsafe {
                        let value = mutation.0.get();
                        *value = (*value).wrapping_add(1);
                    }
                    active.fetch_sub(1, AtomicOrdering::AcqRel);
                    unsafe { molt_cpython_abi::api::object::PyGILState_Release(state) };
                }
                finished.fetch_add(1, AtomicOrdering::Release);
            }));
        }

        while started.load(AtomicOrdering::Acquire) != WORKERS {
            std::thread::yield_now();
        }
        while finished.load(AtomicOrdering::Acquire) != WORKERS {
            let _extension_call = RuntimeExecutionGuard::enter();
            let saved = unsafe { molt_cpython_abi::api::object::PyEval_SaveThread() };
            std::thread::yield_now();
            unsafe { molt_cpython_abi::api::object::PyEval_RestoreThread(saved) };
        }

        {
            let _release = GilReleaseGuard::suspend();
            for worker in workers {
                worker.join().expect("worker panicked");
            }
        }
        stop_watchdog.store(true, AtomicOrdering::Release);
        watchdog.join().expect("watchdog panicked");

        assert_eq!(max_active.load(AtomicOrdering::Acquire), 1);
        assert_eq!(
            unsafe { *mutation.0.get() },
            WORKERS * ACQUISITIONS,
            "foreign-proxy mutation lost updates despite GIL custody"
        );
        crate::concurrency::gil::release_runtime_gil();
    }

    #[test]
    fn gil_ensure_scalar_custody_is_nested_and_exact() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        let baseline = molt_cpython_abi::api::object::runtime_execution_attachment_count();
        let retained_baseline =
            molt_cpython_abi::api::object::runtime_retained_thread_state_count();

        std::thread::spawn(move || {
            assert!(!gil_owned_by_current_thread());
            let outer = gil_ensure_unit();
            assert_eq!(outer, CGilState::UNLOCKED);
            assert_eq!(
                molt_cpython_abi::api::object::runtime_execution_attachment_count(),
                baseline + 1,
                "outer Ensure must establish exactly one runtime attachment"
            );
            assert_eq!(
                molt_cpython_abi::api::object::runtime_retained_thread_state_count(),
                retained_baseline + 1,
                "first-ever Ensure must create exactly one retained state"
            );
            let inner = gil_ensure_unit();
            assert_eq!(inner, CGilState::LOCKED);
            unsafe {
                molt_cpython_abi::api::errors::PyErr_SetString(
                    (&raw mut PyExc_MemoryError).cast::<PyObject>(),
                    c"outer PyGILState custody".as_ptr(),
                );
            }
            gil_leave_unit(inner);
            assert!(gil_owned_by_current_thread());
            assert!(!unsafe { molt_cpython_abi::api::errors::PyErr_Occurred() }.is_null());
            gil_leave_unit(outer);
            assert!(!gil_owned_by_current_thread());
            assert_eq!(
                molt_cpython_abi::api::object::runtime_execution_attachment_count(),
                baseline,
                "outer Release must detach exactly once"
            );
            assert_eq!(
                molt_cpython_abi::api::object::runtime_retained_thread_state_count(),
                retained_baseline,
                "final Release must destroy state created by first-ever Ensure"
            );
        })
        .join()
        .unwrap();

        std::thread::spawn(move || {
            let ordinary = RuntimeExecutionGuard::enter();
            let preexisting = unsafe { molt_cpython_abi::api::object::PyThreadState_Get() };
            unsafe {
                molt_cpython_abi::api::errors::PyErr_SetString(
                    (&raw mut PyExc_MemoryError).cast::<PyObject>(),
                    c"pre-existing runtime state".as_ptr(),
                );
            }
            drop(ordinary);

            let ensured = gil_ensure_unit();
            assert_eq!(
                unsafe { molt_cpython_abi::api::object::PyThreadState_Get() },
                preexisting,
                "Ensure must reuse an ordinary pre-existing thread state"
            );
            gil_leave_unit(ensured);

            let observer = RuntimeExecutionGuard::enter();
            assert_eq!(
                unsafe { molt_cpython_abi::api::object::PyThreadState_Get() },
                preexisting
            );
            assert!(
                !unsafe { molt_cpython_abi::api::errors::PyErr_Occurred() }.is_null(),
                "final Release must preserve state it did not create"
            );
            unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
            drop(observer);
            drop(RuntimeExecutionGuard::enter_with_worker_cleanup());
        })
        .join()
        .unwrap();

        assert!(
            crate::test_support::catch_expected_unwind(|| gil_leave_unit(CGilState::LOCKED))
                .is_err(),
            "unmatched PyGILState_Release must fail closed"
        );
    }

    #[test]
    fn cpython_thread_state_is_stable_attached_and_save_restore_exact() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        assert_eq!(
            unsafe { molt_cpython_abi::api::object::Py_IsInitialized() },
            1
        );
        assert_eq!(
            unsafe { hook_attached_runtime_context() },
            molt_cpython_abi::hooks::AttachedRuntimeContextKind::Detached as u32,
            "initialized main thread is not attached until an execution boundary says so"
        );

        let ensure_state = unsafe { molt_cpython_abi::api::object::PyGILState_Ensure() };
        let expected_attached = if cfg!(feature = "free-threaded") {
            molt_cpython_abi::hooks::AttachedRuntimeContextKind::NativeFreeThreaded
        } else {
            molt_cpython_abi::hooks::AttachedRuntimeContextKind::NativeGil
        };
        assert_eq!(
            unsafe { hook_attached_runtime_context() },
            expected_attached as u32
        );
        let tstate = unsafe { molt_cpython_abi::api::object::PyThreadState_Get() };
        assert!(!tstate.is_null());
        assert_eq!(
            unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() },
            tstate
        );
        let tstate_id = unsafe { molt_cpython_abi::api::object::PyThreadState_GetID(tstate) };
        assert_ne!(tstate_id, 0);
        let interp = unsafe { molt_cpython_abi::api::object::PyThreadState_GetInterpreter(tstate) };
        assert!(!interp.is_null());
        assert_eq!(
            unsafe { molt_cpython_abi::api::object::PyInterpreterState_GetID(interp) },
            0
        );
        assert_eq!(
            unsafe {
                molt_cpython_abi::api::object::PyInterpreterState_GetIDFromThreadState(tstate)
            },
            0
        );
        assert!(unsafe { molt_cpython_abi::api::object::PyThreadState_GetFrame(tstate) }.is_null());

        let saved = unsafe { molt_cpython_abi::api::object::PyEval_SaveThread() };
        assert_eq!(saved, tstate);
        assert!(unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() }.is_null());
        unsafe { molt_cpython_abi::api::object::PyEval_RestoreThread(saved) };
        assert_eq!(
            unsafe { molt_cpython_abi::api::object::PyThreadState_Get() },
            tstate
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::object::PyThreadState_GetID(tstate) },
            tstate_id
        );
        unsafe { molt_cpython_abi::api::object::PyGILState_Release(ensure_state) };
        assert!(unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() }.is_null());
        assert_eq!(
            unsafe { hook_attached_runtime_context() },
            molt_cpython_abi::hooks::AttachedRuntimeContextKind::Detached as u32
        );
    }

    #[test]
    fn pending_call_failure_ends_in_exactly_one_boundary_exception_domain() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        PENDING_CALL_TEST_CALLBACKS.store(0, AtomicOrdering::Relaxed);

        assert_eq!(
            unsafe { hook_attached_runtime_context() },
            molt_cpython_abi::hooks::AttachedRuntimeContextKind::Detached as u32
        );
        assert_eq!(
            unsafe {
                molt_cpython_abi::api::pending_calls::Py_AddPendingCall(
                    Some(pending_call_test_noop),
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!(
            molt_cpython_abi::api::pending_calls::Py_MakePendingCalls(),
            -1
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::errors::PyErr_Occurred() },
            (&raw mut molt_cpython_abi::abi_types::PyExc_SystemError).cast::<PyObject>()
        );
        assert_eq!(unsafe { hook_exception_pending() }, 0);
        assert_eq!(PENDING_CALL_TEST_CALLBACKS.load(AtomicOrdering::Relaxed), 0);
        let detached_error = molt_cpython_abi::api::errors::take_current_error()
            .expect("detached refusal owns one C indicator");
        assert!(
            detached_error.value.is_null(),
            "detached refusal must not construct a Python instance"
        );
        assert!(detached_error.traceback.is_null());
        molt_cpython_abi::api::errors::restore_current_error_exact(detached_error);
        unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
        assert_eq!(
            unsafe { hook_exception_pending() },
            0,
            "clearing the direct C boundary must not reveal stale runtime residue"
        );

        let attachment = unsafe { molt_cpython_abi::api::object::PyGILState_Ensure() };
        assert_eq!(
            molt_cpython_abi::api::pending_calls::Py_MakePendingCalls(),
            0
        );
        assert_eq!(PENDING_CALL_TEST_CALLBACKS.load(AtomicOrdering::Relaxed), 1);

        assert_eq!(
            unsafe {
                molt_cpython_abi::api::pending_calls::Py_AddPendingCall(
                    Some(pending_call_test_type_error),
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!(
            crate::with_gil_entry_nopanic!(__entry_py, {
                crate::builtins::exceptions::molt_async_work_poll_and_exception_pending_attached_body(__entry_py)
            }),
            1,
            "drain rc must branch while the C TypeError moves into runtime custody"
        );
        assert!(
            molt_cpython_abi::api::errors::take_current_error().is_none(),
            "the runtime safepoint must consume the C indicator"
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::errors::PyErr_Occurred() },
            (&raw mut molt_cpython_abi::abi_types::PyExc_TypeError).cast::<PyObject>()
        );
        assert!(
            molt_cpython_abi::api::errors::take_current_error().is_none(),
            "observing the pending type must not create a C-owned error"
        );
        assert_eq!(pending_exception_type_for_assertion(), "TypeError");
        assert_eq!(
            pending_exception_message_for_assertion(),
            "exact pending-call callback TypeError"
        );

        assert_eq!(
            unsafe {
                molt_cpython_abi::api::pending_calls::Py_AddPendingCall(
                    Some(pending_call_test_runtime_type_error),
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!(
            crate::with_gil_entry_nopanic!(__entry_py, {
                crate::builtins::exceptions::molt_async_work_poll_and_exception_pending_attached_body(__entry_py)
            }),
            1
        );
        assert!(
            molt_cpython_abi::api::errors::take_current_error().is_none(),
            "a runtime-originated TypeError must stay in runtime custody"
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::errors::PyErr_Occurred() },
            (&raw mut molt_cpython_abi::abi_types::PyExc_TypeError).cast::<PyObject>()
        );
        assert!(
            molt_cpython_abi::api::errors::take_current_error().is_none(),
            "observing the pending type must not create a C-owned error"
        );
        assert_eq!(pending_exception_type_for_assertion(), "TypeError");
        assert_eq!(
            pending_exception_message_for_assertion(),
            "exact runtime pending-call TypeError"
        );
        unsafe { molt_cpython_abi::api::object::PyGILState_Release(attachment) };
    }

    #[test]
    fn fused_finally_poll_services_callback_and_returns_owned_pending_exception() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        PENDING_CALL_TEST_CALLBACKS.store(0, AtomicOrdering::Relaxed);
        let attachment = unsafe { molt_cpython_abi::api::object::PyGILState_Ensure() };

        assert_eq!(
            unsafe {
                molt_cpython_abi::api::pending_calls::Py_AddPendingCall(
                    Some(pending_call_test_runtime_type_error),
                    ptr::null_mut(),
                )
            },
            0
        );
        let exc_bits = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::builtins::exceptions::molt_async_work_poll_and_exception_last_pending_attached_body(__entry_py)
        });
        assert_eq!(PENDING_CALL_TEST_CALLBACKS.load(AtomicOrdering::Relaxed), 1);
        assert!(
            !MoltObject::from_bits(exc_bits).is_none(),
            "the fused observer must return the callback exception object"
        );
        assert!(
            molt_cpython_abi::api::errors::take_current_error().is_none(),
            "the runtime safepoint must consume the C exception indicator"
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::errors::PyErr_Occurred() },
            (&raw mut molt_cpython_abi::abi_types::PyExc_TypeError).cast::<PyObject>()
        );
        assert!(
            molt_cpython_abi::api::errors::take_current_error().is_none(),
            "observing the pending type must not create a C-owned error"
        );

        with_gil(|_py| {
            assert!(crate::exception_pending(_py));
            let exc_ptr = MoltObject::from_bits(exc_bits)
                .as_ptr()
                .expect("fused observer returned a heap exception");
            assert_eq!(
                crate::format_exception_message(_py, exc_ptr),
                "exact runtime pending-call TypeError"
            );

            crate::clear_exception(_py);
            assert!(
                !crate::exception_pending(_py),
                "finally arbitration owns whether the pending slot is cleared"
            );
            assert_eq!(
                crate::format_exception_message(_py, exc_ptr),
                "exact runtime pending-call TypeError",
                "the fused result must own the exception independently of the pending slot"
            );
            crate::dec_ref_bits(_py, exc_bits);
        });
        unsafe { molt_cpython_abi::api::object::PyGILState_Release(attachment) };
    }

    #[test]
    fn cpython_gilstate_restores_preexisting_internal_custody_without_attachment_leak() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();

        let internal = GilGuard::new();
        assert!(unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() }.is_null());
        let outer = unsafe { molt_cpython_abi::api::object::PyGILState_Ensure() };
        let inner = unsafe { molt_cpython_abi::api::object::PyGILState_Ensure() };
        assert_eq!(outer, CGilState::LOCKED);
        assert_eq!(inner, CGilState::LOCKED);
        assert!(!unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() }.is_null());
        unsafe { molt_cpython_abi::api::object::PyGILState_Release(inner) };
        assert!(!unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() }.is_null());
        unsafe { molt_cpython_abi::api::object::PyGILState_Release(outer) };
        assert!(unsafe { molt_cpython_abi::api::object::_PyThreadState_UncheckedGet() }.is_null());
        assert!(gil_owned_by_current_thread());
        drop(internal);
    }

    #[test]
    fn cpython_thread_state_metadata_accepts_live_foreign_state_but_not_custody() {
        use molt_cpython_abi::api::object::{
            PyEval_RestoreThread, PyEval_SaveThread, PyGILState_Ensure, PyGILState_Release,
            PyInterpreterState_GetID, PyInterpreterState_GetIDFromThreadState, PyThreadState_Get,
            PyThreadState_GetFrame, PyThreadState_GetID, PyThreadState_GetInterpreter,
        };
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();

        std::thread::scope(|scope| {
            let (publish, observe) = std::sync::mpsc::channel();
            let (keep_live, retire) = std::sync::mpsc::channel::<()>();
            scope.spawn(move || unsafe {
                let state = PyGILState_Ensure();
                let tstate = PyThreadState_Get();
                let id = PyThreadState_GetID(tstate);
                // Keep the registration live while the inspecting thread
                // acquires execution custody to project a Python frame.
                let saved = PyEval_SaveThread();
                if publish.send((tstate.expose_provenance(), id)).is_ok() {
                    let _ = retire.recv();
                }
                PyEval_RestoreThread(saved);
                PyGILState_Release(state);
            });

            let (foreign, id) = observe.recv().unwrap();
            let foreign = std::ptr::with_exposed_provenance_mut(foreign);
            unsafe {
                assert_eq!(PyThreadState_GetID(foreign), id);
                assert_eq!(
                    PyInterpreterState_GetID(PyThreadState_GetInterpreter(foreign)),
                    0
                );
                assert_eq!(PyInterpreterState_GetIDFromThreadState(foreign), 0);
                assert!(PyThreadState_GetFrame(foreign).is_null());
            }
            drop(keep_live);
        });
    }

    #[test]
    fn save_thread_single_slot_rejects_nested_and_unmatched_transitions() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(
            crate::test_support::catch_expected_unwind(gil_save_thread).is_err(),
            "PyEval_SaveThread without GIL custody must fail closed"
        );
        let guard = GilGuard::new();
        gil_save_thread();
        assert!(!gil_owned_by_current_thread());
        assert!(
            crate::test_support::catch_expected_unwind(gil_save_thread).is_err(),
            "nested PyEval_SaveThread must fail before changing custody"
        );
        gil_restore_thread();
        assert!(gil_owned_by_current_thread());
        assert!(
            crate::test_support::catch_expected_unwind(gil_restore_thread).is_err(),
            "unmatched PyEval_RestoreThread must fail closed"
        );
        drop(guard);
    }

    #[cfg(feature = "l7-attestation-probe")]
    #[test]
    fn cpython_abi_gil_custody_is_allocation_free_after_warmup() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        for _ in 0..64 {
            let state = gil_ensure_unit();
            gil_leave_unit(state);
            let guard = GilGuard::new();
            gil_save_thread();
            gil_restore_thread();
            drop(guard);
        }

        crate::attestation_probe::reset();
        crate::attestation_probe::set_tracking(true);
        for _ in 0..10_000 {
            let state = gil_ensure_unit();
            gil_leave_unit(state);
            let guard = GilGuard::new();
            gil_save_thread();
            gil_restore_thread();
            drop(guard);
        }
        crate::attestation_probe::set_tracking(false);

        let observed = crate::attestation_probe::snapshot();
        assert_eq!(observed.allocations, 0, "{observed:?}");
        assert_eq!(observed.allocated_bytes, 0, "{observed:?}");
    }

    unsafe extern "C" fn gil_bench_noargs(
        _self: *mut PyObject,
        _args: *mut PyObject,
    ) -> *mut PyObject {
        unsafe {
            molt_cpython_abi::api::refcount::Py_INCREF(
                &raw mut molt_cpython_abi::abi_types::Py_None,
            )
        };
        &raw mut molt_cpython_abi::abi_types::Py_None
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[derive(Clone, Copy)]
    enum CExtBenchmarkCall<'py> {
        Boundary(extern "C" fn(u64, u64, u64) -> i64),
        Attached {
            py: &'py crate::PyToken<'py>,
            call: unsafe extern "C" fn(u64, u64, u64, u64) -> i64,
        },
    }

    #[cfg(windows)]
    fn configure_cext_benchmark_process() -> serde_json::Value {
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetPriorityClass, GetProcessAffinityMask, SetPriorityClass,
            SetProcessAffinityMask,
        };

        let logical_cpu = std::env::var("MOLT_CEXT_BENCH_TARGET_CPU")
            .expect("benchmark orchestrator must select a child logical CPU")
            .parse::<u32>()
            .expect("MOLT_CEXT_BENCH_TARGET_CPU must be a u32");
        let expected_mask = std::env::var("MOLT_CEXT_BENCH_TARGET_MASK")
            .expect("benchmark orchestrator must select a child affinity mask")
            .parse::<usize>()
            .expect("MOLT_CEXT_BENCH_TARGET_MASK must be a usize");
        let expected_priority = std::env::var("MOLT_CEXT_BENCH_EXPECTED_PRIORITY")
            .expect("benchmark orchestrator must select a child priority")
            .parse::<u32>()
            .expect("MOLT_CEXT_BENCH_EXPECTED_PRIORITY must be a u32");
        let process = unsafe { GetCurrentProcess() };
        assert_ne!(
            unsafe { SetProcessAffinityMask(process, expected_mask) },
            0,
            "timed child could not acquire its isolated logical CPU"
        );
        assert_ne!(
            unsafe { SetPriorityClass(process, expected_priority) },
            0,
            "timed child could not acquire its requested priority class"
        );
        let mut actual_mask = 0_usize;
        let mut system_mask = 0_usize;
        assert_ne!(
            unsafe { GetProcessAffinityMask(process, &mut actual_mask, &mut system_mask) },
            0,
            "timed child could not query its process affinity"
        );
        let actual_priority = unsafe { GetPriorityClass(process) };
        assert_eq!(actual_mask, expected_mask, "timed child affinity drifted");
        assert_eq!(
            actual_priority, expected_priority,
            "timed child priority class drifted"
        );
        assert_eq!(
            actual_mask.count_ones(),
            1,
            "timed child must own exactly one logical CPU"
        );
        assert_eq!(
            actual_mask.trailing_zeros(),
            logical_cpu,
            "timed child acquired the wrong logical CPU"
        );
        serde_json::json!({
            "pid": std::process::id(),
            "platform": "windows",
            "logical_cpu": logical_cpu,
            "affinity_mask": actual_mask,
            "system_affinity_mask": system_mask,
            "priority_class": actual_priority,
            "verified_before_warmup": true,
        })
    }

    #[cfg(target_os = "linux")]
    fn configure_cext_benchmark_process() -> serde_json::Value {
        let logical_cpu = std::env::var("MOLT_CEXT_BENCH_TARGET_CPU")
            .expect("benchmark orchestrator must select a child logical CPU")
            .parse::<usize>()
            .expect("MOLT_CEXT_BENCH_TARGET_CPU must be a usize");
        let expected_nice = std::env::var("MOLT_CEXT_BENCH_EXPECTED_PRIORITY")
            .expect("benchmark orchestrator must name the inherited child nice value")
            .parse::<i32>()
            .expect("MOLT_CEXT_BENCH_EXPECTED_PRIORITY must be an i32");
        let mut requested = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
        unsafe {
            libc::CPU_ZERO(&mut requested);
            libc::CPU_SET(logical_cpu, &mut requested);
        }
        assert_eq!(
            unsafe {
                libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &requested)
            },
            0,
            "timed child could not acquire its isolated logical CPU"
        );
        let mut actual = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
        assert_eq!(
            unsafe {
                libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut actual)
            },
            0,
            "timed child could not query its process affinity"
        );
        let actual_cpus: Vec<usize> = (0..libc::CPU_SETSIZE as usize)
            .filter(|&cpu| unsafe { libc::CPU_ISSET(cpu, &actual) })
            .collect();
        assert_eq!(
            actual_cpus,
            vec![logical_cpu],
            "timed child affinity drifted"
        );
        let actual_nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        assert_eq!(
            actual_nice, expected_nice,
            "timed child inherited an unexpected priority"
        );
        serde_json::json!({
            "pid": std::process::id(),
            "platform": "linux",
            "logical_cpu": logical_cpu,
            "affinity_cpus": actual_cpus,
            "nice": actual_nice,
            "verified_before_warmup": true,
        })
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[inline(always)]
    fn run_cext_call_loop(mut call: impl FnMut() -> i64, iterations: usize) {
        for _ in 0..iterations {
            std::hint::black_box(call());
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[inline(never)]
    fn time_cext_call_loop(call: impl FnMut() -> i64, iterations: usize) -> f64 {
        let start = Instant::now();
        run_cext_call_loop(call, iterations);
        start.elapsed().as_nanos() as f64 / iterations as f64
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn measure_cext_call(call: CExtBenchmarkCall<'_>, closure_bits: u64, iterations: usize) -> f64 {
        // Select the real calling convention before the timed loop. No ABI
        // adapter or per-iteration enum branch participates in the sample.
        match call {
            CExtBenchmarkCall::Boundary(call) => {
                let call = std::hint::black_box(call);
                time_cext_call_loop(|| call(closure_bits, 0, 0), iterations)
            }
            CExtBenchmarkCall::Attached { py, call } => {
                let call = std::hint::black_box(call);
                let context = py.attached_context();
                time_cext_call_loop(|| unsafe { call(context, closure_bits, 0, 0) }, iterations)
            }
        }
    }

    #[cfg(all(any(windows, target_os = "linux"), feature = "l7-attestation-probe"))]
    fn count_cext_call_allocations(
        call: CExtBenchmarkCall<'_>,
        closure_bits: u64,
        iterations: usize,
    ) -> crate::attestation_probe::Snapshot {
        crate::attestation_probe::reset();
        crate::attestation_probe::set_tracking(true);
        match call {
            CExtBenchmarkCall::Boundary(call) => {
                let call = std::hint::black_box(call);
                run_cext_call_loop(|| call(closure_bits, 0, 0), iterations);
            }
            CExtBenchmarkCall::Attached { py, call } => {
                let call = std::hint::black_box(call);
                let context = py.attached_context();
                run_cext_call_loop(|| unsafe { call(context, closure_bits, 0, 0) }, iterations);
            }
        }
        crate::attestation_probe::set_tracking(false);
        crate::attestation_probe::snapshot()
    }

    fn owned_noargs_test_closure() -> u64 {
        let name = b"closure_lifetime_test";
        let function = unsafe {
            hook_register_c_function(
                gil_bench_noargs as *const () as usize as u64,
                METH_NOARGS,
                MoltObject::none().bits(),
                true,
                MoltObject::none().bits(),
                name.as_ptr(),
                name.len(),
            )
        };
        assert_ne!(function, 0);
        with_gil(|py| unsafe {
            let closure = crate::object::layout::function_closure_bits(
                MoltObject::from_bits(function).as_ptr().unwrap(),
            );
            inc_ref_bits(py, closure);
            dec_ref_bits(py, function);
            closure
        })
    }

    #[test]
    fn cext_qualnames_use_native_classes_and_live_receiver_types() {
        use molt_cpython_abi::abi_types::{PyBaseObject_Type, PyType_Type};
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            let qualname = crate::dynamic_attr_name_bits(py, b"__qualname__").unwrap();
            let register_and_check = |receiver, self_is_null, expected: &str| {
                let function = hook_register_c_function(
                    gil_bench_noargs as *const () as usize as u64,
                    METH_NOARGS,
                    receiver,
                    self_is_null,
                    MoltObject::none().bits(),
                    b"method".as_ptr(),
                    b"method".len(),
                );
                assert_ne!(function, 0);
                let name = crate::attr_lookup_ptr(
                    py,
                    MoltObject::from_bits(function).as_ptr().unwrap(),
                    qualname,
                )
                .into_result()
                .expect("public native callable qualified name lookup")
                .expect("public native callable qualified name");
                assert_eq!(
                    crate::string_obj_to_owned(MoltObject::from_bits(name)).as_deref(),
                    Some(expected)
                );
                dec_ref_bits(py, name);
                dec_ref_bits(py, function);
            };
            let mut first: PyTypeObject = std::mem::zeroed();
            first.ob_base.ob_base.refcount.set(1);
            first.ob_base.ob_base.ob_type = &raw mut PyType_Type;
            first.tp_base = &raw mut PyBaseObject_Type;
            first.tp_name = c"native_fixture.CallableFirst".as_ptr();
            let mut second: PyTypeObject = std::mem::zeroed();
            second.ob_base.ob_base.refcount.set(1);
            second.ob_base.ob_base.ob_type = &raw mut PyType_Type;
            second.tp_base = &raw mut PyBaseObject_Type;
            second.tp_name = c"native_fixture.CallableSecond".as_ptr();
            let mut value = PyObject::new(1, &raw mut first);
            let class = GLOBAL_BRIDGE
                .molt_value_for_pyobj((&raw mut first).cast())
                .unwrap();
            let instance = GLOBAL_BRIDGE.molt_value_for_pyobj(&raw mut value).unwrap();
            register_and_check(class, false, "CallableFirst.method");
            register_and_check(instance, false, "CallableFirst.method");
            value.ob_type = &raw mut second;
            register_and_check(instance, false, "CallableSecond.method");

            let module_name = MoltObject::from_ptr(alloc_string(py, b"callable_module")).bits();
            let module = alloc_module_obj(py, module_name);
            assert!(!module.is_null());
            register_and_check(MoltObject::from_ptr(module).bits(), false, "method");
            register_and_check(MoltObject::none().bits(), true, "method");
            assert!(!crate::exception_pending(py));
            assert!(molt_cpython_abi::api::errors::PyErr_Occurred().is_null());
            for bits in [
                MoltObject::from_ptr(module).bits(),
                module_name,
                instance,
                class,
                qualname,
            ] {
                dec_ref_bits(py, bits);
            }
            assert_eq!(value.refcount.get(), 1);
            assert_eq!(first.ob_base.ob_base.refcount.get(), 1);
            assert_eq!(second.ob_base.ob_base.refcount.get(), 1);
        });
    }

    #[test]
    fn cext_receiver_is_owned_by_the_traced_function_closure() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        with_gil(|py| unsafe {
            let receiver = alloc_dict_with_pairs(py, &[]);
            assert!(!receiver.is_null());
            let receiver_bits = MoltObject::from_ptr(receiver).bits();
            let baseline = (*header_from_obj_ptr(receiver)).ref_count_snapshot();
            let function = hook_register_c_function(
                gil_bench_noargs as *const () as usize as u64,
                METH_NOARGS,
                receiver_bits,
                false,
                MoltObject::none().bits(),
                b"receiver_owner".as_ptr(),
                b"receiver_owner".len(),
            );
            assert_ne!(function, 0);
            let function_ptr = MoltObject::from_bits(function).as_ptr().unwrap();
            assert_eq!(
                crate::object_class_bits(function_ptr),
                crate::builtin_classes(py).builtin_function_or_method,
                "C-extension callables must publish builtin function identity"
            );
            let closure = crate::object::layout::function_closure_bits(function_ptr);
            let closure_ptr = MoltObject::from_bits(closure).as_ptr().unwrap();
            let context = CExtCallableContext::from_bits(closure).unwrap();
            assert_eq!(context.receiver, receiver_bits);
            assert_eq!(context.defining_class, MoltObject::none().bits());
            assert_eq!(
                (*header_from_obj_ptr(receiver)).ref_count_snapshot(),
                baseline + 1
            );
            let mut receiver_edges = 0;
            crate::object::heap_lifecycle::visit_owned_edges(py, closure_ptr, &mut |child| {
                receiver_edges += usize::from(child == receiver);
            });
            assert_eq!(
                receiver_edges, 1,
                "cycle GC must see the receiver ownership edge"
            );
            dec_ref_bits(py, function);
            assert_eq!(
                (*header_from_obj_ptr(receiver)).ref_count_snapshot(),
                baseline
            );
            dec_ref_bits(py, receiver_bits);
        });
    }

    #[test]
    fn cext_runtime_restart_rebinds_static_types_and_rebuilds_fields() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            for cycle in 0..3 {
                let _execution = RuntimeExecutionGuard::enter();
                let py = _execution.token();
                let runtime = crate::runtime_state(py);
                assert_eq!(
                    *runtime.cpython.registration.lock().unwrap(),
                    HookRegistrationState::Prepared
                );
                unsafe {
                    assert!(
                        molt_cpython_abi::abi_types::PyExc_ZeroDivisionError
                            .tp_dict
                            .is_null()
                    );
                }
                assert!(expose_cpython_types());
                assert_eq!(
                    *runtime.cpython.registration.lock().unwrap(),
                    HookRegistrationState::Ready
                );
                let bindings: Vec<_> = runtime
                    .cpython
                    .static_bindings
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|binding| (binding.pointer, binding.bits))
                    .collect();
                for (pointer, bits) in bindings {
                    let observed = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .molt_handle_for_pyobj(pointer)
                        .expect("every owned static shell must remain bound")
                        .bits();
                    assert_eq!(observed, bits);
                }
                let singleton_bindings = [
                    (
                        &raw mut molt_cpython_abi::abi_types::Py_NotImplementedSentinel,
                        crate::not_implemented_bits(py),
                    ),
                    (
                        &raw mut molt_cpython_abi::abi_types::Py_EllipsisObject,
                        crate::ellipsis_bits(py),
                    ),
                ];
                for (pointer, bits) in singleton_bindings {
                    assert_eq!(
                        molt_cpython_abi::bridge::GLOBAL_BRIDGE
                            .molt_handle_for_pyobj(pointer)
                            .expect("fresh runtime singleton ingress")
                            .bits(),
                        bits
                    );
                    assert_eq!(
                        unsafe {
                            molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits)
                        },
                        pointer
                    );
                }
                unsafe {
                    super::native_lifecycle_tests::assert_c_exception_symbols_preserve_pending();
                }
                let type_error = (&raw mut PyExc_TypeError).cast::<PyObject>();
                let group_bits = crate::builtin_classes(py).exception_group;
                unsafe {
                    let view = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .handle_to_borrowed_pyobj(group_bits)
                        .cast::<PyTypeObject>();
                    let heap = view.cast::<molt_cpython_abi::abi_types::PyHeapTypeObject>();
                    assert_ne!(
                        (*view).tp_flags & molt_cpython_abi::abi_types::Py_TPFLAGS_HEAPTYPE,
                        0
                    );
                    assert_eq!(
                        (*view).tp_flags & molt_cpython_abi::abi_types::Py_TPFLAGS_IMMUTABLETYPE,
                        0
                    );
                    assert!(!(*heap).ht_name.is_null() && !(*heap).ht_qualname.is_null());
                    assert_eq!(
                        std::ffi::CStr::from_ptr((*view).tp_name).to_bytes(),
                        b"ExceptionGroup"
                    );
                    let renamed =
                        crate::dynamic_attr_name_bits(py, b"RenamedExceptionGroup").unwrap();
                    assert!(crate::class_set_name_bits(
                        py,
                        crate::obj_from_bits(group_bits).as_ptr().unwrap(),
                        renamed
                    ));
                    crate::dec_ref_bits(py, renamed);
                    assert_eq!(
                        std::ffi::CStr::from_ptr((*view).tp_name).to_bytes(),
                        b"RenamedExceptionGroup"
                    );
                }
                // A non-static canonical type has a generic managed ABI view,
                // not a process-shell binding. Even direct C references to
                // that view have interpreter lifetime and must not survive
                // retirement as identities in the next runtime.
                let descriptor_class = crate::builtins::types::member_descriptor_class(py);
                let descriptor_view = unsafe {
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .handle_to_borrowed_pyobj(descriptor_class)
                };
                assert!(!descriptor_view.is_null());
                assert_eq!(
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .managed_handle_for_pyobj(descriptor_view),
                    Some(descriptor_class)
                );
                unsafe { molt_cpython_abi::api::refcount::Py_INCREF(descriptor_view) };
                assert!(
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE.has_direct_c_refs(descriptor_class)
                );
                // Exercise the actual type -> MRO -> type cycle, plus an MRO
                // alias held by the C thread-state dictionary. That owner must
                // drain before forced cohort retirement can free any C view.
                let (descriptor_mro, mro_alias) = unsafe {
                    let mro = (*descriptor_view.cast::<PyTypeObject>()).tp_mro;
                    assert!(!mro.is_null());
                    assert_eq!(
                        molt_cpython_abi::api::sequences::PyTuple_GetItem(mro, 0),
                        descriptor_view
                    );
                    molt_cpython_abi::api::refcount::Py_INCREF(mro);
                    let alias = molt_cpython_abi::api::sequences::PyTuple_New(1);
                    assert!(!alias.is_null());
                    assert_eq!(
                        molt_cpython_abi::api::sequences::PyTuple_SetItem(alias, 0, mro),
                        0
                    );
                    let state_dict = molt_cpython_abi::api::sys::PyThreadState_GetDict();
                    assert!(!state_dict.is_null());
                    assert_eq!(
                        molt_cpython_abi::api::mapping::PyDict_SetItemString(
                            state_dict,
                            c"__restart_mro_owner__".as_ptr(),
                            alias,
                        ),
                        0
                    );
                    // Locals retain only opaque addresses. No external owned
                    // pointer or Rust guard may decref after finalization.
                    molt_cpython_abi::api::refcount::Py_DECREF(alias);
                    molt_cpython_abi::api::refcount::Py_DECREF(descriptor_view);
                    (mro, alias)
                };
                assert!(
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .mirrored_c_refcount(descriptor_view.addr())
                        > 0
                );
                assert_eq!(
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .molt_handle_for_pyobj(type_error)
                        .unwrap()
                        .bits(),
                    crate::exception_class_bits(py, BuiltinExc::TypeError),
                );
                unsafe {
                    let shell = type_error.cast::<PyTypeObject>();
                    assert_ne!(
                        (*shell).tp_flags & molt_cpython_abi::abi_types::Py_TPFLAGS_READY,
                        0
                    );
                    assert!(!(*shell).tp_dict.is_null());
                    assert!(!(*shell).tp_mro.is_null());
                    assert!(
                        molt_cpython_abi::api::mapping::PyDict_GetItemString(
                            (*shell).tp_dict,
                            c"__restart_sentinel__".as_ptr(),
                        )
                        .is_null(),
                        "retired type dictionary survived into cycle {cycle}"
                    );
                    assert_eq!(
                        molt_cpython_abi::api::mapping::PyDict_SetItemString(
                            (*shell).tp_dict,
                            c"__restart_sentinel__".as_ptr(),
                            (&raw mut molt_cpython_abi::abi_types::Py_None).cast(),
                        ),
                        0
                    );
                    molt_cpython_abi::api::errors::PyErr_SetString(
                        type_error,
                        c"restart exception identity".as_ptr(),
                    );
                    let (mut error_type, mut value, mut traceback) =
                        (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
                    molt_cpython_abi::api::errors::PyErr_Fetch(
                        &mut error_type,
                        &mut value,
                        &mut traceback,
                    );
                    molt_cpython_abi::api::errors::PyErr_NormalizeException(
                        &mut error_type,
                        &mut value,
                        &mut traceback,
                    );
                    let error_type_owner = OwnedPyObject::from_owned(error_type);
                    let value_owner = OwnedPyObject::from_owned(value);
                    let traceback_owner = OwnedPyObject::from_owned(traceback);
                    assert_eq!(error_type, type_error);
                    assert!(!value.is_null());
                    drop(error_type_owner);
                    drop(value_owner);
                    drop(traceback_owner);
                }
                assert!(!crate::exception_pending(py));
                drop(_execution);
                assert_eq!(crate::state::runtime_state::molt_runtime_shutdown(), 1);
                // Query the opaque address map only: dereferencing/decrefing
                // an interpreter-owned pointer after finalization is invalid.
                for pointer in [descriptor_view, descriptor_mro, mro_alias] {
                    assert!(
                        molt_cpython_abi::bridge::GLOBAL_BRIDGE
                            .managed_handle_for_pyobj(pointer)
                            .is_none()
                    );
                    assert_eq!(
                        molt_cpython_abi::bridge::GLOBAL_BRIDGE.mirrored_c_refcount(pointer.addr()),
                        0
                    );
                }
                assert_eq!(
                    molt_cpython_abi::api::object::runtime_retained_thread_state_count(),
                    0
                );
                assert!(
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .molt_handle_for_pyobj(type_error)
                        .is_none()
                );
                for (pointer, _) in singleton_bindings {
                    assert!(
                        molt_cpython_abi::bridge::GLOBAL_BRIDGE
                            .molt_handle_for_pyobj(pointer)
                            .is_none(),
                        "retired runtime singleton ingress must be detached"
                    );
                }
                if cycle != 2 {
                    crate::state::runtime_state::molt_runtime_reset_for_testing();
                    assert_eq!(crate::state::runtime_state::molt_runtime_init(), 1);
                }
            }
        });
    }

    #[test]
    fn checked_extension_trampoline_owns_cold_external_ingress() {
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let lease_baseline = crate::state::runtime_state::active_runtime_execution_lease_count();
        let closure_bits = owned_noargs_test_closure();

        let result = std::thread::spawn(move || {
            assert!(!crate::state::runtime_state::current_thread_holds_runtime_execution_lease());
            assert!(!molt_cpython_abi::api::object::runtime_execution_thread_is_attached());
            let result = molt_cpython_abi_cext_call_trampoline(closure_bits, 0, 0);
            assert!(!crate::state::runtime_state::current_thread_holds_runtime_execution_lease());
            assert!(!molt_cpython_abi::api::object::runtime_execution_thread_is_attached());
            result
        })
        .join()
        .unwrap();

        assert!(MoltObject::from_bits(result as u64).is_none());
        with_gil(|py| dec_ref_bits(py, closure_bits));
        assert_eq!(
            crate::state::runtime_state::active_runtime_execution_lease_count(),
            lease_baseline,
            "checked external ingress leaked lifecycle admission"
        );
    }

    #[test]
    fn shutdown_owned_drain_reenters_c_extension_with_pending_dict_and_context_edges() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            register_cpython_hooks();
            SHUTDOWN_DRAIN_CEXT_CLOSURE_BITS
                .store(owned_noargs_test_closure(), AtomicOrdering::Release);
            SHUTDOWN_DRAIN_CEXT_CALLBACKS.store(0, AtomicOrdering::Release);

            {
                let _execution = RuntimeExecutionGuard::enter();
                let dict = unsafe { molt_cpython_abi::api::sys::PyThreadState_GetDict() };
                assert!(
                    !dict.is_null(),
                    "shutdown proof requires a retained state dict"
                );
                let var = unsafe {
                    molt_cpython_abi::api::contextvars::PyContextVar_New(
                        c"shutdown-drain".as_ptr(),
                        ptr::null_mut(),
                    )
                };
                assert!(!var.is_null());
                let token = unsafe {
                    molt_cpython_abi::api::contextvars::PyContextVar_Set(
                        var,
                        (&raw mut molt_cpython_abi::abi_types::Py_None).cast::<PyObject>(),
                    )
                };
                assert!(!token.is_null(), "shutdown proof requires a context edge");
                unsafe {
                    molt_cpython_abi::api::refcount::Py_DECREF(token);
                    molt_cpython_abi::api::refcount::Py_DECREF(var);
                }
                unsafe {
                    molt_cpython_abi::api::errors::PyErr_SetString(
                        (&raw mut PyExc_MemoryError).cast::<PyObject>(),
                        c"shutdown-owned pending error".as_ptr(),
                    );
                }
            }
            assert!(
                molt_cpython_abi::api::object::current_thread_has_retained_runtime_state(),
                "managed edge proof did not retain the shutdown owner's state"
            );
            molt_cpython_abi::api::object::set_thread_state_drain_reentry_test_hook(Some(
                shutdown_drain_cext_reentry,
            ));
            assert_eq!(crate::state::runtime_state::molt_runtime_shutdown(), 1);
            assert_eq!(
                SHUTDOWN_DRAIN_CEXT_CALLBACKS.load(AtomicOrdering::Acquire),
                1,
                "shutdown-owned managed-edge drain must reenter exactly once"
            );
            assert_eq!(
                molt_cpython_abi::api::object::runtime_retained_thread_state_count(),
                0
            );
        });
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    #[ignore = "fresh-process release benchmark sample; orchestrated by tools/benchmark_cext_trampoline.py"]
    fn single_thread_extension_call_preemption_bench() {
        let process_execution_contract = configure_cext_benchmark_process();
        let _test_guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();

        let closure_bits = owned_noargs_test_closure();
        let checked_call = CExtBenchmarkCall::Boundary(molt_cpython_abi_cext_call_trampoline);
        let iterations = std::env::var("MOLT_CEXT_BENCH_ITERATIONS")
            .ok()
            .and_then(|raw| raw.parse::<usize>().ok())
            .filter(|&value| value >= 100_000)
            .unwrap_or(1_000_000);
        let order =
            std::env::var("MOLT_CEXT_BENCH_ORDER").unwrap_or_else(|_| "baseline-first".to_string());
        let candidate_name =
            std::env::var("MOLT_CEXT_BENCH_CANDIDATE").unwrap_or_else(|_| "admitted".to_string());
        assert!(
            matches!(order.as_str(), "baseline-first" | "candidate-first"),
            "MOLT_CEXT_BENCH_ORDER must be baseline-first or candidate-first"
        );
        assert!(
            matches!(candidate_name.as_str(), "admitted" | "checked-nested"),
            "MOLT_CEXT_BENCH_CANDIDATE must be admitted or checked-nested"
        );
        let warmup_iterations = (iterations / 20).max(10_000);
        let _ = measure_cext_call(checked_call, closure_bits, warmup_iterations);
        let cold_checked_ns = measure_cext_call(checked_call, closure_bits, iterations);
        crate::concurrency::ensure_persistent_runtime_execution();
        let execution = RuntimeExecutionGuard::enter();
        let py = execution.token();
        let baseline_call = CExtBenchmarkCall::Attached {
            py,
            call: molt_cpython_abi_cext_call_trampoline_baseline,
        };
        let admitted_call = CExtBenchmarkCall::Attached {
            py,
            call: molt_cpython_abi_cext_call_trampoline_admitted,
        };
        let _ = measure_cext_call(baseline_call, closure_bits, warmup_iterations);
        let candidate_call = if candidate_name == "admitted" {
            admitted_call
        } else {
            checked_call
        };
        let _ = measure_cext_call(candidate_call, closure_bits, warmup_iterations);
        const PAIR_ROUNDS: usize = 120;
        let round_iterations = iterations / PAIR_ROUNDS;
        let measured_iterations = round_iterations * PAIR_ROUNDS;
        let mut baseline_rounds = Vec::with_capacity(PAIR_ROUNDS);
        let mut candidate_rounds = Vec::with_capacity(PAIR_ROUNDS);
        for round in 0..PAIR_ROUNDS {
            let baseline_pattern = matches!(round % 4, 0 | 3);
            let baseline_first = (order == "baseline-first") == baseline_pattern;
            if baseline_first {
                baseline_rounds.push(measure_cext_call(
                    baseline_call,
                    closure_bits,
                    round_iterations,
                ));
                candidate_rounds.push(measure_cext_call(
                    candidate_call,
                    closure_bits,
                    round_iterations,
                ));
            } else {
                candidate_rounds.push(measure_cext_call(
                    candidate_call,
                    closure_bits,
                    round_iterations,
                ));
                baseline_rounds.push(measure_cext_call(
                    baseline_call,
                    closure_bits,
                    round_iterations,
                ));
            }
        }
        let baseline_ns = baseline_rounds.iter().sum::<f64>() / PAIR_ROUNDS as f64;
        let candidate_ns = candidate_rounds.iter().sum::<f64>() / PAIR_ROUNDS as f64;

        #[cfg(feature = "l7-attestation-probe")]
        let (
            baseline_allocations,
            baseline_allocated_bytes,
            candidate_allocations,
            candidate_allocated_bytes,
        ) = {
            let allocation_iterations = 10_000;
            let baseline =
                count_cext_call_allocations(baseline_call, closure_bits, allocation_iterations);
            let candidate =
                count_cext_call_allocations(candidate_call, closure_bits, allocation_iterations);
            (
                baseline.allocations,
                baseline.allocated_bytes,
                candidate.allocations,
                candidate.allocated_bytes,
            )
        };
        #[cfg(not(feature = "l7-attestation-probe"))]
        let (
            baseline_allocations,
            baseline_allocated_bytes,
            candidate_allocations,
            candidate_allocated_bytes,
        ) = (0_u64, 0_u64, 0_u64, 0_u64);

        drop(execution);
        assert!(crate::concurrency::release_persistent_runtime_execution());
        let sample = serde_json::json!({
            "candidate": candidate_name,
            "order": order,
            "pair_order_pattern": "ABBA+BAAB",
            "iterations": measured_iterations,
            "pair_rounds": PAIR_ROUNDS,
            "round_iterations": round_iterations,
            "baseline_rounds_ns_per_call": baseline_rounds,
            "candidate_rounds_ns_per_call": candidate_rounds,
            "baseline_ns_per_call": baseline_ns,
            "candidate_ns_per_call": candidate_ns,
            "cold_checked_ns_per_call": cold_checked_ns,
            "allocation_iterations": 10_000,
            "baseline_allocations": baseline_allocations,
            "baseline_allocated_bytes": baseline_allocated_bytes,
            "candidate_allocations": candidate_allocations,
            "candidate_allocated_bytes": candidate_allocated_bytes,
            "allocation_probe_enabled": cfg!(feature = "l7-attestation-probe"),
            "process_execution_contract": process_execution_contract,
        });
        with_gil(|py| dec_ref_bits(py, closure_bits));
        println!("MOLT_CEXT_BENCH_SAMPLE {sample}");
    }

    fn pending_exception_message_for_assertion() -> String {
        with_gil(|_py| {
            let exc_bits =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(_py);
            if MoltObject::from_bits(exc_bits).is_none() {
                return "no pending exception".to_string();
            }
            let message = MoltObject::from_bits(exc_bits)
                .as_ptr()
                .map(|exc_ptr| crate::format_exception_message(_py, exc_ptr))
                .unwrap_or_else(|| "pending exception handle was not a heap object".to_string());
            crate::clear_exception(_py);
            dec_ref_bits(_py, exc_bits);
            message
        })
    }

    /// Name the pending exception's real class. A C-raised error stays a
    /// native exception instance (a foreign object with no managed class
    /// slot), so read the class through the one exception-class authority
    /// that covers managed and native storage.
    pub(super) fn pending_exception_type_for_assertion() -> String {
        with_gil(|_py| {
            let exc_bits =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(_py);
            let type_name = crate::builtins::exceptions::exception_class(_py, exc_bits)
                .and_then(|class| {
                    MoltObject::from_bits(class.bits())
                        .as_ptr()
                        .and_then(|class_ptr| {
                            let name_bits = unsafe { crate::class_name_bits(class_ptr) };
                            crate::string_obj_to_owned(MoltObject::from_bits(name_bits))
                        })
                })
                .unwrap_or_else(|| "<unknown>".to_string());
            dec_ref_bits(_py, exc_bits);
            type_name
        })
    }

    static RAW_GETATTRO_CALLS: AtomicUsize = AtomicUsize::new(0);
    static mut RAW_GETATTRO_RESULT: PyObject = PyObject::new(1, std::ptr::null_mut());

    unsafe extern "C" fn raw_type_getattro(
        _obj: *mut PyObject,
        _name: *mut PyObject,
    ) -> *mut PyObject {
        RAW_GETATTRO_CALLS.fetch_add(1, AtomicOrdering::SeqCst);
        &raw mut RAW_GETATTRO_RESULT
    }

    #[test]
    fn raw_c_object_getattr_bypasses_molt_value_dispatch() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(crate::clear_exception);
        RAW_GETATTRO_CALLS.store(0, AtomicOrdering::SeqCst);

        let mut raw_type: PyTypeObject = unsafe { std::mem::zeroed() };
        raw_type.tp_name = c"numpy.ndarray".as_ptr();
        raw_type.tp_getattro = Some(raw_type_getattro);
        let mut raw_obj = PyObject::new(1, &raw mut raw_type);
        let raw_ptr = &raw mut raw_obj;
        let wrapper = unsafe {
            molt_cpython_abi::bridge::GLOBAL_BRIDGE
                .molt_value_for_pyobj(raw_ptr)
                .expect("foreign crossing must acquire one runtime owner")
        };

        let result = unsafe {
            molt_cpython_abi::api::object::PyObject_GetAttrString(
                raw_ptr,
                c"__array_finalize__".as_ptr(),
            )
        };

        assert_eq!(result, &raw mut RAW_GETATTRO_RESULT);
        assert_eq!(RAW_GETATTRO_CALLS.load(AtomicOrdering::SeqCst), 1);
        assert!(
            !with_gil(crate::exception_pending),
            "raw C identity handles must not be decoded as Molt floats before tp_getattro"
        );
        with_gil(|py| dec_ref_bits(py, wrapper));
        assert_eq!(raw_obj.refcount.get(), 1);
    }

    #[test]
    fn native_constructor_ownership_is_acquired_only_at_runtime_crossing() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            let capsule = molt_cpython_abi::api::capsule::PyCapsule_New(
                (&raw mut RAW_GETATTRO_RESULT).cast(),
                ptr::null(),
                None,
            );
            let mut getset = molt_cpython_abi::abi_types::PyGetSetDef {
                name: c"ownership_getset".as_ptr(),
                get: None,
                set: None,
                doc: ptr::null(),
                closure: ptr::null_mut(),
            };
            let mut member = molt_cpython_abi::abi_types::PyMemberDef {
                name: c"ownership_member".as_ptr(),
                type_: molt_cpython_abi::abi_types::MemberType::INT,
                offset: 0,
                flags: molt_cpython_abi::abi_types::MemberFlags::NONE,
                doc: ptr::null(),
            };
            let owner = &raw mut molt_cpython_abi::abi_types::PyBaseObject_Type;
            let getset = molt_cpython_abi::api::typeobj::PyDescr_NewGetSet(owner, &raw mut getset);
            let member = molt_cpython_abi::api::typeobj::PyDescr_NewMember(owner, &raw mut member);
            for object in [capsule, getset, member] {
                assert!(!object.is_null());
                assert_eq!(
                    (*object).refcount.get(),
                    1,
                    "constructor leaked a runtime wrapper"
                );
                let bridge = &molt_cpython_abi::bridge::GLOBAL_BRIDGE;
                let first = bridge.molt_value_for_pyobj(object).expect("first crossing");
                let second = bridge
                    .molt_value_for_pyobj(object)
                    .expect("second crossing");
                assert_eq!(first, second, "one canonical foreign identity per C object");
                assert_eq!(
                    (*object).refcount.get(),
                    2,
                    "one C hold per wrapper, not per crossing"
                );
                assert_eq!(
                    object_type_id(crate::obj_from_bits(first).as_ptr().unwrap()),
                    crate::TYPE_ID_FOREIGN
                );
                dec_ref_bits(py, first);
                assert_eq!((*object).refcount.get(), 2);
                dec_ref_bits(py, second);
                assert_eq!(
                    (*object).refcount.get(),
                    1,
                    "last runtime owner must release its C hold"
                );
                molt_cpython_abi::api::refcount::Py_DECREF(object);
            }
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn rejected_foreign_crossing_preserves_error_without_publishing_identity() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            let mut native_type: PyTypeObject = std::mem::zeroed();
            native_type.tp_flags = molt_cpython_abi::abi_types::Py_TPFLAGS_HAVE_GC;
            let mut object = PyObject::new(1, &raw mut native_type);
            let pointer = &raw mut object;
            let bridge = &molt_cpython_abi::bridge::GLOBAL_BRIDGE;
            for _ in 0..2 {
                assert!(bridge.molt_value_for_pyobj(pointer).is_none());
                assert_eq!(object.refcount.get(), 1);
                assert!(bridge.molt_handle_for_pyobj(pointer).is_none());
                let mut error_type = ptr::null_mut();
                let mut value = ptr::null_mut();
                let mut traceback = ptr::null_mut();
                molt_cpython_abi::api::errors::PyErr_Fetch(
                    &raw mut error_type,
                    &raw mut value,
                    &raw mut traceback,
                );
                let error_type_owner = OwnedPyObject::from_owned(error_type);
                let value_owner = OwnedPyObject::from_owned(value);
                let traceback_owner = OwnedPyObject::from_owned(traceback);
                assert_eq!(error_type, (&raw mut PyExc_TypeError).cast());
                drop(error_type_owner);
                drop(value_owner);
                drop(traceback_owner);
                assert!(!crate::exception_pending(py));
            }
            // The rejected reservation must be gone; a later admissible
            // crossing of the same address gets one real, releasable wrapper.
            (*(*pointer).ob_type).tp_flags = 0;
            let bits = bridge
                .molt_value_for_pyobj(pointer)
                .expect("fresh admitted crossing");
            assert_eq!(
                object_type_id(crate::obj_from_bits(bits).as_ptr().unwrap()),
                crate::TYPE_ID_FOREIGN
            );
            dec_ref_bits(py, bits);
            assert_eq!(object.refcount.get(), 1);
        });
    }

    unsafe extern "C" fn count_crossing_capsule_deallocation(capsule: *mut PyObject) {
        let counter =
            unsafe { molt_cpython_abi::api::capsule::PyCapsule_GetPointer(capsule, ptr::null()) }
                .cast::<TestAtomicUsize>();
        assert!(!counter.is_null());
        unsafe { (*counter).fetch_add(1, AtomicOrdering::SeqCst) };
    }

    #[test]
    fn failed_managed_observation_cannot_acquire_a_foreign_identity() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            use molt_cpython_abi::api::{errors, mapping, modules, refcount, sequences};
            let list = sequences::PyList_New(0);
            let module = modules::PyModule_New(c"failed_observation".as_ptr());
            assert!(!list.is_null() && !module.is_null());
            let bridge = &molt_cpython_abi::bridge::GLOBAL_BRIDGE;
            let bits = bridge.molt_handle_for_pyobj(list).unwrap().bits();
            let count = (*list).refcount.get();
            let layout = list.cast::<PyListObject>();
            (*layout).ob_base.ob_size = -1;
            assert!(bridge.molt_value_for_pyobj(list).is_none());
            assert_eq!(
                errors::PyErr_Occurred(),
                (&raw mut molt_cpython_abi::abi_types::PyExc_SystemError).cast()
            );
            errors::PyErr_Clear();
            assert_eq!(
                modules::PyModule_AddObjectRef(module, c"payload".as_ptr(), list),
                -1
            );
            assert_eq!(
                errors::PyErr_Occurred(),
                (&raw mut molt_cpython_abi::abi_types::PyExc_SystemError).cast()
            );
            (*layout).ob_base.ob_size = 0;
            errors::PyErr_Clear();
            assert_eq!((*list).refcount.get(), count);
            assert_eq!(bridge.molt_handle_for_pyobj(list).unwrap().bits(), bits);
            let dict = modules::PyModule_GetDict(module);
            assert!(mapping::PyDict_GetItemString(dict, c"payload".as_ptr()).is_null());
            let observed = bridge
                .molt_value_for_pyobj(list)
                .expect("restored managed observation");
            assert_eq!(observed, bits);
            dec_ref_bits(py, observed);
            refcount::Py_DECREF(list);
            refcount::Py_DECREF(module);
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn incomplete_list_projection_rejections_release_bridge_locks_before_raising() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            use molt_cpython_abi::api::{errors, refcount, sequences};
            let list = sequences::PyList_New(1);
            let bridge = &molt_cpython_abi::bridge::GLOBAL_BRIDGE;
            let bits = bridge.molt_handle_for_pyobj(list).unwrap().bits();
            assert!(
                bridge
                    .prepare_list_insert(bits, MoltObject::none().bits())
                    .is_none()
            );
            assert!(!errors::PyErr_Occurred().is_null());
            errors::PyErr_Clear();
            assert!(bridge.detach_list_projection_for_sort(bits).is_none());
            assert!(!errors::PyErr_Occurred().is_null());
            errors::PyErr_Clear();
            assert!(!bridge.publish_list_swap(bits, 0, 0));
            assert!(!errors::PyErr_Occurred().is_null());
            errors::PyErr_Clear();
            refcount::Py_DECREF(list);
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn module_and_generic_mapping_crossings_release_native_owners() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            use molt_cpython_abi::api::{capsule, mapping, modules, object, refcount, strings};
            let destroyed = TestAtomicUsize::new(0);
            let new_capsule = || {
                capsule::PyCapsule_New(
                    (&raw const destroyed).cast_mut().cast(),
                    ptr::null(),
                    Some(count_crossing_capsule_deallocation),
                )
            };
            let module = modules::PyModule_New(c"crossing_ownership".as_ptr());
            assert!(!module.is_null());
            let dict = modules::PyModule_GetDict(module);
            assert!(!dict.is_null());
            for (index, steal) in [true, false].into_iter().enumerate() {
                let value = new_capsule();
                assert!(!value.is_null());
                let rc = if steal {
                    modules::PyModule_AddObject(module, c"payload".as_ptr(), value)
                } else {
                    modules::PyModule_AddObjectRef(module, c"payload".as_ptr(), value)
                };
                assert_eq!(rc, 0);
                assert_eq!((*value).refcount.get(), if steal { 1 } else { 2 });
                assert_eq!(mapping::PyDict_DelItemString(dict, c"payload".as_ptr()), 0);
                if !steal {
                    assert_eq!(destroyed.load(AtomicOrdering::SeqCst), index);
                    assert_eq!((*value).refcount.get(), 1);
                    refcount::Py_DECREF(value);
                }
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), index + 1);
            }
            let value = new_capsule();
            assert_eq!(
                modules::PyModule_AddObject(
                    (&raw mut molt_cpython_abi::abi_types::Py_None).cast(),
                    c"payload".as_ptr(),
                    value
                ),
                -1
            );
            assert_eq!(
                (*value).refcount.get(),
                1,
                "failed insertion must preserve caller ownership"
            );
            assert!(!molt_cpython_abi::api::errors::PyErr_Occurred().is_null());
            molt_cpython_abi::api::errors::PyErr_Clear();
            refcount::Py_DECREF(value);
            assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 3);

            let key = strings::PyUnicode_FromString(c"payload".as_ptr());
            let value = new_capsule();
            assert_eq!(object::PyObject_SetItem(dict, key, value), 0);
            refcount::Py_DECREF(value);
            let fetched = object::PyObject_GetItem(dict, key);
            assert_eq!(fetched, value);
            refcount::Py_DECREF(fetched);
            assert_eq!(object::PyObject_DelItem(dict, key), 0);
            assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 4);
            assert_eq!(object::PyObject_DelItem(dict, key), -1);
            assert!(!molt_cpython_abi::api::errors::PyErr_Occurred().is_null());
            molt_cpython_abi::api::errors::PyErr_Clear();
            refcount::Py_DECREF(key);
            refcount::Py_DECREF(module);
            let index = molt_cpython_abi::api::numbers::PyLong_FromLong(-1);
            for (ordinal, list) in [true, false].into_iter().enumerate() {
                let value = new_capsule();
                let container = if list {
                    molt_cpython_abi::api::sequences::PyList_New(1)
                } else {
                    molt_cpython_abi::api::sequences::PyTuple_New(1)
                };
                assert!(!container.is_null());
                let rc = if list {
                    molt_cpython_abi::api::sequences::PyList_SetItem(container, 0, value)
                } else {
                    molt_cpython_abi::api::sequences::PyTuple_SetItem(container, 0, value)
                };
                assert_eq!(rc, 0);
                let fetched = object::PyObject_GetItem(container, index);
                assert_eq!(
                    fetched, value,
                    "generic indexing must preserve the physical C identity"
                );
                refcount::Py_DECREF(fetched);
                refcount::Py_DECREF(container);
                assert_eq!(destroyed.load(AtomicOrdering::SeqCst), 5 + ordinal);
            }
            refcount::Py_DECREF(index);
            assert!(!crate::exception_pending(py));
        });
    }

    #[repr(C)]
    struct ForeignCrossingProbe {
        object: PyObject,
        calls: usize,
        deletes: usize,
        value: Option<u64>,
        result: Option<u64>,
        fail: bool,
        error_value: *mut PyObject,
    }

    unsafe fn foreign_probe_failure(probe: &mut ForeignCrossingProbe) -> bool {
        if !probe.fail {
            return false;
        }
        unsafe {
            molt_cpython_abi::api::errors::PyErr_SetString(
                (&raw mut PyExc_TypeError).cast(),
                c"foreign probe failure".as_ptr(),
            );
        }
        let error = molt_cpython_abi::api::errors::take_current_error().unwrap();
        probe.error_value = error.value;
        molt_cpython_abi::api::errors::restore_current_error_exact(error);
        true
    }

    unsafe extern "C" fn foreign_probe_getattr(
        object: *mut PyObject,
        name: *mut PyObject,
    ) -> *mut PyObject {
        let probe = unsafe { &mut *object.cast::<ForeignCrossingProbe>() };
        probe.calls += 1;
        if unsafe { foreign_probe_failure(probe) } {
            return ptr::null_mut();
        }
        match probe.result {
            Some(bits) => unsafe {
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(bits)
            },
            None => unsafe { molt_cpython_abi::api::object::Py_NewRef(name) },
        }
    }

    unsafe extern "C" fn foreign_probe_setattr(
        object: *mut PyObject,
        _name: *mut PyObject,
        value: *mut PyObject,
    ) -> c_int {
        let probe = unsafe { &mut *object.cast::<ForeignCrossingProbe>() };
        probe.calls += 1;
        if unsafe { foreign_probe_failure(probe) } {
            return -1;
        }
        probe.value = molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .molt_handle_for_pyobj(value)
            .map(|value| value.bits());
        probe.deletes += usize::from(value.is_null());
        0
    }

    unsafe extern "C" fn foreign_probe_call(
        object: *mut PyObject,
        args: *mut PyObject,
        kwargs: *mut PyObject,
    ) -> *mut PyObject {
        let probe = unsafe { &mut *object.cast::<ForeignCrossingProbe>() };
        probe.calls += 1;
        if unsafe { foreign_probe_failure(probe) } {
            return ptr::null_mut();
        }
        match probe.result {
            Some(bits) => unsafe {
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(bits)
            },
            None => unsafe {
                molt_cpython_abi::api::object::Py_NewRef(if kwargs.is_null() {
                    args
                } else {
                    kwargs
                })
            },
        }
    }

    #[test]
    fn c_api_attribute_assignment_distinguishes_zero_from_deletion() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        unsafe {
            use molt_cpython_abi::api::{errors, modules, numbers, object, refcount};
            let module = modules::PyModule_New(c"attribute_hook_consumer".as_ptr());
            let zero = numbers::PyFloat_FromDouble(0.0);
            assert!(!module.is_null());
            assert!(!zero.is_null());
            assert_eq!(
                object::PyObject_SetAttrString(module, c"value".as_ptr(), zero),
                0
            );
            assert!(errors::PyErr_Occurred().is_null());
            let assigned = object::PyObject_GetAttrString(module, c"value".as_ptr());
            assert!(
                !assigned.is_null(),
                "float +0.0 must be assigned, not deleted"
            );
            assert_eq!(
                numbers::PyFloat_AsDouble(assigned).to_bits(),
                0.0f64.to_bits()
            );
            refcount::Py_DECREF(assigned);
            assert_eq!(
                object::PyObject_SetAttrString(module, c"value".as_ptr(), ptr::null_mut()),
                0,
            );
            assert_eq!(
                object::PyObject_HasAttrStringWithError(module, c"value".as_ptr()),
                0,
            );
            assert!(errors::PyErr_Occurred().is_null());
            refcount::Py_DECREF(zero);
            refcount::Py_DECREF(module);
        }
    }

    #[test]
    fn foreign_slot_crossings_borrow_arguments_and_preserve_exact_errors() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            use molt_cpython_abi::api::errors;
            use molt_cpython_abi::bridge::{
                GLOBAL_BRIDGE, molt_foreign_call, molt_foreign_getattr, molt_foreign_setattr,
            };
            let mut typ: PyTypeObject = std::mem::zeroed();
            typ.tp_name = c"ForeignCrossingProbe".as_ptr();
            typ.tp_getattro = Some(foreign_probe_getattr);
            typ.tp_setattro = Some(foreign_probe_setattr);
            typ.tp_call = Some(foreign_probe_call);
            let mut probe = ForeignCrossingProbe {
                object: PyObject::new(1, &raw mut typ),
                calls: 0,
                deletes: 0,
                value: None,
                result: None,
                fail: false,
                error_value: ptr::null_mut(),
            };
            let address = (&raw mut probe.object).expose_provenance();
            let name = MoltObject::from_ptr(crate::alloc_string(py, b"borrowed_payload")).bits();
            let value = MoltObject::from_ptr(crate::alloc_list(py, &[])).bits();
            let args = MoltObject::from_ptr(crate::alloc_tuple(py, &[value])).bits();
            let kwargs = MoltObject::from_ptr(crate::alloc_dict_with_pairs(py, &[])).bits();
            let owners = [name, value, args, kwargs];
            // Keep canonical physical views live so a stolen borrowed runtime
            // reference is detected by exact counts before it becomes a UAF.
            for bits in owners {
                assert!(!GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits).is_null());
            }
            let counts = owners.map(|bits| hook_ref_count(bits));
            for fail in [false, true] {
                probe.fail = fail;
                for operation in 0..3 {
                    let before = probe.calls;
                    let result = match operation {
                        0 => molt_foreign_getattr(address, name, AttributeAccess::Normal),
                        1 => {
                            let rc = molt_foreign_setattr(
                                address,
                                name,
                                Some(value),
                                AttributeMutation::Normal,
                            );
                            assert_eq!(rc, if fail { -1 } else { 0 });
                            if !fail {
                                assert_eq!(probe.value, Some(value));
                            }
                            if fail {
                                OwnedHandleResult::error()
                            } else {
                                OwnedHandleResult::ok(MoltObject::none().bits())
                            }
                        }
                        _ => molt_foreign_call(address, args, kwargs),
                    };
                    assert_eq!(probe.calls, before + 1);
                    if fail {
                        assert!(matches!(result.decode(), DecodedHandleResult::Error));
                        let error =
                            errors::take_current_error().expect("callee error survives cleanup");
                        assert_eq!(error.exc_type, (&raw mut PyExc_TypeError).cast());
                        assert_eq!(error.value, probe.error_value);
                        drop(error);
                        errors::PyErr_Clear();
                    } else if operation != 1 {
                        let DecodedHandleResult::Ok(bits) = result.decode() else {
                            panic!("foreign result must succeed");
                        };
                        assert_eq!(bits, if operation == 0 { name } else { kwargs });
                        dec_ref_bits(py, bits);
                    }
                    assert_eq!(
                        owners.map(|bits| hook_ref_count(bits)),
                        counts,
                        "foreign operation {operation} must not consume borrowed arguments (fail={fail})"
                    );
                    assert!(errors::PyErr_Occurred().is_null());
                }
            }
            probe.fail = false;
            let wrapper = GLOBAL_BRIDGE
                .molt_value_for_pyobj(&raw mut probe.object)
                .unwrap();
            // Actual runtime attribute dispatch must distinguish float +0.0
            // (raw bits zero) from deletion and share the same C slot path.
            crate::molt_set_attr_name_attached_body(
                py,
                wrapper,
                name,
                MoltObject::from_float(0.0).bits(),
            );
            assert_eq!(probe.value, Some(0));
            assert_eq!(probe.deletes, 0);
            crate::molt_del_attr_name_attached_body(py, wrapper, name);
            assert_eq!(probe.deletes, 1);
            for scalar in [0.0, -0.0, 1.5] {
                let bits = MoltObject::from_float(scalar).bits();
                probe.result = Some(bits);
                assert_eq!(
                    crate::molt_get_attr_name_attached_body(py, wrapper, name),
                    bits
                );
                assert!(!crate::exception_pending(py));
                assert_eq!(
                    crate::molt_call_bind_attached_body(
                        py,
                        wrapper,
                        crate::molt_callargs_new_attached_body(py, 0, 0)
                    ),
                    bits
                );
                assert!(!crate::exception_pending(py));
                let DecodedHandleResult::Ok(called) = hook_object_call(wrapper, 0, 0).decode()
                else {
                    panic!("typed object-call result rejected a successful scalar");
                };
                assert_eq!(called, bits);
            }
            probe.fail = true;
            let calls_before_failure = probe.calls;
            let failed_call = crate::molt_call_bind_attached_body(
                py,
                wrapper,
                crate::molt_callargs_new_attached_body(py, 0, 0),
            );
            assert!(MoltObject::from_bits(failed_call).is_none());
            assert_eq!(probe.calls, calls_before_failure + 1);
            assert_eq!(pending_exception_type_for_assertion(), "TypeError");
            let message = pending_exception_message_for_assertion();
            assert!(message.contains("foreign probe failure"), "{message}");
            assert!(
                !message.contains("not callable"),
                "the foreign C error must not be replaced by a generic call error: {message}",
            );
            assert!(errors::PyErr_Occurred().is_null());
            assert_eq!(owners.map(|bits| hook_ref_count(bits)), counts);
            dec_ref_bits(py, wrapper);
            assert_eq!(probe.object.refcount.get(), 1);
            for bits in owners.into_iter().rev() {
                dec_ref_bits(py, bits);
            }
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn module_and_mapping_reference_edges_allow_valid_incomplete_containers() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            use molt_cpython_abi::api::{errors, mapping, modules, numbers, refcount, sequences};
            let module = modules::PyModule_New(c"construction_edges".as_ptr());
            let dict = modules::PyModule_GetDict(module);
            let list = sequences::PyList_New(1);
            assert_eq!(
                modules::PyModule_AddObjectRef(module, c"list".as_ptr(), list),
                0
            );
            assert_eq!(
                mapping::PyDict_SetItemString(dict, c"alias".as_ptr(), list),
                0
            );
            // Storing a reference does not make uninitialized values readable.
            assert!(sequences::PyList_GetItem(list, 0).is_null());
            assert!(!errors::PyErr_Occurred().is_null());
            errors::PyErr_Clear();
            assert_eq!(
                sequences::PyList_SetItem(list, 0, numbers::PyLong_FromLong(7)),
                0
            );
            assert_eq!(mapping::PyDict_GetItemString(dict, c"list".as_ptr()), list);
            assert_eq!(mapping::PyDict_GetItemString(dict, c"alias".as_ptr()), list);
            refcount::Py_DECREF(list);
            refcount::Py_DECREF(module);
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn c_api_container_results_distinguish_float_zero_from_missing_slots() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            use molt_cpython_abi::api::{
                abstract_number, errors, mapping, numbers, refcount, sequences,
            };
            let scalar = numbers::PyFloat_FromDouble(0.0);
            let tuple = sequences::PyTuple_New(1);
            let list = sequences::PyList_New(0);
            let dict = mapping::PyDict_New();
            assert!(!scalar.is_null() && !tuple.is_null() && !list.is_null() && !dict.is_null());
            assert!(sequences::PyTuple_GetItem(tuple, 0).is_null());
            assert!(errors::PyErr_Occurred().is_null());
            refcount::Py_INCREF(scalar);
            assert_eq!(sequences::PyTuple_SetItem(tuple, 0, scalar), 0);
            assert_eq!(sequences::PyList_Append(list, scalar), 0);
            assert_eq!(
                mapping::PyDict_SetItemString(dict, c"zero".as_ptr(), scalar),
                0
            );
            for result in [
                sequences::PyTuple_GetItem(tuple, 0),
                sequences::PyList_GetItem(list, 0),
                mapping::PyDict_GetItemString(dict, c"zero".as_ptr()),
            ] {
                assert!(
                    !result.is_null(),
                    "successful float zero is not NULL/missing"
                );
                assert_eq!(numbers::PyFloat_AsDouble(result).to_bits(), 0);
            }
            let computed = abstract_number::PyNumber_Add(scalar, scalar);
            assert!(
                !computed.is_null(),
                "numeric result status is independent of bits0"
            );
            assert_eq!(numbers::PyFloat_AsDouble(computed).to_bits(), 0);
            refcount::Py_DECREF(computed);
            for object in [scalar, tuple, list, dict] {
                refcount::Py_DECREF(object);
            }
            assert!(!crate::exception_pending(py));
            assert!(errors::PyErr_Occurred().is_null());
        });
    }

    #[test]
    fn c_api_power_preserves_absent_none_and_zero_modulus_semantics() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            use molt_cpython_abi::abi_types::Py_None;
            use molt_cpython_abi::api::{abstract_number, errors, numbers, refcount};

            let base = numbers::PyLong_FromLong(2);
            let exponent = numbers::PyLong_FromLong(3);
            let positive_zero = numbers::PyFloat_FromDouble(0.0);
            let negative_zero = numbers::PyFloat_FromDouble(-0.0);
            let integer_zero = numbers::PyLong_FromLong(0);
            let modulus = numbers::PyLong_FromLong(5);
            assert!(
                [
                    base,
                    exponent,
                    positive_zero,
                    negative_zero,
                    integer_zero,
                    modulus
                ]
                .into_iter()
                .all(|value| !value.is_null())
            );

            for power in [
                abstract_number::PyNumber_Power,
                abstract_number::PyNumber_InPlacePower,
            ] {
                for (value, expected) in [
                    (std::ptr::null_mut(), 8),
                    (&raw mut Py_None, 8),
                    (modulus, 3),
                ] {
                    let result = power(base, exponent, value);
                    assert!(!result.is_null());
                    assert_eq!(numbers::PyLong_AsLong(result), expected);
                    refcount::Py_DECREF(result);
                    assert!(errors::PyErr_Occurred().is_null());
                }
                for (value, exception) in [
                    (positive_zero, (&raw mut PyExc_TypeError).cast::<PyObject>()),
                    (negative_zero, (&raw mut PyExc_TypeError).cast::<PyObject>()),
                    (integer_zero, (&raw mut PyExc_ValueError).cast::<PyObject>()),
                ] {
                    assert!(
                        power(base, exponent, value).is_null(),
                        "present zero is not an omitted modulus"
                    );
                    assert_eq!(errors::PyErr_ExceptionMatches(exception), 1);
                    errors::PyErr_Clear();
                    crate::clear_exception(py);
                }
            }
            for object in [
                base,
                exponent,
                positive_zero,
                negative_zero,
                integer_zero,
                modulus,
            ] {
                refcount::Py_DECREF(object);
            }
            assert!(!crate::exception_pending(py));
            assert!(errors::PyErr_Occurred().is_null());
        });
    }

    #[test]
    fn raw_c_type_getattr_resolves_own_type_dict() {
        use super::native_test_fixture::NativeType;
        use molt_cpython_abi::api::refcount::OwnedPyObject;

        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            crate::clear_exception(py);
            // Lookup readies this declaration and publishes MRO, namespace and
            // subclass edges. Keep its address stable until the existing fixture
            // owner has retired all those edges, including on assertion unwind.
            let mut raw_type = NativeType::<PyTypeObject>::new();
            raw_type.ob_base.ob_base.ob_type = &raw mut molt_cpython_abi::abi_types::PyType_Type;
            raw_type.tp_name = c"numpy.ndarray".as_ptr();
            raw_type.tp_dict = molt_cpython_abi::api::mapping::PyDict_New();
            assert!(!raw_type.tp_dict.is_null());
            let finalize =
                OwnedPyObject::from_owned(molt_cpython_abi::api::numbers::PyLong_FromLong(17));
            assert!(!finalize.as_ptr().is_null());
            assert_eq!(
                molt_cpython_abi::api::mapping::PyDict_SetItemString(
                    raw_type.tp_dict,
                    c"__array_finalize__".as_ptr(),
                    finalize.as_ptr(),
                ),
                0
            );
            let raw_type_ptr = (&raw mut *raw_type).cast::<PyObject>();
            assert!(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE
                    .molt_handle_for_pyobj(raw_type_ptr)
                    .is_none(),
                "a raw C type must remain on its native metatype slot path"
            );
            let result =
                OwnedPyObject::from_owned(molt_cpython_abi::api::object::PyObject_GetAttrString(
                    raw_type_ptr,
                    c"__array_finalize__".as_ptr(),
                ));
            assert!(
                !result.as_ptr().is_null(),
                "raw type lookup failed: c_error={:p} runtime_pending={} type_getattro={} dict={:p}",
                molt_cpython_abi::api::errors::PyErr_Occurred(),
                crate::exception_pending(py),
                (*raw_type.ob_base.ob_base.ob_type).tp_getattro.is_some(),
                raw_type.tp_dict,
            );
            assert_eq!(
                molt_cpython_abi::api::numbers::PyLong_AsLong(result.as_ptr()),
                17
            );
            assert!(!crate::exception_pending(py));
            assert!(molt_cpython_abi::api::errors::PyErr_Occurred().is_null());
        });
    }

    #[test]
    fn dict_hook_set_publishes_every_sparse_table_entry_at_index_78() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        let dict_bits = unsafe { hook_alloc_dict() };
        assert_ne!(dict_bits, 0);
        let dict_ptr = MoltObject::from_bits(dict_bits).as_ptr().unwrap();

        with_gil(|_py| unsafe {
            for index in 0..78 {
                let key_bits = MoltObject::from_int(index).bits();
                let value_bits = MoltObject::from_int(index * 10).bits();
                assert!(dict_set_in_place(_py, dict_ptr, key_bits, value_bits));
            }
        });

        let key_bits = MoltObject::from_int(78).bits();
        let value_bits = MoltObject::from_int(780).bits();
        unsafe {
            hook_dict_mutate(
                dict_bits,
                key_bits,
                value_bits,
                0,
                None,
                std::ptr::null_mut(),
            )
        };

        with_gil(|_py| unsafe {
            assert_eq!(crate::dict_len(dict_ptr), 79);
            assert_eq!(crate::dict_live_entries(dict_ptr).count(), 79);
            // Query the table produced by the actual mutation. Rebuilding it
            // inside the test would mask a stale or missing index publication.
            for index in 0..79 {
                assert_eq!(
                    dict_get_in_place(_py, dict_ptr, MoltObject::from_int(index).bits()).unwrap(),
                    Some(MoltObject::from_int(index * 10).bits())
                );
            }
        });
    }

    #[test]
    fn c_dict_cursor_skips_actual_deleted_rows_and_preserves_outputs() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        with_gil(|py| unsafe {
            use molt_cpython_abi::api::{errors, mapping, numbers, refcount};
            let dictionary = mapping::PyDict_New();
            assert!(!dictionary.is_null());
            let mut keys = Vec::new();
            for index in 0..5 {
                let key = numbers::PyLong_FromLong(index);
                let value = numbers::PyLong_FromLong(index * 10);
                assert_eq!(mapping::PyDict_SetItem(dictionary, key, value), 0);
                keys.push(key);
                refcount::Py_DECREF(value);
            }
            for index in [0, 2, 4] {
                assert_eq!(mapping::PyDict_DelItem(dictionary, keys[index]), 0);
            }
            assert_eq!(mapping::PyDict_Size(dictionary), 2);
            let mut position = 0;
            let (mut key, mut value) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(
                mapping::PyDict_Next(dictionary, &mut position, &mut key, &mut value),
                1
            );
            assert_eq!(
                (
                    position,
                    numbers::PyLong_AsLong(key),
                    numbers::PyLong_AsLong(value)
                ),
                (2, 1, 10)
            );
            let replacement = numbers::PyLong_FromLong(333);
            assert_eq!(mapping::PyDict_SetItem(dictionary, keys[3], replacement), 0);
            refcount::Py_DECREF(replacement);
            assert_eq!(
                mapping::PyDict_Next(dictionary, &mut position, &mut key, &mut value),
                1
            );
            assert_eq!(
                (
                    position,
                    numbers::PyLong_AsLong(key),
                    numbers::PyLong_AsLong(value)
                ),
                (4, 3, 333)
            );
            let last = (key, value);
            for initial in [4, 5, -1, isize::MAX] {
                position = initial;
                assert_eq!(
                    mapping::PyDict_Next(dictionary, &mut position, &mut key, &mut value),
                    0
                );
                assert_eq!((position, key, value), (initial, last.0, last.1));
            }
            position = 0;
            assert_eq!(
                mapping::PyDict_Next(
                    dictionary,
                    &mut position,
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                1
            );
            assert_eq!(position, 2);
            assert!(errors::PyErr_Occurred().is_null());
            assert!(!crate::exception_pending(py));
            for key in keys {
                refcount::Py_DECREF(key);
            }
            refcount::Py_DECREF(dictionary);
        });
    }

    struct ModuleCacheRestore {
        name_bits: u64,
        previous_bits: u64,
    }

    impl ModuleCacheRestore {
        fn new(_py: &crate::PyToken<'_>, name_bits: u64) -> Self {
            let previous_bits =
                crate::builtins::modules::molt_module_cache_get_attached_body(_py, name_bits);
            let _ = crate::molt_exception_clear_attached_body(_py);
            let _ = crate::builtins::modules::molt_module_cache_del_attached_body(_py, name_bits);
            let _ = crate::molt_exception_clear_attached_body(_py);
            Self {
                name_bits,
                previous_bits,
            }
        }
    }

    impl Drop for ModuleCacheRestore {
        fn drop(&mut self) {
            crate::with_gil_entry_nopanic!(_py, {
                let _ = crate::molt_exception_clear_attached_body(_py);
                let _ = crate::builtins::modules::molt_module_cache_del_attached_body(
                    _py,
                    self.name_bits,
                );
                let _ = crate::molt_exception_clear_attached_body(_py);
                if !MoltObject::from_bits(self.previous_bits).is_none() {
                    let restore_bits =
                        crate::builtins::modules::molt_module_cache_set_attached_body(
                            _py,
                            self.name_bits,
                            self.previous_bits,
                        );
                    if !MoltObject::from_bits(restore_bits).is_none() {
                        dec_ref_bits(_py, restore_bits);
                    }
                    let _ = crate::molt_exception_clear_attached_body(_py);
                    dec_ref_bits(_py, self.previous_bits);
                }
                dec_ref_bits(_py, self.name_bits);
            });
        }
    }

    fn static_extension_cache_restore(name: &str) -> ModuleCacheRestore {
        with_gil(|py| {
            let name_ptr = alloc_string(py, name.as_bytes());
            assert!(!name_ptr.is_null());
            ModuleCacheRestore::new(py, MoltObject::from_ptr(name_ptr).bits())
        })
    }

    fn assert_static_extension_cached(name_bits: u64, expected_bits: u64) {
        let cached_bits = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::builtins::modules::molt_module_cache_get_attached_body(__entry_py, name_bits)
        });
        assert_eq!(cached_bits, expected_bits);
        with_gil(|py| dec_ref_bits(py, cached_bits));
    }

    fn assert_static_extension_qualified_identity(module_bits: u64, qualified_name: &str) {
        unsafe {
            let module =
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(module_bits);
            assert!(!module.is_null());
            let name = molt_cpython_abi::api::modules::PyModule_GetName(module);
            assert!(!name.is_null());
            assert_eq!(
                std::ffi::CStr::from_ptr(name).to_str().unwrap(),
                qualified_name
            );
            let spec =
                molt_cpython_abi::api::object::PyObject_GetAttrString(module, c"__spec__".as_ptr());
            assert!(!spec.is_null(), "extension module must expose __spec__");
            assert_eq!(
                molt_cpython_abi::api::modules::PyModule_Check(spec),
                0,
                "ModuleSpec must not be a module-shaped substitute"
            );
            let spec_type = molt_cpython_abi::api::typeobj::PyObject_Type(spec);
            assert!(!spec_type.is_null());
            let type_name = molt_cpython_abi::api::object::PyObject_GetAttrString(
                spec_type,
                c"__name__".as_ptr(),
            );
            assert!(!type_name.is_null());
            let type_name_utf8 = molt_cpython_abi::api::strings::PyUnicode_AsUTF8(type_name);
            assert!(!type_name_utf8.is_null());
            assert_eq!(std::ffi::CStr::from_ptr(type_name_utf8), c"ModuleSpec");
            molt_cpython_abi::api::refcount::Py_DECREF(type_name);
            molt_cpython_abi::api::refcount::Py_DECREF(spec_type);
            let spec_name =
                molt_cpython_abi::api::object::PyObject_GetAttrString(spec, c"name".as_ptr());
            assert!(
                !spec_name.is_null(),
                "extension ModuleSpec must have a name"
            );
            let spec_name_utf8 = molt_cpython_abi::api::strings::PyUnicode_AsUTF8(spec_name);
            assert!(!spec_name_utf8.is_null());
            assert_eq!(
                std::ffi::CStr::from_ptr(spec_name_utf8).to_str().unwrap(),
                qualified_name,
            );
            let package = molt_cpython_abi::api::object::PyObject_GetAttrString(
                module,
                c"__package__".as_ptr(),
            );
            assert!(
                !package.is_null(),
                "extension module must expose __package__"
            );
            let package_utf8 = molt_cpython_abi::api::strings::PyUnicode_AsUTF8(package);
            assert!(!package_utf8.is_null());
            let expected_package = qualified_name
                .rsplit_once('.')
                .map_or("", |(parent, _)| parent);
            assert_eq!(
                std::ffi::CStr::from_ptr(package_utf8).to_str().unwrap(),
                expected_package,
            );
            molt_cpython_abi::api::refcount::Py_DECREF(package);
            molt_cpython_abi::api::refcount::Py_DECREF(spec_name);
            molt_cpython_abi::api::refcount::Py_DECREF(spec);
        }
    }

    #[test]
    fn pyimport_importmodule_routes_through_runtime_import_pipeline() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        // Hook registration installs callbacks. Ordered finder admission also
        // needs the real sys namespace and its early BuiltinImporter producer.
        let _sys_restore = with_gil(|py| {
            let name = crate::dynamic_attr_name_bits(py, b"sys").unwrap();
            let restore = ModuleCacheRestore::new(py, name);
            let module_ptr = alloc_module_obj(py, name);
            assert!(!module_ptr.is_null());
            let module = MoltObject::from_ptr(module_ptr).bits();
            let published =
                crate::builtins::module_table::publish_interpreter_sys_for_test(py, module);
            if !MoltObject::from_bits(published).is_none() {
                dec_ref_bits(py, published);
            }
            assert!(!crate::exception_pending(py));
            assert_eq!(
                crate::builtins::modules::interpreter_sys_module(py),
                Some(module)
            );
            dec_ref_bits(py, module);
            restore
        });

        let module = unsafe {
            molt_cpython_abi::api::imports::PyImport_ImportModule(
                c"molt_test_definitely_absent_module".as_ptr(),
            )
        };

        assert!(module.is_null());
        assert_eq!(
            unsafe {
                molt_cpython_abi::api::errors::PyErr_ExceptionMatches(
                    (&raw mut molt_cpython_abi::abi_types::PyExc_ModuleNotFoundError).cast(),
                )
            },
            1
        );
        // The runtime import pipeline owns the failure: the pending error is
        // the real ModuleNotFoundError, never the standalone ABI stub text.
        let message = pending_exception_message_for_assertion();
        assert!(
            message.contains("molt_test_definitely_absent_module"),
            "runtime import pipeline must name the missing module: {message}"
        );
        assert!(
            !message.contains("standalone molt-cpython-abi"),
            "registered hooks must not surface the standalone stub error: {message}"
        );
        with_gil(|py| unsafe {
            use molt_cpython_abi::api::{capsule, errors, imports, modules, object, refcount};
            errors::PyErr_Clear();
            let name = crate::dynamic_attr_name_bits(py, b"molt_test_capsule").unwrap();
            let _restore = ModuleCacheRestore::new(py, name);
            let module = imports::PyImport_AddModule(c"molt_test_capsule".as_ptr());
            assert!(!module.is_null());
            let mut value = 17u32;
            let pointer = (&raw mut value).cast();
            let capsule_name = c"molt_test_capsule.export";
            let owner = refcount::OwnedPyObject::from_owned(capsule::PyCapsule_New(
                pointer,
                capsule_name.as_ptr(),
                None,
            ));
            assert!(!owner.as_ptr().is_null());
            assert_eq!(
                modules::PyModule_AddObjectRef(module, c"export".as_ptr(), owner.as_ptr()),
                0
            );
            assert_eq!(capsule::PyCapsule_Import(capsule_name.as_ptr(), 0), pointer);
            assert_eq!(
                object::PyObject_SetAttrString(module, c"export".as_ptr(), std::ptr::null_mut()),
                0
            );
            assert!(capsule::PyCapsule_Import(capsule_name.as_ptr(), 0).is_null());
            assert_eq!(
                errors::PyErr_ExceptionMatches(
                    (&raw mut molt_cpython_abi::abi_types::PyExc_AttributeError).cast()
                ),
                1
            );
            errors::PyErr_Clear();
            assert_eq!(
                capsule::PyCapsule_GetPointer(owner.as_ptr(), capsule_name.as_ptr()),
                pointer
            );
        });
    }

    #[test]
    fn pysys_getobject_missing_sys_module_clears_speculative_import_failure() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let _cache_restore = with_gil(|_py| {
            let name_ptr = alloc_string(_py, b"sys");
            assert!(!name_ptr.is_null());
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            ModuleCacheRestore::new(_py, name_bits)
        });

        let flags = unsafe { molt_cpython_abi::api::sys::PySys_GetObject(c"flags".as_ptr()) };
        assert!(
            flags.is_null(),
            "PySys_GetObject(flags) must fail closed when sys is not linked"
        );
        assert!(
            !with_gil(crate::exception_pending),
            "speculative sys import failure must not leak into the C-API caller"
        );
    }

    #[test]
    fn pysys_getobject_reads_interpreter_sys_module_attribute() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();

        let (_cache_restore, expected_flags_bits, sys_module_bits) = with_gil(|_py| unsafe {
            let name_ptr = alloc_string(_py, b"sys");
            assert!(!name_ptr.is_null());
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            let cache_restore = ModuleCacheRestore::new(_py, name_bits);

            let module_ptr = alloc_module_obj(_py, name_bits);
            assert!(!module_ptr.is_null());
            let module_bits = MoltObject::from_ptr(module_ptr).bits();

            let flags_ptr = crate::alloc_tuple(_py, &[MoltObject::from_int(7).bits()]);
            assert!(!flags_ptr.is_null());
            let flags_bits = MoltObject::from_ptr(flags_ptr).bits();

            let flags_name_ptr = alloc_string(_py, b"flags");
            assert!(!flags_name_ptr.is_null());
            let flags_name_bits = MoltObject::from_ptr(flags_name_ptr).bits();
            let dict_bits = module_dict_bits(module_ptr);
            let dict_ptr = MoltObject::from_bits(dict_bits)
                .as_ptr()
                .expect("sys module dict pointer");
            assert_eq!(object_type_id(dict_ptr), TYPE_ID_DICT);
            assert!(dict_set_in_place(
                _py,
                dict_ptr,
                flags_name_bits,
                flags_bits
            ));
            let zero_name = MoltObject::from_ptr(alloc_string(_py, b"molt_zero_probe")).bits();
            assert!(dict_set_in_place(
                _py,
                dict_ptr,
                zero_name,
                MoltObject::from_float(0.0).bits(),
            ));
            dec_ref_bits(_py, zero_name);
            dec_ref_bits(_py, flags_name_bits);
            assert!(
                !crate::exception_pending(_py),
                "test sys.flags registration must not leave an exception"
            );

            let result_bits =
                crate::builtins::module_table::publish_interpreter_sys_for_test(_py, module_bits);
            if !MoltObject::from_bits(result_bits).is_none() {
                dec_ref_bits(_py, result_bits);
            }
            assert!(
                !crate::exception_pending(_py),
                "test sys module registration must not leave an exception"
            );

            (cache_restore, flags_bits, module_bits)
        });

        let flags = unsafe { molt_cpython_abi::api::sys::PySys_GetObject(c"flags".as_ptr()) };
        let zero =
            unsafe { molt_cpython_abi::api::sys::PySys_GetObject(c"molt_zero_probe".as_ptr()) };
        assert!(
            !zero.is_null(),
            "sys value +0.0 must not become a missing attribute"
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::numbers::PyFloat_AsDouble(zero) }.to_bits(),
            0
        );
        assert!(
            !flags.is_null(),
            "PySys_GetObject(flags) must resolve through the interpreter sys module"
        );
        let flags_bits = molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .molt_handle_for_pyobj(flags)
            .map(|value| value.bits())
            .unwrap_or(0);
        assert_eq!(
            flags_bits, expected_flags_bits,
            "PySys_GetObject must prefer sys.flags over the raw flags payload"
        );
        assert_eq!(unsafe { (*flags).refcount.get() }, 1);

        let flags_again = unsafe { molt_cpython_abi::api::sys::PySys_GetObject(c"flags".as_ptr()) };
        assert_eq!(flags_again, flags);
        assert_eq!(unsafe { (*flags).refcount.get() }, 1);
        unsafe { molt_cpython_abi::api::refcount::Py_INCREF(flags) };
        assert_eq!(unsafe { (*flags).refcount.get() }, 2);
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(flags) };
        assert_eq!(unsafe { (*flags).refcount.get() }, 1);
        assert_eq!(
            molt_cpython_abi::bridge::GLOBAL_BRIDGE.release_pyobj(flags),
            molt_cpython_abi::bridge::PyObjRelease::ManagedViewRetired
        );

        with_gil(|_py| {
            let flags_ptr = MoltObject::from_bits(expected_flags_bits)
                .as_ptr()
                .expect("sys.flags test object must remain live");
            assert_eq!(unsafe { object_type_id(flags_ptr) }, TYPE_ID_TUPLE);
            assert_eq!(unsafe { tuple_len(flags_ptr) }, 1);
            dec_ref_bits(_py, expected_flags_bits);
            dec_ref_bits(_py, sys_module_bits);
        });
    }

    // C sys lookup observes only the rooted dictionary. Missing keys stay
    // missing without invoking the public module attribute protocol.

    #[test]
    fn pysys_getobject_missing_attr_on_cold_module_fails_closed() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();

        let (_cache_restore, sys_module_bits) = with_gil(|_py| {
            let name_ptr = alloc_string(_py, b"sys");
            assert!(!name_ptr.is_null());
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            let cache_restore = ModuleCacheRestore::new(_py, name_bits);

            let module_ptr = alloc_module_obj(_py, name_bits);
            assert!(!module_ptr.is_null());
            let module_bits = MoltObject::from_ptr(module_ptr).bits();

            let result_bits =
                crate::builtins::module_table::publish_interpreter_sys_for_test(_py, module_bits);
            if !MoltObject::from_bits(result_bits).is_none() {
                dec_ref_bits(_py, result_bits);
            }
            assert!(
                !crate::exception_pending(_py),
                "test sys module registration must not leave an exception"
            );
            (cache_restore, module_bits)
        });

        let missing = unsafe {
            molt_cpython_abi::api::sys::PySys_GetObject(c"molt_cold_absent_attr".as_ptr())
        };
        assert!(
            missing.is_null(),
            "PySys_GetObject must fail closed for an attribute absent from a cold sys dict"
        );
        assert!(
            !with_gil(crate::exception_pending),
            "dictionary miss must not leak a pending exception"
        );

        with_gil(|_py| {
            dec_ref_bits(_py, sys_module_bits);
        });
    }

    static SYS_LOOKUP_MODE: AtomicUsize = AtomicUsize::new(0);
    static SYS_LOOKUP_CALLS: AtomicUsize = AtomicUsize::new(0);
    static SYS_LOOKUP_REPORTS: AtomicUsize = AtomicUsize::new(0);
    static SYS_LOOKUP_MODULE: AtomicU64 = AtomicU64::new(0);
    static SYS_LOOKUP_GETATTR_CALLS: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn sys_lookup_key_eq(__context: u64, _self: u64, _other: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            SYS_LOOKUP_CALLS.fetch_add(1, AtomicOrdering::SeqCst);
            match SYS_LOOKUP_MODE.swap(0, AtomicOrdering::SeqCst) {
                1 => crate::raise_exception::<u64>(
                    py,
                    BuiltinExc::RuntimeError,
                    "sys key equality failed",
                ),
                2 => {
                    // Drop public, private and registry owners during equality.
                    // Only the interpreter role may keep this namespace alive.
                    let name = crate::dynamic_attr_name_bits(py, b"sys").unwrap();
                    crate::builtins::modules::molt_module_cache_del_attached_body(py, name);
                    let sys = SYS_LOOKUP_MODULE.load(AtomicOrdering::SeqCst);
                    let modules = crate::builtins::modules::sys_modules_dict_bits(py, sys).unwrap();
                    unsafe {
                        assert!(dict_set_in_place(
                            py,
                            MoltObject::from_bits(modules).as_ptr().unwrap(),
                            name,
                            MoltObject::from_int(91).bits(),
                        ));
                    }
                    let nested = unsafe {
                        molt_cpython_abi::api::sys::PySys_GetObject(c"molt_sys_probe".as_ptr())
                    };
                    assert!(!nested.is_null());
                    dec_ref_bits(py, modules);
                    dec_ref_bits(py, name);
                    MoltObject::from_bool(true).bits()
                }
                _ => MoltObject::from_bool(true).bits(),
            }
        }
    }

    extern "C" fn sys_lookup_unraisable(__context: u64, _args: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        SYS_LOOKUP_REPORTS.fetch_add(1, AtomicOrdering::SeqCst);
        MoltObject::none().bits()
    }

    extern "C" fn sys_lookup_getattr_trap(__context: u64, _name: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        SYS_LOOKUP_GETATTR_CALLS.fetch_add(1, AtomicOrdering::SeqCst);
        {
            let py = __py;
            crate::raise_exception::<u64>(
                py,
                BuiltinExc::RuntimeError,
                "PySys_GetObject invoked sys.__getattr__",
            )
        }
    }

    fn sys_lookup_function(py: &crate::PyToken<'_>, target: *const (), arity: u64) -> u64 {
        let ptr = crate::builtins::functions::alloc_runtime_function_obj(
            py,
            crate::test_callable_ref(target),
            arity,
        );
        assert!(!ptr.is_null());
        MoltObject::from_ptr(ptr).bits()
    }

    fn sys_lookup_key(py: &crate::PyToken<'_>) -> (u64, u64) {
        let name = crate::dynamic_attr_name_bits(py, b"SysLookupKey").unwrap();
        let class = crate::molt_class_new_attached_body(py, name);
        crate::molt_class_set_base_attached_body(py, class, crate::builtin_classes(py).object);
        dec_ref_bits(py, name);
        let eq = crate::dynamic_attr_name_bits(py, b"__eq__").unwrap();
        let function = sys_lookup_function(py, sys_lookup_key_eq as *const (), 2);
        crate::molt_set_attr_name_attached_body(py, class, eq, function);
        dec_ref_bits(py, eq);
        dec_ref_bits(py, function);
        let ptr = MoltObject::from_bits(class).as_ptr().unwrap();
        unsafe {
            crate::object::class_finish_definition(py, ptr).unwrap();
        }
        let key = unsafe { crate::alloc_instance_for_class(py, ptr) };
        (key, class)
    }

    #[test]
    fn pysys_getobject_equality_owns_namespace_across_public_replacement_and_deletion() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        with_gil(|py| unsafe {
            let name = crate::dynamic_attr_name_bits(py, b"sys").unwrap();
            let _restore = ModuleCacheRestore::new(py, name);
            let sys = MoltObject::from_ptr(alloc_module_obj(py, name)).bits();
            // Same-named publication has no interpreter authority.
            crate::builtins::modules::molt_module_cache_set_attached_body(py, name, sys);
            assert!(crate::builtins::modules::interpreter_sys_module(py).is_none());
            crate::builtins::module_table::publish_interpreter_sys_for_test(py, sys);
            assert_eq!(
                crate::builtins::modules::interpreter_sys_module(py),
                Some(sys)
            );
            SYS_LOOKUP_MODULE.store(sys, AtomicOrdering::SeqCst);
            let dictionary = module_dict_bits(MoltObject::from_bits(sys).as_ptr().unwrap());
            let dict = MoltObject::from_bits(dictionary).as_ptr().unwrap();
            let (key, class) = sys_lookup_key(py);
            let value =
                MoltObject::from_ptr(crate::alloc_tuple(py, &[MoltObject::from_int(17).bits()]))
                    .bits();
            assert!(crate::object::ops::dict_set_with_hash_in_place(
                py,
                dict,
                key,
                value,
                crate::object::ops_hash::hash_string_bytes(py, b"molt_sys_probe") as u64,
            ));
            dec_ref_bits(py, value);
            dec_ref_bits(py, sys);
            SYS_LOOKUP_CALLS.store(0, AtomicOrdering::SeqCst);
            SYS_LOOKUP_MODE.store(2, AtomicOrdering::SeqCst);
            let result = molt_cpython_abi::api::sys::PySys_GetObject(c"molt_sys_probe".as_ptr());
            assert!(!result.is_null());
            assert_eq!(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE
                    .molt_handle_for_pyobj(result)
                    .unwrap()
                    .bits(),
                value
            );
            assert_eq!((*result).refcount.get(), 1, "result is borrowed");
            assert_eq!(
                SYS_LOOKUP_CALLS.load(AtomicOrdering::SeqCst),
                2,
                "one outer and one nested lookup"
            );
            let replacement =
                crate::builtins::modules::molt_module_cache_get_attached_body(py, name);
            assert_eq!(MoltObject::from_bits(replacement).as_int(), Some(91));
            dec_ref_bits(py, replacement);
            crate::builtins::modules::molt_module_cache_del_attached_body(py, name);
            assert!(
                MoltObject::from_bits(
                    crate::builtins::modules::molt_module_cache_get_attached_body(py, name)
                )
                .is_none()
            );
            assert_eq!(
                molt_cpython_abi::api::sys::PySys_GetObject(c"molt_sys_probe".as_ptr()),
                result
            );
            assert_eq!((*result).refcount.get(), 1);
            assert!(!crate::exception_pending(py));
            dec_ref_bits(py, key);
            dec_ref_bits(py, class);
            SYS_LOOKUP_MODULE.store(0, AtomicOrdering::SeqCst);
        });
    }

    #[test]
    fn pysys_getobject_preserves_exact_error_and_gates_unraisable_reporting() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        with_gil(|py| unsafe {
            let state = crate::runtime_state(py);
            let previous = crate::object::ops_sys::runtime_target_python_info(state);
            let name = crate::dynamic_attr_name_bits(py, b"sys").unwrap();
            let _restore = ModuleCacheRestore::new(py, name);
            let sys = MoltObject::from_ptr(alloc_module_obj(py, name)).bits();
            crate::builtins::module_table::publish_interpreter_sys_for_test(py, sys);
            let dict = MoltObject::from_bits(module_dict_bits(
                MoltObject::from_bits(sys).as_ptr().unwrap(),
            ))
            .as_ptr()
            .unwrap();
            let (key, class) = sys_lookup_key(py);
            assert!(crate::object::ops::dict_set_with_hash_in_place(
                py,
                dict,
                key,
                MoltObject::from_int(17).bits(),
                crate::object::ops_hash::hash_string_bytes(py, b"molt_sys_probe") as u64,
            ));
            let hook_name = crate::dynamic_attr_name_bits(py, b"unraisablehook").unwrap();
            let hook = sys_lookup_function(py, sys_lookup_unraisable as *const (), 1);
            crate::builtins::modules::molt_module_set_attr_attached_body(py, sys, hook_name, hook);
            dec_ref_bits(py, hook_name);
            dec_ref_bits(py, hook);
            for minor in [12, 13, 14] {
                let mut target = previous;
                target.minor = minor;
                state.sys_version_info.replace(Some(target));
                SYS_LOOKUP_REPORTS.store(0, AtomicOrdering::SeqCst);
                for raising in [false, true] {
                    molt_cpython_abi::api::errors::PyErr_SetString(
                        (&raw mut molt_cpython_abi::abi_types::PyExc_ValueError).cast::<PyObject>(),
                        c"incoming exact exception".as_ptr(),
                    );
                    let (mut kind, mut value, mut traceback) =
                        (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
                    molt_cpython_abi::api::errors::PyErr_Fetch(
                        &raw mut kind,
                        &raw mut value,
                        &raw mut traceback,
                    );
                    let kind_owner = OwnedPyObject::from_owned(kind);
                    let value_owner = OwnedPyObject::from_owned(value);
                    let traceback_owner = OwnedPyObject::from_owned(traceback);
                    assert!(!value.is_null());
                    molt_cpython_abi::api::errors::PyErr_Restore(
                        kind_owner.into_ptr(),
                        value_owner.into_ptr(),
                        traceback_owner.into_ptr(),
                    );
                    SYS_LOOKUP_MODE.store(usize::from(raising), AtomicOrdering::SeqCst);
                    let result =
                        molt_cpython_abi::api::sys::PySys_GetObject(c"molt_sys_probe".as_ptr());
                    assert_eq!(result.is_null(), raising);
                    let (mut restored_kind, mut restored_value, mut restored_traceback) =
                        (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
                    molt_cpython_abi::api::errors::PyErr_Fetch(
                        &raw mut restored_kind,
                        &raw mut restored_value,
                        &raw mut restored_traceback,
                    );
                    let restored_kind_owner = OwnedPyObject::from_owned(restored_kind);
                    let restored_value_owner = OwnedPyObject::from_owned(restored_value);
                    let restored_traceback_owner = OwnedPyObject::from_owned(restored_traceback);
                    assert_eq!(
                        (restored_kind, restored_value, restored_traceback),
                        (kind, value, traceback)
                    );
                    drop(restored_kind_owner);
                    drop(restored_value_owner);
                    drop(restored_traceback_owner);
                    assert!(!crate::exception_pending(py));
                }
                assert_eq!(
                    SYS_LOOKUP_REPORTS.load(AtomicOrdering::SeqCst),
                    usize::from(minor >= 13)
                );
            }
            // Import custody does not consult the mutable sys.modules
            // attribute. Its dedicated hook cannot invoke this raising key.
            let modules_name = crate::dynamic_attr_name_bits(py, b"modules").unwrap();
            crate::dict_del_in_place(py, dict, modules_name)
                .expect("sys namespace deletion must succeed whether or not modules is present");
            let (modules_key, modules_class) = sys_lookup_key(py);
            assert!(crate::object::ops::dict_set_with_hash_in_place(
                py,
                dict,
                modules_key,
                MoltObject::from_int(0).bits(),
                crate::object::ops_hash::hash_string_bytes(py, b"modules") as u64,
            ));
            SYS_LOOKUP_MODE.store(1, AtomicOrdering::SeqCst);
            let reports = SYS_LOOKUP_REPORTS.load(AtomicOrdering::SeqCst);
            let calls = SYS_LOOKUP_CALLS.load(AtomicOrdering::SeqCst);
            let modules = molt_cpython_abi::api::imports::PyImport_GetModuleDict();
            assert!(!modules.is_null());
            assert_eq!(SYS_LOOKUP_CALLS.load(AtomicOrdering::SeqCst), calls);
            assert_eq!(SYS_LOOKUP_REPORTS.load(AtomicOrdering::SeqCst), reports);
            assert!(molt_cpython_abi::api::errors::PyErr_Occurred().is_null());
            assert!(!crate::exception_pending(py));
            // Release the adversarial namespace before cache restoration.
            crate::dict_clear_in_place(py, dict);
            state.sys_version_info.replace(Some(previous));
            for bits in [modules_name, modules_key, modules_class, key, class, sys] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn pysys_getobject_never_calls_module_getattr_or_restores_deleted_entries() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        with_gil(|py| unsafe {
            let name = crate::dynamic_attr_name_bits(py, b"sys").unwrap();
            let _restore = ModuleCacheRestore::new(py, name);
            let sys = MoltObject::from_ptr(alloc_module_obj(py, name)).bits();
            crate::builtins::module_table::publish_interpreter_sys_for_test(py, sys);
            let hook_name = crate::dynamic_attr_name_bits(py, b"__getattr__").unwrap();
            let hook = sys_lookup_function(py, sys_lookup_getattr_trap as *const (), 1);
            crate::builtins::modules::molt_module_set_attr_attached_body(py, sys, hook_name, hook);
            SYS_LOOKUP_GETATTR_CALLS.store(0, AtomicOrdering::SeqCst);
            assert!(
                molt_cpython_abi::api::sys::PySys_GetObject(c"molt_namespace_probe".as_ptr())
                    .is_null()
            );
            assert_eq!(SYS_LOOKUP_GETATTR_CALLS.load(AtomicOrdering::SeqCst), 0);
            assert!(!crate::exception_pending(py));

            let key = crate::dynamic_attr_name_bits(py, b"molt_namespace_probe").unwrap();
            let stored =
                MoltObject::from_ptr(crate::alloc_tuple(py, &[MoltObject::from_int(33).bits()]))
                    .bits();
            crate::builtins::modules::molt_module_set_attr_attached_body(py, sys, key, stored);
            let value =
                molt_cpython_abi::api::sys::PySys_GetObject(c"molt_namespace_probe".as_ptr());
            assert!(!value.is_null());
            assert_eq!((*value).refcount.get(), 1);
            assert_eq!(
                molt_cpython_abi::api::sys::PySys_GetObject(c"molt_namespace_probe".as_ptr()),
                value
            );
            let dict = MoltObject::from_bits(module_dict_bits(
                MoltObject::from_bits(sys).as_ptr().unwrap(),
            ))
            .as_ptr()
            .unwrap();
            assert_eq!(crate::dict_del_in_place(py, dict, key), Ok(true));
            assert!(
                molt_cpython_abi::api::sys::PySys_GetObject(c"molt_namespace_probe".as_ptr())
                    .is_null()
            );
            let replacement = MoltObject::from_int(77).bits();
            crate::builtins::modules::molt_module_set_attr_attached_body(py, sys, key, replacement);
            let replaced =
                molt_cpython_abi::api::sys::PySys_GetObject(c"molt_namespace_probe".as_ptr());
            assert!(!replaced.is_null());
            assert_eq!(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE
                    .molt_handle_for_pyobj(replaced)
                    .unwrap()
                    .bits(),
                replacement
            );
            assert_eq!(SYS_LOOKUP_GETATTR_CALLS.load(AtomicOrdering::SeqCst), 0);
            assert!(!crate::exception_pending(py));
            for bits in [key, stored, hook_name, hook, sys] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn abi_public_bytearray_constructor_roundtrips_through_python_operations() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            use molt_cpython_abi::abi_types::{
                Py_buffer, PyBUF_WRITABLE, PyByteArrayObject, PyBytesObject,
            };
            use molt_cpython_abi::api::{buffer, errors, refcount, strings};
            let object = strings::PyByteArray_FromStringAndSize(c"abc".as_ptr(), 3);
            assert!(!object.is_null());
            let bits = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                .molt_handle_for_pyobj(object)
                .unwrap()
                .bits();
            let ptr = MoltObject::from_bits(bits).as_ptr().unwrap();
            assert_eq!(object_type_id(ptr), TYPE_ID_BYTEARRAY);
            assert_eq!(
                MoltObject::from_bits(crate::molt_len_attached_body(py, bits)).as_int(),
                Some(3)
            );
            assert_eq!(
                MoltObject::from_bits(crate::object::ops::molt_getitem_method_attached_body(
                    py,
                    bits,
                    MoltObject::from_int(1).bits()
                ))
                .as_int(),
                Some(98)
            );
            crate::object::ops::molt_store_index_attached_body(
                py,
                bits,
                MoltObject::from_int(1).bits(),
                MoltObject::from_int(90).bits(),
            );
            assert!(!crate::exception_pending(py));
            let data = strings::PyByteArray_AsString(object).cast::<u8>();
            assert_eq!(std::slice::from_raw_parts(data, 4), b"aZc\0");
            let layout = object.cast::<PyByteArrayObject>();
            let backing = (*layout).ob_bytes_object;
            assert_eq!((*layout).ob_base.ob_size, 3);
            assert_eq!((*layout).ob_start.cast::<u8>(), data);
            assert_eq!(PyBytesObject::data(backing.cast()), data);
            let mut view: Py_buffer = std::mem::zeroed();
            assert_eq!(
                buffer::PyObject_GetBuffer(object, &mut view, PyBUF_WRITABLE),
                0
            );
            assert_eq!(view.buf, data.cast());
            assert_eq!((*layout).ob_exports, 1);
            assert_eq!(strings::PyByteArray_Resize(object, 4), -1);
            assert_eq!((*layout).ob_bytes_object, backing);
            errors::PyErr_Clear();
            crate::clear_exception(py);
            view.buf.cast::<u8>().add(2).write(b'!');
            assert_eq!(
                MoltObject::from_bits(crate::object::ops::molt_getitem_method_attached_body(
                    py,
                    bits,
                    MoltObject::from_int(2).bits()
                ))
                .as_int(),
                Some(33)
            );
            buffer::PyBuffer_Release(&mut view);
            assert_eq!((*layout).ob_exports, 0);
            let copied = strings::PyByteArray_FromObject(object);
            assert!(!copied.is_null());
            assert_ne!(strings::PyByteArray_AsString(copied).cast::<u8>(), data);
            let joined = strings::PyByteArray_Concat(object, copied);
            assert!(!joined.is_null());
            assert_eq!(
                std::slice::from_raw_parts(strings::PyByteArray_AsString(joined).cast::<u8>(), 7),
                b"aZ!aZ!\0"
            );
            assert!(!crate::object::buffer_exports::bytearray_is_exported(ptr));
            assert!(strings::PyByteArray_Concat(object, std::ptr::null_mut()).is_null());
            assert!(!crate::object::buffer_exports::bytearray_is_exported(ptr));
            errors::PyErr_Clear();
            crate::clear_exception(py);
            for len in [0, 3] {
                let zeroed = strings::PyByteArray_FromStringAndSize(std::ptr::null(), len);
                assert!(!zeroed.is_null());
                assert_eq!(strings::PyByteArray_Size(zeroed), len);
                assert_eq!(
                    std::slice::from_raw_parts(
                        strings::PyByteArray_AsString(zeroed).cast::<u8>(),
                        len as usize + 1
                    ),
                    vec![0; len as usize + 1]
                );
                refcount::Py_DECREF(zeroed);
            }
            refcount::Py_INCREF(backing);
            let larger = (*layout).ob_alloc + 1;
            assert_eq!(strings::PyByteArray_Resize(object, larger), 0);
            assert_eq!((*layout).ob_base.ob_size, larger);
            assert_ne!((*layout).ob_bytes_object, backing);
            assert_eq!((*layout).ob_start, strings::PyByteArray_AsString(object));
            assert_eq!(
                std::slice::from_raw_parts(PyBytesObject::data(backing.cast()), 4),
                b"aZ!\0"
            );
            refcount::Py_DECREF(backing);
            for value in [joined, copied, object] {
                refcount::Py_DECREF(value);
            }
            assert!(errors::PyErr_Occurred().is_null());
        });
    }

    #[test]
    fn abi_bytearray_storage_aliases_managed_exact_and_subclass_backing() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            use crate::object::native_instance::NativePayload;
            use molt_cpython_abi::abi_types::{Py_buffer, PyBUF_WRITABLE, PyExc_BufferError};
            use molt_cpython_abi::api::{buffer, errors, refcount, strings};
            let name = MoltObject::from_ptr(alloc_string(py, b"AbiBytearrayStorage")).bits();
            let subclass = crate::molt_class_new_attached_body(py, name);
            dec_ref_bits(py, name);
            crate::molt_class_set_base_attached_body(
                py,
                subclass,
                NativePayload::Bytearray.owner(py).unwrap(),
            );
            crate::object::class_finish_definition(
                py,
                MoltObject::from_bits(subclass).as_ptr().unwrap(),
            )
            .unwrap();
            for class in [NativePayload::Bytearray.owner(py).unwrap(), subclass] {
                let input = MoltObject::from_ptr(alloc_bytes(py, b"abc")).bits();
                let bits =
                    crate::call::bind::call_bind_borrowed(py, class, None, &[input], &[], &[]);
                dec_ref_bits(py, input);
                assert!(!crate::exception_pending(py));
                let ptr = MoltObject::from_bits(bits).as_ptr().unwrap();
                assert_eq!(object_type_id(ptr), TYPE_ID_BYTEARRAY);
                let object = molt_cpython_abi::bridge::GLOBAL_BRIDGE.owned_handle_to_pyobj(bits);
                assert!(!object.is_null());
                assert_eq!(strings::PyByteArray_Check(object), 1);
                assert_eq!(
                    strings::PyByteArray_CheckExact(object),
                    i32::from(class != subclass)
                );
                let data = strings::PyByteArray_AsString(object).cast::<u8>();
                let mut direct_len = 0;
                assert_eq!(
                    crate::c_api::molt_bytearray_as_ptr_attached_body(py, bits, &mut direct_len),
                    data
                );
                assert_eq!(direct_len, 3);
                assert_eq!(std::slice::from_raw_parts(data, 4), b"abc\0");
                let python_view =
                    crate::object::ops_memoryview::molt_memoryview_new_attached_body(py, bits);
                assert!(!crate::exception_pending(py));
                let mut exported: Py_buffer = std::mem::zeroed();
                assert_eq!(
                    buffer::PyObject_GetBuffer(object, &mut exported, PyBUF_WRITABLE),
                    0
                );
                assert_eq!(exported.buf, data.cast());
                exported.buf.cast::<u8>().add(1).write(b'Z');
                assert_eq!(crate::object::layout::bytearray_bytes(ptr), b"aZc");
                assert!(
                    crate::object::buffer_exports::bytearray_mutate(py, ptr, 3, |bytes| bytes[2] =
                        b'!')
                    .is_some()
                );
                assert_eq!(std::slice::from_raw_parts(data, 4), b"aZ!\0");
                assert_eq!(strings::PyByteArray_Resize(object, 3), 0);
                for len in [0, 2, 8] {
                    assert_eq!(strings::PyByteArray_Resize(object, len), -1);
                    assert_eq!(
                        errors::PyErr_ExceptionMatches(
                            (&raw mut PyExc_BufferError).cast::<PyObject>()
                        ),
                        1
                    );
                    errors::PyErr_Clear();
                    crate::clear_exception(py);
                    assert_eq!(strings::PyByteArray_AsString(object).cast::<u8>(), data);
                }
                buffer::PyBuffer_Release(&mut exported);
                // The independent Python memoryview is still a live counted pin.
                assert_eq!(strings::PyByteArray_Resize(object, 8), -1);
                errors::PyErr_Clear();
                crate::clear_exception(py);
                crate::object::ops_memoryview::molt_memoryview_release_attached_body(
                    py,
                    python_view,
                );
                dec_ref_bits(py, python_view);
                assert_eq!(strings::PyByteArray_Resize(object, 5), 0);
                assert_eq!(
                    std::slice::from_raw_parts(
                        strings::PyByteArray_AsString(object).cast::<u8>(),
                        6
                    ),
                    b"aZ!\0\0\0"
                );
                crate::object::ops_bytes::molt_bytearray_resize_attached_body(
                    py,
                    bits,
                    MoltObject::from_int(1).bits(),
                );
                assert!(!crate::exception_pending(py));
                assert_eq!(
                    std::slice::from_raw_parts(
                        strings::PyByteArray_AsString(object).cast::<u8>(),
                        2
                    ),
                    b"a\0"
                );
                assert_eq!(strings::PyByteArray_Resize(object, 0), 0);
                assert_eq!(strings::PyByteArray_Size(object), 0);
                assert_eq!(*strings::PyByteArray_AsString(object), 0);
                refcount::Py_DECREF(object);
                assert!(errors::PyErr_Occurred().is_null());
            }
            dec_ref_bits(py, subclass);
        });
    }

    #[test]
    fn pyinit_module_to_bits_accepts_static_module_def_pointer() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let cache_restore = static_extension_cache_restore("pkg.static_def_module");
        let mut def = PyModuleDef {
            m_base: PyModuleDef_Base {
                ob_base: PyObject::new(1, std::ptr::null_mut()),
                m_init: None,
                m_index: 0,
                m_copy: std::ptr::null_mut(),
            },
            m_name: c"static_def_module".as_ptr(),
            m_doc: std::ptr::null(),
            m_size: 0,
            m_methods: std::ptr::null_mut(),
            m_slots: std::ptr::null_mut(),
            m_traverse: None,
            m_clear: None,
            m_free: None,
        };

        let pyinit_result = unsafe { molt_cpython_abi::api::modules::PyModuleDef_Init(&mut def) };
        let bits = molt_cpython_abi_pyinit_module_to_bits(
            crate::provenance::abi::expose_address(pyinit_result),
            cache_restore.name_bits,
        );
        let module_ptr = MoltObject::from_bits(bits)
            .as_ptr()
            .expect("PyModuleDef pointer must convert to a Molt module");

        assert_eq!(unsafe { object_type_id(module_ptr) }, TYPE_ID_MODULE);
        assert_static_extension_cached(cache_restore.name_bits, bits);
        assert_static_extension_qualified_identity(bits, "pkg.static_def_module");
        let def_ptr = (&mut def as *mut PyModuleDef) as usize;
        assert_eq!(
            crate::with_gil_entry_nopanic!(__entry_py, {
                crate::c_api::molt_module_state_find_attached_body(__entry_py, def_ptr)
            }),
            0,
            "returned definitions use multi-phase initialization, not the single-phase registry"
        );
        with_gil(|_py| dec_ref_bits(_py, bits));
        drop(cache_restore);
    }

    #[test]
    fn pyinit_module_to_bits_rejects_untyped_and_same_named_type_lookalikes() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let fixture_execution = RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();
        let _py = py;

        let cache_restore = static_extension_cache_restore("pkg.split_wasm_static_def_module");
        let mut app_moduledef_type: PyTypeObject = unsafe { std::mem::zeroed() };
        app_moduledef_type.tp_name = c"moduledef".as_ptr();
        let mut def = PyModuleDef {
            m_base: PyModuleDef_Base {
                ob_base: PyObject::new(1, &mut app_moduledef_type),
                m_init: None,
                m_index: 0,
                m_copy: std::ptr::null_mut(),
            },
            m_name: c"split_wasm_static_def_module".as_ptr(),
            m_doc: std::ptr::null(),
            m_size: 0,
            m_methods: std::ptr::null_mut(),
            m_slots: std::ptr::null_mut(),
            m_traverse: None,
            m_clear: None,
            m_free: None,
        };

        for marker in [ptr::null_mut(), &raw mut app_moduledef_type] {
            def.m_base.ob_base.ob_type = marker;
            def.m_base.ob_base.refcount.set(1);
            let bits = molt_cpython_abi_pyinit_module_to_bits(
                crate::provenance::abi::expose_address(&mut def as *mut PyModuleDef),
                cache_restore.name_bits,
            );
            assert!(MoltObject::from_bits(bits).is_none());
            assert_eq!(pending_exception_type_for_assertion(), "SystemError");
            assert!(
                pending_exception_message_for_assertion()
                    .contains("did not return an extension module")
            );
            with_gil(crate::clear_exception);
            assert!(
                MoltObject::from_bits(
                    crate::builtins::modules::molt_module_cache_get_attached_body(
                        py,
                        cache_restore.name_bits
                    )
                )
                .is_none()
            );
        }
    }

    unsafe extern "C" fn canonical_exec_records_module(module_obj: *mut PyObject) -> c_int {
        if module_obj.is_null() {
            return -1;
        }
        let module_bits = molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .molt_handle_for_pyobj(module_obj)
            .map(|value| value.bits())
            .unwrap_or(0);
        let Some(module_ptr) = MoltObject::from_bits(module_bits).as_ptr() else {
            return -1;
        };
        if unsafe { object_type_id(module_ptr) } != TYPE_ID_MODULE {
            return -1;
        }
        let name_bits = CANONICAL_EXEC_MODULE_NAME_BITS.load(AtomicOrdering::Relaxed);
        let cached_bits = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::builtins::modules::molt_module_cache_get_attached_body(__entry_py, name_bits)
        });
        CANONICAL_EXEC_SAW_PUBLICATION.store(cached_bits == module_bits, AtomicOrdering::Relaxed);
        if !MoltObject::from_bits(cached_bits).is_none() {
            with_gil(|py| dec_ref_bits(py, cached_bits));
        }
        CANONICAL_EXEC_MODULE_BITS.store(module_bits, AtomicOrdering::Relaxed);
        CANONICAL_EXEC_MODULE_VIEW.store(module_obj.addr(), AtomicOrdering::Relaxed);
        0
    }

    #[test]
    fn pyinit_module_to_bits_executes_canonically_initialized_module_definition() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let cache_restore =
            static_extension_cache_restore("pkg.source_recompiled_structural_module");
        CANONICAL_EXEC_MODULE_BITS.store(0, AtomicOrdering::Relaxed);
        CANONICAL_EXEC_MODULE_NAME_BITS.store(cache_restore.name_bits, AtomicOrdering::Relaxed);
        CANONICAL_EXEC_MODULE_VIEW.store(0, AtomicOrdering::Relaxed);
        CANONICAL_EXEC_SAW_PUBLICATION.store(false, AtomicOrdering::Relaxed);
        let mut slots = [
            PyModuleDef_Slot {
                slot: molt_cpython_abi::abi_types::ModuleSlotCode::EXEC,
                value: molt_cpython_abi::abi_types::ModuleSlotValue {
                    exec: Some(canonical_exec_records_module),
                },
            },
            PyModuleDef_Slot {
                slot: molt_cpython_abi::abi_types::ModuleSlotCode::END,
                value: molt_cpython_abi::abi_types::ModuleSlotValue {
                    raw: std::ptr::null_mut(),
                },
            },
        ];
        let mut def = PyModuleDef {
            m_base: PyModuleDef_Base {
                ob_base: PyObject::new(1, std::ptr::null_mut()),
                m_init: None,
                m_index: 0,
                m_copy: std::ptr::null_mut(),
            },
            m_name: c"source_recompiled_structural_module".as_ptr(),
            m_doc: std::ptr::null(),
            m_size: 0,
            m_methods: std::ptr::null_mut(),
            m_slots: slots.as_mut_ptr(),
            m_traverse: None,
            m_clear: None,
            m_free: None,
        };

        let initialized = unsafe { molt_cpython_abi::api::modules::PyModuleDef_Init(&raw mut def) };
        let bits = molt_cpython_abi_pyinit_module_to_bits(
            crate::provenance::abi::expose_address(initialized),
            cache_restore.name_bits,
        );
        let module_ptr = MoltObject::from_bits(bits)
            .as_ptr()
            .expect("initialized PyModuleDef must convert to a Molt module");

        assert_eq!(unsafe { object_type_id(module_ptr) }, TYPE_ID_MODULE);
        assert_eq!(
            CANONICAL_EXEC_MODULE_BITS.load(AtomicOrdering::Relaxed),
            bits
        );
        assert!(
            CANONICAL_EXEC_SAW_PUBLICATION.load(AtomicOrdering::Relaxed),
            "the caller-qualified cache entry must exist before Py_mod_exec",
        );
        assert_static_extension_cached(cache_restore.name_bits, bits);
        assert_static_extension_qualified_identity(bits, "pkg.source_recompiled_structural_module");
        let original_view = CANONICAL_EXEC_MODULE_VIEW.swap(0, AtomicOrdering::Relaxed);
        assert_ne!(original_view, 0);
        let view =
            unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) };
        assert_eq!(
            view.addr(),
            original_view,
            "Py_mod_exec C view must survive commit"
        );
        CANONICAL_EXEC_MODULE_NAME_BITS.store(0, AtomicOrdering::Relaxed);
        let def_ptr = (&mut def as *mut PyModuleDef) as usize;
        assert_eq!(
            crate::with_gil_entry_nopanic!(__entry_py, {
                crate::c_api::molt_module_state_find_attached_body(__entry_py, def_ptr)
            }),
            0
        );
        with_gil(|py| dec_ref_bits(py, bits));
        drop(cache_restore);
    }

    #[test]
    fn dynamic_extension_hook_uses_the_same_qualified_publication_transaction() {
        unsafe extern "C" fn init() -> *mut PyObject {
            static mut DEF: PyModuleDef = PyModuleDef {
                m_base: PyModuleDef_Base {
                    ob_base: PyObject::new(1, std::ptr::null_mut()),
                    m_init: None,
                    m_index: 0,
                    m_copy: std::ptr::null_mut(),
                },
                m_name: c"dynamic_extension".as_ptr(),
                m_doc: std::ptr::null(),
                m_size: -1,
                m_methods: std::ptr::null_mut(),
                m_slots: std::ptr::null_mut(),
                m_traverse: None,
                m_clear: None,
                m_free: None,
            };
            unsafe { molt_cpython_abi::api::modules::PyModule_Create2(&raw mut DEF, 0) }
        }
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let cache_restore = static_extension_cache_restore("pkg.dynamic_extension");
        let origin_bits =
            with_gil(|py| MoltObject::from_ptr(alloc_string(py, b"/extensions/dynamic.so")).bits());
        let result = unsafe {
            (molt_cpython_abi::hooks::hooks_or_stubs().initialize_extension)(
                init,
                cache_restore.name_bits,
                origin_bits,
                MoltObject::none().bits(),
                false,
            )
        };
        let molt_cpython_abi::hooks::DecodedHandleResult::Ok(bits) = result.decode() else {
            panic!("dynamic hook must return the published module");
        };
        let module =
            unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) };
        assert_static_extension_cached(cache_restore.name_bits, bits);
        assert_static_extension_qualified_identity(bits, "pkg.dynamic_extension");
        unsafe {
            let file =
                molt_cpython_abi::api::object::PyObject_GetAttrString(module, c"__file__".as_ptr());
            assert!(
                !file.is_null(),
                "dynamic extension must expose its origin as __file__"
            );
            let file_utf8 = molt_cpython_abi::api::strings::PyUnicode_AsUTF8(file);
            assert!(!file_utf8.is_null());
            assert_eq!(
                std::ffi::CStr::from_ptr(file_utf8).to_bytes(),
                b"/extensions/dynamic.so",
            );
            molt_cpython_abi::api::refcount::Py_DECREF(file);
        }
        assert_eq!(
            molt_cpython_abi::bridge::GLOBAL_BRIDGE
                .molt_handle_for_pyobj(module)
                .map(|value| value.bits()),
            Some(bits),
            "the original dynamic-extension C view must survive publication",
        );
        let def = unsafe { molt_cpython_abi::api::modules::PyModule_GetDef(module) };
        assert!(!def.is_null());
        assert_eq!(
            unsafe { molt_cpython_abi::api::modules::PyState_RemoveModule(def) },
            0
        );
        with_gil(|py| {
            dec_ref_bits(py, bits);
            dec_ref_bits(py, origin_bits);
        });
        drop(cache_restore);
    }

    unsafe extern "C" fn canonical_exec_sets_runtime_import_error(
        module_obj: *mut PyObject,
    ) -> c_int {
        crate::with_gil_entry_nopanic!(py, {
            if unsafe { canonical_exec_records_module(module_obj) } != 0 {
                return -1;
            }
            if !CANONICAL_EXEC_FAIL_ONCE.swap(false, AtomicOrdering::Relaxed) {
                return 0;
            }
            let import_error = crate::exception_class_bits(py, BuiltinExc::ImportError);
            let message = b"numpy.core._multiarray_umath._ARRAY_API capsule import failed";
            unsafe {
                crate::c_api::molt_err_set_attached_body(
                    py,
                    import_error,
                    message.as_ptr(),
                    message.len() as u64,
                );
            }
            -1
        })
    }

    #[test]
    fn r0_static_extension_moduledef_exec_failure_rolls_back_and_retries() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let cache_restore = static_extension_cache_restore("pkg.moduledef_exec_error_module");
        CANONICAL_EXEC_MODULE_NAME_BITS.store(cache_restore.name_bits, AtomicOrdering::Relaxed);
        CANONICAL_EXEC_MODULE_BITS.store(0, AtomicOrdering::Relaxed);
        CANONICAL_EXEC_MODULE_VIEW.store(0, AtomicOrdering::Relaxed);
        CANONICAL_EXEC_SAW_PUBLICATION.store(false, AtomicOrdering::Relaxed);
        CANONICAL_EXEC_FAIL_ONCE.store(true, AtomicOrdering::Relaxed);
        let mut slots = [
            PyModuleDef_Slot {
                slot: molt_cpython_abi::abi_types::ModuleSlotCode::EXEC,
                value: molt_cpython_abi::abi_types::ModuleSlotValue {
                    exec: Some(canonical_exec_sets_runtime_import_error),
                },
            },
            PyModuleDef_Slot {
                slot: molt_cpython_abi::abi_types::ModuleSlotCode::END,
                value: molt_cpython_abi::abi_types::ModuleSlotValue {
                    raw: std::ptr::null_mut(),
                },
            },
        ];
        let mut def = PyModuleDef {
            m_base: PyModuleDef_Base {
                ob_base: PyObject::new(1, std::ptr::null_mut()),
                m_init: None,
                m_index: 0,
                m_copy: std::ptr::null_mut(),
            },
            m_name: c"moduledef_exec_error_module".as_ptr(),
            m_doc: std::ptr::null(),
            m_size: 0,
            m_methods: std::ptr::null_mut(),
            m_slots: slots.as_mut_ptr(),
            m_traverse: None,
            m_clear: None,
            m_free: None,
        };

        let pyinit_result = unsafe { molt_cpython_abi::api::modules::PyModuleDef_Init(&mut def) };
        let bits = molt_cpython_abi_pyinit_module_to_bits(
            crate::provenance::abi::expose_address(pyinit_result),
            cache_restore.name_bits,
        );

        assert!(MoltObject::from_bits(bits).is_none());
        assert!(
            CANONICAL_EXEC_SAW_PUBLICATION.load(AtomicOrdering::Relaxed),
            "the failed exec must observe its module published before callback",
        );
        let message = pending_exception_message_for_assertion();
        assert_eq!(
            message,
            "numpy.core._multiarray_umath._ARRAY_API capsule import failed"
        );
        assert_eq!(
            crate::with_gil_entry_nopanic!(__entry_py, {
                crate::c_api::molt_module_state_find_attached_body(
                    __entry_py,
                    (&mut def as *mut PyModuleDef) as usize,
                )
            }),
            0,
            "failed Py_mod_exec must unregister the def->module state before retry"
        );
        assert!(
            MoltObject::from_bits(crate::with_gil_entry_nopanic!(__entry_py, {
                crate::builtins::modules::molt_module_cache_get_attached_body(
                    __entry_py,
                    cache_restore.name_bits,
                )
            }))
            .is_none(),
            "failed Py_mod_exec must remove its caller-qualified cache entry",
        );

        CANONICAL_EXEC_MODULE_BITS.store(0, AtomicOrdering::Relaxed);
        CANONICAL_EXEC_MODULE_VIEW.store(0, AtomicOrdering::Relaxed);
        CANONICAL_EXEC_SAW_PUBLICATION.store(false, AtomicOrdering::Relaxed);
        let retry = molt_cpython_abi_pyinit_module_to_bits(
            crate::provenance::abi::expose_address(pyinit_result),
            cache_restore.name_bits,
        );
        assert!(MoltObject::from_bits(retry).as_ptr().is_some());
        assert!(
            CANONICAL_EXEC_SAW_PUBLICATION.load(AtomicOrdering::Relaxed),
            "the retry must publish its new module before exec",
        );
        assert_eq!(
            CANONICAL_EXEC_MODULE_BITS.load(AtomicOrdering::Relaxed),
            retry
        );
        assert_static_extension_cached(cache_restore.name_bits, retry);
        assert_static_extension_qualified_identity(retry, "pkg.moduledef_exec_error_module");
        let original_view = CANONICAL_EXEC_MODULE_VIEW.swap(0, AtomicOrdering::Relaxed);
        assert_eq!(
            unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(retry) }
                .addr(),
            original_view,
            "the retry must retain the C view seen by Py_mod_exec",
        );
        CANONICAL_EXEC_MODULE_NAME_BITS.store(0, AtomicOrdering::Relaxed);
        with_gil(|py| dec_ref_bits(py, retry));
        drop(cache_restore);
    }

    unsafe extern "C" fn fastcall_null_with_type_error(
        _self_obj: *mut PyObject,
        _args: *mut *mut PyObject,
        _nargs: Py_ssize_t,
    ) -> *mut PyObject {
        unsafe {
            molt_cpython_abi::api::errors::PyErr_SetString(
                (&raw mut PyExc_TypeError).cast::<PyObject>(),
                c"numpy fastcall detail".as_ptr(),
            );
        }
        std::ptr::null_mut()
    }

    unsafe extern "C" fn fastcall_null_without_exception(
        _self_obj: *mut PyObject,
        _args: *mut *mut PyObject,
        _nargs: Py_ssize_t,
    ) -> *mut PyObject {
        std::ptr::null_mut()
    }

    unsafe extern "C" fn fastcall_result_with_exception(
        _self_obj: *mut PyObject,
        _args: *mut *mut PyObject,
        _nargs: Py_ssize_t,
    ) -> *mut PyObject {
        unsafe {
            molt_cpython_abi::api::errors::PyErr_SetString(
                (&raw mut PyExc_ValueError).cast::<PyObject>(),
                c"callee failed after producing a result".as_ptr(),
            );
            molt_cpython_abi::api::object::Py_NewRef(&raw mut molt_cpython_abi::abi_types::Py_None)
        }
    }

    #[test]
    fn c_api_cfunction_module_metadata_tracks_assignment_and_deletion() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        unsafe {
            use molt_cpython_abi::api::refcount::OwnedPyObject;
            use molt_cpython_abi::api::{errors, modules, object, strings};
            let module_owner =
                OwnedPyObject::from_owned(modules::PyModule_New(c"pkg.method_owner".as_ptr()));
            let module = module_owner.as_ptr();
            let module_name_owner = OwnedPyObject::from_owned(strings::PyUnicode_FromString(
                c"pkg.method_owner".as_ptr(),
            ));
            let module_name = module_name_owner.as_ptr();
            assert!(!module.is_null() && !module_name.is_null());
            let mut method = PyMethodDef {
                ml_name: c"method".as_ptr(),
                ml_meth: Some(gil_bench_noargs),
                ml_flags: METH_NOARGS,
                ml_doc: std::ptr::null(),
            };
            let function_owner = OwnedPyObject::from_owned(object::PyCFunction_NewEx(
                &raw mut method,
                module,
                module_name,
            ));
            let function = function_owner.as_ptr();
            assert!(!function.is_null());
            let physical = function.cast::<molt_cpython_abi::abi_types::PyCFunctionObject>();
            assert_eq!((*physical).m_module, module_name);

            let initial_owner = OwnedPyObject::from_owned(object::PyObject_GetAttrString(
                function,
                c"__module__".as_ptr(),
            ));
            let initial = initial_owner.as_ptr();
            assert!(!initial.is_null());
            let initial_name = strings::PyUnicode_AsUTF8(initial);
            assert!(!initial_name.is_null());
            assert_eq!(
                std::ffi::CStr::from_ptr(initial_name).to_bytes(),
                b"pkg.method_owner"
            );
            drop(initial_owner);

            let replacement_owner =
                OwnedPyObject::from_owned(strings::PyUnicode_FromString(c"pkg.rebound".as_ptr()));
            let replacement = replacement_owner.as_ptr();
            assert!(!replacement.is_null());
            assert_eq!(
                object::PyObject_SetAttrString(function, c"__module__".as_ptr(), replacement),
                0,
            );
            let rebound_owner = OwnedPyObject::from_owned(object::PyObject_GetAttrString(
                function,
                c"__module__".as_ptr(),
            ));
            let rebound = rebound_owner.as_ptr();
            assert!(!rebound.is_null());
            let rebound_name = strings::PyUnicode_AsUTF8(rebound);
            assert!(!rebound_name.is_null());
            assert_eq!(
                std::ffi::CStr::from_ptr(rebound_name).to_bytes(),
                b"pkg.rebound"
            );
            assert_eq!((*physical).m_module, replacement);
            drop(rebound_owner);

            // Assignment of Python None owns a non-null Py_None. Deletion
            // owns no C pointer, even though both public reads return None.
            let none = (&raw mut molt_cpython_abi::abi_types::Py_None).cast();
            assert_eq!(
                object::PyObject_SetAttrString(function, c"__module__".as_ptr(), none),
                0,
            );
            assert_eq!((*physical).m_module, none);
            let assigned_none = OwnedPyObject::from_owned(object::PyObject_GetAttrString(
                function,
                c"__module__".as_ptr(),
            ));
            assert_eq!(assigned_none.as_ptr(), none);
            assert!(errors::PyErr_Occurred().is_null());
            drop(assigned_none);

            assert_eq!(
                object::PyObject_SetAttrString(function, c"__module__".as_ptr(), ptr::null_mut()),
                0,
            );
            let deleted_owner = OwnedPyObject::from_owned(object::PyObject_GetAttrString(
                function,
                c"__module__".as_ptr(),
            ));
            let deleted = deleted_owner.as_ptr();
            assert_eq!(
                deleted,
                (&raw mut molt_cpython_abi::abi_types::Py_None).cast()
            );
            assert!((*physical).m_module.is_null());
            assert!(errors::PyErr_Occurred().is_null());
            drop(deleted_owner);
            drop(replacement_owner);
            drop(function_owner);
            drop(module_name_owner);
            drop(module_owner);
        }
    }

    #[test]
    fn cext_callable_allocation_failure_never_publishes_an_abi_fallback() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();

        crate::with_gil_entry_nopanic!(__entry_py, {
            use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};
            register_cpython_hooks();
            let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
            unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
            let _ = crate::molt_exception_clear_attached_body(__entry_py);
            with_gil(|py| {
                let _ = crate::builtin_classes(py);
            });
            let before = with_cext_callable_registry(<[CExtCallable]>::len);
            let mut method = PyMethodDef {
                ml_name: c"allocation_failure".as_ptr(),
                ml_meth: Some(gil_bench_noargs),
                ml_flags: METH_NOARGS,
                ml_doc: std::ptr::null(),
            };
            set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                max_memory: Some(0),
                ..Default::default()
            })));
            let restore = crate::test_support::restore_unlimited_tracker_on_drop();
            let result = unsafe {
                molt_cpython_abi::api::object::PyCFunction_NewEx(
                    &mut method,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            drop(restore);
            assert!(
                result.is_null(),
                "allocation failure must not return an ABI-only callable"
            );
            assert_eq!(with_cext_callable_registry(<[CExtCallable]>::len), before);
            // The zero-allocation resource limit uses the runtime's emergency
            // MemoryError channel, not a fabricated heap exception/C indicator.
            // The failure boundary must preserve that channel without allocating
            // an ABI-only fallback callable or claiming a registry entry.
            assert_eq!(unsafe { hook_exception_pending() }, 1);
            assert!(cpython_error_is_pending());
            unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
            let _ = crate::molt_exception_clear_attached_body(__entry_py);

            // Once an actual exception instance exists, construction must preserve
            // that exact instance as well as the allocation-free emergency case.
            with_gil(|py| {
                crate::raise_exception::<u64>(
                    py,
                    BuiltinExc::MemoryError,
                    "preserved callable failure",
                );
            });
            let expected =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(__entry_py);
            assert!(MoltObject::from_bits(expected).as_ptr().is_some());
            let result = unsafe {
                molt_cpython_abi::api::object::PyCFunction_NewEx(
                    &mut method,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            assert!(result.is_null());
            assert_eq!(with_cext_callable_registry(<[CExtCallable]>::len), before);
            let observed =
                crate::builtins::exceptions::molt_exception_last_pending_attached_body(__entry_py);
            assert_eq!(observed, expected);
            let _ = crate::molt_exception_clear_attached_body(__entry_py);
            with_gil(|py| {
                dec_ref_bits(py, observed);
                dec_ref_bits(py, expected);
            });
        })
    }

    #[test]
    fn cext_null_result_propagates_pending_exception() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();

        crate::with_gil_entry_nopanic!(__entry_py, {
            register_cpython_hooks();
            unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
            let _ = crate::molt_exception_clear_attached_body(__entry_py);
            let mapped_type_error = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                .molt_handle_for_pyobj((&raw mut PyExc_TypeError).cast::<PyObject>())
                .expect("TypeError singleton must retain its runtime binding")
                .bits();
            with_gil(|py| {
                assert_eq!(
                    mapped_type_error,
                    crate::exception_class_bits(py, BuiltinExc::TypeError),
                    "C exception singleton must resolve to the canonical runtime class"
                );
                let class_ptr = crate::obj_from_bits(mapped_type_error)
                    .as_ptr()
                    .expect("TypeError binding must be a heap class");
                assert_eq!(
                    unsafe { crate::object_type_id(class_ptr) },
                    crate::TYPE_ID_TYPE
                );
                assert!(
                    crate::issubclass_bits(
                        mapped_type_error,
                        crate::builtin_classes(py).base_exception
                    ),
                    "canonical TypeError must retain its BaseException ancestry"
                );
            });
            let method_bits = unsafe {
                hook_register_c_function(
                    crate::provenance::abi::expose_function_address(
                        fastcall_null_with_type_error as *const (),
                    ),
                    METH_FASTCALL,
                    MoltObject::none().bits(),
                    true,
                    MoltObject::none().bits(),
                    b"masked_fastcall".as_ptr(),
                    b"masked_fastcall".len(),
                )
            };
            let method_ptr = MoltObject::from_bits(method_bits)
                .as_ptr()
                .expect("registered C extension callable must be a heap function");
            assert_eq!(
                unsafe { crate::object::layout::function_call_target_ptr(method_ptr) },
                molt_cpython_abi_cext_call_trampoline_admitted as *const (),
                "registered extension callables must use the admitted internal trampoline"
            );

            let execution = RuntimeExecutionGuard::enter();
            let out_bits = unsafe {
                crate::call::function::call_function_obj_bound_vec(
                    execution.token(),
                    method_bits,
                    &[],
                )
            };
            drop(execution);

            assert_eq!(out_bits, 0);
            assert_eq!(pending_exception_type_for_assertion(), "TypeError");
            let message = pending_exception_message_for_assertion();
            assert!(message.contains("numpy fastcall detail"), "{message}");
            assert!(
                !message.contains("returned NULL for convention"),
                "{message}"
            );
            unsafe { hook_dec_ref(method_bits) };
        })
    }

    #[test]
    fn cext_null_result_without_exception_raises_system_error() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();

        crate::with_gil_entry_nopanic!(__entry_py, {
            register_cpython_hooks();
            unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
            let _ = crate::molt_exception_clear_attached_body(__entry_py);
            let method_bits = unsafe {
                hook_register_c_function(
                    crate::provenance::abi::expose_function_address(
                        fastcall_null_without_exception as *const (),
                    ),
                    METH_FASTCALL,
                    MoltObject::none().bits(),
                    true,
                    MoltObject::none().bits(),
                    b"broken_fastcall".as_ptr(),
                    b"broken_fastcall".len(),
                )
            };

            let execution = RuntimeExecutionGuard::enter();
            let out_bits = unsafe {
                crate::call::function::call_function_obj_bound_vec(
                    execution.token(),
                    method_bits,
                    &[],
                )
            };
            drop(execution);

            assert_eq!(out_bits, 0);
            assert_eq!(pending_exception_type_for_assertion(), "SystemError");
            // The callback operand authority validates every native result, so
            // its message names the operation, not the trampoline's flags.
            let message = pending_exception_message_for_assertion();
            assert!(
                message == "C extension function returned NULL without setting an exception",
                "{message}"
            );
            unsafe { hook_dec_ref(method_bits) };
        })
    }

    /// CPython's `_Py_CheckFunctionResult`: a C function that returns an
    /// object with an exception set raises SystemError, whose `__cause__`
    /// and `__context__` are that exception. The oracle is the public C API,
    /// so it does not depend on how either exception is stored.
    #[test]
    fn cext_result_with_exception_raises_system_error_from_that_exception() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();

        crate::with_gil_entry_nopanic!(__entry_py, {
            use molt_cpython_abi::abi_types::PyExc_SystemError;
            use molt_cpython_abi::api::{errors, object, strings, typeobj};
            // Owners release every reference even when an assertion fails, so a
            // failure here cannot leave live owners for a later lifecycle test.
            struct Callable(u64);
            impl Drop for Callable {
                fn drop(&mut self) {
                    unsafe { hook_dec_ref(self.0) };
                }
            }
            unsafe fn text(value: *mut PyObject) -> String {
                let value = unsafe { OwnedPyObject::from_owned(value) };
                assert!(!value.as_ptr().is_null(), "str() failed");
                let utf8 = unsafe { strings::PyUnicode_AsUTF8(value.as_ptr()) };
                assert!(!utf8.is_null());
                unsafe { std::ffi::CStr::from_ptr(utf8) }
                    .to_str()
                    .unwrap()
                    .to_owned()
            }
            register_cpython_hooks();
            unsafe { errors::PyErr_Clear() };
            let _ = crate::molt_exception_clear_attached_body(__entry_py);
            let callable = Callable(unsafe {
                hook_register_c_function(
                    crate::provenance::abi::expose_function_address(
                        fastcall_result_with_exception as *const (),
                    ),
                    METH_FASTCALL,
                    MoltObject::none().bits(),
                    true,
                    MoltObject::none().bits(),
                    b"result_with_error".as_ptr(),
                    b"result_with_error".len(),
                )
            });

            let execution = RuntimeExecutionGuard::enter();
            let out_bits = unsafe {
                crate::call::function::call_function_obj_bound_vec(
                    execution.token(),
                    callable.0,
                    &[],
                )
            };
            assert_eq!(out_bits, 0);
            with_gil(|_py| unsafe {
                let raised = OwnedPyObject::from_owned(errors::PyErr_GetRaisedException());
                assert!(!raised.as_ptr().is_null(), "the call must raise");
                assert!(errors::PyErr_Occurred().is_null());
                assert_eq!(object::Py_TYPE(raised.as_ptr()), &raw mut PyExc_SystemError);
                assert_eq!(
                    text(typeobj::PyObject_Str(raised.as_ptr())),
                    "C extension function returned a result with an exception set"
                );
                let cause =
                    OwnedPyObject::from_owned(errors::PyException_GetCause(raised.as_ptr()));
                let context =
                    OwnedPyObject::from_owned(errors::PyException_GetContext(raised.as_ptr()));
                assert!(!cause.as_ptr().is_null(), "SystemError has a __cause__");
                assert_eq!(
                    context.as_ptr(),
                    cause.as_ptr(),
                    "__context__ is the same exception"
                );
                assert_eq!(object::Py_TYPE(cause.as_ptr()), &raw mut PyExc_ValueError);
                assert_eq!(
                    text(typeobj::PyObject_Str(cause.as_ptr())),
                    "callee failed after producing a result"
                );
                assert!(errors::PyErr_Occurred().is_null());
            });
        })
    }

    #[test]
    fn pyinit_module_to_bits_reports_static_pyinit_error_state() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let cache_restore = static_extension_cache_restore("pkg.pyinit_error");
        unsafe {
            molt_cpython_abi::api::errors::PyErr_SetString(
                (&raw mut PyExc_RuntimeError).cast::<PyObject>(),
                c"missing PyArray primitive".as_ptr(),
            );
        }

        let bits = molt_cpython_abi_pyinit_module_to_bits(0, cache_restore.name_bits);

        assert!(MoltObject::from_bits(bits).is_none());
        assert_eq!(pending_exception_type_for_assertion(), "RuntimeError");
        assert_eq!(
            pending_exception_message_for_assertion(),
            "missing PyArray primitive"
        );
    }

    #[test]
    fn pyinit_module_to_bits_reports_invalid_handle_error_state() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(register_cpython_hooks());
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let cache_restore = static_extension_cache_restore("pkg.invalid_module_def");
        let mut def = PyModuleDef {
            m_base: PyModuleDef_Base {
                ob_base: PyObject::new(1, std::ptr::null_mut()),
                m_init: None,
                m_index: 0,
                m_copy: std::ptr::null_mut(),
            },
            m_name: std::ptr::null(),
            m_doc: std::ptr::null(),
            m_size: -1,
            m_methods: std::ptr::null_mut(),
            m_slots: std::ptr::null_mut(),
            m_traverse: None,
            m_clear: None,
            m_free: None,
        };
        unsafe {
            molt_cpython_abi::api::errors::PyErr_SetString(
                (&raw mut PyExc_RuntimeError).cast::<PyObject>(),
                c"module definition missing name".as_ptr(),
            );
        }

        let pyinit_result = unsafe { molt_cpython_abi::api::modules::PyModuleDef_Init(&mut def) };
        let bits = molt_cpython_abi_pyinit_module_to_bits(
            crate::provenance::abi::expose_address(pyinit_result),
            cache_restore.name_bits,
        );

        assert!(MoltObject::from_bits(bits).is_none());
        let message = pending_exception_message_for_assertion();
        assert!(
            message.contains("extension PyInit returned an invalid module definition"),
            "{message}"
        );
        assert!(
            message.contains("module definition missing name"),
            "{message}"
        );
    }

    // ── PySet_* CPython ABI hook coverage ────────────────────────────────────
    //
    // These exercise the real set primitive end to end: the ABI `PySet_*`
    // functions route through the registered `set_*` hooks to the runtime set
    // authority (`crate::c_api::PySet_*` → hashed set object). They prove
    // membership, dedup, size, and discard semantics match CPython
    // (docs.python.org/3/c-api/set.html, Objects/setobject.c), not the prior
    // fail-closed sentinels.

    /// Wrap raw runtime handle bits into a bridge-managed `PyObject*` the ABI
    /// set functions accept as an argument.
    fn bridge_pyobj_from_bits(bits: u64) -> *mut PyObject {
        // SAFETY: handle_to_pyobj materializes a bridge PyObject entry for a
        // live runtime handle; `bits` here always comes from a hook that just
        // allocated the object, so it is valid for the bridge round-trip.
        unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.owned_handle_to_pyobj(bits) }
    }

    fn bridge_int_pyobj(value: i64) -> *mut PyObject {
        let bits = unsafe { hook_int_from_i64(value) };
        assert!(bits != 0, "hook_int_from_i64 must allocate an int");
        bridge_pyobj_from_bits(bits)
    }

    fn release_bridge_pyobj(ptr: *mut PyObject) {
        molt_cpython_abi::bridge::GLOBAL_BRIDGE.release_pyobj(ptr);
    }

    #[test]
    fn pyset_add_contains_size_discard_round_trip() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let fixture_execution = RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();
        let _py = py;

        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        // PySet_New(NULL) creates a real, empty runtime set — not a list.
        let set = unsafe { molt_cpython_abi::api::sequences::PySet_New(std::ptr::null_mut()) };
        assert!(!set.is_null(), "PySet_New(NULL) must return a set object");
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Check(set) },
            1,
            "PySet_New must produce a set (PySet_Check == 1)"
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Size(set) },
            0,
            "a fresh set is empty"
        );

        let key7 = bridge_int_pyobj(7);
        let key9 = bridge_int_pyobj(9);

        // Absent before add.
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Contains(set, key7) },
            0,
            "key must be absent before add"
        );

        // Add 7 → success (0), then present (1), size 1.
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Add(set, key7) },
            0,
            "PySet_Add success returns 0"
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Contains(set, key7) },
            1,
            "PySet_Contains after add returns 1"
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Size(set) },
            1,
            "size is 1 after one add"
        );

        // Dedup: adding an equal value twice keeps size at 1.
        let key7_dup = bridge_int_pyobj(7);
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Add(set, key7_dup) },
            0
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Size(set) },
            1,
            "dedup: adding an equal element must not grow the set"
        );

        // Add 9 → size 2.
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Add(set, key9) },
            0
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Size(set) },
            2
        );

        // Discard present key → 1, then absent, size back to 1.
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Discard(set, key7) },
            1,
            "PySet_Discard of a present key returns 1"
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Contains(set, key7) },
            0,
            "discarded key is absent"
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Size(set) },
            1
        );

        // Discard absent key → 0 (no error, no KeyError).
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Discard(set, key7) },
            0,
            "PySet_Discard of an absent key returns 0"
        );
        assert!(
            !with_gil(crate::exception_pending),
            "PySet_Discard of an absent key must not raise: {}",
            pending_exception_message_for_assertion()
        );

        release_bridge_pyobj(key7);
        release_bridge_pyobj(key7_dup);
        release_bridge_pyobj(key9);
        release_bridge_pyobj(set);
        let _ = crate::molt_exception_clear_attached_body(_py);
    }

    #[test]
    fn pyset_new_from_iterable_dedups() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        // Build a list [3, 3, 5] via the runtime list authority, bridge it, and
        // feed it to PySet_New — the result must be a set of size 2 (deduped).
        let list_bits = unsafe { hook_alloc_list() };
        assert!(list_bits != 0);
        let three = unsafe { hook_int_from_i64(3) };
        let five = unsafe { hook_int_from_i64(5) };
        unsafe {
            hook_list_append(list_bits, three, std::ptr::null_mut());
            hook_list_append(list_bits, three, std::ptr::null_mut());
            hook_list_append(list_bits, five, std::ptr::null_mut());
        }
        let list = bridge_pyobj_from_bits(list_bits);

        let set = unsafe { molt_cpython_abi::api::sequences::PySet_New(list) };
        assert!(
            !set.is_null(),
            "PySet_New(iterable) must succeed: {}",
            pending_exception_message_for_assertion()
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Check(set) },
            1
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Size(set) },
            2,
            "PySet_New from [3,3,5] dedups to {{3,5}} (size 2)"
        );

        release_bridge_pyobj(list);
        release_bridge_pyobj(set);
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });
    }

    #[test]
    fn pyset_ops_fail_closed_on_non_set() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let fixture_execution = RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();
        let _py = py;

        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        // A dict is a bridge-managed object but not a set: every mutating/query
        // op must fail closed with the CPython error sentinel + SystemError,
        // never silently succeed.
        let dict_bits = unsafe { hook_alloc_dict() };
        assert!(dict_bits != 0);
        let not_a_set = bridge_pyobj_from_bits(dict_bits);
        let key = bridge_int_pyobj(1);

        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Size(not_a_set) },
            -1,
            "PySet_Size on a non-set returns -1"
        );
        assert!(
            with_gil(crate::exception_pending),
            "PySet_Size on a non-set must set an exception"
        );
        let _ = crate::molt_exception_clear_attached_body(_py);

        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Contains(not_a_set, key) },
            -1,
            "PySet_Contains on a non-set returns -1"
        );
        assert!(with_gil(crate::exception_pending));
        let _ = crate::molt_exception_clear_attached_body(_py);

        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Add(not_a_set, key) },
            -1,
            "PySet_Add on a non-set returns -1"
        );
        assert!(with_gil(crate::exception_pending));
        let _ = crate::molt_exception_clear_attached_body(_py);

        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Discard(not_a_set, key) },
            -1,
            "PySet_Discard on a non-set returns -1"
        );
        assert!(with_gil(crate::exception_pending));
        let _ = crate::molt_exception_clear_attached_body(_py);

        release_bridge_pyobj(key);
        release_bridge_pyobj(not_a_set);
    }

    #[test]
    fn pyset_add_unhashable_key_raises_typeerror() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        let set = unsafe { molt_cpython_abi::api::sequences::PySet_New(std::ptr::null_mut()) };
        assert!(!set.is_null());

        // A list is unhashable — PySet_Add must raise TypeError and return -1,
        // matching CPython, not silently drop the element.
        let list_bits = unsafe { hook_alloc_list() };
        assert!(list_bits != 0);
        let unhashable = bridge_pyobj_from_bits(list_bits);

        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PySet_Add(set, unhashable) },
            -1,
            "PySet_Add of an unhashable key returns -1"
        );
        let message = pending_exception_message_for_assertion();
        assert!(
            message.to_lowercase().contains("unhashable"),
            "PySet_Add of an unhashable key must raise a TypeError mentioning 'unhashable', got: {message}"
        );

        release_bridge_pyobj(unhashable);
        release_bridge_pyobj(set);
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });
    }

    #[test]
    fn pyset_stub_hooks_fail_closed() {
        // Mutation guard: the pre-init STUB_HOOKS set ops must return the
        // CPython error sentinel (0 / -1). If a future edit swapped a stub for a
        // fake-success value, this catches it before it could mask a missing
        // runtime authority.
        use molt_cpython_abi::hooks::STUB_HOOKS;
        assert_eq!(
            unsafe { (STUB_HOOKS.set_new)(BorrowedHandleResult::missing(), false) },
            0
        );
        assert_eq!(unsafe { (STUB_HOOKS.set_size)(0) }, -1);
        assert_eq!(unsafe { (STUB_HOOKS.set_contains)(0, 0) }, -1);
        assert_eq!(unsafe { (STUB_HOOKS.set_add)(0, 0) }, -1);
        assert_eq!(unsafe { (STUB_HOOKS.set_discard)(0, 0) }, -1);
    }

    #[test]
    fn abi_list_projection_retains_heap_fill_and_promotes_inline_storage() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|py| unsafe {
            let fill = crate::int_bits_from_i64(py, 1_i64 << 62);
            let ptr = crate::object::builders::alloc_list_int_from_fill(py, 3, fill).unwrap();
            let bits = MoltObject::from_ptr(ptr).bits();
            assert_eq!(object_type_id(ptr), TYPE_ID_LIST);
            assert_eq!(hook_try_mark_abi_view(bits, 1), 1);
            assert_eq!(borrowed_bits(hook_list_item(bits, 0)), Some(fill));
            assert_eq!(borrowed_bits(hook_list_item(bits, 2)), Some(fill));
            assert_eq!(hook_try_mark_abi_view(bits, 0), 1);
            dec_ref_bits(py, bits);
            assert_eq!(
                (*header_from_obj_ptr(MoltObject::from_bits(fill).as_ptr().unwrap()))
                    .ref_count_snapshot(),
                1
            );
            dec_ref_bits(py, fill);

            let ptr = crate::object::builders::alloc_list_int_from_raw_slice(py, &[1, 2]).unwrap();
            let bits = MoltObject::from_ptr(ptr).bits();
            assert_eq!(hook_try_mark_abi_view(bits, 1), 1);
            assert_eq!(object_type_id(ptr), TYPE_ID_LIST);
            assert_eq!(
                borrowed_bits(hook_list_item(bits, 1)),
                Some(MoltObject::from_int(2).bits())
            );
            assert_eq!(hook_try_mark_abi_view(bits, 0), 1);
            dec_ref_bits(py, bits);
        });
    }

    #[test]
    fn hook_list_family_supports_specialized_int_and_bool_storage() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|_py| unsafe {
            let int_ptr = crate::object::builders::alloc_list_int_from_raw_slice(_py, &[1, 2, 3])
                .expect("specialized int-list allocation");
            let int_bits = MoltObject::from_ptr(int_ptr).bits();
            assert_eq!(hook_classify_heap(int_bits), MoltTypeTag::List);
            hook_list_append(
                int_bits,
                MoltObject::from_int(99).bits(),
                std::ptr::null_mut(),
            );
            assert_eq!(object_type_id(int_ptr), TYPE_ID_LIST_INT);
            assert_eq!(hook_list_len(int_bits), 4);
            assert_eq!(
                borrowed_bits(hook_list_item(int_bits, 3))
                    .and_then(|bits| MoltObject::from_bits(bits).as_int()),
                Some(99)
            );

            let old = match hook_list_set(int_bits, 1, MoltObject::from_int(42).bits()).decode() {
                molt_cpython_abi::hooks::DecodedHandleResult::Ok(bits) => bits,
                _ => panic!("specialized list store failed"),
            };
            assert_eq!(MoltObject::from_bits(old).as_int(), Some(2));
            dec_ref_bits(_py, old);
            assert_eq!(object_type_id(int_ptr), TYPE_ID_LIST);
            assert_eq!(
                borrowed_bits(hook_list_item(int_bits, 1))
                    .and_then(|bits| MoltObject::from_bits(bits).as_int()),
                Some(42)
            );

            let bool_ptr = crate::object::builders::alloc_list_bool_from_raw_slice(_py, &[1, 0])
                .expect("specialized bool-list allocation");
            let bool_bits = MoltObject::from_ptr(bool_ptr).bits();
            assert_eq!(hook_classify_heap(bool_bits), MoltTypeTag::List);
            hook_list_append(
                bool_bits,
                MoltObject::from_bool(true).bits(),
                std::ptr::null_mut(),
            );
            assert_eq!(object_type_id(bool_ptr), TYPE_ID_LIST_BOOL);
            assert_eq!(hook_list_len(bool_bits), 3);
            assert_eq!(
                borrowed_bits(hook_list_item(bool_bits, 2))
                    .and_then(|bits| MoltObject::from_bits(bits).as_bool()),
                Some(true)
            );

            assert_eq!(
                hook_list_set_slice(
                    int_bits,
                    0,
                    2,
                    [
                        MoltObject::from_bool(true).bits(),
                        MoltObject::from_bool(false).bits(),
                        MoltObject::from_bool(true).bits()
                    ]
                    .as_ptr(),
                    3,
                    std::ptr::null(),
                    0
                ),
                0
            );
            assert_eq!(hook_list_len(int_bits), 5);
            assert_eq!(
                borrowed_bits(hook_list_item(int_bits, 0))
                    .and_then(|bits| MoltObject::from_bits(bits).as_bool()),
                Some(true)
            );
            assert_eq!(
                borrowed_bits(hook_list_item(int_bits, 1))
                    .and_then(|bits| MoltObject::from_bits(bits).as_bool()),
                Some(false)
            );

            hook_tuple_set(int_bits, 0, MoltObject::from_int(7).bits(), ptr::null_mut());
            assert_eq!(borrowed_bits(hook_tuple_item(int_bits, 0)), None);
            dec_ref_bits(_py, bool_bits);
            dec_ref_bits(_py, int_bits);
        });
    }

    #[test]
    fn published_list_scalar_mutations_update_runtime_and_physical_views() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let fixture_execution = RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();
        let _py = py;

        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        let list_bits = unsafe { hook_alloc_list() };
        assert_ne!(list_bits, 0);
        assert_eq!(
            unsafe {
                hook_list_append(
                    list_bits,
                    MoltObject::from_int(1).bits(),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!(
            unsafe {
                hook_list_append(
                    list_bits,
                    MoltObject::from_int(2).bits(),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        let list = bridge_pyobj_from_bits(list_bits);
        let physical = list.cast::<PyListObject>();

        let physical_values = |expected_len: usize| {
            assert_eq!(
                unsafe { (*physical).ob_base.ob_size },
                expected_len as isize
            );
            (0..expected_len)
                .map(|index| {
                    let item = unsafe {
                        molt_cpython_abi::api::sequences::PyList_GetItem(list, index as isize)
                    };
                    assert!(!item.is_null());
                    unsafe { molt_cpython_abi::api::numbers::PyLong_AsLong(item) }
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(physical_values(2), [1, 2]);

        crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_list_append_attached_body(
                __entry_py,
                list_bits,
                MoltObject::from_int(3).bits(),
            )
        });
        assert_eq!(physical_values(3), [1, 2, 3]);

        crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_list_insert_attached_body(
                __entry_py,
                list_bits,
                MoltObject::from_int(1).bits(),
                MoltObject::from_int(9).bits(),
            )
        });
        assert_eq!(physical_values(4), [1, 9, 2, 3]);

        crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_store_index_attached_body(
                __entry_py,
                list_bits,
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(8).bits(),
            )
        });
        assert_eq!(physical_values(4), [1, 9, 8, 3]);

        crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_list_reverse_attached_body(__entry_py, list_bits)
        });
        assert_eq!(physical_values(4), [3, 8, 9, 1]);

        let popped = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_list_pop_attached_body(
                __entry_py,
                list_bits,
                MoltObject::from_int(-1).bits(),
            )
        });
        assert_eq!(MoltObject::from_bits(popped).as_int(), Some(1));
        with_gil(|_py| dec_ref_bits(_py, popped));
        assert_eq!(physical_values(3), [3, 8, 9]);

        crate::molt_list_clear_attached_body(_py, list_bits);
        assert!(physical_values(0).is_empty());
        assert!(unsafe { (*physical).ob_item.is_null() });

        let heap_bits = with_gil(|_py| {
            let ptr = alloc_string(_py, b"heap edge");
            assert!(!ptr.is_null());
            MoltObject::from_ptr(ptr).bits()
        });
        crate::molt_list_append_attached_body(_py, list_bits, heap_bits);
        with_gil(|_py| dec_ref_bits(_py, heap_bits));
        let list_ptr = MoltObject::from_bits(list_bits).as_ptr().unwrap();
        assert_eq!(
            unsafe { crate::object::seq_access::tracked_heap_edge_count(list_ptr) },
            Some(1)
        );
        assert_ne!(
            unsafe { (*header_from_obj_ptr(list_ptr)).load_metadata_flags() }
                & crate::object::HEADER_FLAG_CONTAINS_REFS,
            0
        );
        crate::molt_store_index_attached_body(
            _py,
            list_bits,
            MoltObject::from_int(0).bits(),
            MoltObject::from_int(42).bits(),
        );
        assert_eq!(
            unsafe { crate::object::seq_access::tracked_heap_edge_count(list_ptr) },
            Some(0)
        );
        assert_eq!(
            unsafe { (*header_from_obj_ptr(list_ptr)).load_metadata_flags() }
                & crate::object::HEADER_FLAG_CONTAINS_REFS,
            0
        );
        assert_eq!(physical_values(1), [42]);
        crate::molt_list_clear_attached_body(_py, list_bits);

        release_bridge_pyobj(list);
        let _ = crate::molt_exception_clear_attached_body(_py);
    }

    #[test]
    fn pylist_append_preserves_exact_c_origin_identity() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        let list_bits = unsafe { hook_alloc_list() };
        assert_ne!(list_bits, 0);
        let list = bridge_pyobj_from_bits(list_bits);
        let item = unsafe { molt_cpython_abi::api::numbers::PyLong_FromLong(1000) };
        assert!(!item.is_null());

        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PyList_Append(list, item) },
            0
        );
        assert_eq!(
            unsafe { molt_cpython_abi::api::sequences::PyList_GetItem(list, 0) },
            item,
            "PyList_Append must retain the originating object, not rematerialize an equal scalar"
        );

        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(item) };
        crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_list_clear_attached_body(__entry_py, list_bits)
        });
        release_bridge_pyobj(list);
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });
    }

    #[test]
    fn projected_sequence_family_preserves_non_small_c_identity() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        use molt_cpython_abi::api::abstract_sequence::{
            _PyList_Extend, PySequence_Concat, PySequence_Contains, PySequence_Count,
            PySequence_Fast, PySequence_Fast_ITEMS, PySequence_InPlaceConcat,
            PySequence_InPlaceRepeat, PySequence_Index, PySequence_List, PySequence_Repeat,
            PySequence_Tuple,
        };
        use molt_cpython_abi::api::sequences::{
            PyList_Append, PyList_AsTuple, PyList_GetItem, PyList_GetSlice, PyList_Insert,
            PyList_New, PyList_Reverse, PyList_SetSlice, PyList_Size, PyList_Sort, PyTuple_GetItem,
            PyTuple_GetSlice, PyTuple_New, PyTuple_SetItem,
        };

        let first = unsafe { molt_cpython_abi::api::numbers::PyLong_FromLong(1100) };
        let second = unsafe { molt_cpython_abi::api::numbers::PyLong_FromLong(2000) };
        assert!(!first.is_null() && !second.is_null());

        let assert_list = |list: *mut PyObject, expected: &[*mut PyObject]| {
            assert_eq!(unsafe { PyList_Size(list) }, expected.len() as isize);
            for (index, &pointer) in expected.iter().enumerate() {
                assert_eq!(
                    unsafe { PyList_GetItem(list, index as isize) },
                    pointer,
                    "physical identity drifted at list index {index}"
                );
            }
        };

        let list = unsafe { PyList_New(0) };
        assert!(!list.is_null());
        assert_eq!(unsafe { PyList_Append(list, first) }, 0);
        assert_eq!(unsafe { PyList_Insert(list, 0, second) }, 0);
        assert_list(list, &[second, first]);
        assert_eq!(unsafe { PyList_Reverse(list) }, 0);
        assert_list(list, &[first, second]);
        assert_eq!(unsafe { PyList_Sort(list) }, 0);
        assert_list(list, &[first, second]);

        let slice = unsafe { PyList_GetSlice(list, 0, 2) };
        assert!(!slice.is_null());
        assert_list(slice, &[first, second]);

        let concat = unsafe { PySequence_Concat(list, slice) };
        assert!(!concat.is_null());
        assert_list(concat, &[first, second, first, second]);
        let repeated = unsafe { PySequence_Repeat(list, 2) };
        assert!(!repeated.is_null());
        assert_list(repeated, &[first, second, first, second]);
        let copied = unsafe { PySequence_List(list) };
        assert!(!copied.is_null());
        assert_list(copied, &[first, second]);

        let tuple = unsafe { PyList_AsTuple(list) };
        assert!(!tuple.is_null());
        assert_eq!(unsafe { PyTuple_GetItem(tuple, 0) }, first);
        assert_eq!(unsafe { PyTuple_GetItem(tuple, 1) }, second);
        let sequence_tuple = unsafe { PySequence_Tuple(list) };
        assert!(!sequence_tuple.is_null());
        assert_eq!(unsafe { PyTuple_GetItem(sequence_tuple, 0) }, first);
        assert_eq!(unsafe { PyTuple_GetItem(sequence_tuple, 1) }, second);

        let empty_tuple = unsafe { PyTuple_New(0) };
        let empty_tuple_again = unsafe { PyTuple_New(0) };
        assert_eq!(empty_tuple, empty_tuple_again);
        assert!(molt_cpython_abi::abi_types::is_immortal_refcnt(unsafe {
            (*empty_tuple).refcount.get()
        }));
        let empty_bits = molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .molt_handle_for_pyobj(empty_tuple)
            .expect("empty tuple is runtime-backed from birth")
            .bits();
        assert_eq!(
            unsafe { molt_cpython_abi::hooks::hooks_or_stubs().classify_heap(empty_bits) },
            molt_cpython_abi::abi_types::MoltTypeTag::Tuple
        );

        let c_tuple = unsafe { PyTuple_New(2) };
        assert!(!c_tuple.is_null());
        let c_tuple_bits = molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .molt_handle_for_pyobj(c_tuple)
            .expect("C-created exact tuple has canonical runtime identity")
            .bits();
        assert_eq!(
            unsafe { molt_cpython_abi::hooks::hooks_or_stubs().tuple_len(c_tuple_bits) },
            2
        );
        unsafe {
            molt_cpython_abi::api::refcount::Py_INCREF(first);
            assert_eq!(PyTuple_SetItem(c_tuple, 0, first), 0);
            molt_cpython_abi::api::refcount::Py_INCREF(second);
            assert_eq!(PyTuple_SetItem(c_tuple, 1, second), 0);
        }
        assert_eq!(unsafe { PyTuple_GetItem(c_tuple, 0) }, first);
        assert_eq!(unsafe { PyTuple_GetItem(c_tuple, 1) }, second);

        let full_slice = unsafe { PyTuple_GetSlice(c_tuple, 0, 2) };
        assert_eq!(full_slice, c_tuple);
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(full_slice) };
        let repeated_once = unsafe { PySequence_Repeat(c_tuple, 1) };
        assert_eq!(repeated_once, c_tuple);
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(repeated_once) };
        let repeated_zero = unsafe { PySequence_Repeat(c_tuple, 0) };
        assert_eq!(repeated_zero, empty_tuple);
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(repeated_zero) };
        let concat_empty = unsafe { PySequence_Concat(empty_tuple, c_tuple) };
        assert_eq!(concat_empty, c_tuple);
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(concat_empty) };

        let fast_tuple = unsafe { PySequence_Fast(c_tuple, c"expected iterable".as_ptr()) };
        assert_eq!(fast_tuple, c_tuple);
        let fast_tuple_items = unsafe { PySequence_Fast_ITEMS(fast_tuple) };
        assert_eq!(unsafe { *fast_tuple_items }, first);
        assert_eq!(unsafe { *fast_tuple_items.add(1) }, second);
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(fast_tuple) };

        let tuple_iterator = unsafe { molt_cpython_abi::api::object::PySeqIter_New(c_tuple) };
        assert!(!tuple_iterator.is_null());
        let fast_from_iterator =
            unsafe { PySequence_Fast(tuple_iterator, c"expected iterable".as_ptr()) };
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(tuple_iterator) };
        assert_ne!(
            unsafe { molt_cpython_abi::api::sequences::PyList_CheckExact(fast_from_iterator) },
            0
        );
        assert_list(fast_from_iterator, &[first, second]);

        let equal_first = unsafe { molt_cpython_abi::api::numbers::PyLong_FromLong(1100) };
        assert!(!equal_first.is_null());
        assert_ne!(equal_first, first);
        let nested_left = unsafe { PyTuple_New(1) };
        let nested_right = unsafe { PyTuple_New(1) };
        let nested_list = unsafe { PyList_New(0) };
        assert!(!nested_left.is_null() && !nested_right.is_null() && !nested_list.is_null());
        unsafe {
            molt_cpython_abi::api::refcount::Py_INCREF(first);
            assert_eq!(PyTuple_SetItem(nested_left, 0, first), 0);
            molt_cpython_abi::api::refcount::Py_INCREF(equal_first);
            assert_eq!(PyTuple_SetItem(nested_right, 0, equal_first), 0);
        }
        assert_eq!(unsafe { PyList_Append(nested_list, nested_left) }, 0);
        assert_eq!(unsafe { PySequence_Contains(nested_list, nested_right) }, 1);
        assert_eq!(unsafe { PySequence_Count(nested_list, nested_right) }, 1);
        assert_eq!(unsafe { PySequence_Index(nested_list, nested_right) }, 0);

        let fast = unsafe { PySequence_Fast(list, c"expected iterable".as_ptr()) };
        assert_eq!(
            fast, list,
            "exact list must take PySequence_Fast's NewRef path"
        );
        let fast_items = unsafe { PySequence_Fast_ITEMS(fast) };
        assert!(!fast_items.is_null());
        assert_eq!(unsafe { *fast_items }, first);
        assert_eq!(unsafe { *fast_items.add(1) }, second);
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(fast) };

        let extended = unsafe { PyList_New(0) };
        assert!(!extended.is_null());
        let none = unsafe { _PyList_Extend(extended, list) };
        assert!(!none.is_null());
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(none) };
        assert_list(extended, &[first, second]);
        assert_eq!(unsafe { PyList_SetSlice(extended, 0, 1, slice) }, 0);
        assert_list(extended, &[first, second, second]);

        let inplace = unsafe { PySequence_InPlaceConcat(extended, list) };
        assert_eq!(inplace, extended);
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(inplace) };
        assert_list(extended, &[first, second, second, first, second]);
        let inplace = unsafe { PySequence_InPlaceRepeat(extended, 2) };
        assert_eq!(inplace, extended);
        unsafe { molt_cpython_abi::api::refcount::Py_DECREF(inplace) };
        assert_list(
            extended,
            &[
                first, second, second, first, second, first, second, second, first, second,
            ],
        );

        unsafe {
            for pointer in [
                extended,
                nested_list,
                nested_right,
                nested_left,
                equal_first,
                fast_from_iterator,
                c_tuple,
                empty_tuple_again,
                empty_tuple,
                sequence_tuple,
                tuple,
                copied,
                repeated,
                concat,
                slice,
                list,
                first,
                second,
            ] {
                molt_cpython_abi::api::refcount::Py_DECREF(pointer);
            }
        }
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });
    }

    #[test]
    fn list_read_and_exact_publication_share_one_cpython_authority() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        use molt_cpython_abi::abi_types::{
            PyList_Type, PyListObject, PyObject, PyTypeObject, PyVarObject,
        };
        use molt_cpython_abi::api::abstract_sequence::{
            PySequence_Concat, PySequence_List, PySequence_Repeat,
        };
        use molt_cpython_abi::api::sequences::{
            PyList_Append, PyList_Check, PyList_CheckExact, PyList_GET_ITEM, PyList_GET_SIZE,
            PyList_GetItem, PyList_GetSlice, PyList_New, PyList_Size,
        };

        let first = unsafe { molt_cpython_abi::api::numbers::PyLong_FromLong(1000) };
        let second = unsafe { molt_cpython_abi::api::numbers::PyLong_FromLong(2000) };
        let list = unsafe { PyList_New(0) };
        assert!(!first.is_null() && !second.is_null() && !list.is_null());
        assert_eq!(unsafe { PyList_Append(list, first) }, 0);
        assert_eq!(unsafe { PyList_Append(list, second) }, 0);

        let assert_exact_list = |value: *mut PyObject, expected: &[*mut PyObject]| {
            assert!(!value.is_null());
            assert_ne!(unsafe { PyList_CheckExact(value) }, 0);
            assert_eq!(unsafe { PyList_Size(value) }, expected.len() as isize);
            assert_eq!(unsafe { PyList_GET_SIZE(value) }, expected.len() as isize);
            for (index, &item) in expected.iter().enumerate() {
                assert_eq!(unsafe { PyList_GetItem(value, index as isize) }, item);
                assert_eq!(unsafe { PyList_GET_ITEM(value, index as isize) }, item);
            }
        };

        let baseline_first = unsafe { (*first).refcount.get() };
        let baseline_second = unsafe { (*second).refcount.get() };
        let full = unsafe { PyList_GetSlice(list, 0, isize::MAX) };
        let tail = unsafe { PyList_GetSlice(list, 1, isize::MAX) };
        let negative = unsafe { PyList_GetSlice(list, -5, -1) };
        let reversed_bounds = unsafe { PyList_GetSlice(list, 1, 0) };
        assert_exact_list(full, &[first, second]);
        assert_exact_list(tail, &[second]);
        assert_exact_list(negative, &[]);
        assert_exact_list(reversed_bounds, &[]);
        assert_ne!(full, list, "a full list C slice must be a fresh base list");

        let repeated_once = unsafe { PySequence_Repeat(list, 1) };
        let repeated_zero = unsafe { PySequence_Repeat(list, 0) };
        let repeated_negative = unsafe { PySequence_Repeat(list, -7) };
        assert_exact_list(repeated_once, &[first, second]);
        assert_exact_list(repeated_zero, &[]);
        assert_exact_list(repeated_negative, &[]);
        assert_ne!(
            repeated_once, list,
            "list repetition by one must not reuse the source"
        );

        let copied = unsafe { PySequence_List(list) };
        assert_exact_list(copied, &[first, second]);
        assert_ne!(copied, list, "PySequence_List always returns a fresh list");

        let mut subtype: PyTypeObject = unsafe { std::mem::zeroed() };
        subtype.tp_base = &raw mut PyList_Type;
        let mut subclass_items = [first, second];
        let mut subclass = PyListObject {
            ob_base: PyVarObject {
                ob_base: PyObject::new(1, &raw mut subtype),
                ob_size: 2,
            },
            ob_item: subclass_items.as_mut_ptr(),
            allocated: 2,
        };
        let subclass = (&raw mut subclass).cast::<PyObject>();
        assert_ne!(unsafe { PyList_Check(subclass) }, 0);
        assert_eq!(unsafe { PyList_Size(subclass) }, 2);
        assert_eq!(unsafe { PyList_GET_SIZE(subclass) }, 2);
        assert_eq!(unsafe { PyList_GetItem(subclass, 0) }, first);
        assert_eq!(unsafe { PyList_GET_ITEM(subclass, 1) }, second);

        let subclass_slice = unsafe { PyList_GetSlice(subclass, 0, 2) };
        let subclass_concat = unsafe { PySequence_Concat(list, subclass) };
        assert_exact_list(subclass_slice, &[first, second]);
        assert_exact_list(subclass_concat, &[first, second, first, second]);

        let mut overflow_subclass = PyListObject {
            ob_base: PyVarObject {
                ob_base: PyObject::new(1, &raw mut subtype),
                ob_size: isize::MAX,
            },
            ob_item: subclass_items.as_mut_ptr(),
            allocated: isize::MAX,
        };
        let overflow_subclass = (&raw mut overflow_subclass).cast::<PyObject>();
        assert!(unsafe { PySequence_Concat(list, overflow_subclass) }.is_null());
        assert_eq!(
            unsafe {
                molt_cpython_abi::api::errors::PyErr_ExceptionMatches(
                    (&raw mut molt_cpython_abi::abi_types::PyExc_MemoryError).cast::<PyObject>(),
                )
            },
            1
        );
        unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });

        unsafe {
            for value in [
                subclass_concat,
                subclass_slice,
                copied,
                repeated_negative,
                repeated_zero,
                repeated_once,
                reversed_bounds,
                negative,
                tail,
                full,
            ] {
                molt_cpython_abi::api::refcount::Py_DECREF(value);
            }
        }
        assert_eq!(unsafe { (*first).refcount.get() }, baseline_first);
        assert_eq!(unsafe { (*second).refcount.get() }, baseline_second);
        unsafe {
            molt_cpython_abi::api::refcount::Py_DECREF(list);
            molt_cpython_abi::api::refcount::Py_DECREF(first);
            molt_cpython_abi::api::refcount::Py_DECREF(second);
        }
        let _ = crate::with_gil_entry_nopanic!(__entry_py, {
            crate::molt_exception_clear_attached_body(__entry_py)
        });
    }

    #[test]
    fn integer_byte_and_bit_hooks_are_arbitrary_width_and_partial_fill_correct() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();

        let mut source = [0u8; 17];
        source[0] = 0xf0;
        source[7] = 0x12;
        source[16] = 0x01; // bit length 129
        let bits = unsafe { hook_int_from_bytes(source.as_ptr(), source.len(), 1, 0) };
        assert_ne!(bits, 0);
        let mut num_bits = 0usize;
        assert_eq!(unsafe { hook_int_num_bits(bits, &raw mut num_bits) }, 0);
        assert_eq!(num_bits, 129);

        let mut full = [0u8; 17];
        assert_eq!(
            unsafe { hook_int_to_bytes(bits, full.as_mut_ptr(), full.len(), 1, 0) },
            crate::builtins::numbers::INT_BYTES_OK
        );
        assert_eq!(full, source);

        let mut short = [0xaa; 8];
        assert_eq!(
            unsafe { hook_int_to_bytes(bits, short.as_mut_ptr(), short.len(), 1, 0) },
            crate::builtins::numbers::INT_BYTES_OVERFLOW
        );
        assert_eq!(short, source[..8]);

        let big_endian_source = [0x12, 0x34, 0x56];
        let big_endian = unsafe {
            hook_int_from_bytes(big_endian_source.as_ptr(), big_endian_source.len(), 0, 0)
        };
        let mut big_endian_short = [0xaa; 2];
        assert_eq!(
            unsafe {
                hook_int_to_bytes(
                    big_endian,
                    big_endian_short.as_mut_ptr(),
                    big_endian_short.len(),
                    0,
                    0,
                )
            },
            crate::builtins::numbers::INT_BYTES_OVERFLOW
        );
        assert_eq!(
            big_endian_short,
            [0x34, 0x56],
            "big-endian overflow writes the low bytes, not the MSB prefix"
        );

        let minus_129 = [0xff, 0x7f];
        let negative = unsafe { hook_int_from_bytes(minus_129.as_ptr(), 2, 0, 1) };
        let mut one = [0u8; 1];
        assert_eq!(
            unsafe { hook_int_to_bytes(negative, one.as_mut_ptr(), 1, 1, 1) },
            crate::builtins::numbers::INT_BYTES_OVERFLOW
        );
        assert_eq!(one, [0x7f]);
        assert_eq!(
            unsafe { hook_int_to_bytes(negative, one.as_mut_ptr(), 1, 1, 0) },
            crate::builtins::numbers::INT_BYTES_NEGATIVE_UNSIGNED
        );

        with_gil(|_py| {
            dec_ref_bits(_py, bits);
            dec_ref_bits(_py, big_endian);
            dec_ref_bits(_py, negative);
        });
    }

    #[test]
    fn integer_byte_hook_refuses_float_and_accepts_bool_without_conversion() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let mut output = [0xa5; 4];
        assert_eq!(
            unsafe {
                hook_int_to_bytes(
                    MoltObject::from_float(3.0).bits(),
                    output.as_mut_ptr(),
                    4,
                    1,
                    1,
                )
            },
            INT_BYTES_INVALID
        );
        assert_eq!(output, [0xa5; 4]);
        assert_eq!(
            unsafe {
                hook_int_to_bytes(
                    MoltObject::from_bool(true).bits(),
                    output.as_mut_ptr(),
                    4,
                    0,
                    0,
                )
            },
            crate::builtins::numbers::INT_BYTES_OK
        );
        assert_eq!(output, [0, 0, 0, 1]);
        assert_eq!(
            unsafe { hook_int_to_bytes(MoltObject::from_int(-1).bits(), ptr::null_mut(), 0, 0, 1) },
            crate::builtins::numbers::INT_BYTES_OK
        );
        assert_eq!(
            unsafe {
                hook_int_to_bytes(
                    MoltObject::from_int(1).bits(),
                    output.as_mut_ptr(),
                    usize::MAX,
                    1,
                    0,
                )
            },
            INT_BYTES_INVALID
        );
    }

    #[test]
    fn hook_tuple_set_checked_index_and_tag_guard() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        register_cpython_hooks();
        let _execution = crate::concurrency::RuntimeExecutionGuard::enter();
        with_gil(|_py| unsafe {
            let ptr = alloc_tuple_uninitialized(_py, 4);
            assert!(!ptr.is_null());
            assert_eq!(object_type_id(ptr), TYPE_ID_TUPLE);
            let bits = MoltObject::from_ptr(ptr).bits();

            hook_tuple_set(
                bits,
                usize::MAX,
                MoltObject::from_int(7).bits(),
                ptr::null_mut(),
            );
            assert_eq!(
                crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| items.len()),
                Some(4)
            );

            hook_tuple_set(
                bits,
                1_000_004,
                MoltObject::from_int(7).bits(),
                ptr::null_mut(),
            );
            assert_eq!(
                crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| items.len()),
                Some(4)
            );

            use molt_cpython_abi::api::refcount::OwnedPyObject;
            let zero_pointer =
                OwnedPyObject::from_owned(molt_cpython_abi::api::numbers::PyFloat_FromDouble(0.0));
            let value_pointer =
                OwnedPyObject::from_owned(molt_cpython_abi::api::numbers::PyLong_FromLong(42));
            assert!(!zero_pointer.as_ptr().is_null() && !value_pointer.as_ptr().is_null());
            let val = MoltObject::from_int(42).bits();
            for index in [0, 1, 3] {
                assert!(matches!(
                    hook_tuple_item(bits, index).decode(),
                    DecodedHandleResult::Missing
                ));
                assert_eq!(crate::c_api::PyTuple_GetItem(bits, index as isize), 0);
                assert!(!crate::exception_pending(_py));
                assert!(matches!(
                    hook_tuple_set(bits, index, 0, zero_pointer.as_ptr()).decode(),
                    DecodedHandleResult::Missing
                ));
                assert_eq!(borrowed_bits(hook_tuple_item(bits, index)), Some(0));
                assert_eq!(crate::c_api::PyTuple_GetItem(bits, index as isize), 0);
                assert!(!crate::exception_pending(_py));
            }
            let none = MoltObject::none().bits();
            let none_pointer = OwnedPyObject::from_owned(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.owned_handle_to_pyobj(none),
            );
            assert!(!none_pointer.as_ptr().is_null());
            assert!(matches!(
                hook_tuple_set(bits, 3, none, none_pointer.as_ptr()).decode(),
                DecodedHandleResult::Ok(0)
            ));
            assert_eq!(borrowed_bits(hook_tuple_item(bits, 3)), Some(none));
            assert_eq!(crate::c_api::PyTuple_GetItem(bits, 3), none);
            assert!(!crate::exception_pending(_py));

            match hook_tuple_set(bits, 2, val, value_pointer.as_ptr()).decode() {
                molt_cpython_abi::hooks::DecodedHandleResult::Missing => {}
                _ => panic!("tuple store failed"),
            }
            assert_eq!(
                crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| items.len()),
                Some(4)
            );
            assert_eq!(borrowed_bits(hook_tuple_item(bits, 2)), Some(val));
            assert_eq!(crate::c_api::PyTuple_GetItem(bits, 2), val);
            assert!(!crate::exception_pending(_py));

            let heap_ptr = alloc_string(_py, b"owned");
            assert!(!heap_ptr.is_null());
            let heap_bits = MoltObject::from_ptr(heap_ptr).bits();
            let heap_pointer = OwnedPyObject::from_owned(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.owned_handle_to_pyobj(heap_bits),
            );
            assert!(!heap_pointer.as_ptr().is_null());
            inc_ref_bits(_py, heap_bits);
            let old = match hook_tuple_set(bits, 2, heap_bits, heap_pointer.as_ptr()).decode() {
                molt_cpython_abi::hooks::DecodedHandleResult::Ok(old) => old,
                _ => panic!("tuple heap store failed"),
            };
            dec_ref_bits(_py, old);
            let borrowed_refs = (*header_from_obj_ptr(heap_ptr)).ref_count_snapshot();
            assert_eq!(borrowed_bits(hook_tuple_item(bits, 2)), Some(heap_bits));
            assert_eq!(crate::c_api::PyTuple_GetItem(bits, 2), heap_bits);
            assert_eq!(
                (*header_from_obj_ptr(heap_ptr)).ref_count_snapshot(),
                borrowed_refs,
                "tuple construction reads must not acquire an owned reference"
            );
            assert_eq!(
                crate::object::seq_access::tracked_heap_edge_count(ptr),
                Some(1)
            );
            assert_ne!(
                (*header_from_obj_ptr(ptr)).load_metadata_flags()
                    & crate::object::HEADER_FLAG_CONTAINS_REFS,
                0
            );
            let old = match hook_tuple_set(bits, 2, val, value_pointer.as_ptr()).decode() {
                molt_cpython_abi::hooks::DecodedHandleResult::Ok(old) => old,
                _ => panic!("tuple primitive replacement failed"),
            };
            dec_ref_bits(_py, old);
            assert_eq!(
                crate::object::seq_access::tracked_heap_edge_count(ptr),
                Some(0)
            );
            assert_eq!(
                (*header_from_obj_ptr(ptr)).load_metadata_flags()
                    & crate::object::HEADER_FLAG_CONTAINS_REFS,
                0
            );
            dec_ref_bits(_py, heap_bits);

            let list_bits = hook_alloc_list();
            hook_tuple_set(list_bits, 0, val, ptr::null_mut());
            dec_ref_bits(_py, list_bits);
            dec_ref_bits(_py, bits);
        });
    }
}
