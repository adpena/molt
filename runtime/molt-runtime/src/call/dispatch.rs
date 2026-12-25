use crate::BuiltinExc;
use crate::RuntimeName;
use crate::call::ExceptionBaselineGuard;
use crate::call::type_policy::{
    InitArgPolicy, resolved_callable_identity, resolved_constructor_init_policy,
};
use crate::call::{StaticmethodCallTarget, require_call_attr, resolve_staticmethod_call_target};
use crate::{
    MoltObject, PtrDropGuard, PyToken, TYPE_ID_BOUND_METHOD, TYPE_ID_FUNCTION,
    TYPE_ID_GENERIC_ALIAS, TYPE_ID_TYPE, TYPE_ID_WEAKREF, call_builtin_type_if_needed,
    call_function_obj_vec, class_attr_lookup_raw_mro, class_name_for_error, dec_ref_bits,
    exception_pending, generic_alias_origin_bits, molt_call_bind_attached_body, obj_from_bits,
    object_type_id, ptr_from_bits, raise_exception, raise_not_callable,
};

#[inline]
unsafe fn with_owned_callable<T>(
    _py: &PyToken<'_>,
    callable_bits: u64,
    invoke: impl FnOnce(u64) -> T,
) -> T {
    let result = invoke(callable_bits);
    dec_ref_bits(_py, callable_bits);
    result
}

unsafe fn call_type_via_bind(_py: &PyToken<'_>, call_bits: u64, args: &[u64]) -> u64 {
    unsafe {
        if !args.is_empty() {
            let call_obj = obj_from_bits(call_bits);
            let Some(call_ptr) = call_obj.as_ptr() else {
                return raise_not_callable(_py, call_obj);
            };
            if object_type_id(call_ptr) == TYPE_ID_TYPE {
                let new_name_bits = crate::NameId::DunderNew.bits(_py);
                let new_bits = match class_attr_lookup_raw_mro(_py, call_ptr, new_name_bits) {
                    Ok(value) => value,
                    Err(()) => return MoltObject::none().bits(),
                };
                let new_identity = resolved_callable_identity(new_bits);
                let init_name_bits = crate::NameId::DunderInit.bits(_py);
                let init_bits = match class_attr_lookup_raw_mro(_py, call_ptr, init_name_bits) {
                    Ok(value) => value,
                    Err(()) => return MoltObject::none().bits(),
                };
                if matches!(
                    resolved_constructor_init_policy(
                        new_identity,
                        resolved_callable_identity(init_bits)
                    ),
                    InitArgPolicy::RejectConstructorArgs
                ) {
                    if crate::object::class_storage::refuse_instantiation(_py, call_ptr) {
                        return MoltObject::none().bits();
                    }
                    let class_name = class_name_for_error(call_bits);
                    let msg = format!("{class_name}() takes no arguments");
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
            }
        }
        crate::call::bind::call_bind_borrowed(_py, call_bits, None, args, &[], &[])
    }
}

#[inline]
unsafe fn call_staticmethod_if_needed(
    py: &PyToken<'_>,
    call_bits: u64,
    invoke: impl FnOnce(u64) -> u64,
) -> Option<u64> {
    match unsafe { resolve_staticmethod_call_target(py, call_bits) } {
        StaticmethodCallTarget::NotStaticmethod => None,
        StaticmethodCallTarget::Owned(target) => Some(invoke(target.bits())),
        StaticmethodCallTarget::Raised => Some(MoltObject::none().bits()),
    }
}

pub(crate) fn molt_call_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: u64,
    builder_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            // The call consumes the builder on every path. Until binding takes
            // it, a failure releases it as the value stack of the failed call.
            let mut builder_owner = PtrDropGuard::new(_py, ptr_from_bits(builder_bits));
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            let name_obj = obj_from_bits(name_bits);
            let Some(name_ptr) = name_obj.as_ptr() else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "builtin name must be str",
                );
            };
            let name = {
                if object_type_id(name_ptr) != crate::TYPE_ID_STRING {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "builtin name must be str",
                    );
                }
                let len = crate::string_len(name_ptr);
                let bytes = std::slice::from_raw_parts(crate::string_bytes(name_ptr), len);
                std::str::from_utf8(bytes).unwrap_or("")
            };

            match crate::builtins::functions::lookup_builtin_name(_py, name) {
                Ok(Some(func_bits)) => {
                    builder_owner.release();
                    return bind_owned_callable(_py, func_bits, builder_bits);
                }
                Ok(None) => {}
                Err(()) => return MoltObject::none().bits(),
            }
            // CallBuiltin names the active public namespace. A miss cannot
            // acquire an intrinsic or retry against a different module cache.
            crate::builtins::exceptions::raise_name_error::<_>(_py, name)
        }
    })
}

