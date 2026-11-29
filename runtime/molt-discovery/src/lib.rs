//! Module discovery and binding analysis for the Rust compiler pipeline.
//!
//! The pipeline decision (`docs/design/rust_compiler_pipeline.md`) moves
//! discovery and binding analysis out of Python. This crate grows in
//! dependency order: source admission for a target minor first, then
//! per-module tables built from source alone, then the global premise solve.
//! Each step reproduces the recorded behavior of the Python implementation
//! before that implementation is deleted.

pub mod admission;
pub mod source;

pub use source::{ParseRefusal, ParsedModule, TargetMinor, parse_module};
