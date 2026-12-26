//! Mapping traversal shared by dictionary updates and call keyword expansion.
//! Direct dictionaries supply cached hashes. Other mappings materialize keys
//! before value lookup; the destination decides whether duplicates are legal.

use super::iterable::OwnedIterator;
use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::{full_name_from, object_type_name};
use crate::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MergeOutcome {
    Complete,
    /// Keys are absent. A lookup AttributeError, if raised, remains pending.
    NotMapping,
    Error,
}

/// Resolve direct merge storage only when the source retains dict.__iter__.
/// The original object remains the protocol receiver on the slow path.
pub(crate) unsafe fn direct_dict(py: &PyToken<'_>, source: u64) -> Result<Option<u64>, ()> {
    let class = type_of_bits(py, source);
    if class == builtin_classes(py).frozendict {
        return Ok(Some(source));
    }
    if class == builtin_classes(py).dict {
        return super::ops::dict_backing_bits(py, source);
    }
    if !unsafe { crate::object::class_layout::is_real_subtype(py, class, builtin_classes(py).dict) }
    {
        return Ok(None);
    }
    let Some(class_ptr) = obj_from_bits(class).as_ptr() else {
        return Ok(None);
    };
    let Some(dict_class) = obj_from_bits(builtin_classes(py).dict).as_ptr() else {
        return Ok(None);
    };
    let Some(name) = crate::NameId::DunderIter.owned_bits(py) else {
        return Err(());
    };
    let same = (|| unsafe {
        Ok::<_, ()>(
            class_attr_lookup_raw_mro(py, class_ptr, name)?
                == class_attr_lookup_raw_mro(py, dict_class, name)?,
        )
    })();
    dec_ref_bits(py, name);
    if same? {
        super::ops::dict_backing_bits(py, source)
    } else {
        Ok(None)
    }
}

/// The backing dict of an exact mappingproxy over an exact dict whose keys are
/// all exact strs. The proxy's keys() and __getitem__ forward to dict's own
/// methods, and with str keys neither hashing nor lookup runs Python code, so
/// a merge may snapshot the keys and look each one up natively: the order of
/// CPython's generic proxy merge, without dispatch through the proxy.
/// `type.__dict__` is this shape (dir() merges it per class in the MRO).
unsafe fn exact_str_proxy_backing(py: &PyToken<'_>, source: u64) -> Option<*mut u8> {
    if type_of_bits(py, source) != crate::builtins::types::mappingproxy_class_bits(py) {
        return None;
    }
    let proxy = obj_from_bits(source).as_ptr()?;
    let mapping = unsafe { crate::builtins::types::mappingproxy_mapping_bits(proxy) };
    if type_of_bits(py, mapping) != builtin_classes(py).dict {
        return None;
    }
    let backing = super::ops::dict_backing_bits(py, mapping).ok()??;
    let dict = obj_from_bits(backing).as_ptr()?;
    if unsafe { (*dict_storage_ptr(dict)).kind } == DictKeyKind::Unicode {
        return Some(dict);
    }
    // A general table can retain its kind after the last non-string key is removed.
    let str_class = builtin_classes(py).str;
    let mut cursor = 0;
    while let Some(row) = unsafe { dict_next_entry(dict, &mut cursor) } {
        if type_of_bits(py, row.key) != str_class {
            return None;
        }
    }
    Some(dict)
}

/// Consume a mapping method's owned output using CPython method_output_as_list.
/// Exact semantic lists retain identity, including specialized int/bool storage.
/// Length hints belong to the first iterator, never the method output.
pub(crate) fn output_as_list(
    py: &PyToken<'_>,
    source: u64,
    method: &[u8],
    output: u64,
) -> Option<u64> {
    use molt_cpython_abi::api::errors::with_preserved_error;
    if exception_pending(py) {
        dec_ref_bits(py, output);
        return None;
    }
    if type_of_bits(py, output) == builtin_classes(py).list {
        return Some(output);
    }
    let first = OwnedIterator::new(py, output);
    if first.is_none() {
        let exception = molt_exception_last_pending_attached_body(py);
        if crate::builtins::exceptions::exception_matches_kind(
            py,
            exception,
            crate::BuiltinExc::TypeError,
        ) {
            // Replace the pending TypeError, retaining only the independently
            // handled exception as implicit context, just like PyErr_Format.
            clear_exception(py);
            let owner =
                object_type_name(py, full_name_from(py, 15, TypeNameForm::TpName200), source);
            let result =
                object_type_name(py, full_name_from(py, 15, TypeNameForm::TpName200), output);
            let owner = owner.as_bytes();
            let result = result.as_bytes();
            let message = [
                &owner[..owner.len().min(200)],
                b".",
                method,
                b"() returned a non-iterable (type ",
                &result[..result.len().min(200)],
                b")",
            ]
            .concat();
            crate::builtins::exceptions::raise_exception_bytes::<()>(
                py,
                BuiltinExc::TypeError,
                &message,
            );
        }
        with_preserved_error(|| dec_ref_bits(py, exception));
        dec_ref_bits(py, output);
        return None;
    }
    dec_ref_bits(py, output);
    let first = first.unwrap();
    let list = unsafe { super::ops::list_from_iter_bits(py, first.bits()) };
    drop(first);
    list
}