unsafe fn bind_owned_callable(_py: &PyToken<'_>, callable_bits: u64, builder_bits: u64) -> u64 {
    let result = molt_call_bind_attached_body(_py, callable_bits, builder_bits);
    dec_ref_bits(_py, callable_bits);
    result
}

unsafe fn call_generic_alias_via_bind(_py: &PyToken<'_>, alias_ptr: *mut u8, args: &[u64]) -> u64 {
    unsafe {
        let origin_bits = generic_alias_origin_bits(alias_ptr);
        call_type_via_bind(_py, origin_bits, args)
    }
}

pub(crate) unsafe fn call_callable0(_py: &PyToken<'_>, call_bits: u64) -> u64 {
    unsafe {
        let _baseline_guard = ExceptionBaselineGuard::new();
        let call_obj = obj_from_bits(call_bits);
        let Some(call_ptr) = call_obj.as_ptr() else {
            return raise_not_callable(_py, call_obj);
        };
        if let Some(bits) = call_staticmethod_if_needed(_py, call_bits, |target_bits| {
            call_callable0(_py, target_bits)
        }) {
            return bits;
        }
        if let Some(bits) = call_builtin_type_if_needed(_py, call_bits, call_ptr, &[]) {
            return bits;
        }
        let kind = object_type_id(call_ptr);
        if kind == TYPE_ID_WEAKREF
            && !exception_pending(_py)
            && let Some(result) =
                crate::builtins::weakref_type::call_exact_no_args(_py, call_bits, call_ptr)
        {
            return result;
        }
        match kind {
            TYPE_ID_FUNCTION => call_function_obj_vec(_py, call_bits, &[]),
            TYPE_ID_BOUND_METHOD => call_type_via_bind(_py, call_bits, &[]),
            TYPE_ID_TYPE => call_type_via_bind(_py, call_bits, &[]),
            crate::TYPE_ID_FOREIGN => call_type_via_bind(_py, call_bits, &[]),
            TYPE_ID_GENERIC_ALIAS => call_generic_alias_via_bind(_py, call_ptr, &[]),
            _ => {
                let call_attr_bits = match require_call_attr(_py, call_ptr, call_obj) {
                    Ok(bits) => bits,
                    Err(result) => return result,
                };
                with_owned_callable(_py, call_attr_bits, |bits| call_callable0(_py, bits))
            }
        }
    }
}

pub(crate) unsafe fn call_callable1(_py: &PyToken<'_>, call_bits: u64, arg0_bits: u64) -> u64 {
    unsafe {
        let _baseline_guard = ExceptionBaselineGuard::new();
        let call_obj = obj_from_bits(call_bits);
        let Some(call_ptr) = call_obj.as_ptr() else {
            return raise_not_callable(_py, call_obj);
        };
        if let Some(bits) = call_staticmethod_if_needed(_py, call_bits, |target_bits| {
            call_callable1(_py, target_bits, arg0_bits)
        }) {
            return bits;
        }
        if let Some(bits) = call_builtin_type_if_needed(_py, call_bits, call_ptr, &[arg0_bits]) {
            return bits;
        }
        match object_type_id(call_ptr) {
            TYPE_ID_FUNCTION => call_function_obj_vec(_py, call_bits, &[arg0_bits]),
            TYPE_ID_BOUND_METHOD => call_type_via_bind(_py, call_bits, &[arg0_bits]),
            TYPE_ID_TYPE => call_type_via_bind(_py, call_bits, &[arg0_bits]),
            crate::TYPE_ID_FOREIGN => call_type_via_bind(_py, call_bits, &[arg0_bits]),
            TYPE_ID_GENERIC_ALIAS => call_generic_alias_via_bind(_py, call_ptr, &[arg0_bits]),
            _ => {
                let call_attr_bits = match require_call_attr(_py, call_ptr, call_obj) {
                    Ok(bits) => bits,
                    Err(result) => return result,
                };
                with_owned_callable(_py, call_attr_bits, |bits| {
                    call_callable1(_py, bits, arg0_bits)
                })
            }
        }
    }
}

