use molt_ir::deterministic_hash::{HashMap, HashSet};

use crate::tir::analysis::{AnalysisManager, DomChildren, ImmediateDoms, PredMap};
use crate::tir::blocks::BlockId;
use crate::tir::dominators::{
    compute_dominance_frontiers, dom_tree_preorder, exception_edge_binds_handler_arguments,
    exception_label_to_block, exception_transfer_target, iterated_dominance_frontier,
};
use crate::tir::function::TirFunction;

use super::super::alias_analysis::{AliasAnalysisResult, MemRegion};
use super::access::{LIVE_ON_ENTRY, MemAccess, MemVersion, MemorySsaResult};
use super::cfg::reverse_postorder;
use super::classify::{MemRole, classify};

#[derive(Clone, Copy)]
enum IncomingEdge {
    Terminator(BlockId),
    Exception(BlockId, usize),
}

impl IncomingEdge {
    fn version(
        self,
        result: &MemorySsaResult,
        exception_versions: &HashMap<(BlockId, usize), Option<MemVersion>>,
    ) -> (BlockId, MemVersion) {
        match self {
            Self::Terminator(block) => (block, result.exit_def[&block]),
            Self::Exception(block, index) => (
                block,
                exception_versions[&(block, index)].expect("renamed exception edge"),
            ),
        }
    }
}

// ===========================================================================
// compute_standalone
// ===========================================================================

