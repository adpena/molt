use super::*;
use crate::BuiltinExc;
use crate::RuntimeName;
use crate::builtins::functions::native_callable::{NativeCallableKind, NativeCallableSpec};
use crate::builtins::methods::is_missing_bits;
use crate::object::seq_access::with_immutable_tuple_slice;
use molt_codegen_abi::{BoundMethodPayload, CellPayload, InstanceDictTail, MappingProxyPayload};

pub(crate) unsafe fn mappingproxy_mapping_bits(ptr: *mut u8) -> u64 {
    unsafe { (*ptr.cast::<MappingProxyPayload>()).mapping }
}

pub(crate) fn mappingproxy_class(_py: &PyToken<'_>) -> u64 {
    let state = types_state(_py);
    let methods = [
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::DunderNew,
            NativeCallableKind::Constructor,
            fn_ref!(mappingproxy_new),
            2,
            RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderGetitem,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_types_mappingproxy_getitem),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderIter,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_types_mappingproxy_iter),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderLen,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_types_mappingproxy_len),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderContains,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_types_mappingproxy_contains),
            2,
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::Get,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_types_mappingproxy_get),
            3,
            RuntimeMethodSignature::new(SELF_RUNTIME_ARGUMENT_NAMES, true, true),
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::Keys,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_types_mappingproxy_keys),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::Items,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_types_mappingproxy_items),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::Values,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_types_mappingproxy_values),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderRepr,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_types_mappingproxy_repr),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::Copy,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(mappingproxy_copy),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderReversed,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_reversed),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderStr,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_str),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderHash,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_hash),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderIor,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_ior),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderOr,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_or),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderRor,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_ror),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderEq,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_eq),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderNe,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_ne),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderLt,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_lt),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderLe,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_le),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderGt,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_gt),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderGe,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(mappingproxy_ge),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderSetitem,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_types_mappingproxy_setitem),
            3,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderDelitem,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_types_mappingproxy_delitem),
            2,
        ),
    ];
    init_cached_runtime_class_configured(
        _py,
        &state.mappingproxy_class,
        crate::NameId::MappingProxy.as_str(),
        crate::builtins::types::RuntimeClassLayout {
            semantics: ClassSemanticPolicy::static_type(false),
            native_module: None,
            layout_size: MappingProxyPayload::INSTANCE_BYTES as i64,
            native_state: Some(crate::object::ObjectShapeId::TypesMappingProxy),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy::default()),
        },
        |class_bits, dict_ptr| {
            use molt_cpython_abi::hooks::NativeProtocolSlot as P;
            unsafe {
                crate::object::class_storage::class_declare_native_protocols(
                    obj_from_bits(class_bits).as_ptr().unwrap(),
                    &[P::MappingLength, P::MappingSubscript, P::SequenceContains],
                )
            };
            configure_runtime_class_methods(_py, class_bits, dict_ptr, &methods)
        },
    )
}

pub(crate) fn mappingproxy_from_mapping(py: &PyToken<'_>, mapping: u64) -> u64 {
    let class = mappingproxy_class(py);
    if class == 0 || exception_pending(py) {
        return MoltObject::none().bits();
    }
    let class = obj_from_bits(class).as_ptr().expect("mappingproxy class");
    let proxy = unsafe { alloc_instance_for_class(py, class) };
    if let Some(ptr) = obj_from_bits(proxy).as_ptr() {
        unsafe {
            ptr.cast::<MappingProxyPayload>()
                .write(MappingProxyPayload { mapping });
        }
        inc_ref_bits(py, mapping);
    }
    proxy
}

pub(crate) fn mappingproxy_class_bits(_py: &PyToken<'_>) -> u64 {
    mappingproxy_class(_py)
}

/// Publish `frame.f_locals`, the read-only getset over each frame object's
/// typed binding source, and `frame.clear()` over the same owner
/// (`builtins/frames/locals_proxy.rs`), before the first frame object is
/// materialized. `false`: an exception is pending.
pub(crate) fn frame_class_ready(_py: &PyToken<'_>) -> bool {
    let state = types_state(_py);
    if state
        .frame_f_locals_descriptor
        .load(AtomicOrdering::Acquire)
        != 0
    {
        return true;
    }
    let descriptor = init_atomic_bits(_py, &state.frame_f_locals_descriptor, || {
        let frame_class = builtin_classes(_py).frame;
        let Some(class_ptr) = obj_from_bits(frame_class).as_ptr() else {
            return 0;
        };
        let Some(dict_ptr) = obj_from_bits(unsafe { class_dict_bits(class_ptr) }).as_ptr() else {
            return 0;
        };
        if unsafe { object_type_id(dict_ptr) } != TYPE_ID_DICT {
            return 0;
        }
        let getter = builtin_func_bits(
            _py,
            NativeCallableSpec::function(&state.frame_f_locals_get_fn),
            fn_ref!(molt_frame_f_locals_get),
            2,
        );
        if getter == 0 || exception_pending(_py) {
            return 0;
        }
        let Some(name) = crate::NameId::FLocals.owned_bits(_py) else {
            return 0;
        };
        let none = MoltObject::none().bits();
        let descriptor = alloc_native_descriptor(
            _py,
            NativeDescriptorSpec {
                flavor: NativeDescriptorFlavor::GetSet,
                operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                owner: frame_class,
                name,
                doc: none,
                getter,
                setter: none,
                deleter: none,
            },
        );
        dec_ref_bits(_py, name);
        if descriptor == 0 || exception_pending(_py) {
            return 0;
        }
        if !set_class_method(_py, dict_ptr, crate::NameId::FLocals, descriptor) {
            dec_ref_bits(_py, descriptor);
            return 0;
        }
        let getters: [(
            crate::NameId,
            &AtomicU64,
            crate::builtins::functions::RuntimeCallableRef,
        ); 3] = [
            (
                crate::NameId::FBack,
                &state.frame_f_back_get_fn,
                fn_ref!(molt_frame_f_back_get),
            ),
            (
                crate::NameId::FLineno,
                &state.frame_f_lineno_get_fn,
                fn_ref!(molt_frame_f_lineno_get),
            ),
            (
                crate::NameId::FLasti,
                &state.frame_f_lasti_get_fn,
                fn_ref!(molt_frame_f_lasti_get),
            ),
        ];
        for (field, function_slot, entry) in getters {
            let getter =
                builtin_func_bits(_py, NativeCallableSpec::function(function_slot), entry, 2);
            let Some(name) = field.owned_bits(_py) else {
                dec_ref_bits(_py, descriptor);
                return 0;
            };
            if getter == 0 || exception_pending(_py) {
                dec_ref_bits(_py, name);
                dec_ref_bits(_py, descriptor);
                return 0;
            }
            let location_descriptor = alloc_native_descriptor(
                _py,
                NativeDescriptorSpec {
                    flavor: NativeDescriptorFlavor::GetSet,
                    operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                    owner: frame_class,
                    name,
                    doc: none,
                    getter,
                    setter: none,
                    deleter: none,
                },
            );
            dec_ref_bits(_py, name);
            if location_descriptor == 0
                || exception_pending(_py)
                || !set_class_method(_py, dict_ptr, field, location_descriptor)
            {
                dec_ref_bits(_py, descriptor);
                return 0;
            }
            dec_ref_bits(_py, location_descriptor);
        }
        let clear = builtin_func_bits(
            _py,
            NativeCallableSpec::declared(
                NativeCallableKind::MethodDescriptor,
                builtin_classes(_py).frame,
                crate::NameId::Clear,
            ),
            fn_ref!(molt_frame_clear),
            1,
        );
        if clear == 0
            || exception_pending(_py)
            || !set_class_method(_py, dict_ptr, crate::NameId::Clear, clear)
        {
            dec_ref_bits(_py, descriptor);
            return 0;
        }
        unsafe { class_bump_layout_version(class_ptr) };
        // The runtime state keeps this reference; it marks publication done.
        descriptor
    });
    if descriptor == 0 && !exception_pending(_py) {
        let _ = raise_exception::<u64>(
            _py,
            BuiltinExc::SystemError,
            "frame.f_locals publication failed",
        );
    }
    descriptor != 0
}

