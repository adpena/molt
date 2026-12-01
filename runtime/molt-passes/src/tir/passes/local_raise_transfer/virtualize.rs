//! A caught local raise whose exception nobody observes allocates nothing
//! (HF-561, call_anatomy.md stage 5, "Virtual local exceptions").
//!
//! `local_raise_transfer` already turns `raise T(a)` caught in the same
//! function into a branch to the handler continuation `H2(args, x)`. The
//! exception still exists as a heap object: the raise allocates it, records a
//! traceback entry and chains `__context__`; `H2` publishes it as the handled
//! exception, matches its class at run time and brackets the clause body with
//! a handled-state level. When no code in the handler can observe any of that,
//! the work is invisible. HotSpot C2 and Graal compile such a throw to a jump,
//! and partial escape analysis (Stadler et al., CGO 2014) removes the object,
//! materializing it only on the edge where it escapes.
//!
//! This late-TIR pass (after fast-path expansion, before drop insertion) does
//! the same ahead of time. An admitted site branches to a clone of `H2`'s
//! dominator subtree that receives the constructor operand `a` instead of the
//! exception. In the clone the exception is virtual: `(T, a)` and the raise's
//! location. Its readers answer from `a` by CPython's rules:
//!
//! - the clause match folds through the generated builtin hierarchy;
//! - `str(e)` of a class whose str slot is `BaseException_str` is `str(a)`
//!   (one argument) or `''` (none), and the fused `int(str(e))` is
//!   `int(str(a))`, whose inline-int arm yields `a` (fast-path expansion's
//!   round-trip rule);
//! - truth is True (no builtin exception defines `__bool__` or `__len__`), and
//!   a tag test (`IsInlineInt`, `IsBoolWord`, `IsFloatWord`) is False.
//!
//! The handled-state publication, the clause body's bracket level and the
//! home store of `e` are deferred. Any other reader, any operation that can
//! raise or run Python, and any escape is an observer. Before an observer the
//! clone materializes the exception exactly as the raise would have (allocate,
//! traceback entry at the raise's location, `__context__` chain) and branches
//! to the original `H2`, which then runs the handler from its start with the
//! real object. That restart is sound because every operation the clone ran
//! before the observer is replayable: free of effects, or an idempotent frame
//! home or location store. A site whose observer follows a non-replayable
//! operation is refused, and keeps today's code exactly.
//!
//! The clone has no exceptional edges: every operation it keeps is nothrow,
//! so its checks are dead and go, and the bracket level it never pushes needs
//! no pop. Every exit edge leaves with the handled stack as the original
//! leaves it: the bracket closed and the try's level cleared or popped.

use std::collections::BTreeSet;

use super::builtin_kinds_generated::{
    is_builtin_subclass, is_static_base_layout_builtin, renders_single_arg_as_str,
};
use super::*;
use crate::tir::dominators::{
    CfgEdgePolicy, build_dom_children, build_pred_map_with, compute_dominator_tree_with,
};
use crate::tir::op_kinds_generated::ProofKind;
use crate::tir::op_kinds_generated::{
    SimpleIrRuntimeRequirements, opcode_is_exception_handler_region_table,
    opcode_is_immediate_tag_test_table, simpleir_runtime_requirements_table,
};
use crate::tir::passes::fast_path_expansion::rendered_int_operand;
use crate::tir::passes::value_identity::copy_value_source;

/// Operations one clone may copy (design review, 2026-11-28).
const CLONE_OP_BUDGET: usize = 512;
/// Operations all clones of one function may copy.
const FUNCTION_CLONE_BUDGET: usize = 4096;

/// The compile-time identity of a virtual exception.
#[derive(Clone)]
struct VirtualException {
    /// The `BuiltinExc` code of an exact static base-layout class.
    code: i64,
    /// The constructor's positional argument; `None` for `T()`.
    operand: Option<ValueId>,
    /// The constructor, kept to materialize the exception on a cold edge.
    constructor: TirOp,
    /// The raise's traceback prepend and context chain, in order.
    trace: TirOp,
    chain: TirOp,
    /// The raise's location id, stored before the traceback prepend.
    origin: TirOp,
}

/// One admitted local raise.
struct VirtualSite {
    /// The block that runs the constructor; it now ends with the transfer.
    raise_block: BlockId,
    /// Index of the constructor in `raise_block`; its check follows it.
    constructor_index: usize,
    /// The region the try body closes before the transfer.
    try_end: TirOp,
    /// The push that opens the try's level on the transfer, when the handler
    /// owns it (the frontend's zero-cost try): the clone defers it.
    opens_level: Option<TirOp>,
    /// The handler continuation `H2` and the arguments the transfer passes
    /// before the exception.
    continuation: BlockId,
    handler_args: Vec<ValueId>,
    exception: VirtualException,
}

/// What the clone does with one operation of `H2`'s subtree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OpRole {
    /// Copy it unchanged.
    Keep,
    /// Drop it: deferred state, a dead check or a lexical marker.
    Delete,
    /// Its result is the virtual exception again.
    Alias,
    /// Its result is this constant bool.
    FoldBool(bool),
    /// `str(e)`: `str(a)`, or `''` for a class built with no argument.
    RenderStr,
    /// The fused `int(str(e))`: `int(str(a))` through the round-trip arm.
    RenderedInt,
    /// A raw int boxed: inline in the window, else restart (a heap int is
    /// the only boxing that can fail).
    GuardedBox,
    /// Materialize and restart `H2` here.
    Observer,
    /// The try's deferred level is popped here in the source: the clone,
    /// which never opened it, only closes the region.
    CloseRegion,
}

/// Whether the try's handler level exists in the clone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TryLevel {
    /// The protected body pushed it: it exists at `H2`'s entry.
    Open,
    /// The transfer would have pushed it (the handler owns it); the clone
    /// defers it with the handled state it would hold.
    Deferred,
}

/// The clause body's bracket level in the source, which the clone never
/// opens: no operation it keeps can raise into it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Bracket {
    /// No clause bracket is open.
    Closed,
    /// A push opened it; its region markers and its pop go.
    Pushed,
    /// Its lazy region's start opened it (zero-cost: the clause body pays no
    /// level); its region end closes it.
    Lazy,
}

/// The facts that must agree wherever two paths of the clone join.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct EntryFacts {
    /// The try's handler level.
    try_level: TryLevel,
    /// The clause body's bracket in the source.
    bracket: Bracket,
    /// The label of the bracket's try region, once its first marker is seen.
    bracket_label: Option<i64>,
    /// The try's handled level holds None in the source too.
    cleared: bool,
    /// The try's handled level is popped.
    popped: bool,
    /// Every operation run since `H2` replays without a visible effect.
    replayable: bool,
    /// Live-in values (bit = index in `Tracked`) a tag test on this path
    /// proved immediate: releasing one can run no finalizer.
    immediate: u64,
}

impl EntryFacts {
    /// An exit leaves the handled stack as the source leaves it: the clause
    /// bracket closed, and the try's level holding None or gone.
    fn leaves_cleanly(self) -> bool {
        // A deferred level the source still holds has no clone to clear.
        self.bracket == Bracket::Closed
            && (self.popped || (self.cleared && self.try_level == TryLevel::Open))
    }
}

