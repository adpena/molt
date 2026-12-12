use crate::BuiltinExc;
#[cfg(test)]
use crate::dynamic_attr_name_bits;
use crate::object::ops_compare::{CompareBoolOutcome, compare_object_eq_bool};
use crate::runtime_flags::{self, RuntimeFlag};
use molt_obj_model::MoltObject;

use super::methods::is_not_implemented_bits;
use crate::{
    TYPE_ID_DICT, TYPE_ID_TYPE, alloc_bytearray, alloc_bytes, alloc_dict_with_pairs, alloc_list,
    alloc_string, alloc_tuple, builtin_classes, call_callable1, class_bases_bits, class_bases_vec,
    class_dict_bits, class_mro_vec, dec_ref_bits, dict_get_in_place, exception_pending,
    inc_ref_bits, int_bits_from_i64, is_truthy, issubclass_bits, maybe_ptr_from_bits,
    obj_from_bits, object_type_id, raise_exception, runtime_state, type_of_bits,
};

fn get_attr_default(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    name: crate::NameId,
    default_bits: u64,
) -> u64 {
    let Some(name_bits) = name.owned_bits(_py) else {
        return MoltObject::none().bits();
    };
    let out = crate::molt_getattr_builtin_attached_body(_py, obj_bits, name_bits, default_bits);
    dec_ref_bits(_py, name_bits);
    out
}

fn set_attr_name(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    name: crate::NameId,
    value_bits: u64,
) -> Result<(), u64> {
    let name_bits = name
        .owned_bits(_py)
        .ok_or_else(|| MoltObject::none().bits())?;
    let _ = crate::molt_set_attr_name_attached_body(_py, obj_bits, name_bits, value_bits);
    dec_ref_bits(_py, name_bits);
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    Ok(())
}

fn set_add(_py: &crate::PyToken<'_>, set_bits: u64, value_bits: u64) -> Result<(), u64> {
    let _ = crate::molt_set_add_attached_body(_py, set_bits, value_bits);
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    Ok(())
}

fn set_clear(_py: &crate::PyToken<'_>, set_bits: u64) -> Result<(), u64> {
    let _ = crate::molt_set_clear_attached_body(_py, set_bits);
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    Ok(())
}

fn dict_set_str_key(
    _py: &crate::PyToken<'_>,
    dict_bits: u64,
    key: &[u8],
    value_bits: u64,
) -> Result<(), u64> {
    let key_ptr = alloc_string(_py, key);
    if key_ptr.is_null() {
        return Err(MoltObject::none().bits());
    }
    let key_bits = MoltObject::from_ptr(key_ptr).bits();
    let Some(dict_ptr) = maybe_ptr_from_bits(dict_bits) else {
        dec_ref_bits(_py, key_bits);
        return Err(MoltObject::none().bits());
    };
    unsafe {
        if object_type_id(dict_ptr) != TYPE_ID_DICT {
            dec_ref_bits(_py, key_bits);
            return Err(MoltObject::none().bits());
        }
        let succeeded = crate::dict_set_in_place(_py, dict_ptr, key_bits, value_bits);
        dec_ref_bits(_py, key_bits);
        if succeeded {
            Ok(())
        } else {
            Err(MoltObject::none().bits())
        }
    }
}

fn iter_type(_py: &crate::PyToken<'_>, iterable_bits: u64) -> Result<u64, u64> {
    let iter_bits = crate::molt_iter_attached_body(_py, iterable_bits);
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    if obj_from_bits(iter_bits).is_none() {
        return Err(MoltObject::none().bits());
    }
    let iter_type_bits = type_of_bits(_py, iter_bits);
    dec_ref_bits(_py, iter_bits);
    if !is_type_object(iter_type_bits) {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::RuntimeError,
            "iterator type resolution did not return a type",
        ));
    }
    Ok(iter_type_bits)
}

fn set_contains(_py: &crate::PyToken<'_>, set_bits: u64, value_bits: u64) -> Result<bool, u64> {
    if obj_from_bits(set_bits).is_none() {
        return Ok(false);
    }
    let mut found = false;
    for_each_iter_value(_py, set_bits, |entry_bits| {
        match compare_object_eq_bool(_py, obj_from_bits(entry_bits), obj_from_bits(value_bits)) {
            CompareBoolOutcome::True => {
                found = true;
                Ok(IterVisit::Break)
            }
            CompareBoolOutcome::False | CompareBoolOutcome::NotComparable => {
                Ok(IterVisit::Continue)
            }
            CompareBoolOutcome::Error => Err(MoltObject::none().bits()),
        }
    })?;
    Ok(found)
}

fn truthy_owned(_py: &crate::PyToken<'_>, bits: u64) -> Result<bool, u64> {
    if obj_from_bits(bits).is_none() {
        return Ok(false);
    }
    let truthy = is_truthy(_py, obj_from_bits(bits));
    let pending = exception_pending(_py);
    dec_ref_bits(_py, bits);
    if pending {
        Err(MoltObject::none().bits())
    } else {
        Ok(truthy)
    }
}

fn is_type_object(bits: u64) -> bool {
    let Some(ptr) = maybe_ptr_from_bits(bits) else {
        return false;
    };
    unsafe { object_type_id(ptr) == TYPE_ID_TYPE }
}

enum IterVisit {
    Continue,
    Break,
}

fn for_each_iter_value(
    _py: &crate::PyToken<'_>,
    iterable_bits: u64,
    mut visit: impl FnMut(u64) -> Result<IterVisit, u64>,
) -> Result<(), u64> {
    let iter_bits = crate::molt_iter_attached_body(_py, iterable_bits);
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    if obj_from_bits(iter_bits).is_none() {
        return Err(MoltObject::none().bits());
    }
    let done_true = MoltObject::from_bool(true).bits();
    let done_false = MoltObject::from_bool(false).bits();
    loop {
        let mut value_bits = 0;
        let done_bits = unsafe {
            crate::object::ops_iter::molt_iter_next_unboxed_attached_body(
                _py,
                iter_bits,
                (&mut value_bits as *mut u64) as u64,
            )
        };
        if done_bits == MoltObject::none().bits() || exception_pending(_py) {
            dec_ref_bits(_py, iter_bits);
            return Err(MoltObject::none().bits());
        }
        if done_bits == done_true {
            dec_ref_bits(_py, iter_bits);
            return Ok(());
        }
        if done_bits != done_false {
            dec_ref_bits(_py, iter_bits);
            return Err(MoltObject::none().bits());
        }
        let result = visit(value_bits);
        dec_ref_bits(_py, value_bits);
        match result {
            Err(bits) => {
                dec_ref_bits(_py, iter_bits);
                return Err(bits);
            }
            Ok(IterVisit::Continue) => {}
            Ok(IterVisit::Break) => {
                dec_ref_bits(_py, iter_bits);
                return Ok(());
            }
        }
    }
}

#[inline(always)]
fn owned_return(_py: &crate::PyToken<'_>, bits: u64) -> u64 {
    inc_ref_bits(_py, bits);
    bits
}

#[inline(always)]
fn owned_default_get_attr(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    attr_name: crate::NameId,
    default_bits: u64,
) -> u64 {
    let out_bits = get_attr_default(_py, obj_bits, attr_name, default_bits);
    dec_ref_bits(_py, default_bits);
    out_bits
}

