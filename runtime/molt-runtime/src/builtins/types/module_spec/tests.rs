use super::*;
use crate::{
    molt_call_bind_attached_body, molt_callargs_new_attached_body,
    molt_callargs_push_pos_attached_body,
};

fn str_bits(py: &PyToken<'_>, value: &[u8]) -> u64 {
    let ptr = alloc_string(py, value);
    assert!(!ptr.is_null());
    MoltObject::from_ptr(ptr).bits()
}

fn attr(py: &PyToken<'_>, obj_bits: u64, name: crate::NameId) -> u64 {
    let value = get_spec_attr(py, obj_bits, name).expect("ModuleSpec attribute");
    assert!(!exception_pending(py));
    value
}

fn attr_text(py: &PyToken<'_>, obj_bits: u64, name: crate::NameId) -> String {
    let value = attr(py, obj_bits, name);
    let text = string_obj_to_owned(obj_from_bits(value)).expect("str attribute");
    dec_ref_bits(py, value);
    text
}

extern "C" fn observed_setattr(
    __context: u64,
    self_bits: u64,
    name_bits: u64,
    value_bits: u64,
) -> u64 {
    assert_eq!(
        __context,
        crate::state::molt_attached_context(),
        "Python callback context identity"
    );
    let __py = unsafe { crate::PyToken::from_attached_context(__context) };

    {
        let py = __py;
        if crate::object::ops_format::string_obj_matches_bytes(obj_from_bits(name_bits), b"name") {
            let observed = str_bits(py, b"observed.leaf");
            let result =
                crate::molt_object_setattr_attached_body(py, self_bits, name_bits, observed);
            dec_ref_bits(py, observed);
            result
        } else {
            crate::molt_object_setattr_attached_body(py, self_bits, name_bits, value_bits)
        }
    }
}

#[test]
fn runtime_factory_obeys_mutable_class_attribute_protocol() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let class = module_spec_class(py);
        let setter = MoltObject::from_ptr(crate::builtins::functions::alloc_runtime_function_obj(
            py,
            test_fn_ref!(observed_setattr),
            3,
        ))
        .bits();
        let setter_name = str_bits(py, b"__setattr__");
        inc_ref_bits(py, class);
        let _restore_class = std::mem::DropGuard::new((class, setter_name), |(state0, state1)| {
            crate::with_gil_entry_nopanic!(py, {
                crate::molt_del_attr_name_attached_body(py, state0, state1);
                dec_ref_bits(py, state1);
                dec_ref_bits(py, state0);
            });
        });
        crate::molt_set_attr_name_attached_body(py, class, setter_name, setter);
        dec_ref_bits(py, setter);
        assert!(!exception_pending(py));
        let name = str_bits(py, b"original");
        let none = MoltObject::none().bits();
        let spec = alloc_module_spec(py, name, none, none, none).expect("observed spec");
        assert_eq!(attr_text(py, spec, crate::NameId::Name), "observed.leaf");
        assert_eq!(attr_text(py, spec, crate::NameId::Parent), "observed");
        for bits in [spec, name] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn runtime_factory_and_facade_type_share_one_canonical_class() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let class_bits = module_spec_class(py);
        assert_ne!(class_bits, 0);
        assert_eq!(
            attr_text(py, class_bits, crate::NameId::DunderModule),
            "_frozen_importlib"
        );
        let facade_bits = molt_importlib_module_spec_type_attached_body(py);
        assert_eq!(facade_bits, class_bits);
        dec_ref_bits(py, facade_bits);

        let none = MoltObject::none().bits();
        let name = str_bits(py, b"pkg.leaf");
        let origin = str_bits(py, b"/tmp/leaf.so");
        let not_package = MoltObject::from_bool(false).bits();
        let spec = alloc_module_spec(py, name, none, origin, not_package).expect("module spec");
        assert_eq!(type_of_bits(py, spec), class_bits);
        assert_eq!(attr_text(py, spec, crate::NameId::Name), "pkg.leaf");
        assert_eq!(attr_text(py, spec, crate::NameId::Origin), "/tmp/leaf.so");
        assert_eq!(attr_text(py, spec, crate::NameId::Parent), "pkg");
        for (field, expected) in [
            (crate::NameId::Loader, none),
            (crate::NameId::LoaderState, none),
            (crate::NameId::Cached, none),
            (crate::NameId::SubmoduleSearchLocations, none),
            (
                crate::NameId::HasLocation,
                MoltObject::from_bool(false).bits(),
            ),
        ] {
            assert_eq!(attr(py, spec, field), expected);
        }
        let repr = molt_importlib_module_spec_repr_attached_body(py, spec);
        assert_eq!(
            string_obj_to_owned(obj_from_bits(repr)).as_deref(),
            Some("ModuleSpec(name='pkg.leaf', loader=None, origin='/tmp/leaf.so')")
        );
        dec_ref_bits(py, repr);

        let is_package = MoltObject::from_bool(true).bits();
        let package = alloc_module_spec(py, name, none, none, is_package).expect("package spec");
        assert_eq!(attr_text(py, package, crate::NameId::Parent), "pkg.leaf");
        let package_repr = molt_repr_from_obj_attached_body(py, package);
        assert!(!exception_pending(py));
        assert_eq!(
            string_obj_to_owned(obj_from_bits(package_repr)).as_deref(),
            Some("ModuleSpec(name='pkg.leaf', loader=None, submodule_search_locations=[])")
        );
        dec_ref_bits(py, package_repr);
        assert_eq!(
            attr(py, package, crate::NameId::HasLocation),
            MoltObject::from_bool(false).bits()
        );
        let locations = attr(py, package, crate::NameId::SubmoduleSearchLocations);
        assert_eq!(
            molt_len_attached_body(py, locations),
            MoltObject::from_int(0).bits()
        );
        dec_ref_bits(py, locations);

        for bits in [package, spec, origin, name] {
            dec_ref_bits(py, bits);
        }
    });
}