/// The plan for one site: per-block entry facts and per-operation roles of
/// the source subtree, before anything is cloned.
struct Plan {
    blocks: Vec<BlockId>,
    roles: HashMap<BlockId, Vec<OpRole>>,
    /// Blocks the clone reaches; the rest of the subtree is dead in it.
    live: HashSet<BlockId>,
    /// Results the clone folds to a constant bool, for branch folding.
    constants: HashMap<ValueId, bool>,
    /// Values that stand for the exception: it, its aliases and the block
    /// parameters that receive them. The clone never reads them.
    virtuals: HashSet<ValueId>,
}

pub(super) fn run(func: &mut TirFunction, stats: &mut PassStats) {
    // A suspension inside a handler carries the handled state across resumes
    // (per-resume exception state); a restartable clone cannot model it, so
    // generators and coroutines keep their eager handlers.
    if !func.has_exception_handlers() || func.has_state_machine() {
        return;
    }
    let mut budget = FUNCTION_CLONE_BUDGET;
    let mut changed = false;
    // Admission reads only blocks each raise owns alone, so one scan finds
    // every site; planning recomputes dominance after each rewrite.
    for site in admitted_sites(func) {
        if budget == 0 {
            break;
        }
        let plan = match plan_site(func, &site, budget) {
            Ok(plan) => plan,
            Err(refusal) => {
                if crate::tir::pass_manager::trace_func_enabled(&func.name) {
                    eprintln!(
                        "[TIR] local_raise_virtualize: {} keeps the raise in {:?}: {refusal:?}",
                        func.name, site.raise_block
                    );
                }
                continue;
            }
        };
        let cost: usize = plan
            .live
            .iter()
            .map(|block| func.blocks[block].ops.len() + 1)
            .sum();
        budget = budget.saturating_sub(cost);
        apply(func, &site, &plan, stats);
        changed = true;
    }
    if changed {
        crate::tir::passes::dce::run(func);
    }
}

fn is_origin(op: &TirOp, kind: OpKind) -> bool {
    op.opcode == OpCode::Copy && op.origin == Some(kind)
}

fn is_runtime_call(op: &TirOp, runtime: RuntimeFn) -> bool {
    op.opcode == OpCode::Call && op.runtime == Some(runtime) && op.callee.is_none()
}

/// The single definition of every value (block argument or op result).
enum Def {
    Arg(BlockId),
    Op(BlockId, usize),
}

fn definitions(func: &TirFunction) -> HashMap<ValueId, Def> {
    let mut defs = HashMap::default();
    for block in func.blocks.values() {
        for arg in &block.args {
            defs.insert(arg.id, Def::Arg(block.id));
        }
        for (index, op) in block.ops.iter().enumerate() {
            for &result in &op.results {
                defs.insert(result, Def::Op(block.id, index));
            }
        }
    }
    defs
}

/// The exception a local transfer passes: the constructor result `c`, seen
/// through the raise preparation's fast arm (`binding_alias c`) and its
/// generic arm (`prepare_raise(c, cause)`), which `prepare.rs` joins.
fn constructed_source(
    func: &TirFunction,
    defs: &HashMap<ValueId, Def>,
    preds: &HashMap<BlockId, Vec<BlockId>>,
    value: ValueId,
) -> Option<(BlockId, usize)> {
    let through = |value: ValueId| -> Option<ValueId> {
        let Def::Op(block, index) = defs.get(&value)? else {
            return None;
        };
        let op = &func.blocks[block].ops[*index];
        if is_origin(op, OpKind::BindingAlias) {
            return op.operands.first().copied();
        }
        // Only an omitted cause (`raise X`, the `missing` sentinel) keeps the
        // exception's identity; `raise X from Y` stays eager.
        if is_runtime_call(op, RuntimeFn::ExceptionPrepareRaise) {
            let [exception, cause] = op.operands[..] else {
                return None;
            };
            let omitted = matches!(
                defs.get(&cause),
                Some(Def::Op(block, index))
                    if is_origin(&func.blocks[block].ops[*index], OpKind::Missing)
            );
            return omitted.then_some(exception);
        }
        Some(value)
    };
    let source = match defs.get(&value)? {
        Def::Arg(join) => {
            let block = &func.blocks[join];
            let position = block.args.iter().position(|arg| arg.id == value)?;
            let mut source = None;
            let mut incoming: Vec<BlockId> = preds.get(join)?.clone();
            incoming.sort_unstable_by_key(|block| block.0);
            incoming.dedup();
            for pred in incoming.iter().map(|id| &func.blocks[id]) {
                let mut ok = true;
                pred.terminator.for_each_edge(|target, args| {
                    if target == *join {
                        match args.get(position).and_then(|v| through(*v)) {
                            Some(found) if *source.get_or_insert(found) == found => {}
                            _ => ok = false,
                        }
                    }
                });
                if !ok {
                    return None;
                }
            }
            source?
        }
        Def::Op(..) => through(value)?,
    };
    let Def::Op(block, index) = defs.get(&source)? else {
        return None;
    };
    let op = &func.blocks[block].ops[*index];
    let arity = match op.origin? {
        OpKind::ExceptionNewBuiltinOne => 1,
        OpKind::ExceptionNewBuiltinEmpty => 0,
        _ => return None,
    };
    (op.opcode == OpCode::Copy
        && op.operands.len() == arity
        && op.results == [source]
        && op.runtime.is_none()
        && !op.is_async_work_poll()
        && label_of(op).is_some_and(is_static_base_layout_builtin))
    .then_some((*block, *index))
}

/// The next unrefused local transfer that has the admitted shape.
/// Every local transfer with the admitted shape, in block order. Each raise's
/// path blocks belong to it alone, so rewriting one site leaves the others'
/// admission facts intact.
fn admitted_sites(func: &TirFunction) -> Vec<VirtualSite> {
    let defs = definitions(func);
    let preds = crate::tir::dominators::build_pred_map(func);
    let mut transfers: Vec<BlockId> = func.blocks.keys().copied().collect();
    transfers.sort_unstable_by_key(|block| block.0);
    let mut raises: HashSet<BlockId> = HashSet::default();
    transfers
        .into_iter()
        .filter_map(|transfer| admit(func, &defs, &preds, transfer))
        .filter(|site| raises.insert(site.raise_block))
        .collect()
}