/// PEP 667's view of an optimized frame's bindings (3.13 onward). Each
/// instance holds its frame's binding source.
pub(crate) fn frame_locals_proxy_class(_py: &PyToken<'_>) -> u64 {
    let state = types_state(_py);
    let varargs = RuntimeMethodSignature::new(SELF_RUNTIME_ARGUMENT_NAMES, true, true);
    let methods = [
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::DunderNew,
            NativeCallableKind::Constructor,
            fn_ref!(frame_locals_proxy_new),
            2,
            RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderGetitem,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_frame_locals_proxy_getitem),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderContains,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_frame_locals_proxy_contains),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderLen,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_frame_locals_proxy_len),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderIter,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_frame_locals_proxy_iter),
            1,
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::Get,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_frame_locals_proxy_get),
            3,
            varargs,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::Keys,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_frame_locals_proxy_keys),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::Values,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_frame_locals_proxy_values),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::Items,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_frame_locals_proxy_items),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::Copy,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_frame_locals_proxy_copy),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderRepr,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_frame_locals_proxy_repr),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderEq,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_frame_locals_proxy_eq),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderSetitem,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_frame_locals_proxy_setitem),
            3,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderDelitem,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_frame_locals_proxy_delitem),
            2,
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::Setdefault,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_frame_locals_proxy_setdefault),
            3,
            varargs,
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::Pop,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_frame_locals_proxy_pop),
            3,
            varargs,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::Update,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_frame_locals_proxy_update),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderReversed,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(frame_locals_proxy_reversed),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderOr,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(frame_locals_proxy_or),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderRor,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(frame_locals_proxy_ror),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderIor,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(frame_locals_proxy_ior),
            2,
        ),
    ];
    init_cached_runtime_class_configured(
        _py,
        &state.frame_locals_proxy_class,
        crate::NameId::FrameLocalsProxy.as_str(),
        crate::builtins::types::RuntimeClassLayout {
            semantics: ClassSemanticPolicy::static_type(false),
            native_module: None,
            layout_size: molt_codegen_abi::FrameLocalsProxyTail::INSTANCE_BYTES as i64,
            native_state: Some(crate::object::ObjectShapeId::TypesFrameLocalsProxy),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy::default()),
        },
        |class_bits, dict_ptr| {
            use molt_cpython_abi::hooks::NativeProtocolSlot as P;
            unsafe {
                crate::object::class_storage::class_declare_native_protocols(
                    obj_from_bits(class_bits).as_ptr().unwrap(),
                    &[
                        P::MappingLength,
                        P::MappingSubscript,
                        P::MappingAssignSubscript,
                        P::SequenceContains,
                    ],
                )
            };
            configure_runtime_class_methods(_py, class_bits, dict_ptr, &methods)
                && set_class_method(
                    _py,
                    dict_ptr,
                    crate::NameId::DunderHash,
                    MoltObject::none().bits(),
                )
        },
    )
}

/// Ordinary Python methods only; native bound callable classes keep their own protocol.
pub(crate) fn method_ptr_from_bits(py: &PyToken<'_>, bits: u64) -> Option<*mut u8> {
    let ptr = obj_from_bits(bits).as_ptr()?;
    if unsafe { object_type_id(ptr) } != crate::TYPE_ID_BOUND_METHOD {
        return None;
    }
    (unsafe { crate::object_class_bits(ptr) } == method_class(py)).then_some(ptr)
}

