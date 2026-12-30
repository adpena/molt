//! A module table: everything part 1 derives from one source text
//! (`rsolve.core.design.md` 5.2). It holds no premise and no other module's
//! facts, so it is a pure function of (text, target key) and can be stored
//! by content.
//!
//! The constraint rows of the design are the tree's own expression nodes,
//! addressed by `NodeId`, with every name read resolved to an SSA value
//! here. A separate row encoding would copy the tree.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::TargetMinor;
use crate::closed_world::cfg::{self, Cfg};
use crate::closed_world::resolved::Resolution;
use crate::closed_world::scan::{self, CallableDeclaration, Declaration};
use crate::closed_world::scope::{ScopeId, ScopeTree};
use crate::closed_world::ssa::{self, Ssa};
use crate::lexical;
use crate::symbol::LocalSymbols;
use crate::tree::{Node, NodeId, SourceKey, Tree};

/// One scope's graph and SSA form.
#[derive(Clone, Debug)]
pub struct ScopeTable {
    cfg: Cfg,
    ssa: OnceLock<Ssa>,
    declaration: OnceLock<Option<Box<Declaration>>>,
}

impl ScopeTable {
    pub fn cfg(&self) -> &Cfg {
        &self.cfg
    }

    /// The scope's syntax-only SSA, shared by every evaluation of it.
    pub fn ssa(&self) -> &Ssa {
        self.ssa.get_or_init(|| ssa::build_body(&self.cfg))
    }
}

/// The syntax-only facts of one module.
pub struct ModuleTable {
    pub scopes: Arc<ScopeTree>,
    /// One entry per scope, indexed by `ScopeId`.
    pub graphs: Vec<ScopeTable>,
    pub names: LocalSymbols,
    /// Where each name occurrence lives, indexed by `NodeId`.
    pub resolution: Resolution,
    functions: Option<Arc<HashMap<NodeId, CallableDeclaration>>>,
    /// Per node, indexed by `NodeId`: the scope whose code evaluates it.
    owners: Vec<ScopeId>,
    /// The `*` alias of every `from m import *` in the module, in key order
    /// (`PythonModuleLexicalPlan.star_import_origins`).
    pub star_import_origins: Vec<SourceKey>,
}

impl ModuleTable {
    /// A fast parameter reaching a store without an intervening assignment.
    pub(super) fn formal_source(
        &self,
        tree: &Tree,
        scope: ScopeId,
        read: NodeId,
    ) -> Option<SourceKey> {
        use super::cfg::{Event, WriteSource};
        use super::ssa::ValueDef;
        let super::resolved::Resolved::Local { owner, .. } = self.resolution.get(read) else {
            return None;
        };
        if owner != scope {
            return None;
        }
        let graph = &self.graphs[scope.index()];
        let ssa = graph.ssa();
        let event = |at| super::transfer::event(self, scope, at);
        let &(_, value) = ssa
            .reads
            .iter()
            .find(|&&(at, _)| matches!(*event(at),Event::Read{node,..} if node==read))?;
        let ValueDef::Write(at) = *ssa.value(value) else {
            return None;
        };
        let Event::Write {
            source: WriteSource::Parameter(node),
            ..
        } = *event(at)
        else {
            return None;
        };
        Some(tree.source_key(node))
    }

    /// The scope whose code evaluates `node`: the nearest enclosing scope,
    /// except that a definition's enclosing expressions (decorators,
    /// defaults, bases, a generator expression's first iterable) run in the
    /// scope around it, the defining node itself belongs to that scope, and
    /// a list, set or dict comprehension's code belongs to its definer.
    pub fn owner(&self, node: NodeId) -> ScopeId {
        self.owners[node.index()]
    }

    /// The function kind and binding shape are independent of activation
    /// effects. Discovery and lowering read the same source-owned fact.
    pub fn callable_declaration(&self, tree: &Tree, definition: NodeId) -> Option<&Declaration> {
        if let Some(declaration) = self
            .functions
            .as_ref()
            .and_then(|rows| rows.get(&definition))
        {
            return declaration.get(tree, definition);
        }
        let scope = self.scopes.scope_of(definition)?;
        self.graphs[scope.0 as usize]
            .declaration
            .get_or_init(|| scan::declaration(tree, self, definition, scope).map(Box::new))
            .as_deref()
    }
}