/// The S1 transfer shape (`local_raise_transfer::transfer`):
///
/// ```text
/// K:  ...; c = exception_new_builtin_*[T](a?); check; br ...
/// ... raise preparation (prepare.rs) joins x ...
/// P:  frame_set_location ORIGIN?; trace_prepend(x); check; br T
/// T:  chain_context(x); check; try_end L; br H2(args..., x)
/// ```
///
/// Every block from `K`'s successor to `T` belongs to this raise alone and
/// no value it defines is used outside it.
fn admit(
    func: &TirFunction,
    defs: &HashMap<ValueId, Def>,
    preds: &HashMap<BlockId, Vec<BlockId>>,
    transfer: BlockId,
) -> Option<VirtualSite> {
    let block = &func.blocks[&transfer];
    let Terminator::Branch { target, args } = &block.terminator else {
        return None;
    };
    let (&exception, handler_args) = args.split_last()?;
    let (opens_level, rest) = match block.ops.as_slice() {
        [rest @ .., push, try_end] if is_origin(push, OpKind::ExceptionPush) => {
            (Some(push.clone()), (rest, try_end))
        }
        [rest @ .., try_end] => (None, (rest, try_end)),
        [] => return None,
    };
    let (rest, try_end) = rest;
    let [.., chain, chain_check] = rest else {
        return None;
    };
    if !is_runtime_call(chain, RuntimeFn::ExceptionChainContext)
        || chain.operands != [exception]
        || chain_check.opcode != OpCode::CheckException
        || try_end.opcode != OpCode::TryEnd
    {
        return None;
    }
    // H2 opens by publishing its exception argument as the handled one.
    let continuation = &func.blocks[target];
    let handled = continuation.args.last()?.id;
    let first = continuation.ops.first()?;
    if continuation.args.len() != args.len()
        || !is_origin(first, OpKind::ExceptionContextSet)
        || first.operands != [handled]
        || *target == func.entry_block
    {
        return None;
    }
    let (raise_block, constructor_index) = constructed_source(func, defs, preds, exception)?;
    let raise = &func.blocks[&raise_block];
    let constructor = &raise.ops[constructor_index];
    // The constructor's check ends its block's ops.
    if constructor_index + 2 != raise.ops.len()
        || raise.ops[constructor_index + 1].opcode != OpCode::CheckException
        || raise_block == transfer
    {
        return None;
    }
    // The raise's own blocks: everything after K up to T, entered only from K.
    let mut region: HashSet<BlockId> = HashSet::default();
    let mut stack = vec![];
    raise.terminator.for_each_edge(|succ, _| stack.push(succ));
    while let Some(next) = stack.pop() {
        if next == raise_block || !region.insert(next) {
            continue;
        }
        if next != transfer {
            func.blocks
                .get(&next)?
                .terminator
                .for_each_edge(|succ, _| stack.push(succ));
        }
    }
    if !region.contains(&transfer) || region.len() > 16 {
        return None;
    }
    for member in &region {
        let entries = preds.get(member)?;
        if entries
            .iter()
            .any(|pred| *pred != raise_block && !region.contains(pred))
        {
            return None;
        }
    }
    // No value of the raise path may outlive it, and the handler arguments
    // must already exist at K.
    let defined_in_path: HashSet<ValueId> = region
        .iter()
        .flat_map(|id| {
            let b = &func.blocks[id];
            b.args
                .iter()
                .map(|a| a.id)
                .chain(b.ops.iter().flat_map(|op| op.results.clone()))
        })
        .chain(constructor.results.iter().copied())
        .collect();
    if handler_args.iter().any(|arg| defined_in_path.contains(arg)) {
        return None;
    }
    for other in func.blocks.values() {
        if region.contains(&other.id) {
            continue;
        }
        let ops = if other.id == raise_block {
            &other.ops[..constructor_index]
        } else {
            &other.ops[..]
        };
        let mut used = ops.iter().flat_map(|op| op.operands.iter());
        if used.any(|value| defined_in_path.contains(value)) {
            return None;
        }
        let mut leaks = false;
        if other.id != raise_block {
            other.terminator.for_each_value(|value| {
                leaks |= defined_in_path.contains(&value);
            });
        }
        if leaks {
            return None;
        }
    }
    // The traceback prepend and the raise location precede the chain.
    let path_ops = || region.iter().flat_map(|id| func.blocks[id].ops.iter());
    let trace = path_ops()
        .find(|op| is_runtime_call(op, RuntimeFn::ExceptionTracePrepend))?
        .clone();
    let origin = path_ops()
        .find(|op| op.opcode == OpCode::FrameSetLocation)?
        .clone();
    if trace.operands.len() != 1
        || path_ops().any(|op| {
            op.opcode == OpCode::Call
                && op.runtime.is_some()
                && !matches!(
                    op.runtime,
                    Some(
                        RuntimeFn::ExceptionTracePrepend
                            | RuntimeFn::ExceptionChainContext
                            | RuntimeFn::ExceptionPrepareRaise
                    )
                )
        })
    {
        return None;
    }
    Some(VirtualSite {
        raise_block,
        constructor_index,
        try_end: try_end.clone(),
        opens_level,
        continuation: *target,
        handler_args: handler_args.to_vec(),
        exception: VirtualException {
            code: label_of(constructor)?,
            operand: constructor.operands.first().copied(),
            constructor: constructor.clone(),
            trace,
            chain: chain.clone(),
            origin,
        },
    })
}

/// Read the subtree as the clone would run it, and refuse what it cannot.
/// Why a site keeps its eager code; printed under `MOLT_TIR_TRACE_FUNC`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    LoopMetadata,
    Budget,
    Iterations,
    /// An observer (the second pair) follows an operation the restart would
    /// repeat visibly (the first pair).
    ObserverAfterEffect(Option<(OpCode, Option<OpKind>)>, (OpCode, Option<OpKind>)),
    VirtualTerminator(BlockId),
    UncleanExit,
    /// A live-in value may die inside the clone with a finalizer that would
    /// see the unpublished handled state.
    MayFinalize(BlockId),
    TooManyLiveIns,
    InconsistentJoin,
}

