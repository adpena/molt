//! The Python 3.15 sentinel type. Its three owned fields participate in the
//! ordinary managed object's traversal and retirement.

use super::NativeDescriptorSelector;
use super::native_descriptors::{
    NativeDescriptorFlavor, NativeDescriptorSpec, alloc_native_descriptor,
};
use super::{
    ClassSemanticPolicy, RuntimeClassLayout, RuntimeClassMethodSpec as Method,
    configure_runtime_class_methods, init_cached_runtime_class_configured, types_state,
};
use crate::builtins::functions::native_callable::{NativeCallableKind as Kind, NativeCallableSpec};
use crate::builtins::native_arguments::{NativeArguments, bind_named};
use crate::object::ObjectShapeId;
use crate::object::class_storage::ClassSlotPolicy;
use crate::object::layout::native_descriptor_operation;
use crate::*;
use molt_codegen_abi::{SentinelMember, SentinelPayload};

pub(crate) fn is_sentinel(ptr: *mut u8) -> bool {
    (unsafe { object_type_id(ptr) }) == TYPE_ID_OBJECT
        && crate::object::object_shape_id(ptr) == ObjectShapeId::TypesSentinel
}

pub(crate) unsafe fn visit_owned_edges(ptr: *mut u8, mut visit: impl FnMut(u64)) {
    let sentinel = unsafe { &*ptr.cast::<SentinelPayload>() };
    for bits in sentinel.owned_values() {
        visit(bits);
    }
}

pub(crate) unsafe fn detach_owned_edges(ptr: *mut u8, mut detach: impl FnMut(u64)) {
    let sentinel = unsafe { &mut *ptr.cast::<SentinelPayload>() };
    for slot in sentinel.owned_slots() {
        detach(std::mem::take(slot));
    }
}

fn install_member(py: &PyToken<'_>, owner: u64, dict: *mut u8, member: SentinelMember) -> bool {
    let name = match member {
        SentinelMember::Name => NameId::DunderName,
        SentinelMember::Module => NameId::DunderModule,
    };
    let key = name.bits(py);
    if key == 0 {
        return false;
    }
    let mut callbacks = [MoltObject::none().bits(); 3];
    callbacks[0] = crate::builtins::methods::alloc_builtin_function(py, fn_ref!(sentinel_get), 2);
    if matches!(member, SentinelMember::Module) && !exception_pending(py) {
        callbacks[1] =
            crate::builtins::methods::alloc_builtin_function(py, fn_ref!(sentinel_set), 3);
        if !exception_pending(py) {
            callbacks[2] =
                crate::builtins::methods::alloc_builtin_function(py, fn_ref!(sentinel_delete), 2);
        }
    }
    let mut installed = false;
    if !exception_pending(py) && !callbacks.contains(&0) {
        let value = alloc_native_descriptor(
            py,
            NativeDescriptorSpec {
                flavor: NativeDescriptorFlavor::Member,
                operation: NativeDescriptorSelector::Sentinel(member),
                owner,
                name: key,
                doc: MoltObject::none().bits(),
                getter: callbacks[0],
                setter: callbacks[1],
                deleter: callbacks[2],
            },
        );
        installed = !exception_pending(py) && unsafe { dict_set_in_place(py, dict, key, value) };
        dec_ref_bits(py, value);
    }
    for callback in callbacks {
        dec_ref_bits(py, callback);
    }
    installed
}

