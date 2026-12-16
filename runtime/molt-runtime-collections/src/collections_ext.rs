// === FILE: runtime/molt-runtime-collections/src/collections_ext.rs ===
//
// Intrinsic implementations for the stateful collections runtime primitives.
//
// Handle model: global Mutex<HashMap<i64, State>> keyed by an atomically-issued
// handle ID, returned to Python as a NaN-boxed integer. Uses a global registry
// (not thread-local) so handles are visible across all threads — critical for
// collections used cross-thread (e.g. deque in queue.Queue, concurrent.futures).
// The GIL serializes all Python-level access, so the Mutex is always uncontended.
//
// dict_snapshot() owns pinned [key0, val0, key1, val1, ...] handles
// in insertion order, backed by the canonical resource-accounted snapshot ABI.

use molt_obj_model::MoltObject;
use molt_runtime_core::obj_from_bits;
use molt_runtime_core::prelude::*;

use crate::bridge::{
    alloc_list, alloc_string, alloc_tuple, call_callable0, compare_eq, dec_ref_bits, dict_snapshot,
    exception_pending, inc_ref_bits, index_i64_with_overflow, index_ssize_from_obj, is_truthy,
    object_type_id, raise_exception, raise_key_error_with_key, seq_snapshot, string_obj_to_owned,
    to_i64, type_name,
};

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

// ─── Handle counters ──────────────────────────────────────────────────────────

fn next_ordereddict_handle(py: &molt_runtime_core::PyToken) -> i64 {
    collections_state(py)
        .next_ordereddict_handle
        .fetch_add(1, Ordering::Relaxed)
}

// ─────────────────────────────────────────────────────────────────────────────
// OrderedDict state
//
// Maintains insertion order via a `Vec<(u64, u64)>` (key_bits, value_bits)
// and a HashMap for O(1) key → vec-index lookup.
//
// Invariant: order.len() == index.len().  The index stores the *current*
// position of each key in `order`.  On deletion we swap-remove and repair.
// ─────────────────────────────────────────────────────────────────────────────

struct OrderedDictState {
    /// Insertion-ordered list of (key_bits, val_bits).
    order: Vec<(u64, u64)>,
    /// Maps a key's hash-tagged u64 (key_bits) to its index in `order`.
    index: HashMap<u64, usize>,
}

impl OrderedDictState {
    fn new() -> Self {
        Self {
            order: Vec::new(),
            index: HashMap::new(),
        }
    }

    /// Insert or overwrite `key_bits → value_bits`. Returns old value bits if
    /// the key already existed.
    fn insert(&mut self, key_bits: u64, value_bits: u64) -> Option<u64> {
        if let Some(&idx) = self.index.get(&key_bits) {
            let old = self.order[idx].1;
            self.order[idx].1 = value_bits;
            Some(old)
        } else {
            let idx = self.order.len();
            self.order.push((key_bits, value_bits));
            self.index.insert(key_bits, idx);
            None
        }
    }

    fn get(&self, key_bits: u64) -> Option<u64> {
        self.index.get(&key_bits).map(|&idx| self.order[idx].1)
    }

    fn contains(&self, key_bits: u64) -> bool {
        self.index.contains_key(&key_bits)
    }

    /// Remove key, returning (key_bits, val_bits). Uses swap-remove for O(1),
    /// repairing the displaced entry's index entry.
    fn remove(&mut self, key_bits: u64) -> Option<(u64, u64)> {
        let &idx = self.index.get(&key_bits)?;
        self.index.remove(&key_bits);
        let last_idx = self.order.len() - 1;
        if idx != last_idx {
            self.order.swap(idx, last_idx);
            let displaced_key = self.order[idx].0;
            self.index.insert(displaced_key, idx);
        }
        Some(self.order.pop().unwrap())
    }

    /// Move key to end (last=true) or front (last=false).
    fn move_to_end(&mut self, key_bits: u64, last: bool) {
        let Some(&idx) = self.index.get(&key_bits) else {
            return;
        };
        let entry = self.order.remove(idx);
        // Repair indices for all entries after the removed position.
        for i in idx..self.order.len() {
            let k = self.order[i].0;
            self.index.insert(k, i);
        }
        if last {
            let new_idx = self.order.len();
            self.order.push(entry);
            self.index.insert(key_bits, new_idx);
        } else {
            self.order.insert(0, entry);
            // All existing entries shifted +1.
            for i in 1..=self.order.len() - 1 {
                let k = self.order[i].0;
                self.index.insert(k, i);
            }
            self.index.insert(key_bits, 0);
        }
    }

    /// Pop last (last=true) or first (last=false).
    fn popitem(&mut self, last: bool) -> Option<(u64, u64)> {
        if self.order.is_empty() {
            return None;
        }
        if last {
            let (k, v) = self.order.pop().unwrap();
            self.index.remove(&k);
            Some((k, v))
        } else {
            let (k, v) = self.order.remove(0);
            self.index.remove(&k);
            // Repair all indices shifted -1.
            for i in 0..self.order.len() {
                let ek = self.order[i].0;
                self.index.insert(ek, i);
            }
            Some((k, v))
        }
    }

    fn len(&self) -> usize {
        self.order.len()
    }

    fn clear(&mut self) {
        self.order.clear();
        self.index.clear();
    }

    fn clone_state(&self) -> Self {
        Self {
            order: self.order.clone(),
            index: self.index.clone(),
        }
    }
}

// ─── helpers ─────────────────────────────────────────────────────────────────

fn od_handle_from_bits(_py: &CoreGilToken, handle_bits: u64) -> Option<i64> {
    let obj = obj_from_bits(handle_bits);
    let Some(id) = to_i64(obj) else {
        let _ = raise_exception::<u64>(
            _py,
            BuiltinExc::TypeError,
            "OrderedDict handle must be an int",
        );
        return None;
    };
    Some(id)
}

// ─── Public intrinsics: OrderedDict ──────────────────────────────────────────

/// Create a new empty OrderedDict. Returns an integer handle.
pub fn molt_ordereddict_new_attached_body(_py: &molt_runtime_core::PyToken) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let id = next_ordereddict_handle(_py);
        collections_state(_py)
            .ordereddict_registry
            .lock()
            .unwrap()
            .insert(id, OrderedDictState::new());
        MoltObject::from_int(id).bits()
    })
}

