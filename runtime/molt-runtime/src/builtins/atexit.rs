use crate::BuiltinExc;
use crate::object::ops_sys::runtime_target_minor;
use crate::state::runtime_state::{AtexitCallbackEntry, ExitRegistry};
use crate::{
    MoltObject, PyToken, TYPE_ID_BOUND_METHOD, TYPE_ID_FUNCTION, bound_method_func_bits,
    bound_method_self_bits, clear_exception, dec_ref_bits, exception_pending,
    function_closure_bits, function_fn_ptr, inc_ref_bits, int_bits_from_i64, is_truthy,
    molt_call_bind_attached_body, molt_callargs_expand_kwstar_attached_body,
    molt_callargs_expand_star_attached_body, molt_callargs_new_attached_body,
    molt_is_callable_attached_body, obj_from_bits, object_type_id, raise_exception, runtime_state,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitRegistryError {
    OutOfMemory,
    RegistrationIdExhausted,
    CapacityExhausted,
    InvalidPreparedCapacity,
}

const MIN_EXIT_REGISTRY_CAPACITY: usize = 8;

fn geometric_capacity(current: usize, required: usize) -> Result<usize, ExitRegistryError> {
    if required <= current {
        return Ok(current);
    }
    let mut capacity = current.max(MIN_EXIT_REGISTRY_CAPACITY);
    while capacity < required {
        capacity = capacity
            .checked_mul(2)
            .ok_or(ExitRegistryError::CapacityExhausted)?;
    }
    Ok(capacity)
}

fn growth_capacity_for_insert(
    len: usize,
    capacity: usize,
) -> Result<Option<usize>, ExitRegistryError> {
    if len < capacity {
        return Ok(None);
    }
    let required = len
        .checked_add(1)
        .ok_or(ExitRegistryError::CapacityExhausted)?;
    geometric_capacity(capacity, required).map(Some)
}

fn try_prepare_vec<T>(required_capacity: usize) -> Result<Vec<T>, ExitRegistryError> {
    let mut prepared = Vec::new();
    prepared
        .try_reserve_exact(required_capacity)
        .map_err(|_| ExitRegistryError::OutOfMemory)?;
    Ok(prepared)
}

/// Install an externally allocated backing store while the registry lock is
/// held. The returned old allocation is empty and must be dropped after the
/// lock is released.
fn install_prepared_vec<T>(
    target: &mut Vec<T>,
    prepared: &mut Option<Vec<T>>,
) -> Result<Vec<T>, ExitRegistryError> {
    let Some(mut replacement) = prepared.take() else {
        return Err(ExitRegistryError::InvalidPreparedCapacity);
    };
    if replacement.capacity() <= target.len() {
        *prepared = Some(replacement);
        return Err(ExitRegistryError::InvalidPreparedCapacity);
    }
    replacement.append(target);
    std::mem::swap(target, &mut replacement);
    Ok(replacement)
}

fn push_callback(
    registry: &mut ExitRegistry,
    callback: &mut Option<AtexitCallbackEntry>,
) -> Result<(), ExitRegistryError> {
    let Some(registration_id) = registry.allocate_callback_id() else {
        return Err(ExitRegistryError::RegistrationIdExhausted);
    };
    let Some(mut callback) = callback.take() else {
        return Err(ExitRegistryError::InvalidPreparedCapacity);
    };
    callback.registration_id = registration_id;
    registry.callbacks.push(callback);
    Ok(())
}

fn raise_exit_registry_error(
    _py: &PyToken<'_>,
    error: ExitRegistryError,
    memory_message: &str,
) -> u64 {
    match error {
        ExitRegistryError::OutOfMemory => {
            raise_exception::<u64>(_py, BuiltinExc::MemoryError, memory_message)
        }
        ExitRegistryError::RegistrationIdExhausted => raise_exception::<u64>(
            _py,
            BuiltinExc::OverflowError,
            "atexit registration id space exhausted",
        ),
        ExitRegistryError::CapacityExhausted => raise_exception::<u64>(
            _py,
            BuiltinExc::OverflowError,
            "atexit registry capacity exhausted",
        ),
        ExitRegistryError::InvalidPreparedCapacity => raise_exception::<u64>(
            _py,
            BuiltinExc::RuntimeError,
            "invalid prepared atexit registry capacity",
        ),
    }
}

fn atexit_callback_release_refs(_py: &PyToken<'_>, callback: AtexitCallbackEntry) {
    if !obj_from_bits(callback.func_bits).is_none() {
        dec_ref_bits(_py, callback.func_bits);
    }
    if !obj_from_bits(callback.args_bits).is_none() {
        dec_ref_bits(_py, callback.args_bits);
    }
    if !obj_from_bits(callback.kwargs_bits).is_none() {
        dec_ref_bits(_py, callback.kwargs_bits);
    }
}

fn py_eq_checked(_py: &PyToken<'_>, lhs_bits: u64, rhs_bits: u64) -> Result<bool, u64> {
    match crate::object::ops_compare::compare_object_eq_bool(
        _py,
        obj_from_bits(lhs_bits),
        obj_from_bits(rhs_bits),
    ) {
        crate::object::ops_compare::CompareBoolOutcome::True => Ok(true),
        crate::object::ops_compare::CompareBoolOutcome::False => Ok(false),
        _ => Err(MoltObject::none().bits()),
    }
}

fn callable_identity_eq(lhs_bits: u64, rhs_bits: u64) -> bool {
    if lhs_bits == rhs_bits {
        return true;
    }
    let Some(lhs_ptr) = obj_from_bits(lhs_bits).as_ptr() else {
        return false;
    };
    let Some(rhs_ptr) = obj_from_bits(rhs_bits).as_ptr() else {
        return false;
    };
    let lhs_type = unsafe { object_type_id(lhs_ptr) };
    let rhs_type = unsafe { object_type_id(rhs_ptr) };
    if lhs_type != rhs_type {
        return false;
    }
    match lhs_type {
        TYPE_ID_FUNCTION => unsafe {
            function_fn_ptr(lhs_ptr) == function_fn_ptr(rhs_ptr)
                && function_closure_bits(lhs_ptr) == function_closure_bits(rhs_ptr)
        },
        TYPE_ID_BOUND_METHOD => unsafe {
            let lhs_func = bound_method_func_bits(lhs_ptr);
            let rhs_func = bound_method_func_bits(rhs_ptr);
            let lhs_self = bound_method_self_bits(lhs_ptr);
            let rhs_self = bound_method_self_bits(rhs_ptr);
            lhs_self == rhs_self && callable_identity_eq(lhs_func, rhs_func)
        },
        _ => false,
    }
}

fn unregister_compacts_for_target(target_minor: i64) -> bool {
    target_minor >= 14
}

fn atexit_unraisable_policy(_py: &PyToken<'_>, callback_bits: u64) -> (u64, Option<String>) {
    let callback_text = crate::builtins::exceptions::unraisable_context_repr(_py, callback_bits);
    if runtime_target_minor(_py) >= 13 {
        let prefix = "Exception ignored in atexit callback ";
        let message = prefix
            .len()
            .checked_add(callback_text.len())
            .and_then(|capacity| {
                let mut message = String::new();
                message.try_reserve_exact(capacity).ok()?;
                message.push_str(prefix);
                message.push_str(&callback_text);
                Some(message)
            });
        (MoltObject::none().bits(), message)
    } else {
        (
            callback_bits,
            Some("Exception ignored in atexit callback".to_string()),
        )
    }
}

fn atexit_call_callback(_py: &PyToken<'_>, callback: &AtexitCallbackEntry) -> u64 {
    let builder_bits = molt_callargs_new_attached_body(_py, 0, 0);
    if builder_bits == 0 {
        return MoltObject::none().bits();
    }
    if !obj_from_bits(callback.args_bits).is_none() {
        let _ = unsafe {
            molt_callargs_expand_star_attached_body(_py, builder_bits, callback.args_bits)
        };
        if exception_pending(_py) {
            dec_ref_bits(_py, builder_bits);
            return MoltObject::none().bits();
        }
    }
    if !obj_from_bits(callback.kwargs_bits).is_none() {
        let _ = unsafe {
            molt_callargs_expand_kwstar_attached_body(_py, builder_bits, callback.kwargs_bits)
        };
        if exception_pending(_py) {
            dec_ref_bits(_py, builder_bits);
            return MoltObject::none().bits();
        }
    }
    molt_call_bind_attached_body(_py, callback.func_bits, builder_bits)
}

fn atexit_register_impl(
    _py: &PyToken<'_>,
    func_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    let callable_bits = molt_is_callable_attached_body(_py, func_bits);
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    if !is_truthy(_py, obj_from_bits(callable_bits)) {
        return raise_exception::<u64>(
            _py,
            BuiltinExc::TypeError,
            "the first argument must be callable",
        );
    }

    if !obj_from_bits(func_bits).is_none() {
        inc_ref_bits(_py, func_bits);
    }
    if !obj_from_bits(args_bits).is_none() {
        inc_ref_bits(_py, args_bits);
    }
    if !obj_from_bits(kwargs_bits).is_none() {
        inc_ref_bits(_py, kwargs_bits);
    }

    let mut entry = Some(AtexitCallbackEntry {
        registration_id: 0,
        func_bits,
        args_bits,
        kwargs_bits,
    });
    let mut prepared = None;
    loop {
        let mut displaced = None;
        let mut publish_error = None;
        let required_capacity = {
            let mut registry = runtime_state(_py).exit_registry.lock().unwrap();
            let growth =
                growth_capacity_for_insert(registry.callbacks.len(), registry.callbacks.capacity());
            if let Err(error) = growth {
                publish_error = Some(error);
                None
            } else if let Some(required) = growth.ok().flatten() {
                if prepared
                    .as_ref()
                    .is_none_or(|buffer: &Vec<AtexitCallbackEntry>| buffer.capacity() < required)
                {
                    Some(required)
                } else {
                    match install_prepared_vec(&mut registry.callbacks, &mut prepared) {
                        Ok(buffer) => displaced = Some(buffer),
                        Err(error) => publish_error = Some(error),
                    }
                    if publish_error.is_none() {
                        publish_error = push_callback(&mut registry, &mut entry).err();
                    }
                    None
                }
            } else {
                publish_error = push_callback(&mut registry, &mut entry).err();
                None
            }
        };
        drop(displaced);
        if let Some(error) = publish_error {
            if let Some(entry) = entry.take() {
                atexit_callback_release_refs(_py, entry);
            }
            return raise_exit_registry_error(_py, error, "atexit callback registration failed");
        }
        if entry.is_none() {
            // The registry owns its references; `atexit.register` returns
            // `func` itself, so the intrinsic result carries no reference.
            return MoltObject::none().bits();
        }
        let Some(required_capacity) = required_capacity else {
            if let Some(entry) = entry.take() {
                atexit_callback_release_refs(_py, entry);
            }
            return raise_exit_registry_error(
                _py,
                ExitRegistryError::InvalidPreparedCapacity,
                "atexit callback registration failed",
            );
        };
        prepared = match try_prepare_vec(required_capacity) {
            Ok(prepared) => Some(prepared),
            Err(error) => {
                if let Some(entry) = entry.take() {
                    atexit_callback_release_refs(_py, entry);
                }
                return raise_exit_registry_error(
                    _py,
                    error,
                    "atexit callback registration failed",
                );
            }
        };
    }
}

fn atexit_unregister_impl(_py: &PyToken<'_>, func_bits: u64) -> u64 {
    let compact_matches = unregister_compacts_for_target(runtime_target_minor(_py));
    let mut candidates: Vec<(u64, u64, bool)> = loop {
        let capacity = runtime_state(_py)
            .exit_registry
            .lock()
            .unwrap()
            .callbacks
            .len();
        let mut candidates = Vec::new();
        if candidates.try_reserve_exact(capacity).is_err() {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::MemoryError,
                "atexit unregister snapshot allocation failed",
            );
        }
        let complete = {
            let registry = runtime_state(_py).exit_registry.lock().unwrap();
            if registry.callbacks.len() > capacity {
                false
            } else {
                for callback in &registry.callbacks {
                    if !obj_from_bits(callback.func_bits).is_none() {
                        inc_ref_bits(_py, callback.func_bits);
                        candidates.push((callback.registration_id, callback.func_bits, false));
                    }
                }
                true
            }
        };
        if complete {
            break candidates;
        }
    };

    let mut comparison_failed = false;
    for candidate in &mut candidates {
        match py_eq_checked(_py, func_bits, candidate.1) {
            Ok(equal) => {
                candidate.2 = equal || callable_identity_eq(func_bits, candidate.1);
            }
            Err(_) => {
                comparison_failed = true;
                break;
            }
        }
    }
    if comparison_failed {
        for (_, callback_bits, _) in candidates {
            dec_ref_bits(_py, callback_bits);
        }
        return MoltObject::none().bits();
    }

    let matched = candidates.iter().filter(|candidate| candidate.2).count();
    let mut removed = Vec::new();
    if removed.try_reserve_exact(matched).is_err() {
        for (_, callback_bits, _) in candidates {
            dec_ref_bits(_py, callback_bits);
        }
        return raise_exception::<u64>(
            _py,
            BuiltinExc::MemoryError,
            "atexit unregister removal allocation failed",
        );
    }

    {
        let mut registry = runtime_state(_py).exit_registry.lock().unwrap();
        let mut candidate_index = 0;
        if compact_matches {
            registry.callbacks.retain(|callback| {
                while candidate_index < candidates.len()
                    && candidates[candidate_index].0 < callback.registration_id
                {
                    candidate_index += 1;
                }
                let matched = candidates.get(candidate_index).is_some_and(|candidate| {
                    candidate.0 == callback.registration_id && candidate.2
                });
                if matched {
                    removed.push(callback.clone());
                }
                !matched
            });
        } else {
            for callback in &mut registry.callbacks {
                while candidate_index < candidates.len()
                    && candidates[candidate_index].0 < callback.registration_id
                {
                    candidate_index += 1;
                }
                if candidate_index == candidates.len() {
                    break;
                }
                let candidate = candidates[candidate_index];
                if candidate.0 == callback.registration_id && candidate.2 {
                    removed.push(callback.clone());
                    callback.func_bits = MoltObject::none().bits();
                    callback.args_bits = MoltObject::none().bits();
                    callback.kwargs_bits = MoltObject::none().bits();
                }
            }
        }
    }
    for (_, callback_bits, _) in candidates {
        dec_ref_bits(_py, callback_bits);
    }
    for callback in removed {
        atexit_callback_release_refs(_py, callback);
    }
    MoltObject::none().bits()
}

