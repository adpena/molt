//! Lazy native class and callable projections of the Context owner.
use super::*;
use crate::builtins::functions::native_callable::{NativeCallableKind as Kind, NativeCallableSpec};
use crate::builtins::types::NativeDescriptorSelector;
use crate::builtins::types::native_descriptors::{
    NativeDescriptorFlavor, NativeDescriptorSpec, alloc_native_descriptor,
};
use crate::builtins::types::{
    ClassSemanticPolicy, RuntimeClassLayout, RuntimeClassMethodSpec as Method,
    RuntimeMethodSignature, SELF_RUNTIME_ARGUMENT_NAMES,
};
use crate::object::class_storage::ClassSlotPolicy;
use crate::object::seq_access::with_immutable_tuple_slice;
use crate::state::runtime_state::runtime_state;
use crate::{BuiltinExc, NameId, RuntimeName};
use std::sync::atomic::AtomicU64;

fn text(py: &PyToken<'_>, s: &str) -> u64 {
    let p = crate::alloc_string(py, s.as_bytes());
    if p.is_null() {
        none()
    } else {
        MoltObject::from_ptr(p).bits()
    }
}
fn put(py: &PyToken<'_>, dict: *mut u8, key: Option<u64>, value: u64) -> bool {
    let Some(key) = key else {
        return false;
    };
    if exception_pending(py) {
        dec_ref_bits(py, key);
        return false;
    }
    let stored = unsafe { crate::dict_set_in_place(py, dict, key, value) };
    dec_ref_bits(py, key);
    stored
}
fn descriptor(py: &PyToken<'_>, class: u64, dict: *mut u8, property: ContextProperty) -> bool {
    let key = match property {
        ContextProperty::VariableName => NameId::Name.owned_bits(py),
        ContextProperty::TokenVariable => NameId::Var.owned_bits(py),
        ContextProperty::TokenOldValue => NameId::OldValue.owned_bits(py),
    };
    let Some(key) = key else {
        return false;
    };
    if exception_pending(py) {
        dec_ref_bits(py, key);
        return false;
    }
    let getter =
        crate::builtins::methods::alloc_builtin_function(py, fn_ref!(molt_contextvars_property), 2);
    if exception_pending(py) {
        dec_ref_bits(py, key);
        return false;
    }
    let desc = alloc_native_descriptor(
        py,
        NativeDescriptorSpec {
            flavor: if property == ContextProperty::VariableName {
                NativeDescriptorFlavor::Member
            } else {
                NativeDescriptorFlavor::GetSet
            },
            operation: NativeDescriptorSelector::Context(property),
            owner: class,
            name: key,
            doc: none(),
            getter,
            setter: none(),
            deleter: none(),
        },
    );
    dec_ref_bits(py, getter);
    if exception_pending(py) {
        dec_ref_bits(py, key);
        return false;
    }
    let ok = put(py, dict, Some(key), desc);
    dec_ref_bits(py, desc);
    ok
}
fn layout<T>(shape: ObjectShapeId, weakref: bool) -> RuntimeClassLayout {
    RuntimeClassLayout {
        semantics: ClassSemanticPolicy::static_type(false),
        native_module: None,
        // The shared class lifecycle owns the trailing dictionary word even
        // when Python attributes are forbidden. It must not alias T's fields.
        layout_size: (std::mem::size_of::<T>()
            + std::mem::size_of::<molt_codegen_abi::InstanceDictTail>())
            as i64,
        instance_shape: Some(shape),
        native_slots: Some(ClassSlotPolicy {
            allows_dict: false,
            allows_weakref: weakref,
            variable_sized: false,
        }),
    }
}
fn class(
    py: &PyToken<'_>,
    slot: &AtomicU64,
    name: &str,
    layout: RuntimeClassLayout,
    methods: &[Method<'_>],
    properties: &[ContextProperty],
    extra: impl FnOnce(u64, *mut u8) -> bool,
) -> u64 {
    if exception_pending(py) {
        return 0;
    }
    let cached = slot.load(std::sync::atomic::Ordering::Acquire);
    if cached != 0 {
        return cached;
    }
    let context_shape = layout.instance_shape.filter(|shape| {
        matches!(
            shape,
            ObjectShapeId::Context | ObjectShapeId::ContextVar | ObjectShapeId::ContextToken
        )
    });
    let bits = crate::builtins::types::init_cached_runtime_class_configured(
        py,
        slot,
        name,
        layout,
        |bits, dict| {
            if context_shape.is_some() {
                let module = text(py, "_contextvars");
                let ok = put(py, dict, NameId::DunderModule.owned_bits(py), module);
                dec_ref_bits(py, module);
                if !ok {
                    return false;
                }
            }
            if !crate::builtins::types::configure_runtime_class_methods(py, bits, dict, methods) {
                return false;
            }
            for &property in properties {
                if !descriptor(py, bits, dict, property) {
                    return false;
                }
            }
            extra(bits, dict)
        },
    );
    if bits != 0
        && let Some(shape) = context_shape
        && !crate::cpython_abi_hooks::bind_context_class(py, bits, shape)
    {
        // A failed C projection must not leave a cached class that later calls
        // silently reuse without its canonical static view.
        let cached = slot.swap(0, std::sync::atomic::Ordering::AcqRel);
        debug_assert_eq!(cached, bits);
        molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, cached));
        return 0;
    }
    bits
}
fn variadic(
    name: crate::NameId,
    kind: Kind,
    addr: crate::builtins::functions::RuntimeCallableRef,
) -> Method<'static> {
    Method::with_signature(
        name,
        kind,
        addr,
        3,
        RuntimeMethodSignature::new(SELF_RUNTIME_ARGUMENT_NAMES, true, true),
    )
}
pub(crate) fn context_class(py: &PyToken<'_>) -> u64 {
    let methods = [
        variadic(
            crate::NameId::DunderNew,
            Kind::Constructor,
            fn_ref!(molt_contextvars_new),
        ),
        variadic(
            crate::NameId::Run,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_run),
        ),
        variadic(
            crate::NameId::Get,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_get),
        ),
        Method::fixed(
            crate::NameId::Copy,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_copy),
            1,
        ),
        Method::fixed(
            crate::NameId::DunderLen,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_len),
            1,
        ),
        Method::fixed(
            crate::NameId::DunderGetitem,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_getitem),
            2,
        ),
        Method::fixed(
            crate::NameId::DunderContains,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_contains),
            2,
        ),
        Method::fixed(
            crate::NameId::DunderIter,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_keys),
            1,
        ),
        Method::fixed(
            crate::NameId::Keys,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_keys),
            1,
        ),
        Method::fixed(
            crate::NameId::Values,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_values),
            1,
        ),
        Method::fixed(
            crate::NameId::Items,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_items),
            1,
        ),
        Method::fixed(
            crate::NameId::DunderEq,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_eq),
            2,
        ),
        Method::fixed(
            crate::NameId::DunderNe,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_ne),
            2,
        ),
    ];
    class(
        py,
        &runtime_state(py).types.context_class,
        "Context",
        layout::<Context>(ObjectShapeId::Context, true),
        &methods,
        &[],
        |class, dict| {
            use molt_cpython_abi::hooks::NativeProtocolSlot as P;
            if let Some(class) = obj_from_bits(class).as_ptr() {
                unsafe {
                    crate::object::class_storage::class_declare_native_protocols(
                        class,
                        &[P::SequenceContains, P::MappingLength, P::MappingSubscript],
                    );
                }
            }
            put(py, dict, NameId::DunderHash.owned_bits(py), none())
        },
    )
}
pub(crate) fn variable_class(py: &PyToken<'_>) -> u64 {
    let methods = [
        variadic(
            crate::NameId::DunderNew,
            Kind::Constructor,
            fn_ref!(molt_contextvars_var_new),
        ),
        variadic(
            crate::NameId::Get,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_var_get),
        ),
        Method::fixed(
            crate::NameId::Set,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_var_set),
            2,
        ),
        Method::fixed(
            crate::NameId::Reset,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_var_reset),
            2,
        ),
        Method::fixed(
            crate::NameId::DunderHash,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_var_hash),
            1,
        ),
        Method::fixed(
            crate::NameId::DunderRepr,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_var_repr),
            1,
        ),
        Method::fixed(
            crate::NameId::DunderClassGetitem,
            Kind::ClassMethodDescriptor,
            fn_ref!(molt_generic_alias_new),
            2,
        ),
    ];
    class(
        py,
        &runtime_state(py).types.context_var_class,
        "ContextVar",
        layout::<Variable>(ObjectShapeId::ContextVar, false),
        &methods,
        &[ContextProperty::VariableName],
        |_, _| true,
    )
}
pub(crate) fn token_class(py: &PyToken<'_>) -> u64 {
    let methods = [
        variadic(
            crate::NameId::DunderNew,
            Kind::Constructor,
            fn_ref!(molt_contextvars_token_new),
        ),
        Method::fixed(
            crate::NameId::DunderRepr,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_token_repr),
            1,
        ),
        Method::fixed(
            crate::NameId::DunderClassGetitem,
            Kind::ClassMethodDescriptor,
            fn_ref!(molt_generic_alias_new),
            2,
        ),
        Method::fixed(
            crate::NameId::DunderEnter,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_token_enter),
            1,
        ),
        Method::fixed(
            crate::NameId::DunderExit,
            Kind::MethodDescriptor,
            fn_ref!(molt_contextvars_token_exit),
            4,
        ),
    ];
    let count = if crate::object::ops_sys::runtime_target_minor(py) >= 14 {
        5
    } else {
        3
    };
    class(
        py,
        &runtime_state(py).types.context_token_class,
        "Token",
        layout::<Token>(ObjectShapeId::ContextToken, false),
        &methods[..count],
        &[
            ContextProperty::TokenVariable,
            ContextProperty::TokenOldValue,
        ],
        |_, dict| {
            let missing = missing(py);
            if exception_pending(py) {
                return false;
            }
            put(py, dict, NameId::TokenMissing.owned_bits(py), missing)
                && put(py, dict, NameId::DunderHash.owned_bits(py), none())
        },
    )
}
fn missing(py: &PyToken<'_>) -> u64 {
    let state = &runtime_state(py).types;
    crate::object::init_atomic_bits(py, &state.context_missing, || {
        let methods = [
            variadic(
                crate::NameId::DunderNew,
                Kind::Constructor,
                fn_ref!(molt_contextvars_missing_new),
            ),
            Method::fixed(
                crate::NameId::DunderRepr,
                Kind::WrapperDescriptor,
                fn_ref!(molt_contextvars_missing_repr),
                1,
            ),
        ];
        // CPython's tp_name "Token.MISSING": module "Token", name "MISSING".
        let cls = class(
            py,
            &state.context_missing_class,
            "MISSING",
            layout::<()>(ObjectShapeId::Plain, false),
            &methods,
            &[],
            |_, dict| {
                let module = text(py, "Token");
                let ok = put(py, dict, NameId::DunderModule.owned_bits(py), module);
                dec_ref_bits(py, module);
                ok
            },
        );
        alloc(py, cls, ()).unwrap_or(0)
    })
}
fn iterator_class(py: &PyToken<'_>, mode: ContextIteratorKind) -> u64 {
    let state = &runtime_state(py).types;
    let (slot, name, new) = match mode {
        ContextIteratorKind::Keys => (
            &state.context_keys_iterator_class,
            "keys",
            fn_ref!(molt_contextvars_keys_new),
        ),
        ContextIteratorKind::Values => (
            &state.context_values_iterator_class,
            "values",
            fn_ref!(molt_contextvars_values_new),
        ),
        ContextIteratorKind::Items => (
            &state.context_items_iterator_class,
            "items",
            fn_ref!(molt_contextvars_items_new),
        ),
    };
    let methods = [
        variadic(crate::NameId::DunderNew, Kind::Constructor, new),
        Method::fixed(
            crate::NameId::DunderIter,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_iter_self),
            1,
        ),
        Method::fixed(
            crate::NameId::DunderNext,
            Kind::WrapperDescriptor,
            fn_ref!(molt_contextvars_iter_next),
            1,
        ),
    ];
    class(
        py,
        slot,
        name,
        layout::<ContextIterator>(ObjectShapeId::ContextIterator, false),
        &methods,
        &[],
        |_, _| true,
    )
}
fn positional(
    py: &PyToken<'_>,
    args: u64,
    kwargs: u64,
    min: usize,
    max: usize,
    label: &str,
) -> Option<([u64; 2], usize)> {
    let p = obj_from_bits(args).as_ptr()?;
    if unsafe { object_type_id(p) } != crate::TYPE_ID_TUPLE {
        raise_exception::<()>(py, BuiltinExc::TypeError, "expected argument tuple");
        return None;
    }
    let out = unsafe {
        with_immutable_tuple_slice(p, |a| {
            let mut out = [none(); 2];
            for (s, v) in out.iter_mut().zip(a) {
                *s = *v;
            }
            (out, a.len())
        })
    }?;
    if out.1 < min || out.1 > max {
        raise_exception::<()>(
            py,
            BuiltinExc::TypeError,
            &format!("{label}() takes {min} to {max} positional arguments"),
        );
        return None;
    }
    if !obj_from_bits(kwargs).is_none()
        && obj_from_bits(kwargs).as_ptr().is_none_or(|p| unsafe {
            object_type_id(p) != crate::TYPE_ID_DICT || crate::dict_len(p) != 0
        })
    {
        raise_exception::<()>(
            py,
            BuiltinExc::TypeError,
            &format!("{label}() takes no keyword arguments"),
        );
        return None;
    }
    Some(out)
}
fn lookup_error(py: &PyToken<'_>, var: u64) -> u64 {
    let args = crate::alloc_tuple(py, &[var]);
    if args.is_null() {
        return none();
    }
    let args = MoltObject::from_ptr(args).bits();
    let class = crate::exception_class_bits(py, BuiltinExc::LookupError);
    let p = crate::alloc_exception_from_class_bits(py, class, args);
    dec_ref_bits(py, args);
    if !p.is_null() {
        crate::builtins::exceptions::record_exception_owned(py, p);
    }
    none()
}
fn copy_callable(py: &PyToken<'_>, module: u64) -> u64 {
    let bits = crate::builtins::methods::alloc_builtin_function(
        py,
        fn_ref!(molt_contextvars_copy_current),
        0,
    );
    let Some(pointer) = obj_from_bits(bits).as_ptr() else {
        return 0;
    };
    let mut pin = PtrDropGuard::new(py, pointer);
    let module_name = text(py, "_contextvars");
    let spec = NativeCallableSpec {
        name: Some(
            crate::builtins::functions::native_callable::NativeCallableName::Known(
                crate::NameId::CopyContext,
            ),
        ),
        self_bits: Some(module),
        text_signature: Some("($module, /)"),
        ..NativeCallableSpec::uncached_function()
    };
    let ok = !exception_pending(py)
        && unsafe {
            crate::builtins::functions::native_callable::configure_native_callable(
                py, pointer, spec,
            ) && crate::call::class_init::function_set_attr_name(
                py,
                pointer,
                crate::NameId::DunderModule,
                module_name,
            )
        };
    dec_ref_bits(py, module_name);
    if !ok {
        return 0;
    }
    pin.release();
    bits
}

