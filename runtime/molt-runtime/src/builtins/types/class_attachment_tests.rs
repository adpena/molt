use super::*;
use crate::RuntimeName;
use crate::header_from_obj_ptr;
use crate::object::accessors::{
    molt_object_field_get_attached_body, molt_object_field_set_attached_body,
};
use crate::object::builders::{
    molt_alloc_class_attached_body, molt_object_publish_initialized_attached_body,
};

unsafe fn new_class_with_base(_py: &PyToken<'_>, name: &[u8], base: u64) -> u64 {
    let name_bits = dynamic_attr_name_bits(_py, name).expect("class name");
    let class_bits = molt_class_new_attached_body(_py, name_bits);
    dec_ref_bits(_py, name_bits);
    assert!(obj_from_bits(class_bits).as_ptr().is_some());
    assert_eq!(
        molt_class_set_base_attached_body(_py, class_bits, base),
        MoltObject::none().bits()
    );
    assert!(!exception_pending(_py));
    class_bits
}

unsafe fn new_slotted_class(_py: &PyToken<'_>, name: &[u8], slot: &[u8]) -> u64 {
    unsafe { new_slotted_class_with_base(_py, name, slot, builtin_classes(_py).object) }
}

unsafe fn new_slotted_class_with_base(
    _py: &PyToken<'_>,
    name: &[u8],
    slot: &[u8],
    base: u64,
) -> u64 {
    let class_bits = unsafe { new_class_with_base(_py, name, base) };
    let slots_name = dynamic_attr_name_bits(_py, b"__slots__").expect("slots name");
    let slot_name = dynamic_attr_name_bits(_py, slot).expect("slot name");
    molt_set_attr_name_attached_body(_py, class_bits, slots_name, slot_name);
    dec_ref_bits(_py, slot_name);
    dec_ref_bits(_py, slots_name);
    assert!(!exception_pending(_py));
    class_bits
}

fn set_class_via_attribute(_py: &PyToken<'_>, object_bits: u64, class_bits: u64) -> u64 {
    let class_name = dynamic_attr_name_bits(_py, b"__class__").expect("class attribute");
    let result = molt_set_attr_name_attached_body(_py, object_bits, class_name, class_bits);
    dec_ref_bits(_py, class_name);
    result
}

#[test]
fn compatible_slot_class_reassignment_preserves_exact_scalar_bits() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let first = unsafe { new_slotted_class(_py, b"SlotFirst", b"value") };
        let second = unsafe { new_slotted_class(_py, b"SlotSecond", b"value") };
        let first_ptr = obj_from_bits(first).as_ptr().expect("first class");
        let second_ptr = obj_from_bits(second).as_ptr().expect("second class");
        unsafe { crate::object::class_finish_definition(_py, first_ptr) }
            .expect("seal first class");
        unsafe { crate::object::class_finish_definition(_py, second_ptr) }
            .expect("seal second class");
        let size = unsafe { crate::object::layout::class_cached_layout_size(first_ptr) }
            .expect("sealed size");
        let object = molt_alloc_class_attached_body(_py, size as u64, first);
        let object_ptr = obj_from_bits(object).as_ptr().expect("instance");
        assert_eq!(
            molt_object_publish_initialized_attached_body(_py, object),
            object
        );
        let negative_zero = MoltObject::from_float(-0.0).bits();
        assert_eq!(
            unsafe { molt_object_field_set_attached_body(_py, object, 0, negative_zero) },
            MoltObject::none().bits()
        );

        assert_eq!(
            set_class_via_attribute(_py, object, second),
            MoltObject::none().bits()
        );
        assert!(!exception_pending(_py));
        assert_eq!(unsafe { object_class_bits(object_ptr) }, second);
        assert_eq!(
            unsafe { molt_object_field_get_attached_body(_py, object, 0) },
            negative_zero
        );

        dec_ref_bits(_py, object);
        dec_ref_bits(_py, second);
        dec_ref_bits(_py, first);
        assert!(!exception_pending(_py));
    });
}

