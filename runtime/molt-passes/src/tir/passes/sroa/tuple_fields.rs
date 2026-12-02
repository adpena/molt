//! Forward constant-index reads of a materialized exact tuple after drop insertion.
//! A published frame home can expose the tuple. Keep the allocation, its
//! publication, and every planned release (construction raises nothing: a
//! tuple allocates a fixed size).
//! A boxed-neutral member can be read again at the index site without extending
//! a reference or changing the independent ownership of the original subscript.

use molt_ir::OpKind;
use molt_ir::deterministic_hash::HashMap;

use crate::tir::analysis::AnalysisManager;
use crate::tir::dominators::ProgramPointDominance;
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::{kind_to_opcode_table, opcode_canonical_kind_table};
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::passes::PassStats;
use crate::tir::passes::typed_slot_access::fixed_layout_inputs;
use crate::tir::passes::value_identity::{
    ScalarFacts, build_forwarding_map, forwarded_python_value_source,
};

/// Read the source kind only when its lifted opcode agrees. In particular a
/// preserved tuple constructor must still be carried by a Copy.
fn lifted_kind(op: &TirOp) -> Option<OpKind> {
    let kind = op
        .origin
        .or_else(|| opcode_canonical_kind_table(op.opcode))?;
    (kind_to_opcode_table(kind).unwrap_or(OpCode::Copy) == op.opcode).then_some(kind)
}

fn plain_borrowing_op(op: &TirOp) -> bool {
    op.runtime.is_none()
        && op.callee.is_none()
        && !op.is_async_work_poll()
        && !op.attrs.contains_key("runtime_symbol")
        && !op.attrs.contains_key("native_callable_symbol")
        && (0..op.operands.len())
            .all(|position| op.operand_custody(position) == molt_ir::ParameterCustody::Borrowed)
}

pub(crate) fn forward_materialized_tuple_fields(
    func: &mut TirFunction,
    am: &mut AnalysisManager,
) -> PassStats {
    let mut stats = PassStats {
        name: "materialized_tuple_fields",
        ..Default::default()
    };
    if !func.blocks.values().any(|block| {
        block.ops.iter().any(|op| {
            matches!(
                op.fresh_container(),
                Some(crate::tir::ops::FreshContainer::Tuple(_))
            )
        })
    }) {
        return stats;
    }
    let mut tuples = HashMap::default();
    let mut constants = HashMap::default();
    let mut reads = Vec::new();
    for block in func.blocks.values() {
        for (index, op) in block.ops.iter().enumerate() {
            let [result] = op.results.as_slice() else {
                continue;
            };
            if let Some(crate::tir::ops::FreshContainer::Tuple(items)) = op.fresh_container()
                && plain_borrowing_op(op)
            {
                // A tuple allocates a fixed size: it raises nothing, so the
                // tuple exists wherever its definition is available.
                tuples.insert(*result, (block.id, index, items));
                continue;
            }
            match lifted_kind(op) {
                Some(OpKind::Const) => {
                    if op.operands.is_empty()
                        && let Some(AttrValue::Int(value)) = op.attrs.get("value")
                    {
                        constants.insert(*result, *value);
                    }
                }
                Some(OpKind::Index) if plain_borrowing_op(op) => {
                    if let [receiver, key] = op.operands.as_slice() {
                        reads.push((block.id, index, *receiver, *key));
                    }
                }
                _ => {}
            }
        }
    }
    if tuples.is_empty() || reads.is_empty() || constants.is_empty() {
        return stats;
    }
    let forwarded = build_forwarding_map(func, forwarded_python_value_source);
    let origin = |value| forwarded.get(&value).copied().unwrap_or(value);
    let mut candidates = Vec::new();
    for (bid, at, receiver, key) in reads {
        let Some(&(owner, built, elements)) = tuples.get(&origin(receiver)) else {
            continue;
        };
        let Some(&index) = constants.get(&origin(key)) else {
            continue;
        };
        let Ok(len) = i64::try_from(elements.len()) else {
            continue;
        };
        let normalized = if index < 0 { len + index } else { index };
        let Some(&element) = usize::try_from(normalized)
            .ok()
            .and_then(|pos| elements.get(pos))
        else {
            continue;
        };
        candidates.push((bid, at, owner, built, element));
    }
    if candidates.is_empty() {
        return stats;
    }
    let dominance = ProgramPointDominance::compute_executable_graph(func);
    let (alias, ranges) = fixed_layout_inputs(func, am);
    let facts = ScalarFacts::with_types(func, alias.exact_scalar_types());
    let neutral = crate::representation_facts::non_heap_boxed_values_from(&facts, ranges);
    for (bid, at, owner, built, element) in candidates {
        if !neutral.contains(&element)
            || !dominance.definition_available(owner, Some(built), bid, at)
        {
            continue;
        }
        let op = &mut func
            .blocks
            .get_mut(&bid)
            .expect("planned tuple read block")
            .ops[at];
        let mut copy = TirOp::new(OpCode::Copy, vec![element], op.results.clone());
        copy.inherit_source_from(op);
        *op = copy;
        stats.values_changed += 1;
    }
    stats
}