/// Create an OrderedDict from a list of (k, v) 2-tuples. Returns handle.
pub fn molt_ordereddict_from_pairs_attached_body(
    _py: &molt_runtime_core::PyToken,
    pairs_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let obj = obj_from_bits(pairs_bits);
        let Some(ptr) = obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected a list of pairs");
        };
        let type_id = unsafe { object_type_id(ptr) };
        if type_id != TYPE_ID_LIST && type_id != TYPE_ID_TUPLE {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected a list of pairs");
        }
        let elems = unsafe { seq_snapshot(_py, ptr) };
        let mut state = OrderedDictState::new();
        for &elem_bits in elems.iter() {
            let elem_obj = obj_from_bits(elem_bits);
            let Some(elem_ptr) = elem_obj.as_ptr() else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "each pair must be a tuple",
                );
            };
            let elem_type = unsafe { object_type_id(elem_ptr) };
            if elem_type != TYPE_ID_TUPLE && elem_type != TYPE_ID_LIST {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "each pair must be a tuple",
                );
            }
            let pair = unsafe { seq_snapshot(_py, elem_ptr) };
            if pair.len() < 2 {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "each pair must have 2 elements",
                );
            }
            state.insert(pair[0], pair[1]);
        }
        let id = next_ordereddict_handle(_py);
        collections_state(_py)
            .ordereddict_registry
            .lock()
            .unwrap()
            .insert(id, state);
        MoltObject::from_int(id).bits()
    })
}

/// Set key → value. Returns None.
pub fn molt_ordereddict_setitem_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    key_bits: u64,
    value_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        {
            let mut map = collections_state(_py).ordereddict_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                state.insert(key_bits, value_bits);
            }
        }
        MoltObject::none().bits()
    })
}

/// Get value for key. Raises KeyError if missing.
pub fn molt_ordereddict_getitem_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    key_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let val = collections_state(_py)
            .ordereddict_registry
            .lock()
            .unwrap()
            .get(&id)
            .and_then(|s| s.get(key_bits));
        match val {
            Some(v) => v,
            None => raise_exception::<_>(_py, BuiltinExc::KeyError, "key not found"),
        }
    })
}

/// Delete key. Raises KeyError if missing. Returns None.
pub fn molt_ordereddict_delitem_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    key_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let removed = collections_state(_py)
            .ordereddict_registry
            .lock()
            .unwrap()
            .get_mut(&id)
            .and_then(|s| s.remove(key_bits));
        if removed.is_none() {
            return raise_exception::<_>(_py, BuiltinExc::KeyError, "key not found");
        }
        MoltObject::none().bits()
    })
}

/// Return True if key is present.
pub fn molt_ordereddict_contains_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    key_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let found = {
            collections_state(_py)
                .ordereddict_registry
                .lock()
                .unwrap()
                .get(&id)
                .map(|s| s.contains(key_bits))
                .unwrap_or(false)
        };
        MoltObject::from_bool(found).bits()
    })
}

/// Return number of entries.
pub fn molt_ordereddict_len_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let len = collections_state(_py)
            .ordereddict_registry
            .lock()
            .unwrap()
            .get(&id)
            .map(|s| s.len())
            .unwrap_or(0);
        MoltObject::from_int(len as i64).bits()
    })
}

/// Return list of keys in insertion order.
pub fn molt_ordereddict_keys_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let keys: Vec<u64> = {
            collections_state(_py)
                .ordereddict_registry
                .lock()
                .unwrap()
                .get(&id)
                .map(|s| s.order.iter().map(|(k, _)| *k).collect())
                .unwrap_or_default()
        };
        let ptr = alloc_list(_py, &keys);
        if ptr.is_null() {
            return raise_exception::<_>(_py, BuiltinExc::MemoryError, "failed to allocate list");
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

/// Return list of values in insertion order.
pub fn molt_ordereddict_values_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let vals: Vec<u64> = {
            collections_state(_py)
                .ordereddict_registry
                .lock()
                .unwrap()
                .get(&id)
                .map(|s| s.order.iter().map(|(_, v)| *v).collect())
                .unwrap_or_default()
        };
        let ptr = alloc_list(_py, &vals);
        if ptr.is_null() {
            return raise_exception::<_>(_py, BuiltinExc::MemoryError, "failed to allocate list");
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

/// Return list of (key, value) 2-tuples in insertion order.
pub fn molt_ordereddict_items_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let pairs: Vec<(u64, u64)> = {
            collections_state(_py)
                .ordereddict_registry
                .lock()
                .unwrap()
                .get(&id)
                .map(|s| s.order.clone())
                .unwrap_or_default()
        };
        let mut tuple_bits: Vec<u64> = Vec::with_capacity(pairs.len());
        for (k, v) in pairs {
            let tptr = alloc_tuple(_py, &[k, v]);
            if tptr.is_null() {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::MemoryError,
                    "failed to allocate tuple",
                );
            }
            tuple_bits.push(MoltObject::from_ptr(tptr).bits());
        }
        let lptr = alloc_list(_py, &tuple_bits);
        if lptr.is_null() {
            return raise_exception::<_>(_py, BuiltinExc::MemoryError, "failed to allocate list");
        }
        MoltObject::from_ptr(lptr).bits()
    })
}

/// Move key to end (last=True) or front (last=False). Returns None.
pub fn molt_ordereddict_move_to_end_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    key_bits: u64,
    last_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let last = is_truthy(_py, obj_from_bits(last_bits));
        let found = {
            let mut map = collections_state(_py).ordereddict_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                if state.contains(key_bits) {
                    state.move_to_end(key_bits, last);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if !found {
            return raise_exception::<_>(_py, BuiltinExc::KeyError, "key not found");
        }
        MoltObject::none().bits()
    })
}

/// Remove and return (key, value) from end (last=True) or front (last=False).
pub fn molt_ordereddict_popitem_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    last_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let last = is_truthy(_py, obj_from_bits(last_bits));
        let item = collections_state(_py)
            .ordereddict_registry
            .lock()
            .unwrap()
            .get_mut(&id)
            .and_then(|s| s.popitem(last));
        let Some((k, v)) = item else {
            return raise_exception::<_>(_py, BuiltinExc::KeyError, "dictionary is empty");
        };
        let tptr = alloc_tuple(_py, &[k, v]);
        if tptr.is_null() {
            return raise_exception::<_>(_py, BuiltinExc::MemoryError, "failed to allocate tuple");
        }
        MoltObject::from_ptr(tptr).bits()
    })
}

/// Pop key, returning value or default. Returns None sentinel if key missing
/// and no default provided (default_bits must be None sentinel or a value).
pub fn molt_ordereddict_pop_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    key_bits: u64,
    default_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let removed = collections_state(_py)
            .ordereddict_registry
            .lock()
            .unwrap()
            .get_mut(&id)
            .and_then(|s| s.remove(key_bits));
        match removed {
            Some((_, v)) => v,
            None => {
                // If caller passed MISSING sentinel (use None for "no default"), raise.
                // Convention: pass None as default_bits to signal "no default provided".
                let default_obj = obj_from_bits(default_bits);
                if default_obj.is_none() {
                    // Distinguish "caller explicitly passed None" from "no default":
                    // The Python wrapper handles this; at intrinsic level we just return
                    // None and let the wrapper detect the KeyError path via the missing
                    // sentinel they pass.
                    raise_exception::<_>(_py, BuiltinExc::KeyError, "key not found")
                } else {
                    default_bits
                }
            }
        }
    })
}

