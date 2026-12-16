//! Spliced frame states: the one builder of the operations that keep a fused
//! or inlined activation's frame observable (docs/design/foundation/
//! spliced_frames.md).
//!
//! A splice copies a callee body into its caller and drops the callee's frame
//! record. Each point of the spliced body where an observer can run gets a
//! frame state: per spliced level (outermost first) the activation's function
//! object, its `LocationId` in the callee's own location table and the value
//! of each binding there. The splice computes the bindings from its own facts
//! (the fusion slot plan, the inliner's home stores); this module turns a
//! state into runtime calls every backend already lowers. The state links one
//! record per level (`molt_spliced_frame_link`) and binds its locals
//! (`molt_spliced_frame_bind_home`); no call allocates or refuses a pending
//! exception, so the state can be built on an exception edge:
//!
//! * an Origin check keeps its kind (the backend captures the record-owning
//!   caller at the call site) and its exceptional successor becomes a cold
//!   block that links the state and inserts its entries beneath that caller's
//!   entry (`molt_spliced_frame_capture_origin`, [`origin_cold_block`]);
//! * an explicit raise's Origin is followed by the same insertion
//!   ([`raise_ops`]);
//! * an operation that may run Python code is bracketed by the state's links
//!   and `molt_spliced_frame_pop` ([`bracket_ops`]); after the caller is
//!   re-optimized, [`prune_brackets`] deletes each bracket whose operations
//!   typed facts have since proved callback-free, so a proven hot path pays
//!   nothing.

use crate::tir::op_kinds_generated::ProofKind;
use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_ir::runtime_fn_generated::{RuntimeFn, SplicedHomeKeySpace};

use crate::tir::blocks::{BlockId, Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

/// A frame home at a publication point. The value is read only when the
/// Boolean `present` is true, so a present Python None remains a binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Binding {
    pub(crate) key: i64,
    pub(crate) value: ValueId,
    pub(crate) present: ValueId,
}

/// One spliced activation at one observer point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Level {
    /// The caller value holding the activation's function object.
    pub(crate) function: ValueId,
    pub(crate) identity: ValueId,
    /// The activation's location; `None` when no single publication reaches.
    pub(crate) location: Option<i64>,
    pub(crate) key_space: SplicedHomeKeySpace,
    /// The homes this frame state may bind.
    pub(crate) bindings: Vec<Binding>,
}

pub(crate) fn const_int(func: &mut TirFunction, value: i64, ops: &mut Vec<TirOp>) -> ValueId {
    let result = func.fresh_value();
    func.value_types.insert(result, TirType::I64);
    let op = TirOp::const_int(value, result);
    ops.push(op);
    result
}

/// The runtime-call form both final-TIR and SimpleIR targets lower.
fn runtime_call(
    runtime: RuntimeFn,
    operands: Vec<ValueId>,
    span: Option<(u32, u32)>,
    ops: &mut Vec<TirOp>,
) {
    let mut op = TirOp::new(OpCode::Call, operands, vec![]);
    op.runtime = Some(runtime);
    // The call never raises: it keeps the selected exception and abandons
    // its own failures. It is no exception event of its own.
    op.mark_proof(ProofKind::Nothrow);
    op.set_exception_source_kind(Some(
        crate::tir::op_kinds_generated::ExceptionEdgeKind::Unwind,
    ));
    op.source_span = span;
    ops.push(op);
}

/// The operations that link one record per level of `levels` over the
/// executing frame, outermost first, each with its location and bindings;
/// and the constant that counts them.
fn link_ops(
    func: &mut TirFunction,
    levels: &[Level],
    span: Option<(u32, u32)>,
) -> (Vec<TirOp>, ValueId) {
    let mut ops = Vec::new();
    for level in levels {
        link_level(func, level, span, &mut ops);
    }
    let count = const_int(func, levels.len() as i64, &mut ops);
    (ops, count)
}

