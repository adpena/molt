//! Partial escape analysis with materialization (design 79, part 4; HF-682).
//!
//! A planned allocation of a quiet class (fact 1: its release, and every
//! release of what its fields hold, runs no code) becomes a set of SSA field
//! values when every use of the object is one this pass understands:
//!
//! * a fixed-offset store proven to run on its inline path (the fresh-store
//!   proof, part 2) replaces a field value;
//! * a fixed-offset load of a known field becomes an owned alias of the value;
//! * a copy names the same object;
//! * an edge passes the object to a block parameter every edge of which
//!   passes the same web of objects or `None` (a header carrying a lazy home
//!   binding, part 3): the parameter becomes one parameter per field;
//! * a frame home write is a materialization point: the object is allocated
//!   there, its fields stored in layout order, and the write takes it.
//!
//! Owned placement (part 3) runs first and leaves home writes only where a
//! reader runs, so an object whose writes are all cold is allocated only on
//! cold paths. Any other use (a call, a return, a store into another object,
//! a check's payload, an unknown field) leaves the object on the heap.
//!
//! A materialization publishes the object into its home slot: a reader may
//! keep or change it. From there on the object is that one allocation on that
//! path, so the pass tracks, per object, whether it is published (PEA's
//! *materialized* state). The home slot holds the published object until
//! something else writes the slot, so a later write of a published object to
//! that slot is dropped; a merge of published and unpublished paths carries a
//! raw `bool` in a parameter, and a write after it materializes only when the
//! flag is clear. A web that reuses a publication writes one slot; a write
//! after another value took its slot, and a field access after a publication,
//! refuse the candidate.
//!
//! Invariants:
//! 1. Identity: one object per path. A write reuses the object an earlier
//!    write published; every other identity use of the web refuses the
//!    candidate.
//! 2. Reference counts: a virtual object owns no reference. Each field value
//!    keeps its own SSA reference until its last use; a materialization's
//!    stores retain it as the eager stores did. Drop insertion runs after this
//!    pass. The field values are exact builtin scalars or quiet instances, so
//!    their release time is unobservable (fact 1).
//! 3. Frame state: a reader sees the object a write materializes from the
//!    field values the eager object held at that point.
//! 4. Allocation failure: a materialization's MemoryError surfaces at the
//!    materialization point (verified subset contract).

use crate::tir::op_kinds_generated::ProofKind;
use std::collections::{BTreeMap, BTreeSet};

use molt_ir::OpKind;
use molt_ir::deterministic_hash::{HashMap, HashSet};

use crate::tir::blocks::{BlockId, Terminator};
use crate::tir::function::TirFunction;
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::{TirValue, ValueId};

use super::PassStats;

#[cfg(test)]
mod tests;

/// One field word's value at a program point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    /// The allocation's immortal missing word: never stored.
    Missing,
    Value(ValueId),
}

/// Field values by offset.
type Fields = BTreeMap<i64, Field>;

/// Whether an object has been published on the paths reaching a point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Publication {
    Unpublished,
    /// Every path published it, and its home slot still holds it.
    Published,
    /// Some paths published it and some did not: a `bool` parameter says
    /// which.
    Mixed,
    /// Some path published it and then wrote its slot with something else.
    Clobbered,
}

impl Publication {
    fn meet(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::Clobbered, _) | (_, Self::Clobbered) => Self::Clobbered,
            _ => Self::Mixed,
        }
    }
}

/// Publication of each object root (the allocation, the web parameters).
type Publications = BTreeMap<ValueId, Publication>;

/// The publication dataflow's result for one candidate.
struct PublicationPlan {
    /// The publication before each write.
    at: BTreeMap<(BlockId, usize), Publication>,
    /// Merge blocks that carry an object root's publication in a parameter.
    params: BTreeSet<(BlockId, ValueId)>,
    /// Each block's publications on entry.
    entry: HashMap<BlockId, Publications>,
}

/// How the pass rewrites one operation of a virtualized web.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Allocation,
    Store,
    Load,
    Copy,
    Materialize,
}

/// A candidate allocation's analysis, before any rewrite.
struct Plan {
    class: ValueId,
    /// The allocation op's attributes, which each materialization keeps.
    attrs: crate::tir::ops::AttrDict,
    span: Option<(u32, u32)>,
    /// The allocation's own failure check; each materialization repeats it,
    /// so its MemoryError raises as an Origin there.
    check: TirOp,
    /// Web block parameters: block -> parameter indices.
    params: BTreeMap<BlockId, Vec<usize>>,
    /// Field offsets each web parameter carries.
    param_fields: BTreeMap<ValueId, Vec<i64>>,
    uses: BTreeMap<(BlockId, usize), Use>,
    /// The field values at each load or materialization, by site.
    fields_at: BTreeMap<(BlockId, usize), Fields>,
    /// The fields each edge passes into a web parameter: (pred, edge index,
    /// param value) -> fields, or `None` when the edge passes `None`.
    edge_fields: BTreeMap<(BlockId, usize, ValueId), Option<Fields>>,
    /// The object root each edge passes into a web parameter, or `None`.
    edge_roots: BTreeMap<(BlockId, usize, ValueId), Option<ValueId>>,
    /// The allocation's result.
    root: ValueId,
    /// Each value's object, through copies and home-store views.
    object_of: HashMap<ValueId, ValueId>,
    publication: PublicationPlan,
}