pub(crate) fn method_class(_py: &PyToken<'_>) -> u64 {
    let state = types_state(_py);
    let methods = [
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::DunderNew,
            NativeCallableKind::Constructor,
            fn_ref!(method_new),
            2,
            RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderRepr,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(method_repr),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderEq,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_method_eq),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderNe,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_method_ne),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderHash,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_method_hash),
            1,
        ),
    ];
    init_cached_runtime_class(
        _py,
        &state.method_class,
        crate::NameId::Method.as_str(),
        crate::builtins::types::RuntimeClassLayout {
            semantics: ClassSemanticPolicy::static_type(false),
            native_module: None,
            layout_size: std::mem::size_of::<BoundMethodPayload>() as i64,
            native_state: Some(crate::object::ObjectShapeId::Plain),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy::native(
                crate::TYPE_ID_BOUND_METHOD,
            )),
        },
        &methods,
    )
}

pub(crate) fn simplenamespace_class(_py: &PyToken<'_>) -> u64 {
    let state = types_state(_py);
    let methods = [
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::DunderNew,
            NativeCallableKind::Constructor,
            fn_ref!(simplenamespace_new),
            2,
            RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::DunderInit,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_types_simplenamespace_init),
            3,
            RuntimeMethodSignature::new(SELF_RUNTIME_ARGUMENT_NAMES, true, true),
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderRepr,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_types_simplenamespace_repr),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderEq,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_types_simplenamespace_eq),
            2,
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::DunderReplace,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_types_simplenamespace_replace),
            2,
            RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
        ),
    ];
    let target = crate::object::ops_sys::runtime_target_python_info(runtime_state(_py));
    let method_count = if (target.major, target.minor) >= (3, 13) {
        methods.len()
    } else {
        methods.len() - 1
    };
    init_cached_runtime_class(
        _py,
        &state.simplenamespace_class,
        crate::NameId::SimpleNamespace.as_str(),
        crate::builtins::types::RuntimeClassLayout {
            semantics: ClassSemanticPolicy::static_type(true),
            native_module: Some(crate::NameId::PublicTypes.as_str()),
            layout_size: std::mem::size_of::<InstanceDictTail>() as i64,
            native_state: Some(crate::object::ObjectShapeId::Plain),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy {
                allows_dict: true,
                allows_weakref: false,
                variable_sized: false,
            }),
        },
        &methods[..method_count],
    )
}

pub(crate) fn capsule_class(_py: &PyToken<'_>) -> u64 {
    let state = types_state(_py);
    init_cached_runtime_class(
        _py,
        &state.capsule_class,
        crate::NameId::PyCapsule.as_str(),
        crate::builtins::types::RuntimeClassLayout {
            semantics: ClassSemanticPolicy::static_type(false),
            native_module: None,
            layout_size: std::mem::size_of::<InstanceDictTail>() as i64,
            native_state: Some(crate::object::ObjectShapeId::Plain),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy::default()),
        },
        &[],
    )
}

pub(crate) fn cell_class(_py: &PyToken<'_>) -> u64 {
    let state = types_state(_py);
    let methods = [
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::DunderNew,
            NativeCallableKind::Constructor,
            fn_ref!(molt_types_cell_new),
            2,
            RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderRepr,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(cell_repr),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderEq,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_cell_eq),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderNe,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_cell_ne),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderLt,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_cell_lt),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderLe,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_cell_le),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderGt,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_cell_gt),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderGe,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_cell_ge),
            2,
        ),
    ];
    init_cached_runtime_class_configured(
        _py,
        &state.cell_class,
        crate::NameId::Cell.as_str(),
        crate::builtins::types::RuntimeClassLayout {
            semantics: ClassSemanticPolicy::static_type(false),
            native_module: None,
            layout_size: std::mem::size_of::<CellPayload>() as i64,
            native_state: Some(crate::object::ObjectShapeId::Plain),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy::default()),
        },
        |class_bits, dict_ptr| {
            if !configure_runtime_class_methods(_py, class_bits, dict_ptr, &methods)
                || !set_class_method(
                    _py,
                    dict_ptr,
                    crate::NameId::DunderHash,
                    MoltObject::none().bits(),
                )
            {
                return false;
            }
            let getter = builtin_func_bits(
                _py,
                NativeCallableSpec::function(&state.cell_contents_get_fn),
                fn_ref!(molt_types_cell_contents_get),
                2,
            );
            let setter = builtin_func_bits(
                _py,
                NativeCallableSpec::function(&state.cell_contents_set_fn),
                fn_ref!(molt_types_cell_contents_set),
                3,
            );
            let deleter = builtin_func_bits(
                _py,
                NativeCallableSpec::function(&state.cell_contents_delete_fn),
                fn_ref!(molt_types_cell_contents_delete),
                2,
            );
            if [getter, setter, deleter]
                .into_iter()
                .any(|bits| bits == 0 || exception_pending(_py))
            {
                return false;
            }
            let Some(name) = crate::NameId::CellContents.owned_bits(_py) else {
                return false;
            };
            let descriptor = alloc_native_descriptor(
                _py,
                NativeDescriptorSpec {
                    flavor: NativeDescriptorFlavor::GetSet,
                    operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                    owner: class_bits,
                    name,
                    doc: MoltObject::none().bits(),
                    getter,
                    setter,
                    deleter,
                },
            );
            dec_ref_bits(_py, name);
            if descriptor == 0 || exception_pending(_py) {
                return false;
            }
            let published =
                set_class_method(_py, dict_ptr, crate::NameId::CellContents, descriptor);
            dec_ref_bits(_py, descriptor);
            published
        },
    )
}

/// The arguments of a native constructor whose class admits no subclass that
/// declares its own layout: the class is `owner`.
fn constructor_arguments<'a, 'py>(
    py: &'a PyToken<'py>,
    name: crate::NameId,
    owner: u64,
    [args, kwargs]: [u64; 2],
) -> Option<crate::builtins::native_arguments::NativeArguments<'a, 'py>> {
    use crate::builtins::native_arguments::NativeArguments;
    let call = NativeArguments::read(py, name.as_str(), args, kwargs)?;
    if owner == 0 {
        return None;
    }
    call.new_receiver(py, owner)?;
    Some(call)
}