/// Prepend an enclosing level to an already authored sequence of links.
pub(crate) fn link_level(
    func: &mut TirFunction,
    level: &Level,
    span: Option<(u32, u32)>,
    ops: &mut Vec<TirOp>,
) {
    let location = const_int(func, level.location.unwrap_or(-1), ops);
    let key_space = const_int(func, i64::from(level.key_space.code()), ops);
    runtime_call(
        RuntimeFn::SplicedFrameLink,
        vec![level.function, location, level.identity],
        span,
        ops,
    );
    for binding in &level.bindings {
        let key = const_int(func, binding.key, ops);
        runtime_call(
            RuntimeFn::SplicedFrameBindHome,
            vec![key_space, key, binding.value, binding.present],
            span,
            ops,
        );
    }
}

/// Whether `op` is one of this facility's runtime calls.
pub(crate) fn is_spliced_frame_call(op: &TirOp) -> bool {
    matches!(
        op.runtime,
        Some(
            RuntimeFn::SplicedFrameLink
                | RuntimeFn::SplicedFrameBindHome
                | RuntimeFn::SplicedFrameCaptureOrigin
                | RuntimeFn::SplicedFramePop
                | RuntimeFn::SplicedFrameFinish
        )
    )
}

/// A fresh cold block, to be the exceptional successor of an Origin check
/// inside a spliced body, that links the records of `levels`, inserts their
/// entries beneath the caller's entry and pops them, and then branches to
/// `target` with `args`: the caller's handler of the call site and what
/// the call site's check passes it. The caller inserts the block under a
/// fresh label and points the check at that label.
pub(crate) fn origin_cold_block(
    func: &mut TirFunction,
    levels: &[Level],
    target: BlockId,
    args: Vec<ValueId>,
    span: Option<(u32, u32)>,
) -> TirBlock {
    let cold = func.fresh_block();
    let ops = raise_ops(func, None, levels, span);
    TirBlock {
        id: cold,
        args: Vec::new(),
        ops,
        terminator: Terminator::Branch { target, args },
    }
}

/// A fresh cold block, to be the exceptional successor of a bracketed
/// operation that leaves with the bracket's `count` records still linked (an
/// asynchronous-work poll whose handler raised): the backend's capture found a
/// spliced record executing and captured nothing, so the runtime captures the
/// caller with the records, pops them and the block branches to `target`
/// with `args`.
/// With `capture` false (an Unwind poll, whose pending exception an earlier
/// Origin already recorded) the block only pops the records.
pub(crate) fn linked_origin_block(
    func: &mut TirFunction,
    count: i64,
    capture: bool,
    target: BlockId,
    args: Vec<ValueId>,
    span: Option<(u32, u32)>,
) -> TirBlock {
    let cold = func.fresh_block();
    let mut ops = Vec::new();
    if !capture {
        let count = const_int(func, count, &mut ops);
        runtime_call(RuntimeFn::SplicedFramePop, vec![count], span, &mut ops);
        return TirBlock {
            id: cold,
            args: Vec::new(),
            ops,
            terminator: Terminator::Branch { target, args },
        };
    }
    let none = func.fresh_value();
    func.value_types.insert(none, TirType::None);
    ops.push(TirOp::new(OpCode::ConstNone, vec![], vec![none]));
    let count = const_int(func, count, &mut ops);
    runtime_call(
        RuntimeFn::SplicedFrameCaptureOrigin,
        vec![none, count],
        span,
        &mut ops,
    );
    TirBlock {
        id: cold,
        args: Vec::new(),
        ops,
        terminator: Terminator::Branch { target, args },
    }
}

/// The operations that link the records of `levels`, insert their entries
/// beneath the entry the record-owning caller's Origin captured and pop them.
/// `exception` is an explicit raise's exception, whose Origin
/// (`molt_exception_trace_prepend`) they follow, or `None` for the pending
/// exception of an Origin edge.
pub(crate) fn raise_ops(
    func: &mut TirFunction,
    exception: Option<ValueId>,
    levels: &[Level],
    span: Option<(u32, u32)>,
) -> Vec<TirOp> {
    let (mut ops, count) = link_ops(func, levels, span);
    let exception = exception.unwrap_or_else(|| {
        let none = func.fresh_value();
        func.value_types.insert(none, TirType::None);
        ops.push(TirOp::new(OpCode::ConstNone, vec![], vec![none]));
        none
    });
    runtime_call(
        RuntimeFn::SplicedFrameCaptureOrigin,
        vec![exception, count],
        span,
        &mut ops,
    );
    ops
}

