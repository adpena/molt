use super::*;
use crate::BuiltinExc;
use molt_codegen_abi::{DICT_MIN_SLOTS, DictKeys, TABLE_TOMBSTONE};

#[cfg(test)]
#[path = "dict_binding_tests.rs"]
mod dict_binding_tests;
#[cfg(test)]
#[path = "dict_increment_tests.rs"]
mod dict_increment_tests;

pub(crate) unsafe fn dict_structural_epoch(ptr: *mut u8) -> u64 {
    unsafe { (*dict_storage_ptr(ptr)).structure_epoch.get() }
}

pub(crate) unsafe fn dict_commit_structure(ptr: *mut u8) {
    unsafe {
        (*dict_storage_ptr(ptr)).structure_epoch.bump();
        publish_dict_view(ptr);
    }
}

unsafe fn publish_dict_view(ptr: *mut u8) {
    let header = unsafe { &*header_from_obj_ptr(ptr) };
    if header.load_synchronized_flags() & crate::object::HEADER_FLAG_HAS_ABI_VIEW != 0 {
        unsafe {
            molt_cpython_abi::bridge::GLOBAL_BRIDGE.update_dict_view(
                MoltObject::from_ptr(ptr).bits(),
                crate::builtins::containers::dict_view_state(ptr),
            )
        };
    }
}

/// The key-layout generation a callback-running probe compares.
pub(crate) unsafe fn dict_layout_epoch(ptr: *mut u8) -> u64 {
    unsafe { (*dict_storage_ptr(ptr)).layout_epoch.get() }
}

/// Replace the dictionary's storage block, mark the key layout replaced and
/// free the old block. The old block's rows must own nothing any longer.
unsafe fn dict_install_keys(ptr: *mut u8, keys: *mut DictKeys) {
    unsafe {
        let old = std::mem::replace(&mut (*dict_storage_ptr(ptr)).keys, keys);
        (*dict_storage_ptr(ptr)).layout_epoch.bump();
        publish_dict_view(ptr);
        crate::object::dict_keys::free(old);
    }
}

/// The one commit for a dictionary whose whole contents were cleared or
/// replaced: `clear()` and the C-API `PyDict_Clear`, staged publication, and
/// lifecycle and cycle clearing. It bumps the structural epoch and resets the
/// namespace binding guard state, so no path that empties or swaps a
/// namespace can leave its guard bits stale (HF-79). The layout epoch marks
/// key-layout replacement for callback-safe lookup; ordinary insertion and
/// removal advance only the structural row epoch.
pub(crate) unsafe fn dict_commit_reset(py: &PyToken<'_>, ptr: *mut u8) {
    unsafe {
        dict_commit_structure(ptr);
        (*dict_storage_ptr(ptr)).layout_epoch.bump();
        crate::builtins::binding_guards::note_namespace_reset(py, ptr);
        crate::builtins::namespace_slots::note_rebuild(py, ptr);
    }
}

/// Publish a fully prepared dictionary without changing the live dictionary's
/// identity or releasing any displaced Python value. The staged dictionary
/// receives the old contents; its caller releases that owner only after all
/// dependent class/cache metadata has committed.
///
/// # Safety
/// Both arguments are distinct live, mutable exact dictionaries. The caller
/// holds the GIL and exclusive custody of `staged`; no borrowed backing view
/// may survive this operation. All fallible preparation precedes this commit.
pub(crate) unsafe fn dict_publish_staged(py: &PyToken<'_>, live: *mut u8, staged: *mut u8) {
    unsafe {
        crate::gil_assert();
        assert_ne!(live, staged);
        assert_eq!(object_type_id(live), TYPE_ID_DICT);
        assert_eq!(object_type_id(staged), TYPE_ID_DICT);
        assert!(
            !(*header_from_obj_ptr(live)).has_flag(crate::object::HEADER_FLAG_FROZEN_DICT_STORAGE)
        );
        assert!(
            !(*header_from_obj_ptr(staged))
                .has_flag(crate::object::HEADER_FLAG_FROZEN_DICT_STORAGE)
        );
        crate::object::field_storage::debug::dictionary(
            py,
            "dict_swap_live",
            std::ptr::null_mut(),
            MoltObject::from_ptr(live).bits(),
            None,
            None,
        );
        crate::object::field_storage::debug::dictionary(
            py,
            "dict_swap_incoming",
            std::ptr::null_mut(),
            MoltObject::from_ptr(staged).bits(),
            None,
            None,
        );
        (*dict_storage_ptr(live)).lock.acquire();
        let tracked =
            crate::object::gc::gc_is_tracked(live) || crate::object::gc::gc_is_tracked(staged);
        std::mem::swap(
            &mut (*dict_storage_ptr(live)).keys,
            &mut (*dict_storage_ptr(staged)).keys,
        );
        std::mem::swap(
            &mut (*dict_storage_ptr(live)).live,
            &mut (*dict_storage_ptr(staged)).live,
        );
        std::mem::swap(
            &mut (*dict_storage_ptr(live)).usable,
            &mut (*dict_storage_ptr(staged)).usable,
        );
        std::mem::swap(
            &mut (*dict_storage_ptr(live)).kind,
            &mut (*dict_storage_ptr(staged)).kind,
        );
        let live_refs =
            (*header_from_obj_ptr(live)).has_flag(crate::object::HEADER_FLAG_CONTAINS_REFS);
        let staged_refs =
            (*header_from_obj_ptr(staged)).has_flag(crate::object::HEADER_FLAG_CONTAINS_REFS);
        for (object, has_refs) in [(live, staged_refs), (staged, live_refs)] {
            if has_refs {
                (*header_from_obj_ptr(object)).mark_contains_refs();
            } else {
                (*header_from_obj_ptr(object))
                    .fetch_and_flags(!crate::object::HEADER_FLAG_CONTAINS_REFS);
            }
            dict_commit_reset(py, object);
            if tracked {
                crate::object::gc::gc_track_dict(py, object);
            }
        }
        (*dict_storage_ptr(live)).lock.release();
    }
}

/// Detached buffers preserve their resource charge until their actual allocation
/// is freed. Small replacements and whole sparse contents share edge custody.
pub(crate) trait DetachedDictEdges {
    fn visit_edges(&self, visit: impl FnMut(u64));
}
impl<const N: usize> DetachedDictEdges for [u64; N] {
    fn visit_edges(&self, mut visit: impl FnMut(u64)) {
        for &bits in self {
            visit(bits);
        }
    }
}
impl DetachedDictEdges for crate::object::dict_keys::DetachedDictKeys {
    fn visit_edges(&self, mut visit: impl FnMut(u64)) {
        for row in self.iter().filter(|row| row.hash.is_some()) {
            visit(row.key);
            visit(row.value);
        }
    }
}

/// Detached dictionary ownership, released only after the caller has published
/// any dependent metadata. No borrow of dictionary backing survives this value.
pub(crate) struct DetachedDictReferences<'a, 'py, Storage: DetachedDictEdges = [u64; 2]> {
    py: &'a PyToken<'py>,
    bits: Storage,
}

impl<Storage: DetachedDictEdges> Drop for DetachedDictReferences<'_, '_, Storage> {
    fn drop(&mut self) {
        self.bits.visit_edges(|bits| dec_ref_bits(self.py, bits));
    }
}

impl<Storage: DetachedDictEdges> DetachedDictReferences<'_, '_, Storage> {
    /// Transfer the displaced references to the caller instead of releasing
    /// them. The dictionary was already published without them.
    pub(crate) fn into_owned_storage(self) -> Storage {
        let detached = std::mem::ManuallyDrop::new(self);
        // SAFETY: `detached` is never dropped, so `bits` moves out exactly once.
        unsafe { std::ptr::read(&detached.bits) }
    }
}

impl<'a, 'py> DetachedDictReferences<'a, 'py, crate::object::dict_keys::DetachedDictKeys> {
    /// Compact and permute already detached rows without allocating or dropping
    /// managed edges. Each swap fixes a destination, so at most N swaps occur.
    /// `rank` must assign each live key a distinct index in the compacted rows.
    pub(crate) fn into_ordered(mut self, mut rank: impl FnMut(u64) -> usize) -> Self {
        self.bits.retain_live();
        for index in 0..self.bits.len() {
            loop {
                let destination = rank(self.bits[index].key);
                if destination == index {
                    break;
                }
                assert!(destination < self.bits.len(), "retirement rank in bounds");
                assert_ne!(
                    rank(self.bits[destination].key),
                    destination,
                    "unique retirement rank"
                );
                self.bits.swap(index, destination);
            }
        }
        self
    }
}

/// Replace the value of live row `row`: a compiled store that already knows
/// its dictionary entry (a module global slot) commits without a probe.
/// The caller has admitted the dictionary as writable.
pub(crate) unsafe fn dict_replace_row<'a, 'py>(
    py: &'a PyToken<'py>,
    dict: *mut u8,
    row: usize,
    value: u64,
) -> DetachedDictReferences<'a, 'py> {
    unsafe {
        debug_assert!(dict_entries(dict)[row].hash.is_some());
        dict_commit_value_replacement(py, dict, row, value)
    }
}

/// Retain, publish and promote tracking; transfer the displaced reference to the
/// caller so destructor re-entry cannot observe a partially committed owner.
#[inline]
unsafe fn dict_commit_value_replacement<'a, 'py>(
    _py: &'a PyToken<'py>,
    ptr: *mut u8,
    value_index: usize,
    new_bits: u64,
) -> DetachedDictReferences<'a, 'py> {
    DetachedDictReferences {
        py: _py,
        bits: [
            unsafe { dict_replace_value(_py, ptr, value_index, new_bits) },
            0,
        ],
    }
}

/// The one value-replacement commit. It returns the displaced owned reference,
/// or zero when the slot already holds `new_bits`, for release only after every
/// dependent commit.
#[inline]
unsafe fn dict_replace_value(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    value_index: usize,
    new_bits: u64,
) -> u64 {
    unsafe {
        let old_bits = dict_entries(ptr)[value_index].value;
        crate::object::field_storage::debug::replacement(
            _py,
            "dict_replace_before",
            ptr,
            value_index,
            new_bits,
        );
        if old_bits == new_bits {
            return 0;
        }
        if crate::object::refcount_opt::is_heap_ref(new_bits) {
            inc_ref_bits(_py, new_bits);
            (*header_from_obj_ptr(ptr)).mark_contains_refs();
        }
        // Publish the slot and tracking state before releasing the old edge.
        dict_entries(ptr)[value_index].value = new_bits;
        crate::builtins::namespace_slots::note_replace(ptr, value_index, new_bits);
        crate::builtins::binding_guards::note_namespace_rebind(
            _py,
            ptr,
            dict_entries(ptr)[value_index].key,
        );
        crate::object::gc::gc_track_owned_references(_py, ptr, &[new_bits]);
        crate::object::field_storage::debug::replacement(
            _py,
            "dict_replace",
            ptr,
            value_index,
            new_bits,
        );
        old_bits
    }
}

#[inline]
unsafe fn dict_commit_insertion(_py: &PyToken<'_>, ptr: *mut u8, key_bits: u64, value_bits: u64) {
    unsafe {
        if crate::object::refcount_opt::is_heap_ref(key_bits)
            || crate::object::refcount_opt::is_heap_ref(value_bits)
        {
            (*header_from_obj_ptr(ptr)).mark_contains_refs();
        }
        dict_commit_structure(ptr);
        crate::object::gc::gc_track_owned_references(_py, ptr, &[key_bits, value_bits]);
    }
}

pub(crate) extern "C" fn dict_keys_method(__context: u64, self_bits: u64) -> i64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    molt_dict_keys_attached_body(__attached_py, self_bits) as i64
}

pub(crate) extern "C" fn dict_values_method(__context: u64, self_bits: u64) -> i64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    molt_dict_values_attached_body(__attached_py, self_bits) as i64
}

pub(crate) extern "C" fn dict_items_method(__context: u64, self_bits: u64) -> i64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    molt_dict_items_attached_body(__attached_py, self_bits) as i64
}

pub(crate) extern "C" fn dict_get_method(
    __context: u64,
    self_bits: u64,
    key_bits: u64,
    default_bits: u64,
) -> i64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    molt_dict_get_attached_body(__attached_py, self_bits, key_bits, default_bits) as i64
}

pub(crate) extern "C" fn dict_clear_method(__context: u64, self_bits: u64) -> i64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::object::ops_dict::molt_dict_clear_attached_body(__attached_py, self_bits) as i64
}

pub(crate) extern "C" fn dict_copy_method(__context: u64, self_bits: u64) -> i64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::object::ops_dict::molt_dict_copy_attached_body(__attached_py, self_bits) as i64
}

pub(crate) extern "C" fn dict_popitem_method(__context: u64, self_bits: u64) -> i64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::object::ops_dict::molt_dict_popitem_attached_body(__attached_py, self_bits) as i64
}

pub(crate) extern "C" fn dict_setdefault_method(
    __context: u64,
    self_bits: u64,
    key_bits: u64,
    default_bits: u64,
) -> i64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    molt_dict_setdefault_attached_body(__attached_py, self_bits, key_bits, default_bits) as i64
}

pub(crate) extern "C" fn dict_fromkeys_method(
    __context: u64,
    self_bits: u64,
    iterable_bits: u64,
    default_bits: u64,
) -> i64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, _py, {
        let class_bits = if let Some(ptr) = maybe_ptr_from_bits(self_bits) {
            unsafe {
                if object_type_id(ptr) == TYPE_ID_TYPE {
                    self_bits
                } else {
                    type_of_bits(_py, self_bits)
                }
            }
        } else {
            type_of_bits(_py, self_bits)
        };
        let builtins = builtin_classes(_py);
        if !issubclass_bits(class_bits, builtins.dict) {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "dict.fromkeys expects dict type",
            );
        }
        let dict_bits = if class_bits == builtins.dict {
            molt_dict_new_attached_body(_py, 0)
        } else {
            let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
                return MoltObject::none().bits() as i64;
            };
            unsafe { call_class_init_with_args(_py, class_ptr, &[]) }
        };
        if exception_pending(_py) {
            return MoltObject::none().bits() as i64;
        }
        let result = crate::builtins::exceptions::ExceptionValue::adopt(_py, dict_bits);
        let target = if type_of_bits(_py, dict_bits) == builtins.dict {
            DictUpdateTarget::Storage(dict_bits)
        } else {
            DictUpdateTarget::ItemAssignment(dict_bits)
        };
        if populate_dict_fromkeys(_py, target, iterable_bits, default_bits) {
            result.into_bits() as i64
        } else {
            MoltObject::none().bits() as i64
        }
    })
}