/// Virtualize every planned allocation of a quiet class whose uses are all
/// virtualizable (module docs).
pub fn run(func: &mut TirFunction) -> PassStats {
    let mut stats = PassStats {
        name: "partial_escape",
        ..Default::default()
    };
    let mut refused: HashSet<(BlockId, usize)> = HashSet::default();
    loop {
        let candidates: Vec<(BlockId, usize)> = func
            .blocks
            .iter()
            .flat_map(|(&bid, block)| {
                block
                    .ops
                    .iter()
                    .enumerate()
                    .filter(|(_, op)| {
                        op.has_proof(ProofKind::ReleaseUnobservable)
                            && super::typed_slot_access::boxed_allocation_layout(op).is_some()
                    })
                    .map(move |(index, _)| (bid, index))
            })
            .filter(|site| !refused.contains(site))
            .collect();
        let Some(plan) = candidates
            .into_iter()
            .find_map(|site| match plan(func, site) {
                Ok(plan) => Some(plan),
                Err(reason) => {
                    if crate::tir::pass_manager::trace_func_enabled(&func.name) {
                        eprintln!("[TIR-PEA] {} {site:?}: refused: {reason}", func.name);
                    }
                    refused.insert(site);
                    None
                }
            })
        else {
            return stats;
        };
        apply(func, plan, &mut stats);
        // Positions moved: plan again from the rewritten body.
        refused.clear();
    }
}

