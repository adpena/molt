//! Exception-region path-state traversal engine.
//!
//! The CFG walk that computes, for each op position, the set of exception
//! path-states reachable there — chronological region custody and the
//! pending-transfer flag — plus the `state_resume_stacks`
//! generator-resume fixpoint and the reachable `exception_pop` release search.
//! Consumed by [`super`]'s `compute_exception_region_facts`. See the
//! module-level docs on [`super`].

use crate::tir::passes::check_exception_elim::classify::RaiseFacts;
use molt_ir::deterministic_hash::HashMap;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::tir::blocks::{BlockId, Terminator, TirBlock};
use crate::tir::dominators;
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::opcode_canonical_kind_table;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::values::ValueId;

use super::{
    ExceptionOpPosition, ExceptionPopOwnerStates, ExceptionRegionDiagnostic,
    ExceptionRegionDiagnosticKind, ExceptionRegionToken,
};

pub(super) type AnonymousHandlerDestinations = BTreeMap<ExceptionOpPosition, BTreeSet<i64>>;

/// Inputs shared by all walks of one immutable TIR body. The scalar solve
/// and label index depend only on that body, including while resume stacks
/// and anonymous destinations are still settling.
pub(super) struct ExceptionPathInputs<'a> {
    pub(super) func: &'a TirFunction,
    label_to_block: BTreeMap<i64, BlockId>,
    pub(super) raise: RaiseFacts,
    /// The regions whose handler opens their level (`RegionLevel::Lazy`).
    lazy_labels: BTreeSet<i64>,
    /// The pushes that open a lazy region's level ([`lazy_regions`]).
    level_pushes: BTreeSet<ExceptionOpPosition>,
}

impl<'a> ExceptionPathInputs<'a> {
    pub(super) fn new(func: &'a TirFunction) -> Self {
        let label_to_block: BTreeMap<i64, BlockId> = dominators::exception_label_to_block(func)
            .into_iter()
            .collect();
        let (lazy_labels, level_pushes) = lazy_regions(func);
        Self {
            func,
            label_to_block,
            raise: RaiseFacts::of(func),
            lazy_labels,
            level_pushes,
        }
    }
}

/// The lazy regions (the frontend's zero-cost try: the protected body pays
/// no level) and the pushes that open their levels. The frontend declares a
/// lazy region on its `try_start` with typed metadata; nothing infers
/// it from the handler's shape, which the coroutine frame split prefixes
/// with slot releases. The region's level opens at the push right after its
/// `try_end L` (the handler's entry) or right before it (a local raise about
/// to enter the handler's continuation, `local_raise_transfer`).
fn lazy_regions(func: &TirFunction) -> (BTreeSet<i64>, BTreeSet<ExceptionOpPosition>) {
    let labels: BTreeSet<i64> = func
        .blocks()
        .flat_map(|block| &block.ops)
        .filter(|op| {
            op.opcode == OpCode::TryStart && op.exception_frame_metadata().lazy_handler_level
        })
        .filter_map(TirOp::exception_label)
        .collect();
    let ends_lazy = |op: &TirOp| {
        op.opcode == OpCode::TryEnd
            && op
                .exception_label()
                .is_some_and(|label| labels.contains(&label))
    };
    let mut pushes = BTreeSet::new();
    for (block, body) in func.block_entries() {
        for (op_index, pair) in body.ops.windows(2).enumerate() {
            if is_exception_push(&pair[0]) && ends_lazy(&pair[1]) {
                pushes.insert(ExceptionOpPosition { block, op_index });
            }
            if ends_lazy(&pair[0]) && is_exception_push(&pair[1]) {
                pushes.insert(ExceptionOpPosition {
                    block,
                    op_index: op_index + 1,
                });
            }
        }
    }
    (labels, pushes)
}

