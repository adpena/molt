// Binary pickle unpickling (load) VM: stack items, apply ops, global resolution.

use super::*;
use crate::RuntimeName;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;

#[derive(Clone, Debug)]
pub(crate) enum PickleVmItem {
    Value(u64),
    Global(PickleGlobal),
    Mark,
}

fn pickle_apply_dict_state(
    _py: &crate::PyToken<'_>,
    inst_bits: u64,
    dict_state_bits: u64,
) -> Result<(), u64> {
    if obj_from_bits(dict_state_bits).is_none() {
        return Ok(());
    }
    let Some(state_ptr) = obj_from_bits(dict_state_bits).as_ptr() else {
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: BUILD state must be dict"));
    };
    if unsafe { object_type_id(state_ptr) } != TYPE_ID_DICT {
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: BUILD state must be dict"));
    }

    // CPython BUILD updates __dict__ directly; only the separate slot-state
    // dictionary below uses setattr. Materialization moves inferred fields to
    // their canonical dictionary owner before this update.
    if unsafe { crate::dict_len(state_ptr) == 0 } {
        return Ok(());
    }
    let Some(name) = crate::NameId::DunderDict.owned_bits(_py) else {
        return Err(MoltObject::none().bits());
    };
    let dictionary = crate::molt_get_attr_name_attached_body(_py, inst_bits, name);
    molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(_py, name));
    if exception_pending(_py) {
        dec_ref_bits(_py, dictionary);
        return Err(MoltObject::none().bits());
    }
    let Some(_target) = obj_from_bits(dictionary)
        .as_ptr()
        .filter(|target| unsafe { object_type_id(*target) == TYPE_ID_DICT })
    else {
        dec_ref_bits(_py, dictionary);
        return Err(
            PickleError::Unpickling.raise(_py, "pickle.loads: instance __dict__ must be dict")
        );
    };
    let completed = unsafe {
        crate::dict_update_apply(
            _py,
            crate::DictUpdateTarget::Storage(dictionary),
            dict_state_bits,
        )
    };
    dec_ref_bits(_py, dictionary);
    if !completed {
        return Err(MoltObject::none().bits());
    }
    Ok(())
}

pub(crate) fn pickle_vm_item_to_bits(
    _py: &crate::PyToken<'_>,
    item: &PickleVmItem,
) -> Result<u64, u64> {
    match item {
        PickleVmItem::Value(bits) => Ok(*bits),
        PickleVmItem::Global(global) => pickle_global_callable_bits(_py, *global),
        PickleVmItem::Mark => {
            Err(PickleError::Unpickling.raise(_py, "pickle.loads: mark not found"))
        }
    }
}

pub(crate) fn pickle_vm_pop_mark_items(
    _py: &crate::PyToken<'_>,
    stack: &mut Vec<PickleVmItem>,
) -> Result<Vec<PickleVmItem>, u64> {
    let mut out: Vec<PickleVmItem> = Vec::new();
    while let Some(item) = stack.pop() {
        if matches!(item, PickleVmItem::Mark) {
            out.reverse();
            return Ok(out);
        }
        out.push(item);
    }
    Err(PickleError::Unpickling.raise(_py, "pickle.loads: mark not found"))
}

