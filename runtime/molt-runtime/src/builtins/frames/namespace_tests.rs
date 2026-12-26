//! Namespace custody is independent of call shape, source names and suspension.
use super::locals_proxy::molt_frame_f_locals_get_attached_body;
use super::*;
use crate::BuiltinExc;
use crate::RuntimeName;
use crate::dict_set_in_place;
use crate::object::layout::{
    code_set_frame_slot_id, function_builtins_bits, function_globals_bits, function_set_code_bits,
    function_set_globals_bits,
};

fn dict(py: &PyToken<'_>) -> u64 {
    let ptr = alloc_dict_with_pairs(py, &[]);
    assert!(!ptr.is_null());
    MoltObject::from_ptr(ptr).bits()
}

fn refs(bits: u64) -> u32 {
    unsafe {
        (*crate::header_from_obj_ptr(obj_from_bits(bits).as_ptr().unwrap())).ref_count_snapshot()
    }
}

fn bind_code_target(py: &PyToken<'_>, code: u64, target: u64) {
    let function = crate::object::builders::alloc_test_compiled_function_obj(py, target, 0);
    assert!(!function.is_null());
    assert!(unsafe { function_set_code_bits(py, function, code) });
    dec_ref_bits(py, MoltObject::from_ptr(function).bits());
}

#[test]
fn class_frame_keeps_its_mapping_and_pre_base_builtins_without_function_bindings() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, outer_code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let (_, class_code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::ClassBody);
        let globals = dict(py);
        let original = dict(py);
        let replacement = dict(py);
        let namespace = dict(py);
        let key = crate::NameId::DunderBuiltins.bits(py);
        let globals_ptr = obj_from_bits(globals).as_ptr().unwrap();
        unsafe {
            assert!(dict_set_in_place(py, globals_ptr, key, original));
        }
        let slot = crate::test_support::publish_test_code_slot(py, outer_code, globals);
        crate::builtins::frames::compiled_entry::enter(py, slot);
        let captured = molt_class_body_builtins_attached_body(py, globals);
        unsafe {
            assert!(dict_set_in_place(py, globals_ptr, key, replacement));
        }
        crate::test_support::publish_test_code_slot(py, class_code, globals);
        crate::molt_class_frame_enter_attached_body(py, class_code, globals, captured);
        assert!(!exception_pending(py));
        assert_eq!(frame_stack_active_builtins_bits(), original);
        assert_eq!(frame_stack_active_globals_bits(), globals);
        let entry = crate::builtins::frames::frame_stack_top_entry().unwrap();
        assert!(!entry.bindings.has_python_bindings());
        assert_eq!(entry.bindings.payload_bits, 0);
        // A reflected elided mapping must refuse the observation, rather than
        // exposing the enclosing function or module namespace.
        let frame = molt_getframe_attached_body(py, MoltObject::from_int(0).bits());
        assert!(!exception_pending(py));
        let unavailable =
            molt_frame_f_locals_get_attached_body(py, MoltObject::none().bits(), frame);
        assert!(obj_from_bits(unavailable).is_none());
        let error = crate::molt_exception_last_pending_attached_body(py);
        assert!(crate::builtins::exceptions::exception_matches_kind(
            py,
            error,
            BuiltinExc::TypeError
        ));
        crate::molt_exception_clear_attached_body(py);
        dec_ref_bits(py, error);
        dec_ref_bits(py, unavailable);
        molt_frame_class_locals_set_attached_body(py, namespace);
        let now_available =
            molt_frame_f_locals_get_attached_body(py, MoltObject::none().bits(), frame);
        assert_eq!(now_available, namespace);
        dec_ref_bits(py, now_available);
        dec_ref_bits(py, frame);
        let observed = molt_locals_builtin_attached_body(py);
        assert_eq!(observed, namespace);
        assert_eq!(
            unsafe { dict_get_in_place(py, obj_from_bits(namespace).as_ptr().unwrap(), key) },
            Ok(None)
        );
        assert_eq!(
            unsafe {
                crate::object::layout::code_flags(obj_from_bits(class_code).as_ptr().unwrap())
            } & 3,
            0
        );
        crate::molt_class_frame_exit_attached_body(py, class_code);
        assert_eq!(frame_stack_active_builtins_bits(), original);
        crate::builtins::frames::compiled_entry::exit(py);
        for bits in [
            observed,
            captured,
            namespace,
            replacement,
            original,
            globals,
            class_code,
            outer_code,
        ] {
            dec_ref_bits(py, bits);
        }
        assert!(!exception_pending(py));
    });
}

