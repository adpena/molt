//! One resident eviction owner for compiler artifacts. Persistence, quarantine
//! and concurrency remain with the callers. This crate is compiler-side only.

use std::borrow::Borrow;
use std::collections::hash_map::RandomState;
use std::hash::Hash;

use hashlink::LinkedHashMap;

/// An exact LRU bounded by a conservative retained-ownership charge.
///
/// Callers supply transitive allocation bytes, including shared allocations
/// conservatively per entry. We add inline entry storage and four pointer words
/// for links/table slots. Allocator headers, capacity slack and caller-held
/// values are not an RSS measure. Evicted keys/values are dropped immediately;
/// sparse table/free-node capacity is reclaimed on mutations, never on hits.
pub struct ResidentCache<K, V> {
    entries: LinkedHashMap<K, Entry<V>, RandomState>,
    bytes: usize,
    leased_bytes: usize,
    max_bytes: Option<usize>,
}

struct Entry<V> {
    value: V,
    bytes: usize,
    leases: usize,
}

impl<K: Eq + Hash, V> ResidentCache<K, V> {
    pub fn new(max_bytes: Option<usize>) -> Self {
        Self {
            entries: LinkedHashMap::with_hasher(RandomState::new()),
            bytes: 0,
            leased_bytes: 0,
            max_bytes,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Charged ownership bytes, including metadata; not process RSS.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn max_bytes(&self) -> Option<usize> {
        self.max_bytes
    }

    /// Test the resident boundary without changing the eviction oracle.
    #[cfg(test)]
    pub(crate) fn peek<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.entries.get(key).map(|entry| &entry.value)
    }

    /// Resident values, oldest first, without promoting any of them.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.values().map(|entry| &entry.value)
    }

    /// Promote in place. No key clone, allocation, clock or stale generation.
    pub fn get<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.get_mut(key).map(|value| &*value)
    }

    pub fn get_mut<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        self.entries.to_back(key).map(|entry| &mut entry.value)
    }

    /// Keep this charge resident until the owner releases its lease. Multiple
    /// leases share one charge. The caller releases each successful lease.
    pub fn lease(&mut self, key: &K) -> Option<&V> {
        let entry = self.entries.to_back(key)?;
        if entry.leases == 0 {
            self.leased_bytes += entry.bytes;
        }
        entry.leases = entry
            .leases
            .checked_add(1)
            .expect("resident lease overflow");
        Some(&entry.value)
    }

    pub fn release_lease(&mut self, key: &K) {
        let entry = self
            .entries
            .get_mut(key)
            .expect("leased entry remains resident");
        entry.leases = entry.leases.checked_sub(1).expect("live resident lease");
        if entry.leases == 0 {
            self.leased_bytes -= entry.bytes;
        }
    }

    pub fn remove<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        if self.leased_bytes != 0 && self.entries.get(key).is_some_and(|entry| entry.leases != 0) {
            return None;
        }
        let entry = self.entries.remove(key)?;
        self.bytes -= entry.bytes;
        self.reclaim_sparse_storage();
        Some(entry.value)
    }

    /// Release part of a retained value's owned storage without promoting it.
    pub fn shrink_entry<Q: Hash + Eq + ?Sized>(
        &mut self,
        key: &Q,
        shrink: impl FnOnce(&mut V) -> usize,
    ) -> Option<()>
    where
        K: Borrow<Q>,
    {
        let entry = self.entries.get_mut(key)?;
        let released = shrink(&mut entry.value);
        entry.bytes = entry
            .bytes
            .checked_sub(released)
            .filter(|bytes| *bytes >= Self::inline_charge())
            .expect("released bytes belong to the retained allocation");
        self.bytes -= released;
        if entry.leases != 0 {
            self.leased_bytes -= released;
        }
        Some(())
    }

    pub fn can_retain(&self, allocation_bytes: usize) -> bool {
        self.entry_charge(allocation_bytes).is_some()
    }

    fn inline_charge() -> usize {
        std::mem::size_of::<(K, Entry<V>)>() + 4 * std::mem::size_of::<usize>()
    }

    fn entry_charge(&self, allocation_bytes: usize) -> Option<usize> {
        allocation_bytes
            .checked_add(Self::inline_charge())
            .filter(|bytes| {
                *bytes
                    <= self
                        .max_bytes
                        .unwrap_or(usize::MAX)
                        .saturating_sub(self.leased_bytes)
            })
    }

    /// Replace and promote, or reject an oversized entry without displacing
    /// unrelated entries. An inadmissible replacement retires its old value.
    pub fn insert(&mut self, key: K, value: V, allocation_bytes: usize) {
        self.insert_retiring(key, value, allocation_bytes, drop);
    }

    /// Retire evicted and replaced owners before admitting the new value. A
    /// caller can unlink secondary lookups while it holds its own lock.
    pub fn insert_retiring(
        &mut self,
        key: K,
        value: V,
        allocation_bytes: usize,
        mut retire: impl FnMut(V),
    ) {
        if self.leased_bytes != 0
            && self
                .entries
                .get(&key)
                .is_some_and(|entry| entry.leases != 0)
        {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.bytes;
            retire(old.value);
        }
        let Some(bytes) = self.entry_charge(allocation_bytes) else {
            self.reclaim_sparse_storage();
            return;
        };
        // Subtraction avoids overflow, including an explicitly unbounded cache.
        let max = self.max_bytes.unwrap_or(usize::MAX);
        while self.bytes > max - bytes {
            let oldest = self.pop_oldest_unleased();
            self.bytes -= oldest.bytes;
            retire(oldest.value);
        }
        self.bytes += bytes;
        self.entries.insert(
            key,
            Entry {
                value,
                bytes,
                leases: 0,
            },
        );
        self.reclaim_sparse_storage();
    }

    fn pop_oldest_unleased(&mut self) -> Entry<V> {
        if self.leased_bytes == 0 {
            return self.entries.pop_front().expect("charged resident entry").1;
        }
        let mut cursor = self.entries.cursor_front_mut();
        while let Some((_, entry)) = cursor.current() {
            if entry.leases == 0 {
                return cursor
                    .current_entry()
                    .ok()
                    .expect("selected resident entry")
                    .remove_entry()
                    .1;
            }
            cursor.move_next();
        }
        unreachable!("the admission charge fits beside leased entries");
    }

    fn reclaim_sparse_storage(&mut self) {
        if self.entries.capacity() > self.entries.len().saturating_mul(4) {
            self.entries.shrink_to_fit();
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.entries.capacity()
    }
}

#[cfg(test)]
mod tests;
