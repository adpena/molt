//! Pass manager for the TIR optimization pipeline (Tier-0 substrate **S1**).
//!
//! Replaces the former monolithic `run_pipeline` linear sequence with a
//! uniform [`TirPass`] abstraction threaded through a per-function
//! [`AnalysisManager`](crate::tir::analysis::AnalysisManager). Each pass
//! declares a [`Mutates`] class; after any pass that may change the CFG, the
//! [`PassManager`] invalidates every CFG-sensitive analysis so the next pass
//! recomputes against the new shape.
//!
//! The default pipeline ([`build_default_pipeline`]) preserves the exact
//! optimization-pass order, the snapshot/restore-on-zero-delta behavior, and the
//! post-pipeline `verify_function` of the legacy `run_pipeline`. RC
//! drop-insertion now runs in a separate terminal phase
//! ([`build_drop_pipeline`]) after module transforms.
//!
//! ## Invalidation soundness (the critical contract)
//!
//! A stale cached dominator tree after a CFG mutation is a **miscompile**. The
//! design is FAIL-CLOSED:
//!
//! * [`Mutates`] defaults to `Cfg` (the most conservative class) — a pass that
//!   forgets to declare its mutation class over-invalidates (a redundant
//!   recompute), never under-invalidates.
//! * After every pass whose class is `Mutates::Cfg`, the manager calls
//!   [`AnalysisManager::invalidate_cfg`](crate::tir::analysis::AnalysisManager::invalidate_cfg),
//!   dropping all CFG-sensitive analyses atomically.
//! * `Mutates::OpsOnly` (rewrites op operands/attrs but never changes the block
//!   set, edges, or terminators) and `Mutates::ReadOnly` (pure analysis/marking
//!   passes) do NOT invalidate the CFG analyses — their results stay valid.
//!
//! ## Debug self-check: `MOLT_VERIFY_ANALYSIS=1`
//!
//! When the env var is set, after EVERY pass the manager recomputes each
//! CFG-sensitive analysis from a fresh manager and asserts it equals the cached
//! value. This catches the soundness-fatal case where a pass mutates the CFG
//! but is mis-declared `OpsOnly`/`ReadOnly`: the cached analysis would diverge
//! from a fresh recompute and the assert fires immediately, pinning the
//! offending pass. (Off by default — it doubles analysis cost.)

use super::analysis::{
    AnalysisManager, DefMap, DomChildren, ExecReachable, ImmediateDoms, LoopForest, PredMap,
    StrictReachable,
};
use super::function::TirFunction;
use super::op_kinds_generated::SimpleIrRuntimeRequirements;
use super::passes::{self, PassStats};
use super::target_info::TargetInfo;
use molt_ir::backend_environment::{self as backend_env, BackendEnv};

pub(crate) fn trace_func_enabled(name: &str) -> bool {
    backend_env::var(BackendEnv::MOLT_TIR_TRACE_FUNC)
        .ok()
        .is_some_and(|filter| filter == "1" || name.contains(&filter))
}

fn function_op_count(func: &TirFunction) -> usize {
    func.blocks.values().map(|block| block.ops.len()).sum()
}

/// Whether the RC drop-insertion pass (design 20) is sound to run for a given
/// backend. See the activation note in [`build_default_pipeline`] for the full
/// rationale; the short version is: a backend qualifies iff it consumes the
/// inserted `DecRef`/`IncRef` ops by SSA-value identity (or a 1:1 value↔slot
/// mapping) AND runs no competing automatic temp-refcount mechanism that would
/// double-release the same values.
///
/// Cranelift and LLVM lower the final body's explicit SSA ownership
/// operations. This also covers LLVM's wasm32 target. The carrier plan
/// preserves a boxed phi when any reachable incoming may hold a heap value.
///
/// Activation reads the target plan's claim rather than a backend list: the
/// pass runs exactly where the plan claims deterministic Python lifetimes, the
/// generated `DETERMINISTIC_LIFETIME` runtime capability. The drop plane is
/// also the one consumer of parameter and argument custody (design 20 §1.6),
/// so custody moves references on exactly the targets that claim Python
/// lifetimes. The `Rust` and `Mlir` source targets claim none either.
const fn target_uses_tir_drop_insertion(target_info: &TargetInfo) -> bool {
    target_info
        .supported_runtime_semantics
        .contains(SimpleIrRuntimeRequirements::DETERMINISTIC_LIFETIME)
}

/// How a pass may mutate the function — drives analysis invalidation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mutates {
    /// May change the block set, CFG edges, or terminators. The PassManager
    /// invalidates all CFG-sensitive analyses afterward. This is the safe
    /// default for any pass whose mutation profile is uncertain.
    Cfg,
    /// Rewrites op operands/results/attrs in place — and may add/remove ops
    /// *within* a block — but never changes the block set, CFG edges, or
    /// terminators. The dominator/pred/reachability/loop-forest analyses stay
    /// valid; the ops-sensitive [`DefMap`](crate::tir::analysis::DefMap) is
    /// invalidated.
    ///
    /// CRITICAL INVARIANT: an `OpsOnly` pass MUST NOT add or remove an op that
    /// carries an exception transfer edge (`CheckException`/`TryStart`) or
    /// mutates the exception-region stack (`TryEnd`/`StateBlockStart`/
    /// `StateBlockEnd`). Transfer edges are part of the exception-augmented CFG
    /// the dominator analyses are built over; stack markers are lifetime
    /// boundaries even when they are not CFG edges. A pass that touches them,
    /// removes a whole block, redirects an edge, or rewrites a terminator is
    /// `Cfg`, not `OpsOnly`. The default-pipeline `OpsOnly` passes are verified
    /// to honor this (they only remove IncRef/DecRef/arithmetic/copy ops).
    OpsOnly,
    /// Pure analysis or attribute marking — does not change executable IR at
    /// all (e.g. BCE adds a `bce_safe` attr; reuse marks metadata).
    ReadOnly,
}

/// A uniform optimization pass over a [`TirFunction`].
pub trait TirPass {
    /// Stable pass name (matches the legacy `PassStats.name`).
    fn name(&self) -> &'static str;

    /// What this pass may mutate — drives CFG-analysis invalidation. Default is
    /// the conservative `Cfg` (fail-closed: over-invalidate, never under).
    fn mutation_class(&self) -> Mutates {
        Mutates::Cfg
    }

    /// Run the pass, returning its stats. The [`AnalysisManager`] provides
    /// cached dominators / pred map / reachability / loop forest / def map; the
    /// [`TargetInfo`] is the unified cost model (Tier-0 S2) the pass consults
    /// for every profitability decision instead of a hardcoded constant.
    fn run(&self, func: &mut TirFunction, am: &mut AnalysisManager, tti: &TargetInfo) -> PassStats;
}

/// Adapter wrapping a legacy `fn(&mut TirFunction) -> PassStats` (or a closure
/// taking the AnalysisManager / TargetInfo) as a [`TirPass`] with an explicit
/// mutation class. The function pointer form keeps the pipeline table compact
/// and branch-predictable.
struct FnPass {
    name: &'static str,
    mutates: Mutates,
    run: fn(&mut TirFunction, &mut AnalysisManager, &TargetInfo) -> PassStats,
}

impl TirPass for FnPass {
    fn name(&self) -> &'static str {
        self.name
    }
    fn mutation_class(&self) -> Mutates {
        self.mutates
    }
    fn run(&self, func: &mut TirFunction, am: &mut AnalysisManager, tti: &TargetInfo) -> PassStats {
        (self.run)(func, am, tti)
    }
}

/// Construct an [`FnPass`] boxed as `dyn TirPass`.
fn pass(
    name: &'static str,
    mutates: Mutates,
    run: fn(&mut TirFunction, &mut AnalysisManager, &TargetInfo) -> PassStats,
) -> Box<dyn TirPass> {
    Box::new(FnPass { name, mutates, run })
}

/// The TIR pass pipeline: an ordered list of passes, the unified cost model
/// (Tier-0 S2), plus the analysis manager threading and invalidation logic.
pub struct PassManager {
    passes: Vec<Box<dyn TirPass>>,
    /// The cost model threaded to every pass's `run`. Owned by the manager so a
    /// single per-(target, profile) instance drives every profitability
    /// decision in the pipeline.
    target_info: TargetInfo,
    /// The contracts debug builds check after every mutating pass.
    contracts: &'static [Contract],
}