/// CPython's `method_new`, after its class.
pub(crate) fn explicit_method(py: &PyToken<'_>, function: u64, receiver: u64) -> u64 {
    let refuse = |text| raise_exception(py, BuiltinExc::TypeError, text);
    if !crate::builtins::callable::is_callable_impl(py, function) {
        return refuse("first argument must be callable");
    }
    if obj_from_bits(receiver).is_none() {
        return refuse("instance must not be None");
    }
    crate::builtins::functions::explicit_bound_method_new(py, function, receiver)
}

pub(crate) extern "C" fn method_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let name = crate::NameId::Method;
        let Some(call) = constructor_arguments(py, name, method_class(py), [args, kwargs]) else {
            return MoltObject::none().bits();
        };
        if !call.keyword_view().is_empty() {
            let text = "method() takes no keyword arguments";
            return raise_exception(py, BuiltinExc::TypeError, text);
        }
        let &[function, receiver] = call.values() else {
            let text = molt_obj_model::argument_diagnostics::ArgumentDiagnostics::named("method")
                .positional_range(2, 2, call.values().len());
            return raise_exception(py, BuiltinExc::TypeError, &text);
        };
        explicit_method(py, function, receiver)
    })
}

fn repr_bytes(py: &PyToken<'_>, value: u64) -> Option<Vec<u8>> {
    let repr = molt_repr_from_obj_attached_body(py, value);
    let _owner = obj_from_bits(repr)
        .as_ptr()
        .map(|ptr| crate::PtrDropGuard::new(py, ptr));
    if exception_pending(py) {
        return None;
    }
    unsafe {
        crate::object::ops_format::with_string_bytes(obj_from_bits(repr), |text| text.to_vec())
    }
}

/// CPython's `method_repr`: the qualified name of the function, else its name.
/// `None`: an exception is pending.
pub(crate) fn bound_method_repr(py: &PyToken<'_>, method: *mut u8) -> Option<Vec<u8>> {
    let (function, receiver) = unsafe {
        (
            crate::bound_method_func_bits(method),
            crate::bound_method_self_bits(method),
        )
    };
    let missing = missing_bits(py);
    let mut label = b"?".to_vec();
    for name in [crate::NameId::DunderQualname, crate::NameId::DunderName] {
        let name = name.owned_bits(py)?;
        let found = molt_getattr_builtin_attached_body(py, function, name, missing);
        dec_ref_bits(py, name);
        if exception_pending(py) {
            return None;
        }
        if found == missing {
            dec_ref_bits(py, found);
            continue;
        }
        let text = unsafe {
            crate::object::ops_format::with_string_bytes(obj_from_bits(found), |text| text.to_vec())
        };
        dec_ref_bits(py, found);
        // A name of another type leaves the question mark.
        if let Some(text) = text {
            label = text;
        }
        break;
    }
    let receiver = repr_bytes(py, receiver)?;
    Some([b"<bound method ", &label[..], b" of ", &receiver[..], b">"].concat())
}

fn string_result(py: &PyToken<'_>, text: Option<Vec<u8>>) -> u64 {
    let text = text.map(|text| alloc_string(py, &text));
    match text {
        Some(ptr) if !ptr.is_null() => MoltObject::from_ptr(ptr).bits(),
        _ => MoltObject::none().bits(),
    }
}

pub(crate) extern "C" fn method_repr(__context: u64, self_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let method = obj_from_bits(self_bits).as_ptr().expect("a method");
        string_result(py, bound_method_repr(py, method))
    })
}

/// CPython's `mappingproxy_new_impl`.
pub(crate) extern "C" fn mappingproxy_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let none = MoltObject::none().bits();
        let name = crate::NameId::MappingProxy;
        let class = mappingproxy_class(py);
        let Some(call) = constructor_arguments(py, name, class, [args, kwargs]) else {
            return none;
        };
        let Some(bound) = call.named(py, name.as_str(), ["mapping"], 1) else {
            return none;
        };
        let ([mapping], _owners) = bound.into_parts();
        let mapping = mapping.expect("a required argument");
        mappingproxy_of_checked(py, mapping)
    })
}

/// A proxy of an object that the caller has not proven to be a mapping:
/// the constructor and `PyDictProxy_New`. CPython's
/// `mappingproxy_check_mapping` decides for both.
pub(crate) fn mappingproxy_of_checked(py: &PyToken<'_>, mapping: u64) -> u64 {
    match mappingproxy_admits(py, mapping) {
        Ok(true) => mappingproxy_from_mapping(py, mapping),
        Ok(false) => {
            let actual = crate::builtins::type_names::object_type_name(
                py,
                crate::TypeNameForm::TpName,
                mapping,
            );
            let text = format!("mappingproxy() argument must be a mapping, not {actual}");
            raise_exception(py, BuiltinExc::TypeError, &text)
        }
        Err(()) => MoltObject::none().bits(),
    }
}

pub(crate) fn molt_types_mappingproxy_getitem_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let mapping_bits = unsafe { mappingproxy_mapping_bits(self_ptr) };
        molt_index_attached_body(_py, mapping_bits, key_bits)
    })
}

pub(crate) fn molt_types_mappingproxy_iter_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let mapping_bits = unsafe { mappingproxy_mapping_bits(self_ptr) };
        let iter_bits = molt_iter_attached_body(_py, mapping_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, mapping_bits);
        }
        iter_bits
    })
}

pub(crate) fn molt_types_mappingproxy_len_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let mapping_bits = unsafe { mappingproxy_mapping_bits(self_ptr) };
        molt_len_attached_body(_py, mapping_bits)
    })
}

pub(crate) fn molt_types_mappingproxy_contains_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let mapping_bits = unsafe { mappingproxy_mapping_bits(self_ptr) };
        molt_contains_attached_body(_py, mapping_bits, key_bits)
    })
}

