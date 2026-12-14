//! Bounds Check Elimination (BCE) pass for TIR - Tier-0 substrate **S6** consumer.
//!
//! Annotates `Index` / `StoreIndex` operations that are provably
//! bounds-check-safe by recording `ProofKind::BoundsChecked`.
//! The shared native walker selects the unchecked runtime entry for a proven
//! read. An incorrect proof can permit an out-of-bounds access.
//!
//! ## Sole proof source: the value-range analysis (S6)
//!
//! All range/length reasoning lives in the [`ValueRange`](super::value_range)
//! analysis (built on [`ScalarEvolution`](super::scev)). This pass is a thin
//! consumer: for each indexing op it asks
//! [`ValueRangeResult::proves_index_in_bounds`] (numeric `0 <= i < len`) and
//! [`ValueRangeResult::proves_index_lt_len_symbolically`] (the
//! `while i < len(c): c[i]` shape where the length is a non-constant SSA value).
//! Both queries are **conservative over-approximations**: they return `true`
//! only when safety is *proven*, and `false` on any uncertainty.
//!
//! A length fact also needs its position (HF-204): the value range names the
//! witness (the allocation or `len` read) and
//! [`length_version_live`](super::length_writer::length_version_live) checks
//! with MemorySSA that no length writer lies between the witness and the
//! access. A refusal is recorded as a `LoopFactRefusal`.
//!
//! This replaces the former in-pass `RangeFact` / `GuardFact` / `KnownLength` /
//! `AddConst` lattices (deleted): range facts, induction-variable ranges,
//! container lengths and guard narrowing are now the value-range analysis's
//! single responsibility, shared with every other range consumer.
//!
//! The loop structure still comes from the S1 [`LoopForest`] analysis (used
//! transitively inside the value-range computation), so this pass - like LICM -
//! reasons over the one sound natural-loop definition (structurally hardening
//! the old ad-hoc loop-body scan, gap-analysis item C1).

use molt_ir::deterministic_hash::HashMap;

use crate::tir::analysis::{AnalysisManager, ImmediateDoms};
use crate::tir::blocks::BlockId;
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::ProofKind;
use crate::tir::ops::OpCode;
use crate::tir::value_range::LengthWitness;
use crate::tir::values::ValueId;

use super::PassStats;
use super::length_writer::{LoopFactRefusal, length_version_live, report_refusal};
use super::memory_ssa::MemorySSA;
use super::value_range::ValueRange;

/// Bounds Check Elimination pass.
///
/// Marks `Index` / `StoreIndex` ops whose index is provably in
/// `[0, len(container))` via the value-range analysis, at a position where
/// that length still holds. Returns [`PassStats`] counting how many ops were
/// annotated (`values_changed`).
pub fn run(func: &mut TirFunction, am: &mut AnalysisManager) -> PassStats {
    let mut stats = PassStats::default();

    // The value-range analysis owns all range/length reasoning (constants,
    // induction-variable ranges from SCEV, container lengths, and edge-sensitive
    // guard narrowing). MemorySSA owns where a length still holds.
    let vr = am.get::<ValueRange>(func).clone();
    am.get::<MemorySSA>(func);
    am.get::<ImmediateDoms>(func);
    let memory = am.cached::<MemorySSA>().expect("prepared MemorySSA");
    let dominators = am
        .cached::<ImmediateDoms>()
        .expect("prepared dominator tree");

    let mut defined_at: HashMap<ValueId, (BlockId, usize)> = HashMap::default();
    for (bid, block) in func.block_entries() {
        for (op_idx, op) in block.ops.iter().enumerate() {
            for &result in &op.results {
                defined_at.insert(result, (bid, op_idx));
            }
        }
    }

    let mut proven = Vec::new();
    let mut refused: Vec<(ValueId, (BlockId, usize), LoopFactRefusal)> = Vec::new();
    let mut block_ids: Vec<BlockId> = func.block_ids().collect();
    block_ids.sort_unstable_by_key(|block| block.0);
    for &bid in &block_ids {
        for (op_idx, op) in func.block(bid).ops.iter().enumerate() {
            if op.opcode != OpCode::Index && op.opcode != OpCode::StoreIndex {
                continue;
            }
            // Idempotent: never re-mark (and never *un*-mark): a previously
            // proven-safe op stays safe.
            if op.has_proof(ProofKind::BoundsChecked) {
                continue;
            }
            let (Some(&container), Some(&index)) = (op.operands.first(), op.operands.get(1)) else {
                continue;
            };
            // BCE-only conservative proof: carrier facts are deliberately
            // excluded so a full-range raw int can never elide bounds checks.
            let Some(witness) = vr.index_bound_witness(bid, container, index) else {
                continue;
            };
            let (LengthWitness::Allocation(value) | LengthWitness::Read(value)) = witness;
            let live = defined_at
                .get(&value)
                .ok_or(LoopFactRefusal::UnplacedWitness)
                .and_then(|&site| length_version_live(dominators, memory, site, (bid, op_idx)));
            match live {
                Ok(()) => proven.push((bid, op_idx)),
                Err(refusal) => refused.push((container, (bid, op_idx), refusal)),
            }
        }
    }

    for (container, site, refusal) in refused {
        report_refusal(
            am.environment(),
            func,
            "BoundsChecked",
            container,
            site,
            refusal,
        );
    }
    for (bid, op_idx) in proven {
        func.block_mut(bid).ops[op_idx].mark_proof(ProofKind::BoundsChecked);
        stats.values_changed += 1;
    }

    stats
}
