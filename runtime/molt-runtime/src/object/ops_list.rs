use crate::BuiltinExc;
//\! List, tuple, and bisect operations — extracted from ops.rs.

use super::ops::{eq_bool_from_bits, is_truthy};
use super::ops_arith::repeat_sequence;
use super::ops_compare::{CompareBoolOutcome, CompareOp, rich_compare_op_bool};
use crate::*;
use molt_obj_model::MoltObject;

use super::list_storage::ListStorage;
use molt_obj_model::timsort;

/// Physical list storage is the receiver contract for every list descriptor.
/// A Python MRO alone cannot make a TYPE_ID_OBJECT payload safe to reinterpret.
pub(crate) fn list_storage_ptr(bits: u64) -> Option<*mut u8> {
    obj_from_bits(bits).as_ptr().filter(|&ptr| unsafe {
        matches!(
            object_type_id(ptr),
            TYPE_ID_LIST | TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL
        )
    })
}

#[derive(Clone, Copy)]
struct SortItem {
    key_bits: u64,
    value_bits: u64,
    original_index: usize,
}

/// The one key type every sort key shares, when its `<` runs no Python code.
/// CPython's `list.sort` makes the same pre-scan and then compares with
/// `unsafe_long_compare`, `unsafe_float_compare` or `unsafe_latin_compare`
/// (`Objects/listobject.c`); the comparisons and their results are those of
/// the generic `<`, so the order and every observation are the same.
enum SortKeys {
    /// Inline ints: `<` of their values.
    Int,
    /// Floats: `<` of their values, false for a NaN as `float.__lt__` is.
    Float,
    /// Exact `str`: `<` of their code points, which is the byte order of
    /// their UTF-8 storage (surrogates included).
    Str,
    Mixed,
}

fn homogeneous_sort_keys(py: &PyToken<'_>, items: &[SortItem]) -> SortKeys {
    let Some(first) = items.first() else {
        return SortKeys::Mixed;
    };
    let first = obj_from_bits(first.key_bits);
    if first.is_int() {
        return if items
            .iter()
            .all(|item| obj_from_bits(item.key_bits).is_int())
        {
            SortKeys::Int
        } else {
            SortKeys::Mixed
        };
    }
    if first.is_float() {
        return if items
            .iter()
            .all(|item| obj_from_bits(item.key_bits).is_float())
        {
            SortKeys::Float
        } else {
            SortKeys::Mixed
        };
    }
    let str_class = builtin_classes(py).str;
    let is_exact_str = |bits: u64| {
        obj_from_bits(bits).as_ptr().is_some_and(|ptr| unsafe {
            object_type_id(ptr) == TYPE_ID_STRING && type_of_bits(py, bits) == str_class
        })
    };
    if items.iter().all(|item| is_exact_str(item.key_bits)) {
        SortKeys::Str
    } else {
        SortKeys::Mixed
    }
}

/// The value of a key [`homogeneous_sort_keys`] proved an inline int.
#[inline]
fn int_key(bits: u64) -> i64 {
    obj_from_bits(bits).as_int().expect("inline int sort key")
}

/// The value of a key [`homogeneous_sort_keys`] proved a float.
#[inline]
fn float_key(bits: u64) -> f64 {
    obj_from_bits(bits).as_float().expect("float sort key")
}

/// The UTF-8 storage of a key [`homogeneous_sort_keys`] proved an exact `str`.
#[inline]
fn exact_str_bytes<'a>(bits: u64) -> &'a [u8] {
    let ptr = obj_from_bits(bits).as_ptr().expect("exact str sort key");
    unsafe { std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)) }
}

#[inline]
pub(crate) unsafe fn promote_specialized_list_to_list(_py: &PyToken<'_>, ptr: *mut u8) {
    unsafe {
        match object_type_id(ptr) {
            TYPE_ID_LIST_INT => promote_list_int_to_list(_py, ptr),
            TYPE_ID_LIST_BOOL => promote_list_bool_to_list(_py, ptr),
            _ => {}
        }
    }
}

/// Commit the completed generic backing and its collector lifetime together.
/// Both scalar representations reach this boundary only after conversion has
/// succeeded, before any reference-bearing list mutation or C view publication.
unsafe fn commit_specialized_list_promotion(
    py: &PyToken<'_>,
    ptr: *mut u8,
    backing: *mut crate::object::molt_vec::MoltVec<u64>,
) {
    unsafe {
        *super::layout::list_storage_slot(ptr) = backing;
        (*header_from_obj_ptr(ptr)).type_id = TYPE_ID_LIST;
        super::gc::gc_track_if_cyclic(py, ptr, TYPE_ID_LIST);
    }
}

/// Promote a `TYPE_ID_LIST_INT` object to a regular `TYPE_ID_LIST` in-place.
///
/// Converts the compact i64 storage to a `Vec<u64>` of NaN-boxed ints and
/// rewrites the header type_id. After promotion, all standard list operations
/// work without specialized code paths.
pub(crate) unsafe fn promote_list_int_to_list(_py: &PyToken<'_>, ptr: *mut u8) {
    unsafe {
        if object_type_id(ptr) != TYPE_ID_LIST_INT {
            return;
        }
        let int_storage_ptr = crate::object::layout::list_int_storage_ptr(ptr);
        if int_storage_ptr.is_null() {
            return;
        }
        let int_storage_ref = &*int_storage_ptr;
        let int_slice = int_storage_ref.as_slice();
        let Some(vec_ptr) =
            crate::object::backing::tracked_vec_box_with_capacity::<u64>(int_slice.len())
        else {
            crate::record_memory_error_without_allocation(_py);
            return;
        };
        let boxed_vec = &mut *vec_ptr;
        for &raw in int_slice {
            boxed_vec.push(MoltObject::from_int(raw).bits());
        }
        drop(crate::object::backing::tracked_vec_box_from_raw(
            int_storage_ptr,
        ));
        commit_specialized_list_promotion(_py, ptr, vec_ptr);
    }
}

