//! Dict and mapping operations — extracted from ops.rs for tree-shaking.
//!
//! Each `pub extern "C" fn molt_dict_*` is a separate linker symbol.
//! Placing them in their own compilation unit lets `wasm-ld --gc-sections`
//! drop the entire block when no dict builtins are referenced.

use crate::BuiltinExc;
use crate::*;
use molt_obj_model::MoltObject;

use super::ops::{
    dict_backing_bits, dict_clear_in_place, dict_del_in_place, dict_find_entry, dict_get_in_place,
    dict_increment_exact_statement, dict_set_in_place, dict_set_inline_int_in_place,
    dict_setdefault_in_place, ensure_hashable,
};

#[derive(Clone, Copy)]
pub(crate) enum DictSnapshotKind {
    Keys,
    Values,
    Items,
    /// Alternating key/value references from one insertion-order observation.
    Entries,
}

/// One insertion-ordered, retained snapshot for C list results, Python list
/// extension, native argument transport, and rendering. Backing is
/// resource-accounted; no table borrow crosses an
/// allocation or a release, and partial results retire through the shared owner.
pub(crate) unsafe fn dict_snapshot<'a, 'py>(
    py: &'a PyToken<'py>,
    dict: *mut u8,
    kind: DictSnapshotKind,
) -> Option<super::seq_access::PinnedSequenceSnapshot<'a, 'py>> {
    unsafe {
        // Tuple allocation can run collection and finalizers. Retain the entire
        // observation before materializing any items, so a callback cannot
        // invalidate a selected edge or grow the walk beyond its reservation.
        if matches!(kind, DictSnapshotKind::Items) {
            let entries = dict_snapshot(py, dict, DictSnapshotKind::Entries)?;
            let Some(storage) =
                super::backing::tracked_vec_box_with_capacity::<u64>(entries.len() / 2)
            else {
                record_memory_error_without_allocation(py);
                return None;
            };
            let mut values = super::backing::tracked_vec_box_from_raw(storage);
            for pair in entries.as_chunks::<2>().0 {
                let tuple = alloc_tuple(py, pair);
                if tuple.is_null() {
                    let _partial =
                        super::seq_access::PinnedSequenceSnapshot::from_owned_values(py, values);
                    return None;
                }
                values.push(MoltObject::from_ptr(tuple).bits());
            }
            return Some(super::seq_access::PinnedSequenceSnapshot::from_owned_values(py, values));
        }
        let count = dict_len(dict);
        let capacity = if matches!(kind, DictSnapshotKind::Entries) {
            let Some(length) = count.checked_mul(2) else {
                record_memory_error_without_allocation(py);
                return None;
            };
            length
        } else {
            count
        };
        let Some(storage) = super::backing::tracked_vec_box_with_capacity::<u64>(capacity) else {
            record_memory_error_without_allocation(py);
            return None;
        };
        let mut values = super::backing::tracked_vec_box_from_raw(storage);
        let mut cursor = 0;
        while let Some(row) = dict_next_entry(dict, &mut cursor) {
            let (key, value) = (row.key, row.value);
            let item = match kind {
                DictSnapshotKind::Entries => {
                    inc_ref_bits(py, key);
                    inc_ref_bits(py, value);
                    values.push(key);
                    values.push(value);
                    continue;
                }
                DictSnapshotKind::Keys => {
                    inc_ref_bits(py, key);
                    key
                }
                DictSnapshotKind::Values => {
                    inc_ref_bits(py, value);
                    value
                }
                DictSnapshotKind::Items => unreachable!("items materialized from retained entries"),
            };
            values.push(item);
        }
        Some(super::seq_access::PinnedSequenceSnapshot::from_owned_values(py, values))
    }
}

/// Project the retained dictionary observation into its final list allocation.
///
/// # Safety
/// `dict` must point to a live native dictionary under the caller's runtime token.
pub(crate) unsafe fn dict_snapshot_list(
    py: &PyToken<'_>,
    dict: *mut u8,
    kind: DictSnapshotKind,
) -> Option<u64> {
    let snapshot = unsafe { dict_snapshot(py, dict, kind) }?;
    let list = super::builders::alloc_list_from_snapshot(py, snapshot);
    (!list.is_null()).then(|| MoltObject::from_ptr(list).bits())
}