/// Update from another OrderedDict handle or a regular dict object. Returns None.
pub fn molt_ordereddict_update_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    other_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let other_obj = obj_from_bits(other_bits);
        // Accept either a regular Molt dict or another OrderedDict handle (int).
        if let Some(other_id) = to_i64(other_obj) {
            // Treat as another OrderedDict handle.
            let pairs: Vec<(u64, u64)> = {
                collections_state(_py)
                    .ordereddict_registry
                    .lock()
                    .unwrap()
                    .get(&other_id)
                    .map(|s| s.order.clone())
                    .unwrap_or_default()
            };
            {
                let mut map = collections_state(_py).ordereddict_registry.lock().unwrap();
                if let Some(state) = map.get_mut(&id) {
                    for (k, v) in pairs {
                        state.insert(k, v);
                    }
                }
            }
        } else if let Some(ptr) = other_obj.as_ptr() {
            let type_id = unsafe { object_type_id(ptr) };
            if type_id == TYPE_ID_DICT {
                let Some(pairs) = (unsafe { dict_snapshot(_py, ptr) }) else {
                    return MoltObject::none().bits();
                };
                // pairs is flattened [k0, v0, k1, v1, ...]
                let kv_pairs: Vec<(u64, u64)> = pairs
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[k, v]| (k, v))
                    .collect();
                {
                    let mut map = collections_state(_py).ordereddict_registry.lock().unwrap();
                    if let Some(state) = map.get_mut(&id) {
                        for (k, v) in kv_pairs {
                            state.insert(k, v);
                        }
                    }
                }
            } else {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "update requires a dict");
            }
        } else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "update requires a dict");
        }
        MoltObject::none().bits()
    })
}

/// Clear all entries. Returns None.
pub fn molt_ordereddict_clear_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        {
            let mut map = collections_state(_py).ordereddict_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                state.clear();
            }
        }
        MoltObject::none().bits()
    })
}

/// Return a shallow copy as a new handle.
pub fn molt_ordereddict_copy_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let cloned = collections_state(_py)
            .ordereddict_registry
            .lock()
            .unwrap()
            .get(&id)
            .map(|s| s.clone_state());
        let Some(new_state) = cloned else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::RuntimeError,
                "invalid OrderedDict handle",
            );
        };
        let new_id = next_ordereddict_handle(_py);
        collections_state(_py)
            .ordereddict_registry
            .lock()
            .unwrap()
            .insert(new_id, new_state);
        MoltObject::from_int(new_id).bits()
    })
}

/// Release handle resources. Returns None.
pub fn molt_ordereddict_drop_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = od_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        collections_state(_py)
            .ordereddict_registry
            .lock()
            .unwrap()
            .remove(&id);
        MoltObject::none().bits()
    })
}

// ─── Handle counter ─────────────────────────────────────────────────────────

fn next_deque_handle(py: &molt_runtime_core::PyToken) -> i64 {
    collections_state(py)
        .next_deque_handle
        .fetch_add(1, Ordering::Relaxed)
}

// ─── Deque state ────────────────────────────────────────────────────────────

struct DequeState {
    data: VecDeque<u64>,
    maxlen: Option<usize>,
    mutation_version: u64,
}

impl DequeState {
    fn new(maxlen: Option<usize>) -> Self {
        Self {
            data: VecDeque::new(),
            maxlen,
            mutation_version: 0,
        }
    }

    fn from_iterable_elements(_py: &CoreGilToken, elems: &[u64], maxlen: Option<usize>) -> Self {
        let start = maxlen
            .filter(|&ml| elems.len() > ml)
            .map(|ml| elems.len() - ml)
            .unwrap_or(0);
        let mut data = VecDeque::with_capacity(elems.len().saturating_sub(start));
        for &bits in &elems[start..] {
            data.push_back(retain_handle_value(_py, bits));
        }
        Self {
            data,
            maxlen,
            mutation_version: 0,
        }
    }

    fn retain_snapshot(&self, _py: &CoreGilToken) -> Vec<u64> {
        let mut snapshot = Vec::with_capacity(self.data.len());
        for &bits in &self.data {
            snapshot.push(retain_handle_value(_py, bits));
        }
        snapshot
    }

    fn mark_size_or_order_mutation(&mut self) {
        self.mutation_version = self.mutation_version.wrapping_add(1);
    }

    fn clone_state(&self, _py: &CoreGilToken) -> Self {
        Self {
            data: self.retain_snapshot(_py).into(),
            maxlen: self.maxlen,
            mutation_version: 0,
        }
    }

    fn release_all(&mut self, _py: &CoreGilToken) {
        while let Some(bits) = self.data.pop_front() {
            release_handle_value(_py, bits);
        }
    }
}

// ─── helpers ────────────────────────────────────────────────────────────────

fn deque_handle_from_bits(_py: &CoreGilToken, handle_bits: u64) -> Option<i64> {
    let obj = obj_from_bits(handle_bits);
    let Some(id) = to_i64(obj) else {
        let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, "deque handle must be an int");
        return None;
    };
    Some(id)
}

/// Comparison cursors hold no registry guard across a Python callback. Element
/// replacement keeps the structural version but must be observed at the next
/// position, so each item is retained from current storage independently.
fn deque_comparison_start(py: &molt_runtime_core::PyToken, id: i64) -> (usize, u64) {
    collections_state(py)
        .deque_registry
        .lock()
        .unwrap()
        .get(&id)
        .map(|state| (state.data.len(), state.mutation_version))
        .unwrap_or_default()
}

fn deque_comparison_item(py: &CoreGilToken, id: i64, index: usize) -> Option<u64> {
    collections_state(py)
        .deque_registry
        .lock()
        .unwrap()
        .get(&id)
        .and_then(|state| state.data.get(index).copied())
        .map(|bits| retain_handle_value(py, bits))
}
fn deque_mutated_since(py: &molt_runtime_core::PyToken, id: i64, expected_version: u64) -> bool {
    collections_state(py)
        .deque_registry
        .lock()
        .unwrap()
        .get(&id)
        .map(|s| s.mutation_version != expected_version)
        .unwrap_or(true)
}