/// CPython's do_append (`Modules/_pickle.c`): an exact list appends in place;
/// any other object receives the items through its extend() when it has one,
/// else through append() one item at a time.
pub(crate) fn pickle_vm_append_items(
    _py: &crate::PyToken<'_>,
    target_bits: u64,
    items: &[u64],
) -> Result<(), u64> {
    let exact_list = obj_from_bits(target_bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe {
            object_type_id(ptr) == TYPE_ID_LIST
                && crate::object::iterable::builtin_receiver(_py, ptr)
        });
    if exact_list {
        for &item in items {
            let _ = crate::molt_list_append_attached_body(_py, target_bits, item);
            if exception_pending(_py) {
                return Err(MoltObject::none().bits());
            }
        }
        return Ok(());
    }
    if let Some(extend_bits) = pickle_attr_optional(_py, target_bits, crate::NameId::Extend)? {
        let list_ptr = alloc_list_with_capacity(_py, items, items.len());
        if list_ptr.is_null() {
            dec_ref_bits(_py, extend_bits);
            return Err(MoltObject::none().bits());
        }
        let list_bits = MoltObject::from_ptr(list_ptr).bits();
        let result = unsafe { call_callable1(_py, extend_bits, list_bits) };
        dec_ref_bits(_py, list_bits);
        dec_ref_bits(_py, extend_bits);
        if exception_pending(_py) {
            return Err(MoltObject::none().bits());
        }
        dec_ref_bits(_py, result);
        return Ok(());
    }
    let Some(append_bits) = pickle_attr_optional(_py, target_bits, crate::NameId::Append)? else {
        let type_name = object_type_name(_py, TypeNameForm::TpName100, target_bits);
        let message = format!("'{type_name}' object has no attribute 'append'");
        return Err(raise_exception(
            _py,
            crate::BuiltinExc::AttributeError,
            &message,
        ));
    };
    for &item in items {
        let result = unsafe { call_callable1(_py, append_bits, item) };
        if exception_pending(_py) {
            dec_ref_bits(_py, append_bits);
            return Err(MoltObject::none().bits());
        }
        dec_ref_bits(_py, result);
    }
    dec_ref_bits(_py, append_bits);
    Ok(())
}

/// CPython's do_setitems (`Modules/_pickle.c`): the target need not be a dict;
/// each key/value pair goes through PyObject_SetItem, which `molt_store_index`
/// implements (an exact dict sets in place, any other object calls its
/// `__setitem__`). The pair count is checked before any item is set.
pub(crate) fn pickle_vm_setitems(
    _py: &crate::PyToken<'_>,
    target_bits: u64,
    pairs: &[u64],
) -> Result<(), u64> {
    if !pairs.len().is_multiple_of(2) {
        return Err(PickleError::Unpickling.raise(_py, "odd number of items for SETITEMS"));
    }
    for &[key, value] in pairs.as_chunks::<2>().0 {
        let _ = crate::molt_store_index_attached_body(_py, target_bits, key, value);
        if exception_pending(_py) {
            return Err(MoltObject::none().bits());
        }
    }
    Ok(())
}

pub(crate) fn pickle_vm_pop_value(
    _py: &crate::PyToken<'_>,
    stack: &mut Vec<PickleVmItem>,
) -> Result<u64, u64> {
    let item = stack
        .pop()
        .ok_or_else(|| PickleError::Unpickling.raise(_py, "pickle.loads: stack underflow"))?;
    pickle_vm_item_to_bits(_py, &item)
}

pub(crate) fn pickle_resolve_global_bits(
    _py: &crate::PyToken<'_>,
    module: &str,
    name: &str,
) -> Result<u64, u64> {
    resolve_global_attributes(_py, module, [name])
}

pub(crate) fn pickle_resolve_qualified_global_bits(
    py: &crate::PyToken<'_>,
    module: &str,
    name: &str,
) -> Result<u64, u64> {
    resolve_global_attributes(py, module, name.split('.'))
}

fn resolve_global_attributes<'a>(
    py: &crate::PyToken<'_>,
    module: &str,
    names: impl IntoIterator<Item = &'a str>,
) -> Result<u64, u64> {
    let none = MoltObject::none().bits();
    let module_bits = alloc_string_bits(py, module).ok_or(none)?;
    let mut value = crate::molt_module_import_attached_body(py, module_bits);
    dec_ref_bits(py, module_bits);
    if exception_pending(py) {
        return Err(none);
    }
    for name in names {
        let Some(name_bits) = alloc_string_bits(py, name) else {
            dec_ref_bits(py, value);
            return Err(none);
        };
        let next = crate::molt_object_getattribute_attached_body(py, value, name_bits);
        dec_ref_bits(py, name_bits);
        dec_ref_bits(py, value);
        if exception_pending(py) {
            return Err(none);
        }
        value = next;
    }
    Ok(value)
}