impl PassManager {
    pub fn new(passes: Vec<Box<dyn TirPass>>, target_info: TargetInfo) -> Self {
        Self {
            passes,
            target_info,
            contracts: &Contract::ALL,
        }
    }

    /// The cost model this manager threads to its passes.
    pub fn target_info(&self) -> &TargetInfo {
        &self.target_info
    }

    /// Pass names in pipeline order (test/diagnostic aid).
    pub fn pass_names(&self) -> Vec<&'static str> {
        self.passes.iter().map(|p| p.name()).collect()
    }

    /// Run every pass on `func`, threading a fresh [`AnalysisManager`].
    ///
    /// Mirrors the legacy `run_pipeline` exactly: snapshot before mutation,
    /// run all passes recording stats, restore the snapshot on zero net delta,
    /// dump pre/post TIR when requested, and panic if post-pipeline
    /// verification fails.
    pub fn run(&self, func: &mut TirFunction) -> Vec<PassStats> {
        let verify_analysis =
            backend_env::var(BackendEnv::MOLT_VERIFY_ANALYSIS).as_deref() == Ok("1");
        self.run_inner(func, verify_analysis)
    }

    /// Run the pipeline with the `molt-check` TIR translation validator forced
    /// on, independent of process-global env. Fuzzers and tests use this path
    /// to exercise the same pass-seam invariant that the JSONL validation lane
    /// consumes.
    pub fn run_with_translation_validation(&self, func: &mut TirFunction) -> Vec<PassStats> {
        self.run_inner_with_options(func, false, true)
    }

    /// Pipeline body with the per-pass analysis self-check explicitly
    /// controlled (rather than read from the process-global env), so tests can
    /// force it on deterministically without racing other parallel tests.
    fn run_inner(&self, func: &mut TirFunction, verify_analysis: bool) -> Vec<PassStats> {
        self.run_inner_with_options(func, verify_analysis, false)
    }

    fn run_inner_with_options(
        &self,
        func: &mut TirFunction,
        verify_analysis: bool,
        force_translation_validation: bool,
    ) -> Vec<PassStats> {
        // Snapshot BEFORE any mutation so unchanged pipelines lower the
        // original IR structurally without pass-induced metadata drift.
        let snapshot = func.clone();

        let mut stats = Vec::with_capacity(passes::PIPELINE_PASS_CAPACITY_HINT);

        let has_loop_role = !func.loop_roles.is_empty();
        let dump_tir = backend_env::var(BackendEnv::MOLT_DUMP_IR).is_ok()
            || backend_env::var(BackendEnv::TIR_DUMP).is_ok();
        if has_loop_role && dump_tir {
            dump_tir_artifact(func, "pre", &[]);
        }

        let emit_pass_delta = super::pass_delta::emit_enabled();
        let validate_translation =
            force_translation_validation || super::translation_validator::enabled();
        let capture_pass_facts = emit_pass_delta || validate_translation;
        let mut pass_delta_before =
            capture_pass_facts.then(|| super::pass_delta::FactProfile::capture(func));

        let mut am = AnalysisManager::new();
        // `None` in release builds; in debug builds, which post-pipeline
        // contracts the IR met before the next pass. A contract the pipeline
        // has not yet established blames no pass.
        let mut held = cfg!(debug_assertions).then(|| {
            self.contracts
                .iter()
                .map(|c| c.violation(func, &self.target_info).is_none())
                .collect::<Vec<_>>()
        });

        for p in &self.passes {
            let before_delta = pass_delta_before.take();
            let trace_this = trace_func_enabled(&func.name);
            if trace_this {
                eprintln!(
                    "[TIR-PASS] {} before {}: blocks={} ops={}",
                    func.name,
                    p.name(),
                    func.blocks.len(),
                    function_op_count(func),
                );
            }
            let started = std::time::Instant::now();
            let mut stat = p.run(func, &mut am, &self.target_info);
            stat.elapsed = started.elapsed();
            stat.name = p.name();
            if trace_this {
                eprintln!(
                    "[TIR-PASS] {} after {}: blocks={} ops={} changed={} removed={} added={} facts={} elapsed={:.2?}",
                    func.name,
                    p.name(),
                    func.blocks.len(),
                    function_op_count(func),
                    stat.values_changed,
                    stat.ops_removed,
                    stat.ops_added,
                    stat.facts_changed,
                    stat.elapsed,
                );
            }

            // Invalidate analyses according to the pass's mutation class.
            // FAIL-CLOSED: `Cfg` drops every CFG- and ops-sensitive analysis;
            // `OpsOnly` drops ops-sensitive analyses (def map) while keeping the
            // CFG-structure analyses (op rewrites don't change edges, and the
            // OpsOnly passes provably never add/remove exception-edge-bearing
            // ops — see `build_default_pipeline`); `ReadOnly` keeps everything.
            let mutation_class = p.mutation_class();
            match mutation_class {
                Mutates::Cfg => am.invalidate_cfg(),
                Mutates::OpsOnly => am.invalidate_ops(),
                Mutates::ReadOnly => {}
            }

            // Debug soundness self-check: every still-cached CFG-sensitive
            // analysis must equal a fresh recompute. A pass that mutated the
            // CFG but declared OpsOnly/ReadOnly would diverge here.
            if verify_analysis {
                assert_analyses_fresh(func, &mut am, p.name());
            }

            // Debug builds (the dev backend daemon and `cargo test`) check
            // the IR contracts after every pass that may mutate: once the IR
            // verifies, a pass that breaks it fails under its own name.
            // Release builds keep the single post-pipeline check below.
            if let Some(held) = held.as_mut()
                && mutation_class != Mutates::ReadOnly
            {
                for (contract, held) in self.contracts.iter().zip(held.iter_mut()) {
                    match contract.violation(func, &self.target_info) {
                        Some((phase, message)) if *held => {
                            if dump_tir {
                                dump_tir_artifact(func, phase, &stats);
                            }
                            panic!("[TIR] pass '{}' {message}", p.name());
                        }
                        violation => *held = violation.is_none(),
                    }
                }
                if trace_this {
                    let held: Vec<_> = self.contracts.iter().zip(held.iter()).collect();
                    eprintln!("[TIR-CONTRACT] {} after {}: {held:?}", func.name, p.name());
                }
            }

            if let Some(before) = before_delta {
                let after = super::pass_delta::FactProfile::capture(func);
                let translation_validation =
                    super::translation_validator::validate_repr_lattice_monotonic(
                        &before.value_reprs,
                        &after.value_reprs,
                    );
                if emit_pass_delta {
                    super::pass_delta::emit_pass_delta(
                        func,
                        p.name(),
                        mutation_class,
                        &self.target_info,
                        &stat,
                        &before,
                        &after,
                        &translation_validation,
                    );
                }
                if validate_translation && !translation_validation.passed {
                    panic!(
                        "{}",
                        translation_validation.panic_message(&func.name, p.name())
                    );
                }
                pass_delta_before = Some(after);
            }

            stats.push(stat);
        }

        let total_changes: usize = stats.iter().map(PassStats::total_changes).sum();
        if total_changes == 0 {
            *func = snapshot;
        }

        if has_loop_role && dump_tir {
            dump_tir_artifact(func, "post", &stats);
        }

        let trace_verify = trace_func_enabled(&func.name);
        if trace_verify {
            eprintln!(
                "[TIR-VERIFY] {} before verify_function: blocks={} ops={}",
                func.name,
                func.blocks.len(),
                function_op_count(func),
            );
        }
        if let Err(errors) = super::verify::verify_function(func) {
            if dump_tir {
                dump_tir_artifact(func, "verify_error", &stats);
            }
            panic!(
                "[TIR] verification failed after optimization of '{}': {:?}",
                func.name, errors
            );
        }
        if trace_verify {
            eprintln!("[TIR-VERIFY] {} after verify_function", func.name);
            eprintln!("[TIR-VERIFY] {} before verify_exception_regions", func.name);
        }
        if let Err(diagnostics) = super::exception_regions::verify_exception_regions(func) {
            if dump_tir {
                dump_tir_artifact(func, "exception_region_error", &stats);
            }
            panic!(
                "[TIR] exception-region verification failed after optimization of '{}': {:?}",
                func.name, diagnostics
            );
        }
        if trace_verify {
            eprintln!("[TIR-VERIFY] {} after verify_exception_regions", func.name);
        }

        if backend_env::var(BackendEnv::TIR_OPT_STATS).as_deref() == Ok("1") {
            for s in &stats {
                eprintln!(
                    "[TIR] {}: {} values changed, {} ops removed, {} ops added, {} facts changed, {:?}",
                    s.name,
                    s.values_changed,
                    s.ops_removed,
                    s.ops_added,
                    s.facts_changed,
                    s.elapsed
                );
            }
        }

        stats
    }
}