/// Parse maxlen_bits into Option<usize>.
/// Returns Ok(None) for Python None (unbounded), Ok(Some(n)) for non-negative int,
/// or an error indicator after raising ValueError for negative.
fn parse_maxlen(
    _py: &CoreGilToken,
    maxlen_bits: u64,
) -> Result<Option<usize>, molt_runtime_core::ErrorIndicatorSet> {
    let obj = obj_from_bits(maxlen_bits);
    if obj.is_none() {
        return Ok(None);
    }
    let Some(n) = to_i64(obj) else {
        let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, "an integer is required");
        return Err(molt_runtime_core::ErrorIndicatorSet);
    };
    if n < 0 {
        let _ = raise_exception::<u64>(_py, BuiltinExc::ValueError, "maxlen must be non-negative");
        return Err(molt_runtime_core::ErrorIndicatorSet);
    }
    Ok(Some(n as usize))
}

/// Extract elements from a list or tuple pointer. Returns None and raises
/// TypeError if the bits are not a list or tuple.
fn extract_iterable_elements(
    _py: &CoreGilToken,
    iterable_bits: u64,
) -> Option<OwnedBridgeHandleSnapshot<'_>> {
    let obj = obj_from_bits(iterable_bits);
    let Some(ptr) = obj.as_ptr() else {
        let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, "argument must be an iterable");
        return None;
    };
    let type_id = unsafe { object_type_id(ptr) };
    if type_id != TYPE_ID_LIST && type_id != TYPE_ID_TUPLE {
        let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, "argument must be an iterable");
        return None;
    }
    Some(unsafe { seq_snapshot(_py, ptr) })
}

/// Resolve a potentially negative index against a given length.
/// Returns the resolved index or None if out of bounds.
fn resolve_index(index: i64, len: usize) -> Option<usize> {
    let resolved = if index < 0 { index + len as i64 } else { index };
    if resolved < 0 || resolved >= len as i64 {
        None
    } else {
        Some(resolved as usize)
    }
}

// ─── Public intrinsics: deque ───────────────────────────────────────────────

/// Create a new empty deque with optional maxlen. Returns an integer handle.
pub fn molt_deque_new_attached_body(_py: &molt_runtime_core::PyToken, maxlen_bits: u64) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let maxlen = match parse_maxlen(_py, maxlen_bits) {
            Ok(m) => m,
            Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
        };
        let id = next_deque_handle(_py);
        collections_state(_py)
            .deque_registry
            .lock()
            .unwrap()
            .insert(id, DequeState::new(maxlen));
        MoltObject::from_int(id).bits()
    })
}

/// Create a deque from an iterable (list/tuple) with optional maxlen.
/// If maxlen is set and the iterable is longer, keeps only the last maxlen elements.
/// Returns handle.
pub fn molt_deque_from_iterable_attached_body(
    _py: &molt_runtime_core::PyToken,
    iterable_bits: u64,
    maxlen_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let maxlen = match parse_maxlen(_py, maxlen_bits) {
            Ok(m) => m,
            Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
        };
        let Some(elems) = extract_iterable_elements(_py, iterable_bits) else {
            return MoltObject::none().bits();
        };
        let state = DequeState::from_iterable_elements(_py, elems.as_ref(), maxlen);
        let id = next_deque_handle(_py);
        collections_state(_py)
            .deque_registry
            .lock()
            .unwrap()
            .insert(id, state);
        MoltObject::from_int(id).bits()
    })
}

/// Append item to the right end. If bounded and full, pop from the left.
/// Returns None.
pub fn molt_deque_append_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    item_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let mut evicted = None;
        {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                if let Some(ml) = state.maxlen {
                    if ml == 0 {
                        // maxlen is 0, element is silently dropped.
                        return MoltObject::none().bits();
                    }
                    if state.data.len() == ml {
                        evicted = state.data.pop_front();
                    }
                }
                let retained = retain_handle_value(_py, item_bits);
                state.data.push_back(retained);
                state.mark_size_or_order_mutation();
            }
        }
        if let Some(bits) = evicted {
            release_handle_value(_py, bits);
        }
        MoltObject::none().bits()
    })
}

/// Append item to the left end. If bounded and full, pop from the right.
/// Returns None.
pub fn molt_deque_appendleft_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    item_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let mut evicted = None;
        {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                if let Some(ml) = state.maxlen {
                    if ml == 0 {
                        return MoltObject::none().bits();
                    }
                    if state.data.len() == ml {
                        evicted = state.data.pop_back();
                    }
                }
                let retained = retain_handle_value(_py, item_bits);
                state.data.push_front(retained);
                state.mark_size_or_order_mutation();
            }
        }
        if let Some(bits) = evicted {
            release_handle_value(_py, bits);
        }
        MoltObject::none().bits()
    })
}

/// Remove and return the rightmost element.
/// Raises IndexError if the deque is empty.
pub fn molt_deque_pop_attached_body(_py: &molt_runtime_core::PyToken, handle_bits: u64) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let result = collections_state(_py)
            .deque_registry
            .lock()
            .unwrap()
            .get_mut(&id)
            .and_then(|s| {
                let popped = s.data.pop_back();
                if popped.is_some() {
                    s.mark_size_or_order_mutation();
                }
                popped
            });
        match result {
            Some(bits) => bits,
            None => raise_exception::<_>(_py, BuiltinExc::IndexError, "pop from an empty deque"),
        }
    })
}

/// Remove and return the leftmost element.
/// Raises IndexError if the deque is empty.
pub fn molt_deque_popleft_attached_body(_py: &molt_runtime_core::PyToken, handle_bits: u64) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let result = collections_state(_py)
            .deque_registry
            .lock()
            .unwrap()
            .get_mut(&id)
            .and_then(|s| {
                let popped = s.data.pop_front();
                if popped.is_some() {
                    s.mark_size_or_order_mutation();
                }
                popped
            });
        match result {
            Some(bits) => bits,
            None => raise_exception::<_>(_py, BuiltinExc::IndexError, "pop from an empty deque"),
        }
    })
}

/// Extend the right side from an iterable (list/tuple).
/// For bounded deques, evicts from the left as needed.
/// Returns None.
pub fn molt_deque_extend_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    iterable_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let Some(elems) = extract_iterable_elements(_py, iterable_bits) else {
            return MoltObject::none().bits();
        };
        let mut evicted = Vec::new();
        {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                let mut mutated = false;
                for &item in elems.iter() {
                    if let Some(ml) = state.maxlen {
                        if ml == 0 {
                            continue;
                        }
                        if state.data.len() == ml
                            && let Some(bits) = state.data.pop_front()
                        {
                            evicted.push(bits);
                        }
                    }
                    state.data.push_back(retain_handle_value(_py, item));
                    mutated = true;
                }
                if mutated {
                    state.mark_size_or_order_mutation();
                }
            }
        }
        for bits in evicted {
            release_handle_value(_py, bits);
        }
        MoltObject::none().bits()
    })
}

