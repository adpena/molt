//! Provenance of an exact native range iterator at a particular step. A
//! semantic Iterator(int) can still run arbitrary Python; follow the objects
//! created by the program and the successful iterator guard instead.

mod credit;

use molt_ir::OpKind;
use molt_ir::deterministic_hash::{HashMap, HashSet};

use crate::tir::blocks::{BlockId, Terminator};
use crate::tir::dominators::ProgramPointDominance;
use crate::tir::function::TirFunction;
use crate::tir::numeric_facts::{
    INLINE_INT47_HI, INLINE_INT47_LO, IntRange, TripCount, affine_recurrence_range,
    python_range_len,
};
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::type_refine::{ExactScalarPlan, exact_scalar_map_from_plan};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

use super::ownership_lattice_min::{CompletionPath, conditionally_valid_regions};
use super::value_identity::forwarded_python_value_source;

/// The iterator constructor survives as GetIter or its preserved frontend carrier.
pub(super) fn is_get_iter_op(op: &TirOp) -> bool {
    op.opcode == OpCode::GetIter || (op.opcode == OpCode::Copy && op.origin == Some(OpKind::Iter))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Origin {
    RangeIterator,
    TupleIterator,
    Range,
    TupleOfRanges,
    InlineInt,
}

struct Sources<'a> {
    ops: HashMap<ValueId, &'a TirOp>,
    joins: HashMap<ValueId, Vec<ValueId>>,
    non_none: HashMap<ValueId, Vec<BlockId>>,
    dominance: ProgramPointDominance,
}

impl<'a> Sources<'a> {
    fn new(func: &'a TirFunction, plan: &ExactScalarPlan<'_>) -> Self {
        let mut ops = HashMap::default();
        let mut joins = HashMap::default();
        for &id in plan.block_order() {
            let block = &func.blocks[&id];
            for op in &block.ops {
                for &result in &op.results {
                    ops.insert(result, op);
                }
            }
            if let Some(incoming) = plan.normal_incoming_edges(id) {
                for (index, arg) in block.args.iter().enumerate() {
                    if let Some(values) = incoming
                        .iter()
                        .map(|edge| edge.get(index).copied())
                        .collect::<Option<Vec<_>>>()
                    {
                        joins.insert(arg.id, values);
                    }
                }
            }
        }
        let mut non_none: HashMap<ValueId, Vec<BlockId>> = HashMap::default();
        for block in func.blocks.values() {
            let Terminator::CondBranch {
                cond,
                then_block,
                else_block,
                ..
            } = block.terminator
            else {
                continue;
            };
            if then_block == else_block
                || !plan
                    .normal_incoming_edges(else_block)
                    .is_some_and(|edges| edges.len() == 1)
            {
                continue;
            }
            let Some(test) = ops.get(&cond) else { continue };
            let [left, right] = test.operands.as_slice() else {
                continue;
            };
            if test.opcode != OpCode::Is || test.results != [cond] {
                continue;
            }
            for (value, other) in [(left, right), (right, left)] {
                if ops
                    .get(other)
                    .is_some_and(|op| op.opcode == OpCode::ConstNone)
                {
                    non_none.entry(*value).or_default().push(else_block);
                }
            }
        }
        Self {
            ops,
            joins,
            non_none,
            dominance: ProgramPointDominance::compute_executable(func),
        }
    }

    fn literal_item_range(&self, arguments: &[ValueId]) -> Option<IntRange> {
        let literal = |v: &ValueId| {
            let op = self.ops.get(v)?;
            let Some(AttrValue::Int(x)) = op.attrs.get("value") else {
                return None;
            };
            (op.opcode == OpCode::ConstInt).then_some(*x)
        };
        let [a, b, k] = arguments else { return None };
        let (start, stop, step) = (literal(a)?, literal(b)?, literal(k)?);
        let count = python_range_len(start, stop, step)?;
        affine_recurrence_range(start, step, &TripCount::Constant(count))
    }

