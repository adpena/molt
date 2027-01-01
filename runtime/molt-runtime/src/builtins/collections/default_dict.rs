//! `collections.defaultdict`: a dict subclass with one more word.
//!
//! The word sits in front of the dict storage that every dict subclass has, so
//! lookup, iteration and update are the ordinary dict operations. A missing key
//! reaches `__missing__` through the ordinary subscript path.
use super::{fixed, none, object_bits, owned, variadic};
use crate::builtins::classes::class_short_name;
use crate::builtins::functions::native_callable::NativeCallableKind as Kind;
use crate::builtins::methods::not_implemented_bits;
use crate::builtins::native_arguments::NativeArguments;
use crate::builtins::types::native_constructors::dict_init;
use crate::builtins::types::native_descriptors::{
    AttributeCallbacks, NativeAttribute, publish_attribute,
};
use crate::builtins::types::{
    ClassSemanticPolicy, NativeDescriptorFlavor, NativeDescriptorSelector, RuntimeClassLayout,
    configure_runtime_class_methods, init_cached_runtime_class_with_bases,
};
use crate::object::ObjectShapeId;
use crate::object::ops_format::{ReprGuard, dict_repr_slot, string_obj_bytes};
use crate::*;

/// Zero means that no factory was given, or that it was deleted.
#[repr(C)]
struct DefaultDict {
    factory: u64,
}

pub(super) unsafe fn visit(ptr: *mut u8, mut visit: impl FnMut(u64)) {
    let factory = unsafe { (*ptr.cast::<DefaultDict>()).factory };
    if factory != 0 {
        visit(factory);
    }
}

pub(super) unsafe fn detach(ptr: *mut u8, mut detach: impl FnMut(u64)) {
    let factory = unsafe { std::mem::take(&mut (*ptr.cast::<DefaultDict>()).factory) };
    if factory != 0 {
        detach(factory);
    }
}

fn payload(bits: u64) -> Option<*mut DefaultDict> {
    super::shaped(bits, ObjectShapeId::CollectionsDefaultDict)
}

fn receiver(py: &PyToken<'_>, bits: u64) -> Option<*mut DefaultDict> {
    payload(bits).or_else(|| {
        raise_exception(
            py,
            BuiltinExc::TypeError,
            "descriptor requires a 'collections.defaultdict' object",
        )
    })
}

/// The factory, or None's bits. The dict keeps the reference.
fn factory(dict: *mut DefaultDict) -> u64 {
    match unsafe { (*dict).factory } {
        0 => none(),
        factory => factory,
    }
}

/// Installs a factory. The old one is released after the new one is visible.
fn set_factory(py: &PyToken<'_>, dict: *mut DefaultDict, factory: u64) {
    inc_ref_bits(py, factory);
    let old = unsafe { std::mem::replace(&mut (*dict).factory, factory) };
    dec_ref_bits(py, old);
}