fn plan_site(func: &TirFunction, site: &VirtualSite, budget: usize) -> Result<Plan, Refusal> {
    let preds = build_pred_map_with(func, CfgEdgePolicy::Full);
    let tree = compute_dominator_tree_with(func, &preds, CfgEdgePolicy::Full);
    let children = build_dom_children(&tree);
    let mut blocks = vec![site.continuation];
    let mut index = 0;
    while let Some(&block) = blocks.get(index) {
        index += 1;
        blocks.extend(children.get(&block).into_iter().flatten().copied());
    }
    let subtree: HashSet<BlockId> = blocks.iter().copied().collect();
    // Structured loop metadata names blocks; a clone would duplicate them.
    if blocks.iter().any(|block| {
        func.loop_roles.contains_key(block)
            || func.loop_pairs.contains_key(block)
            || func.loop_pairs.values().any(|end| end == block)
            || func.loop_cond_blocks.values().any(|cond| cond == block)
    }) {
        return Err(Refusal::LoopMetadata);
    }
    let size: usize = blocks.iter().map(|b| func.blocks[b].ops.len() + 1).sum();
    if size > CLONE_OP_BUDGET || size > budget {
        return Err(Refusal::Budget);
    }
    let exact = crate::tir::type_refine::extract_exact_scalar_map(func);
    // A home store raises only when it boxes a full-range raw int; the
    // frame-home authority answers that from the representation facts.
    let repr = crate::representation_facts::analyze_representations(func);
    let unbased = unbased_flags(func);
    let lazy = crate::tir::exception_regions::lazy_region_labels(func);
    let nones: HashSet<ValueId> = func
        .blocks
        .values()
        .flat_map(|b| &b.ops)
        .filter(|op| op.opcode == OpCode::ConstNone)
        .flat_map(|op| op.results.iter().copied())
        .collect();
    let exception = &site.exception;
    let mut virtuals: HashSet<ValueId> = HashSet::default();
    virtuals.extend(
        func.blocks[&site.continuation]
            .args
            .last()
            .map(|arg| arg.id),
    );
    let mut constants: HashMap<ValueId, bool> = HashMap::default();
    let mut entry: HashMap<BlockId, EntryFacts> = HashMap::default();
    entry.insert(
        site.continuation,
        EntryFacts {
            try_level: if site.opens_level.is_some() {
                TryLevel::Deferred
            } else {
                TryLevel::Open
            },
            bracket: Bracket::Closed,
            bracket_label: None,
            cleared: false,
            popped: false,
            replayable: true,
            immediate: 0,
        },
    );
    let mut roles: HashMap<BlockId, Vec<OpRole>> = HashMap::default();
    let mut work = vec![site.continuation];
    // A value the clone receives may die inside it, and its release may run
    // a finalizer that reads handled state. Track the handler arguments and
    // the constructor operand: each must leave every exit alive, or be
    // proven immediate (no finalizer) on the path to it.
    let mut tracked: HashMap<ValueId, u32> = HashMap::default();
    let entry_block = &func.blocks[&site.continuation];
    let (_, prefix) = entry_block.args.split_last().expect("H2 has the exception");
    for (index, arg) in prefix.iter().enumerate() {
        tracked.insert(arg.id, index as u32);
    }
    let operand_index = prefix.len() as u32;
    if let Some(operand) = exception.operand {
        tracked.entry(operand).or_insert(operand_index);
    }
    if tracked.len() > 63 {
        return Err(Refusal::TooManyLiveIns);
    }
    let tracked_count = tracked.len() as u32;
    let mut tag_tests: HashMap<ValueId, u32> = HashMap::default();
    // Parameters that carry a live-in, and every edge the clone takes.
    let mut carriers: HashMap<ValueId, u32> = HashMap::default();
    let mut taken_edges: HashSet<(BlockId, BlockId)> = HashSet::default();
    let mut rounds = 0usize;
    let mut first_effect: Option<(OpCode, Option<OpKind>)> = None;
    while let Some(block_id) = work.pop() {
        rounds += 1;
        if rounds > 64 * blocks.len() {
            return Err(Refusal::Iterations);
        }
        let mut facts = entry[&block_id];
        let block = &func.blocks[&block_id];
        let mut block_roles = Vec::with_capacity(block.ops.len());
        let mut observed = false;
        for (position, op) in block.ops.iter().enumerate() {
            let uses_virtual = op.operands.iter().any(|v| virtuals.contains(v));
            let role = classify(
                op,
                uses_virtual,
                &mut facts,
                &virtuals,
                &nones,
                &unbased,
                &exact,
                &repr,
                exception,
                position == 0 && block_id == site.continuation,
                &lazy,
            );
            if matches!(role, OpRole::Keep | OpRole::Alias) {
                if let Some(source) = copy_value_source(op)
                    .or_else(|| is_origin(op, OpKind::BindingAlias).then(|| op.operands[0]))
                    && let Some(&index) = tracked.get(&source)
                {
                    tracked.extend(op.results.iter().map(|&r| (r, index)));
                }
                if let Some(source) = copy_value_source(op)
                    && let Some(&index) = tag_tests.get(&source)
                {
                    tag_tests.extend(op.results.iter().map(|&r| (r, index)));
                }
                if opcode_is_immediate_tag_test_table(op.opcode)
                    && let [operand] = op.operands[..]
                    && let Some(&index) = tracked.get(&operand)
                {
                    tag_tests.extend(op.results.iter().map(|&r| (r, index)));
                }
            }
            if role == OpRole::RenderedInt {
                // The clone continues past it only on the inline-int arm.
                facts.immediate |= 1 << operand_index;
            }
            match role {
                OpRole::Alias => virtuals.extend(op.results.iter().copied()),
                OpRole::FoldBool(value) => {
                    constants.extend(op.results.iter().map(|&result| (result, value)));
                }
                OpRole::Observer | OpRole::RenderedInt | OpRole::GuardedBox
                    if !facts.replayable =>
                {
                    return Err(Refusal::ObserverAfterEffect(
                        first_effect,
                        (op.opcode, op.origin),
                    ));
                }
                _ => {}
            }
            if !facts.replayable && first_effect.is_none() {
                first_effect = Some((op.opcode, op.origin));
            }
            block_roles.push(role);
            if role == OpRole::Observer {
                if crate::tir::pass_manager::trace_func_enabled(&func.name) {
                    eprintln!(
                        "[TIR] local_raise_virtualize: {} restarts at {block_id:?}: {:?} {:?}",
                        func.name, op.opcode, op.origin
                    );
                }
                observed = true;
                break;
            }
        }
        roles.insert(block_id, block_roles);
        if observed {
            continue;
        }
        // The terminator: a virtual value may not steer, return or leave
        // the subtree. Passed to a block inside it (a variable's lane), the
        // parameter is virtual too: any use of it is an observer.
        let mut refuse = false;
        block.terminator.for_each_direct_value(|value| {
            refuse |= virtuals.contains(&value);
        });
        let mut tainted = Vec::new();
        let taken = taken_successors(&block.terminator, &constants);
        block.terminator.for_each_edge(|target, args| {
            // A folded condition's other edge never runs in the clone.
            if !taken.contains(&target) {
                return;
            }
            for (position, value) in args.iter().enumerate() {
                if virtuals.contains(value) {
                    if subtree.contains(&target) {
                        tainted.push((target, position));
                    } else {
                        refuse = true;
                    }
                }
            }
        });
        if refuse {
            return Err(Refusal::VirtualTerminator(block_id));
        }
        // A live-in passed to a block of the subtree lives on in its parameter.
        let mut carried = Vec::new();
        block.terminator.for_each_edge(|target, args| {
            if !taken.contains(&target) || !subtree.contains(&target) {
                return;
            }
            for (position, value) in args.iter().enumerate() {
                if let Some(&index) = tracked.get(value)
                    && let Some(param) = func.blocks[&target].args.get(position)
                {
                    carried.push((param.id, index));
                }
            }
        });
        for (param, index) in carried {
            if *tracked.entry(param).or_insert(index) != index {
                return Err(Refusal::MayFinalize(block_id));
            }
            carriers.insert(param, index);
        }
        for &target in &taken {
            taken_edges.insert((block_id, target));
        }
        for (target, position) in tainted {
            if let Some(param) = func.blocks[&target].args.get(position) {
                virtuals.insert(param.id);
            }
        }
        if let Some(values) = block.terminator.exit_values() {
            if !facts.leaves_cleanly() {
                return Err(Refusal::UncleanExit);
            }
            if !releases_safely(values, facts.immediate, &tracked, tracked_count) {
                return Err(Refusal::MayFinalize(block_id));
            }
            continue;
        }
        if matches!(block.terminator, Terminator::Unreachable) {
            continue;
        }
        let successors = taken_successors(&block.terminator, &constants);
        let mut exits = Vec::new();
        block.terminator.for_each_edge(|target, args| {
            if !subtree.contains(&target) {
                exits.push(args.to_vec());
            }
        });
        let proven_then = match &block.terminator {
            Terminator::CondBranch {
                cond, then_block, ..
            } => tag_tests.get(cond).map(|&index| (*then_block, index)),
            _ => None,
        };
        for succ in successors {
            if !subtree.contains(&succ) {
                if !facts.leaves_cleanly() {
                    return Err(Refusal::UncleanExit);
                }
                if exits
                    .iter()
                    .any(|args| !releases_safely(args, facts.immediate, &tracked, tracked_count))
                {
                    return Err(Refusal::MayFinalize(block_id));
                }
                continue;
            }
            let mut facts = facts;
            if let Some((then_block, index)) = proven_then
                && then_block == succ
            {
                facts.immediate |= 1 << index;
            }
            match entry.get(&succ).copied() {
                None => {
                    entry.insert(succ, facts);
                    work.push(succ);
                }
                Some(seen) => {
                    if (
                        seen.try_level,
                        seen.bracket,
                        seen.bracket_label,
                        seen.cleared,
                        seen.popped,
                    ) != (
                        facts.try_level,
                        facts.bracket,
                        facts.bracket_label,
                        facts.cleared,
                        facts.popped,
                    ) {
                        return Err(Refusal::InconsistentJoin);
                    }
                    let merged = EntryFacts {
                        replayable: seen.replayable && facts.replayable,
                        immediate: seen.immediate & facts.immediate,
                        ..seen
                    };
                    if merged != seen {
                        entry.insert(succ, merged);
                        work.push(succ);
                    }
                }
            }
        }
    }
    // A carrier stands for its live-in only if every edge the clone takes
    // into its block passes that live-in.
    for (from, to) in &taken_edges {
        let mut consistent = true;
        func.blocks[from].terminator.for_each_edge(|target, args| {
            if target != *to {
                return;
            }
            for (arg, param) in args.iter().zip(&func.blocks[to].args) {
                if let Some(&index) = carriers.get(&param.id)
                    && tracked.get(arg) != Some(&index)
                {
                    consistent = false;
                }
            }
        });
        if !consistent {
            return Err(Refusal::MayFinalize(*to));
        }
    }
    let live: HashSet<BlockId> = roles.keys().copied().collect();
    Ok(Plan {
        blocks,
        roles,
        live,
        constants,
        virtuals,
    })
}

