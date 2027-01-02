use super::common::{
    builtin_func_bits, builtin_func_bits_with_defaults_tuple, builtin_variadic_func_bits,
};
use crate::BuiltinExc;
use crate::PyToken;
use crate::TypeNameForm;
use crate::builtins::functions::native_callable::{NativeCallableKind, NativeCallableSpec};
use crate::builtins::type_names::object_type_name;
use crate::*;

crate::builtins::methods::native_method_table!(staticmethod_method_bits, publish_staticmethod_methods, _py, name, [], {


}, {
        crate::NameId::DunderNew => crate::builtins::types::native_constructors::constructor_bits(_py, builtin_classes(_py).staticmethod),
        crate::NameId::DunderInit => Some(builtin_variadic_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).staticmethod, crate::NameId::DunderInit).with_text_signature("($self, /, *args, **kwargs)"),
                fn_ref!(molt_staticmethod_init),
            )),
        crate::NameId::DunderGet => Some(builtin_variadic_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).staticmethod, crate::NameId::DunderGet).with_text_signature("($self, instance, owner=None, /)"),
                fn_ref!(molt_staticmethod_get),
            )),
        crate::NameId::DunderCall => Some(builtin_variadic_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).staticmethod, crate::NameId::DunderCall).with_text_signature("($self, /, *args, **kwargs)"),
                fn_ref!(molt_staticmethod_call),
            )),
});

crate::builtins::methods::native_method_table!(classmethod_method_bits, publish_classmethod_methods, _py, name, [], {


}, {
        crate::NameId::DunderNew => crate::builtins::types::native_constructors::constructor_bits(_py, builtin_classes(_py).classmethod),
        crate::NameId::DunderInit => Some(builtin_variadic_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).classmethod, crate::NameId::DunderInit).with_text_signature("($self, /, *args, **kwargs)"),
                fn_ref!(molt_classmethod_init),
            )),
        crate::NameId::DunderGet => Some(builtin_variadic_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).classmethod, crate::NameId::DunderGet).with_text_signature("($self, instance, owner=None, /)"),
                fn_ref!(molt_classmethod_get),
            )),
});

crate::builtins::methods::native_method_table!(property_method_bits, publish_property_methods, _py, name, [], {


}, {
        crate::NameId::DunderNew => crate::builtins::types::native_constructors::constructor_bits(_py, builtin_classes(_py).property),
        crate::NameId::DunderInit => Some(builtin_variadic_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).property, crate::NameId::DunderInit).with_text_signature("($self, /, *args, **kwargs)"),
                fn_ref!(molt_property_init),
            )),
        crate::NameId::DunderGet => Some(builtin_variadic_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).property, crate::NameId::DunderGet).with_text_signature("($self, instance, owner=None, /)"),
                fn_ref!(molt_property_get),
            )),
        crate::NameId::DunderSet => Some(builtin_variadic_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).property, crate::NameId::DunderSet).with_text_signature("($self, instance, value, /)"),
                fn_ref!(molt_property_set),
            )),
        crate::NameId::DunderDelete => Some(builtin_variadic_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).property, crate::NameId::DunderDelete).with_text_signature("($self, instance, /)"),
                fn_ref!(molt_property_delete),
            )),
        crate::NameId::DunderSetName => Some(builtin_variadic_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(_py).property, crate::NameId::DunderSetName),
                fn_ref!(molt_property_set_name),
            )),
        crate::NameId::Getter => Some(builtin_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(_py).property, crate::NameId::Getter),
                fn_ref!(molt_property_getter),
                2,
            )),
        crate::NameId::Setter => Some(builtin_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(_py).property, crate::NameId::Setter),
                fn_ref!(molt_property_setter),
                2,
            )),
        crate::NameId::Deleter => Some(builtin_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(_py).property, crate::NameId::Deleter),
                fn_ref!(molt_property_deleter),
                2,
            )),
});