pub(crate) fn molt_contextvars_types_attached_body(_py: &crate::PyToken<'_>, module: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if obj_from_bits(module)
            .as_ptr()
            .is_none_or(|p| unsafe { object_type_id(p) != crate::TYPE_ID_MODULE })
        {
            return raise_exception::<u64>(
                py,
                BuiltinExc::TypeError,
                "Context namespace requires its module owner",
            );
        }
        let classes = [context_class(py), variable_class(py), token_class(py)];
        if exception_pending(py) {
            return none();
        }
        let copy = copy_callable(py, module);
        if copy == 0 {
            return none();
        }
        let _pin = PtrDropGuard::new(py, obj_from_bits(copy).as_ptr().unwrap());
        let p = crate::alloc_tuple(py, &[classes[0], classes[1], classes[2], copy]);
        if p.is_null() {
            none()
        } else {
            MoltObject::from_ptr(p).bits()
        }
    })
}

pub(crate) fn molt_contextvars_copy_current_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { copy_current(py).unwrap_or_else(none) })
}

pub(crate) fn molt_contextvars_new_attached_body(
    _py: &crate::PyToken<'_>,
    class: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let declaring = context_class(py);
        if declaring == 0
            || crate::builtins::type_ops::native_constructor_receiver(py, declaring, Some(class))
                .is_none()
        {
            return none();
        }
        if positional(py, args, kwargs, 0, 0, "Context").is_none() {
            return none();
        }
        new_context(py).unwrap_or_else(none)
    })
}
/// How CPython refuses to construct a `_contextvars` helper type.
#[derive(Clone, Copy)]
enum Refusal {
    /// `Token`'s own `tp_new`.
    Token,
    /// No `tp_new`: `Py_TPFLAGS_DISALLOW_INSTANTIATION` from 3.13, and
    /// `object.__new__`'s safety check before it.
    Disallowed,
}

