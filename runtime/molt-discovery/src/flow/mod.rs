//! Discovery as one value-flow fixed point (`docs/design/discovery_value_flow.md`).
//!
//! A value is a set of objects. Each source gives one extent of constraints
//! ([`extent`]). The solver ([`solve`]) turns constraints of live regions into
//! copy edges between values and cells, until nothing changes. A module, a
//! body or a branch is live because a live region names it. There is no
//! premise and no second pass.
//!
//! A native operation has no body here yet, so it is open: its arguments can
//! be called, read and written by unseen code, and its result is [`STAR`].

pub mod extent;
pub mod room;
pub mod sets;
pub mod solve;

use crate::value::Scalar;

/// An absent id in any `u32` column.
pub const NONE: u32 = u32::MAX;

/// The object that stands for every object unseen code can read.
pub const STAR: u32 = 0;
/// Some constant whose value is not known.
pub const ANY: u32 = 1;

/// Source spellings, interned once. No string is a key after load.
#[derive(Default)]
pub struct Names(indexmap::IndexSet<Box<str>>);

impl Names {
    /// Slot zero is the aggregate of a namespace. Every source spelling,
    /// including the empty string, has a distinct positive id. Keep the
    /// aggregate dense because global registrations index by slot.
    const AGGREGATE: u32 = 0;

    fn symbol(index: usize) -> u32 {
        assert!(index < (NONE - 1) as usize, "name table exhausted");
        index as u32 + 1
    }

    fn slots(&self) -> usize {
        self.len() + 1
    }

    fn spelling(&self, slot: u32) -> Option<&str> {
        slot.checked_sub(1)
            .map(|index| self.0[index as usize].as_ref())
    }

    pub fn id(&mut self, name: &str) -> u32 {
        self.find(name)
            .unwrap_or_else(|| Self::symbol(self.0.insert_full(name.into()).0))
    }

    pub fn find(&self, name: &str) -> Option<u32> {
        self.0.get_index_of(name).map(Self::symbol)
    }

    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn text(&self, id: u32) -> &str {
        self.spelling(id).expect("aggregate has no source spelling")
    }
}

/// A constant as a key: the same type and the same bits.
pub struct Literal(pub Scalar);

impl PartialEq for Literal {
    fn eq(&self, other: &Self) -> bool {
        self.0.same_literal(&other.0)
    }
}

impl Eq for Literal {}

impl std::hash::Hash for Literal {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::mem::discriminant(&self.0).hash(state);
        match &self.0 {
            Scalar::None => {}
            Scalar::Bool(value) => value.hash(state),
            Scalar::Int(value) => value.hash(state),
            Scalar::Float(value) => value.to_bits().hash(state),
            Scalar::Complex(real, imag) => (real.to_bits(), imag.to_bits()).hash(state),
            Scalar::Str(value) => value.hash(state),
            Scalar::Bytes(value) => value.hash(state),
        }
    }
}

/// Multiply-shift hashing for integer keys.
#[derive(Default, Clone, Copy)]
pub struct IntHasher(u64);

impl std::hash::Hasher for IntHasher {
    fn finish(&self) -> u64 {
        // The product mixes upward only; a table indexes by the low bits.
        self.0.rotate_left(26)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }
    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

pub type IntMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<IntHasher>>;
pub type IntSet<K> = std::collections::HashSet<K, std::hash::BuildHasherDefault<IntHasher>>;
