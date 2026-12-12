use super::*;
use crate::{MoltObject, alloc_string, builtin_classes, dec_ref_bits};

fn list_class(py: &PyToken<'_>, slots: Option<&[&[u8]]>) -> u64 {
    let name = alloc_string(py, b"StoredList");
    let name = MoltObject::from_ptr(name).bits();
    let class = crate::molt_class_new_attached_body(py, name);
    dec_ref_bits(py, name);
    let _ = crate::molt_class_set_base_attached_body(py, class, builtin_classes(py).list);
    if let Some(names) = slots {
        let fields: Vec<u64> = names
            .iter()
            .map(|name| MoltObject::from_ptr(alloc_string(py, name)).bits())
            .collect();
        let declaration = MoltObject::from_ptr(crate::alloc_tuple(py, &fields)).bits();
        let key = crate::NameId::DunderSlots.bits(py);
        crate::molt_set_attr_name_attached_body(py, class, key, declaration);
        dec_ref_bits(py, declaration);
        for field in fields {
            dec_ref_bits(py, field);
        }
    }
    assert!(!crate::exception_pending(py));
    let ptr = obj_from_bits(class).as_ptr().unwrap();
    assert!(unsafe { class_finish_definition(py, ptr) }.is_ok());
    class
}

#[test]
fn list_subclass_native_prefix_and_lifecycle_compose_all_owners() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let class = list_class(py, Some(&[b"field", b"__dict__", b"__weakref__"]));
        let class_ptr = obj_from_bits(class).as_ptr().unwrap();
        assert_eq!(unsafe { class_instance_type_id(class_ptr) }, TYPE_ID_LIST);
        assert_eq!(unsafe { class_reserved_layout_prefix(class_ptr) }, 8);
        let instance = unsafe { crate::call::class_init::alloc_instance_for_class(py, class_ptr) };
        let ptr = obj_from_bits(instance).as_ptr().unwrap();
        assert_eq!(unsafe { object_type_id(ptr) }, TYPE_ID_LIST);
        assert!(!unsafe { layout::seq_vec_ptr(ptr) }.is_null());
        assert_eq!(unsafe { crate::list_len(ptr) }, 0);
        assert_eq!(crate::type_of_bits(py, instance), class);
        assert!(weakref::object_supports_weakrefs(py, instance));

        let target = alloc_string(py, b"list owned target");
        let target_bits = MoltObject::from_ptr(target).bits();
        crate::molt_list_append_attached_body(py, instance, target_bits);
        let field = crate::dynamic_attr_name_bits(py, b"field").unwrap();
        crate::molt_set_attr_name_attached_body(py, instance, field, target_bits);
        let extra = crate::dynamic_attr_name_bits(py, b"extra").unwrap();
        crate::molt_set_attr_name_attached_body(py, instance, extra, target_bits);
        assert!(!crate::exception_pending(py));
        dec_ref_bits(py, field);
        dec_ref_bits(py, extra);
        dec_ref_bits(py, target_bits);

        let dictionary = obj_from_bits(unsafe { instance_dict_bits(ptr) })
            .as_ptr()
            .unwrap();
        let mut edges = Vec::new();
        unsafe { heap_lifecycle::visit_owned_edges(py, ptr, &mut |edge| edges.push(edge)) };
        assert_eq!(edges.iter().filter(|&&edge| edge == target).count(), 2);
        assert!(edges.contains(&dictionary));
        assert!(edges.contains(&class_ptr));
        unsafe { heap_lifecycle::clear_cycle_edges(py, ptr) };
        assert_eq!(unsafe { crate::list_len(ptr) }, 0);
        assert_eq!(unsafe { instance_dict_bits(ptr) }, 0);
        let mut remaining = Vec::new();
        unsafe { heap_lifecycle::visit_owned_edges(py, ptr, &mut |edge| remaining.push(edge)) };
        assert_eq!(remaining, vec![class_ptr]);
        unsafe { heap_lifecycle::clear_cycle_edges(py, ptr) };
        dec_ref_bits(py, instance);
        dec_ref_bits(py, class);
    });
}