pub(crate) fn molt_dict_update_missing_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let dict_obj = obj_from_bits(dict_bits);
        let key_obj = obj_from_bits(key_bits);
        if dict_obj.as_ptr().is_none() || key_obj.as_ptr().is_none() {
            return MoltObject::none().bits();
        }
        unsafe {
            let Some(real_dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    &format!(
                        "'{}' object does not support item assignment",
                        type_name(_py, dict_obj)
                    ),
                );
            };
            let Some(real_dict_ptr) = obj_from_bits(real_dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(real_dict_ptr) != TYPE_ID_DICT {
                return MoltObject::none().bits();
            }
            let missing = missing_bits(_py);
            if val_bits == missing {
                if dict_del_in_place(_py, real_dict_ptr, key_bits).is_err() {
                    return MoltObject::none().bits();
                }
                return dict_bits;
            }
            if !dict_set_in_place(_py, real_dict_ptr, key_bits, val_bits) {
                return MoltObject::none().bits();
            }
            dict_bits
        }
    })
}

/// Specialized `in` for dict containers (hash lookup, no type dispatch).
pub(crate) fn molt_dict_contains_attached_body(
    _py: &crate::PyToken<'_>,
    container_bits: u64,
    item_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let container = obj_from_bits(container_bits);
        if container.as_ptr().is_some() {
            unsafe {
                if let Some(dict_bits) = match dict_backing_bits(_py, container_bits) {
                    Ok(storage) => storage,
                    Err(()) => return MoltObject::none().bits(),
                } {
                    let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                        return MoltObject::none().bits();
                    };
                    let found = match dict_find_entry(_py, dict_ptr, item_bits) {
                        Ok(value) => value,
                        Err(()) => return MoltObject::none().bits(),
                    };
                    return MoltObject::from_bool(found.is_some()).bits();
                }
            }
        }
        molt_contains_attached_body(_py, container_bits, item_bits)
    })
}

