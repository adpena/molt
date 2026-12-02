//! Loops over a function-built tuple become one copy of the body per item.
//!
//! A tuple is immutable and its iterator yields its items in order, so a
//! `for it in t` whose `t` the function builds from SSA values
//! (`BuildTuple`, or the frontend's `tuple_new` carrier, as a fused
//! `*iterables` parameter is) runs its body once per item with `it` bound to
//! that item. Unrolling makes each item's producer visible to the copy that
//! reads it: after generator fusion, `chain(range(a), range(b))` becomes two
//! inner loops, each over a known range, which `range_devirt` then turns into
//! counted loops with no runtime call per element.
//!
//! The loop is a [`StepLoop`] (`iterator_loop`): its one step advances the
//! tuple's iterator, and nothing else advances or reads that iterator. The
//! transform:
//!
//! ```text
//!   copy k (k < N):  H_k .. S_k: item = Copy(t[k]); D_k: br next_k;
//!                    latches_k -> H_{k+1}
//!   copy N:          H_N .. S_N: done; D_N: br exit  (the loop's last test)
//!   entries          -> H_0
//! ```
//!
//! Each copy keeps every operation of the body, its exception observations
//! and their targets, its `break` edges to the loop's exits and its nested
//! loops; the shared SSA updater (`ssa_update`) then gives every use after
//! the loop the definition that reaches it (a handler that several copies
//! reach by exception edges takes it as the edge's payload, which the
//! representation plan selects like any block argument), and the original
//! loop is retired. The tuple and its iterator are kept: a frame state may bind
//! them, and neither can change.
//!
//! Placement follows code temperature (`fast_path_expansion::FastPathBlocks`):
//! only a loop in code where fast paths pay is unrolled. The bound is
//! [`MAX_UNROLL_ITEMS`] items and [`MAX_UNROLLED_OPS`] operations in all
//! copies: a `*args` forwarding chain or a short literal tuple fits, and
//! code size grows by at most the copies of one bounded body.

use crate::tir::op_kinds_generated::ProofKind;
use molt_ir::backend_environment::{self as backend_env, BackendEnv};
use molt_ir::deterministic_hash::HashSet;

use super::PassStats;
use super::fast_path_expansion::FastPathBlocks;
use super::iterator_loop::{StepLoop, StepLoopFacts, exception_targets};
use super::ownership_lattice_min::Replacements;
use super::region_clone::RegionClone;
use crate::tir::blocks::{BlockId, LoopRole, Terminator};
use crate::tir::dominators::executable_reachable_blocks;
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::{
    opcode_is_exception_handler_region_table, opcode_is_state_machine_table,
};
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::ssa_update::{self, RepairRefusal, Variable};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

/// The most items a tuple loop may unroll.
pub const MAX_UNROLL_ITEMS: usize = 4;

/// The most operations all copies of one loop may hold together.
pub const MAX_UNROLLED_OPS: usize = 4096;

/// Unrolls per function per pipeline run; each one recomputes the loop facts.
const MAX_UNROLLS: usize = 8;

/// Why a tuple loop keeps its iterator (`TIR_OPT_STATS=1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    /// The loop is in code where fast paths do not pay.
    ColdCode,
    /// The tuple has more than [`MAX_UNROLL_ITEMS`] items.
    TooManyItems(usize),
    /// The copies would exceed [`MAX_UNROLLED_OPS`] operations.
    TooLarge(usize),
    /// The loop header is the function's entry.
    EntryHeader,
    /// An exception edge targets a block of the loop.
    ExceptionTarget,
    /// The loop holds a handler region or a suspension point.
    HandlerRegion,
    /// A nested loop of the body carries structured loop metadata.
    NestedLoopMetadata,
    /// A block outside the loop branches into its body.
    ForeignEdge,
    /// The SSA updater refused the joins after the loop.
    Repair(RepairRefusal),
    /// Retiring the original loop would leave a dangling edge or root.
    Retention,
}

/// The unroll of one loop, admitted by [`plan`].
struct Plan {
    step: StepLoop,
    items: Vec<ValueId>,
    region: HashSet<BlockId>,
    /// The loop's unreachable structured end marker, retired with it.
    end_marker: Option<BlockId>,
}