#[inline(always)]
fn new_empty_tuple_bits(_py: &crate::PyToken<'_>) -> u64 {
    let ptr = alloc_tuple(_py, &[]);
    if ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

fn is_abstract_value(_py: &crate::PyToken<'_>, value_bits: u64) -> Result<bool, u64> {
    if obj_from_bits(value_bits).is_none() {
        return Ok(false);
    }
    let is_abs = get_attr_default(
        _py,
        value_bits,
        crate::NameId::DunderIsabstractmethod,
        MoltObject::none().bits(),
    );
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    if truthy_owned(_py, is_abs)? {
        return Ok(true);
    }
    let func_bits = get_attr_default(
        _py,
        value_bits,
        crate::NameId::DunderFunc,
        MoltObject::none().bits(),
    );
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    if !obj_from_bits(func_bits).is_none() {
        let func_abs = get_attr_default(
            _py,
            func_bits,
            crate::NameId::DunderIsabstractmethod,
            MoltObject::none().bits(),
        );
        if exception_pending(_py) {
            dec_ref_bits(_py, func_bits);
            return Err(MoltObject::none().bits());
        }
        let func_is_abstract = match truthy_owned(_py, func_abs) {
            Ok(value) => value,
            Err(err) => {
                dec_ref_bits(_py, func_bits);
                return Err(err);
            }
        };
        dec_ref_bits(_py, func_bits);
        if func_is_abstract {
            return Ok(true);
        }
    }
    for accessor in [
        crate::NameId::Fget,
        crate::NameId::Fset,
        crate::NameId::Fdel,
    ] {
        let acc_bits = get_attr_default(_py, value_bits, accessor, MoltObject::none().bits());
        if exception_pending(_py) {
            return Err(MoltObject::none().bits());
        }
        if obj_from_bits(acc_bits).is_none() {
            continue;
        }
        let acc_abs = get_attr_default(
            _py,
            acc_bits,
            crate::NameId::DunderIsabstractmethod,
            MoltObject::none().bits(),
        );
        if exception_pending(_py) {
            dec_ref_bits(_py, acc_bits);
            return Err(MoltObject::none().bits());
        }
        let acc_is_abstract = match truthy_owned(_py, acc_abs) {
            Ok(value) => value,
            Err(err) => {
                dec_ref_bits(_py, acc_bits);
                return Err(err);
            }
        };
        dec_ref_bits(_py, acc_bits);
        if acc_is_abstract {
            return Ok(true);
        }
    }
    Ok(false)
}

fn mro_contains(subclass_bits: u64, needle_bits: u64) -> bool {
    class_mro_vec(subclass_bits)
        .iter()
        .copied()
        .any(|base| base == needle_bits)
}

fn abc_counter_get(_py: &crate::PyToken<'_>) -> u64 {
    runtime_state(_py)
        .abc_invalidation_counter
        .load(std::sync::atomic::Ordering::Acquire)
}

fn abc_counter_inc(_py: &crate::PyToken<'_>) -> u64 {
    runtime_state(_py)
        .abc_invalidation_counter
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
        + 1
}

fn abc_state_attr(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    name: crate::NameId,
) -> Result<u64, u64> {
    let Some(cls_ptr) = maybe_ptr_from_bits(cls_bits) else {
        return Ok(MoltObject::none().bits());
    };
    unsafe {
        if object_type_id(cls_ptr) != TYPE_ID_TYPE {
            return Ok(MoltObject::none().bits());
        }
        let dict_bits = class_dict_bits(cls_ptr);
        let Some(dict_ptr) = maybe_ptr_from_bits(dict_bits) else {
            return Ok(MoltObject::none().bits());
        };
        if object_type_id(dict_ptr) != TYPE_ID_DICT {
            return Ok(MoltObject::none().bits());
        }
        let name_bits = name
            .owned_bits(_py)
            .ok_or_else(|| MoltObject::none().bits())?;
        let out = dict_get_in_place(_py, dict_ptr, name_bits);
        dec_ref_bits(_py, name_bits);
        out.map(|value| value.unwrap_or_else(|| MoltObject::none().bits()))
            .map_err(|()| MoltObject::none().bits())
    }
}

const ABC_DIRECT_SUBCLASSES_ATTR: crate::NameId = crate::NameId::PrivateMoltAbcDirectSubclasses;

fn abc_has_state(_py: &crate::PyToken<'_>, cls_bits: u64) -> Result<bool, u64> {
    Ok(!obj_from_bits(abc_state_attr(
        _py,
        cls_bits,
        crate::NameId::PrivateAbcRegistry,
    )?)
    .is_none())
}

fn abc_direct_subclasses_attr(_py: &crate::PyToken<'_>, cls_bits: u64) -> Result<u64, u64> {
    abc_state_attr(_py, cls_bits, ABC_DIRECT_SUBCLASSES_ATTR)
}

fn abc_register_direct_subclass_with_bases(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
) -> Result<(), u64> {
    let Some(cls_ptr) = maybe_ptr_from_bits(cls_bits) else {
        return Ok(());
    };
    unsafe {
        if object_type_id(cls_ptr) != TYPE_ID_TYPE {
            return Ok(());
        }
        let bases_bits = class_bases_bits(cls_ptr);
        for base_bits in class_bases_vec(bases_bits) {
            if !abc_has_state(_py, base_bits)? {
                continue;
            }
            let direct_bits = abc_direct_subclasses_attr(_py, base_bits)?;
            if obj_from_bits(direct_bits).is_none() {
                continue;
            }
            set_add(_py, direct_bits, cls_bits)?;
        }
    }
    Ok(())
}

fn class_lookup_mro_attr(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    name_bits: u64,
) -> Result<u64, u64> {
    let Some(cls_ptr) = maybe_ptr_from_bits(cls_bits) else {
        return Ok(MoltObject::none().bits());
    };
    unsafe {
        if object_type_id(cls_ptr) == TYPE_ID_TYPE {
            let dict_bits = class_dict_bits(cls_ptr);
            if let Some(dict_ptr) = maybe_ptr_from_bits(dict_bits)
                && object_type_id(dict_ptr) == TYPE_ID_DICT
                && let Some(value_bits) = dict_get_in_place(_py, dict_ptr, name_bits)
                    .map_err(|()| MoltObject::none().bits())?
            {
                return Ok(value_bits);
            }
        }
    }

    for base_bits in class_mro_vec(cls_bits) {
        if base_bits == cls_bits {
            continue;
        }
        let Some(base_ptr) = maybe_ptr_from_bits(base_bits) else {
            continue;
        };
        unsafe {
            if object_type_id(base_ptr) != TYPE_ID_TYPE {
                continue;
            }
            let dict_bits = class_dict_bits(base_ptr);
            let Some(dict_ptr) = maybe_ptr_from_bits(dict_bits) else {
                continue;
            };
            if object_type_id(dict_ptr) != TYPE_ID_DICT {
                continue;
            }
            if let Some(value_bits) = dict_get_in_place(_py, dict_ptr, name_bits)
                .map_err(|()| MoltObject::none().bits())?
            {
                return Ok(value_bits);
            }
        }
    }
    Ok(MoltObject::none().bits())
}

fn abc_collect_abstractmethods_frozenset(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
) -> Result<u64, u64> {
    let abstracts_bits = crate::molt_set_new_attached_body(_py, 0);
    if obj_from_bits(abstracts_bits).is_none() {
        return Err(MoltObject::none().bits());
    }

    let cls_ptr = maybe_ptr_from_bits(cls_bits).ok_or_else(|| MoltObject::none().bits())?;
    let bases_bits = unsafe { class_bases_bits(cls_ptr) };
    for base_bits in class_bases_vec(bases_bits) {
        let base_abstracts = get_attr_default(
            _py,
            base_bits,
            crate::NameId::DunderAbstractmethods,
            MoltObject::none().bits(),
        );
        if exception_pending(_py) {
            return Err(MoltObject::none().bits());
        }
        if obj_from_bits(base_abstracts).is_none() {
            continue;
        }
        let iter_result = for_each_iter_value(_py, base_abstracts, |name_bits| {
            let value_bits = class_lookup_mro_attr(_py, cls_bits, name_bits)?;
            if is_abstract_value(_py, value_bits)? {
                set_add(_py, abstracts_bits, name_bits)?;
            }
            Ok(IterVisit::Continue)
        });
        dec_ref_bits(_py, base_abstracts);
        iter_result?;
    }

    let dict_bits = unsafe { class_dict_bits(cls_ptr) };
    if let Some(dict_ptr) = maybe_ptr_from_bits(dict_bits) {
        unsafe {
            if object_type_id(dict_ptr) == TYPE_ID_DICT {
                let entries = crate::object::ops_dict::dict_snapshot(
                    _py,
                    dict_ptr,
                    crate::object::ops_dict::DictSnapshotKind::Entries,
                )
                .ok_or_else(|| {
                    dec_ref_bits(_py, abstracts_bits);
                    MoltObject::none().bits()
                })?;
                for pair in entries.chunks(2) {
                    if pair.len() < 2 {
                        continue;
                    }
                    if is_abstract_value(_py, pair[1])? {
                        set_add(_py, abstracts_bits, pair[0])?;
                    }
                }
            }
        }
    }

    let frozen_bits = unsafe {
        crate::frozenset_from_iter_bits(_py, abstracts_bits).unwrap_or(MoltObject::none().bits())
    };
    dec_ref_bits(_py, abstracts_bits);
    if obj_from_bits(frozen_bits).is_none() && exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    Ok(frozen_bits)
}

fn abc_init_impl(_py: &crate::PyToken<'_>, cls_bits: u64) -> Result<(), u64> {
    if !is_type_object(cls_bits) {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "abc init expects class",
        ));
    }
    let frozen_bits = abc_collect_abstractmethods_frozenset(_py, cls_bits)?;
    let registry_bits = crate::molt_set_new_attached_body(_py, 0);
    let cache_bits = crate::molt_set_new_attached_body(_py, 0);
    let neg_cache_bits = crate::molt_set_new_attached_body(_py, 0);
    let direct_subclasses_bits = crate::molt_set_new_attached_body(_py, 0);
    if obj_from_bits(registry_bits).is_none()
        || obj_from_bits(cache_bits).is_none()
        || obj_from_bits(neg_cache_bits).is_none()
        || obj_from_bits(direct_subclasses_bits).is_none()
    {
        return Err(MoltObject::none().bits());
    }
    let version_bits = int_bits_from_i64(_py, abc_counter_get(_py) as i64);

    set_attr_name(
        _py,
        cls_bits,
        crate::NameId::DunderAbstractmethods,
        frozen_bits,
    )?;
    set_attr_name(
        _py,
        cls_bits,
        crate::NameId::PrivateAbcRegistry,
        registry_bits,
    )?;
    set_attr_name(_py, cls_bits, crate::NameId::PrivateAbcCache, cache_bits)?;
    set_attr_name(
        _py,
        cls_bits,
        crate::NameId::PrivateAbcNegativeCache,
        neg_cache_bits,
    )?;
    set_attr_name(
        _py,
        cls_bits,
        crate::NameId::PrivateAbcNegativeCacheVersion,
        version_bits,
    )?;
    set_attr_name(
        _py,
        cls_bits,
        ABC_DIRECT_SUBCLASSES_ATTR,
        direct_subclasses_bits,
    )?;
    abc_register_direct_subclass_with_bases(_py, cls_bits)?;

    if !obj_from_bits(frozen_bits).is_none() {
        dec_ref_bits(_py, frozen_bits);
    }
    dec_ref_bits(_py, registry_bits);
    dec_ref_bits(_py, cache_bits);
    dec_ref_bits(_py, neg_cache_bits);
    dec_ref_bits(_py, direct_subclasses_bits);
    // ABCMeta consumes the flag even if it is not an exact int.
    let class = maybe_ptr_from_bits(cls_bits).expect("validated ABC");
    let none = MoltObject::none().bits();
    if let Some(dict) = maybe_ptr_from_bits(unsafe { class_dict_bits(class) })
        && let Some(entry) = unsafe {
            crate::object::ops::dict_del_deferred(
                _py,
                dict,
                crate::NameId::DunderAbcTpflags.bits(_py),
            )
        }
        .map_err(|()| none)?
    {
        let [key, flags] = entry.into_owned_storage();
        dec_ref_bits(_py, key);
        let flags = crate::builtins::exceptions::ExceptionValue::adopt(_py, flags);
        if type_of_bits(_py, flags.bits()) == builtin_classes(_py).int {
            use crate::object::class_storage::{
                COLLECTION_FLAGS, PatternFlags, class_register_collection,
            };
            let raw = crate::to_i64(obj_from_bits(flags.bits()))
                .and_then(|v| std::os::raw::c_long::try_from(v).ok())
                .ok_or_else(|| {
                    raise_exception::<u64>(
                        _py,
                        BuiltinExc::OverflowError,
                        "Python int too large to convert to C long",
                    )
                })?;
            let flags = raw as PatternFlags & COLLECTION_FLAGS;
            if flags == COLLECTION_FLAGS {
                return Err(raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "__abc_tpflags__ cannot be both Py_TPFLAGS_SEQUENCE and Py_TPFLAGS_MAPPING",
                ));
            }
            unsafe { class_register_collection(class, flags) }.map_err(|_| none)?;
        }
    }
    Ok(())
}