pub(crate) fn populate_dict_fromkeys(
    _py: &PyToken<'_>,
    target: DictUpdateTarget,
    iterable_bits: u64,
    default_bits: u64,
) -> bool {
    let builtins = builtin_classes(_py);
    if let DictUpdateTarget::Storage(dict_bits) = target {
        let target = obj_from_bits(dict_bits).as_ptr().unwrap();
        let source_class = type_of_bits(_py, iterable_bits);
        let modern = crate::object::ops_sys::runtime_target_at_least(_py, 3, 13);
        if (modern || unsafe { dict_len(target) } == 0)
            && ([builtins.dict, builtins.frozendict].contains(&source_class)
                || source_class == builtins.set
                || source_class == builtins.frozenset)
        {
            let source = obj_from_bits(iterable_bits).as_ptr().unwrap();
            unsafe {
                let is_dict = [builtins.dict, builtins.frozendict].contains(&source_class);
                let (length, kind) = if is_dict {
                    (dict_len(source), (*dict_storage_ptr(source)).kind)
                } else {
                    (set_len(source), DictKeyKind::General)
                };
                let Some(capacity) = checked_dict_capacity(length) else {
                    crate::record_memory_error_without_allocation(_py);
                    return false;
                };
                // 3.13+ also admits a nonempty exact dict returned by
                // subclass __new__; its live storage may not be shrunk.
                let capacity = if modern {
                    capacity.max(dict_table_slots(target))
                } else {
                    capacity
                };
                if !dict_require_writable(_py, target)
                    || !dict_resize(_py, target, capacity, kind, &mut [])
                {
                    return false;
                }
                let mut cursor = 0;
                loop {
                    let next = if is_dict {
                        dict_next_entry(source, &mut cursor)
                            .map(|row| (row.key, row.hash.unwrap().get()))
                    } else {
                        set_next_entry(source, &mut cursor)
                            .map(|row| (row.key, row.hash.unwrap().get()))
                    };
                    let Some((key, hash)) = next else {
                        break;
                    };
                    // The source can change during a destination comparison;
                    // only this current key crosses it, never a row borrow.
                    inc_ref_bits(_py, key);
                    let inserted =
                        dict_set_with_hash_in_place(_py, target, key, default_bits, hash);
                    dec_ref_bits(_py, key);
                    if !inserted {
                        return false;
                    }
                }
            }
            return true;
        }
    }
    // Generic iterables have no presize/length-hint phase. The iterator
    // retires before the partial result on every failure, as PyDict_FromKeys.
    let Some(mut iter) = crate::object::iterable::OwnedIterator::new(_py, iterable_bits) else {
        return false;
    };
    loop {
        let key = match iter.next() {
            Ok(Some(key)) => key,
            Ok(None) => break,
            Err(molt_runtime_core::ErrorIndicatorSet) => {
                return false;
            }
        };
        let inserted = unsafe { target.insert(_py, key, default_bits) };
        dec_ref_bits(_py, key);
        if !inserted {
            return false;
        }
    }
    true
}

pub(crate) extern "C" fn dict_update_method(
    __context: u64,
    self_bits: u64,
    other_bits: u64,
) -> i64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, _py, {
        if other_bits == missing_bits(_py) {
            return MoltObject::none().bits() as i64;
        }
        molt_dict_update_attached_body(_py, self_bits, other_bits) as i64
    })
}

#[must_use]
pub(crate) unsafe fn dict_update_set_via_store(
    _py: &PyToken<'_>,
    target_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> bool {
    crate::gil_assert();
    // StoreIndex returns its borrowed receiver on success and None on failure.
    let result = molt_store_index_attached_body(_py, target_bits, key_bits, val_bits);
    result != MoltObject::none().bits() && result == target_bits
}

/// Published immutable dictionary storage refuses every write.
#[inline]
unsafe fn dict_storage_frozen(dict: *mut u8) -> bool {
    unsafe { (*header_from_obj_ptr(dict)).has_flag(crate::object::HEADER_FLAG_FROZEN_DICT_STORAGE) }
}

/// Shared write admission, including callback-free dictionary publications.
pub(crate) unsafe fn dict_require_writable(py: &PyToken<'_>, dict: *mut u8) -> bool {
    unsafe {
        if dict_storage_frozen(dict) {
            let message = if object_type_id(dict) == TYPE_ID_FROZENDICT {
                "'frozendict' object does not support item assignment"
            } else {
                "class layout metadata is immutable"
            };
            raise_exception::<()>(py, BuiltinExc::TypeError, message);
            false
        } else {
            true
        }
    }
}

#[inline]
fn inline_increment_sum(current: u64, delta: u64) -> Option<u64> {
    let sum = obj_from_bits(current)
        .as_int()?
        .checked_add(obj_from_bits(delta).as_int()?)?;
    MoltObject::try_from_int(sum).map(|sum| sum.bits())
}

/// The one statement authority for `d[key] = d.get(key, 0) + delta` on a dict
/// whose `get` and item assignment are the builtins, given `key`'s hash.
///
/// An exact `str` key is probed without Python; if its row holds an inline
/// count whose sum is inline, nothing runs between probe and commit, so the row
/// takes the sum with one probe. Every other case reads, adds and assigns as
/// the statement does: a known-hash read, arithmetic that may run Python, and a
/// fresh known-hash assignment, because no dictionary view or index survives
/// Python code. The arithmetic boundary owns the mapping, key, delta and value.
pub(crate) unsafe fn dict_inc_with_hash_in_place(
    py: &PyToken<'_>,
    dict: *mut u8,
    key: u64,
    hash: u64,
    delta: u64,
) -> bool {
    unsafe {
        if !dict_require_writable(py, dict) {
            return false;
        }
        if let Some(bytes) = exact_string_bytes(py, key)
            && let ExactStringLookup::Found(entry) = dict_exact_string_lookup(py, dict, bytes, hash)
            && dict_increment_scalar_entry(py, dict, entry, delta)
        {
            return true;
        }
        let dictionary = MoltObject::from_ptr(dict).bits();
        for bits in [dictionary, key, delta] {
            inc_ref_bits(py, bits);
        }
        let result = (|| {
            let current = match dict_get_with_hash_in_place(py, dict, key, hash) {
                Ok(value) => value.unwrap_or(MoltObject::from_int(0).bits()),
                Err(()) => return false,
            };
            inc_ref_bits(py, current);
            let (sum, arithmetic_ok) = match inline_increment_sum(current, delta) {
                Some(sum) => (sum, true),
                None => {
                    let sum = molt_add_attached_body(py, current, delta);
                    (sum, !exception_pending(py))
                }
            };
            let completed = arithmetic_ok && dict_set_with_hash_in_place(py, dict, key, sum, hash);
            // __add__ returning None is a valid value, not a failure sentinel.
            dec_ref_bits(py, sum);
            dec_ref_bits(py, current);
            completed
        })();
        for bits in [delta, key, dictionary] {
            dec_ref_bits(py, bits);
        }
        result
    }
}

/// A direct update exists only for inline operands and an inline result. It
/// cannot allocate, dispatch arithmetic, or release a mortal old value.
unsafe fn dict_increment_scalar_entry(
    py: &PyToken<'_>,
    dict: *mut u8,
    entry: usize,
    delta: u64,
) -> bool {
    unsafe {
        let index = entry;
        let current = dict_entries(dict)[index].value;
        let Some(sum) = inline_increment_sum(current, delta) else {
            return false;
        };
        drop(dict_commit_value_replacement(py, dict, index, sum));
        true
    }
}

/// `d[key] = d.get(key, 0) + delta` as one fused statement, when it provably
/// runs no Python code: `d` is a writable exact dict, `key` an exact str whose
/// probe decides without Python equality, and `delta` and any value found are
/// exact ints or bools. Then the key object is the one the statement inserts
/// and the value exactly the statement's. `Ok(false)` has done nothing and the
/// caller runs the statement itself; `Err(())` has the exception pending.
pub(crate) unsafe fn dict_increment_exact_statement(
    py: &PyToken<'_>,
    dict_bits: u64,
    key_bits: u64,
    delta_bits: u64,
) -> Result<bool, ()> {
    unsafe {
        let Some(dict) = obj_from_bits(dict_bits).as_ptr() else {
            return Ok(false);
        };
        if !object_is_exact_builtin_dict(py, dict)
            || dict_storage_frozen(dict)
            || !exact_int_or_bool_bits(delta_bits)
        {
            return Ok(false);
        }
        let Some(key) = exact_string_bytes(py, key_bits) else {
            return Ok(false);
        };
        let hash = hash_string_bytes(py, key) as u64;
        match dict_exact_string_lookup(py, dict, key, hash) {
            ExactStringLookup::Found(entry) => {
                if !exact_int_or_bool_bits(dict_entries(dict)[entry].value) {
                    return Ok(false);
                }
                if dict_increment_scalar_entry(py, dict, entry, delta_bits) {
                    profile_hit_unchecked(&DICT_STR_INT_PREHASH_HIT_COUNT);
                    return Ok(true);
                }
            }
            ExactStringLookup::Absent => {}
            ExactStringLookup::Undecided => return Ok(false),
        }
        profile_hit_unchecked(&DICT_STR_INT_PREHASH_MISS_COUNT);
        if dict_inc_with_hash_in_place(py, dict, key_bits, hash, delta_bits) {
            Ok(true)
        } else {
            Err(())
        }
    }
}

/// Outcome of the callback-free exact `str` probe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExactStringLookup {
    /// The entry ordinary lookup selects.
    Found(usize),
    /// Ordinary lookup misses without calling Python.
    Absent,
    /// A same-hash key of another kind precedes any exact match: only ordinary
    /// equality, which may call Python, can decide.
    Undecided,
}

/// Borrow the bytes of an exact `str`; any other object is `None`. Hashing and
/// comparing exact `str` bytes cannot call Python.
#[inline]
pub(crate) unsafe fn exact_string_bytes<'s>(py: &PyToken<'_>, bits: u64) -> Option<&'s [u8]> {
    unsafe {
        let ptr = obj_from_bits(bits).as_ptr()?;
        let class = object_class_bits(ptr);
        if object_type_id(ptr) != TYPE_ID_STRING || (class != 0 && class != builtin_classes(py).str)
        {
            return None;
        }
        Some(std::slice::from_raw_parts(
            string_bytes(ptr),
            string_len(ptr),
        ))
    }
}

/// Allocation- and callback-free probe for an exact `str` key given by its bytes
/// and `str` hash. Whenever it decides, ordinary lookup reaches the same answer
/// without calling Python: every earlier same-hash candidate is an exact `str`.
/// A same-hash key of any other kind ends speculation, since its equality may
/// match or have side effects.
pub(crate) unsafe fn dict_exact_string_lookup(
    py: &PyToken<'_>,
    dict: *mut u8,
    token: &[u8],
    hash: u64,
) -> ExactStringLookup {
    unsafe {
        let block = dict_keys(dict);
        let slots = crate::object::dict_keys::slots(block);
        if slots == 0 {
            return ExactStringLookup::Absent;
        }
        let rows = crate::object::dict_keys::rows(block);
        let mask = slots - 1;
        let mut slot = hash as usize & mask;
        let mut perturb = hash;
        for _ in 0..probe_limit(slots) {
            let entry = crate::object::dict_keys::index(block, slot);
            if entry == 0 {
                return ExactStringLookup::Absent;
            }
            if entry != TABLE_TOMBSTONE {
                let index = entry - 1;
                if rows
                    .get(index)
                    .and_then(|row| row.hash)
                    .map(StoredHash::get)
                    == Some(hash)
                {
                    let Some(key) = rows.get(index).map(|row| row.key) else {
                        return ExactStringLookup::Undecided;
                    };
                    let Some(key) = exact_string_bytes(py, key) else {
                        return ExactStringLookup::Undecided;
                    };
                    if key.len() == token.len()
                        && (key.as_ptr() == token.as_ptr()
                            || simd_bytes_eq(key.as_ptr(), token.as_ptr(), token.len()))
                    {
                        return ExactStringLookup::Found(index);
                    }
                }
            }
            slot = next_probe_slot(slot, &mut perturb, mask);
        }
        // A table without an empty slot is corrupt; ordinary lookup reports it.
        ExactStringLookup::Undecided
    }
}

/// An exact int or bool: adding it to another runs no Python code.
#[inline]
fn exact_int_or_bool_bits(bits: u64) -> bool {
    let obj = obj_from_bits(bits);
    obj.is_int() || obj.is_bool() || bigint_ptr_from_bits(bits).is_some()
}

/// `d[word] = d.get(word, 0) + delta` for one word of a validated fused
/// split/count loop: the word's probe decides without Python equality and any
/// value it finds, like `delta`, is an exact int or bool, so nothing here runs
/// Python code. `Some(Some(key))` is the key object this call inserted (owned),
/// `Some(None)` an existing key; `None` has the exception pending.
unsafe fn dict_increment_validated_word(
    py: &PyToken<'_>,
    dict: *mut u8,
    word: &[u8],
    delta: u64,
) -> Option<Option<u64>> {
    unsafe {
        let hash = hash_string_bytes(py, word) as u64;
        if let ExactStringLookup::Found(entry) = dict_exact_string_lookup(py, dict, word, hash) {
            if dict_increment_scalar_entry(py, dict, entry, delta) {
                return Some(None);
            }
            let key = dict_entries(dict)[entry].key;
            inc_ref_bits(py, key);
            let done = dict_inc_with_hash_in_place(py, dict, key, hash, delta);
            dec_ref_bits(py, key);
            return done.then_some(None);
        }
        let key_ptr = alloc_string(py, word);
        if key_ptr.is_null() {
            return None;
        }
        let key = MoltObject::from_ptr(key_ptr).bits();
        // The exact str's hash is its bytes' hash.
        if !dict_inc_with_hash_in_place(py, dict, key, hash, delta) {
            dec_ref_bits(py, key);
            return None;
        }
        Some(Some(key))
    }
}

/// A fused split/count loop handles at most this many words: its kernel runs
/// between two of its loop's observations of pending asynchronous work, so a
/// longer line runs the ordinary loop, which observes them per word.
const SPLIT_COUNT_MAX_WORDS: usize = 1 << 12;

/// The words of `line` as `str.split(sep)` delimits them, whitespace words when
/// `sep` is `None`, in order; `None` when there are more than `limit`, found
/// without scanning past the word after the limit.
fn split_word_bounds(
    py: &PyToken<'_>,
    line: &[u8],
    sep: Option<&[u8]>,
    limit: usize,
) -> Option<Vec<(usize, usize)>> {
    let Some(sep) = sep else {
        // `limit` splits leave the rest of the line as one more part.
        let maxsplit = i64::try_from(limit).unwrap_or(i64::MAX);
        let parts = crate::builtins::strings::string_whitespace_parts(
            super::unicode_data_for_bytes(py, line),
            line,
            maxsplit,
            false,
        );
        return (parts.len() <= limit).then_some(parts);
    };
    let separators: Box<dyn Iterator<Item = usize> + '_> = if sep.len() == 1 {
        Box::new(memchr::memchr_iter(sep[0], line))
    } else {
        Box::new(memmem::find_iter(line, sep))
    };
    let mut bounds = Vec::new();
    let mut start = 0usize;
    for index in separators {
        if bounds.len() == limit {
            return None;
        }
        bounds.push((start, index));
        start = index + sep.len();
    }
    if bounds.len() == limit {
        return None;
    }
    bounds.push((start, line.len()));
    Some(bounds)
}