fn detach_exit_callbacks(registry: &mut ExitRegistry) -> Vec<AtexitCallbackEntry> {
    std::mem::take(&mut registry.callbacks)
}

fn atexit_clear_impl(_py: &PyToken<'_>) -> u64 {
    let callbacks = {
        let mut registry = runtime_state(_py).exit_registry.lock().unwrap();
        detach_exit_callbacks(&mut registry)
    };
    for callback in callbacks {
        atexit_callback_release_refs(_py, callback);
    }
    MoltObject::none().bits()
}

/// Release late registrations without starting another exit-callback phase.
/// Keep monotonic identities while detaching every callback before any decref
/// can register a replacement.
pub(crate) fn atexit_clear_runtime_roots(_py: &PyToken<'_>) -> bool {
    let callbacks = {
        let mut registry = runtime_state(_py).exit_registry.lock().unwrap();
        detach_exit_callbacks(&mut registry)
    };
    let changed = !callbacks.is_empty();
    for callback in callbacks {
        atexit_callback_release_refs(_py, callback);
    }
    changed
}

fn atexit_run_exitfuncs_impl(_py: &PyToken<'_>) -> u64 {
    #[cfg(test)]
    crate::state::runtime_state::run_finalizing_atexit_test_hook();
    loop {
        let callback = runtime_state(_py)
            .exit_registry
            .lock()
            .unwrap()
            .callbacks
            .pop();
        let Some(callback) = callback else {
            break;
        };
        if obj_from_bits(callback.func_bits).is_none() {
            atexit_callback_release_refs(_py, callback);
            continue;
        }
        let (context_bits, message) = atexit_unraisable_policy(_py, callback.func_bits);
        let out_bits = crate::builtins::exceptions::run_unraisable(
            _py,
            context_bits,
            message.as_deref(),
            || atexit_call_callback(_py, &callback),
        );
        if !obj_from_bits(out_bits).is_none() {
            dec_ref_bits(_py, out_bits);
        }
        atexit_callback_release_refs(_py, callback);
    }
    MoltObject::none().bits()
}