pub(crate) fn molt_types_mappingproxy_get_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let args_ptr = obj_from_bits(args_bits).as_ptr();
        let Some(args_ptr) = args_ptr else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "mappingproxy.get() expects arguments",
            );
        };
        unsafe {
            if object_type_id(args_ptr) != TYPE_ID_TUPLE {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "mappingproxy.get() expects arguments",
                );
            }
        }
        let Some((args_len, key_bits, default_bits)) = (unsafe {
            with_immutable_tuple_slice(args_ptr, |args| {
                let default_bits = args
                    .get(1)
                    .copied()
                    .unwrap_or_else(|| MoltObject::none().bits());
                (args.len(), args.first().copied(), default_bits)
            })
        }) else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "mappingproxy.get() expects arguments",
            );
        };
        if args_len == 0 || args_len > 2 {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                &molt_obj_model::argument_diagnostics::ArgumentDiagnostics {
                    function: Some("get"),
                }
                .positional_range(1, 2, args_len),
            );
        }
        if let Some(kwargs_ptr) = obj_from_bits(kwargs_bits).as_ptr() {
            unsafe {
                if object_type_id(kwargs_ptr) == TYPE_ID_DICT && crate::dict_len(kwargs_ptr) != 0 {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "mappingproxy.get() takes no keyword arguments",
                    );
                }
            }
        }
        let key_bits = key_bits.expect("non-empty mappingproxy.get arguments");
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let mapping_bits = unsafe { mappingproxy_mapping_bits(self_ptr) };
        if obj_from_bits(mapping_bits)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_DICT })
        {
            return molt_dict_get_attached_body(_py, mapping_bits, key_bits, default_bits);
        }
        let Some(name_bits) = crate::NameId::Get.owned_bits(_py) else {
            return MoltObject::none().bits();
        };
        let method =
            molt_getattr_builtin_attached_body(_py, mapping_bits, name_bits, missing_bits(_py));
        dec_ref_bits(_py, name_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if is_missing_bits(_py, method) {
            return raise_exception::<_>(
                _py,
                BuiltinExc::AttributeError,
                crate::NameId::Get.as_str(),
            );
        }
        let result = unsafe { call_callable2(_py, method, key_bits, default_bits) };
        dec_ref_bits(_py, method);
        result
    })
}

fn mappingproxy_call_noargs(_py: &PyToken<'_>, self_bits: u64, name: crate::NameId) -> u64 {
    let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
    let mapping_bits = unsafe { mappingproxy_mapping_bits(self_ptr) };
    let missing = missing_bits(_py);
    let Some(name_bits) = name.owned_bits(_py) else {
        return MoltObject::none().bits();
    };
    let method_bits = molt_getattr_builtin_attached_body(_py, mapping_bits, name_bits, missing);
    dec_ref_bits(_py, name_bits);
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    if method_bits == missing {
        return raise_exception::<_>(_py, BuiltinExc::AttributeError, name.as_str());
    }
    let res_bits = unsafe { call_callable0(_py, method_bits) };
    dec_ref_bits(_py, method_bits);
    res_bits
}

pub(crate) fn molt_types_mappingproxy_keys_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        mappingproxy_call_noargs(_py, self_bits, crate::NameId::Keys)
    })
}

pub(crate) fn molt_types_mappingproxy_items_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        mappingproxy_call_noargs(_py, self_bits, crate::NameId::Items)
    })
}

pub(crate) fn molt_types_mappingproxy_values_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        mappingproxy_call_noargs(_py, self_bits, crate::NameId::Values)
    })
}

pub(crate) fn molt_types_mappingproxy_repr_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let mapping_bits = unsafe { mappingproxy_mapping_bits(self_ptr) };
        let mapping_repr_bits = molt_repr_from_obj_attached_body(_py, mapping_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let mapping_repr =
            string_obj_to_owned(obj_from_bits(mapping_repr_bits)).unwrap_or_default();
        dec_ref_bits(_py, mapping_repr_bits);
        let out = format!("mappingproxy({mapping_repr})");
        let out_ptr = alloc_string(_py, out.as_bytes());
        if out_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(out_ptr).bits()
    })
}

pub(crate) fn molt_types_mappingproxy_setitem_attached_body(
    _py: &crate::PyToken<'_>,
    _self_bits: u64,
    _key_bits: u64,
    _val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "'mappingproxy' object does not support item assignment",
        )
    })
}

pub(crate) fn molt_types_mappingproxy_delitem_attached_body(
    _py: &crate::PyToken<'_>,
    _self_bits: u64,
    _key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "'mappingproxy' object does not support item deletion",
        )
    })
}

// These methods delegate to the same mapping retained by the read-only view.
// They do not copy the namespace or publish a second C proxy representation.
fn mappingproxy_admits(py: &PyToken<'_>, mapping: u64) -> Result<bool, ()> {
    unsafe {
        let roots = builtin_classes(py);
        for excluded in [roots.list, roots.tuple] {
            match crate::object::class_layout::try_is_real_instance(py, mapping, excluded) {
                Ok(true) => return Ok(false),
                Ok(false) => {}
                Err(()) => {
                    crate::cpython_abi_hooks::propagate_native_failure(
                        py,
                        "mappingproxy receiver admission",
                    );
                    return Err(());
                }
            }
        }
        crate::object::ops::value_supports_mp_subscript(py, mapping)
    }
}

pub(crate) extern "C" fn mappingproxy_copy(__context: u64, self_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        mappingproxy_call_noargs(py, self_bits, crate::NameId::Copy)
    })
}

pub(crate) extern "C" fn mappingproxy_reversed(__context: u64, self_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, _py, {
        let pointer = obj_from_bits(self_bits).as_ptr().unwrap();
        crate::molt_reversed_builtin_attached_body(_py, unsafe {
            mappingproxy_mapping_bits(pointer)
        })
    })
}

pub(crate) extern "C" fn mappingproxy_str(__context: u64, self_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::molt_str_from_obj_attached_body(__attached_py, mappingproxy_unwrap(self_bits))
}

pub(crate) extern "C" fn mappingproxy_hash(__context: u64, self_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::molt_hash_builtin_attached_body(__attached_py, mappingproxy_unwrap(self_bits))
}

pub(crate) extern "C" fn mappingproxy_ior(__context: u64, _self_bits: u64, _other: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            "'|=' is not supported by mappingproxy; use '|' instead",
        )
    })
}

