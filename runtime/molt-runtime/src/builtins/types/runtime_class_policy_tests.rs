use super::*;
use crate::BuiltinExc;
use crate::object::class_storage::ClassSlotPolicy;
use crate::test_support::RuntimeTestTransaction;

#[test]
fn native_c_names_share_creation_identity_and_heap_rename_publication() {
    let _transaction = RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        unsafe {
            let assert_name = |class: u64, expected: &[u8]| {
                let pointer = obj_from_bits(class).as_ptr().unwrap();
                let name = crate::object::class_storage::class_c_name_bits(py, pointer).unwrap();
                assert_eq!(
                    crate::object::ops_format::string_obj_bytes(obj_from_bits(name)).unwrap(),
                    expected
                );
                dec_ref_bits(py, name);
                let view = crate::object::class_layout::real_class_view(class)
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    std::ffi::CStr::from_ptr((*view).tp_name).to_bytes(),
                    expected
                );
                let public = molt_cpython_abi::api::typeobj::PyType_GetName(view);
                assert!(!public.is_null());
                assert_eq!(
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .observed_handle_for_pyobj(public)
                        .unwrap()
                        .bits(),
                    crate::class_name_bits(pointer),
                );
                molt_cpython_abi::api::refcount::Py_DECREF(public);
            };
            let bank = builtin_classes(py);
            for (class, expected) in [
                (bank.bytes_io, b"_io.BytesIO".as_slice()),
                (bank.int, b"int".as_slice()),
                (
                    simplenamespace_class(py),
                    b"types.SimpleNamespace".as_slice(),
                ),
                (
                    crate::builtins::contextvars::context_class(py),
                    b"_contextvars.Context".as_slice(),
                ),
            ] {
                assert_name(class, expected);
            }
            let slot = AtomicU64::new(0);
            let class = init_cached_runtime_class_configured(
                py,
                &slot,
                "MutableSpec",
                RuntimeClassLayout {
                    semantics: ClassSemanticPolicy::heap(false, true),
                    native_module: Some("native_fixture"),
                    layout_size: 8,
                    instance_shape: None,
                    native_slots: None,
                },
                |_, _| true,
            );
            assert_name(class, b"native_fixture.MutableSpec");
            for (key, value, expected) in [
                (
                    b"__module__".as_slice(),
                    b"changed_module".as_slice(),
                    b"native_fixture.MutableSpec".as_slice(),
                ),
                (
                    b"__qualname__".as_slice(),
                    b"Outer.Changed".as_slice(),
                    b"native_fixture.MutableSpec".as_slice(),
                ),
                (
                    b"__name__".as_slice(),
                    b"ShortName".as_slice(),
                    b"ShortName".as_slice(),
                ),
            ] {
                let key = dynamic_attr_name_bits(py, key).unwrap();
                let value = dynamic_attr_name_bits(py, value).unwrap();
                let result = crate::molt_set_attr_name_attached_body(py, class, key, value);
                dec_ref_bits(py, result);
                dec_ref_bits(py, key);
                dec_ref_bits(py, value);
                assert!(!exception_pending(py));
                assert_name(class, expected);
            }
            dec_ref_bits(py, slot.swap(0, std::sync::atomic::Ordering::AcqRel));
        }
    });
}

fn assert_namespace_mutability(py: &PyToken<'_>, class: u64, immutable: bool) {
    assert_ne!(class, 0);
    assert!(!exception_pending(py));
    let ptr = obj_from_bits(class).as_ptr().expect("class pointer");
    let name_ptr = alloc_string(py, b"cached_class_policy_witness");
    assert!(!name_ptr.is_null());
    let _name = crate::PtrDropGuard::new(py, name_ptr);
    let name = MoltObject::from_ptr(name_ptr).bits();
    let value = MoltObject::from_int(73).bits();
    let result = crate::molt_set_attr_name_attached_body(py, class, name, value);
    dec_ref_bits(py, result);
    let namespace = obj_from_bits(unsafe { class_dict_bits(ptr) })
        .as_ptr()
        .expect("class namespace");
    if immutable {
        assert!(
            exception_pending(py),
            "immutable class accepted a new attribute"
        );
        let exception = crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
        let kind = crate::builtins::exceptions::molt_exception_kind_attached_body(py, exception);
        assert_eq!(
            string_obj_to_owned(obj_from_bits(kind)).as_deref(),
            Some("TypeError")
        );
        dec_ref_bits(py, kind);
        dec_ref_bits(py, exception);
        clear_exception(py);
        assert_eq!(
            unsafe { dict_get_in_place(py, namespace, name).expect("dictionary lookup succeeds") },
            None
        );
    } else {
        assert!(
            !exception_pending(py),
            "mutable class rejected an attribute"
        );
        assert_eq!(
            unsafe { dict_get_in_place(py, namespace, name).expect("dictionary lookup succeeds") },
            Some(value)
        );
        let result = crate::molt_del_attr_name_attached_body(py, class, name);
        dec_ref_bits(py, result);
        assert!(!exception_pending(py));
        assert_eq!(
            unsafe { dict_get_in_place(py, namespace, name).expect("dictionary lookup succeeds") },
            None
        );
    }
}

