//! Shared dominator tree utilities for TIR passes.
//!
//! Provides the block dominator tree ([`DominatorTree`]: Semi-NCA, numbered
//! once for O(1) `dominates` queries), and the dominance frontiers and
//! dominator-tree preorder that SSA construction reads
//! (memory SSA, generator frame promotion). Every pass and backend shares this
//! one dominator computation; every walk here uses an explicit stack, so guest
//! function size never sets native stack depth.

use crate::deterministic_hash::{HashMap, HashSet};

use super::blocks::{BlockId, Terminator, TirBlock};
use super::function::TirFunction;
use super::op_kinds_generated::{
    ExceptionRegionNestingRole, kind_to_opcode_table, opcode_exception_region_nesting_role_table,
    opcode_is_exception_transfer_edge_table,
};
use super::ops::{OpCode, TirOp};

mod indexed;
mod points;
mod simple_points;
mod tree;
/// The one iterative depth-first postorder engine; callers supply the edges.
pub use super::traversal::reverse_postorder_by;
pub use indexed::IndexedDominance;
pub use points::{ProgramPointDominance, ProgramPointGraph};
pub use simple_points::{SimpleExecutionDominance, SimpleProgramPoint};
pub use tree::{DominanceGraph, DominatorTree};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Collect successor BlockIds from a terminator.
pub fn terminator_successors(term: &Terminator) -> Vec<BlockId> {
    let mut targets = term.successors();
    targets.dedup();
    targets
}

/// Map each exception-handler label id to the `BlockId` that owns it.
///
/// `CheckException`/`TryStart` ops encode their handler target as a
/// *label id* in the `value` attribute (not a `BlockId`), because the implicit
/// exception edge leaves mid-block and so cannot be expressed as a terminator
/// successor. This is the inverse of `func.label_id_map` and is the single
/// source of truth for resolving those label ids to blocks.
///
/// Public so the LLVM lowering driver can reuse exactly this edge-resolution
/// logic (via [`exception_successors`]) when building its block-lowering order,
/// instead of re-deriving the label→block mapping in `lowering.rs`.
pub fn exception_label_to_block(func: &TirFunction) -> HashMap<i64, BlockId> {
    exception_labels_to_blocks(&func.label_id_map)
}

/// Resolve a borrowed label map for TIR and LIR with the same ambiguity rule.
pub fn exception_labels_to_blocks(labels: &HashMap<u32, i64>) -> HashMap<i64, BlockId> {
    let mut targets = HashMap::with_capacity_and_hasher(labels.len(), Default::default());
    let mut ambiguous = HashSet::default();
    for (&bid, &label) in labels {
        if targets.insert(label, BlockId(bid)).is_some() {
            ambiguous.insert(label);
        }
    }
    // Invalid duplicate labels must not select a hash-order-dependent target.
    // The verifier diagnoses referenced labels with no unique resolution.
    for label in ambiguous {
        targets.remove(&label);
    }
    targets
}

/// Which CFG edges a dominator/reachability computation should traverse.
///
/// The TIR analysis passes (GVN, LICM, BCE, refcount-elim, …) reason about the
/// *full* control-flow graph including implicit exception edges, so that a
/// handler block reachable only via `CheckException`/`TryStart` still
/// gets a sound dominator and is treated as reachable. This is the default
/// (`Full`).
///
/// `TerminatorOnly` projects ordinary block control flow. Production SSA
/// verification instead uses [`ProgramPointDominance::compute_executable`]:
/// exceptional entries must be checked at their observation positions, while
/// region registrations do not execute a handler. All views reuse this shared
/// dominator algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CfgEdgePolicy {
    /// Terminator edges plus implicit exception edges (the analysis view).
    Full,
    /// Terminator edges only (ordinary block-control-flow view).
    TerminatorOnly,
    /// Block retention only: executable edges plus non-executable exception
    /// label custody (for example TryEnd). Never use this as executable proof.
    Retention,
}

