use super::*;

#[test]
fn compiled_finder_binds_defaults_on_class_instance_and_subclass() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let builtin = compiled_loader_builtin_class(py);
        let instance = unsafe { crate::call_callable0(py, builtin) };
        let child_name =
            dynamic_attr_name_bits(py, b"CatalogFinderSubclass").expect("subclass name");
        let child = crate::molt_class_new_attached_body(py, child_name);
        let outcome = crate::molt_class_set_base_attached_body(py, child, builtin);
        dec_ref_bits(py, outcome);
        assert!(!exception_pending(py));
        let missing = dynamic_attr_name_bits(py, b"__molt_catalog_finder_missing_control__")
            .expect("missing name");
        let marker = MoltObject::from_int(39).bits();
        for receiver in [builtin, instance, child] {
            let key = dynamic_attr_name_bits(py, b"find_spec").expect("finder key");
            let find = crate::builtins::attributes::get_attr_name(py, receiver, key)
                .expect("bound finder");
            dec_ref_bits(py, key);
            let result = unsafe { call_callable1(py, find, missing) };
            assert!(obj_from_bits(result).is_none());
            assert!(!exception_pending(py));
            // Supplying path/target must not trigger iterable conversion or
            // callbacks: the catalog describes only immutable image rows.
            let result = unsafe { crate::call_callable3(py, find, missing, marker, marker) };
            assert!(obj_from_bits(result).is_none());
            assert!(!exception_pending(py));
            dec_ref_bits(py, find);
        }
        for bits in [missing, child, child_name, instance] {
            dec_ref_bits(py, bits);
        }
    });
}

/// CPython compiles the file. A compiled program gives one refusal, whatever
/// the path names, so it must not open the file.
#[test]
fn get_code_refuses_alike_for_every_file() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    let source = std::env::temp_dir().join(format!("molt_get_code_{}.py", std::process::id()));
    std::fs::write(&source, b"value = 1\n").expect("source file");
    let existing = source.to_string_lossy().into_owned();
    crate::with_gil_entry_nopanic!(py, {
        let name = dynamic_attr_name_bits(py, b"unseen").expect("module name");
        for file in [
            existing.as_str(),
            "/no/such/unseen.py",
            "/no/such/unseen.pyc",
        ] {
            let path = dynamic_attr_name_bits(py, file.as_bytes()).expect("path");
            let loader = source_file_loader(py, name, path).expect("loader");
            let key = crate::NameId::GetCode.bits(py);
            let get_code = crate::builtins::attributes::get_attr_name(py, loader.bits(), key)
                .expect("get_code");
            unsafe { call_callable1(py, get_code, name) };
            let raised = crate::molt_exception_last_pending_attached_body(py);
            crate::molt_exception_clear_attached_body(py);
            assert_eq!(
                crate::builtins::type_names::object_type_name(
                    py,
                    crate::TypeNameForm::ShortName,
                    raised
                ),
                "ImportError"
            );
            assert_eq!(
                crate::builtins::exceptions::format_exception_message(
                    py,
                    obj_from_bits(raised).as_ptr().expect("exception")
                ),
                "a compiled program has no code object for module 'unseen'",
                "{file}"
            );
            for bits in [raised, get_code, path] {
                dec_ref_bits(py, bits);
            }
        }
        dec_ref_bits(py, name);
    });
    std::fs::remove_file(source).expect("remove the source file");
}

/// `time` is a name of `sys.builtin_module_names`, but this test program has no
/// body for it. An empty module would hide that.
#[test]
fn a_listed_builtin_without_a_body_is_not_found() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let name = dynamic_attr_name_bits(py, b"time").expect("module name");
        let none = MoltObject::none().bits();
        let importer = compiled_loader_builtin_class(py);
        let spec = crate::builtins::types::alloc_module_spec(py, name, importer, none, none)
            .expect("module spec");
        let module = molt_importlib_importer_create_module_attached_body(py, spec);
        assert!(obj_from_bits(module).is_none());
        let raised = crate::molt_exception_last_pending_attached_body(py);
        crate::molt_exception_clear_attached_body(py);
        assert_eq!(
            crate::builtins::type_names::object_type_name(
                py,
                crate::TypeNameForm::ShortName,
                raised
            ),
            "ModuleNotFoundError"
        );
        assert_eq!(
            crate::builtins::exceptions::format_exception_message(
                py,
                obj_from_bits(raised).as_ptr().expect("exception")
            ),
            "time module not found"
        );
        for bits in [raised, spec, name] {
            dec_ref_bits(py, bits);
        }
    });
}