#[test]
fn cached_class_mutability_is_independent_of_identical_native_slots() {
    let _transaction = RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        for (policy, immutable) in [
            (ClassSemanticPolicy::heap(false, true), false),
            (ClassSemanticPolicy::heap(true, true), true),
        ] {
            let slot = AtomicU64::new(0);
            let class = init_cached_runtime_class_configured(
                py,
                &slot,
                "ExplicitClassPolicy",
                crate::builtins::types::RuntimeClassLayout {
                    semantics: policy,
                    native_module: None,
                    layout_size: 8,
                    instance_shape: None,
                    native_slots: Some(ClassSlotPolicy::default()),
                },
                |class, _namespace| {
                    assert_eq!(slot.load(AtomicOrdering::Acquire), 0);
                    assert!(!unsafe {
                        crate::object::class_is_immutable(
                            py,
                            obj_from_bits(class).as_ptr().unwrap(),
                        )
                    });
                    true
                },
            );
            assert_eq!(slot.load(AtomicOrdering::Acquire), class);
            assert_namespace_mutability(py, class, immutable);
            clear_atomic_slots(py, &[&slot]);
        }
    });
}

#[test]
fn module_exception_identity_survives_mutation_and_does_not_follow_names() {
    use crate::builtins::exceptions::{exception_class_bits, is_builtin_exception_class_bits};
    use crate::object::class_storage::{
        ClassOrigin, ClassSemanticPolicy, is_canonical_runtime_class,
    };
    let _transaction = RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        for (name, module) in [
            (crate::BuiltinExc::CancelledError, "asyncio.exceptions"),
            (crate::BuiltinExc::UnsupportedOperation, "_io"),
            (crate::BuiltinExc::StatisticsError, "statistics"),
            (crate::BuiltinExc::PickleError, "_pickle"),
            (crate::BuiltinExc::PicklingError, "_pickle"),
            (crate::BuiltinExc::UnpicklingError, "_pickle"),
        ] {
            let class = exception_class_bits(py, name);
            assert_namespace_mutability(py, class, false);
            let ptr = obj_from_bits(class).as_ptr().unwrap();
            assert_eq!(
                unsafe { ClassSemanticPolicy::of(py, ptr) }.origin(),
                ClassOrigin::Heap
            );
            assert!(is_canonical_runtime_class(py, class));
            assert!(is_builtin_exception_class_bits(py, class));
            if matches!(
                name,
                crate::BuiltinExc::PicklingError | crate::BuiltinExc::UnpicklingError
            ) {
                let base = exception_class_bits(py, BuiltinExc::PickleError);
                assert!(crate::issubclass_bits(class, base));
            }
            let module_key = dynamic_attr_name_bits(py, b"__module__").unwrap();
            let observed = crate::molt_get_attr_name_attached_body(py, class, module_key);
            assert_eq!(
                string_obj_to_owned(obj_from_bits(observed)).as_deref(),
                Some(module)
            );
            dec_ref_bits(py, observed);
            dec_ref_bits(py, module_key);
            let original = unsafe { crate::class_name_bits(ptr) };
            inc_ref_bits(py, original);
            let renamed = dynamic_attr_name_bits(py, b"RenamedModuleException").unwrap();
            assert!(unsafe { crate::class_set_name_bits(py, ptr, renamed) });
            assert_eq!(exception_class_bits(py, name), class);
            assert!(is_builtin_exception_class_bits(py, class));
            assert!(unsafe { crate::class_set_name_bits(py, ptr, original) });
            dec_ref_bits(py, original);
            dec_ref_bits(py, renamed);
            let fake_name = dynamic_attr_name_bits(py, name.name().as_bytes()).unwrap();
            let fake = crate::molt_class_new_attached_body(py, fake_name);
            dec_ref_bits(py, fake_name);
            let result = crate::molt_class_set_base_attached_body(
                py,
                fake,
                builtin_classes(py).base_exception,
            );
            dec_ref_bits(py, result);
            assert!(!exception_pending(py));
            assert!(!is_builtin_exception_class_bits(py, fake));
            assert!(!is_canonical_runtime_class(py, fake));
            dec_ref_bits(py, fake);
        }
    });
}