/// The labels of `func`'s lazy regions ([`lazy_regions`]): the one answer to
/// "does this region's handler open its level", for every pass that reads a
/// region's level (the path walk here, `local_raise_transfer::virtualize`).
pub fn lazy_region_labels(func: &TirFunction) -> BTreeSet<i64> {
    lazy_regions(func).0
}

pub(super) fn iter_ops(func: &TirFunction) -> impl Iterator<Item = (ExceptionOpPosition, &TirOp)> {
    let mut blocks: Vec<_> = func.block_entries().collect();
    blocks.sort_unstable_by_key(|(block, _)| block.0);
    blocks.into_iter().flat_map(|(block, tir_block)| {
        tir_block
            .ops
            .iter()
            .enumerate()
            .map(move |(op_index, op)| (ExceptionOpPosition { block, op_index }, op))
    })
}

pub(super) fn original_kind(op: &TirOp) -> Option<molt_ir::OpKind> {
    op.origin
}

pub(super) fn is_match_ref_source(kind: molt_ir::OpKind) -> bool {
    matches!(
        kind,
        molt_ir::OpKind::ExceptionLast
            | molt_ir::OpKind::ExceptionLastPending
            | molt_ir::OpKind::ExceptionActive
            | molt_ir::OpKind::ExceptionCurrent
            | molt_ir::OpKind::ExceptiongroupMatch
            | molt_ir::OpKind::ExceptiongroupCombine
    )
}

fn is_exception_push(op: &TirOp) -> bool {
    op.opcode == OpCode::Copy && matches!(original_kind(op), Some(molt_ir::OpKind::ExceptionPush))
}

fn is_exception_pop(op: &TirOp) -> bool {
    op.opcode == OpCode::Copy && matches!(original_kind(op), Some(molt_ir::OpKind::ExceptionPop))
}

fn op_clears_pending_exception(op: &TirOp) -> bool {
    op.opcode == OpCode::Copy && matches!(original_kind(op), Some(molt_ir::OpKind::ExceptionClear))
}

fn op_normal_fallthrough_reachable(state_before: &ExceptionPathState, op: &TirOp) -> bool {
    !(op.opcode == OpCode::CheckException && state_before.pending_must_transfer)
}

fn terminator_successor_state(
    label_to_block: &BTreeMap<i64, BlockId>,
    block_labels: &HashMap<u32, i64>,
    anonymous_destinations: &AnonymousHandlerDestinations,
    target: BlockId,
    state: &ExceptionPathState,
) -> ExceptionPathState {
    // A block owns at most one label, so resolve it directly. Every landing puts
    // a pending terminator edge on its exceptional path, so scanning all labels
    // here would grow with landings times labels.
    if state.pending_must_transfer
        && let Some(&label) = block_labels.get(&target.0)
        && label_to_block.get(&label) == Some(&target)
        && let Some(handler_state) = state.enter_handler(label, anonymous_destinations)
    {
        return handler_state;
    }
    state.clone()
}

fn op_exception_successor(
    label_to_block: &BTreeMap<i64, BlockId>,
    anonymous_destinations: &AnonymousHandlerDestinations,
    op: &TirOp,
    state: &ExceptionPathState,
) -> Option<(BlockId, ExceptionPathState)> {
    if !dominators::is_exception_transfer_edge(op.opcode) {
        return None;
    }
    let label = op.exception_label()?;
    let &target = label_to_block.get(&label)?;
    let mut successor = state
        .enter_handler(label, anonymous_destinations)
        .unwrap_or_else(|| {
            // A transfer can first enter an ownership landing block or leave the
            // function. Keep pending custody until a later branch actually reaches
            // the lexical handler; the physical edge need not name that handler.
            let mut pending = state.clone();
            pending.pending_must_transfer = true;
            pending
        });
    successor.pending_source = PendingSource::Unwind;
    Some((target, successor))
}

type ConstIntValues = BTreeMap<ValueId, i64>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum ExceptionRegionPhase {
    Active,
    Handler,
    NormalClosure,
}

