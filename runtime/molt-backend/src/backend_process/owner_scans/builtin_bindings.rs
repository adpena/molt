//! The builtin each module's global loads find (`rust_compiler_pipeline.md`,
//! Order step 1). The inputs are typed facts the session already holds: each
//! module's scopes, namespace summary and premise, and the whole-program
//! `member_writes` mask. A builtin's guard member in that mask is a write into
//! `builtins`. The lowering plan carries the result to every compile route:
//! one `IdentityMask` per module and each refused name with its writer.

use molt_discovery::closed_world::program::{MappingOwner, MappingWrite, ModuleId};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::backend_process::protocol::schema_generated as wire;
use molt_discovery::catalog_generated::canonical_import_identity;
use molt_discovery::closed_world::scope::ScopeId;
use molt_discovery::closed_world::table::ModuleTable;
use molt_discovery::namespace_summary::{InitializerBuiltinWrites, NamespaceSummary};
use molt_python_identity::{IdentityMask, MemberMask, PythonIdentity, builtin_identity};

/// The code that may make a module's load of a builtin name see another value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BuiltinWriter {
    /// Code may run the module's functions over another globals mapping.
    CodeRebinding,
    /// The module may write an unknown global through its own mapping.
    ComputedOwnWrite,
    /// A write into the module's namespace has a computed name.
    ComputedForeignWrite,
    /// A star import may bind the name in the module's namespace.
    StarImport { line: u32 },
    /// The module's own code binds the name, or declares it `global`.
    ModuleBinding,
    /// Code writes the name into the module's namespace: in `writer` at
    /// `line`, or (`None`) through a receiver no row names.
    ForeignWrite { writer: Option<Box<str>>, line: u32 },
    /// Code may rebind the module's `__builtins__`.
    BuiltinsRebinding,
    /// Code writes the name into the `builtins` module: in `writer` at
    /// `line`, or (`None`) through a computed or indirect write.
    BuiltinsWrite { writer: Option<Box<str>>, line: u32 },
}

impl fmt::Display for BuiltinWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CodeRebinding => f.write_str("code may rebind function globals"),
            Self::ComputedOwnWrite => f.write_str("a local namespace write has a computed name"),
            Self::ComputedForeignWrite => f.write_str("a foreign write has a computed name"),
            Self::StarImport { line } => write!(f, "star import at line {line}"),
            Self::ModuleBinding => f.write_str("the module binds the name"),
            Self::ForeignWrite {
                writer: Some(writer),
                line,
            } => write!(f, "{writer} writes it at line {line}"),
            Self::ForeignWrite { writer: None, .. } => f.write_str("an unlocated foreign write"),
            Self::BuiltinsRebinding => f.write_str("code may rebind __builtins__"),
            Self::BuiltinsWrite {
                writer: Some(writer),
                line,
            } => write!(f, "{writer} writes it into builtins at line {line}"),
            Self::BuiltinsWrite { writer: None, .. } => {
                f.write_str("a computed or indirect write into builtins")
            }
        }
    }
}

/// A named receiver and the builtin whose shadowing it can explain.
pub(super) struct NamedWrite {
    module: Box<str>,
    identity: PythonIdentity,
    line: u32,
}

pub(super) fn builtin_writes(summary: &NamespaceSummary) -> Box<[NamedWrite]> {
    summary
        .foreign_writes
        .iter()
        .filter_map(|row| {
            let (identity, _) = builtin_identity(row.name.as_deref()?)?;
            Some(NamedWrite {
                module: row.module.clone()?,
                identity,
                line: row.line,
            })
        })
        .collect()
}

/// One admitted module's inputs.
pub(super) struct ModuleInputs<'a> {
    pub name: &'a str,
    pub table: &'a ModuleTable,
    /// Globals the module's deferred code may rebind; `None` when it
    /// can write an unknown global.
    pub own_writes: Option<&'a [Box<str>]>,
    /// Names graph code outside the module writes into it; `None` when a
    /// written name is computed.
    pub foreign_writes: Option<&'a [Box<str>]>,
    pub code_rebinding: bool,
    pub members: MemberMask,
    pub initializer_builtin_writes: InitializerBuiltinWrites,
    pub writes: &'a [NamedWrite],
}

/// Preserve a concrete mapping route when a refusal came from a reached
/// operation outside the syntactic writer table. Names enter only for display.
#[derive(Default)]
pub(super) struct MappingSites(BTreeMap<(MappingOwner, Option<PythonIdentity>), String>);

impl MappingSites {
    pub(super) fn new(writes: &BTreeSet<MappingWrite>, names: &BTreeMap<ModuleId, &str>) -> Self {
        let mut sites = Self::default();
        for write in writes {
            // A finite key set routes each of its builtin names.
            let identities: Vec<Option<PythonIdentity>> = match &write.key {
                Some(key) => key
                    .names
                    .iter()
                    .filter_map(|name| builtin_identity(name).map(|(identity, _)| Some(identity)))
                    .collect(),
                None => vec![None],
            };
            for identity in identities {
                sites.0.entry((write.target, identity)).or_insert_with(|| {
                    let (reader, origin) = write.acquisition;
                    let operation = write
                        .exposure
                        .map_or("mapping mutation", |phase| phase.name());
                    let target = match write.target {
                        MappingOwner::Globals(id) => names[&id],
                        MappingOwner::Builtins => {
                            molt_discovery::catalog_generated::BUILTINS_MODULE_NAME
                        }
                    };
                    format!(
                        "{operation} at {}:{} via {target} mapping acquired at {}:{}",
                        names[&write.writer], write.site.line, names[&reader], origin.line
                    )
                });
            }
        }
        sites
    }