fn plan(func: &TirFunction, site: (BlockId, usize)) -> Result<Plan, &'static str> {
    let allocation_op = &func.blocks[&site.0].ops[site.1];
    let layout = super::typed_slot_access::boxed_allocation_layout(allocation_op)
        .ok_or("no fixed layout")?;
    let root = layout.result;
    let [class] = allocation_op.operands[..] else {
        return Err("allocation shape");
    };
    // One handler serves every point of a body without handlers: the
    // allocation's check names the handler each materialization raises to.
    if func.has_exception_handlers() {
        return Err("the body has handlers: a materialization may sit in another region");
    }
    let check = func.blocks[&site.0]
        .ops
        .get(site.1 + 1)
        .filter(|op| {
            op.opcode == OpCode::CheckException
                && !op.is_async_work_poll()
                && op.operands.is_empty()
                && op.results.is_empty()
        })
        .cloned()
        .ok_or("the allocation's failure has no check")?;
    // Placement may have sent the check to a block that writes the homes the
    // allocation's failure shows; a materialization's failure raises to the
    // handler that block continues to.
    let labels = crate::tir::dominators::exception_label_to_block(func);
    let check = {
        let mut check = check;
        let target = crate::tir::dominators::exception_transfer_target(&check, &labels)
            .ok_or("the allocation's check has no handler")?;
        let handler = super::frame_home_placement::failure_handler(func, target).unwrap_or(target);
        let label = *func
            .label_id_map
            .get(&handler.0)
            .ok_or("the handler has no label")?;
        check.attrs.insert("value".into(), AttrValue::Int(label));
        check
    };
    let object_of = super::value_identity::build_forwarding_map(
        func,
        super::value_identity::forwarded_python_value_source,
    );
    let object = |value: ValueId| super::value_identity::resolve_copy(&object_of, value);
    let nones: HashSet<ValueId> = func
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .filter(|op| op.opcode == OpCode::ConstNone)
        .flat_map(|op| op.results.iter().copied())
        .collect();

    // Web parameters: every edge passes the web or `None` (optimistic).
    let mut inputs: HashMap<ValueId, Vec<(BlockId, usize, ValueId)>> = HashMap::default();
    let mut param_site: HashMap<ValueId, (BlockId, usize)> = HashMap::default();
    for (&bid, block) in &func.blocks {
        for (index, arg) in block.args.iter().enumerate() {
            param_site.insert(arg.id, (bid, index));
        }
    }
    for (&bid, block) in &func.blocks {
        let mut edge = 0;
        block.terminator.for_each_edge(|target, args| {
            if let Some(params) = func.blocks.get(&target).map(|t| &t.args) {
                for (param, &arg) in params.iter().zip(args) {
                    inputs
                        .entry(param.id)
                        .or_default()
                        .push((bid, edge, object(arg)));
                }
            }
            edge += 1;
        });
    }
    let handlers = crate::tir::type_refine::handler_entry_blocks(func);
    let mut web: HashSet<ValueId> = inputs
        .iter()
        .filter(|(param, edges)| {
            !handlers.contains(&param_site[param].0)
                && edges.iter().any(|&(_, _, input)| input == root)
        })
        .map(|(&param, _)| param)
        .collect();
    loop {
        let refuted: Vec<ValueId> = web
            .iter()
            .copied()
            .filter(|param| {
                !inputs[param].iter().all(|&(_, _, input)| {
                    input == root || nones.contains(&input) || web.contains(&input)
                })
            })
            .collect();
        if refuted.is_empty() {
            break;
        }
        for param in refuted {
            web.remove(&param);
        }
    }
    web.insert(root);
    let in_web = |value: ValueId| web.contains(&object(value));

    // Classify every use of the web.
    let mut uses: BTreeMap<(BlockId, usize), Use> = BTreeMap::new();
    let mut offsets: BTreeSet<i64> = BTreeSet::new();
    for (&bid, block) in &func.blocks {
        for (index, op) in block.ops.iter().enumerate() {
            if (bid, index) == site {
                uses.insert((bid, index), Use::Allocation);
                continue;
            }
            if !op.operands.iter().any(|&value| in_web(value)) {
                continue;
            }
            if let Some((target, offset)) = op.plain_typed_slot_store() {
                if in_web(target)
                    && !in_web(op.operands[1])
                    && op.has_proof(ProofKind::Nothrow)
                    && layout.admits_field_offset(offset)
                {
                    offsets.insert(offset);
                    uses.insert((bid, index), Use::Store);
                    continue;
                }
                return Err("a store publishes the object or is not proven fresh");
            }
            if let Some((target, offset)) = op.plain_typed_slot_load() {
                if !layout.admits_field_offset(offset) || !in_web(target) {
                    return Err("a load outside the layout");
                }
                uses.insert((bid, index), Use::Load);
                continue;
            }
            if op.opcode == OpCode::Copy && op.origin == Some(OpKind::FrameHomeStore) {
                if !op.results.is_empty() || op.operands.len() != 1 {
                    return Err("an eager home store keeps a view of the object");
                }
                uses.insert((bid, index), Use::Materialize);
                continue;
            }
            if super::value_identity::copy_value_source(op).is_some() {
                uses.insert((bid, index), Use::Copy);
                continue;
            }
            return Err("an operation the pass does not virtualize uses the object");
        }
        let mut direct = false;
        block
            .terminator
            .for_each_direct_value(|value| direct |= in_web(value));
        if direct {
            return Err("a terminator reads the object");
        }
        let mut stray = false;
        block.terminator.for_each_edge(|target, args| {
            let params = &func.blocks[&target].args;
            for (param, &arg) in params.iter().zip(args) {
                if in_web(arg) && !web.contains(&param.id) {
                    stray = true;
                }
            }
        });
        if stray {
            return Err("an edge passes the object to a parameter outside the web");
        }
    }

    // Field values along the CFG: a must analysis over the web's roots.
    let order = crate::tir::dominators::executable_reverse_postorder(func);
    let preds = crate::tir::dominators::build_pred_map(func);
    let missing: Fields = offsets
        .iter()
        .map(|&offset| (offset, Field::Missing))
        .collect();
    let mut exits: HashMap<BlockId, HashMap<ValueId, Fields>> = HashMap::default();
    let mut handler_states: HashMap<BlockId, Vec<HashMap<ValueId, Fields>>> = HashMap::default();
    let mut fields_at: BTreeMap<(BlockId, usize), Fields> = BTreeMap::new();
    let mut param_fields: BTreeMap<ValueId, Vec<i64>> = BTreeMap::new();
    let mut param_values: HashMap<ValueId, Fields> = HashMap::default();
    // A web parameter carries each field every non-None edge passes.
    for &param in web.iter().filter(|&&param| param != root) {
        param_fields.insert(param, offsets.iter().copied().collect());
        param_values.insert(param, Fields::new());
    }
    // Two sweeps: the first settles loop-carried parameters' fields from
    // their latches, the second records every site.
    let mut edge_fields: BTreeMap<(BlockId, usize, ValueId), Option<Fields>> = BTreeMap::new();
    for sweep in 0..2 {
        exits.clear();
        handler_states.clear();
        for &bid in &order {
            let block = &func.blocks[&bid];
            // Entry state: what every executed predecessor agrees on.
            let mut state: Option<HashMap<ValueId, Fields>> = None;
            let incoming = preds.get(&bid).map(Vec::as_slice).unwrap_or(&[]);
            let mut sources: Vec<&HashMap<ValueId, Fields>> =
                incoming.iter().filter_map(|pred| exits.get(pred)).collect();
            if let Some(handled) = handler_states.get(&bid) {
                sources.extend(handled.iter());
            }
            for source in sources {
                state = Some(match state {
                    None => source.clone(),
                    Some(mut current) => {
                        current.retain(|root, fields| source.get(root) == Some(fields));
                        current
                    }
                });
            }
            let mut state = state.unwrap_or_default();
            for arg in &block.args {
                if web.contains(&arg.id) && arg.id != root {
                    state.insert(arg.id, param_values[&arg.id].clone());
                }
            }
            for (index, op) in block.ops.iter().enumerate() {
                if let Some(handler) =
                    crate::tir::dominators::exception_transfer_target(op, &labels)
                {
                    handler_states
                        .entry(handler)
                        .or_default()
                        .push(state.clone());
                }
                match uses.get(&(bid, index)) {
                    Some(Use::Allocation) => {
                        state.insert(root, missing.clone());
                    }
                    Some(Use::Store) => {
                        let (target, offset) = op.plain_typed_slot_store().expect("store");
                        let Some(fields) = state.get_mut(&object(target)) else {
                            if sweep == 1 {
                                return Err("a store's object is not known here");
                            }
                            continue;
                        };
                        fields.insert(offset, Field::Value(op.operands[1]));
                    }
                    Some(Use::Load | Use::Materialize) => {
                        let fields = state.get(&object(op.operands[0])).cloned();
                        if sweep == 1 {
                            let fields = fields.ok_or("a reader's object is not known here")?;
                            if let Some((_, offset)) = op.plain_typed_slot_load()
                                && !matches!(fields.get(&offset), Some(Field::Value(_)))
                            {
                                return Err("a load of a word the object may not hold");
                            }
                            fields_at.insert((bid, index), fields);
                        }
                    }
                    Some(Use::Copy) | None => {}
                }
            }
            if sweep == 1 {
                let mut edge = 0;
                let mut unknown = false;
                block.terminator.for_each_edge(|target, args| {
                    for (param, &arg) in func.blocks[&target].args.iter().zip(args) {
                        if !web.contains(&param.id) {
                            continue;
                        }
                        let passed = if nones.contains(&object(arg)) {
                            None
                        } else {
                            match state.get(&object(arg)) {
                                Some(fields) => Some(fields.clone()),
                                None => {
                                    unknown = true;
                                    None
                                }
                            }
                        };
                        edge_fields.insert((bid, edge, param.id), passed);
                    }
                    edge += 1;
                });
                if unknown {
                    return Err("an edge passes an object whose fields are not known");
                }
            }
            exits.insert(bid, state);
        }
        // Parameter fields: one fresh value per carried field; the values
        // are placeholders the rewrite allocates.
        for (&param, carried) in &param_fields {
            let fields = carried
                .iter()
                .map(|&offset| (offset, Field::Value(param)))
                .collect();
            param_values.insert(param, fields);
        }
    }
    // A field one non-None edge leaves missing cannot ride in a parameter.
    for (&(_, _, param), passed) in &edge_fields {
        if let Some(fields) = passed
            && param_fields[&param]
                .iter()
                .any(|offset| fields.get(offset) == Some(&Field::Missing))
        {
            return Err("an edge passes a field the object never stored");
        }
    }
    // An allocation every write of which sits in its own block already is
    // its own materialization: nothing moves (and this pass's own
    // materializations stay put).
    if uses
        .iter()
        .all(|(&(bid, _), use_)| *use_ != Use::Materialize || bid == site.0)
        && web.len() == 1
        && !uses.values().any(|use_| *use_ == Use::Load)
        && uses.values().any(|use_| *use_ == Use::Materialize)
    {
        return Err("every write already sits with the allocation");
    }
    // The class must be available at every materialization.
    let doms = crate::tir::dominators::compute_dominator_tree(func, &preds);
    let class_block = func
        .blocks
        .iter()
        .find_map(|(&bid, block)| {
            (block.args.iter().any(|arg| arg.id == class)
                || block.ops.iter().any(|op| op.results.contains(&class)))
            .then_some(bid)
        })
        .ok_or("the class has no definition")?;
    for &(bid, _) in uses
        .iter()
        .filter(|(_, use_)| **use_ == Use::Materialize)
        .map(|(site, _)| site)
    {
        if bid != class_block && !doms.dominates(class_block, bid) {
            return Err("the class does not dominate a materialization");
        }
    }
    let mut params: BTreeMap<BlockId, Vec<usize>> = BTreeMap::new();
    for &param in web.iter().filter(|&&param| param != root) {
        let (bid, index) = param_site[&param];
        params.entry(bid).or_default().push(index);
    }
    let mut edge_roots: BTreeMap<(BlockId, usize, ValueId), Option<ValueId>> = BTreeMap::new();
    for (&param, edges) in &inputs {
        if web.contains(&param) {
            for &(pred, edge, input) in edges {
                let passed = (!nones.contains(&input)).then_some(input);
                edge_roots.insert((pred, edge, param), passed);
            }
        }
    }
    let publication = publications(func, &labels, &uses, &object, root, &edge_roots)?;
    Ok(Plan {
        class,
        attrs: allocation_op.attrs.clone(),
        span: allocation_op.source_span,
        check,
        params,
        param_fields,
        uses,
        fields_at,
        edge_fields,
        edge_roots,
        root,
        object_of: object_of.clone(),
        publication,
    })
}