#[test]
fn class_call_binds_positional_and_keyword_initializer_arguments() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let class_bits = module_spec_class(py);
        assert_ne!(class_bits, 0);
        let none = MoltObject::none().bits();
        let name = str_bits(py, b"top");
        let origin = str_bits(py, b"built-in");
        let positional = unsafe { call_callable2(py, class_bits, name, none) };
        assert!(!exception_pending(py));
        assert_eq!(type_of_bits(py, positional), class_bits);
        assert_eq!(attr_text(py, positional, crate::NameId::Parent), "");
        assert_eq!(attr(py, positional, crate::NameId::Origin), none);

        let origin_key = str_bits(py, b"origin");
        let package_key = str_bits(py, b"is_package");
        let builder = molt_callargs_new_attached_body(py, 2, 2);
        unsafe {
            let _ = molt_callargs_push_pos_attached_body(py, builder, name);
            let _ = molt_callargs_push_pos_attached_body(py, builder, none);
            let _ = crate::molt_callargs_push_kw_attached_body(py, builder, origin_key, origin);
            let _ = crate::molt_callargs_push_kw_attached_body(
                py,
                builder,
                package_key,
                MoltObject::from_int(1).bits(),
            );
        }
        let keyword = molt_call_bind_attached_body(py, class_bits, builder);
        assert!(!exception_pending(py));
        assert_eq!(attr_text(py, keyword, crate::NameId::Origin), "built-in");
        assert_eq!(attr(py, keyword, crate::NameId::Loader), none);
        assert_eq!(
            attr(py, keyword, crate::NameId::HasLocation),
            MoltObject::from_bool(false).bits()
        );
        assert_eq!(attr_text(py, keyword, crate::NameId::Parent), "top");

        let parent_name = str_bits(py, b"parent");
        let _ = molt_set_attr_name_attached_body(py, keyword, parent_name, name);
        assert!(exception_pending(py), "parent is a read-only property");
        clear_exception(py);

        for bits in [
            parent_name,
            keyword,
            package_key,
            origin_key,
            positional,
            origin,
            name,
        ] {
            dec_ref_bits(py, bits);
        }
    });
}