#[test]
fn incompatible_slot_names_reject_without_changing_class_or_fields() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let first = unsafe { new_slotted_class(_py, b"SlotAlpha", b"alpha") };
        let second = unsafe { new_slotted_class(_py, b"SlotBeta", b"beta") };
        let first_ptr = obj_from_bits(first).as_ptr().expect("first class");
        unsafe { crate::object::class_finish_definition(_py, first_ptr) }
            .expect("seal first class");
        let size = unsafe { crate::object::layout::class_cached_layout_size(first_ptr) }
            .expect("sealed size");
        let object = molt_alloc_class_attached_body(_py, size as u64, first);
        let object_ptr = obj_from_bits(object).as_ptr().expect("instance");
        assert_eq!(
            molt_object_publish_initialized_attached_body(_py, object),
            object
        );
        let negative_zero = MoltObject::from_float(-0.0).bits();
        assert_eq!(
            unsafe { molt_object_field_set_attached_body(_py, object, 0, negative_zero) },
            MoltObject::none().bits()
        );

        assert_eq!(
            set_class_via_attribute(_py, object, second),
            MoltObject::none().bits()
        );
        assert!(exception_pending(_py));
        assert_eq!(unsafe { object_class_bits(object_ptr) }, first);
        crate::molt_exception_clear_attached_body(_py);
        assert_eq!(
            unsafe { molt_object_field_get_attached_body(_py, object, 0) },
            negative_zero
        );

        dec_ref_bits(_py, object);
        dec_ref_bits(_py, second);
        dec_ref_bits(_py, first);
        assert!(!exception_pending(_py));
    });
}

#[test]
fn class_assignment_respects_data_descriptor_in_public_and_explicit_setters() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let first = unsafe { new_slotted_class(_py, b"DescriptorFirst", b"value") };
        let second = unsafe { new_slotted_class(_py, b"DescriptorSecond", b"value") };
        let class_name = dynamic_attr_name_bits(_py, b"__class__").expect("class attribute");
        let none = MoltObject::none().bits();
        let property_ptr = alloc_property_obj(_py, none, none, none);
        assert!(!property_ptr.is_null());
        let property = MoltObject::from_ptr(property_ptr).bits();
        let first_ptr = obj_from_bits(first).as_ptr().expect("first class");
        let namespace = unsafe { crate::object::layout::class_dict_bits(first_ptr) };
        let namespace_ptr = obj_from_bits(namespace).as_ptr().expect("class namespace");
        let metaclass = type_of_bits(_py, first);
        assert_eq!(
            molt_set_attr_name_attached_body(_py, first, class_name, property),
            none
        );
        assert!(exception_pending(_py));
        let error = crate::molt_exception_last_pending_attached_body(_py);
        assert!(crate::builtins::exceptions::exception_matches_kind(
            _py,
            error,
            crate::BuiltinExc::TypeError
        ));
        crate::molt_exception_clear_attached_body(_py);
        assert_eq!(type_of_bits(_py, first), metaclass);
        assert_eq!(
            unsafe {
                dict_get_in_place(_py, namespace_ptr, class_name)
                    .expect("dictionary lookup succeeds")
            },
            None
        );
        dec_ref_bits(_py, error);

        // A class-body assignment writes the namespace before sealing. It
        // does not assign the class object's own metaclass descriptor.
        unsafe { assert!(dict_set_in_place(_py, namespace_ptr, class_name, property)) };
        assert!(!exception_pending(_py));
        assert_eq!(
            unsafe {
                dict_get_in_place(_py, namespace_ptr, class_name)
                    .expect("dictionary lookup succeeds")
            },
            Some(property)
        );
        unsafe { crate::object::class_finish_definition(_py, first_ptr) }
            .expect("seal first class");
        let size = unsafe { crate::object::layout::class_cached_layout_size(first_ptr) }
            .expect("sealed size");
        let object = molt_alloc_class_attached_body(_py, size as u64, first);
        let object_ptr = obj_from_bits(object).as_ptr().expect("instance");
        assert_eq!(
            molt_object_publish_initialized_attached_body(_py, object),
            object
        );

        let first_owners = unsafe { (*header_from_obj_ptr(first_ptr)).ref_count_snapshot() };
        let second_ptr = obj_from_bits(second).as_ptr().expect("second class");
        let second_owners = unsafe { (*header_from_obj_ptr(second_ptr)).ref_count_snapshot() };
        for explicit in [false, true] {
            let result = if explicit {
                crate::molt_object_setattr_attached_body(_py, object, class_name, second)
            } else {
                molt_set_attr_name_attached_body(_py, object, class_name, second)
            };
            assert_eq!(result, none);
            assert!(exception_pending(_py));
            let error = crate::molt_exception_last_pending_attached_body(_py);
            assert!(crate::builtins::exceptions::exception_matches_kind(
                _py,
                error,
                crate::BuiltinExc::AttributeError
            ));
            // Normal dictionary lookup admits hashing only without a raised
            // exception. Keep our error owner while checking the rejected write.
            crate::molt_exception_clear_attached_body(_py);
            assert_eq!(unsafe { object_class_bits(object_ptr) }, first);
            assert_eq!(
                unsafe {
                    dict_get_in_place(_py, namespace_ptr, class_name)
                        .expect("dictionary lookup succeeds")
                },
                Some(property)
            );
            assert_eq!(
                unsafe { (*header_from_obj_ptr(first_ptr)).ref_count_snapshot() },
                first_owners
            );
            assert_eq!(
                unsafe { (*header_from_obj_ptr(second_ptr)).ref_count_snapshot() },
                second_owners
            );
            dec_ref_bits(_py, error);
        }

        dec_ref_bits(_py, object);
        dec_ref_bits(_py, property);
        dec_ref_bits(_py, class_name);
        dec_ref_bits(_py, second);
        dec_ref_bits(_py, first);
        assert!(!exception_pending(_py));
    });
}

