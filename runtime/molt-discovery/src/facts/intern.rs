//! Hash-consing: each distinct value is stored once and named by a dense id,
//! so equality is an integer comparison and copies are free.

use std::collections::HashMap;
use std::hash::Hash;
use std::marker::PhantomData;
use std::rc::Rc;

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
pub struct Interner<T> {
    values: Vec<Rc<T>>,
    ids: HashMap<Rc<T>, u32>,
}

impl<T: Hash + Eq> Default for Interner<T> {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            ids: HashMap::new(),
        }
    }
}

impl<T: Hash + Eq> Interner<T> {
    pub fn intern(&mut self, value: T) -> Id<T> {
        if let Some(&id) = self.ids.get(&value) {
            return Id(id, PhantomData);
        }
        let id = u32::try_from(self.values.len()).expect("fewer than 2**32 interned values");
        let value = Rc::new(value);
        self.values.push(Rc::clone(&value));
        self.ids.insert(value, id);
        Id(id, PhantomData)
    }

    pub fn get(&self, id: Id<T>) -> &T {
        &self.values[id.index()]
    }

    /// The id of `value` when it is interned.
    pub fn find(&self, value: &T) -> Option<Id<T>> {
        self.ids.get(value).map(|&id| Id(id, PhantomData))
    }

    /// A shared handle to the value, for walks that intern while reading.
    pub fn shared(&self, id: Id<T>) -> Rc<T> {
        Rc::clone(&self.values[id.index()])
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}