fn abc_update_abstractmethods_impl(_py: &crate::PyToken<'_>, cls_bits: u64) -> Result<u64, u64> {
    if !is_type_object(cls_bits) {
        return Ok(owned_return(_py, cls_bits));
    }
    let current = get_attr_default(
        _py,
        cls_bits,
        crate::NameId::DunderAbstractmethods,
        MoltObject::none().bits(),
    );
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    if obj_from_bits(current).is_none() {
        return Ok(owned_return(_py, cls_bits));
    }
    let frozen_bits = abc_collect_abstractmethods_frozenset(_py, cls_bits)?;
    set_attr_name(
        _py,
        cls_bits,
        crate::NameId::DunderAbstractmethods,
        frozen_bits,
    )?;
    if !obj_from_bits(frozen_bits).is_none() {
        dec_ref_bits(_py, frozen_bits);
    }
    Ok(owned_return(_py, cls_bits))
}

fn abc_sync_negative_cache_version(_py: &crate::PyToken<'_>, cls_bits: u64) -> Result<(), u64> {
    let neg_cache_bits = abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcNegativeCache)?;
    if !obj_from_bits(neg_cache_bits).is_none() {
        set_clear(_py, neg_cache_bits)?;
    }
    let version_bits = int_bits_from_i64(_py, abc_counter_get(_py) as i64);
    set_attr_name(
        _py,
        cls_bits,
        crate::NameId::PrivateAbcNegativeCacheVersion,
        version_bits,
    )?;
    Ok(())
}

fn abc_ensure_init(_py: &crate::PyToken<'_>, cls_bits: u64) -> Result<(), u64> {
    let registry = abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcRegistry)?;
    if obj_from_bits(registry).is_none() {
        return abc_init_impl(_py, cls_bits);
    }
    Ok(())
}

const ABC_SUBCLASSCHECK_RECURSION_LIMIT: usize = 128;

fn abc_subclasscheck_impl(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    subclass_bits: u64,
) -> Result<bool, u64> {
    abc_subclasscheck_impl_inner(_py, cls_bits, subclass_bits, 0)
}

fn abc_subclasscheck_impl_inner(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    subclass_bits: u64,
    depth: usize,
) -> Result<bool, u64> {
    if !is_type_object(subclass_bits) {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "issubclass() arg 1 must be a class",
        ));
    }
    if depth > ABC_SUBCLASSCHECK_RECURSION_LIMIT {
        return Ok(false);
    }
    abc_ensure_init(_py, cls_bits)?;

    let cache_bits = abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcCache)?;
    let neg_cache_bits = abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcNegativeCache)?;
    let registry_bits = abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcRegistry)?;
    let neg_ver_bits =
        abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcNegativeCacheVersion)?;
    if obj_from_bits(cache_bits).is_none()
        || obj_from_bits(neg_cache_bits).is_none()
        || obj_from_bits(registry_bits).is_none()
    {
        return Err(MoltObject::none().bits());
    }

    if set_contains(_py, cache_bits, subclass_bits)? {
        return Ok(true);
    }

    let current_counter = abc_counter_get(_py) as i64;
    let stored_version = crate::to_i64(obj_from_bits(neg_ver_bits)).unwrap_or(-1);
    if stored_version < current_counter {
        set_clear(_py, neg_cache_bits)?;
        let version_bits = int_bits_from_i64(_py, current_counter);
        set_attr_name(
            _py,
            cls_bits,
            crate::NameId::PrivateAbcNegativeCacheVersion,
            version_bits,
        )?;
    } else if set_contains(_py, neg_cache_bits, subclass_bits)? {
        return Ok(false);
    }

    let hook_bits = get_attr_default(
        _py,
        cls_bits,
        crate::NameId::DunderSubclasshook,
        MoltObject::none().bits(),
    );
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    if !obj_from_bits(hook_bits).is_none() {
        let callable_ok = is_truthy(
            _py,
            obj_from_bits(crate::molt_is_callable_attached_body(_py, hook_bits)),
        );
        if callable_ok {
            let hook_res = unsafe { call_callable1(_py, hook_bits, subclass_bits) };
            if exception_pending(_py) {
                return Err(MoltObject::none().bits());
            }
            let true_bits = MoltObject::from_bool(true).bits();
            let false_bits = MoltObject::from_bool(false).bits();
            if hook_res == true_bits {
                set_add(_py, cache_bits, subclass_bits)?;
                if !obj_from_bits(hook_res).is_none() {
                    dec_ref_bits(_py, hook_res);
                }
                return Ok(true);
            }
            if hook_res == false_bits {
                set_add(_py, neg_cache_bits, subclass_bits)?;
                if !obj_from_bits(hook_res).is_none() {
                    dec_ref_bits(_py, hook_res);
                }
                return Ok(false);
            }
            if !is_not_implemented_bits(_py, hook_res) {
                if !obj_from_bits(hook_res).is_none() {
                    dec_ref_bits(_py, hook_res);
                }
                return Err(raise_exception::<_>(
                    _py,
                    BuiltinExc::AssertionError,
                    "__subclasshook__ must return either False, True, or NotImplemented",
                ));
            }
            if !obj_from_bits(hook_res).is_none() {
                dec_ref_bits(_py, hook_res);
            }
        }
    }

    if mro_contains(subclass_bits, cls_bits) {
        set_add(_py, cache_bits, subclass_bits)?;
        return Ok(true);
    }

    let mut registry_hit = false;
    for_each_iter_value(_py, registry_bits, |rcls_bits| {
        if mro_contains(subclass_bits, rcls_bits) {
            registry_hit = true;
            return Ok(IterVisit::Break);
        }
        if abc_has_state(_py, rcls_bits)?
            && abc_subclasscheck_impl_inner(_py, rcls_bits, subclass_bits, depth + 1)?
        {
            registry_hit = true;
            return Ok(IterVisit::Break);
        }
        Ok(IterVisit::Continue)
    })?;
    if registry_hit {
        set_add(_py, cache_bits, subclass_bits)?;
        return Ok(true);
    }

    let subclasses_bits = abc_direct_subclasses_attr(_py, cls_bits)?;
    if !obj_from_bits(subclasses_bits).is_none() {
        let mut subclass_hit = false;
        for_each_iter_value(_py, subclasses_bits, |scls_bits| {
            if mro_contains(subclass_bits, scls_bits) {
                subclass_hit = true;
                return Ok(IterVisit::Break);
            }
            if abc_has_state(_py, scls_bits)?
                && abc_subclasscheck_impl_inner(_py, scls_bits, subclass_bits, depth + 1)?
            {
                subclass_hit = true;
                return Ok(IterVisit::Break);
            }
            Ok(IterVisit::Continue)
        })?;
        if subclass_hit {
            set_add(_py, cache_bits, subclass_bits)?;
            return Ok(true);
        }
    }

    set_add(_py, neg_cache_bits, subclass_bits)?;
    Ok(false)
}