enum SplitIncrement {
    /// The loop ran; the loop target's final value, owned.
    Done(u64),
    /// Nothing observable happened: the loop runs itself.
    Declined,
    /// The exception is pending.
    Failed,
}

/// A fused `for word in line.split([sep]): d[word] = d.get(word, 0) + delta`.
/// It runs no Python code when `line` and `sep` are exact strs (`sep`
/// non-empty), `d` is a writable exact dict, `delta` is an exact int or bool,
/// every word's probe of `d` decides without Python equality, every value found
/// is an exact int or bool, and releasing the loop target's previous value runs
/// nothing. All of that is checked before `d` changes; the words are the ones
/// `str.split` produces. The target's final value is the last word: the dict's
/// key object when that word was inserted by its own iteration, else a new str.
unsafe fn split_dict_increment_exact(
    py: &PyToken<'_>,
    line_bits: u64,
    sep_bits: Option<u64>,
    dict_bits: u64,
    delta_bits: u64,
    target_bits: u64,
) -> SplitIncrement {
    unsafe {
        if !crate::object::ops_vec::loop_target_release_is_inert(py, target_bits) {
            return SplitIncrement::Declined;
        }
        let Some(line) = exact_string_bytes(py, line_bits) else {
            return SplitIncrement::Declined;
        };
        let sep = match sep_bits {
            None => None,
            Some(bits) => match exact_string_bytes(py, bits) {
                Some(sep) if !sep.is_empty() => Some(sep),
                _ => return SplitIncrement::Declined,
            },
        };
        let Some(dict) = obj_from_bits(dict_bits).as_ptr() else {
            return SplitIncrement::Declined;
        };
        if !object_is_exact_builtin_dict(py, dict)
            || dict_storage_frozen(dict)
            || !exact_int_or_bool_bits(delta_bits)
        {
            return SplitIncrement::Declined;
        }
        let Some(bounds) = split_word_bounds(py, line, sep, SPLIT_COUNT_MAX_WORDS) else {
            return SplitIncrement::Declined;
        };
        if bounds.is_empty() {
            return SplitIncrement::Declined;
        }
        for &(start, end) in &bounds {
            let word = &line[start..end];
            let hash = hash_string_bytes(py, word) as u64;
            match dict_exact_string_lookup(py, dict, word, hash) {
                ExactStringLookup::Found(entry) => {
                    if !exact_int_or_bool_bits(dict_entries(dict)[entry].value) {
                        return SplitIncrement::Declined;
                    }
                }
                ExactStringLookup::Absent => {}
                ExactStringLookup::Undecided => return SplitIncrement::Declined,
            }
        }
        let last_index = bounds.len() - 1;
        let mut inserted_last = None;
        for (index, &(start, end)) in bounds.iter().enumerate() {
            match dict_increment_validated_word(py, dict, &line[start..end], delta_bits) {
                Some(Some(key)) if index == last_index => inserted_last = Some(key),
                Some(Some(key)) => dec_ref_bits(py, key),
                Some(None) => {}
                None => return SplitIncrement::Failed,
            }
        }
        match inserted_last {
            Some(key) => SplitIncrement::Done(key),
            None => {
                let (start, end) = bounds[last_index];
                let word = alloc_string(py, &line[start..end]);
                if word.is_null() {
                    return SplitIncrement::Failed;
                }
                SplitIncrement::Done(MoltObject::from_ptr(word).bits())
            }
        }
    }
}

/// `(last, ok)`: `ok` when the fused loop ran and `last` is the loop target's
/// final value; otherwise the caller runs the loop.
fn split_dict_increment(
    py: &PyToken<'_>,
    line_bits: u64,
    sep_bits: Option<u64>,
    dict_bits: u64,
    delta_bits: u64,
    target_bits: u64,
) -> u64 {
    let none = MoltObject::none().bits();
    let (last, ok) = match unsafe {
        split_dict_increment_exact(py, line_bits, sep_bits, dict_bits, delta_bits, target_bits)
    } {
        SplitIncrement::Done(last) => (last, true),
        SplitIncrement::Declined => (none, false),
        SplitIncrement::Failed => return none,
    };
    let pair = alloc_tuple(py, &[last, MoltObject::from_bool(ok).bits()]);
    dec_ref_bits(py, last);
    if pair.is_null() {
        return none;
    }
    MoltObject::from_ptr(pair).bits()
}

/// `for word in line.split(): d[word] = d.get(word, 0) + delta`.
pub(crate) fn molt_string_split_ws_dict_inc_attached_body(
    _py: &crate::PyToken<'_>,
    line_bits: u64,
    dict_bits: u64,
    delta_bits: u64,
    target_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        split_dict_increment(_py, line_bits, None, dict_bits, delta_bits, target_bits)
    })
}

/// `for word in line.split(sep): d[word] = d.get(word, 0) + delta`.
pub(crate) fn molt_string_split_sep_dict_inc_attached_body(
    _py: &crate::PyToken<'_>,
    line_bits: u64,
    sep_bits: u64,
    dict_bits: u64,
    delta_bits: u64,
    target_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        split_dict_increment(
            _py,
            line_bits,
            Some(sep_bits),
            dict_bits,
            delta_bits,
            target_bits,
        )
    })
}

pub(crate) fn checked_set_table_capacity(entries: usize) -> Option<usize> {
    let mut cap = entries.checked_mul(2)?.checked_next_power_of_two()?;
    if cap < 8 {
        cap = 8;
    }
    Some(cap)
}

/// CPython's open-addressing walk (Objects/dictobject.c): the hash's high bits perturb
/// each step, so keys whose hashes share their low bits (an int hashes to itself)
/// do not pile into one run. Lookup, insertion, removal and rehash of every dict
/// and set table follow this one sequence.
const PERTURB_SHIFT: u32 = 5;

#[inline(always)]
fn next_probe_slot(slot: usize, perturb: &mut u64, mask: usize) -> usize {
    *perturb >>= PERTURB_SHIFT;
    slot.wrapping_mul(5)
        .wrapping_add(*perturb as usize)
        .wrapping_add(1)
        & mask
}

/// Steps that visit every slot of a power-of-two table: `perturb` reaches zero
/// within 13 shifts of a 64-bit hash, after which `5i + 1` cycles through all
/// slots.
#[inline(always)]
fn probe_limit(len: usize) -> usize {
    len + 13
}

/// An index table in the probe protocol (`0` empty, [`TABLE_TOMBSTONE`],
/// `row + 1`): a set's `usize` slots or a dictionary block's narrow cells.
/// Insertion and row lookup walk either through the one probe sequence.
trait IndexTable {
    fn slots(&self) -> usize;
    fn cell(&self, slot: usize) -> usize;
    fn set_cell(&mut self, slot: usize, value: usize);
}

impl IndexTable for [usize] {
    #[inline(always)]
    fn slots(&self) -> usize {
        self.len()
    }
    #[inline(always)]
    fn cell(&self, slot: usize) -> usize {
        self[slot]
    }
    #[inline(always)]
    fn set_cell(&mut self, slot: usize, value: usize) {
        self[slot] = value;
    }
}

/// A dictionary block's index cells.
struct DictIndex(*mut DictKeys);

impl IndexTable for DictIndex {
    #[inline(always)]
    fn slots(&self) -> usize {
        unsafe { crate::object::dict_keys::slots(self.0) }
    }
    #[inline(always)]
    fn cell(&self, slot: usize) -> usize {
        unsafe { crate::object::dict_keys::index(self.0, slot) }
    }
    #[inline(always)]
    fn set_cell(&mut self, slot: usize, value: usize) {
        unsafe { crate::object::dict_keys::set_index(self.0, slot, value) }
    }
}

fn admit_stored_hash(py: &PyToken<'_>, hash: u64) -> Option<StoredHash> {
    match StoredHash::new(hash) {
        Some(hash) => Some(hash),
        None => {
            if !exception_pending(py) {
                raise_exception::<()>(py, BuiltinExc::SystemError, "invalid stored hash sentinel");
            }
            None
        }
    }
}

/// Returns whether insertion consumed an empty slot rather than a tombstone.
fn install_hash_index<T: IndexTable + ?Sized>(table: &mut T, row: usize, hash: StoredHash) -> bool {
    let mask = table.slots() - 1;
    let mut slot = hash.get() as usize & mask;
    let mut perturb = hash.get();
    let mut vacant = None;
    loop {
        match table.cell(slot) {
            0 => {
                let target = vacant.unwrap_or(slot);
                table.set_cell(target, row + 1);
                return vacant.is_none();
            }
            TABLE_TOMBSTONE if vacant.is_none() => vacant = Some(slot),
            _ => {}
        }
        slot = next_probe_slot(slot, &mut perturb, mask);
    }
}

/// Dictionary key tables admit two thirds of their index slots. Compute the
/// fraction without overflowing at the largest representable power of two.
pub(crate) fn dict_usable_capacity(capacity: usize) -> usize {
    (capacity / 3) * 2 + (capacity % 3) * 2 / 3
}

fn checked_dict_capacity(entries: usize) -> Option<usize> {
    let minimum = entries.checked_mul(3)?.checked_add(1)? / 2;
    minimum.max(DICT_MIN_SLOTS).checked_next_power_of_two()
}

/// _PyDict_NewPresized bounds speculative preallocation, including huge hints.
pub(crate) fn dict_presize_capacity(entries: usize) -> Option<usize> {
    if entries <= dict_usable_capacity(DICT_MIN_SLOTS) {
        Some(0)
    } else {
        checked_dict_capacity(entries.min(dict_usable_capacity(1 << 17)))
    }
}

/// Initial literal capacity for `entries` pairs. Small literals start with
/// the table CPython's `_PyDict_FromItems` reaches on its first insert.
/// Literals above the presize cap retain ordinary table growth.
pub(crate) fn dict_literal_capacity(entries: usize) -> Option<usize> {
    if entries == 0 {
        Some(0)
    } else {
        checked_dict_capacity(entries.min(dict_usable_capacity(1 << 17)))
    }
}

fn checked_dict_growth_capacity(live: usize) -> Option<usize> {
    live.checked_mul(3)?
        .max(DICT_MIN_SLOTS)
        .checked_next_power_of_two()
}

/// Reserve every set allocation before moving any live row or changing the
/// index; a compaction moves live rows down and rebuilds the index.
unsafe fn reserve_set_rows(
    py: &PyToken<'_>,
    entries: *mut crate::object::molt_vec::MoltVec<SetEntry>,
    table: *mut crate::object::molt_vec::MoltVec<usize>,
    live: usize,
    (capacity, required): (usize, usize),
    compact: bool,
) -> bool {
    unsafe {
        let extent = (*entries).len();
        if !crate::object::backing::tracked_vec_reserve_for_len(entries, required)
            || !crate::object::backing::tracked_vec_reserve_for_len(table, capacity)
        {
            crate::record_memory_error_without_allocation(py);
            return false;
        }
        if compact {
            let mut target = 0;
            for source in 0..extent {
                let row = (&*entries)[source];
                if row.hash.is_none() {
                    continue;
                }
                (&mut *entries)[target] = row;
                target += 1;
            }
            debug_assert_eq!(target, live);
            (*entries).truncate(live);
            (*table).clear();
            (*table).resize(capacity, 0);
            for (index, row) in (*entries).iter().enumerate() {
                if let Some(hash) = row.hash {
                    install_hash_index(&mut **table, index, hash);
                }
            }
            crate::object::backing::tracked_vec_bump_mutation_epoch(entries);
        }
        true
    }
}

/// Move a dictionary's live rows, in order, into a fresh block of `slots` and
/// index them, after `gap` deleted rows; `resolved` row indices follow their
/// rows. Allocation precedes
/// every move, so a refusal leaves the dictionary unchanged. Moving rows is a
/// structural change and replaces the key layout (both epochs advance).
unsafe fn dict_rebuild(
    py: &PyToken<'_>,
    ptr: *mut u8,
    slots: usize,
    gap: usize,
    resolved: &mut [Option<usize>],
) -> bool {
    unsafe {
        assert!(resolved.len() <= DICT_STRING_BINDING_LIMIT);
        let Some(block) = crate::object::dict_keys::allocate(slots) else {
            crate::record_memory_error_without_allocation(py);
            return false;
        };
        let old = dict_keys(ptr);
        let mut index = DictIndex(block);
        for _ in 0..gap {
            crate::object::dict_keys::push_row(block, DictEntry::default());
        }
        // With a gap, the new number of one row can be the old number of a later
        // one, so the old numbers stay apart.
        let mut sources = [None; DICT_STRING_BINDING_LIMIT];
        sources[..resolved.len()].copy_from_slice(resolved);
        for (source, row) in crate::object::dict_keys::rows(old).iter().enumerate() {
            let Some(hash) = row.hash else {
                continue;
            };
            let target = crate::object::dict_keys::push_row(block, *row);
            for (resolved, &from) in resolved.iter_mut().zip(&sources) {
                if from == Some(source) {
                    *resolved = Some(target);
                }
            }
            install_hash_index(&mut index, target, hash);
        }
        debug_assert_eq!(crate::object::dict_keys::extent(block), gap + dict_len(ptr));
        // The rows' references moved with them; the old block owns nothing.
        dict_install_keys(ptr, block);
        dict_commit_structure(ptr);
        true
    }
}

/// Sets retain their existing occupied-index and tombstone compaction policy.
unsafe fn reserve_set_storage(py: &PyToken<'_>, ptr: *mut u8, added: usize) -> bool {
    unsafe {
        let storage = set_storage_ptr(ptr);
        let live = (*storage).live;
        let extent = (*(*storage).entries).len();
        let Some(next_live) = live.checked_add(added) else {
            crate::record_memory_error_without_allocation(py);
            return false;
        };
        let Some(next_fill) = (*storage).fill.checked_add(added) else {
            crate::record_memory_error_without_allocation(py);
            return false;
        };
        let load_full = match (
            next_fill.checked_mul(10),
            (*(*storage).table).len().checked_mul(7),
        ) {
            (Some(fill), Some(limit)) => fill >= limit,
            _ => {
                crate::record_memory_error_without_allocation(py);
                return false;
            }
        };
        let compact = load_full || (extent > live && extent - live >= live);
        let capacity = if compact {
            let Some(capacity) = checked_set_table_capacity(next_live) else {
                crate::record_memory_error_without_allocation(py);
                return false;
            };
            capacity
        } else {
            (*(*storage).table).len()
        };
        let Some(required) = (if compact { live } else { extent }).checked_add(added) else {
            crate::record_memory_error_without_allocation(py);
            return false;
        };
        if !reserve_set_rows(
            py,
            (*storage).entries,
            (*storage).table,
            live,
            (capacity, required),
            compact,
        ) {
            return false;
        }
        if compact {
            (*set_storage_ptr(ptr)).fill = live;
        }
        true
    }
}

