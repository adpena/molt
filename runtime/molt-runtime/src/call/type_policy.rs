use crate::RuntimeName;
use crate::TypeNameForm;
use crate::builtins::functions::CallableIdentity;
use crate::builtins::type_names::class_type_name;
use crate::object::class_storage::ClassConstructor;
use crate::{
    PyToken, TYPE_ID_BOUND_METHOD, TYPE_ID_FUNCTION, bound_method_func_bits,
    class_attr_lookup_raw_mro, obj_from_bits, object_type_id,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InitArgPolicy {
    ForwardArgs,
    RejectConstructorArgs,
    SkipObjectInit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ObjectConstructorCall {
    New,
    Init,
}

/// Read the identity while its namespace still lends the callable. The
/// identity can outlive a subsequent callback and never owns a Python value.
#[inline]
pub(crate) unsafe fn resolved_callable_identity(bits: Option<u64>) -> Option<CallableIdentity> {
    unsafe {
        let mut function = obj_from_bits(bits?).as_ptr()?;
        if object_type_id(function) == TYPE_ID_BOUND_METHOD {
            function = obj_from_bits(bound_method_func_bits(function)).as_ptr()?;
        }
        (object_type_id(function) == TYPE_ID_FUNCTION)
            .then(|| CallableIdentity::of_function(function))
    }
}

#[inline]
pub(crate) unsafe fn callable_matches_runtime_symbol(
    bits: Option<u64>,
    symbol_fn_ptr: u64,
) -> bool {
    unsafe { resolved_callable_identity(bits).is_some_and(|identity| identity.is(symbol_fn_ptr)) }
}

/// CPython's `object_new` and `object_init` refusal of extra arguments: None
/// when the other half of the construction reads them.
///
/// The rule is asymmetric. The inherited `object` half may ignore arguments only
/// when the other half is custom and `object`'s own half is not. Generic builtin
/// binding must not truncate arguments outside this policy.
pub(crate) unsafe fn object_constructor_refusal(
    py: &PyToken<'_>,
    class_bits: u64,
    call: ObjectConstructorCall,
) -> Result<Option<String>, ()> {
    unsafe {
        let class = obj_from_bits(class_bits)
            .as_ptr()
            .filter(|&class| object_type_id(class) == crate::TYPE_ID_TYPE);
        let (object_new, object_init) = match class {
            Some(class) => {
                let new = ClassConstructor::sealed(py, class)?;
                let init =
                    class_attr_lookup_raw_mro(py, class, crate::NameId::DunderInit.bits(py))?;
                (
                    new == ClassConstructor::Object,
                    callable_matches_runtime_symbol(init, fn_key!(molt_object_init)),
                )
            }
            None => (false, false),
        };
        let name = || class_type_name(py, TypeNameForm::TpName200, class_bits);
        Ok(match call {
            ObjectConstructorCall::New if !object_new => Some(
                "object.__new__() takes exactly one argument (the type to instantiate)".to_string(),
            ),
            ObjectConstructorCall::New => {
                object_init.then(|| format!("{}() takes no arguments", name()))
            }
            ObjectConstructorCall::Init if !object_init => Some(
                "object.__init__() takes exactly one argument (the instance to initialize)"
                    .to_string(),
            ),
            ObjectConstructorCall::Init => object_new.then(|| {
                format!(
                    "{}.__init__() takes exactly one argument (the instance to initialize)",
                    name()
                )
            }),
        })
    }
}

#[inline]
pub(crate) fn resolved_constructor_init_policy(
    new: ClassConstructor,
    init: Option<CallableIdentity>,
) -> InitArgPolicy {
    if !init.is_some_and(|identity| identity.is(fn_key!(molt_object_init))) {
        InitArgPolicy::ForwardArgs
    } else if new == ClassConstructor::Object {
        // Both slots are inherited from object.
        InitArgPolicy::RejectConstructorArgs
    } else {
        // Another __new__ consumes the constructor arguments.
        InitArgPolicy::SkipObjectInit
    }
}

#[cfg(test)]
mod tests {
    use super::resolved_callable_identity;
    use super::{
        InitArgPolicy, ObjectConstructorCall, callable_matches_runtime_symbol,
        object_constructor_refusal, resolved_constructor_init_policy,
    };
    use crate::builtins::methods::{object_method_bits, type_method_bits};
    use crate::object::class_storage::ClassConstructor;
    use crate::{MoltObject, dec_ref_bits, obj_from_bits};

    extern "C" fn custom_new_policy_probe(__context: u64, _cls_bits: u64) -> i64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        0
    }

    extern "C" fn custom_init_policy_probe(__context: u64, _self_bits: u64) -> i64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        0
    }

    unsafe fn empty_policy_type(_py: &crate::PyToken<'_>, name: &[u8]) -> u64 {
        unsafe {
            let name_ptr = crate::alloc_string(_py, name);
            let namespace_ptr = crate::alloc_dict_with_pairs(_py, &[]);
            let bases_ptr = crate::alloc_tuple(_py, &[]);
            assert!(!name_ptr.is_null() && !namespace_ptr.is_null() && !bases_ptr.is_null());
            let class_bits = crate::molt_type_new_attached_body(
                _py,
                crate::builtin_classes(_py).type_obj,
                MoltObject::from_ptr(name_ptr).bits(),
                MoltObject::from_ptr(bases_ptr).bits(),
                MoltObject::from_ptr(namespace_ptr).bits(),
                MoltObject::none().bits(),
            );
            for ptr in [name_ptr, namespace_ptr, bases_ptr] {
                dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
            }
            assert!(!crate::exception_pending(_py));
            assert_eq!(
                crate::object_type_id(obj_from_bits(class_bits).as_ptr().unwrap()),
                crate::TYPE_ID_TYPE
            );
            class_bits
        }
    }

    fn install_policy_method(
        _py: &crate::PyToken<'_>,
        class_bits: u64,
        name: &[u8],
        function: *const (),
    ) {
        let function_ptr = crate::builtins::functions::alloc_runtime_function_obj(
            _py,
            crate::test_callable_ref(function),
            1,
        );
        assert!(!function_ptr.is_null());
        let function_bits = MoltObject::from_ptr(function_ptr).bits();
        let name_bits = crate::dynamic_attr_name_bits(_py, name).unwrap();
        crate::molt_set_attr_name_attached_body(_py, class_bits, name_bits, function_bits);
        assert!(!crate::exception_pending(_py));
        dec_ref_bits(_py, name_bits);
        dec_ref_bits(_py, function_bits);
    }

    #[test]
    fn object_builtin_methods_match_runtime_symbols() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let new_bits =
                object_method_bits(_py, crate::NameId::DunderNew).expect("lookup succeeds");
            let init_bits =
                object_method_bits(_py, crate::NameId::DunderInit).expect("lookup succeeds");
            assert!(unsafe {
                callable_matches_runtime_symbol(new_bits, fn_key!(molt_object_new_bound))
            });
            assert!(unsafe {
                callable_matches_runtime_symbol(init_bits, fn_key!(molt_object_init))
            });
        });
    }

    #[test]
    fn type_call_matches_runtime_symbol() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let call_bits =
                type_method_bits(_py, crate::NameId::DunderCall).expect("lookup succeeds");
            assert!(unsafe { callable_matches_runtime_symbol(call_bits, fn_key!(molt_type_call)) });
        });
    }

    #[test]
    fn exception_builtin_methods_match_runtime_symbols() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let new_bits = crate::builtins::types::native_constructors::constructor_bits(
                _py,
                crate::builtin_classes(_py).base_exception,
            );
            let init_bits =
                crate::builtins::exceptions::exception_method_bits(_py, crate::NameId::DunderInit)
                    .expect("method lookup succeeds");
            assert!(unsafe { callable_matches_runtime_symbol(new_bits, fn_key!(exception_new)) });
            assert!(unsafe {
                callable_matches_runtime_symbol(init_bits, fn_key!(molt_exception_init_owned))
            });
        });
    }

    #[test]
    fn constructor_policy_rejects_args_for_default_object_constructor() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let init_bits =
                object_method_bits(_py, crate::NameId::DunderInit).expect("lookup succeeds");
            assert_eq!(
                unsafe {
                    resolved_constructor_init_policy(
                        ClassConstructor::Object,
                        resolved_callable_identity(init_bits),
                    )
                },
                InitArgPolicy::RejectConstructorArgs
            );
        });
    }

    #[test]
    fn constructor_policy_skips_object_init_for_custom_new() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let init_bits =
                object_method_bits(_py, crate::NameId::DunderInit).expect("lookup succeeds");
            assert_eq!(
                unsafe {
                    resolved_constructor_init_policy(
                        ClassConstructor::Python,
                        resolved_callable_identity(init_bits),
                    )
                },
                InitArgPolicy::SkipObjectInit
            );
        });
    }

    #[test]
    fn constructor_policy_forwards_args_to_custom_init_even_with_custom_new() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let init_ptr = crate::builtins::functions::alloc_runtime_function_obj(
                _py,
                test_fn_ref!(custom_init_policy_probe),
                1,
            );
            assert!(!init_ptr.is_null());
            let init_bits = MoltObject::from_ptr(init_ptr).bits();
            let init_identity = unsafe { resolved_callable_identity(Some(init_bits)) };
            // A later slot lookup can retire the callable. This decision uses
            // only the identity sampled at the original lookup.
            dec_ref_bits(_py, init_bits);
            assert_eq!(
                resolved_constructor_init_policy(ClassConstructor::Python, init_identity),
                InitArgPolicy::ForwardArgs
            );
        });
    }

    #[test]
    fn object_constructor_extra_args_follow_complementary_override_policy() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let neither = empty_policy_type(_py, b"PolicyNeither");
                let init_only = empty_policy_type(_py, b"PolicyInitOnly");
                let new_only = empty_policy_type(_py, b"PolicyNewOnly");
                let both = empty_policy_type(_py, b"PolicyBoth");

                install_policy_method(
                    _py,
                    init_only,
                    b"__init__",
                    custom_init_policy_probe as *const (),
                );
                install_policy_method(
                    _py,
                    new_only,
                    b"__new__",
                    custom_new_policy_probe as *const (),
                );
                install_policy_method(_py, both, b"__new__", custom_new_policy_probe as *const ());
                install_policy_method(
                    _py,
                    both,
                    b"__init__",
                    custom_init_policy_probe as *const (),
                );

                let allowed = |class_bits, call| {
                    object_constructor_refusal(_py, class_bits, call)
                        .expect("constructor policy lookup succeeds")
                        .is_none()
                };
                assert!(!allowed(neither, ObjectConstructorCall::New));
                assert!(!allowed(neither, ObjectConstructorCall::Init));
                assert!(allowed(init_only, ObjectConstructorCall::New));
                assert!(!allowed(init_only, ObjectConstructorCall::Init));
                assert!(!allowed(new_only, ObjectConstructorCall::New));
                assert!(allowed(new_only, ObjectConstructorCall::Init));
                assert!(!allowed(both, ObjectConstructorCall::New));
                assert!(!allowed(both, ObjectConstructorCall::Init));
                assert!(!allowed(
                    MoltObject::none().bits(),
                    ObjectConstructorCall::New
                ));

                for class_bits in [neither, init_only, new_only, both] {
                    dec_ref_bits(_py, class_bits);
                }
            }
        });
    }
}
