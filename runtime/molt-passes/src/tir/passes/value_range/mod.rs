//! Integer value-range / interval analysis (a Lazy-Value-Info analog) for TIR —
//! Tier-0 substrate **S6**.
//!
//! For each integer SSA value the analysis computes a conservative interval
//! [`IntRange`] `[lo, hi]` (saturating to the i64 domain). Ranges come from
//! constants, loop and branch facts, and bounded integer returns:
//!
//!   1. **Constants** — `ConstInt v` ⇒ `[v, v]`.
//!   2. **Scalar evolution** — a canonical induction variable `i` of
//!      `for i in range(stop)` (SCEV `AddRec {start: s0, step: +k}` with a
//!      proven trip count) ranges over `[s0, last]` where `last` is the IV's
//!      value on the final executed body iteration. This hull is success-edge
//!      scoped; the global hull also includes the final failed guard value.
//!   3. **Edge-sensitive guard narrowing** — inside the true successor of a
//!      header `CondBranch(Lt(i, n))`, `i < n`; of `Le(i, n)`, `i <= n`. These
//!      narrow the body range further (and are what proves the `while`-loop
//!      bounds cases).
//!   4. **Checked calls** — the callee's integer return interval applies to
//!      the validated successful result or its explicit success projection.
//!
//! The analysis also records **container lengths** (`BuildList`, list-repeat
//! `Mul`, and `len(c)` symbols) so [`ValueRangeResult::proves_index_in_bounds`]
//! can discharge `0 <= index < len(container)`.
//!
//! ## Soundness (a false positive is a silent OOB write)
//!
//!   * Every range op is computed in `i128` and **saturates** to
//!     [`IntRange::FULL_I64`] on overflow — never wraps.
//!   * [`proves_index_in_bounds`] is a CONSERVATIVE over-approximation: it
//!     returns `true` only when it can prove `lo >= 0` AND `hi < len` for a
//!     known length. Any uncertainty (unknown range, unknown length, partial
//!     proof) returns `false`, leaving the runtime bounds check in place.
//!   * [`fits_inline_int47`] returns `true` only when the *entire* proven range
//!     lies within the signed 47-bit inline window `[-2^46, 2^46 - 1]`.

use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
mod lengths;
mod loops;
mod propagation;
mod report;
mod transfer;

#[cfg(test)]
mod tests;

use crate::tir::analysis::{Analysis, AnalysisId, AnalysisManager, LoopForest, LoopForestResult};
use crate::tir::function::TirFunction;
use crate::tir::numeric_facts::{IntRange, ScevExpr};

use super::scev::{ScalarEvolution, ScevResult, compute_scev_with_loop_forest};
use super::value_identity::ScalarFacts;

pub use crate::tir::value_range::ValueRangeResult;
use lengths::collect_constants_and_lengths;
use loops::{
    narrow_from_header_guards, seed_bounded_recurrence_ranges, seed_counted_loop_iv_ranges,
    seed_recurrence_ranges,
};
use propagation::{narrow_loop_header_phis, propagate_op_ranges};
use report::emit_vrange_report;
pub(super) use transfer::transfer_op_range;

// Analysis registration
// ---------------------------------------------------------------------------

/// Value-range analysis marker. Cached by the [`AnalysisManager`].
pub struct ValueRange;

impl Analysis for ValueRange {
    type Result = ValueRangeResult;
    const ID: AnalysisId = AnalysisId::ValueRange;
    const CFG_SENSITIVE: bool = true;
    const OPS_SENSITIVE: bool = true;
    fn compute(func: &TirFunction) -> Self::Result {
        Self::compute_in(func, &mut AnalysisManager::new())
    }

    fn compute_in(func: &TirFunction, analyses: &mut AnalysisManager) -> Self::Result {
        compute_in_with_scalar_facts(&ScalarFacts::new(func), analyses)
    }
}

pub(super) fn compute_in_with_scalar_facts(
    facts: &ScalarFacts<'_>,
    analyses: &mut AnalysisManager,
) -> ValueRangeResult {
    analyses.get::<LoopForest>(facts.body());
    if analyses.cached::<ScalarEvolution>().is_none() {
        // Reuse this solve's scalar provenance while establishing the
        // recurrence facts consumed by both analyses.
        let forest = analyses
            .cached::<LoopForest>()
            .expect("prepared loop forest");
        let scev = compute_scev_with_loop_forest(facts, forest);
        analyses.prepopulate::<ScalarEvolution>(scev);
    }
    compute_seeded(
        analyses.environment(),
        facts,
        analyses
            .cached::<ScalarEvolution>()
            .expect("prepared scalar evolution"),
        analyses
            .cached::<LoopForest>()
            .expect("prepared loop forest"),
        None,
    )
}