unsafe fn dict_resize(
    py: &PyToken<'_>,
    ptr: *mut u8,
    capacity: usize,
    kind: DictKeyKind,
    resolved: &mut [Option<usize>],
) -> bool {
    unsafe { dict_resize_with_gap(py, ptr, capacity, 0, kind, resolved) }
}

/// [`dict_resize`] that leaves `gap` deleted rows in front of the live ones.
unsafe fn dict_resize_with_gap(
    py: &PyToken<'_>,
    ptr: *mut u8,
    capacity: usize,
    gap: usize,
    kind: DictKeyKind,
    resolved: &mut [Option<usize>],
) -> bool {
    unsafe {
        let written = gap + dict_len(ptr);
        let usable = dict_usable_capacity(capacity);
        assert!(usable >= written);
        // Reindexing replaces the key layout (the layout epoch advances).
        if !dict_rebuild(py, ptr, capacity, gap, resolved) {
            return false;
        }
        let storage = dict_storage_ptr(ptr);
        (*storage).usable = usable - written;
        // Resizing a general table never changes it back into a string table.
        if kind == DictKeyKind::General {
            (*storage).kind = kind;
        }
        // Compaction moved rows: the slot table's row indices follow them.
        crate::builtins::namespace_slots::note_rebuild(py, ptr);
        true
    }
}

/// Convert at the selected insertion phase: before lookup on 3.12, only
/// after absence on 3.13+. This is real row compaction/capacity, not history.
unsafe fn dict_prepare_key(py: &PyToken<'_>, ptr: *mut u8, key: u64) -> bool {
    unsafe {
        if (*dict_storage_ptr(ptr)).kind == DictKeyKind::General
            || exact_string_bytes(py, key).is_some()
        {
            return true;
        }
        let Some(capacity) = checked_dict_growth_capacity(dict_len(ptr)) else {
            crate::record_memory_error_without_allocation(py);
            return false;
        };
        dict_resize(py, ptr, capacity, DictKeyKind::General, &mut [])
    }
}

/// Reserve one insertion or the bounded namespace batch. A batch admits all
/// memory before publication, but chooses the capacity the same sequential
/// insertions would reach, including capacity consumed before the resize.
unsafe fn dict_reserve_entries(
    py: &PyToken<'_>,
    ptr: *mut u8,
    added: usize,
    resolved: &mut [Option<usize>],
) -> bool {
    unsafe {
        assert!(added <= DICT_STRING_BINDING_LIMIT);
        let mut usable = (*dict_storage_ptr(ptr)).usable;
        if added <= usable {
            return true;
        }
        let mut live = dict_len(ptr);
        let mut remaining = added;
        let mut capacity = 0;
        while remaining > usable {
            let Some(next_live) = live.checked_add(usable) else {
                crate::record_memory_error_without_allocation(py);
                return false;
            };
            live = next_live;
            remaining -= usable;
            let Some(next_capacity) = checked_dict_growth_capacity(live) else {
                crate::record_memory_error_without_allocation(py);
                return false;
            };
            capacity = next_capacity;
            usable = dict_usable_capacity(capacity) - live;
        }
        dict_resize(py, ptr, capacity, (*dict_storage_ptr(ptr)).kind, resolved)
    }
}

/// Direct merge performs one preflight resize instead of repeated growth.
pub(crate) unsafe fn dict_reserve_merge(
    py: &PyToken<'_>,
    target: *mut u8,
    source: *mut u8,
) -> bool {
    unsafe {
        if !dict_require_writable(py, target) {
            return false;
        }
        if dict_usable_capacity(dict_table_slots(target)) >= dict_len(source) {
            return true;
        }
        let Some(capacity) = dict_len(target)
            .checked_add(dict_len(source))
            .and_then(checked_dict_capacity)
        else {
            crate::record_memory_error_without_allocation(py);
            return false;
        };
        dict_resize(
            py,
            target,
            capacity,
            (*dict_storage_ptr(source)).kind,
            &mut [],
        )
    }
}

/// Clone the real key table, including holes and consumed append capacity.
/// The caller chooses the copy/merge admission rule; no Python callback or
/// repeated key hash/equality is performed while acquiring the new owners.
pub(crate) unsafe fn dict_clone_into_empty(
    py: &PyToken<'_>,
    source: *mut u8,
    target: *mut u8,
) -> bool {
    unsafe {
        assert_ne!(source, target);
        assert_eq!(dict_len(target), 0);
        if !dict_require_writable(py, target) {
            return false;
        }
        let slots = dict_table_slots(source);
        let block = if slots == 0 {
            crate::object::dict_keys::empty()
        } else {
            let Some(block) = crate::object::dict_keys::allocate(slots) else {
                crate::record_memory_error_without_allocation(py);
                return false;
            };
            block
        };
        // The target holds no live row, so its old block owns nothing.
        dict_install_keys(target, block);
        let source_block = dict_keys(source);
        crate::object::dict_keys::copy_index(block, source_block);
        for index in 0..crate::object::dict_keys::extent(source_block) {
            let row = crate::object::dict_keys::rows(source_block)[index];
            if row.hash.is_some() {
                inc_ref_bits(py, row.key);
                inc_ref_bits(py, row.value);
            }
            crate::object::dict_keys::push_row(block, row);
            if row.hash.is_some() {
                (*dict_storage_ptr(target)).live += 1;
                dict_commit_insertion(py, target, row.key, row.value);
            }
        }
        (*dict_storage_ptr(target)).live = dict_len(source);
        (*dict_storage_ptr(target)).usable = (*dict_storage_ptr(source)).usable;
        (*dict_storage_ptr(target)).kind = (*dict_storage_ptr(source)).kind;
        // A bulk clone inherits conservative source membership even when its
        // current entries are atomic. Mutations do not demote a dict; CPython
        // preserves that fact in PyDict_Copy and the empty-target merge path.
        // Empty construction keeps its own target-version tracking policy.
        if dict_len(source) != 0 && crate::object::gc::gc_is_tracked(source) {
            crate::object::gc::gc_track_dict(py, target);
        }
        dict_commit_reset(py, target);
        true
    }
}

#[derive(Clone, Copy)]
struct HashProbe {
    row: usize,
    slot: usize,
}

/// Pop already owns a physical row. Resolve its index using only its retained
/// hash and identity, never hashing or comparing its Python key again.
fn hash_slot_for_row<T: IndexTable + ?Sized>(
    table: &T,
    row: usize,
    hash: StoredHash,
) -> Option<usize> {
    let slots = table.slots();
    if slots == 0 {
        return None;
    }
    let mask = slots - 1;
    let mut slot = hash.get() as usize & mask;
    let mut perturb = hash.get();
    for _ in 0..probe_limit(slots) {
        match table.cell(slot) {
            0 => return None,
            found if found == row + 1 => return Some(slot),
            _ => slot = next_probe_slot(slot, &mut perturb, mask),
        }
    }
    None
}

/// The dictionary key's hashability/hash protocol, shared by ordinary reads,
/// writes and setdefault. A successful result hashes a user key exactly once.
#[inline]
pub(crate) unsafe fn dict_key_hash(py: &PyToken<'_>, key_bits: u64) -> Option<u64> {
    unsafe {
        if exact_string_bytes(py, key_bits).is_some() {
            return Some(crate::object::ops_hash::hash_string(
                py,
                obj_from_bits(key_bits).as_ptr().unwrap(),
            ) as u64);
        }
        if !ensure_hashable(py, key_bits, HashContext::DictKey) {
            return None;
        }
        let hash =
            crate::object::ops_hash::hash_bits_in_context(py, key_bits, HashContext::DictKey);
        (hash != u64::MAX).then_some(hash)
    }
}

/// Admit ordinary dictionary lookup once for reads, membership, and
/// mutation lookup phases. Exact strings use the shared callback-free
/// probe; Undecided resumes general lookup before equality has run.
/// No backing or string-byte borrow crosses a hash/equality callback.
#[inline]
pub(crate) unsafe fn dict_find_entry(
    py: &PyToken<'_>,
    dict: *mut u8,
    key_bits: u64,
) -> Result<Option<usize>, ()> {
    unsafe {
        let key = obj_from_bits(key_bits);
        if let Some(bytes) = exact_string_bytes(py, key_bits) {
            let hash = crate::object::ops_hash::hash_string(py, key.as_ptr().unwrap()) as u64;
            return dict_find_entry_with_key_bytes(py, dict, key_bits, hash, Some(bytes));
        }
        let hash = dict_key_hash(py, key_bits).ok_or(())?;
        dict_find_entry_with_key_bytes(py, dict, key_bits, hash, None)
    }
}

// ---------------------------------------------------------------------------
// SIMD-accelerated byte-level equality for string/bytes comparisons.
// For short strings (< 32 bytes), the compiler-generated memcmp is fast enough.
// For longer strings, explicit SIMD provides measurable wins especially on
// Apple Silicon where NEON is always available with no runtime detection cost.
// ---------------------------------------------------------------------------

/// SIMD byte equality: returns true if `a[..len] == b[..len]`.
/// Precondition: both pointers are valid for `len` bytes.
#[inline(always)]
pub(in crate::object) unsafe fn simd_bytes_eq(a: *const u8, b: *const u8, len: usize) -> bool {
    unsafe {
        // Tiny strings (<=8 bytes): direct comparison, no SIMD overhead.
        if len <= 8 {
            if len == 0 {
                return true;
            }
            return std::slice::from_raw_parts(a, len) == std::slice::from_raw_parts(b, len);
        }

        // Short strings (9-15 bytes): compare overlapping 8-byte windows.
        // This covers the full range without underflowing the tail pointer.
        if len < 16 {
            return simd_bytes_eq_short_u64(a, b, len);
        }

        // Short strings (16-31 bytes): use NEON/SSE2 16-byte loads instead of
        // scalar memcmp. Two overlapping 16-byte loads cover any length in
        // 16..31 without a loop, which is measurably faster for dict-key
        // comparisons where keys are typically short identifiers (< 32 bytes).
        #[cfg(target_arch = "aarch64")]
        if len < 32 {
            return simd_bytes_eq_short_neon(a, b, len);
        }
        #[cfg(target_arch = "x86_64")]
        if len < 32 {
            if std::arch::is_x86_feature_detected!("sse2") {
                return simd_bytes_eq_short_sse2(a, b, len);
            }
            return std::slice::from_raw_parts(a, len) == std::slice::from_raw_parts(b, len);
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        if len < 32 {
            return std::slice::from_raw_parts(a, len) == std::slice::from_raw_parts(b, len);
        }

        // Long strings (>= 32 bytes): full SIMD loops.
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                return simd_bytes_eq_avx2(a, b, len);
            }
            return simd_bytes_eq_sse2(a, b, len);
        }
        #[cfg(target_arch = "aarch64")]
        {
            return simd_bytes_eq_neon(a, b, len);
        }
        #[cfg(target_arch = "wasm32")]
        {
            return simd_bytes_eq_wasm32(a, b, len);
        }
        #[allow(unreachable_code)]
        {
            std::slice::from_raw_parts(a, len) == std::slice::from_raw_parts(b, len)
        }
    }
}

/// Short-string equality for 9-15 bytes: overlapping unaligned 8-byte loads.
#[inline(always)]
unsafe fn simd_bytes_eq_short_u64(a: *const u8, b: *const u8, len: usize) -> bool {
    debug_assert!((9..16).contains(&len));
    unsafe {
        let head_a = std::ptr::read_unaligned(a as *const u64);
        let head_b = std::ptr::read_unaligned(b as *const u64);
        if head_a != head_b {
            return false;
        }
        let tail_a = std::ptr::read_unaligned(a.add(len - 8) as *const u64);
        let tail_b = std::ptr::read_unaligned(b.add(len - 8) as *const u64);
        tail_a == tail_b
    }
}

/// NEON short-string equality for 16-31 bytes: two overlapping 16-byte loads.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn simd_bytes_eq_short_neon(a: *const u8, b: *const u8, len: usize) -> bool {
    use std::arch::aarch64::*;
    debug_assert!((16..32).contains(&len));
    unsafe {
        // Load from the start
        let va0 = vld1q_u8(a);
        let vb0 = vld1q_u8(b);
        let cmp0 = vceqq_u8(va0, vb0);
        // Load from (end - 16), overlapping with the first load for short strings
        let va1 = vld1q_u8(a.add(len - 16));
        let vb1 = vld1q_u8(b.add(len - 16));
        let cmp1 = vceqq_u8(va1, vb1);
        // Both loads must match: AND the comparison results and check all-0xFF
        let combined = vandq_u8(cmp0, cmp1);
        vminvq_u8(combined) == 0xFF
    }
}

/// SSE2 short-string equality for 16-31 bytes: two overlapping 16-byte loads.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn simd_bytes_eq_short_sse2(a: *const u8, b: *const u8, len: usize) -> bool {
    unsafe {
        use std::arch::x86_64::*;
        debug_assert!((16..32).contains(&len));
        // Load from the start
        let va0 = _mm_loadu_si128(a as *const __m128i);
        let vb0 = _mm_loadu_si128(b as *const __m128i);
        let cmp0 = _mm_cmpeq_epi8(va0, vb0);
        // Load from (end - 16), overlapping with the first load
        let va1 = _mm_loadu_si128(a.add(len - 16) as *const __m128i);
        let vb1 = _mm_loadu_si128(b.add(len - 16) as *const __m128i);
        let cmp1 = _mm_cmpeq_epi8(va1, vb1);
        // Both must be all-equal: AND the masks
        let mask0 = _mm_movemask_epi8(cmp0);
        let mask1 = _mm_movemask_epi8(cmp1);
        (mask0 & mask1) == 0xFFFF
    }
}