/// Each object's publication along the CFG (module docs): the state before
/// each write, and the merge blocks whose entry needs a parameter for it.
fn publications(
    func: &TirFunction,
    labels: &HashMap<i64, BlockId>,
    uses: &BTreeMap<(BlockId, usize), Use>,
    object: &dyn Fn(ValueId) -> ValueId,
    root: ValueId,
    edge_roots: &BTreeMap<(BlockId, usize, ValueId), Option<ValueId>>,
) -> Result<PublicationPlan, &'static str> {
    let mut entry: HashMap<BlockId, Publications> = HashMap::default();
    let mut incoming: HashMap<BlockId, usize> = HashMap::default();
    let mut exception_targets: HashSet<BlockId> = HashSet::default();
    for block in func.blocks.values() {
        block
            .terminator
            .for_each_edge(|target, _| *incoming.entry(target).or_default() += 1);
        for op in &block.ops {
            if let Some(handler) = crate::tir::dominators::exception_transfer_target(op, labels) {
                *incoming.entry(handler).or_default() += 1;
                exception_targets.insert(handler);
            }
        }
    }
    let meet_into = |entry: &mut HashMap<BlockId, Publications>,
                     target: BlockId,
                     state: Publications|
     -> bool {
        match entry.get_mut(&target) {
            None => {
                entry.insert(target, state);
                true
            }
            Some(current) => {
                let before = current.clone();
                current.retain(|key, publication| match state.get(key) {
                    Some(&other) => {
                        *publication = publication.meet(other);
                        true
                    }
                    None => false,
                });
                *current != before
            }
        }
    };
    // One walk of a block: the state after each op, the writes' states and
    // the states each successor receives.
    type Walk = (
        Vec<((BlockId, usize), Publication)>,
        Vec<(BlockId, Publications)>,
    );
    // The slots the web writes.
    let slots: BTreeSet<Option<usize>> = uses
        .iter()
        .filter(|(_, use_)| **use_ == Use::Materialize)
        .map(|(&(bid, index), _)| {
            super::frame_location_placement::home_slot(&func.blocks[&bid].ops[index])
        })
        .collect();
    // Every other publication leaves its slot when the slot is rewritten.
    let clobber = |state: &mut Publications, keep: Option<ValueId>| {
        for (key, publication) in state.iter_mut() {
            if Some(*key) != keep
                && matches!(publication, Publication::Published | Publication::Mixed)
            {
                *publication = Publication::Clobbered;
            }
        }
    };
    let walk = |bid: BlockId, mut state: Publications| -> Result<Walk, &'static str> {
        let block = &func.blocks[&bid];
        let mut writes = Vec::new();
        let mut out = Vec::new();
        for (index, op) in block.ops.iter().enumerate() {
            if let Some(handler) = crate::tir::dominators::exception_transfer_target(op, labels) {
                out.push((handler, state.clone()));
            }
            if !uses.contains_key(&(bid, index)) && rewrites_slot(op, &slots) {
                clobber(&mut state, None);
            }
            match uses.get(&(bid, index)) {
                Some(Use::Allocation) => {
                    state.insert(root, Publication::Unpublished);
                }
                Some(Use::Store | Use::Load) => {
                    let target = op.operands[0];
                    if state.get(&object(target)) != Some(&Publication::Unpublished) {
                        return Err("a field access after the object may be published");
                    }
                }
                Some(Use::Materialize) => {
                    let key = object(op.operands[0]);
                    let before = *state
                        .get(&key)
                        .ok_or("a write's object is not known here")?;
                    if before == Publication::Clobbered {
                        return Err("a write after its slot held another value");
                    }
                    writes.push(((bid, index), before));
                    clobber(&mut state, Some(key));
                    state.insert(key, Publication::Published);
                }
                Some(Use::Copy) | None => {}
            }
        }
        let mut edge = 0;
        block.terminator.for_each_edge(|target, _| {
            let mut passed = state.clone();
            for arg in &func.blocks[&target].args {
                if let Some(input) = edge_roots.get(&(bid, edge, arg.id)) {
                    let publication = match input {
                        None => Publication::Unpublished,
                        Some(input) => state
                            .get(input)
                            .copied()
                            .unwrap_or(Publication::Unpublished),
                    };
                    passed.insert(arg.id, publication);
                }
            }
            out.push((target, passed));
            edge += 1;
        });
        Ok((writes, out))
    };
    entry.insert(func.entry_block, Publications::new());
    let mut pending = vec![func.entry_block];
    let mut queued: HashSet<BlockId> = HashSet::default();
    while let Some(bid) = pending.pop() {
        queued.remove(&bid);
        let (_, out) = walk(bid, entry[&bid].clone())?;
        for (target, state) in out {
            if meet_into(&mut entry, target, state) && queued.insert(target) {
                pending.push(target);
            }
        }
    }
    let mut published_at = BTreeMap::new();
    let mut params = BTreeSet::new();
    for (&bid, state) in &entry {
        let (writes, _) = walk(bid, state.clone())?;
        published_at.extend(writes);
        for (&key, &publication) in state {
            if publication == Publication::Mixed && incoming.get(&bid).copied().unwrap_or(0) > 1 {
                if exception_targets.contains(&bid) {
                    return Err("an exception edge merges published and unpublished paths");
                }
                params.insert((bid, key));
            }
        }
    }
    // A dropped or conditional write relies on the slot holding the object:
    // one slot for the whole web.
    if slots.len() > 1
        && published_at
            .values()
            .any(|publication| *publication != Publication::Unpublished)
    {
        return Err("a web that reuses a publication writes more than one slot");
    }
    // A conditional write splits its block: it must be the block's last use
    // of the web and sit outside the structured-loop metadata.
    for (&(bid, index), &publication) in &published_at {
        if publication == Publication::Mixed
            && (func
                .loop_roles
                .get(&bid)
                .is_some_and(|role| *role != crate::tir::blocks::LoopRole::None)
                || uses
                    .range((bid, index + 1)..=(bid, usize::MAX))
                    .next()
                    .is_some())
        {
            return Err("a conditional write must be its block's last use of the object");
        }
    }
    Ok(PublicationPlan {
        at: published_at,
        params,
        entry,
    })
}