fn atexit_ncallbacks_impl(_py: &PyToken<'_>) -> u64 {
    let count = runtime_state(_py)
        .exit_registry
        .lock()
        .unwrap()
        .callbacks
        .len();
    let count = i64::try_from(count).unwrap_or(i64::MAX);
    int_bits_from_i64(_py, count)
}

pub(crate) fn atexit_has_callbacks(_py: &PyToken<'_>) -> bool {
    !runtime_state(_py)
        .exit_registry
        .lock()
        .unwrap()
        .callbacks
        .is_empty()
}

pub(crate) fn atexit_run_exitfuncs_teardown(_py: &PyToken<'_>) {
    let _ = atexit_run_exitfuncs_impl(_py);
    if exception_pending(_py) {
        clear_exception(_py);
    }
}

pub(crate) fn molt_atexit_register_attached_body(
    _py: &crate::PyToken<'_>,
    func_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        atexit_register_impl(_py, func_bits, args_bits, kwargs_bits)
    })
}

pub(crate) fn molt_atexit_unregister_attached_body(
    _py: &crate::PyToken<'_>,
    func_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { atexit_unregister_impl(_py, func_bits) })
}

pub(crate) fn molt_atexit_clear_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { atexit_clear_impl(_py) })
}

pub(crate) fn molt_atexit_run_exitfuncs_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { atexit_run_exitfuncs_impl(_py) })
}