pub(crate) fn pickle_resolve_global_with_hook(
    _py: &crate::PyToken<'_>,
    module: &str,
    name: &str,
    find_class_bits: Option<u64>,
    protocol: u8,
) -> Result<u64, u64> {
    if let Some(callback_bits) = find_class_bits {
        let Some(module_bits) = alloc_string_bits(_py, module) else {
            return Err(MoltObject::none().bits());
        };
        let Some(name_bits) = alloc_string_bits(_py, name) else {
            dec_ref_bits(_py, module_bits);
            return Err(MoltObject::none().bits());
        };
        let out_bits = unsafe { call_callable2(_py, callback_bits, module_bits, name_bits) };
        dec_ref_bits(_py, module_bits);
        dec_ref_bits(_py, name_bits);
        if exception_pending(_py) {
            return Err(MoltObject::none().bits());
        }
        return Ok(out_bits);
    }
    if protocol >= PICKLE_PROTO_4 as u8 {
        pickle_resolve_qualified_global_bits(_py, module, name)
    } else {
        pickle_resolve_global_bits(_py, module, name)
    }
}

pub(crate) fn pickle_lookup_extension_bits(
    _py: &crate::PyToken<'_>,
    code: i64,
    find_class_bits: Option<u64>,
    protocol: u8,
) -> Result<u64, u64> {
    let copyreg_bits = pickle_resolve_global_bits(
        _py,
        "copyreg",
        crate::NameId::PrivateInvertedRegistry.as_str(),
    )?;
    let Some(dict_ptr) = obj_from_bits(copyreg_bits).as_ptr() else {
        dec_ref_bits(_py, copyreg_bits);
        return Err(
            PickleError::Unpickling.raise(_py, "pickle.loads: extension registry unavailable")
        );
    };
    if unsafe { object_type_id(dict_ptr) } != TYPE_ID_DICT {
        dec_ref_bits(_py, copyreg_bits);
        return Err(
            PickleError::Unpickling.raise(_py, "pickle.loads: extension registry unavailable")
        );
    }
    let code_bits = MoltObject::from_int(code).bits();
    let entry_bits = unsafe { dict_get_in_place(_py, dict_ptr, code_bits) };
    let entry_bits = match entry_bits {
        Ok(value) => value,
        Err(()) => {
            dec_ref_bits(_py, copyreg_bits);
            return Err(MoltObject::none().bits());
        }
    };
    let Some(entry_bits) = entry_bits else {
        dec_ref_bits(_py, copyreg_bits);
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: unknown extension code"));
    };
    let Some(entry_ptr) = obj_from_bits(entry_bits).as_ptr() else {
        dec_ref_bits(_py, copyreg_bits);
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: invalid extension entry"));
    };
    if unsafe { object_type_id(entry_ptr) } != TYPE_ID_TUPLE {
        dec_ref_bits(_py, copyreg_bits);
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: invalid extension entry"));
    }
    let Some(fields) = (unsafe {
        crate::object::seq_access::snapshot(_py, entry_ptr, "sequence snapshot allocation failed")
    }) else {
        dec_ref_bits(_py, copyreg_bits);
        return Err(MoltObject::none().bits());
    };
    if fields.len() != 2 {
        dec_ref_bits(_py, copyreg_bits);
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: invalid extension entry"));
    }
    let Some(module) = string_obj_to_owned(obj_from_bits(fields[0])) else {
        dec_ref_bits(_py, copyreg_bits);
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: invalid extension entry"));
    };
    let Some(name) = string_obj_to_owned(obj_from_bits(fields[1])) else {
        dec_ref_bits(_py, copyreg_bits);
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: invalid extension entry"));
    };
    dec_ref_bits(_py, copyreg_bits);
    pickle_resolve_global_with_hook(_py, &module, &name, find_class_bits, protocol)
}