/// Whether `op`, not a write of the web, can change what one of the web's
/// slots holds.
fn rewrites_slot(op: &TirOp, slots: &BTreeSet<Option<usize>>) -> bool {
    if op.opcode != OpCode::Copy {
        return false;
    }
    match op.origin {
        Some(OpKind::FrameLocalsSet) => true,
        Some(
            OpKind::FrameHomeStore
            | OpKind::FrameHomeTake
            | OpKind::FrameHomeClear
            | OpKind::FrameHomeCell
            | OpKind::FrameHomePrivateCell,
        ) => {
            let slot = super::frame_location_placement::home_slot(op);
            slot.is_none() || slots.contains(&slot) || slots.contains(&None)
        }
        _ => false,
    }
}

/// The zero a `None` edge passes for a carried field no read sees.
fn zero_for(ty: &TirType, result: ValueId) -> TirOp {
    match ty {
        TirType::I64 => {
            let mut op = TirOp::new(OpCode::ConstInt, vec![], vec![result]);
            op.attrs.insert("value".into(), AttrValue::Int(0));
            op
        }
        TirType::F64 => {
            let mut op = TirOp::new(OpCode::ConstFloat, vec![], vec![result]);
            op.attrs.insert("f_value".into(), AttrValue::Float(0.0));
            op
        }
        TirType::Bool => {
            let mut op = TirOp::new(OpCode::ConstBool, vec![], vec![result]);
            op.attrs.insert("value".into(), AttrValue::Bool(false));
            op
        }
        _ => TirOp::new(OpCode::ConstNone, vec![], vec![result]),
    }
}