pub(crate) unsafe fn apply(
    py: &PyToken<'_>,
    source: u64,
    direct_target: Option<*mut u8>,
    mut accept_key: impl FnMut(u64, Option<u64>) -> bool,
    mut insert: impl FnMut(u64, u64, Option<u64>) -> bool,
) -> MergeOutcome {
    unsafe {
        let Some(ptr) = obj_from_bits(source).as_ptr() else {
            return MergeOutcome::NotMapping;
        };
        if let Some(backing) = match direct_dict(py, source) {
            Ok(backing) => backing,
            Err(()) => return MergeOutcome::Error,
        } {
            let ptr = obj_from_bits(backing).as_ptr().unwrap();
            if let Some(target) = direct_target {
                if target == ptr || dict_len(ptr) == 0 {
                    return MergeOutcome::Complete;
                }
                let table_size = dict_table_slots(ptr);
                if dict_len(target) == 0
                    && dict_len(ptr) == dict_entries(ptr).len()
                    && (table_size == 8
                        || super::ops::dict_usable_capacity(table_size / 2) < dict_len(ptr))
                {
                    return if super::ops::dict_clone_into_empty(py, ptr, target) {
                        MergeOutcome::Complete
                    } else {
                        MergeOutcome::Error
                    };
                }
                if !super::ops::dict_reserve_merge(py, target, ptr) {
                    return MergeOutcome::Error;
                }
            }
            // CPython 3.12 observes physical key-table extent; 3.13+ observes
            // live cardinality. Select once from the frozen runtime target.
            let live_size = crate::object::ops_sys::runtime_target_at_least(py, 3, 13);
            let source_size = || {
                if live_size {
                    dict_len(ptr)
                } else {
                    dict_entries(ptr).len()
                }
            };
            let original_size = source_size();
            let mut cursor = 0;
            while let Some(row) = dict_next_entry(ptr, &mut cursor) {
                // No source backing borrow survives Python hash/equality or a
                // destination setter. Pin both objects before invoking it.
                let (key, value, hash) = (
                    row.key,
                    row.value,
                    row.hash.expect("live dictionary row").get(),
                );
                inc_ref_bits(py, key);
                inc_ref_bits(py, value);
                let ok = accept_key(key, Some(hash)) && insert(key, value, Some(hash));
                // Direct dictionary merge retires value before key. Their
                // finalizers may mutate the source before its selected size check.
                dec_ref_bits(py, value);
                dec_ref_bits(py, key);
                if !ok {
                    return MergeOutcome::Error;
                }
                if source_size() != original_size {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::RuntimeError,
                        "dict mutated during update",
                    );
                    return MergeOutcome::Error;
                }
            }
            return MergeOutcome::Complete;
        }
        if let Some(dict) = exact_str_proxy_backing(py, source) {
            // Snapshot the keys (dict.keys() as a list), then look each one up:
            // a finalizer a replaced target value runs may still mutate the
            // class dict, and a key it deleted raises KeyError as in CPython.
            let mut keys = Vec::with_capacity(dict_len(dict));
            let mut cursor = 0;
            while let Some(row) = dict_next_entry(dict, &mut cursor) {
                inc_ref_bits(py, row.key);
                keys.push((row.key, row.hash.expect("live dictionary row").get()));
            }
            let mut outcome = MergeOutcome::Complete;
            for (key, hash) in keys {
                if outcome == MergeOutcome::Complete {
                    outcome = if !accept_key(key, Some(hash)) {
                        MergeOutcome::Error
                    } else {
                        match super::ops::dict_get_with_hash_in_place(py, dict, key, hash) {
                            Ok(Some(value)) => {
                                inc_ref_bits(py, value);
                                let ok = insert(key, value, Some(hash));
                                dec_ref_bits(py, value);
                                if ok {
                                    MergeOutcome::Complete
                                } else {
                                    MergeOutcome::Error
                                }
                            }
                            Ok(None) => {
                                crate::builtins::exceptions::raise_key_error_with_key::<()>(
                                    py, key,
                                );
                                MergeOutcome::Error
                            }
                            Err(()) => MergeOutcome::Error,
                        }
                    };
                }
                dec_ref_bits(py, key);
            }
            return outcome;
        }
        let Some(name) = crate::NameId::Keys.owned_bits(py) else {
            return MergeOutcome::Error;
        };
        let method = crate::builtins::attributes::attr_lookup_ptr(py, ptr, name).into_result();
        dec_ref_bits(py, name);
        let method = match method {
            Ok(method) => method,
            Err(()) => {
                let error = molt_exception_last_pending_attached_body(py);
                let missing = crate::builtins::exceptions::exception_matches_kind(
                    py,
                    error,
                    crate::BuiltinExc::AttributeError,
                );
                molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, error));
                return if missing {
                    MergeOutcome::NotMapping
                } else {
                    MergeOutcome::Error
                };
            }
        };
        let Some(method) = method else {
            return MergeOutcome::NotMapping;
        };
        let output = call_callable0(py, method);
        dec_ref_bits(py, method);
        let Some(keys) = output_as_list(py, source, b"keys", output) else {
            return MergeOutcome::Error;
        };
        let iter = OwnedIterator::new(py, keys);
        dec_ref_bits(py, keys);
        let Some(mut iter) = iter else {
            return MergeOutcome::Error;
        };
        loop {
            let key = match iter.next() {
                Ok(Some(key)) => key,
                Ok(None) => return MergeOutcome::Complete,
                Err(molt_runtime_core::ErrorIndicatorSet) => return MergeOutcome::Error,
            };
            if !accept_key(key, None) {
                dec_ref_bits(py, key);
                return MergeOutcome::Error;
            }
            let value = molt_getitem_method_attached_body(py, source, key);
            let ok = !exception_pending(py) && insert(key, value, None);
            dec_ref_bits(py, key);
            dec_ref_bits(py, value);
            if !ok {
                return MergeOutcome::Error;
            }
        }
    }
}

