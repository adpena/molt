//! MemGVN — store-to-load forwarding + redundant-load elimination (S5-2b).
//!
//! The first consumer of the [`MemorySSA`](super::memory_ssa::MemorySSA)
//! substrate (S5-2a). It performs two memory redundancy eliminations over the
//! reaching-def graph MemorySSA provides:
//!
//! 1. **Store-to-load forwarding.** A proven-pure typed-slot load
//!    (`r = obj.<offset>`) whose single reaching memory version is exactly a
//!    ordinary typed-slot store proved release-neutral by the shared pristine-slot
//!    analysis (`store obj.<offset> = v`) to the **same object root and the
//!    same offset** is replaced by `Copy(v)`. The load no longer touches the
//!    heap — it becomes a pure SSA register read of the stored value.
//!
//! 2. **Redundant-load elimination.** Two proven-pure loads of the **same
//!    object root and offset** that read the **same** memory version (no
//!    clobber between them — MemorySSA gives this) collapse: the later load is
//!    replaced by `Copy(<earlier load's result>)`.
//!
//! ## Why an explicit offset/root check on top of `is_direct_def_of_use`
//!
//! MemorySSA's reaching-def is *region-aware*. Direct field accesses carry a
//! byte offset and, when proven, exact allocation identity. Unknown receivers
//! can still alias each other — so MemorySSA's `is_direct_def_of_use` answers the
//! question "is this store the most-recent memory version this load observes?"
//! but NOT "do the store and load name the same byte". In every
//! case the reaching-def relation is **necessary but not sufficient** for
//! forwarding: this pass adds the *sufficient* conditions —
//!
//!   * same object root (transparent-alias-resolved), and
//!   * same statically-known field offset,
//!
//! both read off the concrete `store` / `LoadAttr` operands and the store's
//! shared pristine fact. Only when the
//! reaching def is the single direct def (no phi, no intervening clobber) AND
//! the store and load provably name the *same slot* do we forward. This is
//! fail-closed: a missed equality only prevents an optimization.
//!
//! ## Soundness (a wrong forward is a silent miscompile — the worst class)
//!
//! Forwarding `r = obj.<off>` → `Copy(v)` is sound iff:
//!
//! * **No intervening clobber.** `mem.is_direct_def_of_use(store_ver, load)` is
//!   true ⇒ the store's version is the load's reaching def ⇒ no may-aliasing
//!   `MemoryDef` (in particular no `GenericHeap` call/raise/yield barrier, no
//!   overwriting store) lies on any path between them. A barrier between store
//!   and load produces a fresh version that intercepts the load, and the query
//!   fails. (Test: `forward_blocked_by_interposed_call`.)
//! * **No disagreeing memory phi.** MemorySSA resolves a load's phi to a
//!   store only when every incoming path reaches that store for the load's
//!   region. Paths that reach different versions keep the phi, a *distinct*
//!   version from any store's, so `is_direct_def_of_use` is false at that
//!   join. (Tests: `forward_blocked_by_memory_phi_merge`,
//!   `shared_unwind_join_forwards_only_the_slot_both_edges_agree_on`.)
//! * **Must-alias slot.** Same root + same offset ⇒ the load reads exactly the
//!   bytes the store wrote. Different offset (or different root) is never
//!   forwarded. (Test: `forward_blocked_by_different_offset`.)
//! * **Value dominates the load.** The store's block dominates the load's block
//!   (or is the same block, store before load) — established by the MemorySSA
//!   dominator-tree renaming walk and re-checked here via `dominates` +
//!   op-order, plus the strict-CFG-reachability guard the post-lowering verifier
//!   requires (mirrors `gvn.rs`). So `Copy(v)` never references a value before
//!   its definition.
//!
//! ## Refcount safety (THE soundness keystone — equal values are not equal owners)
//!
//! A typed-slot load returns an **owned** reference: the runtime
//! `molt_guarded_field_get` / `molt_object_field_get` path
//! (`object_field_get_ptr_raw`) unconditionally `inc_ref_bits` the slot value
//! before returning it, so the load's result `r` holds a +1 of its own. The drop
//! plane releases it on its own, at `r`'s last use or at its binding's boundary.
//! `r` equals the forwarded value but is a separate owner: a transparent
//! `Copy(v) → r` would fold both names onto one reference, and the first
//! release of either would free what the other still reads.
//!
//! Therefore every forward goes through the shared replacement authority
//! (`ownership_lattice_min::Replacements`, design 20 §1.2). The load becomes
//! `Copy(source) → r`, an owned alias (`binding_alias`) whose lowering retains
//! exactly the +1 the load performed. A raw source holds no reference, by the
//! drop plane's own raw facts, so its forward stays a transparent `Copy`. No
//! forward places a separate `IncRef`: beside a transparent `Copy`, that
//! reference belongs to no owner the drop plane releases. This holds for both
//! forwarding flavors: an initialization independently takes the slot's own +1
//! (`object_field_set_ptr_raw` `inc_ref_bits(val)`), leaving the stored SSA
//! value's ownership intact; and an earlier load's result is itself an owned +1
//! that the second owned load duplicated.
//!
//! ## Repr safety (the `apply(f, 1<<60, 7)` bigint oracle class)
//!
//! The forwarded value is the *exact* SSA value the store wrote (`v`) or an
//! earlier load's result, and the result `r` keeps its `ValueId`. A raw source
//! forwards through a representation-transparent `Copy(source) → r` that
//! carries the source's repr; an owned alias of a heap source stays boxed.
//! Forwarding therefore can never introduce a repr *more aggressive* than what
//! was already proven: if the stored field value is `MaybeBigInt`, the
//! forwarded result stays boxed, and no trusted-unbox is created.
//! (Differential: `struct_field_forwarding.py`, the `>= 1 << 60` field.)
//!
//! ## Mutation class
//!
//! [`Mutates::OpsOnly`](crate::tir::pass_manager::Mutates::OpsOnly): every
//! rewrite replaces a `LoadAttr` op in place with a `Copy` op — same block,
//! same result `ValueId`, no block/edge/terminator change and no exception-edge
//! op added or removed (`Copy` is a non-throwing, non-terminator op). The
//! CFG-structure analyses stay valid; the ops-sensitive caches (DefMap,
//! AliasAnalysis, MemorySSA) are dropped by the manager's `invalidate_ops`
//! afterward.
//!
//! [`AliasAnalysisResult::region_of`]: super::alias_analysis::AliasAnalysisResult::region_of
//! [`MemRegion::GenericHeap`]: super::alias_analysis::MemRegion::GenericHeap