#[test]
fn cached_types_enforce_native_and_python_namespace_policies() {
    let _transaction = RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let native = [
            mappingproxy_class(py),
            frame_locals_proxy_class(py),
            method_class(py),
            simplenamespace_class(py),
            capsule_class(py),
            cell_class(py),
        ];
        for class in native {
            assert_namespace_mutability(py, class, true);
        }
        let method_class = method_class(py);
        let method = molt_types_method_new_attached_body(
            py,
            method_class,
            builtin_classes(py).int,
            MoltObject::from_bool(true).bits(),
        );
        let method = obj_from_bits(method).as_ptr().unwrap();
        let _method = crate::PtrDropGuard::new(py, method);
        unsafe {
            let class = obj_from_bits(method_class).as_ptr().unwrap();
            assert_eq!(
                crate::object::layout::class_cached_layout_size(class),
                Some(crate::object::object_payload_size(method)),
            );
        }
        let module_spec = module_spec::molt_importlib_module_spec_type_attached_body(py);
        let _module_spec = crate::PtrDropGuard::new(
            py,
            obj_from_bits(module_spec)
                .as_ptr()
                .expect("ModuleSpec type"),
        );
        let mutable = [
            dynamic_class_attribute_class(py),
            compiled_loader::compiled_loader_builtin_class(py),
            compiled_loader::compiled_loader_frozen_class(py),
            compiled_loader::path_finder_class(py),
            module_spec,
        ];
        for class in mutable {
            assert_namespace_mutability(py, class, false);
        }
    });
}