pub(crate) fn molt_collections_abc_runtime_types_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let debug = runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_COLLECTIONS_ABC_TYPES);
        let trace_stage = |stage: &str| {
            if debug {
                eprintln!("molt collections_abc runtime types stage={stage}");
            }
        };
        trace_stage("start");
        let dict_ptr = alloc_dict_with_pairs(_py, &[]);
        if dict_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let dict_bits = MoltObject::from_ptr(dict_ptr).bits();

        let bytes_ptr = alloc_bytes(_py, &[]);
        if bytes_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let bytes_bits = MoltObject::from_ptr(bytes_ptr).bits();
        let bytes_iterator = match iter_type(_py, bytes_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        trace_stage("bytes_iterator");
        dec_ref_bits(_py, bytes_bits);

        let bytearray_ptr = alloc_bytearray(_py, &[]);
        if bytearray_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let bytearray_bits = MoltObject::from_ptr(bytearray_ptr).bits();
        let bytearray_iterator = match iter_type(_py, bytearray_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        trace_stage("bytearray_iterator");
        dec_ref_bits(_py, bytearray_bits);

        let empty_dict_ptr = alloc_dict_with_pairs(_py, &[]);
        if empty_dict_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let empty_dict_bits = MoltObject::from_ptr(empty_dict_ptr).bits();
        let dict_keys_bits = crate::molt_dict_keys_attached_body(_py, empty_dict_bits);
        if exception_pending(_py) || obj_from_bits(dict_keys_bits).is_none() {
            return MoltObject::none().bits();
        }
        let dict_values_bits = crate::molt_dict_values_attached_body(_py, empty_dict_bits);
        if exception_pending(_py) || obj_from_bits(dict_values_bits).is_none() {
            return MoltObject::none().bits();
        }
        let dict_items_bits = crate::molt_dict_items_attached_body(_py, empty_dict_bits);
        if exception_pending(_py) || obj_from_bits(dict_items_bits).is_none() {
            return MoltObject::none().bits();
        }
        let dict_keyiterator = match iter_type(_py, dict_keys_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        let dict_valueiterator = match iter_type(_py, dict_values_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        let dict_itemiterator = match iter_type(_py, dict_items_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        let dict_keys = type_of_bits(_py, dict_keys_bits);
        let dict_values = type_of_bits(_py, dict_values_bits);
        let dict_items = type_of_bits(_py, dict_items_bits);
        trace_stage("dict_views");
        dec_ref_bits(_py, dict_keys_bits);
        dec_ref_bits(_py, dict_values_bits);
        dec_ref_bits(_py, dict_items_bits);
        dec_ref_bits(_py, empty_dict_bits);

        let empty_list_ptr = alloc_list(_py, &[]);
        if empty_list_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let empty_list_bits = MoltObject::from_ptr(empty_list_ptr).bits();
        let list_iterator = match iter_type(_py, empty_list_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        let reversed_bits = crate::molt_reversed_builtin_attached_body(_py, empty_list_bits);
        if exception_pending(_py) || obj_from_bits(reversed_bits).is_none() {
            return MoltObject::none().bits();
        }
        let list_reverseiterator = type_of_bits(_py, reversed_bits);
        trace_stage("list_iterators");
        dec_ref_bits(_py, reversed_bits);
        dec_ref_bits(_py, empty_list_bits);

        let zero_bits = int_bits_from_i64(_py, 0);
        let one_bits = int_bits_from_i64(_py, 1);
        let range_bits = crate::molt_range_new_attached_body(_py, zero_bits, zero_bits, one_bits);
        if exception_pending(_py) || obj_from_bits(range_bits).is_none() {
            return MoltObject::none().bits();
        }
        let range_iterator = match iter_type(_py, range_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        trace_stage("range_iterator");
        dec_ref_bits(_py, range_bits);

        let thousand_bits = int_bits_from_i64(_py, 1000);
        let long_stop_bits = crate::molt_lshift_attached_body(_py, one_bits, thousand_bits);
        if exception_pending(_py) || obj_from_bits(long_stop_bits).is_none() {
            return MoltObject::none().bits();
        }
        let long_range_bits =
            crate::molt_range_new_attached_body(_py, zero_bits, long_stop_bits, one_bits);
        if exception_pending(_py) || obj_from_bits(long_range_bits).is_none() {
            if !obj_from_bits(long_stop_bits).is_none() {
                dec_ref_bits(_py, long_stop_bits);
            }
            return MoltObject::none().bits();
        }
        let longrange_iterator = match iter_type(_py, long_range_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        trace_stage("longrange_iterator");
        dec_ref_bits(_py, long_range_bits);
        if !obj_from_bits(long_stop_bits).is_none() {
            dec_ref_bits(_py, long_stop_bits);
        }

        let empty_set_bits = crate::molt_set_new_attached_body(_py, 0);
        if obj_from_bits(empty_set_bits).is_none() {
            return MoltObject::none().bits();
        }
        let set_iterator = match iter_type(_py, empty_set_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        trace_stage("set_iterator");
        dec_ref_bits(_py, empty_set_bits);

        let empty_str_ptr = alloc_string(_py, b"");
        if empty_str_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let empty_str_bits = MoltObject::from_ptr(empty_str_ptr).bits();
        let str_iterator = match iter_type(_py, empty_str_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        trace_stage("str_iterator");
        dec_ref_bits(_py, empty_str_bits);

        let empty_tuple_ptr = alloc_tuple(_py, &[]);
        if empty_tuple_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let empty_tuple_bits = MoltObject::from_ptr(empty_tuple_ptr).bits();
        let tuple_iterator = match iter_type(_py, empty_tuple_bits) {
            Ok(bits) => bits,
            Err(bits) => return bits,
        };
        let zip_bits = crate::molt_zip_builtin_attached_body(
            _py,
            empty_tuple_bits,
            MoltObject::from_bool(false).bits(),
        );
        if exception_pending(_py) || obj_from_bits(zip_bits).is_none() {
            return MoltObject::none().bits();
        }
        let zip_iterator = type_of_bits(_py, zip_bits);
        trace_stage("tuple_zip_iterators");
        dec_ref_bits(_py, zip_bits);
        dec_ref_bits(_py, empty_tuple_bits);

        let builtins = builtin_classes(_py);
        let mappingproxy = crate::builtins::types::mappingproxy_class_bits(_py);
        trace_stage("mappingproxy");
        if obj_from_bits(mappingproxy).is_none() || !is_type_object(mappingproxy) {
            return raise_exception::<_>(
                _py,
                BuiltinExc::RuntimeError,
                "mappingproxy type is unavailable while lowering collections.abc",
            );
        }

        // Keep frame locals deterministic and bootstrap-safe. In the current
        // runtime, `frame.f_locals` exposes a dict-backed snapshot surface, so
        // collections.abc should register the concrete dict type instead of
        // reflectively probing a live frame object during bootstrap.
        let framelocalsproxy = builtins.dict;
        trace_stage("framelocalsproxy");

        let entries: [(&[u8], u64); 20] = [
            (b"bytes_iterator", bytes_iterator),
            (b"bytearray_iterator", bytearray_iterator),
            (b"dict_keyiterator", dict_keyiterator),
            (b"dict_valueiterator", dict_valueiterator),
            (b"dict_itemiterator", dict_itemiterator),
            (b"list_iterator", list_iterator),
            (b"list_reverseiterator", list_reverseiterator),
            (b"range_iterator", range_iterator),
            (b"longrange_iterator", longrange_iterator),
            (b"set_iterator", set_iterator),
            (b"str_iterator", str_iterator),
            (b"tuple_iterator", tuple_iterator),
            (b"zip_iterator", zip_iterator),
            (b"dict_keys", dict_keys),
            (b"dict_values", dict_values),
            (b"dict_items", dict_items),
            (b"mappingproxy", mappingproxy),
            (b"framelocalsproxy", framelocalsproxy),
            (b"generator", builtins.generator),
            (b"coroutine", builtins.coroutine),
        ];
        for (name, bits) in entries {
            if !is_type_object(bits) {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "collections.abc runtime type payload contained non-type value",
                );
            }
            if let Err(bits) = dict_set_str_key(_py, dict_bits, name, bits) {
                return bits;
            }
        }
        trace_stage("dict_populated");
        if !is_type_object(builtins.async_generator) {
            return raise_exception::<_>(
                _py,
                BuiltinExc::RuntimeError,
                "collections.abc async_generator runtime type is unavailable",
            );
        }
        if let Err(bits) =
            dict_set_str_key(_py, dict_bits, b"async_generator", builtins.async_generator)
        {
            return bits;
        }
        trace_stage("done");

        dict_bits
    })
}

pub(crate) fn molt_abc_get_cache_token_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        int_bits_from_i64(_py, abc_counter_get(_py) as i64)
    })
}

pub(crate) fn molt_abc_init_attached_body(_py: &crate::PyToken<'_>, cls_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(bits) = abc_init_impl(_py, cls_bits) {
            return bits;
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_abc_register_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    subclass_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if !is_type_object(subclass_bits) {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "Can only register classes");
        }
        if let Err(bits) = abc_ensure_init(_py, cls_bits) {
            return bits;
        }
        if mro_contains(subclass_bits, cls_bits) {
            return owned_return(_py, subclass_bits);
        }
        if mro_contains(cls_bits, subclass_bits) {
            return raise_exception::<_>(
                _py,
                BuiltinExc::RuntimeError,
                "Refusing to create an inheritance cycle",
            );
        }
        let registry_bits = match abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcRegistry) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        if let Err(bits) = set_add(_py, registry_bits, subclass_bits) {
            return bits;
        }
        let _ = abc_counter_inc(_py);
        unsafe {
            use crate::object::class_storage::{class_pattern_flags, class_register_collection};
            if class_register_collection(
                maybe_ptr_from_bits(subclass_bits).expect("validated subclass"),
                class_pattern_flags(maybe_ptr_from_bits(cls_bits).expect("validated ABC")),
            )
            .is_err()
            {
                return MoltObject::none().bits();
            }
        }
        if let Err(bits) = abc_sync_negative_cache_version(_py, cls_bits) {
            return bits;
        }
        owned_return(_py, subclass_bits)
    })
}

