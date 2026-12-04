//! `molt-runtime-regex` — Regex intrinsics for the Molt runtime.
//!
//! Holds the `re` engine (compile, execute, match groups, sub/subn, split,
//! escape and verbose-mode stripping) in a dedicated crate.
//!
//! This crate is an optional dependency of `molt-runtime`, gated behind the
//! `stdlib_regex` feature flag.  When the feature is disabled the linker
//! can strip all regex intrinsic code from the final binary.

/// FFI bridge to molt-runtime internal functions (resolved at link time).
pub mod bridge;
#[cfg(test)]
#[path = "../../molt-runtime-core/src/bridge_test_stubs.rs"]
mod bridge_test_stubs;

pub mod regex;
pub use regex::{MatchResult, PatternHandle, ScannerHandle};
