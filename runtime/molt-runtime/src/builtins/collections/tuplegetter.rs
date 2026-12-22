//! collections._tuplegetter owns a nullable doc reference and a signed ordinal.
//! Its instance is a data descriptor; its type's __doc__ is a member descriptor.
use crate::builtins::functions::native_callable::NativeCallableKind;
use crate::builtins::native_arguments::NativeArguments;
use crate::builtins::types::{
    ClassSemanticPolicy, NO_RUNTIME_ARGUMENT_NAMES, NativeDescriptorFlavor, NativeDescriptorSpec,
    RuntimeClassLayout, RuntimeClassMethodSpec, RuntimeMethodSignature,
    configure_runtime_class_methods, init_cached_runtime_class_configured,
};
use crate::*;
use molt_runtime_core::OwnedRuntimeValue;

fn owned<'a>(py: &'a PyToken<'_>, bits: u64) -> OwnedRuntimeValue<'a> {
    unsafe { OwnedRuntimeValue::from_owned_bits(py.core_token(), bits) }
}

fn object_bits(ptr: *mut u8) -> u64 {
    if ptr.is_null() {
        0
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

fn none() -> u64 {
    MoltObject::none().bits()
}

#[repr(C)]
struct TupleGetterPayload {
    /// Zero records a deleted doc.
    doc: u64,
    index: i64,
}

fn payload(bits: u64) -> Option<*mut TupleGetterPayload> {
    obj_from_bits(bits)
        .as_ptr()
        .filter(|&p| unsafe {
            object_type_id(p) == TYPE_ID_OBJECT
                && crate::object::object_shape_id(p)
                    == crate::object::ObjectShapeId::CollectionsTupleGetter
        })
        .map(|ptr| ptr.cast())
}

pub(super) unsafe fn visit(ptr: *mut u8, mut visit: impl FnMut(u64)) {
    let doc = unsafe { (*ptr.cast::<TupleGetterPayload>()).doc };
    if doc != 0 {
        visit(doc);
    }
}

pub(super) unsafe fn detach(ptr: *mut u8, mut detach: impl FnMut(u64)) {
    let doc = unsafe { std::mem::take(&mut (*ptr.cast::<TupleGetterPayload>()).doc) };
    if doc != 0 {
        detach(doc);
    }
}

fn replace_doc(py: &PyToken<'_>, ptr: *mut TupleGetterPayload, new: u64) {
    if new != 0 {
        inc_ref_bits(py, new);
    }
    let previous = unsafe { std::ptr::addr_of_mut!((*ptr).doc).replace(new) };
    if previous != 0 {
        dec_ref_bits(py, previous);
    }
}

pub(crate) fn class(py: &PyToken<'_>) -> u64 {
    let signature = RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true);
    use NativeCallableKind::{Constructor, MethodDescriptor, WrapperDescriptor};
    let methods = [
        RuntimeClassMethodSpec::with_signature(
            NameId::DunderNew,
            Constructor,
            fn_ref!(tuplegetter_new),
            2,
            signature,
        )
        .with_owner_context(),
        RuntimeClassMethodSpec::with_signature(
            NameId::DunderGet,
            WrapperDescriptor,
            fn_ref!(tuplegetter_get),
            2,
            signature,
        ),
        RuntimeClassMethodSpec::fixed(
            NameId::DunderSet,
            WrapperDescriptor,
            fn_ref!(tuplegetter_set),
            3,
        ),
        RuntimeClassMethodSpec::fixed(
            NameId::DunderDelete,
            WrapperDescriptor,
            fn_ref!(tuplegetter_delete),
            2,
        ),
        RuntimeClassMethodSpec::fixed(
            NameId::DunderRepr,
            WrapperDescriptor,
            fn_ref!(tuplegetter_repr),
            1,
        ),
        RuntimeClassMethodSpec::fixed(
            NameId::DunderReduce,
            MethodDescriptor,
            fn_ref!(tuplegetter_reduce),
            1,
        ),
    ];
    init_cached_runtime_class_configured(
        py,
        &runtime_state(py).collections.tuplegetter,
        "_tuplegetter",
        RuntimeClassLayout {
            semantics: ClassSemanticPolicy::heap(true, false),
            native_module: Some("collections"),
            layout_size: size_of::<TupleGetterPayload>() as i64,
            instance_shape: Some(crate::object::ObjectShapeId::CollectionsTupleGetter),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy::default()),
        },
        |class, dict| {
            if !configure_runtime_class_methods(py, class, dict, &methods) {
                return false;
            }
            let Some(key) = NameId::DunderDoc.owned_bits(py) else {
                return false;
            };
            let key = owned(py, key);
            let callback = |key, arity| {
                owned(
                    py,
                    object_bits(crate::builtins::functions::alloc_runtime_function_obj(
                        py, key, arity,
                    )),
                )
            };
            let get = callback(fn_ref!(tuplegetter_doc_get), 2);
            let set = callback(fn_ref!(tuplegetter_doc_set), 3);
            let del = callback(fn_ref!(tuplegetter_doc_delete), 2);
            if get.bits() == 0 || set.bits() == 0 || del.bits() == 0 {
                return false;
            }
            let descriptor = owned(
                py,
                crate::builtins::types::alloc_native_descriptor(
                    py,
                    NativeDescriptorSpec {
                        flavor: NativeDescriptorFlavor::Member,
                        operation: crate::builtins::types::NativeDescriptorSelector::NoSelector,
                        owner: class,
                        name: key.bits(),
                        doc: none(),
                        getter: get.bits(),
                        setter: set.bits(),
                        deleter: del.bits(),
                    },
                ),
            );
            !exception_pending(py)
                && unsafe { dict_set_in_place(py, dict, key.bits(), descriptor.bits()) }
        },
    )
}