fn unconstructible(
    py: &PyToken<'_>,
    declaring: u64,
    receiver: u64,
    label: &str,
    refusal: Refusal,
) -> u64 {
    if declaring == 0
        || crate::builtins::type_ops::native_constructor_receiver(py, declaring, Some(receiver))
            .is_none()
    {
        return none();
    }
    match refusal {
        Refusal::Token => raise_exception::<u64>(
            py,
            BuiltinExc::RuntimeError,
            "Tokens can only be created by ContextVars",
        ),
        Refusal::Disallowed => {
            let message = if crate::object::ops_sys::runtime_target_at_least(py, 3, 13) {
                format!("cannot create '{label}' instances")
            } else {
                format!("object.__new__({label}) is not safe, use {label}.__new__()")
            };
            raise_exception::<u64>(py, BuiltinExc::TypeError, &message)
        }
    }
}

pub(crate) fn molt_contextvars_token_new_attached_body(
    _py: &crate::PyToken<'_>,
    class: u64,
    _args: u64,
    _kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        unconstructible(py, token_class(py), class, "Token", Refusal::Token)
    })
}

pub(crate) fn molt_contextvars_missing_new_attached_body(
    _py: &crate::PyToken<'_>,
    class: u64,
    _args: u64,
    _kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let _ = missing(py);
        let declaring = runtime_state(py)
            .types
            .context_missing_class
            .load(std::sync::atomic::Ordering::Acquire);
        unconstructible(py, declaring, class, "Token.MISSING", Refusal::Disallowed)
    })
}

