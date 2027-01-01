use super::class_support::{attrgetter_class, itemgetter_class, methodcaller_class};
use crate::BuiltinExc;

use molt_codegen_abi::{
    OperatorAttrGetterPayload, OperatorItemGetterPayload, OperatorMethodCallerPayload,
};
use molt_obj_model::MoltObject;

use crate::object::ObjectShapeId;
use crate::object::builders::alloc_tuple_owned;
use crate::object::seq_access::pin_tuple;
use crate::{
    PyToken, TYPE_ID_STRING, alloc_string, alloc_tuple, dec_ref_bits, exception_pending,
    inc_ref_bits, molt_getattr_builtin_attached_body, molt_index_attached_body, obj_from_bits,
    object_type_id, raise_exception, string_obj_to_owned,
};

pub(crate) unsafe fn operator_visit_owned_edges(
    shape: ObjectShapeId,
    ptr: *mut u8,
    mut visit: impl FnMut(u64),
) {
    unsafe {
        match shape {
            ObjectShapeId::OperatorItemGetter => (&*ptr.cast::<OperatorItemGetterPayload>())
                .owned_values()
                .into_iter()
                .for_each(&mut visit),
            ObjectShapeId::OperatorAttrGetter => (&*ptr.cast::<OperatorAttrGetterPayload>())
                .owned_values()
                .into_iter()
                .for_each(&mut visit),
            ObjectShapeId::OperatorMethodCaller => (&*ptr.cast::<OperatorMethodCallerPayload>())
                .owned_values()
                .into_iter()
                .for_each(&mut visit),
            _ => unreachable!("non-operator object shape"),
        }
    }
}

pub(crate) unsafe fn operator_detach_owned_edges(
    shape: ObjectShapeId,
    ptr: *mut u8,
    mut detach: impl FnMut(u64),
) {
    let none = MoltObject::none().bits();
    unsafe {
        match shape {
            ObjectShapeId::OperatorItemGetter => (&mut *ptr.cast::<OperatorItemGetterPayload>())
                .owned_slots()
                .map(|slot| std::mem::replace(slot, none))
                .into_iter()
                .for_each(&mut detach),
            ObjectShapeId::OperatorAttrGetter => (&mut *ptr.cast::<OperatorAttrGetterPayload>())
                .owned_slots()
                .map(|slot| std::mem::replace(slot, none))
                .into_iter()
                .for_each(&mut detach),
            ObjectShapeId::OperatorMethodCaller => (&mut *ptr
                .cast::<OperatorMethodCallerPayload>())
                .owned_slots()
                .map(|slot| std::mem::replace(slot, none))
                .into_iter()
                .for_each(&mut detach),
            _ => unreachable!("non-operator object shape"),
        }
    }
}

pub(crate) fn molt_operator_itemgetter_new_attached_body(
    _py: &crate::PyToken<'_>,
    owner: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(call) = crate::builtins::native_arguments::NativeArguments::read(
            _py,
            crate::NameId::Itemgetter.as_str(),
            args,
            kwargs,
        ) else {
            return MoltObject::none().bits();
        };
        let Some(class) = call.new_receiver(_py, owner) else {
            return MoltObject::none().bits();
        };
        if !call.keyword_view().is_empty() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "itemgetter() takes no keyword arguments",
            );
        }
        if call.values().is_empty() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                &molt_obj_model::argument_diagnostics::ArgumentDiagnostics::named("itemgetter")
                    .positional_range(1, 1, 0),
            );
        }
        let values = alloc_tuple(_py, call.values());
        if values.is_null() {
            return MoltObject::none().bits();
        }
        let values_bits = MoltObject::from_ptr(values).bits();
        let instance =
            unsafe { crate::alloc_instance_for_class(_py, obj_from_bits(class).as_ptr().unwrap()) };
        let Some(ptr) = obj_from_bits(instance).as_ptr() else {
            dec_ref_bits(_py, values_bits);
            return MoltObject::none().bits();
        };
        unsafe {
            ptr.cast::<OperatorItemGetterPayload>()
                .write(OperatorItemGetterPayload { items: values_bits })
        };
        instance
    })
}

