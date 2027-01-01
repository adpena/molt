//! A program-level projection of each module initializer's normal exit:
//! per global name, the function and class definitions its value may be
//! and the from-imports it may re-export. The demand pass selects members
//! of reached modules through it.

use std::collections::{HashMap, HashSet};

use super::ProgramModule;
use crate::catalog_generated::{ElementProtocol, UNBOUND_IDENTITY};
use crate::closed_world::scan::{ImportedMember, UnitScan};
use crate::closed_world::scope::{ScopeId, Storage};
use crate::closed_world::transfer::{ModuleEvaluation, RuntimeValue};
use crate::tree::SourceKey;
use molt_python_identity::PythonIdentity;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum InitializerPublication {
    NoNormalExit,
    Normal {
        /// Indexed by the provider's own LocalSymbol.
        names: Vec<Option<ExitBinding>>,
        has_star_import: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ExitBinding {
    pub(super) declarations: Vec<SourceKey>,
    pub(super) reexports: Vec<FromImport>,
    /// The sites whose value is a runtime entry.
    pub(super) entries: Vec<SourceKey>,
    pub(super) may_be_absent: bool,
    pub(super) only_functions: bool,
}

/// Index of a from-import in this module initializer's scanned bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FromImport(pub(super) usize);

/// Project module storage from the transfer's solved normal-exit SSA. The
/// callable declaration supplies shape; reaching value provenance supplies
/// identity. A same-spelled declaration alone cannot publish a function.
pub(super) fn normal_exit(
    module: &ProgramModule<'_, '_>,
    evaluation: &ModuleEvaluation<'_>,
    scan: &UnitScan,
) -> InitializerPublication {
    let flow = scan.initializer_flow.as_ref().expect("an initializer scan");
    if !flow.normal_exit {
        return InitializerPublication::NoNormalExit;
    }
    let ssa = module.source.table().graphs[ScopeId::MODULE.index()].ssa();
    let aliases: HashMap<_, _> = scan
        .bindings
        .iter()
        .enumerate()
        .filter(|(_, binding)| matches!(binding.member, ImportedMember::Name(_)))
        .map(|(index, binding)| (binding.alias, FromImport(index)))
        .collect();
    let descriptors: HashSet<SourceKey> = scan
        .elements
        .iter()
        .filter(|element| {
            matches!(
                element.protocol,
                ElementProtocol::ClassMethod | ElementProtocol::StaticMethod
            )
        })
        .map(|element| element.source)
        .collect();
    let entries: HashSet<SourceKey> = scan
        .runtime_values
        .iter()
        .filter(|(_, value)| matches!(value, RuntimeValue::Entry(_)))
        .map(|&(site, _)| site)
        .collect();
    let mut names = Vec::with_capacity(module.source.table().names.len());
    names.resize_with(module.source.table().names.len(), || None);
    for &(var, value) in &ssa.exits {
        let var = ssa.var(var);
        if var.storage != Storage::Global {
            continue;
        }
        let value = evaluation.initializer_exit_value(value);
        let mut declarations = Vec::new();
        if value
            .identities
            .intersects(PythonIdentity::USER_FUNCTION.mask())
        {
            declarations.extend(value.origins.iter().copied().filter(|origin| {
                scan.declarations
                    .binary_search_by_key(origin, |declaration| declaration.owner)
                    .is_ok()
            }));
        }
        if value
            .identities
            .intersects(PythonIdentity::USER_CLASS.mask())
        {
            declarations.extend(value.origins.iter().copied().filter(|origin| {
                scan.classes
                    .binary_search_by_key(origin, |class| class.source)
                    .is_ok()
            }));
        }
        // A `classmethod` or `staticmethod` descriptor holds its function.
        declarations.extend(
            value
                .origins
                .iter()
                .copied()
                .filter(|origin| descriptors.contains(origin)),
        );
        names[var.name.index()] = Some(ExitBinding {
            declarations,
            reexports: value
                .origins
                .iter()
                .filter_map(|origin| aliases.get(origin).copied())
                .collect(),
            entries: value
                .origins
                .iter()
                .copied()
                .filter(|origin| entries.contains(origin))
                .collect(),
            only_functions: value.identities == PythonIdentity::USER_FUNCTION.mask()
                && !value.origins.is_empty()
                && value
                    .origins
                    .iter()
                    .all(|key| key.kind == crate::SourceKind::FunctionDef),
            may_be_absent: value.identities.is_empty()
                || value.identities.intersects(UNBOUND_IDENTITY),
        });
    }
    InitializerPublication::Normal {
        names,
        has_star_import: scan
            .bindings
            .iter()
            .any(|binding| binding.member == ImportedMember::All),
    }
}