pub(crate) fn molt_contextvars_keys_new_attached_body(
    _py: &crate::PyToken<'_>,
    class: u64,
    _args: u64,
    _kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        unconstructible(
            py,
            iterator_class(py, ContextIteratorKind::Keys),
            class,
            "keys",
            Refusal::Disallowed,
        )
    })
}

pub(crate) fn molt_contextvars_values_new_attached_body(
    _py: &crate::PyToken<'_>,
    class: u64,
    _args: u64,
    _kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        unconstructible(
            py,
            iterator_class(py, ContextIteratorKind::Values),
            class,
            "values",
            Refusal::Disallowed,
        )
    })
}

pub(crate) fn molt_contextvars_items_new_attached_body(
    _py: &crate::PyToken<'_>,
    class: u64,
    _args: u64,
    _kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        unconstructible(
            py,
            iterator_class(py, ContextIteratorKind::Items),
            class,
            "items",
            Refusal::Disallowed,
        )
    })
}

pub(crate) fn molt_contextvars_var_new_attached_body(
    _py: &crate::PyToken<'_>,
    class: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let declaring = variable_class(py);
        if declaring == 0
            || crate::builtins::type_ops::native_constructor_receiver(py, declaring, Some(class))
                .is_none()
        {
            return none();
        }
        let Some(args) = crate::builtins::native_arguments::NativeArguments::read(
            py,
            "ContextVar",
            args,
            kwargs,
        ) else {
            return none();
        };
        if args.positional.len() > 1 {
            return raise_exception::<u64>(
                py,
                BuiltinExc::TypeError,
                "ContextVar() takes at most 1 positional argument",
            );
        }
        let Some(bound) = crate::builtins::native_arguments::bind_named(
            py,
            "ContextVar",
            &args.positional,
            args.keyword_view(),
            ["", "default"],
            1,
        ) else {
            return none();
        };
        new_variable(py, bound[0].unwrap(), bound[1]).unwrap_or_else(none)
    })
}