/// Collect the implicit exception-edge successors of `block`.
///
/// `CheckException` branches to a handler block *mid-block* when the pending
/// exception flag is set. `TryStart` contributes the region-level exceptional
/// reachability edge so a handler remains alive even when the protected body has
/// no surviving explicit poll. `TryEnd` deliberately does **not** contribute a
/// successor: it carries the same label id for stack/lifetime pairing and
/// round-tripping, but the normal close of a region is not a transfer into the
/// handler. Treating it as one manufactures a false depth-zero handler entry and
/// makes exception ownership path-dependent.
///
/// This is the single source of truth for exception-transfer CFG edges; both
/// the dominator/reachability analyses here and the LLVM lowering driver's
/// block-ordering pass route through it so there is exactly one place that knows
/// how TIR reaches exception handlers.
///
/// Backend ordering consumes this edge policy through
/// [`executable_reverse_postorder`], without a second traversal implementation.
pub fn exception_successors(
    block: &TirBlock,
    label_to_block: &HashMap<i64, BlockId>,
) -> Vec<BlockId> {
    let mut successors = Vec::new();
    append_exception_successors(block, label_to_block, &mut successors);
    successors
}

fn append_exception_successors(
    block: &TirBlock,
    label_to_block: &HashMap<i64, BlockId>,
    successors: &mut Vec<BlockId>,
) {
    successors.extend(
        block
            .ops
            .iter()
            .filter_map(|op| exception_transfer_target(op, label_to_block)),
    );
}

/// The handler block an exception-transfer op reaches, or `None` for any other
/// op or an unresolved label. The one reader of an exception edge's target.
pub fn exception_transfer_target(
    op: &TirOp,
    label_to_block: &HashMap<i64, BlockId>,
) -> Option<BlockId> {
    if !is_exception_transfer_edge(op.opcode) {
        return None;
    }
    op.exception_label()
        .and_then(|label| label_to_block.get(&label).copied())
}

/// A resolved executable exception observer. The normal continuation starts
/// after this operation and its exceptional successor bypasses that point.
pub fn checked_exception_observer(
    op: &TirOp,
    resolve_label: impl FnOnce(i64) -> Option<BlockId>,
) -> Option<BlockId> {
    if op.opcode != OpCode::CheckException || !op.has_valid_shape() {
        return None;
    }
    op.exception_label().and_then(resolve_label)
}

/// The two executable continuations of a bound invocation observation.
/// `normal` names the position before the next operation (or terminator).
#[derive(Debug, PartialEq, Eq)]
pub struct CheckedInvocation<'a> {
    pub physical: super::values::ValueId,
    pub normal: (BlockId, usize),
    pub exceptional: BlockId,
    pub payload: &'a [super::values::ValueId],
}

pub fn checked_invocation<'a>(
    block: &'a TirBlock,
    index: usize,
    labels: &HashMap<i64, BlockId>,
) -> Option<CheckedInvocation<'a>> {
    let op = block.ops.get(index)?;
    Some(CheckedInvocation {
        physical: op.checked_invocation_source()?,
        normal: (block.id, index + 1),
        exceptional: exception_transfer_target(op, labels)?,
        payload: op.exception_payload(),
    })
}

/// Whether an op's label-valued `value` attr is an exception-transfer CFG edge.
///
/// `TryEnd` is intentionally excluded even though it has a label-valued `value`
/// attr. Its label is structural metadata for pairing/lowering, not a branch to
/// the handler.
pub fn is_exception_transfer_edge(opcode: OpCode) -> bool {
    opcode_is_exception_transfer_edge_table(opcode)
}

/// Whether control leaving through an exception-transfer edge binds its
/// target's block arguments to the operation's operands. A pending-state
/// observation (`CheckException`) does, when it raises. A region registration,
/// the transfer op that enters a lexical exception region (`TryStart`), keeps its
/// handler reachable for dominance, liveness and verification, but control never
/// leaves through it: every backend lowers it as region structure, and SimpleIR
/// verification marks its edge non-executable. Ownership transfer and
/// exceptional landings read only the edges that bind.
pub fn exception_edge_binds_handler_arguments(opcode: OpCode) -> bool {
    is_exception_transfer_edge(opcode)
        && opcode_exception_region_nesting_role_table(opcode) != ExceptionRegionNestingRole::Enter
}

/// Whether a SimpleIR spelling lowers to an implicit exception-transfer edge.
///
/// SimpleIR has wire aliases (currently `async_work_poll` for
/// `CheckException`), while TIR control-flow authority is opcode-based. Route
/// all pre-SSA edge discovery through the generated kind-to-opcode registry so
/// an alias cannot acquire the right TIR opcode while silently losing its CFG
/// edge and block-argument payload.
pub fn is_simple_exception_transfer_kind(kind: crate::OpKind) -> bool {
    kind_to_opcode_table(kind).is_some_and(is_exception_transfer_edge)
}