pub(crate) fn molt_abc_instancecheck_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    instance_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let class_attr_bits = get_attr_default(
            _py,
            instance_bits,
            crate::NameId::DunderClass,
            MoltObject::none().bits(),
        );
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if is_type_object(class_attr_bits) {
            match abc_subclasscheck_impl(_py, cls_bits, class_attr_bits) {
                Ok(true) => return MoltObject::from_bool(true).bits(),
                Ok(false) => {}
                Err(bits) => return bits,
            }
            let subtype_bits = type_of_bits(_py, instance_bits);
            if subtype_bits != class_attr_bits {
                match abc_subclasscheck_impl(_py, cls_bits, subtype_bits) {
                    Ok(value) => return MoltObject::from_bool(value).bits(),
                    Err(bits) => return bits,
                }
            }
            return MoltObject::from_bool(false).bits();
        }
        let subtype_bits = type_of_bits(_py, instance_bits);
        match abc_subclasscheck_impl(_py, cls_bits, subtype_bits) {
            Ok(value) => MoltObject::from_bool(value).bits(),
            Err(bits) => bits,
        }
    })
}

pub(crate) fn molt_abc_subclasscheck_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    subclass_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        match abc_subclasscheck_impl(_py, cls_bits, subclass_bits) {
            Ok(value) => MoltObject::from_bool(value).bits(),
            Err(bits) => bits,
        }
    })
}

pub(crate) fn molt_abc_get_dump_attached_body(_py: &crate::PyToken<'_>, cls_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(bits) = abc_ensure_init(_py, cls_bits) {
            return bits;
        }
        let registry_bits = match abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcRegistry) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let cache_bits = match abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcCache) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let neg_cache_bits =
            match abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcNegativeCache) {
                Ok(value) => value,
                Err(bits) => return bits,
            };
        let neg_ver_bits =
            match abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcNegativeCacheVersion) {
                Ok(value) => value,
                Err(bits) => return bits,
            };
        let tuple_ptr = alloc_tuple(
            _py,
            &[registry_bits, cache_bits, neg_cache_bits, neg_ver_bits],
        );
        if tuple_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(tuple_ptr).bits()
    })
}

pub(crate) fn molt_abc_reset_registry_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(bits) = abc_ensure_init(_py, cls_bits) {
            return bits;
        }
        let registry_bits = match abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcRegistry) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        if let Err(bits) = set_clear(_py, registry_bits) {
            return bits;
        }
        let _ = abc_counter_inc(_py);
        if let Err(bits) = abc_sync_negative_cache_version(_py, cls_bits) {
            return bits;
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_abc_reset_caches_attached_body(_py: &crate::PyToken<'_>, cls_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(bits) = abc_ensure_init(_py, cls_bits) {
            return bits;
        }
        let cache_bits = match abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcCache) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let neg_cache_bits =
            match abc_state_attr(_py, cls_bits, crate::NameId::PrivateAbcNegativeCache) {
                Ok(value) => value,
                Err(bits) => return bits,
            };
        if let Err(bits) = set_clear(_py, cache_bits) {
            return bits;
        }
        if let Err(bits) = set_clear(_py, neg_cache_bits) {
            return bits;
        }
        let version_bits = int_bits_from_i64(_py, abc_counter_get(_py) as i64);
        if let Err(bits) = set_attr_name(
            _py,
            cls_bits,
            crate::NameId::PrivateAbcNegativeCacheVersion,
            version_bits,
        ) {
            return bits;
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_abc_update_abstractmethods_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        match abc_update_abstractmethods_impl(_py, cls_bits) {
            Ok(bits) => bits,
            Err(bits) => bits,
        }
    })
}

pub(crate) fn molt_abc_bootstrap_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let dict_ptr = alloc_dict_with_pairs(_py, &[]);
        if dict_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let dict_bits = MoltObject::from_ptr(dict_ptr).bits();

        let entries: [(&[u8], crate::builtins::functions::RuntimeCallableRef, u64); 9] = [
            (b"get_cache_token", fn_ref!(molt_abc_get_cache_token), 0),
            (b"_abc_init", fn_ref!(molt_abc_init), 1),
            (b"_abc_register", fn_ref!(molt_abc_register), 2),
            (b"_abc_instancecheck", fn_ref!(molt_abc_instancecheck), 2),
            (b"_abc_subclasscheck", fn_ref!(molt_abc_subclasscheck), 2),
            (b"_get_dump", fn_ref!(molt_abc_get_dump), 1),
            (b"_reset_registry", fn_ref!(molt_abc_reset_registry), 1),
            (b"_reset_caches", fn_ref!(molt_abc_reset_caches), 1),
            (
                b"update_abstractmethods",
                fn_ref!(molt_abc_update_abstractmethods),
                1,
            ),
        ];

        for (name, fn_ptr, arity) in entries {
            let key_ptr = crate::alloc_string(_py, name);
            if key_ptr.is_null() {
                return MoltObject::none().bits();
            }
            let key_bits = MoltObject::from_ptr(key_ptr).bits();
            let fn_obj_ptr =
                crate::builtins::functions::alloc_runtime_function_obj(_py, fn_ptr, arity);
            if fn_obj_ptr.is_null() {
                dec_ref_bits(_py, key_bits);
                return MoltObject::none().bits();
            }
            let fn_bits = MoltObject::from_ptr(fn_obj_ptr).bits();
            let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
                dec_ref_bits(_py, fn_bits);
                dec_ref_bits(_py, key_bits);
                return MoltObject::none().bits();
            };
            unsafe {
                if object_type_id(dict_ptr) != TYPE_ID_DICT {
                    dec_ref_bits(_py, fn_bits);
                    dec_ref_bits(_py, key_bits);
                    return MoltObject::none().bits();
                }
                if !crate::dict_set_in_place(_py, dict_ptr, key_bits, fn_bits) {
                    dec_ref_bits(_py, fn_bits);
                    dec_ref_bits(_py, key_bits);
                    dec_ref_bits(_py, dict_bits);
                    return MoltObject::none().bits();
                }
            }
            dec_ref_bits(_py, fn_bits);
            dec_ref_bits(_py, key_bits);
        }

        dict_bits
    })
}