#[cfg(target_arch = "wasm32")]
#[inline]
unsafe fn simd_bytes_eq_wasm32(a: *const u8, b: *const u8, len: usize) -> bool {
    unsafe {
        use std::arch::wasm32::*;
        let mut i = 0usize;
        while i + 16 <= len {
            let va = v128_load(a.add(i) as *const v128);
            let vb = v128_load(b.add(i) as *const v128);
            let cmp = u8x16_eq(va, vb);
            if u8x16_bitmask(cmp) != 0xFFFF {
                return false;
            }
            i += 16;
        }
        std::slice::from_raw_parts(a.add(i), len - i)
            == std::slice::from_raw_parts(b.add(i), len - i)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn simd_bytes_eq_sse2(a: *const u8, b: *const u8, len: usize) -> bool {
    unsafe {
        use std::arch::x86_64::*;
        let mut i = 0usize;
        while i + 16 <= len {
            let va = _mm_loadu_si128(a.add(i) as *const __m128i);
            let vb = _mm_loadu_si128(b.add(i) as *const __m128i);
            let cmp = _mm_cmpeq_epi8(va, vb);
            if _mm_movemask_epi8(cmp) != 0xFFFF {
                return false;
            }
            i += 16;
        }
        // Tail: compare remaining bytes
        std::slice::from_raw_parts(a.add(i), len - i)
            == std::slice::from_raw_parts(b.add(i), len - i)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn simd_bytes_eq_avx2(a: *const u8, b: *const u8, len: usize) -> bool {
    unsafe {
        use std::arch::x86_64::*;
        let mut i = 0usize;
        while i + 32 <= len {
            let va = _mm256_loadu_si256(a.add(i) as *const __m256i);
            let vb = _mm256_loadu_si256(b.add(i) as *const __m256i);
            let cmp = _mm256_cmpeq_epi8(va, vb);
            if _mm256_movemask_epi8(cmp) != -1i32 {
                return false;
            }
            i += 32;
        }
        // SSE2 tail for 16-byte remainder
        if i + 16 <= len {
            let va = _mm_loadu_si128(a.add(i) as *const __m128i);
            let vb = _mm_loadu_si128(b.add(i) as *const __m128i);
            let cmp = _mm_cmpeq_epi8(va, vb);
            if _mm_movemask_epi8(cmp) != 0xFFFF {
                return false;
            }
            i += 16;
        }
        std::slice::from_raw_parts(a.add(i), len - i)
            == std::slice::from_raw_parts(b.add(i), len - i)
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn simd_bytes_eq_neon(a: *const u8, b: *const u8, len: usize) -> bool {
    unsafe {
        use std::arch::aarch64::*;
        let mut i = 0usize;
        while i + 16 <= len {
            let va = vld1q_u8(a.add(i));
            let vb = vld1q_u8(b.add(i));
            let cmp = vceqq_u8(va, vb);
            // vminvq_u8 returns 0xFF if all lanes equal, < 0xFF if any differ
            if vminvq_u8(cmp) != 0xFF {
                return false;
            }
            i += 16;
        }
        std::slice::from_raw_parts(a.add(i), len - i)
            == std::slice::from_raw_parts(b.add(i), len - i)
    }
}

unsafe fn string_bits_eq(_py: &PyToken<'_>, a_bits: u64, b_bits: u64) -> Option<bool> {
    unsafe {
        let a_obj = obj_from_bits(a_bits);
        let b_obj = obj_from_bits(b_bits);
        let a_ptr = a_obj.as_ptr()?;
        let b_ptr = b_obj.as_ptr()?;
        if object_type_id(a_ptr) != TYPE_ID_STRING || object_type_id(b_ptr) != TYPE_ID_STRING {
            return None;
        }
        if a_ptr == b_ptr {
            return Some(true);
        }
        if [a_ptr, b_ptr].into_iter().any(|ptr| {
            let class = object_class_bits(ptr);
            class != 0 && class != builtin_classes(_py).str
        }) {
            return None;
        }
        let a_len = string_len(a_ptr);
        let b_len = string_len(b_ptr);
        if a_len != b_len {
            return Some(false);
        }
        Some(simd_bytes_eq(
            string_bytes(a_ptr),
            string_bytes(b_ptr),
            a_len,
        ))
    }
}

pub(crate) unsafe fn dict_find_entry_with_hash(
    py: &PyToken<'_>,
    dict: *mut u8,
    key: u64,
    hash: u64,
) -> Result<Option<usize>, ()> {
    unsafe { dict_find_entry_with_key_bytes(py, dict, key, hash, exact_string_bytes(py, key)) }
}

#[inline]
unsafe fn dict_find_entry_with_key_bytes(
    py: &PyToken<'_>,
    dict: *mut u8,
    key: u64,
    hash: u64,
    exact_str: Option<&[u8]>,
) -> Result<Option<usize>, ()> {
    unsafe {
        if let Some(bytes) = exact_str {
            match dict_exact_string_lookup(py, dict, bytes, hash) {
                ExactStringLookup::Found(index) => return Ok(Some(index)),
                ExactStringLookup::Absent => return Ok(None),
                ExactStringLookup::Undecided => {}
            }
        }
        // The exact probe does not run equality, so the live general probe
        // still owns the first callback and any restart after it.
        dict_probe_with_hash(py, dict, key, hash).map(|probe| probe.map(|probe| probe.row))
    }
}

unsafe fn dict_probe_with_hash(
    _py: &PyToken<'_>,
    dict: *mut u8,
    key_bits: u64,
    hash: u64,
) -> Result<Option<HashProbe>, ()> {
    unsafe { dict_probe_key_with_hash(_py, dict, DictProbeKey::Object(key_bits), hash) }
}

#[derive(Clone, Copy)]
enum DictProbeKey {
    Object(u64),
    HashOnly,
}

unsafe fn dict_probe_key_with_hash(
    _py: &PyToken<'_>,
    dict: *mut u8,
    key: DictProbeKey,
    hash: u64,
) -> Result<Option<HashProbe>, ()> {
    unsafe {
        'restart: loop {
            let layout_epoch = dict_layout_epoch(dict);
            let block = dict_keys(dict);
            let table_len = crate::object::dict_keys::slots(block);
            if table_len == 0 {
                return Ok(None);
            }
            let mask = table_len - 1;
            let mut slot = hash as usize & mask;
            let mut perturb = hash;
            for _ in 0..probe_limit(table_len) {
                let entry = crate::object::dict_keys::index(block, slot);
                if entry == 0 {
                    return Ok(None);
                }
                if entry != TABLE_TOMBSTONE {
                    let index = entry - 1;
                    let found = crate::object::dict_keys::rows(block).get(index).copied();
                    let candidate = found.map(|row| row.key);
                    let candidate_hash = found.and_then(|row| row.hash).map(StoredHash::get);
                    let (Some(candidate), Some(candidate_hash)) = (candidate, candidate_hash)
                    else {
                        raise_exception::<()>(
                            _py,
                            BuiltinExc::SystemError,
                            "dictionary table references an invalid entry",
                        );
                        return Err(());
                    };
                    if candidate_hash == hash {
                        let key_bits = match key {
                            DictProbeKey::Object(bits) => bits,
                            DictProbeKey::HashOnly => {
                                return Ok(Some(HashProbe { row: index, slot }));
                            }
                        };
                        if candidate == key_bits {
                            return Ok(Some(HashProbe { row: index, slot }));
                        }
                        if let Some(equal) = string_bits_eq(_py, candidate, key_bits) {
                            if equal {
                                return Ok(Some(HashProbe { row: index, slot }));
                            }
                        } else {
                            inc_ref_bits(_py, candidate);
                            let equal = eq_bool_from_bits(_py, candidate, key_bits);
                            dec_ref_bits(_py, candidate);
                            let equal = equal.ok_or(())?;
                            // Python equality/truth/destruction may mutate this
                            // dict. CPython restarts only after key-layout or
                            // compared-key replacement. Insertion/removal elsewhere
                            // keeps this probe valid; re-acquire every borrowed view
                            // without replaying its equality callback.
                            // The block is live while the layout epoch holds:
                            // every block replacement advances it.
                            let unchanged = dict_layout_epoch(dict) == layout_epoch
                                && dict_keys(dict) == block
                                && crate::object::dict_keys::index(block, slot) == entry
                                && crate::object::dict_keys::rows(block)
                                    .get(index)
                                    .map(|row| (row.key, row.hash.map(StoredHash::get)))
                                    == Some((candidate, Some(hash)));
                            if !unchanged {
                                continue 'restart;
                            }
                            if equal {
                                return Ok(Some(HashProbe { row: index, slot }));
                            }
                        }
                    }
                }
                slot = next_probe_slot(slot, &mut perturb, mask);
            }
            raise_exception::<()>(
                _py,
                BuiltinExc::SystemError,
                "dictionary table has no empty slot",
            );
            return Err(());
        }
    }
}

/// Pointer-based cached-hash lookup for reentrant set consumers. No Vec
/// reference survives rich equality, its truth conversion, or candidate drop.
pub(crate) unsafe fn set_find_entry_in_place_with_hash(
    py: &PyToken<'_>,
    set: *mut u8,
    key: u64,
    hash: u64,
) -> Result<Option<usize>, ()> {
    unsafe { set_probe_with_hash(py, set, key, hash).map(|probe| probe.map(|probe| probe.row)) }
}

unsafe fn set_probe_with_hash(
    py: &PyToken<'_>,
    set: *mut u8,
    key: u64,
    hash: u64,
) -> Result<Option<HashProbe>, ()> {
    unsafe {
        'restart: loop {
            let epoch = crate::object::backing::tracked_vec_mutation_epoch(set_entries_ptr(set));
            let (address, length) = {
                let table = &*set_table_ptr(set);
                (table.as_ptr(), table.len())
            };
            if length == 0 {
                return Ok(None);
            }
            let mask = length - 1;
            let mut slot = hash as usize & mask;
            let mut perturb = hash;
            for _ in 0..probe_limit(length) {
                let entry = (&*set_table_ptr(set))[slot];
                if entry == 0 {
                    return Ok(None);
                }
                if entry != TABLE_TOMBSTONE {
                    let index = entry - 1;
                    let Some(
                        row @ SetEntry {
                            key: candidate,
                            hash: Some(candidate_hash),
                        },
                    ) = (&*set_entries_ptr(set)).get(index).copied()
                    else {
                        raise_exception::<()>(
                            py,
                            BuiltinExc::SystemError,
                            "set table references an invalid entry",
                        );
                        return Err(());
                    };
                    if candidate_hash.get() == hash {
                        if candidate == key {
                            return Ok(Some(HashProbe { row: index, slot }));
                        }
                        if let Some(equal) = string_bits_eq(py, candidate, key) {
                            if equal {
                                return Ok(Some(HashProbe { row: index, slot }));
                            }
                        } else {
                            inc_ref_bits(py, candidate);
                            let equal = eq_bool_from_bits(py, candidate, key);
                            dec_ref_bits(py, candidate);
                            let equal = equal.ok_or(())?;
                            let unchanged = {
                                let table = &*set_table_ptr(set);
                                crate::object::backing::tracked_vec_mutation_epoch(set_entries_ptr(
                                    set,
                                )) == epoch
                                    && table.as_ptr() == address
                                    && table.len() == length
                                    && table.get(slot).copied() == Some(entry)
                                    && (&*set_entries_ptr(set)).get(index).copied() == Some(row)
                            };
                            if !unchanged {
                                continue 'restart;
                            }
                            if equal {
                                return Ok(Some(HashProbe { row: index, slot }));
                            }
                        }
                    }
                }
                slot = next_probe_slot(slot, &mut perturb, mask);
            }
            raise_exception::<()>(py, BuiltinExc::SystemError, "set table has no empty slot");
            return Err(());
        }
    }
}

/// A lookup caller supplies an owner pointer, never a borrowed table triple.
pub(crate) unsafe fn set_find_entry(
    py: &PyToken<'_>,
    set: *mut u8,
    key: u64,
    ctx: HashContext,
) -> Result<Option<usize>, ()> {
    let _key = PinnedSetEntry::borrow(py, key, 0);
    let hash = crate::object::ops_hash::hash_bits_in_context(py, key, ctx);
    if hash == u64::MAX {
        return Err(());
    }
    unsafe { set_find_entry_in_place_with_hash(py, set, key, hash) }
}

/// Own one source element and its stored hash across reentrant operations.
pub(crate) struct PinnedSetEntry<'a, 'py> {
    py: &'a PyToken<'py>,
    bits: u64,
    hash: u64,
}

impl<'a, 'py> PinnedSetEntry<'a, 'py> {
    fn borrow(py: &'a PyToken<'py>, bits: u64, hash: u64) -> Self {
        inc_ref_bits(py, bits);
        Self { py, bits, hash }
    }
    pub(crate) fn bits(&self) -> u64 {
        self.bits
    }
    pub(crate) fn hash(&self) -> u64 {
        self.hash
    }
}

impl Drop for PinnedSetEntry<'_, '_> {
    fn drop(&mut self) {
        dec_ref_bits(self.py, self.bits);
    }
}

pub(crate) unsafe fn set_pin_next<'a, 'py>(
    py: &'a PyToken<'py>,
    set: *mut u8,
    cursor: &mut usize,
) -> Option<PinnedSetEntry<'a, 'py>> {
    let row = unsafe { set_next_entry(set, cursor)? };
    Some(PinnedSetEntry::borrow(py, row.key, row.hash?.get()))
}

pub(in crate::object) fn concat_bytes_like(
    _py: &PyToken<'_>,
    left: &[u8],
    right: &[u8],
    type_id: u32,
) -> Option<u64> {
    let total = left.len().checked_add(right.len())?;
    if type_id == TYPE_ID_BYTEARRAY {
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(left);
        out.extend_from_slice(right);
        let ptr = alloc_bytearray(_py, &out);
        if ptr.is_null() {
            return None;
        }
        return Some(MoltObject::from_ptr(ptr).bits());
    }
    // Dynamic sequence dispatch must select an admitted physical layout; no
    // arbitrary heap type ID may reach the inline storage constructor.
    let kind = match type_id {
        TYPE_ID_STRING => InlineBytesKind::String,
        TYPE_ID_BYTES => InlineBytesKind::Bytes,
        _ => return None,
    };
    let ptr = alloc_inline_bytes_with_len(_py, total, kind);
    if ptr.is_null() {
        return None;
    }
    unsafe {
        let data_ptr = crate::object::layout::InlineBytesStorage::data(ptr);
        std::ptr::copy_nonoverlapping(left.as_ptr(), data_ptr, left.len());
        std::ptr::copy_nonoverlapping(right.as_ptr(), data_ptr.add(left.len()), right.len());
    }
    Some(MoltObject::from_ptr(ptr).bits())
}

pub(in crate::object) fn fill_repeated_bytes(dst: &mut [u8], pattern: &[u8]) {
    if pattern.is_empty() {
        return;
    }
    if pattern.len() == 1 {
        dst.fill(pattern[0]);
        return;
    }
    let mut filled = pattern.len().min(dst.len());
    dst[..filled].copy_from_slice(&pattern[..filled]);
    while filled < dst.len() {
        let copy_len = std::cmp::min(filled, dst.len() - filled);
        let (head, tail) = dst.split_at_mut(filled);
        tail[..copy_len].copy_from_slice(&head[..copy_len]);
        filled += copy_len;
    }
}

#[must_use]
pub(crate) unsafe fn dict_set_in_place(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    key_bits: u64,
    val_bits: u64,
) -> bool {
    unsafe {
        dict_set_in_place_with_allocation(
            _py,
            ptr,
            key_bits,
            val_bits,
            DictAllocationFailure::Fallible,
        )
    }
}

/// A compiled literal owns fixed allocation failure even if the capped
/// presize does not cover all of its pairs. Python callback failures retain
/// their usual exception path.
#[derive(Clone, Copy)]
pub(crate) enum DictAllocationFailure {
    Fallible,
    FixedLiteral(usize),
}

impl DictAllocationFailure {
    fn admit(self, succeeded: bool) -> bool {
        if !succeeded && let Self::FixedLiteral(pairs) = self {
            crate::object::fatal_allocation_failure(crate::object::AllocationKind::Dict, pairs);
        }
        succeeded
    }
}

#[must_use]
pub(crate) unsafe fn dict_set_in_place_with_allocation(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key: u64,
    value: u64,
    allocation: DictAllocationFailure,
) -> bool {
    match unsafe { dict_set_deferred_with_allocation(py, ptr, key, value, allocation) } {
        Ok(retired) => {
            drop(retired);
            true
        }
        Err(()) => false,
    }
}

/// Publish a mapping update while retaining displaced ownership until the
/// containing namespace has committed its derived facts. Errors never mint a
/// success receipt, and ordinary setters consume this same transaction.
pub(crate) unsafe fn dict_set_deferred<'a, 'py>(
    _py: &'a PyToken<'py>,
    ptr: *mut u8,
    key_bits: u64,
    val_bits: u64,
) -> Result<DetachedDictReferences<'a, 'py>, ()> {
    unsafe {
        dict_set_deferred_with_allocation(
            _py,
            ptr,
            key_bits,
            val_bits,
            DictAllocationFailure::Fallible,
        )
    }
}

unsafe fn dict_set_deferred_with_allocation<'a, 'py>(
    _py: &'a PyToken<'py>,
    ptr: *mut u8,
    key_bits: u64,
    val_bits: u64,
    allocation: DictAllocationFailure,
) -> Result<DetachedDictReferences<'a, 'py>, ()> {
    unsafe {
        crate::gil_assert();
        if !dict_require_writable(_py, ptr) {
            return Err(());
        }
        // Fast path: inline NaN-boxed ints bypass all exception checks,
        // hashability validation, and refcounting overhead.
        let key_obj = obj_from_bits(key_bits);
        if let Some(i) = key_obj.as_int() {
            return dict_set_with_hash_deferred(
                _py,
                ptr,
                key_bits,
                val_bits,
                hash_int(i) as u64,
                allocation,
            );
        }
        let hash = dict_key_hash(_py, key_bits).ok_or(())?;
        dict_set_with_hash_deferred(_py, ptr, key_bits, val_bits, hash, allocation)
    }
}

/// Merge prehashed dictionary entries without replaying Python __hash__.
#[must_use]
pub(crate) unsafe fn dict_set_with_hash_in_place(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    key_bits: u64,
    val_bits: u64,
    hash: u64,
) -> bool {
    match unsafe {
        dict_set_with_hash_deferred(
            _py,
            ptr,
            key_bits,
            val_bits,
            hash,
            DictAllocationFailure::Fallible,
        )
    } {
        Ok(retired) => {
            drop(retired);
            true
        }
        Err(()) => false,
    }
}

unsafe fn dict_set_with_hash_deferred<'a, 'py>(
    _py: &'a PyToken<'py>,
    ptr: *mut u8,
    key_bits: u64,
    val_bits: u64,
    hash: u64,
    allocation: DictAllocationFailure,
) -> Result<DetachedDictReferences<'a, 'py>, ()> {
    let hash = admit_stored_hash(_py, hash).ok_or(())?;
    unsafe {
        if !dict_require_writable(_py, ptr) {
            return Err(());
        }
        // Exact strings never require conversion. Select the non-string
        // phase once, before equality may clear or replace the live table.
        let exact_str = exact_string_bytes(_py, key_bits);
        let convert_after_lookup =
            exact_str.is_none() && crate::object::ops_sys::runtime_target_at_least(_py, 3, 13);
        if exact_str.is_none()
            && !convert_after_lookup
            && !allocation.admit(dict_prepare_key(_py, ptr, key_bits))
        {
            return Err(());
        }
        let found = dict_find_entry_with_key_bytes(_py, ptr, key_bits, hash.get(), exact_str)?;
        if let Some(entry_idx) = found {
            let val_idx = entry_idx;
            return Ok(dict_commit_value_replacement(_py, ptr, val_idx, val_bits));
        }

        if convert_after_lookup && !allocation.admit(dict_prepare_key(_py, ptr, key_bits)) {
            return Err(());
        }
        if !allocation.admit(dict_reserve_entries(_py, ptr, 1, &mut [])) {
            return Err(());
        }
        dict_append_reserved_entry(_py, ptr, key_bits, val_bits, hash);
        Ok(DetachedDictReferences {
            py: _py,
            bits: [0; 2],
        })
    }
}

/// Return an owned existing value, or insert and return one owned default.
/// `Some` borrows the supplied default; `None` requests the optimized fresh list.
/// Hash/equality run once through the shared authorities. After their final
/// live-table result, reservation, empty-list allocation and append cannot call
/// Python, so no absent-key probe or user hash is replayed before publication.
pub(crate) unsafe fn dict_setdefault_in_place(
    py: &PyToken<'_>,
    dict: *mut u8,
    key: u64,
    default: Option<u64>,
) -> Option<u64> {
    unsafe {
        crate::gil_assert();
        // Equality can remove the very namespace edges that supplied the call
        // operands. Keep them live without holding any dictionary backing view.
        let inputs = [MoltObject::from_ptr(dict).bits(), key, default.unwrap_or(0)];
        for bits in inputs {
            inc_ref_bits(py, bits);
        }
        let result = (|| {
            let hash = dict_key_hash(py, key)?;
            dict_setdefault_with_hash_in_place(py, dict, key, default, hash)
                .map(|(value, _inserted)| value)
        })();
        for bits in inputs.into_iter().rev() {
            dec_ref_bits(py, bits);
        }
        result
    }
}

/// Return one owned value and whether this call inserted it. The caller keeps
/// dict, key and default alive across equality callbacks. After the final live
/// probe, publication cannot call Python; derived metadata may commit before
/// releasing any of the caller's owners. Existing entries are never replaced.
pub(crate) unsafe fn dict_setdefault_with_hash_in_place(
    py: &PyToken<'_>,
    dict: *mut u8,
    key: u64,
    default: Option<u64>,
    hash: u64,
) -> Option<(u64, bool)> {
    unsafe {
        let hash = admit_stored_hash(py, hash)?;
        // Frozen layout maps permit an existing-value read, but no physical
        // key-table conversion. The absent path still uses write admission.
        let exact_str = exact_string_bytes(py, key);
        let convert_after_lookup =
            exact_str.is_none() && crate::object::ops_sys::runtime_target_at_least(py, 3, 13);
        if exact_str.is_none()
            && !convert_after_lookup
            && !dict_storage_frozen(dict)
            && !dict_prepare_key(py, dict, key)
        {
            return None;
        }
        let found = dict_find_entry_with_key_bytes(py, dict, key, hash.get(), exact_str).ok()?;
        if let Some(index) = found {
            let value = dict_entries(dict)[index].value;
            inc_ref_bits(py, value);
            return Some((value, false));
        }
        if !dict_require_writable(py, dict) {
            return None;
        }
        if convert_after_lookup && !dict_prepare_key(py, dict, key) {
            return None;
        }
        if !dict_reserve_entries(py, dict, 1, &mut []) {
            return None;
        }
        let value = match default {
            Some(value) => {
                inc_ref_bits(py, value);
                value
            }
            None => {
                // Allocation records GC work for a later safepoint; it does
                // not execute Python between the absent probe and publication.
                let list = alloc_list(py, &[]);
                if list.is_null() {
                    return None;
                }
                MoltObject::from_ptr(list).bits()
            }
        };
        dict_append_reserved_entry(py, dict, key, value, hash);
        Some((value, true))
    }
}

/// All capacity was admitted before this callback-free publication.
unsafe fn dict_append_reserved_entry(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key: u64,
    value: u64,
    hash: StoredHash,
) {
    unsafe {
        let index = dict_append_reserved_row(py, ptr, key, value, hash);
        dict_commit_insertion(py, ptr, key, value);
        crate::builtins::binding_guards::note_namespace_insert(py, ptr, key);
        crate::builtins::namespace_slots::note_insert(py, ptr, index, key, hash.get());
    }
}

/// The row of one insertion into admitted capacity: the entry owns its key
/// and value, the index table names it, and the counts move. Returns its
/// row. The caller commits the insertion (structure epoch, reference flag,
/// GC tracking, namespace notes).
unsafe fn dict_append_reserved_row(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key: u64,
    value: u64,
    hash: StoredHash,
) -> usize {
    unsafe {
        inc_ref_bits(py, key);
        inc_ref_bits(py, value);
        let block = dict_keys(ptr);
        let index = crate::object::dict_keys::push_row(
            block,
            DictEntry {
                key,
                value,
                hash: Some(hash),
            },
        );
        install_hash_index(&mut DictIndex(block), index, hash);
        (*dict_storage_ptr(ptr)).usable -= 1;
        (*dict_storage_ptr(ptr)).live += 1;
        crate::object::field_storage::debug::dictionary(
            py,
            "dict_insert",
            std::ptr::null_mut(),
            MoltObject::from_ptr(ptr).bits(),
            Some(key),
            Some(value),
        );
        index
    }
}

/// Fill a fresh dict with `len` exact-string-keyed pairs in order: a literal
/// `{"k": v, ...}`, CPython's `_PyDict_FromItems` over a unicode key table.
/// A repeated key keeps its first row and takes the later value, as one
/// insertion after another does. Nothing here can call Python (exact strings
/// hash and compare without it), so the commits a published dict makes per
/// insertion run once for the batch: the reference flag and the structure
/// epoch; the GC tracking law still sees every pair, and a fresh dict binds
/// no namespace to notify.
/// Returns false with the exception set when a stored hash is refused.
///
/// # Safety
/// `ptr` is an empty, unpublished exact dict with a unicode key table whose
/// `usable` admits `len` rows, and `pair(i)` gives an exact-str key for every
/// `i < len`.
pub(crate) unsafe fn dict_fill_fresh_string_keys(
    py: &PyToken<'_>,
    ptr: *mut u8,
    len: usize,
    pair: impl Fn(usize) -> (u64, u64),
) -> bool {
    unsafe {
        debug_assert!(dict_len(ptr) == 0 && (*dict_storage_ptr(ptr)).usable >= len);
        let mut heap_refs = false;
        for index in 0..len {
            let (key, value) = pair(index);
            let Some(bytes) = exact_string_bytes(py, key) else {
                unreachable!("a fresh string-keyed fill takes exact-str keys only");
            };
            let hash =
                crate::object::ops_hash::hash_string(py, obj_from_bits(key).as_ptr().unwrap())
                    as u64;
            let Some(hash) = admit_stored_hash(py, hash) else {
                return false;
            };
            match dict_exact_string_lookup(py, ptr, bytes, hash.get()) {
                ExactStringLookup::Found(row) => {
                    drop(dict_commit_value_replacement(py, ptr, row, value));
                }
                ExactStringLookup::Absent => {
                    dict_append_reserved_row(py, ptr, key, value, hash);
                }
                ExactStringLookup::Undecided => {
                    unreachable!("a unicode key table holds exact-str keys only");
                }
            }
            heap_refs |= crate::object::refcount_opt::is_heap_ref(key)
                || crate::object::refcount_opt::is_heap_ref(value);
            // Tracking is sticky (CPython's MAINTAIN_TRACKING): a container
            // value a later repeated key replaces still tracked the dict.
            crate::object::gc::gc_track_owned_references(py, ptr, &[key, value]);
        }
        if heap_refs {
            (*header_from_obj_ptr(ptr)).mark_contains_refs();
        }
        dict_commit_structure(ptr);
        true
    }
}

/// Largest key set one string-binding transition publishes: a registry or
/// namespace binding names a key and at most a few spellings of it.
pub(crate) const DICT_STRING_BINDING_LIMIT: usize = 4;

/// Bind distinct exact `str` keys in one live dictionary as a single transition,
/// without staging a copy of the mapping.
///
/// Every fallible or Python-visible step precedes the first write. Hashing an
/// exact `str` cannot call Python. Probing may call `__eq__` of an existing
/// same-hash key of another kind before anything is written; a callback that
/// restructures the mapping restarts the probe against the live table, so its
/// effects order before this transition instead of being overwritten or
/// duplicated. Capacity reservation calls no Python and admits every allocation
/// before compaction remaps the bounded resolved indices. The binding commit
/// then neither allocates nor calls Python. A failure leaves every
/// binding, the insertion order and the structural epoch unchanged. A present
/// key keeps its key object, as item assignment does. Displaced values are
/// returned for release after the caller's dependent state has committed.
///
/// # Safety
/// The caller holds the GIL, keeps the live dictionary and every key and value
/// alive for the whole call, and holds no view of the dictionary backing.
pub(crate) unsafe fn dict_bind_string_entries<'a, 'py>(
    _py: &'a PyToken<'py>,
    dict: *mut u8,
    entries: &[(u64, u64)],
) -> Result<DetachedDictReferences<'a, 'py, [u64; DICT_STRING_BINDING_LIMIT]>, ()> {
    unsafe {
        crate::gil_assert();
        if !dict_require_writable(_py, dict) {
            return Err(());
        }
        if entries.len() > DICT_STRING_BINDING_LIMIT {
            raise_exception::<()>(
                _py,
                BuiltinExc::SystemError,
                "string binding exceeds its bound",
            );
            return Err(());
        }
        let mut hashes = [None; DICT_STRING_BINDING_LIMIT];
        for (index, &(key_bits, _)) in entries.iter().enumerate() {
            let Some(key) = exact_string_bytes(_py, key_bits) else {
                raise_exception::<()>(
                    _py,
                    BuiltinExc::SystemError,
                    "string binding keys must be str",
                );
                return Err(());
            };
            for &(earlier, _) in &entries[..index] {
                if exact_string_bytes(_py, earlier) == Some(key) {
                    raise_exception::<()>(
                        _py,
                        BuiltinExc::SystemError,
                        "string binding repeats a key",
                    );
                    return Err(());
                }
            }
            hashes[index] = Some(admit_stored_hash(_py, hash_bits(_py, key_bits)).ok_or(())?);
        }
        let mut found = [None; DICT_STRING_BINDING_LIMIT];
        loop {
            let epoch = dict_structural_epoch(dict);
            for (index, &(key_bits, _)) in entries.iter().enumerate() {
                found[index] =
                    dict_find_entry_with_hash(_py, dict, key_bits, hashes[index].unwrap().get())?;
            }
            let added = found[..entries.len()]
                .iter()
                .filter(|entry| entry.is_none())
                .count();
            if dict_structural_epoch(dict) != epoch {
                continue;
            }
            if added != 0 && !dict_reserve_entries(_py, dict, added, &mut found) {
                return Err(());
            }
            break;
        }
        let mut displaced = [0; DICT_STRING_BINDING_LIMIT];
        for (index, &(key_bits, value_bits)) in entries.iter().enumerate() {
            match found[index] {
                Some(entry) => {
                    displaced[index] = dict_replace_value(_py, dict, entry, value_bits);
                }
                None => {
                    dict_append_reserved_entry(
                        _py,
                        dict,
                        key_bits,
                        value_bits,
                        hashes[index].unwrap(),
                    );
                }
            }
        }
        Ok(DetachedDictReferences {
            py: _py,
            bits: displaced,
        })
    }
}

/// Prehashed scalar entry points retain the same lookup/equality authority:
/// an integer probe may still encounter an equal bool, float or user key.
#[inline]
#[must_use]
pub(crate) unsafe fn dict_set_inline_int_in_place(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    key_bits: u64,
    key_int: i64,
    val_bits: u64,
) -> bool {
    unsafe { dict_set_with_hash_in_place(_py, ptr, key_bits, val_bits, hash_int(key_int) as u64) }
}

#[inline]
pub(crate) unsafe fn dict_get_inline_int_in_place(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    key_bits: u64,
    key_int: i64,
) -> Result<Option<u64>, ()> {
    unsafe { dict_get_with_hash_in_place(_py, ptr, key_bits, hash_int(key_int) as u64) }
}
#[must_use]
pub(crate) unsafe fn set_add_in_place(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key: u64,
    ctx: HashContext,
) -> bool {
    let _key = PinnedSetEntry::borrow(py, key, 0);
    if !ensure_hashable(py, key, ctx) {
        return false;
    }
    let hash = crate::object::ops_hash::hash_bits_in_context(py, key, ctx);
    if hash == u64::MAX {
        return false;
    }
    unsafe { set_add_with_hash_in_place(py, ptr, key, hash) }
}

/// Trusted hash from an existing set entry: no repeat __hash__ invocation.
#[must_use]
pub(crate) unsafe fn set_add_with_hash_in_place(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    key_bits: u64,
    hash: u64,
) -> bool {
    let Some(hash) = admit_stored_hash(_py, hash) else {
        return false;
    };
    let _key = PinnedSetEntry::borrow(_py, key_bits, hash.get());
    unsafe {
        crate::gil_assert();
        match set_find_entry_in_place_with_hash(_py, ptr, key_bits, hash.get()) {
            Ok(Some(_)) => true,
            Ok(None) => set_insert_absent_with_hash(_py, ptr, key_bits, hash),
            Err(()) => false,
        }
    }
}

/// The caller has proved absence or is copying distinct stored source keys.
/// This callback-free insertion is shared by normal insertion and exact copy.
unsafe fn set_insert_absent_with_hash(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key: u64,
    hash: StoredHash,
) -> bool {
    unsafe {
        if !reserve_set_storage(py, ptr, 1) {
            return false;
        }
        inc_ref_bits(py, key);
        let entries = &mut *set_entries_ptr(ptr);
        let index = entries.len();
        entries.push(SetEntry {
            key,
            hash: Some(hash),
        });
        if install_hash_index::<[usize]>(&mut *set_table_ptr(ptr), index, hash) {
            (*set_storage_ptr(ptr)).fill += 1;
        }
        (*set_storage_ptr(ptr)).live += 1;
        crate::object::backing::tracked_vec_bump_mutation_epoch(set_entries_ptr(ptr));
        if crate::object::refcount_opt::is_heap_ref(key) {
            (*header_from_obj_ptr(ptr)).mark_contains_refs();
        }
        true
    }
}

/// Copy preserves all stored entries even if a key's equality changed since
/// insertion. Re-inserting through rich lookup would incorrectly deduplicate
/// them and invoke user equality during set.copy().
#[must_use]
pub(crate) unsafe fn set_copy_into_empty(
    py: &PyToken<'_>,
    source: *mut u8,
    target: *mut u8,
) -> bool {
    unsafe {
        assert_eq!(set_len(target), 0);
        let mut index = 0;
        while let Some(entry) = set_pin_next(py, source, &mut index) {
            if !set_insert_absent_with_hash(
                py,
                target,
                entry.bits(),
                admit_stored_hash(py, entry.hash()).expect("stored source hash"),
            ) {
                return false;
            }
        }
        true
    }
}

/// Borrow a value using a trusted supplied hash, without hashability admission
/// or a hash callback. Candidate equality and mutation restart remain owned by
/// dict_find_entry_with_hash; no borrowed backing survives its callbacks.
pub(crate) unsafe fn dict_get_with_hash_in_place(
    py: &PyToken<'_>,
    dict: *mut u8,
    key_bits: u64,
    hash: u64,
) -> Result<Option<u64>, ()> {
    unsafe {
        let index = dict_find_entry_with_hash(py, dict, key_bits, hash)?;
        Ok(index.map(|index| dict_entries(dict)[index].value))
    }
}

/// Query an i64 without allocating a boxed large integer for an absent hash.
/// The shared probe owns the negative observation. A hash candidate requires
/// the real Python integer and ordinary rich equality, after materialization
/// has completed: allocation/finalizers cannot invalidate a borrowed row.
pub(crate) unsafe fn dict_get_i64_in_place(
    py: &PyToken<'_>,
    dict: *mut u8,
    integer: i64,
) -> Result<Option<u64>, ()> {
    let hash = hash_int(integer) as u64;
    if unsafe { dict_probe_key_with_hash(py, dict, DictProbeKey::HashOnly, hash)? }.is_none() {
        return Ok(None);
    }
    let bits = crate::builtins::numbers::int_bits_from_i64(py, integer);
    let key =
        unsafe { molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), bits) };
    if exception_pending(py) {
        return Err(());
    }
    unsafe { dict_get_with_hash_in_place(py, dict, key.bits(), hash) }
}

pub(crate) unsafe fn dict_get_in_place(
    py: &PyToken<'_>,
    dict: *mut u8,
    key_bits: u64,
) -> Result<Option<u64>, ()> {
    unsafe {
        if let Some(integer) = obj_from_bits(key_bits).as_int() {
            return dict_get_inline_int_in_place(py, dict, key_bits, integer);
        }
        let index = dict_find_entry(py, dict, key_bits)?;
        Ok(index.map(|index| dict_entries(dict)[index].value))
    }
}

/// Physical metadata lookup: no allocation or Python callbacks. This
/// matches string storage under the builtin byte hash (including stored
/// subclasses) and skips other key kinds. It is not ordinary dictionary
/// equality: a user lookup must use dict_find_entry, or preserve Undecided
/// from dict_exact_string_lookup rather than treating it as absence.
pub(crate) unsafe fn dict_get_str_bytes_borrowed(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key: &[u8],
) -> Option<u64> {
    unsafe { dict_physical_string_row(py, ptr, key).map(|row| dict_entries(ptr)[row].value) }
}

/// The row of [`dict_get_str_bytes_borrowed`]'s answer: the same physical
/// probe, with no allocation or callback.
pub(crate) unsafe fn dict_physical_string_row(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key: &[u8],
) -> Option<usize> {
    unsafe {
        if object_type_id(ptr) != TYPE_ID_DICT {
            return None;
        }
        let hash = hash_string_bytes(py, key) as u64;
        let block = dict_keys(ptr);
        let slots = crate::object::dict_keys::slots(block);
        if slots == 0 {
            return None;
        }
        let mask = slots - 1;
        let mut slot = hash as usize & mask;
        let mut perturb = hash;
        for _ in 0..probe_limit(slots) {
            let index = crate::object::dict_keys::index(block, slot);
            if index == 0 {
                return None;
            }
            if index != TABLE_TOMBSTONE {
                let row = crate::object::dict_keys::rows(block)[index - 1];
                if row.hash.map(StoredHash::get) == Some(hash)
                    && let Some(key_ptr) = obj_from_bits(row.key).as_ptr()
                    && object_type_id(key_ptr) == TYPE_ID_STRING
                    && string_len(key_ptr) == key.len()
                    && simd_bytes_eq(string_bytes(key_ptr), key.as_ptr(), key.len())
                {
                    return Some(index - 1);
                }
            }
            slot = next_probe_slot(slot, &mut perturb, mask);
        }
        None
    }
}

/// [`dict_get_str_bytes_borrowed`] keyed by a string object. An exact `str`
/// key probes with its cached hash, so a hot metadata lookup does not rehash
/// the name; the probe decides only when every same-hash candidate is an
/// exact `str`. Any other string key or candidate takes the byte probe, so the
/// answer is the byte probe's answer.
pub(crate) unsafe fn dict_get_str_borrowed(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key_bits: u64,
) -> Option<u64> {
    unsafe {
        if object_type_id(ptr) != TYPE_ID_DICT {
            return None;
        }
        if let Some(bytes) = exact_string_bytes(py, key_bits) {
            let key = obj_from_bits(key_bits).as_ptr()?;
            let hash = crate::object::ops_hash::hash_string(py, key) as u64;
            match dict_exact_string_lookup(py, ptr, bytes, hash) {
                ExactStringLookup::Found(index) => return Some(dict_entries(ptr)[index].value),
                ExactStringLookup::Absent => return None,
                ExactStringLookup::Undecided => {}
            }
        }
        let key = obj_from_bits(key_bits).as_ptr()?;
        if object_type_id(key) != TYPE_ID_STRING {
            return None;
        }
        dict_get_str_bytes_borrowed(
            py,
            ptr,
            std::slice::from_raw_parts(string_bytes(key), string_len(key)),
        )
    }
}

/// Borrow the actual entry key and value after the canonical callback-safe
/// probe. No backing view is returned; callers retain values before callbacks.
pub(crate) unsafe fn dict_find_entry_kv_with_hash(
    py: &PyToken<'_>,
    dict: *mut u8,
    key_bits: u64,
    hash: u64,
) -> Result<Option<(u64, u64)>, ()> {
    unsafe {
        let index = dict_find_entry_with_hash(py, dict, key_bits, hash)?;
        Ok(index.map(|index| {
            let row = dict_entries(dict)[index];
            (row.key, row.value)
        }))
    }
}

pub(crate) unsafe fn set_del_in_place(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    key_bits: u64,
) -> Result<bool, ()> {
    let _key = PinnedSetEntry::borrow(_py, key_bits, 0);
    if !ensure_hashable(_py, key_bits, HashContext::SetElement) {
        return Err(());
    }
    let hash =
        crate::object::ops_hash::hash_bits_in_context(_py, key_bits, HashContext::SetElement);
    if hash == u64::MAX {
        return Err(());
    }
    unsafe { set_del_with_hash_in_place(_py, ptr, key_bits, hash) }
}

pub(crate) unsafe fn set_del_with_hash_in_place(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key: u64,
    hash: u64,
) -> Result<bool, ()> {
    let Some(hash) = admit_stored_hash(py, hash) else {
        return Err(());
    };
    let hash = hash.get();
    let _key = PinnedSetEntry::borrow(py, key, hash);
    unsafe {
        let Some(probe) = set_probe_with_hash(py, ptr, key, hash)? else {
            return Ok(false);
        };
        let key = set_remove_row(ptr, probe);
        dec_ref_bits(py, key);
        Ok(true)
    }
}

unsafe fn set_remove_row(ptr: *mut u8, probe: HashProbe) -> u64 {
    unsafe {
        let entries = &mut *set_entries_ptr(ptr);
        let table = &mut *set_table_ptr(ptr);
        let row = std::mem::take(&mut entries[probe.row]);
        table[probe.slot] = TABLE_TOMBSTONE;
        (*set_storage_ptr(ptr)).live -= 1;
        crate::object::backing::tracked_vec_bump_mutation_epoch(set_entries_ptr(ptr));
        if set_len(ptr) == 0 {
            (*header_from_obj_ptr(ptr)).fetch_and_flags(!crate::object::HEADER_FLAG_CONTAINS_REFS);
        }
        row.key
    }
}

pub(crate) unsafe fn set_pop_owned(ptr: *mut u8) -> Option<u64> {
    unsafe {
        while (&*set_entries_ptr(ptr))
            .last()
            .is_some_and(|row| row.hash.is_none())
        {
            (*set_entries_ptr(ptr)).pop();
        }
        let row = (&*set_entries_ptr(ptr)).len().checked_sub(1)?;
        let hash = (&*set_entries_ptr(ptr))[row].hash?;
        let slot = hash_slot_for_row::<[usize]>(&*set_table_ptr(ptr), row, hash)?;
        let key = set_remove_row(ptr, HashProbe { row, slot });
        while (&*set_entries_ptr(ptr))
            .last()
            .is_some_and(|row| row.hash.is_none())
        {
            (*set_entries_ptr(ptr)).pop();
        }
        Some(key)
    }
}

/// Publish a completely owned replacement before releasing old references.
/// The destination and staging set keep their backing-cell identities.
pub(crate) unsafe fn set_publish_staged(_py: &PyToken<'_>, live: *mut u8, staged: *mut u8) {
    unsafe {
        crate::gil_assert();
        assert_ne!(live, staged);
        assert_eq!(object_type_id(live), TYPE_ID_SET);
        assert_eq!(object_type_id(staged), TYPE_ID_SET);
        let order = set_entries_ptr(live);
        let table = set_table_ptr(live);
        let _order_lock = crate::object::backing::tracked_vec_mutation_lock(order);
        let _table_lock = crate::object::backing::tracked_vec_mutation_lock(table);
        crate::object::backing::tracked_vec_swap_contents(order, set_entries_ptr(staged));
        std::mem::swap(
            &mut (*set_storage_ptr(live)).live,
            &mut (*set_storage_ptr(staged)).live,
        );
        std::mem::swap(
            &mut (*set_storage_ptr(live)).fill,
            &mut (*set_storage_ptr(staged)).fill,
        );
        crate::object::backing::tracked_vec_bump_mutation_epoch(order);
        crate::object::backing::tracked_vec_bump_mutation_epoch(set_entries_ptr(staged));
        crate::object::backing::tracked_vec_swap_contents(table, set_table_ptr(staged));
        let live_refs =
            (*header_from_obj_ptr(live)).has_flag(crate::object::HEADER_FLAG_CONTAINS_REFS);
        let staged_refs =
            (*header_from_obj_ptr(staged)).has_flag(crate::object::HEADER_FLAG_CONTAINS_REFS);
        for (ptr, refs) in [(live, staged_refs), (staged, live_refs)] {
            if refs {
                (*header_from_obj_ptr(ptr)).mark_contains_refs();
            } else {
                (*header_from_obj_ptr(ptr))
                    .fetch_and_flags(!crate::object::HEADER_FLAG_CONTAINS_REFS);
            }
        }
    }
}

pub(crate) unsafe fn set_clear_in_place(py: &PyToken<'_>, set: *mut u8) {
    unsafe {
        let rows = crate::object::backing::tracked_vec_take_contents(set_entries_ptr(set));
        (*set_table_ptr(set)).clear();
        (*set_storage_ptr(set)).live = 0;
        (*set_storage_ptr(set)).fill = 0;
        crate::object::backing::tracked_vec_bump_mutation_epoch(set_entries_ptr(set));
        (*header_from_obj_ptr(set)).fetch_and_flags(!crate::object::HEADER_FLAG_CONTAINS_REFS);
        for row in rows.iter().filter(|row| row.hash.is_some()) {
            dec_ref_bits(py, row.key);
        }
    }
}

pub(crate) unsafe fn dict_del_in_place(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key_bits: u64,
) -> Result<bool, ()> {
    Ok(unsafe { dict_del_deferred(py, ptr, key_bits) }?.is_some())
}

pub(crate) unsafe fn dict_del_deferred<'a, 'py>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
    key_bits: u64,
) -> Result<Option<DetachedDictReferences<'a, 'py>>, ()> {
    unsafe { dict_del_if_value_deferred(py, ptr, key_bits, None) }
}

/// Resolve ordinary Python key equality once, then compare the final admitted
/// row's value before detaching it without another callback. Rollback must not
/// erase a value replaced by hashing or equality during that resolution.
pub(crate) unsafe fn dict_del_if_value_deferred<'a, 'py>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
    key_bits: u64,
    expected: Option<u64>,
) -> Result<Option<DetachedDictReferences<'a, 'py>>, ()> {
    unsafe { dict_delete_deferred(py, ptr, key_bits, None, expected) }
}