// One declaration supplies callable lookup and dir() for the suspended
// execution families. The ordinary MethodCache remains the sole callable owner.
macro_rules! suspension_methods {
    (@bind $py:ident, $spec:expr, $symbol:ident, variadic) => {
        builtin_variadic_func_bits($py, $spec, fn_ref!($symbol))
    };
    (@bind $py:ident, $spec:expr, $symbol:ident, $arity:literal) => {
        builtin_func_bits($py, $spec, fn_ref!($symbol), $arity)
    };
    ($lookup:ident, $names:ident, $publish:ident, $owner:ident, {
        $( $name:path => ($kind:ident, $symbol:ident, $arity:tt) ),+ $(,)?
    }) => {
        const $names: &[crate::NameId] = &[$($name),+];
        pub(crate) fn $lookup(py: &PyToken<'_>, name: crate::NameId) -> Result<Option<u64>, ()> {
            super::method_dispatch(py, || Ok(match name {
                $( $name => Some(suspension_methods!(@bind py,
                    NativeCallableSpec::declared(NativeCallableKind::$kind, builtin_classes(py).$owner, $name),
                    $symbol, $arity)), )+
                _ => None,
            }))
        }
        pub(crate) fn $publish(py: &PyToken<'_>) -> bool {
            for &name in $names {
                if $lookup(py, name).is_err() { return false; }
            }
            true
        }
    };
}

suspension_methods!(generator_method_bits, GENERATOR_METHOD_NAMES, publish_generator_methods, generator, {
    crate::NameId::DunderIter => (WrapperDescriptor, builtin_iter_slot, 1),
    crate::NameId::DunderNext => (WrapperDescriptor, molt_generator_next_method, 1),
    crate::NameId::Send => (MethodDescriptor, molt_generator_send_method, 2),
    crate::NameId::Throw => (MethodDescriptor, molt_generator_throw_method, variadic),
    crate::NameId::Close => (MethodDescriptor, molt_generator_close_method, 1),
});
suspension_methods!(coroutine_method_bits, COROUTINE_METHOD_NAMES, publish_coroutine_methods, coroutine, {
    crate::NameId::DunderAwait => (WrapperDescriptor, molt_awaitable_await, 1),
    crate::NameId::Send => (MethodDescriptor, molt_coroutine_send_method, 2),
    crate::NameId::Throw => (MethodDescriptor, molt_coroutine_throw_method, variadic),
    crate::NameId::Close => (MethodDescriptor, molt_coroutine_close_method, 1),
});
suspension_methods!(coroutine_wrapper_method_bits, COROUTINE_WRAPPER_METHOD_NAMES, publish_coroutine_wrapper_methods, coroutine_wrapper, {
    crate::NameId::DunderIter => (WrapperDescriptor, molt_coroutine_wrapper_iter, 1),
    crate::NameId::DunderNext => (WrapperDescriptor, molt_coroutine_wrapper_next, 1),
    crate::NameId::Send => (MethodDescriptor, molt_coroutine_send_method, 2),
    crate::NameId::Throw => (MethodDescriptor, molt_coroutine_throw_method, variadic),
    crate::NameId::Close => (MethodDescriptor, molt_coroutine_close_method, 1),
});
// The async-generator operation awaitables share one protocol implementation;
// each class keeps its own descriptors, as CPython's two types do.
suspension_methods!(asyncgen_asend_method_bits, ASYNCGEN_ASEND_METHOD_NAMES, publish_asyncgen_asend_methods, async_generator_asend, {
    crate::NameId::DunderAwait => (WrapperDescriptor, molt_asyncgen_awaitable_self, 1),
    crate::NameId::DunderIter => (WrapperDescriptor, molt_asyncgen_awaitable_self, 1),
    crate::NameId::DunderNext => (WrapperDescriptor, molt_asyncgen_awaitable_next, 1),
    crate::NameId::Send => (MethodDescriptor, molt_asyncgen_awaitable_send, 2),
    crate::NameId::Throw => (MethodDescriptor, molt_asyncgen_awaitable_throw, variadic),
    crate::NameId::Close => (MethodDescriptor, molt_asyncgen_awaitable_close, 1),
});
suspension_methods!(asyncgen_athrow_method_bits, ASYNCGEN_ATHROW_METHOD_NAMES, publish_asyncgen_athrow_methods, async_generator_athrow, {
    crate::NameId::DunderAwait => (WrapperDescriptor, molt_asyncgen_awaitable_self, 1),
    crate::NameId::DunderIter => (WrapperDescriptor, molt_asyncgen_awaitable_self, 1),
    crate::NameId::DunderNext => (WrapperDescriptor, molt_asyncgen_awaitable_next, 1),
    crate::NameId::Send => (MethodDescriptor, molt_asyncgen_awaitable_send, 2),
    crate::NameId::Throw => (MethodDescriptor, molt_asyncgen_awaitable_throw, variadic),
    crate::NameId::Close => (MethodDescriptor, molt_asyncgen_awaitable_close, 1),
});