/// [`ModuleTable::owner`] for every node, in one pass from the root.
fn owners(tree: &Tree, scopes: &ScopeTree) -> (Vec<ScopeId>, Vec<SourceKey>) {
    let mut star_import_origins = Vec::new();
    let mut owners = vec![ScopeId::MODULE; tree.len()];
    // An enclosing expression runs in its definition's surrounding scope.
    let mut outside: std::collections::HashMap<NodeId, ScopeId> = Default::default();
    let mut work = vec![(Tree::ROOT, ScopeId::MODULE)];
    while let Some((node, inherited)) = work.pop() {
        let owner = scopes
            .annotation_scope(node)
            .or_else(|| outside.remove(&node))
            .unwrap_or(inherited);
        owners[node.index()] = owner;
        if let Some(alias) = tree.star_import_alias(node) {
            star_import_origins.push(tree.source_key(alias));
        }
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
    star_import_origins.sort_unstable();
    (owners, star_import_origins)
}

/// Build the table of one canonical module tree.
///
/// Requires: `tree` is canonical and admitted for `target`. Ensures: one
/// [`ScopeTable`] per scope of the module, in `ScopeId` order; pure in
/// (`tree`, `target`).
#[cfg(test)]
pub fn module_table(tree: &Tree, target: TargetMinor) -> ModuleTable {
    module_table_with_scopes(
        tree,
        Arc::new(source_scopes(
            tree,
            target,
            tree.symbol_table().unwrap().clone(),
        )),
        None,
    )
}

pub(super) fn source_scopes(
    tree: &Tree,
    target: TargetMinor,
    symbols: Arc<crate::symtable::SymbolTable>,
) -> ScopeTree {
    ScopeTree::build(
        tree,
        symbols,
        lexical::module_annotation_execution(tree, target),
    )
}

pub(super) fn module_table_with_scopes(
    tree: &Tree,
    scopes: Arc<ScopeTree>,
    functions: Option<Arc<HashMap<NodeId, CallableDeclaration>>>,
) -> ModuleTable {
    // The table starts with the catalog symbols, so the implicit module slots
    // the loader, export and namespace queries read have their ids (`sym::`)
    // even when the tree never spells them.
    let mut builder = cfg::ModuleGraphs::new(tree, &scopes);
    let graphs = (0..scopes.scopes.len())
        .map(|index| {
            let scope = ScopeId(index as u32);
            let cfg = builder.build(scope);
            let ssa = if scope == ScopeId::MODULE {
                OnceLock::from(ssa::build(tree, &cfg))
            } else {
                OnceLock::new()
            };
            ScopeTable {
                cfg,
                ssa,
                declaration: OnceLock::new(),
            }
        })
        .collect::<Vec<_>>();
    let names = builder.into_names();
    let resolution = Resolution::build(tree, &scopes, &names, &graphs);
    let (owners, star_import_origins) = owners(tree, &scopes);
    ModuleTable {
        scopes,
        graphs,
        names,
        resolution,
        functions,
        owners,
        star_import_origins,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::closed_world::premise::ANY_CALLBACK_WITHOUT_STORES;
    use crate::closed_world::scan::{ModuleContext, ScanUnit, scan_unit};
    use crate::closed_world::tests::tree_of;
    use crate::closed_world::transfer::{CodeRebinding, ModuleEvaluation, UnitEntry, UnitPolicy};

    #[test]
    fn source_tables_transfer_between_workers_and_share_lazy_ssa() {
        let target = TargetMinor::from_minor(12).unwrap();
        let table = std::thread::spawn(move || {
            let tree = tree_of("def read(x):\n    return x\n", target.minor());
            module_table(&tree, target)
        })
        .join()
        .unwrap();
        assert!(table.graphs[1].ssa.get().is_none());
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| table.graphs[1].ssa());
            let local = table.graphs[1].ssa();
            assert!(std::ptr::eq(local, worker.join().unwrap()));
        });
    }

    #[test]
    fn owner_ssa_is_shared_and_only_materializes_when_queried() {
        let tree = tree_of(
            "def queried():\n    import leaf\ndef dormant():\n    import other\n",
            12,
        );
        let table = module_table(&tree, TargetMinor::from_minor(12).unwrap());
        let [initializer, queried, dormant] = table.graphs.as_slice() else {
            panic!("expected the initializer and two function scopes");
        };
        let clone = dormant.clone();
        assert!(initializer.ssa.get().is_some());
        assert!(queried.ssa.get().is_none());
        assert!(dormant.ssa.get().is_none());
        assert!(clone.ssa.get().is_none());
        let policy = UnitPolicy {
            callback: &ANY_CALLBACK_WITHOUT_STORES,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            entry: UnitEntry::MODULE,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Closed,
        };
        let context = ModuleContext {
            module_name: Some("entry"),
            is_package: false,
        };
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
        let initialization = scan_unit(
            &tree,
            &table,
            &mut evaluation,
            &context,
            ScanUnit::Module,
            None,
        )
        .unwrap();
        assert!(initialization.imports.is_empty());
        assert!(queried.ssa.get().is_none());
        assert!(dormant.ssa.get().is_none());
        let owner = table.scopes.scope(queried.cfg().scope).node;
        let scan = scan_unit(
            &tree,
            &table,
            &mut evaluation,
            &context,
            ScanUnit::Owner(owner),
            None,
        )
        .unwrap();
        assert_eq!(scan.imports, ["leaf"]);
        assert!(queried.ssa.get().is_some());
        assert!(dormant.ssa.get().is_none());

        let start = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            let initialize = || {
                start.wait();
                dormant.ssa()
            };
            let first = threads.spawn(initialize);
            let second = threads.spawn(initialize);
            let first = first.join().unwrap();
            let second = second.join().unwrap();
            assert!(std::ptr::eq(first, second));
        });
        assert!(clone.ssa.get().is_none());
        assert_eq!(clone.ssa().values, dormant.ssa().values);
        assert!(dormant.clone().ssa.get().is_some());
    }
}