/// Extend the left side from an iterable (list/tuple).
/// NOTE: per CPython semantics, this reverses the order of elements from the
/// iterable (equivalent to appendleft() for each element in order).
/// For bounded deques, evicts from the right as needed.
/// Returns None.
pub fn molt_deque_extendleft_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    iterable_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let Some(elems) = extract_iterable_elements(_py, iterable_bits) else {
            return MoltObject::none().bits();
        };
        let mut evicted = Vec::new();
        {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                let mut mutated = false;
                // Each element is prepended in order, which reverses the iterable.
                for &item in elems.iter() {
                    if let Some(ml) = state.maxlen {
                        if ml == 0 {
                            continue;
                        }
                        if state.data.len() == ml
                            && let Some(bits) = state.data.pop_back()
                        {
                            evicted.push(bits);
                        }
                    }
                    state.data.push_front(retain_handle_value(_py, item));
                    mutated = true;
                }
                if mutated {
                    state.mark_size_or_order_mutation();
                }
            }
        }
        for bits in evicted {
            release_handle_value(_py, bits);
        }
        MoltObject::none().bits()
    })
}

/// Rotate the deque n steps.
/// n > 0: rotate right (equivalent to appendleft(pop()) n times).
/// n < 0: rotate left (equivalent to append(popleft()) |n| times).
/// n == 0 or empty deque: no-op.
/// Uses VecDeque::rotate_right/rotate_left for O(min(n, len)) performance.
/// Returns None.
pub fn molt_deque_rotate_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    n_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        // deque_rotate parses n with "n": PyNumber_Index, then Py_ssize_t.
        let type_err = format!(
            "'{}' object cannot be interpreted as an integer",
            type_name(_py, obj_from_bits(n_bits))
        );
        let Some(n) = index_ssize_from_obj(_py, n_bits, &type_err) else {
            return MoltObject::none().bits();
        };
        {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                let len = state.data.len();
                if len > 0 {
                    if n > 0 {
                        let steps = (n as usize) % len;
                        if steps > 0 {
                            state.data.rotate_right(steps);
                        }
                    } else if n < 0 {
                        let steps = ((-n) as usize) % len;
                        if steps > 0 {
                            state.data.rotate_left(steps);
                        }
                    }
                    state.mark_size_or_order_mutation();
                }
            }
        }
        MoltObject::none().bits()
    })
}

/// Return the length of the deque as a NaN-boxed int.
pub fn molt_deque_len_attached_body(_py: &molt_runtime_core::PyToken, handle_bits: u64) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let len = collections_state(_py)
            .deque_registry
            .lock()
            .unwrap()
            .get(&id)
            .map(|s| s.data.len())
            .unwrap_or(0);
        MoltObject::from_int(len as i64).bits()
    })
}

/// Get element at index. Supports negative indexing.
/// Raises IndexError "deque index out of range" if out of bounds.
pub fn molt_deque_getitem_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    index_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let type_err = format!(
            "sequence index must be integer, not '{}'",
            type_name(_py, obj_from_bits(index_bits))
        );
        let Some(index) = index_i64_with_overflow(_py, index_bits, &type_err, None) else {
            return MoltObject::none().bits();
        };
        let result = {
            let map = collections_state(_py).deque_registry.lock().unwrap();
            map.get(&id).and_then(|state| {
                let resolved = resolve_index(index, state.data.len())?;
                state.data.get(resolved).copied()
            })
        };
        match result {
            Some(bits) => retain_handle_value(_py, bits),
            None => raise_exception::<_>(_py, BuiltinExc::IndexError, "deque index out of range"),
        }
    })
}

/// Set element at index. Supports negative indexing.
/// Raises IndexError if out of bounds.
/// Returns None.
pub fn molt_deque_setitem_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    index_bits: u64,
    value_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let type_err = format!(
            "sequence index must be integer, not '{}'",
            type_name(_py, obj_from_bits(index_bits))
        );
        let Some(index) = index_i64_with_overflow(_py, index_bits, &type_err, None) else {
            return MoltObject::none().bits();
        };
        let replaced = {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                if let Some(resolved) = resolve_index(index, state.data.len()) {
                    let retained = retain_handle_value(_py, value_bits);
                    Some(std::mem::replace(&mut state.data[resolved], retained))
                } else {
                    None
                }
            } else {
                None
            }
        };
        match replaced {
            Some(old) => {
                release_handle_value(_py, old);
                MoltObject::none().bits()
            }
            None => raise_exception::<_>(_py, BuiltinExc::IndexError, "deque index out of range"),
        }
    })
}

/// Delete element at index. Supports negative indexing.
/// Uses VecDeque::remove() which is O(min(i, n-i)).
/// Raises IndexError if out of bounds.
/// Returns None.
pub fn molt_deque_delitem_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    index_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let type_err = format!(
            "sequence index must be integer, not '{}'",
            type_name(_py, obj_from_bits(index_bits))
        );
        let Some(index) = index_i64_with_overflow(_py, index_bits, &type_err, None) else {
            return MoltObject::none().bits();
        };
        let removed = {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                if let Some(resolved) = resolve_index(index, state.data.len()) {
                    let removed = state.data.remove(resolved);
                    if removed.is_some() {
                        state.mark_size_or_order_mutation();
                    }
                    removed
                } else {
                    None
                }
            } else {
                None
            }
        };
        match removed {
            Some(bits) => {
                release_handle_value(_py, bits);
                MoltObject::none().bits()
            }
            None => raise_exception::<_>(_py, BuiltinExc::IndexError, "deque index out of range"),
        }
    })
}

/// Return True if item is found in the deque via rich equality comparison.
/// Uses iterator, no allocation.
pub fn molt_deque_contains_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    item_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let (len, mutation_version) = deque_comparison_start(_py, id);
        let target = obj_from_bits(item_bits);
        for index in 0..len {
            let Some(elem_bits) = deque_comparison_item(_py, id, index) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "deque mutated during iteration",
                );
            };
            let compared = compare_eq(_py, obj_from_bits(elem_bits), target);
            release_handle_value(_py, elem_bits);
            let matched = match compared {
                Ok(value) => value,
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
            };
            if matched {
                return MoltObject::from_bool(true).bits();
            }
            if deque_mutated_since(_py, id, mutation_version) {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "deque mutated during iteration",
                );
            }
        }
        MoltObject::from_bool(false).bits()
    })
}

