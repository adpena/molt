//! A module table: everything part 1 derives from one source text
//! (`rsolve.core.design.md` 5.2). It holds no premise and no other module's
//! facts, so it is a pure function of (text, target key) and can be stored
//! by content.
//!
//! The constraint rows of the design are the tree's own expression nodes,
//! addressed by `NodeId`, with every name read resolved to an SSA value
//! here. A separate row encoding would copy the tree.

use crate::TargetMinor;
use crate::closed_world::cfg::{self, Cfg, Names};
use crate::closed_world::scope::{ScopeId, ScopeTree};
use crate::closed_world::ssa::{self, Ssa};
use crate::lexical;
use crate::tree::{Node, NodeId, SourceKey, Tree};

/// One scope's graph and SSA form.
#[derive(Clone, Debug)]
pub struct ScopeTable {
    pub cfg: Cfg,
    pub ssa: Ssa,
}

/// The syntax-only facts of one module.
pub struct ModuleTable {
    pub scopes: ScopeTree,
    /// One entry per scope, indexed by `ScopeId`.
    pub graphs: Vec<ScopeTable>,
    pub names: Names,
    /// Per node, indexed by `NodeId`: the scope whose code evaluates it.
    owners: Vec<ScopeId>,
    /// The `*` alias of every `from m import *` in the module, in key order
    /// (`PythonModuleLexicalPlan.star_import_origins`).
    pub star_import_origins: Vec<SourceKey>,
}

impl ModuleTable {
    /// The scope whose code evaluates `node`: the nearest enclosing scope,
    /// except that a definition's enclosing expressions (decorators,
    /// defaults, bases, a generator expression's first iterable) run in the
    /// scope around it, the defining node itself belongs to that scope, and
    /// a list, set or dict comprehension's code belongs to its definer.
    pub fn owner(&self, node: NodeId) -> ScopeId {
        self.owners[node.index()]
    }
}

/// [`ModuleTable::owner`] for every node, in one pass from the root.
fn owners(tree: &Tree, scopes: &ScopeTree) -> Vec<ScopeId> {
    let mut owners = vec![ScopeId::MODULE; tree.len()];
    // An enclosing expression runs in its definition's surrounding scope.
    let mut outside: std::collections::HashMap<NodeId, ScopeId> = Default::default();
    let mut work = vec![(Tree::ROOT, ScopeId::MODULE)];
    while let Some((node, inherited)) = work.pop() {
        let owner = outside.remove(&node).unwrap_or(inherited);
        owners[node.index()] = owner;
        let inner = match scopes.scope_of(node) {
            // A list, set or dict comprehension runs inline in its
            // definer's graph (PEP 709), so its definer evaluates it.
            Some(_)
                if matches!(
                    tree.node(node),
                    Node::ListComp { .. } | Node::SetComp { .. } | Node::DictComp { .. }
                ) =>
            {
                owner
            }
            Some(scope) if node != Tree::ROOT => {
                if let Some(regions) = &scopes.scope(scope).regions {
                    for &expression in &regions.enclosing {
                        outside.insert(expression, owner);
                    }
                }
                scope
            }
            _ => owner,
        };
        tree.node(node)
            .for_each_child(|child| work.push((child, inner)));
    }
    owners
}

/// Build the table of one canonical module tree.
///
/// Requires: `tree` is canonical and admitted for `target`. Ensures: one
/// [`ScopeTable`] per scope of the module, in `ScopeId` order; pure in
/// (`tree`, `target`).
pub fn module_table(tree: &Tree, target: TargetMinor) -> ModuleTable {
    let scopes = ScopeTree::build(tree, lexical::module_annotation_execution(tree, target));
    let mut names = Names::default();
    let graphs = (0..scopes.scopes.len())
        .map(|index| {
            let cfg = cfg::build(tree, &scopes, ScopeId(index as u32), &mut names);
            let ssa = ssa::build(tree, &cfg);
            ScopeTable { cfg, ssa }
        })
        .collect();
    let owners = owners(tree, &scopes);
    let mut star_import_origins: Vec<SourceKey> = tree
        .walk(Tree::ROOT)
        .into_iter()
        .filter_map(|node| match tree.node(node) {
            Node::ImportFrom { names, .. } => Some(names.clone()),
            _ => None,
        })
        .flatten()
        .filter(|&alias| matches!(tree.node(alias), Node::Alias { name, .. } if &**name == "*"))
        .map(|alias| tree.source_key(alias))
        .collect();
    star_import_origins.sort();
    ModuleTable {
        scopes,
        graphs,
        names,
        owners,
        star_import_origins,
    }
}