pub fn run(func: &mut TirFunction) -> PassStats {
    let mut stats = PassStats {
        name: "tuple_unroll",
        ..Default::default()
    };
    if !func
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .any(|op| op.opcode == OpCode::IterNextUnboxed)
    {
        return stats;
    }
    let report = backend_env::var(BackendEnv::TIR_OPT_STATS).as_deref() == Ok("1");
    let mut lines: Vec<String> = Vec::new();
    let mut refusals: Vec<String> = Vec::new();
    for _ in 0..MAX_UNROLLS {
        refusals.clear();
        let facts = StepLoopFacts::compute(func);
        let placement = FastPathBlocks::of(func, || &facts.loops);
        let mut unrolled = false;
        for step in facts.step_loops(func) {
            let Some(items) = tuple_items(func, &facts, &step) else {
                continue;
            };
            let line = source_line(func, &step);
            let outcome = plan(func, &facts, &placement, step, items).and_then(|plan| {
                let count = plan.items.len();
                unroll(func, &plan).map(|added| (count, added))
            });
            match outcome {
                Ok((count, added)) => {
                    stats.ops_added += added;
                    stats.values_changed += 1;
                    lines.push(format!(
                        "[tuple_unroll] {} line {line}: unrolled {count} items ({added} ops)",
                        func.name
                    ));
                    unrolled = true;
                    break;
                }
                Err(refusal) => refusals.push(format!(
                    "[tuple_unroll] {} line {line}: loop kept ({refusal:?})",
                    func.name
                )),
            }
        }
        if !unrolled {
            break;
        }
    }
    if report && (!lines.is_empty() || !refusals.is_empty()) {
        let mut text = lines.join("\n");
        for refusal in &refusals {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(refusal);
        }
        eprintln!("{text}");
    }
    stats
}

fn source_line(func: &TirFunction, step: &StepLoop) -> String {
    match func.blocks[&step.step_block].ops[step.step_index]
        .attrs
        .get("_source_line")
    {
        Some(AttrValue::Int(line)) => line.to_string(),
        _ => "?".to_string(),
    }
}

/// The items of the tuple a step loop iterates, when the function builds it.
fn tuple_items(func: &TirFunction, facts: &StepLoopFacts, step: &StepLoop) -> Option<Vec<ValueId>> {
    let op = facts.def_use.root_op(func, step.iterable)?;
    match op.fresh_container()? {
        crate::tir::ops::FreshContainer::Tuple(items) => Some(items.to_vec()),
        crate::tir::ops::FreshContainer::Dict(_) | crate::tir::ops::FreshContainer::Set(_) => None,
    }
}

fn plan(
    func: &TirFunction,
    facts: &StepLoopFacts,
    placement: &FastPathBlocks,
    step: StepLoop,
    items: Vec<ValueId>,
) -> Result<Plan, Refusal> {
    let header = step.header;
    if !placement.contains(header) {
        return Err(Refusal::ColdCode);
    }
    if items.len() > MAX_UNROLL_ITEMS {
        return Err(Refusal::TooManyItems(items.len()));
    }
    if header == func.entry_block {
        return Err(Refusal::EntryHeader);
    }
    let region = facts.body(header).clone();
    let ops: usize = region
        .iter()
        .map(|block| func.blocks[block].ops.len())
        .sum();
    let total = ops * (items.len() + 1);
    if total > MAX_UNROLLED_OPS {
        return Err(Refusal::TooLarge(total));
    }
    if exception_targets(func)
        .iter()
        .any(|target| region.contains(target))
    {
        return Err(Refusal::ExceptionTarget);
    }
    if region.iter().any(|block| {
        func.blocks[block].ops.iter().any(|op| {
            opcode_is_exception_handler_region_table(op.opcode)
                || opcode_is_state_machine_table(op.opcode)
        })
    }) {
        return Err(Refusal::HandlerRegion);
    }
    // Only the unrolled loop's own structured description may name its
    // blocks; it is retired with the loop.
    let nested = func
        .loop_roles
        .keys()
        .chain(func.loop_break_kinds.keys())
        .any(|block| *block != header && region.contains(block))
        || func
            .loop_pairs
            .iter()
            .chain(&func.loop_cond_blocks)
            .any(|(owner, target)| {
                *owner != header && (region.contains(owner) || region.contains(target))
            });
    if nested {
        return Err(Refusal::NestedLoopMetadata);
    }
    let reachable = executable_reachable_blocks(func);
    let end_marker = func
        .loop_pairs
        .get(&header)
        .copied()
        .filter(|end| !reachable.contains(end) && !region.contains(end));
    if func
        .loop_pairs
        .get(&header)
        .is_some_and(|end| end_marker != Some(*end) && !region.contains(end))
    {
        return Err(Refusal::NestedLoopMetadata);
    }
    for (id, block) in &func.blocks {
        if region.contains(id) || Some(*id) == end_marker {
            continue;
        }
        if block
            .terminator
            .successors()
            .iter()
            .any(|target| *target != header && region.contains(target))
        {
            return Err(Refusal::ForeignEdge);
        }
    }
    Ok(Plan {
        step,
        items,
        region,
        end_marker,
    })
}