pub(crate) fn class(py: &PyToken<'_>) -> u64 {
    let slot = |name, callable, arity| fixed(name, Kind::WrapperDescriptor, callable, arity);
    let method = |name, callable, arity| fixed(name, Kind::MethodDescriptor, callable, arity);
    let methods = || {
        [
            variadic(
                NameId::DunderInit,
                Kind::WrapperDescriptor,
                fn_ref!(defaultdict_init),
            ),
            slot(NameId::DunderRepr, fn_ref!(defaultdict_repr), 1),
            slot(NameId::DunderOr, fn_ref!(defaultdict_or), 2),
            slot(NameId::DunderRor, fn_ref!(defaultdict_ror), 2),
            method(NameId::DunderMissing, fn_ref!(defaultdict_missing), 2),
            method(NameId::Copy, fn_ref!(defaultdict_copy), 1),
            method(NameId::DunderCopy, fn_ref!(defaultdict_copy), 1),
            method(NameId::DunderReduce, fn_ref!(defaultdict_reduce), 1),
            fixed(
                NameId::DunderClassGetitem,
                Kind::ClassMethodDescriptor,
                fn_ref!(molt_generic_alias_new),
                2,
            ),
        ]
    };
    init_cached_runtime_class_with_bases(
        py,
        &runtime_state(py).collections.default_dict,
        "defaultdict",
        &[builtin_classes(py).dict],
        RuntimeClassLayout {
            semantics: ClassSemanticPolicy::heap(true, true),
            native_module: Some("collections"),
            layout_size: (std::mem::size_of::<DefaultDict>()
                + std::mem::size_of::<molt_codegen_abi::DictSubclassTail>())
                as i64,
            native_state: Some(ObjectShapeId::CollectionsDefaultDict),
            native_slots: Some(crate::object::class_storage::ClassSlotPolicy {
                allows_dict: false,
                allows_weakref: false,
                variable_sized: false,
            }),
        },
        |owner, dict| {
            configure_runtime_class_methods(py, owner, dict, &methods())
                && publish_attribute(
                    py,
                    owner,
                    dict,
                    NativeAttribute {
                        name: NameId::DefaultFactory,
                        flavor: NativeDescriptorFlavor::Member,
                        operation: NativeDescriptorSelector::NoSelector,
                        doc: None,
                        callbacks: AttributeCallbacks {
                            getter: fn_ref!(defaultdict_factory),
                            writers: Some([
                                fn_ref!(defaultdict_set_factory),
                                fn_ref!(defaultdict_delete_factory),
                            ]),
                        },
                    },
                )
        },
    )
}

attached!(defaultdict_factory, py, (_descriptor, bits), {
    let Some(dict) = receiver(py, bits) else {
        return none();
    };
    let factory = factory(dict);
    inc_ref_bits(py, factory);
    factory
});

attached!(defaultdict_set_factory, py, (_descriptor, bits, factory), {
    if let Some(dict) = receiver(py, bits) {
        set_factory(py, dict, factory);
    }
    none()
});

attached!(defaultdict_delete_factory, py, (_descriptor, bits), {
    if let Some(dict) = receiver(py, bits) {
        let old = unsafe { std::mem::take(&mut (*dict).factory) };
        dec_ref_bits(py, old);
    }
    none()
});

attached!(defaultdict_init, py, (args, kwargs), {
    let Some(call) = NativeArguments::read(py, "defaultdict", args, kwargs) else {
        return none();
    };
    let Some(bits) = call.receiver(py) else {
        return none();
    };
    let Some(dict) = receiver(py, bits) else {
        return none();
    };
    let (first, rest) = match call.values() {
        [] => (None, &[][..]),
        [first, rest @ ..] => (Some(*first), rest),
    };
    if let Some(first) = first.filter(|&first| !obj_from_bits(first).is_none()) {
        let callable = crate::molt_is_callable_attached_body(py, first);
        if obj_from_bits(callable).as_bool() != Some(true) {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "first argument must be callable or None",
            );
        }
    }
    let mut items = vec![bits];
    items.extend_from_slice(rest);
    let items = owned(py, object_bits(alloc_tuple(py, &items)));
    if exception_pending(py) {
        return none();
    }
    // The old factory lives until dict.__init__ returns, as in CPython.
    if let Some(first) = first {
        inc_ref_bits(py, first);
    }
    let old = unsafe { std::mem::replace(&mut (*dict).factory, first.unwrap_or(0)) };
    let _old = owned(py, if old == 0 { none() } else { old });
    dict_init(py.attached_context(), items.bits(), kwargs)
});

attached!(defaultdict_missing, py, (bits, key), {
    let Some(dict) = receiver(py, bits) else {
        return none();
    };
    let factory = factory(dict);
    if obj_from_bits(factory).is_none() {
        return raise_key_error_with_key(py, key);
    }
    // The call can replace the factory.
    inc_ref_bits(py, factory);
    let factory = owned(py, factory);
    let value = unsafe { call_callable0(py, factory.bits()) };
    if exception_pending(py) {
        return none();
    }
    if crate::object::ops_sys::runtime_target_minor(py) >= 13 {
        let value = owned(py, value);
        return crate::molt_dict_setdefault_attached_body(py, bits, key, value.bits());
    }
    // CPython 3.12 stores with the subclass's own `__setitem__`.
    crate::molt_store_index_attached_body(py, bits, key, value);
    if exception_pending(py) {
        dec_ref_bits(py, value);
        return none();
    }
    value
});

