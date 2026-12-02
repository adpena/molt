//! The observable state of a synchronous activation before each instruction.
//! A home names the SSA value that holds its binding there
//! (`frame_home_placement::HomeBindings`, the one binding query). Its code
//! slot is the frontend's localsplus index, independent of the inlined body's
//! new value numbers.

use crate::tir::op_kinds_generated::ProofKind;
use std::collections::VecDeque;
use std::rc::Rc;

use molt_ir::deterministic_hash::HashMap;
use molt_ir::frame_entry::{FrameEntryKind, FrameShape};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::{ExecutionContextPolicy, OpKind};

use crate::tir::blocks::{BlockId, Terminator};
use crate::tir::call_facts::FrameStateRefusal;
use crate::tir::dominators::{
    exception_label_to_block, exception_transfer_target, terminator_successors,
};
use crate::tir::function::TirFunction;
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::passes::frame_home_placement::{HomeBinding, HomeBindings, HomeJoin, JoinPolicy};
use crate::tir::passes::{
    frame_elision, frame_home_placement, frame_location_placement, spliced_frame,
};
use crate::tir::values::ValueId;

/// What holds a home's binding at a frame point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HomeValue {
    /// This value of the body.
    Value(ValueId),
    /// The phi of this block for the home's slot: each edge into the block
    /// carries the binding in a value of its own ([`SyncFrame::join`]).
    /// A consumer that keeps the frame adds the parameter to its copy.
    Joined(BlockId),
}

