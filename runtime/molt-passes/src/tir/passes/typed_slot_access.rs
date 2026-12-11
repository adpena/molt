//! Backend-neutral fixed-layout field access, ownership and presence facts.
//!
//! MemorySSA, MemGVN, DSE, module promotion and lowering share this exact-site
//! authority. Physical extent is not callback freedom; a scalar carrier is not
//! a boxed-slot RC proof. Observed roots never regain pristine write history.

use molt_ir::deterministic_hash::{HashMap, HashSet};
use std::collections::{BTreeMap, BTreeSet};

use crate::tir::analysis::AnalysisManager;
use crate::tir::blocks::{BlockId, Terminator};
use crate::tir::dominators::{
    build_pred_map, exception_edge_binds_handler_arguments, exception_label_to_block,
    exception_transfer_target, executable_reverse_postorder,
};
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::{
    BoxedAllocationLayoutRule, opcode_boxed_allocation_layout_rule_table,
};
use crate::tir::ops::TirOp;
use crate::tir::passes::alias_analysis::{AliasAnalysis, AliasAnalysisResult, MemRegion};
use crate::tir::passes::value_identity::ScalarFacts;
use crate::tir::passes::value_range::{ValueRange, ValueRangeResult, compute_with_scalar_facts};
use crate::tir::values::ValueId;

/// A position in the exact TIR stream supplied to `analyze`, not source origin.
pub type AccessSite = (BlockId, usize);

/// Whether the current access has a proven present word and inline backing.
/// This is an exact-site fact, never an opcode or field-shape classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadPurity {
    ProvenPure,
    /// Includes plain reads with unknown/missing contents or dictionary backing,
    /// as well as guarded/generic attribute and index protocol operations.
    MayDispatch,
}

/// Physical fixed-layout allocation contract shared with whole-root consumers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixedLayoutAllocation {
    pub result: ValueId,
    payload_bytes: i64,
    reserved_tail_bytes: i64,
    initial_value: OldSlotValue,
}

impl FixedLayoutAllocation {
    /// Every class-shaped payload reserves its trailing u64 for instance_dict.
    /// This is a boxed-word ABI, not the target's native pointer width. No
    /// class-name hint is used to infer additional subclass-specific layout.
    pub fn admits_field_offset(self, offset: i64) -> bool {
        let word = std::mem::size_of::<u64>() as i64;
        offset >= 0
            && offset % word == 0
            && offset.checked_add(word).is_some_and(|end| {
                self.payload_bytes
                    .checked_sub(self.reserved_tail_bytes)
                    .is_some_and(|limit| end <= limit)
            })
    }
}