#[test]
fn tuple_subclass_construction_is_always_fresh_and_never_retags_empty_singleton() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let class_bits =
            unsafe { new_class_with_base(_py, b"TupleChild", builtin_classes(_py).tuple) };
        let missing = missing_bits(_py);
        let first = molt_tuple_new_bound_attached_body(_py, class_bits, missing);
        let second = molt_tuple_new_bound_attached_body(_py, class_bits, missing);
        let first_ptr = obj_from_bits(first).as_ptr().expect("first tuple child");
        let second_ptr = obj_from_bits(second).as_ptr().expect("second tuple child");
        let empty_ptr = alloc_tuple(_py, &[]);
        assert_ne!(first_ptr, second_ptr);
        assert_ne!(first_ptr, empty_ptr);
        assert_ne!(second_ptr, empty_ptr);
        assert_eq!(unsafe { object_class_bits(first_ptr) }, class_bits);
        assert_eq!(unsafe { object_class_bits(second_ptr) }, class_bits);
        assert_eq!(unsafe { object_class_bits(empty_ptr) }, 0);

        let descendant = unsafe { new_class_with_base(_py, b"TupleGrandchild", class_bits) };
        let inherited = molt_tuple_new_bound_attached_body(_py, descendant, missing);
        let inherited_ptr = obj_from_bits(inherited)
            .as_ptr()
            .expect("inherited tuple child");
        assert_ne!(inherited_ptr, empty_ptr);
        assert_eq!(unsafe { object_class_bits(inherited_ptr) }, descendant);

        let source_ptr = alloc_tuple(_py, &[MoltObject::from_int(7).bits()]);
        let source = MoltObject::from_ptr(source_ptr).bits();
        let populated = molt_tuple_new_bound_attached_body(_py, class_bits, source);
        let copied = molt_tuple_new_bound_attached_body(_py, class_bits, populated);
        let populated_ptr = obj_from_bits(populated)
            .as_ptr()
            .expect("populated tuple child");
        let copied_ptr = obj_from_bits(copied).as_ptr().expect("copied tuple child");
        assert_ne!(populated_ptr, source_ptr);
        assert_ne!(copied_ptr, populated_ptr);
        assert_eq!(unsafe { object_class_bits(copied_ptr) }, class_bits);
        assert_eq!(
            unsafe { with_immutable_tuple_slice(copied_ptr, |items| items.to_vec()) },
            Some(vec![MoltObject::from_int(7).bits()])
        );

        dec_ref_bits(_py, copied);
        dec_ref_bits(_py, populated);
        dec_ref_bits(_py, source);
        dec_ref_bits(_py, inherited);
        dec_ref_bits(_py, descendant);
        dec_ref_bits(_py, second);
        dec_ref_bits(_py, first);
        dec_ref_bits(_py, class_bits);
        assert!(!exception_pending(_py));
    });
}

