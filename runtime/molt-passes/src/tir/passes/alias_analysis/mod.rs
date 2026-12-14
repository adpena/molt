//! First-class alias analysis for TIR — Tier-0 substrate **S5, Phase 1**.
//!
//! Before this module, three independent ad-hoc classification lists answered
//! different versions of the same memory-aliasing question, each hand-maintained
//! and free to drift apart:
//!
//! | Old list                                  | Question it answered                                   |
//! |-------------------------------------------|--------------------------------------------------------|
//! | `refcount_elim::is_barrier(opcode)`       | could this op capture/store/observe *any* refcount?    |
//! | `dead_store_elim::may_observe_slot`       | could this op read/escape the slot of object `root`?   |
//! | `escape_analysis` per-use classification  | does this alloc'd value escape the function?           |
//!
//! Three lists ⇒ three chances to forget an opcode, and a *missed* barrier is the
//! worst possible bug in this layer: a wrong (too-permissive) barrier lets RC
//! elimination or dead-store elimination drop an operation that was actually
//! observable, producing a **use-after-free or a leak**. This module collapses
//! all three into ONE oracle whose queries are, by construction, a **conservative
//! superset** of each old list (verified op-by-op in the tests below).
//!
//! ## What this analysis computes
//!
//! [`AliasAnalysisResult`] is the cached value (an S1 [`Analysis`]). It carries:
//!
//! * an [`AliasUnionFind`] — transparent-SSA-copy / typeguard alias roots
//!   (promoted verbatim from `dead_store_elim`'s former inline `AliasState`),
//! * a points-to / escape map (`escape: HashMap<ValueId, EscapeState>`, the
//!   former `escape_analysis::analyze` result, now anchored here),
//! * the [`MemRegion`] taxonomy classifying every memory-touching op's region.
//!   Context-free field accesses remain opaque; the shared exact-site access
//!   plan separately proves inline backing, presence and release neutrality.
//!
//! and exposes the queries its consumers need:
//!
//! * [`AliasAnalysisResult::is_rc_barrier`] — replaces `refcount_elim::is_barrier`.
//! * [`AliasAnalysisResult::may_observe_slot`] — replaces `dead_store_elim::may_observe_slot`.
//! * [`AliasAnalysisResult::escape_state`] / [`AliasAnalysisResult::escape`] —
//!   replaces direct `escape_analysis::analyze` calls.
//!
//! ## Soundness model: CONSERVATIVE SUPERSET, FAIL-CLOSED
//!
//! Every barrier query is monotone in the direction of *more* barriers: when in
//! doubt, it returns `true`. The proof obligation discharged by the tests is, for
//! each old list `L` and its replacement `Q`:
//!
//! > ∀ (op, value). `L(op, value)` ⇒ `Q(op, value)`
//!
//! (`Q` may be strictly more conservative — that only ever costs a missed
//! optimization, never correctness.) The contextual field refinements
//! are *additive precision* layered on top of the superset core; they never make
//! a query *less* conservative than the old list it replaces.
//!
//! ### The Python-dunder soundness gate
//!
//! Even a shape-valid fixed-offset load may consult dictionary backing or enter
//! named lookup for a missing field. Only the exact-site access plan can prove
//! these callback paths absent. Guarded and generic reads remain heap barriers;
//! physical field identity by itself never establishes callback freedom.

mod copy_kind;
mod regions;

#[cfg(test)]
mod tests;

use molt_ir::deterministic_hash::{HashMap, HashSet};

use super::value_identity::{build_forwarding_map, no_heap_alias_source, resolve_copy};
use crate::tir::analysis::{Analysis, AnalysisId};
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::{
    AliasMemoryRegionClass, AliasSlotObservation, opcode_is_escape_alloc_site_table,
};
use crate::tir::ops::TirOp;
use crate::tir::values::ValueId;

pub use super::escape_analysis::EscapeState;

// Regions describe physical footprints. Contextual access admission lives in
// typed_slot_access, not a second context-free load-purity authority here.
pub use regions::MemRegion;
use regions::typed_slot_obj_offset;