/// Promote a `TYPE_ID_LIST_BOOL` object to a regular `TYPE_ID_LIST` in-place.
///
/// Converts the compact u8 storage to a `Vec<u64>` of NaN-boxed bools and
/// rewrites the header type_id. After promotion, all standard list operations
/// work without specialized code paths.
///
/// No-op if the object is not `TYPE_ID_LIST_BOOL`.
///
/// # Safety
/// Caller must hold the GIL.  `ptr` must point to a valid object data area.
pub(crate) unsafe fn promote_list_bool_to_list(_py: &PyToken<'_>, ptr: *mut u8) {
    unsafe {
        if object_type_id(ptr) != TYPE_ID_LIST_BOOL {
            return;
        }
        let bool_storage_ptr = crate::object::layout::list_bool_storage_ptr(ptr);
        if bool_storage_ptr.is_null() {
            return;
        }
        let bool_storage_ref = &*bool_storage_ptr;
        let bool_slice = bool_storage_ref.as_slice();
        let Some(vec_ptr) =
            crate::object::backing::tracked_vec_box_with_capacity::<u64>(bool_slice.len())
        else {
            crate::record_memory_error_without_allocation(_py);
            return;
        };
        let boxed_vec = &mut *vec_ptr;
        for &b in bool_slice {
            boxed_vec.push(MoltObject::from_bool(b != 0).bits());
        }
        drop(crate::object::backing::tracked_vec_box_from_raw(
            bool_storage_ptr,
        ));
        commit_specialized_list_promotion(_py, ptr, vec_ptr);
        // No HEADER_FLAG_CONTAINS_REFS needed — bools are not heap refs.
    }
}

pub(crate) fn molt_list_append_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    val_bits: u64,
) -> u64 {
    let _ = list_append(_py, list_bits, val_bits, std::ptr::null_mut());
    MoltObject::none().bits()
}

/// `list.append(value)` on any list storage, under the caller's GIL token:
/// the runtime's one list append authority. `item_ptr` is the originating C
/// object when the append crossed from CPython, else null. False when it
/// raised or declined.
pub(crate) fn list_append(
    _py: &PyToken<'_>,
    list_bits: u64,
    val_bits: u64,
    item_ptr: *mut molt_cpython_abi::abi_types::PyObject,
) -> bool {
    // The common receiver, a generic list (a subclass instance too: this is
    // the base descriptor), goes straight to the mutation authority, which
    // owns C views.
    if item_ptr.is_null()
        && let Some(ptr) = obj_from_bits(list_bits).as_ptr()
        && unsafe { object_type_id(ptr) } == TYPE_ID_LIST
    {
        return unsafe { crate::object::list_mutation::append(_py, ptr, val_bits) };
    }
    {
        let Some(storage) = ListStorage::admit(_py, list_bits, NameId::Append) else {
            return false;
        };
        if storage.native().is_some() {
            return storage.append(val_bits);
        }
        let obj = obj_from_bits(list_bits);
        if let Some(ptr) = obj.as_ptr() {
            unsafe {
                // Julia-inspired container monomorphization: if the list is
                // currently a specialized type and the appended value matches,
                // keep the compact representation instead of promoting to
                // the generic TYPE_ID_LIST. This preserves the specialized
                // layout for comprehension-built homogeneous lists that
                // accumulate elements one at a time.
                let mut tid = object_type_id(ptr);
                let has_abi_view = (*header_from_obj_ptr(ptr)).load_synchronized_flags()
                    & crate::object::HEADER_FLAG_HAS_ABI_VIEW
                    != 0;
                if matches!(tid, TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL)
                    && (has_abi_view || !item_ptr.is_null())
                {
                    promote_specialized_list_to_list(_py, ptr);
                    tid = object_type_id(ptr);
                    if tid != TYPE_ID_LIST {
                        return false;
                    }
                }
                if tid == TYPE_ID_LIST_INT {
                    if let Some(int_val) = crate::object::layout::InlineListInt::from_bits(val_bits)
                    {
                        // Fast path: append directly to ListIntStorage.
                        // No NaN-boxing, no promotion, no IncRef (i64 is
                        // not a heap reference).
                        let storage = crate::object::layout::list_int_storage_ptr(ptr);
                        if !crate::object::layout::list_storage_push(storage, int_val.raw()) {
                            return {
                                crate::record_memory_error_without_allocation(_py);
                                crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                            };
                        }
                        return true;
                    }
                    // Value is not an int — fall through to promote + append.
                } else if tid == TYPE_ID_LIST_BOOL {
                    let val_obj = obj_from_bits(val_bits);
                    if let Some(bool_val) = val_obj.as_bool() {
                        // Fast path: append directly to ListBoolStorage.
                        // No NaN-boxing, no promotion, no IncRef (bools are
                        // inline NaN-boxed values, not heap references).
                        let storage = crate::object::layout::list_bool_storage_ptr(ptr);
                        if !crate::object::layout::list_storage_push(storage, bool_val as u8) {
                            return {
                                crate::record_memory_error_without_allocation(_py);
                                crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                            };
                        }
                        return true;
                    }
                    // Value is not a bool — fall through to promote + append.
                }
                promote_specialized_list_to_list(_py, ptr);
                if object_type_id(ptr) == TYPE_ID_LIST {
                    if !crate::object::list_mutation::append_with_projection(
                        _py, ptr, val_bits, item_ptr,
                    ) {
                        return false;
                    }
                    return true;
                }
            }
        }
        false
    }
}