/// Merge a mapping into a dictionary without the sequence-of-pairs fallback.
/// The caller owns its public diagnostic when the source is not a mapping.
#[must_use]
pub(crate) unsafe fn unpack_dict(py: &PyToken<'_>, target: *mut u8, source: u64) -> MergeOutcome {
    unsafe {
        let outcome = apply(
            py,
            source,
            Some(target),
            |_, _| true,
            |key, value, hash| insert_dict(py, target, key, value, hash),
        );
        // The strict boundary materializes missing-keys failure. General update
        // still takes its pairs fallback without allocating a synthetic error.
        if outcome == MergeOutcome::NotMapping && !exception_pending(py) {
            let name = object_type_name(py, TypeNameForm::TpName100, source);
            raise_exception::<()>(
                py,
                BuiltinExc::AttributeError,
                &format!("'{name}' object has no attribute 'keys'"),
            );
        }
        outcome
    }
}

/// Reject duplicates using Python dictionary hash/equality/truth semantics.
pub(crate) unsafe fn keyword_available(
    py: &PyToken<'_>,
    target: *mut u8,
    key: u64,
    hash: Option<u64>,
) -> bool {
    unsafe {
        // Generic mappings intentionally hash once here and once on insert,
        // including the first key in an initially empty destination.
        let found = match if let Some(hash) = hash {
            super::ops::dict_find_entry_with_hash(py, target, key, hash)
        } else {
            super::ops::dict_find_entry(py, target, key)
        } {
            Ok(found) => found.is_some(),
            Err(()) => return false,
        };
        if found {
            let name = crate::object::ops_format::format_obj_str_bytes(py, obj_from_bits(key));
            if !exception_pending(py) {
                let message = [
                    b"got multiple values for keyword argument '".as_slice(),
                    &name,
                    b"'",
                ]
                .concat();
                crate::builtins::exceptions::raise_exception_bytes::<()>(
                    py,
                    BuiltinExc::TypeError,
                    &message,
                );
            }
            return false;
        }
        true
    }
}

