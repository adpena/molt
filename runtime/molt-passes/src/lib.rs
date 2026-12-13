//! molt-passes - SimpleIR/TIR pass, fact, and orchestration layer.
//!
//! The crate owns optimization passes, analyses, fact graphs, module
//! orchestration, target/profile descriptors, and pass-cache plumbing. It sits
//! above `molt-ir` and below lowering/backend crates in the compilation DAG.

#![allow(clippy::needless_range_loop)] // index vars used in mutation / skip-set patterns
#![allow(clippy::too_many_arguments)] // refactoring signatures risks breaking callers
#![allow(clippy::type_complexity)] // complex return types in TIR CFG helpers
#![allow(clippy::should_implement_trait)]
// generated op_kind enum parsers are deliberate tables

// Tests save, set and restore process settings around fixtures; production
// code reads them through `molt_ir::backend_environment` (clippy.toml).
#![cfg_attr(test, allow(clippy::disallowed_methods))]

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_PASSES");

pub mod memory_budget;
pub mod representation_facts;
pub mod resident_cache;
pub mod tir;

pub use molt_ir::tir as ir_tir;
pub use molt_ir::{FunctionIR, OpIR, PgoProfileIR, Repr, SimpleIR, validate_simple_ir};
pub use molt_ir::{
    MOLT_CLOSURE_PARAM_NAME, debug_artifacts, ir, ir_schema, json_boundary, process_diagnostics,
    repr, runtime_callable_symbols, stdlib_modules,
};

// The runtime's numeric primitives depend on the generated exception
// identity. Keep that dependency in libtest, outside the optimizer.
#[cfg(test)]
use molt_codegen_abi::exception_layout::BuiltinExc;
#[cfg(test)]
#[path = "../../molt-runtime-core/src/numeric_error_policy_generated.rs"]
pub mod numeric_error_policy_generated;

#[cfg(test)]
#[path = "../tests/fixture_support/mod.rs"]
mod fixture_support;