pub(crate) fn molt_list_pop_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    index_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(storage) = ListStorage::admit(py, list_bits, NameId::Pop) else {
            return MoltObject::none().bits();
        };
        let mut index = index_ssize_from_obj(py, index_bits);
        if exception_pending(py) || !storage.promote() {
            return MoltObject::none().bits();
        }
        let Some(len) = storage.len() else {
            return MoltObject::none().bits();
        };
        if len == 0 {
            return raise_exception(py, BuiltinExc::IndexError, "pop from empty list");
        }
        if index < 0 {
            index += len as i64;
        }
        if index < 0 || index as usize >= len {
            return raise_exception(py, BuiltinExc::IndexError, "pop index out of range");
        }
        storage.pop(index as isize)
    })
}

pub(crate) fn molt_list_extend_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    other_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(storage) = ListStorage::admit(_py, list_bits, NameId::Extend) else {
            return MoltObject::none().bits();
        };
        if storage.native().is_some() {
            let _ = storage.extend(other_bits);
            return MoltObject::none().bits();
        }
        let list_obj = obj_from_bits(list_bits);
        if let Some(list_ptr) = list_obj.as_ptr() {
            unsafe {
                promote_specialized_list_to_list(_py, list_ptr);
                if object_type_id(list_ptr) != TYPE_ID_LIST {
                    return MoltObject::none().bits();
                }
                if list_bits == other_bits {
                    // Python 3.13 made self-extension a storage repeat, including subclasses.
                    // Read the live list here: list.__init__ may have retired items that
                    // repopulated the list before returning from clear.
                    if super::ops_sys::runtime_target_at_least(_py, 3, 13) {
                        let _ = crate::object::list_mutation::repeat(_py, list_ptr, 2);
                        return MoltObject::none().bits();
                    }
                    if !crate::object::iterable::builtin_receiver(_py, list_ptr) {
                        // Python 3.12 runs PySequence_Fast for a self alias. Keep
                        // iteration and hint effects, but append only after success.
                        let Some(sequence) = crate::object::iterable::materialize_sequence(
                            _py,
                            other_bits,
                            "argument must be iterable",
                        ) else {
                            return MoltObject::none().bits();
                        };
                        let Some(sequence_ptr) = obj_from_bits(sequence.bits()).as_ptr() else {
                            return MoltObject::none().bits();
                        };
                        if let Some(items) = crate::object::seq_access::snapshot(
                            _py,
                            sequence_ptr,
                            "list extension snapshot allocation failed",
                        ) {
                            let _ = crate::object::list_mutation::extend_from_slice(
                                _py, list_ptr, &items,
                            );
                        }
                        return MoltObject::none().bits();
                    }
                }
                let other_obj = obj_from_bits(other_bits);
                if let Some(other_ptr) = other_obj.as_ptr()
                    && crate::object::iterable::builtin_receiver(_py, other_ptr)
                {
                    let other_type = object_type_id(other_ptr);
                    if other_type == TYPE_ID_LIST || other_type == TYPE_ID_TUPLE {
                        let Some(snapshot) = crate::object::seq_access::snapshot(
                            _py,
                            other_ptr,
                            "list extension snapshot allocation failed",
                        ) else {
                            return MoltObject::none().bits();
                        };
                        let extended = crate::object::list_mutation::extend_from_slice(
                            _py, list_ptr, &snapshot,
                        );
                        if !extended {
                            return MoltObject::none().bits();
                        }
                        return MoltObject::none().bits();
                    }
                    if other_type == TYPE_ID_DICT
                        || other_type == TYPE_ID_DICT_KEYS_VIEW
                        || other_type == TYPE_ID_DICT_VALUES_VIEW
                        || other_type == TYPE_ID_DICT_ITEMS_VIEW
                    {
                        use super::ops_dict::{DictSnapshotKind, dict_snapshot};
                        let dict = if other_type == TYPE_ID_DICT {
                            other_ptr
                        } else {
                            obj_from_bits(dict_view_dict_bits(other_ptr))
                                .as_ptr()
                                .unwrap()
                        };
                        let kind = match other_type {
                            TYPE_ID_DICT_VALUES_VIEW => DictSnapshotKind::Values,
                            TYPE_ID_DICT_ITEMS_VIEW => DictSnapshotKind::Items,
                            _ => DictSnapshotKind::Keys,
                        };
                        let Some(snapshot) = dict_snapshot(_py, dict, kind) else {
                            return MoltObject::none().bits();
                        };
                        let extended = crate::object::list_mutation::extend_from_slice(
                            _py, list_ptr, &snapshot,
                        );
                        if !extended {
                            return MoltObject::none().bits();
                        }
                        return MoltObject::none().bits();
                    }
                }
                let Some(mut iter) = crate::object::iterable::OwnedIterator::new(_py, other_bits)
                else {
                    return MoltObject::none().bits();
                };
                let Some(hint) = crate::object::iterable::length_hint(_py, other_bits) else {
                    return MoltObject::none().bits();
                };
                if !crate::object::list_mutation::reserve_additional(_py, list_ptr, hint) {
                    return MoltObject::none().bits();
                }
                loop {
                    match iter.next() {
                        Ok(Some(item)) => {
                            let extended = crate::object::list_mutation::extend_from_slice(
                                _py,
                                list_ptr,
                                std::slice::from_ref(&item),
                            );
                            dec_ref_bits(_py, item);
                            if !extended {
                                return MoltObject::none().bits();
                            }
                        }
                        Ok(None) => break,
                        Err(molt_runtime_core::ErrorIndicatorSet) => {
                            return MoltObject::none().bits();
                        }
                    }
                }
                return MoltObject::none().bits();
            }
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_list_insert_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    index_bits: u64,
    val_bits: u64,
) -> u64 {
    let _ = molt_list_insert_with_projection(list_bits, index_bits, val_bits, std::ptr::null_mut());
    MoltObject::none().bits()
}