#[test]
fn tuple_sequence_descriptors_reject_other_physical_receivers() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let list =
            MoltObject::from_ptr(crate::alloc_list(py, &[MoltObject::from_int(7).bits()])).bits();
        for receiver in [
            list,
            MoltObject::none().bits(),
            MoltObject::from_int(1).bits(),
        ] {
            for (name, binary) in [
                (crate::NameId::DunderIter, false),
                (crate::NameId::DunderLen, false),
                (crate::NameId::DunderGetitem, true),
                (crate::NameId::DunderContains, true),
            ] {
                let method = crate::builtins::containers::tuple_method_bits(py, name)
                    .expect("method lookup succeeds")
                    .unwrap();
                let result = unsafe {
                    if binary {
                        crate::call_callable2(py, method, receiver, MoltObject::from_int(0).bits())
                    } else {
                        crate::call_callable1(py, method, receiver)
                    }
                };
                assert!(
                    obj_from_bits(result).is_none(),
                    "{name:?}: invalid receiver"
                );
                assert!(
                    exception_pending(py),
                    "{name:?}: descriptor receiver admission"
                );
                let exception = crate::molt_exception_last_attached_body(py);
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py,
                    exception,
                    crate::BuiltinExc::TypeError,
                ));
                crate::molt_exception_clear_attached_body(py);
                dec_ref_bits(py, exception);
            }
        }
        dec_ref_bits(py, list);
    });
}

#[test]
fn tuple_sequence_methods_survive_runtime_reinitialization() {
    for _ in 0..2 {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(py, {
                let class = unsafe {
                    new_class_with_base(py, b"TupleSequenceChild", builtin_classes(py).tuple)
                };
                let seven = MoltObject::from_int(7).bits();
                let tuple =
                    unsafe { crate::object::builders::alloc_tuple_subclass(py, class, &[seven]) };
                assert!(!exception_pending(py));
                for (name, args, expected) in [
                    (
                        crate::NameId::DunderLen,
                        vec![],
                        MoltObject::from_int(1).bits(),
                    ),
                    (
                        crate::NameId::DunderGetitem,
                        vec![MoltObject::from_int(0).bits()],
                        seven,
                    ),
                    (
                        crate::NameId::DunderContains,
                        vec![seven],
                        MoltObject::from_bool(true).bits(),
                    ),
                    (
                        crate::NameId::Count,
                        vec![seven],
                        MoltObject::from_int(1).bits(),
                    ),
                    (
                        crate::NameId::Index,
                        vec![seven, missing_bits(py), missing_bits(py)],
                        MoltObject::from_int(0).bits(),
                    ),
                ] {
                    let name_bits = name.owned_bits(py).unwrap();
                    let method = crate::molt_get_attr_name_attached_body(py, tuple, name_bits);
                    assert!(!exception_pending(py), "{name:?}: lookup");
                    let result = unsafe {
                        match args.as_slice() {
                            [] => crate::call_callable0(py, method),
                            [arg] => crate::call_callable1(py, method, *arg),
                            [a, b, c] => crate::call_callable3(py, method, *a, *b, *c),
                            _ => unreachable!(),
                        }
                    };
                    assert!(!exception_pending(py), "{name:?}: call");
                    assert_eq!(result, expected, "{name:?}");
                    for bits in [result, method, name_bits] {
                        dec_ref_bits(py, bits);
                    }
                }
                let copied =
                    molt_tuple_new_bound_attached_body(py, builtin_classes(py).tuple, tuple);
                assert!(!exception_pending(py));
                let ptr = obj_from_bits(copied).as_ptr().expect("exact tuple copy");
                assert_eq!(unsafe { object_class_bits(ptr) }, 0);
                assert_eq!(
                    unsafe { with_immutable_tuple_slice(ptr, |items| items.to_vec()) },
                    Some(vec![seven]),
                );
                for bits in [copied, tuple, class] {
                    dec_ref_bits(py, bits);
                }
            });
        });
    }
}

extern "C" fn tuple_iteration_override(__context: u64, _self: u64) -> u64 {
    assert_eq!(
        __context,
        crate::state::molt_attached_context(),
        "Python callback context identity"
    );
    let __py = unsafe { crate::PyToken::from_attached_context(__context) };

    {
        let py = __py;
        let source =
            MoltObject::from_ptr(alloc_tuple(py, &[MoltObject::from_int(9).bits()])).bits();
        let iterator = crate::molt_iter_attached_body(py, source);
        dec_ref_bits(py, source);
        iterator
    }
}