/// Whether a region's handler level is on the runtime stack. A `try` the
/// frontend lowers with a lazy level (HF-561, zero-cost try) opens it only at
/// its handler's `exception_push`; its normal closure leaves nothing to pop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum RegionLevel {
    /// An `exception_push` opened the level with the region.
    #[default]
    Pushed,
    /// No level yet: the handler pushes it on entry.
    Lazy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct ExceptionRegionCustody {
    pub(super) token: ExceptionRegionToken,
    pub(super) phase: ExceptionRegionPhase,
    pub(super) level: RegionLevel,
}

/// Compile-time provenance of a possibly pending transfer, never runtime state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum PendingSource {
    #[default]
    Clear,
    Origin,
    Unwind,
    Mixed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct ExceptionPathState {
    // Phase changes never reorder custody: a nested active/closed region must
    // pop before its enclosing handler, just like a nested handler does.
    pub(super) regions: Vec<ExceptionRegionCustody>,
    pub(super) pending_must_transfer: bool,
    pub(super) pending_source: PendingSource,
}

impl ExceptionPathState {
    fn contains_region(&self, token: ExceptionRegionToken) -> bool {
        self.regions.iter().any(|region| region.token == token)
    }

    fn lexical_handler(&self) -> Option<ExceptionRegionToken> {
        self.regions
            .iter()
            .rev()
            .find(|region| region.phase == ExceptionRegionPhase::Active)
            .map(|region| region.token)
    }

    pub(super) fn handler_owner(&self) -> Option<ExceptionRegionToken> {
        self.regions
            .iter()
            .rev()
            .find(|region| region.phase == ExceptionRegionPhase::Handler)
            .map(|region| region.token)
    }

    pub(super) fn has_observer_custody(&self) -> bool {
        self.regions
            .iter()
            .any(|region| region.phase != ExceptionRegionPhase::Active)
    }

    fn enter_handler(
        &self,
        label: i64,
        anonymous_destinations: &AnonymousHandlerDestinations,
    ) -> Option<Self> {
        let mut next = self.clone();
        let index = next.regions.iter().rposition(|region| {
            region.phase == ExceptionRegionPhase::Active
                && match &region.token {
                    ExceptionRegionToken::Labeled(candidate) => *candidate == label,
                    ExceptionRegionToken::Anonymous(owner) => anonymous_destinations
                        .get(owner)
                        .is_some_and(|destinations| {
                            destinations.len() == 1 && destinations.contains(&label)
                        }),
                }
        })?;
        // Transfer unwinds every younger region, regardless of its phase.
        next.regions.truncate(index + 1);
        next.regions[index].phase = ExceptionRegionPhase::Handler;
        next.pending_must_transfer = false;
        Some(next)
    }