fn apply(func: &mut TirFunction, plan: Plan, stats: &mut PassStats) {
    // 1. Each web parameter becomes one parameter per carried field.
    let mut replacement: HashMap<ValueId, HashMap<i64, ValueId>> = HashMap::default();
    for (&param, offsets) in &plan.param_fields {
        let mut types: BTreeMap<i64, TirType> = BTreeMap::new();
        for passed in plan
            .edge_fields
            .iter()
            .filter(|((_, _, p), _)| *p == param)
            .filter_map(|(_, passed)| passed.as_ref())
        {
            for &offset in offsets {
                if let Some(Field::Value(value)) = passed.get(&offset) {
                    let ty = func
                        .value_types
                        .get(value)
                        .cloned()
                        .unwrap_or(TirType::DynBox);
                    types
                        .entry(offset)
                        .and_modify(|known| {
                            if *known != ty {
                                *known = TirType::DynBox;
                            }
                        })
                        .or_insert(ty);
                }
            }
        }
        let mut fresh = HashMap::default();
        for &offset in offsets {
            let value = func.fresh_value();
            let ty = types.get(&offset).cloned().unwrap_or(TirType::DynBox);
            func.value_types.insert(value, ty);
            fresh.insert(offset, value);
        }
        replacement.insert(param, fresh);
    }
    let resolve = |fields: &Fields, replacement: &HashMap<ValueId, HashMap<i64, ValueId>>| {
        fields
            .iter()
            .map(|(&offset, &field)| {
                let field = match field {
                    Field::Value(value) => match replacement.get(&value) {
                        Some(fresh) => Field::Value(fresh[&offset]),
                        None => Field::Value(value),
                    },
                    Field::Missing => Field::Missing,
                };
                (offset, field)
            })
            .collect::<Fields>()
    };
    // Rewrite each edge into a web parameter: drop the object argument and
    // pass the field values (zeros on a `None` edge).
    let block_ids: Vec<BlockId> = func.blocks.keys().copied().collect();
    for bid in &block_ids {
        let mut appended: Vec<TirOp> = Vec::new();
        let mut edits: Vec<(usize, Vec<usize>, Vec<ValueId>)> = Vec::new();
        let mut edge = 0;
        let terminator = func.blocks[bid].terminator.clone();
        terminator.for_each_edge(|target, _| {
            if let Some(indices) = plan.params.get(&target) {
                let mut extra = Vec::new();
                for &index in indices {
                    let param = func.blocks[&target].args[index].id;
                    let passed = plan
                        .edge_fields
                        .get(&(*bid, edge, param))
                        .cloned()
                        .flatten();
                    for &offset in &plan.param_fields[&param] {
                        let fresh = replacement[&param][&offset];
                        match passed.as_ref().map(|fields| resolve(fields, &replacement)) {
                            Some(fields) => match fields.get(&offset) {
                                Some(Field::Value(value)) => extra.push(*value),
                                _ => unreachable!("planned edges carry stored fields"),
                            },
                            None => {
                                let zero = func.fresh_value();
                                let ty = func.value_types[&fresh].clone();
                                func.value_types.insert(zero, ty.clone());
                                appended.push(zero_for(&ty, zero));
                                extra.push(zero);
                            }
                        }
                    }
                }
                edits.push((edge, indices.clone(), extra));
            }
            edge += 1;
        });
        if edits.is_empty() {
            continue;
        }
        let block = func.blocks.get_mut(bid).expect("listed block");
        stats.ops_added += appended.len();
        block.ops.extend(appended);
        let mut edge = 0;
        block.terminator.for_each_edge_mut(|_, args| {
            if let Some((_, indices, extra)) = edits.iter().find(|(at, _, _)| *at == edge) {
                let mut kept: Vec<ValueId> = args
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| !indices.contains(index))
                    .map(|(_, &value)| value)
                    .collect();
                kept.extend(extra.iter().copied());
                *args = kept;
            }
            edge += 1;
        });
    }
    for (&bid, indices) in &plan.params {
        let block = func.blocks.get_mut(&bid).expect("web parameter block");
        let removed: Vec<ValueId> = indices.iter().map(|&index| block.args[index].id).collect();
        let mut index = 0;
        block.args.retain(|_| {
            let keep = !indices.contains(&index);
            index += 1;
            keep
        });
        for param in removed {
            for &offset in &plan.param_fields[&param] {
                let value = replacement[&param][&offset];
                let ty = func.value_types[&value].clone();
                block.args.push(TirValue { id: value, ty });
            }
        }
    }

    // 2. Each merge that carries a publication gets a `bool` parameter: set
    // when the slot holds the object.
    let flag = |func: &mut TirFunction, value: bool| {
        let result = func.fresh_value();
        func.value_types.insert(result, TirType::Bool);
        let mut op = TirOp::new(OpCode::ConstBool, vec![], vec![result]);
        op.attrs.insert("value".into(), AttrValue::Bool(value));
        (result, op)
    };
    let (unpublished, unpublished_op) = flag(func, false);
    let (published, published_op) = flag(func, true);
    let mut carried: HashMap<(BlockId, ValueId), ValueId> = HashMap::default();
    for &(bid, key) in &plan.publication.params {
        let value = func.fresh_value();
        func.value_types.insert(value, TirType::Bool);
        func.blocks
            .get_mut(&bid)
            .expect("publication block")
            .args
            .push(TirValue {
                id: value,
                ty: TirType::Bool,
            });
        carried.insert((bid, key), value);
    }

    // 3. Rewrite the web's operations in reverse postorder, tracking each
    // object's flag. A block an exception edge enters, and every block only
    // such blocks reach, runs with an exception pending: its materializations
    // take no check of their own (the pending exception is the one that
    // unwinds).
    let unwinding = unwinding_blocks(func);
    let labels = crate::tir::dominators::exception_label_to_block(func);
    let order = crate::tir::dominators::executable_reverse_postorder(func);
    let mut single_pred: HashMap<BlockId, Option<(BlockId, usize)>> = HashMap::default();
    for (&bid, block) in &func.blocks {
        let mut edge = 0;
        block.terminator.for_each_edge(|target, _| {
            single_pred
                .entry(target)
                .and_modify(|pred| *pred = None)
                .or_insert(Some((bid, edge)));
            edge += 1;
        });
    }
    type Flags = HashMap<ValueId, ValueId>;
    let mut exits: HashMap<BlockId, Flags> = HashMap::default();
    let mut handler_entry: HashMap<BlockId, Flags> = HashMap::default();
    // (block, index in the rewritten ops, flag, fields, write): a write that
    // materializes only when the flag is clear.
    let mut conditional: Vec<(BlockId, usize, ValueId, Fields, TirOp)> = Vec::new();
    for &bid in &order {
        let mut current: Flags = match (handler_entry.remove(&bid), single_pred.get(&bid)) {
            (Some(state), _) => state,
            (None, Some(Some((pred, edge)))) => {
                let mut state = exits.get(pred).cloned().unwrap_or_default();
                // A web parameter's object arrives under its new name.
                for arg in &func.blocks[&bid].args {
                    if let Some(input) = plan.edge_roots.get(&(*pred, *edge, arg.id)) {
                        let value = input
                            .and_then(|input| state.get(&input).copied())
                            .unwrap_or(unpublished);
                        state.insert(arg.id, value);
                    }
                }
                state
            }
            _ => Flags::default(),
        };
        for (&(block, key), &value) in &carried {
            if block == bid {
                current.insert(key, value);
            }
        }
        // Settled publications name their flag directly.
        if let Some(state) = plan.publication.entry.get(&bid) {
            for (&key, &publication) in state {
                match publication {
                    Publication::Unpublished => {
                        current.insert(key, unpublished);
                    }
                    Publication::Published => {
                        current.insert(key, published);
                    }
                    Publication::Mixed | Publication::Clobbered => {}
                }
            }
        }
        let has_work = plan.uses.keys().any(|(block, _)| *block == bid);
        let old = if has_work {
            std::mem::take(&mut func.blocks.get_mut(&bid).expect("block").ops)
        } else {
            func.blocks[&bid].ops.clone()
        };
        let mut ops = Vec::with_capacity(old.len());
        for (index, op) in old.into_iter().enumerate() {
            if let Some(handler) = crate::tir::dominators::exception_transfer_target(&op, &labels) {
                handler_entry.insert(handler, current.clone());
            }
            match plan.uses.get(&(bid, index)) {
                None => ops.push(op),
                Some(Use::Allocation) => {
                    current.insert(plan.root, unpublished);
                    stats.ops_removed += 1;
                }
                Some(Use::Store | Use::Copy) => stats.ops_removed += 1,
                Some(Use::Load) => {
                    let (_, offset) = op.plain_typed_slot_load().expect("load");
                    let fields = resolve(&plan.fields_at[&(bid, index)], &replacement);
                    let Some(Field::Value(value)) = fields.get(&offset) else {
                        unreachable!("planned loads read stored words");
                    };
                    ops.push(super::ownership_lattice_min::owned_alias(
                        *value,
                        op.results[0],
                        op.source_span,
                    ));
                    stats.values_changed += 1;
                }
                Some(Use::Materialize) => {
                    let key = object_root(&plan, &op);
                    let fields = resolve(&plan.fields_at[&(bid, index)], &replacement);
                    let mut write = op;
                    match plan.publication.at[&(bid, index)] {
                        Publication::Unpublished => {
                            let object = materialize(
                                func,
                                &plan,
                                &fields,
                                unwinding.contains(&bid),
                                &mut ops,
                                stats,
                            );
                            write.operands[0] = object;
                            ops.push(write);
                        }
                        // The slot already holds the object.
                        Publication::Published => stats.ops_removed += 1,
                        Publication::Mixed => {
                            conditional.push((bid, ops.len(), current[&key], fields, write));
                        }
                        Publication::Clobbered => unreachable!("planning refuses the write"),
                    }
                    current.insert(key, published);
                }
            }
        }
        if has_work {
            func.blocks.get_mut(&bid).expect("block").ops = ops;
        }
        exits.insert(bid, current);
    }

    // 4. Each edge into a publication parameter passes its object's flag.
    let block_ids: Vec<BlockId> = func.blocks.keys().copied().collect();
    for pred in block_ids {
        let exit = exits.get(&pred).cloned().unwrap_or_default();
        let mut edge = 0;
        let mut extra: Vec<(usize, Vec<ValueId>)> = Vec::new();
        let terminator = func.blocks[&pred].terminator.clone();
        terminator.for_each_edge(|target, _| {
            let mut args = Vec::new();
            for &(block, key) in &plan.publication.params {
                if block != target {
                    continue;
                }
                let source = match plan.edge_roots.get(&(pred, edge, key)) {
                    Some(input) => *input,
                    None => Some(key),
                };
                args.push(
                    source
                        .and_then(|source| exit.get(&source).copied())
                        .unwrap_or(unpublished),
                );
            }
            if !args.is_empty() {
                extra.push((edge, args));
            }
            edge += 1;
        });
        if extra.is_empty() {
            continue;
        }
        let mut edge = 0;
        func.blocks
            .get_mut(&pred)
            .expect("listed block")
            .terminator
            .for_each_edge_mut(|_, args| {
                if let Some((_, added)) = extra.iter().find(|(at, _)| *at == edge) {
                    args.extend(added.iter().copied());
                }
                edge += 1;
            });
    }

    // 5. A write after a merge of published and unpublished paths:
    //   cond_br %published, ^join, ^make
    //   ^make: <materialize>; <the write>; br ^join
    //   ^join: <the rest of the block>
    for (bid, at, flag, fields, mut write) in conditional.into_iter().rev() {
        let unwound = unwinding.contains(&bid);
        let block = func.blocks.get_mut(&bid).expect("conditional block");
        let tail = block.ops.split_off(at);
        let (make, join) = (func.fresh_block(), func.fresh_block());
        let block = func.blocks.get_mut(&bid).expect("conditional block");
        let terminator = std::mem::replace(
            &mut block.terminator,
            Terminator::CondBranch {
                cond: flag,
                then_block: join,
                then_args: vec![],
                else_block: make,
                else_args: vec![],
            },
        );
        let mut made = Vec::new();
        write.operands[0] = materialize(func, &plan, &fields, unwound, &mut made, stats);
        made.push(write);
        func.blocks.insert(
            make,
            crate::tir::blocks::TirBlock {
                id: make,
                args: vec![],
                ops: made,
                terminator: Terminator::Branch {
                    target: join,
                    args: vec![],
                },
            },
        );
        func.blocks.insert(
            join,
            crate::tir::blocks::TirBlock {
                id: join,
                args: vec![],
                ops: tail,
                terminator,
            },
        );
        stats.ops_added += 1;
    }
    prune_publication_params(func, carried.values().copied().collect());
    let entry = func.entry_block;
    let entry_ops = &mut func.blocks.get_mut(&entry).expect("entry block").ops;
    entry_ops.insert(0, published_op);
    entry_ops.insert(0, unpublished_op);
}

