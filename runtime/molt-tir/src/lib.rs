//! molt-tir — the backend-agnostic lower layer of the molt compiler.
//!
//! Extracted from molt-backend (decomposition program doc 21, moves T1/S1).
//! This residual crate owns lowering and representation-plan logic; pass/fact
//! orchestration lives in `molt-passes`, while leaf IR vocabulary and SimpleIR
//! transport live in `molt-ir`.

#![allow(clippy::needless_range_loop)] // index vars used in mutation / skip-set patterns
#![allow(clippy::too_many_arguments)] // refactoring signatures risks breaking callers
#![allow(clippy::type_complexity)] // complex return types in TIR CFG helpers
#![allow(clippy::should_implement_trait)] // generated op_kind enum `from_str` parsers are deliberate, not std FromStr impls

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_TIR");

pub mod ir_rewrites;
pub mod passes;
pub mod representation_plan;
pub mod simpleir_debug;
pub mod tir;
pub mod trampolines;

pub use molt_ir::{
    BackendIrDocument, ExecutionContextPolicy, ExternFunctionSignature, FunctionIR,
    FunctionReturnAbi, ModuleRegistryIR, OpIR, PgoProfileIR, SimpleIR, validate_extern_call_abis,
    validate_simple_ir, write_function_ir_contract,
};
pub use molt_ir::{
    MOLT_CLOSURE_PARAM_NAME, debug_artifacts, ir, ir_schema, json_boundary, process_diagnostics,
    repr, runtime_callable_symbols, stdlib_modules,
};

/// The representation lattice element (the orthogonal carrier axis to `TirType`),
/// re-exported at the crate root to mirror molt-backend's historical
/// `crate::Repr` path.
pub use molt_ir::repr::Repr;
pub use molt_passes::memory_budget;
