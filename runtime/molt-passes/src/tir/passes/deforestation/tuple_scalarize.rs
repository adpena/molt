//! Tuple scalarization (boxing-elimination) sub-pass: an unpack of a tuple
//! the function builds reads its items (`a, b = b, a + b`; `rv = (i, None);
//! a, b = rv`), and a tuple whose only use is that unpack goes too.

use molt_ir::deterministic_hash::{HashMap, HashSet};

use super::super::PassStats;
use super::super::ownership_lattice_min::Replacements;
use super::super::value_identity::{
    build_forwarding_map, forwarded_python_value_source, resolve_copy,
};
use crate::tir::blocks::BlockId;
use crate::tir::function::TirFunction;
use crate::tir::ops::{Dialect, FreshContainer, OpCode, TirOp};
use crate::tir::values::ValueId;

/// How one `UnpackSequence` of a function-built tuple is rewritten.
#[derive(Debug)]
struct TupleScalarizeCandidate {
    /// Block containing the unpack.
    block_id: BlockId,
    /// Index of the UnpackSequence op within the block.
    unpack_idx: usize,
    /// Index of the tuple's constructor in the same block, when the unpack is
    /// the tuple's only use: the constructor goes too.
    build_idx: Option<usize>,
    /// The tuple's items, in order.
    tuple_elements: Vec<ValueId>,
    /// The results of the unpack (the unpacked target values).
    unpack_results: Vec<ValueId>,
}

/// Unpacking a tuple the function builds reads its items.
///
/// A tuple is immutable, and its constructor (`BuildTuple`, or the
/// frontend's `tuple_new` carrier: `TirOp::fresh_container`) fixes its
/// items, so an `UnpackSequence` whose operand is that tuple, through
/// copies and home-store views, and whose target count matches yields the
/// items in order: it runs no Python and raises nothing. Each unpacked
/// result becomes an owned alias of its item (each keeps the reference the
/// unpack gave it). Other uses of the tuple do not matter. When the unpack
/// is the tuple's only use and both sit in one block, the constructor goes
/// too (the copies take its place); otherwise the tuple stays for its other
/// uses and the copies take the unpack's place.
pub fn run_tuple_scalarize(func: &mut TirFunction) -> PassStats {
    let mut stats = PassStats {
        name: "tuple_scalarize",
        ..Default::default()
    };
    let mut tuples: HashMap<ValueId, (BlockId, usize, Vec<ValueId>)> = HashMap::default();
    for (bid, block) in func.block_entries() {
        for (index, op) in block.ops.iter().enumerate() {
            if let Some(FreshContainer::Tuple(items)) = op.fresh_container() {
                tuples.insert(op.results[0], (bid, index, items.to_vec()));
            }
        }
    }
    if tuples.is_empty() {
        return stats;
    }
    let forwarding = build_forwarding_map(func, forwarded_python_value_source);
    let mut use_counts: HashMap<ValueId, usize> = HashMap::default();
    for block in func.blocks() {
        for op in &block.ops {
            for &operand in &op.operands {
                *use_counts.entry(operand).or_insert(0) += 1;
            }
        }
        block.terminator.for_each_direct_value(|value| {
            *use_counts.entry(value).or_insert(0) += 1;
        });
        block.terminator.for_each_edge(|_, args| {
            for &value in args {
                *use_counts.entry(value).or_insert(0) += 1;
            }
        });
    }

    let mut candidates: Vec<TupleScalarizeCandidate> = Vec::new();
    for (bid, block) in func.block_entries() {
        for (index, op) in block.ops.iter().enumerate() {
            if op.opcode != OpCode::UnpackSequence {
                continue;
            }
            let [operand] = op.operands[..] else {
                continue;
            };
            let root = resolve_copy(&forwarding, operand);
            let Some((build_block, build_idx, items)) = tuples.get(&root) else {
                continue;
            };
            if items.len() != op.results.len() {
                continue;
            }
            let whole = root == operand
                && *build_block == bid
                && *build_idx < index
                && use_counts.get(&root).copied() == Some(1);
            candidates.push(TupleScalarizeCandidate {
                block_id: bid,
                unpack_idx: index,
                build_idx: whole.then_some(*build_idx),
                tuple_elements: items.clone(),
                unpack_results: op.results.clone(),
            });
        }
    }
    if candidates.is_empty() {
        return stats;
    }

    // Reconstruct each block from its original indices in one pass:
    // mutating candidate by candidate is not index-stable. A replaced result
    // keeps the owner it had (design 20 §1.2).
    let mut owners = Replacements::new(func);
    let mut by_block: HashMap<BlockId, Vec<TupleScalarizeCandidate>> = HashMap::default();
    for candidate in candidates {
        by_block
            .entry(candidate.block_id)
            .or_default()
            .push(candidate);
    }
    for (bid, block_candidates) in by_block {
        let block = func.get_block_mut(bid).expect("candidate block");
        let mut replacements: HashMap<usize, Vec<TirOp>> = HashMap::default();
        let mut removed: HashSet<usize> = HashSet::default();
        for candidate in block_candidates {
            owners.record(&block.ops[candidate.unpack_idx]);
            let source_span = block.ops[candidate.unpack_idx].source_span;
            let copies: Vec<TirOp> = candidate
                .tuple_elements
                .iter()
                .zip(&candidate.unpack_results)
                .map(|(&item, &result)| {
                    let mut copy = TirOp::new(OpCode::Copy, vec![item], vec![result]);
                    copy.dialect = Dialect::Molt;
                    copy.source_span = source_span;
                    copy
                })
                .collect();
            stats.ops_added += copies.len();
            stats.values_changed += 1;
            match candidate.build_idx {
                Some(build_idx) => {
                    assert!(
                        replacements.insert(build_idx, copies).is_none(),
                        "a constructor backs one whole-tuple candidate"
                    );
                    removed.insert(candidate.unpack_idx);
                    stats.ops_removed += 2;
                }
                None => {
                    replacements.insert(candidate.unpack_idx, copies);
                    stats.ops_removed += 1;
                }
            }
        }
        let original = std::mem::take(&mut block.ops);
        block.ops.reserve(original.len());
        for (index, op) in original.into_iter().enumerate() {
            if let Some(copies) = replacements.remove(&index) {
                block.ops.extend(copies);
            } else if !removed.contains(&index) {
                block.ops.push(op);
            }
        }
        debug_assert!(replacements.is_empty());
    }
    owners.finish(func, None);
    stats
}