pub(crate) fn molt_contextvars_var_get_attached_body(
    _py: &crate::PyToken<'_>,
    var: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some((a, n)) = positional(py, args, kwargs, 0, 1, "get") else {
            return none();
        };
        match get_variable(py, var, (n != 0).then_some(a[0])) {
            Some(Some(value)) => value,
            Some(None) => lookup_error(py, var),
            None => none(),
        }
    })
}

pub(crate) fn molt_contextvars_var_set_attached_body(
    _py: &crate::PyToken<'_>,
    var: u64,
    value: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        set_variable(py, var, value).unwrap_or_else(none)
    })
}

pub(crate) fn molt_contextvars_var_reset_attached_body(
    _py: &crate::PyToken<'_>,
    var: u64,
    token: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        reset_variable(py, var, token);
        none()
    })
}

pub(crate) fn molt_contextvars_var_hash_attached_body(_py: &crate::PyToken<'_>, var: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if checked(py, var, ObjectShapeId::ContextVar, "ContextVar").is_none() {
            return none();
        }
        crate::builtins::numbers::int_bits_from_i64(py, unsafe { (*variable_ptr(var)).hash })
    })
}

pub(crate) fn molt_contextvars_copy_attached_body(_py: &crate::PyToken<'_>, ctx: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { copy_context(py, ctx).unwrap_or_else(none) })
}