/// Actual exceptional execution, excluding handler registration metadata.
pub fn is_simple_exception_observation_kind(kind: crate::OpKind) -> bool {
    kind_to_opcode_table(kind).is_some_and(exception_edge_binds_handler_arguments)
}

fn append_block_successors(
    block: &TirBlock,
    label_to_block: &HashMap<i64, BlockId>,
    policy: CfgEdgePolicy,
    successors: &mut Vec<BlockId>,
) {
    // DFS visits these cold successors first so reverse postorder places an
    // independent normal continuation before its exception/retention tail.
    // Real cross-edges still determine the order of shared continuations.
    match policy {
        CfgEdgePolicy::Full => append_exception_successors(block, label_to_block, successors),
        CfgEdgePolicy::TerminatorOnly => {}
        CfgEdgePolicy::Retention => {
            successors.extend(
                block
                    .ops
                    .iter()
                    .filter_map(TirOp::exception_label)
                    .filter_map(|label| label_to_block.get(&label).copied()),
            );
        }
    }
    // Preserve the terminator's semantic successor order, especially saved
    // state cases followed by the initial-entry default.
    block.terminator.append_successors(successors);
}

/// Build predecessor map for the full CFG (terminator + exception edges).
///
/// This is the analysis view consumed by GVN/LICM/BCE/refcount-elim/type-refine
/// via the [`crate::tir::analysis`] manager. For the strict-CFG verifier view,
/// use [`build_pred_map_with`] with [`CfgEdgePolicy::TerminatorOnly`].
pub fn build_pred_map(func: &TirFunction) -> HashMap<BlockId, Vec<BlockId>> {
    build_pred_map_with(func, CfgEdgePolicy::Full)
}

/// Build predecessor map under an explicit edge policy. Predecessor lists are
/// sorted by `BlockId` and de-duplicated so the result is the canonical CFG
/// predecessor *set* (a block is a predecessor or it is not — multiplicity from
/// a degenerate `CondBranch { then == else }` is not meaningful).
pub fn build_pred_map_with(
    func: &TirFunction,
    policy: CfgEdgePolicy,
) -> HashMap<BlockId, Vec<BlockId>> {
    let mut pred_map: HashMap<BlockId, Vec<BlockId>> = HashMap::default();
    for &bid in func.blocks.keys() {
        pred_map.entry(bid).or_default();
    }
    let label_to_block = exception_label_to_block(func);
    let mut successors = Vec::new();
    for (&bid, block) in &func.blocks {
        successors.clear();
        append_block_successors(block, &label_to_block, policy, &mut successors);
        for succ in &successors {
            if let Some(preds) = pred_map.get_mut(succ) {
                preds.push(bid);
            }
        }
    }
    for preds in pred_map.values_mut() {
        preds.sort_unstable_by_key(|bid| bid.0);
        preds.dedup();
    }
    pred_map
}

/// Blocks executable from the function entry through explicit terminator edges
/// plus implicit exception edges.
///
/// Structural loop metadata can keep block records alive after optimization,
/// but those metadata-only blocks are not executable CFG nodes and must not
/// contribute typed predecessor edges.
pub fn executable_reachable_blocks(func: &TirFunction) -> HashSet<BlockId> {
    reachable_blocks_with(func, CfgEdgePolicy::Full)
}

/// Blocks reachable from the function entry under an explicit edge policy.
pub fn reachable_blocks_with(func: &TirFunction, policy: CfgEdgePolicy) -> HashSet<BlockId> {
    reverse_postorder_with(func, policy).into_iter().collect()
}

/// Existing executable blocks in reverse postorder under an explicit edge policy.
/// Shared by exact-scalar analysis, dominators and backend block emission.
pub fn reverse_postorder_with(func: &TirFunction, policy: CfgEdgePolicy) -> Vec<BlockId> {
    reverse_postorder_from_roots_with(func, [func.entry_block], policy)
}

/// Reachability closure from explicit roots, sharing canonical edge resolution
/// and iterative traversal with executable reachability and backend ordering.
/// Structural retention uses additional roots; executable analyses do not.
pub fn reachable_blocks_from_roots_with(
    func: &TirFunction,
    roots: impl IntoIterator<Item = BlockId>,
    policy: CfgEdgePolicy,
) -> HashSet<BlockId> {
    reverse_postorder_from_roots_with(func, roots, policy)
        .into_iter()
        .collect()
}