#[test]
fn locals_identity_and_snapshot_contents_follow_runtime_target_version() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let state = crate::runtime_state(py);
        let saved_version = *state.sys_version_info.lock().unwrap();
        for minor in [12, 13, 14, 15] {
            *state.sys_version_info.lock().unwrap() =
                Some(molt_obj_model::python_version::PythonVersionInfo {
                    major: 3,
                    minor,
                    micro: 0,
                    releaselevel: molt_obj_model::python_version::PythonReleaseLevel::Final,
                    serial: 0,
                });
            for module in [false, true] {
                use crate::object::layout::CodeScopeKind;
                let (scope, name) = if module {
                    (CodeScopeKind::Module, b"<module>".as_slice())
                } else {
                    (CodeScopeKind::Function, b"optimized".as_slice())
                };
                let name = MoltObject::from_ptr(crate::alloc_string(py, name)).bits();
                let empty = MoltObject::from_ptr(crate::alloc_tuple(py, &[])).bits();
                let key = MoltObject::from_ptr(crate::alloc_string(py, b"value")).bits();
                let varnames = MoltObject::from_ptr(crate::alloc_tuple(
                    py,
                    if module {
                        &[]
                    } else {
                        std::slice::from_ref(&key)
                    },
                ))
                .bits();
                let code = MoltObject::from_ptr(crate::alloc_code_obj(
                    py,
                    scope,
                    name,
                    name,
                    1,
                    MoltObject::none().bits(),
                    varnames,
                    empty,
                    0,
                    0,
                    0,
                ))
                .bits();
                let namespace = dict(py);
                let namespace_ptr = obj_from_bits(namespace).as_ptr().unwrap();
                // A real module entry captures an admitted builtins namespace.
                // This test publishes its own empty namespace, independent of
                // any interpreter state another runtime test left behind.
                let builtins_key =
                    MoltObject::from_ptr(crate::alloc_string(py, b"__builtins__")).bits();
                let builtins = dict(py);
                unsafe {
                    assert!(dict_set_in_place(py, namespace_ptr, builtins_key, builtins));
                }
                unsafe {
                    assert!(dict_set_in_place(
                        py,
                        namespace_ptr,
                        key,
                        MoltObject::from_int(if module { 1 } else { 90 }).bits(),
                    ))
                };
                let slot = crate::test_support::publish_test_code_slot(py, code, namespace);
                crate::builtins::frames::compiled_entry::enter(py, slot);
                assert!(!crate::exception_pending(py));
                let homes = if module {
                    molt_frame_locals_set_attached_body(py, namespace);
                    std::ptr::null_mut()
                } else {
                    // An optimized activation's bindings are its compiled
                    // homes, not a dictionary injected as module locals.
                    let homes = crate::provenance::abi::mut_ptr::<u64>(
                        crate::builtins::frames::compiled_entry::homes(),
                    )
                    .expect("frame homes address fits the target");
                    assert!(!homes.is_null());
                    unsafe {
                        *homes = molt_codegen_abi::FrameHomeKind::Plain.code() as u64;
                        *homes.add(1) = MoltObject::from_int(1).bits();
                    }
                    homes
                };
                let first = molt_locals_builtin_attached_body(py);
                if module {
                    unsafe {
                        assert!(dict_set_in_place(
                            py,
                            namespace_ptr,
                            key,
                            MoltObject::from_int(2).bits()
                        ))
                    };
                } else {
                    // Replacing an immediate int needs no reference release.
                    unsafe { *homes.add(1) = MoltObject::from_int(2).bits() };
                }
                let second = molt_locals_builtin_attached_body(py);
                let aliases = module || minor == 12;
                assert_eq!(first == namespace, module, "3.{minor}, module={module}");
                assert_eq!(first == second, aliases, "3.{minor}, module={module}");
                unsafe {
                    assert_eq!(
                        crate::dict_get_in_place(py, obj_from_bits(first).as_ptr().unwrap(), key)
                            .expect("dictionary lookup succeeds"),
                        Some(MoltObject::from_int(if aliases { 2 } else { 1 }).bits())
                    );
                    assert_eq!(
                        crate::dict_get_in_place(py, obj_from_bits(second).as_ptr().unwrap(), key)
                            .expect("dictionary lookup succeeds"),
                        Some(MoltObject::from_int(2).bits())
                    );
                    assert_eq!(
                        crate::dict_get_in_place(py, namespace_ptr, key)
                            .expect("dictionary lookup succeeds"),
                        Some(MoltObject::from_int(if module { 2 } else { 90 }).bits()),
                        "optimized locals must not replace the globals namespace",
                    );
                }
                assert!(!crate::exception_pending(py));
                crate::builtins::frames::compiled_entry::exit(py);
                for bits in [
                    first,
                    second,
                    key,
                    namespace,
                    code,
                    varnames,
                    empty,
                    name,
                    builtins_key,
                    builtins,
                ] {
                    dec_ref_bits(py, bits);
                }
            }
        }
        *state.sys_version_info.lock().unwrap() = saved_version;
    });
}

#[test]
fn module_entry_prepares_builtins_once_without_changing_captured_or_explicit_values() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let namespace = dict(py);
        let namespace_ptr = obj_from_bits(namespace).as_ptr().unwrap();
        let captured = dict(py);
        let replacement = dict(py);
        let module_name = MoltObject::from_ptr(crate::alloc_string(py, b"frame_builtins")).bits();
        let module =
            MoltObject::from_ptr(crate::object::builders::alloc_module_obj(py, module_name)).bits();
        let key = MoltObject::from_ptr(crate::alloc_string(py, b"__builtins__")).bits();
        for bits in [namespace, captured] {
            inc_ref_bits(py, bits);
        }
        frame_stack_push_owned(py, 0, namespace, captured);
        let get = || unsafe { crate::dict_get_in_place(py, namespace_ptr, key) }.unwrap();
        assert_eq!(get(), None);
        assert_eq!(
            molt_frame_locals_set_attached_body(py, namespace),
            MoltObject::from_bool(true).bits()
        );
        assert_eq!(get(), Some(captured));
        assert_eq!(frame_stack_active_builtins_bits(), captured);
        assert_eq!(refs(captured), 3); // caller, frame, module dictionary
        molt_frame_locals_set_attached_body(py, namespace);
        assert_eq!(
            refs(captured),
            3,
            "repeated publication retains no extra edge"
        );

        for explicit in [MoltObject::none().bits(), replacement, module, namespace] {
            unsafe { assert!(dict_set_in_place(py, namespace_ptr, key, explicit)) };
            molt_frame_locals_set_attached_body(py, namespace);
            assert_eq!(
                get(),
                Some(explicit),
                "present entries are never normalized or replaced"
            );
            assert_eq!(frame_stack_active_builtins_bits(), captured);
        }
        assert!(unsafe { crate::dict_del_in_place(py, namespace_ptr, key) }.unwrap());
        assert_eq!(get(), None);
        assert_eq!(frame_effective_builtins_bits(py, namespace), Ok(captured));
        assert_eq!(
            get(),
            None,
            "ordinary capture must not restore a deleted key"
        );
        frame_stack_pop(py);

        // A new execution prepares a missing key again, as reload/runpy do.
        for bits in [namespace, captured] {
            inc_ref_bits(py, bits);
        }
        frame_stack_push_owned(py, 0, namespace, captured);
        molt_frame_locals_set_attached_body(py, namespace);
        assert_eq!(get(), Some(captured));
        assert!(!crate::exception_pending(py));
        frame_stack_pop(py);
        for bits in [namespace, captured, replacement, module, module_name, key] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn module_entry_cannot_publish_an_unset_builtins_sentinel() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let namespace = dict(py);
        let key = MoltObject::from_ptr(crate::alloc_string(py, b"__builtins__")).bits();
        inc_ref_bits(py, namespace);
        frame_stack_push_owned(py, 0, namespace, 0);
        assert!(obj_from_bits(molt_frame_locals_set_attached_body(py, namespace)).is_none());
        assert!(crate::exception_pending(py));
        assert_eq!(
            crate::builtins::frames::frame_stack_top_entry()
                .unwrap()
                .locals_bits,
            0
        );
        assert_eq!(
            unsafe {
                crate::dict_get_in_place(py, obj_from_bits(namespace).as_ptr().unwrap(), key)
            }
            .unwrap(),
            None
        );
        crate::clear_exception(py);
        frame_stack_pop(py);
        dec_ref_bits(py, key);
        dec_ref_bits(py, namespace);
    });
}