/// Whether a body enters the default pipeline for the first time or again
/// after its first optimization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineEntry {
    /// A freshly lifted body: every pass runs.
    First,
    /// A body the pipeline already optimized, which a module transform
    /// changed (type flow, frame elision, inliner, generator fusion, slot
    /// promotion; [`crate::tir::passes::reoptimize`]). Async-work
    /// polls were placed on its first entry and their marks persist
    /// (`check_exception_elim` preserves them); the placement pass reads
    /// pre-SSA loop shape that the first run's later passes rewrite, so it
    /// does not run again.
    Reoptimize,
}

/// The default pipeline for a body's first entry.
pub fn build_default_pipeline(target_info: TargetInfo) -> PassManager {
    build_default_pipeline_for(target_info, PipelineEntry::First)
}

/// Build the default 30-pass optimization pipeline in the canonical order.
///
/// ## RC drop insertion runs in a SEPARATE final phase — NOT here (round-7)
///
/// The two RC drop-insertion passes (`drop_insertion` + `refcount_elim_post`,
/// design 20) are deliberately NOT part of this pipeline. They run ONCE per
/// function in [`build_drop_pipeline`], invoked by
/// [`crate::tir::module_phase::run_module_pipeline`] as its terminal step —
/// AFTER the E1 inliner and module-slot promotion (and the per-caller / per-
/// promoted re-optimizations those run through THIS pipeline). The reason is
/// structural and load-bearing:
///
/// `module_slot_promotion` hoists a module-global accumulator out of the module
/// dict into a register-carried loop phi (the `total = inc(total)` benchmark
/// shape). Its profitability/soundness gate REFUSES to promote a slot whose loop
/// body contains a refcount barrier op (`DecRef`/`IncRef`) — a finalizer running
/// during the decrement could observe the half-updated slot, so promoting across
/// it is unsound. If drop insertion ran inside this pipeline (at per-function
/// step-1, or inside the inliner's per-caller re-opt), it would seed those
/// `DecRef`/`IncRef` ops into the loop BEFORE promotion runs, and promotion would
/// refuse every module-global accumulator — leaving a per-iteration
/// `module_get_attr` / `module_set_attr` / `dec_ref` round-trip that is ~5×
/// slower than the promoted register flow. Running drops as the FINAL phase, once
/// all module transforms have settled the IR, lets promotion see the clean loop
/// and lets drops land on the final (promoted) shape. This is design 20 §2.1's
/// intent ("runs LAST … so SSA, repr facts, and liveness are all final") made
/// whole-program-correct: LAST means after the module phase, not merely last
/// within one per-function pipeline invocation.
///
/// Phase ordering rationale (unchanged from the legacy pipeline):
/// * **Lowering** devirtualizes iterators/ranges and unrolls fixed-trip loops,
///   exposing concrete control flow to later phases.
/// * **Canonicalization** runs twice (instcombine pattern): once pre-type, once
///   post-unboxing.
/// * **Redundancy** (GVN, LICM) runs after canonicalization and type settling.
/// * **Memory** (escape, refcount, dead-store) runs after redundancy.
/// * **Value** specialization runs late so it sees the final type lattice.
/// * **Cleanup** (check-exception elim, copy-prop, DCE) runs last. Block-arg
///   pruning deliberately runs only in the terminal drop pipeline, after RC
///   ownership transfer facts have been settled; pruning phi payloads before
///   drop insertion would delete ownership-only edge boundaries before the
///   one phase that can place their release.
///
/// Mutation classes (each verified against the pass body):
/// * `Cfg` — may add/remove blocks, redirect edges, or rewrite terminators:
///   tuple_unroll (clones a loop body per item), range_devirt, iter_devirt, pair_unpack (deletes an exception observation),
///   loop_unroll, licm (preheader insertion), sccp (branch
///   fold), slice_reverse (splits a statement's chain), branchless_count (folds a CondBranch cond-block to a Branch and
///   removes the then/else blocks), check_exception_elim (drops blocks), dce
///   (block removal).
/// * `OpsOnly` — rewrites/removes ops within blocks, never an exception-edge
///   op or terminator: canonicalize (×2), unboxing, gvn, refcount_elim,
///   dead_store_elim, strength_reduction, fast_math, copy_prop,
///   tuple_scalarize.
/// * `ReadOnly` — only marks attrs/metadata, no executable-IR change: bce
///   (`bce_safe` attr), vectorize, polyhedral.
pub fn build_default_pipeline_for(target_info: TargetInfo, entry: PipelineEntry) -> PassManager {
    use Mutates::*;
    // The `am`/`tti`-ignoring adapters wrap legacy passes that consume neither
    // the analysis manager nor the cost model; the analysis-consuming passes
    // take `am` and the cost-model-consuming passes take `tti` through their
    // migrated `run` signatures.
    let mut passes: Vec<Box<dyn TirPass>> = vec![
        // ── Lowering ────────────────────────────────────────────────
        // A loop over a function-built tuple becomes one body per item, so
        // each item's producer reaches the loops that iterate it.
        pass("tuple_unroll", Cfg, |f, _am, _tti| {
            passes::tuple_unroll::run(f)
        }),
        pass("range_devirt", Cfg, |f, _am, _tti| {
            passes::range_devirt::run(f)
        }),
        // A raise its own function catches branches to its handler (HF-906).
        pass("local_raise_transfer", Cfg, |f, _am, tti| {
            passes::local_raise_transfer::run(f, tti)
        }),
        pass("iter_devirt", Cfg, |f, _am, _tti| {
            passes::iter_devirt::run(f)
        }),
        // After both devirtualizations: list, tuple-list and range loops keep
        // their index form; any other two-target loop steps and unpacks in one
        // call when its item is unobservable (call_anatomy.md 4.5a).
        pass("pair_unpack", Cfg, |f, _am, _tti| {
            passes::pair_unpack::run(f)
        }),
        pass("tuple_scalarize", OpsOnly, |f, _am, _tti| {
            passes::deforestation::run_tuple_scalarize(f)
        }),
        pass("loop_unroll", Cfg, |f, _am, tti| {
            passes::loop_unroll::run(f, tti)
        }),
        // ── Canonicalization (phase 1) ──────────────────────────────
        pass("canonicalize", OpsOnly, |f, _am, _tti| {
            passes::canonicalize::run(f)
        }),
        // ── Type-directed optimization ──────────────────────────────
        pass("unboxing", OpsOnly, |f, _am, _tti| passes::unboxing::run(f)),
        // ── Canonicalization (phase 2) ──────────────────────────────
        pass("canonicalize_post", OpsOnly, |f, _am, _tti| {
            passes::canonicalize::run(f)
        }),
        // ── Global redundancy elimination ───────────────────────────
        pass("gvn", OpsOnly, |f, am, _tti| passes::gvn::run(f, am)),
        pass("licm", Cfg, |f, am, _tti| passes::licm::run(f, am)),
        // ── Memory optimization ─────────────────────────────────────
        pass("refcount_elim", OpsOnly, |f, am, _tti| {
            passes::refcount_elim::run(f, am)
        }),
        pass("dead_store_elim", OpsOnly, |f, am, _tti| {
            passes::dead_store_elim::run(f, am)
        }),
        // MemGVN consumes MemorySSA (built on the physical Field alias
        // regions) to forward stores into proven-pure typed-slot loads and dedup
        // redundant loads. Placed AFTER dead_store_elim so it sees the final set
        // of live stores. OpsOnly: replaces a load with a Copy in place, an
        // owned alias that keeps the load's reference unless the value is raw.
        pass("mem_gvn", OpsOnly, |f, am, _tti| {
            passes::mem_gvn::run(f, am)
        }),
        // Whole-object scalar replacement follows load forwarding and deletes
        // callback-free allocation/alias/store/RC operations atomically. Class
        // construction remains observable; no later DCE is needed for ownership.
        pass("sroa", OpsOnly, |f, am, _tti| passes::sroa::run(f, am)),
        // ── Value optimization ──────────────────────────────────────
        pass("sccp", Cfg, |f, _am, _tti| passes::sccp::run(f)),
        pass("strength_reduction", OpsOnly, |f, _am, _tti| {
            passes::strength_reduction::run(f)
        }),
        // A slice store of a reversed slice of the same list, over a range
        // the bounds prove equal, becomes one in-place reverse.
        pass("slice_reverse", Cfg, |f, _am, tti| {
            if tti.lowering.list_reverse_slice {
                passes::slice_reverse::run(f)
            } else {
                PassStats {
                    name: "slice_reverse",
                    ..Default::default()
                }
            }
        }),
        pass("fast_math", OpsOnly, |f, _am, _tti| {
            passes::fast_math::run(f)
        }),
        // branchless_count rewrites a `CondBranch` cond-block into a `Branch`
        // and removes the then/else blocks → CFG mutation. Gated by the cost
        // model's branchless-rewrite profitability query.
        pass("branchless_count", Cfg, |f, _am, tti| {
            passes::branchless_count::run(f, tti)
        }),
        pass("bce", ReadOnly, |f, am, _tti| passes::bce::run(f, am)),
        pass("vectorize", ReadOnly, |f, am, tti| {
            passes::vectorize::run(f, am, tti)
        }),
        pass("polyhedral", ReadOnly, |f, am, tti| {
            passes::polyhedral::run(f, am, tti)
        }),
    ];
    // ── Cleanup ─────────────────────────────────────────────────
    if entry == PipelineEntry::First {
        passes.push(pass("async_work_poll", Cfg, |f, am, tti| {
            if tti.supports_pending_call_eval_breaker_poll() {
                passes::async_work_poll::run(f, am)
            } else {
                PassStats {
                    name: "async_work_poll",
                    ..Default::default()
                }
            }
        }));
    }
    passes.extend([
        // The first entry has placed its async polls. Give subsequent exact
        // type flow the recovered SSA input before it visits the callee.
        pass("frame_home_forwarding", OpsOnly, |f, am, _tti| {
            passes::frame_home_placement::forward_loads(f, am)
        }),
        pass("check_exception_elim", Cfg, |f, _am, _tti| {
            passes::check_exception_elim::run(f)
        }),
        // checked_int_loops versions accumulator loops after the value
        // optimizations have settled the loop body, and before copy_prop/dce
        // clean up the copies the split leaves.
        pass("checked_int_loops", Cfg, |f, am, tti| {
            passes::checked_int_loops::run(
                f,
                am,
                tti.lowering.final_lowering == super::target_info::FinalLowering::FinalTir,
            )
        }),
        pass("copy_prop", OpsOnly, |f, _am, _tti| {
            passes::copy_prop::run(f)
        }),
        pass("dce", Cfg, |f, _am, _tti| passes::dce::run(f)),
        // NOTE: RC drop insertion (`drop_insertion` + `refcount_elim_post`,
        // design 20) is NOT here. It runs in a SEPARATE terminal phase
        // ([`build_drop_pipeline`], invoked by `run_module_pipeline` after the
        // module transforms) so it cannot defeat `module_slot_promotion`. See
        // the `build_default_pipeline` doc comment for the full rationale.
    ]);
    PassManager::new(passes, target_info)
}