pub(crate) fn molt_list_insert_with_projection(
    list_bits: u64,
    index_bits: u64,
    val_bits: u64,
    item_ptr: *mut molt_cpython_abi::abi_types::PyObject,
) -> bool {
    crate::with_gil_entry_nopanic!(py, {
        let Some(storage) = ListStorage::admit(py, list_bits, NameId::Insert) else {
            return false;
        };
        let index = index_ssize_from_obj(py, index_bits);
        if exception_pending(py) || !storage.promote() {
            return false;
        }
        if let Some(list_ptr) = storage.managed() {
            unsafe {
                insert_at_native_index_with_projection(py, list_ptr, index, val_bits, item_ptr)
            }
        } else {
            storage.insert(index as isize, val_bits)
        }
    })
}

/// Insert an already-native signed index without boxing it into Molt's compact
/// integer representation. CPython accepts the complete Py_ssize_t domain and
/// clamps extreme values; the magnitude formulation avoids signed overflow for
/// `isize::MIN`/`i64::MIN`.
pub(crate) unsafe fn insert_at_native_index_with_projection(
    py: &PyToken<'_>,
    list_ptr: *mut u8,
    index: i64,
    val_bits: u64,
    item_ptr: *mut molt_cpython_abi::abi_types::PyObject,
) -> bool {
    if list_ptr.is_null() || unsafe { object_type_id(list_ptr) } != TYPE_ID_LIST {
        return false;
    }
    let len = unsafe { list_len(list_ptr) };
    let index = if index < 0 {
        let magnitude = index.unsigned_abs();
        if magnitude >= len as u64 {
            0
        } else {
            len - magnitude as usize
        }
    } else {
        (index as u64).min(len as u64) as usize
    };
    unsafe {
        crate::object::list_mutation::insert_with_projection(
            py, list_ptr, index, val_bits, item_ptr,
        )
    }
}

pub(crate) fn molt_list_remove_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(storage) = ListStorage::admit(py, list_bits, NameId::Remove) else {
            return MoltObject::none().bits();
        };
        if !storage.promote() {
            return MoltObject::none().bits();
        }
        let mut index = 0;
        while let Some(item) = storage.item(index) {
            let equal = unsafe { eq_bool_from_bits(py, item.bits(), val_bits) };
            drop(item);
            let Some(equal) = equal else {
                return MoltObject::none().bits();
            };
            if equal {
                let _ = storage.remove_at(index);
                return MoltObject::none().bits();
            }
            index += 1;
        }
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        raise_exception(py, BuiltinExc::ValueError, "list.remove(x): x not in list")
    })
}