fn dict_subclass_instance(py: &PyToken<'_>) -> (u64, u64) {
    let name = MoltObject::from_ptr(crate::alloc_string(py, b"FrameGlobalsDict")).bits();
    let namespace = MoltObject::from_ptr(crate::alloc_dict_with_pairs(py, &[])).bits();
    let bases = MoltObject::from_ptr(crate::alloc_tuple(py, &[builtin_classes(py).dict])).bits();
    let class = crate::builtins::types::molt_type_new_attached_body(
        py,
        builtin_classes(py).type_obj,
        name,
        bases,
        namespace,
        MoltObject::none().bits(),
    );
    assert!(!crate::exception_pending(py));
    let class_ptr = obj_from_bits(class).as_ptr().expect("dict subclass");
    let instance = unsafe { crate::alloc_instance_for_class(py, class_ptr) };
    let instance_ptr = obj_from_bits(instance)
        .as_ptr()
        .expect("dict subclass instance");
    assert_eq!(
        unsafe { object_type_id(instance_ptr) },
        crate::TYPE_ID_OBJECT
    );
    assert_eq!(unsafe { crate::object_class_bits(instance_ptr) }, class);
    for bits in [bases, namespace, name] {
        dec_ref_bits(py, bits);
    }
    (instance, class)
}

extern "C" fn builtins_mapping_error(__context: u64, _self: u64, _key: u64) -> u64 {
    assert_eq!(
        __context,
        crate::state::molt_attached_context(),
        "Python callback context identity"
    );
    let __py = unsafe { crate::PyToken::from_attached_context(__context) };

    {
        let py = __py;
        raise_exception::<u64>(py, BuiltinExc::ValueError, "custom builtins lookup failed")
    }
}

fn error_mapping_instance(py: &PyToken<'_>) -> (u64, u64, u64) {
    let function = crate::builtins::functions::alloc_runtime_function_obj(
        py,
        test_fn_ref!(builtins_mapping_error),
        2,
    );
    assert!(!function.is_null());
    let function = MoltObject::from_ptr(function).bits();
    let name = MoltObject::from_ptr(crate::alloc_string(py, b"BuiltinsMapping")).bits();
    let getitem = MoltObject::from_ptr(crate::alloc_string(py, b"__getitem__")).bits();
    let namespace =
        MoltObject::from_ptr(crate::alloc_dict_with_pairs(py, &[getitem, function])).bits();
    let bases = MoltObject::from_ptr(crate::alloc_tuple(py, &[builtin_classes(py).object])).bits();
    let class = crate::builtins::types::molt_type_new_attached_body(
        py,
        builtin_classes(py).type_obj,
        name,
        bases,
        namespace,
        MoltObject::none().bits(),
    );
    assert!(!crate::exception_pending(py));
    let class_ptr = obj_from_bits(class).as_ptr().expect("mapping class");
    let instance = unsafe { crate::alloc_instance_for_class(py, class_ptr) };
    for bits in [bases, namespace, getitem, name] {
        dec_ref_bits(py, bits);
    }
    (instance, class, function)
}

fn clear_expected_exception(py: &PyToken<'_>, name: crate::BuiltinExc) {
    assert!(crate::exception_pending(py));
    let exception = crate::molt_exception_last_pending_attached_body(py);
    assert!(crate::builtins::exceptions::exception_matches_kind(
        py, exception, name
    ));
    crate::clear_exception(py);
    dec_ref_bits(py, exception);
}