/// Compiled module global slot sites (call_anatomy.md 4.5): rewrite each
/// stamped global read and store, then merge each module's per-activation
/// base (GVN) and hoist it out of loops (LICM). Runs on every target whose
/// backend lowers `GlobalSlotGet`, before the late lowering stage and drops.
pub fn run_global_slot_sites(func: &mut TirFunction, target_info: &TargetInfo) -> bool {
    use Mutates::*;
    if !target_info.lowering.module_global_slots
        || passes::global_slot_sites::run(func).total_changes() == 0
    {
        return false;
    }
    let cleanup: Vec<Box<dyn TirPass>> = vec![
        pass("gvn", OpsOnly, |f, am, _tti| passes::gvn::run(f, am)),
        pass("licm", Cfg, |f, am, _tti| passes::licm::run(f, am)),
        pass("dce", Cfg, |f, _am, _tti| passes::dce::run(f)),
    ];
    PassManager::new(cleanup, target_info.clone()).run(func);
    true
}

/// The late lowering stage of TIR (HF-821), for targets whose backend consumes
/// final TIR. Expansion runs as its own pipeline, so the post-pipeline function
/// and exception-region verification checks it before anything else runs.
/// Only when it expanded an op do GVN (merging a value's repeated tag tests)
/// and DCE run; debug builds verify between them. A function without an
/// eligible op is left untouched. Returns whether the function changed.
pub fn run_late_lowering(
    func: &mut TirFunction,
    target_info: &TargetInfo,
    linkage: Option<&molt_ir::linkage_abi::FunctionSignatures>,
) -> bool {
    let targets = passes::fast_path_expansion::guarded_targets(func, linkage, &Default::default());
    run_late_lowering_with_targets(func, target_info, &targets)
}

pub(crate) fn run_late_lowering_with_targets(
    func: &mut TirFunction,
    target_info: &TargetInfo,
    targets: &passes::fast_path_expansion::GuardedTargets,
) -> bool {
    use Mutates::*;
    // The stage reads the linkage rows of this function's guarded targets, so
    // it runs directly: a registered pass is a plain function pointer.
    // A native callable becomes its primitives first; it never splits a
    // block and needs no cleanup of its own.
    let native = passes::native_call_expansion::run(func).total_changes();
    let identity = passes::value_identity::fold_forwarded_identity(func);
    let expanded = passes::fast_path_expansion::run(func, targets).total_changes();
    let placed = passes::fast_path_expansion::mark_iter_steps(func).total_changes();
    if expanded == 0 && !func.code_temperature.inline_fast_paths() {
        return native != 0 || identity || placed != 0;
    }
    let scalar_edges = passes::fast_path_expansion::prepare_scalar_edges(func);
    if expanded == 0 {
        return native != 0 || identity || placed != 0 || scalar_edges != 0;
    }
    let mut cleanup: Vec<Box<dyn TirPass>> =
        vec![pass("gvn", OpsOnly, |f, am, _tti| passes::gvn::run(f, am))];
    if cfg!(debug_assertions) {
        cleanup.push(pass(
            "verify_after_gvn",
            ReadOnly,
            verify_late_lowering_step,
        ));
    }
    cleanup.push(pass("dce", Cfg, |f, _am, _tti| passes::dce::run(f)));
    PassManager::new(cleanup, target_info.clone()).run(func);
    true
}

/// Verify-each for the late lowering stage: a debug-build pass that checks the
/// function and its exception regions and changes nothing.
fn verify_late_lowering_step(
    func: &mut TirFunction,
    _am: &mut AnalysisManager,
    _target_info: &TargetInfo,
) -> PassStats {
    if let Err(errors) = super::verify::verify_function(func) {
        panic!(
            "[TIR] late lowering left '{}' invalid: {errors:?}",
            func.name
        );
    }
    if let Err(diagnostics) = super::exception_regions::verify_exception_regions(func) {
        panic!(
            "[TIR] late lowering broke the exception regions of '{}': {diagnostics:?}",
            func.name
        );
    }
    PassStats::default()
}

