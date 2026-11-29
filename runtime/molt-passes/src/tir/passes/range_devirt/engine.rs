use crate::tir::function::TirFunction;

use super::super::PassStats;
use super::candidate::find_candidates;
use super::transform::{apply_transform, remove_if_unused};

pub fn run(func: &mut TirFunction) -> PassStats {
    let mut stats = PassStats {
        name: "range_devirt",
        ..Default::default()
    };

    let candidates: Vec<_> = find_candidates(func)
        .into_iter()
        .filter(|c| c.step.header != func.entry_block)
        .collect();
    if candidates.is_empty() {
        return stats;
    }

    // Each transform rewrites its step in place and swaps its test's
    // targets, so every other candidate's coordinates stay valid until the
    // increments go in.
    let increments: Vec<_> = candidates
        .iter()
        .map(|candidate| apply_transform(func, candidate, &mut stats))
        .collect();
    for (block, increment) in increments {
        func.blocks
            .get_mut(&block)
            .expect("body entry")
            .ops
            .insert(0, increment);
    }
    // An iterator only its step read, and then a range only that iterator
    // read, are dead.
    for candidate in &candidates {
        remove_if_unused(func, candidate.step.iterator, &mut stats);
        remove_if_unused(func, candidate.range, &mut stats);
    }

    stats
}