use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::deterministic_hash::HashMap;

use super::PassStats;
use super::alias_analysis::AliasAnalysis;
use super::memory_ssa::{MemAccess, MemorySSA, typed_slot_store_value};
use super::ownership_lattice_min::Replacements;
use super::value_range::ValueRange;
use crate::tir::analysis::{AnalysisManager, ImmediateDoms, StrictReachable};
use crate::tir::blocks::BlockId;
use crate::tir::dominators::{DominatorTree, exception_edge_binds_handler_arguments};
use crate::tir::function::TirFunction;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::values::ValueId;

/// A planned rewrite of the load at `(block, op_idx)` into `Copy(source)`,
/// preserving the load's result `ValueId`.
struct Forward {
    block: BlockId,
    op_idx: usize,
    /// The SSA value to copy from (a stored value, or an earlier load's result).
    source: ValueId,
}

pub fn run(
    environment: &BackendEnvironment,
    func: &mut TirFunction,
    am: &mut AnalysisManager,
) -> PassStats {
    let mut stats = PassStats {
        name: "mem_gvn",
        ..Default::default()
    };

    // Only direct typed-slot loads can consume the reaching definitions here.
    // The diagnostic also inspects other memory operations.
    let diag = environment.enabled(BackendEnv::MOLT_MEMGVN_DIAG);
    if !func
        .blocks()
        .flat_map(|b| &b.ops)
        .any(|op| diag || op.plain_typed_slot_load().is_some())
    {
        return stats;
    }

    am.get::<MemorySSA>(func);
    // Strict-CFG reachability (terminator-only): forwarded copies stay within
    // blocks reachable via terminators, the same conservative rule `gvn.rs`
    // applies to cross-block copies (it came from the deleted LIR verifier).
    am.get::<StrictReachable>(func);
    let strict_reachable = am
        .cached::<StrictReachable>()
        .expect("computed reachability");
    let alias = am
        .cached::<AliasAnalysis>()
        .expect("MemorySSA alias dependency");
    let mem = am.cached::<MemorySSA>().expect("computed MemorySSA");
    let tree = am
        .cached::<ImmediateDoms>()
        .expect("MemorySSA dominator dependency");

    // Map every stored memory version to the (target_root, offset, value) it
    // wrote, so a load's reaching def can be matched against the must-alias
    // slot. Only ordinary stores whose exact sites have shared pristine-slot
    // facts are forwardable sources. Every other `store` may run the old
    // value's destructor after writing, so reentrant Python can change the slot
    // again; it remains a `GenericHeap` clobber and is never in this map. Calls,
    // raises, and yields likewise have no slot value and cannot forward.
    let mut store_def_slot: HashMap<u32, (ValueId, i64, ValueId)> = HashMap::default();
    for access in mem.defs.values() {
        if let MemAccess::Def {
            ver, block, op_idx, ..
        } = access
            && mem.slot_access.stores.contains_key(&(*block, *op_idx))
            && let Some(op) = func.get_block(*block).and_then(|b| b.ops.get(*op_idx))
            && let Some((target, value, offset)) = typed_slot_store_value(op)
        {
            store_def_slot.insert(ver.0, (alias.root(target), offset, value));
        }
    }

    // For redundant-load elimination: the first load observed for a given
    // (reaching_version, root, offset) becomes the leader; later loads reading
    // the SAME memory version of the SAME slot copy from it. Keyed structurally
    // so two loads only collapse when they provably read the same bytes under
    // the same memory version.
    let mut load_leader: HashMap<(u32, ValueId, i64), (BlockId, usize, ValueId)> =
        HashMap::default();

    let mut forwards: Vec<Forward> = Vec::new();

    if diag {
        let mut n_load = 0usize;
        let mut n_store = 0usize;
        let mut kinds: std::collections::BTreeMap<String, usize> = Default::default();
        for b in func.blocks() {
            for o in &b.ops {
                if matches!(o.opcode, OpCode::LoadAttr | OpCode::StoreAttr) {
                    if o.opcode == OpCode::LoadAttr {
                        n_load += 1
                    } else {
                        n_store += 1
                    }
                    let k = match o.origin {
                        Some(s) => s.to_string(),
                        _ => "<none>".into(),
                    };
                    *kinds.entry(format!("{:?}:{k}", o.opcode)).or_default() += 1;
                }
            }
        }
        if n_load + n_store > 0 || !mem.uses.is_empty() {
            eprintln!(
                "[MEMGVN_DIAG] fn={} loadattr={n_load} storeattr={n_store} mem_uses={} store_def_slots={} kinds={:?}",
                func.name,
                mem.uses.len(),
                store_def_slot.len(),
                kinds,
            );
        }
        if environment
            .var(BackendEnv::MOLT_MEMGVN_DUMP)
            .map(|p| func.name.contains(&p))
            .unwrap_or(false)
        {
            for (bid, b) in func.block_entries() {
                for (oi, o) in b.ops.iter().enumerate() {
                    let defv = mem.def_at(bid, oi).map(|v| v.0);
                    let usev = mem.reaching_def_for_use(bid, oi).map(|v| v.0);
                    eprintln!(
                        "[MEMGVN_OP] fn={} blk={} op={oi} {:?} kind={:?} region={:?} def={defv:?} use={usev:?}",
                        func.name,
                        bid.0,
                        o.opcode,
                        o.origin,
                        mem.slot_access.region_at(alias, (bid, oi), o),
                    );
                }
            }
        }
    }

    // Iterate the recorded Uses in a deterministic order (block id, then op
    // index) so leader selection and the resulting rewrites are stable.
    let mut use_positions: Vec<(BlockId, usize)> = mem.uses.keys().copied().collect();
    use_positions.sort_unstable_by_key(|(b, i)| (b.0, *i));

    for (block, op_idx) in use_positions {
        let Some(load_op) = func.get_block(block).and_then(|b| b.ops.get(op_idx)) else {
            continue;
        };
        if diag {
            eprintln!(
                "[MEMGVN_USE0] fn={} blk={} op={op_idx} opcode={:?} nops={} offset={:?} kind={:?} typed_slot={:?}",
                func.name,
                block.0,
                load_op.opcode,
                load_op.operands.len(),
                load_op.field_offset(),
                load_op.origin,
                load_op.plain_typed_slot_load(),
            );
        }
        // Only proven-pure typed-slot loads carry a forwardable (obj, offset).
        let Some((load_obj, load_offset)) = load_op.plain_typed_slot_load() else {
            continue;
        };
        let load_root = alias.root(load_obj);
        let load_result = load_op.results[0];

        let Some(reaching) = mem.reaching_def_for_use(block, op_idx) else {
            continue;
        };

        if diag {
            let in_store = store_def_slot.get(&reaching.0).copied();
            eprintln!(
                "[MEMGVN_USE] fn={} blk={} op={op_idx} root={:?} off={load_offset} reaching=v{} \
                 store_slot={:?} is_direct={} leader={:?}",
                func.name,
                block.0,
                load_root.0,
                reaching.0,
                in_store.map(|(r, o, _)| (r.0, o)),
                mem.is_direct_def_of_use(reaching, block, op_idx),
                load_leader
                    .get(&(reaching.0, load_root, load_offset))
                    .map(|(b, _, v)| (b.0, v.0)),
            );
        }

        // ── 1. Store-to-load forwarding ────────────────────────────────────
        // The reaching def must be EXACTLY this store version (a single direct
        // def — never a phi or an intervening clobber) AND name the same slot.
        if let Some(&(store_root, store_offset, stored_value)) = store_def_slot.get(&reaching.0)
            && store_root == load_root
            && store_offset == load_offset
            && mem.is_direct_def_of_use(reaching, block, op_idx)
        {
            // Locate the store's defining block to check dominance / strict
            // reachability of the forwarded value into the load's block.
            if let Some(MemAccess::Def {
                block: store_block, ..
            }) = mem.access(reaching)
                && value_reaches_use(*store_block, block, tree, strict_reachable)
            {
                forwards.push(Forward {
                    block,
                    op_idx,
                    source: stored_value,
                });
                // A forwarded load is itself a witness of (version, slot): a
                // later load of the same slot under the same version may copy
                // from this load's result too. Register it as the leader if
                // none exists yet.
                load_leader
                    .entry((reaching.0, load_root, load_offset))
                    .or_insert((block, op_idx, load_result));
                continue;
            }
        }

        // ── 2. Redundant-load elimination ──────────────────────────────────
        // A prior load of the same slot under the same reaching version, whose
        // block dominates this one (and is strict-CFG-reachable), is a valid
        // source for a Copy.
        let key = (reaching.0, load_root, load_offset);
        if let Some(&(leader_block, leader_index, leader_result)) = load_leader.get(&key) {
            if value_reaches_use(leader_block, block, tree, strict_reachable)
                // A block can dominate the join even though a taken edge
                // left before the leader executed.
                && (leader_block == block || !func.block(leader_block).ops[..leader_index]
                    .iter().any(|op| exception_edge_binds_handler_arguments(op.opcode)))
                && leader_result != load_result
            {
                forwards.push(Forward {
                    block,
                    op_idx,
                    source: leader_result,
                });
                continue;
            }
            // Leader is not in scope for this use (e.g. a sibling block) — this
            // load becomes a fresh leader for its own dominated region.
            load_leader.insert(key, (block, op_idx, load_result));
        } else {
            load_leader.insert(key, (block, op_idx, load_result));
        }
    }

    // Apply the rewrites. Each forwarded LoadAttr becomes, IN PLACE,
    // `Copy(source) -> r` (r = the load's original result ValueId), so
    // downstream uses and the value's repr are unchanged. The load returned an
    // owned reference, and the replacement authority keeps it: the Copy
    // becomes an owned alias unless `source` is a raw carrier (see the
    // module-level "Refcount safety" note). An in-place rewrite shifts no op
    // index, so the forwards apply in any order.
    if forwards.is_empty() {
        return stats;
    }
    let mut owners = Replacements::new(func);
    for fwd in &forwards {
        let Some(load) = func
            .get_block_mut(fwd.block)
            .and_then(|block| block.ops.get_mut(fwd.op_idx))
        else {
            continue;
        };
        // Defensive: only rewrite if it is still the load we planned for.
        if load.opcode != OpCode::LoadAttr {
            continue;
        }
        let mut copy_op = TirOp::new(OpCode::Copy, vec![fwd.source], vec![load.results[0]]);
        copy_op.inherit_source_from(load);
        owners.record(load);
        *load = copy_op;
        stats.values_changed += 1;
    }
    let ranges = am.get::<ValueRange>(func);
    owners.finish(func, Some(ranges));

    stats
}

/// True when a value defined in `def_block` provably reaches a use in
/// `use_block`: `def_block` dominates `use_block`, and (for a cross-block
/// forward) both blocks are strict-CFG-reachable so the post-lowering verifier
/// accepts the new operand. Same-block forwards bypass the strict-CFG check
/// (the verifier orders same-block defs/uses by op index, and the MemorySSA
/// renaming walk guarantees the def precedes the use within the block).
fn value_reaches_use(
    def_block: BlockId,
    use_block: BlockId,
    tree: &DominatorTree,
    strict_reachable: &molt_ir::deterministic_hash::HashSet<BlockId>,
) -> bool {
    if !tree.dominates(def_block, use_block) {
        return false;
    }
    if def_block == use_block {
        return true;
    }
    strict_reachable.contains(&def_block) && strict_reachable.contains(&use_block)
}