// ---------------------------------------------------------------------------
// Protocol intrinsics – structural protocol checks for Molt AOT compilation
// ---------------------------------------------------------------------------

/// Collect the set of structural member names from a protocol class.
///
/// Walks the class `__dict__` and `__annotations__` to extract the names of
/// attributes that constitute the protocol's structural contract.  Returns a
/// frozen set of attribute name strings.
/// Collect structural members from a single class's own annotations and dict,
/// without walking the MRO.  Used as a building block by the full collector.
fn protocol_collect_own_members(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    members_bits: u64,
    ignored: &[&[u8]],
) -> Result<(), u64> {
    // Collect names from __annotations__
    let ann_bits = get_attr_default(
        _py,
        cls_bits,
        crate::NameId::DunderAnnotations,
        MoltObject::none().bits(),
    );
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    if !obj_from_bits(ann_bits).is_none() {
        let keys_bits = crate::molt_dict_keys_attached_body(_py, ann_bits);
        if !exception_pending(_py) && !obj_from_bits(keys_bits).is_none() {
            for_each_iter_value(_py, keys_bits, |name_bits| {
                let name_str = crate::string_obj_to_owned(obj_from_bits(name_bits));
                let skip = match &name_str {
                    Some(s) => ignored.contains(&s.as_bytes()),
                    None => false,
                };
                if !skip {
                    set_add(_py, members_bits, name_bits)?;
                }
                Ok(IterVisit::Continue)
            })?;
            dec_ref_bits(_py, keys_bits);
        }
    }

    // Collect names from __dict__
    let cls_ptr = match maybe_ptr_from_bits(cls_bits) {
        Some(p) => p,
        None => return Ok(()),
    };
    unsafe {
        if object_type_id(cls_ptr) != TYPE_ID_TYPE {
            return Ok(());
        }
    }
    let dict_bits = unsafe { class_dict_bits(cls_ptr) };
    if let Some(dict_ptr) = maybe_ptr_from_bits(dict_bits) {
        unsafe {
            if object_type_id(dict_ptr) == TYPE_ID_DICT {
                let entries = crate::object::ops_dict::dict_snapshot(
                    _py,
                    dict_ptr,
                    crate::object::ops_dict::DictSnapshotKind::Entries,
                )
                .ok_or_else(|| MoltObject::none().bits())?;
                for pair in entries.chunks(2) {
                    if pair.len() < 2 {
                        continue;
                    }
                    let name_str = crate::string_obj_to_owned(obj_from_bits(pair[0]));
                    let skip = match &name_str {
                        Some(s) => {
                            let b = s.as_bytes();
                            ignored.contains(&b) || (b.starts_with(b"_") && !b.starts_with(b"__"))
                        }
                        None => false,
                    };
                    if !skip {
                        set_add(_py, members_bits, pair[0])?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn protocol_collect_structural_members(
    _py: &crate::PyToken<'_>,
    proto_bits: u64,
) -> Result<u64, u64> {
    let members_bits = crate::molt_set_new_attached_body(_py, 0);
    if obj_from_bits(members_bits).is_none() {
        return Err(MoltObject::none().bits());
    }

    // Attributes to ignore – internal / dunder bookkeeping that is never part
    // of the structural contract.
    let ignored: &[&[u8]] = &[
        crate::NameId::DunderDict.as_str().as_bytes(),
        crate::NameId::DunderWeakref.as_str().as_bytes(),
        crate::NameId::DunderModule.as_str().as_bytes(),
        crate::NameId::DunderDoc.as_str().as_bytes(),
        crate::NameId::DunderAnnotations.as_str().as_bytes(),
        crate::NameId::DunderAnnotate.as_str().as_bytes(),
        // CPython 3.14 typing._SPECIAL_NAMES: these visible type namespace
        // entries are annotation machinery, never Protocol requirements.
        crate::NameId::DunderAnnotateFunc.as_str().as_bytes(),
        crate::NameId::DunderAnnotationsCache.as_str().as_bytes(),
        crate::NameId::PrivateIsProtocol.as_str().as_bytes(),
        crate::NameId::PrivateIsRuntimeProtocol.as_str().as_bytes(),
        crate::NameId::DunderProtocolAttrs.as_str().as_bytes(),
        crate::NameId::DunderClassGetitem.as_str().as_bytes(),
        crate::NameId::DunderInit.as_str().as_bytes(),
        crate::NameId::DunderNew.as_str().as_bytes(),
        crate::NameId::DunderSubclasshook.as_str().as_bytes(),
        crate::NameId::DunderInitSubclass.as_str().as_bytes(),
        crate::NameId::DunderAbstractmethods.as_str().as_bytes(),
        // Internal class attributes that are never part of the structural
        // contract — these are set by the compiler or runtime on every class.
        crate::NameId::DunderClassdictcell.as_str().as_bytes(),
        crate::NameId::DunderMro.as_str().as_bytes(),
        crate::NameId::DunderBases.as_str().as_bytes(),
        crate::NameId::DunderFirstlineno.as_str().as_bytes(),
        b"__static_attributes__",
        crate::NameId::DunderQualname.as_str().as_bytes(),
        crate::NameId::DunderSlots.as_str().as_bytes(),
        crate::NameId::DunderTypeParams.as_str().as_bytes(),
    ];

    // Collect own members from the protocol class itself.
    protocol_collect_own_members(_py, proto_bits, members_bits, ignored)?;

    // Walk the MRO and merge structural members from parent protocol classes.
    // This is essential for protocol inheritance: if NamedDrawable inherits from
    // Named and Drawable, it must include `name` and `draw` in its contract.
    let mro = class_mro_vec(proto_bits);
    for base_bits in mro {
        // Skip the class itself (already collected) and `object`.
        if base_bits == proto_bits {
            continue;
        }
        // Check if this base is a protocol (_is_protocol == True).
        let is_proto_flag = get_attr_default(
            _py,
            base_bits,
            crate::NameId::PrivateIsProtocol,
            MoltObject::from_bool(false).bits(),
        );
        if exception_pending(_py) {
            dec_ref_bits(_py, members_bits);
            return Err(MoltObject::none().bits());
        }
        if !is_truthy(_py, obj_from_bits(is_proto_flag)) {
            continue;
        }
        // If the parent protocol already has __protocol_attrs__, merge them
        // directly (avoids redundant re-collection).
        let parent_attrs = get_attr_default(
            _py,
            base_bits,
            crate::NameId::DunderProtocolAttrs,
            MoltObject::none().bits(),
        );
        if exception_pending(_py) {
            dec_ref_bits(_py, members_bits);
            return Err(MoltObject::none().bits());
        }
        if !obj_from_bits(parent_attrs).is_none() {
            for_each_iter_value(_py, parent_attrs, |name_bits| {
                set_add(_py, members_bits, name_bits)?;
                Ok(IterVisit::Continue)
            })?;
        } else {
            // Parent protocol hasn't been initialized yet; collect its own
            // members inline.
            protocol_collect_own_members(_py, base_bits, members_bits, ignored)?;
        }
    }

    let frozen_bits = unsafe {
        crate::frozenset_from_iter_bits(_py, members_bits).unwrap_or(MoltObject::none().bits())
    };
    dec_ref_bits(_py, members_bits);
    if obj_from_bits(frozen_bits).is_none() && exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    Ok(frozen_bits)
}

/// `molt_protocol_get_structural_members(proto_cls) -> frozenset[str]`
///
/// Extract the set of attribute names that define the structural contract of
/// a Protocol class.  Used by the typing shim to populate `__protocol_attrs__`.
pub(crate) fn molt_protocol_get_structural_members_attached_body(
    _py: &crate::PyToken<'_>,
    proto_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        match protocol_collect_structural_members(_py, proto_bits) {
            Ok(bits) => bits,
            Err(bits) => bits,
        }
    })
}

/// Full isinstance/issubclass check for Protocol classes.
///
/// 1. **Nominal check** – if `obj` (or `obj`'s type for isinstance) is a
///    nominal subclass of the protocol via the MRO, return True immediately.
///    This works even for non-`@runtime_checkable` protocols, matching
///    CPython's behavior for `class Foo(SomeProtocol): ...`.
///
/// 2. **Structural check** – only attempted if the protocol is
///    `@runtime_checkable`.  Verifies that every name in
///    `proto.__protocol_attrs__` is present on `obj` via `hasattr`.
fn protocol_check_impl(
    _py: &crate::PyToken<'_>,
    proto_bits: u64,
    obj_bits: u64,
) -> Result<bool, u64> {
    // Determine the class to check against the MRO.
    // For issubclass(cls, Proto) obj_bits is already a class;
    // for isinstance(inst, Proto) we need type(inst).
    let obj_is_type = is_type_object(obj_bits);
    let obj_type_bits = if obj_is_type {
        obj_bits
    } else {
        type_of_bits(_py, obj_bits)
    };

    // Nominal subclass check – works for any Protocol, runtime_checkable or not.
    if issubclass_bits(obj_type_bits, proto_bits) {
        return Ok(true);
    }
    // For issubclass(cls, Proto) also accept the class itself.
    if obj_is_type && issubclass_bits(obj_bits, proto_bits) {
        return Ok(true);
    }

    // Structural check requires @runtime_checkable.
    let rt_flag = get_attr_default(
        _py,
        proto_bits,
        crate::NameId::PrivateIsRuntimeProtocol,
        MoltObject::from_bool(false).bits(),
    );
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    if !is_truthy(_py, obj_from_bits(rt_flag)) {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "Instance and class checks can only be used with @runtime_checkable protocols",
        ));
    }

    // Get protocol attrs
    let attrs_bits = get_attr_default(
        _py,
        proto_bits,
        crate::NameId::DunderProtocolAttrs,
        MoltObject::none().bits(),
    );
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    if obj_from_bits(attrs_bits).is_none() {
        // No protocol attrs means everything satisfies the protocol
        return Ok(true);
    }

    // Iterate over protocol attrs and check hasattr on the object
    let mut missing_attr = false;
    for_each_iter_value(_py, attrs_bits, |name_bits| {
        let has = crate::molt_has_attr_name_attached_body(_py, obj_bits, name_bits);
        if exception_pending(_py) {
            return Err(MoltObject::none().bits());
        }
        if !is_truthy(_py, obj_from_bits(has)) {
            missing_attr = true;
            return Ok(IterVisit::Break);
        }
        Ok(IterVisit::Continue)
    })?;
    Ok(!missing_attr)
}

/// `molt_protocol_check(proto_cls, obj) -> bool`
///
/// Combined nominal + structural isinstance/issubclass check for Protocol
/// classes.  Nominal subclasses always pass; structural checks require
/// `@runtime_checkable`.
pub(crate) fn molt_protocol_check_attached_body(
    _py: &crate::PyToken<'_>,
    proto_bits: u64,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        match protocol_check_impl(_py, proto_bits, obj_bits) {
            Ok(value) => MoltObject::from_bool(value).bits(),
            Err(bits) => bits,
        }
    })
}