pub(crate) unsafe fn call_callable2(
    _py: &PyToken<'_>,
    call_bits: u64,
    arg0_bits: u64,
    arg1_bits: u64,
) -> u64 {
    unsafe {
        let _baseline_guard = ExceptionBaselineGuard::new();
        let call_obj = obj_from_bits(call_bits);
        let Some(call_ptr) = call_obj.as_ptr() else {
            return raise_not_callable(_py, call_obj);
        };
        if let Some(bits) = call_staticmethod_if_needed(_py, call_bits, |target_bits| {
            call_callable2(_py, target_bits, arg0_bits, arg1_bits)
        }) {
            return bits;
        }
        if let Some(bits) =
            call_builtin_type_if_needed(_py, call_bits, call_ptr, &[arg0_bits, arg1_bits])
        {
            return bits;
        }
        match object_type_id(call_ptr) {
            TYPE_ID_FUNCTION => call_function_obj_vec(_py, call_bits, &[arg0_bits, arg1_bits]),
            TYPE_ID_BOUND_METHOD => call_type_via_bind(_py, call_bits, &[arg0_bits, arg1_bits]),
            TYPE_ID_TYPE => call_type_via_bind(_py, call_bits, &[arg0_bits, arg1_bits]),
            crate::TYPE_ID_FOREIGN => call_type_via_bind(_py, call_bits, &[arg0_bits, arg1_bits]),
            TYPE_ID_GENERIC_ALIAS => {
                call_generic_alias_via_bind(_py, call_ptr, &[arg0_bits, arg1_bits])
            }
            _ => {
                let call_attr_bits = match require_call_attr(_py, call_ptr, call_obj) {
                    Ok(bits) => bits,
                    Err(result) => return result,
                };
                with_owned_callable(_py, call_attr_bits, |bits| {
                    call_callable2(_py, bits, arg0_bits, arg1_bits)
                })
            }
        }
    }
}

pub(crate) unsafe fn call_callable3(
    _py: &PyToken<'_>,
    call_bits: u64,
    arg0_bits: u64,
    arg1_bits: u64,
    arg2_bits: u64,
) -> u64 {
    unsafe {
        let _baseline_guard = ExceptionBaselineGuard::new();
        let call_obj = obj_from_bits(call_bits);
        let Some(call_ptr) = call_obj.as_ptr() else {
            return raise_not_callable(_py, call_obj);
        };
        if let Some(bits) = call_staticmethod_if_needed(_py, call_bits, |target_bits| {
            call_callable3(_py, target_bits, arg0_bits, arg1_bits, arg2_bits)
        }) {
            return bits;
        }
        if let Some(bits) = call_builtin_type_if_needed(
            _py,
            call_bits,
            call_ptr,
            &[arg0_bits, arg1_bits, arg2_bits],
        ) {
            return bits;
        }
        match object_type_id(call_ptr) {
            TYPE_ID_FUNCTION => {
                call_function_obj_vec(_py, call_bits, &[arg0_bits, arg1_bits, arg2_bits])
            }
            TYPE_ID_BOUND_METHOD => {
                call_type_via_bind(_py, call_bits, &[arg0_bits, arg1_bits, arg2_bits])
            }
            TYPE_ID_TYPE => call_type_via_bind(_py, call_bits, &[arg0_bits, arg1_bits, arg2_bits]),
            crate::TYPE_ID_FOREIGN => {
                call_type_via_bind(_py, call_bits, &[arg0_bits, arg1_bits, arg2_bits])
            }
            TYPE_ID_GENERIC_ALIAS => {
                call_generic_alias_via_bind(_py, call_ptr, &[arg0_bits, arg1_bits, arg2_bits])
            }
            _ => {
                let call_attr_bits = match require_call_attr(_py, call_ptr, call_obj) {
                    Ok(bits) => bits,
                    Err(result) => return result,
                };
                with_owned_callable(_py, call_attr_bits, |bits| {
                    call_callable3(_py, bits, arg0_bits, arg1_bits, arg2_bits)
                })
            }
        }
    }
}