pub(crate) fn pickle_apply_newobj(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    args_bits: u64,
    kwargs_bits: Option<u64>,
) -> Result<u64, u64> {
    let new_bits = pickle_attr_required(
        _py,
        PickleError::Unpickling,
        cls_bits,
        crate::NameId::DunderNew,
    )?;
    let Some(args_ptr) = obj_from_bits(args_bits).as_ptr() else {
        dec_ref_bits(_py, new_bits);
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: NEWOBJ args must be tuple"));
    };
    if unsafe { object_type_id(args_ptr) } != TYPE_ID_TUPLE {
        dec_ref_bits(_py, new_bits);
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: NEWOBJ args must be tuple"));
    }
    let Some(args) = (unsafe {
        crate::object::seq_access::snapshot(_py, args_ptr, "sequence snapshot allocation failed")
    }) else {
        dec_ref_bits(_py, new_bits);
        return Err(MoltObject::none().bits());
    };
    if let Some(kw_bits) = kwargs_bits {
        let Some(kw_ptr) = obj_from_bits(kw_bits).as_ptr() else {
            dec_ref_bits(_py, new_bits);
            return Err(
                PickleError::Unpickling.raise(_py, "pickle.loads: NEWOBJ_EX kwargs must be dict")
            );
        };
        if unsafe { object_type_id(kw_ptr) } != TYPE_ID_DICT {
            dec_ref_bits(_py, new_bits);
            return Err(
                PickleError::Unpickling.raise(_py, "pickle.loads: NEWOBJ_EX kwargs must be dict")
            );
        }
    }
    let mapping = kwargs_bits.unwrap_or_else(|| MoltObject::none().bits());
    let out_bits =
        unsafe { crate::call::bind::call_bind_capi(_py, new_bits, Some(cls_bits), &args, mapping) };

    dec_ref_bits(_py, new_bits);
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    // Initialize typed field slots to the missing sentinel so that
    // uninitialized fields (from __new__ without __init__) are properly
    // recognized as absent by hasattr/getattr.
    pickle_init_missing_fields(_py, out_bits);
    Ok(out_bits)
}

/// Initialize all typed field slots to the missing
/// sentinel. Called after NEWOBJ to ensure fields not populated by BUILD are
/// correctly absent.
fn pickle_init_missing_fields(_py: &crate::PyToken<'_>, inst_bits: u64) {
    let Some(inst_ptr) = obj_from_bits(inst_bits).as_ptr() else {
        return;
    };
    if unsafe { crate::object::object_has_class_shape(inst_ptr) } {
        unsafe { crate::object::field_storage::reset(_py, inst_ptr) };
    }
}

pub(crate) fn pickle_apply_build(
    _py: &crate::PyToken<'_>,
    inst_bits: u64,
    state_bits: u64,
) -> Result<u64, u64> {
    if obj_from_bits(state_bits).is_none() {
        return Ok(inst_bits);
    }
    if let Some(setstate_bits) =
        pickle_attr_optional(_py, inst_bits, crate::NameId::DunderSetstate)?
    {
        let _ = unsafe { call_callable1(_py, setstate_bits, state_bits) };
        dec_ref_bits(_py, setstate_bits);
        if exception_pending(_py) {
            return Err(MoltObject::none().bits());
        }
        return Ok(inst_bits);
    }
    let mut dict_state_bits = state_bits;
    let mut slot_state_bits: Option<u64> = None;
    if let Some(state_ptr) = obj_from_bits(state_bits).as_ptr()
        && unsafe { object_type_id(state_ptr) } == TYPE_ID_TUPLE
        && let Some((dict_bits, slots_bits)) =
            unsafe { crate::object::seq_access::tuple_pair(state_ptr) }
    {
        dict_state_bits = dict_bits;
        slot_state_bits = Some(slots_bits);
    }
    pickle_apply_dict_state(_py, inst_bits, dict_state_bits)?;
    if let Some(slot_bits) = slot_state_bits
        && !obj_from_bits(slot_bits).is_none()
    {
        let Some(slot_ptr) = obj_from_bits(slot_bits).as_ptr() else {
            return Err(
                PickleError::Unpickling.raise(_py, "pickle.loads: BUILD slot state must be dict")
            );
        };
        if unsafe { object_type_id(slot_ptr) } != TYPE_ID_DICT {
            return Err(
                PickleError::Unpickling.raise(_py, "pickle.loads: BUILD slot state must be dict")
            );
        }
        let Some(pairs) = (unsafe {
            crate::object::ops_dict::dict_snapshot(
                _py,
                slot_ptr,
                crate::object::ops_dict::DictSnapshotKind::Entries,
            )
        }) else {
            return Err(MoltObject::none().bits());
        };
        let mut idx = 0usize;
        while idx + 1 < pairs.len() {
            let key_bits = pairs[idx];
            let value_bits = pairs[idx + 1];
            let _ = crate::molt_set_attr_name_attached_body(_py, inst_bits, key_bits, value_bits);
            if exception_pending(_py) {
                return Err(MoltObject::none().bits());
            }
            idx += 2;
        }
    }
    Ok(inst_bits)
}