/// Count elements equal to item via rich equality. Returns count as NaN-boxed int.
/// Reloads and retains one live element per comparison.
pub fn molt_deque_count_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    item_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let (len, mutation_version) = deque_comparison_start(_py, id);
        let target = obj_from_bits(item_bits);
        let mut count: i64 = 0;
        for index in 0..len {
            let Some(elem_bits) = deque_comparison_item(_py, id, index) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "deque mutated during iteration",
                );
            };
            let compared = compare_eq(_py, obj_from_bits(elem_bits), target);
            release_handle_value(_py, elem_bits);
            let matched = match compared {
                Ok(value) => value,
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
            };
            if deque_mutated_since(_py, id, mutation_version) {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "deque mutated during iteration",
                );
            }
            if matched {
                count += 1;
            }
        }
        MoltObject::from_int(count).bits()
    })
}

/// Search for item in range [start, stop). Negative indices resolved relative
/// to length, clamped to [0, len].
/// Raises ValueError "x is not in deque" if not found.
pub fn molt_deque_index_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    item_bits: u64,
    start_bits: u64,
    stop_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let start_obj = obj_from_bits(start_bits);
        let stop_obj = obj_from_bits(stop_bits);
        let Some(start_raw) = to_i64(start_obj) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "integer argument expected");
        };
        let Some(stop_raw) = to_i64(stop_obj) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "integer argument expected");
        };
        let (len, mutation_version) = deque_comparison_start(_py, id);
        let len = len as i64;
        // Resolve negative indices.
        let mut start = if start_raw < 0 {
            start_raw + len
        } else {
            start_raw
        };
        let mut stop = if stop_raw < 0 {
            stop_raw + len
        } else {
            stop_raw
        };
        // Clamp to [0, len].
        if start < 0 {
            start = 0;
        }
        if start > len {
            start = len;
        }
        if stop < 0 {
            stop = 0;
        }
        if stop > len {
            stop = len;
        }
        let target = obj_from_bits(item_bits);
        let start_usize = start as usize;
        let stop_usize = stop as usize;
        for i in start_usize..stop_usize {
            let Some(elem_bits) = deque_comparison_item(_py, id, i) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "deque mutated during iteration",
                );
            };
            let compared = compare_eq(_py, obj_from_bits(elem_bits), target);
            release_handle_value(_py, elem_bits);
            let matched = match compared {
                Ok(value) => value,
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
            };
            if matched {
                return MoltObject::from_int(i as i64).bits();
            }
            if deque_mutated_since(_py, id, mutation_version) {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "deque mutated during iteration",
                );
            }
        }
        raise_exception::<_>(_py, BuiltinExc::ValueError, "x is not in deque")
    })
}

/// Insert item at index position. If bounded and len == maxlen, raises
/// IndexError "deque already at its maximum size".
/// Negative indices resolve but clamp to 0. Index beyond len clamps to len.
/// Returns None.
pub fn molt_deque_insert_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    index_bits: u64,
    item_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        // deque_insert parses index with "n": PyNumber_Index, then Py_ssize_t.
        let type_err = format!(
            "'{}' object cannot be interpreted as an integer",
            type_name(_py, obj_from_bits(index_bits))
        );
        let Some(index) = index_ssize_from_obj(_py, index_bits, &type_err) else {
            return MoltObject::none().bits();
        };
        let ok = {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                // Check maxlen constraint before insertion.
                if let Some(ml) = state.maxlen {
                    if state.data.len() >= ml {
                        Err(())
                    } else {
                        let len = state.data.len() as i64;
                        let mut resolved = if index < 0 { index + len } else { index };
                        if resolved < 0 {
                            resolved = 0;
                        }
                        if resolved > len {
                            resolved = len;
                        }
                        state
                            .data
                            .insert(resolved as usize, retain_handle_value(_py, item_bits));
                        state.mark_size_or_order_mutation();
                        Ok(())
                    }
                } else {
                    let len = state.data.len() as i64;
                    let mut resolved = if index < 0 { index + len } else { index };
                    if resolved < 0 {
                        resolved = 0;
                    }
                    if resolved > len {
                        resolved = len;
                    }
                    state
                        .data
                        .insert(resolved as usize, retain_handle_value(_py, item_bits));
                    state.mark_size_or_order_mutation();
                    Ok(())
                }
            } else {
                Ok(())
            }
        };
        match ok {
            Ok(()) => MoltObject::none().bits(),
            Err(()) => raise_exception::<_>(
                _py,
                BuiltinExc::IndexError,
                "deque already at its maximum size",
            ),
        }
    })
}

/// Remove first occurrence of item. Raises ValueError
/// "deque.remove(x): x not in deque" if not found.
/// Returns None.
pub fn molt_deque_remove_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    item_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let (len, mutation_version) = deque_comparison_start(_py, id);
        let target = obj_from_bits(item_bits);
        let mut found_idx: Option<usize> = None;
        for i in 0..len {
            let Some(elem_bits) = deque_comparison_item(_py, id, i) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::IndexError,
                    "deque mutated during iteration",
                );
            };
            let compared = compare_eq(_py, obj_from_bits(elem_bits), target);
            release_handle_value(_py, elem_bits);
            let matched = match compared {
                Ok(value) => value,
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
            };
            if deque_mutated_since(_py, id, mutation_version) {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::IndexError,
                    "deque mutated during iteration",
                );
            }
            if matched {
                found_idx = Some(i);
                break;
            }
        }
        let Some(idx) = found_idx else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::ValueError,
                "deque.remove(x): x not in deque",
            );
        };
        let removed = {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                let removed = state.data.remove(idx);
                if removed.is_some() {
                    state.mark_size_or_order_mutation();
                }
                removed
            } else {
                None
            }
        }
        .unwrap_or_else(|| MoltObject::none().bits());
        release_handle_value(_py, removed);
        MoltObject::none().bits()
    })
}

/// Reverse the deque in place.
/// Uses make_contiguous() + reverse() for performance.
/// Returns None.
pub fn molt_deque_reverse_attached_body(_py: &molt_runtime_core::PyToken, handle_bits: u64) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                state.data.make_contiguous().reverse();
            }
        }
        MoltObject::none().bits()
    })
}

/// Clear all elements. Returns None.
pub fn molt_deque_clear_attached_body(_py: &molt_runtime_core::PyToken, handle_bits: u64) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let removed: Vec<u64> = {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            if let Some(state) = map.get_mut(&id) {
                if !state.data.is_empty() {
                    state.mark_size_or_order_mutation();
                }
                state.data.drain(..).collect()
            } else {
                Vec::new()
            }
        };
        for bits in removed {
            release_handle_value(_py, bits);
        }
        MoltObject::none().bits()
    })
}

/// Create a shallow copy. The new deque owns retained references to the same elements.
/// Returns a new handle with the same maxlen.
pub fn molt_deque_copy_attached_body(_py: &molt_runtime_core::PyToken, handle_bits: u64) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let cloned = collections_state(_py)
            .deque_registry
            .lock()
            .unwrap()
            .get(&id)
            .map(|s| s.clone_state(_py));
        let Some(new_state) = cloned else {
            return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "invalid deque handle");
        };
        let new_id = next_deque_handle(_py);
        collections_state(_py)
            .deque_registry
            .lock()
            .unwrap()
            .insert(new_id, new_state);
        MoltObject::from_int(new_id).bits()
    })
}