fn mappingproxy_unwrap(bits: u64) -> u64 {
    match obj_from_bits(bits).as_ptr() {
        Some(pointer)
            if crate::object::object_shape_id(pointer)
                == crate::object::ObjectShapeId::TypesMappingProxy =>
        unsafe { mappingproxy_mapping_bits(pointer) },
        _ => bits,
    }
}

pub(crate) extern "C" fn mappingproxy_or(__context: u64, self_bits: u64, other: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::molt_bit_or_attached_body(
        __attached_py,
        mappingproxy_unwrap(self_bits),
        mappingproxy_unwrap(other),
    )
}

pub(crate) extern "C" fn mappingproxy_ror(__context: u64, self_bits: u64, other: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::molt_bit_or_attached_body(
        __attached_py,
        mappingproxy_unwrap(other),
        mappingproxy_unwrap(self_bits),
    )
}

macro_rules! mappingproxy_comparison {
    ($name:ident, $operation:path) => {
        pub(crate) extern "C" fn $name(__context: u64, self_bits: u64, other: u64) -> u64 {
            let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

            $operation(
                __attached_py,
                mappingproxy_unwrap(self_bits),
                mappingproxy_unwrap(other),
            )
        }
    };
}
mappingproxy_comparison!(mappingproxy_eq, crate::molt_eq_attached_body);
mappingproxy_comparison!(mappingproxy_ne, crate::molt_ne_attached_body);
mappingproxy_comparison!(mappingproxy_lt, crate::molt_lt_attached_body);
mappingproxy_comparison!(mappingproxy_le, crate::molt_le_attached_body);
mappingproxy_comparison!(mappingproxy_gt, crate::molt_gt_attached_body);
mappingproxy_comparison!(mappingproxy_ge, crate::molt_ge_attached_body);

/// CPython's `cell_new`.
pub(crate) fn molt_types_cell_new_attached_body(
    _py: &crate::PyToken<'_>,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let name = crate::NameId::Cell;
        let value = constructor_arguments(py, name, cell_class(py), [args, kwargs])
            .and_then(|call| call.positional_only(py, name.as_str(), false));
        let Some(value) = value else {
            return MoltObject::none().bits();
        };
        let ptr = crate::object::cells::alloc_cell(py, value);
        if ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

/// CPython's `cell_repr`.
pub(crate) extern "C" fn cell_repr(__context: u64, self_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let cell = crate::object::cells::cell_ptr_from_bits(self_bits).expect("a cell");
        let value = unsafe { crate::object::cells::cell_value_bits(cell) };
        let content = if is_missing_bits(py, value) {
            "empty".to_string()
        } else {
            let class = crate::builtins::type_names::object_type_name(
                py,
                crate::TypeNameForm::TpName80,
                value,
            );
            let address = obj_from_bits(value)
                .as_ptr()
                .map_or(value, |ptr| ptr as usize as u64);
            format!("{class} object at 0x{address:x}")
        };
        let text = format!("<cell at 0x{:x}: {content}>", cell as usize);
        string_result(py, Some(text.into_bytes()))
    })
}

pub(crate) fn molt_types_cell_contents_get_attached_body(
    _py: &crate::PyToken<'_>,
    _descriptor_bits: u64,
    cell_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(ptr) = crate::object::cells::cell_ptr_from_bits(cell_bits) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected cell");
        };
        let value = unsafe { crate::object::cells::cell_value_bits(ptr) };
        if is_missing_bits(_py, value) {
            return raise_exception::<_>(_py, BuiltinExc::ValueError, "Cell is empty");
        }
        inc_ref_bits(_py, value);
        value
    })
}

pub(crate) fn molt_types_cell_contents_set_attached_body(
    _py: &crate::PyToken<'_>,
    _descriptor_bits: u64,
    cell_bits: u64,
    value_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(ptr) = crate::object::cells::cell_ptr_from_bits(cell_bits) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected cell");
        };
        unsafe { crate::object::cells::cell_replace_value(_py, ptr, value_bits) };
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_types_cell_contents_delete_attached_body(
    _py: &crate::PyToken<'_>,
    _descriptor_bits: u64,
    cell_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(ptr) = crate::object::cells::cell_ptr_from_bits(cell_bits) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected cell");
        };
        unsafe { crate::object::cells::cell_replace_value(_py, ptr, missing_bits(_py)) };
        MoltObject::none().bits()
    })
}

/// CPython's `namespace_new`: it reads the class only. `__init__` answers for
/// the other arguments.
pub(crate) extern "C" fn simplenamespace_new(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let label = crate::NameId::SimpleNamespace.as_str();
        let Some(call) =
            crate::builtins::native_arguments::NativeArguments::read(py, label, args, kwargs)
        else {
            return MoltObject::none().bits();
        };
        let owner = simplenamespace_class(py);
        if owner == 0 {
            return MoltObject::none().bits();
        }
        let Some(class) = call.new_receiver(py, owner) else {
            return MoltObject::none().bits();
        };
        let class = obj_from_bits(class).as_ptr().expect("admitted class");
        unsafe { alloc_instance_for_class(py, class) }
    })
}

/// `PyArg_ValidateKeywordArguments` and `PyDict_Update` on the dictionary of the
/// namespace: a wrong key leaves it as it was. Neither subclass setters nor data
/// descriptors take part.
unsafe fn simplenamespace_update(py: &PyToken<'_>, namespace: *mut u8, source: u64) -> bool {
    use crate::object::ops_dict::{DictSnapshotKind, dict_snapshot};
    let source = obj_from_bits(source).as_ptr().expect("a dictionary");
    let Some(entries) = (unsafe { dict_snapshot(py, source, DictSnapshotKind::Entries) }) else {
        return false;
    };
    let entries = entries.as_chunks::<2>().0;
    let is_str = |key| {
        obj_from_bits(key)
            .as_ptr()
            .is_some_and(|key| unsafe { object_type_id(key) } == TYPE_ID_STRING)
    };
    if !entries.iter().all(|pair| is_str(pair[0])) {
        raise_exception::<()>(py, BuiltinExc::TypeError, "keywords must be strings");
        return false;
    }
    entries.iter().all(|pair| unsafe {
        crate::object::field_storage::set_item(py, namespace, pair[0], pair[1]).is_ok()
    })
}

