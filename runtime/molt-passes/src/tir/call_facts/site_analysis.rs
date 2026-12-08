//! Per-call-site classification for CallFacts tables.
//!
//! The parent module owns table storage and cache registration. This module
//! owns the local and interprocedural facts computed for each call op.

use super::{CallFacts, CallTargetFact, FactValue, InlineEligibility};
use crate::repr::Repr;
use crate::tir::call_graph::CallGraph;
use crate::tir::call_sites::{CallSite, CallSiteTarget};
use crate::tir::function::TirFunction;
use crate::tir::ops::TirOp;
use crate::tir::passes::inliner::classify_inline_eligibility;
use crate::tir::passes::ip_summary::ModuleSummaries;
use crate::tir::target_info::TargetInfo;
use crate::tir::types::TirType;
use crate::tir::values::ValueId;
use molt_ir::backend_environment::BackendEnvironment;

// ───────────────────────────────────────────────────────────────────────────
// Per-call-site analysis
// ───────────────────────────────────────────────────────────────────────────

/// The typed return `Repr` for a call op's result, derived from the result
/// `ValueId`'s `TirType` in `func.value_types`. `Some(repr)` when the type is
/// known (non-`DynBox`); `None` when the semantic type is unknown. A known
/// semantic type can still require the `DynBox` carrier. [`Repr::default_for`] maps a
/// `TirType` to its conservative carrier — Phase 1 reports that floor (e.g.
/// `I64 → MaybeBigInt`, `F64/Bool → DynBox`), never exact scalar provenance.
/// The value-range / unboxing passes raise it later, and a
/// future coverage join over `typed_repr_report` reads the *post-pass* repr.
fn typed_return_for(result: ValueId, func: &TirFunction) -> Option<Repr> {
    match func.value_types.get(&result) {
        Some(TirType::DynBox) | None => None,
        Some(ty) => Some(Repr::default_for(ty)),
    }
}

/// Resolve the shared site target; callback membership and source provenance
/// were already proved by the shared call-site visitor, including preserved
/// Copy calls.
fn target_for_module(site: &CallSite, call_graph: &CallGraph) -> CallTargetFact {
    match &site.target {
        CallSiteTarget::Direct(callee) if call_graph.has_body(*callee) => {
            CallTargetFact::StaticDirect { callee: *callee }
        }
        _ => CallTargetFact::Opaque,
    }
}

/// Compute the precise [`CallFacts`] for one call op, using the whole-program
/// context. The interprocedural path.
pub(super) fn analyze_call_site_module<'a>(
    environment: &BackendEnvironment,
    op: &TirOp,
    site: &CallSite,
    func: &TirFunction,
    call_graph: &CallGraph,
    summaries: &ModuleSummaries,
    tti: &TargetInfo,
    body_of: &dyn Fn(molt_ir::FunctionId) -> Option<&'a TirFunction>,
) -> CallFacts {
    let result = op
        .results
        .first()
        .copied()
        .expect("analyze_call_site_module called on a result-less op");

    let target = target_for_module(site, call_graph);
    let typed_return = typed_return_for(result, func);

    // leaf / inlinable are callee-side: resolved only
    // for a StaticDirect target whose body is in this module.
    let resolved_callee: Option<(molt_ir::FunctionId, &TirFunction)> = target
        .static_callee()
        .and_then(|id| body_of(id).map(|body| (id, body)));

    // leaf: the resolved callee makes no call of any kind. `Proven` iff it is a
    // leaf, `False` iff it provably makes a call, `Unknown` if unresolved.
    let leaf = match target.static_callee() {
        Some(callee) => FactValue::from_decided(!call_graph.makes_any_call(callee)),
        None => FactValue::Unknown,
    };

    let no_throw = no_throw_for(site);

    // inlinable: the inliner's own decision (single source of truth). Only a
    // StaticDirect, module-resident callee is even a candidate; everything else
    // is `Unknown` (no body to gate against).
    let inlinable = match resolved_callee {
        Some((id, callee)) => match super::InlineWhyNot::execution_kind_boundary(
            func.execution_kind,
            callee.execution_kind,
        ) {
            Some(reason) => InlineEligibility::WhyNot(reason),
            None => {
                classify_inline_eligibility(environment, id, callee, call_graph, summaries, tti)
            }
        },
        None => InlineEligibility::Unknown,
    };

    // The callee's escape summaries (design 79, fact 2).
    let summary = target
        .static_callee()
        .and_then(|callee| summaries.get(callee));
    let no_alloc = match (resolved_callee, summary) {
        (Some(_), Some(summary)) if summary.no_alloc => FactValue::Proven,
        _ => FactValue::Unknown,
    };
    let args_noescape = match (resolved_callee, summary) {
        (Some((_, callee)), Some(summary)) => (0..op.operands.len())
            .map(|operand| {
                if crate::tir::passes::escape_analysis::operand_binds_noncapturing(
                    op,
                    operand,
                    callee,
                    &summary.noncapturing_parameters,
                ) {
                    FactValue::Proven
                } else {
                    FactValue::Unknown
                }
            })
            .collect(),
        _ => vec![FactValue::Unknown; op.operands.len()].into_boxed_slice(),
    };

    CallFacts {
        target,
        typed_return,
        leaf,
        no_throw,
        no_alloc,
        args_noescape,
        inlinable,
    }
}

/// Compute the fail-closed intraprocedural floor [`CallFacts`] for one call op
/// (no module context). The [`Analysis::compute`] path.
pub(super) fn analyze_call_site_local(
    op: &TirOp,
    site: &CallSite,
    func: &TirFunction,
) -> CallFacts {
    let result = op
        .results
        .first()
        .copied()
        .expect("analyze_call_site_local called on a result-less op");

    // Without `defined`, a named `Call` target cannot be confirmed module-local,
    // so the target floors to `Opaque` (fail-closed: never claim StaticDirect we
    // cannot prove).
    let typed_return = typed_return_for(result, func);

    let no_throw = no_throw_for(site);

    CallFacts {
        target: CallTargetFact::Opaque,
        typed_return,
        leaf: FactValue::Unknown,
        no_throw,
        no_alloc: FactValue::Unknown,
        args_noescape: vec![FactValue::Unknown; op.operands.len()].into_boxed_slice(),
        inlinable: InlineEligibility::Unknown,
    }
}

/// The shared operation-aware effect contract is the no-throw authority for both local
/// and module tables. Absence of a handler does not prove absence of a raise;
/// even an innocent callee body does not prove call admission cannot fail.
/// Likewise a builtin name alone proves neither argument validity nor its
/// allocation/dispatch behavior. A may-throw contract yields `Unknown`, not
/// `False`: it permits a raise but does not prove this execution raises.
fn no_throw_for(site: &CallSite) -> FactValue {
    if site.effects.nothrow {
        return FactValue::Proven;
    }
    FactValue::Unknown
}