pub(crate) fn molt_contextvars_len_attached_body(_py: &crate::PyToken<'_>, ctx: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if checked(py, ctx, ObjectShapeId::Context, "Context").is_none() {
            return none();
        }
        crate::builtins::numbers::int_bits_from_i64(py, unsafe { (*context_ptr(ctx)).len } as i64)
    })
}
fn mapping_value(py: &PyToken<'_>, ctx: u64, var: u64) -> Option<Option<u64>> {
    checked(py, ctx, ObjectShapeId::Context, "Context")?;
    checked(py, var, ObjectShapeId::ContextVar, "ContextVar")?;
    Some(trie::lookup(
        unsafe { (*context_ptr(ctx)).root },
        var,
        var_hash(var),
    ))
}

pub(crate) fn molt_contextvars_getitem_attached_body(
    _py: &crate::PyToken<'_>,
    ctx: u64,
    var: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        match mapping_value(py, ctx, var) {
            Some(Some(v)) => owned(py, v),
            Some(None) => crate::builtins::exceptions::raise_key_error_with_key(py, var),
            None => none(),
        }
    })
}

pub(crate) fn molt_contextvars_contains_attached_body(
    _py: &crate::PyToken<'_>,
    ctx: u64,
    var: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        mapping_value(py, ctx, var).map_or_else(none, |v| MoltObject::from_bool(v.is_some()).bits())
    })
}

pub(crate) fn molt_contextvars_get_attached_body(
    _py: &crate::PyToken<'_>,
    ctx: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some((a, _)) = positional(py, args, kwargs, 1, 2, "get") else {
            return none();
        };
        mapping_value(py, ctx, a[0]).map_or_else(none, |v| owned(py, v.unwrap_or(a[1])))
    })
}