#[test]
fn compiled_slots_hold_atomic_owned_pairs_and_release_after_detachment() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, first_code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let (_, second_code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let first_globals = dict(py);
        let second_globals = dict(py);
        let slot = CompiledCodeSlot::default();
        slot.replace(
            py,
            CodeNamespace {
                code_bits: first_code,
                globals_bits: first_globals,
            },
        );
        let acquired = slot.acquire(py);
        slot.replace(
            py,
            CodeNamespace {
                code_bits: second_code,
                globals_bits: second_globals,
            },
        );
        assert_eq!(
            [acquired.code_bits, acquired.globals_bits],
            [first_code, first_globals]
        );
        assert_eq!(refs(first_globals), 2);
        acquired.release(py);
        assert_eq!(refs(first_globals), 1);
        let detached = slot.take(py);
        assert_eq!(slot.acquire(py).code_bits, 0);
        detached.release(py);
        for bits in [first_code, second_code, first_globals, second_globals] {
            assert_eq!(refs(bits), 1);
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn invocation_handoff_is_keyed_nested_single_use_and_restored_when_unconsumed() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (first_ptr, first_code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let (second_ptr, second_code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        unsafe {
            code_set_frame_slot_id(first_ptr, 0);
            code_set_frame_slot_id(second_ptr, 1);
        }
        let first = dict(py);
        let second = dict(py);
        let first_fn = super::tests::alloc_invoked_function(py, first_code, 101, first);
        let second_fn = super::tests::alloc_invoked_function(py, second_code, 102, second);
        let second_builtins = unsafe { function_builtins_bits(second_fn) };
        let pending = || crate::state::execution_tls().pending_invocation.get();
        let outer = FrameInvocationGuard::for_function(py, first_fn);
        assert!(matches!(take_invocation_namespace(py, 1), Ok(None)));
        {
            let inner = FrameInvocationGuard::for_function(py, second_fn);
            assert!(acquire_pending_invocation_context(py, 101).is_none());
            let captured = acquire_pending_invocation_context(py, 102).unwrap();
            assert_eq!(captured.bits(), [second, second_builtins, second_code]);
            assert_eq!(refs(second), 3, "caller, function and capture");
            drop(captured);
            assert!(matches!(take_invocation_namespace(py, 0), Ok(None)));
            let namespace = take_invocation_namespace(py, 1).unwrap().unwrap();
            assert_eq!(namespace.bits(), [second, second_builtins, second_code]);
            drop(namespace);
            assert!(matches!(take_invocation_namespace(py, 1), Ok(None)));
            assert!(acquire_pending_invocation_context(py, 102).is_none());
            drop(inner);
        }
        // The inner call's return restores the outer handoff, untaken.
        assert_eq!(pending(), MoltObject::from_ptr(first_fn).bits());
        let namespace = take_invocation_namespace(py, 0).unwrap().unwrap();
        let [globals, _, code] = namespace.bits();
        assert!(
            matches!(take_invocation_namespace(py, 0), Ok(None)),
            "a recursive symbol entry cannot consume twice"
        );
        assert_eq!([globals, code], [first, first_code]);
        drop(namespace);
        drop(outer);
        assert_eq!(pending(), 0);
        // A handoff is borrowed: only the callers and the functions own edges.
        for function in [first_fn, second_fn] {
            dec_ref_bits(py, MoltObject::from_ptr(function).bits());
        }
        for bits in [first_code, second_code, first, second] {
            assert_eq!(refs(bits), 1);
            dec_ref_bits(py, bits);
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
extern "C" fn namespace_probe(__context: u64) -> u64 {
    assert_eq!(
        __context,
        crate::state::molt_attached_context(),
        "Python callback context identity"
    );
    let __py = unsafe { crate::PyToken::from_attached_context(__context) };

    {
        let py = __py;
        crate::builtins::frames::compiled_entry::enter(py, 0);
        assert_eq!(
            crate::builtins::frames::records::depth(),
            1,
            "dispatch must not create a frame"
        );
        let globals = super::molt_globals_builtin_attached_body(py);
        crate::builtins::frames::compiled_entry::exit(py);
        assert!(!crate::exception_pending(py));
        globals
    }
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn object_and_typed_invocation_share_one_frame_and_preserve_rebound_namespace() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let lexical = dict(py);
        let rebound = dict(py);
        crate::molt_code_slot_set_attached_body(py, 0, code, lexical);
        let address = namespace_probe as *const () as usize as u64;
        let function = crate::object::builders::alloc_test_compiled_function_obj(py, address, 0);
        unsafe {
            assert!(function_set_code_bits(py, function, code));
            function_set_globals_bits(py, function, rebound).expect("globals publication succeeds");
        }
        let callable = MoltObject::from_ptr(function).bits();
        for dispatch in 0..4 {
            let result = match dispatch {
                0 => crate::molt_call_func_fast0_attached_body(py, callable),
                1 => unsafe { crate::call::function::call_function_obj0(py, callable) },
                2 => unsafe {
                    crate::molt_guarded_call_obj_attached_body(
                        py,
                        address,
                        std::ptr::null(),
                        0,
                        callable,
                    )
                },
                _ => {
                    // A compiled direct call: the caller hands the callee over
                    // through the thread record around the entry call.
                    let invocation = FrameInvocationGuard::for_callable(py, callable);
                    let result = namespace_probe(py.attached_context());
                    drop(invocation);
                    result
                }
            };
            assert_eq!(result, rebound, "dispatch {dispatch}");
            dec_ref_bits(py, result);
        }
        let direct = namespace_probe(py.attached_context());
        assert_eq!(direct, lexical);
        dec_ref_bits(py, direct);
        assert!((crate::builtins::frames::records::depth() == 0));
        for bits in [callable, code, lexical, rebound] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn function_type_code_slot_and_invocation_preserve_dict_subclass_identity() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let (globals, globals_class) = dict_subclass_instance(py);
        let builtins = dict(py);
        let builtins_name = MoltObject::from_ptr(crate::alloc_string(py, b"__builtins__")).bits();
        let globals_storage = globals_namespace_storage_ptr(py, globals).unwrap().unwrap();
        unsafe {
            assert!(dict_set_in_place(
                py,
                globals_storage,
                builtins_name,
                builtins
            ))
        };

        let target = namespace_probe as *const () as usize as u64;
        bind_code_target(py, code, target);
        let callable = unsafe {
            crate::builtins::functions::function_type_new_from_args(py, &[code, globals])
        };
        assert!(!crate::exception_pending(py));
        let callable_ptr = obj_from_bits(callable)
            .as_ptr()
            .expect("FunctionType result");
        assert_eq!(unsafe { function_globals_bits(callable_ptr) }, globals);
        assert_eq!(unsafe { function_builtins_bits(callable_ptr) }, builtins);
        let set = crate::molt_code_slot_set_attached_body(py, 0, code, globals);
        assert!(obj_from_bits(set).is_none());
        assert!(!crate::exception_pending(py));

        let invocation = FrameInvocationGuard::for_callable(py, callable);
        let observed = namespace_probe(py.attached_context());
        drop(invocation);
        assert_eq!(observed, globals);
        assert_eq!(
            unsafe { crate::object_class_bits(obj_from_bits(observed).as_ptr().unwrap()) },
            globals_class
        );
        dec_ref_bits(py, observed);

        for bits in [
            callable,
            builtins_name,
            builtins,
            globals,
            globals_class,
            code,
        ] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn captured_builtins_values_survive_suspension_and_lookup_never_falls_back() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let builtins_name = MoltObject::from_ptr(crate::alloc_string(py, b"__builtins__")).bits();
        let missing_name =
            MoltObject::from_ptr(crate::alloc_string(py, b"captured_missing")).bits();
        let (mapping, mapping_class, mapping_function) = error_mapping_instance(py);
        let cases = [
            (MoltObject::none().bits(), crate::BuiltinExc::TypeError),
            (
                MoltObject::from_int(41).bits(),
                crate::BuiltinExc::TypeError,
            ),
            (mapping, crate::BuiltinExc::ValueError),
        ];

        for (captured_value, expected_error) in cases {
            let globals = dict(py);
            let globals_ptr = obj_from_bits(globals).as_ptr().unwrap();
            unsafe {
                assert!(dict_set_in_place(
                    py,
                    globals_ptr,
                    builtins_name,
                    captured_value
                ))
            };
            let captured = frame_effective_builtins_bits(py, globals)
                .expect("builtins namespace lookup succeeds");
            assert_eq!(captured, captured_value);

            let task = crate::task_new_for_pending_invocation(
                py,
                1,
                molt_codegen_abi::GENERATOR_CONTROL_BYTES as u64,
                molt_codegen_abi::TASK_KIND_FUTURE,
            );
            let task_ptr = obj_from_bits(task).as_ptr().expect("suspended task");
            assert!(unsafe {
                crate::object::aux_header::object_init_frame_context_unpublished(
                    py,
                    task_ptr,
                    crate::builtins::frames::OwnedFrameNamespace::retain(
                        py,
                        [globals, captured, code],
                    ),
                    0,
                )
            });
            assert_eq!(
                crate::object::aux_header::object_frame_context_bits(task_ptr),
                [globals, captured, code]
            );

            inc_ref_bits(py, globals);
            inc_ref_bits(py, captured);
            inc_ref_bits(py, code);
            frame_stack_push_owned(py, code, globals, captured);
            let result = crate::builtins::modules::molt_module_get_global_attached_body(
                py,
                MoltObject::none().bits(),
                missing_name,
            );
            frame_stack_pop(py);
            assert!(obj_from_bits(result).is_none());
            clear_expected_exception(py, expected_error);

            dec_ref_bits(py, task);
            dec_ref_bits(py, globals);
        }

        for bits in [
            mapping,
            mapping_class,
            mapping_function,
            missing_name,
            builtins_name,
            code,
        ] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn captured_builtins_module_normalizes_to_its_namespace() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let globals = dict(py);
        let globals_ptr = obj_from_bits(globals).as_ptr().unwrap();
        let builtins_name = MoltObject::from_ptr(crate::alloc_string(py, b"__builtins__")).bits();
        let module_name =
            MoltObject::from_ptr(crate::alloc_string(py, b"captured_builtins")).bits();
        let module = crate::builtins::modules::molt_module_new_attached_body(py, module_name);
        let module_ptr = obj_from_bits(module).as_ptr().expect("builtins module");
        let module_namespace = unsafe { module_dict_bits(module_ptr) };
        unsafe { assert!(dict_set_in_place(py, globals_ptr, builtins_name, module)) };

        assert_eq!(
            frame_effective_builtins_bits(py, globals).expect("builtins namespace lookup succeeds"),
            module_namespace
        );
        assert_ne!(module_namespace, module);

        for bits in [module, module_name, builtins_name, globals] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn lazy_traceback_keeps_namespaces_and_locals_after_live_frame_retirement() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let globals = dict(py);
        let locals = dict(py);
        let builtins = dict(py);
        for bits in [code, globals, builtins] {
            inc_ref_bits(py, bits);
        }
        frame_stack_push_owned(py, code, globals, builtins);
        frame_stack_set_locals_dict(py, locals);
        let payload = frame_stack_trace_payload_bits(py).unwrap();
        let frame = frame_at_depth(py, 0).unwrap().unwrap();
        // Drop the external observation before retirement. The lazy traceback
        // must still refer to this frame even after its activation has gone.
        dec_ref_bits(py, frame);
        frame_stack_pop(py);
        let entry =
            unsafe { traceback_payload_frame_entry(obj_from_bits(payload).as_ptr().unwrap()) };
        assert_eq!(
            [entry.globals_bits, entry.locals_bits, entry.builtins_bits],
            [globals, locals, builtins]
        );
        let observed = materialize_frame(py, entry).unwrap();
        assert_eq!(observed, frame);
        assert_eq!(
            unsafe { crate::object_class_bits(obj_from_bits(frame).as_ptr().unwrap()) },
            builtin_classes(py).frame
        );
        // f_locals is the frame class's descriptor over its retained typed
        // source. Observe the public fields instead of assuming dictionary
        // storage; all three namespace identities and their custody still hold.
        for (name, expected) in [
            (b"f_globals".as_slice(), globals),
            (b"f_locals".as_slice(), locals),
            (b"f_builtins".as_slice(), builtins),
        ] {
            let key = crate::dynamic_attr_name_bits(py, name).unwrap();
            let actual = crate::molt_get_attr_name_attached_body(py, frame, key);
            assert!(!crate::exception_pending(py));
            assert_eq!(actual, expected);
            dec_ref_bits(py, actual);
            dec_ref_bits(py, key);
        }
        dec_ref_bits(py, observed);
        dec_ref_bits(py, payload);
        for bits in [code, globals, locals, builtins] {
            assert_eq!(refs(bits), 1);
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn runtime_native_tasks_never_fabricate_python_frames() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        for kind in [
            molt_codegen_abi::TASK_KIND_GENERATOR,
            molt_codegen_abi::TASK_KIND_COROUTINE,
            molt_codegen_abi::TASK_KIND_FUTURE,
        ] {
            let task = crate::task_new_for_pending_invocation(
                py,
                0,
                molt_codegen_abi::GENERATOR_CONTROL_BYTES as u64,
                kind,
            );
            let ptr = obj_from_bits(task).as_ptr().unwrap();
            assert_eq!(
                unsafe { suspended_frame_bits(py, ptr) },
                MoltObject::none().bits()
            );
            assert!(!crate::exception_pending(py));
            dec_ref_bits(py, task);
        }
    });
}

#[test]
fn frame_materialization_denial_never_looks_like_an_absent_frame() {
    use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};

    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let globals = dict(py);
        let locals = dict(py);
        let builtins = dict(py);
        let owned = [code, globals, locals, builtins];
        let _owners =
            owned.map(|bits| crate::builtins::exceptions::ExceptionValue::adopt(py, bits));
        for bits in [code, globals, builtins] {
            inc_ref_bits(py, bits);
        }
        assert!(frame_stack_enter(
            py,
            crate::builtins::frames::OwnedFrameNamespace::adopt(py, [globals, builtins, code]),
            FramePlan::default()
        ));
        frame_stack_set_locals_dict(py, locals);
        let snapshot = FrameStackSnapshot::capture(py, &[super::records::top().unwrap()]).unwrap();
        frame_stack_pop(py);
        let entry = snapshot.entries[0];
        let construct = || materialize_frame(py, entry);
        // Warm interned field names and sealed class metadata before denial.
        dec_ref_bits(py, construct().unwrap());
        let baseline = owned.map(refs);
        let mut completed = false;
        for limit in 0..=16 {
            set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                max_allocations: Some(limit),
                ..Default::default()
            })));
            let budget = crate::test_support::restore_unlimited_tracker_on_drop();
            match construct() {
                Some(frame) => {
                    let frame = crate::builtins::exceptions::ExceptionValue::adopt(py, frame);
                    assert_ne!(
                        limit, 0,
                        "frame materialization must obey a zero allocation budget"
                    );
                    assert!(!crate::exception_pending(py));
                    drop(frame);
                    completed = true;
                }
                None => {
                    assert!(
                        crate::exception_pending(py),
                        "silent frame failure at budget {limit}"
                    );
                }
            }
            assert_eq!(
                owned.map(refs),
                baseline,
                "failed or retired frame must release its edges"
            );
            drop(budget);
            crate::clear_exception(py);
            if completed {
                break;
            }
        }
        assert!(completed);
        // Every admitted allocation budget below the first complete frame
        // failed with an exception and restored the same edge owners. Storage
        // consolidation may reduce that first successful budget.
    });
}

