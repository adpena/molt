use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;
mod name_index;
mod partition;
use name_index::SplitNameIndex;
use partition::split_boundaries;

use super::runtime_roots::compiled_entry;
use crate::tir::op_kinds_generated::{
    ExceptionRegionNestingRole, SimpleIrReturnShape, SimpleIrVerifierRegionRole,
    kind_to_opcode_table, opcode_exception_region_nesting_role_table, simpleir_return_shape,
    simpleir_verifier_region_role,
};
use crate::tir::simple_def_use::{
    simple_ir_return_has_value, visit_simple_ir_defined_names, visit_simple_ir_reads,
};
use crate::{ExecutionContextPolicy, FunctionIR, OpIR, SimpleIR};
use molt_ir::FunctionId;
use std::collections::{BTreeMap, BTreeSet};

/// The private chunk result is a transport protocol, not the owner's ABI.
/// In particular, a payload-free owner still needs value-returning chunks
/// when a cloned terminal must stop subsequent chunks.
#[derive(Clone, Copy)]
enum ChunkReturnProtocol {
    Fallthrough,
    OwnerValue,
    ContinuationStatus,
}

impl ChunkReturnProtocol {
    fn return_abi(self) -> molt_ir::FunctionReturnAbi {
        match self {
            Self::Fallthrough => molt_ir::FunctionReturnAbi::Void,
            Self::OwnerValue | Self::ContinuationStatus => molt_ir::FunctionReturnAbi::Value,
        }
    }

    fn result_name_base(self) -> &'static str {
        match self {
            Self::Fallthrough => "__molt_split_chunk_discard",
            Self::OwnerValue => "__molt_split_chunk_return",
            Self::ContinuationStatus => "__molt_split_chunk_continue",
        }
    }
}

// ---------------------------------------------------------------------------
// Megafunction splitting pass
//
// Cranelift's register allocator has O(n^2) behavior on very large functions.
// When a function exceeds max_ops (default 2000, env: MOLT_MAX_FUNCTION_OPS),
// this pass splits it at top-level statement boundaries (loop_depth=0,
// if_depth=0) into module-reserved, injectively named private chunk functions. The original
// function is replaced with sequential call_internal ops to each chunk.
//
// Safety: never splits inside loops, if-blocks, or try-blocks.
// ---------------------------------------------------------------------------

fn split_param_types_for_names(
    original_params: &[String],
    original_param_types: Option<&Vec<String>>,
    params: &[String],
) -> Option<Vec<String>> {
    let original_param_types = original_param_types?;
    if original_param_types.len() != original_params.len() {
        return None;
    }
    Some(
        params
            .iter()
            .map(|name| {
                original_params
                    .iter()
                    .position(|param| param == name)
                    .map(|idx| original_param_types[idx].clone())
                    .unwrap_or_else(|| "dyn".to_string())
            })
            .collect(),
    )
}

fn split_frame_name(base: &str, occupied: &mut BTreeSet<String>) -> String {
    if occupied.insert(base.to_string()) {
        return base.to_string();
    }
    let mut idx = 0usize;
    loop {
        let candidate = format!("{base}_{idx}");
        if occupied.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}

fn split_label_id(occupied: &mut BTreeSet<i64>, cursor: &mut i64) -> Option<i64> {
    loop {
        let candidate = *cursor;
        *cursor = cursor.checked_add(1)?;
        if occupied.insert(candidate) {
            return Some(candidate);
        }
    }
}

fn split_collect_names(ops: &[OpIR], params: &[String]) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = params
        .iter()
        .filter(|name| name.as_str() != "none")
        .cloned()
        .collect();
    for op in ops {
        visit_simple_ir_reads(op, |source| {
            names.insert(source.name.to_string());
        });
        visit_simple_ir_defined_names(op, |name| {
            names.insert(name.to_string());
        });
    }
    names
}

/// Load each live-in binding from the split frame, taking it: the frame empties
/// the slot, so the running chunk is the binding's only owner. The chunk
/// releases the binding at the binding's own Python boundary, or hands it back
/// to the frame at its exit.
fn split_frame_load_ops(
    frame_name: &str,
    frame_slot_for: &BTreeMap<String, usize>,
    live_names: &BTreeSet<String>,
    occupied: &mut BTreeSet<String>,
) -> Vec<OpIR> {
    let mut ops = Vec::new();
    let emptied = live_names
        .iter()
        .any(|name| frame_slot_for.contains_key(name))
        .then(|| {
            let emptied = split_frame_name("__molt_split_frame_taken", occupied);
            ops.push(OpIR {
                kind: molt_ir::OpKind::ConstNone,
                out: Some(emptied.clone()),
                ..OpIR::new(molt_ir::OpKind::ConstNone)
            });
            emptied
        });
    for name in live_names {
        let Some(slot) = frame_slot_for.get(name) else {
            continue;
        };
        let slot_name = split_frame_name("__molt_split_frame_index", occupied);
        ops.push(OpIR {
            kind: molt_ir::OpKind::Const,
            value: Some(*slot as i64),
            out: Some(slot_name.clone()),
            ..OpIR::new(molt_ir::OpKind::Const)
        });
        ops.push(OpIR {
            kind: molt_ir::OpKind::Index,
            args: Some(vec![frame_name.to_string(), slot_name.clone()]),
            out: Some(name.clone()),
            ..OpIR::new(molt_ir::OpKind::Index)
        });
        if let Some(emptied) = &emptied {
            ops.push(OpIR {
                kind: molt_ir::OpKind::StoreIndex,
                args: Some(vec![frame_name.to_string(), slot_name, emptied.clone()]),
                ..OpIR::new(molt_ir::OpKind::StoreIndex)
            });
        }
    }
    ops
}

fn split_frame_store_ops(
    frame_name: &str,
    frame_slot_for: &BTreeMap<String, usize>,
    live_names: &BTreeSet<String>,
    occupied: &mut BTreeSet<String>,
) -> Vec<OpIR> {
    let mut ops = Vec::new();
    for name in live_names {
        let Some(slot) = frame_slot_for.get(name) else {
            continue;
        };
        let slot_name = split_frame_name("__molt_split_frame_store_index", occupied);
        ops.push(OpIR {
            kind: molt_ir::OpKind::Const,
            value: Some(*slot as i64),
            out: Some(slot_name.clone()),
            ..OpIR::new(molt_ir::OpKind::Const)
        });
        ops.push(OpIR {
            kind: molt_ir::OpKind::StoreIndex,
            args: Some(vec![frame_name.to_string(), slot_name, name.clone()]),
            ..OpIR::new(molt_ir::OpKind::StoreIndex)
        });
    }
    ops
}

