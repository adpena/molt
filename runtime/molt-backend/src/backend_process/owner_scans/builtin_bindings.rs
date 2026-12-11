//! The per-(module, name) builtin bindings the owner session hands to a
//! compile (`molt_ir::builtin_bindings`). The inputs are typed facts the
//! session already holds: each module's scopes, namespace summary and
//! premise, and the whole-program `member_writes` mask. A builtin's guard
//! member in that mask is a write into `builtins`.

use std::collections::BTreeMap;
use std::sync::Arc;

use molt_discovery::catalog_generated::builtin_identity;
use molt_discovery::closed_world::scope::{ScopeId, ScopeTree};
use molt_discovery::namespace_summary::NamespaceSummary;
use molt_discovery::{Node, Tree};
use molt_ir::builtin_bindings::{BuiltinBindings, BuiltinWriter, ModuleBuiltins};
use molt_python_identity::MemberMask;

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

/// Every module's table, computed once per program revision.
pub(super) fn builtin_bindings(program: &[ModuleInputs<'_>]) -> BuiltinBindings {
    BuiltinBindings::Program(Arc::new(
        program
            .iter()
            .map(|module| (Box::from(module.name), module_builtins(module, program)))
            .collect(),
    ))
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
            } else if binds(&*name) {
                Err(BuiltinWriter::ModuleBinding)
            } else if foreign(&*name) {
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