/// The supplied hash belongs to the caller's retained actual dictionary entry.
/// Only lookup changes: mutation, restart, epochs and deferred release stay here.
pub(crate) unsafe fn dict_del_with_hash_deferred<'a, 'py>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
    key_bits: u64,
    hash: u64,
) -> Result<Option<DetachedDictReferences<'a, 'py>>, ()> {
    let hash = admit_stored_hash(py, hash).ok_or(())?;
    unsafe { dict_delete_deferred(py, ptr, key_bits, Some(hash.get()), None) }
}

/// Remove an exact retained entry without hashing, equality or decref. This
/// is identity retirement, not Python key lookup. The supplied hash is the
/// entry's admitted stored hash; callers commit derived metadata before drop.
pub(crate) unsafe fn dict_remove_identity_with_hash_deferred<'a, 'py>(
    py: &'a PyToken<'py>,
    dict: *mut u8,
    key: u64,
    hash: u64,
) -> Option<DetachedDictReferences<'a, 'py>> {
    unsafe {
        assert!(!dict_storage_frozen(dict));
        let block = dict_keys(dict);
        let len = crate::object::dict_keys::slots(block);
        if len == 0 {
            return None;
        }
        let mut slot = hash as usize & (len - 1);
        let mut perturb = hash;
        for _ in 0..probe_limit(len) {
            let entry = crate::object::dict_keys::index(block, slot);
            if entry == 0 {
                return None;
            }
            if entry != TABLE_TOMBSTONE {
                let row = crate::object::dict_keys::rows(block)[entry - 1];
                if row.key == key && row.hash.map(StoredHash::get) == Some(hash) {
                    return Some(dict_remove_row(
                        py,
                        dict,
                        HashProbe {
                            row: entry - 1,
                            slot,
                        },
                    ));
                }
            }
            slot = next_probe_slot(slot, &mut perturb, len - 1);
        }
        None
    }
}