type DictUpdateSetter = unsafe fn(&PyToken<'_>, u64, u64, u64) -> bool;

#[must_use]
pub(crate) unsafe fn dict_update_set_in_place(
    _py: &PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> bool {
    unsafe {
        crate::gil_assert();
        let dict_obj = obj_from_bits(dict_bits);
        let Some(dict_ptr) = dict_obj.as_ptr() else {
            return false;
        };
        if object_type_id(dict_ptr) != TYPE_ID_DICT {
            return false;
        }
        dict_set_in_place(_py, dict_ptr, key_bits, val_bits)
    }
}

unsafe fn dict_mapping_merge(
    py: &PyToken<'_>,
    target_bits: u64,
    set_fn: DictUpdateSetter,
    source: u64,
) -> crate::object::mapping_merge::MergeOutcome {
    let direct_target = std::ptr::fn_addr_eq(set_fn, dict_update_set_in_place as DictUpdateSetter)
        .then(|| obj_from_bits(target_bits).as_ptr())
        .flatten();
    if direct_target.is_some() && target_bits == source {
        return crate::object::mapping_merge::MergeOutcome::Complete;
    }
    unsafe {
        crate::object::mapping_merge::apply(
            py,
            source,
            direct_target,
            |_, _| true,
            |key, value, hash| {
                if let Some(target) = direct_target {
                    crate::object::mapping_merge::insert_dict(py, target, key, value, hash)
                } else {
                    set_fn(py, target_bits, key, value)
                }
            },
        )
    }
}

/// Mapping-only copy or merge after a successful positional admission. A
/// missing keys member at this stage is an error, not a new admission decision.
unsafe fn dict_update_mapping_only(py: &PyToken<'_>, target_bits: u64, source: u64) -> bool {
    use crate::object::mapping_merge::MergeOutcome;
    match unsafe { dict_mapping_merge(py, target_bits, dict_update_set_in_place, source) } {
        MergeOutcome::Complete => true,
        MergeOutcome::Error => false,
        MergeOutcome::NotMapping => {
            if !exception_pending(py) {
                let Some(ptr) = obj_from_bits(source).as_ptr() else {
                    return raise_exception(py, BuiltinExc::TypeError, "expected dictionary");
                };
                let name = crate::NameId::Keys.bits(py);
                if name != 0 {
                    unsafe {
                        crate::builtins::attributes::raise_attribute_miss(py, ptr, name, "keys")
                    };
                }
            }
            false
        }
    }
}

/// The binary union slot admits both operands before copying the left. The
/// right then follows dict_update_arg: an exact dict bypasses the first keys
/// lookup; a subclass is observed before choosing storage or a pair iterator.
pub(super) fn dict_union_update_right(py: &PyToken<'_>, target_bits: u64, source: u64) -> bool {
    if type_of_bits(py, source) == builtin_classes(py).dict {
        return unsafe { dict_update_apply(py, target_bits, dict_update_set_in_place, source) };
    }
    let name = crate::NameId::Keys.bits(py);
    if name == 0 {
        return false;
    }
    use crate::builtins::attr::AttributeLookup;
    match crate::lookup_attribute(py, source, name) {
        AttributeLookup::Found(method) => {
            dec_ref_bits(py, method);
            if exception_pending(py) {
                return false;
            }
            unsafe { dict_update_mapping_only(py, target_bits, source) }
        }
        AttributeLookup::Error => false,
        AttributeLookup::Missing => unsafe {
            dict_update_pairs(py, target_bits, dict_update_set_in_place, source)
        },
    }
}

#[must_use]
pub(crate) unsafe fn dict_update_apply(
    py: &PyToken<'_>,
    target_bits: u64,
    set_fn: DictUpdateSetter,
    source: u64,
) -> bool {
    use crate::object::mapping_merge::MergeOutcome;
    match unsafe { dict_mapping_merge(py, target_bits, set_fn, source) } {
        MergeOutcome::Complete => true,
        MergeOutcome::Error => false,
        MergeOutcome::NotMapping => {
            crate::builtins::attr::clear_attribute_error_if_pending(py);
            unsafe { dict_update_pairs(py, target_bits, set_fn, source) }
        }
    }
}

unsafe fn dict_update_pairs(
    _py: &PyToken<'_>,
    target_bits: u64,
    set_fn: DictUpdateSetter,
    other_bits: u64,
) -> bool {
    unsafe {
        let Some(mut iter) = crate::object::iterable::OwnedIterator::new(_py, other_bits) else {
            return false;
        };
        let mut elem_index = 0usize;
        loop {
            let item = match iter.next() {
                Ok(Some(item)) => item,
                Ok(None) => return true,
                Err(molt_runtime_core::ErrorIndicatorSet) => return false,
            };
            let pair = dict_pair_from_item(_py, item);
            dec_ref_bits(_py, item);
            match pair {
                Ok((key, value)) => {
                    let completed = set_fn(_py, target_bits, key, value);
                    dec_ref_bits(_py, key);
                    dec_ref_bits(_py, value);
                    if !completed {
                        return false;
                    }
                }
                Err(DictSeqError::NotIterable) => {
                    let message = if crate::object::ops_sys::runtime_target_at_least(_py, 3, 14) {
                        "object is not iterable".to_string()
                    } else {
                        format!(
                            "cannot convert dictionary update sequence element #{elem_index} to a sequence"
                        )
                    };
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &message);
                }
                Err(DictSeqError::BadLen(len)) => {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::ValueError,
                        &format!(
                            "dictionary update sequence element #{elem_index} has length {len}; 2 is required"
                        ),
                    );
                }
                Err(DictSeqError::Exception) => return false,
            }
            elem_index += 1;
        }
    }
}