fn reverse_postorder_from_roots_with(
    func: &TirFunction,
    roots: impl IntoIterator<Item = BlockId>,
    policy: CfgEdgePolicy,
) -> Vec<BlockId> {
    let mut visited = HashSet::with_capacity_and_hasher(func.blocks.len(), Default::default());
    let label_to_block = exception_label_to_block(func);
    super::traversal::reverse_postorder_by(roots, func.blocks.len(), |bid, output| {
        let Some(block) = func.blocks.get(&bid) else {
            return false;
        };
        if !visited.insert(bid) {
            return false;
        }
        append_block_successors(block, &label_to_block, policy, output);
        output.retain(|next| func.blocks.contains_key(next) && !visited.contains(next));
        true
    })
}

/// The executable full-CFG order used by backend lowering.
pub fn executable_reverse_postorder(func: &TirFunction) -> Vec<BlockId> {
    reverse_postorder_with(func, CfgEdgePolicy::Full)
}

/// Whether the operation sets the state its activation resumes at. The marker
/// at the head of a resume block names that state too, and sets nothing. Nor
/// does `TaskWait`: it registers the sleeping task after the `StateSet` of its
/// own block.
fn publishes_resume_state(opcode: OpCode) -> bool {
    matches!(
        opcode,
        OpCode::StateSet | OpCode::StateYield | OpCode::StateTransition
    )
}

/// The executable blocks that one activation can run more than once: every
/// block of a cycle, reducible or not.
///
/// A suspension ends the invocation and not the activation, so the block it
/// resumes at follows it here. No CFG edge says so: a loop that suspends on
/// each path is no cycle of the CFG, and one that suspends on some paths has a
/// second entry, so it is no natural loop.
pub fn repeated_blocks(func: &TirFunction) -> HashSet<BlockId> {
    let order = executable_reverse_postorder(func);
    let positions: HashMap<BlockId, usize> = order
        .iter()
        .enumerate()
        .map(|(position, &block)| (block, position))
        .collect();
    let mut resumes: HashMap<i64, BlockId> = HashMap::default();
    for &block in &order {
        if let Terminator::StateDispatch { cases, .. } = &func.blocks[&block].terminator {
            resumes.extend(cases.iter().map(|&(state, target, _)| (state, target)));
        }
    }
    let label_to_block = exception_label_to_block(func);
    let mut targets = Vec::new();
    let successors: Vec<Vec<usize>> = order
        .iter()
        .map(|block| {
            let block = &func.blocks[block];
            targets.clear();
            append_block_successors(block, &label_to_block, CfgEdgePolicy::Full, &mut targets);
            targets.extend(
                block
                    .ops
                    .iter()
                    .filter(|op| publishes_resume_state(op.opcode))
                    .filter_map(TirOp::resume_state)
                    .filter_map(|state| resumes.get(&state).copied()),
            );
            targets
                .iter()
                .filter_map(|target| positions.get(target).copied())
                .collect()
        })
        .collect();
    let mut repeated = HashSet::default();
    IndexedDominance::compute_observing_cycles(
        &successors,
        0,
        Some(&mut |position| {
            repeated.insert(order[position]);
        }),
    );
    repeated
}

// ---------------------------------------------------------------------------
// Dominator tree
// ---------------------------------------------------------------------------

/// The dominator tree of the *full* CFG (terminator + exception edges). The
/// entry block has no dominator.
///
/// `pred_map` MUST have been built under the same edge policy (here,
/// [`CfgEdgePolicy::Full`] via [`build_pred_map`]). For ordinary block flow,
/// use [`compute_dominator_tree_with`] with [`CfgEdgePolicy::TerminatorOnly`].
pub fn compute_dominator_tree(
    func: &TirFunction,
    pred_map: &HashMap<BlockId, Vec<BlockId>>,
) -> DominatorTree {
    compute_dominator_tree_with(func, pred_map, CfgEdgePolicy::Full)
}

/// The dominator tree under an explicit edge policy, numbered once for O(1)
/// queries. The `pred_map` must have been built with the *same* policy or the
/// dominator tree is undefined.
pub fn compute_dominator_tree_with(
    func: &TirFunction,
    pred_map: &HashMap<BlockId, Vec<BlockId>>,
    policy: CfgEdgePolicy,
) -> DominatorTree {
    let rpo_order = reverse_postorder_with(func, policy);
    compute_dominators_in_order(rpo_order, pred_map)
}