pub(crate) fn molt_list_clear_attached_body(_py: &crate::PyToken<'_>, list_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(storage) = ListStorage::admit(_py, list_bits, NameId::Clear) else {
            return MoltObject::none().bits();
        };
        if storage.native().is_some() {
            let _ = storage.clear();
            return MoltObject::none().bits();
        }
        let list_obj = obj_from_bits(list_bits);
        if let Some(list_ptr) = list_obj.as_ptr() {
            unsafe {
                promote_specialized_list_to_list(_py, list_ptr);
                if object_type_id(list_ptr) == TYPE_ID_LIST {
                    if !crate::object::list_mutation::clear(_py, list_ptr) {
                        return MoltObject::none().bits();
                    }
                    return MoltObject::none().bits();
                }
            }
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_list_init_method_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    iterable_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if ListStorage::admit(_py, list_bits, NameId::DunderInit).is_none() {
            return MoltObject::none().bits();
        }
        let _ = molt_list_clear_attached_body(_py, list_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if iterable_bits == missing_bits(_py) {
            return MoltObject::none().bits();
        }
        let _ = molt_list_extend_attached_body(_py, list_bits, iterable_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_list_copy_attached_body(_py: &crate::PyToken<'_>, list_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(storage) = ListStorage::admit(_py, list_bits, NameId::Copy) else {
            return MoltObject::none().bits();
        };
        if storage.native().is_some() {
            return storage.copy();
        }
        let list_obj = obj_from_bits(list_bits);
        if let Some(list_ptr) = list_obj.as_ptr() {
            unsafe {
                if object_type_id(list_ptr) == TYPE_ID_LIST_BOOL {
                    // Copy as a new ListBoolStorage (preserves compact representation).
                    let elems = crate::object::layout::list_bool_vec_ref(list_ptr);
                    return match crate::object::builders::alloc_list_bool_from_raw_slice(
                        _py,
                        elems.as_slice(),
                    ) {
                        Ok(out_ptr) => MoltObject::from_ptr(out_ptr).bits(),
                        Err(bits) => bits,
                    };
                }
                if object_type_id(list_ptr) == TYPE_ID_LIST_INT {
                    let elems = crate::object::layout::list_int_vec_ref(list_ptr);
                    return match crate::object::builders::alloc_list_int_from_raw_slice(
                        _py,
                        elems.as_slice(),
                    ) {
                        Ok(out_ptr) => MoltObject::from_ptr(out_ptr).bits(),
                        Err(bits) => bits,
                    };
                }
                if object_type_id(list_ptr) == TYPE_ID_LIST {
                    let Some(elems) = crate::object::seq_access::snapshot(
                        _py,
                        list_ptr,
                        "list copy snapshot allocation failed",
                    ) else {
                        return MoltObject::none().bits();
                    };
                    let out_ptr = alloc_list(_py, &elems);
                    if out_ptr.is_null() {
                        return MoltObject::none().bits();
                    }
                    return MoltObject::from_ptr(out_ptr).bits();
                }
            }
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_list_reverse_attached_body(_py: &crate::PyToken<'_>, list_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let _ = reverse_in_place(py, list_bits);
        MoltObject::none().bits()
    })
}

/// `seq[lo:hi] = seq[start:stop:-1]` where the compiler proved `hi` is
/// `start + 1` (or both None) and `lo` is `stop + 1` (or both None): reverse
/// `seq[lo:hi]` in place and return True, or return False having done
/// nothing, and the caller runs the statement as written.
///
/// Each bound arrives as the base value and constant offset the compiler
/// proved it is (`n - 1` is base `n`, offset -1), or as None when its
/// `shape` bit says it is the constant None (bit 0: start, bit 1: stop). It
/// runs only when the statement provably runs no Python code: `seq` is an
/// exact list without a C view and each base is an inline int, so every bound
/// is exact int arithmetic, and each bound is `>= 0`. Then CPython's
/// normalization gives both slices one range: with `n = len(seq)`, the source
/// holds items `min(start, n - 1)` down to `min(stop, n - 1) + 1`, which is
/// `[min(stop + 1, n), min(start + 1, n))`, the target's range. A negative
/// bound counts from the end and breaks the equality, so it declines.
pub(crate) fn molt_list_reverse_slice_attached_body(
    _py: &crate::PyToken<'_>,
    seq_bits: u64,
    start_base_bits: u64,
    start_offset_bits: u64,
    stop_base_bits: u64,
    stop_offset_bits: u64,
    shape_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let shape = obj_from_bits(shape_bits).as_int().unwrap_or(-1);
        // None for a constant-None bound, Some(index) for a non-negative int.
        let bound = |base_bits: u64, offset_bits: u64, none: bool| -> Option<Option<usize>> {
            let base = obj_from_bits(base_bits);
            if none {
                return base.is_none().then_some(None);
            }
            let index = base
                .as_int()?
                .checked_add(obj_from_bits(offset_bits).as_int()?)?;
            usize::try_from(index).ok().map(Some)
        };
        let declined = MoltObject::from_bool(false).bits();
        if !(0..4).contains(&shape) {
            return declined;
        }
        let (Some(start), Some(stop)) = (
            bound(start_base_bits, start_offset_bits, shape & 1 != 0),
            bound(stop_base_bits, stop_offset_bits, shape & 2 != 0),
        ) else {
            return declined;
        };
        let Some(ptr) = list_storage_ptr(seq_bits) else {
            return declined;
        };
        unsafe {
            if !crate::object::object_is_exact_builtin_list(py, ptr)
                || (*header_from_obj_ptr(ptr)).has_flag(crate::object::HEADER_FLAG_HAS_ABI_VIEW)
            {
                return declined;
            }
            promote_specialized_list_to_list(py, ptr);
            let done = crate::object::list_mutation::reverse_range(py, ptr, |len| {
                let hi = start.map_or(len, |start| start.saturating_add(1).min(len));
                let lo = stop.map_or(0, |stop| stop.saturating_add(1).min(len));
                lo..hi.max(lo)
            });
            MoltObject::from_bool(done).bits()
        }
    })
}

pub(crate) fn reverse_in_place(py: &PyToken<'_>, list_bits: u64) -> bool {
    let Some(storage) = ListStorage::admit(py, list_bits, NameId::Reverse) else {
        return false;
    };
    if !storage.promote() {
        return false;
    }
    if let Some(ptr) = storage.managed() {
        unsafe { crate::object::list_mutation::reverse(py, ptr) }
    } else {
        storage.reverse()
    }
}

pub(crate) fn molt_list_sort_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    key_bits: u64,
    reverse_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(storage) = ListStorage::admit(py, list_bits, NameId::Sort) else {
            return MoltObject::none().bits();
        };
        let reverse = is_truthy(py, obj_from_bits(reverse_bits));
        if !exception_pending(py) {
            let _ = sort_storage(py, storage, key_bits, reverse);
        }
        MoltObject::none().bits()
    })
}

/// Explicit completion for direct C operations; an admitted prior exception
/// is independent of this sort's result. Python wrappers convert arguments
/// before entering this same mutation authority.
pub(crate) fn sort_in_place(
    _py: &PyToken<'_>,
    list_bits: u64,
    key_bits: u64,
    reverse: bool,
) -> bool {
    let Some(storage) = ListStorage::admit(_py, list_bits, NameId::Sort) else {
        return false;
    };
    sort_storage(_py, storage, key_bits, reverse)
}

