use molt_codegen_abi::{
    OperatorAttrGetterPayload, OperatorItemGetterPayload, OperatorMethodCallerPayload,
};

use crate::PyToken;
use crate::builtins::functions::native_callable::NativeCallableKind;
use crate::builtins::types::{
    ClassSemanticPolicy, NO_RUNTIME_ARGUMENT_NAMES, RuntimeClassMethodSpec, RuntimeMethodSignature,
    init_cached_runtime_class,
};

pub(super) fn itemgetter_class(_py: &PyToken<'_>) -> u64 {
    let operator = &crate::runtime_state(_py).operator;
    let methods = [
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderCall,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_operator_itemgetter_call),
            2,
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::DunderNew,
            NativeCallableKind::Constructor,
            fn_ref!(molt_operator_itemgetter_new),
            2,
            RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
        )
        .with_owner_context(),
    ];
    init_cached_runtime_class(
        _py,
        &operator.itemgetter_class,
        crate::NameId::Itemgetter.as_str(),
        crate::builtins::types::RuntimeClassLayout {
            semantics: ClassSemanticPolicy::heap(true, false),
            native_module: Some(crate::NameId::OperatorModule.as_str()),
            layout_size: OperatorItemGetterPayload::INSTANCE_BYTES as i64,
            instance_shape: Some(crate::object::ObjectShapeId::OperatorItemGetter),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy::default()),
        },
        &methods,
    )
}

pub(super) fn attrgetter_class(_py: &PyToken<'_>) -> u64 {
    let operator = &crate::runtime_state(_py).operator;
    let methods = [
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderCall,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_operator_attrgetter_call),
            2,
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::DunderNew,
            NativeCallableKind::Constructor,
            fn_ref!(molt_operator_attrgetter_new),
            2,
            RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
        )
        .with_owner_context(),
    ];
    init_cached_runtime_class(
        _py,
        &operator.attrgetter_class,
        crate::NameId::Attrgetter.as_str(),
        crate::builtins::types::RuntimeClassLayout {
            semantics: ClassSemanticPolicy::heap(true, false),
            native_module: Some(crate::NameId::OperatorModule.as_str()),
            layout_size: OperatorAttrGetterPayload::INSTANCE_BYTES as i64,
            instance_shape: Some(crate::object::ObjectShapeId::OperatorAttrGetter),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy::default()),
        },
        &methods,
    )
}

pub(super) fn methodcaller_class(_py: &PyToken<'_>) -> u64 {
    let operator = &crate::runtime_state(_py).operator;
    let methods = [
        RuntimeClassMethodSpec::fixed(
            crate::NameId::DunderCall,
            NativeCallableKind::WrapperDescriptor,
            fn_ref!(molt_operator_methodcaller_call),
            2,
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::DunderNew,
            NativeCallableKind::Constructor,
            fn_ref!(molt_operator_methodcaller_new),
            2,
            RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
        )
        .with_owner_context(),
    ];
    init_cached_runtime_class(
        _py,
        &operator.methodcaller_class,
        crate::NameId::Methodcaller.as_str(),
        crate::builtins::types::RuntimeClassLayout {
            semantics: ClassSemanticPolicy::heap(true, false),
            native_module: Some(crate::NameId::OperatorModule.as_str()),
            layout_size: OperatorMethodCallerPayload::INSTANCE_BYTES as i64,
            instance_shape: Some(crate::object::ObjectShapeId::OperatorMethodCaller),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy::default()),
        },
        &methods,
    )
}