/// Return maxlen as NaN-boxed int, or None if unbounded.
pub fn molt_deque_maxlen_attached_body(_py: &molt_runtime_core::PyToken, handle_bits: u64) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let maxlen = collections_state(_py)
            .deque_registry
            .lock()
            .unwrap()
            .get(&id)
            .and_then(|s| s.maxlen);
        match maxlen {
            Some(ml) => MoltObject::from_int(ml as i64).bits(),
            None => MoltObject::none().bits(),
        }
    })
}

/// Remove handle from the global registry. Returns None.
pub fn molt_deque_drop_attached_body(_py: &molt_runtime_core::PyToken, handle_bits: u64) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = deque_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let removed = {
            let mut map = collections_state(_py).deque_registry.lock().unwrap();
            map.remove(&id)
        };
        if let Some(mut state) = removed {
            state.release_all(_py);
        }
        MoltObject::none().bits()
    })
}

// ─── defaultdict state ─────────────────────────────────────────────────────

struct DefaultDictState {
    factory_bits: u64,
}

fn retain_handle_value(_py: &CoreGilToken, bits: u64) -> u64 {
    if obj_from_bits(bits).as_ptr().is_some() {
        inc_ref_bits(_py, bits);
    }
    bits
}

fn release_handle_value(_py: &CoreGilToken, bits: u64) {
    if obj_from_bits(bits).as_ptr().is_some() {
        dec_ref_bits(_py, bits);
    }
}

struct CollectionsRuntimeState {
    next_ordereddict_handle: AtomicI64,
    next_deque_handle: AtomicI64,
    next_defaultdict_handle: AtomicI64,
    ordereddict_registry: Mutex<HashMap<i64, OrderedDictState>>,
    deque_registry: Mutex<HashMap<i64, DequeState>>,
    defaultdict_registry: Mutex<HashMap<i64, DefaultDictState>>,
}

impl CollectionsRuntimeState {
    fn new() -> Self {
        Self {
            next_ordereddict_handle: AtomicI64::new(1),
            next_deque_handle: AtomicI64::new(1),
            next_defaultdict_handle: AtomicI64::new(1),
            ordereddict_registry: Mutex::new(HashMap::new()),
            deque_registry: Mutex::new(HashMap::new()),
            defaultdict_registry: Mutex::new(HashMap::new()),
        }
    }

    fn clear(&self, _py: &CoreGilToken) {
        self.ordereddict_registry.lock().unwrap().clear();
        let drained_deques: Vec<DequeState> = {
            let mut deques = self.deque_registry.lock().unwrap();
            deques.drain().map(|(_, state)| state).collect()
        };
        for mut state in drained_deques {
            state.release_all(_py);
        }
        {
            let mut defaultdicts = self.defaultdict_registry.lock().unwrap();
            for (_, state) in defaultdicts.drain() {
                release_handle_value(_py, state.factory_bits);
            }
        }
    }
}

unsafe extern "C" fn collections_runtime_state_init() -> *mut u8 {
    Box::into_raw(Box::new(CollectionsRuntimeState::new())) as *mut u8
}

unsafe extern "C" fn collections_runtime_state_clear(__context: u64, ptr: *mut u8) {
    let _py = unsafe { molt_runtime_core::PyToken::from_attached_context(__context) };

    if ptr.is_null() {
        return;
    }
    molt_runtime_core::with_attached_entry_nopanic!(_py, py, unsafe {
        (&*(ptr as *const CollectionsRuntimeState)).clear(py);
    });
}

unsafe extern "C" fn collections_runtime_state_drop(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    molt_runtime_core::with_core_gil!(py, unsafe {
        let state = Box::from_raw(ptr as *mut CollectionsRuntimeState);
        state.clear(py);
        drop(state);
    });
}

fn collections_state(py: &molt_runtime_core::PyToken) -> &'static CollectionsRuntimeState {
    let ptr = crate::bridge::runtime_state_get_or_init(
        py,
        b"molt-runtime-collections/v1",
        collections_runtime_state_init,
        collections_runtime_state_clear,
        collections_runtime_state_drop,
    );
    assert!(
        !ptr.is_null(),
        "molt collections runtime state initialization failed"
    );
    unsafe { &*(ptr as *const CollectionsRuntimeState) }
}

// ─── Handle counters ────────────────────────────────────────────────────────

fn next_defaultdict_handle(py: &molt_runtime_core::PyToken) -> i64 {
    collections_state(py)
        .next_defaultdict_handle
        .fetch_add(1, Ordering::Relaxed)
}

// ─── Handle helpers ─────────────────────────────────────────────────────────

fn dd_handle_from_bits(_py: &CoreGilToken, handle_bits: u64) -> Option<i64> {
    let obj = obj_from_bits(handle_bits);
    let Some(id) = to_i64(obj) else {
        let _ = raise_exception::<u64>(
            _py,
            BuiltinExc::TypeError,
            "defaultdict handle must be an int",
        );
        return None;
    };
    Some(id)
}

fn defaultdict_missing_value(_py: &CoreGilToken, handle_bits: u64, key_bits: u64) -> u64 {
    let Some(id) = dd_handle_from_bits(_py, handle_bits) else {
        return MoltObject::none().bits();
    };
    let factory = collections_state(_py)
        .defaultdict_registry
        .lock()
        .unwrap()
        .get(&id)
        .map(|s| OwnedRuntimeValue::retain(_py, s.factory_bits));
    let Some(factory) = factory else {
        return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "invalid defaultdict handle");
    };
    // A factory may replace its own handle while running. Pin it before
    // releasing the registry lock and keep that owner through the callback.
    let factory_bits = factory.bits();
    let factory_obj = obj_from_bits(factory_bits);
    if factory_obj.is_none() {
        return raise_key_error_with_key::<u64>(_py, key_bits);
    }
    let val = call_callable0(_py, factory_bits);
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    val
}

// ─── defaultdict intrinsics ─────────────────────────────────────────────────

/// Create a new defaultdict handle storing the factory callable (or None).
/// Returns integer handle.
pub fn molt_defaultdict_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    factory_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let id = next_defaultdict_handle(_py);
        let factory_bits = retain_handle_value(_py, factory_bits);
        collections_state(_py)
            .defaultdict_registry
            .lock()
            .unwrap()
            .insert(id, DefaultDictState { factory_bits });
        MoltObject::from_int(id).bits()
    })
}