/// Every tracked live-in either leaves through `values` (some reference to it
/// survives the clone) or is proven immediate on this path.
fn releases_safely(
    values: &[ValueId],
    immediate: u64,
    tracked: &HashMap<ValueId, u32>,
    count: u32,
) -> bool {
    let mut alive = immediate;
    for value in values {
        if let Some(&index) = tracked.get(value) {
            alive |= 1 << index;
        }
    }
    let all = if count == 0 { 0 } else { (1u64 << count) - 1 };
    alive & all == all
}

/// The successors a terminator can take once folded conditions are known.
fn taken_successors(terminator: &Terminator, constants: &HashMap<ValueId, bool>) -> Vec<BlockId> {
    if let Terminator::CondBranch {
        cond,
        then_block,
        else_block,
        ..
    } = terminator
        && let Some(&value) = constants.get(cond)
    {
        return vec![if value { *then_block } else { *else_block }];
    }
    let mut successors = Vec::new();
    terminator.for_each_edge(|succ, _| successors.push(succ));
    successors
}

fn unbased_flags(func: &TirFunction) -> HashSet<ValueId> {
    func.blocks
        .values()
        .flat_map(|block| &block.ops)
        .filter(|op| {
            op.opcode == OpCode::ConstBool
                && matches!(op.attrs.get("value"), Some(AttrValue::Bool(false)))
        })
        .flat_map(|op| op.results.iter().copied())
        .collect()
}

/// Location and frame-home writes store values the restart recomputes, a
/// binding alias only takes another reference to its operand, and `missing`
/// reads a singleton: running any of them twice is invisible.
fn replays_invisibly(op: &TirOp) -> bool {
    op.opcode == OpCode::FrameSetLocation
        || matches!(
            op.origin,
            Some(
                OpKind::FrameHomeStore
                    | OpKind::FrameHomeClear
                    | OpKind::Line
                    | OpKind::BindingAlias
                    | OpKind::Missing
            )
        ) && op.opcode == OpCode::Copy
}

#[allow(clippy::too_many_arguments)]
fn classify(
    op: &TirOp,
    uses_virtual: bool,
    facts: &mut EntryFacts,
    virtuals: &HashSet<ValueId>,
    nones: &HashSet<ValueId>,
    unbased: &HashSet<ValueId>,
    exact: &HashMap<ValueId, TirType>,
    repr: &HashMap<ValueId, molt_ir::repr::Repr>,
    exception: &VirtualException,
    handler_entry: bool,
    lazy: &BTreeSet<i64>,
) -> OpRole {
    let code = exception.code;
    let renders = renders_single_arg_as_str(code);
    if op.opcode == OpCode::CheckException {
        return if op.is_async_work_poll() {
            OpRole::Observer
        } else {
            OpRole::Delete
        };
    }
    if opcode_is_exception_handler_region_table(op.opcode) {
        // Only the clause bracket's region opens here: a nested try pushes
        // first, and that push is an observer. The bracket's first marker
        // names its label; any other region marker is an observer.
        let label = label_of(op);
        match facts.bracket {
            Bracket::Pushed
                if label.is_some()
                    && (facts.bracket_label.is_none() || facts.bracket_label == label) =>
            {
                facts.bracket_label = label;
                return OpRole::Delete;
            }
            // A zero-cost clause body opens its bracket with its region start.
            Bracket::Closed
                if op.opcode == OpCode::TryStart
                    && !facts.cleared
                    && !facts.popped
                    && label.is_some_and(|label| lazy.contains(&label)) =>
            {
                facts.bracket = Bracket::Lazy;
                facts.bracket_label = label;
                return OpRole::Delete;
            }
            Bracket::Lazy if label.is_some() && facts.bracket_label == label => {
                if op.opcode == OpCode::TryEnd {
                    facts.bracket = Bracket::Closed;
                    facts.bracket_label = None;
                }
                return OpRole::Delete;
            }
            _ => return OpRole::Observer,
        }
    }
    if uses_virtual && op.operands.len() == 1 {
        // No builtin exception defines `__bool__` or `__len__`, and an
        // exception object is never an immediate.
        if op.opcode == OpCode::Bool {
            return OpRole::FoldBool(true);
        }
        if opcode_is_immediate_tag_test_table(op.opcode) {
            return OpRole::FoldBool(false);
        }
    }
    if op.opcode == OpCode::Copy {
        match op.origin {
            Some(OpKind::ExceptionContextSet) => {
                let [value] = op.operands[..] else {
                    return OpRole::Observer;
                };
                if handler_entry && virtuals.contains(&value) {
                    return OpRole::Delete;
                }
                if nones.contains(&value) {
                    facts.cleared = true;
                    return OpRole::Delete;
                }
                return OpRole::Observer;
            }
            Some(OpKind::ExceptionPush) => {
                if facts.bracket != Bracket::Closed || facts.cleared || facts.popped {
                    return OpRole::Observer;
                }
                facts.bracket = Bracket::Pushed;
                facts.bracket_label = None;
                return OpRole::Delete;
            }
            Some(OpKind::ExceptionPop) => {
                if facts.bracket == Bracket::Pushed {
                    facts.bracket = Bracket::Closed;
                    facts.bracket_label = None;
                    return OpRole::Delete;
                }
                if facts.popped {
                    return OpRole::Observer;
                }
                // The try's own level: pop it where it exists.
                facts.popped = true;
                if facts.try_level == TryLevel::Deferred {
                    return OpRole::CloseRegion;
                }
                return OpRole::Keep;
            }
            Some(OpKind::ExceptionMatchBuiltin) if uses_virtual => {
                return match (op.operands.len(), label_of(op)) {
                    (1, Some(base)) => OpRole::FoldBool(is_builtin_subclass(code, base)),
                    _ => OpRole::Observer,
                };
            }
            Some(OpKind::FrameHomeStore) if uses_virtual => return OpRole::Alias,
            Some(OpKind::StrFromObj) if uses_virtual && renders && op.operands.len() == 1 => {
                return match exception.operand {
                    None => OpRole::RenderStr,
                    Some(arg) => {
                        let mut answer = op.clone();
                        answer.operands = vec![arg];
                        if keeps(&answer, exact) {
                            OpRole::RenderStr
                        } else {
                            OpRole::Observer
                        }
                    }
                };
            }
            Some(OpKind::IntFromStrOfObj)
                if uses_virtual
                    && renders
                    && exception.operand.is_some()
                    && op.operands.first().is_some_and(|v| virtuals.contains(v))
                    && op.operands[1..].iter().all(|v| !virtuals.contains(v))
                    && rendered_int_operand(op, unbased).is_some() =>
            {
                return OpRole::RenderedInt;
            }
            _ => {}
        }
        if uses_virtual && copy_value_source(op).is_some() && op.results.len() == 1 {
            return OpRole::Alias;
        }
    }
    if uses_virtual {
        return OpRole::Observer;
    }
    if op.opcode == OpCode::BoxVal
        && !op.has_proof(ProofKind::Nothrow)
        && op.results.len() == 1
        && let [raw] = op.operands[..]
        && matches!(exact.get(&raw), Some(TirType::I64))
    {
        return OpRole::GuardedBox;
    }
    // A home store releases the variable's previous binding, which is also a
    // live-in SSA value or an immediate: the release rule covers it.
    // `missing` reads the canonical singleton the runtime publishes at start
    // (the deleted-binding marker `del e` leaves): it neither raises nor calls.
    if is_origin(op, OpKind::FrameHomeStore)
        && (op.has_proof(ProofKind::Nothrow)
            || !crate::tir::passes::frame_home_placement::boxes_heap_int(op, repr))
        || is_origin(op, OpKind::FrameHomeClear)
        || is_origin(op, OpKind::Missing) && op.operands.is_empty()
    {
        return OpRole::Keep;
    }
    if !keeps(op, exact) {
        return OpRole::Observer;
    }
    let effects = crate::tir::passes::effects::op_effects_with_types(op, exact);
    if !(effects.effect_free || replays_invisibly(op)) {
        facts.replayable = false;
    }
    OpRole::Keep
}

