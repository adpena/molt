//! The closed-world core (`rsolve.core.design.md`): per-module tables built
//! from one source, then one solve over the program's tables.
//!
//! Part 1, the tables, is built bottom-up here: the scope tree and name
//! storage ([`scope`]), each scope's control-flow graph in evaluation order
//! ([`cfg`]) and its SSA form ([`ssa`]).

pub mod cfg;
pub mod deferred;
pub mod evaluated_text;
mod exports;
pub mod incidences;
pub mod partitions;
pub mod premise;
pub mod program;
pub mod program_texts;
pub mod regions;
pub mod resolved;
pub mod scan;
pub mod scope;
pub mod ssa;
pub mod table;
pub mod transfer;

#[cfg(test)]
mod evaluated_text_tests;
#[cfg(test)]
mod tests;