pub(crate) fn molt_contextvars_run_attached_body(
    _py: &crate::PyToken<'_>,
    ctx: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(args_ptr) = obj_from_bits(args).as_ptr() else {
            return none();
        };
        let Some(args) = (unsafe { crate::object::seq_access::pin_tuple(py, args_ptr) }) else {
            return none();
        };
        let Some((&function, rest)) = args.split_first() else {
            return raise_exception::<u64>(
                py,
                BuiltinExc::TypeError,
                "run() missing required positional argument",
            );
        };
        let Some(_lease) = EnteredContext::enter(py, ctx) else {
            return none();
        };
        let builder = crate::molt_callargs_new_attached_body(py, 0, 0);
        let Some(p) = obj_from_bits(builder).as_ptr() else {
            return none();
        };
        let mut pin = PtrDropGuard::new(py, p);
        for &value in rest {
            let result = unsafe { crate::molt_callargs_push_pos_attached_body(py, builder, value) };
            dec_ref_bits(py, result);
            if exception_pending(py) {
                return none();
            }
        }
        if !obj_from_bits(kwargs).is_none() {
            let result =
                unsafe { crate::molt_callargs_expand_kwstar_attached_body(py, builder, kwargs) };
            dec_ref_bits(py, result);
            if exception_pending(py) {
                return none();
            }
        }
        // call_bind consumes the builder, preserving the ordinary call argument
        // custody authority and native/WASM dispatch.
        pin.release();
        crate::molt_call_bind_attached_body(py, function, builder)
    })
}
fn iter(py: &PyToken<'_>, ctx: u64, mode: ContextIteratorKind) -> u64 {
    if checked(py, ctx, ObjectShapeId::Context, "Context").is_none() {
        return none();
    }
    let root = owned(py, unsafe { (*context_ptr(ctx)).root });
    let mut pin = (root != 0).then(|| PtrDropGuard::new(py, obj_from_bits(root).as_ptr().unwrap()));
    let Some(bits) = alloc(
        py,
        iterator_class(py, mode),
        ContextIterator {
            root,
            mode,
            cursor: trie::Cursor::new(root),
        },
    ) else {
        return none();
    };
    if let Some(pin) = &mut pin {
        pin.release();
    }
    bits
}

pub(crate) fn molt_contextvars_keys_attached_body(_py: &crate::PyToken<'_>, ctx: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { iter(py, ctx, ContextIteratorKind::Keys) })
}

pub(crate) fn molt_contextvars_values_attached_body(_py: &crate::PyToken<'_>, ctx: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { iter(py, ctx, ContextIteratorKind::Values) })
}

pub(crate) fn molt_contextvars_items_attached_body(_py: &crate::PyToken<'_>, ctx: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { iter(py, ctx, ContextIteratorKind::Items) })
}

pub(crate) fn molt_contextvars_iter_self_attached_body(_py: &crate::PyToken<'_>, bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if checked(py, bits, ObjectShapeId::ContextIterator, "Context iterator").is_none() {
            return none();
        }
        owned(py, bits)
    })
}

pub(crate) fn molt_contextvars_iter_next_attached_body(_py: &crate::PyToken<'_>, bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(p) = checked(py, bits, ObjectShapeId::ContextIterator, "Context iterator") else {
            return none();
        };
        let (mode, binding) = unsafe {
            let it = &mut *p.cast::<ContextIterator>();
            (it.mode, it.cursor.next())
        };
        let Some((key, value)) = binding else {
            return raise_exception::<u64>(py, BuiltinExc::StopIteration, "");
        };
        match mode {
            ContextIteratorKind::Keys => owned(py, key),
            ContextIteratorKind::Values => owned(py, value),
            ContextIteratorKind::Items => {
                let p = crate::alloc_tuple(py, &[key, value]);
                if p.is_null() {
                    none()
                } else {
                    MoltObject::from_ptr(p).bits()
                }
            }
        }
    })
}
fn equal(py: &PyToken<'_>, left: u64, right: u64, invert: bool) -> u64 {
    if !is_context(left) || !is_context(right) {
        return crate::builtins::methods::not_implemented_bits(py);
    }
    let a = owned(py, unsafe { (*context_ptr(left)).root });
    let b = owned(py, unsafe { (*context_ptr(right)).root });
    let _ap = (a != 0).then(|| PtrDropGuard::new(py, obj_from_bits(a).as_ptr().unwrap()));
    let _bp = (b != 0).then(|| PtrDropGuard::new(py, obj_from_bits(b).as_ptr().unwrap()));
    let mut result = unsafe { (*context_ptr(left)).len == (*context_ptr(right)).len };
    if result && a != b {
        let mut cursor = trie::Cursor::new(a);
        while let Some((key, value)) = cursor.next() {
            let Some(other) = trie::lookup(b, key, var_hash(key)) else {
                result = false;
                break;
            };
            match crate::object::ops_compare::compare_object_eq_bool(
                py,
                obj_from_bits(value),
                obj_from_bits(other),
            ) {
                crate::object::ops_compare::CompareBoolOutcome::True => {}
                crate::object::ops_compare::CompareBoolOutcome::Error => return none(),
                _ => {
                    result = false;
                    break;
                }
            }
        }
    }
    MoltObject::from_bool(result ^ invert).bits()
}