fn split_status_return_ops(occupied: &mut BTreeSet<String>, should_continue: bool) -> Vec<OpIR> {
    let name = split_frame_name(
        if should_continue {
            "__molt_split_continue_true"
        } else {
            "__molt_split_continue_false"
        },
        occupied,
    );
    // A chunk runs arbitrary code, so it can unwind. The public pending-state
    // ABI returns the boxed empty value on unwind; stop uses that same value,
    // so the frozen return carrier is boxed and never an unchecked raw scalar.
    // The stub tests the exception first, then the status's truth.
    let status = if should_continue {
        OpIR {
            kind: molt_ir::OpKind::ConstBool,
            value: Some(1),
            out: Some(name.clone()),
            ..OpIR::new(molt_ir::OpKind::ConstBool)
        }
    } else {
        OpIR {
            kind: molt_ir::OpKind::ConstNone,
            out: Some(name.clone()),
            ..OpIR::new(molt_ir::OpKind::ConstNone)
        }
    };
    vec![
        status,
        OpIR {
            kind: molt_ir::OpKind::Ret,
            args: Some(vec![name]),
            ..OpIR::new(molt_ir::OpKind::Ret)
        },
    ]
}

fn split_rewrite_void_terminals_to_status(
    ops: Vec<OpIR>,
    occupied: &mut BTreeSet<String>,
    should_continue: bool,
) -> Vec<OpIR> {
    let mut rewritten = Vec::with_capacity(ops.len());
    for op in ops {
        if op.kind.is_return_terminator() && !simple_ir_return_has_value(&op) {
            rewritten.extend(split_status_return_ops(occupied, should_continue));
        } else {
            rewritten.push(op);
        }
    }
    rewritten
}

fn split_insert_local_frame_exits(ops: Vec<OpIR>) -> Vec<OpIR> {
    let mut with_exits = Vec::with_capacity(ops.len() + 4);
    for op in ops {
        if op.kind.is_return_terminator() {
            with_exits.push(OpIR {
                kind: molt_ir::OpKind::TraceExit,
                ..OpIR::new(molt_ir::OpKind::TraceExit)
            });
        }
        with_exits.push(op);
    }
    with_exits
}

struct SplitLocalFrameOwner<'a> {
    entry_ops: &'a [OpIR],
    body_ops: &'a [OpIR],
    failure_tail: &'a [OpIR],
}

fn split_local_frame_owner(ops: &[OpIR]) -> Option<SplitLocalFrameOwner<'_>> {
    let entry_end = 2;
    let entry_ops = ops.get(..entry_end)?;
    if entry_ops[0].kind != molt_ir::OpKind::TraceEnterSlot
        || entry_ops[1].kind != molt_ir::OpKind::CheckException
        || ops
            .iter()
            .filter(|op| op.kind == molt_ir::OpKind::TraceEnterSlot)
            .count()
            != 1
    {
        return None;
    }
    let failure_label = entry_ops[1].value?;
    let tail_start = ops.len().checked_sub(3)?;
    let failure_tail = &ops[tail_start..];
    if failure_tail[0].kind != molt_ir::OpKind::Label
        || failure_tail[0].value != Some(failure_label)
        || failure_tail[1].kind != molt_ir::OpKind::TraceExit
        || simpleir_return_shape(failure_tail[2].kind) != SimpleIrReturnShape::Void
    {
        return None;
    }
    let body_ops = ops.get(entry_end..tail_start)?;
    if body_ops
        .last()
        .is_none_or(|op| !op.kind.is_return_terminator())
    {
        // The entry-only tail must not also own ordinary body fallthrough.
        return None;
    }
    if ops.iter().enumerate().any(|(index, op)| {
        (op.kind).uses_function_label_id()
            && op.value == Some(failure_label)
            && index != 1
            && index != tail_start
    }) {
        // Include every generated label role, not only the splitter's branch
        // subset: try, async and state edges must not retain a moved target.
        return None;
    }
    Some(SplitLocalFrameOwner {
        entry_ops,
        body_ops,
        failure_tail,
    })
}

pub(super) fn verify_split_function_def_use(func: &FunctionIR) -> Result<(), String> {
    let mut defined: BTreeSet<String> = func.params.iter().cloned().collect();
    for (idx, op) in func.ops.iter().enumerate() {
        let mut undefined = None;
        visit_simple_ir_reads(op, |source| {
            if undefined.is_none() && !defined.contains(source.name) {
                undefined = Some(source.name.to_string());
            }
        });
        if let Some(name) = undefined {
            return Err(format!(
                "function `{}` op {} `{}` reads `{}` before definition",
                func.name, idx, op.kind, name
            ));
        }
        visit_simple_ir_defined_names(op, |name| {
            defined.insert(name.to_string());
        });
    }
    Ok(())
}

/// The freshly allocated frame identity, not a spelling prefix, identifies
/// generated accesses. Validate both the slot producer and the actual value
/// being loaded/stored against the layout used by the emitters. A take,
/// which empties a loaded slot, directly follows its load.
pub(super) fn verify_split_frame_ops(
    func: &FunctionIR,
    frame_name: &str,
    frame_slot_for: &BTreeMap<String, usize>,
) -> Result<(), String> {
    for (idx, op) in func.ops.iter().enumerate() {
        let Some(args) = op.args.as_ref() else {
            continue;
        };
        if args.first().map(String::as_str) != Some(frame_name)
            || !matches!(
                op.kind,
                molt_ir::OpKind::Index | molt_ir::OpKind::StoreIndex
            )
        {
            continue;
        }
        let value_name = if op.kind == molt_ir::OpKind::Index && args.len() == 2 {
            op.out.as_ref()
        } else if op.kind == molt_ir::OpKind::StoreIndex && args.len() == 3 {
            args.get(2)
        } else {
            None
        };
        let slot = value_name.and_then(|name| frame_slot_for.get(name));
        let producer = idx.checked_sub(1).and_then(|index| func.ops.get(index));
        if op.kind == molt_ir::OpKind::StoreIndex
            && args.len() == 3
            && !frame_slot_for.contains_key(&args[2])
            && producer.is_some_and(|load| {
                load.kind == molt_ir::OpKind::Index
                    && load.args.as_deref() == Some(&args[..2])
                    && load
                        .out
                        .as_ref()
                        .is_some_and(|name| frame_slot_for.contains_key(name))
            })
        {
            continue;
        }
        if !producer.is_some_and(|producer| {
            producer.kind == molt_ir::OpKind::Const
                && producer.out.as_ref() == args.get(1)
                && slot.is_some_and(|slot| producer.value == Some(*slot as i64))
        }) {
            return Err(format!(
                "function `{}` op {} has an invalid split-frame slot/value binding",
                func.name, idx
            ));
        }
    }
    Ok(())
}