#[test]
fn list_unpublished_rollback_does_not_skip_class_state_without_a_vec() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let class = list_class(py, None);
        let class_ptr = obj_from_bits(class).as_ptr().unwrap();
        let payload = unsafe { layout::class_cached_layout_size(class_ptr) }.unwrap();
        let ptr = alloc_object_zeroed_unpublished_with_aux(
            py,
            std::mem::size_of::<MoltHeader>() + payload,
            TYPE_ID_LIST,
            ObjectAuxPreselection::ClassInline,
        );
        assert!(!ptr.is_null());
        assert!(unsafe {
            object_init_class_edge_unpublished(py, ptr, class, ClassEdgeOwnership::Owned)
        });
        let dictionary = crate::alloc_dict_with_pairs(py, &[]);
        unsafe { instance_set_dict_bits(py, ptr, MoltObject::from_ptr(dictionary).bits()) };
        let mut edges = Vec::new();
        unsafe { heap_lifecycle::visit_owned_edges(py, ptr, &mut |edge| edges.push(edge)) };
        assert!(edges.contains(&dictionary));
        unsafe { heap_lifecycle::clear_cycle_edges(py, ptr) };
        assert_eq!(unsafe { instance_dict_bits(ptr) }, 0);
        dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
        dec_ref_bits(py, class);
    });
}

#[test]
fn managed_list_abi_distinguishes_physical_storage_from_exact_class() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    assert!(crate::cpython_abi_hooks::register_cpython_hooks());
    crate::with_gil_entry_nopanic!(py, {
        let class = list_class(py, None);
        let class_ptr = obj_from_bits(class).as_ptr().unwrap();
        let subtype = unsafe { crate::call::class_init::alloc_instance_for_class(py, class_ptr) };
        let exact = MoltObject::from_ptr(crate::alloc_list(py, &[])).bits();
        for (bits, expected_exact) in [(subtype, 0), (exact, 1)] {
            let view =
                unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) };
            assert!(!view.is_null());
            unsafe {
                assert_eq!(molt_cpython_abi::api::sequences::PyList_Check(view), 1);
                assert_eq!(
                    molt_cpython_abi::api::sequences::PyList_CheckExact(view),
                    expected_exact
                );
                assert_eq!(molt_cpython_abi::api::sequences::PyList_Size(view), 0);
            }
            assert!(!crate::exception_pending(py));
            dec_ref_bits(py, bits);
        }
        dec_ref_bits(py, class);
    });
}

#[test]
fn exact_list_class_edge_does_not_admit_instance_state_or_reassignment() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let builtins = builtin_classes(py);
        let class_ptr = obj_from_bits(builtins.list).as_ptr().unwrap();
        let exact = unsafe { crate::call::class_init::alloc_instance_for_class(py, class_ptr) };
        let literal = MoltObject::from_ptr(crate::alloc_list(py, &[])).bits();
        let literal_ptr = obj_from_bits(literal).as_ptr().unwrap();
        assert_eq!(
            unsafe { (*header_from_obj_ptr(literal_ptr)).aux_kind },
            HeaderAuxKind::None
        );
        let child = list_class(py, Some(&[]));
        let class_name = crate::NameId::DunderClass.bits(py);
        for bits in [literal, exact] {
            let ptr = obj_from_bits(bits).as_ptr().unwrap();
            assert!(!unsafe { field_storage::allows_dictionary(py, ptr) });
            assert!(!weakref::object_supports_weakrefs(py, bits));
            assert_eq!(unsafe { instance_dict_bits(ptr) }, 0);
            for target in [child, builtins.list] {
                crate::molt_set_attr_name_attached_body(py, bits, class_name, target);
                assert!(crate::exception_pending(py));
                crate::molt_exception_clear_attached_body(py);
                assert_eq!(crate::type_of_bits(py, bits), builtins.list);
                assert_eq!(unsafe { instance_dict_bits(ptr) }, 0);
            }
            let mut edges = Vec::new();
            unsafe { heap_lifecycle::visit_owned_edges(py, ptr, &mut |edge| edges.push(edge)) };
            assert!(edges.iter().all(|edge| *edge == class_ptr));
            dec_ref_bits(py, bits);
        }
        dec_ref_bits(py, child);
        assert!(!crate::exception_pending(py));
    });
}