// Copy-lowering ownership classifiers live in `copy_kind`; the crate-facing
// classifiers are re-exported so external consumers keep using the
// `alias_analysis::classify_copy_kind` (etc.) paths. The remaining helpers are
// consumed only by this module's own region/alias logic.
pub use copy_kind::copy_kind_reaches_no_incref_passthrough;
pub(crate) use copy_kind::{
    CopyLowering, classify_copy_kind, copy_kind_is_exception_creation_ref,
    copy_kind_is_explicit_no_heap_move, copy_kind_mints_owned_value, copy_kind_raw_carrier_type,
};
use copy_kind::{copy_kind_is_memory_inert, copy_original_kind};

// ===========================================================================
// AliasUnionFind — transparent-copy alias roots
// ===========================================================================

/// Build the transparent-alias roots used by liveness and drop placement
/// independently of the more expensive escape analysis.
pub fn build_alias_union_find(func: &TirFunction) -> AliasUnionFind {
    AliasUnionFind {
        roots: build_forwarding_map(func, no_heap_alias_source),
    }
}

/// Each transparent borrow maps directly to the SSA value whose owner it shares.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AliasUnionFind {
    roots: HashMap<ValueId, ValueId>,
}

impl AliasUnionFind {
    /// The ultimate source of `value`, or the value itself for independent roots.
    pub fn root(&self, value: ValueId) -> ValueId {
        resolve_copy(&self.roots, value)
    }

    /// True if any operand of `op` shares the alias root `root`.
    pub fn operand_aliases_root(&self, op: &TirOp, root: ValueId) -> bool {
        op.operands
            .iter()
            .any(|operand| self.root(*operand) == root)
    }
}

fn aliasing_op_may_observe_slot(
    op: &TirOp,
    root: ValueId,
    aliases: &AliasUnionFind,
    typed_store_release_is_callback_free: bool,
) -> bool {
    match op.opcode.definition().slot_observation {
        AliasSlotObservation::DirectObserver | AliasSlotObservation::ConservativeObserver => true,
        AliasSlotObservation::TypedSlotStore if typed_store_release_is_callback_free => {
            match op.plain_typed_slot_store() {
                Some((target, _)) => aliases.root(target) != root,
                None => true,
            }
        }
        AliasSlotObservation::TypedSlotStore => true,
        AliasSlotObservation::TransparentAlias => no_heap_alias_source(op).is_none(),
        AliasSlotObservation::NeverObserver => false,
    }
}

// ===========================================================================
// AliasAnalysisResult
// ===========================================================================

/// The cached alias-analysis result for one function. See the module docs.
#[derive(Debug, Clone, PartialEq)]
pub struct AliasAnalysisResult {
    /// Producer-derived scalar facts, never annotation/subclass hints.
    exact_scalar_types: std::sync::Arc<HashMap<ValueId, crate::tir::types::TirType>>,
    /// Transparent-SSA-copy alias roots.
    pub aliases: AliasUnionFind,
    /// Points-to / escape lattice for every tracked allocation root.
    pub escape: HashMap<ValueId, EscapeState>,
    /// Exact allocation-site roots, resolved through transparent aliases.
    /// May-alias CFG parameters tracked by escape analysis are not identities.
    pub alloc_roots: HashSet<ValueId>,
    /// Builtin-sequence allocation roots: an allocation site whose generated
    /// intrinsic result type is a `list` or `tuple` (a `BuildList` result).
    /// An allocation site is a proof; an annotation admits subclasses and
    /// never enters this map.
    pub(super) exact_sequences: HashMap<ValueId, crate::tir::types::TirType>,
}

impl AliasAnalysisResult {
    pub(crate) fn exact_scalar_types(&self) -> &HashMap<ValueId, crate::tir::types::TirType> {
        &self.exact_scalar_types
    }

    pub(super) fn share_scalar_types(
        &self,
    ) -> std::sync::Arc<HashMap<ValueId, crate::tir::types::TirType>> {
        self.exact_scalar_types.clone()
    }