/// CPython's `namespace_init`. 3.13 added the one positional argument.
pub(crate) fn molt_types_simplenamespace_init_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let none = MoltObject::none().bits();
        let Some(namespace) = obj_from_bits(self_bits).as_ptr() else {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "SimpleNamespace requires a namespace receiver",
            );
        };
        let arguments = obj_from_bits(args_bits).as_ptr().expect("*args");
        let Some(arguments) = (unsafe { crate::object::seq_access::pin_tuple(py, arguments) })
        else {
            return raise_exception(py, BuiltinExc::SystemError, "*args is not a tuple");
        };
        if !arguments.is_empty() && !crate::object::ops_sys::runtime_target_at_least(py, 3, 13) {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "no positional arguments expected",
            );
        }
        if arguments.len() > 1 {
            let mut text = crate::builtins::classes::class_short_name(type_of_bits(py, self_bits));
            text.extend(
                molt_obj_model::argument_diagnostics::ArgumentDiagnostics::named("")
                    .positional_range(0, 1, arguments.len())
                    .into_bytes(),
            );
            return crate::builtins::exceptions::raise_exception_bytes(
                py,
                BuiltinExc::TypeError,
                &text,
            );
        }
        if let Some(&source) = arguments.first() {
            // `dict(source)`, whose keys, items and iteration can be Python.
            let mapping =
                crate::builtins::containers_alloc::molt_dict_from_obj_attached_body(py, source);
            if exception_pending(py) {
                return none;
            }
            let updated = unsafe { simplenamespace_update(py, namespace, mapping) };
            dec_ref_bits(py, mapping);
            if !updated {
                return none;
            }
        }
        if !obj_from_bits(kwargs_bits).is_none() {
            unsafe { simplenamespace_update(py, namespace, kwargs_bits) };
        }
        none
    })
}

// CPython v3.13.9/v3.14.0 Objects/namespaceobject.c: namespace_replace.
// Call the actual subtype without arguments, then update the actual dictionaries;
// subclass __setattr__ and data descriptors do not participate.
pub(crate) fn molt_types_simplenamespace_replace_attached_body(
    _py: &crate::PyToken<'_>,
    args_bits: u64,
    kwargs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(call) = crate::builtins::native_arguments::NativeArguments::read(
            py,
            crate::NameId::DunderReplace.as_str(),
            args_bits,
            kwargs_bits,
        ) else {
            return MoltObject::none().bits();
        };
        let Some(self_bits) = call.receiver(py) else {
            return MoltObject::none().bits();
        };
        if !call.values().is_empty() {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "__replace__() takes no positional arguments",
            );
        }
        let class = type_of_bits(py, self_bits);
        let result = unsafe { call_callable0(py, class) };
        if exception_pending(py) {
            return result;
        }
        let Some(result_ptr) = obj_from_bits(result).as_ptr() else {
            return result;
        };
        let result_owner = crate::PtrDropGuard::new(py, result_ptr);
        let source_ptr = obj_from_bits(self_bits)
            .as_ptr()
            .expect("namespace descriptor receiver");
        for dictionary in [unsafe { instance_dict_bits(source_ptr) }, kwargs_bits] {
            let Some(ptr) = obj_from_bits(dictionary).as_ptr() else {
                continue;
            };
            let Some(entries) = (unsafe {
                crate::object::ops_dict::dict_snapshot(
                    py,
                    ptr,
                    crate::object::ops_dict::DictSnapshotKind::Entries,
                )
            }) else {
                return MoltObject::none().bits();
            };
            for pair in entries.as_chunks::<2>().0 {
                if unsafe {
                    crate::object::field_storage::set_item(py, result_ptr, pair[0], pair[1])
                }
                .is_err()
                {
                    return MoltObject::none().bits();
                }
            }
        }
        inc_ref_bits(py, result);
        drop(result_owner);
        result
    })
}

/// CPython's `namespace_repr`: the names of the start, each with its value of now.
unsafe fn simplenamespace_repr(py: &PyToken<'_>, namespace: *mut u8) -> Option<Vec<u8>> {
    use crate::object::ops_dict::{DictSnapshotKind, dict_snapshot};
    use crate::object::ops_format::string_obj_bytes;
    let class = type_of_bits(py, MoltObject::from_ptr(namespace).bits());
    let mut text = if class == simplenamespace_class(py) {
        b"namespace".to_vec()
    } else {
        crate::builtins::classes::class_tp_name(py, class)
    };
    let guard = crate::object::ops_format::ReprGuard::new(py, namespace);
    if !guard.active() {
        text.extend(b"(...)");
        return (!exception_pending(py)).then_some(text);
    }
    text.push(b'(');
    let opened = text.len();
    if let Some(dictionary) = obj_from_bits(unsafe { instance_dict_bits(namespace) }).as_ptr() {
        inc_ref_bits(py, MoltObject::from_ptr(dictionary).bits());
        let _dictionary = crate::PtrDropGuard::new(py, dictionary);
        let entries = unsafe { dict_snapshot(py, dictionary, DictSnapshotKind::Entries) }?;
        for pair in entries.as_chunks::<2>().0 {
            let Some(name) = string_obj_bytes(obj_from_bits(pair[0])).filter(|n| !n.is_empty())
            else {
                continue;
            };
            let Some(value) =
                unsafe { crate::object::ops::dict_get_in_place(py, dictionary, pair[0]) }.ok()?
            else {
                continue;
            };
            inc_ref_bits(py, value);
            let shown = molt_repr_from_obj_attached_body(py, value);
            dec_ref_bits(py, value);
            let bytes = string_obj_bytes(obj_from_bits(shown));
            dec_ref_bits(py, shown);
            if exception_pending(py) {
                return None;
            }
            if text.len() > opened {
                text.extend(b", ");
            }
            text.extend(name);
            text.push(b'=');
            text.extend(bytes?);
        }
    }
    text.push(b')');
    Some(text)
}

