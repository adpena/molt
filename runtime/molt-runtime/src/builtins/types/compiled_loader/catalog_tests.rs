use super::*;

#[test]
fn compiled_finder_binds_defaults_on_class_instance_and_subclass() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let builtin = compiled_loader_builtin_class(py);
        let instance = crate::state::cache::retain_cached_result(py, compiled_loader_singleton(py));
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