    fn after_op(
        self,
        position: ExceptionOpPosition,
        op: &TirOp,
        inputs: &ExceptionPathInputs<'_>,
    ) -> Self {
        let raise = &inputs.raise;
        let reads_handler =
            op.origin == Some(molt_ir::OpKind::ExceptionLast) && self.handler_owner().is_some();
        let mut next = self;
        let level_push = is_exception_push(op) && inputs.level_pushes.contains(&position);
        if !level_push {
            // A lazy region closed without its level owns nothing. Its
            // closure lasts one operation: a handler prologue reached by a
            // normal edge (the explicit exceptional exit of a terminated
            // body) opens the level right after its `try_end L`.
            next.regions.retain(|region| {
                !(region.phase == ExceptionRegionPhase::NormalClosure
                    && region.level == RegionLevel::Lazy)
            });
        }
        if op.opcode == OpCode::CheckException {
            next.pending_source = PendingSource::Clear;
            return next;
        }
        if op.origin == Some(molt_ir::OpKind::ExceptionSetLast) {
            next.pending_source = PendingSource::Unwind;
            return next;
        }
        if reads_handler {
            next.pending_source = PendingSource::Clear;
        }
        if level_push {
            // A handler entering its lazy region, or a local raise about to
            // close it and enter the handler's continuation, opens its level.
            if let Some(region) = next
                .regions
                .iter_mut()
                .rev()
                .find(|region| region.level == RegionLevel::Lazy)
            {
                region.level = RegionLevel::Pushed;
            }
            return next;
        }
        if is_exception_push(op) {
            // A push that opens a region's level precedes its `TryStart`.
            return next;
        }
        if op.opcode == OpCode::TryStart {
            let token = op
                .exception_label()
                .map(ExceptionRegionToken::Labeled)
                .unwrap_or(ExceptionRegionToken::Anonymous(position));
            let level = match token {
                ExceptionRegionToken::Labeled(label) if inputs.lazy_labels.contains(&label) => {
                    RegionLevel::Lazy
                }
                _ => RegionLevel::Pushed,
            };
            if !next.contains_region(token) {
                next.regions.push(ExceptionRegionCustody {
                    token,
                    phase: ExceptionRegionPhase::Active,
                    level,
                });
            }
            return next;
        }
        if op.opcode == OpCode::TryEnd {
            let token = op
                .exception_label()
                .map(ExceptionRegionToken::Labeled)
                .or_else(|| {
                    next.regions
                        .iter()
                        .rev()
                        .find(|region| matches!(region.token, ExceptionRegionToken::Anonymous(_)))
                        .map(|region| region.token)
                });
            if let Some(token) = token
                && let Some(index) = next
                    .regions
                    .iter()
                    .rposition(|region| region.token == token)
                && next.regions[index].phase == ExceptionRegionPhase::Active
            {
                // Closing lexical scopes does not pop runtime custody.
                // Keep their chronological order until exception_pop. An end
                // marker for an entered handler or an already-popped region
                // must not manufacture another runtime owner. A lazy region
                // that never opened its level owns nothing once closed (see
                // the top of this function).
                for region in &mut next.regions[index..] {
                    if region.phase == ExceptionRegionPhase::Active {
                        region.phase = ExceptionRegionPhase::NormalClosure;
                    }
                }
            }
            return next;
        }
        if is_exception_pop(op) {
            // `exception_pop` is the runtime unwind paired with the
            // frontend's `exception_push`, in chronological LIFO order on
            // active, exceptional and normal cleanup paths alike.
            // Non-local normal control flow (continue,
            // break, and return) cannot execute the lexically following
            // `TryEnd`, so its explicit pop must close the active frame here.
            // Keeping that frame alive leaks handler custody around a loop and
            // makes later, statically depth-zero boundaries appear reachable
            // under every handler visited by previous iterations.
            next.regions.pop();
            return next;
        }
        if op.opcode == OpCode::Raise {
            next.pending_must_transfer = true;
            next.pending_source = PendingSource::Unwind;
            return next;
        }
        if op_clears_pending_exception(op) {
            next.pending_must_transfer = false;
            next.pending_source = PendingSource::Clear;
        } else if op.exception_source_kind()
            == Some(crate::tir::op_kinds_generated::ExceptionEdgeKind::Unwind)
        {
            // Static compiler transport preserves source-event provenance.
        } else if (op.origin == Some(molt_ir::OpKind::TraceEnterSlot)
            || !op
                .origin
                .is_some_and(crate::tir::op_kinds_generated::kind_defers_source_exception_check))
            && raise.op_may_raise(op)
        {
            next.pending_source = match next.pending_source {
                PendingSource::Clear | PendingSource::Origin => PendingSource::Origin,
                PendingSource::Unwind | PendingSource::Mixed => PendingSource::Mixed,
            };
        }
        next
    }
}

fn current_pop_owner(state: &ExceptionPathState) -> Option<ExceptionRegionToken> {
    state.regions.last().map(|region| region.token)
}