/// Hash and equality may reenter the dictionary. Test the value from the
/// final probe, then retire the row before dropping either detached edge.
pub(crate) unsafe fn dict_remove_dead_weakref(py: &PyToken<'_>, ptr: *mut u8, key: u64) {
    unsafe {
        let Ok(Some(probe)) = dict_writable_row(py, ptr, key, None, None) else {
            return;
        };
        let value = dict_entries(ptr)[probe.row].value;
        let Some(weak) = obj_from_bits(value)
            .as_ptr()
            .filter(|weak| object_type_id(*weak) == crate::TYPE_ID_WEAKREF)
        else {
            return raise_exception::<()>(py, BuiltinExc::TypeError, "not a weakref");
        };
        if crate::object::weakref::weakref_is_dead(py, weak) {
            drop(dict_remove_row(py, ptr, probe));
        }
    }
}

unsafe fn dict_delete_deferred<'a, 'py>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
    key: u64,
    hash: Option<u64>,
    expected: Option<u64>,
) -> Result<Option<DetachedDictReferences<'a, 'py>>, ()> {
    unsafe {
        Ok(dict_writable_row(py, ptr, key, hash, expected)?
            .map(|probe| dict_remove_row(py, ptr, probe)))
    }
}

/// The owning interpreter serializes this probe and the following commit.
/// Hash and equality can re-enter before the probe returns. No callback or
/// allocation separates the final identity check from the row mutation.
unsafe fn dict_writable_row(
    py: &PyToken<'_>,
    ptr: *mut u8,
    key: u64,
    hash: Option<u64>,
    expected: Option<u64>,
) -> Result<Option<HashProbe>, ()> {
    unsafe {
        if !dict_require_writable(py, ptr) {
            return Err(());
        }
        let hash = match hash {
            Some(hash) => hash,
            None => dict_key_hash(py, key).ok_or(())?,
        };
        Ok(dict_probe_with_hash(py, ptr, key, hash)?
            .filter(|probe| expected.is_none_or(|bits| dict_entries(ptr)[probe.row].value == bits)))
    }
}