/// Fixed boxed-word extent for raw and class-governed allocations. Raw storage
/// owns every payload word; only class-governed storage reserves a dictionary
/// tail. This shape fact does not prove callback-free construction or lifetime.
/// Raw fields start as boxed +0.0; owned class fields start as the immortal
/// missing singleton. Both are release-neutral, but only the latter is empty.
pub fn boxed_allocation_layout(op: &TirOp) -> Option<FixedLayoutAllocation> {
    let word = std::mem::size_of::<u64>() as i64;
    let (operand_count, reserved_tail_bytes, initial_value) =
        match opcode_boxed_allocation_layout_rule_table(op.opcode) {
            BoxedAllocationLayoutRule::RawZeroed => (0, 0, OldSlotValue::BoxedNeutral),
            BoxedAllocationLayoutRule::ClassMissing => (1, word, OldSlotValue::FreshEmpty),
            BoxedAllocationLayoutRule::None => return None,
        };
    let payload_bytes = op.payload.allocation_size()?;
    if op.results.len() != 1
        || op.operands.len() != operand_count
        || payload_bytes < word
        || payload_bytes % word != 0
    {
        return None;
    }
    Some(FixedLayoutAllocation {
        result: op.results[0],
        payload_bytes,
        reserved_tail_bytes,
        initial_value,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OldSlotValue {
    FreshEmpty,
    BoxedNeutral,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypedSlotStoreFacts {
    pub old_value: OldSlotValue,
    pub incoming_boxed_neutral: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypedSlotAccessPlan {
    pub stores: BTreeMap<AccessSite, TypedSlotStoreFacts>,
    pub dead_stores: BTreeSet<AccessSite>,
    /// Initialized inline reads: neither dictionary lookup nor missing-field
    /// fallback can execute Python at these exact sites.
    pub loads: BTreeSet<AccessSite>,
}

impl TypedSlotAccessPlan {
    /// Region at an exact site in the analyzed stream. Only this plan may
    /// discharge load fallback or old-slot/dictionary release paths;
    /// context-free alias and effects queries deliberately remain conservative.
    pub fn region_at(
        &self,
        alias: &AliasAnalysisResult,
        site: AccessSite,
        op: &TirOp,
    ) -> MemRegion {
        if (self.stores.contains_key(&site) && op.plain_typed_slot_store().is_some())
            || self.load_purity_at(site, op) == LoadPurity::ProvenPure
        {
            alias.typed_slot_region(op)
        } else {
            alias.region_of(op)
        }
    }

    pub fn load_purity_at(&self, site: AccessSite, op: &TirOp) -> LoadPurity {
        if self.loads.contains(&site) && op.plain_typed_slot_load().is_some() {
            LoadPurity::ProvenPure
        } else {
            LoadPurity::MayDispatch
        }
    }
}

#[derive(Clone, Copy)]
enum SlotContents {
    /// A known neutral word, with its store site if it could still be dead.
    Neutral(Option<AccessSite>),
    HeapOrUnknown {
        present: bool,
    },
}

#[derive(Clone)]
struct PristineObject {
    allocation: FixedLayoutAllocation,
    slots: HashMap<i64, SlotContents>,
    /// An absent inferred attribute below this offset must insert into the
    /// dictionary. Its first store also establishes observable key order.
    highest_insertion: Option<i64>,
    /// Reads preserve backing/presence knowledge, but cannot reestablish
    /// pristine write history or make previously observed stores removable.
    observed: bool,
}

impl PristineObject {
    fn present_at(&self, offset: i64) -> bool {
        match self.slots.get(&offset) {
            Some(SlotContents::Neutral(_)) => true,
            Some(SlotContents::HeapOrUnknown { present }) => *present,
            None => self.allocation.initial_value == OldSlotValue::BoxedNeutral,
        }
    }
}

type PristineObjects = HashMap<ValueId, PristineObject>;

/// At a join, only inline backing and definite presence can authorize loads.
/// Store removal never crosses an edge that could already observe the word.
fn intersect_slot_presence(current: &mut PristineObjects, incoming: &PristineObjects) {
    current.retain(|root, object| {
        let Some(other) = incoming.get(root) else {
            return false;
        };
        object.slots = object
            .slots
            .keys()
            .chain(other.slots.keys())
            .map(|&offset| {
                let present = object.present_at(offset) && other.present_at(offset);
                (offset, SlotContents::HeapOrUnknown { present })
            })
            .collect();
        object.observed = true;
        true
    });
}

/// Cached-analysis entry point shared by compiler transforms and backend plans.
pub fn for_function(func: &TirFunction, am: &mut AnalysisManager) -> TypedSlotAccessPlan {
    if !has_candidates(func) {
        return TypedSlotAccessPlan::default();
    }
    let (alias, ranges) = fixed_layout_inputs(func, am);
    let facts = ScalarFacts::with_types(func, alias.exact_scalar_types());
    let boxed_neutral = crate::representation_facts::non_heap_boxed_values_from(&facts, ranges);
    analyze(func, alias, &boxed_neutral)
}

/// Borrow the current body's shared proofs for fixed-slot transforms.
pub(crate) fn fixed_layout_inputs<'a>(
    func: &TirFunction,
    am: &'a mut AnalysisManager,
) -> (&'a AliasAnalysisResult, &'a ValueRangeResult) {
    am.get::<AliasAnalysis>(func);
    if am.cached::<ValueRange>().is_none() {
        let alias = am
            .cached::<AliasAnalysis>()
            .expect("alias analysis is initialized");
        let facts = ScalarFacts::with_types(func, alias.exact_scalar_types());
        am.prepopulate::<ValueRange>(compute_with_scalar_facts(am.environment(), &facts));
    }
    let alias = am
        .cached::<AliasAnalysis>()
        .expect("alias analysis is initialized");
    let ranges = am
        .cached::<ValueRange>()
        .expect("value ranges are initialized");
    (alias, ranges)
}

/// Standalone consumers share fact preparation. Do not compute value ranges
/// for functions without fixed-layout allocation/access candidates.
pub fn for_alias(func: &TirFunction, alias: &AliasAnalysisResult) -> TypedSlotAccessPlan {
    if !has_candidates(func) {
        return TypedSlotAccessPlan::default();
    }
    let facts = ScalarFacts::with_types(func, alias.exact_scalar_types());
    let ranges = compute_with_scalar_facts(None, &facts);
    let boxed_neutral = crate::representation_facts::non_heap_boxed_values_from(&facts, &ranges);
    analyze(func, alias, &boxed_neutral)
}

fn has_candidates(func: &TirFunction) -> bool {
    let mut allocation = false;
    let mut access = false;
    for op in func.blocks().flat_map(|block| &block.ops) {
        allocation |= boxed_allocation_layout(op).is_some();
        access |= op.plain_typed_slot_store().is_some() || op.plain_typed_slot_load().is_some();
        if allocation && access {
            return true;
        }
    }
    false
}

/// Compute facts from current TIR and its matching alias/boxed-value proofs.
/// There is no backend whitelist, annotation fallback, or reconstructed
/// flow-insensitive slot history.
pub fn analyze(
    func: &TirFunction,
    alias: &AliasAnalysisResult,
    boxed_neutral_values: &HashSet<ValueId>,
) -> TypedSlotAccessPlan {
    let mut plan = TypedSlotAccessPlan::default();
    let predecessors = build_pred_map(func);
    let labels = exception_label_to_block(func);
    let mut exits: HashMap<BlockId, PristineObjects> = HashMap::default();
    for bid in executable_reverse_postorder(func) {
        let block = func.block(bid);
        // Keep a single source block's facts along an unconditional branch.
        // Earlier transfers to that same successor are met with its exit facts.
        let mut pristine = predecessors
            .get(&bid)
            .and_then(|preds| {
                let [pred] = preds.as_slice() else {
                    return None;
                };
                let previous = func.block(*pred);
                if matches!(previous.terminator, Terminator::Branch { target, .. } if target == bid)
                {
                    exits.remove(pred)
                } else {
                    None
                }
            })
            .unwrap_or_default();
        let mut early_arrivals = None::<PristineObjects>;
        for (index, op) in block.ops.iter().enumerate() {
            let site = (block.id, index);
            if exception_edge_binds_handler_arguments(op.opcode) {
                // The side exit can observe earlier writes. The normal path
                // still has the same backing and now starts new store history.
                for object in pristine.values_mut() {
                    for slot in object.slots.values_mut() {
                        if let SlotContents::Neutral(site) = slot {
                            *site = None;
                        }
                    }
                }
            }
            let pure_load_root = op.plain_typed_slot_load().and_then(|(target, offset)| {
                let root = alias.root(target);
                let object = pristine.get(&root)?;
                (object.allocation.admits_field_offset(offset) && object.present_at(offset))
                    .then_some(root)
            });
            let slot = op
                .plain_typed_slot_store()
                .map(|(target, offset)| (alias.root(target), offset));
            let facts = slot.and_then(|(root, offset)| {
                let object = pristine.get(&root)?;
                if object.observed
                    || !op.results.is_empty()
                    || !object.allocation.admits_field_offset(offset)
                {
                    return None;
                }
                let old_value = match object.slots.get(&offset) {
                    None if object.highest_insertion.is_some_and(|last| offset < last) => {
                        return None;
                    }
                    None => object.allocation.initial_value,
                    Some(SlotContents::Neutral(_)) => OldSlotValue::BoxedNeutral,
                    Some(SlotContents::HeapOrUnknown { .. }) => return None,
                };
                Some(TypedSlotStoreFacts {
                    old_value,
                    incoming_boxed_neutral: boxed_neutral_values.contains(&op.operands[1]),
                })
            });

            // Discharge all old-release paths only for a pristine allocation
            // with a proven boxed-neutral old word. The oracle still revokes a
            // different tracked root captured as the incoming stored value.
            if let Some(root) = pure_load_root {
                plan.loads.insert(site);
                pristine.get_mut(&root).unwrap().observed = true;
            } else {
                pristine.retain(|&root, _| {
                    !if facts.is_some() {
                        alias.may_observe_slot_with_boxed_neutral_old_value(op, root)
                    } else {
                        alias.may_observe_slot(op, root)
                    }
                });
            }

            if let Some((root, offset)) = slot {
                if let Some(facts) = facts
                    && let Some(object) = pristine.get_mut(&root)
                {
                    plan.stores.insert(site, facts);
                    if facts.old_value == OldSlotValue::FreshEmpty {
                        object.highest_insertion = Some(offset);
                    }
                    let previous = object.slots.insert(
                        offset,
                        if facts.incoming_boxed_neutral {
                            SlotContents::Neutral(Some(site))
                        } else {
                            SlotContents::HeapOrUnknown {
                                present: alias.is_known_present_value(op.operands[1]),
                            }
                        },
                    );
                    // DSE requires a neutral incoming write as well. Never
                    // erase a heap retain or use a releasing store to establish
                    // a new fact: its finalizer could rewrite the field.
                    if facts.incoming_boxed_neutral
                        && !object.highest_insertion.is_some_and(|last| offset < last)
                        && let Some(SlotContents::Neutral(Some(previous))) = previous
                    {
                        plan.dead_stores.insert(previous);
                    }
                } else {
                    // Malformed/out-of-extent stores and contradicted init
                    // contracts cannot restore pristine slot or dict history.
                    pristine.remove(&root);
                }
            }

            if let Some(allocation) = boxed_allocation_layout(op) {
                pristine.insert(
                    alias.root(allocation.result),
                    PristineObject {
                        allocation,
                        slots: HashMap::default(),
                        highest_insertion: None,
                        observed: false,
                    },
                );
            }
            if let Terminator::Branch { target, .. } = block.terminator
                && exception_edge_binds_handler_arguments(op.opcode)
                && exception_transfer_target(op, &labels) == Some(target)
                && predecessors
                    .get(&target)
                    .is_some_and(|preds| preds.as_slice() == [bid])
            {
                if op.exception_edge_may_write_heap() {
                    early_arrivals = Some(PristineObjects::default());
                } else if let Some(state) = &mut early_arrivals {
                    intersect_slot_presence(state, &pristine);
                } else {
                    early_arrivals = Some(pristine.clone());
                }
            }
        }
        if let Some(state) = early_arrivals {
            intersect_slot_presence(&mut pristine, &state);
        }
        exits.insert(bid, pristine);
    }
    plan
}

// ---------------------------------------------------------------------------
// Fresh-object stores (design 79, part 2; HF-866)
// ---------------------------------------------------------------------------

/// What a fresh-instance store is proven to do (design 79, parts 2 and 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreshStoreProof {
    /// The overwritten word's release runs no code: the store runs no Python
    /// code either (`TirOp::mark_proof(ProofKind::CallbackFree)`).
    pub callback_free: bool,
}

/// What a function knows about one class instance it allocated, until code
/// that could reach the instance runs.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FreshObject {
    allocation: FixedLayoutAllocation,
    /// Words stored on every path since the allocation, each with whether
    /// releasing the stored value runs no finalizer.
    present: BTreeMap<i64, bool>,
    /// Words stored on some path since the allocation.
    stored: BTreeSet<i64>,
}

impl FreshObject {
    fn new(allocation: FixedLayoutAllocation) -> Self {
        Self {
            allocation,
            present: BTreeMap::new(),
            stored: BTreeSet::new(),
        }
    }

    /// A first store below a word that may already be present inserts out of
    /// the layout's dictionary order, and the runtime may build the
    /// instance's dictionary for it (`field_storage::insert_out_of_order`).
    fn in_order(&self, offset: i64) -> bool {
        self.present.contains_key(&offset) || self.stored.iter().all(|&word| word <= offset)
    }

    /// Releasing the word's current value runs no finalizer: the allocation's
    /// immortal missing word, or a value this function stored on every path.
    fn old_release_is_finalizer_free(&self, offset: i64) -> bool {
        self.present
            .get(&offset)
            .copied()
            .unwrap_or(!self.stored.contains(&offset))
    }

    /// Keep only what holds on both paths. Returns whether anything weakened.
    fn meet(&mut self, other: &Self) -> bool {
        let before = (self.present.len(), self.stored.len());
        let mut weakened = false;
        self.present.retain(|offset, release_free| {
            let Some(&incoming) = other.present.get(offset) else {
                return false;
            };
            if *release_free && !incoming {
                *release_free = false;
                weakened = true;
            }
            true
        });
        self.stored.extend(other.stored.iter().copied());
        weakened || before != (self.present.len(), self.stored.len())
    }
}

/// Fresh instances by object root.
type FreshObjects = BTreeMap<ValueId, FreshObject>;

/// Meet `incoming` into `target`'s entry facts. Returns whether they changed.
fn meet_fresh(
    entry: &mut HashMap<BlockId, FreshObjects>,
    target: BlockId,
    incoming: &FreshObjects,
) -> bool {
    let Some(current) = entry.get_mut(&target) else {
        entry.insert(target, incoming.clone());
        return true;
    };
    let mut changed = false;
    current.retain(|root, object| match incoming.get(root) {
        Some(other) if other.allocation == object.allocation => {
            changed |= object.meet(other);
            true
        }
        _ => {
            changed = true;
            false
        }
    });
    changed
}

/// The per-function inputs of the fresh-store transfer.
struct FreshStoreFacts<'a> {
    func: &'a TirFunction,
    labels: HashMap<i64, BlockId>,
    /// Each value's Python object, through copies and home-store views.
    object_of: HashMap<ValueId, ValueId>,
    /// Exact builtin scalars: releasing one runs no finalizer.
    types: &'a HashMap<ValueId, crate::tir::types::TirType>,
    /// Instances whose release is unobservable (design 79, fact 1).
    quiet: HashSet<ValueId>,
    /// Binding releases (home stores and clears) with whether the previous
    /// binding is proven finalizer-free (M2.1).
    releases: HashMap<AccessSite, bool>,
}

impl FreshStoreFacts<'_> {
    fn object(&self, value: ValueId) -> ValueId {
        super::value_identity::resolve_copy(&self.object_of, value)
    }

    fn release_is_finalizer_free(&self, value: ValueId) -> bool {
        super::release_observability::release_runs_no_code(self.types, &self.quiet, value)
    }

    /// Whether the operation can run code that reaches a fresh instance: a
    /// poll, or an operation that may call Python, except a binding release
    /// whose previous binding is proven finalizer-free.
    fn runs_code(&self, site: AccessSite, op: &TirOp) -> bool {
        if op.is_async_work_poll() {
            return true;
        }
        if !super::effects::op_effects_with_types(op, self.types).may_call_python {
            return false;
        }
        let proven_release = op.opcode == crate::tir::ops::OpCode::Copy
            && op
                .origin
                .is_some_and(crate::tir::op_kinds_generated::copy_kind_is_binding_release_table)
            && self.releases.get(&site) == Some(&true);
        !proven_release
    }

    /// Apply one operation; returns the proof of a store proven not to raise.
    fn transfer(
        &self,
        site: AccessSite,
        op: &TirOp,
        fresh: &mut FreshObjects,
    ) -> Option<FreshStoreProof> {
        use crate::tir::ops::OpCode;
        if let Some((target, offset)) = op.plain_typed_slot_store() {
            let root = self.object(target);
            if let Some(object) = fresh.get_mut(&root)
                && object.allocation.admits_field_offset(offset)
            {
                let value = op.operands[1];
                // A stored instance becomes reachable from another object.
                let stored_object = self.object(value);
                if !object.in_order(offset) || stored_object == root {
                    fresh.remove(&root);
                    fresh.remove(&stored_object);
                    return None;
                }
                let old_release_free = object.old_release_is_finalizer_free(offset);
                object
                    .present
                    .insert(offset, self.release_is_finalizer_free(value));
                object.stored.insert(offset);
                fresh.remove(&stored_object);
                // The overwrite cannot raise (a finalizer's error is
                // unraisable), but a finalizer can reach any instance.
                if !old_release_free {
                    fresh.clear();
                }
                return Some(FreshStoreProof {
                    callback_free: old_release_free,
                });
            }
        }
        if let Some((target, offset)) = op.plain_typed_slot_load()
            && fresh
                .get(&self.object(target))
                .is_some_and(|object| object.present.contains_key(&offset))
        {
            // A present word's read retains it and runs nothing.
            return None;
        }
        if self.runs_code(site, op) {
            fresh.clear();
        } else if super::value_identity::forwarded_python_value_source(op).is_none()
            // A check's operands bind its handler's parameters only on the
            // exceptional edge, which `walk` gives facts without them.
            && op.opcode != OpCode::CheckException
            && !crate::tir::op_kinds_generated::opcode_refcount_balance_role_table(op.opcode)
                .is_refcount_balance()
        {
            for &operand in &op.operands {
                fresh.remove(&self.object(operand));
            }
        }
        if let Some(allocation) = boxed_allocation_layout(op)
            && allocation.initial_value == OldSlotValue::FreshEmpty
        {
            fresh.insert(self.object(allocation.result), FreshObject::new(allocation));
        }
        None
    }

    /// Walk one block from `fresh`, reporting each edge's facts to `edge` and
    /// each proven store to `sites`.
    fn walk(
        &self,
        bid: BlockId,
        fresh: &mut FreshObjects,
        edge: &mut dyn FnMut(BlockId, &FreshObjects),
        sites: &mut BTreeMap<AccessSite, FreshStoreProof>,
    ) {
        let block = self.func.block(bid);
        for (index, op) in block.ops.iter().enumerate() {
            // The handler sees the facts before the transfer, less the
            // instances it receives under another name.
            if exception_edge_binds_handler_arguments(op.opcode)
                && let Some(handler) = exception_transfer_target(op, &self.labels)
            {
                if op.exception_edge_may_write_heap() || op.is_async_work_poll() {
                    edge(handler, &FreshObjects::default());
                } else if op.operands.is_empty() {
                    edge(handler, fresh);
                } else {
                    let mut handed = fresh.clone();
                    for &operand in &op.operands {
                        handed.remove(&self.object(operand));
                    }
                    edge(handler, &handed);
                }
            }
            if let Some(proof) = self.transfer((bid, index), op, fresh) {
                sites.insert((bid, index), proof);
            }
        }
        // An instance passed along an edge has a second name there.
        block.terminator.for_each_value(|value| {
            fresh.remove(&self.object(value));
        });
        for succ in crate::tir::dominators::terminator_successors(&block.terminator) {
            if self.func.contains_block(succ) {
                edge(succ, fresh);
            }
        }
    }
}