/// `type(self)(self.default_factory, items)`. A subclass with another
/// constructor must override `copy` and `|`.
fn rebuild(py: &PyToken<'_>, bits: u64, items: u64) -> u64 {
    let Some(dict) = receiver(py, bits) else {
        return none();
    };
    let factory = factory(dict);
    inc_ref_bits(py, factory);
    let factory = owned(py, factory);
    unsafe { call_callable2(py, type_of_bits(py, bits), factory.bits(), items) }
}

attached!(defaultdict_copy, py, (bits), rebuild(py, bits, bits));

fn union(py: &PyToken<'_>, left: u64, right: u64) -> u64 {
    let (this, other) = if payload(left).is_some() {
        (left, right)
    } else {
        (right, left)
    };
    if !crate::object::ops_arith::native_slots::admits_dict_union_operand(other) {
        return not_implemented_bits(py);
    }
    let result = rebuild(py, this, left);
    if exception_pending(py) {
        return none();
    }
    crate::molt_dict_update_attached_body(py, result, right);
    if exception_pending(py) {
        dec_ref_bits(py, result);
        return none();
    }
    result
}

attached!(defaultdict_or, py, (bits, other), union(py, bits, other));
attached!(defaultdict_ror, py, (bits, other), union(py, other, bits));

attached!(defaultdict_reduce, py, (bits), {
    let Some(dict) = receiver(py, bits) else {
        return none();
    };
    let factory = factory(dict);
    let arguments = if obj_from_bits(factory).is_none() {
        alloc_tuple(py, &[])
    } else {
        alloc_tuple(py, &[factory])
    };
    let arguments = owned(py, object_bits(arguments));
    if exception_pending(py) {
        return none();
    }
    let method = owned(
        py,
        molt_get_attr_name_attached_body(py, bits, NameId::Items.bits(py)),
    );
    if exception_pending(py) {
        return none();
    }
    let items = owned(py, unsafe { call_callable0(py, method.bits()) });
    if exception_pending(py) {
        return none();
    }
    let iterator = owned(py, crate::molt_iter_checked_attached_body(py, items.bits()));
    if exception_pending(py) {
        return none();
    }
    object_bits(alloc_tuple(
        py,
        &[
            type_of_bits(py, bits),
            arguments.bits(),
            none(),
            none(),
            iterator.bits(),
        ],
    ))
});

/// The repr of the factory, or `...` when that repr is already running.
fn factory_repr(py: &PyToken<'_>, factory: u64) -> Option<Vec<u8>> {
    let _guard = match obj_from_bits(factory).as_ptr() {
        None => None,
        Some(ptr) => {
            let guard = ReprGuard::new(py, ptr);
            if !guard.active() {
                return (!exception_pending(py)).then(|| b"...".to_vec());
            }
            Some(guard)
        }
    };
    let text = owned(py, crate::molt_repr_builtin_attached_body(py, factory));
    if exception_pending(py) {
        return None;
    }
    string_obj_bytes(obj_from_bits(text.bits()))
}

attached!(defaultdict_repr, py, (bits), {
    let Some(dict) = receiver(py, bits) else {
        return none();
    };
    let items = owned(py, dict_repr_slot(py.attached_context(), bits));
    if exception_pending(py) {
        return none();
    }
    let factory = factory(dict);
    inc_ref_bits(py, factory);
    let factory = owned(py, factory);
    let (Some(factory), Some(items)) = (
        factory_repr(py, factory.bits()),
        string_obj_bytes(obj_from_bits(items.bits())),
    ) else {
        return none();
    };
    let mut text = class_short_name(type_of_bits(py, bits));
    text.push(b'(');
    text.extend(factory);
    text.extend(b", ");
    text.extend(items);
    text.push(b')');
    object_bits(alloc_string(py, &text))
});
