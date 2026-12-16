//! The backend-generic codegen walker over final TIR (design:
//! `docs/design/foundation/codegen_walker.md`). Backends implement instruction
//! selection only (`CodegenBuilder`); what each TIR value is, how a carrier
//! converts, and how the walk visits a function, lives here once for every
//! native backend.

#[path = "../../../molt-passes/src/tir/semantics/abi/bindings.rs"]
mod bindings;
#[path = "../../../molt-passes/src/tir/semantics/abi/word.rs"]
mod word;

mod buffer;
pub(crate) mod builder;
pub(crate) mod callable;
pub(crate) mod calls;
mod checked_control;
pub(crate) mod constants;
pub(crate) mod containers;
pub(crate) mod control;
pub(crate) mod custody;
#[cfg(test)]
pub(crate) mod differential;
pub(crate) mod direct;
mod exception_coordinates;
pub(crate) mod frame;
pub(crate) mod function;
pub(crate) mod globals;
pub(crate) mod native;
pub(crate) mod numeric;
pub(crate) mod object;
pub(crate) mod operators;
pub(crate) mod pending;
pub(crate) mod preserved;
pub(crate) mod proof_witness;
pub(crate) mod returns;
#[cfg(test)]
pub(crate) mod runtime_stubs;
pub(crate) mod scalar;
pub(crate) mod state;
pub(crate) mod task;
pub(crate) mod value_table;
pub(crate) mod walk;

pub(crate) use builder::{
    CheckedBinary, CodegenBuilder, FloatBinary, HelperBody, IntBinary, MachineKind,
    RecursionCharge, RichCompareOp, SiteBody, SiteRecord,
};
pub(crate) use object::{
    RELEASE_FIELDS_HELPER, RELEASE_TERMINAL_HELPER, ReleaseFieldsBody, ReleaseTerminalBody,
};
pub(crate) use value_table::HeldCarrier;
