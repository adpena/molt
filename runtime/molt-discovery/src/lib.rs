//! Module discovery and binding analysis for the Rust compiler pipeline.
//!
//! The pipeline decision (`docs/design/rust_compiler_pipeline.md`) moves
//! discovery and binding analysis out of Python. This crate grows in
//! dependency order: source admission for a target minor first, then
//! per-module tables built from source alone, then the global premise solve.
//! Each step reproduces the recorded behavior of the Python implementation
//! before that implementation is deleted.

pub mod admission;
pub mod canonical;
pub mod catalog_generated;
pub mod closed_world;
pub mod effects_generated;
pub mod facts;
pub mod lexical;
pub mod lower;
pub mod mask;
pub mod module_names;
pub mod namespace_summary;
#[cfg(test)]
mod namespace_summary_vectors;
#[cfg(test)]
mod producer_inputs;
pub mod source;
pub mod support_slice;
pub mod symtable;
pub mod tree;
pub mod value;

/// The digest of this crate's sources: stored tables are keyed by it.
pub const PRODUCER: &str = env!("MOLT_DISCOVERY_PRODUCER");

pub use module_names::{ModuleNames, module_names};
pub use ruff_python_ast::{CmpOp, Operator, UnaryOp};
pub use source::{ParseRefusal, ParsedModule, TargetMinor, parse_module};
pub use tree::{Constant, Ctx, Node, NodeId, Position, SourceKey, Tree};
