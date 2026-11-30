use crate::tir::blocks::{BlockId, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::ops::OpCode;
use crate::tir::values::ValueId;
use molt_ir::deterministic_hash::HashSet;

/// Exception targets and explicit handler entries require conservative inputs.
/// Ordinary labels and polls are not handler entries: the canonical edge
/// resolver identifies the target, rather than the block containing the poll.
pub(crate) fn handler_entry_blocks(func: &TirFunction) -> HashSet<BlockId> {
    if !func.has_exception_handling {
        return HashSet::default();
    }
    let labels = crate::tir::dominators::exception_label_to_block(func);
    let mut handlers = HashSet::default();
    for block in func.blocks.values() {
        handlers.extend(crate::tir::dominators::exception_successors(block, &labels));
        if block
            .ops
            .first()
            .is_some_and(|op| op.opcode == OpCode::StateBlockStart)
        {
            handlers.insert(block.id);
        }
    }
    handlers
}

/// Collect (target_block, arg_values) edges from a terminator.
pub(super) fn collect_branch_edges(block: &TirBlock) -> Vec<(BlockId, Vec<ValueId>)> {
    let mut edges = Vec::new();
    block
        .terminator
        .for_each_edge(|target, args| edges.push((target, args.to_vec())));
    edges
}

/// Blocks a suspended activation resumes into (`StateBlockStart`): their
/// arguments come from the resume, not from an edge of this body.
pub(super) fn resumed_entry_blocks(func: &TirFunction) -> HashSet<BlockId> {
    func.blocks
        .values()
        .filter(|block| {
            block
                .ops
                .first()
                .is_some_and(|op| op.opcode == OpCode::StateBlockStart)
        })
        .map(|block| block.id)
        .collect()
}

/// Collect (handler_block, payload) edges from the exception transfers of a
/// block that bind their handler's arguments: the verifier requires each
/// payload to match the handler's arity, so the payload is exactly what the
/// handler's arguments hold when that transfer is taken.
pub(super) fn collect_exception_edges(
    block: &TirBlock,
    labels: &molt_ir::deterministic_hash::HashMap<i64, BlockId>,
) -> Vec<(BlockId, Vec<ValueId>)> {
    block
        .ops
        .iter()
        .filter(|op| crate::tir::dominators::exception_edge_binds_handler_arguments(op.opcode))
        .filter_map(|op| {
            let target = crate::tir::dominators::exception_transfer_target(op, labels)?;
            Some((target, op.exception_payload().to_vec()))
        })
        .collect()
}