#[test]
fn invocation_retains_exact_code_when_a_later_definition_replaces_the_slot() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, original) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let (_, replacement) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        bind_code_target(py, replacement, 103);
        let globals = dict(py);
        crate::molt_code_slot_set_attached_body(py, 0, original, globals);
        let function = super::tests::alloc_invoked_function(py, original, 103, globals);
        let invocation = FrameInvocationGuard::for_function(py, function);
        crate::molt_code_slot_set_attached_body(py, 0, replacement, globals);
        let pending = acquire_pending_invocation_context(py, 103).unwrap();
        assert_eq!(pending.bits()[2], original);
        drop(pending);
        let entry_result = crate::builtins::frames::compiled_entry::enter(py, 0);
        assert!(obj_from_bits(entry_result).is_none());
        dec_ref_bits(py, entry_result);
        assert_eq!(
            crate::builtins::frames::frame_stack_top_entry()
                .unwrap()
                .code_bits,
            original
        );
        assert_eq!(
            super::records::top().unwrap().executing_function(),
            Some(function),
            "runtime entry must preserve the executing function as well as its code"
        );
        crate::builtins::frames::compiled_entry::exit(py);
        drop(invocation);
        dec_ref_bits(py, MoltObject::from_ptr(function).bits());
        assert_eq!(refs(original), 1);
        for bits in [original, replacement, globals] {
            dec_ref_bits(py, bits);
        }
    });
}

