//! Runtime-known names have one generated identity and one owner per isolate.

use crate::{
    MoltObject, PyToken, TYPE_ID_STRING, alloc_string, inc_ref_bits, init_atomic_bits,
    obj_from_bits, object_type_id, runtime_state,
};

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) use molt_codegen_abi::NameId;

/// Canonical objects retained in each isolate's name slots.
pub(crate) struct RuntimeNames {
    pub(super) index: Mutex<Vec<(u64, NameId)>>,
    slots: [AtomicU64; NameId::ALL.len()],
}

impl RuntimeNames {
    pub(crate) fn new() -> Self {
        Self {
            index: Mutex::new(Vec::new()),
            slots: [const { AtomicU64::new(0) }; NameId::ALL.len()],
        }
    }

    pub(crate) fn slots(&self) -> Vec<&AtomicU64> {
        self.slots.iter().collect()
    }

    #[inline]
    pub(crate) fn slot(&self, name: NameId) -> &AtomicU64 {
        &self.slots[name as usize]
    }
}

/// Materialize or admit a canonical name object in the attached isolate.
pub(crate) trait RuntimeName: Sized {
    fn from_bits(py: &PyToken<'_>, bits: u64) -> Option<Self>;
    fn bits(self, py: &PyToken<'_>) -> u64;
    fn owned_bits(self, py: &PyToken<'_>) -> Option<u64>;
}

impl RuntimeName for NameId {
    /// Decode at the dynamic input boundary. Once observed, a canonical name
    /// is classified by pointer; the owning slot keeps that pointer live.
    fn from_bits(py: &PyToken<'_>, bits: u64) -> Option<Self> {
        let pointer = obj_from_bits(bits).as_ptr()?;
        unsafe {
            if object_type_id(pointer) != TYPE_ID_STRING {
                return None;
            }
        }
        let names = &runtime_state(py).names;
        {
            let index = names.index.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(position) = index.binary_search_by_key(&bits, |&(bits, _)| bits) {
                return Some(index[position].1);
            }
        }
        let name = unsafe {
            crate::object::ops_format::with_string_bytes(obj_from_bits(bits), Self::from_bytes)
                .flatten()
        }?;
        // Noncanonical input keeps its original identity and lifetime. Never
        // borrow an arbitrary caller's string in the reverse projection.
        if names.slot(name).load(Ordering::Acquire) == bits {
            let mut index = names.index.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(position) = index.binary_search_by_key(&bits, |&(bits, _)| bits) {
                index.insert(position, (bits, name));
            }
        }
        Some(name)
    }

    fn owned_bits(self, py: &PyToken<'_>) -> Option<u64> {
        let bits = self.bits(py);
        if bits == 0 {
            return None;
        }
        inc_ref_bits(py, bits);
        Some(bits)
    }

    /// Borrow the isolate's canonical name object, allocating only on first use.
    /// Allocation failure is never an absent name.
    #[inline]
    fn bits(self, py: &PyToken<'_>) -> u64 {
        init_atomic_bits(py, runtime_state(py).names.slot(self), || {
            let pointer = alloc_string(py, self.as_c_str().to_bytes());
            if pointer.is_null() {
                0
            } else {
                MoltObject::from_ptr(pointer).bits()
            }
        })
    }
}