pub(crate) fn molt_types_simplenamespace_repr_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let namespace = obj_from_bits(self_bits).as_ptr().unwrap();
        let Some(text) = (unsafe { simplenamespace_repr(_py, namespace) }) else {
            return MoltObject::none().bits();
        };
        let text = alloc_string(_py, &text);
        if text.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(text).bits()
    })
}

pub(crate) fn molt_types_simplenamespace_eq_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    other_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let other_ptr = obj_from_bits(other_bits).as_ptr();
        let Some(other_ptr) = other_ptr else {
            return crate::builtins::methods::not_implemented_bits(_py);
        };
        let self_class = unsafe { object_class_bits(self_ptr) };
        let other_class = unsafe { object_class_bits(other_ptr) };
        if self_class == 0 || other_class == 0 || self_class != other_class {
            return crate::builtins::methods::not_implemented_bits(_py);
        }
        let self_dict_bits = unsafe { instance_dict_bits(self_ptr) };
        let other_dict_bits = unsafe { instance_dict_bits(other_ptr) };
        if self_dict_bits == 0 && other_dict_bits == 0 {
            return MoltObject::from_bool(true).bits();
        }
        let mut created = Vec::new();
        let left_bits = if self_dict_bits == 0 {
            let dict_ptr = alloc_dict_with_pairs(_py, &[]);
            if dict_ptr.is_null() {
                return MoltObject::none().bits();
            }
            let bits = MoltObject::from_ptr(dict_ptr).bits();
            created.push(bits);
            bits
        } else {
            self_dict_bits
        };
        let right_bits = if other_dict_bits == 0 {
            let dict_ptr = alloc_dict_with_pairs(_py, &[]);
            if dict_ptr.is_null() {
                for bits in created.iter() {
                    dec_ref_bits(_py, *bits);
                }
                return MoltObject::none().bits();
            }
            let bits = MoltObject::from_ptr(dict_ptr).bits();
            created.push(bits);
            bits
        } else {
            other_dict_bits
        };
        let eq_bits = molt_eq_attached_body(_py, left_bits, right_bits);
        for bits in created.iter() {
            dec_ref_bits(_py, *bits);
        }
        eq_bits
    })
}

/// The words of a payload that holds only boxed values.
unsafe fn boxed_words<'a>(
    shape: crate::object::ObjectShapeId,
    ptr: *mut u8,
) -> Option<&'a mut [u64]> {
    use crate::object::ObjectShapeId as Shape;
    use molt_codegen_abi as abi;
    let bytes = match shape {
        Shape::TypesTypingParameter => size_of::<abi::TypingParameterPayload>(),
        Shape::TypesTypingAlias => size_of::<abi::TypingAliasPayload>(),
        Shape::TypesTypingSingle => size_of::<abi::TypingSinglePayload>(),
        Shape::TypesTemplate => size_of::<abi::TemplatePayload>(),
        Shape::TypesInterpolation => size_of::<abi::InterpolationPayload>(),
        Shape::TypesTemplateIterator => size_of::<abi::TemplateIteratorPayload>(),
        _ => return None,
    };
    Some(unsafe { std::slice::from_raw_parts_mut(ptr.cast(), bytes / size_of::<u64>()) })
}

pub(crate) unsafe fn types_visit_owned_edges(
    shape: crate::object::ObjectShapeId,
    ptr: *mut u8,
    mut visit: impl FnMut(u64),
) {
    if let Some(words) = unsafe { boxed_words(shape, ptr) } {
        return words.iter().copied().for_each(visit);
    }
    match shape {
        crate::object::ObjectShapeId::TypesMappingProxy => {
            visit(unsafe { mappingproxy_mapping_bits(ptr) });
        }
        crate::object::ObjectShapeId::TypesSentinel => unsafe {
            super::sentinel::visit_owned_edges(ptr, visit);
        },
        crate::object::ObjectShapeId::TypesFrame => unsafe {
            crate::builtins::frames::frame_object_visit(ptr, visit);
        },
        crate::object::ObjectShapeId::TypesFrameLocalsProxy => unsafe {
            crate::builtins::frames::frame_locals_proxy_visit(ptr, visit);
        },
        crate::object::ObjectShapeId::TypesTokenizerIterator => unsafe {
            crate::builtins::functions::tokenizer_visit(ptr, visit);
        },
        _ => unreachable!("non-types object shape"),
    }
}

pub(crate) unsafe fn types_detach_owned_edges(
    shape: crate::object::ObjectShapeId,
    ptr: *mut u8,
    mut detach: impl FnMut(u64),
) {
    if let Some(words) = unsafe { boxed_words(shape, ptr) } {
        return words.iter_mut().map(std::mem::take).for_each(detach);
    }
    match shape {
        crate::object::ObjectShapeId::TypesMappingProxy => unsafe {
            let old = std::mem::replace(
                &mut (*ptr.cast::<MappingProxyPayload>()).mapping,
                MoltObject::none().bits(),
            );
            detach(old);
        },
        crate::object::ObjectShapeId::TypesSentinel => unsafe {
            super::sentinel::detach_owned_edges(ptr, detach);
        },
        crate::object::ObjectShapeId::TypesFrame => unsafe {
            crate::builtins::frames::frame_object_detach(ptr, detach);
        },
        crate::object::ObjectShapeId::TypesFrameLocalsProxy => unsafe {
            crate::builtins::frames::frame_locals_proxy_detach(ptr, detach);
        },
        crate::object::ObjectShapeId::TypesTokenizerIterator => unsafe {
            crate::builtins::functions::tokenizer_detach(ptr, detach);
        },
        _ => unreachable!("non-types object shape"),
    }
}

include!("../../attached_exports_generated/builtins/types/concrete_types.rs");