    fn inline_range_iterator(
        &self,
        iterator: ValueId,
        block: BlockId,
        index: usize,
        exact: &HashMap<ValueId, TirType>,
    ) -> Option<IntRange> {
        let mut pending = vec![(iterator, Origin::RangeIterator)];
        let mut visited = HashSet::default();
        let mut item_range: Option<IntRange> = None;
        while let Some((value, required)) = pending.pop() {
            if !visited.insert((value, required)) {
                continue;
            }
            if let Some(incoming) = self.joins.get(&value) {
                if incoming.is_empty() {
                    return None;
                }
                pending.extend(incoming.iter().map(|&item| (item, required)));
                continue;
            }
            let &op = self.ops.get(&value)?;
            if let Some(source) = forwarded_python_value_source(op) {
                pending.push((source, required));
                continue;
            }
            match required {
                Origin::RangeIterator | Origin::TupleIterator => {
                    let [source] = op.operands.as_slice() else {
                        return None;
                    };
                    if op.results != [value]
                        || !is_get_iter_op(op)
                        || !self.non_none.get(&value).is_some_and(|edges| {
                            edges.iter().any(|&success| {
                                self.dominance
                                    .definition_available(success, None, block, index)
                            })
                        })
                    {
                        return None;
                    }
                    let target = if required == Origin::RangeIterator {
                        Origin::Range
                    } else {
                        Origin::TupleOfRanges
                    };
                    pending.push((*source, target));
                }
                Origin::Range => {
                    if let Some(call) = op.builtin_call()
                        && call.wire_kind == OpKind::RangeNew
                        && op.results == [value]
                        && call.arguments.len() == 3
                    {
                        // These bounds keep every yielded item immediate and retirement of
                        // the iterator's target free of user finalizers.
                        let range = self
                            .literal_item_range(call.arguments)
                            .unwrap_or(IntRange::new(INLINE_INT47_LO, INLINE_INT47_HI));
                        item_range = Some(item_range.map_or(range, |r| r.join(range)));
                        pending.extend(call.arguments.iter().map(|&v| (v, Origin::InlineInt)));
                    } else if op.opcode == OpCode::IterNextUnboxed
                        && op.results.first() == Some(&value)
                        && let [source] = op.operands.as_slice()
                    {
                        // Exhaustion produces None. iter(None) cannot pass the native
                        // iterator's non-None test at the consuming step.
                        pending.push((*source, Origin::TupleIterator));
                    } else if op.opcode == OpCode::Index
                        && op.results == [value]
                        && let [tuple, index] = op.operands.as_slice()
                        && matches!(
                            exact.get(index),
                            Some(TirType::I64 | TirType::BigInt | TirType::Bool)
                        )
                    {
                        // A successful integer subscript of an exact tuple selects
                        // one of its elements. Leave the lookup and its errors intact.
                        pending.push((*tuple, Origin::TupleOfRanges));
                    } else {
                        return None;
                    }
                }
                Origin::TupleOfRanges => {
                    if !matches!(
                        op.fresh_container(),
                        Some(crate::tir::ops::FreshContainer::Tuple(_))
                    ) || op.results != [value]
                        || op.operands.is_empty()
                    {
                        return None;
                    }
                    pending.extend(op.operands.iter().map(|&item| (item, Origin::Range)));
                }
                Origin::InlineInt => {
                    if !(op.opcode == OpCode::ConstInt
                        && matches!(op.attrs.get("value"), Some(AttrValue::Int(x)) if IntRange::point(*x).fits_inline_int47()))
                    {
                        return None;
                    }
                }
            }
        }
        item_range
    }
}

