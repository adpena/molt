//! Whole-program transformations over optimized TIR.
//!
//! The shared drivers run this phase after per-function optimization. It builds
//! the call graph and summaries needed by inlining and generator fusion, then
//! promotes slots, re-optimizes changed bodies, and finalizes terminal drops.
//! The result identifies each changed function by document row. Owned-TIR
//! consumers lower the transformed module directly.
//!
//! Analyses of the final module belong to their consumers: FactGraph requests
//! precise call facts for its selected function, and native codegen computes its
//! leaf set after its later lifetime and function-splitting transformations.

use super::call_graph::CallGraph;
use super::function::{ModuleReach, TirFunction, TirModule};
use super::passes::ip_summary::ModuleSummaries;
use super::target_info::TargetInfo;
use molt_ir::FunctionId;
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use std::collections::BTreeSet;
use std::time::Instant;

#[derive(Debug, Clone)]
struct ModuleStageAuditShape {
    functions: usize,
    tir_blocks: usize,
    tir_ops: usize,
    largest_function: String,
    largest_ops: usize,
}

fn module_stage_audit_enabled(environment: &BackendEnvironment) -> bool {
    environment.stage_audit_enabled(molt_ir::stage_audit::AuditStage::Module)
}

fn module_stage_shape(module: &TirModule) -> ModuleStageAuditShape {
    let mut tir_blocks = 0usize;
    let mut tir_ops = 0usize;
    let mut largest_function = "<none>".to_string();
    let mut largest_ops = 0usize;
    for func in &module.functions {
        let blocks = func.block_count();
        let ops = func
            .blocks()
            .fold(0usize, |total, block| total.saturating_add(block.ops.len()));
        tir_blocks = tir_blocks.saturating_add(blocks);
        tir_ops = tir_ops.saturating_add(ops);
        if ops > largest_ops {
            largest_ops = ops;
            largest_function = func.name.clone();
        }
    }
    ModuleStageAuditShape {
        functions: module.functions.len(),
        tir_blocks,
        tir_ops,
        largest_function,
        largest_ops,
    }
}

/// Debug builds: which functions met the async-work coverage contract
/// (`async_work_poll::check_coverage`) before a module transform. A function
/// that met it and stops meeting it fails under the transform's name, so the
/// later consumer (generator fusion) never has to guess the culprit. Release
/// builds and targets without pending-call polls record nothing.
struct CoverageWitness(Option<Vec<bool>>);

impl CoverageWitness {
    fn record(environment: &BackendEnvironment, module: &TirModule, tti: &TargetInfo) -> Self {
        Self(
            (cfg!(debug_assertions) && tti.supports_pending_call_eval_breaker_poll()).then(|| {
                module
                    .functions
                    .iter()
                    .map(|func| {
                        super::passes::async_work_poll::check_coverage(environment, func).is_ok()
                    })
                    .collect()
            }),
        )
    }

    /// Clones a transform appends are new rows: only rows that existed and
    /// met the contract are checked.
    fn check(&self, environment: &BackendEnvironment, module: &TirModule, transform: &str) {
        let Some(held) = &self.0 else { return };
        for (func, held) in module.functions.iter().zip(held) {
            if super::pass_manager::trace_func_enabled(environment, &func.name) {
                eprintln!(
                    "[TIR-CONTRACT] {} after module transform {transform}: async_work_coverage before={held} now={:?}",
                    func.name,
                    super::passes::async_work_poll::check_coverage(environment, func)
                );
            }
            if *held
                && let Err(site) = super::passes::async_work_poll::check_coverage(environment, func)
            {
                panic!(
                    "[TIR] module transform '{transform}' broke async-work coverage of {:?}: {}",
                    func.name,
                    site.describe(func)
                );
            }
        }
    }
}

fn emit_module_stage_audit(
    environment: &BackendEnvironment,
    stage: &str,
    module: &TirModule,
    changed_functions: Option<usize>,
    elapsed_ms: u128,
) {
    if !module_stage_audit_enabled(environment) {
        return;
    }
    let shape = module_stage_shape(module);
    eprintln!(
        "[molt-module-stage-audit] stage={stage} functions={} tir_blocks={} tir_ops={} largest_function={} largest_ops={} changed_functions={} elapsed_ms={} peak_rss_mib={}",
        shape.functions,
        shape.tir_blocks,
        shape.tir_ops,
        shape.largest_function,
        shape.largest_ops,
        changed_functions
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
        elapsed_ms,
        crate::process_diagnostics::process_peak_rss_mib_label(),
    );
}

