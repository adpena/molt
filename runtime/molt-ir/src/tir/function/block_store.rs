//! Physical block order is independent of control flow. Keep payloads
//! contiguous. An ordinal body needs neither stored keys nor a lookup table.
//! A gap or a swap materializes just the live keys in physical row order.
//! Never size an allocation from a block id or the next-block counter.

use super::{BlockId, TirBlock};
use crate::deterministic_hash::HashSet;
use indexmap::IndexSet;

type Keys = IndexSet<BlockId, rustc_hash::FxBuildHasher>;

#[derive(Debug, Clone, Default)]
pub(in crate::tir) struct BlockStore {
    pub(super) rows: Vec<TirBlock>,
    // When present, keys[i] is the *storage* id of rows[i]. The public
    // payload id is separately checked, never trusted as a reverse index.
    keys: Option<Box<Keys>>,
}

impl PartialEq for BlockStore {
    fn eq(&self, other: &Self) -> bool {
        if self.keys.is_none() && other.keys.is_none() {
            return self.rows == other.rows;
        }
        self.rows.len() == other.rows.len()
            && self.entries().all(|(id, row)| other.get(id) == Some(row))
    }
}

impl From<Vec<TirBlock>> for BlockStore {
    fn from(rows: Vec<TirBlock>) -> Self {
        if rows
            .iter()
            .enumerate()
            .all(|(i, row)| i == row.id.0 as usize)
        {
            return Self { rows, keys: None };
        }
        // Bulk replacements can be unsorted or contain repeated keys.
        // Preserve the last definition, as with individual insertions.
        let mut store = Self {
            rows: Vec::with_capacity(rows.len()),
            keys: None,
        };
        for row in rows {
            store.insert(row);
        }
        store
    }
}

fn key_at(keys: Option<&Keys>, i: usize) -> BlockId {
    match keys {
        Some(keys) => keys[i],
        None => BlockId(i as u32),
    }
}

impl BlockStore {
    fn materialize_keys(&mut self) -> &mut Keys {
        self.keys.get_or_insert_with(|| {
            Box::new((0..self.rows.len()).map(|i| BlockId(i as u32)).collect())
        })
    }

    pub(super) fn ids(&self) -> impl ExactSizeIterator<Item = BlockId> + Clone {
        let keys = self.keys.as_deref();
        (0..self.rows.len()).map(move |i| key_at(keys, i))
    }

    pub(super) fn ordered_ids(&self) -> Vec<BlockId> {
        let mut ids: Vec<_> = self.ids().collect();
        if self.keys.is_some() {
            ids.sort_unstable();
        }
        ids
    }

    pub(super) fn entries(&self) -> impl ExactSizeIterator<Item = (BlockId, &TirBlock)> + Clone {
        self.ids().zip(&self.rows)
    }

    pub(super) fn entries_mut(&mut self) -> impl Iterator<Item = (BlockId, &mut TirBlock)> {
        let keys = self.keys.as_deref();
        self.rows
            .iter_mut()
            .enumerate()
            .map(move |(i, row)| (key_at(keys, i), row))
    }

    pub(super) fn ordered(&self) -> OrderedBlocks<'_> {
        if self.keys.is_none() {
            OrderedBlocks::Direct(&self.rows)
        } else {
            let mut entries = self.entries().collect::<Vec<_>>();
            entries.sort_unstable_by_key(|entry| entry.0);
            OrderedBlocks::Indexed(entries)
        }
    }

    fn position(&self, id: BlockId) -> Option<usize> {
        match &self.keys {
            None => ((id.0 as usize) < self.rows.len()).then_some(id.0 as usize),
            Some(keys) => keys.get_index_of(&id),
        }
    }

    pub(super) fn get(&self, id: BlockId) -> Option<&TirBlock> {
        self.position(id).map(|at| &self.rows[at])
    }

    pub(super) fn get_mut(&mut self, id: BlockId) -> Option<&mut TirBlock> {
        self.position(id).map(|at| &mut self.rows[at])
    }

    fn append(&mut self, row: TirBlock) -> &mut TirBlock {
        if self.keys.is_some() || row.id.0 as usize != self.rows.len() {
            let added = self.materialize_keys().insert(row.id);
            debug_assert!(added);
        }
        self.rows.push(row);
        self.rows.last_mut().expect("just appended")
    }

    pub(super) fn insert(&mut self, row: TirBlock) -> Option<TirBlock> {
        if let Some(at) = self.position(row.id) {
            return Some(std::mem::replace(&mut self.rows[at], row));
        }
        self.append(row);
        None
    }

    pub(super) fn get_or_insert_with(
        &mut self,
        id: BlockId,
        make: impl FnOnce() -> TirBlock,
    ) -> &mut TirBlock {
        if let Some(at) = self.position(id) {
            return &mut self.rows[at];
        }
        let row = make();
        assert_eq!(id, row.id);
        self.append(row)
    }

    pub(super) fn remove(&mut self, id: BlockId) -> Option<TirBlock> {
        let at = self.position(id)?;
        if self.keys.is_some() || at + 1 != self.rows.len() {
            let removed = self.materialize_keys().swap_remove_index(at);
            debug_assert_eq!(removed, Some(id));
        }
        Some(self.rows.swap_remove(at))
    }

    pub(super) fn clear(&mut self) {
        self.rows.clear();
        self.keys = None;
    }

    /// The caller has already verified every retained key and all edges.
    pub(super) fn retain(&mut self, keep: &HashSet<BlockId>) {
        if keep.len() == self.rows.len() {
            return;
        }
        self.materialize_keys();
        let keys = self.keys.as_deref_mut().expect("keys materialized");
        let mut at = 0;
        self.rows.retain(|_| {
            let retain = keep.contains(&keys[at]);
            at += 1;
            retain
        });
        keys.retain(|key| keep.contains(key));
        if keys.iter().enumerate().all(|(i, key)| key.0 as usize == i) {
            self.keys = None;
        }
    }
}