/// Prove which original runtime steps cannot invoke Python in a spliced
/// frame. The same scalar facts can classify the other bracketed operations.
pub(super) fn callback_free_steps_and_scalars(
    func: &TirFunction,
) -> (HashSet<ValueId>, HashMap<ValueId, TirType>) {
    let plan = ExactScalarPlan::new(func);
    let mut candidates = func
        .blocks
        .values()
        .filter(|block| {
            block.ops.iter().any(|op| {
                op.runtime == Some(molt_ir::runtime_fn_generated::RuntimeFn::SplicedFrameLink)
            })
        })
        .flat_map(|block| {
            block.ops.iter().enumerate().filter_map(|(index, op)| {
                let ([iterator], [item, _done]) = (op.operands.as_slice(), op.results.as_slice())
                else {
                    return None;
                };
                (op.opcode == OpCode::IterNextUnboxed && !op.is_async_work_poll())
                    .then_some((block.id, index, *iterator, *item))
            })
        })
        .peekable();
    let sources = candidates.peek().map(|_| Sources::new(func, &plan));
    let exact = exact_scalar_map_from_plan(plan);
    let steps = match sources {
        Some(sources) => candidates
            .filter_map(|(block, index, iterator, item)| {
                sources
                    .inline_range_iterator(iterator, block, index, &exact)
                    .map(|_| item)
            })
            .collect(),
        None => HashSet::default(),
    };
    (steps, exact)
}

/// Iterator constructions that cannot run Python: a `GetIter` (or its
/// frontend carrier) of an object the function itself builds as an exact
/// `range` or `tuple`, through value-forwarding copies. Their `__iter__` is
/// the builtin one, so a spliced frame needs no publication around them.
pub(super) fn callback_free_constructors(func: &TirFunction) -> HashSet<ValueId> {
    let mut producers: HashMap<ValueId, &TirOp> = HashMap::default();
    for op in func.blocks.values().flat_map(|block| &block.ops) {
        for &result in &op.results {
            producers.insert(result, op);
        }
    }
    let built_tuple = |mut value: ValueId| -> Option<&TirOp> {
        while let Some(&op) = producers.get(&value) {
            match forwarded_python_value_source(op) {
                Some(source) => value = source,
                None => {
                    let tuple = matches!(
                        op.fresh_container(),
                        Some(crate::tir::ops::FreshContainer::Tuple(_))
                    );
                    return (tuple && op.results == [value]).then_some(op);
                }
            }
        }
        None
    };
    let builtin_iterable = |mut value: ValueId| -> bool {
        while let Some(&op) = producers.get(&value) {
            if let Some(source) = forwarded_python_value_source(op) {
                value = source;
                continue;
            }
            // Item `k` of an unpack of a tuple built here is that tuple's
            // operand `k`: a tuple never changes.
            if op.opcode == OpCode::UnpackSequence
                && let [tuple] = op.operands.as_slice()
                && let Some(built) = built_tuple(*tuple)
                && built.operands.len() == op.results.len()
                && let Some(position) = op.results.iter().position(|&r| r == value)
            {
                value = built.operands[position];
                continue;
            }
            if op.results != [value] {
                return false;
            }
            return op
                .builtin_call()
                .is_some_and(|call| call.wire_kind == OpKind::RangeNew)
                || matches!(
                    op.fresh_container(),
                    Some(crate::tir::ops::FreshContainer::Tuple(_))
                );
        }
        false
    };
    func.blocks
        .values()
        .flat_map(|block| &block.ops)
        .filter(|op| is_get_iter_op(op))
        .filter_map(|op| match (op.operands.as_slice(), op.results.as_slice()) {
            ([source], [result]) if builtin_iterable(*source) => Some(*result),
            _ => None,
        })
        .collect()
}