pub(crate) fn molt_dict_set_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(dict_bits);
        let Some(ptr) = obj.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            // Ultra-fast path: plain dict container + inline int key.
            if object_type_id(ptr) == TYPE_ID_DICT {
                let key_obj = obj_from_bits(key_bits);
                if let Some(i) = key_obj.as_int() {
                    return if dict_set_inline_int_in_place(_py, ptr, key_bits, i, val_bits) {
                        dict_bits
                    } else {
                        MoltObject::none().bits()
                    };
                }
                if !dict_set_in_place(_py, ptr, key_bits, val_bits) {
                    return MoltObject::none().bits();
                }
                return dict_bits;
            }
            let Some(real_dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                // Fallback: not a plain dict, use the general store path.
                if !ensure_hashable(_py, key_bits, HashContext::DictKey) {
                    return MoltObject::none().bits();
                }
                return molt_store_index_attached_body(_py, dict_bits, key_bits, val_bits);
            };
            let Some(dict_ptr) = obj_from_bits(real_dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                if !ensure_hashable(_py, key_bits, HashContext::DictKey) {
                    return MoltObject::none().bits();
                }
                return molt_store_index_attached_body(_py, dict_bits, key_bits, val_bits);
            }
            // Direct dict set -- bypasses the generic molt_store_index dispatch.
            if !dict_set_in_place(_py, dict_ptr, key_bits, val_bits) {
                return MoltObject::none().bits();
            }
            dict_bits
        }
    })
}

pub(crate) fn molt_dict_get_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
    default_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(dict_bits);
        if obj.as_ptr().is_none() {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.get expects dict");
        }
        unsafe {
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.get expects dict");
            };
            let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.get expects dict");
            }
            let found = match dict_get_in_place(_py, dict_ptr, key_bits) {
                Ok(value) => value,
                Err(()) => return MoltObject::none().bits(),
            };
            if let Some(val) = found {
                inc_ref_bits(_py, val);
                return val;
            }
            inc_ref_bits(_py, default_bits);
            default_bits
        }
    })
}

/// `d[key] = d.get(key, 0) + delta` fused, returning whether it ran: only when
/// the statement provably runs no Python code (see
/// `dict_increment_exact_statement`). `False` has done nothing observable and
/// the caller runs the statement itself.
pub(crate) fn molt_dict_str_int_inc_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
    delta_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        match unsafe { dict_increment_exact_statement(_py, dict_bits, key_bits, delta_bits) } {
            Ok(done) => {
                if !done {
                    profile_hit_unchecked(&DICT_STR_INT_PREHASH_DEOPT_COUNT);
                }
                MoltObject::from_bool(done).bits()
            }
            Err(()) => MoltObject::none().bits(),
        }
    })
}

/// dict.pop(key, default=MISSING) — method dispatch entry point.
/// When default is MISSING, equivalent to pop(key) without a default
/// (raises KeyError if key is absent).  Otherwise, pop(key, default).
pub(crate) fn molt_dict_pop_method_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
    default_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let has_default = !crate::builtins::methods::is_missing_bits(_py, default_bits);
        let actual_default = if has_default {
            default_bits
        } else {
            MoltObject::none().bits()
        };
        let flag = MoltObject::from_int(has_default as i64).bits();
        molt_dict_pop_attached_body(_py, dict_bits, key_bits, actual_default, flag)
    })
}

pub(crate) fn molt_dict_pop_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
    default_bits: u64,
    has_default_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let dict_obj = obj_from_bits(dict_bits);
        let has_default = obj_from_bits(has_default_bits).as_int().unwrap_or(0) != 0;
        if dict_obj.as_ptr().is_none() {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.pop expects dict");
        }
        unsafe {
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.pop expects dict");
            };
            let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.pop expects dict");
            }
            let removed = match super::ops::dict_del_deferred(_py, dict_ptr, key_bits) {
                Ok(value) => value,
                Err(()) => return MoltObject::none().bits(),
            };
            if let Some(removed) = removed {
                let [key, value] = removed.into_owned_storage();
                dec_ref_bits(_py, key);
                return value;
            }
            if has_default {
                inc_ref_bits(_py, default_bits);
                return default_bits;
            }
        }
        raise_key_error_with_key(_py, key_bits)
    })
}

pub(crate) fn molt_dict_setdefault_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
    default_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let dict_obj = obj_from_bits(dict_bits);
        if dict_obj.as_ptr().is_none() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "dict.setdefault expects dict",
            );
        }
        unsafe {
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.setdefault expects dict",
                );
            };
            let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.setdefault expects dict",
                );
            }
            dict_setdefault_in_place(_py, dict_ptr, key_bits, Some(default_bits))
                .unwrap_or_else(|| MoltObject::none().bits())
        }
    })
}