/// A reusable canonical traversal. Serializing a dense body borrows its
/// rows both for first-use symbol numbering and for the actual wire.
pub(in crate::tir) enum OrderedBlocks<'a> {
    Direct(&'a [TirBlock]),
    Indexed(Vec<(BlockId, &'a TirBlock)>),
}

impl<'a> OrderedBlocks<'a> {
    pub(in crate::tir) fn iter(
        &self,
    ) -> impl ExactSizeIterator<Item = (BlockId, &'a TirBlock)> + '_ {
        let len = match self {
            Self::Direct(rows) => rows.len(),
            Self::Indexed(entries) => entries.len(),
        };
        (0..len).map(|i| match self {
            Self::Direct(rows) => (BlockId(i as u32), &rows[i]),
            Self::Indexed(entries) => entries[i],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::{Terminator, TirFunction, TirType, verify::verify_function};
    use std::collections::BTreeMap;

    fn block(id: BlockId) -> TirBlock {
        TirBlock {
            id,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Unreachable,
        }
    }

    #[test]
    fn ordinal_storage_adopts_rows_and_preserves_keys_when_payload_ids_change() {
        let rows: Vec<_> = (0..6).map(|i| block(BlockId(i))).collect();
        let allocation = rows.as_ptr();
        let mut store = BlockStore::from(rows);
        assert!(store.keys.is_none());
        assert_eq!(store.rows.as_ptr(), allocation);
        store.get_mut(BlockId(1)).unwrap().id = BlockId(4);
        store.remove(BlockId(2)).unwrap();
        assert_eq!(store.get(BlockId(1)).unwrap().id, BlockId(4));
        assert!(store.get(BlockId(2)).is_none());
        store.retain(&HashSet::from_iter([BlockId(0), BlockId(1), BlockId(5)]));
        assert_eq!(store.get(BlockId(1)).unwrap().id, BlockId(4));
        assert!(store.get(BlockId(4)).is_none());
        assert_eq!(store.remove(BlockId(5)).unwrap().id, BlockId(5));
        store.clear();
        assert!(store.keys.is_none());
        assert!(store.rows.is_empty());
    }

    #[test]
    fn keyed_edits_match_an_ordered_map_even_with_extreme_and_reused_keys() {
        let mut reference = BTreeMap::<BlockId, TirBlock>::new();
        let mut store = BlockStore::default();
        let mut state = 42u32;
        for i in 0..4096 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let raw = (state >> 8) % 61;
            let key = BlockId(if raw.is_multiple_of(7) {
                u32::MAX - raw
            } else {
                raw
            });
            let mut row = block(key);
            row.terminator = Terminator::Branch {
                target: BlockId(i),
                args: vec![],
            };
            match state >> 28 {
                0 => {
                    reference.retain(|id, _| id.0 & 3 != state & 3);
                    store.retain(&reference.keys().copied().collect());
                }
                1..=5 => assert_eq!(store.remove(key), reference.remove(&key)),
                6..=9 => {
                    let present = reference.contains_key(&key);
                    let actual = store.get_or_insert_with(key, || {
                        assert!(!present);
                        row.clone()
                    });
                    assert_eq!(actual, reference.entry(key).or_insert(row));
                }
                _ => assert_eq!(store.insert(row.clone()), reference.insert(key, row)),
            }
            assert!(
                store
                    .ordered()
                    .iter()
                    .eq(reference.iter().map(|(&k, v)| (k, v)))
            );
            assert!(
                reference
                    .iter()
                    .all(|(&id, row)| store.get(id) == Some(row))
            );
        }
        let opposite = BlockStore::from(reference.into_values().rev().collect::<Vec<_>>());
        assert_eq!(opposite, store);
    }

    #[test]
    fn replacements_are_last_write_wins_and_verification_checks_the_storage_key() {
        let mut f = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let mut updated = block(f.entry_block);
        updated.terminator = Terminator::Return { values: vec![] };
        f.replace_blocks([block(f.entry_block), updated.clone()]);
        assert_eq!(f.block_count(), 1);
        assert_eq!(f.block(f.entry_block), &updated);
        verify_function(&f).unwrap();
        f.block_mut(f.entry_block).id = BlockId(2);
        assert!(
            verify_function(&f)
                .unwrap_err()
                .iter()
                .any(|e| e.message.contains("block key"))
        );
    }

    #[test]
    #[should_panic(expected = "TIR block ids exhausted")]
    fn fresh_id_cannot_wrap_to_the_entry() {
        let mut f = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        f.next_block = u32::MAX;
        f.fresh_block();
    }
}