pub(crate) fn molt_contextvars_eq_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { equal(py, a, b, false) })
}

pub(crate) fn molt_contextvars_ne_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { equal(py, a, b, true) })
}

pub(crate) fn molt_contextvars_property_attached_body(
    _py: &crate::PyToken<'_>,
    descriptor: u64,
    bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let p = obj_from_bits(descriptor).as_ptr().unwrap();
        let Some(NativeDescriptorSelector::Context(property)) =
            (unsafe { crate::object::layout::native_descriptor_operation(p) })
        else {
            return raise_exception(py, BuiltinExc::SystemError, "invalid Context property");
        };
        if property == ContextProperty::VariableName {
            if checked(py, bits, ObjectShapeId::ContextVar, "ContextVar").is_none() {
                return none();
            }
            return owned(py, unsafe { (*variable_ptr(bits)).name });
        }
        let Some(p) = checked(py, bits, ObjectShapeId::ContextToken, "Token") else {
            return none();
        };
        let t = unsafe { &*p.cast::<Token>() };
        if property == ContextProperty::TokenVariable {
            owned(py, t.variable)
        } else if let Some(old) = t.old_bits() {
            owned(py, old)
        } else {
            owned(py, missing(py))
        }
    })
}

pub(crate) fn molt_contextvars_token_enter_attached_body(
    _py: &crate::PyToken<'_>,
    bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(p) = checked(py, bits, ObjectShapeId::ContextToken, "Token") else {
            return none();
        };
        let _ = p;
        owned(py, bits)
    })
}

pub(crate) fn molt_contextvars_token_exit_attached_body(
    _py: &crate::PyToken<'_>,
    bits: u64,
    _ty: u64,
    _value: u64,
    _tb: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(p) = checked(py, bits, ObjectShapeId::ContextToken, "Token") else {
            return none();
        };
        reset_variable(py, unsafe { (*p.cast::<Token>()).variable }, bits);
        none()
    })
}
fn repr(py: &PyToken<'_>, value: u64) -> Option<String> {
    let bits = crate::molt_repr_from_obj_attached_body(py, value);
    if exception_pending(py) {
        return None;
    }
    let out = crate::object::ops_format::string_obj_to_owned(obj_from_bits(bits));
    dec_ref_bits(py, bits);
    out
}

pub(crate) fn molt_contextvars_var_repr_attached_body(_py: &crate::PyToken<'_>, bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if checked(py, bits, ObjectShapeId::ContextVar, "ContextVar").is_none() {
            return none();
        }
        let (name_bits, default_bits) = unsafe {
            let v = &*variable_ptr(bits);
            (v.name, v.default_bits())
        };
        let Some(name) = repr(py, name_bits) else {
            return none();
        };
        let default = if let Some(default_bits) = default_bits {
            let Some(s) = repr(py, default_bits) else {
                return none();
            };
            format!(" default={s}")
        } else {
            String::new()
        };
        text(
            py,
            &format!(
                "<ContextVar name={name}{default} at 0x{:x}>",
                obj_from_bits(bits).as_ptr().unwrap() as usize
            ),
        )
    })
}

pub(crate) fn molt_contextvars_token_repr_attached_body(
    _py: &crate::PyToken<'_>,
    bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(p) = checked(py, bits, ObjectShapeId::ContextToken, "Token") else {
            return none();
        };
        let (used, variable) = unsafe {
            let t = &*p.cast::<Token>();
            (t.flags.used(), t.variable)
        };
        let used = if used { "used " } else { "" };
        let Some(var) = repr(py, variable) else {
            return none();
        };
        text(
            py,
            &format!("<Token {used}var={var} at 0x{:x}>", p as usize),
        )
    })
}

pub(crate) fn molt_contextvars_missing_repr_attached_body(
    _py: &crate::PyToken<'_>,
    _bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { text(py, "<Token.MISSING>") })
}

include!("../../attached_exports_generated/builtins/contextvars/native.rs");