/// Build dominance from an existing executable reverse postorder. The order
/// and predecessor map must describe the same CFG and edge policy.
pub fn compute_dominators_in_order(
    rpo_order: Vec<BlockId>,
    pred_map: &HashMap<BlockId, Vec<BlockId>>,
) -> DominatorTree {
    let positions: HashMap<BlockId, usize> = rpo_order
        .iter()
        .enumerate()
        .map(|(i, &bid)| (bid, i))
        .collect();
    let predecessors: Vec<Vec<usize>> = rpo_order
        .iter()
        .map(|bid| {
            pred_map[bid]
                .iter()
                .filter_map(|pred| positions.get(pred).copied())
                .collect()
        })
        .collect();
    DominatorTree::from_reverse_postorder(rpo_order, positions, &predecessors)
}

/// Build the dominator-tree children map: for each block, the set of blocks it
/// *immediately* dominates, in ascending `BlockId` order for deterministic
/// traversal. Every block in the tree appears as a key (with a possibly-empty
/// child list).
pub fn build_dom_children(tree: &DominatorTree) -> HashMap<BlockId, Vec<BlockId>> {
    let mut children: HashMap<BlockId, Vec<BlockId>> =
        HashMap::with_capacity_and_hasher(tree.len(), Default::default());
    for &bid in tree.blocks() {
        children.entry(bid).or_default();
    }
    for (child, parent) in tree.iter() {
        if let Some(parent) = parent {
            children.entry(parent).or_default().push(child);
        }
    }
    for kids in children.values_mut() {
        kids.sort_unstable_by_key(|b| b.0);
    }
    children
}

/// Dominance frontiers by the Cooper-Harvey-Kennedy algorithm, from the
/// dominator tree and the predecessor map of one edge policy. Only the tree's
/// (reachable) blocks, and their reachable predecessors, take part.
///
/// A walk from a join's predecessor climbs the tree to the join's immediate
/// dominator. Where an earlier walk for the same join already recorded it, that
/// walk climbed the same chain from there, so this one stops: the total work
/// is the size of the frontiers plus the edges, not edges times tree depth.
pub fn compute_dominance_frontiers(
    tree: &DominatorTree,
    pred_map: &HashMap<BlockId, Vec<BlockId>>,
) -> HashMap<BlockId, HashSet<BlockId>> {
    let mut df: HashMap<BlockId, HashSet<BlockId>> = HashMap::default();
    for (&b, preds) in pred_map {
        if !tree.contains(b) {
            continue;
        }
        // Only join points (≥2 reachable preds) contribute to frontiers.
        let live_preds: Vec<BlockId> = preds
            .iter()
            .copied()
            .filter(|&p| tree.contains(p))
            .collect();
        if live_preds.len() < 2 {
            continue;
        }
        let idom_b = tree.idom(b);
        for p in live_preds {
            let mut runner = p;
            // Walk up from `p` until we reach `b`'s idom, adding `b` to each
            // visited node's frontier.
            while Some(runner) != idom_b {
                if !df.entry(runner).or_default().insert(b) {
                    break;
                }
                match tree.idom(runner) {
                    Some(idom) => runner = idom,
                    // Reached the dominator-tree root; stop.
                    None => break,
                }
            }
        }
    }
    df
}

/// The iterated dominance frontier of `def_blocks`: the blocks where a value
/// defined in any of them needs a join. Standard worklist fixpoint.
pub fn iterated_dominance_frontier(
    def_blocks: &HashSet<BlockId>,
    df: &HashMap<BlockId, HashSet<BlockId>>,
) -> HashSet<BlockId> {
    let mut phi_blocks: HashSet<BlockId> = HashSet::default();
    let mut worklist: Vec<BlockId> = def_blocks.iter().copied().collect();
    while let Some(b) = worklist.pop() {
        if let Some(frontier) = df.get(&b) {
            for &f in frontier {
                if phi_blocks.insert(f) {
                    // A join is itself a definition; iterate.
                    worklist.push(f);
                }
            }
        }
    }
    phi_blocks
}