#[test]
fn class_semantics_distinguish_static_heap_and_mutable_bank_types() {
    use crate::object::class_storage::{ClassOrigin, ClassSemanticPolicy};
    use molt_cpython_abi::abi_types::{
        Py_TPFLAGS_BASETYPE, Py_TPFLAGS_DISALLOW_INSTANTIATION, Py_TPFLAGS_HEAPTYPE,
        Py_TPFLAGS_IMMUTABLETYPE, PyHeapTypeObject, PyTypeObject,
    };
    let _transaction = RuntimeTestTransaction::new();
    assert!(crate::cpython_abi_hooks::register_cpython_hooks());
    crate::with_gil_entry_nopanic!(py, {
        let bank = builtin_classes(py);
        let partial = crate::test_support::with_public_type_class(
            crate::molt_functools_partial_type,
            |class| unsafe { crate::call_callable1(py, class, bank.int) },
        );
        assert!(!exception_pending(py));
        let operator_classes = [
            crate::builtins::operator::molt_operator_itemgetter_type_attached_body(py),
            crate::builtins::operator::molt_operator_attrgetter_type_attached_body(py),
            crate::builtins::operator::molt_operator_methodcaller_type_attached_body(py),
        ];
        for (class, expected) in [
            (
                mappingproxy_class(py),
                ClassSemanticPolicy::static_type(false),
            ),
            (method_class(py), ClassSemanticPolicy::static_type(false)),
            (cell_class(py), ClassSemanticPolicy::static_type(false)),
            (
                capsule_class(py),
                ClassSemanticPolicy::static_type(false).without_instances(),
            ),
            (
                bank.generator,
                ClassSemanticPolicy::static_type(false).without_instances(),
            ),
            (
                frame_locals_proxy_class(py),
                ClassSemanticPolicy::static_type(false),
            ),
            (
                simplenamespace_class(py),
                ClassSemanticPolicy::static_type(true),
            ),
            (
                bank.base_exception_group,
                ClassSemanticPolicy::static_type(true),
            ),
            (bank.exception_group, ClassSemanticPolicy::heap(false, true)),
            (bank.io_base, ClassSemanticPolicy::heap(true, true)),
            (bank.file_io, ClassSemanticPolicy::heap(true, true)),
            (bank.bytes_io, ClassSemanticPolicy::heap(true, true)),
            (bank.bool, ClassSemanticPolicy::static_type(false)),
            (bank.builtin_method, ClassSemanticPolicy::static_type(false)),
            (
                type_of_bits(py, partial),
                ClassSemanticPolicy::heap(true, true),
            ),
            (operator_classes[0], ClassSemanticPolicy::heap(true, false)),
            (operator_classes[1], ClassSemanticPolicy::heap(true, false)),
            (operator_classes[2], ClassSemanticPolicy::heap(true, false)),
        ] {
            let ptr = obj_from_bits(class).as_ptr().unwrap();
            assert_eq!(unsafe { ClassSemanticPolicy::of(py, ptr) }, expected);
            assert_namespace_mutability(py, class, expected.immutable());
            unsafe {
                let view = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                    .handle_to_borrowed_pyobj(class)
                    .cast::<PyTypeObject>();
                assert!(!view.is_null());
                assert_eq!(molt_cpython_abi::api::typeobj::PyType_Ready(view), 0);
                assert_eq!(
                    (*view).tp_flags
                        & (Py_TPFLAGS_HEAPTYPE
                            | Py_TPFLAGS_IMMUTABLETYPE
                            | Py_TPFLAGS_BASETYPE
                            | Py_TPFLAGS_DISALLOW_INSTANTIATION),
                    expected.cpython_flags()
                );
                if expected.origin() == ClassOrigin::Heap {
                    let heap = view.cast::<PyHeapTypeObject>();
                    assert!(!(*heap).ht_name.is_null() && !(*heap).ht_qualname.is_null());
                }
            }
        }
        for owned in operator_classes {
            dec_ref_bits(py, owned);
        }
        dec_ref_bits(py, partial);
        // Static origin and immutability belong to the actual class, never its
        // inherited native shape. A SimpleNamespace subclass is a mutable heap.
        let name = dynamic_attr_name_bits(py, b"NamespaceChild").unwrap();
        let child = crate::molt_class_new_attached_body(py, name);
        dec_ref_bits(py, name);
        let result = crate::molt_class_set_base_attached_body(py, child, simplenamespace_class(py));
        dec_ref_bits(py, result);
        assert!(!exception_pending(py));
        let ptr = obj_from_bits(child).as_ptr().unwrap();
        assert_eq!(
            unsafe { ClassSemanticPolicy::of(py, ptr) }.origin(),
            ClassOrigin::Heap
        );
        assert_namespace_mutability(py, child, false);
        dec_ref_bits(py, child);
        // Admission consumes the same explicit BASETYPE fact as C flags.
        let name = dynamic_attr_name_bits(py, b"RejectedMethodChild").unwrap();
        let child = crate::molt_class_new_attached_body(py, name);
        dec_ref_bits(py, name);
        let result = crate::molt_class_set_base_attached_body(py, child, method_class(py));
        dec_ref_bits(py, result);
        assert!(exception_pending(py));
        clear_exception(py);
        dec_ref_bits(py, child);
    });
}

#[test]
fn annotations_admit_immutable_heap_types_but_reject_static_types() {
    let _transaction = RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let slot = AtomicU64::new(0);
        let heap = init_cached_runtime_class_configured(
            py,
            &slot,
            "ImmutableHeapAnnotations",
            crate::builtins::types::RuntimeClassLayout {
                semantics: ClassSemanticPolicy::heap(true, true),
                native_module: None,
                layout_size: 0,
                instance_shape: None,
                native_slots: None,
            },
            |_, _| true,
        );
        let field = dynamic_attr_name_bits(py, b"__annotations__").unwrap();
        for class in [
            mappingproxy_class(py),
            method_class(py),
            builtin_classes(py).int,
        ] {
            let result = crate::molt_get_attr_name_attached_body(py, class, field);
            dec_ref_bits(py, result);
            assert!(exception_pending(py), "static type exposed annotations");
            clear_exception(py);
        }
        let annotations = crate::molt_get_attr_name_attached_body(py, heap, field);
        assert!(!exception_pending(py));
        assert_eq!(
            unsafe { object_type_id(obj_from_bits(annotations).as_ptr().unwrap()) },
            TYPE_ID_DICT
        );
        let again = crate::molt_get_attr_name_attached_body(py, heap, field);
        assert_eq!(annotations, again, "heap annotation cache is stable");
        dec_ref_bits(py, again);
        let result = crate::molt_set_attr_name_attached_body(py, heap, field, annotations);
        dec_ref_bits(py, result);
        assert!(
            exception_pending(py),
            "immutable heap accepted annotation assignment"
        );
        clear_exception(py);
        let result = crate::molt_del_attr_name_attached_body(py, heap, field);
        dec_ref_bits(py, result);
        assert!(
            exception_pending(py),
            "immutable heap accepted annotation deletion"
        );
        clear_exception(py);
        dec_ref_bits(py, annotations);
        dec_ref_bits(py, field);
        clear_atomic_slots(py, &[&slot]);
    });
}