/// Unroll `plan`'s loop; on refusal the function is left as it was.
fn unroll(func: &mut TirFunction, plan: &Plan) -> Result<usize, Refusal> {
    let snapshot = func.clone();
    let outcome = unroll_from(func, &snapshot, plan);
    if outcome.is_err() {
        *func = snapshot;
    }
    outcome
}

/// Insert `(u_0, .., u_n) = UnpackSequence(t)` right after the `GetIter`
/// that made `iterator` (and after the frame bracket that closes around it),
/// and return the `u_k`. `t` is the tuple the function built from `items`, so
/// the unpack cannot raise or run Python: it carries the nothrow proof.
fn unpack_items(func: &mut TirFunction, iterator: ValueId, items: &[ValueId]) -> Vec<ValueId> {
    if items.is_empty() {
        return Vec::new();
    }
    let (block, index, tuple) = func
        .blocks
        .iter()
        .find_map(|(&id, body)| {
            body.ops
                .iter()
                .position(|op| op.results == [iterator])
                .map(|index| (id, index, body.ops[index].operands[0]))
        })
        .expect("a step loop's iterator has a constructor");
    let results: Vec<ValueId> = items
        .iter()
        .map(|item| {
            let result = func.fresh_value();
            if let Some(ty) = func.value_types.get(item).cloned() {
                func.value_types.insert(result, ty);
            }
            result
        })
        .collect();
    let mut unpack = TirOp::new(OpCode::UnpackSequence, vec![tuple], results.clone());
    unpack.attrs.insert(
        "value".into(),
        AttrValue::Int(i64::try_from(items.len()).expect("a bounded tuple")),
    );
    unpack.mark_proof(ProofKind::Nothrow);
    let ops = &mut func.blocks.get_mut(&block).expect("constructor block").ops;
    let mut at = index + 1;
    while ops.get(at).is_some_and(|op| {
        op.runtime == Some(molt_ir::runtime_fn_generated::RuntimeFn::SplicedFramePop)
    }) {
        at += 1;
    }
    unpack.source_span = ops[index].source_span;
    ops.insert(at, unpack);
    results
}