/// Build the RC drop-insertion pipeline (design 20): the two passes that close
/// the whole-program expression-temporary leak, run as a SEPARATE terminal phase
/// AFTER all per-function optimization AND all module-level transforms (the E1
/// inliner + module-slot promotion + the per-caller / per-promoted re-opts those
/// run through [`build_default_pipeline`]). See `build_default_pipeline`'s doc
/// comment for why these are not part of the default pipeline.
///
/// * `drop_insertion` emits `DecRef` at each owned value's last use and `IncRef`
///   before suspension points + on borrowed phi edges (design §5). It is
///   idempotent (bails on the full-function `drop_inserted` marker, and uses a
///   separate `exception_region_drops_inserted` marker for handler-safe pre-bail
///   drops), so a function re-lifted / re-run through this phase does not
///   double-insert drops.
/// * `refcount_elim_post` then elides the balance-preserving subset of the ops it
///   placed (the deferred-RC / DecRef→Free steps are skipped post-drop — they
///   would delete the lone ownership-release DecRefs that close the leak).
/// * `block_arg_prune_post_drop` removes dead block-argument lanes and their
///   incoming edge payloads after drop insertion has settled the final CFG.
///
/// BACKEND-CONDITIONED ACTIVATION. The drop pass is sound only for backends that
/// consume its `DecRef`/`IncRef` by SSA-value identity and run no competing
/// automatic temp-RC mechanism (see [`target_uses_tir_drop_insertion`]):
///
/// Cranelift and LLVM both consume the explicit SSA ownership operations in
/// the terminal body. LLVM also emits the wasm32 target through this path.
///
/// Reusing a [`PassManager`] here (rather than calling the passes directly) keeps
/// drop insertion under the SAME analysis-invalidation soundness contract,
/// post-phase `verify_function`, and `MOLT_VERIFY_ANALYSIS=1` self-check as the
/// optimization pipeline — `drop_insertion` is `Mutates::Cfg` (it may split a
/// critical edge for the mixed-ownership-phi retain, design §5), so correct
/// invalidation matters.
pub fn build_drop_pipeline(target_info: TargetInfo) -> PassManager {
    use Mutates::*;
    let passes: Vec<Box<dyn TirPass>> = vec![
        // `Cfg`: the mixed-ownership-phi retain (design §ownership / §5) may SPLIT
        // a critical edge (a fresh block carrying the edge-exact `IncRef`) when a
        // predecessor reaches an owned phi via multiple arcs with different args.
        // In the common single-arc case (preheader / if-arm) no edge is split and
        // the pass only inserts ops, but it is the POSSIBILITY of a split that
        // fixes the mutation class. (The straight-line / edge-dying / suspension
        // insertions remain pure op additions that carry no exception edge.)
        // First: drop insertion places the moved poll's exception-edge releases
        // and frame-home placement its home writes. Only a backend that
        // consumes final TIR lowers the boundary block (`poll_strip_mining`).
        pass("poll_strip_mining", Cfg, |f, am, tti| {
            if tti.lowering.final_lowering == super::target_info::FinalLowering::FinalTir {
                passes::poll_strip_mining::run(f, am)
            } else {
                PassStats {
                    name: "poll_strip_mining",
                    ..Default::default()
                }
            }
        }),
        // Owned bindings are placed before drop insertion (design 79, part
        // 3): the module phase's release facts now prove the stores into
        // fresh instances quiet, and drop insertion then releases each
        // binding at its last use and retains each placed write.
        pass("check_exception_elim_pre_drop", Cfg, |f, _am, tti| {
            if target_uses_tir_drop_insertion(tti) {
                let mut stats = passes::check_exception_elim::run(f);
                stats.name = "check_exception_elim_pre_drop";
                stats
            } else {
                PassStats {
                    name: "check_exception_elim_pre_drop",
                    ..Default::default()
                }
            }
        }),
        pass("frame_home_placement_owned", Cfg, |f, am, tti| {
            if target_uses_tir_drop_insertion(tti) {
                passes::frame_home_placement::run(
                    f,
                    am,
                    tti.supports_pending_call_eval_breaker_poll(),
                    passes::frame_home_placement::Bindings::Owned,
                )
            } else {
                PassStats {
                    name: "frame_home_placement_owned",
                    ..Default::default()
                }
            }
        }),
        // A quiet allocation whose only uses are field accesses and the
        // home writes placement left on cold paths becomes field values,
        // allocated only where a write materializes it (design 79, part 4).
        pass("partial_escape", Cfg, |f, _am, tti| {
            if target_uses_tir_drop_insertion(tti) {
                let mut stats = passes::partial_escape::run(f);
                // A virtualized allocation's check observes nothing now: it
                // goes, and so does the failure path placement gave it.
                if stats.ops_removed > 0 {
                    let cleanup = passes::check_exception_elim::run_post_drop(f);
                    stats.ops_removed += cleanup.ops_removed;
                }
                stats
            } else {
                PassStats {
                    name: "partial_escape",
                    ..Default::default()
                }
            }
        }),
        pass("drop_insertion", Cfg, |f, am, tti| {
            if target_uses_tir_drop_insertion(tti) {
                passes::drop_insertion::run(f, am)
            } else {
                PassStats {
                    name: "drop_insertion",
                    ..Default::default()
                }
            }
        }),
        pass("refcount_elim_post", OpsOnly, |f, am, tti| {
            if target_uses_tir_drop_insertion(tti) {
                passes::refcount_elim::run_post_drop(f, am)
            } else {
                PassStats {
                    name: "refcount_elim",
                    ..Default::default()
                }
            }
        }),
        pass("materialized_tuple_fields", OpsOnly, |f, am, tti| {
            if target_uses_tir_drop_insertion(tti) {
                passes::sroa::forward_materialized_tuple_fields(f, am)
            } else {
                PassStats {
                    name: "materialized_tuple_fields",
                    ..Default::default()
                }
            }
        }),
        // A release drop insertion placed for a quiet value runs no code.
        pass("quiet_releases", OpsOnly, |f, _am, _tti| {
            passes::release_observability::prove_quiet_releases(f)
        }),
        pass("block_arg_prune_post_drop", Cfg, |f, _am, _tti| {
            let mut stats = passes::block_arg_prune::run(f);
            stats.name = "block_arg_prune_post_drop";
            stats
        }),
        pass("check_exception_elim_post_drop", Cfg, |f, _am, _tti| {
            passes::check_exception_elim::run_post_drop(f)
        }),
        // Homes and the location word are written where a reader can run
        // (item 2). `Cfg`: a loop's poll moves to a cold block, and a loop
        // exit edge may split.
        pass("frame_home_placement", Cfg, |f, am, tti| {
            passes::frame_home_placement::run(
                f,
                am,
                tti.supports_pending_call_eval_breaker_poll(),
                passes::frame_home_placement::Bindings::Unowned,
            )
        }),
        // Last: it sees final types and inserted releases. `OpsOnly`: it
        // deletes publications and adds check attrs, never edges.
        pass("frame_location_placement", OpsOnly, |f, _am, tti| {
            if tti.lowering.cold_origin_frame_location {
                passes::frame_location_placement::run(f)
            } else {
                PassStats {
                    name: "frame_location_placement",
                    ..Default::default()
                }
            }
        }),
    ];
    // `poll_strip_mining` bounds a chunk loop's work instead of polling its
    // back edge, so async-work coverage holds only before this pipeline.
    PassManager {
        passes,
        target_info,
        contracts: &[Contract::Structure],
    }
}

// ---------------------------------------------------------------------------
// Debug self-check
// ---------------------------------------------------------------------------

/// Recompute every CFG-sensitive analysis from a fresh manager and assert it
/// equals what `am` currently has cached. Any divergence means a pass mutated
/// the CFG without declaring `Mutates::Cfg`.
fn assert_analyses_fresh(func: &TirFunction, am: &mut AnalysisManager, after_pass: &str) {
    use super::analysis::AnalysisId;

    let mut fresh = AnalysisManager::new();
    for id in AnalysisId::ALL {
        if !am.is_cached(id) {
            continue;
        }
        macro_rules! check {
            ($A:ty) => {{
                let cached = am.get::<$A>(func).clone();
                let recomputed = fresh.get::<$A>(func).clone();
                assert!(
                    cached == recomputed,
                    "[MOLT_VERIFY_ANALYSIS] stale {:?} after pass '{}' in '{}': \
                     cached analysis diverges from fresh recompute — the pass \
                     mutated the CFG but is not declared Mutates::Cfg",
                    id,
                    after_pass,
                    func.name,
                );
            }};
        }
        match id {
            AnalysisId::PredMap => check!(PredMap),
            AnalysisId::ImmediateDoms => check!(ImmediateDoms),
            AnalysisId::DomChildren => check!(DomChildren),
            AnalysisId::ExecReachable => check!(ExecReachable),
            AnalysisId::StrictReachable => check!(StrictReachable),
            AnalysisId::LoopForest => check!(LoopForest),
            AnalysisId::DefMap => check!(DefMap),
            AnalysisId::ScalarEvolution => {
                check!(super::passes::scev::ScalarEvolution)
            }
            AnalysisId::ValueRange => check!(super::passes::value_range::ValueRange),
            AnalysisId::AliasAnalysis => check!(super::passes::alias_analysis::AliasAnalysis),
            AnalysisId::MemorySSA => check!(super::passes::memory_ssa::MemorySSA),
            AnalysisId::Liveness => check!(super::passes::liveness::TirLiveness),
            // CallFacts is CFG/ops-sensitive (a deleted block/op can remove a
            // call site), so the self-check recomputes + compares it like any
            // other cached analysis. In Phase 1a nothing on the per-function
            // pipeline calls `am.get::<CallFactsAnalysis>`, so this arm is only
            // reachable once a consumer caches the (intraprocedural-floor) table;
            // the recompute is that same floor, so cached == fresh holds.
            AnalysisId::CallFacts => check!(super::call_facts::CallFactsAnalysis),
            AnalysisId::ExceptionRegions => check!(super::exception_regions::ExceptionRegions),
        }
    }
}