#[test]
fn tuple_subclass_conversion_observes_overrides_but_explicit_base_slot_does_not() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let class = unsafe { new_class_with_base(py, b"TupleOverride", builtin_classes(py).tuple) };
        let name = dynamic_attr_name_bits(py, b"__iter__").unwrap();
        let callback = crate::builtins::functions::alloc_runtime_function_obj(
            py,
            test_fn_ref!(tuple_iteration_override),
            1,
        );
        assert!(!callback.is_null());
        let callback = MoltObject::from_ptr(callback).bits();
        molt_set_attr_name_attached_body(py, class, name, callback);
        let source = unsafe {
            crate::object::builders::alloc_tuple_subclass(
                py,
                class,
                &[MoltObject::from_int(7).bits()],
            )
        };
        assert!(!exception_pending(py));
        for destination in [builtin_classes(py).tuple, class] {
            let copied = molt_tuple_new_bound_attached_body(py, destination, source);
            assert!(!exception_pending(py));
            let ptr = obj_from_bits(copied)
                .as_ptr()
                .expect("overridden tuple copy");
            assert_eq!(
                unsafe { with_immutable_tuple_slice(ptr, |items| items.to_vec()) },
                Some(vec![MoltObject::from_int(9).bits()]),
            );
            dec_ref_bits(py, copied);
        }
        let base_method =
            crate::builtins::containers::tuple_method_bits(py, crate::NameId::DunderIter)
                .expect("method lookup succeeds")
                .unwrap();
        let iterator = unsafe { crate::call_callable1(py, base_method, source) };
        assert!(!exception_pending(py));
        let item = crate::molt_next_builtin_attached_body(py, iterator, missing_bits(py));
        assert!(!exception_pending(py));
        assert_eq!(item, MoltObject::from_int(7).bits());
        molt_set_attr_name_attached_body(py, class, name, MoltObject::none().bits());
        let rejected = molt_tuple_new_bound_attached_body(py, class, source);
        assert!(obj_from_bits(rejected).is_none());
        assert!(
            exception_pending(py),
            "None override must not expose builtin iteration"
        );
        crate::molt_exception_clear_attached_body(py);
        for bits in [item, iterator, source, callback, name, class] {
            dec_ref_bits(py, bits);
        }
        assert!(!exception_pending(py));
    });
}

#[test]
fn tuple_subclass_admission_rejects_nominal_and_physical_layout_mismatches() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let missing = missing_bits(_py);
        let object_base = builtin_classes(_py).object;
        let tuple_base = builtin_classes(_py).tuple;

        // An ordinary class has the same minimum cached byte extent as an
        // empty tuple, but size equality cannot manufacture tuple ancestry.
        let unrelated = unsafe { new_class_with_base(_py, b"TupleSizedImpostor", object_base) };
        assert_eq!(
            molt_tuple_new_bound_attached_body(_py, unrelated, missing),
            MoltObject::none().bits()
        );
        assert!(exception_pending(_py));
        crate::molt_exception_clear_attached_body(_py);

        let expanded = unsafe {
            new_slotted_class_with_base(_py, b"ExpandedTupleChild", b"extra", tuple_base)
        };
        let constructed = molt_tuple_new_bound_attached_body(_py, expanded, missing);
        if crate::object::ops_sys::runtime_target_at_least(_py, 3, 15) {
            // CPython 3.15 stores a tuple subclass's members after its items,
            // so `tuple.__new__` builds the expanded child.
            assert!(!exception_pending(_py));
            let tuple = obj_from_bits(constructed)
                .as_ptr()
                .expect("expanded tuple child");
            assert_eq!(unsafe { object_class_bits(tuple) }, expanded);
            dec_ref_bits(_py, constructed);
        } else {
            // Before 3.15 a nonempty `__slots__` cannot extend a tuple.
            assert_eq!(constructed, MoltObject::none().bits());
            assert!(exception_pending(_py));
            crate::molt_exception_clear_attached_body(_py);
        }

        let shaped = unsafe { new_class_with_base(_py, b"ShapedTupleChild", tuple_base) };
        let shaped_ptr = obj_from_bits(shaped).as_ptr().expect("shaped tuple class");
        assert!(unsafe {
            crate::object::class_set_instance_shape_id(
                shaped_ptr,
                crate::object::ObjectShapeId::DictSubclass,
            )
        });
        assert_eq!(
            molt_tuple_new_bound_attached_body(_py, shaped, missing),
            MoltObject::none().bits()
        );
        assert!(exception_pending(_py));
        crate::molt_exception_clear_attached_body(_py);

        dec_ref_bits(_py, shaped);
        dec_ref_bits(_py, expanded);
        dec_ref_bits(_py, unrelated);
        assert!(!exception_pending(_py));
    });
}