/// Called when __getitem__ doesn't find a key.
/// If factory is None, raise KeyError.
/// If factory is not None, call it with 0 args and return the default value
/// bits.  The Python caller is responsible for inserting the value into the
/// underlying dict.
pub fn molt_defaultdict_missing_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
    key_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        defaultdict_missing_value(_py, handle_bits, key_bits)
    })
}

/// Return the factory_bits.  If None, return None bits.
pub fn molt_defaultdict_factory_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = dd_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let factory_bits = collections_state(_py)
            .defaultdict_registry
            .lock()
            .unwrap()
            .get(&id)
            .map(|s| s.factory_bits)
            .unwrap_or_else(|| MoltObject::none().bits());
        retain_handle_value(_py, factory_bits)
    })
}

/// Release defaultdict handle.  Returns None.
pub fn molt_defaultdict_drop_attached_body(
    _py: &molt_runtime_core::PyToken,
    handle_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let Some(id) = dd_handle_from_bits(_py, handle_bits) else {
            return MoltObject::none().bits();
        };
        let removed = collections_state(_py)
            .defaultdict_registry
            .lock()
            .unwrap()
            .remove(&id);
        if let Some(state) = removed {
            release_handle_value(_py, state.factory_bits);
        }
        MoltObject::none().bits()
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// namedtuple field validation intrinsic
// ─────────────────────────────────────────────────────────────────────────────

fn is_python_keyword(name: &str) -> bool {
    matches!(
        name,
        "False"
            | "None"
            | "True"
            | "and"
            | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "try"
            | "while"
            | "with"
            | "yield"
    )
}

fn is_valid_identifier(data: &molt_obj_model::unicode::UnicodeData, bytes: &[u8]) -> bool {
    data.is_identifier(bytes)
}

#[cfg(test)]
#[path = "collections_ext/identifier_tests.rs"]
mod identifier_tests;

/// `molt_namedtuple_validate_fields(typename, field_names_list, rename)`
///
/// Validates and normalizes namedtuple field names. Returns a tuple of
/// (normalized_field_names_tuple,) on success, or raises ValueError/TypeError.
///
/// - typename_bits: str — the typename to validate
/// - fields_bits: list[str] — the field names (already split from string)
/// - rename_bits: bool — whether to auto-rename invalid names
///
/// Returns: tuple[str, ...] of validated/normalized field names.
pub fn molt_namedtuple_validate_fields_attached_body(
    _py: &molt_runtime_core::PyToken,
    typename_bits: u64,
    fields_bits: u64,
    rename_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        // Validate typename
        let Some(typename) = string_obj_to_owned(obj_from_bits(typename_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "typename must be a string");
        };
        let Some(data) = molt_runtime_core::unicode_target::for_runtime_target(_py) else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::SystemError,
                "unsupported target Python Unicode facts",
            );
        };
        let typename_bytes = unsafe { molt_runtime_core::rt_string_as_bytes(_py, typename_bits) }
            .expect("validated string storage");
        if !is_valid_identifier(data, typename_bytes) || is_python_keyword(&typename) {
            let msg = format!("Type names and field names must be valid identifiers: {typename:?}");
            return raise_exception::<_>(_py, BuiltinExc::ValueError, &msg);
        }

        // Get rename flag
        let rename = is_truthy(_py, obj_from_bits(rename_bits));

        // Get field names list
        let Some(fields_ptr) = obj_from_bits(fields_bits).as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "field_names must be a sequence",
            );
        };
        let field_type = unsafe { object_type_id(fields_ptr) };
        if field_type != TYPE_ID_LIST && field_type != TYPE_ID_TUPLE {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "field_names must be a sequence",
            );
        }
        let elems = unsafe { seq_snapshot(_py, fields_ptr) };

        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut normalized = molt_runtime_core::RuntimeValueCollection::new(_py);

        for (idx, &elem_bits) in elems.iter().enumerate() {
            let Some(name) = string_obj_to_owned(obj_from_bits(elem_bits)) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "field names must be strings",
                );
            };

            let name_bytes = unsafe { molt_runtime_core::rt_string_as_bytes(_py, elem_bits) }
                .expect("validated string storage");
            let invalid = !is_valid_identifier(data, name_bytes)
                || is_python_keyword(&name)
                || name.starts_with('_')
                || seen.contains(&name);

            let final_name = if invalid {
                if rename {
                    format!("_{idx}")
                } else {
                    if seen.contains(&name) {
                        let msg = format!("Encountered duplicate field name: {name:?}");
                        return raise_exception::<_>(_py, BuiltinExc::ValueError, &msg);
                    }
                    if name.starts_with('_') {
                        let msg = format!("Field names cannot start with an underscore: {name:?}");
                        return raise_exception::<_>(_py, BuiltinExc::ValueError, &msg);
                    }
                    let msg =
                        format!("Type names and field names must be valid identifiers: {name:?}");
                    return raise_exception::<_>(_py, BuiltinExc::ValueError, &msg);
                }
            } else {
                name
            };

            // After rename, check for duplicates again
            if seen.contains(&final_name) {
                let msg = format!("Encountered duplicate field name: {final_name:?}");
                return raise_exception::<_>(_py, BuiltinExc::ValueError, &msg);
            }
            seen.insert(final_name.clone());

            let name_ptr = alloc_string(_py, final_name.as_bytes());
            if name_ptr.is_null() {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::MemoryError,
                    "failed to allocate string",
                );
            }
            normalized.push(unsafe {
                OwnedRuntimeValue::from_owned_bits(_py, MoltObject::from_ptr(name_ptr).bits())
            });
        }

        let result_ptr = alloc_tuple(_py, normalized.as_bits_slice());
        // Exact-string temporaries retire on validation/allocation failure too.
        drop(normalized);
        if result_ptr.is_null() {
            return raise_exception::<_>(_py, BuiltinExc::MemoryError, "failed to allocate tuple");
        }
        MoltObject::from_ptr(result_ptr).bits()
    })
}

include!("attached_exports_generated/collections_ext.rs");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deque_size_order_mutation_invalidates_snapshot_index() {
        let mut state = DequeState::new(None);
        state.data.push_back(11);
        state.data.push_back(22);

        let snapshot_version = state.mutation_version;
        let found_idx = 0;

        state.data.clear();
        state.mark_size_or_order_mutation();

        assert_ne!(state.mutation_version, snapshot_version);
        assert!(state.data.get(found_idx).is_none());
    }

    #[test]
    fn deque_element_replacement_does_not_invalidate_equality_scan() {
        let mut state = DequeState::new(None);
        state.data.push_back(11);

        let snapshot_version = state.mutation_version;
        state.data[0] = 22;

        assert_eq!(state.mutation_version, snapshot_version);
    }
}