/// The fixed-offset stores into a class instance this function allocated
/// that cannot raise (design 79, part 2). A store raises only on its runtime
/// path: an instance dictionary (an inferred field then lives in it) or a
/// first insertion out of layout order. A fresh instance has no dictionary
/// until code that can reach it runs, and this analysis follows the order of
/// its own stores. Code runs at a poll, at an operation that may call Python
/// (a home store's release only when its previous binding is not proven
/// finalizer-free, M2.1), and at a store whose old value may finalize. Any
/// other use of the instance that is not a copy, a home store, a reference
/// count or one of these field accesses ends what the function knows of it.
/// The caller records the proof on each store (HF-866).
pub fn fresh_store_nothrow_sites(
    func: &TirFunction,
    types: &HashMap<ValueId, crate::tir::types::TirType>,
) -> BTreeMap<AccessSite, FreshStoreProof> {
    let mut sites = BTreeMap::new();
    if !has_candidates(func) {
        return sites;
    }
    let labels = exception_label_to_block(func);
    let order = executable_reverse_postorder(func);
    let releases = super::frame_location_placement::binding_releases(func, types, &labels, &order);
    let facts = FreshStoreFacts {
        func,
        labels,
        object_of: super::value_identity::build_forwarding_map(
            func,
            super::value_identity::forwarded_python_value_source,
        ),
        types,
        quiet: super::release_observability::release_unobservable_instances(func),
        releases,
    };
    // A must analysis: an unvisited block's facts are the first that reach
    // it, and each later edge can only remove facts.
    let mut entry: HashMap<BlockId, FreshObjects> = HashMap::default();
    entry.insert(func.entry_block, FreshObjects::new());
    let mut pending = vec![func.entry_block];
    let mut enqueued: HashSet<BlockId> = HashSet::default();
    let mut scratch = BTreeMap::new();
    while let Some(bid) = pending.pop() {
        enqueued.remove(&bid);
        let mut fresh = entry[&bid].clone();
        let mut changed = Vec::new();
        facts.walk(
            bid,
            &mut fresh,
            &mut |succ, state| {
                if meet_fresh(&mut entry, succ, state) {
                    changed.push(succ);
                }
            },
            &mut scratch,
        );
        for succ in changed {
            if enqueued.insert(succ) {
                pending.push(succ);
            }
        }
    }
    for bid in order {
        let Some(mut fresh) = entry.get(&bid).cloned() else {
            continue;
        };
        facts.walk(bid, &mut fresh, &mut |_, _| {}, &mut sites);
    }
    sites
}

#[cfg(test)]
mod tests;