include!("../attached_exports_generated/call/dispatch.rs");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{molt_callargs_new_attached_body, molt_callargs_push_pos_attached_body};

    extern "C" fn len_trampoline(__context: u64, _closure: u64, argv: u64, argc: u64) -> i64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        assert_eq!(argc, 1);
        crate::molt_len_attached_body(__py, unsafe { *(argv as *const u64) }) as i64
    }
    fn object_ref_count(bits: u64) -> u32 {
        let ptr = obj_from_bits(bits)
            .as_ptr()
            .expect("cached builtin must be an object");
        unsafe { (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot() }
    }

    #[test]
    fn call_builtin_uses_published_namespace_and_releases_its_callable() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let _provider = crate::test_support::NativeProviderTestNamespace::new(py, "builtins");
            let name = crate::dynamic_attr_name_bits(py, b"len").unwrap();
            let callable = crate::builtins::functions::lookup_builtin_name(py, "len")
                .expect("operation succeeds")
                .unwrap();
            let baseline = object_ref_count(callable);
            let argument = MoltObject::from_ptr(crate::alloc_tuple(py, &[])).bits();
            let builder = molt_callargs_new_attached_body(py, 1, 0);
            unsafe { molt_callargs_push_pos_attached_body(py, builder, argument) };
            let result = molt_call_builtin_attached_body(py, name, builder);
            assert!(!exception_pending(py));
            assert_eq!(crate::to_i64(obj_from_bits(result)), Some(0));
            assert_eq!(object_ref_count(callable), baseline);
            for bits in [name, callable, argument, result] {
                crate::dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn call_builtin_consumes_its_builder_when_resolution_fails() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let unknown_ptr = crate::alloc_string(_py, b"__molt_unresolved_builtin_probe__");
            assert!(!unknown_ptr.is_null());
            let unknown_bits = MoltObject::from_ptr(unknown_ptr).bits();
            let arg_ptr = crate::alloc_string(_py, b"call_builtin argument");
            assert!(!arg_ptr.is_null());
            let arg_bits = MoltObject::from_ptr(arg_ptr).bits();
            let baseline = object_ref_count(arg_bits);
            // An unresolvable name and a non-string name both fail before any
            // callable exists; the consumed builder must still release its
            // argument rather than leak it with the builder.
            for name_bits in [unknown_bits, MoltObject::from_int(7).bits()] {
                let builder_bits = molt_callargs_new_attached_body(_py, 1, 0);
                assert!(!obj_from_bits(builder_bits).is_none());
                let pushed =
                    unsafe { molt_callargs_push_pos_attached_body(_py, builder_bits, arg_bits) };
                assert!(obj_from_bits(pushed).is_none());
                assert_eq!(object_ref_count(arg_bits), baseline + 1);

                let result_bits = molt_call_builtin_attached_body(_py, name_bits, builder_bits);
                assert!(obj_from_bits(result_bits).is_none());
                assert!(
                    exception_pending(_py),
                    "a failed builtin resolution must raise"
                );
                let _ = crate::molt_exception_clear_attached_body(_py);
                assert_eq!(
                    object_ref_count(arg_bits),
                    baseline,
                    "molt_call_builtin must consume its builder when resolution fails"
                );
            }
            crate::dec_ref_bits(_py, arg_bits);
            crate::dec_ref_bits(_py, unknown_bits);
        });
    }

    #[test]
    fn builtin_call_consumers_respect_captured_names_and_explicit_runtime_identity() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let _provider = crate::test_support::NativeProviderTestNamespace::new(py, "builtins");
            let canonical = crate::builtins::functions::lookup_builtin_name(py, "len")
                .expect("operation succeeds")
                .unwrap();
            let captured_ptr = crate::alloc_dict_with_pairs(py, &[]);
            let captured = MoltObject::from_ptr(captured_ptr).bits();
            let globals = MoltObject::from_ptr(crate::alloc_dict_with_pairs(py, &[])).bits();
            let argument = MoltObject::from_ptr(crate::alloc_tuple(py, &[])).bits();
            let public_name = crate::dynamic_attr_name_bits(py, b"len").unwrap();
            let custom_name = crate::dynamic_attr_name_bits(py, b"custom_builtin").unwrap();
            let runtime_name = crate::dynamic_attr_name_bits(py, b"molt_len").unwrap();
            unsafe {
                assert!(crate::dict_set_in_place(
                    py,
                    captured_ptr,
                    public_name,
                    canonical
                ));
                assert!(crate::dict_set_in_place(
                    py,
                    captured_ptr,
                    custom_name,
                    canonical
                ));
                assert!(crate::dict_set_in_place(
                    py,
                    captured_ptr,
                    runtime_name,
                    MoltObject::from_int(37).bits(),
                ));
            }
            crate::inc_ref_bits(py, globals);
            crate::inc_ref_bits(py, captured);
            crate::builtins::frames::frame_stack_push_owned(py, 0, globals, captured);
            for name in [public_name, custom_name] {
                let builder = molt_callargs_new_attached_body(py, 1, 0);
                unsafe {
                    molt_callargs_push_pos_attached_body(py, builder, argument);
                }
                let value = molt_call_builtin_attached_body(py, name, builder);
                assert!(!exception_pending(py));
                assert_eq!(crate::to_i64(obj_from_bits(value)), Some(0));
                crate::dec_ref_bits(py, value);
            }
            unsafe {
                crate::dict_del_in_place(py, captured_ptr, public_name)
                    .expect("operation succeeds");
            }
            let baseline = object_ref_count(argument);
            for name in [public_name, runtime_name] {
                // len is absent; molt_len is a present non-callable. Neither
                // case may select the builtin/intrinsic behind this namespace.
                let builder = molt_callargs_new_attached_body(py, 1, 0);
                unsafe {
                    molt_callargs_push_pos_attached_body(py, builder, argument);
                }
                let result = molt_call_builtin_attached_body(py, name, builder);
                assert!(exception_pending(py));
                let error = crate::builtins::exceptions::exception_last_bits_noinc(py).unwrap();
                let expected = if name == public_name {
                    crate::BuiltinExc::NameError
                } else {
                    crate::BuiltinExc::TypeError
                };
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py, error, expected
                ));
                crate::clear_exception(py);
                crate::dec_ref_bits(py, result);
                assert_eq!(object_ref_count(argument), baseline);
            }
            let missing = crate::molt_func_new_builtin_named_attached_body(
                py,
                public_name,
                fn_key!(molt_len),
                crate::provenance::abi::expose_function_address(fn_ref!(molt_len).target),
                0,
                1,
            );
            assert!(exception_pending(py));
            let error = crate::builtins::exceptions::exception_last_bits_noinc(py).unwrap();
            assert!(crate::builtins::exceptions::exception_matches_kind(
                py,
                error,
                crate::BuiltinExc::NameError
            ));
            crate::clear_exception(py);
            crate::dec_ref_bits(py, missing);
            // The constructor's canonical runtime symbol is declarative and
            // must not read the same-spelled active public binding (37).
            let intrinsic = crate::molt_func_new_builtin_named_attached_body(
                py,
                runtime_name,
                fn_key!(molt_len),
                crate::provenance::abi::expose_function_address(fn_ref!(molt_len).target),
                crate::provenance::abi::expose_function_address(len_trampoline as *const ()),
                1,
            );
            assert!(!exception_pending(py));
            assert_ne!(intrinsic, MoltObject::from_int(37).bits());
            let result = unsafe { call_callable1(py, intrinsic, argument) };
            assert_eq!(crate::to_i64(obj_from_bits(result)), Some(0));
            assert!(!exception_pending(py));
            crate::builtins::frames::frame_stack_pop(py);
            for bits in [
                canonical,
                captured,
                globals,
                argument,
                public_name,
                custom_name,
                runtime_name,
                intrinsic,
                result,
            ] {
                crate::dec_ref_bits(py, bits);
            }
        });
    }
}
