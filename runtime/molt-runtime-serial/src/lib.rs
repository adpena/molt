//! molt-runtime-serial: serialization + datetime + encoding module group
//!
//! Extracted from molt-runtime to allow tree-shaking the serialization,
//! datetime, and binary-encoding code when not needed.

/// FFI bridge to molt-runtime internal functions (resolved at link time).
pub mod bridge;
#[cfg(test)]
#[path = "../../molt-runtime-core/src/bridge_test_stubs.rs"]
mod bridge_test_stubs;

pub mod base64_mod;
mod base_n;
pub mod binascii;
pub mod configparser;
pub mod csv;
pub mod datetime;
pub mod decimal;
pub mod email;
pub mod intrinsics_generated;
pub mod structs;
pub mod zipfile;