/// The operations that link the records of `levels` before an operation that
/// may run Python code, and those that pop them after it.
pub(crate) fn bracket_ops(
    func: &mut TirFunction,
    levels: &[Level],
    span: Option<(u32, u32)>,
) -> (Vec<TirOp>, Vec<TirOp>) {
    let (enter, count) = link_ops(func, levels, span);
    let mut exit = Vec::new();
    runtime_call(RuntimeFn::SplicedFramePop, vec![count], span, &mut exit);
    (enter, exit)
}

pub(crate) fn finish_op(identity: ValueId) -> TirOp {
    let mut ops = Vec::with_capacity(1);
    runtime_call(
        RuntimeFn::SplicedFrameFinish,
        vec![identity],
        None,
        &mut ops,
    );
    ops.pop().unwrap()
}

/// An operation a splice's frame state still brackets: a callback or poll
/// there may first expose the spliced frame. A refused splice names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ObserverPoint {
    pub(crate) opcode: OpCode,
    pub(crate) origin: Option<molt_ir::OpKind>,
    pub(crate) runtime: Option<RuntimeFn>,
}

/// The first operation, in block order, at which a callback or poll may first
/// expose a frame from the current splice (values from `first_new_value` on).
/// An observer there may also write the exposed frame, so a transform whose
/// frame must stay immutable refuses on any such point.
pub(crate) fn observer_bracket(func: &TirFunction, first_new_value: u32) -> Option<ObserverPoint> {
    let exact = crate::tir::type_refine::extract_exact_scalar_map(func);
    first_bracketed(func, first_new_value, |_, op| {
        may_observe_frames(op, &exact)
    })
}

/// [`observer_bracket`] outside the cold arms that service pending work: the
/// cost test of a splice whose frame no observer can write. Such an arm runs
/// only when a signal or another thread's request is pending, so its bracket
/// does not tax the ordinary path (spliced_frames.md I3). A bracket on a path
/// bound to a raise still counts: measured on raise_in_loop, a spliced raise
/// (link, bind, capture, finish) costs more than the call it replaces.
pub(crate) fn hot_observer_bracket(
    func: &TirFunction,
    first_new_value: u32,
) -> Option<ObserverPoint> {
    let service = pending_work_arms(func);
    let exact = crate::tir::type_refine::extract_exact_scalar_map(func);
    first_bracketed(func, first_new_value, |block, op| {
        !service.contains(&block) && may_observe_frames(op, &exact)
    })
}

/// A splice that still publishes a frame around every inner iterator step
/// replaces an already published activation with repeated frame setup.
///
/// The bracket protects one observable: a Python `__next__` (a class's
/// `tp_iternext`, or a generator) that runs during the step and reads frames
/// (`sys._getframe`, an `f_back` walk, or the traceback of an exception the
/// step raises, which shows the spliced `<genexpr>` entry). That `__next__` is
/// the writer. A runtime sequence iterator runs no Python. The late stage
/// gives an unboxed step in a loop an inline arm for those iterators and puts
/// the bracket on its miss alone (`fast_path_expansion::expand_iter_steps`),
/// so only a step that keeps no inline arm pays the bracket on every
/// iteration: a boxed `IterNext`, or any step of a free-threaded build (G5 of
/// `molt_codegen_abi::iter_step`).
pub(crate) fn repeated_iterator_bracket(func: &TirFunction, first_new_value: u32) -> bool {
    use crate::tir::analysis::{Analysis, LoopForest};
    use molt_codegen_abi::list_item::ListLocking;

    let inline_arm = ListLocking::BUILD == ListLocking::Gil;
    let mut loops = None;
    func.blocks().any(|block| {
        operation_in_bracket(block, first_new_value, |op| match op.opcode {
            OpCode::IterNext => true,
            OpCode::IterNextUnboxed => !inline_arm,
            _ => false,
        })
        .is_some()
            && loops
                .get_or_insert_with(|| LoopForest::compute(func))
                .bodies
                .values()
                .any(|body| body.contains(&block.id))
    })
}