/// An operation the clone keeps cannot raise or run Python, and it touches
/// no exception state (the generated runtime-requirement row says which kinds
/// carry exception semantics; the clone rewrites the ones it models first).
fn keeps(op: &TirOp, exact: &HashMap<ValueId, TirType>) -> bool {
    let exception_state = op.origin.is_some_and(|kind| {
        simpleir_runtime_requirements_table(kind)
            .is_some_and(|needs| needs.contains(SimpleIrRuntimeRequirements::EXCEPTION))
    });
    if exception_state || opcode_is_exception_handler_region_table(op.opcode) {
        return false;
    }
    let effects = crate::tir::passes::effects::op_effects_with_types(op, exact);
    effects.nothrow && !effects.may_call_python
}

fn fresh_like(func: &mut TirFunction, like: ValueId) -> ValueId {
    let ty = func
        .value_types
        .get(&like)
        .cloned()
        .unwrap_or(TirType::DynBox);
    let value = func.fresh_value();
    func.value_types.insert(value, ty);
    value
}

fn fresh_typed(func: &mut TirFunction, ty: TirType) -> ValueId {
    let value = func.fresh_value();
    func.value_types.insert(value, ty);
    value
}

/// Clone the live subtree, rewrite the raise, and wire every observer to a
/// materializing restart of the original continuation.
fn apply(func: &mut TirFunction, site: &VirtualSite, plan: &Plan, stats: &mut PassStats) {
    let exception = &site.exception;
    // Fresh blocks and values for the live part of the subtree.
    let mut block_map: HashMap<BlockId, BlockId> = HashMap::default();
    for &block in &plan.blocks {
        if plan.live.contains(&block) {
            block_map.insert(block, func.fresh_block());
        }
    }
    let mut value_map: HashMap<ValueId, ValueId> = HashMap::default();
    let continuation_args: Vec<TirValue> = func.blocks[&site.continuation].args.clone();
    let (_, prefix) = continuation_args
        .split_last()
        .expect("H2 has the exception");
    // The clone receives the handler arguments and the constructor operand.
    let mut entry_args: Vec<TirValue> = Vec::with_capacity(continuation_args.len());
    for arg in prefix {
        let fresh = fresh_like(func, arg.id);
        value_map.insert(arg.id, fresh);
        entry_args.push(TirValue {
            id: fresh,
            ty: arg.ty.clone(),
        });
    }
    let operand_param = exception.operand.map(|operand| {
        let ty = func
            .value_types
            .get(&operand)
            .cloned()
            .unwrap_or(TirType::DynBox);
        let fresh = fresh_typed(func, ty.clone());
        entry_args.push(TirValue { id: fresh, ty });
        fresh
    });
    let restart_args: Vec<ValueId> = entry_args[..prefix.len()].iter().map(|a| a.id).collect();
    // Allocate fresh ids for block arguments (not the entry) and results.
    let live_blocks: Vec<BlockId> = plan
        .blocks
        .iter()
        .copied()
        .filter(|b| plan.live.contains(b))
        .collect();
    for &block in &live_blocks {
        let args: Vec<ValueId> = func.blocks[&block].args.iter().map(|a| a.id).collect();
        if block != site.continuation {
            for arg in args {
                let fresh = fresh_like(func, arg);
                value_map.insert(arg, fresh);
            }
        }
        let roles = &plan.roles[&block];
        let results: Vec<(OpRole, Vec<ValueId>)> = func.blocks[&block]
            .ops
            .iter()
            .zip(roles)
            .map(|(op, role)| (*role, op.results.clone()))
            .collect();
        for (role, results) in results {
            if role == OpRole::Alias {
                continue;
            }
            for result in results {
                let fresh = fresh_like(func, result);
                value_map.insert(result, fresh);
            }
        }
    }
    let map = |value: &ValueId, value_map: &HashMap<ValueId, ValueId>| -> ValueId {
        *value_map.get(value).unwrap_or(value)
    };
    let mut new_blocks: Vec<TirBlock> = Vec::new();
    for &block in &live_blocks {
        let source = func.blocks[&block].clone();
        let roles = &plan.roles[&block];
        let mut current = TirBlock {
            id: block_map[&block],
            args: if block == site.continuation {
                entry_args.clone()
            } else {
                source
                    .args
                    .iter()
                    .map(|arg| TirValue {
                        id: value_map[&arg.id],
                        ty: arg.ty.clone(),
                    })
                    .collect()
            },
            ops: Vec::new(),
            terminator: Terminator::Unreachable,
        };
        let mut terminated = false;
        for (op, role) in source.ops.iter().zip(roles) {
            match role {
                OpRole::Delete | OpRole::Alias => {}
                OpRole::CloseRegion => {
                    let mut close = site.try_end.clone();
                    close.inherit_source_from(op);
                    current.ops.push(close);
                }
                OpRole::Keep => {
                    let mut copy = op.clone();
                    copy.operands = copy.operands.iter().map(|v| map(v, &value_map)).collect();
                    copy.results = copy.results.iter().map(|v| map(v, &value_map)).collect();
                    current.ops.push(copy);
                }
                OpRole::FoldBool(value) => {
                    let mut constant = TirOp::new(
                        OpCode::ConstBool,
                        vec![],
                        op.results.iter().map(|v| map(v, &value_map)).collect(),
                    );
                    constant.inherit_source_from(op);
                    constant
                        .attrs
                        .insert("value".into(), AttrValue::Bool(*value));
                    current.ops.push(constant);
                }
                OpRole::RenderStr => {
                    let mut answer = op.clone();
                    answer.results = answer.results.iter().map(|v| map(v, &value_map)).collect();
                    match operand_param {
                        Some(arg) => answer.operands = vec![arg],
                        None => {
                            answer = TirOp::new(OpCode::ConstStr, vec![], answer.results);
                            answer.inherit_source_from(op);
                            answer
                                .attrs
                                .insert("s_value".into(), AttrValue::Str(String::new()));
                        }
                    }
                    current.ops.push(answer);
                }
                OpRole::RenderedInt => {
                    // int(str(e)) is int(str(a)); its inline-int arm yields a.
                    let arg = operand_param.expect("admitted with an operand");
                    let mut answer = op.clone();
                    answer.operands = answer.operands.iter().map(|v| map(v, &value_map)).collect();
                    answer.operands[0] = arg;
                    answer.results = answer.results.iter().map(|v| map(v, &value_map)).collect();
                    let result = answer.results[0];
                    let slow = func.fresh_block();
                    let join = func.fresh_block();
                    let inline = fresh_typed(func, TirType::Bool);
                    let mut test = TirOp::new(OpCode::IsInlineInt, vec![arg], vec![inline]);
                    test.inherit_source_from(op);
                    current.ops.push(test);
                    current.terminator = Terminator::CondBranch {
                        cond: inline,
                        then_block: join,
                        then_args: vec![arg],
                        else_block: slow,
                        else_args: Vec::new(),
                    };
                    let finished = std::mem::replace(
                        &mut current,
                        TirBlock {
                            id: join,
                            args: vec![TirValue {
                                id: result,
                                ty: func
                                    .value_types
                                    .get(&result)
                                    .cloned()
                                    .unwrap_or(TirType::DynBox),
                            }],
                            ops: Vec::new(),
                            terminator: Terminator::Unreachable,
                        },
                    );
                    new_blocks.push(finished);
                    // The general conversion of a non-inline argument can run
                    // Python: it runs in the original handler, after the
                    // restart, on the real exception.
                    let mut cold = TirBlock {
                        id: slow,
                        args: Vec::new(),
                        ops: Vec::new(),
                        terminator: Terminator::Unreachable,
                    };
                    materialize(
                        func,
                        site,
                        &mut cold,
                        operand_param,
                        &restart_args,
                        &mut new_blocks,
                    );
                    new_blocks.push(cold);
                    stats.ops_added += 1;
                }
                OpRole::GuardedBox => {
                    let raw = map(&op.operands[0], &value_map);
                    let result = map(&op.results[0], &value_map);
                    let bounds = [
                        molt_ir::tir::numeric_facts::INLINE_INT47_LO,
                        molt_ir::tir::numeric_facts::INLINE_INT47_HI,
                    ]
                    .map(|bound| {
                        let value = fresh_typed(func, TirType::I64);
                        let mut constant = TirOp::new(OpCode::ConstInt, vec![], vec![value]);
                        constant.inherit_source_from(op);
                        constant.attrs.insert("value".into(), AttrValue::Int(bound));
                        (constant, value)
                    });
                    let above = fresh_typed(func, TirType::Bool);
                    let below = fresh_typed(func, TirType::Bool);
                    let [(lo_op, lo), (hi_op, hi)] = bounds;
                    let mut ge = TirOp::new(OpCode::Ge, vec![raw, lo], vec![above]);
                    ge.inherit_source_from(op);
                    ge.mark_proof(ProofKind::Nothrow);
                    let mut le = TirOp::new(OpCode::Le, vec![raw, hi], vec![below]);
                    le.inherit_source_from(op);
                    le.mark_proof(ProofKind::Nothrow);
                    let upper = func.fresh_block();
                    let inline = func.fresh_block();
                    let heap = func.fresh_block();
                    current.ops.extend([lo_op, hi_op, ge]);
                    current.terminator = Terminator::CondBranch {
                        cond: above,
                        then_block: upper,
                        then_args: vec![],
                        else_block: heap,
                        else_args: vec![],
                    };
                    let finished = std::mem::replace(
                        &mut current,
                        TirBlock {
                            id: inline,
                            args: vec![],
                            ops: Vec::new(),
                            terminator: Terminator::Unreachable,
                        },
                    );
                    new_blocks.push(finished);
                    new_blocks.push(TirBlock {
                        id: upper,
                        args: vec![],
                        ops: vec![le],
                        terminator: Terminator::CondBranch {
                            cond: below,
                            then_block: inline,
                            then_args: vec![],
                            else_block: heap,
                            else_args: vec![],
                        },
                    });
                    let mut boxed = TirOp::new(OpCode::BoxInlineInt, vec![raw], vec![result]);
                    boxed.inherit_source_from(op);
                    boxed.mark_proof(ProofKind::Nothrow);
                    current.ops.push(boxed);
                    let mut cold = TirBlock {
                        id: heap,
                        args: Vec::new(),
                        ops: Vec::new(),
                        terminator: Terminator::Unreachable,
                    };
                    materialize(
                        func,
                        site,
                        &mut cold,
                        operand_param,
                        &restart_args,
                        &mut new_blocks,
                    );
                    new_blocks.push(cold);
                }
                OpRole::Observer => {
                    materialize(
                        func,
                        site,
                        &mut current,
                        operand_param,
                        &restart_args,
                        &mut new_blocks,
                    );
                    terminated = true;
                    break;
                }
            }
        }
        if !terminated {
            let mut terminator = source.terminator.clone();
            if let Terminator::CondBranch {
                cond,
                then_block,
                then_args,
                else_block,
                else_args,
            } = &terminator
                && let Some(&value) = plan.constants.get(cond)
            {
                terminator = if value {
                    Terminator::Branch {
                        target: *then_block,
                        args: then_args.clone(),
                    }
                } else {
                    Terminator::Branch {
                        target: *else_block,
                        args: else_args.clone(),
                    }
                };
            }
            terminator.for_each_value_mut(|value| *value = map(value, &value_map));
            terminator.for_each_edge_mut(|target, _| {
                if let Some(&mapped) = block_map.get(target) {
                    *target = mapped;
                }
            });
            // A virtual lane carries no value the clone reads; a placeholder
            // keeps the block arity.
            let mut placeholder = None;
            terminator.for_each_edge_mut(|_, args| {
                for arg in args.iter_mut() {
                    if plan.virtuals.contains(arg) {
                        *arg = *placeholder.get_or_insert_with(|| func.fresh_value());
                    }
                }
            });
            if let Some(value) = placeholder {
                func.value_types.insert(value, TirType::None);
                current
                    .ops
                    .push(TirOp::new(OpCode::ConstNone, vec![], vec![value]));
            }
            current.terminator = terminator;
        }
        new_blocks.push(current);
    }
    for block in new_blocks {
        func.blocks.insert(block.id, block);
    }
    // The raise: close the try region and enter the clone with the operand.
    // A region whose handler owns its level stays open through the clone:
    // the clone closes it where the source pops the level, and a
    // materialization opens the level and closes it before restarting `H2`.
    let clone_entry = block_map[&site.continuation];
    let raise = func.blocks.get_mut(&site.raise_block).expect("raise block");
    raise.ops.truncate(site.constructor_index);
    if site.opens_level.is_none() {
        raise.ops.push(site.try_end.clone());
    }
    let mut args = site.handler_args.clone();
    args.extend(exception.operand);
    raise.terminator = Terminator::Branch {
        target: clone_entry,
        args,
    };
    stats.ops_removed += 2;
    stats.values_changed += 1;
}