crate::builtins::methods::native_method_table!(asyncgen_method_bits, publish_asyncgen_methods, _py, name, [], {

}, {
        crate::NameId::DunderAiter => Some(builtin_func_bits(
            _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).async_generator, crate::NameId::DunderAiter).with_text_signature("($self, /)"),
            fn_ref!(molt_asyncgen_aiter),
            1,
        )),
        crate::NameId::DunderAnext => Some(builtin_func_bits(
            _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).async_generator, crate::NameId::DunderAnext).with_text_signature("($self, /)"),
            fn_ref!(molt_asyncgen_anext),
            1,
        )),
        crate::NameId::Asend => Some(builtin_func_bits(
            _py,
            NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(_py).async_generator, crate::NameId::Asend),
            fn_ref!(molt_asyncgen_asend),
            2,
        )),
        crate::NameId::Athrow => Some(builtin_variadic_func_bits(
            _py,
            NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(_py).async_generator, crate::NameId::Athrow),
            fn_ref!(molt_asyncgen_athrow),
        )),
        crate::NameId::Aclose => Some(builtin_func_bits(
            _py,
            NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(_py).async_generator, crate::NameId::Aclose),
            fn_ref!(molt_asyncgen_aclose),
            1,
        )),
});

crate::builtins::methods::native_method_table!(weakref_method_bits, publish_weakref_methods, _py, name, [], {


}, {
        crate::NameId::DunderInit => Some(builtin_func_bits_with_defaults_tuple(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).reference_type, crate::NameId::DunderInit).with_text_signature("($self, /, *args, **kwargs)"),
                fn_ref!(molt_weakref_init),
                3,
                &[MoltObject::none().bits()],
            )),
        crate::NameId::DunderCall => Some(builtin_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).reference_type, crate::NameId::DunderCall).with_text_signature("($self, /, *args, **kwargs)"),
                fn_ref!(molt_weakref_call),
                1,
            )),
        crate::NameId::DunderEq => Some(builtin_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).reference_type, crate::NameId::DunderEq).with_text_signature("($self, value, /)"),
                fn_ref!(molt_weakref_eq),
                2,
            )),
        crate::NameId::DunderNe => Some(builtin_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).reference_type, crate::NameId::DunderNe).with_text_signature("($self, value, /)"),
                fn_ref!(molt_weakref_ne),
                2,
            )),
        crate::NameId::DunderRepr => Some(builtin_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).reference_type, crate::NameId::DunderRepr).with_text_signature("($self, /)"),
                fn_ref!(molt_weakref_repr),
                1,
            )),
        crate::NameId::DunderHash => Some(builtin_func_bits(
                _py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(_py).reference_type, crate::NameId::DunderHash).with_text_signature("($self, /)"),
                fn_ref!(molt_weakref_hash),
                1,
            )),
});