/// Delete the publication parameters no write reads. A parameter is live
/// when an operation or a terminator's own operand reads it, or an edge
/// passes it to a block parameter that is not a dead publication parameter.
/// A dead parameter costs a register move on every edge into its block.
fn prune_publication_params(func: &mut TirFunction, candidates: HashSet<ValueId>) {
    // Edges between candidates: (passed value, receiving parameter).
    let mut feeds: Vec<(ValueId, ValueId)> = Vec::new();
    let mut live: HashSet<ValueId> = HashSet::default();
    for block in func.blocks.values() {
        for op in &block.ops {
            live.extend(op.operands.iter().copied());
        }
        block.terminator.for_each_direct_value(|value| {
            live.insert(value);
        });
        block.terminator.for_each_edge(|target, args| {
            for (arg, param) in args.iter().zip(&func.blocks[&target].args) {
                if candidates.contains(&param.id) {
                    feeds.push((*arg, param.id));
                } else {
                    live.insert(*arg);
                }
            }
        });
    }
    loop {
        let before = live.len();
        for &(arg, param) in &feeds {
            if live.contains(&param) {
                live.insert(arg);
            }
        }
        if live.len() == before {
            break;
        }
    }
    let dead: HashSet<ValueId> = candidates
        .into_iter()
        .filter(|value| !live.contains(value))
        .collect();
    if dead.is_empty() {
        return;
    }
    let removed: HashMap<BlockId, Vec<bool>> = func
        .blocks
        .iter()
        .filter(|(_, block)| block.args.iter().any(|arg| dead.contains(&arg.id)))
        .map(|(&bid, block)| {
            (
                bid,
                block
                    .args
                    .iter()
                    .map(|arg| dead.contains(&arg.id))
                    .collect(),
            )
        })
        .collect();
    for block in func.blocks.values_mut() {
        block.args.retain(|arg| !dead.contains(&arg.id));
        block.terminator.for_each_edge_mut(|target, args| {
            if let Some(mask) = removed.get(target) {
                let mut index = 0;
                args.retain(|_| {
                    let keep = !mask[index];
                    index += 1;
                    keep
                });
            }
        });
    }
    for value in dead {
        func.value_types.remove(&value);
    }
}