fn split_control_target(op: &OpIR) -> Option<i64> {
    op.kind
        .is_verifier_label_reference()
        .then_some(op.value)
        .flatten()
}

/// One balanced-region scan owns both legal partition boundaries and legal
/// suffix starts. Reject malformed nesting before any source is cloned. The
/// generated verifier roles own if/loop structure; generated exception roles
/// additionally keep a lexical try region within one chunk.
pub(super) fn split_region_boundaries(ops: &[OpIR]) -> Option<Vec<bool>> {
    let mut stack: Vec<(&str, bool)> = Vec::new();
    let mut top_level = Vec::with_capacity(ops.len() + 1);
    for op in ops {
        top_level.push(stack.is_empty());
        let role = simpleir_verifier_region_role(op.kind).or_else(|| {
            match kind_to_opcode_table(op.kind).map(opcode_exception_region_nesting_role_table) {
                Some(ExceptionRegionNestingRole::Enter) => {
                    Some(("try", SimpleIrVerifierRegionRole::Start))
                }
                Some(ExceptionRegionNestingRole::Exit) => {
                    Some(("try", SimpleIrVerifierRegionRole::End))
                }
                _ => None,
            }
        });
        let Some((region, role)) = role else {
            if op.kind.is_verifier_loop_scoped()
                && !stack.iter().any(|(region, _)| *region == "loop")
            {
                return None;
            }
            continue;
        };
        match role {
            SimpleIrVerifierRegionRole::Start => stack.push((region, false)),
            SimpleIrVerifierRegionRole::Alternate => {
                let (active, seen) = stack.last_mut()?;
                if *active != region || *seen {
                    return None;
                }
                *seen = true;
            }
            SimpleIrVerifierRegionRole::End => {
                if stack.pop()?.0 != region {
                    return None;
                }
            }
        }
    }
    if !stack.is_empty() {
        return None;
    }
    top_level.push(true);
    Some(top_level)
}

pub(super) fn is_drop_fact_marker_op(op: &OpIR) -> bool {
    matches!(
        op.kind,
        molt_ir::OpKind::DropInserted | molt_ir::OpKind::ExceptionRegionDropsInserted
    )
}

/// Default maximum number of ops before a function is split into chunks.
///
/// Native frontend module chunking already targets 2000 ops, but lower/midend
/// rewrites can still inflate a chunk well past that budget. Keep the backend
/// splitter aligned with that native default so Cranelift does not see giant
/// `*_molt_module_chunk_*` functions slip through unsplit.
const DEFAULT_MAX_FUNCTION_OPS: usize = 2000;

pub(super) fn split_chunk_name(source_function_name: &str, index: usize) -> String {
    let mut encoded_source_name = String::with_capacity(source_function_name.len() * 2);
    for byte in source_function_name.as_bytes() {
        use std::fmt::Write as _;
        write!(&mut encoded_source_name, "{byte:02x}")
            .expect("writing hexadecimal bytes to String cannot fail");
    }
    format!(
        "__molt_chunk_v1_{}_{encoded_source_name}_{index}",
        source_function_name.len()
    )
}

/// Split a single large function into multiple chunk functions.
///
/// Returns `Err(func)` (giving back the original) if the function is small
/// enough or no safe split points exist; otherwise returns `Ok((stub, chunks))`
/// where `stub` is the replacement parent function and `chunks` are the
/// extracted pieces.
///
/// The stub is the callable entry and keeps the source's parameter custody;
/// every chunk is a transport that borrows its parameters. A transferred
/// parameter and every transported binding move through the split frame one
/// owner at a time, so the chunk that rebinds, deletes or finally releases a
/// binding holds its only reference there.
pub fn split_large_function(
    func: FunctionIR,
    max_ops: usize,
    occupied_function_names: &mut BTreeSet<String>,
) -> Result<(FunctionIR, Vec<FunctionIR>), Box<FunctionIR>> {
    let entry = compiled_entry(&func);
    plan_large_function_split(func, entry, max_ops, occupied_function_names).map_err(|refusal| {
        match refusal {
            SplitRefusal::Body(function, _) | SplitRefusal::OccupiedSymbol(function, _) => function,
        }
    })
}

enum SplitRefusal {
    /// The reason is absent only for a function this pass never plans: a
    /// protected runtime entry or one within the budget.
    Body(Box<FunctionIR>, Option<SplitRefusalReason>),
    OccupiedSymbol(Box<FunctionIR>, Vec<String>),
}

/// Why a function above the op budget stays whole. Every backend compiles
/// such a body in one piece, and code generation grows faster than its size,
/// so the refusal names its cause in a build diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitRefusalReason {
    /// The terminal drop phase already ran; its plans own the original CFG.
    LoweredDropPlan,
    /// A staged module prologue can publish state and fail before frame entry.
    StagedModulePrologue,
    /// Structured or exception regions do not nest.
    UnbalancedRegions,
    /// A label is missing, duplicated or its reference has no target.
    MalformedControl,
    /// No legal statement boundary leaves every chunk within twice the
    /// budget. `span` ops from op `start` admit no cut; `opener` is the op
    /// that begins the span.
    NoBoundaryWithinLimit {
        span: usize,
        start: usize,
        opener: molt_ir::OpKind,
    },
    /// Every statement boundary that would bound a chunk splits a label's
    /// references from its definition.
    ControlForbidsCuts,
    /// A return terminator precedes the end of the body.
    InteriorReturn,
    /// No unused label id remains for the transport protocol.
    LabelSpaceExhausted,
    /// A cloned suffix pushed a chunk past twice the budget.
    ChunkOverLimit,
    /// A chunk would jump to a label it cannot contain or clone.
    EscapingControl,
    /// A cloned suffix lost its normal-path skip.
    CloneInvariant,
}

/// A top-level statement marker where a chunk may begin. The marker is not a
/// boundary when the next op checks for a pending exception: that check
/// belongs to the previous statement's last producer, and a new chunk would
/// make it consume the transport ops' own failures instead.
fn is_statement_boundary(ops: &[OpIR], top_level: &[bool], idx: usize) -> bool {
    top_level[idx]
        && idx > 0
        && ops[idx].kind == molt_ir::OpKind::Line
        && ops
            .get(idx + 1)
            .is_none_or(|next| next.kind != molt_ir::OpKind::CheckException)
}