crate::builtins::methods::native_method_table!(lazy_import_method_bits, publish_lazy_import_methods, py, name, [], {
}, {
    crate::NameId::Resolve => Some(builtin_func_bits(
        py, NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).lazy_import, crate::NameId::Resolve).with_text_signature("($self, /)"),
        fn_ref!(molt_lazy_import_resolve), 1,
    )),
});

crate::builtins::methods::native_method_table!(generic_alias_method_bits, publish_generic_alias_methods, py, name, [],
    comparison: crate::object::ops_compare::builtin_families::BuiltinComparison::GenericAlias => [generic_alias_richcompare_eq, generic_alias_richcompare_ne, generic_alias_richcompare_lt, generic_alias_richcompare_le, generic_alias_richcompare_gt, generic_alias_richcompare_ge], {
}, {
        crate::NameId::DunderOr => Some(builtin_func_bits(
            py, NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderOr).with_text_signature("($self, value, /)"),
            fn_ref!(union_or), 2,
        )),
        crate::NameId::DunderRor => Some(builtin_func_bits(
            py, NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderRor).with_text_signature("($self, value, /)"),
            fn_ref!(union_ror), 2,
        )),
        crate::NameId::DunderRepr => Some(builtin_func_bits(
            py, NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderRepr).with_text_signature("($self, /)"),
            fn_ref!(type_expression_repr), 1,
        )),
        crate::NameId::DunderHash => Some(builtin_func_bits(
            py, NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderHash).with_text_signature("($self, /)"),
            fn_ref!(type_expression_hash), 1,
        )),
    crate::NameId::DunderIter => Some(builtin_func_bits(
        py, NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderIter).with_text_signature("($self, /)"),
        fn_ref!(builtin_iter_slot), 1,
    )),
    crate::NameId::DunderReduce => Some(builtin_func_bits(
        py, NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderReduce),
        fn_ref!(generic_alias_reduce), 1,
    )),
    crate::NameId::DunderGetattribute => Some(builtin_func_bits(
        py, NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderGetattribute).with_text_signature("($self, name, /)"),
        fn_ref!(generic_alias_getattribute), 2,
    )),
    crate::NameId::DunderDir => Some(builtin_func_bits(
        py, NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderDir),
        fn_ref!(generic_alias_dir), 1,
    )),
    crate::NameId::DunderMroEntries => Some(builtin_func_bits(
        py, NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderMroEntries),
        fn_ref!(molt_generic_alias_mro_entries), 2,
    )),
    crate::NameId::DunderInstancecheck => Some(builtin_func_bits(
        py, NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderInstancecheck),
        fn_ref!(generic_alias_instancecheck), 2,
    )),
    crate::NameId::DunderSubclasscheck => Some(builtin_func_bits(
        py, NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).generic_alias, crate::NameId::DunderSubclasscheck),
        fn_ref!(generic_alias_subclasscheck), 2,
    )),
});

crate::builtins::methods::native_method_table!(
    union_method_bits, publish_union_methods, py, name, [],
    comparison: crate::object::ops_compare::builtin_families::BuiltinComparison::Union => [union_richcompare_eq, union_richcompare_ne, union_richcompare_lt, union_richcompare_le, union_richcompare_gt, union_richcompare_ge], {
}, {
        crate::NameId::DunderOr => Some(builtin_func_bits(
            py, NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).union_type, crate::NameId::DunderOr).with_text_signature("($self, value, /)"),
            fn_ref!(union_or), 2,
        )),
        crate::NameId::DunderRor => Some(builtin_func_bits(
            py, NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).union_type, crate::NameId::DunderRor).with_text_signature("($self, value, /)"),
            fn_ref!(union_ror), 2,
        )),
        crate::NameId::DunderRepr => Some(builtin_func_bits(
            py, NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).union_type, crate::NameId::DunderRepr).with_text_signature("($self, /)"),
            fn_ref!(type_expression_repr), 1,
        )),
        crate::NameId::DunderHash => Some(builtin_func_bits(
            py, NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).union_type, crate::NameId::DunderHash).with_text_signature("($self, /)"),
            fn_ref!(type_expression_hash), 1,
        )),
});