pub(crate) fn molt_dict_setdefault_empty_list_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let dict_obj = obj_from_bits(dict_bits);
        if dict_obj.as_ptr().is_none() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "dict.setdefault expects dict",
            );
        }
        unsafe {
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.setdefault expects dict",
                );
            };
            let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.setdefault expects dict",
                );
            }
            dict_setdefault_in_place(_py, dict_ptr, key_bits, None)
                .unwrap_or_else(|| MoltObject::none().bits())
        }
    })
}

/// Language ** expansion accepts mappings, including non-string keys, but
/// never the iterable pairs accepted by dict.update and dict construction.
pub(crate) fn molt_dict_unpack_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    source_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if obj_from_bits(dict_bits).as_ptr().is_none() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "dictionary unpack requires dict",
            );
        }
        unsafe {
            let Some(storage) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dictionary unpack requires dict",
                );
            };
            let target = obj_from_bits(storage).as_ptr().unwrap();
            let outcome = crate::object::mapping_merge::unpack_dict(_py, target, source_bits);
            if outcome != crate::object::mapping_merge::MergeOutcome::Complete {
                let error = molt_exception_last_pending_attached_body(_py);
                let attribute_error = crate::builtins::exceptions::exception_matches_kind(
                    _py,
                    error,
                    crate::BuiltinExc::AttributeError,
                );
                molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(_py, error));
                // CPython 3.12–3.14 DICT_UPDATE converts any AttributeError,
                // including one raised by keys() or __getitem__, to TypeError
                // naming the type's tp_name (200 bytes). From 3.15 it converts
                // only when the source has no `keys` attribute (the merge's
                // NotMapping outcome), naming the type in full with `%T`; an
                // AttributeError that keys() or __getitem__ raised propagates.
                let modern = crate::object::ops_sys::runtime_target_at_least(_py, 3, 15);
                if attribute_error
                    && (outcome == crate::object::mapping_merge::MergeOutcome::NotMapping
                        || !modern)
                {
                    clear_exception(_py);
                    if modern {
                        let name = crate::builtins::classes::class_fully_qualified_name(
                            _py,
                            type_of_bits(_py, source_bits),
                        );
                        let message =
                            [b"'".as_slice(), &name, b"' object is not a mapping"].concat();
                        return crate::builtins::exceptions::raise_exception_bytes::<u64>(
                            _py,
                            BuiltinExc::TypeError,
                            &message,
                        );
                    }
                    let name = super::ops::protocol_type_name(_py, source_bits, 200);
                    return raise_exception::<u64>(
                        _py,
                        BuiltinExc::TypeError,
                        &format!("'{name}' object is not a mapping"),
                    );
                }
            }
            MoltObject::none().bits()
        }
    })
}

pub(crate) fn molt_dict_update_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    other_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let dict_obj = obj_from_bits(dict_bits);
        if dict_obj.as_ptr().is_none() {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.update expects dict");
        }
        unsafe {
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.update expects dict",
                );
            };
            // Terminal boxed mutation: both statuses use None; failure remains pending.
            let _completed =
                dict_update_apply(_py, dict_bits, dict_update_set_in_place, other_bits);
            MoltObject::none().bits()
        }
    })
}

pub(crate) fn molt_dict_clear_attached_body(_py: &crate::PyToken<'_>, dict_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(dict_bits);
        if obj.as_ptr().is_none() {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.clear expects dict");
        }
        unsafe {
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.clear expects dict");
            };
            let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.clear expects dict");
            }
            dict_clear_in_place(_py, dict_ptr);
        }
        MoltObject::none().bits()
    })
}