// ---------------------------------------------------------------------------
// TIR dump artifact (moved verbatim from the legacy run_pipeline)
// ---------------------------------------------------------------------------

/// A post-pipeline contract that debug builds check after every pass that
/// may mutate. Each is tracked on its own, so a contract the pipeline
/// establishes late blames no earlier pass.
#[derive(Clone, Copy, Debug)]
enum Contract {
    /// `verify_function` and the exception-region verifier.
    Structure,
    /// Every executable cycle services pending async work and every call
    /// return the target polls is observed (`async_work_poll::check_coverage`),
    /// on targets with pending-call polls (HF-1045).
    AsyncWorkCoverage,
}

impl Contract {
    const ALL: [Self; 2] = [Self::Structure, Self::AsyncWorkCoverage];

    /// `None` when `func` meets the contract; otherwise the dump phase and
    /// the diagnostic, worded to follow "pass 'NAME' ".
    fn violation(self, func: &TirFunction, tti: &TargetInfo) -> Option<(&'static str, String)> {
        match self {
            Self::AsyncWorkCoverage => {
                if !tti.supports_pending_call_eval_breaker_poll() {
                    return None;
                }
                super::passes::async_work_poll::check_coverage(func)
                    .err()
                    .map(|site| {
                        (
                            "async_work_coverage_error",
                            format!(
                                "broke async-work coverage of '{}': {}",
                                func.name,
                                site.describe(func)
                            ),
                        )
                    })
            }
            Self::Structure => {
                if let Err(errors) = super::verify::verify_function(func) {
                    return Some((
                        "verify_error",
                        format!("broke verification of '{}': {errors:?}", func.name),
                    ));
                }
                super::exception_regions::verify_exception_regions(func)
                    .err()
                    .map(|diagnostics| {
                        (
                            "exception_region_error",
                            format!(
                                "broke exception-region verification of '{}': {diagnostics:?}",
                                func.name
                            ),
                        )
                    })
            }
        }
    }
}