/// The largest run of ops that contains no top-level statement boundary:
/// the region a split cannot enter.
fn largest_indivisible_span(
    ops: &[OpIR],
    top_level: &[bool],
    max_ops: usize,
) -> SplitRefusalReason {
    let boundaries = (0..ops.len())
        .filter(|&idx| is_statement_boundary(ops, top_level, idx))
        .chain(std::iter::once(ops.len()));
    let mut previous = 0;
    let (mut span, mut start) = (0, 0);
    for boundary in boundaries {
        if boundary - previous > span {
            (span, start) = (boundary - previous, previous);
        }
        previous = boundary;
    }
    // Name the first op that leaves top level inside the span: the region a
    // cut cannot enter. A span that never leaves top level is one statement.
    let opener = (start..start + span)
        .find(|&idx| !top_level[idx + 1])
        .map_or_else(|| ops[start].kind, |idx| ops[idx].kind);
    if span > max_ops.saturating_mul(2) {
        SplitRefusalReason::NoBoundaryWithinLimit {
            span,
            start,
            opener,
        }
    } else {
        SplitRefusalReason::ControlForbidsCuts
    }
}

fn plan_large_function_split(
    func: FunctionIR,
    entry: Option<CompiledExecutionEntry>,
    max_ops: usize,
    occupied_function_names: &mut BTreeSet<String>,
) -> Result<(FunctionIR, Vec<FunctionIR>), SplitRefusal> {
    if entry.is_some() {
        return Err(SplitRefusal::Body(Box::new(func), None));
    }

    if func.ops.len() <= max_ops {
        return Err(SplitRefusal::Body(Box::new(func), None));
    }
    let execution_context = func.execution_context;
    // Outlining creates owners (the transport container and its element
    // reads). Completed drop plans belong to their original CFG and cannot
    // authorize those new owners. Both backend pipelines partition before the
    // terminal drop phase; reject an already lowered body without changing it.
    if func.ops.iter().any(is_drop_fact_marker_op) {
        return Err(SplitRefusal::Body(
            Box::new(func),
            Some(SplitRefusalReason::LoweredDropPlan),
        ));
    }
    let local_frame_owner = if execution_context == ExecutionContextPolicy::Local {
        let Some(owner) = split_local_frame_owner(&func.ops) else {
            // A staged module prologue can publish state and fail before frame
            // entry. Never hoist entry across it or discard its rollback path.
            return Err(SplitRefusal::Body(
                Box::new(func),
                Some(SplitRefusalReason::StagedModulePrologue),
            ));
        };
        Some(owner)
    } else {
        None
    };
    let chunk_execution_context = match execution_context {
        ExecutionContextPolicy::Local | ExecutionContextPolicy::Inherited => {
            ExecutionContextPolicy::Inherited
        }
        ExecutionContextPolicy::None => ExecutionContextPolicy::None,
    };
    // Keep the source immutable through every refusal. Only the body enters
    // partition/liveness planning; checked entry and its private failure tail
    // remain one ownership unit in the replacement Local stub.
    let all_ops = local_frame_owner
        .as_ref()
        .map_or(func.ops.as_slice(), |owner| owner.body_ops);
    let Some(top_level) = split_region_boundaries(all_ops) else {
        return Err(SplitRefusal::Body(
            Box::new(func),
            Some(SplitRefusalReason::UnbalancedRegions),
        ));
    };
    let name_index = SplitNameIndex::new(all_ops);
    // A transferred parameter is a binding the stub owns. It travels through
    // the split frame like any binding, so it is no chunk parameter.
    let transferred_parameters: BTreeSet<&str> = func
        .params
        .iter()
        .zip(&func.parameter_custody)
        .filter(|&(_, &custody)| custody == molt_ir::ParameterCustody::Transferred)
        .map(|(name, _)| name.as_str())
        .collect();
    let parameter_names = func
        .params
        .iter()
        .map(String::as_str)
        .filter(|name| !transferred_parameters.contains(name))
        .collect::<BTreeSet<_>>();

    // Every generated label reference is protected by the same range and
    // suffix-cloning authority, including exception and ordinary branch edges.

    // ---------------------------------------------------------------
    // 1. Find safe split points (indices where depth == 0).
    //    A split point is the index of the *first* op of a new chunk,
    //    i.e. the boundary falls just before that index.
    //
    //    Each target must remain in the referencing chunk, either retained
    //    with the original region or brought in as a balanced cloned suffix.
    // ---------------------------------------------------------------

    let mut label_positions = BTreeMap::new();
    for (offset, op) in all_ops.iter().enumerate() {
        if op.kind.is_verifier_label_definition()
            && op
                .value
                .is_none_or(|id| label_positions.insert(id, offset).is_some())
        {
            return Err(SplitRefusal::Body(
                Box::new(func),
                Some(SplitRefusalReason::MalformedControl),
            ));
        }
    }
    struct ControlReference {
        offset: usize,
        target: Option<usize>,
        earliest_remaining_target: usize,
    }
    // A cut cannot leave a jump on its right targeting a label on its left.
    // The minimum target of the remaining references answers this in one lookup,
    // including jumps from code beyond the next proposed chunk.
    let mut references = Vec::new();
    let mut earliest = all_ops.len();
    for (offset, op) in all_ops.iter().enumerate().rev() {
        if !op.kind.is_verifier_label_reference() {
            continue;
        }
        let Some(id) = split_control_target(op) else {
            return Err(SplitRefusal::Body(
                Box::new(func),
                Some(SplitRefusalReason::MalformedControl),
            ));
        };
        let target = label_positions.get(&id).copied();
        if let Some(target) = target {
            earliest = earliest.min(target);
        }
        references.push(ControlReference {
            offset,
            target,
            earliest_remaining_target: earliest,
        });
    }
    references.reverse();

    let last_value_return = all_ops.iter().rposition(simple_ir_return_has_value);
    let mut admitted_suffixes = BTreeMap::new();
    let is_forbidden = |end: usize, start: usize| -> bool {
        let after = references.partition_point(|r| r.offset < end);
        if references
            .get(after)
            .is_some_and(|r| r.earliest_remaining_target < end)
        {
            return true;
        }
        let first = references[..after].partition_point(|r| r.offset < start);
        let mut external = BTreeSet::new();
        for reference in &references[first..after] {
            let Some(target) = reference.target else {
                return true;
            };
            if target < start {
                return true;
            }
            if target >= end && external.insert(target) {
                // All edges to this target have the same chunk entry, definitions
                // and suffix. Validate that obligation once for the candidate.
                if !top_level[target]
                    || last_value_return.is_some_and(|last| last >= target)
                    || !name_index.live_names(target).all(|name| {
                        parameter_names.contains(name)
                            || name_index.is_live_before(name, start)
                            || name_index.is_defined_in(name, start, end)
                    })
                {
                    return true;
                }
            }
        }
        if let Some(&target) = external.first() {
            admitted_suffixes.insert((start, end), target);
        }
        false
    };

    // Split only at top-level statement boundaries. A raw depth==0 op index is
    // not sufficient: large class statements emit thousands of ops (method
    // FuncNew, CLASS_DEF, export, annotation wiring) without increasing
    // structured-control depth, so splitting at an arbitrary op boundary can
    // sever one logical statement across chunks.
    let statement_boundaries =
        (0..all_ops.len()).filter(|&idx| is_statement_boundary(all_ops, &top_level, idx));
    // One planner owns complete-statement packing and the hard source-op
    // limit. Control admission remains this function's shared authority.
    let Some(boundaries) =
        split_boundaries(all_ops.len(), max_ops, statement_boundaries, is_forbidden)
    else {
        let reason = largest_indivisible_span(all_ops, &top_level, max_ops);
        return Err(SplitRefusal::Body(Box::new(func), Some(reason)));
    };

    let chunk_names = (0..boundaries.len() - 1)
        .map(|index| split_chunk_name(&func.name, index))
        .collect::<Vec<_>>();
    if chunk_names
        .iter()
        .any(|name| occupied_function_names.contains(name))
    {
        return Err(SplitRefusal::OccupiedSymbol(Box::new(func), chunk_names));
    }

    // Payload shape selects the chunk transport algorithm, never the owner ABI.
    // A value-ABI function may now contain only empty returns; the stub retains
    // func.return_abi even when its chunks use the no-payload status protocol.
    let body_has_value_returns = all_ops.iter().any(simple_ir_return_has_value);
    // Every chunk of an owner without value returns speaks the status
    // protocol: each empty return becomes a stop status and the stub returns
    // at once, so an interior empty return needs no other transport. Value
    // returns, resumable bodies and checked frame owners keep the stricter
    // single-exit rule.
    let status_transport_covers_interior_returns = !body_has_value_returns
        && execution_context != ExecutionContextPolicy::Local
        && !all_ops
            .iter()
            .any(|op| op.kind == molt_ir::OpKind::StateSwitch);
    if !status_transport_covers_interior_returns {
        for (idx, op) in all_ops.iter().enumerate() {
            if op.kind.is_return_terminator() && idx + 1 != all_ops.len() {
                return Err(SplitRefusal::Body(
                    Box::new(func),
                    Some(SplitRefusalReason::InteriorReturn),
                ));
            }
        }
    }
    let mut occupied_names = split_collect_names(all_ops, &func.params);
    let frame_name = split_frame_name("__molt_split_frame", &mut occupied_names);
    let mut frame_names = BTreeSet::new();
    for &boundary in boundaries
        .iter()
        .skip(1)
        .take(boundaries.len().saturating_sub(2))
    {
        for name in name_index.live_names(boundary) {
            if name_index.is_defined_before(name, boundary) {
                frame_names.insert(name.to_string());
            }
        }
    }
    // The stub puts each transferred parameter that a chunk reads into the
    // frame, and the first chunk takes it from there.
    frame_names.extend(
        transferred_parameters
            .iter()
            .filter(|name| name_index.is_live_before(name, 0))
            .map(|name| name.to_string()),
    );
    let frame_slot_for: BTreeMap<String, usize> = frame_names
        .iter()
        .enumerate()
        .map(|(idx, name)| (name.clone(), idx))
        .collect();
    let uses_split_frame = !frame_slot_for.is_empty();
    let mut occupied_labels = func
        .ops
        .iter()
        .filter(|op| (op.kind).uses_function_label_id())
        .filter_map(|op| op.value)
        .collect::<BTreeSet<_>>();
    let mut next_synthetic_label = 0;
    let Some(exception_return_label) =
        split_label_id(&mut occupied_labels, &mut next_synthetic_label)
    else {
        return Err(SplitRefusal::Body(
            Box::new(func),
            Some(SplitRefusalReason::LabelSpaceExhausted),
        ));
    };

    struct ChunkPlan {
        name: String,
        return_protocol: ChunkReturnProtocol,
    }

    let mut chunks: Vec<FunctionIR> = Vec::new();
    let mut plans: Vec<ChunkPlan> = Vec::new();
    for i in 0..boundaries.len() - 1 {
        let start = boundaries[i];
        let end = boundaries[i + 1];
        let mut chunk_ops: Vec<OpIR> = all_ops[start..end].to_vec();
        let live_in: BTreeSet<String> = name_index
            .live_names(start)
            .filter(|name| frame_slot_for.contains_key(*name))
            .map(str::to_string)
            .collect();
        let live_out: BTreeSet<String> = name_index
            .live_names(end)
            .filter(|name| frame_slot_for.contains_key(*name))
            .map(str::to_string)
            .collect();

        // Collect label IDs defined in THIS chunk.
        let mut chunk_labels: std::collections::BTreeSet<i64> = chunk_ops
            .iter()
            .filter(|op| op.kind.is_verifier_label_definition())
            .filter_map(|op| op.value)
            .collect();

        // If the chunk references a shared exception/cleanup tail that starts
        // later in the original function, clone that suffix into the chunk so
        // every generated label-reference role stays valid after splitting.
        let mut normal_skip_label_for_cloned_suffix = None;
        // Nonterminal cuts were admitted against these exact bounds. The
        // terminal chunk has no later target and accordingly has no suffix.
        let suffix_clone_start = admitted_suffixes.get(&(start, end)).copied();
        if let Some(suffix_start) = suffix_clone_start {
            let Some(skip_label) = split_label_id(&mut occupied_labels, &mut next_synthetic_label)
            else {
                return Err(SplitRefusal::Body(
                    Box::new(func),
                    Some(SplitRefusalReason::LabelSpaceExhausted),
                ));
            };
            normal_skip_label_for_cloned_suffix = Some(skip_label);
            chunk_ops.push(OpIR {
                kind: molt_ir::OpKind::Jump,
                value: Some(skip_label),
                ..OpIR::new(molt_ir::OpKind::Jump)
            });
            chunk_ops.extend_from_slice(&all_ops[suffix_start..]);
            chunk_ops.push(OpIR {
                kind: molt_ir::OpKind::Label,
                value: Some(skip_label),
                ..OpIR::new(molt_ir::OpKind::Label)
            });
            chunk_labels = chunk_ops
                .iter()
                .filter(|op| op.kind.is_verifier_label_definition())
                .filter_map(|op| op.value)
                .collect();
            // A chunk within the hard limit keeps it with its tail. An
            // indivisible statement past the limit may carry a tail of at
            // most one budget.
            let hard_limit = max_ops.saturating_mul(2);
            let span = end - start;
            let limit = if span > hard_limit {
                span.saturating_add(max_ops)
            } else {
                hard_limit
            };
            if chunk_ops.len() > limit {
                return Err(SplitRefusal::Body(
                    Box::new(func),
                    Some(SplitRefusalReason::ChunkOverLimit),
                ));
            }
        }

        if chunk_ops.iter().any(|op| {
            split_control_target(op).is_some_and(|target_id| !chunk_labels.contains(&target_id))
        }) {
            return Err(SplitRefusal::Body(
                Box::new(func),
                Some(SplitRefusalReason::EscapingControl),
            ));
        }

        // The replacement stub is the sole Local frame owner. Chunks retain
        // source-line/locals work on the bound inherited context, but may never
        // create or destroy lifecycle state (including cloned cleanup tails).
        // The checked entry pair and its private failure tail were excluded
        // from body planning, so no entry guard can survive inside a chunk.
        if execution_context == ExecutionContextPolicy::Local {
            chunk_ops.retain(|op| op.kind != molt_ir::OpKind::TraceExit);
        }

        let chunk_name = chunk_names[i].clone();
        let terminal = if body_has_value_returns {
            if chunk_ops
                .last()
                .is_some_and(|op| op.kind.is_return_terminator())
            {
                chunk_ops.pop()
            } else {
                None
            }
        } else {
            chunk_ops =
                split_rewrite_void_terminals_to_status(chunk_ops, &mut occupied_names, false);
            None
        };
        let return_protocol = if !body_has_value_returns {
            ChunkReturnProtocol::ContinuationStatus
        } else if terminal.as_ref().is_some_and(simple_ir_return_has_value) {
            ChunkReturnProtocol::OwnerValue
        } else {
            ChunkReturnProtocol::Fallthrough
        };

        // Both return protocols share one frame-transport placement. Every
        // generated owner is analyzed with its new function's terminal drops.
        let mut chunk_prologue = Vec::new();
        if uses_split_frame {
            let stores =
                split_frame_store_ops(&frame_name, &frame_slot_for, &live_out, &mut occupied_names);
            if let Some(skip_label) = normal_skip_label_for_cloned_suffix {
                let Some(insert_idx) = chunk_ops.iter().position(|op| {
                    op.kind == molt_ir::OpKind::Jump && op.value == Some(skip_label)
                }) else {
                    return Err(SplitRefusal::Body(
                        Box::new(func),
                        Some(SplitRefusalReason::CloneInvariant),
                    ));
                };
                chunk_ops.splice(insert_idx..insert_idx, stores);
            } else {
                chunk_ops.extend(stores);
            }
            chunk_prologue.extend(split_frame_load_ops(
                &frame_name,
                &frame_slot_for,
                &live_in,
                &mut occupied_names,
            ));
        }
        chunk_prologue.extend(chunk_ops);
        chunk_ops = chunk_prologue;
        match return_protocol {
            ChunkReturnProtocol::ContinuationStatus => {
                chunk_ops.extend(split_status_return_ops(&mut occupied_names, true));
            }
            ChunkReturnProtocol::Fallthrough | ChunkReturnProtocol::OwnerValue => {
                chunk_ops.push(terminal.unwrap_or_else(|| OpIR {
                    kind: molt_ir::OpKind::RetVoid,
                    ..OpIR::new(molt_ir::OpKind::RetVoid)
                }));
            }
        }
        let mut chunk_params: Vec<String> = func
            .params
            .iter()
            .filter(|name| !transferred_parameters.contains(name.as_str()))
            .cloned()
            .collect();
        if uses_split_frame {
            chunk_params.push(frame_name.clone());
        }
        let chunk_param_types =
            split_param_types_for_names(&func.params, func.param_types.as_ref(), &chunk_params);
        chunks.push(FunctionIR {
            return_abi: return_protocol.return_abi(),
            name: chunk_name.clone(),
            module: func.module.clone(),
            params: chunk_params,
            ops: chunk_ops,
            param_types: chunk_param_types,
            source_file: func.source_file.clone(),
            is_extern: false,
            codegen_partition: true,
            frame_locals_exposed: false,
            entries_resolved: false,
            // A piece of a run-once body runs once: chunks keep the owner's
            // temperature, so splitting never trades size for speed.
            code_temperature: func.code_temperature,
            execution_kind: func.execution_kind,
            execution_context: chunk_execution_context,
            // A chunk is a transport, never a Python entry: it borrows every
            // parameter, and the stub's calls to it adopt nothing.
            parameter_custody: Vec::new(),
        });
        plans.push(ChunkPlan {
            name: chunk_name,
            return_protocol,
        });
    }

    // ---------------------------------------------------------------
    // 4. Build the stub parent function. Values defined in one chunk and read
    //    by later chunks travel through one explicit heap frame instead of
    //    relying on per-function entry defaults.
    // ---------------------------------------------------------------
    let mut stub_ops: Vec<OpIR> = Vec::new();
    if let Some(owner) = &local_frame_owner {
        stub_ops.extend_from_slice(owner.entry_ops);
    }
    if uses_split_frame {
        let mut frame_init_args = Vec::with_capacity(frame_slot_for.len());
        // `frame_slot_for` numbers `frame_names` in order. A transferred
        // parameter's slot starts with the argument itself.
        for name in &frame_names {
            if transferred_parameters.contains(name.as_str()) {
                frame_init_args.push(name.clone());
                continue;
            }
            let slot_init = split_frame_name("__molt_split_frame_init", &mut occupied_names);
            stub_ops.push(OpIR {
                kind: molt_ir::OpKind::ConstNone,
                out: Some(slot_init.clone()),
                ..OpIR::new(molt_ir::OpKind::ConstNone)
            });
            frame_init_args.push(slot_init);
        }
        stub_ops.push(OpIR {
            kind: molt_ir::OpKind::ListNew,
            args: Some(frame_init_args),
            out: Some(frame_name.clone()),
            ..OpIR::new(molt_ir::OpKind::ListNew)
        });
        stub_ops.push(OpIR {
            kind: molt_ir::OpKind::CheckException,
            value: Some(exception_return_label),
            ..OpIR::new(molt_ir::OpKind::CheckException)
        });
        // The frame now holds each transferred argument, so the stub's own
        // reference ends here and the chunk that takes it is its only owner.
        // If the allocation fails, the stub still owns the argument and its
        // exits release it.
        stub_ops.extend(
            frame_names
                .iter()
                .filter(|name| transferred_parameters.contains(name.as_str()))
                .map(|name| OpIR {
                    kind: molt_ir::OpKind::DelBoundary,
                    args: Some(vec![name.clone()]),
                    ..OpIR::new(molt_ir::OpKind::DelBoundary)
                }),
        );
    }
    for plan in &plans {
        let mut call_args: Vec<String> = func
            .params
            .iter()
            .filter(|name| !transferred_parameters.contains(name.as_str()))
            .cloned()
            .collect();
        if uses_split_frame {
            call_args.push(frame_name.clone());
        }
        let chunk_result_name =
            split_frame_name(plan.return_protocol.result_name_base(), &mut occupied_names);
        stub_ops.push(OpIR {
            kind: molt_ir::OpKind::CallInternal,
            s_value: Some(plan.name.clone()),
            args: Some(call_args),
            out: Some(chunk_result_name.clone()),
            passes_execution_context: chunk_execution_context == ExecutionContextPolicy::Inherited,
            ..OpIR::new(molt_ir::OpKind::CallInternal)
        });
        stub_ops.push(OpIR {
            kind: molt_ir::OpKind::CheckException,
            value: Some(exception_return_label),
            ..OpIR::new(molt_ir::OpKind::CheckException)
        });
        match plan.return_protocol {
            ChunkReturnProtocol::ContinuationStatus => {
                let Some(continue_label) =
                    split_label_id(&mut occupied_labels, &mut next_synthetic_label)
                else {
                    return Err(SplitRefusal::Body(
                        Box::new(func),
                        Some(SplitRefusalReason::LabelSpaceExhausted),
                    ));
                };
                stub_ops.push(OpIR {
                    kind: molt_ir::OpKind::BrIf,
                    args: Some(vec![chunk_result_name]),
                    value: Some(continue_label),
                    ..OpIR::new(molt_ir::OpKind::BrIf)
                });
                stub_ops.push(OpIR {
                    kind: molt_ir::OpKind::RetVoid,
                    ..OpIR::new(molt_ir::OpKind::RetVoid)
                });
                stub_ops.push(OpIR {
                    kind: molt_ir::OpKind::Label,
                    value: Some(continue_label),
                    ..OpIR::new(molt_ir::OpKind::Label)
                });
            }
            ChunkReturnProtocol::OwnerValue => stub_ops.push(OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec![chunk_result_name]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            }),
            ChunkReturnProtocol::Fallthrough => {}
        }
    }
    // Empty exits preserve the authored owner ABI. Final machine lowering
    // supplies its carrier, without synthetic payloads in the split IR.
    stub_ops.push(OpIR {
        kind: molt_ir::OpKind::RetVoid,
        ..OpIR::new(molt_ir::OpKind::RetVoid)
    });
    stub_ops.push(OpIR {
        kind: molt_ir::OpKind::Label,
        value: Some(exception_return_label),
        ..OpIR::new(molt_ir::OpKind::Label)
    });
    stub_ops.push(OpIR {
        kind: molt_ir::OpKind::RetVoid,
        ..OpIR::new(molt_ir::OpKind::RetVoid)
    });
    if execution_context == ExecutionContextPolicy::Local {
        stub_ops = split_insert_local_frame_exits(stub_ops);
    }
    if let Some(owner) = &local_frame_owner {
        // Preserve the original failed-attempt return (including ret_void for
        // value-returning bodies). Its exit already exists, so append only
        // after synthesizing exits for the stub's body-return paths.
        stub_ops.extend_from_slice(owner.failure_tail);
    }

    let stub = FunctionIR {
        return_abi: func.return_abi,
        name: func.name,
        module: func.module,
        params: func.params,
        ops: stub_ops,
        param_types: func.param_types,
        source_file: func.source_file,
        is_extern: false,
        codegen_partition: true,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: func.code_temperature,
        execution_kind: func.execution_kind,
        execution_context,
        // The stub is the callable entry: it keeps the source's custody.
        parameter_custody: func.parameter_custody,
    };

    for chunk in &chunks {
        if let Err(detail) = verify_split_function_def_use(chunk) {
            panic!("megafunction split produced invalid chunk IR: {detail}");
        }
        if uses_split_frame
            && let Err(detail) = verify_split_frame_ops(chunk, &frame_name, &frame_slot_for)
        {
            panic!("megafunction split produced invalid frame transport: {detail}");
        }
    }
    if let Err(detail) = verify_split_function_def_use(&stub) {
        panic!("megafunction split produced invalid stub IR: {detail}");
    }
    for function in std::iter::once(&stub).chain(&chunks) {
        molt_ir::ir::validate_function_transport_contract(function)
            .unwrap_or_else(|detail| panic!("megafunction split produced invalid body: {detail}"));
    }

    occupied_function_names.extend(chunk_names);
    Ok((stub, chunks))
}