/// Copy a dictionary under an already admitted runtime entry. Exact-dict
/// callers share table cloning, ownership and GC tracking without re-entry.
pub(crate) fn copy_dict(_py: &PyToken<'_>, dict_bits: u64) -> u64 {
    let original = dict_bits;
    let obj = obj_from_bits(dict_bits);
    if obj.as_ptr().is_none() {
        return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.copy expects dict");
    }
    unsafe {
        let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
            Ok(storage) => storage,
            Err(()) => return MoltObject::none().bits(),
        }) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.copy expects dict");
        };
        let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
            return MoltObject::none().bits();
        };
        if object_type_id(dict_ptr) != TYPE_ID_DICT {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.copy expects dict");
        }
        let out_ptr = alloc_dict_with_pairs(_py, &[]);
        if out_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let result = MoltObject::from_ptr(out_ptr).bits();
        if dict_len(dict_ptr) == 0 {
            return result;
        }
        let direct = match crate::object::mapping_merge::direct_dict(_py, original) {
            Ok(direct) => direct.is_some(),
            Err(()) => {
                dec_ref_bits(_py, result);
                return MoltObject::none().bits();
            }
        };
        let copied = if direct {
            if dict_len(dict_ptr) >= super::ops::dict_usable_capacity(dict_entries(dict_ptr).len())
            {
                super::ops::dict_clone_into_empty(_py, dict_ptr, out_ptr)
            } else {
                dict_update_apply(_py, result, dict_update_set_in_place, original)
            }
        } else {
            dict_update_mapping_only(_py, result, original)
        };
        if !copied {
            molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(_py, result));
            return MoltObject::none().bits();
        }
        result
    }
}

pub(crate) fn molt_dict_copy_attached_body(_py: &crate::PyToken<'_>, dict_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { copy_dict(_py, dict_bits) })
}

pub(crate) fn molt_dict_popitem_attached_body(_py: &crate::PyToken<'_>, dict_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(dict_bits);
        if obj.as_ptr().is_none() {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.popitem expects dict");
        }
        unsafe {
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.popitem expects dict",
                );
            };
            let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.popitem expects dict",
                );
            }
            let Some(row) = dict_entries(dict_ptr)
                .iter()
                .rev()
                .find(|row| row.hash.is_some())
                .copied()
            else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::KeyError,
                    "popitem(): dictionary is empty",
                );
            };
            let item_ptr = alloc_tuple(_py, &[row.key, row.value]);
            if item_ptr.is_null() {
                return MoltObject::none().bits();
            }
            drop(super::ops::dict_remove_last(_py, dict_ptr));
            MoltObject::from_ptr(item_ptr).bits()
        }
    })
}

pub(crate) fn molt_dict_update_kwstar_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    mapping_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            if obj_from_bits(dict_bits).as_ptr().is_none() {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.update expects dict",
                );
            }
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.update expects dict",
                );
            };
            let Some(dict) = obj_from_bits(dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            // Preserve the call boundary: invalid/duplicate keywords must
            // not mutate the destination, and all keys/values are evaluated
            // before string validation.
            let keywords = alloc_dict_with_pairs(_py, &[]);
            if keywords.is_null() {
                return MoltObject::none().bits();
            }
            let _keywords_guard = PtrDropGuard::new(_py, keywords);
            if !crate::object::mapping_merge::merge_keywords(_py, keywords, mapping_bits)
                || !crate::object::mapping_merge::validate_keywords(_py, keywords)
            {
                return MoltObject::none().bits();
            }
            // Terminal boxed mutation; retain failure indicator.
            let _completed = dict_update_apply(
                _py,
                MoltObject::from_ptr(dict).bits(),
                dict_update_set_in_place,
                MoltObject::from_ptr(keywords).bits(),
            );
            MoltObject::none().bits()
        }
    })
}

pub(crate) fn molt_dict_keys_attached_body(_py: &crate::PyToken<'_>, dict_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(dict_bits);
        if obj.as_ptr().is_none() {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.keys expects dict");
        }
        unsafe {
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.keys expects dict");
            };
            let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.keys expects dict");
            }
            let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<u64>();
            let view_ptr = alloc_object(_py, total, TYPE_ID_DICT_KEYS_VIEW);
            if view_ptr.is_null() {
                return MoltObject::none().bits();
            }
            inc_ref_bits(_py, dict_bits);
            *(view_ptr as *mut u64) = dict_bits;
            MoltObject::from_ptr(view_ptr).bits()
        }
    })
}