/// What the module phase did to its document.
#[derive(Debug, Default)]
pub struct ModulePhaseOutcome {
    /// Rows whose bodies or terminal ownership facts changed.
    pub changed: BTreeSet<FunctionId>,
    /// Specialized clones the type flow appended to the document, in row
    /// order after its original rows (design 78, slice 3). A driver gives
    /// each clone its origin's row facts under the clone's symbol.
    pub clones: Vec<super::passes::type_flow::SpecializedClone>,
}

/// Bind calls against the declarations in this document. This also applies
/// to an object constituent whose callee is declared in another object.
pub fn bind_module_calls(
    environment: &BackendEnvironment,
    module: &mut TirModule,
    linkage: Option<&molt_ir::linkage_abi::FunctionSignatures>,
) -> super::passes::call_binding::CallBindingReport {
    let binding = super::passes::call_binding::run(module, linkage);
    if environment.enabled(BackendEnv::MOLT_INLINE_STATS)
        && (binding.keyword_calls != 0 || binding.builder_keyword_calls != 0)
    {
        let mut text = binding.summary(&module.name);
        text.push('\n');
        for line in &binding.refused {
            text.push_str(line);
            text.push('\n');
        }
        eprint!("{text}");
        let _ = environment
            .debug_artifacts()
            .append("tir/call_binding.txt", text);
    }
    binding
}

/// Boundaries that can change execution, in contrast to analysis-only
/// milestones such as building the call graph. A repeated optimization
/// is identified by the document row it changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleBoundary {
    Input,
    CallBinding,
    TypeFlow,
    ReleaseObservability,
    TeeReaders,
    FrameElision,
    Inliner,
    GeneratorFusion,
    ModuleSlotPromotion,
    ReadyAwait,
    FinalizeDrops,
}

pub(super) struct ModuleInputs<'a> {
    pub environment: &'a BackendEnvironment,
    pub tti: &'a TargetInfo,
    pub non_inlinable: &'a molt_ir::deterministic_hash::HashSet<String>,
    pub linkage: Option<&'a molt_ir::linkage_abi::FunctionSignatures>,
}

/// Transform `module`; return what changed and the rows it appended.
///
/// `reach` is the one choice of what the passes can rest on: no caller sets it
/// on the module.
///
/// `tti` is the unified cost model (Tier-0 S2): the single source of truth for
/// the inliner's per-callee budget.
///
/// `non_inlinable` is the set of callee names whose canonical definition is
/// linked externally to this module (e.g. the native/wasm shared-stdlib
/// partition's `stdlib_shared.o` symbols). The inliner treats them as
/// external-linkage functions and never splices their bodies — the caller keeps
/// the external reference. Pass an empty set when every body in the module is
/// locally owned (the common, non-partitioned build).
pub fn run_module_pipeline(
    environment: &BackendEnvironment,
    reach: ModuleReach,
    module: &mut TirModule,
    tti: &TargetInfo,
    non_inlinable: &molt_ir::deterministic_hash::HashSet<String>,
    linkage: Option<&molt_ir::linkage_abi::FunctionSignatures>,
    cell_registry: Option<&mut molt_ir::ModuleRegistryIR>,
    finalization_cache: Option<&mut super::drop_phase::FinalizationCache<'_>>,
) -> ModulePhaseOutcome {
    module.reach = reach;
    run_module_steps(
        ModuleInputs {
            environment,
            tti,
            non_inlinable,
            linkage,
        },
        module,
        cell_registry,
        finalization_cache,
        |_| {},
        false,
    )
}

/// Ordered body slices while a pass has exclusive access to one row.
/// Splitting the slice keeps recursion and references to neighbouring
/// bodies valid without cloning a caller graph for each pass.
#[derive(Clone, Copy)]
pub struct ModuleRows<'a> {
    pub table: &'a molt_ir::FunctionTable,
    pub ids: &'a [FunctionId],
    pub before: &'a [TirFunction],
    pub active: Option<&'a TirFunction>,
    pub after: &'a [TirFunction],
}

impl<'a> From<&'a TirModule> for ModuleRows<'a> {
    fn from(module: &'a TirModule) -> Self {
        Self {
            table: &module.table,
            ids: &module.ids,
            before: &module.functions,
            active: None,
            after: &[],
        }
    }
}

/// The first observation sees the transform's output, before refinement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReentryPoint {
    Transformed,
    RefineInput,
    Pass(super::pass_manager::PassBoundary),
    RefineOutput,
}

/// Splicing can reject a caller after optimizing it. Only a committed
/// candidate contributes a verdict to the program's history.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Candidate {
    Begin,
    Commit,
    Discard,
}