fn sort_storage(
    _py: &PyToken<'_>,
    storage: ListStorage<'_, '_>,
    key_bits: u64,
    reverse: bool,
) -> bool {
    if storage.native().is_some() {
        return storage.sort(key_bits, reverse);
    }
    if let Some(list_ptr) = storage.managed() {
        unsafe {
            promote_specialized_list_to_list(_py, list_ptr);
            if object_type_id(list_ptr) != TYPE_ID_LIST {
                return false;
            }
            let use_key = !obj_from_bits(key_bits).is_none();
            let len = list_len(list_ptr);
            let mut items: Vec<SortItem> = Vec::new();
            let mut ordered_values: Vec<u64> = Vec::new();
            if items.try_reserve_exact(len).is_err()
                || ordered_values.try_reserve_exact(len).is_err()
            {
                return {
                    crate::record_memory_error_without_allocation(_py);
                    crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                };
            }
            let Some(sort_txn) = crate::object::list_mutation::ListSortTxn::begin(_py, list_ptr)
            else {
                return false;
            };
            // Keys are computed in list order while the list is published
            // empty, as CPython's `list.sort` computes them.
            for (original_index, &val_bits) in sort_txn.values().iter().enumerate() {
                let key_val_bits = if use_key {
                    let res_bits = call_callable1(_py, key_bits, val_bits);
                    if exception_pending(_py) {
                        dec_ref_bits(_py, res_bits);
                        // CPython releases the computed keys last to first.
                        for item in items.drain(..).rev() {
                            dec_ref_bits(_py, item.key_bits);
                        }
                        ordered_values.extend_from_slice(sort_txn.values());
                        sort_txn.finish(&ordered_values, 0..len);
                        return false;
                    }
                    res_bits
                } else {
                    val_bits
                };
                items.push(SortItem {
                    key_bits: key_val_bits,
                    value_bits: val_bits,
                    original_index,
                });
            }
            // A stable descending sort, as CPython makes it: reverse, sort
            // ascending, reverse back.
            if reverse {
                items.reverse();
            }
            // Run detection (3.13) and the minrun schedule (3.15) decide the
            // comparisons a sort makes.
            let runs = timsort::SortGeneration::for_minor(
                crate::object::ops_sys::runtime_target_minor(_py),
            );
            let sorted = match homogeneous_sort_keys(_py, &items) {
                SortKeys::Int => timsort::timsort(&mut items, runs, |left, right| {
                    Ok(int_key(left.key_bits) < int_key(right.key_bits))
                }),
                SortKeys::Float => timsort::timsort(&mut items, runs, |left, right| {
                    Ok(float_key(left.key_bits) < float_key(right.key_bits))
                }),
                SortKeys::Str => timsort::timsort(&mut items, runs, |left, right| {
                    Ok(exact_str_bytes(left.key_bits) < exact_str_bytes(right.key_bits))
                }),
                SortKeys::Mixed => timsort::timsort(&mut items, runs, |left, right| {
                    match rich_compare_op_bool(
                        _py,
                        obj_from_bits(left.key_bits),
                        obj_from_bits(right.key_bits),
                        CompareOp::Lt,
                    ) {
                        CompareBoolOutcome::True => Ok(true),
                        CompareBoolOutcome::False => Ok(false),
                        CompareBoolOutcome::NotComparable | CompareBoolOutcome::Error => Err(()),
                    }
                }),
            };
            if matches!(sorted, Err(timsort::TimsortError::Memory)) {
                // CPython selects merge-allocation failure before retiring
                // keys or callback-added values.
                crate::record_memory_error_without_allocation(_py);
            }
            if use_key {
                // In their sorted order, before the result is reversed back.
                for item in &items {
                    dec_ref_bits(_py, item.key_bits);
                }
            }
            let mutated = sorted.is_ok() && sort_txn.was_mutated();
            if mutated {
                // Key destruction is part of the mutation window. Select
                // this error while the original list is still detached;
                // restoration then retires added values under that error.
                let _ = raise_exception::<u64>(
                    _py,
                    BuiltinExc::ValueError,
                    "list modified during sort",
                );
            }
            if reverse {
                items.reverse();
            }
            ordered_values.extend(items.iter().map(|item| item.value_bits));
            sort_txn.finish(
                &ordered_values,
                items.iter().map(|item| item.original_index),
            );
            return sorted.is_ok() && !mutated;
        }
    }
    false
}

