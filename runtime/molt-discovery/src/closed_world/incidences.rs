//! One value's monotone candidate/demand join for a single solve generation.
//! The caller owns value identity, scheduling and effect deduplication across
//! values. Both input sets preserve insertion order, so cursors suffice to
//! distinguish combinations already dispatched without storing their product.

use indexmap::IndexSet;
use std::hash::Hash;

#[derive(Debug)]
pub struct Incidences<C, D> {
    candidates: IndexSet<C>,
    demands: IndexSet<D>,
    joined_candidates: usize,
    joined_demands: usize,
}

impl<C, D> Default for Incidences<C, D> {
    fn default() -> Self {
        Self {
            candidates: IndexSet::new(),
            demands: IndexSet::new(),
            joined_candidates: 0,
            joined_demands: 0,
        }
    }
}

impl<C: Eq + Hash, D: Eq + Hash> Incidences<C, D> {
    /// First publication of this candidate at this value.
    pub fn publish(&mut self, candidate: C) -> bool {
        self.candidates.insert(candidate)
    }

    /// First registration of this semantic demand at this value.
    pub fn demand(&mut self, demand: D) -> bool {
        self.demands.insert(demand)
    }

    pub fn demands(&self) -> impl Iterator<Item = &D> {
        self.demands.iter()
    }

    pub fn candidates(&self) -> impl Iterator<Item = &C> {
        self.candidates.iter()
    }

    /// Dispatch every newly enabled pair before advancing the cursors.
    /// Consequences that feed this value are queued for the next visit.
    pub fn drain(&mut self, mut dispatch: impl FnMut(&C, &D)) {
        if self.candidates.is_empty() || self.demands.is_empty() {
            return;
        }
        let new_candidates = &self.candidates[self.joined_candidates..];
        if !new_candidates.is_empty() {
            for demand in &self.demands[..self.joined_demands] {
                for candidate in new_candidates {
                    dispatch(candidate, demand);
                }
            }
        }
        for demand in &self.demands[self.joined_demands..] {
            for candidate in &self.candidates {
                dispatch(candidate, demand);
            }
        }
        self.joined_candidates = self.candidates.len();
        self.joined_demands = self.demands.len();
    }
}

#[cfg(test)]
mod tests {
    use super::Incidences;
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
                    0 | 1 => assert_eq!(row.publish(event), candidates.insert(event)),
                    2 | 3 => assert_eq!(row.demand(event), requests.insert(event)),
                    _ => {
                        row.drain(|&candidate, &demand| {
                            assert!(emitted.insert((candidate, demand)));
                        });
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
}