pub(crate) fn molt_atexit_ncallbacks_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { atexit_ncallbacks_impl(_py) })
}

include!("../attached_exports_generated/builtins/atexit.rs");

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    static LATE_CALLBACK: AtomicU64 = AtomicU64::new(0);
    static EXIT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static RELEASE_CALLS: AtomicUsize = AtomicUsize::new(0);
    static RELEASE_SAW_DETACHED_ROOTS: AtomicBool = AtomicBool::new(false);

    extern "C" fn count_exit_callback(__context: u64, _arg: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        EXIT_CALLS.fetch_add(1, Ordering::AcqRel);
        MoltObject::none().bits()
    }

    extern "C" fn count_exit_once(__context: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        EXIT_CALLS.fetch_add(1, Ordering::AcqRel);
        MoltObject::none().bits()
    }

    extern "C" fn observe_exit_owner_release(__context: u64, _weak: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            RELEASE_CALLS.fetch_add(1, Ordering::AcqRel);
            let detached = runtime_state(py)
                .exit_registry
                .try_lock()
                .is_ok_and(|registry| registry.callbacks.is_empty());
            RELEASE_SAW_DETACHED_ROOTS.store(detached, Ordering::Release);
            if detached {
                // Real reentrant publication must survive the current detached
                // snapshot and belong to the next root-drain pass.
                let args = crate::alloc_tuple(py, &[MoltObject::none().bits()]);
                if args.is_null() {
                    return MoltObject::none().bits();
                }
                let args = MoltObject::from_ptr(args).bits();
                molt_atexit_register_attached_body(
                    py,
                    LATE_CALLBACK.load(Ordering::Acquire),
                    args,
                    MoltObject::none().bits(),
                );
                dec_ref_bits(py, args);
            }
            MoltObject::none().bits()
        }
    }

    fn test_callable(py: &PyToken<'_>, address: *const (), arity: u64) -> u64 {
        let ptr = crate::builtins::functions::alloc_runtime_function_obj(
            py,
            crate::test_callable_ref(address),
            arity,
        );
        assert!(!ptr.is_null());
        MoltObject::from_ptr(ptr).bits()
    }

    fn owner_count(bits: u64) -> u32 {
        let ptr = obj_from_bits(bits).as_ptr().expect("heap object");
        unsafe { (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot() }
    }

    #[test]
    fn late_exit_roots_detach_before_release_without_a_second_execution_phase() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            while atexit_clear_runtime_roots(py) {}
            EXIT_CALLS.store(0, Ordering::Release);
            RELEASE_CALLS.store(0, Ordering::Release);
            RELEASE_SAW_DETACHED_ROOTS.store(false, Ordering::Release);
            let callback = test_callable(py, count_exit_callback as *const (), 1);
            let exit_once = test_callable(py, count_exit_once as *const (), 0);
            let observer = test_callable(py, observe_exit_owner_release as *const (), 1);
            let callback_base = owner_count(callback);
            let exit_once_base = owner_count(exit_once);
            LATE_CALLBACK.store(callback, Ordering::Release);

            // Run the actual one-time phase before introducing late owners.
            molt_atexit_register_attached_body(
                py,
                exit_once,
                MoltObject::none().bits(),
                MoltObject::none().bits(),
            );
            atexit_run_exitfuncs_teardown(py);
            assert_eq!(EXIT_CALLS.load(Ordering::Acquire), 1);
            assert_eq!(owner_count(exit_once), exit_once_base);

            let target_ptr = crate::object::builders::alloc_set_with_entries(py, &[]);
            assert!(!target_ptr.is_null());
            let target = MoltObject::from_ptr(target_ptr).bits();
            let weak = crate::builtins::weakref_type::molt_weakref_new_attached_body(
                py,
                crate::builtin_classes(py).reference_type,
                target,
                observer,
            );
            assert!(obj_from_bits(weak).as_ptr().is_some());
            let args_ptr = crate::alloc_tuple(py, &[target]);
            assert!(!args_ptr.is_null());
            let args = MoltObject::from_ptr(args_ptr).bits();
            molt_atexit_register_attached_body(py, callback, args, MoltObject::none().bits());
            assert!(!exception_pending(py));
            assert_eq!(owner_count(callback), callback_base + 1);
            dec_ref_bits(py, args);
            dec_ref_bits(py, target);
            assert_eq!(RELEASE_CALLS.load(Ordering::Acquire), 0);

            assert!(atexit_clear_runtime_roots(py));
            assert_eq!(RELEASE_CALLS.load(Ordering::Acquire), 1);
            assert!(RELEASE_SAW_DETACHED_ROOTS.load(Ordering::Acquire));
            assert!(
                obj_from_bits(crate::object::weakref::molt_weakref_get_attached_body(
                    py, weak
                ))
                .is_none()
            );
            assert_eq!(
                owner_count(callback),
                callback_base + 1,
                "only reentrant registration remains"
            );
            assert_eq!(
                EXIT_CALLS.load(Ordering::Acquire),
                1,
                "root release never executes exit functions"
            );

            assert!(atexit_clear_runtime_roots(py));
            assert_eq!(owner_count(callback), callback_base);
            assert!(!atexit_clear_runtime_roots(py));
            assert_eq!(EXIT_CALLS.load(Ordering::Acquire), 1);
            assert!(!exception_pending(py));
            LATE_CALLBACK.store(0, Ordering::Release);
            for bits in [weak, observer, callback, exit_once] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn callback_capacity_growth_is_geometric_and_checked() {
        let mut capacity = 0;
        let mut growths = 0;
        for len in 0..10_000 {
            if let Some(next) = growth_capacity_for_insert(len, capacity).expect("growth") {
                assert!(next > len);
                assert!(next >= MIN_EXIT_REGISTRY_CAPACITY);
                capacity = next;
                growths += 1;
            }
        }
        assert!(growths <= 12);
        assert!(capacity >= 10_000);
        assert_eq!(
            geometric_capacity(usize::MAX / 2 + 1, usize::MAX),
            Err(ExitRegistryError::CapacityExhausted)
        );
        assert_eq!(
            growth_capacity_for_insert(usize::MAX, usize::MAX),
            Err(ExitRegistryError::CapacityExhausted)
        );
    }

    #[test]
    fn unregister_count_semantics_are_target_versioned() {
        assert!(!unregister_compacts_for_target(12));
        assert!(!unregister_compacts_for_target(13));
        assert!(unregister_compacts_for_target(14));
    }
}