    /// Compute the result for `func`. Resolves transparent aliases, then
    /// folds the escape analysis on top.
    /// `pub(crate)` so module-phase transforms (which have no per-function
    /// `AnalysisManager`) can compute it directly; per-function passes go
    /// through `am.get::<AliasAnalysis>()` for caching.
    pub fn compute(func: &TirFunction) -> Self {
        let aliases = build_alias_union_find(func);

        // Phase B: the escape / points-to map. This is the former
        // `escape_analysis::analyze`, anchored here as the points-to half of the
        // unified alias analysis. Opaque call boundaries conservatively escape.
        let escape = super::escape_analysis::analyze(func);
        let alloc_roots = func
            .blocks()
            .flat_map(|block| &block.ops)
            .filter(|op| opcode_is_escape_alloc_site_table(op.opcode))
            .flat_map(|op| op.results.iter().map(|&value| aliases.root(value)))
            .collect();

        // An allocation site whose generated intrinsic result type is a
        // builtin sequence produces exactly that type: a proof, unlike an
        // annotation. `BuildList` is one today; `BuildTuple`'s type depends
        // on its operands, so it waits for a tuple result-type fact.
        let mut exact_sequences: HashMap<ValueId, crate::tir::types::TirType> = func
            .blocks()
            .flat_map(|block| &block.ops)
            .filter(|op| opcode_is_escape_alloc_site_table(op.opcode))
            .filter_map(|op| {
                let [result] = op.results.as_slice() else {
                    return None;
                };
                let ty =
                    crate::tir::op_kinds_generated::opcode_operand_independent_result_tir_type(
                        op.opcode, 0,
                    )?;
                matches!(
                    ty,
                    crate::tir::types::TirType::List(_) | crate::tir::types::TirType::Tuple(_)
                )
                .then(|| (aliases.root(*result), ty))
            })
            .collect();
        // Repetition of an exact list by an exact int is an exact list too
        // (`[0] * n`). Close the set over chains in any block order.
        let exact_scalar_types = crate::tir::type_refine::extract_exact_scalar_map(func);
        loop {
            let found: Vec<_> = func
                .blocks()
                .flat_map(|block| &block.ops)
                .filter_map(|op| {
                    let root = aliases.root(*op.results.first()?);
                    if exact_sequences.contains_key(&root) {
                        return None;
                    }
                    let ty = crate::tir::op_semantics::sequence_repeat_result(op, |value| {
                        exact_scalar_types
                            .get(&value)
                            .or_else(|| exact_sequences.get(&aliases.root(value)))
                    })?;
                    Some((root, ty))
                })
                .collect();
            if found.is_empty() {
                break;
            }
            exact_sequences.extend(found);
        }

        Self {
            exact_scalar_types: exact_scalar_types.into(),
            aliases,
            escape,
            alloc_roots,
            exact_sequences,
        }
    }

    /// Capture state of `value`. Missing allocation/alias facts are unknown,
    /// never proof of frame-local storage or permission for a memory rewrite.
    #[inline]
    pub fn escape_state(&self, value: ValueId) -> EscapeState {
        self.escape
            .get(&value)
            .copied()
            .unwrap_or(EscapeState::GlobalEscape)
    }

    /// Read-only view of the full escape map.
    #[inline]
    pub fn escape(&self) -> &HashMap<ValueId, EscapeState> {
        &self.escape
    }

    /// The transparent-alias root of `value`.
    #[inline]
    pub fn root(&self, value: ValueId) -> ValueId {
        self.aliases.root(value)
    }

    /// Exact producers exclude the internal missing singleton. An annotation,
    /// unknown argument or opaque Copy does not. Reuse the existing scalar
    /// provenance and allocation identities rather than a slot-local opcode list.
    pub(super) fn is_known_present_value(&self, value: ValueId) -> bool {
        self.exact_scalar_types.contains_key(&value) || self.alloc_roots.contains(&self.root(value))
    }