pub enum ModuleStep<'a> {
    /// Type flow may publish new cell blocks alongside its rewritten reads.
    CellLayout(&'a molt_ir::ModuleRegistryIR),
    Candidate(Candidate),
    Reentry(ModuleBoundary, FunctionId, ReentryPoint, ModuleRows<'a>),
    Module(ModuleBoundary, &'a TirModule),
    Terminal(
        FunctionId,
        super::drop_phase::TerminalBoundary,
        &'a super::function::TirFunction,
    ),
}

#[cfg(any(test, feature = "reference"))]
pub(super) fn run_module_observed(
    inputs: ModuleInputs<'_>,
    module: &mut TirModule,
    cell_registry: Option<&mut molt_ir::ModuleRegistryIR>,
    finalization_cache: Option<&mut super::drop_phase::FinalizationCache<'_>>,
    observe: impl FnMut(ModuleStep<'_>),
) -> ModulePhaseOutcome {
    run_module_steps(
        inputs,
        module,
        cell_registry,
        finalization_cache,
        observe,
        true,
    )
}

/// `observed` says that `observe` reads the terminal steps. Without a reader
/// the terminal phase finishes its bodies in parallel.
fn run_module_steps(
    inputs: ModuleInputs<'_>,
    module: &mut TirModule,
    mut cell_registry: Option<&mut molt_ir::ModuleRegistryIR>,
    mut finalization_cache: Option<&mut super::drop_phase::FinalizationCache<'_>>,
    mut observe: impl FnMut(ModuleStep<'_>),
    observed: bool,
) -> ModulePhaseOutcome {
    let ModuleInputs {
        environment,
        tti,
        non_inlinable,
        linkage,
    } = inputs;
    observe(ModuleStep::Module(ModuleBoundary::Input, module));
    let audit_start = Instant::now();
    emit_module_stage_audit(
        environment,
        "start",
        module,
        None,
        audit_start.elapsed().as_millis(),
    );
    let coverage = CoverageWitness::record(environment, module, tti);

    // Bind keyword calls of proven callees at compile time (HF-670) before
    // any whole-program consumer reads a call's shape: a bound call is an
    // ordinary proven positional call for type flow, the call graph and the
    // inliner alike. A refused call keeps its keyword form and says why.
    let binding = bind_module_calls(environment, module, linkage);
    let bound_functions: Vec<FunctionId> = binding
        .changed
        .iter()
        .map(|&index| module.ids[index])
        .collect();
    emit_module_stage_audit(
        environment,
        "after-call-binding",
        module,
        Some(binding.changed.len()),
        audit_start.elapsed().as_millis(),
    );
    coverage.check(environment, module, "call_binding");
    observe(ModuleStep::Module(ModuleBoundary::CallBinding, module));

    // Whole-program type flow (design 78, slice 3): specialize each proven
    // call's callee per exact argument context before the call graph, so the
    // inliner and every later analysis see the clones as ordinary rows.
    let report_type_flow = environment.enabled(BackendEnv::MOLT_INLINE_STATS);
    let flow = super::passes::type_flow::run_observed(
        environment,
        module,
        tti,
        non_inlinable,
        report_type_flow,
        cell_registry.as_deref_mut(),
        &mut observe,
    );
    emit_module_stage_audit(
        environment,
        "after-type-flow",
        module,
        Some(flow.changed.len()),
        audit_start.elapsed().as_millis(),
    );
    coverage.check(environment, module, "type_flow");
    if let Some(registry) = cell_registry.as_deref() {
        observe(ModuleStep::CellLayout(registry));
    }
    observe(ModuleStep::Module(ModuleBoundary::TypeFlow, module));
    if report_type_flow {
        let mut text = format!(
            "[type-flow] module '{}': {} context(s), {} clone(s), {} site(s) specialized, {} result(s) typed, {} integer result(s) bounded\n",
            module.name,
            flow.contexts,
            flow.clones.len(),
            flow.sites_specialized,
            flow.results_typed,
            flow.results_bounded,
        );
        for line in &flow.report {
            text.push_str(line);
            text.push('\n');
        }
        eprint!("{text}");
        let _ = environment
            .debug_artifacts()
            .append("tir/type_flow.txt", text);
    }
    // Which classes' releases the closed program can observe (design 79,
    // fact 1): recorded on each planned allocation of a quiet class, after
    // the type flow has joined every field's writers and made its clones.
    let release = super::passes::release_observability::run(
        module,
        cell_registry.as_deref(),
        &flow.class_fields,
    );
    observe(ModuleStep::Module(
        ModuleBoundary::ReleaseObservability,
        module,
    ));
    if report_type_flow {
        let mut text = format!(
            "[release_observability] module '{}': {} planned allocation(s) release unobservably\n",
            module.name, release.marked
        );
        for line in &release.refusals {
            text.push_str("[release_observability] ");
            text.push_str(line);
            text.push('\n');
        }
        eprint!("{text}");
        let _ = environment
            .debug_artifacts()
            .append("tir/type_flow.txt", text);
    }
    // A `next` of a proven tee reader steps inline (call_anatomy.md 4.5a,
    // "Tee readers"); the proof reads the whole program's static cells.
    let (tee_steps, tee_written) = super::passes::tee_readers::mark(module);
    observe(ModuleStep::Module(ModuleBoundary::TeeReaders, module));
    if report_type_flow && tee_steps > 0 {
        eprintln!(
            "[tee_readers] module '{}': {tee_steps} next site(s) step inline",
            module.name
        );
    }
    // A clone links exactly as its origin: the drop phase reads the
    // signature of every row a guarded call names.
    let extended_linkage = (!flow.clones.is_empty()).then(|| {
        linkage.map(|signatures| {
            let mut signatures = signatures.clone();
            for clone in &flow.clones {
                assert_eq!(
                    signatures.len(),
                    clone.id.index(),
                    "clone rows follow the document's rows in order"
                );
                signatures.push(signatures[clone.origin.index()]);
            }
            signatures
        })
    });
    let linkage = match &extended_linkage {
        Some(extended) => extended.as_ref(),
        None => linkage,
    };

    // A body no observer can reach links no frame record (call_anatomy.md
    // 4.3): a clone the type flow made nothrow becomes an ordinary leaf the
    // inliner may splice.
    let elided = super::passes::frame_elision::run_observed(environment, module, tti, &mut observe);
    emit_module_stage_audit(
        environment,
        "after-frame-elision",
        module,
        Some(elided.len()),
        audit_start.elapsed().as_millis(),
    );
    coverage.check(environment, module, "frame_elision");
    observe(ModuleStep::Module(ModuleBoundary::FrameElision, module));

    if let Some(cache) = finalization_cache.as_deref_mut() {
        let pre_summary_writes = flow
            .changed
            .iter()
            .chain(&elided)
            .copied()
            .chain(release.written.iter())
            .chain(tee_written.iter());
        cache.record_preterminal_writes(bound_functions.iter().copied().chain(pre_summary_writes));
    }
    let call_graph = CallGraph::build_with_local(module, |id| {
        finalization_cache
            .as_ref()?
            .local_summary(id)
            .map(|summary| &summary.calls)
    });
    emit_module_stage_audit(
        environment,
        "after-initial-call-graph",
        module,
        None,
        audit_start.elapsed().as_millis(),
    );
    let summaries = if let Some(cache) = finalization_cache.as_deref_mut() {
        let mut local_summaries = 0;
        let summaries = ModuleSummaries::compute_with_local(module, &call_graph, |id, func| {
            let summary = cache.take_local_summary(id, func, &module.table);
            local_summaries += usize::from(summary.is_some());
            summary
        });
        if local_summaries != 0 && environment.enabled(BackendEnv::MOLT_BACKEND_TIMING) {
            eprintln!(
                "MOLT_BACKEND_TIMING: IP summaries used {local_summaries} local body facts for {} functions",
                module.functions.len()
            );
        }
        summaries
    } else {
        ModuleSummaries::compute(module, &call_graph)
    };
    emit_module_stage_audit(
        environment,
        "after-initial-summaries",
        module,
        None,
        audit_start.elapsed().as_millis(),
    );

    // E1: inline (a module transform — mutates bodies across functions).
    // `non_inlinable` names callees whose canonical definition is linked
    // externally (shared-stdlib-partition symbols the native/wasm driver will
    // externalize): the inliner refuses them so the app keeps the external
    // reference instead of forking a private copy of a body it does not own.
    let inline_stats = super::passes::inliner::run_observed(
        environment,
        module,
        &call_graph,
        &summaries,
        tti,
        non_inlinable,
        &mut observe,
    );
    emit_module_stage_audit(
        environment,
        "after-inliner",
        module,
        Some(inline_stats.changed_functions.len()),
        audit_start.elapsed().as_millis(),
    );
    coverage.check(environment, module, "inliner");
    observe(ModuleStep::Module(ModuleBoundary::Inliner, module));
    // Observability (mirrors TIR_OPT_STATS): the per-module inliner outcome, so
    // an unexpectedly-inert activation is visible instead of silently zero.
    if environment.enabled(BackendEnv::MOLT_INLINE_STATS) {
        eprintln!(
            "[E1] module '{}': {} call sites inlined into {} functions {:?}",
            module.name,
            inline_stats.sites_inlined,
            inline_stats.functions_changed,
            inline_stats.changed_functions,
        );
    }

    // Tier-B generator frame elision (doc 26 Phase 1 / D1 `07_D1-coroelide.md`).
    // Runs AFTER the inliner (a fused-away callee may have been inlined into the
    // poll body, and inlining cannot fire on the generator object itself) and
    // BEFORE module-slot-promotion (the fused loop's now-SSA frame slots are
    // ordinary loop phis that the promotion / value-range machinery refines).
    // The pass re-runs the per-function pipeline on each fused caller itself, so
    // its changed set is folded into `changed_functions` for the native
    // back-conversion + the LLVM/WASM direct lowering.
    let fusion_stats = super::passes::generator_fusion::run_observed(
        environment,
        module,
        &call_graph,
        tti,
        &mut observe,
    );
    observe(ModuleStep::Module(ModuleBoundary::GeneratorFusion, module));
    emit_module_stage_audit(
        environment,
        "after-generator-fusion",
        module,
        Some(fusion_stats.changed_functions.len()),
        audit_start.elapsed().as_millis(),
    );
    if environment.enabled(BackendEnv::MOLT_INLINE_STATS) {
        eprintln!(
            "[Tier-B] module '{}': generator fusion elided {} frame(s), spliced {} yield site(s)",
            module.name,
            fusion_stats.fused_polls.len(),
            fusion_stats.yield_sites_spliced,
        );
        for (poll, consumer) in &fusion_stats.fused_polls {
            eprintln!(
                "[Tier-B] module '{}': poll {poll} fused into {consumer}",
                module.name
            );
        }
        for (poll, refusal) in &fusion_stats.refused_polls {
            eprintln!(
                "[Tier-B] module '{}': poll {poll} not fused: {refusal}",
                module.name
            );
        }
    }

    // Module-slot promotion (after inlining, so merged bodies — whose calls
    // disappeared — become promotable loops). Promoted functions are
    // re-optimized through the same refine→pipeline→refine contract the inliner
    // uses, so the value-range/RawI64Safe machinery proves the now-SSA loop
    // phis and the backends receive fully-refined bodies.
    let (promo_stats, promo_changed) =
        super::passes::module_slot_promotion::run_module_slot_promotion(environment, module);
    observe(ModuleStep::Module(
        ModuleBoundary::ModuleSlotPromotion,
        module,
    ));
    emit_module_stage_audit(
        environment,
        "after-module-slot-promotion",
        module,
        Some(promo_changed.len()),
        audit_start.elapsed().as_millis(),
    );
    if environment.enabled(BackendEnv::MOLT_INLINE_STATS) {
        eprintln!(
            "[E1] module '{}': slot-promotion {} slots / {} ops eliminated in {} functions {:?}",
            module.name,
            promo_stats.slots_promoted,
            promo_stats.ops_eliminated,
            promo_stats.functions_changed,
            promo_changed
                .iter()
                .map(|&id| module.table.symbol(id))
                .collect::<Vec<_>>(),
        );
    }
    if !promo_changed.is_empty() {
        let body_indices = module.body_index();
        for id in &promo_changed {
            let index = body_indices[id.index()].expect("promotion has a function body");
            super::passes::reoptimize_row(
                environment,
                module,
                index,
                tti,
                ModuleBoundary::ModuleSlotPromotion,
                &mut observe,
            );
        }
    }
    emit_module_stage_audit(
        environment,
        "after-module-slot-promotion-reopt",
        module,
        Some(promo_changed.len()),
        audit_start.elapsed().as_millis(),
    );

    let mut changed_functions: BTreeSet<FunctionId> = inline_stats
        .changed_functions
        .iter()
        .chain(&flow.changed)
        .chain(&elided)
        .chain(&fusion_stats.changed_functions)
        .copied()
        .collect();
    changed_functions.extend(promo_changed);
    changed_functions.extend(bound_functions);

    // ── RC drop insertion: the terminal phase (design 20, round-7) ──────────
    //
    // Drop insertion runs HERE — once per function, AFTER the E1 inliner and
    // module-slot promotion (and the per-caller / per-promoted re-optimizations
    // those ran through the per-function pipeline) — rather than embedded in that
    // per-function pipeline, so it cannot defeat `module_slot_promotion` (a
    // refcount barrier in a loop blocks promotion of a module-global accumulator).
    // See [`crate::tir::drop_phase`] for the full structural rationale. Backend
    // conditioning lives inside the passes (`build_drop_pipeline` →
    // `target_uses_tir_drop_insertion`): on a non-activated target the phase is a
    // no-op, so this finalizer changes nothing there. The phase topology is
    // identical across every backend (the point of round-7).
    //
    // Marker-only ownership changes matter even without physical RC ops.
    // Report both kinds of mutation to consumers of the typed module.
    emit_module_stage_audit(
        environment,
        "before-drop-finalize",
        module,
        Some(changed_functions.len()),
        audit_start.elapsed().as_millis(),
    );
    changed_functions.extend(super::passes::ready_await::run(module, non_inlinable));
    observe(ModuleStep::Module(ModuleBoundary::ReadyAwait, module));
    if let Some(cache) = finalization_cache.as_deref_mut() {
        cache.record_preterminal_writes(changed_functions.iter().copied());
    }
    let mut terminal = |id, phase, body: &TirFunction| {
        observe(ModuleStep::Terminal(id, phase, body));
    };
    let drop_changed = super::drop_phase::finalize_document_observed(
        environment,
        module.ids.iter().copied().zip(module.functions.iter_mut()),
        tti,
        linkage,
        &module.table,
        finalization_cache,
        observed.then_some(&mut terminal),
    );
    observe(ModuleStep::Module(ModuleBoundary::FinalizeDrops, module));
    emit_module_stage_audit(
        environment,
        "after-drop-finalize",
        module,
        Some(drop_changed.len()),
        audit_start.elapsed().as_millis(),
    );
    changed_functions.extend(drop_changed);
    emit_module_stage_audit(
        environment,
        "after-drop-change-merge",
        module,
        Some(changed_functions.len()),
        audit_start.elapsed().as_millis(),
    );

    // S5-1.5 producer-effect instrument: how many functions now have a
    // MemGVN-forwardable typed-slot load pair (two loads with the same reaching
    // memory version, object root, and field offset). Gated on
    // `MOLT_MEMGVN_REPORT=1` so it never costs a production build.
    if environment.enabled(BackendEnv::MOLT_MEMGVN_REPORT) {
        report_memgvn_producer_effect(environment, module);
    }

    ModulePhaseOutcome {
        changed: changed_functions,
        clones: flow.clones,
    }
}

/// Count, per module, how many functions have at least one MemGVN-forwardable
/// typed-slot load PAIR: two `LoadAttr` uses sharing the same reaching memory
/// version, the same object root (alias-canonicalized), and the same field
/// offset. Such a pair is exactly what MemGVN (S5-2b) would dedup — so the count
/// is the direct producer effect of physical field regions.
///
/// Also reports the denominator (functions with ≥2 typed-slot loads at all) so a
/// zero numerator is diagnosable. Writes to stderr (the `MOLT_INLINE_STATS`
/// channel convention).
fn report_memgvn_producer_effect(environment: &BackendEnvironment, module: &TirModule) {
    use crate::tir::ops::OpCode;
    use crate::tir::passes::alias_analysis::{AliasAnalysisResult, MemRegion};
    use crate::tir::passes::memory_ssa::{MemAccess, compute_standalone};

    let mut funcs_with_two_loads = 0usize;
    let mut funcs_with_forwardable_pair = 0usize;
    let mut total_forwardable_pairs = 0usize;
    // The backend runs as a daemon whose stderr does not surface through the CLI
    // on a successful build, so the per-function lines are collected and written
    // to the debug-artifact channel as well (the module_slot_promotion pattern).
    let mut report_lines: Vec<String> = Vec::new();

    let mut raw_loads = 0usize;
    let mut raw_typedfield_loads = 0usize;
    for func in &module.functions {
        let alias = AliasAnalysisResult::compute(func);
        let mem = compute_standalone(func, &alias);

        // Key a typed-slot load by (reaching def version, object root, field
        // offset). Two loads with the same key are a forwardable pair (MemGVN
        // would dedup the second into a copy of the first). Only loads whose
        // region is a physical Field can
        // form such a pair; a GenericHeap load is clobbered by any preceding
        // GenericHeap def and never shares a precise version.
        let mut keyed: molt_ir::deterministic_hash::HashMap<(u32, u32, i64), usize> =
            molt_ir::deterministic_hash::HashMap::default();
        // Every typed-slot load, by how MemorySSA classified it: a pure Use, a
        // Def (it clobbers, so later loads cannot reuse it), and how many carry
        // a physical Field region from `typed_slot_access`.
        let (mut field_loads, mut pure, mut memssa_def, mut field_region) = (0, 0, 0, 0);
        for block in func.blocks() {
            for (op_idx, op) in block.ops.iter().enumerate() {
                if op.opcode != OpCode::LoadAttr
                    || !matches!(
                        op.origin,
                        Some(molt_ir::OpKind::Load | molt_ir::OpKind::GuardedFieldGet)
                    )
                {
                    continue;
                }
                field_loads += 1;
                let site = (block.id, op_idx);
                memssa_def += usize::from(mem.def_at(block.id, op_idx).is_some());
                let Some(MemAccess::Use {
                    def_ver, region, ..
                }) = mem.uses.get(&site)
                else {
                    continue;
                };
                pure += 1;
                // Use the exact-site region from MemorySSA. A context-free
                // alias query loses the proof of initialized inline storage.
                if !matches!(region, MemRegion::Field { .. }) {
                    continue;
                }
                field_region += 1;
                if let (Some(&obj), Some(offset)) = (op.operands.first(), op.field_offset()) {
                    let root = alias.root(obj);
                    *keyed.entry((def_ver.0, root.0, offset)).or_insert(0) += 1;
                }
            }
        }
        raw_loads += field_loads;
        raw_typedfield_loads += field_region;
        if field_loads >= 2 {
            funcs_with_two_loads += 1;
        }
        let pairs: usize = keyed.values().filter(|&&c| c >= 2).map(|&c| c - 1).sum();
        if pairs > 0 {
            funcs_with_forwardable_pair += 1;
            total_forwardable_pairs += pairs;
        }
        if field_loads > 0 {
            let line = format!(
                "[S5-1.5] fn={} module={} field_loads={field_loads} pure={pure} \
                 memssa_def={memssa_def} field_region={field_region} forwardable_pairs={pairs}",
                func.name, module.name
            );
            eprintln!("{line}");
            report_lines.push(line);
        }
    }

    let line = format!(
        "[S5-1.5] module '{}': raw typed-slot loads={raw_loads} (physical field regions={raw_typedfield_loads})",
        module.name
    );
    eprintln!("{line}");
    report_lines.push(line);
    let summary = format!(
        "[S5-1.5] module '{}': {}/{} functions (with >=2 typed-slot loads) have a MemGVN-forwardable typed-slot load pair ({} pairs total)",
        module.name, funcs_with_forwardable_pair, funcs_with_two_loads, total_forwardable_pairs
    );
    eprintln!("{summary}");
    report_lines.push(summary);

    let sanitized: String = module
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
    let _ = environment.debug_artifacts().write(
        format!("memgvn_report/{sanitized}.txt"),
        report_lines.join("\n") + "\n",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::blocks::Terminator;
    use crate::tir::function::TirFunction;
    use crate::tir::ops::{OpCode, TirOp};
    use crate::tir::types::TirType;

    fn func_calling(name: &str, callees: &[molt_ir::FunctionId]) -> TirFunction {
        let mut func = TirFunction::new(
            name.into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        let block = func.block_mut(entry);
        for callee in callees {
            block
                .ops
                .push(TirOp::new(OpCode::Call, vec![], vec![]).with_callee(*callee));
        }
        block.terminator = Terminator::Return { values: vec![] };
        func
    }

    fn module(funcs: Vec<TirFunction>) -> TirModule {
        TirModule::with_own_table("m", funcs)
    }

    #[test]
    fn module_phase_inlines_static_calls() {
        // The module phase now runs the E1 inliner (a body transform). A static
        // call `a → b` to an in-budget, exception-free, non-recursive leaf `b`
        // is inlined: a's body no longer contains the `Call` to b.
        let a = func_calling("a", &[molt_ir::FunctionId(1)]);
        // `b` is a trivial leaf: a single ConstNone op + Return. Inlinable.
        let mut b = TirFunction::new(
            "b".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let bentry = b.entry_block;
        let v = b.fresh_value();
        b.block_mut(bentry)
            .ops
            .push(TirOp::new(OpCode::ConstNone, vec![], vec![v]));
        b.block_mut(bentry).terminator = Terminator::Return { values: vec![] };

        let mut m = module(vec![a, b]);
        let tti = TargetInfo::native_release_fast();
        let entry = m.ids[0];
        let changed = run_module_observed(
            ModuleInputs {
                environment: &Default::default(),
                tti: &tti,
                non_inlinable: &Default::default(),
                linkage: None,
            },
            &mut m,
            None,
            None,
            |step| {
                let super::ModuleStep::Module(point, current) = step else {
                    return;
                };
                use crate::tir::semantics::reference::{Outcome, execute};
                let result =
                    execute(current, entry, &[], 4096).unwrap_or_else(|e| panic!("{point:?}: {e}"));
                assert_eq!(result, Outcome::Return(vec![]), "{point:?}");
            },
        )
        .changed;
        // Inlining changes a; terminal ownership markers change both a and b.
        // Each row appears once even when multiple phases change the body.
        assert_eq!(changed, BTreeSet::from([FunctionId(0), FunctionId(1)]));
        assert_eq!(
            m.functions.len(),
            2,
            "inlining preserves function definitions"
        );

        // a's body no longer has a Call op (b was inlined).
        let a_after = m.functions.iter().find(|f| f.name == "a").unwrap();
        let a_calls: usize = a_after
            .blocks()
            .flat_map(|blk| blk.ops.iter())
            .filter(|op| op.opcode == OpCode::Call)
            .count();
        assert_eq!(a_calls, 0, "the static call a→b is inlined away");

        // a is valid SSA after the merge + per-function re-optimization.
        crate::tir::verify::verify_function(a_after)
            .unwrap_or_else(|e| panic!("a invalid after module-phase inlining: {e:?}"));
    }

    /// `def add(a, b): return a + b` (framed, row 0) and `kernel()` calling
    /// `add(2, 3)` through a proven guarded call (HF-773 slice D).
    fn proven_add_module() -> TirModule {
        use crate::tir::blocks::TirBlock;
        let add = crate::tir::passes::frame_elision::tests::framed_add("add", false);
        let mut kernel = TirFunction::new(
            "kernel".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let entry = kernel.entry_block;
        let [word, two, three, sum] = [(); 4].map(|()| kernel.fresh_value());
        let exit = kernel.fresh_block();
        let int = |value: i64, result| TirOp::const_int(value, result);
        let mut call = TirOp::new(OpCode::Call, vec![word, two, three], vec![sum]);
        call.origin = Some(molt_ir::OpKind::CallGuarded);
        call.callee = Some(molt_ir::FunctionId(0));
        call.set_proven_target(true);
        let mut check = TirOp::new(OpCode::CheckException, vec![], vec![]);
        check.set_exception_label(Some(900));
        check.set_exception_edge_kind(crate::tir::op_kinds_generated::ExceptionEdgeKind::Origin);
        let body = kernel.block_mut(entry);
        body.ops = vec![
            TirOp::new(OpCode::ConstNone, vec![], vec![word]),
            int(2, two),
            int(3, three),
            call,
            check,
        ];
        body.terminator = Terminator::Return { values: vec![sum] };
        kernel.insert_block(TirBlock {
            id: exit,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Return { values: vec![] },
        });
        kernel.label_id_map.insert(exit.0, 900);
        kernel.has_exception_handling = true;
        let mut module = TirModule::with_own_table("m", vec![add, kernel]);
        // Every body arrives optimized, as the per-function pipeline leaves it.
        let llvm = TargetInfo::llvm_release_fast();
        for func in &mut module.functions {
            crate::tir::type_refine::refine_types(func);
            let _ = crate::tir::passes::run_pipeline(&Default::default(), func, &llvm);
            crate::tir::type_refine::refine_types(func);
        }
        module
    }

    fn calls(func: &TirFunction) -> usize {
        func.blocks()
            .flat_map(|block| &block.ops)
            .filter(|op| op.opcode == OpCode::Call)
            .count()
    }

    #[test]
    fn a_proven_call_inlines_its_frameless_clone() {
        let mut module = proven_add_module();
        let llvm = TargetInfo::llvm_release_fast();
        let outcome = run_module_pipeline(
            &Default::default(),
            ModuleReach::Program,
            &mut module,
            &llvm,
            &Default::default(),
            None,
            None,
            None,
        );
        assert_eq!(outcome.clones.len(), 1, "add(int, int) gets one clone");
        let clone = &module.functions[outcome.clones[0].id.index()];
        assert_eq!(
            clone.execution_context,
            molt_ir::ExecutionContextPolicy::None,
            "a nothrow clone links no frame record"
        );
        let add = module.functions.iter().find(|f| f.name == "add").unwrap();
        assert_eq!(
            add.execution_context,
            molt_ir::ExecutionContextPolicy::Local,
            "the generic body may raise and keeps its record"
        );
        let kernel = module
            .functions
            .iter()
            .find(|f| f.name == "kernel")
            .unwrap();
        assert_eq!(calls(kernel), 0, "the proven call's clone is inlined");
        assert!(outcome.changed.contains(&FunctionId(1)));
        crate::tir::verify::verify_function(kernel).expect("the merged caller verifies");
    }

    #[test]
    fn every_target_elides_unobserved_frame_records() {
        for tti in [
            TargetInfo::llvm_release_fast(),
            TargetInfo::native_release_fast(),
        ] {
            let leaf = crate::tir::passes::frame_elision::tests::framed_add("leaf", true);
            let mut module = TirModule::with_own_table("m", vec![leaf]);
            let _ = run_module_pipeline(
                &Default::default(),
                ModuleReach::Program,
                &mut module,
                &tti,
                &Default::default(),
                None,
                None,
                None,
            );
            assert_eq!(
                module.functions[0].execution_context,
                molt_ir::ExecutionContextPolicy::None
            );
        }
    }
}