/// Build the complete [`MemorySsaResult`] for `func`, given a precomputed
/// [`AliasAnalysisResult`].
///
/// Standalone callers provide the alias result and start with a fresh CFG
/// cache. During optimization this builder borrows the existing full CFG.
pub fn compute_standalone(func: &TirFunction, alias: &AliasAnalysisResult) -> MemorySsaResult {
    let mut analyses = AnalysisManager::new();
    analyses.get::<DomChildren>(func);
    compute_with_cfg(func, alias, &analyses)
}
/// The three classical phases:
///
/// * **A** — classify each op into Def / Use / neither (via [`classify`]).
/// * **B** — place memory phis at the iterated dominance frontier of every block
///   containing a Def (and the entry, which holds [`LIVE_ON_ENTRY`]).
/// * **C** — a dominator-tree renaming walk binds each Use to its
///   region-aware reaching def and each Def to the version it flows through.
pub(super) fn compute_with_cfg(
    func: &TirFunction,
    alias: &AliasAnalysisResult,
    analyses: &AnalysisManager,
) -> MemorySsaResult {
    let slot_access = crate::tir::passes::typed_slot_access::for_alias(func, alias);
    let pred_map = analyses
        .cached::<PredMap>()
        .expect("dominator predecessors");
    let tree = analyses.cached::<ImmediateDoms>().expect("dominator tree");
    let dom_children = analyses
        .cached::<DomChildren>()
        .expect("dominator children");
    // The tree's blocks are exactly the full-CFG reachable set.
    let reachable: HashSet<BlockId> = tree.blocks().iter().copied().collect();

    // Deterministic reverse-postorder over reachable blocks (entry first).
    let rpo = reverse_postorder(func, &reachable);

    // version 0 = LIVE_ON_ENTRY. Allocate fresh versions from 1 upward.
    let mut next_version: u32 = 1;
    let mut result = MemorySsaResult {
        slot_access,
        next_version,
        ..Default::default()
    };

    // --- Phase A: identify definition blocks and exceptional transfers. -----
    let labels = exception_label_to_block(func);
    let mut def_blocks: HashSet<BlockId> = HashSet::default();
    let mut early_handlers = HashSet::default();
    let mut handler_incoming: HashMap<BlockId, Vec<IncomingEdge>> = HashMap::default();
    for &bid in &rpo {
        let block = func.block(bid);
        let last_def = block.ops.iter().enumerate().rposition(|(index, op)| {
            classify(op, alias, &result.slot_access, (bid, index)) == MemRole::Def
        });
        if last_def.is_some() {
            def_blocks.insert(bid);
        }
        if labels.is_empty() {
            continue;
        }
        for (index, op) in block.ops.iter().enumerate() {
            // TryStart registers a handler for reachability. Only executable
            // edges can carry a memory version to its join.
            if !exception_edge_binds_handler_arguments(op.opcode) {
                continue;
            }
            if let Some(handler) = exception_transfer_target(op, &labels)
                && reachable.contains(&handler)
            {
                handler_incoming
                    .entry(handler)
                    .or_default()
                    .push(IncomingEdge::Exception(bid, index));
                if last_def.is_some_and(|last| index < last)
                    || op
                        .exception_edge_body()
                        .is_some_and(|body| body.may_write_heap())
                {
                    early_handlers.insert(handler);
                }
            }
        }
    }

    // A mid-block exit can carry a different version from its block's
    // terminator. Keep the incoming edges distinct even when they share a
    // predecessor, and propagate the handler entry version through joins.
    handler_incoming.retain(|handler, _| early_handlers.contains(handler));
    let mut exception_versions = HashMap::default();
    for (&handler, edges) in &mut handler_incoming {
        def_blocks.insert(handler);
        for &edge in &*edges {
            if let IncomingEdge::Exception(pred, index) = edge {
                exception_versions.insert((pred, index), None);
            }
        }
        edges.extend(
            pred_map[&handler]
                .iter()
                .copied()
                .filter(|pred| {
                    reachable.contains(pred)
                        && func.block(*pred).terminator.successors().contains(&handler)
                })
                .map(IncomingEdge::Terminator),
        );
    }

    // --- Phase B: iterated dominance frontier phi placement. ----------------
    let df = compute_dominance_frontiers(tree, pred_map);
    let phi_blocks = iterated_dominance_frontier(&def_blocks, &df);
    for &bid in &rpo {
        if phi_blocks.contains(&bid)
            || handler_incoming
                .get(&bid)
                .is_some_and(|edges| edges.len() > 1)
        {
            let ver = MemVersion(next_version);
            next_version += 1;
            result.block_phis.insert(bid, ver);
            // Incoming edges filled in during/after renaming (Phase C).
            result.defs.insert(
                ver,
                MemAccess::Phi {
                    ver,
                    block: bid,
                    incoming: Vec::new(),
                },
            );
        }
    }

    // --- Phase C: dominator-tree renaming walk. -----------------------------
    // The renaming proceeds in dominator-tree preorder. A single edge into
    // a handler has a dominating source; other exceptional joins use a phi.
    let preorder = dom_tree_preorder(func.entry_block, dom_children);

    for &bid in &preorder {
        let mut current = match result.block_phis.get(&bid) {
            Some(&phi_ver) => phi_ver,
            None if bid == func.entry_block => LIVE_ON_ENTRY,
            None => match handler_incoming.get(&bid) {
                Some(edges) => edges[0].version(&result, &exception_versions).1,
                None => tree
                    .idom(bid)
                    .map_or(LIVE_ON_ENTRY, |idom| result.exit_def[&idom]),
            },
        };
        // Walk the block's ops, threading the current version.
        let block = func.block(bid);
        for (op_idx, op) in block.ops.iter().enumerate() {
            match classify(op, alias, &result.slot_access, (bid, op_idx)) {
                MemRole::Use => {
                    let region = result.slot_access.region_at(alias, (bid, op_idx), op);
                    // Region-aware reaching def: skip back through defs whose
                    // region does NOT may-alias this load's region. `current`
                    // and every version it flows through are the candidate
                    // chain; the first may-aliasing one is the reaching def.
                    let reaching = self_reaching_def(&result.defs, current, &region);
                    // A Use defines no new memory version. The reaching version
                    // it reads goes in `block_op_to_use_def`; the full Use node
                    // (region + position) goes in `uses`. Neither goes in `defs`,
                    // which keys on versions that Defs and Phis produce.
                    result.block_op_to_use_def.insert((bid, op_idx), reaching);
                    result.uses.insert(
                        (bid, op_idx),
                        MemAccess::Use {
                            def_ver: reaching,
                            block: bid,
                            op_idx,
                            region,
                        },
                    );
                }
                MemRole::Def => {
                    let region = result.slot_access.region_at(alias, (bid, op_idx), op);
                    let ver = MemVersion(next_version);
                    next_version += 1;
                    result.defs.insert(
                        ver,
                        MemAccess::Def {
                            ver,
                            def_ver: current,
                            block: bid,
                            op_idx,
                            region,
                        },
                    );
                    result.block_op_to_def.insert((bid, op_idx), ver);
                    current = ver;
                }
                MemRole::None => {}
            }
            if !exception_versions.is_empty()
                && let Some(snapshot) = exception_versions.get_mut(&(bid, op_idx))
            {
                // The check only observes pending state on the normal path.
                // Traceback publication belongs to this one taken edge.
                let mut taken = current;
                if op
                    .exception_edge_body()
                    .is_some_and(|body| body.may_write_heap())
                {
                    taken = MemVersion(next_version);
                    next_version += 1;
                    result.defs.insert(
                        taken,
                        MemAccess::Def {
                            ver: taken,
                            def_ver: current,
                            block: bid,
                            op_idx,
                            region: MemRegion::GenericHeap,
                        },
                    );
                }
                *snapshot = Some(taken);
            }
        }

        result.exit_def.insert(bid, current);
    }

    // --- Phase C tail: fill phi incoming edges from predecessors' exits. -----
    // Ordinary predecessors contribute their exit version. Early handler
    // entries contribute the version at each control-transfer operation.
    let phi_versions: Vec<(BlockId, MemVersion)> =
        result.block_phis.iter().map(|(&b, &v)| (b, v)).collect();
    for (bid, phi_ver) in phi_versions {
        let mut incoming: Vec<_> = match handler_incoming.get(&bid) {
            Some(edges) => edges
                .iter()
                .map(|edge| edge.version(&result, &exception_versions))
                .collect(),
            None => pred_map[&bid]
                .iter()
                .filter(|p| reachable.contains(p))
                .map(|&p| (p, result.exit_def[&p]))
                .collect(),
        };
        incoming.sort_unstable();
        if let Some(MemAccess::Phi { incoming: slot, .. }) = result.defs.get_mut(&phi_ver) {
            *slot = incoming;
        }
    }

    // Resolve uses only after every backedge and exceptional input is known.
    for (&site, access) in &mut result.uses {
        let MemAccess::Use {
            def_ver, region, ..
        } = access
        else {
            unreachable!("only reads belong in the use table");
        };
        if matches!(result.defs.get(def_ver), Some(MemAccess::Phi { .. })) {
            *def_ver = phi_reaching_def(&result.defs, *def_ver, region);
            result.block_op_to_use_def.insert(site, *def_ver);
        }
    }
    result.next_version = next_version;
    result
}