pub(crate) extern "C" fn tuplegetter_new(context: u64, owner: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(call) = NativeArguments::read(py, "_tuplegetter", args, kwargs) else {
            return none();
        };
        let Some(class) = call.new_receiver(py, owner) else {
            return none();
        };
        if !call.keyword_view().is_empty() {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "_tuplegetter() takes no keyword arguments",
            );
        }
        let [index, doc] = *call.values() else {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "_tuplegetter expected 2 arguments, got {}",
                    call.values().len()
                ),
            );
        };
        let index = crate::builtins::numbers::index_ssize_from_obj(py, index);
        if exception_pending(py) {
            return none();
        }
        let instance = crate::object::builders::alloc_class_instance(
            py,
            size_of::<TupleGetterPayload>(),
            class,
        );
        let Some(ptr) = obj_from_bits(instance).as_ptr() else {
            return none();
        };
        inc_ref_bits(py, doc);
        unsafe {
            ptr.cast::<TupleGetterPayload>()
                .write(TupleGetterPayload { doc, index });
            crate::object::gc::gc_publish_initialized(py, ptr);
        }
        instance
    })
}

pub(crate) extern "C" fn tuplegetter_get(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(call) = NativeArguments::read(py, "__get__", args, kwargs) else {
            return none();
        };
        let Some(receiver) = call.receiver(py) else {
            return none();
        };
        if !call.keyword_view().is_empty() {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "wrapper __get__() takes no keyword arguments",
            );
        }
        // CPython 3.14 names the method here (Objects/typeobject.c wrap_descr_get).
        let method = if crate::object::ops_sys::runtime_target_minor(py) >= 14 {
            "__get__"
        } else {
            ""
        };
        let (instance, owner) = match call.values() {
            [instance] => (*instance, none()),
            [instance, owner] => (*instance, *owner),
            [] => {
                return raise_exception(
                    py,
                    BuiltinExc::TypeError,
                    &format!("{method} expected at least 1 argument, got 0"),
                );
            }
            values => {
                return raise_exception(
                    py,
                    BuiltinExc::TypeError,
                    &format!(
                        "{method} expected at most 2 arguments, got {}",
                        values.len()
                    ),
                );
            }
        };
        let Some(ptr) = payload(receiver) else {
            return raise_exception(py, BuiltinExc::TypeError, "invalid _tuplegetter receiver");
        };
        if obj_from_bits(instance).is_none() {
            if obj_from_bits(owner).is_none() {
                return raise_exception(
                    py,
                    BuiltinExc::TypeError,
                    "__get__(None, None) is invalid",
                );
            }
            inc_ref_bits(py, receiver);
            return receiver;
        }
        let index = unsafe { (*ptr).index };
        let Some(tuple) = crate::object::tuple_storage::TupleStorage::from_bits(py, instance)
        else {
            if exception_pending(py) {
                return none();
            }
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "descriptor for index '{index}' for tuple subclasses doesn't apply to '{}' object",
                    crate::object::ops::type_name(py, obj_from_bits(instance))
                ),
            );
        };
        let Some(len) = tuple.len() else {
            return none();
        };
        match usize::try_from(index) {
            Ok(i) if i < len => tuple.item(i).unwrap_or_else(none),
            _ => raise_exception(py, BuiltinExc::IndexError, "tuple index out of range"),
        }
    })
}

