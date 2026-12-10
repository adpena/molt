//! Keep a directly spliced frame-entering callee observable
//! (docs/design/foundation/spliced_frames.md 4.2-4.6; call_anatomy.md Stage 7).
//!
//! The direct splice copies a `Local` callee's body into its caller and drops
//! the callee's frame record. [`SyncFrame`] describes the callee's frame before
//! each instruction; this module turns that description into the shared
//! spliced-frame operations at each observer point of the clone, drops the
//! callee's frame bookkeeping, and names each exit's final frame state. The
//! recursion charge, identity word and retirement come from
//! [`activation_frame`](super::activation_frame), as for the packed splice.

use molt_ir::OpKind;
use molt_ir::backend_environment::BackendEnvironment;
use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_ir::runtime_fn_generated::RuntimeFn;

use crate::tir::blocks::{BlockId, TirBlock};
use crate::tir::clone_support::LabelAllocator;
use crate::tir::dominators::{
    exception_label_to_block, exception_transfer_target, terminator_successors,
};
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::ExceptionEdgeKind;
use crate::tir::ops::{AttrDict, OpCode, OpPayload, TirOp};
use crate::tir::passes::spliced_frame::{
    Binding, KeySpace, Level, bracket_ops, linked_origin_block, may_observe_frames,
    origin_cold_block, raise_ops,
};
use crate::tir::values::ValueId;

use super::clone_body::ClonedCallee;
use super::sync_frame::{FramePoint, HomeValue, SyncFrame};
use crate::tir::passes::frame_home_placement::HomeBinding;
use crate::tir::values::TirValue;

/// A direct call site whose `Local` callee can stay observable when spliced.
pub(super) struct ObservableSite {
    frame: SyncFrame,
    /// The callee blocks that end the activation with an exception pending.
    exceptional_exits: HashSet<BlockId>,
    /// The call site's location in the record-owning caller.
    pub(super) location: Option<i64>,
}

/// What the splice needs at each cloned exit of an observable activation.
pub(super) struct ObservableExits {
    /// The activation's identity word, which every exit retires.
    pub(super) identity: ValueId,
    /// Each ordinary exit's final frame state, for an observed activation.
    pub(super) ordinary: HashMap<BlockId, Level>,
    /// The cloned exits that leave with an exception pending.
    pub(super) exceptional: HashSet<BlockId>,
    /// The polls to split once the exits are wired, in rewrite order.
    pub(super) polls: Vec<PollSplit>,
}

/// One poll of the spliced body that services its work on a cold arm: the
/// arm links the activation's frame state around the poll, so a signal
/// handler there sees the inlined frame; the arm with no work pending keeps
/// only the poll's exception observation, with its own Origin frame state.
pub(super) struct PollSplit {
    pub(super) block: BlockId,
    /// The poll's position in `block`.
    pub(super) index: usize,
    pub(super) service: Vec<TirOp>,
    pub(super) fast: Vec<TirOp>,
}

impl ObservableExits {
    /// Split each recorded poll (`async_work_poll::split_pending_work`). Runs
    /// after the exits are wired: a split moves its block's tail and
    /// terminator into a fresh block. Later polls of a block split first, so
    /// each earlier position stays valid.
    pub(super) fn split_polls(self, caller: &mut TirFunction) {
        let mut polls = self.polls;
        polls.sort_by_key(|poll| (poll.block, std::cmp::Reverse(poll.index)));
        for poll in polls {
            crate::tir::passes::async_work_poll::split_pending_work(
                caller,
                poll.block,
                poll.index,
                poll.service,
                poll.fast,
            );
        }
    }
}

impl ObservableSite {
    /// The observable form of splicing `callee` at a call whose post-call
    /// check is `observer`, or `None` when this site cannot keep the frame.
    ///
    /// Requires: `callee` is the prepared activation body. Ensures: the caller
    /// owns a frame record to capture (it is `Local` and no writer can rebind
    /// its locals), the observer is the call's Origin check (so an exit with an
    /// exception pending reaches the caller's handler), the callee's frame is
    /// describable at every observer point, and every exit is either an
    /// ordinary return or exception-only.
    pub(super) fn prepare(
        environment: &BackendEnvironment,
        caller: &TirFunction,
        callee: &TirFunction,
        observer: Option<&TirOp>,
    ) -> Option<Self> {
        if caller.execution_context != molt_ir::ExecutionContextPolicy::Local
            || caller.frame_locals_exposed()
        {
            return None;
        }
        let observer = observer?;
        if observer.opcode != OpCode::CheckException
            || observer.exception_edge_kind() != Some(ExceptionEdgeKind::Origin)
        {
            return None;
        }
        let frame = SyncFrame::analyze(environment, callee).ok()?;
        let exceptional_exits = exception_only_exits(callee)?;
        Some(Self {
            frame,
            exceptional_exits,
            location: observer.frame_location(),
        })
    }

    /// Whether callee block `block` ends the activation with an exception
    /// pending.
    pub(super) fn exits_exceptionally(&self, block: BlockId) -> bool {
        self.exceptional_exits.contains(&block)
    }