    /// Replaces `refcount_elim::is_barrier`. True if `op` is a barrier that
    /// prevents IncRef/DecRef pairing across it: the op may capture, store, or
    /// observe a reference count. Operand-agnostic (an RC barrier blocks pairing
    /// for every value).
    ///
    /// CONSERVATIVE SUPERSET of the old `is_barrier(opcode)`: see
    /// the operation definition.
    #[inline]
    pub fn is_rc_barrier(&self, op: &TirOp) -> bool {
        let effects = super::effects::op_effects_with_types(op, &self.exact_scalar_types);
        op.opcode.definition().rc_barrier
            || matches!(
                op.opcode,
                crate::tir::ops::OpCode::DecRef | crate::tir::ops::OpCode::Free
            )
            || !effects.effect_free
            || !effects.nothrow
    }

    /// Replaces `dead_store_elim::may_observe_slot`. True if `op` may observe the
    /// slot value of object `root` (read it, escape it, or trigger a side effect
    /// that could). `root` is an alias root.
    ///
    /// Arbitrary-heap effects are operand-independent: a callback can observe a
    /// captured object even when that object is absent from the op's operands.
    /// Proven-local Copies retain operand-root disambiguation. Plain field
    /// accesses need the separate exact-site plan to discharge callback paths.
    pub fn may_observe_slot(&self, op: &TirOp, root: ValueId) -> bool {
        if op.is_async_work_poll() {
            return true;
        }
        let effects = super::effects::op_effects_with_types(op, &self.exact_scalar_types);
        let is_local_projection = op.opcode == crate::tir::ops::OpCode::Copy
            && Self::copy_region(op) == MemRegion::ScalarRegister;
        if effects.may_access_arbitrary_heap && !is_local_projection {
            return true;
        }
        if !self.aliases.operand_aliases_root(op, root) {
            return false;
        }
        aliasing_op_may_observe_slot(op, root, &self.aliases, false)
    }

    /// Contextual slot-observation query for a replacing typed-slot store whose
    /// caller has proved that every release path caused by the overwrite is
    /// callback-free.
    ///
    /// The old value must be neutral in its *boxed slot representation*, not
    /// merely non-heap in the current SSA carrier: e.g. `RawI64FullDeopt` may
    /// box to a heap BigInt. The caller must also prove a pristine allocation
    /// root with no capture, observation, or materialized instance-dictionary
    /// history, so dictionary synchronization cannot release a replaced value.
    /// Only after all obligations are proved may the operation be treated like
    /// a local same-root overwrite for DSE. No other opcode or target
    /// relationship gains precision from this query.
    pub fn may_observe_slot_with_boxed_neutral_old_value(&self, op: &TirOp, root: ValueId) -> bool {
        if op.plain_typed_slot_store().is_some() {
            if !self.aliases.operand_aliases_root(op, root) {
                return false;
            }
            return aliasing_op_may_observe_slot(op, root, &self.aliases, true);
        }
        self.may_observe_slot(op, root)
    }

    /// The memory region a memory-touching op reads or writes, used for
    /// may-alias disambiguation (see [`MemRegion`]).
    pub fn region_of(&self, op: &TirOp) -> MemRegion {
        if op.is_async_work_poll() {
            return MemRegion::GenericHeap;
        }
        // A read of an exact builtin sequence runs no code: it touches only
        // container storage, whatever the opcode's generic effect floor says.
        if self.is_code_free_container_read(op) {
            return MemRegion::ContainerElement;
        }
        let coarse = op.opcode.definition().memory_region;
        if coarse == AliasMemoryRegionClass::CopyRefinement {
            let region = Self::copy_region(op);
            if region == MemRegion::ScalarRegister {
                return region;
            }
        }

        let effects = super::effects::op_effects_with_types(op, &self.exact_scalar_types);
        if effects.may_access_arbitrary_heap {
            return MemRegion::GenericHeap;
        }

        // A callback-free raw allocation writes fresh storage, not an arbitrary
        // existing Python object. Give its write the same proven local root as
        // subsequent field accesses. Reuse generated allocation identity and
        // escape facts; neither a type annotation nor a constructor-like name
        // proves this. Keep the effect floor above this refinement: class layout
        // preparation, hashing constructors, and GC polls may execute Python.
        if coarse == AliasMemoryRegionClass::GenericHeap
            && opcode_is_escape_alloc_site_table(op.opcode)
            && let [result] = op.results.as_slice()
        {
            let root = self.aliases.root(*result);
            if self.is_local_allocation(root) {
                return MemRegion::LocalAllocation { root };
            }
        }

        match coarse {
            AliasMemoryRegionClass::TypedSlotAttr | AliasMemoryRegionClass::CopyRefinement => {
                MemRegion::GenericHeap
            }
            AliasMemoryRegionClass::ContainerElement => MemRegion::ContainerElement,
            AliasMemoryRegionClass::ModuleDict => MemRegion::ModuleDict,
            AliasMemoryRegionClass::ScalarRegister => MemRegion::ScalarRegister,
            AliasMemoryRegionClass::GenericHeap => MemRegion::GenericHeap,
        }
    }

