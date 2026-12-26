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

/// The typed name when a read of `name` can give a native import object.
pub(crate) fn importer_source(name: &str) -> Option<molt_codegen_abi::NameId> {
    molt_codegen_abi::NameId::from_bytes(name.as_bytes()).filter(|&name| {
        molt_codegen_abi::RuntimeCallable::IMPORTERS
            .iter()
            .any(|importer| importer.is_reached_by(name))
    })
}

/// Each member of a native import object that runs a pinned module.
pub(crate) fn importer_members()
-> impl Iterator<Item = (molt_codegen_abi::NameId, molt_codegen_abi::RuntimeCallable)> {
    molt_codegen_abi::RuntimeCallable::IMPORTERS
        .iter()
        .flat_map(|row| row.members.iter().map(|&name| (name, row.entry)))
}