    /// Give each home join a frame state names a parameter of its cloned
    /// block, and pass on each cloned edge into that block the value the
    /// edge holds the binding in (a body value, or the parameter of an
    /// earlier join). Only the copy changes. Each joined binding is a raw
    /// scalar that owns no reference (`frame_home_placement::HomeBinding::
    /// Joined`), so the parameter needs no owner on any edge.
    fn materialize_joins(
        &self,
        caller: &mut TirFunction,
        cloned: &ClonedCallee,
    ) -> HashMap<(BlockId, i64), ValueId> {
        let joins = self.frame.joins();
        let params: HashMap<(BlockId, i64), ValueId> = joins
            .iter()
            .map(|&join| (join, caller.fresh_value()))
            .collect();
        for &(block, slot) in &joins {
            let param = params[&(block, slot)];
            let join = self.frame.join(block, slot);
            let target = cloned.block_map[&block];
            caller
                .get_block_mut(target)
                .expect("a cloned join block")
                .args
                .push(TirValue {
                    id: param,
                    ty: join.ty.clone(),
                });
            caller.value_types.insert(param, join.ty.clone());
            for edge in &join.edges {
                let value = match edge.binding {
                    HomeBinding::Bound(value) => cloned.value_map[&value],
                    HomeBinding::Joined(from) => params[&(from, slot)],
                    HomeBinding::Unbound | HomeBinding::Unknown => {
                        unreachable!("a join edge carries a value")
                    }
                };
                let pred = cloned.block_map[&edge.pred];
                let mut index = 0;
                caller
                    .get_block_mut(pred)
                    .expect("a cloned join predecessor")
                    .terminator
                    .for_each_edge_mut(|_, args| {
                        if index == edge.index {
                            args.push(value);
                        }
                        index += 1;
                    });
            }
        }
        params
    }

    /// Rewrite the clone of `callee` in `caller` into an observable
    /// activation of `function` (the held function object): its entry
    /// charges the recursion limit, takes its identity word and publishes the
    /// call site's location; each observer point gets its frame state; the
    /// callee's frame bookkeeping goes. Returns what each exit must retire.
    pub(super) fn rewrite(
        &self,
        caller: &mut TirFunction,
        callee: &TirFunction,
        cloned: &ClonedCallee,
        function: ValueId,
        split_polls: bool,
    ) -> ObservableExits {
        let mut labels = LabelAllocator::for_function(caller);
        let caller_targets = exception_label_to_block(caller);
        let exact = crate::tir::type_refine::extract_exact_scalar_map(callee);
        let mut cold_blocks: Vec<(TirBlock, i64)> = Vec::new();
        let mut ordinary = HashMap::default();
        // The entry block goes first: its marker defines the identity word
        // and the presence value every other block's states read.
        let mut callee_blocks: Vec<BlockId> = callee.block_ids().collect();
        callee_blocks.sort_unstable_by_key(|&block| (block != callee.entry_block, block));
        let joins = self.materialize_joins(caller, cloned);
        let mut activation: Option<(ValueId, ValueId)> = None;
        let mut polls = Vec::new();
        for source in callee_blocks {
            let target = cloned.block_map[&source];
            let ops = std::mem::take(&mut caller.get_block_mut(target).expect("clone").ops);
            let mut rewritten = Vec::with_capacity(ops.len());
            for (op, &index) in ops.into_iter().zip(&cloned.sources[&target]) {
                let point = self.frame.point(source, index);
                if is_marker(&op, OpKind::TraceEnterSlot) {
                    // The activation's entry, at the callee's first operation.
                    let identity = super::activation_frame::enter(caller, &mut rewritten);
                    let present =
                        super::activation_frame::present(caller, self.location, &mut rewritten);
                    activation = Some((identity, present));
                    continue;
                }
                let (identity, present) =
                    activation.expect("the entry marker opens the activation");
                let level = |point: &FramePoint| Level {
                    function,
                    identity,
                    location: point.location,
                    key_space: KeySpace::CodeSlot,
                    bindings: point
                        .homes
                        .iter()
                        .map(|&(key, value)| Binding {
                            key,
                            value: match value {
                                HomeValue::Value(value) => cloned.value_map[&value],
                                HomeValue::Joined(block) => joins[&(block, key)],
                            },
                            present,
                        })
                        .collect(),
                };
                if is_marker(&op, OpKind::TraceExit) {
                    if let Some(point) = point.filter(|point| !point.published) {
                        ordinary.insert(target, level(point));
                    }
                    continue;
                }
                if crate::tir::passes::frame_elision::is_record_bookkeeping(&op) {
                    // The callee owns no record: its locations live in the
                    // frame states, never in the caller's location word, and
                    // its statement markers emit nothing.
                    continue;
                }
                if op.origin == Some(OpKind::FrameHomeStore) {
                    rewritten.push(plain_copy(op));
                    continue;
                }
                let Some(point) = point else {
                    rewritten.push(op);
                    continue;
                };
                let state = level(point);
                let span = op.source_span;
                if op.opcode == OpCode::CheckException {
                    let polled = op.is_async_work_poll();
                    let origin = op.exception_edge_kind() == Some(ExceptionEdgeKind::Origin);
                    if !polled && !origin {
                        rewritten.push(op);
                        continue;
                    }
                    let failure = exception_transfer_target(&op, &caller_targets)
                        .expect("a cloned check keeps its cloned target");
                    // On the arm with no work pending the poll is only its
                    // exception observation: an Origin keeps an unlinked
                    // frame state on its cold edge, an Unwind none.
                    let fast = (polled && split_polls).then(|| {
                        let mut observe = op.clone();
                        observe.clear_async_work_poll();
                        if origin {
                            let cold = origin_cold_block(
                                caller,
                                std::slice::from_ref(&state),
                                failure,
                                op.operands.clone(),
                                span,
                            );
                            let label = labels.fresh();
                            observe.set_exception_label(Some(label));
                            cold_blocks.push((cold, label));
                        }
                        observe
                    });
                    let placeholder = fast.is_some().then(|| op.clone());
                    let cold = if polled {
                        linked_origin_block(caller, 1, origin, failure, op.operands.clone(), span)
                    } else {
                        origin_cold_block(
                            caller,
                            std::slice::from_ref(&state),
                            failure,
                            op.operands.clone(),
                            span,
                        )
                    };
                    let label = labels.fresh();
                    let mut check = op;
                    check.set_exception_label(Some(label));
                    cold_blocks.push((cold, label));
                    if let (Some(fast), Some(placeholder)) = (fast, placeholder) {
                        let (mut service, exit) = bracket_ops(caller, &[state], span);
                        service.push(check);
                        service.extend(exit);
                        polls.push(PollSplit {
                            block: target,
                            index: rewritten.len(),
                            service,
                            fast: vec![fast],
                        });
                        rewritten.push(placeholder);
                    } else if polled {
                        let (enter, exit) = bracket_ops(caller, &[state], span);
                        rewritten.extend(enter);
                        rewritten.push(check);
                        rewritten.extend(exit);
                    } else {
                        rewritten.push(check);
                    }
                } else if op.runtime == Some(RuntimeFn::ExceptionTracePrepend)
                    && let Some(&exception) = op.operands.first()
                {
                    rewritten.push(op);
                    rewritten.extend(raise_ops(caller, Some(exception), &[state], span));
                } else if may_observe_frames(&callee.block(source).ops[index], &exact) {
                    let (enter, exit) = bracket_ops(caller, &[state], span);
                    rewritten.extend(enter);
                    rewritten.push(op);
                    rewritten.extend(exit);
                } else {
                    rewritten.push(op);
                }
            }
            caller.get_block_mut(target).expect("clone").ops = rewritten;
        }
        for (block, label) in cold_blocks {
            caller.label_id_map.insert(block.id.0, label);
            caller.insert_block(block);
        }
        let (identity, _) = activation.expect("the entry marker opens the activation");
        ObservableExits {
            identity,
            ordinary,
            exceptional: self
                .exceptional_exits
                .iter()
                .map(|block| cloned.block_map[block])
                .collect(),
            polls,
        }
    }
}