pub(crate) fn molt_operator_attrgetter_new_attached_body(
    _py: &crate::PyToken<'_>,
    owner: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(call) = crate::builtins::native_arguments::NativeArguments::read(
            _py,
            crate::NameId::Attrgetter.as_str(),
            args,
            kwargs,
        ) else {
            return MoltObject::none().bits();
        };
        let Some(class) = call.new_receiver(_py, owner) else {
            return MoltObject::none().bits();
        };
        if !call.keyword_view().is_empty() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "attrgetter() takes no keyword arguments",
            );
        }
        if call.values().is_empty() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                &molt_obj_model::argument_diagnostics::ArgumentDiagnostics::named("attrgetter")
                    .positional_range(1, 1, 0),
            );
        }
        for &value in call.values() {
            if !obj_from_bits(value)
                .as_ptr()
                .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
            {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "attrgetter expects string attributes",
                );
            }
        }
        let values = alloc_tuple(_py, call.values());
        if values.is_null() {
            return MoltObject::none().bits();
        }
        let values_bits = MoltObject::from_ptr(values).bits();
        let instance =
            unsafe { crate::alloc_instance_for_class(_py, obj_from_bits(class).as_ptr().unwrap()) };
        let Some(ptr) = obj_from_bits(instance).as_ptr() else {
            dec_ref_bits(_py, values_bits);
            return MoltObject::none().bits();
        };
        unsafe {
            ptr.cast::<OperatorAttrGetterPayload>()
                .write(OperatorAttrGetterPayload { attrs: values_bits })
        };
        instance
    })
}

pub(crate) fn molt_operator_methodcaller_new_attached_body(
    _py: &crate::PyToken<'_>,
    owner: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(call) = crate::builtins::native_arguments::NativeArguments::read(
            _py,
            crate::NameId::Methodcaller.as_str(),
            args,
            kwargs,
        ) else {
            return MoltObject::none().bits();
        };
        let Some(class) = call.new_receiver(_py, owner) else {
            return MoltObject::none().bits();
        };
        if call.values().is_empty() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "methodcaller needs at least one argument, the method name",
            );
        }
        let name_bits = call.values()[0];
        if !obj_from_bits(name_bits)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
        {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "methodcaller() name must be str",
            );
        }
        let values = alloc_tuple(_py, &call.values()[1..]);
        if values.is_null() {
            return MoltObject::none().bits();
        }
        let values_bits = MoltObject::from_ptr(values).bits();
        let instance =
            unsafe { crate::alloc_instance_for_class(_py, obj_from_bits(class).as_ptr().unwrap()) };
        let Some(ptr) = obj_from_bits(instance).as_ptr() else {
            dec_ref_bits(_py, values_bits);
            return MoltObject::none().bits();
        };
        inc_ref_bits(_py, name_bits);
        inc_ref_bits(_py, kwargs);
        unsafe {
            ptr.cast::<OperatorMethodCallerPayload>()
                .write(OperatorMethodCallerPayload {
                    name: name_bits,
                    args: values_bits,
                    kwargs,
                });
        }
        instance
    })
}

pub(crate) fn molt_operator_itemgetter_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        crate::state::cache::retain_cached_result(_py, itemgetter_class(_py))
    })
}

pub(crate) fn molt_operator_attrgetter_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        crate::state::cache::retain_cached_result(_py, attrgetter_class(_py))
    })
}

pub(crate) fn molt_operator_methodcaller_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        crate::state::cache::retain_cached_result(_py, methodcaller_class(_py))
    })
}

