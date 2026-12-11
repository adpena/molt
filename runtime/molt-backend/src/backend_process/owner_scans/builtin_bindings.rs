//! The builtin each module's global loads find (`rust_compiler_pipeline.md`,
//! Order step 1). The inputs are typed facts the session already holds: each
//! module's scopes, namespace summary and premise, and the whole-program
//! `member_writes` mask. A builtin's guard member in that mask is a write into
//! `builtins`. The lowering plan carries the result to every compile route:
//! one `IdentityMask` per module and each refused name with its writer.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use crate::backend_process::protocol::schema_generated as wire;
use molt_discovery::closed_world::scope::{ScopeId, ScopeTree};
use molt_discovery::namespace_summary::NamespaceSummary;
use molt_discovery::{Node, Tree};
use molt_python_identity::{IdentityMask, MemberMask, PythonIdentity, builtin_identity};

/// The code that may make a module's load of a builtin name see another value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BuiltinWriter {
    /// Code may run the module's functions over another globals mapping.
    CodeRebinding,
    /// Code may reach the module's namespace mapping by identity.
    NamespaceReflection,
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
            Self::NamespaceReflection => f.write_str("code may reach the module namespace"),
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

/// One module's builtin loads, keyed by spelling: the builtin every load of
/// the name finds, or the first writer that refutes it.
pub(super) type ModuleBuiltins = BTreeMap<Box<str>, Result<PythonIdentity, BuiltinWriter>>;

/// Every admitted module's builtin loads.
pub(super) type ProgramBuiltins = BTreeMap<Box<str>, ModuleBuiltins>;

/// A namespace write that may refute a builtin binding: into `builtins`,
/// through a computed receiver or name, or naming a builtin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NamedWrite {
    module: Option<Box<str>>,
    name: Option<Box<str>>,
    line: u32,
}

/// The rows of `summary` a builtin refusal may name as its writer.
pub(super) fn builtin_writes(summary: &NamespaceSummary) -> Arc<[NamedWrite]> {
    summary
        .foreign_writes
        .iter()
        .filter(|row| {
            row.module
                .as_deref()
                .is_none_or(|module| module == "builtins")
                || row
                    .name
                    .as_deref()
                    .is_none_or(|name| builtin_identity(name).is_some())
        })
        .map(|row| NamedWrite {
            module: row.module.clone(),
            name: row.name.clone(),
            line: row.line,
        })
        .collect()
}

/// One admitted module's inputs.
pub(super) struct ModuleInputs<'a> {
    pub name: &'a str,
    pub tree: &'a Tree,
    pub scopes: &'a ScopeTree,
    /// Globals the module's deferred code may rebind; `None` when it
    /// reflects its own namespace.
    pub own_writes: Option<&'a [Box<str>]>,
    /// Names graph code outside the module writes into it; `None` when a
    /// written name is computed.
    pub foreign_writes: Option<&'a [String]>,
    pub namespace_reflected: bool,
    pub code_rebinding: bool,
    pub members: MemberMask,
    pub writes: &'a [NamedWrite],
}

/// Every module's builtin loads.
pub(super) fn builtin_bindings(program: &[ModuleInputs<'_>]) -> ProgramBuiltins {
    program
        .iter()
        .map(|module| (Box::from(module.name), module_builtins(module, program)))
        .collect()
}

/// The lowering row's fields for `module`: the mask of builtins its loads
/// always find, and each refused name with its writer. A module outside the
/// table reads no builtin.
pub(super) fn lowering_fields(
    program: &ProgramBuiltins,
    module: &str,
) -> (Vec<u64>, Vec<wire::ProgramBuiltinRefusal>) {
    let mut proven = IdentityMask::EMPTY;
    let mut refusals = Vec::new();
    for (name, binding) in program.get(module).into_iter().flatten() {
        match binding {
            Ok(identity) => proven = proven.union(identity.mask()),
            Err(writer) => refusals.push(wire::ProgramBuiltinRefusal {
                name: name.to_string(),
                writer: writer.to_string(),
            }),
        }
    }
    (proven.0.to_vec(), refusals)
}

fn module_builtins(module: &ModuleInputs<'_>, program: &[ModuleInputs<'_>]) -> ModuleBuiltins {
    let tree = module.tree;
    let mut spelled = BTreeMap::new();
    let mut star_line = None;
    for node in tree.walk(Tree::ROOT) {
        match tree.node(node) {
            Node::Name { id, .. } => {
                if let Some(entry) = builtin_identity(id) {
                    spelled.entry(id.clone()).or_insert(entry);
                }
            }
            _ if tree.star_import_alias(node).is_some() => {
                star_line.get_or_insert(tree.line(node));
            }
            _ => {}
        }
    }
    let scopes = &module.scopes.scopes;
    let binds = |name: &str| {
        module
            .scopes
            .scope(ScopeId::MODULE)
            .declarations
            .bound
            .contains(name)
            || scopes
                .iter()
                .any(|scope| scope.declarations.globals.contains(name))
            || module
                .own_writes
                .is_some_and(|own| own.iter().any(|write| &**write == name))
    };
    let foreign = |name: &str| {
        module
            .foreign_writes
            .is_some_and(|writes| writes.iter().any(|write| write == name))
    };
    let whole_module = if module.code_rebinding {
        Some(BuiltinWriter::CodeRebinding)
    } else if module.namespace_reflected || module.own_writes.is_none() {
        Some(BuiltinWriter::NamespaceReflection)
    } else if module.foreign_writes.is_none() {
        Some(BuiltinWriter::ComputedForeignWrite)
    } else if let Some(line) = star_line {
        Some(BuiltinWriter::StarImport { line })
    } else if binds("__builtins__") || foreign("__builtins__") {
        Some(BuiltinWriter::BuiltinsRebinding)
    } else {
        None
    };
    spelled
        .into_iter()
        .map(|(name, (identity, guard))| {
            let binding = if let Some(writer) = &whole_module {
                Err(writer.clone())
            } else if binds(&name) {
                Err(BuiltinWriter::ModuleBinding)
            } else if foreign(&name) {
                let (writer, line) = locate(program, module.name, &name);
                Err(BuiltinWriter::ForeignWrite { writer, line })
            } else if module.members.intersects(guard.mask()) {
                let (writer, line) = locate(program, "builtins", &name);
                Err(BuiltinWriter::BuiltinsWrite { writer, line })
            } else {
                Ok(identity)
            };
            (name, binding)
        })
        .collect()
}

/// The first module, in program order, whose row writes `name` into
/// `receiver`; `(None, 0)` when no named row does.
fn locate(program: &[ModuleInputs<'_>], receiver: &str, name: &str) -> (Option<Box<str>>, u32) {
    program
        .iter()
        .find_map(|writer| {
            writer
                .writes
                .iter()
                .find(|row| {
                    row.module.as_deref() == Some(receiver) && row.name.as_deref() == Some(name)
                })
                .map(|row| (Some(Box::from(writer.name)), row.line))
        })
        .unwrap_or((None, 0))
}

#[cfg(test)]
mod tests;