/// The object root a write names: the allocation or a web parameter.
fn object_root(plan: &Plan, write: &TirOp) -> ValueId {
    let operand = write.operands[0];
    if plan.param_fields.contains_key(&operand) {
        operand
    } else {
        plan.object_of.get(&operand).copied().unwrap_or(operand)
    }
}

/// The blocks that run with an exception pending: each exception target,
/// and each block every predecessor of which is such a block.
fn unwinding_blocks(func: &TirFunction) -> HashSet<BlockId> {
    let labels = crate::tir::dominators::exception_label_to_block(func);
    let mut normal_preds: HashMap<BlockId, Vec<BlockId>> = HashMap::default();
    let mut targets: HashSet<BlockId> = HashSet::default();
    for (&bid, block) in &func.blocks {
        for op in &block.ops {
            if let Some(handler) = crate::tir::dominators::exception_transfer_target(op, &labels) {
                targets.insert(handler);
            }
        }
        block.terminator.for_each_edge(|target, _| {
            normal_preds.entry(target).or_default().push(bid);
        });
    }
    // An exception target may also have normal predecessors: it then runs
    // without one on those paths.
    let mut unwinding: HashSet<BlockId> = targets
        .into_iter()
        .filter(|target| !normal_preds.contains_key(target))
        .collect();
    loop {
        let grown: Vec<BlockId> = normal_preds
            .iter()
            .filter(|(block, preds)| {
                !unwinding.contains(*block) && preds.iter().all(|pred| unwinding.contains(pred))
            })
            .map(|(&block, _)| block)
            .collect();
        if grown.is_empty() {
            return unwinding;
        }
        unwinding.extend(grown);
    }
}

/// Emit the allocation and its field stores, in layout order; returns the
/// object.
fn materialize(
    func: &mut TirFunction,
    plan: &Plan,
    fields: &Fields,
    unwinding: bool,
    ops: &mut Vec<TirOp>,
    stats: &mut PassStats,
) -> ValueId {
    let object = func.fresh_value();
    func.value_types.insert(object, TirType::DynBox);
    let mut allocation = TirOp::new(OpCode::ObjectAllocPlanned, vec![plan.class], vec![object]);
    allocation.attrs = plan.attrs.clone();
    allocation.source_span = plan.span;
    ops.push(allocation);
    if !unwinding {
        ops.push(plan.check.clone());
    }
    for (&offset, &field) in fields {
        let Field::Value(value) = field else {
            continue;
        };
        let mut store = TirOp::new(OpCode::StoreAttr, vec![object, value], vec![]);
        store.origin = Some(OpKind::Store);
        store.attrs.insert("value".into(), AttrValue::Int(offset));
        // A fresh instance's in-order first store over the missing word.
        store.mark_proof(ProofKind::Nothrow);
        store.mark_proof(ProofKind::CallbackFree);
        store.source_span = plan.span;
        ops.push(store);
    }
    stats.ops_added += 2 + fields.len();
    object
}