/// `molt_protocol_register(proto_cls, cls) -> cls`
///
/// Register a class as a virtual subclass of a Protocol, analogous to
/// `ABCMeta.register()`.  This bumps the ABC invalidation counter so cached
/// negative checks are flushed.
pub(crate) fn molt_protocol_register_attached_body(
    _py: &crate::PyToken<'_>,
    proto_bits: u64,
    subclass_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if !is_type_object(subclass_bits) {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "Can only register classes");
        }
        // Delegate to the ABC register machinery which already handles
        // registry, cache invalidation, and cycle detection.
        molt_abc_register_attached_body(_py, proto_bits, subclass_bits)
    })
}

// ---------------------------------------------------------------------------
// typing helpers – lowered so the compiler can elide call frames
// ---------------------------------------------------------------------------

/// `typing.cast(typ, val)` → identity (returns val, ignores typ).
/// Lowered so the compiler can recognise the no-op and elide the frame.
pub(crate) fn molt_typing_cast_attached_body(
    _py: &crate::PyToken<'_>,
    _typ_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { owned_return(_py, val_bits) })
}

/// `typing.get_origin(tp)` → `tp.__origin__` or None.
pub(crate) fn molt_typing_get_origin_attached_body(_py: &crate::PyToken<'_>, tp_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        get_attr_default(
            _py,
            tp_bits,
            crate::NameId::DunderOrigin,
            MoltObject::none().bits(),
        )
    })
}

/// `typing.get_args(tp)` → `tp.__args__` or `()`.
pub(crate) fn molt_typing_get_args_attached_body(_py: &crate::PyToken<'_>, tp_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let empty_tuple = new_empty_tuple_bits(_py);
        owned_default_get_attr(_py, tp_bits, crate::NameId::DunderArgs, empty_tuple)
    })
}