pub(super) fn match_ref_release_owner(
    source_kind: molt_ir::OpKind,
    state: &ExceptionPathState,
    owning_tokens: &BTreeSet<ExceptionRegionToken>,
) -> Option<ExceptionRegionToken> {
    // Observing an enclosing handled exception does not transfer its ownership
    // to a younger active region. Conversely, a joined finally observer belongs
    // to the younger closed region when another path entered that handler.
    state
        .regions
        .iter()
        .rev()
        .find_map(|region| match region.phase {
            ExceptionRegionPhase::Handler => Some(region.token),
            ExceptionRegionPhase::NormalClosure
                if matches!(
                    source_kind,
                    molt_ir::OpKind::ExceptionLast | molt_ir::OpKind::ExceptionLastPending
                ) && owning_tokens.contains(&region.token) =>
            {
                Some(region.token)
            }
            _ => None,
        })
}

// Closed-world resume custody: only reachable save sites populate this map.
// An absent state is unwitnessed; a present empty region stack is a genuine
// depth-zero save and must remain reachable.
pub(super) type StateResumeStacks = BTreeMap<i64, BTreeSet<ExceptionPathState>>;

fn collect_const_int_values(func: &TirFunction) -> ConstIntValues {
    let mut values = ConstIntValues::new();
    for (_, op) in iter_ops(func) {
        if op.opcode != OpCode::ConstInt {
            continue;
        }
        let (Some(&result), Some(value)) = (op.results.first(), op.payload.int_value()) else {
            continue;
        };
        values.insert(result, value);
    }
    values
}

fn state_id(op: &TirOp, const_int_values: &ConstIntValues) -> Result<Option<i64>, &'static str> {
    let saved_state = || {
        op.resume_state()
            .map(Some)
            .ok_or("missing typed saved state")
    };
    if op.opcode == OpCode::StateSet {
        return saved_state();
    }

    let Some(kind) = opcode_canonical_kind_table(op.opcode) else {
        return Ok(None);
    };
    if !kind.is_suspend() {
        return Ok(None);
    }
    // Membership is generated, as in CFG construction. The saved-state shape
    // is a typed immediate for pure yield and the last operand's direct
    // integer constant for repoll; the repoll immediate is its ready state.
    if kind.is_repoll() {
        op.operands
            .last()
            .and_then(|pending| const_int_values.get(pending))
            .copied()
            .map(Some)
            .ok_or("pending-state operand is not a statically known integer constant")
    } else {
        saved_state()
    }
}

fn terminator_successors_with_state(
    block: &TirBlock,
    label_to_block: &BTreeMap<i64, BlockId>,
    block_labels: &HashMap<u32, i64>,
    anonymous_destinations: &AnonymousHandlerDestinations,
    state: &ExceptionPathState,
    state_resume_stacks: &StateResumeStacks,
) -> Vec<(BlockId, ExceptionPathState)> {
    let successor_state = |target: BlockId, state: &ExceptionPathState| {
        terminator_successor_state(
            label_to_block,
            block_labels,
            anonymous_destinations,
            target,
            state,
        )
    };
    match &block.terminator {
        Terminator::Branch { target, .. } => vec![(*target, successor_state(*target, state))],
        Terminator::CondBranch {
            then_block,
            else_block,
            ..
        } => {
            let mut clear = state.clone();
            if block.current_exception_branch().is_some() {
                clear.pending_source = PendingSource::Clear;
            }
            vec![
                (*then_block, successor_state(*then_block, state)),
                (*else_block, successor_state(*else_block, &clear)),
            ]
        }
        Terminator::Switch { cases, default, .. } => {
            let mut successors = Vec::with_capacity(cases.len() + 1);
            successors.extend(
                cases
                    .iter()
                    .map(|(_, target, _)| (*target, successor_state(*target, state))),
            );
            successors.push((*default, successor_state(*default, state)));
            successors
        }
        Terminator::StateDispatch { cases, default, .. } => {
            let mut successors = Vec::with_capacity(cases.len() + 1);
            successors.push((*default, successor_state(*default, state)));
            for (state, target, _) in cases {
                // CFG cases are a syntactic superset. No reachable save means
                // no resume edge, not custody inherited from the dispatcher.
                if let Some(stacks) = state_resume_stacks.get(state) {
                    successors.extend(
                        stacks
                            .iter()
                            .map(|resume_stack| (*target, successor_state(*target, resume_stack))),
                    );
                }
            }
            successors
        }
        Terminator::Return { .. } | Terminator::Unwind | Terminator::Unreachable => Vec::new(),
    }
}