fn is_marker(op: &TirOp, kind: OpKind) -> bool {
    op.opcode == OpCode::Copy && op.origin == Some(kind)
}

/// A home store's value copy, without the home: the spliced activation owns
/// no record, so the copy only names the binding a frame state reads.
fn plain_copy(op: TirOp) -> TirOp {
    op.with_origin(None)
        .with_runtime(None)
        .with_callee(None)
        .with_payload(OpPayload::None)
        .with_attrs(AttrDict::default())
}

/// The exits that leave only with an exception pending, or `None` when an exit
/// is reached both normally and from an exception edge (a splice could not
/// tell its kind).
fn exception_only_exits(callee: &TirFunction) -> Option<HashSet<BlockId>> {
    let labels = exception_label_to_block(callee);
    let reach = |seeds: Vec<BlockId>| {
        let mut seen: HashSet<BlockId> = HashSet::default();
        let mut stack = seeds;
        while let Some(block) = stack.pop() {
            if !seen.insert(block) {
                continue;
            }
            if let Some(body) = callee.get_block(block) {
                stack.extend(terminator_successors(&body.terminator));
            }
        }
        seen
    };
    let normal = reach(vec![callee.entry_block]);
    let failure = reach(
        callee
            .blocks()
            .flat_map(|block| &block.ops)
            .filter_map(|op| exception_transfer_target(op, &labels))
            .collect(),
    );
    let mut exceptional = HashSet::default();
    for (id, block) in callee.block_entries() {
        let unwind = matches!(block.terminator, crate::tir::blocks::Terminator::Unwind);
        if !block.terminator.exits_activation() {
            continue;
        }
        match (normal.contains(&id), failure.contains(&id)) {
            (true, true) if !unwind => return None,
            (_, true) | (false, false) => {
                exceptional.insert(id);
            }
            (true, false) if unwind => {
                exceptional.insert(id);
            }
            _ => {}
        }
    }
    Some(exceptional)
}