// ---------------------------------------------------------------------------
// Computation
// ---------------------------------------------------------------------------

pub(crate) fn compute_with_scalar_facts(
    environment: Option<&BackendEnvironment>,
    facts: &ScalarFacts<'_>,
) -> ValueRangeResult {
    let loop_forest = facts.loops();
    let scev = compute_scev_with_loop_forest(facts, loop_forest);
    compute_seeded(environment, facts, &scev, loop_forest, None)
}

/// Compute value-range facts from the function + its scalar-evolution facts.
pub fn compute_value_range(
    environment: Option<&BackendEnvironment>,
    func: &TirFunction,
    scev: &ScevResult,
) -> ValueRangeResult {
    let loop_forest = <LoopForest as Analysis>::compute(func);
    compute_seeded(
        environment,
        &ScalarFacts::new(func),
        scev,
        &loop_forest,
        None,
    )
}

/// Preview only the arm of a loop version whose entry established a fixed
/// upper bound for these explicit lengths of its immutable string. The
/// symbolic relation between the original length and its owner survives.
pub(super) fn under_length_guard(
    environment: Option<&BackendEnvironment>,
    facts: &ScalarFacts<'_>,
    lengths: &[crate::tir::values::ValueId],
    upper: i64,
) -> ValueRangeResult {
    let forest = facts.loops();
    let scev = compute_scev_with_loop_forest(facts, forest);
    compute_seeded(environment, facts, &scev, forest, Some((lengths, upper)))
}

