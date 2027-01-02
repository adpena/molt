//! Module discovery and binding analysis for the Rust compiler pipeline.
//!
//! The pipeline decision (`docs/design/rust_compiler_pipeline.md`) moves
//! discovery and binding analysis out of Python. This crate grows in
//! dependency order: source admission for a target minor first, then
//! per-module tables built from source alone, then the global premise solve.
//! Each step reproduces the recorded behavior of the Python implementation
//! before that implementation is deleted.

// A test makes the files that it then reads.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_DISCOVERY");

pub mod admission;
pub mod call_arguments;
pub mod canonical;
pub mod catalog_generated;
pub mod closed_world;
pub mod effects_generated;
pub mod facts;
#[cfg(all(feature = "filesystem", not(target_arch = "wasm32")))]
pub mod filesystem;
pub mod flow;
pub mod lexical;
mod literal;
pub mod lower;
pub mod module_names;
pub mod namespace_graph;
pub mod namespace_summary;
pub mod pinned_class;
mod pinned_classes_generated;
pub mod source;
pub mod string_set;
pub mod support_slice;
pub mod symbol;
pub mod symtable;
pub mod tree;
pub mod value;

pub use module_names::{ModuleNames, module_names};
pub use molt_obj_model::python_version::TargetPythonFeature;
pub use molt_python_text::python_string::PythonString;
pub use molt_python_text::source_classes;
pub use ruff_python_ast::{BoolOp, CmpOp, ConversionFlag, Operator, UnaryOp};
pub(crate) use source::check_expression;
pub use source::{ParseRefusal, ParsedModule, TargetMinor, parse_module};
pub use tree::{Constant, Ctx, Node, NodeId, Position, SourceKey, SourceKind, Tree};