#[test]
fn memoryview_cast_shape_reads_each_list_and_tuple_storage_without_promotion() {
    use crate::object::foreign::NativeObjectOwner;
    use molt_cpython_abi::abi_types::{PyList_Type, PyTuple_Type};
    use molt_cpython_abi::api::{numbers, sequences, typeobj};
    use molt_cpython_abi::bridge::GLOBAL_BRIDGE;

    let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
    crate::concurrency::gil::with_gil(|py| unsafe {
        let one = MoltObject::from_int(1).bits();
        let mut shapes = vec![
            MoltObject::from_ptr(crate::alloc_list(py, &[one])).bits(),
            MoltObject::from_ptr(crate::alloc_tuple(py, &[one])).bits(),
            MoltObject::from_ptr(builders::alloc_list_int_from_raw_slice(py, &[1]).unwrap()).bits(),
            MoltObject::from_ptr(builders::alloc_list_bool_from_raw_slice(py, &[1]).unwrap())
                .bits(),
        ];
        let native_list =
            NativeObjectOwner::from_owned(typeobj::PyType_GenericAlloc(&raw mut PyList_Type, 0));
        let native_tuple =
            NativeObjectOwner::from_owned(typeobj::PyType_GenericAlloc(&raw mut PyTuple_Type, 1));
        let native_one = NativeObjectOwner::from_owned(numbers::PyLong_FromLong(1));
        assert_eq!(
            sequences::PyList_Append(native_list.as_ptr(), native_one.as_ptr()),
            0
        );
        assert_eq!(
            sequences::PyTuple_SetItem(native_tuple.as_ptr(), 0, numbers::PyLong_FromLong(1)),
            0
        );
        for native in [native_list.as_ptr(), native_tuple.as_ptr()] {
            assert!(GLOBAL_BRIDGE.molt_handle_for_pyobj(native).is_none());
            shapes.push(GLOBAL_BRIDGE.molt_value_for_pyobj(native).unwrap());
        }
        let owner = MoltObject::from_ptr(crate::alloc_bytearray(py, b"a")).bits();
        let view = crate::molt_memoryview_new_attached_body(py, owner);
        let format = MoltObject::from_ptr(crate::alloc_string(py, b"B")).bits();
        for shape in shapes {
            let original_type = object_type_id(obj_from_bits(shape).as_ptr().unwrap());
            let cast = crate::object::ops_memoryview::molt_memoryview_cast_attached_body(
                py,
                view,
                format,
                shape,
                MoltObject::from_bool(true).bits(),
            );
            assert!(
                !crate::exception_pending(py),
                "shape storage {original_type}"
            );
            let cast_ptr = obj_from_bits(cast).as_ptr().unwrap();
            assert_eq!(crate::memoryview_shape(cast_ptr).unwrap(), &[1]);
            assert_eq!(
                object_type_id(obj_from_bits(shape).as_ptr().unwrap()),
                original_type
            );
            crate::molt_memoryview_release_attached_body(py, cast);
            dec_ref_bits(py, cast);
            dec_ref_bits(py, shape);
        }
        crate::molt_memoryview_release_attached_body(py, view);
        dec_ref_bits(py, format);
        dec_ref_bits(py, view);
        dec_ref_bits(py, owner);
    });
}

