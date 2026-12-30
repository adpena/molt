//! A frame binding view is valid until the next write to its slot or the
//! frame's exit.
//!
//! A binding view (`classifier_binding_view`, and a block argument that carries
//! only views) holds no reference of its own. It borrows the object its home
//! holds, and a write to that home can release the object. So no path may run
//! a write to the view's slot between the view's definition and a read of it.
//! A producer that must read the old value past such a write takes an owner
//! first (`binding_alias`, which retains its operand).
//!
//! This is a forward may-analysis over all executable edges, the binding
//! exception edges included. The state is the set of views a write to their
//! slot has expired. A write to a slot expires every view of that slot; the
//! definition of a view makes it fresh again. A read of an expired view is the
//! defect, and the check names it.
//!
//! The writers are the operations that write a home in place: every
//! frame-home operation except a load. The frame's exit (`trace_exit`)
//! releases or moves every home, so it expires every view, saved ones too. An
//! exit left in a body is the body's own: a splice removes its callee's.
//!
//! A frame proxy write reaches a home only through the runtime, in any
//! operation that can run Python and in any release placed later. The runtime
//! releases the value it displaces during the write for target 3.13 only. This
//! check cannot place such a write and does not model it: a pass that moves a
//! read of a view takes an owner (`Replacements::record_held`), as a producer
//! does.
//!
//! A take and its restore follow the TIR judge's saved-home rule
//! (`molt-runtime` `tir_reference.rs`, `Source::SavedHome`): this module and
//! that rule state one semantics. A `frame_home_take` of slot S records the
//! views of S that are fresh at the take and expires them. A later write to S
//! whose operand is that take's result (through copies only) makes exactly
//! those views fresh again; any other write keeps them expired. The record
//! joins by intersection, so a path that skips the restore keeps them expired.

use crate::tir::dominators::{
    exception_edge_binds_handler_arguments, exception_label_to_block, exception_transfer_target,
};
use molt_ir::OpKind;
use molt_ir::deterministic_hash::{HashMap, HashSet};

use super::{DropEligibility, binding_view_roots, original_kind};
use crate::tir::blocks::{BlockId, Terminator};
use crate::tir::function::TirFunction;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::passes::alias_analysis::AliasUnionFind;
use crate::tir::values::ValueId;

/// What a refused use of a binding view lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewRefusalCause {
    /// A write to the view's slot, or the frame's exit, ran before the read.
    Expired,
    /// A return gives its caller one reference, and a view holds none. The
    /// home keeps the object, so the view itself is still valid: a body with
    /// an `Inherited` context returns while its owner's frame stays open.
    Returned,
}

/// A use of a binding view that DropInsertion refuses. The producer's remedy
/// is the same for each cause: take an owner first (`binding_alias`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewRefusal {
    pub(crate) cause: ViewRefusalCause,
    pub(crate) block: BlockId,
    /// The reading operation's index, or `None` for the terminator.
    pub(crate) op: Option<usize>,
    pub(crate) view: ValueId,
    pub(crate) slots: Vec<i64>,
}

impl ViewRefusal {
    /// The first heap view that `block` returns. It is still fresh:
    /// [`expired_binding_view_read`] has refused the others.
    pub(crate) fn returned(
        func: &TirFunction,
        aliases: &AliasUnionFind,
        eligibility: &DropEligibility<'_>,
        block: BlockId,
    ) -> Option<Self> {
        let Terminator::Return { values } = &func.block(block).terminator else {
            return None;
        };
        let value = values
            .iter()
            .find(|value| eligibility.returns_heap_view(**value))?;
        let mut views = Views::compute(func, aliases);
        let view = aliases.root(*value);
        let index = views.index[&view];
        Some(Self {
            cause: ViewRefusalCause::Returned,
            block,
            op: None,
            view,
            slots: views.slots.swap_remove(index),
        })
    }

    pub(crate) fn describe(&self, func: &TirFunction) -> String {
        let reader = match self.op {
            Some(index) => format!("{:?}", func.block(self.block).ops[index]),
            None => format!("{:?}", func.block(self.block).terminator),
        };
        if self.cause == ViewRefusalCause::Returned {
            return format!(
                "'{}' returns binding view {:?} of home slot(s) {:?}, which holds no reference \
                 to give the caller; retain it first with binding_alias. \
                 Reader in {:?}: {reader}",
                func.name, self.view, self.slots, self.block
            );
        }
        let mut writers: Vec<String> = Vec::new();
        for block in func.blocks() {
            for (index, op) in block.ops.iter().enumerate() {
                if is_frame_exit(op)
                    || written_slot(op).is_some_and(|slot| self.slots.contains(&slot))
                {
                    writers.push(format!("{:?}:{index} {:?}", block.id, op.origin));
                }
            }
        }
        writers.sort();
        format!(
            "'{}' reads binding view {:?} of home slot(s) {:?} after a write to that slot \
             or the frame's exit; retain it first with binding_alias. \
             Reader in {:?}: {reader}. Writers of the slot and exits: [{}]",
            func.name,
            self.view,
            self.slots,
            self.block,
            writers.join(", ")
        )
    }
}

