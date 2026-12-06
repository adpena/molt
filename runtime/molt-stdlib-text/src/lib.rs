//! `molt-stdlib-text` — text and encoding intrinsics for the Molt stdlib layer.
//!
//! Isolates text codec facts plus the unicodedata and html intrinsics into a
//! dedicated crate.
//!
//! `molt-runtime` always depends on the small codec registry. The heavier html
//! and unicodedata implementations remain gated behind `stdlib_text` so minimal
//! builds keep the canonical codec facts without pulling the stdlib text surface.

/// FFI bridge to molt-runtime internal functions (resolved at link time).
#[cfg(feature = "stdlib_text")]
pub mod bridge;
#[cfg(test)]
#[path = "../../molt-runtime-core/src/bridge_test_stubs.rs"]
mod bridge_test_stubs;

pub use molt_python_codec::{
    charmap_codecs_generated, codec_aliases_generated, codec_errors, codec_registry,
};
#[cfg(feature = "stdlib_text")]
pub mod html;
pub mod punycode;
pub mod textwrap;
pub mod token_metadata_generated;
pub mod tokenize;
#[cfg(feature = "stdlib_text")]
pub mod unicodedata_mod;
