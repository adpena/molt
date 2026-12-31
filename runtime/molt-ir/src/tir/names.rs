//! Module-local identity of Python names. Only content crosses artifact boundaries.

use std::hash::BuildHasher;
use std::num::NonZeroU32;
use std::sync::Arc;

use hashbrown::HashTable;
use rustc_hash::FxBuildHasher;

/// Dense index in a TIR name interner. An optional ID uses the same four bytes.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TirNameId(NonZeroU32);

const _: () = {
    assert!(std::mem::size_of::<TirNameId>() == 4);
    assert!(std::mem::size_of::<Option<TirNameId>>() == 4);
};

impl TirNameId {
    fn from_index(index: usize) -> Self {
        let raw = u32::try_from(index)
            .ok()
            .and_then(|index| index.checked_add(1))
            .expect("TIR name table exhausted");
        Self(NonZeroU32::new(raw).expect("TIR name index starts at one"))
    }

    fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

/// A dense spelling table with a hash index that stores only IDs. Spelling
/// equality is used at the boundary from text to identity.
#[derive(Clone, Debug, Default)]
pub struct TirNameInterner {
    spellings: Vec<Box<str>>,
    index: HashTable<TirNameId>,
}

impl PartialEq for TirNameInterner {
    fn eq(&self, other: &Self) -> bool {
        self.spellings == other.spellings
    }
}

// Ordered spellings define every ID. The index only accelerates lookup.
// This equivalence lets Arc compare a shared module table by identity.
impl Eq for TirNameInterner {}

impl TirNameInterner {
    pub fn is_empty(&self) -> bool {
        self.spellings.is_empty()
    }

    pub fn resolve(&self, id: TirNameId) -> &str {
        &self.spellings[id.index()]
    }

    pub fn find(&self, name: &str) -> Option<TirNameId> {
        self.index
            .find(FxBuildHasher.hash_one(name), |&id| self.resolve(id) == name)
            .copied()
    }

    pub fn intern(&mut self, name: &str) -> TirNameId {
        let hash = FxBuildHasher.hash_one(name);
        let spellings = &mut self.spellings;
        *self
            .index
            .entry(
                hash,
                |&id| &*spellings[id.index()] == name,
                |&id| FxBuildHasher.hash_one(&*spellings[id.index()]),
            )
            .or_insert_with(|| {
                let id = TirNameId::from_index(spellings.len());
                spellings.push(name.into());
                id
            })
            .get()
    }

    pub(crate) fn import(&mut self, source: &Self) -> TirNameRemap {
        TirNameRemap(
            source
                .spellings
                .iter()
                .map(|name| self.intern(name))
                .collect(),
        )
    }
}

/// The single relocation table for a body crossing name interner boundaries.
pub struct TirNameRemap(Vec<TirNameId>);

impl TirNameRemap {
    pub(crate) fn between(
        source: &Arc<TirNameInterner>,
        destination: &mut Arc<TirNameInterner>,
    ) -> Option<Self> {
        // A private extension preserves every index of its original pool.
        if Arc::ptr_eq(source, destination) || destination.spellings.starts_with(&source.spellings)
        {
            return None;
        }
        if source.spellings.starts_with(&destination.spellings) {
            *destination = Arc::clone(source);
            return None;
        }
        Some(Arc::make_mut(destination).import(source))
    }

    pub(crate) fn resolve(&self, source: TirNameId) -> TirNameId {
        self.0[source.index()]
    }
}