static ANNOTATION_EVALUATIONS: AtomicU64 = AtomicU64::new(0);

extern "C" fn class_annotation_evaluator(__context: u64, format: u64) -> u64 {
    assert_eq!(
        __context,
        crate::state::molt_attached_context(),
        "Python callback context identity"
    );
    let __py = unsafe { crate::PyToken::from_attached_context(__context) };

    {
        let py = __py;
        if obj_from_bits(format).as_int() != Some(1) {
            return raise_exception::<_>(
                py,
                BuiltinExc::ValueError,
                "expected annotation value format",
            );
        }
        ANNOTATION_EVALUATIONS.fetch_add(1, AtomicOrdering::Relaxed);
        let name = dynamic_attr_name_bits(py, b"answer").unwrap();
        let dictionary = alloc_dict_with_pairs(py, &[name, MoltObject::from_int(42).bits()]);
        dec_ref_bits(py, name);
        MoltObject::from_ptr(dictionary).bits()
    }
}

#[test]
fn immutable_heap_evaluator_and_cache_follow_target_annotation_semantics() {
    use molt_cpython_abi::api::typeobj::TypeAttributeField;
    let _transaction = RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let state = runtime_state(py);
        let saved = *state.sys_version_info.lock().unwrap();
        let mut info = crate::object::ops_sys::runtime_target_python_info(state);
        for minor in [12, 13, 14] {
            info.minor = minor;
            *state.sys_version_info.lock().unwrap() = Some(info);
            ANNOTATION_EVALUATIONS.store(0, AtomicOrdering::Relaxed);
            let slot = AtomicU64::new(0);
            let class = init_cached_runtime_class_configured(
                py,
                &slot,
                "ImmutableHeapEvaluator",
                crate::builtins::types::RuntimeClassLayout {
                    semantics: ClassSemanticPolicy::heap(true, true),
                    native_module: None,
                    layout_size: 0,
                    instance_shape: None,
                    native_slots: None,
                },
                |_, namespace| {
                    let name = dynamic_attr_name_bits(py, b"__annotate__").unwrap();
                    let function = crate::builtins::functions::alloc_runtime_function_obj(
                        py,
                        test_fn_ref!(class_annotation_evaluator),
                        1,
                    );
                    assert!(!function.is_null());
                    let function = MoltObject::from_ptr(function).bits();
                    unsafe { assert!(dict_set_in_place(py, namespace, name, function)) };
                    dec_ref_bits(py, function);
                    dec_ref_bits(py, name);
                    !exception_pending(py)
                },
            );
            let ptr = obj_from_bits(class).as_ptr().unwrap();
            let annotations = unsafe {
                crate::builtins::attributes::type_metadata::read_type_annotations(
                    py,
                    ptr,
                    TypeAttributeField::Annotations,
                )
            }
            .expect("immutable heap annotation read");
            let again = unsafe {
                crate::builtins::attributes::type_metadata::read_type_annotations(
                    py,
                    ptr,
                    TypeAttributeField::Annotations,
                )
            }
            .expect("immutable heap cached annotation read");
            assert_eq!(again, annotations);
            assert_eq!(
                ANNOTATION_EVALUATIONS.load(AtomicOrdering::Relaxed),
                u64::from(minor == 14)
            );
            assert!(!exception_pending(py));
            dec_ref_bits(py, again);
            dec_ref_bits(py, annotations);
            clear_atomic_slots(py, &[&slot]);
        }
        *state.sys_version_info.lock().unwrap() = saved;
    });
}