/// The home slot an operation writes in place, if any: every operation that
/// addresses a home (`numeric_immediate_kinds` `FrameHome`) except a load.
fn written_slot(op: &TirOp) -> Option<i64> {
    if original_kind(op) == Some(OpKind::FrameHomeLoad) {
        return None;
    }
    op.frame_home_index()
}

/// Whether `op` is the frame's exit, which releases or moves every home.
fn is_frame_exit(op: &TirOp) -> bool {
    original_kind(op) == Some(OpKind::TraceExit)
}

/// The slot whose home an operation's view result borrows.
fn viewed_slot(op: &TirOp) -> Option<i64> {
    (op.opcode == OpCode::Copy && original_kind(op).is_some_and(super::is_binding_view_kind))
        .then(|| op.frame_home_index())
        .flatten()
}

struct Views {
    /// View root -> its index in the state bitset.
    index: HashMap<ValueId, usize>,
    roots: Vec<ValueId>,
    slots: Vec<Vec<i64>>,
    /// Slot -> the views a write to it expires.
    by_slot: HashMap<i64, Vec<usize>>,
}

impl Views {
    fn compute(func: &TirFunction, aliases: &AliasUnionFind) -> Self {
        let roots: Vec<ValueId> = {
            let mut roots: Vec<ValueId> = binding_view_roots(func, aliases).into_iter().collect();
            roots.sort_unstable();
            roots
        };
        let index: HashMap<ValueId, usize> =
            roots.iter().enumerate().map(|(i, &r)| (r, i)).collect();
        let mut slots: Vec<Vec<i64>> = vec![Vec::new(); roots.len()];
        for op in func.blocks().flat_map(|block| &block.ops) {
            if let Some(slot) = viewed_slot(op) {
                for &result in &op.results {
                    if let Some(&i) = index.get(&aliases.root(result)) {
                        slots[i].push(slot);
                    }
                }
            }
        }
        // A view block argument borrows each slot an arc into it passes.
        let labels = exception_label_to_block(func);
        let mut arcs: Vec<(usize, ValueId)> = Vec::new();
        let mut bind = |target: BlockId, values: &[ValueId]| {
            if let Some(block) = func.get_block(target) {
                for (argument, &value) in block.args.iter().zip(values) {
                    if let Some(&i) = index.get(&argument.id) {
                        arcs.push((i, aliases.root(value)));
                    }
                }
            }
        };
        for block in func.blocks() {
            for op in &block.ops {
                if exception_edge_binds_handler_arguments(op.opcode)
                    && let Some(target) = exception_transfer_target(op, &labels)
                {
                    bind(target, op.operands.as_slice());
                }
            }
            block.terminator.for_each_edge(&mut bind);
        }
        let mut changed = !arcs.is_empty();
        while changed {
            changed = false;
            for &(argument, input) in &arcs {
                let Some(&source) = index.get(&input) else {
                    continue;
                };
                for k in 0..slots[source].len() {
                    let slot = slots[source][k];
                    if !slots[argument].contains(&slot) {
                        slots[argument].push(slot);
                        changed = true;
                    }
                }
            }
        }
        let mut by_slot: HashMap<i64, Vec<usize>> = HashMap::default();
        for (i, view_slots) in slots.iter_mut().enumerate() {
            view_slots.sort_unstable();
            for &slot in view_slots.iter() {
                by_slot.entry(slot).or_default().push(i);
            }
        }
        Self {
            index,
            roots,
            slots,
            by_slot,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Expired(Vec<u64>);

/// The views a take of `slot` found fresh, revived by storing `take` back.
#[derive(Clone, PartialEq, Eq)]
struct Saved {
    take: ValueId,
    slot: i64,
    views: Expired,
}

/// Expired views, and the takes whose restore can revive some of them.
#[derive(Clone, PartialEq, Eq)]
struct State {
    expired: Expired,
    saved: Vec<Saved>,
}

impl State {
    /// Union the expired views and intersect the saved records; whether
    /// anything changed. A record missing on either side is dropped.
    fn join(&mut self, other: &Self) -> bool {
        let before = self.clone();
        self.expired.join(&other.expired);
        self.saved.retain_mut(|saved| {
            let Some(incoming) = other
                .saved
                .iter()
                .find(|o| o.take == saved.take && o.slot == saved.slot)
            else {
                return false;
            };
            for (word, &bits) in saved.views.0.iter_mut().zip(&incoming.views.0) {
                *word &= bits;
            }
            true
        });
        *self != before
    }
}

impl Expired {
    fn new(len: usize) -> Self {
        Self(vec![0; len.div_ceil(64)])
    }
    fn get(&self, i: usize) -> bool {
        self.0[i / 64] & (1 << (i % 64)) != 0
    }
    fn set(&mut self, i: usize, expired: bool) {
        if expired {
            self.0[i / 64] |= 1 << (i % 64);
        } else {
            self.0[i / 64] &= !(1 << (i % 64));
        }
    }
    /// Union `other` in; whether anything changed.
    fn join(&mut self, other: &Self) -> bool {
        let mut changed = false;
        for (word, &incoming) in self.0.iter_mut().zip(&other.0) {
            let joined = *word | incoming;
            changed |= joined != *word;
            *word = joined;
        }
        changed
    }
}

/// The first read of a binding view after a write to its slot, or `None`.
pub(crate) fn expired_binding_view_read(
    func: &TirFunction,
    aliases: &AliasUnionFind,
) -> Option<ViewRefusal> {
    let views = Views::compute(func, aliases);
    if views.roots.is_empty() || views.by_slot.is_empty() {
        return None;
    }
    let labels = exception_label_to_block(func);
    let width = views.roots.len();
    let mut entry: HashMap<BlockId, State> = HashMap::default();
    entry.insert(
        func.entry_block,
        State {
            expired: Expired::new(width),
            saved: Vec::new(),
        },
    );
    let mut work = vec![func.entry_block];
    let mut queued: HashSet<BlockId> = [func.entry_block].into_iter().collect();
    let view_of = |value: ValueId| views.index.get(&aliases.root(value)).copied();
    // Run one block from its entry state. `read` sees each read with the state
    // before the reading operation; `edge` sees each executable successor.
    let walk = |id: BlockId,
                state: &State,
                read: &mut dyn FnMut(Option<usize>, ValueId, &Expired) -> bool,
                edge: &mut dyn FnMut(BlockId, &State)|
     -> bool {
        let block = func.block(id);
        let mut state = state.clone();
        for argument in &block.args {
            if let Some(i) = views.index.get(&argument.id) {
                state.expired.set(*i, false);
            }
        }
        for (at, op) in block.ops.iter().enumerate() {
            for &operand in &op.operands {
                if read(Some(at), operand, &state.expired) {
                    return true;
                }
            }
            if exception_edge_binds_handler_arguments(op.opcode)
                && let Some(handler) = exception_transfer_target(op, &labels)
            {
                edge(handler, &state);
            }
            if is_frame_exit(op) {
                (0..width).for_each(|i| state.expired.set(i, true));
                state.saved.clear();
            }
            if let Some(slot) = written_slot(op) {
                let mut fresh = Expired::new(width);
                for &i in views.by_slot.get(&slot).into_iter().flatten() {
                    if !state.expired.get(i) {
                        fresh.set(i, true);
                    }
                    state.expired.set(i, true);
                }
                if original_kind(op) == Some(OpKind::FrameHomeTake) {
                    if let Some(&result) = op.results.first() {
                        let take = aliases.root(result);
                        state.saved.retain(|saved| saved.take != take);
                        state.saved.push(Saved {
                            take,
                            slot,
                            views: fresh,
                        });
                    }
                } else if let Some(&stored) = op.operands.first() {
                    let stored = aliases.root(stored);
                    if let Some(at) = state
                        .saved
                        .iter()
                        .position(|saved| saved.take == stored && saved.slot == slot)
                    {
                        let saved = state.saved.swap_remove(at);
                        for (word, &bits) in state.expired.0.iter_mut().zip(&saved.views.0) {
                            *word &= !bits;
                        }
                    }
                }
            }
            for &result in &op.results {
                if let Some(i) = view_of(result) {
                    state.expired.set(i, false);
                }
            }
        }
        let mut found = false;
        block.terminator.for_each_value(|value| {
            found = found || read(None, value, &state.expired);
        });
        if found {
            return true;
        }
        block
            .terminator
            .for_each_edge(|target, _| edge(target, &state));
        false
    };
    while let Some(id) = work.pop() {
        queued.remove(&id);
        let state = entry[&id].clone();
        let mut successors: Vec<(BlockId, State)> = Vec::new();
        walk(id, &state, &mut |_, _, _| false, &mut |target, out| {
            successors.push((target, out.clone()))
        });
        for (target, out) in successors {
            let changed = match entry.get_mut(&target) {
                Some(existing) => existing.join(&out),
                None => {
                    entry.insert(target, out);
                    true
                }
            };
            if changed && queued.insert(target) {
                work.push(target);
            }
        }
    }
    let mut blocks: Vec<BlockId> = entry.keys().copied().collect();
    blocks.sort_unstable();
    for id in blocks {
        let mut witness = None;
        walk(
            id,
            &entry[&id],
            &mut |op, value, state| {
                let Some(i) = view_of(value) else {
                    return false;
                };
                if state.get(i) {
                    witness = Some(ViewRefusal {
                        cause: ViewRefusalCause::Expired,
                        block: id,
                        op,
                        view: views.roots[i],
                        slots: views.slots[i].clone(),
                    });
                    return true;
                }
                false
            },
            &mut |_, _| {},
        );
        if witness.is_some() {
            return witness;
        }
    }
    None
}