pub(crate) fn sentinel_class(py: &PyToken<'_>) -> u64 {
    let methods = [
        Method::fixed(
            NameId::DunderOr,
            Kind::WrapperDescriptor,
            fn_ref!(sentinel_or),
            2,
        ),
        Method::fixed(
            NameId::DunderRor,
            Kind::WrapperDescriptor,
            fn_ref!(sentinel_ror),
            2,
        ),
        Method::fixed(
            NameId::DunderRepr,
            Kind::WrapperDescriptor,
            fn_ref!(sentinel_repr),
            1,
        ),
        Method::fixed(
            NameId::DunderCopy,
            Kind::MethodDescriptor,
            fn_ref!(sentinel_copy),
            1,
        ),
        Method::fixed(
            NameId::DunderDeepcopy,
            Kind::MethodDescriptor,
            fn_ref!(sentinel_deepcopy),
            2,
        ),
        Method::fixed(
            NameId::DunderReduce,
            Kind::MethodDescriptor,
            fn_ref!(sentinel_reduce),
            1,
        ),
    ];
    init_cached_runtime_class_configured(
        py,
        &types_state(py).sentinel_class,
        "sentinel",
        RuntimeClassLayout {
            semantics: ClassSemanticPolicy::static_type(false),
            native_module: None,
            layout_size: SentinelPayload::INSTANCE_BYTES as i64,
            instance_shape: Some(ObjectShapeId::TypesSentinel),
            native_slots: Some(ClassSlotPolicy::default()),
        },
        |owner, dict| {
            let constructor = crate::builtins::methods::builtin_variadic_func_bits(
                py,
                NativeCallableSpec::constructor(owner),
                fn_ref!(sentinel_new),
            );
            let installed = constructor != 0
                && !exception_pending(py)
                && super::set_class_method(py, dict, NameId::DunderNew, constructor);
            let doc = alloc_string(py, b"Create a unique sentinel object with the given name.");
            if doc.is_null() {
                return false;
            }
            let doc = MoltObject::from_ptr(doc).bits();
            let name = NameId::DunderDoc.bits(py);
            let documented = name != 0 && unsafe { dict_set_in_place(py, dict, name, doc) };
            dec_ref_bits(py, doc);
            installed
                && documented
                && configure_runtime_class_methods(py, owner, dict, &methods)
                && install_member(py, owner, dict, SentinelMember::Name)
                && install_member(py, owner, dict, SentinelMember::Module)
        },
    )
}

fn caller_module(py: &PyToken<'_>) -> Result<u64, ()> {
    use crate::builtins::frames::sentinel_caller;
    use crate::object::function_metadata::FunctionMetadataField;
    let (function, globals) = sentinel_caller(py);
    if let Some(function) = function {
        let module = unsafe {
            crate::call::function::function_metadata_bits(
                py,
                function,
                FunctionMetadataField::Module,
            )
        };
        inc_ref_bits(py, module);
        return Ok(module);
    }
    if globals == 0 {
        return Ok(MoltObject::none().bits());
    }
    let Some(storage) = crate::builtins::frames::globals_namespace_storage_bits(py, globals)?
    else {
        return Ok(MoltObject::none().bits());
    };
    let name = NameId::DunderName.bits(py);
    if name == 0 {
        return Err(());
    }
    Ok(
        crate::builtins::modules::lookup_namespace_item(py, storage, name)?
            .unwrap_or_else(|| MoltObject::none().bits()),
    )
}

// This uses physical Unicode storage so str subclasses retain their identity
// without consulting a potentially overridden __class__.
fn is_string(bits: u64) -> bool {
    obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
}

pub(crate) extern "C" fn sentinel_new(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let none = MoltObject::none().bits();
        let Some(call) = NativeArguments::read(py, "sentinel", args, kwargs) else {
            return none;
        };
        let owner = sentinel_class(py);
        if owner == 0 || call.new_receiver(py, owner).is_none() {
            return none;
        }
        let values = call.values();
        let total = values.len() + call.keyword_pairs().count();
        if total > 2 {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!("sentinel() takes at most 2 arguments ({total} given)"),
            );
        }
        let [name] = values else {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "sentinel() takes exactly 1 positional argument ({} given)",
                    values.len()
                ),
            );
        };
        let Some(bound) = bind_named(py, "sentinel", values, call.keyword_view(), ["", "repr"], 1)
        else {
            return none;
        };
        if !is_string(*name) {
            let given = obj_from_bits(*name);
            let given = if given.is_none() {
                "None".into()
            } else {
                type_name(py, given)
            };
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!("sentinel() argument 1 must be str, not {given}"),
            );
        }
        let representation = bound[1].unwrap_or(none);
        if representation != none && !is_string(representation) {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "sentinel() argument 'repr' must be str or None, not {}",
                    type_name(py, obj_from_bits(representation))
                ),
            );
        }
        let Ok(module) = caller_module(py) else {
            return none;
        };
        let result = crate::object::builders::alloc_class_instance(
            py,
            SentinelPayload::INSTANCE_BYTES,
            owner,
        );
        let Some(ptr) = obj_from_bits(result).as_ptr() else {
            dec_ref_bits(py, module);
            return none;
        };
        inc_ref_bits(py, *name);
        inc_ref_bits(py, representation);
        unsafe {
            ptr.cast::<SentinelPayload>().write(SentinelPayload {
                name: *name,
                module,
                representation,
            });
            crate::object::gc::gc_publish_initialized(py, ptr);
        }
        result
    })
}