fn collect_state_resume_stacks_once(
    inputs: &ExceptionPathInputs<'_>,
    anonymous_destinations: &AnonymousHandlerDestinations,
    state_resume_stacks: &StateResumeStacks,
    const_int_values: &ConstIntValues,
) -> Result<StateResumeStacks, Vec<ExceptionRegionDiagnostic>> {
    let mut observed = StateResumeStacks::new();
    let mut diagnostics = BTreeMap::new();
    walk_boundaries(
        inputs,
        state_resume_stacks,
        anonymous_destinations,
        Query::Custody,
        |pos, op, state, _, _| {
            let Some(op) = op else { return Walk::Continue };
            match state_id(op, const_int_values) {
                Ok(Some(resume_state)) => {
                    // Suspension saves region custody, never a pending event: a
                    // resumed activation starts with nothing pending, and a thrown
                    // value enters as its own Origin at the resume point.
                    let mut saved = state.clone();
                    saved.pending_source = PendingSource::Clear;
                    observed.entry(resume_state).or_default().insert(saved);
                }
                Ok(None) => {}
                Err(reason) => {
                    diagnostics
                        .entry(pos)
                        .or_insert_with(|| ExceptionRegionDiagnostic {
                            kind: ExceptionRegionDiagnosticKind::UnresolvedResumeState,
                            value: None,
                            position: pos,
                            message: format!(
                                "reachable {:?} has an unresolved saved resume state: {reason}",
                                op.opcode
                            ),
                        });
                }
            }
            Walk::Continue
        },
    );
    if diagnostics.is_empty() {
        Ok(observed)
    } else {
        Err(diagnostics.into_values().collect())
    }
}

pub(super) fn compute_state_resume_stacks(
    inputs: &ExceptionPathInputs<'_>,
    anonymous_destinations: &AnonymousHandlerDestinations,
) -> Result<StateResumeStacks, Vec<ExceptionRegionDiagnostic>> {
    // A non-suspending body has no resume custody to compute. A
    // malformed save still enters the reachability walk for its diagnostic.
    let empty_constants = ConstIntValues::new();
    if !inputs
        .func
        .blocks()
        .flat_map(|block| &block.ops)
        .any(|op| state_id(op, &empty_constants) != Ok(None))
    {
        return Ok(StateResumeStacks::new());
    }
    let const_int_values = collect_const_int_values(inputs.func);
    let mut stacks = StateResumeStacks::new();
    loop {
        let observed = collect_state_resume_stacks_once(
            inputs,
            anonymous_destinations,
            &stacks,
            &const_int_values,
        )?;
        let mut changed = false;
        for (state, observed_stacks) in observed {
            let state_stacks = stacks.entry(state).or_default();
            for stack in observed_stacks {
                changed |= state_stacks.insert(stack);
            }
        }
        if !changed {
            return Ok(stacks);
        }
    }
}