/// Build the exception the raise would have built, at the raise's location,
/// and restart the original continuation with it. A failure (out of memory)
/// enters the continuation with the pending error, as the raise's own checks
/// would have delivered it.
fn materialize(
    func: &mut TirFunction,
    site: &VirtualSite,
    current: &mut TirBlock,
    operand: Option<ValueId>,
    restart_args: &[ValueId],
    new_blocks: &mut Vec<TirBlock>,
) {
    let exception = &site.exception;
    let continuation = site.continuation;
    let made = fresh_typed(func, TirType::DynBox);
    let mut constructor = exception.constructor.clone();
    constructor.operands = operand.into_iter().collect();
    constructor.results = vec![made];
    let none = fresh_typed(func, TirType::None);
    let mut none_op = TirOp::new(OpCode::ConstNone, vec![], vec![none]);
    none_op.inherit_source_from(&exception.constructor);
    let built = fresh_typed(func, TirType::Bool);
    let mut test = TirOp::new(OpCode::IsNot, vec![made, none], vec![built]);
    test.inherit_source_from(&exception.constructor);
    let traced = func.fresh_block();
    let chained = func.fresh_block();
    let restart = func.fresh_block();
    let failed = func.fresh_block();
    current.ops.extend([constructor, none_op, test]);
    current.terminator = Terminator::CondBranch {
        cond: built,
        then_block: traced,
        then_args: vec![],
        else_block: failed,
        else_args: vec![],
    };
    let pending_after = |func: &mut TirFunction, op: TirOp, next: BlockId, id: BlockId| {
        let pending = fresh_typed(func, TirType::Bool);
        let mut read = TirOp::new(OpCode::ExceptionPending, vec![], vec![pending]);
        read.inherit_source_from(&op);
        TirBlock {
            id,
            args: vec![],
            ops: vec![op, read],
            terminator: Terminator::CondBranch {
                cond: pending,
                then_block: failed,
                then_args: vec![],
                else_block: next,
                else_args: vec![],
            },
        }
    };
    let mut trace = exception.trace.clone();
    trace.operands = vec![made];
    trace.results = trace.results.iter().map(|&r| fresh_like(func, r)).collect();
    let mut trace_block = pending_after(func, trace, chained, traced);
    trace_block.ops.insert(0, exception.origin.clone());
    new_blocks.push(trace_block);
    let mut chain = exception.chain.clone();
    chain.operands = vec![made];
    chain.results = chain.results.iter().map(|&r| fresh_like(func, r)).collect();
    new_blocks.push(pending_after(func, chain, restart, chained));
    // The transfer the clone replaced opened the try's level and closed its
    // region; restarting `H2` needs both, as the raise would have done.
    let enter_handler: Vec<TirOp> = site
        .opens_level
        .iter()
        .cloned()
        .chain(site.opens_level.is_some().then(|| site.try_end.clone()))
        .collect();
    let mut with_exception = restart_args.to_vec();
    with_exception.push(made);
    new_blocks.push(TirBlock {
        id: restart,
        args: vec![],
        ops: enter_handler.clone(),
        terminator: Terminator::Branch {
            target: continuation,
            args: with_exception,
        },
    });
    let pending = fresh_typed(func, TirType::DynBox);
    let read =
        TirOp::new(OpCode::Copy, vec![], vec![pending]).with_origin(OpKind::ExceptionLastPending);
    let clear = TirOp::new(OpCode::Copy, vec![], vec![]).with_origin(OpKind::ExceptionClear);
    let mut with_pending = restart_args.to_vec();
    with_pending.push(pending);
    new_blocks.push(TirBlock {
        id: failed,
        args: vec![],
        ops: enter_handler.into_iter().chain([read, clear]).collect(),
        terminator: Terminator::Branch {
            target: continuation,
            args: with_pending,
        },
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Codes from runtime/exception_kinds.toml through the generated table:
    // 1 BaseException, 3 Exception, 32 ValueError.
    #[test]
    fn generated_hierarchy_and_render_slot_follow_the_table() {
        assert!(is_builtin_subclass(32, 32));
        assert!(is_builtin_subclass(32, 3));
        assert!(is_builtin_subclass(32, 1));
        assert!(!is_builtin_subclass(3, 32));
        assert!(renders_single_arg_as_str(32));
        assert!(is_static_base_layout_builtin(32));
    }

    fn region(opcode: OpCode, label: i64) -> TirOp {
        let mut op = TirOp::new(opcode, vec![], vec![]);
        op.attrs.insert("value".into(), AttrValue::Int(label));
        op
    }

    #[test]
    fn a_lazy_clause_bracket_opens_and_closes_by_its_region_markers() {
        let placeholder = TirOp::new(OpCode::Copy, vec![], vec![]);
        let exception = VirtualException {
            code: 32,
            operand: None,
            constructor: placeholder.clone(),
            trace: placeholder.clone(),
            chain: placeholder.clone(),
            origin: placeholder,
        };
        let open = EntryFacts {
            try_level: TryLevel::Open,
            bracket: Bracket::Closed,
            bracket_label: None,
            cleared: false,
            popped: false,
            replayable: true,
            immediate: 0,
        };
        let empty = HashSet::default();
        let (exact, repr) = (HashMap::default(), HashMap::default());
        let role = |op: &TirOp, facts: &mut EntryFacts, lazy: &BTreeSet<i64>| {
            classify(
                op, false, facts, &empty, &empty, &empty, &exact, &repr, &exception, false, lazy,
            )
        };
        // A zero-cost clause body: its region start opens the bracket and its
        // region end closes it; neither exists in the clone.
        let lazy = BTreeSet::from([9]);
        let mut facts = open;
        assert_eq!(
            role(&region(OpCode::TryStart, 9), &mut facts, &lazy),
            OpRole::Delete
        );
        assert_eq!(facts.bracket, Bracket::Lazy);
        assert_eq!(
            role(&region(OpCode::TryEnd, 9), &mut facts, &lazy),
            OpRole::Delete
        );
        assert_eq!(facts.bracket, Bracket::Closed);
        // A region that is not lazy (a nested try) is an observer.
        let mut facts = open;
        assert_eq!(
            role(&region(OpCode::TryStart, 9), &mut facts, &BTreeSet::new()),
            OpRole::Observer
        );
    }

    #[test]
    fn folded_condition_takes_one_edge() {
        let cond = ValueId(7);
        let terminator = Terminator::CondBranch {
            cond,
            then_block: BlockId(1),
            then_args: vec![],
            else_block: BlockId(2),
            else_args: vec![],
        };
        let mut constants = HashMap::default();
        assert_eq!(taken_successors(&terminator, &constants).len(), 2);
        constants.insert(cond, false);
        assert_eq!(taken_successors(&terminator, &constants), vec![BlockId(2)]);
    }
}