/// The blocks entered only when asynchronous work is pending: the taken arm
/// of a branch on an `AsyncWorkPending` test.
fn pending_work_arms(func: &TirFunction) -> HashSet<BlockId> {
    func.blocks()
        .filter_map(|block| {
            let Terminator::CondBranch {
                cond, then_block, ..
            } = block.terminator
            else {
                return None;
            };
            block
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::AsyncWorkPending && op.results == [cond])
                .then_some(then_block)
        })
        .collect()
}

fn first_bracketed(
    func: &TirFunction,
    first_new_value: u32,
    mut considered: impl FnMut(BlockId, &TirOp) -> bool,
) -> Option<ObserverPoint> {
    let mut blocks: Vec<&TirBlock> = func.blocks().collect();
    blocks.sort_unstable_by_key(|block| block.id);
    let op = blocks.into_iter().find_map(|block| {
        operation_in_bracket(block, first_new_value, |op| considered(block.id, op))
    })?;
    Some(ObserverPoint {
        opcode: op.opcode,
        origin: op.origin,
        runtime: op.runtime,
    })
}

fn operation_in_bracket(
    block: &TirBlock,
    first_new_value: u32,
    mut considered: impl FnMut(&TirOp) -> bool,
) -> Option<&TirOp> {
    let mut linked = false;
    for op in &block.ops {
        match op.runtime {
            Some(RuntimeFn::SplicedFrameLink) => {
                linked |= op.operands[2].0 >= first_new_value;
            }
            Some(RuntimeFn::SplicedFramePop | RuntimeFn::SplicedFrameCaptureOrigin) => {
                linked = false;
            }
            _ if linked && considered(op) => return Some(op),
            _ => {}
        }
    }
    None
}

/// Whether Python code that can observe the executing frame may run at `op`,
/// whose operand facts are `exact`: the operations a splice brackets
/// (spliced_frames.md 4.4). A check, a raise and an explicit raise's Origin
/// are not: an exception takes the Origin edge (4.2, 4.3); this facility's
/// own calls are not either.
pub(crate) fn may_observe_frames(op: &TirOp, exact: &HashMap<ValueId, TirType>) -> bool {
    if op.opcode == OpCode::CheckException {
        // A poll services asynchronous work: a signal handler runs there.
        return op.is_async_work_poll();
    }
    if op.opcode == OpCode::Raise
        || is_spliced_frame_call(op)
        || op.runtime == Some(RuntimeFn::ExceptionTracePrepend)
    {
        return false;
    }
    super::frame_elision::op_reads_frame(op)
        || super::effects::op_effects_with_types(op, exact).may_call_python
}

fn is_link_op(op: &TirOp) -> bool {
    matches!(
        op.runtime,
        Some(RuntimeFn::SplicedFrameLink | RuntimeFn::SplicedFrameBindHome)
    ) || op.opcode == OpCode::ConstInt
}

/// Frame publication and its matching unlink for one operation. An expansion
/// whose fast arms cannot observe frames can place the whole state around
/// its generic arm instead of entering it before the representation tests.
pub(super) struct OperationBracket {
    enter: Vec<TirOp>,
    exit: TirOp,
}

