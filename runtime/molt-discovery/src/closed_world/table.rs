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
use crate::tree::Tree;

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
}

/// Build the table of one canonical module tree.
///
/// Requires: `tree` is canonical and admitted for `target`. Ensures: one
/// [`ScopeTable`] per scope of the module, in `ScopeId` order; pure in
/// (`tree`, `target`).
pub fn module_table(tree: &Tree, target: TargetMinor) -> ModuleTable {
    let (future, eager) = lexical::module_annotation_execution(tree, target);
    let scopes = ScopeTree::build(tree, eager, future);
    let mut names = Names::default();
    let graphs = (0..scopes.scopes.len())
        .map(|index| {
            let cfg = cfg::build(tree, &scopes, ScopeId(index as u32), &mut names);
            let ssa = ssa::build(&cfg);
            ScopeTable { cfg, ssa }
        })
        .collect();
    ModuleTable {
        scopes,
        graphs,
        names,
    }
}
