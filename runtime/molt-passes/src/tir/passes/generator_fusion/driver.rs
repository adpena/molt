use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::deterministic_hash::{HashMap, HashSet};

use super::super::super::call_graph::CallGraph;
use super::super::super::function::{TirFunction, TirModule};
use super::super::super::target_info::TargetInfo;
use super::{FusionStats, PollRefusal, apply_fusion, next_fusion_candidate, poll_fusion_refusal};

/// Run generator fusion over `module`. Returns the elided-frame statistics.
///
pub fn run_generator_fusion(
    environment: &BackendEnvironment,
    module: &mut TirModule,
    call_graph: &CallGraph,
    tti: &TargetInfo,
) -> FusionStats {
    run_observed(environment, module, call_graph, tti, &mut |_| {})
}

pub(in crate::tir) fn run_observed(
    environment: &BackendEnvironment,
    module: &mut TirModule,
    call_graph: &CallGraph,
    tti: &TargetInfo,
    observe: &mut impl FnMut(crate::tir::module_phase::ModuleStep<'_>),
) -> FusionStats {
    use crate::tir::module_phase::{Candidate, ModuleBoundary, ModuleStep};
    let mut stats = FusionStats::default();

    // Snapshot every fusable poll body up front (owned clones), keyed by name —
    // the splice reads the poll body while holding `&mut` on the caller, and the
    // borrow checker cannot prove disjointness through the module vector.
    // Each snapshot is the linearized poll: a yield continues at its resume
    // block (`linearize`).
    let poll_bodies: HashMap<molt_ir::FunctionId, TirFunction> = module
        .functions
        .iter()
        .zip(module.ids.iter().copied())
        .filter_map(|(f, id)| {
            let refusal = poll_fusion_refusal(id, f, call_graph);
            let linear = match refusal {
                None => super::linearize::linearize_poll(f),
                Some(_) => None,
            };
            let refusal = refusal.or(linear.is_none().then_some(PollRefusal::ResumeShape));
            if let Some(refusal) = refusal
                && refusal != PollRefusal::NotAGenerator
            {
                stats.refused_polls.push((f.name.clone(), refusal));
            }
            let linear = linear?;
            if tti.supports_pending_call_eval_breaker_poll()
                && let Err(site) = super::super::async_work_poll::check_coverage(environment, f)
            {
                if environment.get(BackendEnv::MOLT_DUMP_IR).is_some()
                    || environment.get(BackendEnv::TIR_DUMP).is_some()
                {
                    crate::tir::pass_manager::dump_tir_artifact(environment, f, "fusion_uncovered", &[]);
                }
                panic!(
                    "generator fusion requires post-pipeline async-work observations in poll {:?}: {}",
                    f.name,
                    site.describe(f)
                );
            }
            Some((id, linear))
        })
        .collect();
    if poll_bodies.is_empty() {
        return stats;
    }

    // Callers in deterministic (id) order.
    let mut callers: Vec<(molt_ir::FunctionId, usize)> =
        module.ids.iter().copied().zip(0..).collect();
    callers.sort_unstable();

    for (caller_id, caller_idx) in callers {
        let caller_name = module.functions[caller_idx].name.clone();
        // A reduction kernel over a generator this caller allocates declines
        // (`decline`): fold it, so the loop's `IterNextUnboxed` is the
        // iterator's one consumer, and re-optimize the caller so the folded
        // chunk loop, whose edges would otherwise still join the loop's
        // carried values, is gone before recognition.
        if super::decline::decline_reduction_kernels(&mut module.functions[caller_idx]) {
            stats.changed_functions.push(caller_id);
            super::super::reoptimize_row(
                environment,
                module,
                caller_idx,
                tti,
                ModuleBoundary::GeneratorFusion,
                observe,
            );
        }
        // Collect candidates over the current caller body, then splice them one
        // at a time (re-collecting after each splice — a successful splice
        // rewrites the caller's blocks, invalidating prior coordinates).
        // A failed transaction restores its input; a committed splice verifies
        // its output. Check the original caller only on its first candidate.
        let mut check_original = tti.supports_pending_call_eval_breaker_poll();
        let mut declined = HashSet::default();
        loop {
            let candidate = {
                let caller = &module.functions[caller_idx];
                next_fusion_candidate(caller, &poll_bodies, &declined)
            };
            let candidate = match candidate {
                None => break,
                Some(Ok(candidate)) => candidate,
                Some(Err(site)) => {
                    // The body the recognizer refused, as it saw it.
                    if environment.get(BackendEnv::MOLT_DUMP_IR).is_some()
                        || environment.get(BackendEnv::TIR_DUMP).is_some()
                    {
                        crate::tir::pass_manager::dump_tir_artifact(
                            environment,
                            &module.functions[caller_idx],
                            "fusion_refused",
                            &[],
                        );
                    }
                    let poll_name = module
                        .ids
                        .iter()
                        .position(|&id| id == site.poll)
                        .map(|index| module.functions[index].name.clone());
                    // A poll body's own refusal is already recorded; the
                    // allocation adds only a reason the body does not give.
                    if let Some(poll_name) = poll_name
                        && !(site.refusal == PollRefusal::PollNotFusable
                            && stats
                                .refused_polls
                                .iter()
                                .any(|(name, _)| *name == poll_name))
                    {
                        stats.refused_polls.push((poll_name, site.refusal));
                    }
                    declined.insert(site.alloc_val);
                    continue;
                }
            };
            if std::mem::take(&mut check_original)
                && let Err(site) = super::super::async_work_poll::check_coverage(
                    environment,
                    &module.functions[caller_idx],
                )
            {
                panic!(
                    "generator fusion requires post-pipeline async-work observations in caller {caller_name:?}: {}",
                    site.describe(&module.functions[caller_idx])
                );
            }
            let Some(poll) = poll_bodies.get(&candidate.poll) else {
                break;
            };
            let poll_owned = poll.clone();
            let caller = &mut module.functions[caller_idx];
            let unfused = caller.clone();
            let unfused_stats = stats.clone();
            let spliced = apply_fusion(
                caller,
                &poll_owned,
                &candidate,
                &mut stats,
                tti.supports_pending_call_eval_breaker_poll(),
            );
            if spliced {
                observe(ModuleStep::Candidate(Candidate::Begin));
                // Re-optimize the merged caller jointly (SCCP folds the dead
                // throw-check, LICM/escape/BCE clean up the fused loop)
                // through the module phase's one re-entry contract. The
                // consumer's latch poll stays the fused loop's poll, so
                // placement does not run again.
                super::super::reoptimize_row(
                    environment,
                    module,
                    caller_idx,
                    tti,
                    ModuleBoundary::GeneratorFusion,
                    observe,
                );
                // The merged caller's facts may prove a bracketed operation
                // callback-free (the generator's multiply once its operand is
                // the loop counter): its frame publication goes, and the loop
                // is optimized again without it (spliced_frames.md 4.4).
                if super::super::spliced_frame::prune_brackets(&mut module.functions[caller_idx])
                    != 0
                {
                    super::super::reoptimize_row(
                        environment,
                        module,
                        caller_idx,
                        tti,
                        ModuleBoundary::GeneratorFusion,
                        observe,
                    );
                }
                // The consumer's latch poll now sits inside the generator's
                // loops, which poll at their own back edges.
                if tti.supports_pending_call_eval_breaker_poll()
                    && super::super::async_work_poll::retire_spliced_polls(
                        environment,
                        &mut module.functions[caller_idx],
                    ) != 0
                {
                    super::super::reoptimize_row(
                        environment,
                        module,
                        caller_idx,
                        tti,
                        ModuleBoundary::GeneratorFusion,
                        observe,
                    );
                }
                // An observer may write through the locals proxy (3.13+) or
                // clear the escaped frame to close its suspended generator
                // (before 3.13). Both need the ordinary activation (5.1).
                let caller = &mut module.functions[caller_idx];
                let refusal = if poll_owned.frame_locals_exposed()
                    && super::super::spliced_frame::observer_bracket(caller, unfused.next_value)
                        .is_some()
                {
                    Some(PollRefusal::MutableFrame)
                } else if tti.supports_pending_call_eval_breaker_poll()
                    && let Err(boundary) =
                        super::super::async_work_poll::check_fused_coverage(environment, caller)
                {
                    if crate::tir::pass_manager::trace_func_enabled(environment, &caller.name) {
                        eprintln!("[generator-fusion] {}: uncovered {boundary:?}", caller.name);
                    }
                    Some(PollRefusal::MissingObservation)
                } else if super::super::spliced_frame::repeated_iterator_bracket(
                    caller,
                    unfused.next_value,
                ) {
                    Some(PollRefusal::RepeatedIteratorFrame)
                } else {
                    None
                };
                if let Some(refusal) = refusal {
                    observe(ModuleStep::Candidate(Candidate::Discard));
                    *caller = unfused;
                    stats = unfused_stats;
                    stats.refused_polls.push((poll_owned.name.clone(), refusal));
                    declined.insert(candidate.alloc_val);
                    continue;
                }
                observe(ModuleStep::Candidate(Candidate::Commit));
                if !stats.changed_functions.contains(&caller_id) {
                    stats.changed_functions.push(caller_id);
                }
            } else {
                // A failed transaction leaves this allocation and every other
                // site's coordinates intact. Other sites may still splice.
                declined.insert(candidate.alloc_val);
            }
        }
    }

    stats
}
