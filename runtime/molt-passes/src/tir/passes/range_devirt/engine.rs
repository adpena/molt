use crate::tir::function::TirFunction;
use molt_ir::tir::decline::{Decline, DeclineSite, RangeLoopDecline, RangeLoopRefusal};

use super::super::PassStats;
use super::candidate::{RangeBounds, find_candidates};
use super::transform::{apply_transform, remove_if_unused};

pub fn run(func: &mut TirFunction) -> PassStats {
    let mut stats = PassStats::default();

    let (found, declines) = find_candidates(func);
    let mut candidates = Vec::with_capacity(found.len());
    for candidate in found {
        if candidate.step.header == func.entry_block {
            let step = &func.block(candidate.step.step_block).ops[candidate.step.step_index];
            func.declines.record(Decline::RangeLoop(RangeLoopDecline {
                site: DeclineSite::of(step),
                reason: RangeLoopRefusal::HeaderIsEntry,
            }));
        } else {
            candidates.push(candidate);
        }
    }
    for decline in declines {
        func.declines.record(Decline::RangeLoop(decline));
    }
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
        func.get_block_mut(block)
            .expect("body entry")
            .ops
            .insert(0, increment);
    }
    // Keep an indexed selection and its iterator admission at the original
    // points. The source subscript can still raise, independently of bounds.
    for candidate in &candidates {
        if let RangeBounds::Constructor { range, .. } = candidate.bounds {
            remove_if_unused(func, candidate.step.iterator, &mut stats);
            remove_if_unused(func, range, &mut stats);
        }
    }

    stats
}
