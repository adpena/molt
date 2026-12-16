//! Test fixtures for the remaining SimpleIR producers and their lift.
//! Product compilation keeps SSA through finalization and code generation.

mod cfg;
mod cleanup;
mod op_lowering;
mod op_utils;
mod runner;
mod structured;

#[cfg(test)]
mod tests;

pub use self::cleanup::validate_labels;
pub use self::runner::lower_to_simple_ir;
pub use crate::tir::simple_value_names::SimpleValueNames;
