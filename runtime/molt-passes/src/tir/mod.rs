pub mod analysis;
pub mod cache;
pub mod call_facts;
pub mod call_graph;
pub mod call_sites;
pub mod drop_phase;
pub mod exception_regions;
pub mod fact_graph;
pub mod lower_from_simple;
#[cfg(any(test, feature = "test-util"))]
pub mod lower_to_simple;
pub mod module_phase;
pub mod pass_delta;
mod pass_id_generated;
pub mod pass_manager;
pub mod passes;
mod semantics;
#[cfg(feature = "reference")]
pub use semantics::reference::{
    Completion, Effect, ExecutionHost, Program, ProgramStage, ProgramView, ReplayInputs,
    ReplayPhase, ReplayScope, ReplaySubject, check_arithmetic, check_scalar_result, check_translation,
    execute_terminal, execute_with, replay_document,
};
#[cfg(feature = "reference")]
pub use semantics::{ConstVal, literal};
#[cfg(any(test, feature = "test-util"))]
pub mod simple_value_names;
pub mod ssa_update;
pub mod translation_validator;
pub mod type_refine;
mod value_edges;

pub use molt_ir::tir::{
    blocks, call_targets, cfg, clone_support, dominators, function, numeric_facts,
    op_kinds_generated, op_semantics, ops, printer, serialize, ssa, target_info, types,
    value_range, values, verify,
};

/// Pass-layer access to the canonical SimpleIR structural classifier.
pub(crate) fn is_structural(kind: molt_ir::OpKind) -> bool {
    kind.is_structural()
}

// Re-export primary IR and pass-layer types for convenience.
pub use self::blocks::{BlockId, Terminator, TirBlock};
pub use self::call_facts::{
    CallFacts, CallFactsAnalysis, CallFactsTable, CallTargetFact, FactValue, InlineEligibility,
    InlineWhyNot,
};
pub use self::call_graph::{CallEdge, CallGraph};
pub use self::exception_regions::{
    ExceptionBoundaryHandler, ExceptionBoundaryHandlerError, ExceptionMatchRefFact,
    ExceptionOpPosition, ExceptionRegionDiagnostic, ExceptionRegionDiagnosticKind,
    ExceptionRegionFacts, ExceptionRegions, verify_exception_regions,
};
pub use self::fact_graph::{
    FACT_GRAPH_KIND, FACT_GRAPH_SCHEMA_VERSION, FactConsumer, FactEdge, FactEntry, FactGraph,
    FactGraphSummary, FactProducer, FactSourceSite, ValueFactNode,
};
pub use self::function::{TirFunction, TirModule};
pub use self::numeric_facts::{IntRange, ScevExpr, TripCount};
pub use self::ops::{Dialect, OpCode, TirOp};
pub use self::pass_id_generated::{PassId, PassSet};
pub use self::target_info::{BuildProfile, ProfileData, TargetInfo, TargetKind};
pub use self::types::{FuncSignature, TirType};
pub use self::value_range::ValueRangeResult;
pub use self::values::{TirValue, ValueId};
