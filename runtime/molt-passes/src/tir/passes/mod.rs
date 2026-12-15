//! TIR optimization passes.
//! Each pass transforms a TirFunction in-place and returns statistics.

use molt_ir::backend_environment::BackendEnvironment;

pub mod alias_analysis;
pub mod async_work_poll;
pub mod bce;
pub mod block_arg_prune;
pub mod branchless_count;
pub mod call_binding;
pub mod canonicalize;
pub mod check_exception_elim;
pub mod checked_int_loops;
pub mod copy_prop;
pub mod counted_loop;
pub mod dce;
pub mod dead_store_elim;
pub mod deforestation;
pub mod drop_insertion;
pub mod effects;
pub mod escape_analysis;
pub mod exact_receiver_fields;
mod exception_observation;
pub mod fast_path_expansion;
pub mod frame_elision;
pub mod frame_home_placement;
pub mod frame_location_placement;
pub mod generator_fusion;
pub mod global_slot_sites;
mod guarded_value;
pub mod gvn;
pub mod inliner;
pub mod ip_summary;
pub mod iter_devirt;
mod iterator_loop;
pub(crate) mod length_writer;
pub mod licm;
pub mod liveness;
pub mod local_raise_transfer;
pub mod loop_unroll;
pub mod mem_gvn;
pub mod memory_ssa;
pub mod method_sites;
pub mod module_slot_promotion;
pub mod native_call_expansion;
mod native_iterator;
pub mod ownership_lattice_min;
pub(crate) mod packed_region;
pub mod pair_unpack;
pub mod partial_escape;
pub mod poll_strip_mining;
pub mod range_devirt;
mod reachability;
pub(crate) mod ready_await;
pub mod refcount_elim;
mod region_clone;
pub mod release_observability;
pub mod sccp;
pub mod scev;
pub mod slice_reverse;
pub(crate) mod spliced_frame;
pub mod sroa;
pub mod strength_reduction;
pub mod tee_readers;
pub mod tuple_unroll;
pub mod type_flow;
pub mod typed_slot_access;
pub mod unboxing;
pub mod value_identity;
pub mod value_range;

/// Statistics returned by each optimization pass. The pass manager pairs them
/// with the pass's identity in a [`PassRun`]; a pass never names itself.
#[derive(Debug, Default, Clone)]
pub struct PassStats {
    pub values_changed: usize,
    /// Semantic metadata/attribute facts changed without necessarily rewriting
    /// executable ops or SSA values. These are real pass deltas: pipeline
    /// snapshot restore must preserve them exactly like op/value edits.
    pub attrs_changed: usize,
    pub ops_removed: usize,
    pub ops_added: usize,
    /// Semantic facts or function/op attributes changed without adding/removing
    /// executable ops. These are pipeline mutations: restoring a pre-pass
    /// snapshot would erase backend authority facts such as `drop_inserted`.
    pub facts_changed: usize,
    /// Wall time of the pass, set by the pass manager.
    pub elapsed: std::time::Duration,
}

impl PassStats {
    pub fn total_changes(&self) -> usize {
        self.values_changed
            + self.attrs_changed
            + self.ops_removed
            + self.ops_added
            + self.facts_changed
    }
}

/// One pass's run inside a pipeline: which pass, and what it changed.
#[derive(Debug, Clone)]
pub struct PassRun {
    pub pass: super::PassId,
    pub stats: PassStats,
}

impl PassRun {
    /// The passes that changed the body in `runs`: the fired bits.
    pub fn fired(runs: &[PassRun]) -> super::PassSet {
        runs.iter()
            .filter(|run| run.stats.total_changes() > 0)
            .fold(super::PassSet::default(), |set, run| set.with(run.pass))
    }
}

/// Generous upper bound on the number of pass stats produced per pipeline
/// run. Used purely as a `Vec::with_capacity` hint to avoid reallocations
/// in the hot pipeline path. The pipeline body (the `run_pass!` invocations
/// in [`run_pipeline`]) is the source of truth for the actual pass count;
/// this hint only needs to be safely-too-large, never exact.
pub const PIPELINE_PASS_CAPACITY_HINT: usize = 32;

/// Run the full TIR optimization pipeline on a function.
///
/// This is the public entry point. It builds the canonical optimization pipeline
/// ([`pass_manager::build_default_pipeline`](crate::tir::pass_manager::build_default_pipeline))
/// and runs it through the [`PassManager`](crate::tir::pass_manager::PassManager),
/// which threads a per-function
/// [`AnalysisManager`](crate::tir::analysis::AnalysisManager) so dominators,
/// the predecessor map, reachability sets, the loop forest and the def map are
/// computed once and shared across passes — with CFG-aware invalidation after
/// every CFG-mutating pass.
///
/// The pass set, ordering, snapshot/restore-on-zero-delta behavior, and the
/// post-pipeline `verify_function` are identical to the former monolithic
/// pipeline; only the dispatch and analysis-caching mechanism changed. See
/// [`pass_manager::build_default_pipeline`](crate::tir::pass_manager::build_default_pipeline)
/// for the phase-ordering rationale and per-pass mutation classes.
///
/// `tti` is the unified cost model (Tier-0 S2): the single, target-aware source
/// of truth for every profitability decision (inline/unroll/vectorize/tile/
/// branchless thresholds). Callers pass the per-(target, profile) instance for
/// the backend they are lowering to; the behavioral baseline
/// [`TargetInfo::native_release_fast`](crate::tir::target_info::TargetInfo::native_release_fast)
/// reproduces every pre-S2 decision exactly.
pub fn run_pipeline(
    environment: &BackendEnvironment,
    func: &mut super::function::TirFunction,
    tti: &super::target_info::TargetInfo,
) -> Vec<PassRun> {
    super::pass_manager::build_default_pipeline(tti.clone()).run(environment, func)
}

