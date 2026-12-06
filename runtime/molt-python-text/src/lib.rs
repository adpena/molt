//! Python text without parser, IR, runtime, or target dependencies.

pub mod python_string;
pub const PYTHON_STRING_SOURCE: &str = include_str!("python_string.rs");

#[cfg(test)]
mod python_string_tests;