fn compute_seeded(
    environment: Option<&BackendEnvironment>,
    facts: &ScalarFacts<'_>,
    scev: &ScevResult,
    loop_forest: &LoopForestResult,
    guarded_lengths: Option<(&[crate::tir::values::ValueId], i64)>,
) -> ValueRangeResult {
    let func = facts.body();
    let mut result = ValueRangeResult::default();

    // This resolves pure transports and proven exact scalar views across
    // effectful publication. It grants no permission to move or remove a store.
    // New effectful edges require exact scalar provenance: this resolver also
    // carries container lengths, which a displaced finalizer may have changed.
    for (&value, &source) in facts.forwarding() {
        result.record_copy_source(value, source);
    }
    for &(success, range) in facts.checked_call_ranges() {
        result.record_global_range(success, range);
    }

    super::native_iterator::seed_projection_ranges(func, &mut result);

    // ---- constants + container lengths --------------------------------------
    collect_constants_and_lengths(func, &mut result);

    // ---- loop bodies (for IV-range placement) -------------------------------
    let loop_bodies = &loop_forest.bodies;

    // ---- global ranges from constants ---------------------------------------
    let const_facts: Vec<_> = result.const_int_facts().collect();
    for (value, constant) in const_facts {
        result.record_global_range(value, IntRange::point(constant));
    }

    if let Some((lengths, upper)) = guarded_lengths {
        for &length in lengths {
            result.record_global_range(length, IntRange::new(0, upper));
        }
    }

    // Freeze a genuinely phi-independent baseline before any recurrence or
    // guard facts exist. Header narrowing may consume only this baseline;
    // otherwise a guarded update could circularly prove its own header phi.
    let mut independent = result.clone();
    propagate_op_ranges(func, &mut independent);
    let guards = super::counted_loop::LoopGuardContext::new(func);

    // ---- IV ranges from SCEV ------------------------------------------------
    // For each loop header with a canonical IV (AddRec) and a known trip count,
    // use the same global/body placement contract as the counted fallback.
    for &header in scev.headers() {
        let Some(body) = loop_bodies.get(&header) else {
            continue;
        };
        let Some(guard) = guards.material_guard(func, header, body) else {
            continue;
        };
        // Even an unknown-trip monotone fact requires a complete recurrence
        // payload. An exceptional header entry cannot inherit normal phi args.
        if !guards.recurrence_is_guarded(func, header, body, &guard) {
            continue;
        }
        // Find the header's IV: the header block-arg whose SCEV is an AddRec
        // over this header.
        let Some(header_block) = func.get_block(header) else {
            continue;
        };
        for arg in &header_block.args {
            let iv = arg.id;
            let ScevExpr::AddRec {
                start,
                step,
                loop_header,
            } = scev.scev_of(iv)
            else {
                continue;
            };
            if loop_header != header {
                continue;
            }
            let (Some(s0), Some(k)) = (start.as_constant(), step.as_constant()) else {
                continue;
            };
            let trip = scev.trip_count(header);
            seed_recurrence_ranges(&mut result, iv, s0, k, &trip, &guard.success_blocks);
        }
    }

    // ---- IV ranges from the counted-loop recognizer -------------------------
    // SCEV only forms an `AddRec` when the IV increment carries `no_signed_wrap`.
    // The frontend lowers `for i in range(C):` / `for i in range(start, stop):`
    // directly to a counted *arithmetic* loop (no `CallBuiltin("range")` iterator
    // for `range_devirt` to match, and its `Add(iv, step)` is NOT nsw-tagged), so
    // SCEV gives that IV no recurrence and the loop above places no fact. The
    // canonical counted-loop recognizer ([`counted_loop::recognize_counted_loop`])
    // proves `start` / `step` / `trip_count` as *constants* directly from the
    // constant loop guard `Lt(iv, stop_const)` — independent of the nsw tag and
    // of wrap concerns (a bounded constant trip count gives an exact closed-form
    // last value). We seed the IV's range from that descriptor for any header SCEV
    // left un-ranged. This is the producer that unblocks SROA's hot-loop field
    // promotion on the dominant `for i in range(C): obj.field = <i-derived>` shape.
    seed_counted_loop_iv_ranges(environment, facts, loop_forest, &mut result);

    // ---- bounded-step recurrences -------------------------------------------
    // A header phi stepped by a bounded value each iteration (`i += 1`,
    // `total += i & 7`) is bounded by its start, its step and the most back
    // edges the loop's guard allows, all read from the phi-free baseline.
    seed_bounded_recurrence_ranges(func, loop_bodies, &guards, &independent, &mut result);

    // Guard-success facts must precede site-aware op propagation. They never
    // apply to the guard itself, its prefix, or an exceptional bypass.
    narrow_from_header_guards(func, loop_bodies, &guards, &independent, &mut result);

    // ---- forward transfer-function propagation ------------------------------
    // Compute ranges for op-defined values (`i + 1`, `i & 15`, `i % 4`, `i >> 2`,
    // …) from their operands' already-proven ranges at the definition site. This is the
    // producer that lets a value DERIVED from an induction variable — not just
    // the IV itself — be proven inline (the SROA hot-loop field-promotion gap).
    //
    // This sweep may use recurrence and guard facts. It is deliberately NOT
    // the evidence for phi narrowing: that reads the independent snapshot
    // frozen before either kind of fact was installed.
    propagate_op_ranges(func, &mut result);

    // ---- loop-header phi-range narrowing ------------------------------------
    // Narrow a loop-header phi to the JOIN of its incoming-edge ranges when every
    // incoming range is phi-INDEPENDENT (a bounded interior range proven by the
    // pre-recurrence FULL-phi snapshot). The licensing structure is a re-bounding op on the
    // back edge — a
    // `x & const_mask` makes the carried value's range `[0, mask]` REGARDLESS of
    // the phi, so a masked-shift accumulator (`s = (s << 1) & MASK`) recovers its
    // raw-i64 lane. An unbounded accumulator (`total = total + i`, `acc = acc <<
    // 1`) has a FULL back-edge range under the FULL-phi sweep, so it is never
    // narrowed (the mandatory bigint soundness gate). After narrowing, re-run the
    // forward sweep so values DERIVED from the now-narrowed phi (`s << 1`) are
    // ranged too — the producer that actually feeds the raw-i64 seed.
    if narrow_loop_header_phis(func, loop_bodies, &independent, &mut result) {
        propagate_op_ranges(func, &mut result);
    }

    // Producer-evidence instrument (`MOLT_VRANGE_REPORT=1`): per-function dump of
    // the proven loop-header IV recurrence + every global integer range, to the
    // debug-artifact channel. The sibling of `MOLT_SROA_REPORT`/`MOLT_MEMGVN_REPORT`
    // — used to verify the IV-range seed and transfer-function precision fire on
    // real code (a `fits_inline_int47=false` here explains a refused SROA there).
    if let Some(environment) = environment.filter(|env| env.enabled(BackendEnv::MOLT_VRANGE_REPORT))
    {
        emit_vrange_report(environment, func, scev, loop_bodies, &result);
    }

    result
}
