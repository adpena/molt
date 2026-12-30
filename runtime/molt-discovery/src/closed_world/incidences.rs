//! One value's monotone candidate/demand join for a single solve generation.
//! The caller owns value identity, scheduling and effect deduplication across
//! values. Both input sets preserve insertion order, so cursors suffice to
//! distinguish combinations already dispatched without storing their product.

use indexmap::IndexSet;
use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct OriginId(pub(crate) u32);

impl OriginId {
    fn word(self) -> u32 {
        self.0 / u64::BITS
    }
    fn bit(self) -> u64 {
        1 << (self.0 % u64::BITS)
    }
}

/// Consecutive candidates in a common word. Never sort by ID: terminal
/// observers see publication order, including across repeated words.
pub(crate) struct Run {
    word: u32,
    bits: u64,
    offsets: Range<usize>,
}

#[derive(Debug)]
pub struct Incidences<D> {
    candidates: Vec<OriginId>,
    known: HashMap<u32, u64>,
    demands: IndexSet<D>,
    joined_candidates: usize,
    joined_demands: usize,
}

impl<D> Default for Incidences<D> {
    fn default() -> Self {
        Self {
            candidates: Vec::new(),
            known: HashMap::new(),
            demands: IndexSet::new(),
            joined_candidates: 0,
            joined_demands: 0,
        }
    }
}

impl<D: Eq + Hash> Incidences<D> {
    pub(crate) fn contains(&self, id: OriginId) -> bool {
        self.known
            .get(&id.word())
            .is_some_and(|word| word & id.bit() != 0)
    }

    /// First publication of this candidate at this value.
    pub(crate) fn publish(&mut self, candidate: OriginId) -> bool {
        let known = self.known.entry(candidate.word()).or_default();
        if *known & candidate.bit() != 0 {
            return false;
        }
        *known |= candidate.bit();
        self.candidates.push(candidate);
        true
    }

    /// Build once on the first outgoing edge of a frozen rectangle.
    pub(crate) fn runs(&self, range: Range<usize>, out: &mut Vec<Run>) {
        debug_assert!(out.is_empty());
        for offset in range {
            let id = self.candidates[offset];
            if let Some(last) = out.last_mut().filter(|r| r.word == id.word()) {
                last.bits |= id.bit();
                last.offsets.end += 1;
            } else {
                out.push(Run {
                    word: id.word(),
                    bits: id.bit(),
                    offsets: offset..offset + 1,
                });
            }
        }
    }

    /// A converging path can contribute no new origins. Reject whole words
    /// before looking up individual IDs or scheduling this destination.
    pub(crate) fn receive(&mut self, source: &Self, runs: &[Run]) -> bool {
        let before = self.candidates.len();
        for run in runs {
            let known = self.known.entry(run.word).or_default();
            let delta = run.bits & !*known;
            if delta == 0 {
                continue;
            }
            *known |= delta;
            let slice = &source.candidates[run.offsets.clone()];
            if delta == run.bits {
                self.candidates.extend_from_slice(slice);
            } else {
                self.candidates
                    .extend(slice.iter().copied().filter(|id| id.bit() & delta != 0));
            }
        }
        self.candidates.len() != before
    }

    /// First registration of this semantic demand at this value.
    pub fn demand(&mut self, demand: D) -> bool {
        self.demands.insert(demand)
    }

    pub fn demands(&self) -> impl Iterator<Item = &D> {
        self.demands.iter()
    }

    pub(crate) fn candidates(&self) -> impl Iterator<Item = &OriginId> {
        self.candidates.iter()
    }

    /// Freeze both high-water marks. Appending either side during delivery
    /// cannot extend this batch or suppress the next one.
    pub(crate) fn take_delta(&mut self) -> [Rectangle; 2] {
        let old_c = std::mem::replace(&mut self.joined_candidates, self.candidates.len());
        let old_d = std::mem::replace(&mut self.joined_demands, self.demands.len());
        [
            Rectangle {
                candidates: old_c..self.joined_candidates,
                demands: 0..old_d,
            },
            Rectangle {
                candidates: 0..self.joined_candidates,
                demands: old_d..self.joined_demands,
            },
        ]
    }

    pub(crate) fn candidate(&self, index: usize) -> &OriginId {
        &self.candidates[index]
    }
    pub(crate) fn usage(&self, index: usize) -> &D {
        &self.demands[index]
    }
}

/// Offsets in append-only insertion order, never a materialized product.
pub(crate) struct Rectangle {
    pub candidates: std::ops::Range<usize>,
    pub demands: std::ops::Range<usize>,
}

#[cfg(test)]
mod tests {
    use super::{Incidences, OriginId};
    use std::collections::BTreeSet;

    #[test]
    fn every_flush_emits_the_new_part_of_the_cartesian_product() {
        // Enumerate arrival, duplicate and flush orders, including cold demands
        // awaiting a candidate and new inputs on both sides between flushes.
        for mut schedule in 0..5usize.pow(6) {
            let mut row = Incidences::default();
            let mut candidates = BTreeSet::new();
            let mut requests = BTreeSet::new();
            let mut emitted = BTreeSet::new();
            for step in 0..=6 {
                let event = if step == 6 { 4 } else { schedule % 5 };
                schedule /= 5;
                match event {
                    0 | 1 => {
                        let id = OriginId(event as u32);
                        assert_eq!(row.publish(id), candidates.insert(id));
                    }
                    2 | 3 => assert_eq!(row.demand(event), requests.insert(event)),
                    _ => {
                        for rect in row.take_delta() {
                            for d in rect.demands {
                                for c in rect.candidates.clone() {
                                    assert!(emitted.insert((*row.candidate(c), *row.usage(d))));
                                }
                            }
                        }
                        let expected = candidates
                            .iter()
                            .flat_map(|&candidate| {
                                requests.iter().map(move |&demand| (candidate, demand))
                            })
                            .collect();
                        assert_eq!(emitted, expected);
                    }
                }
            }
        }
    }

    #[test]
    fn converging_paths_preserve_first_arrival_across_word_boundaries() {
        let mut source = Incidences::<()>::default();
        let mut target = Incidences::<()>::default();
        let mut runs = Vec::new();
        for id in [63, 5, 2, 64, 65, 1, u32::MAX] {
            source.publish(OriginId(id));
        }
        for id in [5, 65, 64] {
            target.publish(OriginId(id));
        }
        source.runs(0..7, &mut runs);
        assert!(target.receive(&source, &runs));
        assert!(!target.receive(&source, &runs));
        assert_eq!(
            target.candidates().map(|id| id.0).collect::<Vec<_>>(),
            [5, 65, 64, 63, 2, 1, u32::MAX]
        );
    }
}