// Native view length descriptors share the existing live dictionary-storage
// owner. Each expansion retains its exact declaring class and receiver kind;
// neither a Python __len__ lookup nor mapping admission supplies the result.
macro_rules! dict_view_length_entry {
    ($entry:ident, $owner:ident, $kind:ident) => {
        pub(crate) extern "C" fn $entry(__context: u64, view: u64) -> u64 {
            let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

            crate::with_attached_entry_nopanic!(__attached_py, py, {
                let Some(pointer) = obj_from_bits(view)
                    .as_ptr()
                    .filter(|pointer| unsafe { object_type_id(*pointer) } == $kind)
                else {
                    return raise_exception::<_>(
                        py,
                        BuiltinExc::TypeError,
                        &format!(
                            "descriptor '__len__' requires a '{}' object but received a '{}'",
                            stringify!($owner),
                            object_type_name(py, TypeNameForm::TpName100, view),
                        ),
                    );
                };
                MoltObject::from_int(
                    unsafe { crate::builtins::containers::dict_view_len(pointer) } as i64,
                )
                .bits()
            })
        }
    };
}

macro_rules! dict_view_length_descriptor {
    ($py:ident, $owner:ident, $entry:ident) => {
        Some(builtin_func_bits(
            $py,
            NativeCallableSpec::declared(
                NativeCallableKind::WrapperDescriptor,
                builtin_classes($py).$owner,
                crate::NameId::DunderLen,
            )
            .with_text_signature("($self, /)"),
            fn_ref!($entry),
            1,
        ))
    };
}

dict_view_length_entry!(dict_values_length, dict_values, TYPE_ID_DICT_VALUES_VIEW);
dict_view_length_entry!(dict_keys_length, dict_keys, TYPE_ID_DICT_KEYS_VIEW);
dict_view_length_entry!(dict_items_length, dict_items, TYPE_ID_DICT_ITEMS_VIEW);

macro_rules! dict_view_contains_entry {
    ($entry:ident, $family:ident) => {
        pub(crate) extern "C" fn $entry(__context: u64, view: u64, item: u64) -> u64 {
            let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

            crate::with_attached_entry_nopanic!(__attached_py, py, {
                crate::object::ops_compare::builtin_families::BuiltinComparison::$family
                    .invoke_contains(py, view, item)
            })
        }
    };
}

dict_view_contains_entry!(dict_keys_contains, DictKeys);
dict_view_contains_entry!(dict_items_contains, DictItems);

crate::builtins::methods::native_method_table!(
    dict_values_method_bits, publish_dict_values_methods, py, name, [], {}, {
        crate::NameId::DunderLen => dict_view_length_descriptor!(py, dict_values, dict_values_length),
    }
);

crate::builtins::methods::native_method_table!(
    dict_keys_method_bits, publish_dict_keys_methods, py, name, [],
    comparison: crate::object::ops_compare::builtin_families::BuiltinComparison::DictKeys => [dict_keys_richcompare_eq, dict_keys_richcompare_ne, dict_keys_richcompare_lt, dict_keys_richcompare_le, dict_keys_richcompare_gt, dict_keys_richcompare_ge],
    {}, {
        crate::NameId::DunderOr => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_keys, crate::NameId::DunderOr),
            fn_ref!(view_or_slot), 2)),
        crate::NameId::DunderRor => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_keys, crate::NameId::DunderRor),
            fn_ref!(view_ror_slot), 2)),
        crate::NameId::DunderAnd => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_keys, crate::NameId::DunderAnd),
            fn_ref!(view_and_slot), 2)),
        crate::NameId::DunderRand => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_keys, crate::NameId::DunderRand),
            fn_ref!(view_rand_slot), 2)),
        crate::NameId::DunderSub => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_keys, crate::NameId::DunderSub),
            fn_ref!(view_sub_slot), 2)),
        crate::NameId::DunderRsub => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_keys, crate::NameId::DunderRsub),
            fn_ref!(view_rsub_slot), 2)),
        crate::NameId::DunderXor => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_keys, crate::NameId::DunderXor),
            fn_ref!(view_xor_slot), 2)),
        crate::NameId::DunderRxor => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_keys, crate::NameId::DunderRxor),
            fn_ref!(view_rxor_slot), 2)),
        crate::NameId::DunderLen => dict_view_length_descriptor!(py, dict_keys, dict_keys_length),
        crate::NameId::DunderContains => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_keys, crate::NameId::DunderContains)
                .with_text_signature("($self, key, /)"),
            fn_ref!(dict_keys_contains), 2)),
    }
);