pub(crate) fn dump_tir_artifact(func: &TirFunction, phase: &str, stats: &[PassStats]) {
    let sanitized: String = func
        .name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();

    let label = if phase == "pre" {
        "PRE-OPT"
    } else {
        "POST-OPT"
    };
    let mut dump = format!(
        "// {} TIR: {} (loop_roles={:?})\n",
        label, func.name, func.loop_roles
    );
    if phase == "pre" {
        dump.push_str(&format!("// blocks: {}\n", func.blocks.len()));
    } else {
        dump.push_str(&format!(
            "// stats: {:?}\n",
            stats
                .iter()
                .map(|s| {
                    (
                        s.name,
                        s.values_changed,
                        s.ops_removed,
                        s.ops_added,
                        s.facts_changed,
                    )
                })
                .collect::<Vec<_>>()
        ));
    }

    dump.push('\n');
    dump.push_str(&super::printer::print_function(func));
    dump.push('\n');

    let _ = crate::debug_artifacts::write_debug_artifact(
        format!("tir/{}_{}.txt", sanitized, phase),
        dump,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::blocks::{LoopRole, Terminator, TirBlock};
    use crate::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
    use crate::tir::types::TirType;
    use crate::tir::values::{TirValue, ValueId};

    /// The default pipeline must preserve the EXACT canonical pass order (30
    /// `run` invocations — canonicalize runs twice). The RC drop-insertion passes
    /// (design 20) are NOT in this pipeline — they run in the separate terminal
    /// [`build_drop_pipeline`] (round-7), and block-argument pruning runs only
    /// there after ownership transfer facts have been settled. Any
    /// reorder/insert/drop is a behavior change and must update this list
    /// deliberately.
    #[test]
    fn default_pipeline_does_not_infer_frame_placement_from_layout_and_nonescape() {
        let mut func = TirFunction::new(
            "mutable_class_candidate".into(),
            vec![TirType::DynBox],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let result = func.fresh_value();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ObjectNewBound,
            operands: vec![ValueId(0)],
            results: vec![result],
            attrs: AttrDict::from_iter([
                ("value".into(), AttrValue::Int(16)),
                (
                    "class_definition".into(),
                    AttrValue::Str("class:test:Fixture".into()),
                ),
            ]),
            source_span: None,
        });
        entry.terminator = Terminator::Return { values: vec![] };
        build_default_pipeline(TargetInfo::native_release_fast()).run(&mut func);
        assert!(
            func.blocks
                .values()
                .flat_map(|block| &block.ops)
                .any(|op| op.opcode == OpCode::ObjectNewBound)
        );
    }

    #[test]
    fn default_pipeline_preserves_canonical_pass_order() {
        let pm = build_default_pipeline(TargetInfo::native_release_fast());
        assert_eq!(
            pm.pass_names(),
            vec![
                "tuple_unroll",
                "range_devirt",
                "local_raise_transfer",
                "iter_devirt",
                "pair_unpack",
                "tuple_scalarize",
                "loop_unroll",
                "canonicalize",
                "unboxing",
                "canonicalize_post",
                "gvn",
                "licm",
                "refcount_elim",
                "dead_store_elim",
                "mem_gvn",
                "sroa",
                "sccp",
                "strength_reduction",
                "slice_reverse",
                "fast_math",
                "branchless_count",
                "bce",
                "vectorize",
                "polyhedral",
                "async_work_poll",
                "frame_home_forwarding",
                "check_exception_elim",
                "checked_int_loops",
                "copy_prop",
                "dce",
            ],
        );
    }

    #[test]
    fn poll_payload_survives_the_late_cleanup_suffix() {
        let mut func = TirFunction::new(
            "poll_phase_boundary".into(),
            vec![TirType::DynBox],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        let handler = func.fresh_block();
        let handler_arg = func.fresh_value();
        func.value_types.insert(handler_arg, TirType::DynBox);
        func.label_id_map.insert(handler.0, 70);
        func.blocks.insert(
            handler,
            TirBlock {
                id: handler,
                args: vec![TirValue {
                    id: handler_arg,
                    ty: TirType::DynBox,
                }],
                // The handler reads its payload, so the edge payload is live.
                ops: vec![TirOp {
                    origin: None,
                    runtime: None,
                    callee: None,
                    dialect: Dialect::Molt,
                    opcode: OpCode::DecRef,
                    operands: vec![handler_arg],
                    results: vec![],
                    attrs: AttrDict::default(),
                    source_span: None,
                }],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        let labeled = |opcode| {
            let mut attrs = AttrDict::default();
            attrs.insert("value".into(), AttrValue::Int(70));
            TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode,
                operands: vec![ValueId(0)],
                results: vec![],
                attrs,
                source_span: None,
            }
        };
        func.blocks.get_mut(&entry).unwrap().ops = vec![
            labeled(OpCode::TryStart),
            TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::Call,
                operands: vec![ValueId(0)],
                results: vec![],
                attrs: AttrDict::from_iter([(
                    "s_value".into(),
                    AttrValue::Str("fixture_borrow_operands".into()),
                )]),
                source_span: None,
            },
            labeled(OpCode::CheckException),
            TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::DecRef,
                operands: vec![ValueId(0)],
                results: vec![],
                attrs: AttrDict::default(),
                source_span: None,
            },
        ];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };

        build_default_pipeline(TargetInfo::native_release_fast()).run(&mut func);
        let polls: Vec<_> = func.blocks[&entry]
            .ops
            .iter()
            .filter(|op| op.is_async_work_poll())
            .collect();
        assert_eq!(polls.len(), 1);
        assert_eq!(polls[0].operands, [ValueId(0)]);
        let ops = &func.blocks[&entry].ops;
        let poll_index = ops.iter().position(|op| op.is_async_work_poll()).unwrap();
        let release_index = ops
            .iter()
            .position(|op| op.opcode == OpCode::DecRef)
            .unwrap();
        assert!(
            poll_index < release_index,
            "poll must precede finalizer-capable cleanup"
        );
        crate::tir::verify::verify_function(&func)
            .expect("later memory/value/cleanup phases must preserve the edge payload");
    }

    /// The RC drop-insertion pipeline (round-7) first places owned bindings
    /// (design 79, part 3) after a check elimination that reads the module
    /// phase's release facts, runs the two design-20 passes, materialized
    /// tuple field forwarding, the quiet-release proofs and block-argument
    /// cleanup, then a check elimination, frame-home
    /// placement, then frame-location
    /// placement, which must see final types and inserted releases. It is a
    /// SEPARATE terminal phase run after the module transforms; the default
    /// pipeline above must NOT contain either RC pass.
    #[test]
    fn drop_pipeline_is_rc_then_block_arg_cleanup() {
        let pm = build_drop_pipeline(TargetInfo::native_release_fast());
        assert_eq!(
            pm.pass_names(),
            vec![
                "poll_strip_mining",
                "check_exception_elim_pre_drop",
                "frame_home_placement_owned",
                "partial_escape",
                "drop_insertion",
                "refcount_elim_post",
                "materialized_tuple_fields",
                "quiet_releases",
                "block_arg_prune_post_drop",
                "check_exception_elim_post_drop",
                "frame_home_placement",
                "frame_location_placement",
            ]
        );

        // And the default optimization pipeline must NOT carry them (the round-7
        // structural separation — drops must not run mid-transform).
        let opt = build_default_pipeline(TargetInfo::native_release_fast());
        assert!(
            !opt.pass_names().contains(&"drop_insertion"),
            "drop_insertion must not be in the default optimization pipeline"
        );
        assert!(
            !opt.pass_names().contains(&"refcount_elim_post"),
            "refcount_elim_post must not be in the default optimization pipeline"
        );
    }

    /// Every pass that may change the CFG must be declared `Mutates::Cfg`; the
    /// CFG-mutating passes are enumerated so a future miscategorization (e.g.
    /// declaring `branchless_count` `OpsOnly` again) trips this test.
    #[test]
    fn cfg_mutating_passes_are_declared_cfg() {
        let pm = build_default_pipeline(TargetInfo::native_release_fast());
        let cfg_passes: Vec<&'static str> = pm
            .passes
            .iter()
            .filter(|p| p.mutation_class() == Mutates::Cfg)
            .map(|p| p.name())
            .collect();
        assert_eq!(
            cfg_passes,
            vec![
                "tuple_unroll",
                "range_devirt",
                "local_raise_transfer",
                "iter_devirt",
                "pair_unpack",
                "loop_unroll",
                "licm",
                "sccp",
                "slice_reverse",
                "branchless_count",
                "async_work_poll",
                "check_exception_elim",
                "checked_int_loops",
                "dce",
            ],
        );

        // drop_insertion (in the separate drop pipeline) may split a critical
        // edge for the mixed-ownership-phi retain (design 20 §ownership / §5), so
        // it is declared `Cfg`; block_arg_prune_post_drop rewrites block
        // signatures and edge payloads; frame_home_placement splits polls and
        // loop exits; post-drop check elimination removes exception edges.
        let dp = build_drop_pipeline(TargetInfo::native_release_fast());
        let dp_cfg: Vec<&'static str> = dp
            .passes
            .iter()
            .filter(|p| p.mutation_class() == Mutates::Cfg)
            .map(|p| p.name())
            .collect();
        assert_eq!(
            dp_cfg,
            vec![
                "poll_strip_mining",
                "check_exception_elim_pre_drop",
                "frame_home_placement_owned",
                "partial_escape",
                "drop_insertion",
                "block_arg_prune_post_drop",
                "check_exception_elim_post_drop",
                "frame_home_placement",
            ]
        );
    }

    /// End-to-end: a loop-bearing function runs the full pipeline through the
    /// PassManager (exercising analysis caching + CFG invalidation across all
    /// passes) and still verifies. The debug self-check is forced on (via
    /// `run_inner`, not the global env, to avoid racing parallel tests) so a
    /// stale-cache misclassification would panic here.
    #[test]
    fn full_pipeline_on_loop_function_with_verify_guard() {
        // while-style loop: entry → header; header cond → body / exit;
        // body → header (back-edge).
        let mut func = TirFunction::new(
            "loopfn".into(),
            vec![TirType::Bool],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let header = func.fresh_block();
        let body = func.fresh_block();
        let exit = func.fresh_block();
        let cond = func.blocks[&func.entry_block].args[0].id;
        func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::Branch {
            target: header,
            args: vec![],
        };
        func.blocks.insert(
            header,
            TirBlock {
                id: header,
                args: vec![],
                ops: vec![],
                terminator: Terminator::CondBranch {
                    cond,
                    then_block: body,
                    then_args: vec![],
                    else_block: exit,
                    else_args: vec![],
                },
            },
        );
        func.blocks.insert(
            body,
            TirBlock {
                id: body,
                args: vec![],
                ops: vec![TirOp {
                    origin: None,
                    runtime: None,
                    callee: None,
                    dialect: Dialect::Molt,
                    opcode: OpCode::CheckException,
                    operands: vec![],
                    results: vec![],
                    // The latch observation is the loop's poll site: Origin.
                    attrs: AttrDict::from_iter([
                        ("value".into(), AttrValue::Int(90)),
                        (
                            "exception_edge".into(),
                            AttrValue::Int(
                                crate::tir::op_kinds_generated::ExceptionEdgeKind::Origin as i64,
                            ),
                        ),
                    ]),
                    source_span: None,
                }],
                terminator: Terminator::Branch {
                    target: header,
                    args: vec![],
                },
            },
        );
        func.blocks.insert(
            exit,
            TirBlock {
                id: exit,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        func.label_id_map.insert(exit.0, 90);
        func.loop_roles.insert(header, LoopRole::LoopHeader);

        crate::tir::verify::verify_function(&func).expect("valid dynamic loop fixture");
        let pm = build_default_pipeline(TargetInfo::native_release_fast());
        // Force the per-pass analysis self-check on for this run.
        let stats = pm.run_inner(&mut func, true);
        let recorded: Vec<_> = stats.iter().map(|stat| stat.name).collect();
        assert_eq!(recorded, pm.pass_names());
        assert!(
            func.blocks
                .values()
                .any(|block| matches!(block.terminator, Terminator::CondBranch { .. })),
            "the unknown input must retain the loop branch through optimization"
        );

        // The drop pipeline runs its passes under the same verify guard.
        // (This trivial loop carries no heap-allocated values, so drop_insertion
        // inserts nothing; every pass still RUNS and reports stats.)
        let dp = build_drop_pipeline(TargetInfo::native_release_fast());
        let dstats = dp.run_inner(&mut func, true);
        assert_eq!(dstats.len(), dp.pass_names().len());
    }

    fn exception_match_ref_without_reachable_pop_function() -> TirFunction {
        let mut func = TirFunction::new(
            "bad_exception_region".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let handler = func.fresh_block();
        let exc = func.fresh_value();
        func.label_id_map.insert(handler.0, 9);

        let mut try_start = TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::TryStart,
            operands: vec![],
            results: vec![],
            attrs: AttrDict::default(),
            source_span: None,
        };
        try_start
            .attrs
            .insert("value".into(), crate::tir::ops::AttrValue::Int(9));
        func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![try_start];
        func.blocks.get_mut(&func.entry_block).unwrap().terminator =
            Terminator::Return { values: vec![] };

        let mut match_ref = TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands: vec![],
            results: vec![exc],
            attrs: AttrDict::default(),
            source_span: None,
        };
        match_ref.origin = Some(molt_ir::OpKind::ExceptionLastPending);
        func.blocks.insert(
            handler,
            TirBlock {
                id: handler,
                args: vec![],
                ops: vec![match_ref],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        func
    }

    fn ambiguous_exception_match_ref_depth_function() -> TirFunction {
        let mut func = TirFunction::new(
            "ambiguous_exception_region".into(),
            vec![TirType::Bool],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let before_try = func.fresh_block();
        let handler = func.fresh_block();
        let cond = func.blocks[&func.entry_block].args[0].id;
        let exc = func.fresh_value();
        func.label_id_map.insert(handler.0, 7);

        func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::CondBranch {
            cond,
            then_block: before_try,
            then_args: vec![],
            else_block: handler,
            else_args: vec![],
        };

        let mut try_start = TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::TryStart,
            operands: vec![],
            results: vec![],
            attrs: AttrDict::default(),
            source_span: None,
        };
        try_start
            .attrs
            .insert("value".into(), crate::tir::ops::AttrValue::Int(7));
        func.blocks.insert(
            before_try,
            TirBlock {
                id: before_try,
                args: vec![],
                ops: vec![try_start],
                terminator: Terminator::Return { values: vec![] },
            },
        );

        let mut match_ref = TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands: vec![],
            results: vec![exc],
            attrs: AttrDict::default(),
            source_span: None,
        };
        match_ref.origin = Some(molt_ir::OpKind::ExceptionLastPending);
        let mut exception_pop = TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands: vec![],
            results: vec![],
            attrs: AttrDict::default(),
            source_span: None,
        };
        exception_pop.origin = Some(molt_ir::OpKind::ExceptionPop);
        func.blocks.insert(
            handler,
            TirBlock {
                id: handler,
                args: vec![],
                ops: vec![match_ref, exception_pop],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        func
    }

    #[test]
    #[should_panic(expected = "exception-region verification failed")]
    fn pass_manager_rejects_exception_match_ref_without_reachable_pop() {
        let mut func = exception_match_ref_without_reachable_pop_function();
        let pm = PassManager::new(Vec::new(), TargetInfo::native_release_fast());
        let _ = pm.run_inner(&mut func, true);
    }

    #[test]
    #[should_panic(expected = "exception-region verification failed")]
    fn pass_manager_rejects_ambiguous_exception_match_ref_depth() {
        let mut func = ambiguous_exception_match_ref_depth_function();
        let pm = PassManager::new(Vec::new(), TargetInfo::native_release_fast());
        let _ = pm.run_inner(&mut func, true);
    }

    #[test]
    #[should_panic(expected = "exception-region verification failed")]
    fn drop_pipeline_rejects_exception_region_diagnostics_before_codegen() {
        let mut func = exception_match_ref_without_reachable_pop_function();
        let pm = build_drop_pipeline(TargetInfo::native_release_fast());
        let _ = pm.run_inner(&mut func, true);
    }

    /// Debug builds verify after every mutating pass once the IR verifies, so
    /// a pass that breaks a valid function is named, not "after optimization".
    #[test]
    #[should_panic(expected = "pass 'returns_undefined' broke verification of 'valid_input'")]
    fn per_pass_verification_names_the_pass_that_breaks_valid_ir() {
        let mut func = TirFunction::new(
            "valid_input".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };
        let tti = TargetInfo::native_release_fast();
        assert!(
            Contract::ALL
                .iter()
                .all(|c| c.violation(&func, &tti).is_none())
        );
        let breaks = pass("returns_undefined", Mutates::OpsOnly, |func, _, _| {
            let entry = func.entry_block;
            func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return {
                values: vec![ValueId(9_999)],
            };
            PassStats::default()
        });
        let keeps = pass("keeps_contracts", Mutates::OpsOnly, |_, _, _| {
            PassStats::default()
        });
        PassManager::new(vec![keeps, breaks], tti).run(&mut func);
    }

    /// Debug builds check async-work coverage after every mutating pass of an
    /// optimization pipeline (HF-1045): a pass that removes a loop's only poll
    /// fails under its own name.
    #[test]
    #[should_panic(expected = "pass 'unpolls' broke async-work coverage of 'polled_loop'")]
    fn per_pass_coverage_names_the_pass_that_unpolls_a_loop() {
        use crate::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
        let mut func = TirFunction::new(
            "polled_loop".into(),
            vec![TirType::Bool],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        let header = func.fresh_block();
        let leave = func.fresh_block();
        let handler = func.fresh_block();
        func.label_id_map.insert(handler.0, 70);
        let mut check = TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::CheckException,
            operands: vec![],
            results: vec![],
            attrs: AttrDict::default(),
            source_span: None,
        };
        check.attrs.insert("value".into(), AttrValue::Int(70));
        check.set_exception_edge_kind(crate::tir::op_kinds_generated::ExceptionEdgeKind::Origin);
        check.mark_async_work_poll();
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Branch {
            target: header,
            args: vec![],
        };
        for (id, ops, terminator) in [
            (
                header,
                vec![check],
                Terminator::CondBranch {
                    cond: ValueId(0),
                    then_block: header,
                    then_args: vec![],
                    else_block: leave,
                    else_args: vec![],
                },
            ),
            (leave, vec![], Terminator::Return { values: vec![] }),
            (handler, vec![], Terminator::Return { values: vec![] }),
        ] {
            func.blocks.insert(
                id,
                crate::tir::blocks::TirBlock {
                    id,
                    args: vec![],
                    ops,
                    terminator,
                },
            );
        }
        let tti = TargetInfo::native_release_fast();
        assert!(tti.supports_pending_call_eval_breaker_poll());
        assert!(
            Contract::ALL
                .iter()
                .all(|c| c.violation(&func, &tti).is_none())
        );
        let unpolls = pass("unpolls", Mutates::OpsOnly, |func, _, _| {
            for op in func.blocks.values_mut().flat_map(|block| &mut block.ops) {
                op.clear_async_work_poll();
            }
            PassStats::default()
        });
        PassManager::new(vec![unpolls], tti).run(&mut func);
    }

    /// Parameter custody is a lifetime fact whose one consumer is the drop
    /// plane. The plane runs on the target plan's deterministic-lifetime claim,
    /// not on a backend list: a transferred parameter is released on exactly the
    /// plans that claim Python lifetimes, and a plan without the claim gets no
    /// target-dead release, whichever backend it names.
    #[test]
    fn drop_plane_activation_follows_the_deterministic_lifetime_claim() {
        use crate::tir::op_kinds_generated::SimpleIrRuntimeRequirements as Requirement;
        let releases = |target_info: TargetInfo| {
            let mut func = TirFunction::new(
                "owns_parameter".into(),
                vec![TirType::DynBox],
                TirType::None,
                molt_ir::FunctionReturnAbi::Void,
            );
            func.set_parameter_custody(&[molt_ir::ParameterCustody::Transferred]);
            let entry = func.entry_block;
            let parameter = func.blocks[&entry].args[0].id;
            let block = func.blocks.get_mut(&entry).unwrap();
            block.ops.push(TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::Call,
                operands: vec![parameter],
                results: vec![],
                attrs: AttrDict::from_iter([(
                    "s_value".into(),
                    AttrValue::Str("fixture_borrow_operands".into()),
                )]),
                source_span: None,
            });
            block.terminator = Terminator::Return { values: vec![] };
            build_drop_pipeline(target_info).run(&mut func);
            func.blocks
                .values()
                .flat_map(|block| &block.ops)
                .filter(|op| op.opcode == OpCode::DecRef && op.operands == [parameter])
                .count()
        };
        let mut withdrawn = TargetInfo::native_release_fast();
        withdrawn.supported_runtime_semantics = withdrawn
            .supported_runtime_semantics
            .difference(Requirement::DETERMINISTIC_LIFETIME);
        for (target_info, expected) in [
            (TargetInfo::native_release_fast(), 1),
            (TargetInfo::llvm_release_fast(), 1),
            (withdrawn, 0),
            (TargetInfo::mlir_release_fast(), 0),
        ] {
            let plan = format!(
                "{:?} claiming {:?}",
                target_info.target, target_info.supported_runtime_semantics
            );
            assert_eq!(releases(target_info), expected, "{plan}");
        }
    }
}