/// Dominator-tree preorder from the root, in deterministic (ascending child id)
/// order, so every block follows its immediate dominator. Iterative to avoid
/// deep recursion on long dominator chains.
pub fn dom_tree_preorder(
    root: BlockId,
    dom_children: &HashMap<BlockId, Vec<BlockId>>,
) -> Vec<BlockId> {
    let mut order: Vec<BlockId> = Vec::new();
    let mut stack: Vec<BlockId> = vec![root];
    let mut seen: HashSet<BlockId> = HashSet::default();
    while let Some(b) = stack.pop() {
        if !seen.insert(b) {
            continue;
        }
        order.push(b);
        if let Some(children) = dom_children.get(&b) {
            // Push in reverse so children pop in ascending order.
            for &c in children.iter().rev() {
                stack.push(c);
            }
        }
    }
    order
}

/// Compute the set of blocks that make up the natural loop with the given
/// `header_bid`, using dominator-based natural-loop construction.
///
/// A natural loop is defined by its back edges: edges `tail → header` where
/// `header` dominates `tail`. The loop body is the header plus every block that
/// can reach a back-edge tail without passing through the header. Using
/// *dominance* (rather than mere reachability from the header) is what cleanly
/// distinguishes inner-loop bodies from outer-loop bodies in nested CFGs: an
/// inner-loop preheader is reachable from the inner header (via the outer
/// iteration cycle) but is not dominated by it, so it is correctly excluded
/// from the inner loop's body.
///
/// This is the canonical loop-body collection shared by `licm` and `bce`.
/// (It replaces an earlier id-ordering heuristic in `bce` that could mis-
/// attribute blocks to a loop after CFG-renumbering passes.)
pub fn collect_loop_blocks(
    func: &TirFunction,
    pred_map: &HashMap<BlockId, Vec<BlockId>>,
    tree: &DominatorTree,
    header_bid: BlockId,
) -> HashSet<BlockId> {
    let mut loop_blocks = HashSet::default();
    loop_blocks.insert(header_bid);

    // Back-edge tails: predecessors of header dominated by header.
    let header_preds: &[BlockId] = pred_map
        .get(&header_bid)
        .map(|v| v.as_slice())
        .unwrap_or(&[]);

    let mut worklist: Vec<BlockId> = Vec::new();
    for &p in header_preds {
        if tree.dominates(header_bid, p) && loop_blocks.insert(p) {
            worklist.push(p);
        }
    }

    // Walk predecessors backwards from each back-edge tail, never crossing
    // the header. The header acts as the loop's single entry, so any node
    // reaching a tail without going through the header belongs to the loop.
    while let Some(bid) = worklist.pop() {
        if let Some(block_preds) = pred_map.get(&bid) {
            for &p in block_preds {
                if p == header_bid {
                    continue;
                }
                if loop_blocks.insert(p) {
                    worklist.push(p);
                }
            }
        }
    }

    // Retained lexical blocks can feed a live latch without being executable.
    // Every consumer (optimization, drop placement and WASM layout) needs the
    // same header-dominated body under the supplied CFG policy. An absent or
    // unreachable header therefore has no body either.
    loop_blocks.retain(|bid| func.blocks.contains_key(bid) && tree.dominates(header_bid, *bid));
    loop_blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::blocks::TirBlock;
    use crate::tir::types::TirType;

    #[test]
    fn natural_loop_body_excludes_retained_unreachable_feeders() {
        let mut func = TirFunction::new(
            "loop_with_dead_feeder".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let header = func.fresh_block();
        let latch = func.fresh_block();
        let dead_feeder = func.fresh_block();
        func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::Branch {
            target: header,
            args: vec![],
        };
        for (id, target) in [(header, latch), (latch, header), (dead_feeder, latch)] {
            func.blocks.insert(
                id,
                TirBlock {
                    id,
                    args: vec![],
                    ops: vec![],
                    terminator: Terminator::Branch {
                        target,
                        args: vec![],
                    },
                },
            );
        }
        for policy in [CfgEdgePolicy::Full, CfgEdgePolicy::TerminatorOnly] {
            let preds = build_pred_map_with(&func, policy);
            let tree = compute_dominator_tree_with(&func, &preds, policy);
            assert_eq!(
                collect_loop_blocks(&func, &preds, &tree, header),
                HashSet::from_iter([header, latch]),
            );
            for non_executable in [dead_feeder, BlockId(99)] {
                assert!(collect_loop_blocks(&func, &preds, &tree, non_executable).is_empty());
            }
        }
    }

    #[test]
    fn absent_entry_has_no_reachable_or_dominator_nodes() {
        let mut func = TirFunction::new(
            "empty".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        func.blocks.clear();
        for policy in [CfgEdgePolicy::Full, CfgEdgePolicy::TerminatorOnly] {
            let preds = build_pred_map_with(&func, policy);
            let tree = compute_dominator_tree_with(&func, &preds, policy);
            assert!(preds.is_empty());
            assert!(reachable_blocks_with(&func, policy).is_empty());
            assert!(tree.is_empty());
            assert!(!tree.dominates(func.entry_block, func.entry_block));
        }
        assert!(
            crate::tir::verify::verify_function(&func)
                .unwrap_err()
                .iter()
                .any(|error| error.message.contains("entry block"))
        );
    }

    #[test]
    fn dangling_edges_are_not_nodes_and_remain_verifier_errors() {
        let mut func = TirFunction::new(
            "dangling".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let missing = BlockId(99);
        func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::Branch {
            target: missing,
            args: vec![],
        };
        for policy in [CfgEdgePolicy::Full, CfgEdgePolicy::TerminatorOnly] {
            let preds = build_pred_map_with(&func, policy);
            let tree = compute_dominator_tree_with(&func, &preds, policy);
            assert_eq!(
                reachable_blocks_with(&func, policy),
                HashSet::from_iter([func.entry_block])
            );
            assert_eq!(
                preds.keys().copied().collect::<HashSet<_>>(),
                HashSet::from_iter([func.entry_block])
            );
            assert_eq!(
                tree.iter().collect::<HashMap<_, _>>(),
                HashMap::from_iter([(func.entry_block, None)])
            );
            assert!(!tree.dominates(missing, missing));
        }
        assert!(
            crate::tir::verify::verify_function(&func)
                .unwrap_err()
                .iter()
                .any(|error| error.message.contains("does not exist"))
        );
    }

    #[path = "rpo_tests.rs"]
    mod rpo;

    #[test]
    fn single_block_dominates_itself() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        {
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry.terminator = Terminator::Return { values: vec![] };
        }
        let pred_map = build_pred_map(&func);
        let tree = compute_dominator_tree(&func, &pred_map);
        assert!(tree.dominates(func.entry_block, func.entry_block));
    }

    #[test]
    fn linear_chain_dominance() {
        // bb0 -> bb1 -> bb2
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let bb1 = func.fresh_block();
        let bb2 = func.fresh_block();

        {
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry.terminator = Terminator::Branch {
                target: bb1,
                args: vec![],
            };
        }

        func.blocks.insert(
            bb1,
            TirBlock {
                id: bb1,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Branch {
                    target: bb2,
                    args: vec![],
                },
            },
        );

        func.blocks.insert(
            bb2,
            TirBlock {
                id: bb2,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            },
        );

        let pred_map = build_pred_map(&func);
        let tree = compute_dominator_tree(&func, &pred_map);

        assert!(tree.dominates(func.entry_block, bb1));
        assert!(tree.dominates(func.entry_block, bb2));
        assert!(tree.dominates(bb1, bb2));
        assert!(!tree.dominates(bb2, bb1));
    }

    #[test]
    fn diamond_dominance() {
        // bb0 -> bb1, bb0 -> bb2, bb1 -> bb3, bb2 -> bb3
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let bb1 = func.fresh_block();
        let bb2 = func.fresh_block();
        let bb3 = func.fresh_block();
        let cond = func.fresh_value();

        // Entry has a ConstBool to use as condition.
        {
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry
                .ops
                .push(crate::tir::ops::TirOp::const_bool(true, cond));
            entry.terminator = Terminator::CondBranch {
                cond,
                then_block: bb1,
                then_args: vec![],
                else_block: bb2,
                else_args: vec![],
            };
        }

        func.blocks.insert(
            bb1,
            TirBlock {
                id: bb1,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Branch {
                    target: bb3,
                    args: vec![],
                },
            },
        );

        func.blocks.insert(
            bb2,
            TirBlock {
                id: bb2,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Branch {
                    target: bb3,
                    args: vec![],
                },
            },
        );

        func.blocks.insert(
            bb3,
            TirBlock {
                id: bb3,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            },
        );

        let pred_map = build_pred_map(&func);
        let tree = compute_dominator_tree(&func, &pred_map);

        // bb0 dominates everything
        assert!(tree.dominates(func.entry_block, bb1));
        assert!(tree.dominates(func.entry_block, bb2));
        assert!(tree.dominates(func.entry_block, bb3));
        // bb1 does NOT dominate bb3 (bb2 also reaches bb3)
        assert!(!tree.dominates(bb1, bb3));
        assert!(!tree.dominates(bb2, bb3));
    }

    #[test]
    fn exception_edge_target_is_reachable_for_dominance() {
        use crate::tir::ops::{OpCode, TirOp};
        use crate::tir::values::TirValue;

        let mut func = TirFunction::new(
            "f".into(),
            vec![TirType::DynBox],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let normal = func.fresh_block();
        let handler = func.fresh_block();
        let entry_arg = func.blocks[&func.entry_block].args[0].id;

        {
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry.ops.push(
                TirOp::new(OpCode::CheckException, vec![entry_arg], vec![])
                    .with_exception_label(100),
            );
            entry.terminator = Terminator::Branch {
                target: normal,
                args: vec![],
            };
        }

        func.blocks.insert(
            normal,
            TirBlock {
                id: normal,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        let handler_arg = func.fresh_value();
        func.blocks.insert(
            handler,
            TirBlock {
                id: handler,
                args: vec![TirValue {
                    id: handler_arg,
                    ty: TirType::DynBox,
                }],
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        func.label_id_map.insert(handler.0, 100);

        let pred_map = build_pred_map(&func);
        let tree = compute_dominator_tree(&func, &pred_map);

        assert!(tree.dominates(func.entry_block, handler));

        // Under the strict terminator-only policy (the verifier view), the
        // handler is reached ONLY via the exception edge, so it is not in the
        // dominator preorder at all — the two policies diverge exactly here.
        let term_pred = build_pred_map_with(&func, CfgEdgePolicy::TerminatorOnly);
        let term_tree =
            compute_dominator_tree_with(&func, &term_pred, CfgEdgePolicy::TerminatorOnly);
        assert!(
            !term_tree.contains(handler),
            "terminator-only dominators must exclude the exception-only handler"
        );
        // The normal block reachable via the terminator IS present under both.
        assert!(term_tree.contains(normal));

        // Reachability views diverge the same way.
        let full_reach = executable_reachable_blocks(&func);
        let strict_reach = reachable_blocks_with(&func, CfgEdgePolicy::TerminatorOnly);
        assert!(full_reach.contains(&handler));
        assert!(!strict_reach.contains(&handler));
        assert!(strict_reach.contains(&normal));
    }

    #[test]
    fn try_end_label_is_not_an_exception_transfer_edge() {
        use crate::tir::ops::{OpCode, TirOp};

        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let normal = func.fresh_block();
        let handler = func.fresh_block();

        {
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry
                .ops
                .push(TirOp::new(OpCode::TryEnd, vec![], vec![]).with_exception_label(200));
            entry.terminator = Terminator::Branch {
                target: normal,
                args: vec![],
            };
        }

        func.blocks.insert(
            normal,
            TirBlock {
                id: normal,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        func.blocks.insert(
            handler,
            TirBlock {
                id: handler,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        func.label_id_map.insert(handler.0, 200);

        let label_to_block = exception_label_to_block(&func);
        let entry = &func.blocks[&func.entry_block];
        assert!(exception_successors(entry, &label_to_block).is_empty());

        let full_reach = executable_reachable_blocks(&func);
        assert!(full_reach.contains(&normal));
        assert!(
            !full_reach.contains(&handler),
            "TryEnd.value is pairing metadata, not a handler-transfer edge"
        );
    }

    #[test]
    fn only_observation_edges_bind_handler_arguments() {
        use crate::tir::ops::OpCode;

        assert!(exception_edge_binds_handler_arguments(
            OpCode::CheckException
        ));
        assert!(
            is_exception_transfer_edge(OpCode::TryStart)
                && !exception_edge_binds_handler_arguments(OpCode::TryStart),
            "a region registration keeps its handler reachable but never enters it"
        );
        for &opcode in crate::tir::op_kinds_generated::ALL_OPCODES {
            assert!(
                is_exception_transfer_edge(opcode)
                    || !exception_edge_binds_handler_arguments(opcode),
                "{opcode:?} binds handler arguments without an exception edge"
            );
        }
    }
}