    fn explain(
        &self,
        module: ModuleId,
        identity: PythonIdentity,
        writer: &BuiltinWriter,
    ) -> Option<&str> {
        let target = match writer {
            BuiltinWriter::BuiltinsWrite { writer: None, .. } => MappingOwner::Builtins,
            BuiltinWriter::ComputedForeignWrite
            | BuiltinWriter::ForeignWrite { writer: None, .. } => MappingOwner::Globals(module),
            _ => return None,
        };
        self.0
            .get(&(target, Some(identity)))
            .or_else(|| self.0.get(&(target, None)))
            .map(String::as_str)
    }
}

/// Project the selected module directly. The name table and the first
/// star import are already owned by its admitted control-flow graphs.
pub(super) fn lowering_fields(
    id: ModuleId,
    module: &ModuleInputs<'_>,
    program: &[ModuleInputs<'_>],
    mappings: &MappingSites,
) -> (IdentityMask, Vec<wire::ProgramBuiltinRefusal>) {
    let mut proven = IdentityMask::EMPTY;
    let mut refusals = Vec::new();
    for (name, identity, binding) in module_builtins(module, program) {
        match binding {
            Ok(()) => proven |= identity.mask(),
            Err(writer) => refusals.push(wire::ProgramBuiltinRefusal {
                name: name.to_owned(),
                writer: mappings
                    .explain(id, identity, &writer)
                    .map_or_else(|| writer.to_string(), str::to_owned),
            }),
        }
    }
    refusals.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    (proven, refusals)
}

pub(super) fn module_builtins<'a>(
    module: &'a ModuleInputs<'a>,
    program: &'a [ModuleInputs<'a>],
) -> impl Iterator<Item = (&'a str, PythonIdentity, Result<(), BuiltinWriter>)> {
    use molt_discovery::module_names::MODULE_BUILTINS;
    let star_line = module.table.star_import_origins.first().map(|key| key.line);
    let scopes = &module.table.scopes;
    // Fold declarations once per scope. A global declaration inside one
    // nested function shadows a builtin for every sibling in the module.
    let mut shadows = match module.initializer_builtin_writes {
        InitializerBuiltinWrites::Names(mask) => mask,
        _ => IdentityMask::EMPTY,
    };
    let mut replaces_builtins = matches!(
        module.initializer_builtin_writes,
        InitializerBuiltinWrites::Builtins
    );
    let bound = &scopes.scope(ScopeId::MODULE).declarations.bound;
    for name in bound
        .iter()
        .chain(
            scopes
                .scopes
                .iter()
                .flat_map(|scope| &scope.declarations.globals),
        )
        .chain(module.own_writes.into_iter().flatten())
    {
        if name.as_ref() == MODULE_BUILTINS {
            replaces_builtins = true;
        } else if let Some((identity, _)) = builtin_identity(name) {
            shadows |= identity.mask();
        }
    }
    let foreign = move |name: &str| {
        module
            .foreign_writes
            .is_some_and(|writes| writes.iter().any(|write| write.as_ref() == name))
    };
    let whole_module = if module.code_rebinding {
        Some(BuiltinWriter::CodeRebinding)
    } else if module.own_writes.is_none()
        || matches!(
            module.initializer_builtin_writes,
            InitializerBuiltinWrites::Computed
        )
    {
        Some(BuiltinWriter::ComputedOwnWrite)
    } else if module.foreign_writes.is_none() {
        Some(BuiltinWriter::ComputedForeignWrite)
    } else if let Some(line) = star_line {
        Some(BuiltinWriter::StarImport { line })
    } else if replaces_builtins || foreign(MODULE_BUILTINS) {
        Some(BuiltinWriter::BuiltinsRebinding)
    } else {
        None
    };
    module
        .table
        .names
        .spelled()
        .filter_map(move |(symbol, name)| {
            let (identity, guard) = symbol.catalog()?.builtin()?;
            let binding = if let Some(writer) = &whole_module {
                Err(writer.clone())
            } else if shadows.intersects(identity.mask()) {
                Err(BuiltinWriter::ModuleBinding)
            } else if foreign(name) {
                let (writer, line) = locate(program, identity, |target| target == module.name);
                Err(BuiltinWriter::ForeignWrite { writer, line })
            } else if module.members.intersects(guard.mask()) {
                let (writer, line) = locate(program, identity, |target| {
                    canonical_import_identity(target) == Some(PythonIdentity::BUILTINS_MODULE)
                });
                Err(BuiltinWriter::BuiltinsWrite { writer, line })
            } else {
                Ok(())
            };
            Some((name, identity, binding))
        })
}

/// The first module, in program order, whose row writes the builtin into
/// `receiver`; `(None, 0)` when no named row does.
fn locate(
    program: &[ModuleInputs<'_>],
    identity: PythonIdentity,
    receiver: impl Fn(&str) -> bool,
) -> (Option<Box<str>>, u32) {
    program
        .iter()
        .find_map(|writer| {
            writer
                .writes
                .iter()
                .find(|row| row.identity == identity && receiver(&row.module))
                .map(|row| (Some(Box::from(writer.name)), row.line))
        })
        .unwrap_or((None, 0))
}

#[cfg(test)]
mod tests;