/// Apply megafunction splitting to all oversized functions in the IR.
///
/// Call this before the main compilation loop so that the chunk functions
/// are present in `ir.functions` and will be compiled normally.
pub fn split_megafunctions(
    environment: &BackendEnvironment,
    ir: &mut SimpleIR,
) -> BTreeMap<FunctionId, FunctionId> {
    split_megafunctions_with_filter(environment, ir, |_| true)
}

pub fn split_megafunctions_with_filter(
    environment: &BackendEnvironment,
    ir: &mut SimpleIR,
    should_split: impl Fn(&FunctionIR) -> bool,
) -> BTreeMap<FunctionId, FunctionId> {
    split_megafunctions_at_limit(ir, max_function_ops(environment), None, should_split)
}

pub fn max_function_ops(environment: &BackendEnvironment) -> usize {
    environment
        .var(BackendEnv::MOLT_MAX_FUNCTION_OPS)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_MAX_FUNCTION_OPS)
}

pub(crate) fn split_megafunctions_at_limit(
    ir: &mut SimpleIR,
    max_ops: usize,
    entries: Option<&[Option<CompiledExecutionEntry>]>,
    should_split: impl Fn(&FunctionIR) -> bool,
) -> BTreeMap<FunctionId, FunctionId> {
    split_megafunctions_with_custody(
        ir,
        max_ops,
        entries,
        |_, function| should_split(function),
        |_, _| {},
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SourceSplitOutcome {
    Replaced,
    /// This rejection survives symbol-preserving row projection. A chunk
    /// symbol collision is deliberately excluded: the symbol may disappear.
    RefusedBody,
}

/// A source split's complete reads of the occupied-name table. An unchanged
/// body can reuse its split only when replay sees the same answers in order.
#[derive(Clone)]
pub struct SourceSplitNames(Vec<(String, bool)>);

impl SourceSplitNames {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn matches(&self, occupied: &BTreeSet<String>) -> bool {
        self.0
            .iter()
            .all(|(name, exists)| occupied.contains(name) == *exists)
    }

    pub fn retained_bytes(&self) -> usize {
        self.0.capacity() * std::mem::size_of::<(String, bool)>()
            + self
                .0
                .iter()
                .map(|(name, _)| name.capacity())
                .sum::<usize>()
    }
}

pub struct SourceSplit {
    pub body: FunctionIR,
    pub chunks: Vec<FunctionIR>,
    pub outcome: Option<SourceSplitOutcome>,
    pub names: SourceSplitNames,
}

/// Split one body in its enclosing document's order. Appended IDs are in
/// that document's scope even when another owner supplies the other bodies.
pub fn prepare_source_split(
    function: FunctionIR,
    entry: Option<CompiledExecutionEntry>,
    max_ops: usize,
    occupied: &mut BTreeSet<String>,
    first_chunk: usize,
) -> SourceSplit {
    let operation_count = function.ops.len();
    if operation_count <= max_ops {
        return SourceSplit {
            body: function,
            chunks: Vec::new(),
            outcome: None,
            names: SourceSplitNames(Vec::new()),
        };
    }
    match plan_large_function_split(function, entry, max_ops, occupied) {
        Ok((mut body, chunks)) => {
            eprintln!(
                "MOLT_BACKEND: split `{}` ({} ops) into {} chunks",
                body.name,
                operation_count,
                chunks.len()
            );
            let mut next = first_chunk;
            for op in body
                .ops
                .iter_mut()
                .filter(|op| op.kind == molt_ir::OpKind::CallInternal)
            {
                op.callee = Some(molt_ir::FunctionId::from_index(next));
                op.s_value = None;
                next += 1;
            }
            assert_eq!(next - first_chunk, chunks.len(), "one stub call per chunk");
            let names = SourceSplitNames(
                chunks
                    .iter()
                    .map(|chunk| (chunk.name.clone(), false))
                    .collect(),
            );
            SourceSplit {
                body,
                chunks,
                outcome: Some(SourceSplitOutcome::Replaced),
                names,
            }
        }
        Err(SplitRefusal::Body(function, reason)) => {
            if let Some(reason) = reason {
                eprintln!(
                    "MOLT_BACKEND: kept `{}` ({} ops) whole: {reason:?}",
                    function.name, operation_count,
                );
            }
            SourceSplit {
                body: *function,
                chunks: Vec::new(),
                outcome: Some(SourceSplitOutcome::RefusedBody),
                names: SourceSplitNames(Vec::new()),
            }
        }
        Err(SplitRefusal::OccupiedSymbol(function, candidates)) => SourceSplit {
            body: *function,
            chunks: Vec::new(),
            outcome: None,
            names: SourceSplitNames(
                candidates
                    .into_iter()
                    .map(|name| {
                        let exists = occupied.contains(&name);
                        (name, exists)
                    })
                    .collect(),
            ),
        },
    }
}

pub fn split_megafunctions_with_custody(
    ir: &mut SimpleIR,
    max_ops: usize,
    entries: Option<&[Option<CompiledExecutionEntry>]>,
    should_split: impl Fn(molt_ir::FunctionId, &FunctionIR) -> bool,
    report: impl FnMut(molt_ir::FunctionId, SourceSplitOutcome),
) -> BTreeMap<FunctionId, FunctionId> {
    split_megafunctions_observing(ir, max_ops, entries, should_split, report, |_, _| {})
}

pub fn split_megafunctions_observing(
    ir: &mut SimpleIR,
    max_ops: usize,
    entries: Option<&[Option<CompiledExecutionEntry>]>,
    should_split: impl Fn(molt_ir::FunctionId, &FunctionIR) -> bool,
    mut report: impl FnMut(molt_ir::FunctionId, SourceSplitOutcome),
    mut observe_names: impl FnMut(&str, SourceSplitNames),
) -> BTreeMap<FunctionId, FunctionId> {
    let mut split_sources = BTreeMap::new();
    let mut new_functions: Vec<FunctionIR> = Vec::new();
    let old_functions = std::mem::take(&mut ir.functions);
    // Each stub keeps its row; chunks are appended rows, so no existing id
    // moves (HF-847 slice 1, I4).
    let base = old_functions.len();
    let mut appended: Vec<FunctionIR> = Vec::new();
    let mut occupied_function_names = old_functions
        .iter()
        .map(|function| function.name.clone())
        .collect::<BTreeSet<_>>();

    for (index, func) in old_functions.into_iter().enumerate() {
        let id = molt_ir::FunctionId::from_index(index);
        if !should_split(id, &func) {
            new_functions.push(func);
            continue;
        }
        let entry = if func.ops.len() > max_ops {
            entries.map_or_else(|| compiled_entry(&func), |entries| entries[index])
        } else {
            None
        };
        let first_chunk = base + appended.len();
        let split = prepare_source_split(
            func,
            entry,
            max_ops,
            &mut occupied_function_names,
            first_chunk,
        );
        if let Some(outcome) = split.outcome {
            report(id, outcome);
        }
        observe_names(&split.body.name, split.names);
        for index in first_chunk..first_chunk + split.chunks.len() {
            split_sources.insert(FunctionId::from_index(index), id);
        }
        new_functions.push(split.body);
        appended.extend(split.chunks);
    }

    new_functions.extend(appended);
    ir.functions = new_functions;
    // Callee IDs in the outlined body still index the original document.
    // Only the assembled rows can verify those edges and new stub calls.
    if !split_sources.is_empty() {
        molt_ir::ir::validate_program_transport_contract(ir).unwrap_or_else(|detail| {
            panic!("megafunction split produced invalid linkage: {detail}")
        });
    }
    split_sources
}
