use crate::tir::ops::TirOp;
use crate::tir::values::ValueId;

use super::super::alias_analysis::{AliasAnalysisResult, MemRegion};
use super::super::typed_slot_access::{AccessSite, LoadPurity, TypedSlotAccessPlan};

// ===========================================================================
// Op classification — derived ENTIRELY from the alias oracle (no duplication)
// ===========================================================================

/// How an op participates in MemorySSA, decided purely from the public alias
/// oracle queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MemRole {
    /// A clobbering write (`StoreAttr`, `StoreIndex`, a call/raise/yield
    /// barrier, a module mutation, or a `MayDispatch` load that may run a user
    /// dunder writing arbitrary memory). Produces a new memory version.
    Def,
    /// A read of a memory version, including a final-TIR packed probe.
    Use,
    /// Touches no heap memory (a pure register computation, constant, control
    /// marker). Not part of the memory graph.
    None,
}

/// Classify an op's memory role using ONLY [`AliasAnalysisResult`]'s public
/// surface — the single source of truth for memory-aliasing facts.
///
/// * `ScalarRegister` region ⇒ [`MemRole::None`] (no heap footprint).
/// * A known read-only access, a container read that runs no code, or a
///   proven-pure typed slot load ⇒ [`MemRole::Use`].
/// * Everything else touching non-scalar memory ⇒ [`MemRole::Def`] (a
///   conservative clobber). This subsumes every heap-barrier opcode — the alias
///   oracle already widens calls/raises/yields/module-mutations to `GenericHeap`
///   — and every `MayDispatch` load, which may dispatch a writing dunder.
pub(super) fn classify(
    op: &TirOp,
    alias: &AliasAnalysisResult,
    slots: &TypedSlotAccessPlan,
    site: AccessSite,
) -> MemRole {
    let region = slots.region_at(alias, site, op);
    if region == MemRegion::ScalarRegister {
        return MemRole::None;
    }
    if AliasAnalysisResult::is_read_only_access(op)
        || alias.is_code_free_container_read(op)
        || slots.load_purity_at(site, op) == LoadPurity::ProvenPure
    {
        MemRole::Use
    } else {
        MemRole::Def
    }
}

/// `Some((target, stored_value, offset))` for the narrow ordinary typed-slot
/// store. This is a structural projection only: consumers may weaken its
/// replacing-store semantics exclusively when the shared typed-slot analysis
/// proves the exact store site release-neutral.
/// Operands are `[target, stored_value]`; the offset is the `value` attr.
pub fn typed_slot_store_value(op: &TirOp) -> Option<(ValueId, ValueId, i64)> {
    let (target, offset) = op.plain_typed_slot_store()?;
    Some((target, op.operands[1], offset))
}
