//! Final placement of Python asynchronous-work/eval-breaker observations.
//!
//! The frontend's universal `CheckException` observations carry the exact
//! exceptional successor for their lexical region. This pass marks that
//! existing authority at every generated call-return site and every canonical
//! loop backedge. `check_exception_elim` must preserve marked observations.

use molt_ir::backend_environment::{self as backend_env, BackendEnv};
use molt_ir::deterministic_hash::HashMap;
use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{FunctionIR, OpIR};
use crate::tir::analysis::AnalysisManager;
use crate::tir::blocks::{BlockId, Terminator};
use crate::tir::cfg::CFG;
use crate::tir::exception_regions::{
    ExceptionBoundaryHandler, ExceptionOpPosition, ExceptionRegionFacts, ExceptionRegions,
};
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::opcode_requires_async_work_poll_after_table;
use crate::tir::ops::{OpCode, TirOp};

use super::PassStats;

mod poll_cycles;
use super::check_exception_elim::classify::{RaiseFacts, op_clears_pending_exception};
#[cfg(test)]
use super::exception_observation::is_deferred_finally_observer;
use super::exception_observation::{
    FINALLY_PENDING_OBSERVER, PostOperationObservation, check_label, closes_lexical_region,
    post_operation_observation,
};

/// Split one authored poll into the pending-work service arm and, when
/// needed, a work-free exception observation. The producer stays before the
/// pending test, so work arriving during the producer is serviced at return.
pub(super) fn split_pending_work(
    func: &mut TirFunction,
    id: BlockId,
    at: usize,
    service_ops: Vec<TirOp>,
    fast_ops: Vec<TirOp>,
) {
    use crate::tir::blocks::TirBlock;
    use crate::tir::types::TirType;
    let pending = func.fresh_value();
    func.value_types.insert(pending, TirType::Bool);
    let service = func.fresh_block();
    let rest = func.fresh_block();
    let fast = if fast_ops.is_empty() {
        rest
    } else {
        func.fresh_block()
    };
    let source = func.blocks.get_mut(&id).expect("poll source");
    let tail = source.ops.split_off(at + 1);
    let original = source.ops.pop().expect("authored poll");
    debug_assert!(original.is_async_work_poll());
    let mut test = TirOp::new(OpCode::AsyncWorkPending, vec![], vec![pending]);
    test.source_span = original.source_span;
    source.ops.push(test);
    let term = std::mem::replace(
        &mut source.terminator,
        Terminator::CondBranch {
            cond: pending,
            then_block: service,
            then_args: vec![],
            else_block: fast,
            else_args: vec![],
        },
    );
    let arm = |id, ops| TirBlock {
        id,
        args: vec![],
        ops,
        terminator: Terminator::Branch {
            target: rest,
            args: vec![],
        },
    };
    func.blocks.insert(service, arm(service, service_ops));
    if fast != rest {
        func.blocks.insert(fast, arm(fast, fast_ops));
    }
    func.blocks.insert(
        rest,
        TirBlock {
            id: rest,
            args: vec![],
            ops: tail,
            terminator: term,
        },
    );
    func.move_loop_terminator(id, rest);
}

pub(crate) fn is_call_return_poll(op: &TirOp) -> bool {
    if op.exception_source_kind() == Some(crate::tir::op_kinds_generated::ExceptionEdgeKind::Unwind)
    {
        // Compiler cleanup forwards an existing transfer. Service asynchronous
        // work at the next authored operation, where an Origin can be captured.
        return false;
    }
    opcode_requires_async_work_poll_after_table(op.opcode)
        || (op.opcode == OpCode::Copy
            && matches!(
                op.origin,
                Some(kind) if (kind).requires_async_work_poll_after()
            ))
}

/// A back edge taken only while no asynchronous work is pending needs no poll
/// of its own. Module-slot promotion builds this shape: the promoted loop
/// tests the pending-work word at its latch and, on work, leaves for the
/// unpromoted copy of the loop, whose own back edge polls. A poll in the
/// promoted loop would run handlers while module slots sit in registers.
///
/// The test either ends the latch itself or ends the one predecessor of an
/// empty latch (the shape promotion emits, so that the back edge stays
/// unconditional for the loop recognizers).
fn back_edge_tests_pending_work(
    func: &TirFunction,
    predecessors: &HashMap<BlockId, Vec<BlockId>>,
    latch: &crate::tir::blocks::TirBlock,
    header: BlockId,
    body: &molt_ir::deterministic_hash::HashSet<BlockId>,
) -> bool {
    let tests = |block: &crate::tir::blocks::TirBlock, continues_to: BlockId| {
        matches!(
            &block.terminator,
            Terminator::CondBranch { cond, then_block, else_block, .. }
                if *else_block == continues_to
                    && !body.contains(then_block)
                    && block.ops.iter().any(|op| {
                        op.opcode == OpCode::AsyncWorkPending
                            && op.results.first() == Some(cond)
                    })
        )
    };
    if tests(latch, header) {
        return true;
    }
    latch.ops.is_empty()
        && matches!(
            predecessors.get(&latch.id).map(Vec::as_slice),
            Some([only]) if func.blocks.get(only).is_some_and(|block| tests(block, latch.id))
        )
}

fn mark_poll(op: &mut TirOp) -> bool {
    op.mark_async_work_poll()
}

/// Find the payload-bearing observation that services a loop backedge when
/// non-raising bookkeeping follows it in the latch block.
pub(crate) fn latch_check_site(
    func: &TirFunction,
    latch: BlockId,
    predecessors: &HashMap<BlockId, Vec<BlockId>>,
    raise: &RaiseFacts,
) -> Option<(BlockId, usize)> {
    let mut current = latch;
    let mut visited = BTreeSet::new();
    loop {
        if !visited.insert(current) {
            return None;
        }
        let block = func.blocks.get(&current)?;
        for (index, op) in block.ops.iter().enumerate().rev() {
            if op.opcode == OpCode::CheckException {
                return check_label(op).map(|_| (current, index));
            }
            if crate::tir::dominators::is_exception_transfer_edge(op.opcode)
                || closes_lexical_region(op)
                || op_clears_pending_exception(op)
                || raise.op_may_raise(op)
            {
                return None;
            }
        }
        let [predecessor] = predecessors.get(&current)?.as_slice() else {
            return None;
        };
        let Terminator::Branch { target, .. } = &func.blocks.get(predecessor)?.terminator else {
            return None;
        };
        if *target != current {
            return None;
        }
        current = *predecessor;
    }
}