impl OperationBracket {
    pub(super) fn take(
        prefix: &mut Vec<TirOp>,
        tail: &mut std::iter::Peekable<std::vec::IntoIter<TirOp>>,
        constants: &crate::tir::value_range::ValueRangeResult,
    ) -> Option<Self> {
        let close = tail.peek()?;
        if close.runtime != Some(RuntimeFn::SplicedFramePop) {
            return None;
        }
        let count = usize::try_from(constants.const_int_of(*close.operands.first()?)?).ok()?;
        let start = prefix
            .iter()
            .rposition(|op| !is_link_op(op))
            .map_or(0, |i| i + 1);
        let links = prefix[start..].iter().filter_map(|op| op.runtime);
        if count == 0
            || links.clone().next() != Some(RuntimeFn::SplicedFrameLink)
            || links
                .filter(|runtime| *runtime == RuntimeFn::SplicedFrameLink)
                .count()
                != count
        {
            return None;
        }
        let mut enter = Vec::new();
        for op in prefix.split_off(start) {
            if op.runtime.is_some() {
                enter.push(op);
            } else {
                // The constants may also be used outside this bracket.
                prefix.push(op);
            }
        }
        Some(Self {
            enter,
            exit: tail.next().expect("the matching pop remains first"),
        })
    }

    pub(super) fn surround(self, mut body: Vec<TirOp>) -> Vec<TirOp> {
        let mut ops = self.enter;
        ops.append(&mut body);
        ops.push(self.exit);
        ops
    }
}

/// A pre-existing async-work poll in its published Python frame at a CFG
/// boundary. Splicing and checked-loop versioning can put the back edge on
/// either side of this bracket; the check still runs at its original source
/// and exceptional successor.
fn poll_and_unlink(ops: &[TirOp]) -> bool {
    matches!(ops, [poll, unlink, ..] if poll.opcode == OpCode::CheckException
        && poll.is_async_work_poll()
        && poll.exception_label().is_some()
        && unlink.runtime == Some(RuntimeFn::SplicedFramePop))
}

fn binding_alias(op: &TirOp) -> bool {
    op.opcode == OpCode::Copy
        && op.origin == Some(molt_ir::OpKind::BindingAlias)
        && op.operands.len() == 1
        && op.results.len() == 1
}

/// The complete cold service arm built by generator frame elision. Nothing
/// else may run between the pending-work test and the delivery of that work.
pub(super) fn poll_service(ops: &[TirOp]) -> Option<&TirOp> {
    // The service can retain its already-held slot before publication.
    // Before drop insertion the credit can still be live at the join.
    // After retirement, the matching alias and drop follow the unlink.
    let ops = if let [retain, service @ ..] = ops
        && binding_alias(retain)
        && service.iter().any(|op| {
            op.runtime == Some(RuntimeFn::SplicedFrameBindHome)
                && op.operands.get(2) == retain.operands.first()
        }) {
        if let [bracket @ .., close, retire] = service
            && binding_alias(close)
            && close.operands == retain.results
            && retire.opcode == OpCode::DecRef
            && retire.operands == close.results
            && retire.results.is_empty()
        {
            bracket
        } else {
            service
        }
    } else {
        ops
    };
    let [setup @ .., poll, _unlink] = ops else {
        return None;
    };
    let mut calls = setup.iter().filter(|op| op.opcode != OpCode::ConstInt);
    let link = calls.next()?;
    (link.runtime == Some(RuntimeFn::SplicedFrameLink)
        && calls.all(|op| op.runtime == Some(RuntimeFn::SplicedFrameBindHome))
        && poll.exception_edge_kind()
            == Some(crate::tir::op_kinds_generated::ExceptionEdgeKind::Unwind)
        && poll_and_unlink(&ops[setup.len()..]))
    .then_some(poll)
}

pub(super) fn ends_with_poll_bracket(ops: &[TirOp]) -> bool {
    let Some(check) = ops.len().checked_sub(2) else {
        return false;
    };
    poll_and_unlink(&ops[check..])
        && ops[..check]
            .iter()
            .rev()
            .take_while(|op| is_link_op(op))
            .any(|op| op.runtime == Some(RuntimeFn::SplicedFrameLink))
}