#[test]
fn native_class_reassignment_preserves_intrinsic_owner_and_live_payload() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let classes = builtin_classes(py);
        for (source_root, target_root, allowed) in [
            (classes.bytes_io, classes.bytes_io, true),
            (classes.string_io, classes.string_io, true),
            (classes.bytes_io, classes.string_io, false),
            (classes.string_io, classes.bytes_io, false),
        ] {
            for slotted in [false, true] {
                let make_class = |name: &[u8], root| unsafe {
                    if slotted {
                        new_slotted_class_with_base(py, name, b"value", root)
                    } else {
                        new_class_with_base(py, name, root)
                    }
                };
                let first = make_class(b"NativeFirst", source_root);
                let second = make_class(b"NativeSecond", target_root);
                let object = unsafe {
                    crate::call::bind::call_bind_borrowed(py, first, None, &[], &[], &[])
                };
                assert!(!exception_pending(py));
                let ptr = obj_from_bits(object).as_ptr().expect("native instance");
                let value_name = dynamic_attr_name_bits(py, b"value").unwrap();
                let value = MoltObject::from_int(42).bits();
                molt_set_attr_name_attached_body(py, object, value_name, value);
                assert!(!exception_pending(py));

                set_class_via_attribute(py, object, second);
                assert_eq!(exception_pending(py), !allowed);
                if !allowed {
                    let error = crate::molt_exception_last_pending_attached_body(py);
                    assert!(crate::builtins::exceptions::exception_matches_kind(
                        py,
                        error,
                        crate::BuiltinExc::TypeError
                    ));
                    crate::molt_exception_clear_attached_body(py);
                    dec_ref_bits(py, error);
                }
                assert_eq!(
                    unsafe { object_class_bits(ptr) },
                    if allowed { second } else { first }
                );
                let loaded = crate::molt_get_attr_name_attached_body(py, object, value_name);
                assert_eq!(loaded, value);
                dec_ref_bits(py, loaded);
                let contents = crate::builtins::io::molt_file_getvalue_attached_body(py, object);
                assert!(!exception_pending(py));
                assert_eq!(
                    type_of_bits(py, contents),
                    if source_root == classes.bytes_io {
                        classes.bytes
                    } else {
                        classes.str
                    }
                );
                for bits in [contents, value_name, object, second, first] {
                    dec_ref_bits(py, bits);
                }
            }
        }
        assert!(!exception_pending(py));
    });
}

#[test]
fn ordinary_shared_base_slot_siblings_remain_class_compatible() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let base = unsafe { new_class_with_base(py, b"Common", builtin_classes(py).object) };
        let first = unsafe { new_slotted_class_with_base(py, b"First", b"value", base) };
        let second = unsafe { new_slotted_class_with_base(py, b"Second", b"value", base) };
        let object =
            unsafe { crate::call::bind::call_bind_borrowed(py, first, None, &[], &[], &[]) };
        assert!(!exception_pending(py));
        let name = dynamic_attr_name_bits(py, b"value").unwrap();
        let value = MoltObject::from_int(42).bits();
        molt_set_attr_name_attached_body(py, object, name, value);
        set_class_via_attribute(py, object, second);
        assert!(!exception_pending(py));
        assert_eq!(type_of_bits(py, object), second);
        let loaded = crate::molt_get_attr_name_attached_body(py, object, name);
        assert_eq!(loaded, value);
        dec_ref_bits(py, loaded);
        for bits in [name, object, second, first, base] {
            dec_ref_bits(py, bits);
        }
    });
}
