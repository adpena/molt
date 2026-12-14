//! List iterator devirtualization pass.
//!
//! Transforms `for x in some_list` from the iterator protocol into direct
//! index-based access, eliminating:
//!   - iterator object heap allocation (GetIter)
//!   - per-iteration `__next__` call + StopIteration check (IterNextUnboxed)
//!   - function call overhead for each element access
//!
//! Pattern matched (in TIR):
//! ```text
//!   iter_val  = GetIter(list_val)      // list_val known to be a list
//!   ...
//!   (elem, done) = IterNextUnboxed(iter_val)   // in loop header
//!   CondBranch(done, exit, body)
//! ```
//!
//! Transformed to:
//! ```text
//!   len_val = CallBuiltin("len", list_val)
//!   Branch -> header(0)
//!   header(i):
//!     cond = Lt(i, len_val)
//!     CondBranch(cond, body, exit)
//!   body:
//!     elem = Index(list_val, i)
//!     ... original body ...
//!     next_i = Add(i, 1)
//!     Branch -> header(next_i)
//! ```
//!
//! Detection: the source of `GetIter` is considered a list if:
//!   1. `TirFunction.value_types` records a `TirType::List(_)` fact, OR
//!   2. it was produced by a structural `BuildList` op, OR
//!   3. it is a list-repeat `Mul(BuildList, count)` chain.
//!
//! This runs early in the pipeline (after range_devirt, before type refinement)
//! so downstream passes can refine the index variable and element types.
//!
//! CPython's list iterator reads the length at every step. The loop above
//! reads it once only when no op in the loop body may write the list's
//! storage, by MemorySSA ([`first_container_writer`]); otherwise the pass
//! leaves the loop on the generic iterator and records the typed
//! `LoopFactRefusal` (HF-204).

mod candidate;
mod source;
mod transform;

#[cfg(test)]
mod tests;

use crate::tir::analysis::{AnalysisManager, LoopForest};
use crate::tir::function::TirFunction;

use super::PassStats;
use super::length_writer::{LoopFactRefusal, first_container_writer, report_refusal};
use super::memory_ssa::MemorySSA;
use candidate::find_candidates;
use transform::apply_transform;

pub fn run(func: &mut TirFunction, am: &mut AnalysisManager) -> PassStats {
    let mut stats = PassStats::default();

    let candidates = find_candidates(func);
    if candidates.is_empty() {
        return stats;
    }

    // Decide every loop before rewriting any: the analyses describe the
    // function as found, and a rewrite adds only reads and scalar ops.
    am.get::<MemorySSA>(func);
    am.get::<LoopForest>(func);
    let memory = am.cached::<MemorySSA>().expect("prepared MemorySSA");
    let forest = am.cached::<LoopForest>().expect("prepared loop forest");
    let plans: Vec<_> = candidates
        .into_iter()
        .map(|candidate| {
            let step = (candidate.header_block, candidate.iter_next_idx);
            let refusal = match forest.bodies.get(&candidate.header_block) {
                Some(body) => first_container_writer(func, memory, body.iter().copied(), step)
                    .map(|(block, op_idx)| LoopFactRefusal::LengthWriter { block, op_idx }),
                None => Some(LoopFactRefusal::UnplacedWitness),
            };
            (candidate, refusal)
        })
        .collect();

    for (candidate, refusal) in &plans {
        if let Some(refusal) = refusal {
            let step = (candidate.header_block, candidate.iter_next_idx);
            report_refusal(
                am.environment(),
                func,
                "CachedLength",
                candidate.list_val,
                step,
                *refusal,
            );
        }
    }
    // A refused loop keeps the generic iterator, which reads the length at
    // every step as CPython's list iterator does.
    for (candidate, refusal) in plans {
        if refusal.is_none() {
            apply_transform(func, &candidate, &mut stats);
        }
    }

    stats
}