/// Keep the runtime's conditional item and its ownership intact. Give an
/// independently defined scalar to a binding only where the step succeeded.
/// The exhaustion word and every original handler argument keep their types.
pub(super) fn project_successful_items(func: &mut TirFunction, items: &HashSet<ValueId>) {
    credit::defer_reads(func, items);
    if items.is_empty() {
        return;
    }
    let aliases = super::alias_analysis::build_alias_union_find(func);
    let regions = conditionally_valid_regions(func, &aliases, CompletionPath::ExclusiveEmptyBlocks);
    let dominance = ProgramPointDominance::compute_executable(func);
    let mut sites = Vec::new();
    for block in func.blocks.values() {
        for (index, op) in block.ops.iter().enumerate() {
            let [item] = op.operands.as_slice() else {
                continue;
            };
            if op.opcode != OpCode::Copy
                || op.origin != Some(OpKind::BindingAlias)
                || op.results.len() != 1
            {
                continue;
            }
            if items.contains(item)
                && let Some(&success) = regions.get(&aliases.root(*item))
                && dominance.definition_available(success, None, block.id, index)
            {
                sites.push((block.id, index, *item));
            }
        }
    }
    // Reverse operation order keeps insertion points stable within each block.
    sites.sort_unstable_by_key(|&(block, index, _)| (block, index));
    for (block, index, item) in sites.into_iter().rev() {
        let raw = func.fresh_value();
        let ops = &mut func.blocks.get_mut(&block).expect("binding block").ops;
        let mut projection = TirOp::new(OpCode::UnboxInlineInt, vec![item], vec![raw]);
        projection.source_span = ops[index].source_span;
        func.value_types
            .insert(raw, crate::tir::types::TirType::I64);
        ops[index].operands[0] = raw;
        ops.insert(index, projection);
    }
}

