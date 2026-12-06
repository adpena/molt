//! Verify the executable graph remaining between async-work observations.

use std::collections::hash_map::Entry;

use molt_ir::deterministic_hash::HashMap;

use crate::tir::blocks::{BlockId, Terminator, TerminatorEdge};
use crate::tir::dominators::{
    exception_edge_binds_handler_arguments, exception_label_to_block, exception_transfer_target,
};
use crate::tir::function::TirFunction;
use crate::tir::ops::OpCode;

use super::UncoveredPoll;

enum Visit {
    Active,
    Complete,
}

pub(super) fn verify(func: &TirFunction) -> Result<(), UncoveredPoll> {
    let labels = exception_label_to_block(func);
    let mut unobserved = HashMap::<BlockId, Vec<BlockId>>::default();
    let mut pending = vec![func.entry_block];
    let mut reachable = Vec::new();
    while let Some(id) = pending.pop() {
        let Some(block) = func.blocks.get(&id) else {
            continue;
        };
        let Entry::Vacant(entry) = unobserved.entry(id) else {
            continue;
        };
        let unobserved_edges = entry.insert(Vec::new());
        reachable.push(id);
        let mut serviced = false;
        for op in &block.ops {
            serviced |= op.is_async_work_poll();
            if exception_edge_binds_handler_arguments(op.opcode)
                && let Some(handler) = exception_transfer_target(op, &labels)
            {
                pending.push(handler);
                // A handler reached before the poll may continue a cycle
                // without observing work. Registration labels never execute.
                if !serviced {
                    unobserved_edges.push(handler);
                }
            }
        }
        let tested = matches!(
            (&block.terminator, block.ops.last()),
            (Terminator::CondBranch { cond, .. }, Some(op))
                if op.opcode == OpCode::AsyncWorkPending && op.results.as_slice() == [*cond]
        );
        block.terminator.for_each_labeled_edge(|edge, target, _| {
            pending.push(target);
            // The false edge establishes no work was pending at the branch.
            // The true edge still needs to reach a servicing operation if it
            // can continue around the cycle.
            if !serviced && !(tested && edge == TerminatorEdge::Else) {
                unobserved_edges.push(target);
            }
        });
    }

    // Start at every reachable block, even one first reached after an
    // observation. A cycle there can still run forever without another poll.
    let mut visited = HashMap::default();
    let mut stack = Vec::new();
    for root in reachable {
        let Entry::Vacant(root_visit) = visited.entry(root) else {
            continue;
        };
        root_visit.insert(Visit::Active);
        stack.push((root, unobserved[&root].iter()));
        while let Some((id, next)) = stack.last_mut() {
            let Some(&target) = next.next() else {
                visited.insert(*id, Visit::Complete);
                stack.pop();
                continue;
            };
            let Some(edges) = unobserved.get(&target) else {
                // CFG structure owns diagnostics for absent targets.
                continue;
            };
            match visited.entry(target) {
                Entry::Vacant(next_visit) => {
                    next_visit.insert(Visit::Active);
                    stack.push((target, edges.iter()));
                }
                Entry::Occupied(visit) => match visit.get() {
                    Visit::Active => {
                        return Err(UncoveredPoll::Cycle {
                            from: *id,
                            to: target,
                        });
                    }
                    Visit::Complete => {}
                },
            }
        }
    }
    Ok(())
}