pub(crate) fn molt_dict_values_attached_body(_py: &crate::PyToken<'_>, dict_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(dict_bits);
        if obj.as_ptr().is_none() {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.values expects dict");
        }
        unsafe {
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.values expects dict",
                );
            };
            let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "dict.values expects dict",
                );
            }
            let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<u64>();
            let view_ptr = alloc_object(_py, total, TYPE_ID_DICT_VALUES_VIEW);
            if view_ptr.is_null() {
                return MoltObject::none().bits();
            }
            inc_ref_bits(_py, dict_bits);
            *(view_ptr as *mut u64) = dict_bits;
            MoltObject::from_ptr(view_ptr).bits()
        }
    })
}

pub(crate) fn molt_dict_items_attached_body(_py: &crate::PyToken<'_>, dict_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(dict_bits);
        if obj.as_ptr().is_none() {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.items expects dict");
        }
        unsafe {
            let Some(dict_bits) = (match dict_backing_bits(_py, dict_bits) {
                Ok(storage) => storage,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.items expects dict");
            };
            let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                return MoltObject::none().bits();
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "dict.items expects dict");
            }
            let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<u64>();
            let view_ptr = alloc_object(_py, total, TYPE_ID_DICT_ITEMS_VIEW);
            if view_ptr.is_null() {
                return MoltObject::none().bits();
            }
            inc_ref_bits(_py, dict_bits);
            *(view_ptr as *mut u64) = dict_bits;
            MoltObject::from_ptr(view_ptr).bits()
        }
    })
}

/// Returns the value for a key in a dict WITHOUT incrementing the refcount.
/// The dict holds the value alive. Returns 0 if the key is not found (clears
/// any KeyError). This mirrors CPython's `PyDict_GetItem()` borrowed-reference
/// semantics.
pub(crate) fn molt_dict_getitem_borrowed_attached_body(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::c_api::PyDict_GetItem(dict_bits, key_bits)
}

struct CountElementOwned<'a, 'py> {
    py: &'a PyToken<'py>,
    bits: u64,
}

impl<'a, 'py> CountElementOwned<'a, 'py> {
    fn adopt(py: &'a PyToken<'py>, bits: u64) -> Self {
        Self { py, bits }
    }
    fn borrow(py: &'a PyToken<'py>, bits: u64) -> Self {
        inc_ref_bits(py, bits);
        Self { py, bits }
    }
}

impl Drop for CountElementOwned<'_, '_> {
    fn drop(&mut self) {
        dec_ref_bits(self.py, self.bits);
    }
}

/// Terminal cleanup is a Python-visible sequence, not reverse local scope:
/// iterator, current key, current new count, then the bound get callable.
struct CountElementsCustody<'a, 'py> {
    iter: Option<crate::object::iterable::OwnedIterator<'a, 'py>>,
    key: Option<CountElementOwned<'a, 'py>>,
    new_value: Option<CountElementOwned<'a, 'py>>,
    bound_get: Option<CountElementOwned<'a, 'py>>,
}

impl Drop for CountElementsCustody<'_, '_> {
    fn drop(&mut self) {
        drop(self.iter.take());
        drop(self.key.take());
        drop(self.new_value.take());
        drop(self.bound_get.take());
    }
}

/// CPython's _count_elements fast path admits inherited dict descriptors by
/// actual namespace identity. Instance shadows and callable metadata are not
/// slot identity; genuine class overrides require normal mapping operations.
fn count_elements_dict_storage(
    py: &PyToken<'_>,
    mapping: u64,
    get_name: u64,
) -> Result<Option<*mut u8>, ()> {
    let class = CountElementOwned::borrow(py, type_of_bits(py, mapping));
    let Some(class_ptr) = obj_from_bits(class.bits).as_ptr() else {
        return Ok(None);
    };
    let dict = builtin_classes(py).dict;
    let dict_ptr = obj_from_bits(dict).as_ptr().ok_or(())?;
    let set_name =
        CountElementOwned::adopt(py, crate::NameId::DunderSetitem.owned_bits(py).ok_or(())?);
    let raw = |owner, name| unsafe {
        crate::builtins::attr::class_attr_lookup_raw_mro(py, owner, name)
            .map(|value| value.map(|bits| CountElementOwned::borrow(py, bits)))
    };
    let mapping_get = raw(class_ptr, get_name)?;
    let dict_get = raw(dict_ptr, get_name)?;
    let mapping_setitem = raw(class_ptr, set_name.bits)?;
    let dict_setitem = raw(dict_ptr, set_name.bits)?;
    let same = |left: &Option<CountElementOwned<'_, '_>>,
                right: &Option<CountElementOwned<'_, '_>>| {
        matches!((left, right), (Some(left), Some(right)) if left.bits == right.bits)
    };
    if same(&mapping_get, &dict_get) && same(&mapping_setitem, &dict_setitem) {
        // The pinned receiver owns its stable backing edge across callbacks.
        // Descriptor identity above, rather than physical layout, decides whether
        // get/set overrides require the generic mapping protocol.
        return dict_backing_bits(py, mapping)
            .map(|bits| bits.and_then(|bits| obj_from_bits(bits).as_ptr()));
    }
    Ok(None)
}

