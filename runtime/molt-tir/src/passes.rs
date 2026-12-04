//! SimpleIR/TIR pass facade.
//!
//! The pass families live in child modules so each authority surface has a
//! bounded owner while existing callers continue to route through `crate::passes`.
//! Loop-invariant motion belongs exclusively to the shared TIR pipeline, where
//! CFG dominance, SSA operands, and exception effects govern legal movement.

mod dead_functions;
mod link_projection;
mod megafunction_split;
mod profile_order;
mod rc_coalescing;
mod runtime_roots;

#[cfg(test)]
mod tests;

pub use self::dead_functions::{
    eliminate_dead_functions, eliminate_dead_functions_with_roots, reachable_functions,
    reachable_with_callees, reachable_with_symbols, visit_function_reference_targets,
};
pub(crate) use self::megafunction_split::split_megafunctions_at_limit;
pub use self::megafunction_split::{
    SourceSplit, SourceSplitNames, SourceSplitOutcome, max_function_ops, prepare_source_split,
    split_large_function, split_megafunctions, split_megafunctions_observing,
    split_megafunctions_with_custody, split_megafunctions_with_filter,
};
pub use self::profile_order::{apply_profile_order, apply_profile_order_with};
pub use self::rc_coalescing::{build_const_int_map, compute_rc_coalesce_skips};
pub use molt_ir::addressed_program::{
    AppCallableKind, AppCallableManifest, AppCallableRequirements, admit_app_callable_requirements,
    collect_app_callable_requirements, compute_app_callable_manifest,
    compute_app_callable_manifest_checked, visit_gpu_descriptor_body_symbols,
};

#[cfg(test)]
use self::megafunction_split::{
    is_drop_fact_marker_op, split_chunk_name, verify_split_function_def_use,
};
#[cfg(test)]
use self::runtime_roots::is_protected_runtime_entrypoint;

pub use self::link_projection::{
    LinkProjection, StdlibProjectionRoots, project_addressed_link_requirements,
    project_link_requirements,
};
