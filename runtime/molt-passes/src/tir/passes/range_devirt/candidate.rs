use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::{RangeDevirtRole, opcode_range_devirt_role_table};
use crate::tir::ops::{AttrValue, OpCode};
use crate::tir::values::ValueId;

use super::super::iterator_loop::{StepLoop, StepLoopFacts};

/// A loop whose one step reads a range iterator ready for devirtualization.
pub(super) struct RangeLoopCandidate {
    pub(super) step: StepLoop,
    /// The `range_new` result the iterator iterates.
    pub(super) range: ValueId,
    /// Range arguments: start, stop, step.
    pub(super) start_val: ValueId,
    pub(super) stop_val: ValueId,
    pub(super) step_val: ValueId,
    /// The step: a nonzero constant.
    pub(super) step_const: i64,
}

/// Every step loop (`iterator_loop`) whose iterator iterates a `range_new`
/// with a nonzero constant step. The range object and its iterator may keep
/// other uses: a range never changes, and nothing but the step advances the
/// iterator.
pub(super) fn find_candidates(func: &TirFunction) -> Vec<RangeLoopCandidate> {
    if !func.blocks.values().flat_map(|block| &block.ops).any(|op| {
        opcode_range_devirt_role_table(op.opcode) == RangeDevirtRole::NextUnboxedCandidate
    }) {
        return Vec::new();
    }
    let facts = StepLoopFacts::compute(func);
    facts
        .step_loops(func)
        .into_iter()
        .filter_map(|step| {
            let range_op = facts.def_use.root_op(func, step.iterable)?;
            if opcode_range_devirt_role_table(range_op.opcode)
                != RangeDevirtRole::RangeCallCandidate
            {
                return None;
            }
            let call = range_op.builtin_call()?;
            if call.wire_kind != molt_ir::OpKind::RangeNew || range_op.results.len() != 1 {
                return None;
            }
            // The source primitive already materialized all three bounds.
            let &[start_val, stop_val, step_val] = call.arguments else {
                return None;
            };
            // The step's sign picks the comparison, and a zero step must still
            // raise from `range_new`.
            let step_const = facts
                .def_use
                .root_op(func, step_val)
                .filter(|op| op.opcode == OpCode::ConstInt)
                .and_then(|op| match op.attrs.get("value") {
                    Some(AttrValue::Int(value)) => Some(*value),
                    _ => None,
                })
                .filter(|step| *step != 0)?;
            Some(RangeLoopCandidate {
                range: range_op.results[0],
                step,
                start_val,
                stop_val,
                step_val,
                step_const,
            })
        })
        .collect()
}
