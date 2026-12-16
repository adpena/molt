//! Closed compiler identities of Python objects and members, generated from
//! `src/molt/compiler_analysis/python_identity_catalog.toml`.
//!
//! A leaf crate: the binding analysis (molt-discovery) and the IR name one
//! typed identity, so a fact proved in discovery crosses into TIR as the same
//! enum value, never as a spelling.

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_PYTHON_IDENTITY");

mod identity_generated;
mod mask;

pub use identity_generated::{
    IdentityMask, MemberMask, PythonIdentity, PythonMember, builtin_identity,
};
pub use mask::Bits;