crate::builtins::methods::native_method_table!(
    dict_items_method_bits, publish_dict_items_methods, py, name, [],
    comparison: crate::object::ops_compare::builtin_families::BuiltinComparison::DictItems => [dict_items_richcompare_eq, dict_items_richcompare_ne, dict_items_richcompare_lt, dict_items_richcompare_le, dict_items_richcompare_gt, dict_items_richcompare_ge],
    {}, {
        crate::NameId::DunderOr => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_items, crate::NameId::DunderOr),
            fn_ref!(view_or_slot), 2)),
        crate::NameId::DunderRor => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_items, crate::NameId::DunderRor),
            fn_ref!(view_ror_slot), 2)),
        crate::NameId::DunderAnd => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_items, crate::NameId::DunderAnd),
            fn_ref!(view_and_slot), 2)),
        crate::NameId::DunderRand => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_items, crate::NameId::DunderRand),
            fn_ref!(view_rand_slot), 2)),
        crate::NameId::DunderSub => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_items, crate::NameId::DunderSub),
            fn_ref!(view_sub_slot), 2)),
        crate::NameId::DunderRsub => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_items, crate::NameId::DunderRsub),
            fn_ref!(view_rsub_slot), 2)),
        crate::NameId::DunderXor => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_items, crate::NameId::DunderXor),
            fn_ref!(view_xor_slot), 2)),
        crate::NameId::DunderRxor => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_items, crate::NameId::DunderRxor),
            fn_ref!(view_rxor_slot), 2)),
        crate::NameId::DunderLen => dict_view_length_descriptor!(py, dict_items, dict_items_length),
        crate::NameId::DunderContains => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).dict_items, crate::NameId::DunderContains)
                .with_text_signature("($self, key, /)"),
            fn_ref!(dict_items_contains), 2)),
    }
);

crate::builtins::methods::native_method_table!(
    builtin_function_method_bits, publish_builtin_function_methods, py, name, [],
    comparison: crate::object::ops_compare::builtin_families::BuiltinComparison::BuiltinFunction => [builtin_function_richcompare_eq, builtin_function_richcompare_ne, builtin_function_richcompare_lt, builtin_function_richcompare_le, builtin_function_richcompare_gt, builtin_function_richcompare_ge],
    {}, {
        crate::NameId::DunderHash => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).builtin_function_or_method, crate::NameId::DunderHash)
                .with_text_signature("($self, /)"),
            fn_ref!(native_callable_hash), 1)),
    }
);

crate::builtins::methods::native_method_table!(
    method_wrapper_method_bits, publish_method_wrapper_methods, py, name, [],
    comparison: crate::object::ops_compare::builtin_families::BuiltinComparison::MethodWrapper => [method_wrapper_richcompare_eq, method_wrapper_richcompare_ne, method_wrapper_richcompare_lt, method_wrapper_richcompare_le, method_wrapper_richcompare_gt, method_wrapper_richcompare_ge],
    {}, {
        crate::NameId::DunderHash => Some(builtin_func_bits(py,
            NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, builtin_classes(py).method_wrapper, crate::NameId::DunderHash)
                .with_text_signature("($self, /)"),
            fn_ref!(native_callable_hash), 1)),
    }
);