#[test]
fn heapq_mutates_each_managed_list_representation_in_place() {
    use super::list_storage::ListStorage;
    use super::ops_heapq::{
        molt_heapq_heapify_attached_body, molt_heapq_heappop_attached_body,
        molt_heapq_heappush_attached_body, molt_heapq_heappushpop_attached_body,
        molt_heapq_heapreplace_attached_body,
    };

    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::concurrency::gil::with_gil(|py| {
        for storage in [TYPE_ID_LIST, TYPE_ID_LIST_INT, TYPE_ID_LIST_BOOL] {
            let bits = |value: u8| match storage {
                TYPE_ID_LIST_BOOL => MoltObject::from_bool(value != 0).bits(),
                _ => MoltObject::from_int(value.into()).bits(),
            };
            let check = |initial: &[u8],
                         expected: &[u8],
                         result: Option<u8>,
                         promoted: bool,
                         operation: &dyn Fn(u64) -> u64| {
                let ptr = match storage {
                    TYPE_ID_LIST_INT => {
                        let raw: Vec<i64> = initial.iter().map(|&value| value.into()).collect();
                        builders::alloc_list_int_from_raw_slice(py, &raw).unwrap()
                    }
                    TYPE_ID_LIST_BOOL => {
                        builders::alloc_list_bool_from_raw_slice(py, initial).unwrap()
                    }
                    _ => {
                        let values: Vec<u64> = initial.iter().copied().map(bits).collect();
                        crate::alloc_list(py, &values)
                    }
                };
                assert_eq!(unsafe { object_type_id(ptr) }, storage);
                let receiver = MoltObject::from_ptr(ptr).bits();
                let alias = ListStorage::from_bits(py, receiver).unwrap();
                let returned = operation(receiver);
                assert!(!crate::exception_pending(py));
                assert_eq!(
                    returned,
                    result.map_or_else(|| MoltObject::none().bits(), bits)
                );
                assert_eq!(alias.len(), Some(expected.len()));
                for (index, &value) in expected.iter().enumerate() {
                    assert_eq!(alias.item(index).unwrap().bits(), bits(value));
                }
                let expected_storage = if promoted { TYPE_ID_LIST } else { storage };
                assert_eq!(unsafe { object_type_id(ptr) }, expected_storage);
                dec_ref_bits(py, returned);
                dec_ref_bits(py, receiver);
            };

            check(&[1, 0, 1], &[0, 1, 1], None, true, &|heap| {
                molt_heapq_heapify_attached_body(py, heap)
            });
            check(&[1, 1], &[0, 1, 1], None, true, &|heap| {
                molt_heapq_heappush_attached_body(py, heap, bits(0))
            });
            check(&[0, 1, 1], &[1, 1], Some(0), true, &|heap| {
                molt_heapq_heappop_attached_body(py, heap)
            });
            check(&[0, 1, 1], &[1, 1, 1], Some(0), true, &|heap| {
                molt_heapq_heapreplace_attached_body(py, heap, bits(1))
            });
            check(&[0, 1, 1], &[1, 1, 1], Some(0), true, &|heap| {
                molt_heapq_heappushpop_attached_body(py, heap, bits(1))
            });
            check(&[1, 1], &[1, 1], Some(0), false, &|heap| {
                molt_heapq_heappushpop_attached_body(py, heap, bits(0))
            });
        }
    });
}

#[derive(Clone, Copy, Default)]
struct ListInitAliasTrace {
    len_at_iter: Option<usize>,
    pulls: usize,
    fail: bool,
}

thread_local! {
    static LIST_INIT_ALIAS_TRACE: std::cell::Cell<ListInitAliasTrace> =
        const { std::cell::Cell::new(ListInitAliasTrace {
            len_at_iter: None,
            pulls: 0,
            fail: false,
        }) };
}

extern "C" fn list_init_alias_iter(context: u64, receiver: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    let ptr = obj_from_bits(receiver).as_ptr().unwrap();
    LIST_INIT_ALIAS_TRACE.with(|slot| {
        let mut trace = slot.get();
        trace.len_at_iter = Some(unsafe { crate::list_len(ptr) });
        slot.set(trace);
    });
    crate::inc_ref_bits(py, receiver);
    receiver
}