pub(super) fn starts_with_poll_bracket(ops: &[TirOp]) -> bool {
    // A joined continuation may close the preceding operation's frame and
    // bind its result into SSA before publishing the poll's frame.
    let ops = match ops {
        [close, rest @ ..] if close.runtime == Some(RuntimeFn::SplicedFramePop) => rest,
        _ => ops,
    };
    let aliases = ops
        .iter()
        .take_while(|op| {
            op.opcode == OpCode::Copy && op.origin == Some(molt_ir::OpKind::BindingAlias)
        })
        .count();
    let ops = &ops[aliases..];
    let links = ops.iter().take_while(|op| is_link_op(op)).count();
    ops[..links]
        .iter()
        .any(|op| op.runtime == Some(RuntimeFn::SplicedFrameLink))
        && poll_and_unlink(&ops[links..])
}

/// Delete each bracket whose operations can no longer run an observer, and
/// the state it linked; return how many. A bracket is a run of link and bind
/// calls (with their constants), the operations it covers, and the unlink
/// call that closes it in the same block. A re-optimized caller's facts often
/// prove the covered operation callback-free (an integer multiply once its
/// operand is the loop counter).
pub(crate) fn prune_brackets(func: &mut TirFunction) -> usize {
    let (native_steps, exact) = super::native_iterator::callback_free_steps_and_scalars(func);
    let native_constructors = super::native_iterator::callback_free_constructors(func);
    let snapshots: HashMap<_, _> = func
        .block_entries()
        .filter_map(|(id, block)| {
            let Terminator::CondBranch {
                cond, then_block, ..
            } = block.terminator
            else {
                return None;
            };
            let observed = block
                .ops
                .iter()
                .find(|op| op.opcode == OpCode::SplicedFrameObserved && op.results == [cond])?;
            Some((then_block, (id, observed.operands[0])))
        })
        .collect();
    let mut pruned = 0;
    let mut blocks: Vec<BlockId> = func.block_ids().collect();
    blocks.sort_unstable();
    for block in blocks {
        if snapshots.contains_key(&block) {
            continue;
        }
        let ops = &func.block(block).ops;
        let mut dead: Vec<usize> = Vec::new();
        let mut index = 0;
        while index < ops.len() {
            if ops[index].runtime != Some(RuntimeFn::SplicedFrameLink) {
                index += 1;
                continue;
            }
            // The run of links, binds and their constants around this link.
            let mut start = index;
            while start > 0 && is_link_op(&ops[start - 1]) {
                start -= 1;
            }
            let mut end = index;
            while end < ops.len() && is_link_op(&ops[end]) {
                end += 1;
            }
            let Some(close) =
                (end..ops.len()).find(|&at| ops[at].runtime == Some(RuntimeFn::SplicedFramePop))
            else {
                break;
            };
            let covered = &ops[end..close];
            // A check inside a live bracket can branch to a cold Origin that
            // consumes its still-linked records, even if the covered operation
            // later proves callback-free. Removing its links alone would pop
            // the physical caller on that edge.
            let bracketed = !covered
                .iter()
                .any(|op| is_spliced_frame_call(op) || op.opcode == OpCode::CheckException);
            if bracketed
                && !covered.iter().any(|op| {
                    may_observe_frames(op, &exact)
                        && !(op.opcode == OpCode::IterNextUnboxed
                            && op
                                .results
                                .first()
                                .is_some_and(|item| native_steps.contains(item)))
                        && !op
                            .results
                            .first()
                            .is_some_and(|iterator| native_constructors.contains(iterator))
                })
            {
                dead.extend(start..end);
                dead.push(close);
                pruned += 1;
            }
            index = close + 1;
        }
        if dead.is_empty() {
            continue;
        }
        // A constant of the run that any other operation reads stays.
        let dead_set: molt_ir::deterministic_hash::HashSet<usize> = dead.iter().copied().collect();
        let mut live_reads: molt_ir::deterministic_hash::HashSet<ValueId> = Default::default();
        for (id, body) in func.block_entries() {
            for (at, op) in body.ops.iter().enumerate() {
                if id != block || !dead_set.contains(&at) {
                    live_reads.extend(op.operands.iter().copied());
                }
            }
            body.terminator.for_each_value(|value| {
                live_reads.insert(value);
            });
        }
        let block_ops = &mut func.get_block_mut(block).expect("block").ops;
        let mut at = 0usize;
        block_ops.retain(|op| {
            let remove = dead_set.contains(&at)
                && !(op.opcode == OpCode::ConstInt
                    && op.results.iter().any(|result| live_reads.contains(result)));
            at += 1;
            !remove
        });
    }
    let active: HashSet<_> = func
        .block_entries()
        .filter(|(id, _)| !snapshots.contains_key(id))
        .flat_map(|(_, block)| &block.ops)
        .filter(|op| op.runtime == Some(RuntimeFn::SplicedFrameLink))
        .map(|op| op.operands[2])
        .collect();
    for (_, (source, identity)) in snapshots {
        if active.contains(&identity) {
            continue;
        }
        let block = func.block_mut(source);
        let Terminator::CondBranch {
            else_block,
            else_args,
            ..
        } = &mut block.terminator
        else {
            unreachable!("snapshot source is conditional");
        };
        block.terminator = Terminator::Branch {
            target: *else_block,
            args: std::mem::take(else_args),
        };
        pruned += 1;
    }
    // The guards and releases borrow a place only the remaining links can
    // populate. A callback-free splice has no identity instructions at all.
    for block in func.blocks_mut() {
        block.ops.retain(|op| {
            if op.opcode == OpCode::SplicedFrameSlot {
                return active.contains(&op.results[0]);
            }
            op.spliced_frame_identity_operand()
                .is_none_or(|index| active.contains(&op.operands[index]))
        });
    }
    if pruned != 0 {
        super::native_iterator::project_successful_items(func, &native_steps);
        let retained = super::reachability::metadata_preserving_reachable_blocks(func);
        func.retain_blocks(&retained)
            .expect("pruning splice snapshots preserves live edges");
    }
    pruned
}