pub(super) fn reachable_region_pops(
    inputs: &ExceptionPathInputs<'_>,
    state_resume_stacks: &StateResumeStacks,
    anonymous_destinations: &AnonymousHandlerDestinations,
    producer: ExceptionOpPosition,
    owner: ExceptionRegionToken,
    producer_states: &[ExceptionPathState],
) -> BTreeMap<ExceptionOpPosition, BTreeSet<BlockId>> {
    let mut candidates = BTreeMap::<_, BTreeSet<_>>::new();
    walk_boundaries(
        inputs,
        state_resume_stacks,
        anonymous_destinations,
        Query::Releases {
            producer,
            producer_states,
        },
        |pos, op, state, _, pred| {
            // A later iteration can reuse this token, not this owner's lifetime.
            if !state.contains_region(owner) {
                return Walk::StopPath;
            }
            if op.is_some_and(is_exception_pop) && current_pop_owner(state) == Some(owner) {
                candidates.entry(pos).or_default().extend(pred);
                return Walk::StopPath;
            }
            Walk::Continue
        },
    );
    candidates
}

pub(super) fn path_states_before(
    inputs: &ExceptionPathInputs<'_>,
    state_resume_stacks: &StateResumeStacks,
    anonymous_destinations: &AnonymousHandlerDestinations,
    target: ExceptionOpPosition,
) -> BTreeSet<ExceptionPathState> {
    let mut states = BTreeSet::new();
    walk_boundaries(
        inputs,
        state_resume_stacks,
        anonymous_destinations,
        Query::Custody,
        |pos, _, state, _, _| {
            if pos == target {
                states.insert(state.clone());
                Walk::StopPath
            } else {
                Walk::Continue
            }
        },
    );
    states
}

/// Every physical edge carries lexical ownership. Only paths with a possible
/// pending producer at each exceptional transfer carry event provenance too.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    Custody,
    CustodyAndEvents,
}

/// Preserve predecessor identity only where the answer observes it.
/// Releases count terminator arrivals. Owner queries also distinguish
/// exceptional arrivals into the target block.
#[derive(Clone, Copy)]
enum Query<'a> {
    Custody,
    Boundaries,
    OwnerAt(BlockId),
    Releases {
        producer: ExceptionOpPosition,
        producer_states: &'a [ExceptionPathState],
    },
}

enum Walk {
    Continue,
    StopPath,
}

/// All transfers enter at offset zero. Within a block only fallthrough can
/// reach the next op, so move the region stack down the block and memoize
/// only entries. A later event-bearing visit upgrades a custody-only visit.
fn walk_boundaries(
    inputs: &ExceptionPathInputs<'_>,
    state_resume_stacks: &StateResumeStacks,
    anonymous_destinations: &AnonymousHandlerDestinations,
    query: Query<'_>,
    mut visit: impl FnMut(
        ExceptionOpPosition,
        Option<&TirOp>,
        &ExceptionPathState,
        Reach,
        Option<BlockId>,
    ) -> Walk,
) {
    use std::collections::hash_map::Entry;
    let func = inputs.func;
    let labels = &inputs.label_to_block;
    let mut queue = VecDeque::new();
    if let Query::Releases {
        producer,
        producer_states,
    } = query
    {
        let start = ExceptionOpPosition {
            block: producer.block,
            op_index: producer.op_index.saturating_add(1),
        };
        queue.extend(
            producer_states
                .iter()
                .cloned()
                .map(|state| (start, state, Reach::Custody, None)),
        );
    } else {
        let start = ExceptionOpPosition {
            block: func.entry_block,
            op_index: 0,
        };
        let reach = if matches!(query, Query::Boundaries) {
            Reach::CustodyAndEvents
        } else {
            Reach::Custody
        };
        queue.push_back((start, ExceptionPathState::default(), reach, None));
    }
    let mut seen = HashMap::default();
    'path: while let Some((start, mut state, reach, pred)) = queue.pop_front() {
        let block = start.block;
        match seen.entry((start, state.clone(), pred)) {
            Entry::Vacant(slot) => {
                slot.insert(reach);
            }
            Entry::Occupied(mut slot)
                if *slot.get() == Reach::Custody && reach == Reach::CustodyAndEvents =>
            {
                slot.insert(reach);
            }
            Entry::Occupied(_) => continue,
        }
        let Some(body) = func.get_block(block) else {
            continue;
        };
        for (op_index, op) in body.ops.iter().enumerate().skip(start.op_index) {
            let pos = ExceptionOpPosition { block, op_index };
            if matches!(visit(pos, Some(op), &state, reach, pred), Walk::StopPath) {
                continue 'path;
            }
            let fallthrough = op_normal_fallthrough_reachable(&state, op);
            let pending = state.pending_source;
            state = state.after_op(pos, op, inputs);
            if let Some((succ, next)) =
                op_exception_successor(labels, anonymous_destinations, op, &state)
            {
                let edge = if pending == PendingSource::Clear && !op.is_async_work_poll() {
                    Reach::Custody
                } else {
                    reach
                };
                let from =
                    matches!(query, Query::OwnerAt(target) if succ == target).then_some(block);
                queue.push_back((
                    ExceptionOpPosition {
                        block: succ,
                        op_index: 0,
                    },
                    next,
                    edge,
                    from,
                ));
            }
            if !fallthrough {
                continue 'path;
            }
        }
        let exit = ExceptionOpPosition {
            block,
            op_index: body.ops.len(),
        };
        if matches!(visit(exit, None, &state, reach, pred), Walk::StopPath) {
            continue;
        }
        for (succ, next) in terminator_successors_with_state(
            body,
            labels,
            &func.label_id_map,
            anonymous_destinations,
            &state,
            state_resume_stacks,
        ) {
            let from = match query {
                Query::Releases { .. } => Some(block),
                Query::OwnerAt(target) if target == succ => Some(block),
                _ => None,
            };
            queue.push_back((
                ExceptionOpPosition {
                    block: succ,
                    op_index: 0,
                },
                next,
                reach,
                from,
            ));
        }
    }
}

