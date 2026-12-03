use super::*;

#[test]
fn statement_import_reads_the_captured_builtins_mapping() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let builtins_key = crate::NameId::DunderBuiltins.bits(py);
        let hook_key = crate::NameId::DunderImport.bits(py);
        let original_hook = MoltObject::from_int(7).bits();
        let replacement_hook = MoltObject::from_int(43).bits();
        let updated_hook = MoltObject::from_int(91).bits();
        let captured = alloc_dict_with_pairs(py, &[hook_key, original_hook]);
        let replacement = alloc_dict_with_pairs(py, &[hook_key, replacement_hook]);
        assert!(!captured.is_null() && !replacement.is_null());
        let captured_bits = MoltObject::from_ptr(captured).bits();
        let replacement_bits = MoltObject::from_ptr(replacement).bits();
        let globals = alloc_dict_with_pairs(py, &[builtins_key, captured_bits]);
        assert!(!globals.is_null());
        inc_ref_bits(py, captured_bits);
        crate::builtins::frames::frame_stack_push_owned(
            py,
            0,
            MoltObject::from_ptr(globals).bits(),
            captured_bits,
        );

        assert!(unsafe { dict_set_in_place(py, globals, builtins_key, replacement_bits) });
        assert_eq!(statement_import_hook(py), Ok(Some(original_hook)));
        assert!(unsafe { dict_set_in_place(py, captured, hook_key, updated_hook) });
        assert_eq!(statement_import_hook(py), Ok(Some(updated_hook)));

        crate::builtins::frames::frame_stack_pop(py);
        dec_ref_bits(py, captured_bits);
        dec_ref_bits(py, replacement_bits);
    });
}

#[test]
fn cached_dotted_leaf_does_not_observe_missing_or_none_parent() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let parent_key = alloc_str_bits(py, "cached_leaf_parent").unwrap();
        let leaf_key = alloc_str_bits(py, "cached_leaf_parent.child").unwrap();
        let leaf = crate::object::builders::alloc_module_obj(py, leaf_key);
        assert!(!leaf.is_null());
        let leaf_bits = MoltObject::from_ptr(leaf).bits();
        let cache = alloc_dict_with_pairs(py, &[leaf_key, leaf_bits]);
        assert!(!cache.is_null());
        for blocked_parent in [true, false] {
            if blocked_parent {
                assert!(unsafe {
                    dict_set_in_place(py, cache, parent_key, MoltObject::none().bits())
                });
            } else {
                unsafe { dict_del_in_place(py, cache, parent_key).unwrap() };
            }
            let result = importlib_import_resolved_transaction(
                py,
                "cached_leaf_parent.child",
                cache,
                ImportlibTransactionReturn::Leaf,
            );
            let failure = if exception_pending(py) {
                let error =
                    ExceptionValue::adopt(py, molt_exception_last_pending_attached_body(py));
                let message = crate::format_obj_str(py, obj_from_bits(error.bits()));
                clear_exception(py);
                Some(message)
            } else {
                None
            };
            assert!(
                result.is_ok() && failure.is_none(),
                "cached leaf must bypass parent import: {failure:?}"
            );
            assert_eq!(result.unwrap(), leaf_bits);
            dec_ref_bits(py, leaf_bits);
        }
        dec_ref_bits(py, MoltObject::from_ptr(cache).bits());
        dec_ref_bits(py, leaf_bits);
        dec_ref_bits(py, leaf_key);
        dec_ref_bits(py, parent_key);
    });
}