pub(crate) fn molt_list_add_method_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    other_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(storage) = ListStorage::admit(_py, list_bits, NameId::DunderAdd) else {
            return MoltObject::none().bits();
        };
        if storage.native().is_some() || super::list_storage::native_list(other_bits).is_some() {
            return storage.concat(other_bits);
        }
        let list_ptr = storage.managed().unwrap();
        unsafe {
            promote_specialized_list_to_list(_py, list_ptr);
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            let other_obj = obj_from_bits(other_bits);
            let Some(other_ptr) = other_obj.as_ptr() else {
                return super::ops_arith::native_slots::SequenceConcatKind::List
                    .raise(_py, list_bits, other_bits);
            };
            let other_tid = object_type_id(other_ptr);
            if other_tid == TYPE_ID_LIST_BOOL || other_tid == TYPE_ID_LIST_INT {
                promote_specialized_list_to_list(_py, other_ptr);
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
            }
            if object_type_id(other_ptr) != TYPE_ID_LIST {
                return super::ops_arith::native_slots::SequenceConcatKind::List
                    .raise(_py, list_bits, other_bits);
            }
            let Some(combined) = crate::object::seq_access::snapshot_concat(
                _py,
                list_ptr,
                other_ptr,
                "list concatenation allocation failed",
            ) else {
                return MoltObject::none().bits();
            };
            let ptr = alloc_list(_py, &combined);
            if ptr.is_null() {
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

#[derive(Clone, Copy)]
enum ListRepeatMode {
    Copy,
    InPlace,
}

fn list_repeat_method(
    py: &PyToken<'_>,
    list_bits: u64,
    count_bits: u64,
    mode: ListRepeatMode,
) -> u64 {
    let method = match mode {
        ListRepeatMode::Copy => NameId::DunderMul,
        ListRepeatMode::InPlace => NameId::DunderImul,
    };
    let Some(storage) = ListStorage::admit(py, list_bits, method) else {
        return MoltObject::none().bits();
    };
    // Explicit sequence descriptors use the repeat slot directly. Reflected
    // numeric dispatch belongs to the source operator, never this method call.
    let Some(count) = super::ops_arith::sequence_repeat_count(py, count_bits) else {
        return MoltObject::none().bits();
    };
    if storage.native().is_some() {
        return storage.repeat(count as isize, matches!(mode, ListRepeatMode::InPlace));
    }
    let list_ptr = storage.managed().unwrap();
    let result = match mode {
        ListRepeatMode::Copy => repeat_sequence(py, list_ptr, count),
        ListRepeatMode::InPlace => super::ops_arith::repeat_sequence_in_place(py, list_ptr, count),
    };
    result.unwrap_or_else(|| MoltObject::none().bits())
}

pub(crate) fn molt_list_mul_method_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    count_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        list_repeat_method(_py, list_bits, count_bits, ListRepeatMode::Copy)
    })
}

pub(crate) fn molt_list_imul_method_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    count_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        list_repeat_method(_py, list_bits, count_bits, ListRepeatMode::InPlace)
    })
}

pub(crate) extern "C" fn list_iadd_slot(__context: u64, list_bits: u64, other_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        if ListStorage::admit(py, list_bits, NameId::DunderIadd).is_none() {
            return MoltObject::none().bits();
        }
        let _ = molt_list_extend_attached_body(py, list_bits, other_bits);
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        inc_ref_bits(py, list_bits);
        list_bits
    })
}

pub(crate) extern "C" fn list_getitem_slot(__context: u64, list_bits: u64, key_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(storage) = ListStorage::admit(py, list_bits, NameId::DunderGetitem) else {
            return MoltObject::none().bits();
        };
        if storage.native().is_some() {
            return storage.getitem(key_bits);
        }
        crate::object::ops::molt_getitem_builtin_attached_body(py, list_bits, key_bits)
    })
}

pub(crate) extern "C" fn list_setitem_slot(
    __context: u64,
    list_bits: u64,
    key_bits: u64,
    value_bits: u64,
) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(storage) = ListStorage::admit(py, list_bits, NameId::DunderSetitem) else {
            return MoltObject::none().bits();
        };
        if storage.native().is_some() {
            let _ = storage.assign(key_bits, Some(value_bits));
            return MoltObject::none().bits();
        }
        let _ = crate::object::ops::molt_setitem_builtin_attached_body(
            py, list_bits, key_bits, value_bits,
        );
        MoltObject::none().bits()
    })
}

pub(crate) extern "C" fn list_delitem_slot(__context: u64, list_bits: u64, key_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(storage) = ListStorage::admit(py, list_bits, NameId::DunderDelitem) else {
            return MoltObject::none().bits();
        };
        if storage.native().is_some() {
            let _ = storage.assign(key_bits, None);
            return MoltObject::none().bits();
        }
        let _ = crate::object::ops::molt_delitem_builtin_attached_body(py, list_bits, key_bits);
        MoltObject::none().bits()
    })
}

pub(crate) extern "C" fn list_iter_slot(__context: u64, list_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        if ListStorage::admit(py, list_bits, NameId::DunderIter).is_none() {
            return MoltObject::none().bits();
        }
        crate::object::ops_iter::builtin_iter_slot(__attached_py.attached_context(), list_bits)
    })
}

pub(crate) extern "C" fn list_len_slot(__context: u64, list_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(storage) = ListStorage::admit(py, list_bits, NameId::DunderLen) else {
            return MoltObject::none().bits();
        };
        if storage.native().is_some() {
            return storage
                .len()
                .map(|len| int_bits_from_i64(py, len as i64))
                .unwrap_or_else(|| MoltObject::none().bits());
        }
        crate::object::ops_sys::molt_len_builtin_attached_body(py, list_bits)
    })
}

pub(crate) extern "C" fn list_contains_slot(__context: u64, list_bits: u64, item_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(storage) = ListStorage::admit(py, list_bits, NameId::DunderContains) else {
            return MoltObject::none().bits();
        };
        if storage.native().is_some() {
            return storage.contains(item_bits);
        }
        crate::object::ops::molt_contains_builtin_attached_body(py, list_bits, item_bits)
    })
}

pub(crate) extern "C" fn list_reversed_slot(__context: u64, list_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        if ListStorage::admit(py, list_bits, NameId::DunderReversed).is_none() {
            return MoltObject::none().bits();
        }
        crate::object::ops_iter::builtin_reversed_slot(__attached_py.attached_context(), list_bits)
    })
}

// heapq operations moved to ops_heapq.rs

pub(crate) fn molt_list_count_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(storage) = ListStorage::admit(py, list_bits, NameId::Count) else {
            return MoltObject::none().bits();
        };
        if !storage.promote() {
            return MoltObject::none().bits();
        }
        let (mut index, mut count) = (0, 0);
        while let Some(item) = storage.item(index) {
            let equal = unsafe { eq_bool_from_bits(py, item.bits(), val_bits) };
            drop(item);
            let Some(equal) = equal else {
                return MoltObject::none().bits();
            };
            count += i64::from(equal);
            index += 1;
        }
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        int_bits_from_i64(py, count)
    })
}

