//! Where each name occurrence of a module lives (`docs/design/rust_compiler_pipeline.md`,
//! "Names resolved once, and one class catalog", Structure item 2).
//!
//! The column is a projection of the module's control-flow graphs: each
//! read, write and delete event already carries the [`Var`] that
//! `cfg::occurrence` resolved through the `ScopeTree`. This module classifies
//! those vars once per node. Synthetic capture events can share a node with a source binding.

use crate::closed_world::cfg::{Event, Var};
use crate::closed_world::scope::{ScopeId, ScopeKind, ScopeTree, Storage};
use crate::closed_world::table::ScopeTable;
use crate::symbol::{LocalSymbol, LocalSymbols, Symbol};
use crate::tree::{Node, NodeId, Tree};

/// How one node of the tree resolves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// The node is not a name occurrence: no event of any graph names it.
    NotName,
    /// A name node that no code evaluates: an annotation stored as a
    /// string (`from __future__ import annotations`), a type comment, or
    /// the target of an annotation without a value. Missing owners on evaluated
    /// sites are separate internal faults.
    NotEvaluated,
    /// An explicit cell declaration without a defining scope.
    UnresolvedOwner(LocalSymbol),
    TypeParameterCell {
        entry: usize,
        name: LocalSymbol,
        class: Option<ScopeId>,
    },
    /// A fast local of `owner`, the scope whose code runs the node.
    Local { owner: ScopeId, name: LocalSymbol },
    /// A cell that `owner` defines; `owner` follows `nonlocal`.
    Cell { owner: ScopeId, name: LocalSymbol },
    /// The module's global namespace entry. A load that finds it unbound
    /// falls back to the builtins.
    Global(LocalSymbol),
    /// A class namespace entry. A load reads `class`'s namespace, then the
    /// module's globals, then the builtins; never an enclosing function's
    /// locals.
    ClassNamespace { class: ScopeId, name: LocalSymbol },
    /// A class body's load of a cell `owner` defines: `class`'s namespace
    /// first, then the cell (`LOAD_FROM_DICT_OR_DEREF`).
    ClassCell {
        class: ScopeId,
        owner: ScopeId,
        name: LocalSymbol,
    },
    /// A load of a catalog builtin spelling that may fall through to the
    /// `builtins` module.
    Builtin(BuiltinCandidate),
}

/// A load that finds the builtin unless a writer binds one of its slots:
/// the class namespace (when a class body reads it), the module's global,
/// and the `builtins` module's member. The closing traversal certifies it
/// from the final writer sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinCandidate {
    pub symbol: Symbol,
    /// The class whose namespace the load reads first.
    pub class: Option<ScopeId>,
}

impl BuiltinCandidate {
    /// The builtin identity the load finds when no writer binds a slot.
    pub fn identity(self) -> molt_python_identity::PythonIdentity {
        self.symbol
            .builtin()
            .expect("a candidate's symbol is a catalog builtin")
            .0
    }
}

/// The resolution column of one module, indexed by `NodeId`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    column: Vec<Resolved>,
    /// All direct bindings of slots writable by another lexical scope.
    /// An unaccounted store must keep the consumer open, even if that
    /// store does not contribute a positive origin to callable flow.
    globals: std::collections::HashMap<LocalSymbol, Vec<(ScopeId, super::cfg::WriteSource)>>,
}

impl Resolution {
    pub fn get(&self, node: NodeId) -> Resolved {
        self.column[node.index()]
    }

    pub(super) fn global_writes(
        &self,
        name: LocalSymbol,
    ) -> Option<&[(ScopeId, super::cfg::WriteSource)]> {
        self.globals.get(&name).map(Vec::as_slice)
    }

    /// Fill the column from the graphs of every scope of the module.
    pub(super) fn build(
        tree: &Tree,
        scopes: &ScopeTree,
        names: &LocalSymbols,
        graphs: &[ScopeTable],
    ) -> Self {
        let mut column = vec![Resolved::NotName; tree.len()];
        let mut globals: std::collections::HashMap<_, Vec<_>> = scopes
            .nested_scopes(ScopeId::MODULE)
            .iter()
            .flat_map(|scope| &scope.declarations.globals)
            .filter_map(|name| names.find(name))
            .map(|slot| (slot, Vec::new()))
            .collect();
        for (index, graph) in graphs.iter().enumerate() {
            let scope = ScopeId(index as u32);
            let class = class_first(scopes, scope);
            for event in graph.cfg().blocks.iter().flat_map(|block| &block.events) {
                if let Event::Write { var, source, .. } = *event
                    && var.storage == Storage::Global
                    && source.binds()
                    && let Some(writes) = globals.get_mut(&var.name)
                {
                    writes.push((scope, source));
                }
                let (var, node, load) = match *event {
                    // A synthetic read of a capture, a mapping key or the
                    // first parameter has no source load of its own. In
                    // particular, never let a capture override the class
                    // statement's own destination in this column.
                    Event::Read { var, node }
                        if matches!(tree.node(node), Node::Name { .. })
                            && scopes.defined_annotation(scope, node).is_none() =>
                    {
                        (var, node, true)
                    }
                    Event::Read { .. } => continue,
                    Event::Write { var, node, .. } | Event::Delete { var, node } => {
                        (var, node, false)
                    }
                    Event::Effect { .. } | Event::Define { .. } => continue,
                };
                // A class body's `global` declaration loads with
                // `LOAD_GLOBAL`, past the class namespace.
                let class = class.filter(|_| {
                    var.storage == Storage::ClassNamespace
                        || matches!(
                            scopes.symbols().resolve(node).lookup,
                            crate::symtable::Lookup::Class | crate::symtable::Lookup::ClassMapping
                        )
                });
                let slot = &mut column[node.index()];
                // An augmented target's
                // load comes first and names the builtin fallthrough.
                if *slot == Resolved::NotName {
                    *slot = resolve(var, scope, class, load);
                }
            }
        }
        for (slot, node) in column.iter_mut().zip(0u32..) {
            if *slot == Resolved::NotName && matches!(tree.node(NodeId(node)), Node::Name { .. }) {
                *slot = Resolved::NotEvaluated;
            }
        }
        Self { column, globals }
    }
}