/// A raw projection can carry a global interval of its own. Re-establish the
/// successful-edge and constructor facts for this body; range analysis never
/// gives the conditional runtime result a global range.
pub(super) fn seed_projection_ranges(
    func: &TirFunction,
    ranges: &mut super::value_range::ValueRangeResult,
) {
    let mut steps = HashMap::default();
    let mut projections = Vec::new();
    for block in func.blocks.values() {
        for (index, op) in block.ops.iter().enumerate() {
            let operands = op.operands.as_slice();
            let results = op.results.as_slice();
            if let (OpCode::IterNextUnboxed, [iter], [item, _]) = (op.opcode, operands, results) {
                steps.insert(*item, (block.id, index, *iter));
            } else if let (OpCode::UnboxInlineInt, [item], [raw]) = (op.opcode, operands, results) {
                projections.push((block.id, index, *item, *raw));
            }
        }
    }
    projections.retain(|&(_, _, item, _)| steps.contains_key(&item));
    if projections.is_empty() {
        return;
    }
    let plan = ExactScalarPlan::new(func);
    let sources = Sources::new(func, &plan);
    let exact = exact_scalar_map_from_plan(plan);
    let aliases = super::alias_analysis::build_alias_union_find(func);
    let regions = conditionally_valid_regions(func, &aliases, CompletionPath::ExclusiveEmptyBlocks);
    for (block, index, item, raw) in projections {
        let (step_block, step_index, iter) = steps[&item];
        if let Some(&success) = regions.get(&aliases.root(item))
            && sources
                .dominance
                .definition_available(success, None, block, index)
            && let Some(range) = sources.inline_range_iterator(iter, step_block, step_index, &exact)
        {
            ranges.record_global_range(raw, range);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_range_iterator_requires_an_integer_selector_and_only_native_elements() {
        for (selector_is_integer, all_elements_are_ranges, proved) in [
            (true, true, true),
            (false, true, false),
            (true, false, false),
        ] {
            let mut func = TirFunction::new(
                "indexed_iterable".into(),
                vec![TirType::DynBox],
                TirType::None,
                molt_ir::FunctionReturnAbi::Void,
            );
            let entry = func.entry_block;
            let unknown = func.blocks[&entry].args[0].id;
            let [start, stop, step, range, tuple, item, iter, none, missing] =
                std::array::from_fn(|_| func.fresh_value());
            let success = func.fresh_block();
            let failure = func.fresh_block();
            let lit = |result, value| {
                let mut op = TirOp::new(OpCode::ConstInt, vec![], vec![result]);
                op.attrs.insert("value".into(), AttrValue::Int(value));
                op
            };
            let range_op = TirOp::new(OpCode::CallBuiltin, vec![start, stop, step], vec![range])
                .with_origin(OpKind::RangeNew);
            let second = if all_elements_are_ranges {
                range
            } else {
                unknown
            };
            let selector = if selector_is_integer { start } else { unknown };
            let block = func.blocks.get_mut(&entry).unwrap();
            block.ops = vec![
                lit(start, 0),
                lit(stop, 5),
                lit(step, 1),
                range_op,
                TirOp::new(OpCode::BuildTuple, vec![range, second], vec![tuple]),
                TirOp::new(OpCode::Index, vec![tuple, selector], vec![item]),
                TirOp::new(OpCode::GetIter, vec![item], vec![iter]),
                TirOp::new(OpCode::ConstNone, vec![], vec![none]),
                TirOp::new(OpCode::Is, vec![iter, none], vec![missing]),
            ];
            block.terminator = Terminator::CondBranch {
                cond: missing,
                then_block: failure,
                then_args: vec![],
                else_block: success,
                else_args: vec![],
            };
            for id in [success, failure] {
                func.blocks.insert(
                    id,
                    crate::tir::blocks::TirBlock {
                        id,
                        args: vec![],
                        ops: vec![],
                        terminator: Terminator::Return { values: vec![] },
                    },
                );
            }
            let plan = ExactScalarPlan::new(&func);
            let sources = Sources::new(&func, &plan);
            let exact = exact_scalar_map_from_plan(plan);
            assert_eq!(
                sources.inline_range_iterator(iter, success, 0, &exact),
                proved.then_some(IntRange::new(0, 4)),
            );
        }
    }

    #[test]
    fn only_iterators_of_built_ranges_and_tuples_are_callback_free() {
        let mut func = TirFunction::new(
            "constructors".into(),
            vec![TirType::DynBox],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let param = func.blocks[&func.entry_block].args[0].id;
        let [
            start,
            stop,
            step,
            range,
            alias,
            tuple,
            of_range,
            of_tuple,
            of_param,
        ] = std::array::from_fn(|_| func.fresh_value());
        let konst = |result, value| {
            let mut op = TirOp::new(OpCode::ConstInt, vec![], vec![result]);
            op.attrs.insert("value".into(), AttrValue::Int(value));
            op
        };
        let mut range_op = TirOp::new(OpCode::CallBuiltin, vec![start, stop, step], vec![range]);
        range_op.origin = Some(OpKind::RangeNew);
        range_op
            .attrs
            .insert("name".into(), AttrValue::Str("range".into()));
        let entry = func.entry_block;
        let block = func.blocks.get_mut(&entry).unwrap();
        block.ops = vec![
            konst(start, 0),
            konst(stop, 5),
            konst(step, 1),
            range_op,
            TirOp::new(OpCode::Copy, vec![range], vec![alias]).with_origin(OpKind::BindingAlias),
            TirOp::new(OpCode::BuildTuple, vec![range, range], vec![tuple]),
            TirOp::new(OpCode::Copy, vec![alias], vec![of_range]).with_origin(OpKind::Iter),
            TirOp::new(OpCode::GetIter, vec![tuple], vec![of_tuple]),
            TirOp::new(OpCode::GetIter, vec![param], vec![of_param]),
        ];
        block.terminator = Terminator::Return { values: vec![] };
        let free = callback_free_constructors(&func);
        assert!(
            free.contains(&of_range),
            "iter(range) through a binding alias"
        );
        assert!(free.contains(&of_tuple), "iter of a built tuple");
        assert!(!free.contains(&of_param), "a parameter may define __iter__");
    }
}