/// `globals` names `builtins` as its `__builtins__`, as a function's builtins
/// are those of its globals.
fn set_builtins(py: &PyToken<'_>, globals: u64, builtins: u64) {
    let key = MoltObject::from_ptr(crate::alloc_string(py, b"__builtins__")).bits();
    let globals_ptr = obj_from_bits(globals).as_ptr().unwrap();
    assert!(unsafe { dict_set_in_place(py, globals_ptr, key, builtins) });
    dec_ref_bits(py, key);
}

#[test]
fn failed_task_allocation_releases_acquired_context_without_consuming_invocation() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (code_ptr, code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        unsafe {
            code_set_frame_slot_id(code_ptr, 0);
        }
        let globals = dict(py);
        let builtins = dict(py);
        set_builtins(py, globals, builtins);
        let function = super::tests::alloc_invoked_function(py, code, 104, globals);
        assert_eq!(unsafe { function_builtins_bits(function) }, builtins);
        // The caller and the function own each edge; the globals entry owns
        // one more builtins edge. A handoff owns none.
        let baseline = [2, 2, 3];
        for kind in [
            molt_codegen_abi::TASK_KIND_FUTURE,
            molt_codegen_abi::TASK_KIND_COROUTINE,
            molt_codegen_abi::TASK_KIND_GENERATOR,
        ] {
            let invocation = FrameInvocationGuard::for_function(py, function);
            // Exceeds every supported address space or overflows the header addition;
            // no machine-wide allocator exhaustion is required to prove the failure.
            assert_eq!(
                crate::task_new_for_pending_invocation(py, 104, u64::MAX, kind),
                MoltObject::none().bits()
            );
            assert!(crate::exception_pending(py));
            crate::molt_exception_clear_attached_body(py);
            assert_eq!(
                [code, globals, builtins].map(refs),
                baseline,
                "a failed task releases the context it acquired"
            );
            let pending = acquire_pending_invocation_context(py, 104).unwrap();
            assert_eq!(pending.bits(), [globals, builtins, code]);
            drop(pending);
            drop(invocation);
            assert!(acquire_pending_invocation_context(py, 104).is_none());
            assert_eq!([code, globals, builtins].map(refs), baseline);
        }
        dec_ref_bits(py, MoltObject::from_ptr(function).bits());
        for bits in [code, globals, builtins] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn handed_namespace_without_globals_fails_the_entry_that_takes_it() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (ptr, code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        unsafe {
            code_set_frame_slot_id(ptr, 0);
        }
        let globals = dict(py);
        let function = super::tests::alloc_invoked_function(py, code, 106, globals);
        // A malformed function whose globals are not a mapping.
        unsafe { function_set_globals_bits(py, function, MoltObject::none().bits()) }.unwrap();
        let invocation = FrameInvocationGuard::for_function(py, function);
        // Another slot's entry leaves the handoff alone.
        assert!(matches!(take_invocation_namespace(py, 1), Ok(None)));
        assert!(!crate::exception_pending(py));
        assert!(matches!(take_invocation_namespace(py, 0), Err(())));
        assert!(crate::exception_pending(py));
        assert!(
            matches!(take_invocation_namespace(py, 0), Ok(None)),
            "taken once"
        );
        crate::molt_exception_clear_attached_body(py);
        drop(invocation);
        dec_ref_bits(py, MoltObject::from_ptr(function).bits());
        assert_eq!(refs(code), 1);
        for bits in [code, globals] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn frame_entry_result_disposal_preserves_direct_and_invoked_code_owners() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let globals = dict(py);
        crate::molt_code_slot_set_attached_body(py, 0, code, globals);
        let function = super::tests::alloc_invoked_function(py, code, 107, globals);
        let baseline = refs(code);
        assert_eq!(
            baseline, 3,
            "caller, lexical code slot and function own the code"
        );
        for invoked in [false, true] {
            for _ in 0..4 {
                let invocation = invoked.then(|| FrameInvocationGuard::for_function(py, function));
                let result = crate::builtins::frames::compiled_entry::enter(py, 0);
                assert!(obj_from_bits(result).is_none());
                // Every backend can discard this owned ABI result. The frame's
                // code must remain retained independently of result disposal.
                dec_ref_bits(py, result);
                assert!(!crate::exception_pending(py));
                assert_eq!(refs(code), baseline + 1);
                assert_eq!(
                    crate::builtins::frames::frame_stack_top_entry()
                        .unwrap()
                        .code_bits,
                    code
                );
                dec_ref_bits(py, crate::builtins::frames::compiled_entry::exit(py));
                drop(invocation);
                assert_eq!(refs(code), baseline);
                assert!((crate::builtins::frames::records::depth() == 0));
            }
        }
        dec_ref_bits(py, MoltObject::from_ptr(function).bits());
        for bits in [code, globals] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn compiled_code_slot_identity_cannot_be_reassigned() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let (_, code) =
            super::tests::alloc_test_code(py, crate::object::layout::CodeScopeKind::Function);
        let globals = dict(py);
        crate::molt_code_slot_set_attached_body(py, 0, code, globals);
        crate::molt_code_slot_set_attached_body(py, 1, code, globals);
        assert!(crate::exception_pending(py));
        assert_eq!(compiled_slot_for_code(code), Some(0));
        crate::molt_exception_clear_attached_body(py);
        assert!(obj_from_bits(crate::builtins::frames::compiled_entry::enter(py, 0)).is_none());
        assert_eq!(
            crate::builtins::frames::frame_stack_top_entry()
                .unwrap()
                .code_bits,
            code
        );
        crate::builtins::frames::compiled_entry::exit(py);
        crate::builtins::frames::compiled_entry::enter(py, 1);
        assert!(crate::exception_pending(py));
        crate::builtins::frames::compiled_entry::exit(py);
        crate::molt_exception_clear_attached_body(py);
        assert!((crate::builtins::frames::records::depth() == 0));
        for bits in [code, globals] {
            dec_ref_bits(py, bits);
        }
    });
}