pub(crate) unsafe fn dict_replace_if_same<'a, 'py>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
    key: u64,
    expected: u64,
    replacement: u64,
) -> Result<Option<DetachedDictReferences<'a, 'py>>, ()> {
    unsafe {
        Ok(dict_writable_row(py, ptr, key, None, Some(expected))?
            .map(|probe| dict_replace_row(py, ptr, probe.row, replacement)))
    }
}

unsafe fn dict_remove_row<'a, 'py>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
    probe: HashProbe,
) -> DetachedDictReferences<'a, 'py> {
    unsafe {
        let block = dict_keys(ptr);
        let row = std::mem::take(&mut crate::object::dict_keys::rows(block)[probe.row]);
        crate::object::dict_keys::set_index(block, probe.slot, TABLE_TOMBSTONE);
        (*dict_storage_ptr(ptr)).live -= 1;
        dict_commit_structure(ptr);
        crate::builtins::binding_guards::note_namespace_rebind(py, ptr, row.key);
        crate::builtins::namespace_slots::note_remove(ptr, probe.row);
        if dict_len(ptr) == 0 {
            (*header_from_obj_ptr(ptr)).fetch_and_flags(!crate::object::HEADER_FLAG_CONTAINS_REFS);
        }
        DetachedDictReferences {
            py,
            bits: [row.key, row.value],
        }
    }
}

/// The first live row at or after `from`.
pub(crate) unsafe fn dict_first_row(ptr: *mut u8, from: usize) -> Option<usize> {
    if unsafe { dict_len(ptr) } == 0 {
        return None;
    }
    let rows = unsafe { crate::object::dict_keys::rows(dict_keys(ptr)) };
    (from..rows.len()).find(|&row| rows[row].hash.is_some())
}

/// The last live row before `end`.
pub(crate) unsafe fn dict_last_row(ptr: *mut u8, end: usize) -> Option<usize> {
    if unsafe { dict_len(ptr) } == 0 {
        return None;
    }
    let rows = unsafe { crate::object::dict_keys::rows(dict_keys(ptr)) };
    rows[..end.min(rows.len())]
        .iter()
        .rposition(|row| row.hash.is_some())
}

/// Remove live row `row` and drop the deleted rows that then end the order, so
/// that no later search for the last row reads them again. Each dropped row was
/// read once. An open plain iterator can see where a new row goes after a
/// removal, so only a type that owns its order may use this.
pub(crate) unsafe fn dict_remove_at<'a, 'py>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
    row: usize,
) -> Option<DetachedDictReferences<'a, 'py>> {
    unsafe {
        let removed = dict_remove_live_row(py, ptr, row)?;
        // An empty dictionary keeps its extent at `row`: a caller can hold the
        // fact that every row before `row` is deleted.
        let extent = dict_last_row(ptr, usize::MAX).map_or(row, |last| last + 1);
        crate::object::dict_keys::truncate(dict_keys(ptr), extent);
        Some(removed)
    }
}

/// Remove live row `row`. The caller prepares its result first.
unsafe fn dict_remove_live_row<'a, 'py>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
    row: usize,
) -> Option<DetachedDictReferences<'a, 'py>> {
    unsafe {
        let block = dict_keys(ptr);
        let hash = crate::object::dict_keys::rows(block).get(row)?.hash?;
        let slot = hash_slot_for_row(&DictIndex(block), row, hash)?;
        Some(dict_remove_row(py, ptr, HashProbe { row, slot }))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DictEnd {
    First,
    Last,
}

/// Move live row `row` to one end of the dictionary's order and return its new
/// row. `first` is the first live row. The entry keeps its references and its
/// index cell, so no Python code runs. A row that is already at that end stays,
/// and nothing changes. None means that memory ran out.
///
/// A move to the end consumes one row of append capacity, as an insertion does.
/// A move to the front writes the deleted row before the first live one; when
/// there is none, a rebuild leaves room for half as many moves as live rows.
/// Both cost O(1) rows for each move, amortized.
pub(crate) unsafe fn dict_move_row(
    py: &PyToken<'_>,
    ptr: *mut u8,
    row: usize,
    first: usize,
    end: DictEnd,
) -> Option<usize> {
    unsafe {
        let mut moved = [Some(row)];
        let target = match end {
            DictEnd::Last => {
                if dict_last_row(ptr, usize::MAX) == Some(row) {
                    // Only deleted rows follow it. Drop them, so that the next
                    // search does not read them again.
                    crate::object::dict_keys::truncate(dict_keys(ptr), row + 1);
                    return Some(row);
                }
                if !dict_reserve_entries(py, ptr, 1, &mut moved) {
                    return None;
                }
                crate::object::dict_keys::extent(dict_keys(ptr))
            }
            DictEnd::First if row == first => return Some(row),
            DictEnd::First => {
                if first > 0 {
                    first - 1
                } else {
                    let gap = dict_len(ptr) / 2 + 1;
                    let Some(capacity) = dict_len(ptr)
                        .checked_add(gap)
                        .and_then(checked_dict_growth_capacity)
                    else {
                        crate::record_memory_error_without_allocation(py);
                        return None;
                    };
                    let kind = (*dict_storage_ptr(ptr)).kind;
                    if !dict_resize_with_gap(py, ptr, capacity, gap, kind, &mut moved) {
                        return None;
                    }
                    gap - 1
                }
            }
        };
        let row = moved[0].expect("a live row survives a rebuild");
        let block = dict_keys(ptr);
        let hash = crate::object::dict_keys::rows(block)[row]
            .hash
            .expect("only a live row moves");
        let slot =
            hash_slot_for_row(&DictIndex(block), row, hash).expect("a live row has an index cell");
        let entry = std::mem::take(&mut crate::object::dict_keys::rows(block)[row]);
        match end {
            DictEnd::Last => {
                crate::object::dict_keys::push_row(block, entry);
                (*dict_storage_ptr(ptr)).usable -= 1;
            }
            DictEnd::First => {
                crate::object::dict_keys::rows(block)[target] = entry;
                // The moved row can have been the last live one. Drop the deleted
                // rows at the tail, so that the next search does not read them.
                let last = dict_last_row(ptr, usize::MAX).unwrap_or(target);
                crate::object::dict_keys::truncate(block, last + 1);
            }
        }
        crate::object::dict_keys::set_index(block, slot, target + 1);
        dict_commit_structure(ptr);
        crate::builtins::namespace_slots::note_rebuild(py, ptr);
        Some(target)
    }
}

/// The caller prepares its result before committing this nonfallible removal.
pub(crate) unsafe fn dict_remove_last<'a, 'py>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
) -> Option<DetachedDictReferences<'a, 'py>> {
    unsafe {
        let row = dict_last_row(ptr, usize::MAX)?;
        let removed = dict_remove_live_row(py, ptr, row)?;
        // Earlier holes remain part of the physical cursor extent. Popitem
        // does not refund consumed append capacity.
        crate::object::dict_keys::truncate(dict_keys(ptr), row);
        Some(removed)
    }
}

/// Publish an empty dictionary before returning its displaced owned contents.
/// No Python edge is released until the caller drops the returned transaction.
pub(crate) unsafe fn dict_clear_deferred<'a, 'py>(
    _py: &'a PyToken<'py>,
    ptr: *mut u8,
) -> Option<DetachedDictReferences<'a, 'py, crate::object::dict_keys::DetachedDictKeys>> {
    unsafe {
        if !dict_require_writable(_py, ptr) {
            return None;
        }
        Some(DetachedDictReferences {
            py: _py,
            bits: dict_detach_contents(_py, ptr),
        })
    }
}

pub(crate) unsafe fn dict_detach_contents(
    _py: &PyToken<'_>,
    ptr: *mut u8,
) -> crate::object::dict_keys::DetachedDictKeys {
    unsafe {
        crate::gil_assert();
        // The block leaves with its rows; commit_reset below bumps both epochs.
        let removed = crate::object::dict_keys::DetachedDictKeys::new(dict_keys(ptr));
        (*dict_storage_ptr(ptr)).keys = crate::object::dict_keys::empty();
        (*dict_storage_ptr(ptr)).live = 0;
        (*dict_storage_ptr(ptr)).usable = 0;
        (*dict_storage_ptr(ptr)).kind = DictKeyKind::Unicode;
        (*header_from_obj_ptr(ptr)).fetch_and_flags(!crate::object::HEADER_FLAG_CONTAINS_REFS);
        dict_commit_reset(_py, ptr);
        removed
    }
}

pub(crate) unsafe fn dict_clear_in_place(_py: &PyToken<'_>, ptr: *mut u8) {
    drop(unsafe { dict_clear_deferred(_py, ptr) });
}

pub(crate) unsafe fn dict_clear_in_place_shutdown(_py: &PyToken<'_>, ptr: *mut u8) {
    // Teardown bypasses mutation admission, not reference ownership: dictionary
    // edges may not revoke a referent's canonical immortal lifetime.
    drop(DetachedDictReferences {
        py: _py,
        bits: unsafe { dict_detach_contents(_py, ptr) },
    });
}

include!("../../attached_exports_generated/object/ops/dict_set_tables.rs");