pub(crate) fn molt_list_index_range_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    val_bits: u64,
    start_bits: u64,
    stop_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(storage) = ListStorage::admit(_py, list_bits, NameId::Index) else {
            return MoltObject::none().bits();
        };
        let missing = missing_bits(_py);
        let err = "slice indices must be integers or have an __index__ method";
        let mut start = if start_bits == missing {
            0
        } else {
            let Some(value) =
                crate::builtins::numbers::index_ssize_clamped_from_obj(_py, start_bits, err)
            else {
                return MoltObject::none().bits();
            };
            value
        };
        let mut stop = if stop_bits == missing {
            isize::MAX
        } else {
            let Some(value) =
                crate::builtins::numbers::index_ssize_clamped_from_obj(_py, stop_bits, err)
            else {
                return MoltObject::none().bits();
            };
            value
        };
        if !storage.promote() {
            return MoltObject::none().bits();
        }
        let Some(len) = storage.len() else {
            return MoltObject::none().bits();
        };
        if start < 0 {
            start = (start + len as isize).max(0);
        }
        if stop < 0 {
            stop = (stop + len as isize).max(0);
        }
        while start < stop {
            let Some(item) = storage.item(start as usize) else {
                break;
            };
            let equal = unsafe { eq_bool_from_bits(_py, item.bits(), val_bits) };
            drop(item);
            let Some(equal) = equal else {
                return MoltObject::none().bits();
            };
            if equal {
                return int_bits_from_i64(_py, start as i64);
            }
            start += 1;
        }
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        // CPython 3.12/3.13 raise ValueError("<repr(x)> is not in
        // list") and propagate any exception x.__repr__ raises; 3.14
        // reverted to the static "list.index(x): x not in list" and
        // does not call __repr__.
        if crate::object::ops_sys::runtime_target_at_least(_py, 3, 14) {
            return raise_exception::<_>(
                _py,
                BuiltinExc::ValueError,
                "list.index(x): x not in list",
            );
        }
        let repr_bits = crate::molt_repr_from_obj_attached_body(_py, val_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let rendered = crate::object::ops_format::string_obj_to_owned(obj_from_bits(repr_bits))
            .unwrap_or_default();
        dec_ref_bits(_py, repr_bits);
        let msg = format!("{rendered} is not in list");
        raise_exception::<_>(_py, BuiltinExc::ValueError, &msg)
    })
}

pub(crate) fn molt_list_index_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let missing = missing_bits(_py);
        molt_list_index_range_attached_body(_py, list_bits, val_bits, missing, missing)
    })
}

pub(crate) fn molt_tuple_count_attached_body(
    _py: &crate::PyToken<'_>,
    tuple_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(tuple) =
            crate::object::tuple_storage::TupleStorage::admit(py, tuple_bits, NameId::Count)
        else {
            return MoltObject::none().bits();
        };
        let Some(len) = tuple.len() else {
            return MoltObject::none().bits();
        };
        let mut count = 0i64;
        for index in 0..len {
            let Some(item) = tuple.comparison_item(index) else {
                return MoltObject::none().bits();
            };
            let equal = unsafe { eq_bool_from_bits(py, item.bits(), val_bits) };
            drop(item);
            let Some(equal) = equal else {
                return MoltObject::none().bits();
            };
            count += i64::from(equal);
        }
        int_bits_from_i64(py, count)
    })
}

pub(crate) fn molt_tuple_index_attached_body(
    _py: &crate::PyToken<'_>,
    tuple_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let missing = missing_bits(_py);
        molt_tuple_index_range_attached_body(_py, tuple_bits, val_bits, missing, missing)
    })
}

pub(crate) fn molt_tuple_index_range_attached_body(
    _py: &crate::PyToken<'_>,
    tuple_bits: u64,
    val_bits: u64,
    start_bits: u64,
    stop_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(tuple) =
            crate::object::tuple_storage::TupleStorage::admit(py, tuple_bits, NameId::Index)
        else {
            return MoltObject::none().bits();
        };
        let Some(len) = tuple.len() else {
            return MoltObject::none().bits();
        };
        let missing = missing_bits(py);
        let bound = |bits, default| {
            if bits == missing {
                Some(default)
            } else {
                crate::builtins::numbers::index_ssize_clamped_from_obj(
                    py,
                    bits,
                    "slice indices must be integers or have an __index__ method",
                )
                .map(|value| {
                    let value = if value < 0 {
                        value.saturating_add(len as isize)
                    } else {
                        value
                    };
                    value.clamp(0, len as isize) as usize
                })
            }
        };
        let Some(start) = bound(start_bits, 0) else {
            return MoltObject::none().bits();
        };
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        let Some(stop) = bound(stop_bits, len) else {
            return MoltObject::none().bits();
        };
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        for index in start..stop {
            let Some(item) = tuple.comparison_item(index) else {
                return MoltObject::none().bits();
            };
            let equal = unsafe { eq_bool_from_bits(py, item.bits(), val_bits) };
            drop(item);
            let Some(equal) = equal else {
                return MoltObject::none().bits();
            };
            if equal {
                return int_bits_from_i64(py, index as i64);
            }
        }
        raise_exception(py, BuiltinExc::ValueError, "tuple.index(x): x not in tuple")
    })
}

include!("../attached_exports_generated/object/ops_list.rs");