fn dump_lexical_custody_failure(func: &TirFunction, position: ExceptionOpPosition) {
    if backend_env::var_os(BackendEnv::MOLT_DUMP_IR).is_none()
        && backend_env::var_os(BackendEnv::TIR_DUMP).is_none()
    {
        return;
    }
    eprintln!(
        "[EXCEPTION-CUSTODY] function={} boundary={position:?}",
        func.name
    );
    if let Some(block) = func.blocks.get(&position.block) {
        let start = position.op_index.saturating_sub(6);
        for (index, op) in block.ops.iter().enumerate().skip(start).take(12) {
            eprintln!("[EXCEPTION-CUSTODY] boundary-op {index}: {op:?}");
        }
        eprintln!("[EXCEPTION-CUSTODY] boundary-term {:?}", block.terminator);
    }
    let mut blocks: Vec<_> = func.blocks.values().collect();
    blocks.sort_by_key(|block| block.id);
    let mut predecessor_count = 0;
    let mut suspend_count = 0;
    for block in &blocks {
        if matches!(block.terminator, Terminator::StateDispatch { .. }) {
            eprintln!(
                "[EXCEPTION-CUSTODY] dispatch {:?}: {:?}",
                block.id, block.terminator
            );
        }
        let mut predecessor = false;
        block
            .terminator
            .for_each_edge(|target, _| predecessor |= target == position.block);
        if predecessor && predecessor_count < 8 {
            predecessor_count += 1;
            eprintln!(
                "[EXCEPTION-CUSTODY] predecessor {:?}: {:?}",
                block.id, block.terminator
            );
            for (index, op) in block.ops.iter().enumerate().rev().take(8).rev() {
                eprintln!("[EXCEPTION-CUSTODY] predecessor-op {index}: {op:?}");
            }
        }
        for (index, op) in block.ops.iter().enumerate() {
            if !matches!(op.opcode, OpCode::StateTransition | OpCode::StateYield)
                || suspend_count >= 16
            {
                continue;
            }
            suspend_count += 1;
            eprintln!("[EXCEPTION-CUSTODY] suspend {:?}/{index}: {op:?}", block.id);
            if let Some(pending) = op.operands.last() {
                for definition_block in &blocks {
                    if let Some(arg) = definition_block.args.iter().find(|arg| arg.id == *pending) {
                        eprintln!(
                            "[EXCEPTION-CUSTODY] pending-arg {:?}: {arg:?}",
                            definition_block.id
                        );
                    }
                    for definition in &definition_block.ops {
                        if definition.results.contains(pending) {
                            eprintln!(
                                "[EXCEPTION-CUSTODY] pending-def {:?}: {definition:?}",
                                definition_block.id
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Resolve a reachable insertion boundary. The outer `Option` is reachability;
/// the inner `Option` is depth zero versus a labeled lexical handler.
pub(crate) fn reachable_lexical_handler(
    facts: &ExceptionRegionFacts,
    func: &TirFunction,
    position: ExceptionOpPosition,
) -> Option<Option<i64>> {
    match facts.lexical_handler_before(position) {
        Ok(ExceptionBoundaryHandler::Unreachable) => None,
        Ok(ExceptionBoundaryHandler::DepthZero) => Some(None),
        Ok(ExceptionBoundaryHandler::Labeled(label)) => Some(Some(label)),
        Ok(ExceptionBoundaryHandler::Anonymous { destination, .. }) => Some(Some(destination)),
        Err(error) => {
            dump_lexical_custody_failure(func, position);
            panic!(
                "async-work poll boundary in function {:?} has invalid lexical custody: {error:?}",
                func.name,
            )
        }
    }
}

#[derive(Debug)]
struct PollPlacementPlan {
    call_sites: Vec<(BlockId, usize, Option<i64>)>,
    /// Each polled latch, the headers its back edges enter, and the handler
    /// its poll raises to.
    latch_sites: Vec<(BlockId, BTreeSet<BlockId>, Option<i64>)>,
    predecessors: HashMap<BlockId, Vec<BlockId>>,
    raise: RaiseFacts,
}

/// Each back edge `(latch, header)` that needs a poll of its own: a retreating
/// terminator edge of a depth-first walk from the entry over the full CFG,
/// the edges `LoopForest` reads. Every cycle contains a retreating edge,
/// reducible or not. On a reducible CFG the retreating edges are exactly the
/// natural-loop back edges, so those latches are the loop forest's. A
/// generator's resume dispatch enters a loop mid-body: that loop has no
/// natural header, and only the walk finds its back edge (HF-1052).
///
/// The body that decides whether a back edge tests pending work is the
/// header and every reachable block that reaches one of its retreating
/// sources without passing the header: the natural loop body when the header
/// dominates its sources.
fn polled_latches(
    func: &TirFunction,
    predecessors: &HashMap<BlockId, Vec<BlockId>>,
) -> BTreeSet<(BlockId, BlockId)> {
    use molt_ir::deterministic_hash::HashSet;
    let mut successors: HashMap<BlockId, Vec<BlockId>> = HashMap::default();
    for (&block, preds) in predecessors {
        for &pred in preds {
            successors.entry(pred).or_default().push(block);
        }
    }
    for next in successors.values_mut() {
        next.sort_unstable();
    }
    let mut sources: BTreeMap<BlockId, Vec<BlockId>> = BTreeMap::new();
    let mut visited: HashSet<BlockId> = HashSet::from_iter([func.entry_block]);
    let mut on_stack = visited.clone();
    let mut stack = vec![(func.entry_block, 0usize)];
    while let Some(top) = stack.last_mut() {
        let block = top.0;
        let Some(&target) = successors.get(&block).and_then(|next| next.get(top.1)) else {
            on_stack.remove(&block);
            stack.pop();
            continue;
        };
        top.1 += 1;
        if on_stack.contains(&target) {
            sources.entry(target).or_default().push(block);
        } else if visited.insert(target) {
            on_stack.insert(target);
            stack.push((target, 0));
        }
    }
    let mut latches = BTreeSet::new();
    for (&header, tails) in &sources {
        let mut body: HashSet<BlockId> = HashSet::from_iter([header]);
        let mut work: Vec<BlockId> = tails
            .iter()
            .copied()
            .filter(|&tail| body.insert(tail))
            .collect();
        while let Some(block) = work.pop() {
            for &pred in predecessors.get(&block).into_iter().flatten() {
                if visited.contains(&pred) && body.insert(pred) {
                    work.push(pred);
                }
            }
        }
        for &tail in tails {
            let latch = &func.blocks[&tail];
            let mut reaches_header = false;
            latch
                .terminator
                .for_each_edge(|target, _| reaches_header |= target == header);
            if reaches_header
                && !back_edge_tests_pending_work(func, predecessors, latch, header, &body)
            {
                latches.insert((tail, header));
            }
        }
    }
    latches
}

/// The marked check that polls after the call at `(block, index)`, when that
/// call is a call-return poll site (J4, call_anatomy.md 4.8).
pub(crate) fn call_return_poll(
    func: &TirFunction,
    block: BlockId,
    index: usize,
    predecessors: &HashMap<BlockId, Vec<BlockId>>,
    raise: &RaiseFacts,
) -> Option<(BlockId, usize)> {
    if !is_call_return_poll(&func.blocks.get(&block)?.ops[index]) {
        return None;
    }
    match post_operation_observation(func, block, index, predecessors, raise)? {
        PostOperationObservation::Check(check_block, check_index)
            if func.blocks[&check_block].ops[check_index].is_async_work_poll() =>
        {
            Some((check_block, check_index))
        }
        _ => None,
    }
}

/// Retire the polls of calls the inliner replaced with their bodies.
///
/// J4 asks for a poll after a call that may run Python code, because the
/// callee can run for an unbounded time. An inlined call is no call: the
/// spliced body keeps the polls of its own calls and loop back edges, so the
/// check that followed the call keeps its poll only while it still serves a
/// remaining call or a loop back edge. Its exception observation stays; check
/// elimination deletes it when nothing before it can raise. A poll that
/// survived would run in a block every iteration runs, and frame-home
/// placement must then write every home before it on each iteration.
///
/// `polls` are the positions of those checks in `func` after the splices.
/// Returns how many polls were retired.
pub(crate) fn retire_inlined_call_polls(
    func: &mut TirFunction,
    polls: &[(BlockId, usize)],
) -> usize {
    if polls.is_empty() {
        return 0;
    }
    let predecessors = crate::tir::dominators::build_pred_map(func);
    let raise = RaiseFacts::of(func);
    let mut required: BTreeSet<(BlockId, usize)> = polled_latches(func, &predecessors)
        .into_iter()
        .filter_map(|(latch, _)| latch_check_site(func, latch, &predecessors, &raise))
        .collect();
    for (&block_id, block) in &func.blocks {
        for index in 0..block.ops.len() {
            if let Some(site) = call_return_poll(func, block_id, index, &predecessors, &raise) {
                required.insert(site);
            }
        }
    }
    let mut retired = 0;
    for &(block_id, index) in polls {
        let check = &mut func
            .blocks
            .get_mut(&block_id)
            .expect("an inlined call's poll block is gone")
            .ops[index];
        assert_eq!(
            check.opcode,
            OpCode::CheckException,
            "an inlined call's poll moved"
        );
        if !required.contains(&(block_id, index)) && check.clear_async_work_poll() {
            retired += 1;
        }
    }
    retired
}

/// Retire the unconditional polls a splice left serving no back edge and no
/// call (generator fusion, spliced_frames.md 5.2).
///
/// A fused consumer's latch poll ran once per consumer iteration; after the
/// splice the generator's own loops poll at their back edges, so a consumer
/// body inside such a loop would poll twice per iteration, and frame-home
/// placement must write every home before an unconditional poll. The rule is
/// J4's: a poll stays at a loop back edge or after a call
/// ([`retire_inlined_call_polls`]). Polls on a cold service arm (dominated by
/// the taken edge of an `AsyncWorkPending` test) or inside a spliced frame's
/// bracket are never candidates. If the retirement would
/// leave any boundary uncovered, nothing is retired.
pub(crate) fn retire_spliced_polls(func: &mut TirFunction) -> usize {
    let serviced: BTreeSet<BlockId> = func
        .blocks
        .values()
        .filter_map(|block| match &block.terminator {
            Terminator::CondBranch {
                cond, then_block, ..
            } if block
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::AsyncWorkPending && op.results == [*cond]) =>
            {
                Some(*then_block)
            }
            _ => None,
        })
        .collect();
    let dominators = crate::tir::dominators::compute_dominator_tree(
        func,
        &crate::tir::dominators::build_pred_map(func),
    );
    let on_service_arm =
        |block: BlockId| serviced.iter().any(|&arm| dominators.dominates(arm, block));
    let mut polls: Vec<(BlockId, usize)> = func
        .blocks
        .iter()
        .filter(|(id, _)| !on_service_arm(**id))
        .flat_map(|(&id, block)| {
            block
                .ops
                .iter()
                .enumerate()
                .filter(|&(index, op)| {
                    op.opcode == OpCode::CheckException
                        && op.is_async_work_poll()
                        && !in_frame_bracket(&block.ops, index)
                })
                .map(move |(index, _)| (id, index))
        })
        .collect();
    polls.sort_unstable();
    if polls.is_empty() {
        return 0;
    }
    if check_coverage(func).is_err() {
        return 0;
    }
    let before = func.clone();
    let retired = retire_inlined_call_polls(func, &polls);
    let coverage = if retired > 0 {
        check_coverage(func)
    } else {
        Ok(())
    };
    if crate::tir::pass_manager::trace_func_enabled(&func.name) {
        eprintln!(
            "[async-work-poll] {}: {} unconditional poll(s), {retired} retired, coverage {coverage:?}",
            func.name,
            polls.len()
        );
    }
    if coverage.is_err() {
        *func = before;
        return 0;
    }
    retired
}

/// Whether the poll at `index` services work inside a spliced frame's
/// published records (a link before it or an unlink after it). Such a poll
/// is frame elision's poll service, not an inlined call's, so retirement
/// never considers it.
fn in_frame_bracket(ops: &[TirOp], index: usize) -> bool {
    use molt_ir::runtime_fn_generated::RuntimeFn;
    let linked = |op: &TirOp| {
        matches!(
            op.runtime,
            Some(RuntimeFn::SplicedFrameLink | RuntimeFn::SplicedFrameBindHome)
        )
    };
    index
        .checked_sub(1)
        .and_then(|before| ops.get(before))
        .is_some_and(linked)
        || ops
            .get(index + 1)
            .is_some_and(|op| op.runtime == Some(RuntimeFn::SplicedFramePop))
}

fn placement_plan(func: &TirFunction, am: &mut AnalysisManager) -> PollPlacementPlan {
    let region_facts = am.get::<ExceptionRegions>(func).clone();
    let predecessors = crate::tir::dominators::build_pred_map(func);
    let raise = RaiseFacts::of(func);
    let latches = polled_latches(func, &predecessors);

    let call_sites = call_poll_boundaries(func, &region_facts);
    let mut latch_sites_by_block: BTreeMap<_, (BTreeSet<_>, Option<i64>)> = BTreeMap::new();
    for (latch, header) in latches {
        let position = ExceptionOpPosition {
            block: latch,
            op_index: func.blocks[&latch].ops.len(),
        };
        let Some(target) = reachable_lexical_handler(&region_facts, func, position) else {
            continue;
        };
        let entry = latch_sites_by_block
            .entry(latch)
            .or_insert_with(|| (BTreeSet::new(), target));
        assert_eq!(
            entry.1, target,
            "one latch boundary cannot have header-dependent exception custody"
        );
        entry.0.insert(header);
    }
    let latch_sites = latch_sites_by_block
        .into_iter()
        .map(|(latch, (headers, target))| (latch, headers, target))
        .collect();

    PollPlacementPlan {
        call_sites,
        latch_sites,
        predecessors,
        raise,
    }
}

/// One lexical authority for authored call-return checks and the verifier.
fn call_poll_boundaries(
    func: &TirFunction,
    region_facts: &ExceptionRegionFacts,
) -> Vec<(BlockId, usize, Option<i64>)> {
    // Native glue returns to its caller before observing pending work.
    let mut call_sites = Vec::new();
    if func.execution_kind.polls_call_returns() {
        for (&block_id, block) in &func.blocks {
            for (index, op) in block.ops.iter().enumerate() {
                if is_call_return_poll(op) {
                    let position = ExceptionOpPosition {
                        block: block_id,
                        op_index: index + 1,
                    };
                    if let Some(target) = reachable_lexical_handler(region_facts, func, position) {
                        call_sites.push((block_id, index, target));
                    }
                }
            }
        }
    }
    call_sites
}

fn observation_is_marked(func: &TirFunction, observation: PostOperationObservation) -> bool {
    let (block, index) = match observation {
        PostOperationObservation::Check(block, index)
        | PostOperationObservation::DeferredFinally(block, index) => (block, index),
    };
    func.blocks[&block].ops[index].is_async_work_poll()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UncoveredPoll {
    Call {
        block: BlockId,
        op_index: usize,
    },
    /// The edge `from -> to` closes an executable cycle that observes no
    /// pending async work.
    Cycle {
        from: BlockId,
        to: BlockId,
    },
    /// A fused generator's back edge `block -> header` lost its authored
    /// resume observation.
    Resume {
        block: BlockId,
        header: BlockId,
    },
}

/// Check the async-work contract in the current CFG: every call return the
/// target polls is observed, and every executable cycle observes pending work
/// (HF-1045). The cycle half reads the CFG only, never placement's latches, so
/// it checks placement independently. A rejected rewrite retains the exact
/// producer or edge whose async-work proof is missing.
pub(crate) fn check_coverage(func: &TirFunction) -> Result<(), UncoveredPoll> {
    if func.execution_kind.polls_call_returns() {
        let mut analyses = AnalysisManager::new();
        let sites = call_poll_boundaries(func, analyses.get::<ExceptionRegions>(func));
        if !sites.is_empty() {
            let predecessors = crate::tir::dominators::build_pred_map(func);
            let raise = RaiseFacts::of(func);
            for (block, op_index, _) in sites {
                if !post_operation_observation(func, block, op_index, &predecessors, &raise)
                    .is_some_and(|observation| observation_is_marked(func, observation))
                {
                    return Err(UncoveredPoll::Call { block, op_index });
                }
            }
        }
    }
    poll_cycles::verify(func)
}

/// A fused generator's fast and cold arms can share a chain of empty blocks
/// before the backedge. A third predecessor could have bypassed both arms.
fn has_conditional_latch_poll(
    func: &TirFunction,
    mut join: BlockId,
    predecessors: &HashMap<BlockId, Vec<BlockId>>,
) -> bool {
    let mut seen = BTreeSet::new();
    while func.blocks[&join].ops.is_empty() && seen.insert(join) {
        match predecessors[&join].as_slice() {
            [only] if matches!(func.blocks[only].terminator, Terminator::Branch { target, .. } if target == join) =>
            {
                join = *only;
            }
            &[left, right] => {
                return services_pending_before_join(func, left, right, join, predecessors)
                    || services_pending_before_join(func, right, left, join, predecessors);
            }
            _ => return false,
        }
    }
    false
}

/// The cold arm executes the published generator's marked check on pending
/// work. Every other incoming edge to the join must test that work is absent.
fn services_pending_before_join(
    func: &TirFunction,
    gate: BlockId,
    service: BlockId,
    join: BlockId,
    predecessors: &HashMap<BlockId, Vec<BlockId>>,
) -> bool {
    let gate_block = &func.blocks[&gate];
    let Terminator::CondBranch {
        cond,
        then_block,
        else_block,
        ..
    } = &gate_block.terminator
    else {
        return false;
    };
    let Some((test, before_test)) = gate_block.ops.split_last() else {
        return false;
    };
    if *then_block != service
        || *else_block != join
        || test.opcode != OpCode::AsyncWorkPending
        || test.results.as_slice() != [*cond]
        || before_test
            .iter()
            .any(|op| crate::tir::dominators::is_exception_transfer_edge(op.opcode))
    {
        return false;
    }
    let cold = &func.blocks[&service];
    predecessors[&service].as_slice() == [gate]
        && matches!(cold.terminator, Terminator::Branch {target, ..} if target == join)
        && super::spliced_frame::poll_service(&cold.ops)
            .is_some_and(|poll| check_label(poll) != func.label_id_map.get(&join.0).copied())
}

/// A fused generator must also preserve the authored resume observations.
/// Other polls in its loop may precede the resume, so cycle coverage alone
/// cannot prove that the splice preserved the observable generator boundary.
pub(super) fn check_fused_coverage(func: &TirFunction) -> Result<(), UncoveredPoll> {
    check_coverage(func)?;
    let plan = placement_plan(func, &mut AnalysisManager::new());
    for (latch, headers, _) in &plan.latch_sites {
        if latch_check_site(func, *latch, &plan.predecessors, &plan.raise)
            .is_some_and(|(block, index)| func.blocks[&block].ops[index].is_async_work_poll())
            || super::spliced_frame::ends_with_poll_bracket(&func.blocks[latch].ops)
            || has_conditional_latch_poll(func, *latch, &plan.predecessors)
        {
            continue;
        }
        if let Some(&header) = headers.iter().find(|header| {
            !super::spliced_frame::starts_with_poll_bracket(&func.blocks[header].ops)
        }) {
            return Err(UncoveredPoll::Resume {
                block: *latch,
                header,
            });
        }
    }
    Ok(())
}

impl UncoveredPoll {
    /// The uncovered site with its operation, for a diagnostic.
    pub(crate) fn describe(self, func: &TirFunction) -> String {
        match self {
            Self::Call { block, op_index } => {
                let op = &func.blocks[&block].ops[op_index];
                format!(
                    "call {:?} (runtime {:?}) at {block:?} op {op_index} (source span {:?}) has no async-work observation",
                    op.opcode, op.runtime, op.source_span
                )
            }
            Self::Resume { block, header } => format!(
                "resume latch {block:?} into loop header {header:?} has no authored async-work poll"
            ),
            Self::Cycle { from, to } => {
                format!("execution cycle through {from:?} -> {to:?} has no async-work observation")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub(crate) struct PreSsaMaterialization {
    pub(crate) markers_changed: usize,
    pub(crate) transfers_inserted: usize,
}

fn latch_insertion_index(ir: &FunctionIR, cfg: &CFG, latch: BlockId) -> usize {
    let block = cfg
        .blocks
        .get(latch.0 as usize)
        .unwrap_or_else(|| panic!("async-work latch {latch} has no SimpleIR block"));
    if block.start_op == block.end_op {
        return block.end_op;
    }
    let last = block.end_op - 1;
    if crate::tir::is_structural(ir.ops[last].kind) {
        last
    } else {
        block.end_op
    }
}

/// A resume dispatch can enter the middle of a Python loop. Its header need
/// not dominate the continue until fusion linearizes the resume. Preserve the
/// authored observation on the executable backedge, including its exception
/// target and payload. Lexical loop ends can survive as unreachable markers.
fn preserve_resumed_latch_checks(
    ir: &mut FunctionIR,
    preview: &mut TirFunction,
    cfg: &CFG,
    plan: &PollPlacementPlan,
) -> usize {
    let reachable = crate::tir::dominators::executable_reachable_blocks(preview);
    let mut marked = 0;
    for block in &cfg.blocks {
        let latch = BlockId(u32::try_from(block.id).expect("SimpleIR block exceeds BlockId"));
        if !reachable.contains(&latch) {
            continue;
        }
        let Terminator::Branch { target, .. } = &preview.blocks[&latch].terminator else {
            continue;
        };
        let Some(end) = preview.loop_pairs.get(target) else {
            continue;
        };
        let ops = &ir.ops[block.start_op..block.end_op];
        let is_continue = ops
            .last()
            .is_some_and(|op| op.kind == molt_ir::OpKind::LoopContinue);
        let is_end = *end == latch
            && ops
                .first()
                .is_some_and(|op| op.kind == molt_ir::OpKind::LoopEnd);
        if !(is_continue || is_end) {
            continue;
        }
        if let Some((owner, index)) =
            latch_check_site(preview, latch, &plan.predecessors, &plan.raise)
        {
            let check = &mut preview.blocks.get_mut(&owner).unwrap().ops[index];
            if check.exception_edge_kind()
                == Some(crate::tir::op_kinds_generated::ExceptionEdgeKind::Unwind)
                && check.mark_async_work_poll()
            {
                let origin = check.source_op_index().expect("prepared latch observation");
                ir.ops[origin].kind = molt_ir::OpKind::AsyncWorkPoll;
                marked += 1;
            }
        }
    }
    marked
}

/// Materialize every missing asynchronous-work observation in SimpleIR before
/// SSA conversion. This is the sole insertion authority: SSA already owns the
/// handler environment and therefore authors payload operands exactly once.
///
/// A call inside generated `finally` arbitration is different: its pending
/// exception is intentionally consumed by `exception_finally_pending_observer`
/// so replacement and `__context__` chaining can complete. Such a boundary gets
/// a branchless poll; every other missing boundary gets an explicit transfer.
///
/// `preview` is a placement-only lift whose source indices are physical
/// positions in this exact `ir` stream. Durable transported source provenance
/// is restored by the owning lowerer after materialization.
pub(crate) fn materialize_before_ssa(
    ir: &mut FunctionIR,
    preview: &mut TirFunction,
    stateful: bool,
) -> PreSsaMaterialization {
    #[derive(Debug, Clone, Copy, Eq, PartialEq)]
    enum Target {
        Handler(i64),
        FunctionExit,
    }

    let mut am = AnalysisManager::new();
    let plan = placement_plan(preview, &mut am);
    let simple_cfg = CFG::build(&ir.ops);
    let mut insertions: BTreeMap<usize, Target> = BTreeMap::new();
    let mut markers_changed = 0;

    let mut record = |index: usize, target: Target| {
        if let Some(previous) = insertions.insert(index, target) {
            assert_eq!(
                previous, target,
                "one async-work boundary cannot have conflicting exception custody"
            );
        }
    };

    for (block, index, target) in &plan.call_sites {
        match post_operation_observation(preview, *block, *index, &plan.predecessors, &plan.raise) {
            Some(PostOperationObservation::Check(..)) => {}
            Some(PostOperationObservation::DeferredFinally(observer_block, observer_index)) => {
                let prepared_index = preview.blocks[&observer_block].ops[observer_index]
                    .source_op_index()
                    .expect("deferred-finally observer lost its prepared SimpleIR position");
                assert_eq!(
                    ir.ops[prepared_index].kind, FINALLY_PENDING_OBSERVER,
                    "deferred-finally observer source kind drifted before SSA materialization"
                );
                if !ir.ops[prepared_index].async_work_poll {
                    ir.ops[prepared_index].async_work_poll = true;
                    let observer =
                        &mut preview.blocks.get_mut(&observer_block).unwrap().ops[observer_index];
                    assert!(
                        mark_poll(observer),
                        "SimpleIR and preview TIR async-work markers must change together"
                    );
                    markers_changed += 1;
                }
            }
            None => {
                let prepared_index = preview.blocks[block].ops[*index]
                    .source_op_index()
                    .expect("async-work call lost its prepared SimpleIR position");
                record(
                    prepared_index + 1,
                    target.map_or(Target::FunctionExit, Target::Handler),
                );
            }
        }
    }
    for (latch, _, target) in &plan.latch_sites {
        if latch_check_site(preview, *latch, &plan.predecessors, &plan.raise).is_none() {
            record(
                latch_insertion_index(ir, &simple_cfg, *latch),
                target.map_or(Target::FunctionExit, Target::Handler),
            );
        }
    }

    if stateful {
        markers_changed += preserve_resumed_latch_checks(ir, preview, &simple_cfg, &plan);
    }

    if insertions.is_empty() {
        return PreSsaMaterialization {
            markers_changed,
            transfers_inserted: 0,
        };
    }
    let function_exit = insertions
        .values()
        .any(|target| *target == Target::FunctionExit)
        .then(|| crate::tir::clone_support::LabelAllocator::for_simple_ir(ir).fresh());
    let insertion_count = insertions.len();
    let original_ops = std::mem::take(&mut ir.ops);
    let original_len = original_ops.len();
    let mut insertion_iter = insertions.into_iter().peekable();
    let mut materialized_ops = Vec::with_capacity(
        original_len + insertion_count + if function_exit.is_some() { 2 } else { 0 },
    );
    let materialized_poll = |target| OpIR {
        kind: molt_ir::OpKind::AsyncWorkPoll,
        value: match target {
            Target::Handler(label) => Some(label),
            Target::FunctionExit => function_exit,
        },
        ..OpIR::new(molt_ir::OpKind::AsyncWorkPoll)
    };
    for (index, op) in original_ops.into_iter().enumerate() {
        if insertion_iter.peek().is_some_and(|(at, _)| *at == index) {
            let (_, target) = insertion_iter.next().expect("peeked insertion");
            materialized_ops.push(materialized_poll(target));
        }
        materialized_ops.push(op);
    }
    if insertion_iter
        .peek()
        .is_some_and(|(at, _)| *at == original_len)
    {
        let (_, target) = insertion_iter.next().expect("peeked terminal insertion");
        materialized_ops.push(materialized_poll(target));
    }
    assert!(
        insertion_iter.next().is_none(),
        "async-work insertion index exceeds SimpleIR length"
    );
    if let Some(label) = function_exit {
        materialized_ops.push(OpIR {
            kind: molt_ir::OpKind::Label,
            value: Some(label),
            ..OpIR::new(molt_ir::OpKind::Label)
        });
        materialized_ops.push(OpIR {
            kind: molt_ir::OpKind::RetVoid,
            ..OpIR::new(molt_ir::OpKind::RetVoid)
        });
    }
    ir.ops = materialized_ops;
    PreSsaMaterialization {
        markers_changed,
        transfers_inserted: insertion_count,
    }
}

pub fn run(func: &mut TirFunction, am: &mut AnalysisManager) -> PassStats {
    let mut stats = PassStats {
        name: "async_work_poll",
        ..Default::default()
    };

    let plan = placement_plan(func, am);
    for (block_id, index, _) in plan.call_sites {
        let observation =
            post_operation_observation(func, block_id, index, &plan.predecessors, &plan.raise);
        if let Some(PostOperationObservation::Check(existing_block, existing_index)) = observation {
            let block = func.blocks.get_mut(&existing_block).unwrap();
            stats.attrs_changed += usize::from(mark_poll(&mut block.ops[existing_index]));
            continue;
        }
        if let Some(PostOperationObservation::DeferredFinally(observer_block, observer_index)) =
            observation
        {
            let observer = &mut func.blocks.get_mut(&observer_block).unwrap().ops[observer_index];
            stats.attrs_changed += usize::from(mark_poll(observer));
            continue;
        }
        panic!(
            "async-work post-call {block_id} op#{index} in function {:?} has no pre-SSA-authored exception transfer; materialize async-work boundaries before SSA conversion",
            func.name
        );
    }

    for (latch, _, _) in plan.latch_sites {
        let existing_site = latch_check_site(func, latch, &plan.predecessors, &plan.raise);
        if let Some((existing_block, existing_index)) = existing_site {
            let check = &mut func.blocks.get_mut(&existing_block).unwrap().ops[existing_index];
            stats.attrs_changed += usize::from(mark_poll(check));
            continue;
        }
        panic!(
            "async-work loop latch {latch} in function {:?} has no pre-SSA-authored exception transfer; materialize async-work boundaries before SSA conversion",
            func.name
        );
    }

    if stats.total_changes() != 0 {
        func.has_exception_handling = true;
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::analysis::AnalysisManager;
    use crate::tir::blocks::{BlockId, LoopRole, Terminator, TirBlock};
    use crate::tir::function::TirFunction;
    use crate::tir::ops::{AttrDict, AttrValue, Dialect};
    use crate::tir::types::TirType;
    use crate::tir::values::{TirValue, ValueId};

    fn op(opcode: OpCode) -> TirOp {
        TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode,
            operands: vec![],
            results: vec![],
            attrs: AttrDict::default(),
            source_span: None,
        }
    }

    fn labeled_op(opcode: OpCode, label: i64) -> TirOp {
        let mut op = op(opcode);
        op.attrs.insert("value".into(), AttrValue::Int(label));
        op
    }

    /// The frontend's operation-local check: it observes the preceding
    /// operation's own failure, so its exceptional edge is Origin.
    fn check(label: i64) -> TirOp {
        let mut check = labeled_op(OpCode::CheckException, label);
        check.set_exception_edge_kind(crate::tir::op_kinds_generated::ExceptionEdgeKind::Origin);
        check
    }

    fn call() -> TirOp {
        let mut call = op(OpCode::Call);
        call.attrs
            .insert("s_value".into(), AttrValue::Str("work".into()));
        call
    }

    // Destinations are explicit fixture data, never inferred from references.
    fn add_handler(func: &mut TirFunction, label: i64, ops: Vec<TirOp>) {
        assert!(
            !func
                .label_id_map
                .values()
                .any(|existing| *existing == label)
        );
        let handler = func.fresh_block();
        func.label_id_map.insert(handler.0, label);
        func.blocks.insert(
            handler,
            TirBlock {
                id: handler,
                args: vec![],
                ops,
                terminator: Terminator::Return { values: vec![] },
            },
        );
    }

    fn assert_valid(func: &TirFunction) {
        crate::tir::verify::verify_function(func).unwrap_or_else(|errors| {
            panic!("invalid async-work fixture {}: {errors:?}", func.name)
        });
    }

    fn run_verified(func: &mut TirFunction) -> PassStats {
        assert_valid(func);
        let stats = run(func, &mut AnalysisManager::new());
        assert_valid(func);
        stats
    }

    fn exception_pop() -> TirOp {
        let mut op = op(OpCode::Copy);
        op.origin = Some(molt_ir::OpKind::ExceptionPop);
        op
    }

    fn deferred_finally_payload_ir() -> FunctionIR {
        FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "deferred_finally_payload".into(),
            params: vec![
                "__molt_closure__".into(),
                "self".into(),
                "exception_stack_token".into(),
                "exception_stack_depth".into(),
            ],
            ops: vec![
                OpIR {
                    kind: molt_ir::OpKind::TryStart,
                    value: Some(93),
                    ..OpIR::new(molt_ir::OpKind::TryStart)
                },
                OpIR {
                    kind: molt_ir::OpKind::TryStart,
                    value: Some(96),
                    ..OpIR::new(molt_ir::OpKind::TryStart)
                },
                OpIR {
                    kind: molt_ir::OpKind::TryEnd,
                    value: Some(96),
                    ..OpIR::new(molt_ir::OpKind::TryEnd)
                },
                OpIR {
                    kind: molt_ir::OpKind::Jump,
                    value: Some(97),
                    ..OpIR::new(molt_ir::OpKind::Jump)
                },
                OpIR {
                    kind: molt_ir::OpKind::Label,
                    value: Some(96),
                    ..OpIR::new(molt_ir::OpKind::Label)
                },
                OpIR {
                    kind: molt_ir::OpKind::TryEnd,
                    value: Some(96),
                    ..OpIR::new(molt_ir::OpKind::TryEnd)
                },
                OpIR {
                    kind: molt_ir::OpKind::Label,
                    value: Some(97),
                    ..OpIR::new(molt_ir::OpKind::Label)
                },
                OpIR {
                    kind: molt_ir::OpKind::Call,
                    s_value: Some("cleanup".into()),
                    out: Some("cleanup_result".into()),
                    ..OpIR::new(molt_ir::OpKind::Call)
                },
                OpIR {
                    kind: FINALLY_PENDING_OBSERVER,
                    out: Some("cleanup_pending".into()),
                    ..OpIR::new(FINALLY_PENDING_OBSERVER)
                },
                OpIR {
                    kind: molt_ir::OpKind::ConstNone,
                    out: Some("none_value".into()),
                    ..OpIR::new(molt_ir::OpKind::ConstNone)
                },
                OpIR {
                    kind: molt_ir::OpKind::Is,
                    args: Some(vec!["cleanup_pending".into(), "none_value".into()]),
                    out: Some("cleanup_succeeded".into()),
                    ..OpIR::new(molt_ir::OpKind::Is)
                },
                OpIR {
                    kind: molt_ir::OpKind::If,
                    args: Some(vec!["cleanup_succeeded".into()]),
                    ..OpIR::new(molt_ir::OpKind::If)
                },
                OpIR {
                    kind: molt_ir::OpKind::ConstNone,
                    out: Some("selected_pending".into()),
                    ..OpIR::new(molt_ir::OpKind::ConstNone)
                },
                OpIR {
                    kind: molt_ir::OpKind::Else,
                    ..OpIR::new(molt_ir::OpKind::Else)
                },
                OpIR {
                    kind: molt_ir::OpKind::CopyVar,
                    var: Some("cleanup_pending".into()),
                    out: Some("selected_pending".into()),
                    ..OpIR::new(molt_ir::OpKind::CopyVar)
                },
                OpIR {
                    kind: molt_ir::OpKind::EndIf,
                    ..OpIR::new(molt_ir::OpKind::EndIf)
                },
                OpIR {
                    kind: molt_ir::OpKind::CheckException,
                    value: Some(93),
                    ..OpIR::new(molt_ir::OpKind::CheckException)
                },
                OpIR {
                    kind: molt_ir::OpKind::RetVoid,
                    ..OpIR::new(molt_ir::OpKind::RetVoid)
                },
                OpIR {
                    kind: molt_ir::OpKind::Label,
                    value: Some(93),
                    ..OpIR::new(molt_ir::OpKind::Label)
                },
                OpIR {
                    kind: molt_ir::OpKind::BuildTuple,
                    args: Some(vec![
                        "__molt_closure__".into(),
                        "self".into(),
                        "exception_stack_token".into(),
                        "exception_stack_depth".into(),
                    ]),
                    out: Some("payload".into()),
                    ..OpIR::new(molt_ir::OpKind::BuildTuple)
                },
                OpIR {
                    kind: molt_ir::OpKind::Ret,
                    args: Some(vec!["payload".into()]),
                    ..OpIR::new(molt_ir::OpKind::Ret)
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn deferred_finally_poll_preserves_one_observer_and_four_value_handler_payload() {
        let mut ir = deferred_finally_payload_ir();

        let mut preview = crate::tir::lower_from_simple::lower_to_tir(&ir);
        assert_valid(&preview);
        let materialized = materialize_before_ssa(&mut ir, &mut preview, false);
        assert_valid(&preview);
        assert_eq!(materialized.markers_changed, 1);
        assert_eq!(
            materialized.transfers_inserted, 0,
            "the existing observer must avoid a second SSA lowering"
        );
        assert_eq!(ir.ops[7].kind, molt_ir::OpKind::Call);
        assert_eq!(ir.ops[8].kind, FINALLY_PENDING_OBSERVER);
        assert!(ir.ops[8].async_work_poll);

        let observer = preview
            .blocks
            .values()
            .flat_map(|block| block.ops.iter())
            .find(|op| is_deferred_finally_observer(op))
            .expect("existing finally-pending observer");
        assert!(observer.is_async_work_poll());
        let call_block = preview
            .blocks
            .values()
            .find(|block| block.ops.iter().any(|op| op.opcode == OpCode::Call))
            .expect("cleanup call block");
        assert!(
            call_block
                .ops
                .iter()
                .all(|op| op.opcode != OpCode::CheckException),
            "the poll must continue through finally arbitration instead of branching directly"
        );
        let handler = preview
            .label_id_map
            .iter()
            .find_map(|(block, label)| (*label == 93).then_some(BlockId(*block)))
            .expect("outer handler block");
        assert!(
            preview.blocks[&handler].args.is_empty(),
            "unchanged entry parameters already dominate the handler"
        );
        let entry_values: Vec<_> = preview.blocks[&preview.entry_block]
            .args
            .iter()
            .map(|arg| arg.id)
            .collect();
        assert_eq!(entry_values.len(), 4, "all four ABI parameters remain");
        let payload = preview.blocks[&handler]
            .ops
            .iter()
            .find(|op| {
                matches!(op.attrs.get("_simple_out"), Some(AttrValue::Str(name)) if name == "payload")
            })
            .expect("the handler must still observe its four-value payload");
        assert_eq!(
            payload.operands, entry_values,
            "poll materialization preserves the actual parameter identities and order"
        );

        let round_trip = crate::tir::lower_to_simple::lower_to_simple_ir(&preview);
        let observer = round_trip
            .iter()
            .find(|op| op.kind == FINALLY_PENDING_OBSERVER)
            .expect("observer survives TIR to SimpleIR");
        assert!(observer.async_work_poll, "semantic marker must round-trip");
    }

    #[test]
    fn target_lowering_separates_finally_observer_position_from_durable_provenance() {
        let mut ir = deferred_finally_payload_ir();
        let observer_index = ir
            .ops
            .iter()
            .position(|op| op.kind == FINALLY_PENDING_OBSERVER)
            .expect("fixture observer");
        ir.ops[observer_index].source_op_idx = Some(0);
        assert_ne!(ir.ops[0].kind, FINALLY_PENDING_OBSERVER);

        let tir = crate::tir::lower_from_simple::lower_to_tir_for_target(
            &ir,
            &crate::tir::target_info::TargetInfo::native_release_fast(),
        );
        assert_valid(&tir);
        let observer = tir
            .blocks
            .values()
            .flat_map(|block| block.ops.iter())
            .find(|op| is_deferred_finally_observer(op))
            .expect("existing finally-pending observer");
        assert!(observer.is_async_work_poll());
        assert_eq!(observer.source_op_index(), Some(0));

        let round_trip = crate::tir::lower_to_simple::lower_to_simple_ir(&tir);
        let observer = round_trip
            .iter()
            .find(|op| op.kind == FINALLY_PENDING_OBSERVER)
            .expect("observer survives target-aware TIR round trip");
        assert!(observer.async_work_poll);
        assert_eq!(observer.source_op_idx, Some(0));
        assert!(
            round_trip
                .iter()
                .filter(|op| op.kind != FINALLY_PENDING_OBSERVER)
                .all(|op| !op.async_work_poll),
            "stale provenance must not mark an unrelated current-stream operation"
        );
    }

    #[test]
    fn target_lowering_places_call_poll_after_pre_ssa_loop_rewrite() {
        let call = OpIR {
            kind: molt_ir::OpKind::Call,
            s_value: Some("work".into()),
            out: Some("result".into()),
            source_op_idx: Some(0),
            ..OpIR::new(molt_ir::OpKind::Call)
        };
        let ir = FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "rewritten_loop_call".into(),
            ops: vec![
                OpIR {
                    kind: molt_ir::OpKind::Const,
                    value: Some(0),
                    out: Some("initial".into()),
                    ..OpIR::new(molt_ir::OpKind::Const)
                },
                OpIR {
                    kind: molt_ir::OpKind::LoopStart,
                    ..OpIR::new(molt_ir::OpKind::LoopStart)
                },
                OpIR {
                    kind: molt_ir::OpKind::LoopIndexStart,
                    args: Some(vec!["initial".into()]),
                    out: Some("index".into()),
                    ..OpIR::new(molt_ir::OpKind::LoopIndexStart)
                },
                call,
                OpIR {
                    kind: molt_ir::OpKind::LoopIndexNext,
                    args: Some(vec!["index".into()]),
                    out: Some("index".into()),
                    ..OpIR::new(molt_ir::OpKind::LoopIndexNext)
                },
                OpIR {
                    kind: molt_ir::OpKind::LoopContinue,
                    ..OpIR::new(molt_ir::OpKind::LoopContinue)
                },
                OpIR {
                    kind: molt_ir::OpKind::LoopEnd,
                    ..OpIR::new(molt_ir::OpKind::LoopEnd)
                },
                OpIR {
                    kind: molt_ir::OpKind::RetVoid,
                    ..OpIR::new(molt_ir::OpKind::RetVoid)
                },
            ],
            ..FunctionIR::default()
        };

        let tir = crate::tir::lower_from_simple::lower_to_tir_for_target(
            &ir,
            &crate::tir::target_info::TargetInfo::native_release_fast(),
        );
        assert_valid(&tir);
        let round_trip = crate::tir::lower_to_simple::lower_to_simple_ir(&tir);
        let call_index = round_trip
            .iter()
            .position(|op| op.kind == molt_ir::OpKind::Call)
            .expect("call survives target-aware lowering");
        assert_eq!(round_trip[call_index].source_op_idx, Some(0));
        assert_eq!(
            round_trip[call_index + 1].kind,
            molt_ir::OpKind::AsyncWorkPoll
        );
    }

    #[test]
    fn loop_latch_poll_is_materialized_before_ssa_with_handler_payload() {
        let mut ir = FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "payload_loop".into(),
            params: vec!["payload".into()],
            ops: vec![
                OpIR {
                    kind: molt_ir::OpKind::TryStart,
                    value: Some(40),
                    ..OpIR::new(molt_ir::OpKind::TryStart)
                },
                OpIR {
                    kind: molt_ir::OpKind::LoopStart,
                    ..OpIR::new(molt_ir::OpKind::LoopStart)
                },
                OpIR {
                    kind: molt_ir::OpKind::CopyVar,
                    var: Some("payload".into()),
                    out: Some("iteration_value".into()),
                    ..OpIR::new(molt_ir::OpKind::CopyVar)
                },
                OpIR {
                    kind: molt_ir::OpKind::LoopContinue,
                    ..OpIR::new(molt_ir::OpKind::LoopContinue)
                },
                OpIR {
                    kind: molt_ir::OpKind::LoopEnd,
                    ..OpIR::new(molt_ir::OpKind::LoopEnd)
                },
                OpIR {
                    kind: molt_ir::OpKind::TryEnd,
                    value: Some(40),
                    ..OpIR::new(molt_ir::OpKind::TryEnd)
                },
                OpIR {
                    kind: molt_ir::OpKind::RetVoid,
                    ..OpIR::new(molt_ir::OpKind::RetVoid)
                },
                OpIR {
                    kind: molt_ir::OpKind::Label,
                    value: Some(40),
                    ..OpIR::new(molt_ir::OpKind::Label)
                },
                OpIR {
                    kind: molt_ir::OpKind::CopyVar,
                    var: Some("payload".into()),
                    out: Some("handler_value".into()),
                    ..OpIR::new(molt_ir::OpKind::CopyVar)
                },
                OpIR {
                    kind: molt_ir::OpKind::RetVoid,
                    ..OpIR::new(molt_ir::OpKind::RetVoid)
                },
            ],
            ..Default::default()
        };

        let mut preview = crate::tir::lower_from_simple::lower_to_tir(&ir);
        assert_valid(&preview);
        let materialized = materialize_before_ssa(&mut ir, &mut preview, false);
        assert_valid(&preview);
        assert_eq!(materialized.markers_changed, 0);
        assert_eq!(materialized.transfers_inserted, 1);
        let inserted = ir
            .ops
            .windows(2)
            .find(|ops| ops[1].kind == molt_ir::OpKind::LoopContinue)
            .map(|ops| &ops[0])
            .expect("poll immediately before loop latch transfer");
        assert_eq!(inserted.kind, molt_ir::OpKind::AsyncWorkPoll);
        assert_eq!(inserted.value, Some(40));

        let mut lowered = crate::tir::lower_from_simple::lower_to_tir(&ir);
        let poll = lowered
            .blocks
            .values()
            .flat_map(|block| block.ops.iter())
            .find(|op| op.is_async_work_poll())
            .expect("marked latch transfer");
        assert!(
            poll.operands.is_empty(),
            "entry payload needs no redundant handler copy"
        );
        let handler = lowered
            .label_id_map
            .iter()
            .find_map(|(block, label)| (*label == 40).then_some(BlockId(*block)))
            .expect("payload handler");
        assert!(lowered.blocks[&handler].args.is_empty());
        let entry = &lowered.blocks[&lowered.entry_block];
        assert_eq!(entry.args.len(), 1);
        let value = entry.args[0].id;
        let observed = lowered.blocks[&handler]
            .ops
            .iter()
            .find(|op| {
                matches!(op.attrs.get("_simple_out"), Some(AttrValue::Str(name)) if name == "handler_value")
            })
            .expect("handler payload observer remains");
        assert_eq!(
            observed.operands,
            vec![value],
            "the inserted poll must preserve the exact entry payload in its handler"
        );
        run_verified(&mut lowered);
    }

    #[test]
    fn indexed_resume_latch_preserves_its_origin_observation() {
        use crate::tir::op_kinds_generated::ExceptionEdgeKind;

        let ir: FunctionIR = serde_json::from_value(serde_json::json!({
            "return_abi": "value", "name": "indexed_resume_latch", "params": ["self", "running"],
            "ops": [
                {"kind": "state_switch", "value": 64},
                {"kind": "const", "value": 0, "out": "initial"},
                {"kind": "const", "value": 1, "out": "step"},
                {"kind": "loop_start"},
                {"kind": "loop_index_start", "args": ["initial"], "out": "index"},
                {"kind": "loop_break_if_false", "args": ["running"]},
                {"kind": "state_yield", "args": ["index"], "value": 10, "out": "none"},
                {"kind": "state_label", "value": 10},
                {"kind": "add", "args": ["index", "step"], "out": "next"},
                {"kind": "check_exception", "value": 50, "exception_edge": "origin",
                 "source_op_idx": 120},
                {"kind": "loop_index_next", "args": ["next"], "out": "index"},
                {"kind": "loop_continue"},
                {"kind": "loop_end"},
                {"kind": "const_none", "out": "done"},
                {"kind": "ret", "args": ["done"]},
                {"kind": "label", "value": 50},
                {"kind": "ret_void"}
            ]
        }))
        .unwrap();
        let tir = crate::tir::lower_from_simple::lower_to_tir_for_target(
            &ir,
            &crate::tir::target_info::TargetInfo::native_release_fast(),
        );
        assert_valid(&tir);
        let check = tir
            .blocks
            .values()
            .flat_map(|block| &block.ops)
            .find(|op| op.opcode == OpCode::CheckException && op.source_op_index() == Some(120))
            .expect("authored latch observation");
        assert!(check.is_async_work_poll());
        assert_eq!(check.exception_edge_kind(), Some(ExceptionEdgeKind::Origin));
        assert_eq!(check_label(check), Some(50));
    }

    #[test]
    fn typed_frame_publication_preserves_resume_exception_dispatch() {
        // The retained async-comprehension resume path: publication and task
        // cleanup run while StopAsyncIteration is deliberately pending. They
        // must reach the authored matcher before any transferring work poll.
        // Keep the synchronous loop before the resume entry: a state-dispatch
        // edge into its body would bypass the header and prevent domination,
        // so it would not exercise the natural-loop backedge poll contract.
        let ir: FunctionIR = serde_json::from_value(serde_json::json!({
            "return_abi": "value", "name": "frame_publication_resume", "execution_context": "local",
            "params": ["self", "keep_running", "awaitable"],
            "param_types": ["Any", "bool", "Any"],
            "ops": [
                {"kind": "trace_enter_slot", "s_value": "frame_publication_resume"},
                {"kind": "state_switch", "value": 160},
                {"kind": "call", "s_value": "work", "args": [], "out": "work_result"},
                {"kind": "check_exception","exception_edge":"origin", "value": 70},
                {"kind": "loop_start"},
                {"kind": "loop_break_if_false", "args": ["keep_running"]},
                {"kind": "check_exception","exception_edge":"origin", "value": 70},
                {"kind": "loop_continue"},
                {"kind": "loop_end"},
                {"kind": "state_label", "value": 80},
                {"kind": "const", "value": 80, "out": "pending"},
                {"kind": "state_transition", "value": 81, "await_slot": 0,
                 "args": ["awaitable", "pending"], "out": "ready"},
                {"kind": "const_none", "out": "frame_none"},
                {"kind": "const", "value": 0, "out": "argument_kind"},
                {"kind": "frame_context_set", "args": ["frame_none", "argument_kind", "frame_none"]},
                {"kind": "closure_store", "args": ["self", "frame_none"], "value": 152},
                {"kind": "closure_load", "args": ["self"], "value": 152, "out": "cleanup"},
                {"kind": "exception_last", "out": "pending_exception"},
                {"kind": "exception_match_builtin", "args": ["pending_exception"],
                 "s_value": "StopAsyncIteration", "value": 9, "out": "is_stop"},
                {"kind": "if", "args": ["is_stop"]},
                {"kind": "exception_clear"},
                {"kind": "end_if"},
                {"kind": "check_exception","exception_edge":"origin", "value": 70},
                {"kind": "trace_exit"},
                {"kind": "ret_void"},
                {"kind": "label", "value": 70},
                {"kind": "trace_exit"},
                {"kind": "ret_void"}
            ]
        }))
        .unwrap();
        crate::validate_simple_ir(&crate::ir::SimpleIR {
            functions: vec![ir.clone()],
            profile: None,
        })
        .expect("resume fixture obeys executable frame/transport admission");

        fn assert_publication_reaches_matcher(func: &TirFunction) {
            let (mut block_id, mut index) = func
                .blocks
                .values()
                .find_map(|block| {
                    block
                        .ops
                        .iter()
                        .position(|op| op.opcode == OpCode::FrameContextSet)
                        .map(|index| (block.id, index + 1))
                })
                .expect("frame publication survives optimization");
            let mut visited = BTreeSet::new();
            loop {
                assert!(
                    visited.insert(block_id),
                    "cycle before explicit pending matcher"
                );
                let block = &func.blocks[&block_id];
                for op in &block.ops[index..] {
                    assert!(
                        !op.is_async_work_poll(),
                        "publication stole pending exception: {op:?}"
                    );
                    assert_ne!(
                        op.opcode,
                        OpCode::CheckException,
                        "publication must not add an implicit exception transfer"
                    );
                    if matches!(op.origin, Some(kind)
                        if kind == molt_ir::OpKind::ExceptionMatchBuiltin)
                    {
                        return;
                    }
                }
                match &block.terminator {
                    Terminator::Branch { target, .. } => {
                        block_id = *target;
                        index = 0;
                    }
                    other => panic!("publication did not reach authored matcher: {other:?}"),
                }
            }
        }

        for target in [
            crate::tir::target_info::TargetInfo::native_release_fast(),
            crate::tir::target_info::TargetInfo::llvm_release_fast(),
        ] {
            let mut func = crate::tir::lower_from_simple::lower_to_tir_for_target(&ir, &target);
            assert_publication_reaches_matcher(&func);
            let mut am = AnalysisManager::new();
            let plan = placement_plan(&func, &mut am);
            assert_eq!(
                plan.call_sites.len(),
                1,
                "only the actual work call is a call-return site"
            );
            assert!(
                !plan.latch_sites.is_empty(),
                "loop backedge must remain a poll site"
            );
            run_verified(&mut func);
            crate::tir::type_refine::refine_types(&mut func);
            crate::tir::passes::run_pipeline(&mut func, &target);
            assert_publication_reaches_matcher(&func);
            assert!(
                func.blocks
                    .values()
                    .flat_map(|block| &block.ops)
                    .filter(|op| op.is_async_work_poll())
                    .count()
                    >= 2,
                "genuine call and backedge polls must survive optimization"
            );
        }
    }

    /// A loop whose header calls and whose latch checks: one call-return
    /// site (the header's check) and one backedge site (the latch's).
    fn call_then_latch(name: &str) -> (TirFunction, BlockId, BlockId) {
        let mut func = TirFunction::new(
            name.into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let header = func.entry_block;
        let latch = func.fresh_block();
        add_handler(&mut func, 70, vec![]);
        func.loop_roles.insert(header, LoopRole::LoopHeader);
        func.blocks.get_mut(&header).unwrap().ops = vec![call(), check(70)];
        func.blocks.get_mut(&header).unwrap().terminator = Terminator::Branch {
            target: latch,
            args: vec![],
        };
        func.blocks.insert(
            latch,
            TirBlock {
                id: latch,
                args: vec![],
                ops: vec![check(70)],
                terminator: Terminator::Branch {
                    target: header,
                    args: vec![],
                },
            },
        );
        (func, header, latch)
    }

    #[test]
    fn coverage_follows_a_two_entry_cycle_and_keeps_pre_poll_exception_edges() {
        let (mut func, first, second) = call_then_latch("two_entries");
        let entry = func.fresh_block();
        let cond = func.fresh_value();
        let mut constant = TirOp::new(OpCode::ConstBool, vec![], vec![cond]);
        constant.attrs.insert("value".into(), AttrValue::Bool(true));
        func.blocks.insert(
            entry,
            TirBlock {
                id: entry,
                args: vec![],
                ops: vec![constant],
                terminator: Terminator::CondBranch {
                    cond,
                    then_block: first,
                    then_args: vec![],
                    else_block: second,
                    else_args: vec![],
                },
            },
        );
        func.entry_block = entry;
        let mut poll = check(70);
        poll.mark_async_work_poll();
        func.blocks.get_mut(&first).unwrap().ops.clear();
        func.blocks.get_mut(&second).unwrap().ops = vec![poll];
        assert_eq!(check_coverage(&func), Ok(()));

        let mut registration = TirOp::new(OpCode::TryStart, vec![], vec![]);
        registration
            .attrs
            .insert("value".into(), AttrValue::Int(71));
        func.label_id_map.insert(second.0, 71);
        func.blocks
            .get_mut(&second)
            .unwrap()
            .ops
            .insert(0, registration);
        // A try region registration is not a jump past its own poll.
        assert_eq!(poll_cycles::verify(&func), Ok(()));
        func.blocks.get_mut(&second).unwrap().ops[0] = check(71);
        assert_eq!(
            poll_cycles::verify(&func),
            Err(UncoveredPoll::Cycle {
                from: second,
                to: second
            }),
        );
        func.blocks.get_mut(&second).unwrap().ops.remove(0);
        func.blocks.get_mut(&second).unwrap().ops[0].clear_async_work_poll();
        assert!(matches!(
            check_coverage(&func),
            Err(UncoveredPoll::Cycle { .. })
        ));
    }

    #[test]
    fn a_pending_test_only_discharges_the_no_work_edge() {
        let (mut func, probe, cycle) = call_then_latch("pending_path");
        let cond = func.fresh_value();
        let pending = TirOp::new(OpCode::AsyncWorkPending, vec![], vec![cond]);
        let handler = func
            .label_id_map
            .iter()
            .find_map(|(&id, &label)| (label == 70).then_some(BlockId(id)))
            .unwrap();
        let block = func.blocks.get_mut(&probe).unwrap();
        block.ops = vec![pending];
        block.terminator = Terminator::CondBranch {
            cond,
            then_block: handler,
            then_args: vec![],
            else_block: cycle,
            else_args: vec![],
        };
        assert_eq!(poll_cycles::verify(&func), Ok(()));
        let Terminator::CondBranch { then_block, .. } =
            &mut func.blocks.get_mut(&probe).unwrap().terminator
        else {
            unreachable!()
        };
        *then_block = cycle;
        assert!(matches!(
            poll_cycles::verify(&func),
            Err(UncoveredPoll::Cycle { .. })
        ));
    }

    #[test]
    fn native_glue_target_lowering_skips_interior_call_returns() {
        for target in [
            crate::tir::target_info::TargetInfo::native_release_fast(),
            crate::tir::target_info::TargetInfo::llvm_release_fast(),
        ] {
            for execution_kind in [
                molt_ir::ir::ExecutionKind::Python,
                molt_ir::ir::ExecutionKind::Native,
            ] {
                let ir = FunctionIR {
                    name: "call_only".into(),
                    return_abi: molt_ir::FunctionReturnAbi::Void,
                    execution_kind,
                    ops: vec![
                        OpIR {
                            s_value: Some("work".into()),
                            ..OpIR::new(molt_ir::OpKind::Call)
                        },
                        OpIR::new(molt_ir::OpKind::RetVoid),
                    ],
                    ..FunctionIR::default()
                };
                let tir = crate::tir::lower_from_simple::lower_to_tir_for_target(&ir, &target);
                assert_valid(&tir);
                let lowered = crate::tir::lower_to_simple::lower_to_simple_ir(&tir);
                let polls = lowered
                    .iter()
                    .filter(|op| op.kind == molt_ir::OpKind::AsyncWorkPoll || op.async_work_poll)
                    .count();
                assert_eq!(
                    polls,
                    usize::from(execution_kind.polls_call_returns()),
                    "{execution_kind:?}"
                );
                assert_eq!(check_coverage(&tir), Ok(()));
            }
        }
    }

    /// C-module glue (HF-1035): a CPython C function checks no eval breaker
    /// at its own call returns, so the header's post-call check stays a plain
    /// exception check; the loop latch still polls.
    #[test]
    fn native_glue_polls_only_at_loop_backedges() {
        let (mut func, header, latch) = call_then_latch("glue");
        func.execution_kind = molt_ir::ir::ExecutionKind::Native;
        let stats = run_verified(&mut func);
        assert_eq!(stats.attrs_changed, 1);
        let header_check = func.blocks[&header]
            .ops
            .iter()
            .find(|op| op.opcode == OpCode::CheckException)
            .expect("post-call check");
        assert!(!header_check.is_async_work_poll(), "no call-return poll");
        let latch_check = func.blocks[&latch]
            .ops
            .iter()
            .find(|op| op.opcode == OpCode::CheckException)
            .expect("latch check");
        assert!(latch_check.is_async_work_poll(), "the backedge still polls");
    }

    #[test]
    fn generated_call_returns_and_loop_backedges_share_one_poll_marker() {
        let (mut func, _, _) = call_then_latch("polls");
        let stats = run_verified(&mut func);
        assert_eq!(stats.attrs_changed, 2);
        for block in func.blocks.values() {
            for check in block
                .ops
                .iter()
                .filter(|op| op.opcode == OpCode::CheckException)
            {
                assert!(check.is_async_work_poll());
            }
        }
        let simple = crate::tir::lower_to_simple::lower_to_simple_ir(&func);
        assert_eq!(
            simple
                .iter()
                .filter(|op| op.kind == molt_ir::OpKind::AsyncWorkPoll)
                .count(),
            2,
            "the canonical wire spelling must preserve both generated sites"
        );
    }

    #[test]
    fn refcount_bookkeeping_preserves_the_ssa_authored_poll_payload() {
        let mut func = TirFunction::new(
            "call_cleanup_poll".into(),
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
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        let mut start = labeled_op(OpCode::TryStart, 70);
        start.operands.push(ValueId(0));
        let mut original_check = check(70);
        original_check.operands.push(ValueId(0));
        let mut call = call();
        call.operands.push(ValueId(0));
        func.blocks.get_mut(&entry).unwrap().ops = vec![
            start,
            call,
            original_check,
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

        let stats = run_verified(&mut func);
        assert_eq!(stats.ops_added, 0, "must reuse the SSA-authored edge");
        assert_eq!(stats.attrs_changed, 1);
        assert_eq!(func.blocks[&entry].ops.len(), 4);
        let poll = &func.blocks[&entry].ops[2];
        assert!(poll.is_async_work_poll());
        assert_eq!(poll.operands, [ValueId(0)]);
        let simple = crate::tir::lower_to_simple::lower_to_simple_ir(&func);
        let poll_index = simple
            .iter()
            .position(|op| op.kind == molt_ir::OpKind::AsyncWorkPoll && op.value == Some(70))
            .expect("lowered async-work poll");
        let handler_slot = format!("_bb{}_arg0", handler.0);
        assert!(
            simple[..poll_index].iter().any(|op| {
                op.kind == molt_ir::OpKind::StoreVar
                    && op.var.as_deref() == Some(handler_slot.as_str())
            }),
            "lowering must materialize the preserved payload before the poll: {simple:?}"
        );
    }

    #[test]
    fn poll_lookup_never_crosses_a_second_call() {
        let mut func = TirFunction::new(
            "two_call_barrier".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        add_handler(&mut func, 70, vec![]);
        func.blocks.get_mut(&entry).unwrap().ops = vec![call(), call(), check(70)];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };
        assert_valid(&func);
        let raise = RaiseFacts::of(&func);
        let predecessors = crate::tir::dominators::build_pred_map(&func);
        assert_eq!(
            post_operation_observation(&func, entry, 0, &predecessors, &raise,),
            None,
            "a later call is a hard semantic boundary"
        );
        assert_eq!(
            post_operation_observation(&func, entry, 1, &predecessors, &raise,),
            Some(PostOperationObservation::Check(entry, 2))
        );
    }

    #[test]
    fn poll_lookup_follows_only_unique_empty_fallthrough_blocks() {
        let mut func = TirFunction::new(
            "split_call_boundary".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        let observer = func.fresh_block();
        add_handler(&mut func, 70, vec![]);
        func.blocks.get_mut(&entry).unwrap().ops = vec![call()];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Branch {
            target: observer,
            args: vec![],
        };
        func.blocks.insert(
            observer,
            TirBlock {
                id: observer,
                args: vec![],
                ops: vec![check(70)],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        assert_valid(&func);
        let raise = RaiseFacts::of(&func);
        let predecessors = crate::tir::dominators::build_pred_map(&func);
        assert_eq!(
            post_operation_observation(&func, entry, 0, &predecessors, &raise,),
            Some(PostOperationObservation::Check(observer, 0))
        );

        func.blocks
            .get_mut(&observer)
            .unwrap()
            .ops
            .insert(0, call());
        assert_valid(&func);
        assert_eq!(
            post_operation_observation(&func, entry, 0, &predecessors, &raise,),
            None,
            "a call in the successor is a hard boundary"
        );

        let other = func.fresh_block();
        func.blocks.insert(
            other,
            TirBlock {
                id: other,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Branch {
                    target: observer,
                    args: vec![],
                },
            },
        );
        func.blocks.get_mut(&observer).unwrap().ops.remove(0);
        assert_valid(&func);
        let predecessors = crate::tir::dominators::build_pred_map(&func);
        assert_eq!(
            post_operation_observation(&func, entry, 0, &predecessors, &raise,),
            None,
            "a shared successor observation cannot belong to one incoming call boundary"
        );
    }

    #[test]
    fn latch_lookup_reuses_payload_check_before_nonraising_transport_suffix() {
        let mut func = TirFunction::new(
            "latch_suffix".into(),
            vec![TirType::DynBox],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let latch = func.entry_block;
        add_handler(&mut func, 70, vec![]);
        let mut transport = op(OpCode::Copy);
        transport.origin = Some(molt_ir::OpKind::StoreVar);
        let source = ValueId(0);
        let copied = func.fresh_value();
        func.value_types.insert(copied, TirType::DynBox);
        transport.operands = vec![source];
        transport.results = vec![copied];
        func.blocks.get_mut(&latch).unwrap().ops = vec![check(70), transport];
        func.blocks.get_mut(&latch).unwrap().terminator = Terminator::Branch {
            target: latch,
            args: vec![source],
        };
        assert_valid(&func);
        let predecessors = crate::tir::dominators::build_pred_map(&func);
        let raise = RaiseFacts::of(&func);
        assert_eq!(
            latch_check_site(&func, latch, &predecessors, &raise,),
            Some((latch, 0))
        );

        func.blocks.get_mut(&latch).unwrap().ops.push(call());
        assert_valid(&func);
        assert_eq!(
            latch_check_site(&func, latch, &predecessors, &raise,),
            None,
            "a raising call after the check is a hard latch boundary"
        );
    }

    #[test]
    #[should_panic(expected = "has no pre-SSA-authored exception transfer")]
    fn post_ssa_loop_without_transfer_fails_closed() {
        let mut func = TirFunction::new(
            "synthetic_loop".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let header = func.entry_block;
        let latch = BlockId(1);
        func.next_block = 2;
        func.blocks.get_mut(&header).unwrap().terminator = Terminator::Branch {
            target: latch,
            args: vec![],
        };
        func.blocks.insert(
            latch,
            TirBlock {
                id: latch,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Branch {
                    target: header,
                    args: vec![],
                },
            },
        );

        run(&mut func, &mut AnalysisManager::new());
    }

    #[test]
    fn nested_try_call_uses_inner_lexical_handler_not_a_later_outer_check() {
        let mut func = TirFunction::new(
            "nested_try".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        add_handler(&mut func, 10, vec![]);
        add_handler(&mut func, 20, vec![]);
        func.blocks.get_mut(&entry).unwrap().ops = vec![
            labeled_op(OpCode::TryStart, 10),
            labeled_op(OpCode::TryStart, 20),
            call(),
            check(20),
            check(10),
        ];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };

        run_verified(&mut func);
        let checks: Vec<_> = func.blocks[&entry]
            .ops
            .iter()
            .skip(3)
            .filter_map(check_label)
            .collect();
        assert_eq!(checks[0], 20, "poll must target the inner lexical handler");
        assert_eq!(checks[1..], [10]);
    }

    /// HF-879: a class body's frame-restore cleanup is a check label with no
    /// try region. The call's authored check names it; the poll must mark
    /// that check, never jump past the cleanup to the enclosing try handler.
    #[test]
    fn call_poll_keeps_the_authored_cleanup_label_inside_a_try() {
        let mut func = TirFunction::new(
            "class_body_cleanup".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        add_handler(&mut func, 12, vec![]);
        add_handler(&mut func, 17, vec![]);
        func.blocks.get_mut(&entry).unwrap().ops = vec![
            labeled_op(OpCode::TryStart, 12),
            call(),
            check(17),
            check(12),
        ];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };

        run_verified(&mut func);
        let polls: Vec<_> = func.blocks[&entry]
            .ops
            .iter()
            .filter(|op| op.is_async_work_poll())
            .filter_map(check_label)
            .collect();
        assert_eq!(polls, [17], "the poll is the call's own cleanup check");
    }

    #[test]
    fn poll_lookup_stops_at_a_region_end() {
        let mut func = TirFunction::new(
            "region_end".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        add_handler(&mut func, 10, vec![]);
        add_handler(&mut func, 20, vec![]);
        func.blocks.get_mut(&entry).unwrap().ops = vec![
            labeled_op(OpCode::TryStart, 10),
            labeled_op(OpCode::TryStart, 20),
            call(),
            labeled_op(OpCode::TryEnd, 20),
            check(10),
        ];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };
        let predecessors = crate::tir::dominators::build_pred_map(&func);
        assert_eq!(
            post_operation_observation(&func, entry, 2, &predecessors, &RaiseFacts::of(&func),),
            None,
            "a check past the region end observes the outer region"
        );
    }

    #[test]
    fn same_block_try_transition_routes_each_call_from_its_exact_boundary() {
        let mut func = TirFunction::new(
            "try_transition".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        add_handler(&mut func, 30, vec![]);
        add_handler(&mut func, 31, vec![]);
        func.blocks.get_mut(&entry).unwrap().ops = vec![
            labeled_op(OpCode::TryStart, 30),
            call(),
            check(30),
            labeled_op(OpCode::TryEnd, 30),
            call(),
            check(31),
        ];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };
        run_verified(&mut func);
        let polls: Vec<_> = func.blocks[&entry]
            .ops
            .iter()
            .filter(|op| op.is_async_work_poll())
            .filter_map(check_label)
            .collect();
        assert_eq!(polls.len(), 2);
        assert_eq!(polls[0], 30);
        assert_eq!(polls[1], 31, "depth-zero call must use the function exit");
    }

    #[test]
    fn anonymous_try_call_uses_its_recovered_handler_destination() {
        let mut func = TirFunction::new(
            "anonymous_try_call".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        add_handler(&mut func, 73, vec![op(OpCode::TryEnd)]);
        func.blocks.get_mut(&entry).unwrap().ops =
            vec![op(OpCode::TryStart), call(), check(73), op(OpCode::TryEnd)];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };
        run_verified(&mut func);
        let poll = func.blocks[&entry]
            .ops
            .iter()
            .find(|op| op.is_async_work_poll())
            .expect("anonymous-region call poll");
        assert_eq!(check_label(poll), Some(73));
        let simple = crate::tir::lower_to_simple::lower_to_simple_ir(&func);
        assert!(crate::tir::lower_to_simple::validate_labels(&simple));
        assert!(
            simple
                .iter()
                .any(|op| { op.kind == molt_ir::OpKind::AsyncWorkPoll && op.value == Some(73) })
        );
    }

    #[test]
    fn anonymous_try_loop_latch_uses_its_recovered_handler_destination() {
        let mut func = TirFunction::new(
            "anonymous_try_loop".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let header = func.entry_block;
        let latch = func.fresh_block();
        add_handler(&mut func, 74, vec![op(OpCode::TryEnd)]);
        func.loop_roles.insert(header, LoopRole::LoopHeader);
        func.blocks.get_mut(&header).unwrap().ops = vec![op(OpCode::TryStart), check(74)];
        func.blocks.get_mut(&header).unwrap().terminator = Terminator::Branch {
            target: latch,
            args: vec![],
        };
        func.blocks.insert(
            latch,
            TirBlock {
                id: latch,
                args: vec![],
                ops: vec![check(74)],
                terminator: Terminator::Branch {
                    target: header,
                    args: vec![],
                },
            },
        );
        run_verified(&mut func);
        assert_eq!(
            func.blocks[&latch].ops.last().and_then(check_label),
            Some(74)
        );
        assert!(func.blocks[&latch].ops.last().unwrap().is_async_work_poll());
    }

    /// Module-slot promotion's loop: the latch tests the pending-work word and
    /// leaves, on work, for a loop that polls. A poll here would run handlers
    /// while module slots sit in registers.
    /// A loop entered at two blocks: entry branches to `left` or `right`, and
    /// they branch to each other until `right` leaves. Neither block dominates
    /// the other, so the loop has no natural header (a generator's resume
    /// dispatch makes this shape). Each loop block holds one exception check.
    fn two_entry_loop(name: &str) -> (TirFunction, BlockId, BlockId) {
        let mut func = TirFunction::new(
            name.into(),
            vec![TirType::Bool],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let cond = ValueId(0);
        let entry = func.entry_block;
        let left = func.fresh_block();
        let right = func.fresh_block();
        let leave = func.fresh_block();
        add_handler(&mut func, 71, vec![]);
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::CondBranch {
            cond,
            then_block: left,
            then_args: vec![],
            else_block: right,
            else_args: vec![],
        };
        for (block, terminator) in [
            (
                left,
                Terminator::Branch {
                    target: right,
                    args: vec![],
                },
            ),
            (
                right,
                Terminator::CondBranch {
                    cond,
                    then_block: left,
                    then_args: vec![],
                    else_block: leave,
                    else_args: vec![],
                },
            ),
            (leave, Terminator::Return { values: vec![] }),
        ] {
            let ops = if block == leave {
                vec![]
            } else {
                vec![check(71)]
            };
            func.blocks.insert(
                block,
                TirBlock {
                    id: block,
                    args: vec![],
                    ops,
                    terminator,
                },
            );
        }
        (func, left, right)
    }

    /// Placement polls a loop that has no natural header (HF-1052): the
    /// retreating edge of the depth-first walk is its back edge.
    #[test]
    fn placement_polls_the_back_edge_of_a_two_entry_loop() {
        let (mut func, _, _) = two_entry_loop("two_entry_placed");
        assert!(check_coverage(&func).is_err());
        let stats = run_verified(&mut func);
        assert_eq!(stats.attrs_changed, 1);
        assert_eq!(check_coverage(&func), Ok(()));
    }

    #[test]
    fn a_back_edge_that_tests_pending_work_gets_no_poll() {
        for empty_back_block in [false, true] {
            let mut func = TirFunction::new(
                "pending_tested".into(),
                vec![],
                TirType::None,
                molt_ir::FunctionReturnAbi::Void,
            );
            let header = func.entry_block;
            let latch = func.fresh_block();
            let leave = func.fresh_block();
            add_handler(&mut func, 75, vec![]);
            func.loop_roles.insert(header, LoopRole::LoopHeader);
            func.blocks.get_mut(&header).unwrap().ops = vec![check(75)];
            func.blocks.get_mut(&header).unwrap().terminator = Terminator::Branch {
                target: latch,
                args: vec![],
            };
            let pending = func.fresh_value();
            func.value_types.insert(pending, TirType::Bool);
            let mut test = op(OpCode::AsyncWorkPending);
            test.results = vec![pending];
            let continue_to = if empty_back_block {
                let back = func.fresh_block();
                func.blocks.insert(
                    back,
                    TirBlock {
                        id: back,
                        args: vec![],
                        ops: vec![],
                        terminator: Terminator::Branch {
                            target: header,
                            args: vec![],
                        },
                    },
                );
                back
            } else {
                header
            };
            func.blocks.insert(
                latch,
                TirBlock {
                    id: latch,
                    args: vec![],
                    ops: vec![check(75), test],
                    terminator: Terminator::CondBranch {
                        cond: pending,
                        then_block: leave,
                        then_args: vec![],
                        else_block: continue_to,
                        else_args: vec![],
                    },
                },
            );
            func.blocks.insert(
                leave,
                TirBlock {
                    id: leave,
                    args: vec![],
                    ops: vec![],
                    terminator: Terminator::Return { values: vec![] },
                },
            );
            let mut am = AnalysisManager::new();
            assert!(placement_plan(&func, &mut am).latch_sites.is_empty());
            run(&mut func, &mut am);
            assert!(
                func.blocks
                    .values()
                    .flat_map(|block| &block.ops)
                    .all(|op| !op.is_async_work_poll()),
                "empty_back_block={empty_back_block}"
            );
            assert_eq!(
                check_coverage(&func),
                Ok(()),
                "empty_back_block={empty_back_block}"
            );
        }
    }

    #[test]
    fn nested_anonymous_try_calls_keep_inner_and_outer_destinations() {
        let mut func = TirFunction::new(
            "nested_anonymous_try".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        add_handler(&mut func, 80, vec![labeled_op(OpCode::TryEnd, 80)]);
        add_handler(&mut func, 81, vec![labeled_op(OpCode::TryEnd, 81)]);
        func.blocks.get_mut(&entry).unwrap().ops = vec![
            op(OpCode::TryStart),
            check(80),
            call(),
            check(80),
            op(OpCode::TryStart),
            check(81),
            call(),
            check(81),
            op(OpCode::TryEnd),
            call(),
            check(80),
            op(OpCode::TryEnd),
        ];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };
        run_verified(&mut func);
        let polls: Vec<_> = func.blocks[&entry]
            .ops
            .iter()
            .filter(|op| op.is_async_work_poll())
            .filter_map(check_label)
            .collect();
        assert_eq!(polls, [80, 81, 80]);
    }

    #[test]
    fn loop_backedge_inside_try_uses_the_active_handler() {
        let mut func = TirFunction::new(
            "try_loop".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let header = func.entry_block;
        let latch = func.fresh_block();
        add_handler(&mut func, 40, vec![]);
        func.blocks.get_mut(&header).unwrap().ops = vec![labeled_op(OpCode::TryStart, 40)];
        func.blocks.get_mut(&header).unwrap().terminator = Terminator::Branch {
            target: latch,
            args: vec![],
        };
        func.blocks.insert(
            latch,
            TirBlock {
                id: latch,
                args: vec![],
                ops: vec![check(40)],
                terminator: Terminator::Branch {
                    target: header,
                    args: vec![],
                },
            },
        );

        run_verified(&mut func);
        assert_eq!(func.blocks[&latch].ops.len(), 1);
        assert_eq!(check_label(&func.blocks[&latch].ops[0]), Some(40));
    }

    #[test]
    fn one_latch_for_nested_loop_headers_gets_one_poll() {
        use crate::tir::values::ValueId;

        let mut func = TirFunction::new(
            "multi_header_latch".into(),
            vec![TirType::Bool],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let outer = func.entry_block;
        let inner = func.fresh_block();
        let latch = func.fresh_block();
        add_handler(&mut func, 50, vec![]);
        func.blocks.get_mut(&outer).unwrap().ops = vec![labeled_op(OpCode::TryStart, 50)];
        func.blocks.get_mut(&outer).unwrap().terminator = Terminator::Branch {
            target: inner,
            args: vec![],
        };
        func.blocks.insert(
            inner,
            TirBlock {
                id: inner,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Branch {
                    target: latch,
                    args: vec![],
                },
            },
        );
        func.blocks.insert(
            latch,
            TirBlock {
                id: latch,
                args: vec![],
                ops: vec![check(50)],
                terminator: Terminator::CondBranch {
                    cond: ValueId(0),
                    then_block: inner,
                    then_args: vec![],
                    else_block: outer,
                    else_args: vec![ValueId(0)],
                },
            },
        );

        run_verified(&mut func);
        let polls = func.blocks[&latch]
            .ops
            .iter()
            .filter(|op| op.is_async_work_poll())
            .count();
        assert_eq!(polls, 1, "one insertion boundary must have one poll");
        assert_eq!(check_label(&func.blocks[&latch].ops[0]), Some(50));
    }

    #[test]
    fn nonlocal_inner_unwinds_preserve_one_outer_handler_at_loop_join() {
        use crate::tir::values::ValueId;

        let mut func = TirFunction::new(
            "nonlocal_inner_unwinds".into(),
            vec![TirType::Bool],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        let header = func.fresh_block();
        let first_try = func.fresh_block();
        let second_try = func.fresh_block();
        for label in [22, 23, 28] {
            add_handler(&mut func, label, vec![]);
        }
        let cond = ValueId(0);
        func.loop_roles.insert(header, LoopRole::LoopHeader);
        func.blocks.get_mut(&entry).unwrap().ops = vec![labeled_op(OpCode::TryStart, 22)];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Branch {
            target: header,
            args: vec![],
        };
        func.blocks.insert(
            header,
            TirBlock {
                id: header,
                args: vec![],
                ops: vec![call(), check(22)],
                terminator: Terminator::CondBranch {
                    cond,
                    then_block: first_try,
                    then_args: vec![],
                    else_block: second_try,
                    else_args: vec![],
                },
            },
        );
        for (block, label) in [(first_try, 23), (second_try, 28)] {
            func.blocks.insert(
                block,
                TirBlock {
                    id: block,
                    args: vec![],
                    ops: vec![
                        labeled_op(OpCode::TryStart, label),
                        exception_pop(),
                        check(22),
                    ],
                    terminator: Terminator::Branch {
                        target: header,
                        args: vec![],
                    },
                },
            );
        }

        assert_valid(&func);
        let facts = crate::tir::exception_regions::compute_exception_region_facts(&func);
        assert_eq!(
            facts.lexical_handler_before(ExceptionOpPosition {
                block: header,
                op_index: 1,
            }),
            Ok(ExceptionBoundaryHandler::Labeled(22)),
            "normal continue/break/return unwinds must not leak an inner try frame into the loop join"
        );
        run_verified(&mut func);
        let poll = func.blocks[&header]
            .ops
            .iter()
            .find(|op| op.is_async_work_poll())
            .expect("post-call poll");
        assert_eq!(check_label(poll), Some(22));
    }

    #[test]
    fn depth_zero_exit_lowers_as_value_return_for_non_none_function() {
        let mut func = TirFunction::new(
            "value_function".into(),
            vec![],
            TirType::I64,
            molt_ir::FunctionReturnAbi::Value,
        );
        let entry = func.entry_block;
        add_handler(&mut func, 1, vec![]);
        let value = func.fresh_value();
        func.value_types.insert(value, TirType::I64);
        let mut constant = labeled_op(OpCode::ConstInt, 7);
        constant.results.push(value);
        func.blocks.get_mut(&entry).unwrap().ops = vec![call(), check(1), constant];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return {
            values: vec![value],
        };
        run_verified(&mut func);
        let simple = crate::tir::lower_to_simple::lower_to_simple_ir(&func);
        assert!(
            simple
                .iter()
                .any(|op| op.kind == molt_ir::OpKind::AsyncWorkPoll)
        );
        assert!(simple.iter().any(|op| op.kind == molt_ir::OpKind::Label));
        assert!(
            simple.iter().any(|op| op.kind == molt_ir::OpKind::Ret),
            "the ordinary value-return path must remain typed"
        );
        assert!(
            simple.iter().any(|op| op.kind == molt_ir::OpKind::RetVoid),
            "an empty TIR Return must lower to the existing return-with-pending backend sentinel"
        );
    }

    #[test]
    fn unreachable_block_call_is_not_a_poll_site() {
        let mut func = TirFunction::new(
            "dead_call_block".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        func.blocks.get_mut(&func.entry_block).unwrap().terminator =
            Terminator::Return { values: vec![] };
        let dead = func.fresh_block();
        func.blocks.insert(
            dead,
            TirBlock {
                id: dead,
                args: vec![],
                ops: vec![call()],
                terminator: Terminator::Return { values: vec![] },
            },
        );

        let stats = run_verified(&mut func);
        assert_eq!(stats.total_changes(), 0);
        assert_eq!(func.blocks[&dead].ops.len(), 1);
        assert!(!func.has_exception_handling);
    }

    #[test]
    fn unreachable_in_block_post_call_boundary_is_not_a_poll_site() {
        let mut func = TirFunction::new(
            "dead_post_transfer_call".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;
        add_handler(&mut func, 91, vec![]);
        func.blocks.get_mut(&entry).unwrap().ops = vec![op(OpCode::Raise), check(91), call()];
        func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };

        let stats = run_verified(&mut func);
        assert_eq!(stats.total_changes(), 0);
        assert_eq!(func.blocks[&entry].ops.len(), 3);
        assert!(
            !func.blocks[&entry]
                .ops
                .iter()
                .any(TirOp::is_async_work_poll)
        );
    }

    #[test]
    fn unreachable_loop_latch_is_not_a_poll_site() {
        let mut func = TirFunction::new(
            "dead_loop".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        func.blocks.get_mut(&func.entry_block).unwrap().terminator =
            Terminator::Return { values: vec![] };
        let header = func.fresh_block();
        let latch = func.fresh_block();
        func.loop_roles.insert(header, LoopRole::LoopHeader);
        func.blocks.insert(
            header,
            TirBlock {
                id: header,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Branch {
                    target: latch,
                    args: vec![],
                },
            },
        );
        func.blocks.insert(
            latch,
            TirBlock {
                id: latch,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Branch {
                    target: header,
                    args: vec![],
                },
            },
        );

        let stats = run_verified(&mut func);
        assert_eq!(stats.total_changes(), 0);
        assert!(func.blocks[&latch].ops.is_empty());
        assert!(!func.has_exception_handling);
    }
}