pub(crate) fn molt_operator_itemgetter_call_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let items_bits = unsafe { (*self_ptr.cast::<OperatorItemGetterPayload>()).items };
        let Some(items) = obj_from_bits(items_bits)
            .as_ptr()
            .and_then(|ptr| unsafe { pin_tuple(_py, ptr) })
        else {
            return MoltObject::none().bits();
        };
        project_captured_tuple(_py, &items, |key| {
            molt_index_attached_body(_py, obj_bits, key)
        })
    })
}

fn project_captured_tuple(
    py: &PyToken<'_>,
    keys: &[u64],
    mut project: impl FnMut(u64) -> u64,
) -> u64 {
    if let [key] = keys {
        let result = project(*key);
        return if exception_pending(py) {
            MoltObject::none().bits()
        } else {
            result
        };
    }

    let mut projected = Vec::with_capacity(keys.len());
    for &key in keys {
        let value = project(key);
        if exception_pending(py) {
            break;
        }
        projected.push(value);
    }
    if !exception_pending(py) {
        let result = alloc_tuple_owned(py, &projected);
        if !result.is_null() {
            return MoltObject::from_ptr(result).bits();
        }
    }
    for value in projected {
        dec_ref_bits(py, value);
    }
    MoltObject::none().bits()
}

fn resolve_attr_path(_py: &PyToken<'_>, obj_bits: u64, name: &str) -> u64 {
    let missing = crate::missing_bits(_py);
    let mut current_bits = obj_bits;
    let mut current_owned = false;
    for part in name.split('.') {
        let part_ptr = alloc_string(_py, part.as_bytes());
        if part_ptr.is_null() {
            if current_owned {
                dec_ref_bits(_py, current_bits);
            }
            return MoltObject::none().bits();
        }
        let part_bits = MoltObject::from_ptr(part_ptr).bits();
        let next_bits = molt_getattr_builtin_attached_body(_py, current_bits, part_bits, missing);
        dec_ref_bits(_py, part_bits);
        if current_owned {
            dec_ref_bits(_py, current_bits);
        }
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if next_bits == missing {
            return raise_exception::<u64>(_py, BuiltinExc::AttributeError, name);
        }
        current_bits = next_bits;
        current_owned = true;
    }
    if current_owned {
        current_bits
    } else {
        MoltObject::none().bits()
    }
}

pub(crate) fn molt_operator_attrgetter_call_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let attrs_bits = unsafe { (*self_ptr.cast::<OperatorAttrGetterPayload>()).attrs };
        let Some(attrs) = obj_from_bits(attrs_bits)
            .as_ptr()
            .and_then(|ptr| unsafe { pin_tuple(_py, ptr) })
        else {
            return MoltObject::none().bits();
        };
        project_captured_tuple(_py, &attrs, |attr| {
            let name = string_obj_to_owned(obj_from_bits(attr)).unwrap_or_default();
            resolve_attr_path(_py, obj_bits, &name)
        })
    })
}

pub(crate) fn molt_operator_methodcaller_call_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let &OperatorMethodCallerPayload {
            name: name_bits,
            args: args_bits,
            kwargs: kwargs_bits,
        } = unsafe { &*self_ptr.cast::<OperatorMethodCallerPayload>() };
        let missing = crate::missing_bits(_py);
        let method_bits = molt_getattr_builtin_attached_body(_py, obj_bits, name_bits, missing);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if method_bits == missing {
            let name = string_obj_to_owned(obj_from_bits(name_bits)).unwrap_or_default();
            return raise_exception::<u64>(_py, BuiltinExc::AttributeError, &name);
        }
        let args = obj_from_bits(args_bits)
            .as_ptr()
            .and_then(|ptr| unsafe { pin_tuple(_py, ptr) });
        let arg_list = args.as_deref().unwrap_or(&[]);
        let mapping = if obj_from_bits(kwargs_bits).as_ptr().is_some() {
            kwargs_bits
        } else {
            MoltObject::none().bits()
        };
        unsafe { crate::call::bind::call_bind_capi(_py, method_bits, None, arg_list, mapping) }
    })
}

include!("../../attached_exports_generated/builtins/operator/getter_objects.rs");