fn unroll_from(
    func: &mut TirFunction,
    snapshot: &TirFunction,
    plan: &Plan,
) -> Result<usize, Refusal> {
    let step = &plan.step;
    let mut blocks: Vec<BlockId> = plan.region.iter().copied().collect();
    blocks.sort_unstable();
    let count = plan.items.len();
    // The copies read their items from one unpack of the live tuple, placed
    // where the iterator is made: a tuple builder absorbs its items'
    // references, so an item is alive only while the tuple is, and the
    // unpack hands each copy a reference of its own (as the step did).
    let items = unpack_items(func, step.iterator, &plan.items);
    let copies: Vec<RegionClone> = (0..=count)
        .map(|_| RegionClone::install(func, snapshot, &blocks))
        .collect();
    let added = copies.iter().map(|copy| copy.ops_added).sum();

    // Each copy's step yields its item; the last copy's step finds the
    // tuple exhausted and leaves through the loop's exit.
    let mut replacements = Replacements::new(func);
    for (k, copy) in copies.iter().enumerate() {
        let item = copy.value(step.item);
        let done = copy.value(step.done);
        let ops = &mut func
            .blocks
            .get_mut(&copy.blocks[&step.step_block])
            .expect("cloned step block")
            .ops;
        replacements.record(&ops[step.step_index]);
        let span = ops[step.step_index].source_span;
        let produced = match items.get(k) {
            Some(&value) => TirOp::new(OpCode::Copy, vec![value], vec![item]),
            None => TirOp::new(OpCode::ConstNone, vec![], vec![item]),
        };
        let mut flag = TirOp::new(OpCode::ConstBool, vec![], vec![done]);
        flag.attrs
            .insert("value".into(), AttrValue::Bool(k == count));
        let produced = TirOp {
            source_span: span,
            ..produced
        };
        ops.splice(step.step_index..=step.step_index, [produced, flag]);
        match plan.items.get(k).and_then(|v| snapshot.value_types.get(v)) {
            Some(ty) => func.value_types.insert(item, ty.clone()),
            None => func.value_types.remove(&item),
        };
        func.value_types.insert(done, TirType::Bool);

        let test = func
            .blocks
            .get_mut(&copy.blocks[&step.test])
            .expect("cloned test block");
        let Terminator::CondBranch {
            then_block,
            then_args,
            else_block,
            else_args,
            ..
        } = test.terminator.clone()
        else {
            unreachable!("a step loop's test is a conditional branch");
        };
        test.terminator = if k < count {
            Terminator::Branch {
                target: else_block,
                args: else_args,
            }
        } else {
            Terminator::Branch {
                target: then_block,
                args: then_args,
            }
        };
        if k < count {
            let from = copy.blocks[&step.header];
            let to = copies[k + 1].blocks[&step.header];
            for latch in &step.latches {
                func.blocks
                    .get_mut(&copy.blocks[latch])
                    .expect("cloned latch")
                    .terminator
                    .for_each_edge_mut(|target, _| {
                        if *target == from {
                            *target = to;
                        }
                    });
            }
        }
    }

    // Every entry of the loop enters the first copy.
    let first = copies[0].blocks[&step.header];
    for id in snapshot.blocks.keys() {
        if plan.region.contains(id) || Some(*id) == plan.end_marker {
            continue;
        }
        func.blocks
            .get_mut(id)
            .expect("snapshot block")
            .terminator
            .for_each_edge_mut(|target, _| {
                if *target == step.header {
                    *target = first;
                }
            });
    }

    // Every use after the loop reads the copy that reaches it.
    let mut variables: Vec<Variable> = copies[0]
        .definitions
        .iter()
        .map(|(value, ty)| Variable {
            names: std::iter::once(*value)
                .chain(copies.iter().map(|copy| copy.value(*value)))
                .collect(),
            ty: ty.clone(),
        })
        .collect();
    variables.sort_by_key(|variable| variable.names[0].0);
    ssa_update::repair_with_exception_payloads(func, &variables).map_err(Refusal::Repair)?;
    replacements.finish(func, None);

    // Retire the original loop, its end marker, and the copies' blocks no
    // path reaches (the last copy's body).
    if func.loop_roles.get(&step.header) == Some(&LoopRole::LoopHeader)
        || func.loop_pairs.contains_key(&step.header)
        || func.loop_break_kinds.contains_key(&step.header)
        || func.loop_cond_blocks.contains_key(&step.header)
    {
        func.retire_loop_metadata(step.header);
    }
    let reachable = executable_reachable_blocks(func);
    let cloned: HashSet<BlockId> = copies
        .iter()
        .flat_map(|copy| copy.blocks.values().copied())
        .collect();
    let retained: HashSet<BlockId> = func
        .blocks
        .keys()
        .copied()
        .filter(|id| {
            !plan.region.contains(id)
                && Some(*id) != plan.end_marker
                && (!cloned.contains(id) || reachable.contains(id))
        })
        .collect();
    // A dead block outside the loop may still name a retired value: the
    // updater renames only executable uses.
    let retired: HashSet<ValueId> = func
        .blocks
        .iter()
        .filter(|(id, _)| !retained.contains(id))
        .flat_map(|(_, block)| {
            block
                .args
                .iter()
                .map(|arg| arg.id)
                .chain(block.ops.iter().flat_map(|op| op.results.iter().copied()))
        })
        .collect();
    let dangling = retained.iter().any(|id| {
        let block = &func.blocks[id];
        let mut named = block
            .ops
            .iter()
            .any(|op| op.operands.iter().any(|v| retired.contains(v)));
        block
            .terminator
            .for_each_value(|v| named |= retired.contains(&v));
        named
    });
    if dangling {
        return Err(Refusal::Retention);
    }
    func.retain_blocks(&retained)
        .map_err(|_| Refusal::Retention)?;
    Ok(added)
}

#[cfg(test)]
#[path = "tuple_unroll_tests.rs"]
mod tests;
