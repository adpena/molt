pub mod pipeline_cache;
pub mod tests_roundtrip;
pub use molt_ir::tir::{
    blocks, call_targets, cfg, cfg_liveness, clone_support, dominators, function, names,
    numeric_facts, op_kinds_generated, op_semantics, ops, printer, serialize, simple_def_use, ssa,
    target_info, types, value_range, values, verify,
};
#[cfg(any(test, feature = "test-util"))]
pub use molt_passes::tir::lower_to_simple;
pub use molt_passes::tir::{PassId, PassSet};
pub use molt_passes::tir::{
    analysis, cache, call_facts, call_graph, call_sites, drop_phase, exception_regions, fact_graph,
    lower_from_simple, module_phase, pass_delta, pass_manager, passes, type_refine,
};

// Re-export primary types for convenience.
pub use self::blocks::{BlockId, Terminator, TirBlock};
pub use self::call_facts::{
    CallFacts, CallFactsAnalysis, CallFactsTable, CallTargetFact, FactValue, InlineEligibility,
    InlineWhyNot,
};
pub use self::call_graph::{CallEdge, CallGraph};
pub use self::exception_regions::{
    ExceptionMatchRefFact, ExceptionOpPosition, ExceptionRegionDiagnostic,
    ExceptionRegionDiagnosticKind, ExceptionRegionFacts, ExceptionRegions,
    verify_exception_regions,
};
pub use self::fact_graph::{
    FACT_GRAPH_KIND, FACT_GRAPH_SCHEMA_VERSION, FactConsumer, FactEdge, FactEntry, FactGraph,
    FactGraphSummary, FactProducer, FactSourceSite, ValueFactNode,
};
pub use self::function::{TirFunction, TirModule};
pub use self::numeric_facts::{IntRange, ScevExpr, TripCount};
pub use self::ops::{Dialect, OpCode, TirOp};
pub use self::target_info::{BuildProfile, ProfileData, TargetInfo, TargetKind};
pub use self::types::{FuncSignature, TirType};
pub use self::value_range::ValueRangeResult;
pub use self::values::{TirValue, ValueId};
pub use module_phase::run_module_pipeline;