#[test]
fn heap_c_view_names_are_owned_and_follow_runtime_metadata_mutation() {
    use molt_cpython_abi::abi_types::{
        Py_TPFLAGS_BASETYPE, Py_TPFLAGS_HEAPTYPE, Py_TPFLAGS_IMMUTABLETYPE, PyHeapTypeObject,
        PyTypeObject,
    };
    use molt_cpython_abi::api::{strings, typeobj};
    use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
    let _transaction = RuntimeTestTransaction::with_gc_isolation();
    assert!(crate::cpython_abi_hooks::register_cpython_hooks());
    crate::with_gil_entry_nopanic!(py, {
        // The ownership assertions need a mortal value. Interned attribute
        // names intentionally keep the immortal C refcount encoding unchanged.
        let name = MoltObject::from_ptr(crate::object::builders::alloc_string_nointern(
            py,
            b"HeapProjectionName",
        ))
        .bits();
        let class = crate::molt_class_new_attached_body(py, name);
        let ptr = obj_from_bits(class).as_ptr().unwrap();
        let result =
            crate::molt_class_set_base_attached_body(py, class, builtin_classes(py).object);
        dec_ref_bits(py, result);
        unsafe { crate::object::class_finish_definition(py, ptr) }.unwrap();
        let qualname = unsafe { crate::class_qualname_bits(ptr) };
        let name_view = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(name) };
        let qualname_view = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(qualname) };
        let before_name = unsafe { (*name_view).refcount.get() };
        let before_qualname = unsafe { (*qualname_view).refcount.get() };
        let view = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(class) }.cast::<PyTypeObject>();
        assert!(!view.is_null());
        unsafe {
            assert_eq!(
                (*view).tp_flags
                    & (Py_TPFLAGS_HEAPTYPE | Py_TPFLAGS_IMMUTABLETYPE | Py_TPFLAGS_BASETYPE),
                Py_TPFLAGS_HEAPTYPE | Py_TPFLAGS_BASETYPE
            );
            let heap = view.cast::<PyHeapTypeObject>();
            assert_eq!((*heap).ht_name, name_view);
            assert_eq!((*heap).ht_qualname, qualname_view);
            let aliases = isize::from(name_view == qualname_view);
            assert_eq!((*name_view).refcount.get(), before_name + 1 + aliases);
            assert_eq!(
                (*qualname_view).refcount.get(),
                before_qualname + 1 + aliases
            );
            assert!(!GLOBAL_BRIDGE.has_direct_c_refs(name));
            assert_eq!(typeobj::PyType_Ready(view), 0);
            // This public C consumer reads the heap tail's module field.
            assert!(typeobj::PyType_GetModule(view).is_null());
            assert_eq!(
                molt_cpython_abi::api::errors::PyErr_ExceptionMatches(
                    (&raw mut molt_cpython_abi::abi_types::PyExc_TypeError).cast()
                ),
                1
            );
            molt_cpython_abi::api::errors::PyErr_Clear();
            assert!(!exception_pending(py));
            for (attribute, value, is_qualname) in [
                (b"__name__".as_slice(), b"RenamedHeap".as_slice(), false),
                (
                    b"__qualname__".as_slice(),
                    b"Outer.RenamedHeap".as_slice(),
                    true,
                ),
            ] {
                let key = dynamic_attr_name_bits(py, attribute).unwrap();
                let value_bits =
                    MoltObject::from_ptr(crate::object::builders::alloc_string_nointern(py, value))
                        .bits();
                let result = crate::molt_set_attr_name_attached_body(py, class, key, value_bits);
                dec_ref_bits(py, result);
                dec_ref_bits(py, key);
                assert!(!exception_pending(py));
                let projected = if is_qualname {
                    (*heap).ht_qualname
                } else {
                    (*heap).ht_name
                };
                assert_eq!(
                    GLOBAL_BRIDGE
                        .observed_handle_for_pyobj(projected)
                        .unwrap()
                        .bits(),
                    value_bits
                );
                dec_ref_bits(py, value_bits);
                assert_eq!(
                    std::ffi::CStr::from_ptr(strings::PyUnicode_AsUTF8(projected)).to_bytes(),
                    value
                );
                assert_eq!(
                    std::ffi::CStr::from_ptr((*view).tp_name).to_bytes(),
                    b"RenamedHeap"
                );
            }
            assert_eq!((*name_view).refcount.get(), before_name);
            assert_eq!((*qualname_view).refcount.get(), before_qualname);
        }
        let heap = view.cast::<PyHeapTypeObject>();
        let owned_names = unsafe { [(*heap).ht_name, (*heap).ht_qualname] };
        let before_retirement = owned_names.map(|name| unsafe { (*name).refcount.get() });
        // The cohort primitive consumes its stable runtime holds after all
        // physical projection edges drain. The caller retains only its own ref.
        assert!(GLOBAL_BRIDGE.retire_runtime_type_views(&[class]));
        for (name, before) in owned_names.into_iter().zip(before_retirement) {
            assert_eq!(unsafe { (*name).refcount.get() }, before - 1);
        }
        dec_ref_bits(py, name);
        dec_ref_bits(py, class);
        assert!(!exception_pending(py));
    });
}