impl HomeValue {
    /// The body value, for a consumer that cannot add a join's parameter.
    pub(super) fn value(self) -> Option<ValueId> {
        match self {
            Self::Value(value) => Some(value),
            Self::Joined(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct FramePoint {
    pub(super) location: Option<i64>,
    pub(super) homes: Rc<[(i64, HomeValue)]>,
    pub(super) published: bool,
}

pub(super) struct SyncFrame {
    points: HashMap<BlockId, Vec<Option<FramePoint>>>,
    joins: std::collections::BTreeMap<(BlockId, usize), HomeJoin>,
}

#[derive(Clone, PartialEq, Eq)]
struct State {
    live: bool,
    published: bool,
    had_location: bool,
}

/// The bound homes before one op, or `None` when a slot's binding is unknown
/// there (paths disagree and no block parameter carries it). Such a point can
/// retire an already-published frame, but cannot reconstruct one.
fn bound_homes(bindings: &[HomeBinding]) -> Option<Rc<[(i64, HomeValue)]>> {
    let mut homes = Vec::new();
    for (slot, binding) in bindings.iter().enumerate() {
        let slot = i64::try_from(slot).ok()?;
        match *binding {
            HomeBinding::Bound(value) => homes.push((slot, HomeValue::Value(value))),
            HomeBinding::Joined(block) => homes.push((slot, HomeValue::Joined(block))),
            HomeBinding::Unbound => {}
            HomeBinding::Unknown => return None,
        }
    }
    Some(Rc::from(homes))
}

/// The frame shape `func`'s entry declares: its first operation is the
/// record's `trace_enter_slot` marker, with no operands or results and a
/// synchronous entry value. `None` for any other entry.
pub(super) fn entry_shape(func: &TirFunction) -> Option<FrameShape> {
    let entry = func.blocks.get(&func.entry_block)?.ops.first()?;
    if !is_marker(entry, OpKind::TraceEnterSlot)
        || !entry.operands.is_empty()
        || !entry.results.is_empty()
    {
        return None;
    }
    let Some(AttrValue::Int(value)) = entry.attrs.get("value") else {
        return None;
    };
    FrameEntryKind::from_entry_value(*value)
        .shape()
        .filter(|shape| shape.entry_value() == *value)
}

/// When a synchronous activation's record releases each value its homes bind
/// as it clears: the rank of the code slot a home store writes the value to,
/// in the target's frame-clear order (last slot first when `shape` descends,
/// CPython 3.14 and later; molt-runtime `FramePolicy::for_each_slot`). A
/// record clears each slot whichever path bound it, so the rank follows the
/// store, not the binding a path reaches. `None` when a home store names no
/// slot of the shape.
pub(super) fn record_clear_ranks(
    func: &TirFunction,
    shape: FrameShape,
) -> Option<HashMap<ValueId, usize>> {
    let homes = shape.homes as usize;
    let mut ranks: HashMap<ValueId, usize> = HashMap::default();
    for op in func.blocks.values().flat_map(|block| &block.ops) {
        if op.origin != Some(OpKind::FrameHomeStore) {
            continue;
        }
        let slot = frame_location_placement::home_slot(op).filter(|&slot| slot < homes)?;
        let rank = if shape.descending {
            homes - 1 - slot
        } else {
            slot
        };
        for &value in &op.operands {
            let entry = ranks.entry(value).or_insert(rank);
            *entry = (*entry).min(rank);
        }
    }
    Some(ranks)
}

impl SyncFrame {
    pub(super) fn point(&self, block: BlockId, index: usize) -> Option<&FramePoint> {
        self.points.get(&block)?.get(index)?.as_ref()
    }

    /// Every join a point names, with the joins its edges name in turn, in
    /// a deterministic order: the parameters a consumer adds.
    pub(super) fn joins(&self) -> std::collections::BTreeSet<(BlockId, i64)> {
        let mut joins = std::collections::BTreeSet::new();
        let mut work: Vec<(BlockId, i64)> = self
            .points
            .values()
            .flatten()
            .flatten()
            .flat_map(|point| point.homes.iter())
            .filter_map(|&(slot, value)| match value {
                HomeValue::Joined(block) => Some((block, slot)),
                HomeValue::Value(_) => None,
            })
            .collect();
        while let Some((block, slot)) = work.pop() {
            if !joins.insert((block, slot)) {
                continue;
            }
            for edge in &self.join(block, slot).edges {
                if let HomeBinding::Joined(from) = edge.binding {
                    work.push((from, slot));
                }
            }
        }
        joins
    }

    /// The edges into `block` that carry home `slot`'s binding where a
    /// point names it [`HomeValue::Joined`].
    pub(super) fn join(&self, block: BlockId, slot: i64) -> &HomeJoin {
        usize::try_from(slot)
            .ok()
            .and_then(|slot| self.joins.get(&(block, slot)))
            .expect("a joined home names a join of the binding query")
    }

    /// Snapshot the homes in the function's SSA coordinates. A consumer proves how to recover each view in its caller.
    /// A refusal names why no observer point can be described.
    pub(super) fn analyze(func: &TirFunction) -> Result<Self, FrameStateRefusal> {
        use FrameStateRefusal as R;
        match func.execution_context {
            ExecutionContextPolicy::Local => {}
            ExecutionContextPolicy::Inherited => return Err(R::Inherited),
            ExecutionContextPolicy::None => return Err(R::EntryMarker),
        }
        if func.frame_locals_exposed() {
            return Err(R::FrameLocalsExposed);
        }
        if func.has_state_machine() {
            return Err(R::StateMachine);
        }
        if func.has_exception_handlers() {
            return Err(R::Handlers);
        }
        if func.is_codegen_partition() {
            return Err(R::CodegenPartition);
        }
        let shape = entry_shape(func).ok_or(R::EntryMarker)?;
        let mut carriers = None;
        for (&id, block) in &func.blocks {
            for (at, op) in block.ops.iter().enumerate() {
                if is_marker(op, OpKind::TraceEnterSlot) && (id != func.entry_block || at != 0) {
                    return Err(R::EntryMarker);
                }
                if op.origin == Some(OpKind::FrameHomeStore) {
                    let slot = frame_location_placement::home_slot(op).ok_or(R::HomeStore)?;
                    if slot >= shape.homes as usize
                        || op.opcode != OpCode::Copy
                        || op.operands.len() != 1
                        || op.results.len() != 1
                    {
                        return Err(R::HomeStore);
                    }
                    // Module inlining precedes the pass that records this
                    // proof. Query the same representation rule lazily.
                    if !op.has_proof(ProofKind::Nothrow)
                        && frame_home_placement::boxes_heap_int(
                            op,
                            carriers.get_or_insert_with(|| {
                                crate::representation_facts::analyze_representations(func)
                            }),
                        )
                    {
                        return Err(R::HeapIntHome);
                    }
                }
                let refusal = match op.origin {
                    Some(OpKind::FrameHomeLoad) => Some(R::HomeLoad),
                    Some(OpKind::FrameHomeClear) => Some(R::HomeClear),
                    Some(OpKind::FrameHomeTake) => Some(R::HomeTake),
                    Some(OpKind::FrameHomeCell) => Some(R::HomeCell),
                    Some(OpKind::FrameHomePrivateCell) => Some(R::HomePrivateCell),
                    Some(OpKind::FrameLocalsSet) => Some(R::LocalsSet),
                    Some(OpKind::FrameContextSet) => Some(R::ContextSet),
                    _ if frame_location_placement::direct_frame_runtime(op) => {
                        Some(R::FrameRuntime)
                    }
                    _ if spliced_frame::is_spliced_frame_call(op) => Some(R::NestedSplice),
                    _ => None,
                };
                if let Some(refusal) = refusal {
                    return Err(refusal);
                }
            }
        }
        let locations = frame_location_placement::reaching_locations(func);
        let labels = exception_label_to_block(func);
        let exact = crate::tir::type_refine::extract_exact_scalar_map(func);
        let bindings =
            HomeBindings::analyze(func, JoinPolicy::Materialize).ok_or(R::UnknownBinding)?;
        let initial = State {
            live: false,
            published: false,
            had_location: false,
        };
        let mut incoming = HashMap::default();
        incoming.insert(func.entry_block, initial);
        let mut queue = VecDeque::from([func.entry_block]);
        let mut points = HashMap::default();
        while let Some(id) = queue.pop_front() {
            let block = func.blocks.get(&id).ok_or(R::Liveness)?;
            let mut state = incoming[&id].clone();
            let mut row = Vec::with_capacity(block.ops.len());
            for (at, op) in block.ops.iter().enumerate() {
                let exit = is_marker(op, OpKind::TraceExit);
                let check = op.opcode == OpCode::CheckException;
                let location = op
                    .frame_location()
                    .filter(|_| check)
                    .or_else(|| locations.get(&(id, at)).copied());
                let frozen_exit = exit && state.published;
                let homes = bindings.before(id, at).and_then(bound_homes);
                let observer = exit
                    || check
                    || op.runtime == Some(RuntimeFn::ExceptionTracePrepend)
                    || spliced_frame::may_observe_frames(op, &exact);
                if state.live && !frozen_exit && observer && op.opcode != OpCode::FrameSetLocation {
                    if homes.is_none() {
                        if crate::tir::pass_manager::trace_func_enabled(&func.name) {
                            eprintln!(
                                "[sync-frame] {}: unknown binding at {id:?}[{at}] {:?}: {:?}",
                                func.name,
                                op.opcode,
                                bindings.before(id, at)
                            );
                        }
                        return Err(R::UnknownBinding);
                    }
                    if state.had_location && location.is_none() {
                        return Err(R::UnknownLocation);
                    }
                }
                row.push(state.live.then(|| FramePoint {
                    location,
                    homes: homes.unwrap_or_else(|| Rc::from([])),
                    published: state.published,
                }));
                if is_marker(op, OpKind::TraceEnterSlot) {
                    if state.live {
                        return Err(R::Liveness);
                    }
                    state.live = true;
                } else if exit {
                    if !state.live || !op.operands.is_empty() || !op.results.is_empty() {
                        return Err(R::Liveness);
                    }
                    state.live = false;
                    state.had_location = false;
                    state.published = false;
                } else if op.origin == Some(OpKind::FrameHomeStore) {
                    if !state.live {
                        return Err(R::Liveness);
                    }
                    state.published = false;
                } else if op.opcode == OpCode::FrameSetLocation {
                    if !state.live
                        || !matches!(op.attrs.get("value"), Some(AttrValue::Int(value)) if *value >= 0)
                    {
                        return Err(R::Liveness);
                    }
                    state.had_location = true;
                    state.published = false;
                } else if op.runtime == Some(RuntimeFn::ExceptionTracePrepend) {
                    // An explicit raise captured this activation at its own
                    // location: the exit the raise transports to retires an
                    // already published frame, as an Origin edge's does.
                    state.published = true;
                } else if check {
                    let target = exception_transfer_target(op, &labels).ok_or(R::Liveness)?;
                    op.exception_edge_kind().ok_or(R::Liveness)?;
                    let mut failure = state.clone();
                    failure.had_location |= op.frame_location().is_some();
                    // Every exceptional edge carries an exception that already
                    // holds this activation's entry: an Origin (CPython's error
                    // event) or a poll captures it here, and an Unwind (the
                    // exception_unwind event) forwards one an earlier Origin or
                    // explicit raise of this activation captured.
                    failure.published = true;
                    merge(target, failure, &mut incoming, &mut queue).ok_or(R::Liveness)?;
                    // An asynchronous handler may have materialized the
                    // check's own location on its normal continuation.
                    state.had_location |= op.is_async_work_poll() && op.frame_location().is_some();
                }
            }
            if state.live
                && (block.terminator.exits_activation()
                    || frame_elision::terminator_observer(&block.terminator, &exact).is_some())
            {
                return Err(R::LiveExit);
            }
            if matches!(block.terminator, Terminator::StateDispatch { .. }) {
                return Err(R::StateDispatch);
            }
            for target in terminator_successors(&block.terminator) {
                merge(target, state.clone(), &mut incoming, &mut queue).ok_or(R::Liveness)?;
            }
            points.insert(id, row);
        }
        Ok(Self {
            points,
            joins: bindings.joins,
        })
    }
}

fn is_marker(op: &TirOp, kind: OpKind) -> bool {
    op.opcode == OpCode::Copy && op.origin == Some(kind)
}

/// The entry state weakens monotonically. A back edge through an existing
/// store is refused when that store would replace a home it already owns.
fn merge(
    id: BlockId,
    state: State,
    incoming: &mut HashMap<BlockId, State>,
    queue: &mut VecDeque<BlockId>,
) -> Option<()> {
    if let Some(prior) = incoming.get_mut(&id) {
        if prior.live != state.live {
            return None;
        }
        let mut next = prior.clone();
        next.published &= state.published;
        next.had_location |= state.had_location;
        if next == *prior {
            return Some(());
        }
        *prior = next;
    } else {
        incoming.insert(id, state);
    }
    queue.push_back(id);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapper() -> TirFunction {
        let ir: crate::ir::FunctionIR = serde_json::from_value(serde_json::json!({
            "return_abi": "void", "name": "wrapper", "execution_context": "local",
            "params": ["p"], "param_types": ["Any"], "ops": [
                {"kind":"trace_enter_slot","s_value":"wrapper","value":1},
                {"kind":"check_exception","exception_edge":"origin","value":9},
                {"kind":"frame_home_store","value":0,"args":["p"],"out":"home"},
                {"kind":"frame_set_location","value":7},
                {"kind":"call","s_value":"inspect_caller","args":["home"],"out":"r"},
                {"kind":"check_exception","exception_edge":"origin","value":9},
                {"kind":"frame_set_location","value":4},
                {"kind":"trace_exit"},{"kind":"ret_void"},
                {"kind":"label","value":9},{"kind":"trace_exit"},{"kind":"ret_void"}
            ]
        }))
        .unwrap();
        crate::tir::lower_from_simple::lower_to_tir(&ir)
    }

    #[test]
    fn callback_and_ordinary_exit_see_their_own_locations_and_home() {
        let func = wrapper();
        let frame = SyncFrame::analyze(&func).expect("describable wrapper");
        let home = func
            .blocks
            .values()
            .flat_map(|b| &b.ops)
            .find(|op| op.origin == Some(OpKind::FrameHomeStore))
            .unwrap()
            .operands[0];
        let mut exits = Vec::new();
        let mut callbacks = 0;
        for block in func.blocks.values() {
            for (at, op) in block.ops.iter().enumerate() {
                if op.opcode == OpCode::Call {
                    let point = frame.point(block.id, at).unwrap();
                    assert_eq!(point.location, Some(7));
                    assert_eq!(&*point.homes, &[(0, HomeValue::Value(home))]);
                    callbacks += 1;
                } else if is_marker(op, OpKind::TraceExit) {
                    let point = frame.point(block.id, at).unwrap();
                    if !point.published {
                        assert_eq!(&*point.homes, &[(0, HomeValue::Value(home))]);
                        assert_eq!(point.location, Some(4));
                    }
                    exits.push(!point.published);
                }
            }
        }
        exits.sort_unstable();
        assert_eq!(callbacks, 1);
        assert_eq!(exits, [false, true]);
    }

    #[test]
    fn malformed_layout_or_writable_frame_refuses_before_mutation() {
        let mut func = wrapper();
        func.attrs.insert(
            crate::tir::function::FRAME_LOCALS_EXPOSED_ATTR.into(),
            AttrValue::Bool(true),
        );
        assert_eq!(
            SyncFrame::analyze(&func).err(),
            Some(FrameStateRefusal::FrameLocalsExposed)
        );
        func.attrs
            .remove(crate::tir::function::FRAME_LOCALS_EXPOSED_ATTR);
        // An entry whose shape has no homes leaves the store out of shape.
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops[0].attrs.insert("value".into(), AttrValue::Int(0));
        assert_eq!(
            SyncFrame::analyze(&func).err(),
            Some(FrameStateRefusal::HomeStore)
        );
    }

    #[test]
    fn a_home_stored_twice_names_its_latest_binding() {
        let ir: crate::ir::FunctionIR = serde_json::from_value(serde_json::json!({
            "return_abi": "void", "name": "rebind", "execution_context": "local",
            "params": ["p"], "param_types": ["Any"], "ops": [
                {"kind":"trace_enter_slot","s_value":"rebind","value":1},
                {"kind":"check_exception","exception_edge":"origin","value":9},
                {"kind":"frame_home_store","value":0,"args":["p"],"out":"first"},
                {"kind":"const","value":3,"out":"three"},
                {"kind":"frame_home_store","value":0,"args":["three"],"out":"second"},
                {"kind":"frame_set_location","value":7},
                {"kind":"call","s_value":"inspect_caller","args":["second"],"out":"r"},
                {"kind":"check_exception","exception_edge":"origin","value":9},
                {"kind":"frame_set_location","value":4},
                {"kind":"trace_exit"},{"kind":"ret_void"},
                {"kind":"label","value":9},{"kind":"trace_exit"},{"kind":"ret_void"}
            ]
        }))
        .unwrap();
        let func = crate::tir::lower_from_simple::lower_to_tir(&ir);
        let frame = SyncFrame::analyze(&func).expect("a rebound home is describable");
        let three = func
            .blocks
            .values()
            .flat_map(|b| &b.ops)
            .filter(|op| op.origin == Some(OpKind::FrameHomeStore))
            .nth(1)
            .unwrap()
            .operands[0];
        let call = func
            .blocks
            .values()
            .find_map(|block| {
                block
                    .ops
                    .iter()
                    .position(|op| op.opcode == OpCode::Call)
                    .map(|at| (block.id, at))
            })
            .unwrap();
        let point = frame.point(call.0, call.1).unwrap();
        assert_eq!(&*point.homes, &[(0, HomeValue::Value(three))]);
    }

    /// `raiser(p)`: an Unwind edge at location 7 and an explicit raise at
    /// location 8 both reach the exceptional exit, whose reaching location is
    /// therefore unknown.
    fn raiser() -> TirFunction {
        let prepend = RuntimeFn::ExceptionTracePrepend.symbol();
        let ir: crate::ir::FunctionIR = serde_json::from_value(serde_json::json!({
            "return_abi": "value", "name": "raiser", "execution_context": "local",
            "params": ["p"], "param_types": ["Any"], "ops": [
                {"kind":"trace_enter_slot","s_value":"raiser","value":1},
                {"kind":"check_exception","exception_edge":"origin","value":9},
                {"kind":"frame_home_store","value":0,"args":["p"],"out":"home"},
                {"kind":"frame_set_location","value":7},
                {"kind":"call","s_value":"step","args":["home"],"out":"r"},
                {"kind":"check_exception","exception_edge":"unwind","value":9},
                {"kind":"frame_set_location","value":8},
                {"kind":"call","s_value":prepend,"args":["home"],"out":"t"},
                {"kind":"raise","args":["home"]},
                {"kind":"label","value":9},{"kind":"trace_exit"},
                {"kind":"ret_void","unwind":true}
            ]
        }))
        .unwrap();
        let mut func = crate::tir::lower_from_simple::lower_to_tir(&ir);
        for op in func.blocks.values_mut().flat_map(|block| &mut block.ops) {
            if op.attrs.get("s_value") == Some(&AttrValue::Str(prepend.into())) {
                op.runtime = Some(RuntimeFn::ExceptionTracePrepend);
            }
        }
        func
    }

    #[test]
    fn an_exit_reached_only_by_captured_exceptions_needs_no_final_state() {
        // An Unwind edge forwards an exception this activation already
        // captured, and an explicit raise captures it at its own location, so
        // the exit retires a published frame: no location is reconstructed.
        let func = raiser();
        let frame = SyncFrame::analyze(&func).expect("every path into the exit is published");
        let exits: Vec<bool> = func
            .blocks
            .values()
            .flat_map(|block| {
                block
                    .ops
                    .iter()
                    .enumerate()
                    .map(move |(at, op)| (block.id, at, op))
            })
            .filter(|(_, _, op)| is_marker(op, OpKind::TraceExit))
            .map(|(block, at, _)| frame.point(block, at).unwrap().published)
            .collect();
        assert_eq!(exits, [true]);
    }
}