pub(crate) fn pickle_apply_reduce_vm(
    _py: &crate::PyToken<'_>,
    callable: PickleVmItem,
    args_bits: u64,
) -> Result<u64, u64> {
    let Some(args_ptr) = obj_from_bits(args_bits).as_ptr() else {
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: reduce args must be tuple"));
    };
    if unsafe { object_type_id(args_ptr) } != TYPE_ID_TUPLE {
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: reduce args must be tuple"));
    }
    let Some(args) = (unsafe {
        crate::object::seq_access::snapshot(_py, args_ptr, "sequence snapshot allocation failed")
    }) else {
        return Err(MoltObject::none().bits());
    };
    let out_bits = match callable {
        PickleVmItem::Mark => {
            return Err(PickleError::Unpickling.raise(_py, "pickle.loads: mark cannot be called"));
        }
        PickleVmItem::Global(PickleGlobal::CodecsEncode) => {
            if args.is_empty() || args.len() > 2 {
                return Err(PickleError::Unpickling
                    .raise(_py, "pickle.loads: _codecs.encode expects 1 or 2 arguments"));
            }
            let Some(text) = string_obj_to_owned(obj_from_bits(args[0])) else {
                return Err(PickleError::Unpickling
                    .raise(_py, "pickle.loads: _codecs.encode text must be str"));
            };
            let encoding = if args.len() == 1 {
                "utf-8".to_string()
            } else {
                let Some(enc) = string_obj_to_owned(obj_from_bits(args[1])) else {
                    return Err(PickleError::Unpickling
                        .raise(_py, "pickle.loads: _codecs.encode encoding must be str"));
                };
                enc
            };
            pickle_encode_text(_py, &text, &encoding)?
        }
        PickleVmItem::Global(global) => {
            let callable_bits = pickle_global_callable_bits(_py, global)?;
            let out_bits = pickle_call_with_args(_py, callable_bits, &args);
            if exception_pending(_py) {
                return Err(MoltObject::none().bits());
            }
            out_bits
        }
        PickleVmItem::Value(callable_bits) => {
            let out_bits = pickle_call_with_args(_py, callable_bits, &args);
            if exception_pending(_py) {
                return Err(MoltObject::none().bits());
            }
            out_bits
        }
    };
    Ok(out_bits)
}

pub(crate) fn pickle_apply_reduce_bits(
    _py: &crate::PyToken<'_>,
    callable_bits: u64,
    args_bits: u64,
) -> Result<u64, u64> {
    let Some(args_ptr) = obj_from_bits(args_bits).as_ptr() else {
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: reduce args must be tuple"));
    };
    if unsafe { object_type_id(args_ptr) } != TYPE_ID_TUPLE {
        return Err(PickleError::Unpickling.raise(_py, "pickle.loads: reduce args must be tuple"));
    }
    let Some(args) = (unsafe {
        crate::object::seq_access::snapshot(_py, args_ptr, "sequence snapshot allocation failed")
    }) else {
        return Err(MoltObject::none().bits());
    };
    let out_bits = pickle_call_with_args(_py, callable_bits, &args);
    if exception_pending(_py) {
        Err(MoltObject::none().bits())
    } else {
        Ok(out_bits)
    }
}

pub(crate) fn pickle_memo_set(
    _py: &crate::PyToken<'_>,
    memo: &mut Vec<Option<PickleVmItem>>,
    index: usize,
    item: PickleVmItem,
) {
    if memo.len() <= index {
        memo.resize(index + 1, None);
    }
    memo[index] = Some(item);
}

pub(crate) fn pickle_memo_get(
    _py: &crate::PyToken<'_>,
    memo: &[Option<PickleVmItem>],
    index: usize,
) -> Result<PickleVmItem, u64> {
    if let Some(Some(item)) = memo.get(index) {
        return Ok(item.clone());
    }
    let msg = format!("pickle.loads: memo key {} missing", index);
    Err(PickleError::Unpickling.raise(_py, &msg))
}