// Each public iterator class publishes its actual descriptor owner through the
// existing declaration macro. The method body shares the iterator state owner.
crate::builtins::methods::native_method_table!(dict_keyiterator_method_bits, publish_dict_keyiterator_methods, py, name, [], {
}, {
    crate::NameId::DunderLengthHint => Some(builtin_func_bits(py,
        NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).dict_keyiterator, crate::NameId::DunderLengthHint),
        fn_ref!(hash_iterator_length_hint), 1)),
});
crate::builtins::methods::native_method_table!(dict_valueiterator_method_bits, publish_dict_valueiterator_methods, py, name, [], {
}, {
    crate::NameId::DunderLengthHint => Some(builtin_func_bits(py,
        NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).dict_valueiterator, crate::NameId::DunderLengthHint),
        fn_ref!(hash_iterator_length_hint), 1)),
});
crate::builtins::methods::native_method_table!(dict_itemiterator_method_bits, publish_dict_itemiterator_methods, py, name, [], {
}, {
    crate::NameId::DunderLengthHint => Some(builtin_func_bits(py,
        NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).dict_itemiterator, crate::NameId::DunderLengthHint),
        fn_ref!(hash_iterator_length_hint), 1)),
});
crate::builtins::methods::native_method_table!(dict_reversekeyiterator_method_bits, publish_dict_reversekeyiterator_methods, py, name, [], {
}, {
    crate::NameId::DunderLengthHint => Some(builtin_func_bits(py,
        NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).dict_reversekeyiterator, crate::NameId::DunderLengthHint),
        fn_ref!(hash_iterator_length_hint), 1)),
});
crate::builtins::methods::native_method_table!(dict_reversevalueiterator_method_bits, publish_dict_reversevalueiterator_methods, py, name, [], {
}, {
    crate::NameId::DunderLengthHint => Some(builtin_func_bits(py,
        NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).dict_reversevalueiterator, crate::NameId::DunderLengthHint),
        fn_ref!(hash_iterator_length_hint), 1)),
});
crate::builtins::methods::native_method_table!(dict_reverseitemiterator_method_bits, publish_dict_reverseitemiterator_methods, py, name, [], {
}, {
    crate::NameId::DunderLengthHint => Some(builtin_func_bits(py,
        NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).dict_reverseitemiterator, crate::NameId::DunderLengthHint),
        fn_ref!(hash_iterator_length_hint), 1)),
});
crate::builtins::methods::native_method_table!(set_iterator_method_bits, publish_set_iterator_methods, py, name, [], {
}, {
    crate::NameId::DunderLengthHint => Some(builtin_func_bits(py,
        NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).set_iterator, crate::NameId::DunderLengthHint),
        fn_ref!(hash_iterator_length_hint), 1)),
});

crate::builtins::methods::native_method_table!(generic_alias_iterator_method_bits, publish_generic_alias_iterator_methods, py, name, [], {}, {
    crate::NameId::DunderReduce => Some(builtin_func_bits(py,
        NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).generic_alias_iterator, crate::NameId::DunderReduce),
        fn_ref!(generic_alias_iterator_reduce), 1)),
});

crate::builtins::methods::native_method_table!(list_iterator_method_bits, publish_list_iterator_methods, py, name, [], {}, {
    crate::NameId::DunderLengthHint => Some(builtin_func_bits(py,
        NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).list_iterator, crate::NameId::DunderLengthHint),
        fn_ref!(list_iterator_length_hint), 1)),
});
crate::builtins::methods::native_method_table!(list_reverseiterator_method_bits, publish_list_reverseiterator_methods, py, name, [], {}, {
    crate::NameId::DunderLengthHint => Some(builtin_func_bits(py,
        NativeCallableSpec::declared(NativeCallableKind::MethodDescriptor, builtin_classes(py).list_reverseiterator, crate::NameId::DunderLengthHint),
        fn_ref!(list_iterator_length_hint), 1)),
});