    /// A final-TIR access whose heap footprint is a read even when it misses.
    /// The Boolean result also observes thread-local exception state; a heap
    /// reaching definition alone does not authorize eliminating the check.
    pub(super) fn is_read_only_access(op: &TirOp) -> bool {
        op.opcode.definition().read_only_access
    }

    /// The exact type of `value` from a proof: the exact scalar solver, or a
    /// builtin-sequence allocation site reached through transparent aliases.
    fn exact_type(&self, value: ValueId) -> Option<&crate::tir::types::TirType> {
        self.exact_scalar_types
            .get(&value)
            .or_else(|| self.exact_sequences.get(&self.aliases.root(value)))
    }

    /// A container read that runs no code (`op_semantics::code_free_container_read`).
    /// MemorySSA counts it as a read of `ContainerElement`, not a clobber.
    pub(super) fn is_code_free_container_read(&self, op: &TirOp) -> bool {
        crate::tir::op_semantics::code_free_container_read(op, |value| self.exact_type(value))
    }

    pub(super) fn typed_slot_region(&self, op: &TirOp) -> MemRegion {
        if let Some((target, offset)) = typed_slot_obj_offset(op) {
            let root = self.aliases.root(target);
            return MemRegion::Field {
                allocation: self.alloc_roots.contains(&root).then_some(root),
                offset,
            };
        }
        MemRegion::GenericHeap
    }

    fn copy_region(op: &TirOp) -> MemRegion {
        if copy_kind_is_explicit_no_heap_move(copy_original_kind(op))
            || copy_kind_is_memory_inert(op)
        {
            MemRegion::ScalarRegister
        } else {
            MemRegion::GenericHeap
        }
    }

    /// True if `root` is a tracked nonescaping allocation. This proves distinct
    /// identity, not physical placement, callback freedom, or destruction lifetime.
    fn is_local_allocation(&self, root: ValueId) -> bool {
        self.alloc_roots.contains(&root)
            && matches!(
                self.escape.get(&root),
                Some(EscapeState::NoEscape) | Some(EscapeState::ArgEscape)
            )
    }
}

// ===========================================================================
// S1 Analysis registration
// ===========================================================================

/// Alias analysis marker. Cached by the [`AnalysisManager`](crate::tir::analysis::AnalysisManager).
///
/// CFG-sensitive (escape/points-to propagation follows control flow and
/// terminator uses) and ops-sensitive (the alias union-find, escape uses, and
/// region classification all derive from the op stream). Both flags `true` ⇒ any
/// CFG or op rewrite drops the cached result, recomputed on next demand.
pub struct AliasAnalysis;

impl Analysis for AliasAnalysis {
    type Result = AliasAnalysisResult;
    const ID: AnalysisId = AnalysisId::AliasAnalysis;
    const CFG_SENSITIVE: bool = true;
    const OPS_SENSITIVE: bool = true;
    fn compute(func: &TirFunction) -> Self::Result {
        AliasAnalysisResult::compute(func)
    }
}
