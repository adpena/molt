//! Hash-consing: each distinct value is stored once and named by a dense id,
//! so equality is an integer comparison and copies are free.

use indexmap::{Equivalent, IndexSet};
use std::hash::Hash;
use std::marker::PhantomData;

/// A dense id of an interned `T`.
pub struct Id<T>(u32, PhantomData<fn() -> T>);

impl<T> Id<T> {
    pub fn index(self) -> usize {
        self.0 as usize
    }

    pub(crate) fn from_index(index: u32) -> Self {
        Id(index, PhantomData)
    }
}

impl<T> Clone for Id<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Id<T> {}
impl<T> PartialEq for Id<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<T> Eq for Id<T> {}
impl<T> Hash for Id<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}
impl<T> std::fmt::Debug for Id<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "#{}", self.0)
    }
}

/// One table of interned values.
#[derive(Clone)]
pub struct Interner<T> {
    values: IndexSet<T>,
}

impl<T: Hash + Eq> Default for Interner<T> {
    fn default() -> Self {
        Self {
            values: IndexSet::new(),
        }
    }
}

impl<T: Hash + Eq> Interner<T> {
    pub fn intern(&mut self, value: T) -> Id<T> {
        let (index, _) = self.values.insert_full(value);
        Id::from_index(u32::try_from(index).expect("fewer than 2**32 interned values"))
    }

    pub fn get(&self, id: Id<T>) -> &T {
        &self.values[id.index()]
    }

    pub fn find<Q: Hash + Equivalent<T> + ?Sized>(&self, value: &Q) -> Option<Id<T>> {
        self.values
            .get_index_of(value)
            .map(|index| Id::from_index(u32::try_from(index).expect("an interned id")))
    }

    /// Every interned value, in interning order.
    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.values.iter()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

impl Interner<Box<str>> {
    pub fn intern_str(&mut self, text: &str) -> Id<Box<str>> {
        self.find(text).unwrap_or_else(|| self.intern(text.into()))
    }
}