extern "C" fn list_init_alias_next(context: u64, _receiver: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    let before = LIST_INIT_ALIAS_TRACE.with(|slot| {
        let before = slot.get();
        slot.set(ListInitAliasTrace {
            pulls: before.pulls + 1,
            ..before
        });
        before
    });
    if before.pulls == 0 {
        return MoltObject::from_int(53).bits();
    }
    let kind = if before.fail {
        crate::BuiltinExc::ValueError
    } else {
        crate::BuiltinExc::StopIteration
    };
    crate::builtins::exceptions::raise_exception(py, kind, "list initializer iterator")
}

#[test]
fn attached_list_init_self_alias_respects_target_and_iterator_custody() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    let observations = crate::with_gil_entry_nopanic!(py, {
        let state = crate::runtime_state(py);
        let saved = *state.sys_version_info.lock().unwrap();
        let class = list_class(py, None);
        for (name, callback) in [
            (b"__iter__".as_slice(), list_init_alias_iter as *const ()),
            (b"__next__".as_slice(), list_init_alias_next as *const ()),
        ] {
            let function =
                MoltObject::from_ptr(crate::builtins::functions::alloc_runtime_function_obj(
                    py,
                    crate::test_callable_ref(callback),
                    1,
                ))
                .bits();
            let key = crate::dynamic_attr_name_bits(py, name).unwrap();
            crate::molt_set_attr_name_attached_body(py, class, key, function);
            dec_ref_bits(py, key);
            dec_ref_bits(py, function);
            assert!(!crate::exception_pending(py));
        }
        let class_ptr = obj_from_bits(class).as_ptr().unwrap();
        let int = |n| MoltObject::from_int(n).bits();
        let mut observations = Vec::new();
        for minor in [12, 13, 14, 15] {
            *state.sys_version_info.lock().unwrap() =
                Some(molt_obj_model::python_version::PythonVersionInfo {
                    major: 3,
                    minor,
                    micro: 0,
                    releaselevel: molt_obj_model::python_version::PythonReleaseLevel::Final,
                    serial: 0,
                });
            for (exact, alias, fail) in [
                (true, true, false),
                (false, true, false),
                (false, false, false),
                (false, true, true),
            ] {
                let make_subclass = |seed| {
                    let bits =
                        unsafe { crate::call::class_init::alloc_instance_for_class(py, class_ptr) };
                    crate::molt_list_append_attached_body(py, bits, int(seed));
                    bits
                };
                let target = if exact {
                    MoltObject::from_ptr(crate::alloc_list(py, &[int(9)])).bits()
                } else {
                    make_subclass(9)
                };
                let source = if alias { target } else { make_subclass(11) };
                LIST_INIT_ALIAS_TRACE.with(|slot| {
                    slot.set(ListInitAliasTrace {
                        fail,
                        ..ListInitAliasTrace::default()
                    })
                });
                let _ = crate::object::ops_list::molt_list_init_method_attached_body(
                    py, target, source,
                );
                let raised = crate::exception_pending(py);
                if raised {
                    crate::molt_exception_clear_attached_body(py);
                }
                let ptr = obj_from_bits(target).as_ptr().unwrap();
                let values = unsafe { (&*layout::seq_vec_ptr(ptr)).to_vec() };
                let trace = LIST_INIT_ALIAS_TRACE.with(|slot| slot.get());
                if !alias {
                    dec_ref_bits(py, source);
                }
                dec_ref_bits(py, target);
                let observed = (trace.len_at_iter, trace.pulls, raised, values);
                let expected = match (exact, alias, fail, minor) {
                    (true, _, _, _) => (None, 0, false, vec![]),
                    (_, false, _, _) => (Some(1), 2, false, vec![int(53)]),
                    (_, true, false, 12) => (Some(0), 2, false, vec![int(53)]),
                    (_, true, true, 12) => (Some(0), 2, true, vec![]),
                    _ => (None, 0, false, vec![]),
                };
                observations.push(((minor, exact, alias, fail), observed, expected));
            }
        }
        dec_ref_bits(py, class);
        *state.sys_version_info.lock().unwrap() = saved;
        observations
    });
    for (case, observed, expected) in observations {
        assert_eq!(observed, expected, "(minor, exact, alias, fail) = {case:?}");
    }
}
