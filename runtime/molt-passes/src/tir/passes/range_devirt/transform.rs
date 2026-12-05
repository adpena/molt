use molt_ir::deterministic_hash::HashSet;

use crate::tir::blocks::{BlockId, LoopBreakKind, LoopRole, Terminator};
use crate::tir::function::TirFunction;
use crate::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::{TirValue, ValueId};

use super::super::PassStats;
use super::candidate::{RangeBounds, RangeLoopCandidate};

/// Devirtualize one range loop. The step's item becomes a header counter
/// that starts at the range's start on every entry and advances by the step
/// on every latch; the step becomes the comparison that continues the loop
/// while the counter is short of the stop. Returns the increment and the
/// block whose start it belongs at; the caller inserts it after every
/// candidate's in-place rewrite, so no candidate's coordinates move.
pub(super) fn apply_transform(
    func: &mut TirFunction,
    c: &RangeLoopCandidate,
    stats: &mut PassStats,
) -> (BlockId, TirOp) {
    let [start_val, stop_val, step_val] = match c.bounds {
        RangeBounds::Constructor { arguments, .. } => arguments,
        RangeBounds::UniformTuple(values) => values.map(|value| {
            let id = func.fresh_value();
            func.value_types.insert(id, TirType::I64);
            let mut literal = TirOp::new(OpCode::ConstInt, vec![], vec![id]);
            literal.attrs.insert("value".into(), AttrValue::Int(value));
            func.blocks
                .get_mut(&func.entry_block)
                .expect("function entry")
                .ops
                .push(literal);
            stats.ops_added += 1;
            id
        }),
    };
    let step = &c.step;
    let counter = step.item;
    let cond = step.done;
    func.value_types.insert(counter, TirType::I64);
    func.value_types.insert(cond, TirType::Bool);

    // The step is the loop test: continue while the counter is short of the
    // stop. Its done flag's id names the comparison.
    let cmp_opcode = if c.step_const < 0 {
        OpCode::Gt
    } else {
        OpCode::Lt
    };
    {
        let block = func.blocks.get_mut(&step.step_block).expect("step block");
        let span = block.ops[step.step_index].source_span;
        block.ops[step.step_index] = TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: cmp_opcode,
            operands: vec![counter, stop_val],
            results: vec![cond],
            attrs: AttrDict::default(),
            source_span: span,
        };
    }
    stats.values_changed += 1;

    // The test's polarity flips: true now continues into the body.
    if let Some(test) = func.blocks.get_mut(&step.test)
        && let Terminator::CondBranch {
            then_block,
            then_args,
            else_block,
            else_args,
            ..
        } = &mut test.terminator
    {
        std::mem::swap(then_block, else_block);
        std::mem::swap(then_args, else_args);
    }
    if func.loop_roles.get(&step.header) == Some(&LoopRole::LoopHeader)
        && (step.test == step.header || func.loop_cond_blocks.get(&step.header) == Some(&step.test))
    {
        func.loop_break_kinds
            .insert(step.header, LoopBreakKind::BreakIfFalse);
    }

    func.blocks
        .get_mut(&step.header)
        .expect("loop header")
        .args
        .push(TirValue {
            id: counter,
            ty: TirType::I64,
        });

    // The body's entry advances the counter, so every latch passes the
    // next value and no latch gains an operation (a latch's async-work poll
    // stays its last action); every other edge into the header (the loop's
    // entries) restarts it.
    let next = func.fresh_value();
    func.value_types.insert(next, TirType::I64);
    let latches: HashSet<BlockId> = step.latches.iter().copied().collect();
    let mut preds: Vec<BlockId> = func
        .blocks
        .iter()
        .filter(|(_, block)| block.terminator.has_successor(step.header))
        .map(|(&id, _)| id)
        .collect();
    preds.sort_unstable();
    for pred in preds {
        let carried = if latches.contains(&pred) {
            next
        } else {
            start_val
        };
        func.blocks
            .get_mut(&pred)
            .expect("header predecessor")
            .terminator
            .for_each_edge_mut(|target, args| {
                if *target == step.header {
                    args.push(carried);
                }
            });
    }
    // A unit step stops at the bound itself. An indexed selection also proved
    // the entire counter interval, including the update after its last item.
    let mut attrs = AttrDict::default();
    if matches!(c.step_const, 1 | -1) || matches!(c.bounds, RangeBounds::UniformTuple(_)) {
        attrs.insert("no_signed_wrap".to_string(), AttrValue::Bool(true));
    }
    stats.ops_added += 1;
    (
        step.next,
        TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Add,
            operands: vec![counter, step_val],
            results: vec![next],
            attrs,
            source_span: None,
        },
    )
}

/// Remove `value`'s producer when no operation or terminator reads `value`.
pub(super) fn remove_if_unused(func: &mut TirFunction, value: ValueId, stats: &mut PassStats) {
    let read = func.blocks.values().any(|block| {
        block.ops.iter().any(|op| op.operands.contains(&value)) || {
            let mut used = false;
            block.terminator.for_each_value(|v| used |= v == value);
            used
        }
    });
    if read {
        return;
    }
    for block in func.blocks.values_mut() {
        if let Some(index) = block.ops.iter().position(|op| op.results == [value]) {
            block.ops.remove(index);
            stats.ops_removed += 1;
            return;
        }
    }
}