/// The class whose namespace a load in `scope` reads first: a class body's
/// own, or the class an annotation scope in its body can see.
fn class_first(scopes: &ScopeTree, scope: ScopeId) -> Option<ScopeId> {
    let info = scopes.scope(scope);
    match info.kind {
        ScopeKind::Class => Some(scope),
        ScopeKind::Annotation => info
            .parent
            .filter(|&parent| scopes.scope(parent).kind == ScopeKind::Class),
        _ => None,
    }
}

fn resolve(var: Var, scope: ScopeId, class: Option<ScopeId>, load: bool) -> Resolved {
    let name = var.name;
    let falls_through = matches!(var.storage, Storage::Global | Storage::ClassNamespace);
    if let Some(symbol) = name
        .catalog()
        .filter(|symbol| load && falls_through && symbol.builtin().is_some())
    {
        return Resolved::Builtin(BuiltinCandidate { symbol, class });
    }
    match var.storage {
        Storage::TypeParameterCell(entry) => Resolved::TypeParameterCell { entry, name, class },
        Storage::UnresolvedOwner => Resolved::UnresolvedOwner(name),
        Storage::Fast => Resolved::Local { owner: scope, name },
        Storage::Cell(owner) => match class {
            Some(class) if load => Resolved::ClassCell { class, owner, name },
            _ => Resolved::Cell { owner, name },
        },
        Storage::ClassNamespace => Resolved::ClassNamespace { class: scope, name },
        Storage::Global => match class {
            Some(class) if load => Resolved::ClassNamespace { class, name },
            _ => Resolved::Global(name),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TargetMinor;
    use crate::closed_world::table::module_table;
    use crate::closed_world::tests::tree_of;
    use crate::tree::Ctx;

    /// The loads of `spelling`, in source order.
    fn loads(tree: &Tree, spelling: &str) -> Vec<NodeId> {
        let mut loads: Vec<NodeId> = tree
            .walk(Tree::ROOT)
            .into_iter()
            .filter(|&node| {
                matches!(tree.node(node), Node::Name { id, ctx: Ctx::Load } if &**id == spelling)
            })
            .collect();
        // Node ids are assigned in pre-order, which is source order.
        loads.sort_unstable();
        loads
    }

    #[test]
    fn loads_resolve_through_the_scope_that_reads_them() {
        let tree = tree_of(
            "def f(set, x):\n    return set(['a']), len(x)\n\
             class C:\n    global g\n    a = 1\n    b = a\n    c = g\n    d = len\n\
             def outer():\n    v = 1\n    class K:\n        w = v\n    return K\n",
            12,
        );
        let table = module_table(&tree, TargetMinor::from_minor(12).unwrap());
        let get = |spelling: &str| -> Vec<Resolved> {
            loads(&tree, spelling)
                .into_iter()
                .map(|node| table.resolution.get(node))
                .collect()
        };
        let symbol = |spelling: &str| table.names.find(spelling).unwrap();
        let scope = |kind: ScopeKind, nth: usize| {
            ScopeId(
                table
                    .scopes
                    .scopes
                    .iter()
                    .enumerate()
                    .filter(|(_, scope)| scope.kind == kind)
                    .nth(nth)
                    .unwrap()
                    .0 as u32,
            )
        };
        let (f, outer) = (scope(ScopeKind::Function, 0), scope(ScopeKind::Function, 1));
        let (c, k) = (scope(ScopeKind::Class, 0), scope(ScopeKind::Class, 1));
        // A parameter that spells a builtin is a local.
        assert_eq!(
            get("set"),
            [Resolved::Local {
                owner: f,
                name: symbol("set")
            }]
        );
        let len = table.names.find("len").unwrap();
        assert_eq!(
            get("len"),
            [
                Resolved::Builtin(BuiltinCandidate {
                    symbol: len.catalog().unwrap(),
                    class: None
                }),
                Resolved::Builtin(BuiltinCandidate {
                    symbol: len.catalog().unwrap(),
                    class: Some(c)
                }),
            ]
        );
        assert_eq!(
            get("a"),
            [Resolved::ClassNamespace {
                class: c,
                name: symbol("a")
            }]
        );
        // `global g` in a class body loads past the class namespace.
        assert_eq!(get("g"), [Resolved::Global(symbol("g"))]);
        assert_eq!(
            get("v"),
            [Resolved::ClassCell {
                class: k,
                owner: outer,
                name: symbol("v")
            }]
        );
    }
}