fn instance(py: &PyToken<'_>, bits: u64) -> Option<*mut SentinelPayload> {
    if let Some(ptr) = obj_from_bits(bits).as_ptr().filter(|&ptr| is_sentinel(ptr)) {
        return Some(ptr.cast());
    }
    raise_exception::<()>(
        py,
        BuiltinExc::TypeError,
        "sentinel method requires a sentinel",
    );
    None
}

pub(crate) extern "C" fn sentinel_repr(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let none = MoltObject::none().bits();
        let Some(ptr) = instance(py, value) else {
            return none;
        };
        let field = unsafe { &*ptr };
        let bits = if field.representation == none {
            field.name
        } else {
            field.representation
        };
        inc_ref_bits(py, bits);
        bits
    })
}

pub(crate) extern "C" fn sentinel_copy(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        if instance(py, value).is_none() {
            return MoltObject::none().bits();
        }
        inc_ref_bits(py, value);
        value
    })
}

pub(crate) extern "C" fn sentinel_deepcopy(context: u64, value: u64, _memo: u64) -> u64 {
    sentinel_copy(context, value)
}

pub(crate) extern "C" fn sentinel_reduce(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(ptr) = instance(py, value) else {
            return MoltObject::none().bits();
        };
        let bits = unsafe { (*ptr).name };
        inc_ref_bits(py, bits);
        bits
    })
}

pub(crate) extern "C" fn sentinel_get(context: u64, descriptor: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(ptr) = instance(py, value) else {
            return MoltObject::none().bits();
        };
        let operation = obj_from_bits(descriptor)
            .as_ptr()
            .and_then(|ptr| unsafe { native_descriptor_operation(ptr) });
        let bits = match operation {
            Some(NativeDescriptorSelector::Sentinel(SentinelMember::Name)) => unsafe {
                (*ptr).name
            },
            Some(NativeDescriptorSelector::Sentinel(SentinelMember::Module)) => unsafe {
                (*ptr).module
            },
            _ => return raise_exception(py, BuiltinExc::SystemError, "invalid sentinel member"),
        };
        if bits == 0 {
            return raise_exception(
                py,
                BuiltinExc::AttributeError,
                "'sentinel' object has no attribute '__module__'",
            );
        }
        inc_ref_bits(py, bits);
        bits
    })
}

pub(crate) extern "C" fn sentinel_set(
    context: u64,
    _descriptor: u64,
    value: u64,
    module: u64,
) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        if let Some(ptr) = instance(py, value) {
            inc_ref_bits(py, module);
            let previous = unsafe { std::mem::replace(&mut (*ptr).module, module) };
            dec_ref_bits(py, previous);
        }
        MoltObject::none().bits()
    })
}

pub(crate) extern "C" fn sentinel_delete(context: u64, _descriptor: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        if let Some(ptr) = instance(py, value) {
            let previous = unsafe { std::mem::take(&mut (*ptr).module) };
            if previous == 0 {
                return raise_exception(
                    py,
                    BuiltinExc::AttributeError,
                    crate::NameId::DunderModule.as_str(),
                );
            }
            dec_ref_bits(py, previous);
        }
        MoltObject::none().bits()
    })
}

pub(crate) extern "C" fn sentinel_or(context: u64, value: u64, other: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        crate::object::ops_arith::union_slot_result(py, value, other)
    })
}

pub(crate) extern "C" fn sentinel_ror(context: u64, value: u64, other: u64) -> u64 {
    sentinel_or(context, other, value)
}
