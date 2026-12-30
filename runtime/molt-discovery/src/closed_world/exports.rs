//! The module's source export proof (`_compute_static_module_all_exports`).
//!
//! This projection reads the transfer's reached states and observations.
//! A literal declaration reestablishes the proof even after earlier code
//! exposed the namespace. Every owner scan carries the same module outcome.

use std::sync::Arc;

use super::cfg::Event;
use super::regions::{RegionPhase, execution_regions, execution_regions_with_truth};
use super::scan::{executed_nodes, reachable_blocks};
use super::scope::{ScopeId, Storage};
use super::table::ModuleTable;
use super::transfer::ModuleEvaluation;
use crate::facts::result::Results;
use crate::tree::{Constant, Ctx, Node, NodeId, Tree};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SourceAllExports {
    #[default]
    Absent,
    /// The declaration's exact spelling, order and duplicates.
    Known(Arc<[Box<str>]>),
    Unknown(ExportUncertainty),
    /// A source unit with no module initializer cannot prove exports.
    Incomplete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportUncertainty {
    ForeignWrite,
    NonliteralOrObservableAssignment,
    NonliteralOrConditionalBinding,
    ObservableNamespace,
    ExposedOrMutated,
    ModuleGetattr,
}

impl ExportUncertainty {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ForeignWrite => "graph code may rebind the export namespace",
            Self::NonliteralOrObservableAssignment => "nonliteral or observable __all__ assignment",
            Self::NonliteralOrConditionalBinding => "nonliteral or conditional __all__ binding",
            Self::ObservableNamespace => "executed code may change the module export namespace",
            Self::ExposedOrMutated => "__all__ is exposed or mutated",
            Self::ModuleGetattr => "module __getattr__ may supply __all__",
        }
    }
}

impl SourceAllExports {
    /// The literal export declaration shared by exit and in-progress reads.
    pub fn literal_names(tree: &Tree, value: NodeId) -> Option<Arc<[Box<str>]>> {
        let (Node::List { elts, .. } | Node::Tuple { elts, .. }) = tree.node(value) else {
            return None;
        };
        elts.iter()
            .map(|&element| match tree.node(element) {
                Node::Constant {
                    value: Constant::Str(name),
                } => name.as_utf8().map(Box::from),
                _ => None,
            })
            .collect()
    }
}

pub(super) fn project(
    tree: &Tree,
    table: &ModuleTable,
    evaluation: &mut ModuleEvaluation<'_>,
) -> SourceAllExports {
    if evaluation.foreign_namespace_write(table.names.find("__all__")) {
        return SourceAllExports::Unknown(ExportUncertainty::ForeignWrite);
    }
    initializer(tree, table, evaluation)
}

/// What the initializer itself leaves at normal exit. Package custody
/// needs these possible files even if another module can replace the list.
/// Only `project` can establish graph-wide exports.
pub(super) fn initializer(
    tree: &Tree,
    table: &ModuleTable,
    evaluation: &mut ModuleEvaluation<'_>,
) -> SourceAllExports {
    use ExportUncertainty::*;
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        return SourceAllExports::Incomplete;
    };
    let export = table.names.find("__all__");
    let (executed, scopes, normal_exit) = executed_nodes(table, evaluation, ScopeId::MODULE);
    let cfg = table.graphs[ScopeId::MODULE.index()].cfg();
    let reached = reachable_blocks(cfg, evaluation);
    let effects = evaluation.namespace_effects(&scopes, &executed);
    let annotation = table.scopes.annotation_execution;
    let symbols = table.scopes.symbols();
    let writes = &symbols.writes.module;
    let export_name = |target| {
        symbols.resolve(target).storage == crate::symtable::Storage::Global
            && matches!(tree.node(target), Node::Name { id, .. } if id.as_ref() == "__all__")
    };
    let mut proof = SourceAllExports::Absent;
    let mut syntax = Results::new();
    for (&statement, entry) in body.iter().zip(&cfg.module_statements) {
        let regions = execution_regions(tree, evaluation, &[statement], true, annotation);
        let observed = entry.is_none_or(|block| !reached[block.index()])
            || regions.iter().any(|&(node, phase)| {
                phase == RegionPhase::Evaluate
                    && (effects.contains(&node)
                        || (executed.contains(&node)
                            && tree.node(node).is_expr()
                            && evaluation.expression_observes_namespace(node)))
            });
        let assigned = match tree.node(statement) {
            Node::Assign { targets, value, .. }
                if targets.len() == 1 && export_name(targets[0]) =>
            {
                Some(*value)
            }
            Node::AnnAssign { target, value, .. } if export_name(*target) => *value,
            _ => None,
        };
        let uncertainty = if let Some(value) = assigned {
            if !observed && let Some(names) = SourceAllExports::literal_names(tree, value) {
                proof = SourceAllExports::Known(names);
                continue;
            }
            NonliteralOrObservableAssignment
        } else if export.is_some()
            && writes.get(&statement).is_some_and(|names| symbols.writes.names.find("__all__").is_some_and(|id| names.contains(&id)))
        {
            NonliteralOrConditionalBinding
        } else if observed {
            ObservableNamespace
        } else if export.is_some()
            && execution_regions_with_truth(tree, &[statement], true, annotation, |node| {
                let result = syntax.expression(tree, node, None);
                syntax.get(result).truth
            })
            .into_iter()
            .any(|(node, phase)| {
                phase == RegionPhase::Evaluate
                    && matches!(tree.node(node), Node::Name { id, ctx: Ctx::Load | Ctx::Del } if id.as_ref() == "__all__")
            })
        {
            ExposedOrMutated
        } else {
            continue;
        };
        proof = SourceAllExports::Unknown(uncertainty);
    }
    if proof == SourceAllExports::Absent
        && let Some(name) = table.names.find("__getattr__")
    {
        let written = scopes.iter().any(|scope| {
            table.graphs[scope.index()].cfg().blocks.iter().any(|block| {
                block.events.iter().any(|event| {
                    matches!(event, Event::Write { var, node, .. }
                        if var.storage == Storage::Global && var.name == name && executed.contains(node))
                })
            })
        });
        let ssa = table.graphs[ScopeId::MODULE.index()].ssa();
        let exit = normal_exit
            && ssa.exits.iter().any(|&(var, value)| {
                let var = ssa.var(var);
                var.name == name
                    && var.storage == Storage::Global
                    && !(evaluation.initializer_exit_value(value).identities
                        & !crate::catalog_generated::UNBOUND_IDENTITY)
                        .is_empty()
            });
        if written || exit {
            return SourceAllExports::Unknown(ModuleGetattr);
        }
    }
    proof
}