#[cfg(all(
    feature = "l7-attestation-probe",
    not(target_arch = "wasm32"),
    not(miri)
))]
mod task_allocation_refusal {
    use super::*;
    use crate::attestation_probe::{
        self as probe, AllocationOutcome, AllocationRequest, AllocationScope, AllocationTrace,
    };
    use crate::builtins::exceptions::ExceptionValue;
    use crate::resource::{
        LimitedTracker, ResourceLimits, UnlimitedTracker, set_tracker, with_tracker,
    };

    // These are fixture resource bounds, not object sizes or allocation ordinals.
    const RESOURCE_BYTES: usize = 1 << 20;
    const RESOURCE_ALLOCS: usize = 64;

    struct ResourceBudget;
    impl ResourceBudget {
        fn enter() -> Self {
            set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                max_memory: Some(RESOURCE_BYTES),
                max_allocations: Some(RESOURCE_ALLOCS),
                ..Default::default()
            })));
            Self
        }
    }
    impl Drop for ResourceBudget {
        fn drop(&mut self) {
            set_tracker(Box::new(UnlimitedTracker));
        }
    }

    fn assert_budget_usage(allocations: usize, bytes: usize) {
        let remaining_bytes = RESOURCE_BYTES - bytes;
        let remaining_allocs = RESOURCE_ALLOCS - allocations;
        with_tracker(|tracker| {
            assert!(
                tracker.on_allocate(remaining_bytes + 1).is_err(),
                "the fixture must enforce the exact byte charge"
            );
            assert!(
                tracker.on_allocate(remaining_bytes).is_ok(),
                "unexpected live byte usage"
            );
            for _ in 1..remaining_allocs {
                assert!(
                    tracker.on_allocate(0).is_ok(),
                    "rollback leaked an allocation charge"
                );
            }
            assert!(
                tracker.on_allocate(0).is_err(),
                "allocation-count oracle is inactive"
            );
            tracker.on_free(remaining_bytes);
            for _ in 1..remaining_allocs {
                tracker.on_free(0);
            }
        });
    }

    fn assert_trace(trace: &AllocationTrace) {
        assert!(
            !trace.overflowed,
            "allocator request trace exceeded its fixed storage"
        );
        assert!(
            !trace.selector_mismatch,
            "the task storage allocation was not exercised"
        );
    }

    fn object_request(trace: &AllocationTrace) -> Option<AllocationRequest> {
        let mut requests = trace
            .requests()
            .iter()
            .filter(|request| request.scope == AllocationScope::SidecarObjectAllocate);
        let first = requests.next().copied();
        assert!(
            requests.next().is_none(),
            "construction must make one combined allocation"
        );
        first
    }

    fn input_refs(inputs: &[u64; 5]) -> [u32; 5] {
        (*inputs).map(super::refs)
    }

    extern "C" fn return_raw_awaitable(__context: u64, receiver: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            inc_ref_bits(py, receiver);
            receiver
        }
    }

    /// Run this exact test alone with --test-threads=1. The observer owns the
    /// process allocator and the runtime transaction owns shared runtime state.
    #[test]
    fn both_task_producers_own_one_allocation_and_roll_back_on_refusal() {
        let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            let (code_ptr, code_bits) = crate::builtins::frames::tests::alloc_test_code(
                py,
                crate::object::layout::CodeScopeKind::Function,
            );
            let code = ExceptionValue::adopt(py, code_bits);
            unsafe { code_set_frame_slot_id(code_ptr, 0) };
            const TARGET: u64 = 105;
            super::bind_code_target(py, code.bits(), TARGET);
            let globals = ExceptionValue::adopt(py, super::dict(py));
            let builtins = ExceptionValue::adopt(py, super::dict(py));
            // Isolate wrapper admission from acquisition of a second task.
            // anext() accepts a raw result without invoking __await__ yet.
            let name = ExceptionValue::adopt(
                py,
                MoltObject::from_ptr(crate::alloc_string(py, b"RawAnextOwner")).bits(),
            );
            let class =
                ExceptionValue::adopt(py, crate::molt_class_new_attached_body(py, name.bits()));
            crate::molt_class_set_base_attached_body(
                py,
                class.bits(),
                crate::builtin_classes(py).object,
            );
            let method_name = ExceptionValue::adopt(
                py,
                MoltObject::from_ptr(crate::alloc_string(py, b"__anext__")).bits(),
            );
            let method = ExceptionValue::adopt(
                py,
                MoltObject::from_ptr(crate::builtins::functions::alloc_runtime_function_obj(
                    py,
                    test_fn_ref!(return_raw_awaitable),
                    1,
                ))
                .bits(),
            );
            crate::molt_set_attr_name_attached_body(
                py,
                class.bits(),
                method_name.bits(),
                method.bits(),
            );
            assert!(!crate::exception_pending(py));
            let iterator = ExceptionValue::adopt(
                py,
                crate::molt_object_new_bound_attached_body(py, class.bits()),
            );
            assert!(obj_from_bits(iterator.bits()).as_ptr().is_some());
            let default = ExceptionValue::adopt(
                py,
                MoltObject::from_ptr(crate::alloc_string(py, b"anext default owner")).bits(),
            );
            assert!(obj_from_bits(default.bits()).as_ptr().is_some());
            let inputs = [
                code.bits(),
                globals.bits(),
                builtins.bits(),
                iterator.bits(),
                default.bits(),
            ];
            let suspended = ExceptionValue::adopt(
                py,
                crate::task_new_for_pending_invocation(
                    py,
                    0,
                    0,
                    molt_codegen_abi::TASK_KIND_FUTURE,
                ),
            );
            let suspended_task = obj_from_bits(suspended.bits())
                .as_ptr()
                .expect("suspended task");
            super::set_builtins(py, globals.bits(), builtins.bits());
            let function = ExceptionValue::adopt(
                py,
                MoltObject::from_ptr(crate::builtins::frames::tests::alloc_invoked_function(
                    py,
                    code.bits(),
                    TARGET,
                    globals.bits(),
                ))
                .bits(),
            );
            let invocation = FrameInvocationGuard::for_function(
                py,
                obj_from_bits(function.bits()).as_ptr().unwrap(),
            );
            let baseline_refs = input_refs(&inputs);

            for anext in [false, true] {
                let construct = || {
                    if anext {
                        crate::molt_anext_builtin_attached_body(py, iterator.bits(), default.bits())
                    } else {
                        crate::task_new_for_pending_invocation(
                            py,
                            TARGET,
                            0,
                            molt_codegen_abi::TASK_KIND_FUTURE,
                        )
                    }
                };
                let suspended_error = {
                    let _scope = crate::CurrentTaskScope::enter(py, suspended_task);
                    unsafe { molt_cpython_abi::api::errors::PyErr_NoMemory() };
                    crate::exception_last_bits_noinc(py).unwrap()
                };

                let budget = ResourceBudget::enter();
                let observation = probe::trace_allocations(None);
                let ready = ExceptionValue::adopt(py, construct());
                let granted = observation.finish();
                assert!(obj_from_bits(ready.bits()).as_ptr().is_some());
                assert_trace(&granted);
                let allocation =
                    object_request(&granted).expect("constructor allocated task storage");
                assert_eq!(allocation.outcome, AllocationOutcome::Granted);
                assert_eq!(allocation.operation, probe::AllocationOperation::Zeroed);
                assert_budget_usage(1, allocation.size);
                let expected_live_refs: [u32; 5] = std::array::from_fn(|index| {
                    baseline_refs[index] + u32::from(if anext { index >= 3 } else { index < 3 })
                });
                assert_eq!(input_refs(&inputs), expected_live_refs);

                let task = obj_from_bits(ready.bits()).as_ptr().unwrap();
                let _task = crate::CurrentTaskScope::enter(py, task);
                let denial = probe::deny_allocations();
                unsafe { molt_cpython_abi::api::errors::PyErr_NoMemory() };
                assert!(crate::exception_pending(py));
                assert_ne!(crate::exception_last_bits_noinc(py), Some(suspended_error));
                crate::test_support::assert_and_clear_emergency_memory_error(py);
                drop(denial);
                assert_eq!(probe::denied_allocations(), 0);
                assert_eq!(probe::denied_c_allocations(), 0);
                drop(_task);
                drop(ready);
                assert_eq!(input_refs(&inputs), baseline_refs);
                assert_budget_usage(0, 0);

                let observation = probe::trace_allocations(Some(allocation));
                let refused = ExceptionValue::adopt(py, construct());
                let refused_trace = observation.finish();
                assert_trace(&refused_trace);
                assert!(obj_from_bits(refused.bits()).is_none());
                assert_eq!(probe::denied_allocations(), 1);
                assert_eq!(
                    object_request(&refused_trace).map(|request| request.outcome),
                    Some(AllocationOutcome::Denied),
                );
                assert_eq!(input_refs(&inputs), baseline_refs);
                assert_budget_usage(0, 0);
                assert!(crate::exception_pending(py));
                crate::molt_exception_clear_attached_body(py);

                let pending = acquire_pending_invocation_context(py, TARGET).unwrap();
                assert_eq!(
                    pending.bits(),
                    [globals.bits(), builtins.bits(), code.bits()]
                );
                drop(pending);
                {
                    let _scope = crate::CurrentTaskScope::enter(py, suspended_task);
                    assert_eq!(crate::exception_last_bits_noinc(py), Some(suspended_error));
                    crate::test_support::assert_and_clear_emergency_memory_error(py);
                }
                assert!(!crate::exception_pending(py));

                let retry = ExceptionValue::adopt(py, construct());
                assert!(obj_from_bits(retry.bits()).as_ptr().is_some());
                assert_eq!(input_refs(&inputs), expected_live_refs);
                drop(retry);
                assert_eq!(input_refs(&inputs), baseline_refs);
                assert_budget_usage(0, 0);
                drop(budget);
            }
            drop(invocation);
            assert!(acquire_pending_invocation_context(py, TARGET).is_none());
        });
    }
}