pub(crate) unsafe fn insert_dict(
    py: &PyToken<'_>,
    target: *mut u8,
    key: u64,
    value: u64,
    hash: Option<u64>,
) -> bool {
    unsafe {
        if let Some(hash) = hash {
            super::ops::dict_set_with_hash_in_place(py, target, key, value, hash)
        } else {
            super::ops::dict_set_in_place(py, target, key, value)
        }
    }
}

pub(crate) unsafe fn merge_keywords(py: &PyToken<'_>, target: *mut u8, mapping: u64) -> bool {
    let result = unsafe {
        apply(
            py,
            mapping,
            Some(target),
            |key, hash| keyword_available(py, target, key, hash),
            |key, value, hash| insert_dict(py, target, key, value, hash),
        )
    };
    match result {
        MergeOutcome::Complete => true,
        MergeOutcome::Error => false,
        MergeOutcome::NotMapping => {
            clear_exception(py);
            if crate::object::ops_sys::runtime_target_minor(py) >= 15 {
                // _PyEval_FormatKwargsError uses %T, including the defining
                // module and qualname for heap types.
                let name = super::ops_format::format_diagnostic_type_name_bytes(
                    py,
                    obj_from_bits(mapping),
                );
                let mut message = b"Value after ** must be a mapping, not ".to_vec();
                message.extend(name);
                crate::builtins::exceptions::raise_exception_bytes::<()>(
                    py,
                    BuiltinExc::TypeError,
                    &message,
                );
            } else {
                raise_exception::<()>(
                    py,
                    BuiltinExc::TypeError,
                    "argument after ** must be a mapping",
                );
            }
            false
        }
    }
}

/// This is a call boundary operation, never an operand-expansion operation.
pub(crate) unsafe fn validate_keywords(py: &PyToken<'_>, dict: *mut u8) -> bool {
    validate_keyword_names(py, unsafe { dict_live_entries(dict) }.map(|row| row.key))
}

/// Keyword names at a call boundary are strings (`str` storage, subclasses
/// included), whether they still sit in the call's mapping or were already
/// unpacked from it.
pub(crate) fn validate_keyword_names(
    py: &PyToken<'_>,
    names: impl IntoIterator<Item = u64>,
) -> bool {
    for name in names {
        if !obj_from_bits(name)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
        {
            raise_exception::<()>(py, BuiltinExc::TypeError, "keywords must be strings");
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_probe_uses_dictionary_equality_not_carrier_identity() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let truth = MoltObject::from_bool(true).bits();
                let one = MoltObject::from_int(1).bits();
                let first = MoltObject::from_int(3).bits();
                let second = MoltObject::from_int(4).bits();
                let dict = alloc_dict_with_pairs(_py, &[truth, first]);
                assert!(!dict.is_null());
                assert_eq!(
                    crate::object::ops::dict_get_in_place(_py, dict, one).unwrap(),
                    Some(first)
                );
                assert!(crate::object::ops::dict_set_inline_int_in_place(
                    _py, dict, one, 1, second
                ));
                assert!(!exception_pending(_py));
                assert_eq!(
                    dict_live_entries(dict)
                        .flat_map(|row| [row.key, row.value])
                        .collect::<Vec<_>>(),
                    &[truth, second]
                );
                assert!(!keyword_available(_py, dict, one, None));
                assert!(exception_pending(_py));
                crate::molt_exception_clear_attached_body(_py);
                dec_ref_bits(_py, MoltObject::from_ptr(dict).bits());
            }
        });
    }

    #[test]
    fn rejected_keyword_merge_preserves_previous_value() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let key = MoltObject::from_int(1).bits();
                let first = MoltObject::from_int(3).bits();
                let second = MoltObject::from_int(4).bits();
                let target = alloc_dict_with_pairs(_py, &[key, first]);
                let source = alloc_dict_with_pairs(_py, &[key, second]);
                assert!(!merge_keywords(
                    _py,
                    target,
                    MoltObject::from_ptr(source).bits()
                ));
                assert!(exception_pending(_py));
                assert_eq!(
                    dict_live_entries(target)
                        .flat_map(|row| [row.key, row.value])
                        .collect::<Vec<_>>(),
                    &[key, first]
                );
                crate::molt_exception_clear_attached_body(_py);
                dec_ref_bits(_py, MoltObject::from_ptr(source).bits());
                dec_ref_bits(_py, MoltObject::from_ptr(target).bits());
            }
        });
    }
}
