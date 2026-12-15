//! molt-ir - leaf IR vocabulary and transport for the molt compiler.
//!
//! This crate is the zero-workspace-dependency data-model floor of the compiler
//! crate graph. It owns TIR vocabulary, SimpleIR transport, generated op-kind
//! facts, representation vocabulary, and std-only diagnostics shared by passes,
//! lowering, backends, and tooling.

#![allow(clippy::needless_range_loop)] // index vars used in mutation / skip-set patterns
#![allow(clippy::too_many_arguments)] // refactoring signatures risks breaking callers
#![allow(clippy::type_complexity)] // complex return types in TIR CFG helpers
#![allow(clippy::should_implement_trait)] // generated op_kind enum parsers are deliberate tables

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_IR");

pub mod addressed_program;
pub mod backend_environment;
pub mod backend_product;
pub mod builtin_bindings;
pub mod call_argument_form;
pub mod call_binding;
pub mod class_identity;
pub mod code_slots;
#[path = "compiled_declaration_generated.rs"]
pub mod compiled_declaration;
pub mod content_digest;
pub mod debug_artifacts;
pub mod deterministic_hash;
pub mod frame_entry;
pub mod function_table;
pub mod intrinsic_names_generated;
pub mod ir;
pub mod ir_schema;
pub mod json_boundary;
pub mod linkage_abi;
#[path = "../../molt-codegen-abi/src/literal_cell.rs"]
pub mod literal_cell;
pub mod literal_payload;
pub mod native_callable_abi;
pub mod process_diagnostics;
pub mod python_builtin_callables_generated;
pub mod python_effects_generated;
pub mod repr;
pub mod runtime_callable_abi_generated;
pub mod runtime_callable_symbols;
pub mod runtime_fn_generated;
pub mod simple_verify;
pub mod stage_audit;
pub mod stdlib_modules;
pub mod task_kind;
pub mod tir;

pub use crate::call_argument_form::CallArgumentForm;
pub use crate::ir::{
    BackendIrDocument, ExecutionContextPolicy, ExternFunctionSignature, FunctionIR,
    FunctionReturnAbi, MODULE_READY_SYMBOL, MODULE_REGISTRY_BLOB_SYMBOL, ModuleId,
    ModuleRegistryIR, ModuleRegistryRowIR, OpCold, OpIR, ParameterCustody,
    PartitionReleaseObservers, PartitionReleaseScan, PgoProfileIR, SimpleIR,
    validate_extern_call_abis, validate_simple_ir, write_function_ir_contract,
};
pub use crate::repr::Repr;
pub use crate::simple_verify::{SimpleIrDiagnostic, SimpleIrVerificationReport, verify_simple_ir};

/// The implicit FIRST parameter name the frontend prepends to every closure's
/// parameter list to carry its captured environment.
pub const MOLT_CLOSURE_PARAM_NAME: &str = "__molt_closure__";
/// The program entry the frontend's entry-module lowering emits. The AOT main
/// stub, the JIT and the WASM hosts call it.
pub const PROGRAM_ENTRY_SYMBOL: &str =
    runtime_callable_abi_generated::CompiledExecutionEntry::MoltMain.logical_symbol();
/// The application's module-import dispatcher. The wasm32 runtime calls it
/// with a module id; the application object defines it.
pub const ISOLATE_IMPORT_SYMBOL: &str =
    runtime_callable_abi_generated::CompiledExecutionEntry::MoltIsolateImport.logical_symbol();
/// The host-initialization entry the frontend emits beside `molt_main`. A
/// host that calls exported functions (the browser host) calls it first.
pub const HOST_INIT_SYMBOL: &str =
    runtime_callable_abi_generated::CompiledExecutionEntry::MoltHostInit.logical_symbol();

/// Lossless Python code-point carrier shared with standalone source backends.
pub use molt_python_text::{PYTHON_STRING_SOURCE, python_string};

pub use crate::class_identity::ClassId;
pub use crate::function_table::{FunctionId, FunctionSet, FunctionTable};
pub use crate::tir::op_kinds_generated::FunctionReferenceRole;
pub use crate::tir::op_kinds_generated::OpKind;
pub use crate::tir::op_kinds_generated::runtime_calls;

#[cfg(test)]
mod runtime_call_tests;