/// Refresh escaped frames at a suspension or return. The common unobserved
/// path proceeds directly to the continuation.
pub(crate) fn publish_if_observed(caller: &mut TirFunction, source: BlockId, frame: &Level) {
    let ops = snapshot_ops(caller, frame);
    if_frame_observed(caller, source, frame.identity, ops);
}

/// Retire an observed inner frame under its virtual callers. Both the final
/// snapshot's back chain and cleanup that can run Python use that chain.
pub(crate) fn retire_if_observed_under(
    caller: &mut TirFunction,
    source: BlockId,
    identity: ValueId,
    frame: Option<&Level>,
    callers: &[Level],
) {
    let (mut ops, unlink) = if callers.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        bracket_ops(caller, callers, None)
    };
    if let Some(frame) = frame {
        ops.extend(snapshot_ops(caller, frame));
    }
    ops.push(finish_op(identity));
    ops.extend(unlink);
    if_frame_observed(caller, source, identity, ops);
}

fn snapshot_ops(caller: &mut TirFunction, frame: &Level) -> Vec<TirOp> {
    let (mut ops, unlink) = bracket_ops(caller, std::slice::from_ref(frame), None);
    ops.extend(unlink);
    ops
}

fn if_frame_observed(
    caller: &mut TirFunction,
    source: BlockId,
    identity: ValueId,
    ops: Vec<TirOp>,
) {
    let Terminator::Branch { target, args } = caller.block(source).terminator.clone() else {
        unreachable!("a frame publication continues along one edge");
    };
    let snapshot = caller.fresh_block();
    caller.insert_block(TirBlock {
        id: snapshot,
        args: Vec::new(),
        ops,
        terminator: Terminator::Branch {
            target,
            args: args.clone(),
        },
    });
    let observed = caller.fresh_value();
    caller.value_types.insert(observed, TirType::Bool);
    let block = caller.block_mut(source);
    block.ops.push(TirOp::new(
        OpCode::SplicedFrameObserved,
        vec![identity],
        vec![observed],
    ));
    block.terminator = Terminator::CondBranch {
        cond: observed,
        then_block: snapshot,
        then_args: Vec::new(),
        else_block: target,
        else_args: args,
    };
}