#[test]
fn false_fromlist_selects_request_component_and_balances_alias_owners() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let mut keys = Vec::new();
        let mut modules = Vec::new();
        for name in ["return_pkg", "return_pkg.branch", "return_pkg.branch.leaf"] {
            let key = alloc_str_bits(py, name).unwrap();
            let module = crate::object::builders::alloc_module_obj(py, key);
            assert!(!module.is_null());
            keys.push(key);
            modules.push(MoltObject::from_ptr(module).bits());
        }
        let cache = alloc_dict_with_pairs(
            py,
            &[
                keys[0], modules[0], keys[1], modules[1], keys[2], modules[2],
            ],
        );
        assert!(!cache.is_null());
        for (request, level, expected) in [
            ("return_pkg.branch.leaf", 0, 0),
            ("branch.leaf", 1, 1),
            ("leaf", 1, 2),
            ("", 1, 2),
        ] {
            let ptr = obj_from_bits(modules[expected]).as_ptr().unwrap();
            let before = unsafe { (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot() };
            inc_ref_bits(py, modules[2]);
            let result = importlib_transaction_no_fromlist_value(
                py,
                request,
                level,
                "return_pkg.branch.leaf",
                cache,
                modules[2],
            )
            .unwrap();
            assert!(!exception_pending(py));
            assert_eq!(result, modules[expected]);
            assert_eq!(
                unsafe { (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot() },
                before + 1,
            );
            dec_ref_bits(py, result);
        }

        // Distinct keys may own the same module. Selection must transfer
        // exactly one result reference, rather than retaining both owners.
        unsafe {
            assert!(dict_set_in_place(py, cache, keys[1], modules[2]));
        }
        let ptr = obj_from_bits(modules[2]).as_ptr().unwrap();
        let before = unsafe { (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot() };
        inc_ref_bits(py, modules[2]);
        let result = importlib_transaction_no_fromlist_value(
            py,
            "branch.leaf",
            1,
            "return_pkg.branch.leaf",
            cache,
            modules[2],
        )
        .unwrap();
        assert_eq!(result, modules[2]);
        assert_eq!(
            unsafe { (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot() },
            before + 1,
        );
        dec_ref_bits(py, result);
        dec_ref_bits(py, MoltObject::from_ptr(cache).bits());
        for bits in modules.into_iter().chain(keys) {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn importlib_cached_empty_namespace_preserves_identity_and_owner() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let name = alloc_str_bits(py, "cached_empty").unwrap();
        let module = crate::object::builders::alloc_module_obj(py, name);
        assert!(!module.is_null());
        let bits = MoltObject::from_ptr(module).bits();
        let modules = alloc_dict_with_pairs(py, &[name, bits]);
        assert!(!modules.is_null());
        let before = unsafe { (*crate::header_from_obj_ptr(module)).ref_count_snapshot() };
        let imported = importlib_import_resolved_module(
            py,
            "cached_empty",
            name,
            modules,
            ImportlibImportMode::Python,
        );
        assert!(!exception_pending(py));
        assert_eq!(imported, bits);
        assert_eq!(
            unsafe { (*crate::header_from_obj_ptr(module)).ref_count_snapshot() },
            before + 1
        );
        dec_ref_bits(py, imported);
        dec_ref_bits(py, MoltObject::from_ptr(modules).bits());
        dec_ref_bits(py, bits);
        dec_ref_bits(py, name);
    });
}

#[test]
fn attached_cached_import_distinguishes_retained_and_visible_sys_modules() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    let observed = crate::with_gil_entry_nopanic!(py, {
        use crate::builtins::module_table::{module_dictionary, publish_interpreter_sys_for_test};
        let none = MoltObject::none().bits();
        let sys_name = alloc_str_bits(py, "sys").unwrap();
        let sys = crate::object::builders::alloc_module_obj(py, sys_name);
        assert!(!sys.is_null());
        let sys_bits = MoltObject::from_ptr(sys).bits();
        assert_eq!(publish_interpreter_sys_for_test(py, sys_bits), none);
        assert_eq!(
            crate::builtins::modules::interpreter_sys_module(py),
            Some(sys_bits)
        );
        let sys_dict = crate::ptr_from_bits(unsafe { crate::module_dict_bits(sys) });
        let modules_key = crate::NameId::Modules.bits(py);
        let retained = crate::ptr_from_bits(module_dictionary(py).unwrap());

        let key = alloc_str_bits(py, "_molt_test_registry_selection").unwrap();
        assert!(
            unsafe { dict_get_in_place(py, retained, key) }
                .unwrap()
                .is_none()
        );
        let original = crate::object::builders::alloc_module_obj(py, key);
        let shadow = crate::object::builders::alloc_module_obj(py, key);
        assert!(!original.is_null() && !shadow.is_null());
        let original = MoltObject::from_ptr(original).bits();
        let shadow = MoltObject::from_ptr(shadow).bits();
        let public = alloc_dict_with_pairs(py, &[key, shadow]);
        assert!(!public.is_null());
        let public = MoltObject::from_ptr(public).bits();

        let context = py.attached_context();
        let observe = |builtin| {
            let bits = unsafe {
                if builtin {
                    molt_importlib_import_transaction(
                        context,
                        key,
                        none,
                        none,
                        none,
                        MoltObject::from_int(0).bits(),
                    )
                } else {
                    molt_importlib_import_module(context, key, none)
                }
            };
            let result = if exception_pending(py) {
                let error =
                    ExceptionValue::adopt(py, molt_exception_last_pending_attached_body(py));
                let kind = crate::builtins::exceptions::exception_diagnostic_name(
                    crate::ptr_from_bits(error.bits()),
                );
                clear_exception(py);
                kind
            } else {
                match bits {
                    bits if bits == original => "original",
                    bits if bits == shadow => "shadow",
                    _ => "unexpected-result",
                }
                .to_owned()
            };
            dec_ref_bits(py, bits);
            result
        };

        assert!(unsafe { dict_set_in_place(py, sys_dict, modules_key, public) });
        assert!(unsafe { dict_set_in_place(py, retained, key, original) });
        let live_shadow = (observe(true), observe(false));
        assert!(unsafe { dict_set_in_place(py, retained, key, none) });
        let blocked_shadow = (observe(true), observe(false));

        assert!(unsafe { dict_set_in_place(py, retained, key, original) });
        assert!(unsafe { dict_del_in_place(py, sys_dict, modules_key) }.unwrap());
        let deleted_after_builtin = observe(true);
        let remained_deleted = unsafe { dict_get_in_place(py, sys_dict, modules_key) }
            .unwrap()
            .is_none();
        let deleted_after_importlib = observe(false);
        let still_deleted = unsafe { dict_get_in_place(py, sys_dict, modules_key) }
            .unwrap()
            .is_none();
        assert!(unsafe { dict_del_in_place(py, retained, key) }.unwrap());
        for bits in [public, shadow, original, key, sys_bits, sys_name] {
            dec_ref_bits(py, bits);
        }
        (
            live_shadow,
            blocked_shadow,
            (deleted_after_builtin, remained_deleted),
            (deleted_after_importlib, still_deleted),
        )
    });
    // CPython 3.12.16, 3.13.18, 3.14.10 and 3.15.2. Assert after cleanup, and
    // report every coordinate even if one imported result differs.
    assert_eq!(
        observed,
        (
            ("original".to_owned(), "shadow".to_owned()),
            ("shadow".to_owned(), "shadow".to_owned()),
            ("original".to_owned(), true),
            ("AttributeError".to_owned(), true),
        ),
        "retained-live/public-shadow, retained-None/public-shadow, builtin with deleted attribute, importlib with deleted attribute",
    );
}