/// Stream counts into the canonical mapping. No Counter registry, mirrored
/// key index, borrowed table or registry lock survives a Python callback.
pub(crate) fn molt_dict_count_elements_attached_body(
    _py: &crate::PyToken<'_>,
    mapping: u64,
    iterable: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let _mapping = CountElementOwned::borrow(py, mapping);
        let _iterable = CountElementOwned::borrow(py, iterable);
        let Some(iter) = crate::object::iterable::OwnedIterator::new(py, iterable) else {
            return MoltObject::none().bits();
        };
        let mut custody = CountElementsCustody {
            iter: Some(iter),
            key: None,
            new_value: None,
            bound_get: None,
        };
        let Some(name) = crate::NameId::Get.owned_bits(py) else {
            return MoltObject::none().bits();
        };
        let name = CountElementOwned::adopt(py, name);
        let Ok(storage) = count_elements_dict_storage(py, mapping, name.bits) else {
            return MoltObject::none().bits();
        };
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        if storage.is_none() {
            custody.bound_get = Some(CountElementOwned::adopt(
                py,
                molt_get_attr_name_attached_body(py, mapping, name.bits),
            ));
            if exception_pending(py) {
                return MoltObject::none().bits();
            }
        }
        let zero = MoltObject::from_int(0).bits();
        let one = MoltObject::from_int(1).bits();
        loop {
            custody.key = match custody.iter.as_mut().unwrap().next() {
                Ok(Some(key)) => Some(CountElementOwned::adopt(py, key)),
                Ok(None) | Err(molt_runtime_core::ErrorIndicatorSet) => break,
            };
            let key = custody.key.as_ref().unwrap().bits;
            if let Some(dict) = storage {
                let hash = hash_bits(py, key);
                if hash == u64::MAX {
                    return MoltObject::none().bits();
                }
                // `mapping[key] = mapping.get(key, 0) + 1` through its one
                // authority, with the key hashed once as CPython does.
                if !unsafe { super::ops::dict_inc_with_hash_in_place(py, dict, key, hash, one) } {
                    return MoltObject::none().bits();
                }
            } else {
                let old = CountElementOwned::adopt(py, unsafe {
                    call_callable2(py, custody.bound_get.as_ref().unwrap().bits, key, zero)
                });
                if exception_pending(py) {
                    return MoltObject::none().bits();
                }
                custody.new_value = Some(CountElementOwned::adopt(
                    py,
                    molt_add_attached_body(py, old.bits, one),
                ));
                drop(old);
                if exception_pending(py) {
                    return MoltObject::none().bits();
                }
                // StoreIndex returns the borrowed mapping on success.
                let _ = molt_store_index_attached_body(
                    py,
                    mapping,
                    key,
                    custody.new_value.as_ref().unwrap().bits,
                );
                if exception_pending(py) {
                    return MoltObject::none().bits();
                }
            }
            // Successful per-item retirement differs from terminal cleanup.
            drop(custody.new_value.take());
            drop(custody.key.take());
            if exception_pending(py) {
                return MoltObject::none().bits();
            }
        }
        drop(custody);
        MoltObject::none().bits()
    })
}

include!("../attached_exports_generated/object/ops_dict.rs");