/// Resolve only acyclic joins with a single common clobber. Use an explicit
/// stack so deeply nested joins never consume the compiler's call stack.
fn phi_reaching_def(
    defs: &HashMap<MemVersion, MemAccess>,
    phi: MemVersion,
    region: &MemRegion,
) -> MemVersion {
    let mut pending = vec![(phi, false)];
    let mut visited = HashSet::default();
    let mut active = HashSet::default();
    let mut agreed = None;
    while let Some((version, leaving)) = pending.pop() {
        if leaving {
            active.remove(&version);
            continue;
        }
        let reaching = self_reaching_def(defs, version, region);
        if let Some(MemAccess::Phi { incoming, .. }) = defs.get(&reaching) {
            if active.contains(&reaching) || incoming.is_empty() {
                return phi;
            }
            if visited.insert(reaching) {
                active.insert(reaching);
                pending.push((reaching, true));
                pending.extend(incoming.iter().map(|&(_, v)| (v, false)));
            }
        } else if *agreed.get_or_insert(reaching) != reaching {
            return phi;
        }
    }
    agreed.unwrap_or(phi)
}

/// Walk the def-flow chain from `current` and return the first version whose
/// region may-alias `use_region` (the region-aware reaching def). A `Phi` and
/// the `LIVE_ON_ENTRY` floor always match (a phi merges possibly-aliasing
/// versions; live-on-entry is opaque external memory) — so the walk is total.
fn self_reaching_def(
    defs: &HashMap<MemVersion, MemAccess>,
    mut current: MemVersion,
    use_region: &MemRegion,
) -> MemVersion {
    loop {
        match defs.get(&current) {
            Some(MemAccess::Def {
                def_ver, region, ..
            }) => {
                if region.may_alias(use_region) {
                    return current;
                }
                // This def cannot have produced the loaded value; look further
                // back through the version it flows through.
                current = *def_ver;
            }
            // A phi merges versions from multiple paths — conservatively it may
            // carry an aliasing store, so it is a valid (conservative) reaching
            // def. Phase D refines it through `phi_reaching_def`.
            Some(MemAccess::Phi { .. }) => return current,
            // LIVE_ON_ENTRY (version 0, not in `defs`) or any unrecorded
            // version: the opaque external-memory floor, always a match.
            _ => return current,
        }
    }
}
