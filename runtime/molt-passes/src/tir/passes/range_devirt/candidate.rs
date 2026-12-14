use crate::tir::function::TirFunction;
use crate::tir::numeric_facts::{IntRange, affine_iv_hull, python_range_len};
use crate::tir::op_kinds_generated::{RangeDevirtRole, opcode_range_devirt_role_table};
use crate::tir::ops::{FreshContainer, OpCode, TirOp};
use crate::tir::type_refine::{ExactScalarPlan, exact_scalar_map_from_plan};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;
use molt_ir::deterministic_hash::HashMap;
use molt_ir::tir::decline::{RangeLoopDecline, RangeLoopRefusal as Refusal};

use super::super::iterator_loop::{StepLoop, StepLoopFacts};

/// A loop whose one step reads a range iterator ready for devirtualization.
pub(super) struct RangeLoopCandidate {
    pub(super) step: StepLoop,
    pub(super) bounds: RangeBounds,
    /// The step: a nonzero constant.
    pub(super) step_const: i64,
}

#[derive(Clone, Copy)]
pub(super) enum RangeBounds {
    Constructor {
        range: ValueId,
        arguments: [ValueId; 3],
    },
    /// The indexed selection still executes, including its index and iterator
    /// admission checks. Each successful selection has these exact bounds.
    UniformTuple([i64; 3]),
}

fn literal(op: &TirOp) -> Option<i64> {
    if op.opcode == OpCode::ConstInt {
        op.payload.int_value()
    } else {
        None
    }
}

fn range_constructor(func: &TirFunction, op: &TirOp) -> Option<(ValueId, [ValueId; 3])> {
    if opcode_range_devirt_role_table(op.opcode) != RangeDevirtRole::RangeCallCandidate {
        return None;
    }
    let call = op.builtin_call(func.names())?;
    let &[range] = op.results.as_slice() else {
        return None;
    };
    if call.wire_kind != molt_ir::OpKind::RangeNew {
        return None;
    }
    Some((range, call.arguments.try_into().ok()?))
}

/// Every step loop (`iterator_loop`) whose iterator reads an exact range
/// with a nonzero constant step, and a typed refusal for every other `next`
/// step. The range object and its iterator may keep other uses: a range
/// never changes, and nothing but the step advances the iterator.
pub(super) fn find_candidates(
    func: &TirFunction,
) -> (Vec<RangeLoopCandidate>, Vec<RangeLoopDecline>) {
    if !func.blocks().flat_map(|block| &block.ops).any(|op| {
        opcode_range_devirt_role_table(op.opcode) == RangeDevirtRole::NextUnboxedCandidate
    }) {
        return (Vec::new(), Vec::new());
    }
    let facts = StepLoopFacts::compute(func);
    let exact = std::cell::OnceCell::new();
    let mut candidates = Vec::new();
    let mut declines = Vec::new();
    for (site, outcome) in facts.step_loop_outcomes(func) {
        let decided = outcome
            .map_err(Refusal::Step)
            .and_then(|step| candidate(func, &facts, &exact, step));
        match decided {
            Ok(candidate) => candidates.push(candidate),
            Err(reason) => declines.push(RangeLoopDecline { site, reason }),
        }
    }
    (candidates, declines)
}

fn candidate(
    func: &TirFunction,
    facts: &StepLoopFacts,
    exact: &std::cell::OnceCell<HashMap<ValueId, TirType>>,
    step: StepLoop,
) -> Result<RangeLoopCandidate, Refusal> {
    let producer = facts
        .def_use
        .root_op(func, step.iterable)
        .ok_or(Refusal::IterableUnproduced)?;
    let constant = |value| literal(facts.def_use.root_op(func, value)?);
    let (bounds, step_const) = if let Some((range, arguments)) = range_constructor(func, producer) {
        // The source primitive already materialized all three bounds.
        (
            RangeBounds::Constructor { range, arguments },
            constant(arguments[2]).ok_or(Refusal::StepNotConstant)?,
        )
    } else {
        let [tuple, index] = *producer.operands.as_slice() else {
            return Err(Refusal::IterableNotRange);
        };
        if producer.opcode != OpCode::Index || producer.results != [step.iterable] {
            return Err(Refusal::IterableNotRange);
        }
        let tuple = facts
            .def_use
            .root_op(func, tuple)
            .ok_or(Refusal::IterableNotRange)?;
        if !matches!(tuple.fresh_container(), Some(FreshContainer::Tuple(_))) {
            return Err(Refusal::IterableNotRange);
        }
        let arguments = |&value| {
            let (_, [start, stop, stride]) =
                range_constructor(func, facts.def_use.root_op(func, value)?)?;
            Some([constant(start)?, constant(stop)?, constant(stride)?])
        };
        let (first, rest) = tuple
            .operands
            .split_first()
            .ok_or(Refusal::IterableNotRange)?;
        let bounds @ [start, stop, stride] =
            arguments(first).ok_or(Refusal::TupleBoundsNotUniform)?;
        if !bounds
            .iter()
            .all(|&value| IntRange::point(value).fits_inline_int())
            || !rest.iter().all(|value| arguments(value) == Some(bounds))
        {
            return Err(Refusal::TupleBoundsNotUniform);
        }
        // The last latch computes one value beyond the final item.
        // Keep it inline too, so it cannot introduce a boxed integer.
        let inline = python_range_len(start, stop, stride)
            .and_then(|len| len.checked_add(1))
            .and_then(|counter_values| affine_iv_hull(start, stride, counter_values))
            .is_some_and(|hull| hull.fits_inline_int());
        if !inline {
            return Err(Refusal::TupleBoundsNotUniform);
        }
        let exact = exact.get_or_init(|| exact_scalar_map_from_plan(ExactScalarPlan::new(func)));
        if !matches!(
            exact.get(&index),
            Some(TirType::I64 | TirType::BigInt | TirType::Bool)
        ) {
            return Err(Refusal::TupleIndexNotExact);
        }
        (RangeBounds::UniformTuple(bounds), bounds[2])
    };
    // The sign picks the comparison. `range_new` still raises for zero.
    if step_const == 0 {
        return Err(Refusal::ZeroStep);
    }
    Ok(RangeLoopCandidate {
        step,
        bounds,
        step_const,
    })
}
