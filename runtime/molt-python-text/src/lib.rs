//! Python text and source keys without parser, IR, runtime, or target
//! dependencies.

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_PYTHON_TEXT");

pub mod python_string;
pub mod source_key;
pub const PYTHON_STRING_SOURCE: &str = include_str!("python_string.rs");

#[cfg(test)]
mod python_string_tests;