pub(crate) extern "C" fn tuplegetter_set(
    context: u64,
    _self: u64,
    _instance: u64,
    _value: u64,
) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        raise_exception(py, BuiltinExc::AttributeError, "can't set attribute")
    })
}
pub(crate) extern "C" fn tuplegetter_delete(context: u64, _self: u64, _instance: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        raise_exception(py, BuiltinExc::AttributeError, "can't delete attribute")
    })
}
pub(crate) extern "C" fn tuplegetter_doc_get(context: u64, _descriptor: u64, object: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(ptr) = payload(object) else {
            return raise_exception(py, BuiltinExc::TypeError, "invalid _tuplegetter receiver");
        };
        let doc = unsafe { (*ptr).doc };
        if doc == 0 {
            return none();
        }
        inc_ref_bits(py, doc);
        doc
    })
}
pub(crate) extern "C" fn tuplegetter_doc_set(
    context: u64,
    _descriptor: u64,
    object: u64,
    value: u64,
) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(ptr) = payload(object) else {
            return raise_exception(py, BuiltinExc::TypeError, "invalid _tuplegetter receiver");
        };
        replace_doc(py, ptr, value);
        none()
    })
}
pub(crate) extern "C" fn tuplegetter_doc_delete(context: u64, descriptor: u64, object: u64) -> u64 {
    tuplegetter_doc_set(context, descriptor, object, 0)
}
pub(crate) extern "C" fn tuplegetter_repr(context: u64, object: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(ptr) = payload(object) else {
            return raise_exception(py, BuiltinExc::TypeError, "invalid _tuplegetter receiver");
        };
        let index = unsafe { (*ptr).index };
        let doc = unsafe { (*ptr).doc };
        let mut repr = format!("_tuplegetter({index}, ").into_bytes();
        if doc == 0 {
            repr.extend_from_slice(b"<NULL>");
        } else {
            inc_ref_bits(py, doc);
            let doc = owned(py, doc);
            let text = owned(py, crate::molt_repr_builtin_attached_body(py, doc.bits()));
            if exception_pending(py) {
                return none();
            }
            let Some(bytes) =
                crate::object::ops_format::string_obj_bytes(obj_from_bits(text.bits()))
            else {
                return none();
            };
            repr.extend(bytes);
        }
        repr.push(b')');
        object_bits(alloc_string(py, &repr))
    })
}
pub(crate) extern "C" fn tuplegetter_reduce(context: u64, object: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(ptr) = payload(object) else {
            return raise_exception(py, BuiltinExc::TypeError, "invalid _tuplegetter receiver");
        };
        let ordinal = unsafe { (*ptr).index };
        let doc = unsafe { (*ptr).doc };
        if doc == 0 {
            return raise_exception(
                py,
                BuiltinExc::SystemError,
                "NULL object passed to Py_BuildValue",
            );
        }
        inc_ref_bits(py, doc);
        let doc = owned(py, doc);
        let index = owned(py, crate::builtins::numbers::int_bits_from_i64(py, ordinal));
        if exception_pending(py) {
            return none();
        }
        let args = owned(
            py,
            object_bits(alloc_tuple(py, &[index.bits(), doc.bits()])),
        );
        if args.bits() == 0 {
            return none();
        }
        object_bits(alloc_tuple(py, &[type_of_bits(py, object), args.bits()]))
    })
}