/// Optimize again a body the pipeline already optimized, after a module
/// transform (type flow, inlining, frame elision, slot promotion) changed it:
/// refine, the re-entry pipeline
/// ([`PipelineEntry::Reoptimize`](super::pass_manager::PipelineEntry)), refine.
/// Every module transform re-enters through here, so each changed body
/// leaves the module phase fully refined and no first-entry pass runs twice.
pub fn reoptimize(
    environment: &BackendEnvironment,
    func: &mut super::function::TirFunction,
    tti: &super::target_info::TargetInfo,
) -> Vec<PassRun> {
    reoptimize_observed(environment, func, tti, |_, _| {})
}

fn reoptimize_observed(
    environment: &BackendEnvironment,
    func: &mut super::function::TirFunction,
    tti: &super::target_info::TargetInfo,
    mut report: impl FnMut(super::module_phase::ReentryPoint, &super::function::TirFunction),
) -> Vec<PassRun> {
    use super::module_phase::ReentryPoint;
    report(ReentryPoint::Transformed, func);
    super::type_refine::refine_types(func);
    report(ReentryPoint::RefineInput, func);
    let stats = super::pass_manager::build_default_pipeline_for(
        tti.clone(),
        super::pass_manager::PipelineEntry::Reoptimize,
    )
    .run_observed(environment, func, |pass, body| {
        report(ReentryPoint::Pass(pass), body)
    });
    super::type_refine::refine_types(func);
    report(ReentryPoint::RefineOutput, func);
    stats
}

pub(in crate::tir) fn reoptimize_row(
    environment: &BackendEnvironment,
    module: &mut super::function::TirModule,
    position: usize,
    tti: &super::target_info::TargetInfo,
    origin: super::module_phase::ModuleBoundary,
    observe: &mut impl FnMut(super::module_phase::ModuleStep<'_>),
) {
    use super::module_phase::{ModuleRows, ModuleStep};
    let id = module.ids[position];
    let (before, tail) = module.functions.split_at_mut(position);
    let (func, after) = tail.split_first_mut().expect("local re-entry row");
    let _ = reoptimize_observed(environment, func, tti, |point, body| {
        observe(ModuleStep::Reentry(
            origin,
            id,
            point,
            ModuleRows {
                table: &module.table,
                ids: &module.ids,
                before,
                active: Some(body),
                after,
            },
        ));
    });
}

/// Run the RC drop-insertion phase (design 20) on a single function: the
/// `drop_insertion` + `refcount_elim_post` passes, run as a SEPARATE terminal
/// phase AFTER all per-function optimization and all module-level transforms.
///
/// This is the round-7 structural separation: drop insertion is NOT part of
/// [`run_pipeline`] (which the inliner's per-caller re-opt and module-slot
/// promotion's re-opt both run mid-transform). Seeding `DecRef`/`IncRef` into a
/// loop before [`module_slot_promotion`](super::module_slot_promotion) runs makes
/// promotion refuse the slot (a refcount barrier in the loop is unsound to
/// promote across), leaving the accumulator in the module dict — ~5× slower. By
/// running drops only here, after the module phase has settled the IR, promotion
/// sees the clean loop and drops land on the final shape. See
/// [`build_drop_pipeline`](super::pass_manager::build_drop_pipeline).
///
/// The pass is idempotent (bails on the `drop_inserted` marker), so calling this
/// on an already-drop-processed function is a safe no-op; backends nonetheless
/// run it exactly once per function (the module phase finalizer).
pub fn run_drop_phase(
    environment: &BackendEnvironment,
    func: &mut super::function::TirFunction,
    tti: &super::target_info::TargetInfo,
) -> Vec<PassRun> {
    drop_observed(environment, func, tti, |_, _| {})
}

pub(super) fn drop_observed(
    environment: &BackendEnvironment,
    func: &mut super::function::TirFunction,
    tti: &super::target_info::TargetInfo,
    observe: impl FnMut(super::pass_manager::PassBoundary, &super::function::TirFunction),
) -> Vec<PassRun> {
    super::pass_manager::build_drop_pipeline(tti.clone()).run_observed(environment, func, observe)
}

#[cfg(test)]
mod huge_function_tests;

#[cfg(test)]
mod loop_fixtures;