include!("../attached_exports_generated/builtins/abc.rs");

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Once;

    static INIT: Once = Once::new();

    fn init_runtime(py: &crate::PyToken<'_>) {
        INIT.call_once(|| {
            assert_ne!(crate::lifecycle::init(), 0);
        });
        let _ = crate::molt_exception_clear_attached_body(py);
    }

    unsafe fn ref_count(bits: u64) -> u32 {
        let ptr = maybe_ptr_from_bits(bits).expect("expected heap object");
        let header = unsafe {
            ptr.sub(std::mem::size_of::<crate::MoltHeader>()) as *const crate::MoltHeader
        };
        unsafe { (*header).ref_count_snapshot() }
    }

    fn test_class(_py: &crate::PyToken<'_>, name: &[u8], bases: &[u64]) -> u64 {
        let builtins = builtin_classes(_py);
        let name_ptr = alloc_string(_py, name);
        assert!(!name_ptr.is_null(), "class name allocation failed");
        let name_bits = MoltObject::from_ptr(name_ptr).bits();
        let base_bits = if bases.is_empty() {
            vec![builtins.object]
        } else {
            bases.to_vec()
        };
        let bases_ptr = alloc_tuple(_py, &base_bits);
        assert!(!bases_ptr.is_null(), "class bases allocation failed");
        let bases_bits = MoltObject::from_ptr(bases_ptr).bits();
        let ns_ptr = alloc_dict_with_pairs(_py, &[]);
        assert!(!ns_ptr.is_null(), "class namespace allocation failed");
        let ns_bits = MoltObject::from_ptr(ns_ptr).bits();
        let cls_bits = crate::molt_type_new_attached_body(
            _py,
            builtins.type_obj,
            name_bits,
            bases_bits,
            ns_bits,
            MoltObject::none().bits(),
        );
        dec_ref_bits(_py, name_bits);
        dec_ref_bits(_py, bases_bits);
        dec_ref_bits(_py, ns_bits);
        assert!(is_type_object(cls_bits), "type construction failed");
        assert!(
            !exception_pending(_py),
            "type construction left an exception pending"
        );
        cls_bits
    }

    #[test]
    fn abc_register_returns_owned_reference_for_registry_insert() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let abc_bits = test_class(_py, b"OwnedRegisterABC", &[]);
                abc_init_impl(_py, abc_bits).expect("abc init failed");
                let sub_bits = test_class(_py, b"OwnedRegisterSub", &[]);

                let before = ref_count(sub_bits);
                let returned = molt_abc_register_attached_body(_py, abc_bits, sub_bits);
                assert_eq!(returned, sub_bits);
                assert_eq!(
                    ref_count(sub_bits),
                    before + 2,
                    "ABC register must hold one registry ref and return one owned ref",
                );
                dec_ref_bits(_py, returned);
                assert_eq!(
                    ref_count(sub_bits),
                    before + 1,
                    "dropping the call result must leave the registry-owned ref intact",
                );

                let reset_result = molt_abc_reset_registry_attached_body(_py, abc_bits);
                assert!(
                    obj_from_bits(reset_result).is_none(),
                    "reset_registry should return None on success"
                );
                assert_eq!(
                    ref_count(sub_bits),
                    before,
                    "clearing the registry must release the registry-owned ref",
                );

                dec_ref_bits(_py, abc_bits);
                dec_ref_bits(_py, sub_bits);
            }
        });
    }

    #[test]
    fn abc_register_returns_owned_reference_for_existing_subclass() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let abc_bits = test_class(_py, b"OwnedSubclassABC", &[]);
                abc_init_impl(_py, abc_bits).expect("abc init failed");
                let sub_bits = test_class(_py, b"OwnedSubclassSub", &[abc_bits]);

                let before = ref_count(sub_bits);
                let returned = molt_abc_register_attached_body(_py, abc_bits, sub_bits);
                assert_eq!(returned, sub_bits);
                assert_eq!(
                    ref_count(sub_bits),
                    before + 1,
                    "already-subclass register path must return an owned ref",
                );
                dec_ref_bits(_py, returned);
                assert_eq!(ref_count(sub_bits), before);

                dec_ref_bits(_py, sub_bits);
                dec_ref_bits(_py, abc_bits);
            }
        });
    }

    #[test]
    fn abc_subclasscheck_walks_abc_direct_subclasses_for_virtual_registry() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            let root_bits = test_class(_py, b"RootABC", &[]);
            abc_init_impl(_py, root_bits).expect("root abc init failed");
            let child_bits = test_class(_py, b"ChildABC", &[root_bits]);
            abc_init_impl(_py, child_bits).expect("child abc init failed");
            let concrete_bits = test_class(_py, b"ConcreteVirtual", &[]);

            let returned = molt_abc_register_attached_body(_py, child_bits, concrete_bits);
            assert_eq!(returned, concrete_bits);
            dec_ref_bits(_py, returned);

            assert!(
                abc_subclasscheck_impl(_py, child_bits, concrete_bits)
                    .expect("child subclasscheck failed"),
                "virtual registration on the child ABC should be visible"
            );
            assert!(
                abc_subclasscheck_impl(_py, root_bits, concrete_bits)
                    .expect("root subclasscheck failed"),
                "ABC subclass traversal should see virtual registrations on child ABCs"
            );

            dec_ref_bits(_py, concrete_bits);
            dec_ref_bits(_py, child_bits);
            dec_ref_bits(_py, root_bits);
        });
    }

    #[test]
    fn abc_update_abstractmethods_returns_owned_reference() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let cls_bits = test_class(_py, b"OwnedUpdateABC", &[]);
                let before = ref_count(cls_bits);
                let returned = molt_abc_update_abstractmethods_attached_body(_py, cls_bits);
                assert_eq!(returned, cls_bits);
                assert_eq!(
                    ref_count(cls_bits),
                    before + 1,
                    "update_abstractmethods must return an owned cls ref",
                );
                dec_ref_bits(_py, returned);
                assert_eq!(ref_count(cls_bits), before);
                dec_ref_bits(_py, cls_bits);
            }
        });
    }

    #[test]
    fn typing_cast_returns_owned_reference() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let value_ptr = alloc_string(_py, b"cast-value");
                assert!(!value_ptr.is_null());
                let value_bits = MoltObject::from_ptr(value_ptr).bits();
                let before = ref_count(value_bits);
                let returned =
                    molt_typing_cast_attached_body(_py, MoltObject::none().bits(), value_bits);
                assert_eq!(returned, value_bits);
                assert_eq!(
                    ref_count(value_bits),
                    before + 1,
                    "typing.cast intrinsic must return an owned value ref",
                );
                dec_ref_bits(_py, returned);
                assert_eq!(ref_count(value_bits), before);
                dec_ref_bits(_py, value_bits);
            }
        });
    }

    #[test]
    fn typing_get_args_missing_attr_returns_tagged_empty_tuple() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let out_bits =
                    molt_typing_get_args_attached_body(_py, MoltObject::from_int(1).bits());
                let out_ptr = maybe_ptr_from_bits(out_bits).expect("expected tagged tuple object");
                assert_eq!(object_type_id(out_ptr), crate::TYPE_ID_TUPLE);
                assert_eq!(crate::object::seq_access::len(out_ptr), 0);
                dec_ref_bits(_py, out_bits);
            }
        });
    }

    #[test]
    fn get_attr_default_reads_inherited_type_attrs_through_mro() {
        let _test = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        init_runtime(py);

        let (set_base_ok, set_base_pending, set_attr_ok, set_attr_pending, inherited) =
            crate::with_gil_entry_nopanic!(_py, {
                (|| {
                    let builtins = builtin_classes(_py);
                    let none_bits = MoltObject::none().bits();

                    let base_name_ptr = alloc_string(_py, b"AbcAttrBase");
                    if base_name_ptr.is_null() {
                        return (
                            false,
                            exception_pending(_py),
                            false,
                            exception_pending(_py),
                            MoltObject::none().bits(),
                        );
                    }
                    let base_name_bits = MoltObject::from_ptr(base_name_ptr).bits();
                    let base_bases_ptr = alloc_tuple(_py, &[builtins.object]);
                    if base_bases_ptr.is_null() {
                        dec_ref_bits(_py, base_name_bits);
                        return (
                            false,
                            exception_pending(_py),
                            false,
                            exception_pending(_py),
                            MoltObject::none().bits(),
                        );
                    }
                    let base_bases_bits = MoltObject::from_ptr(base_bases_ptr).bits();
                    let base_ns_ptr = alloc_dict_with_pairs(_py, &[]);
                    if base_ns_ptr.is_null() {
                        dec_ref_bits(_py, base_name_bits);
                        dec_ref_bits(_py, base_bases_bits);
                        return (
                            false,
                            exception_pending(_py),
                            false,
                            exception_pending(_py),
                            MoltObject::none().bits(),
                        );
                    }
                    let base_ns_bits = MoltObject::from_ptr(base_ns_ptr).bits();
                    let base_bits = crate::molt_type_new_attached_body(
                        _py,
                        builtins.type_obj,
                        base_name_bits,
                        base_bases_bits,
                        base_ns_bits,
                        none_bits,
                    );
                    dec_ref_bits(_py, base_name_bits);
                    dec_ref_bits(_py, base_bases_bits);
                    dec_ref_bits(_py, base_ns_bits);

                    let child_name_ptr = alloc_string(_py, b"AbcAttrChild");
                    if child_name_ptr.is_null() {
                        dec_ref_bits(_py, base_bits);
                        return (
                            false,
                            exception_pending(_py),
                            false,
                            exception_pending(_py),
                            MoltObject::none().bits(),
                        );
                    }
                    let child_name_bits = MoltObject::from_ptr(child_name_ptr).bits();
                    let child_bases_ptr = alloc_tuple(_py, &[base_bits]);
                    if child_bases_ptr.is_null() {
                        dec_ref_bits(_py, base_bits);
                        dec_ref_bits(_py, child_name_bits);
                        return (
                            false,
                            exception_pending(_py),
                            false,
                            exception_pending(_py),
                            MoltObject::none().bits(),
                        );
                    }
                    let child_bases_bits = MoltObject::from_ptr(child_bases_ptr).bits();
                    let child_ns_ptr = alloc_dict_with_pairs(_py, &[]);
                    if child_ns_ptr.is_null() {
                        dec_ref_bits(_py, base_bits);
                        dec_ref_bits(_py, child_name_bits);
                        dec_ref_bits(_py, child_bases_bits);
                        return (
                            false,
                            exception_pending(_py),
                            false,
                            exception_pending(_py),
                            MoltObject::none().bits(),
                        );
                    }
                    let child_ns_bits = MoltObject::from_ptr(child_ns_ptr).bits();
                    let child_bits = crate::molt_type_new_attached_body(
                        _py,
                        builtins.type_obj,
                        child_name_bits,
                        child_bases_bits,
                        child_ns_bits,
                        none_bits,
                    );
                    dec_ref_bits(_py, child_name_bits);
                    dec_ref_bits(_py, child_bases_bits);
                    dec_ref_bits(_py, child_ns_bits);
                    let set_base_ok = is_type_object(base_bits) && is_type_object(child_bits);
                    let set_base_pending = exception_pending(_py);

                    let attr_name_bits = dynamic_attr_name_bits(_py, b"append")
                        .expect("attr name allocation failed");
                    let set_attr = crate::molt_set_attr_name_attached_body(
                        _py,
                        base_bits,
                        attr_name_bits,
                        MoltObject::from_bool(true).bits(),
                    );
                    dec_ref_bits(_py, attr_name_bits);
                    let set_attr_ok = set_attr == MoltObject::none().bits();
                    let set_attr_pending = exception_pending(_py);

                    let inherited = get_attr_default(
                        _py,
                        child_bits,
                        crate::NameId::Append,
                        MoltObject::none().bits(),
                    );

                    dec_ref_bits(_py, child_bits);
                    dec_ref_bits(_py, base_bits);
                    (
                        set_base_ok,
                        set_base_pending,
                        set_attr_ok,
                        set_attr_pending,
                        inherited,
                    )
                })()
            });

        assert!(set_base_ok, "class_set_base failed");
        assert!(
            !set_base_pending,
            "class_set_base left an exception pending"
        );
        assert!(set_attr_ok, "set_attr_name failed for base class attr");
        assert!(!set_attr_pending, "set_attr_name left an exception pending");
        assert_eq!(
            inherited,
            MoltObject::from_bool(true).bits(),
            "type-object attr lookup should honor inherited class attrs",
        );
    }
}