#[derive(Default)]
pub(super) struct Boundaries {
    pub(super) handlers: BTreeMap<ExceptionOpPosition, BTreeSet<Option<ExceptionRegionToken>>>,
    pub(super) events: BTreeMap<ExceptionOpPosition, BTreeSet<PendingSource>>,
}

pub(super) fn boundaries(
    inputs: &ExceptionPathInputs<'_>,
    state_resume_stacks: &StateResumeStacks,
    anonymous_destinations: &AnonymousHandlerDestinations,
) -> Boundaries {
    let mut facts = Boundaries::default();
    walk_boundaries(
        inputs,
        state_resume_stacks,
        anonymous_destinations,
        Query::Boundaries,
        |pos, op, state, reach, _| {
            facts
                .handlers
                .entry(pos)
                .or_default()
                .insert(state.lexical_handler());
            if reach == Reach::CustodyAndEvents
                && op.is_some_and(|op| op.opcode == OpCode::CheckException)
            {
                facts
                    .events
                    .entry(pos)
                    .or_default()
                    .insert(state.pending_source);
            }
            Walk::Continue
        },
    );
    facts
}

pub fn exception_pop_owner_states(
    func: &TirFunction,
    target: ExceptionOpPosition,
) -> Result<ExceptionPopOwnerStates, Vec<ExceptionRegionDiagnostic>> {
    let inputs = ExceptionPathInputs::new(func);
    let (state_resume_stacks, _, anonymous_destinations) =
        super::exception_region_path_authority(&inputs)?;
    let mut owners = ExceptionPopOwnerStates::default();
    walk_boundaries(
        &inputs,
        &state_resume_stacks,
        &anonymous_destinations,
        Query::OwnerAt(target.block),
        |pos, _, state, _, pred| {
            if pos != target {
                return Walk::Continue;
            }
            let owner = current_pop_owner(state);
            owners.all.insert(owner);
            if let Some(pred) = pred {
                owners
                    .by_terminator_pred
                    .entry(pred)
                    .or_default()
                    .insert(owner);
            }
            Walk::StopPath
        },
    );
    Ok(owners)
}
