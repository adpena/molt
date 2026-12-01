//! The scope tree of one module and where each name of each scope lives.
//!
//! Part 1 of the closed-world core (`rsolve.core.design.md` 5.2) needs, for
//! every name a scope reads or writes, its storage: a fast local (an SSA
//! variable no callback can rebind), a class-namespace entry, a module global,
//! or a cell owned by an enclosing function. Python's rules
//! (`Python/symtable.c` `analyze_name`, the language reference's "Resolution
//! of names"):
//!
//! - a module body's names are module globals;
//! - a function's bound names are its locals, unless declared `global` or
//!   `nonlocal`; a local that a nested scope reads or writes is a cell;
//! - a name a function reads without binding resolves to the nearest
//!   enclosing function that binds it (class bodies are skipped), else to the
//!   module's globals and then the builtins;
//! - a class body's bound names are class-namespace entries; a class body
//!   reads a name it does not bind from the nearest enclosing function that
//!   binds it, else from the globals;
//! - a comprehension's targets are its own locals; its walrus targets bind in
//!   the nearest enclosing function (or the module).
//!
//! The binding facts come from the lexical plan (`lexical.rs`), the port of
//! the Python authority `python_lexical_scope.py`, so both sides agree on
//! which names a scope binds.

use std::collections::{BTreeSet, HashMap};

use crate::lexical::{self, Declarations, RegionKind, Regions};
use crate::tree::{Ctx, Node, NodeId, Tree};

/// A dense index of one scope in a [`ScopeTree`]; the module is 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopeId(pub u32);

impl ScopeId {
    pub const MODULE: Self = ScopeId(0);

    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// What kind of code block a scope is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    Module,
    /// A `def` or `lambda`.
    Function,
    Class,
    /// A list, set or dict comprehension or a generator expression.
    Comprehension,
}

/// Where a name read or written in a scope lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Storage {
    /// A function or comprehension local that no nested scope captures.
    Fast,
    /// A class body's namespace entry. A read that may find it unbound falls
    /// back to the globals and builtins (`LOAD_NAME`).
    ClassNamespace,
    /// The module's global namespace. A read that may find it unbound falls
    /// back to the builtins.
    Global,
    /// A cell owned by this function scope (its own captured local, or the
    /// target of a nested `nonlocal`).
    Cell(ScopeId),
}

/// One scope: its defining node and the names it binds.
#[derive(Clone, Debug)]
pub struct Scope {
    pub node: NodeId,
    pub kind: ScopeKind,
    pub parent: Option<ScopeId>,
    pub regions: Option<Regions>,
    pub declarations: Declarations,
    /// Bound locals of this function scope that a nested scope captures.
    pub cells: BTreeSet<Box<str>>,
}

/// Every scope of one module, with name resolution.
#[derive(Clone, Debug)]
pub struct ScopeTree {
    pub scopes: Vec<Scope>,
    by_node: HashMap<NodeId, ScopeId>,
    pub eager_annotations: bool,
    pub future_annotations: bool,
}

impl ScopeTree {
    /// Build the scope tree of a canonical module tree.
    ///
    /// Requires: `tree` is canonical and admitted. Ensures: one scope per
    /// definition node that opens a code block (`def`, `lambda`, `class`,
    /// comprehensions); type aliases and annotation scopes open none, since
    /// their bodies run lazily and no discovery fact reads them at definition
    /// time.
    pub fn build(tree: &Tree, eager_annotations: bool, future_annotations: bool) -> Self {
        let module_body = match tree.node(Tree::ROOT) {
            Node::Module { body } => body.clone(),
            _ => Vec::new(),
        };
        let mut declarations = lexical::scope_declarations(
            tree,
            &module_body,
            std::iter::empty::<&Box<str>>(),
            eager_annotations && !future_annotations,
        );
        // A module's `global` statements name module globals already.
        declarations.globals.clear();
        let mut built = ScopeTree {
            scopes: vec![Scope {
                node: Tree::ROOT,
                kind: ScopeKind::Module,
                parent: None,
                regions: None,
                declarations,
                cells: BTreeSet::new(),
            }],
            by_node: HashMap::from([(Tree::ROOT, ScopeId::MODULE)]),
            eager_annotations,
            future_annotations,
        };
        for statement in module_body {
            built.collect(tree, statement, ScopeId::MODULE);
        }
        built.mark_cells(tree);
        built
    }

    /// The scope a definition node opens, if it opens one.
    pub fn scope_of(&self, node: NodeId) -> Option<ScopeId> {
        self.by_node.get(&node).copied()
    }

    pub fn scope(&self, id: ScopeId) -> &Scope {
        &self.scopes[id.index()]
    }

    fn collect(&mut self, tree: &Tree, node: NodeId, parent: ScopeId) {
        let kind = match tree.node(node) {
            Node::FunctionDef { .. } | Node::Lambda { .. } => Some(ScopeKind::Function),
            Node::ClassDef { .. } => Some(ScopeKind::Class),
            Node::ListComp { .. }
            | Node::SetComp { .. }
            | Node::DictComp { .. }
            | Node::GeneratorExp { .. } => Some(ScopeKind::Comprehension),
            Node::TypeAlias { .. } => None,
            _ => {
                tree.node(node)
                    .for_each_child(|child| self.collect(tree, child, parent));
                return;
            }
        };
        let Some(kind) = kind else {
            return;
        };
        let regions = lexical::regions(tree, node, self.eager_annotations, self.future_annotations);
        let declarations = lexical::definition_declarations(
            tree,
            node,
            self.eager_annotations,
            self.future_annotations,
        );
        // The enclosing expressions run in the parent scope.
        for &expression in &regions.enclosing {
            self.collect(tree, expression, parent);
        }
        let id = ScopeId(u32::try_from(self.scopes.len()).expect("fewer than 2**32 scopes"));
        let body = regions.body.clone();
        debug_assert!(matches!(
            (kind, regions.kind),
            (ScopeKind::Function, RegionKind::Function)
                | (ScopeKind::Class, RegionKind::Class)
                | (ScopeKind::Comprehension, RegionKind::Comprehension)
        ));
        self.scopes.push(Scope {
            node,
            kind,
            parent: Some(parent),
            regions: Some(regions),
            declarations,
            cells: BTreeSet::new(),
        });
        self.by_node.insert(node, id);
        for statement in body {
            self.collect(tree, statement, id);
        }
    }

    /// Whether `scope` binds `name` as its own local or namespace entry.
    fn binds(&self, scope: ScopeId, name: &str) -> bool {
        self.scope(scope).declarations.bound.contains(name)
    }

    /// The function scope (or module) that owns `name` for a read or write
    /// in `scope` that `scope` does not bind itself.
    fn enclosing_owner(&self, scope: ScopeId, name: &str) -> Option<ScopeId> {
        let mut current = self.scope(scope).parent;
        while let Some(id) = current {
            let candidate = self.scope(id);
            match candidate.kind {
                ScopeKind::Module => return None,
                ScopeKind::Class => {}
                ScopeKind::Function | ScopeKind::Comprehension => {
                    if candidate.declarations.globals.contains(name) {
                        return None;
                    }
                    if self.binds(id, name) || candidate.declarations.nonlocals.contains(name) {
                        return Some(self.cell_owner(id, name));
                    }
                }
            }
            current = candidate.parent;
        }
        None
    }

    /// The scope whose cell a `nonlocal name` in `scope` (or a binding that
    /// `scope` makes on behalf of a nested `nonlocal`) refers to.
    fn cell_owner(&self, scope: ScopeId, name: &str) -> ScopeId {
        if self.scope(scope).declarations.nonlocals.contains(name) {
            self.enclosing_owner(scope, name).unwrap_or(scope)
        } else {
            scope
        }
    }

    /// The storage of `name` as `scope`'s code reads or writes it.
    pub fn storage(&self, scope: ScopeId, name: &str) -> Storage {
        let current = self.scope(scope);
        match current.kind {
            ScopeKind::Module => Storage::Global,
            _ if current.declarations.globals.contains(name) => Storage::Global,
            _ if current.declarations.nonlocals.contains(name) => self
                .enclosing_owner(scope, name)
                .map_or(Storage::Global, Storage::Cell),
            ScopeKind::Class if self.binds(scope, name) => Storage::ClassNamespace,
            ScopeKind::Function | ScopeKind::Comprehension if self.binds(scope, name) => {
                if current.cells.contains(name) {
                    Storage::Cell(scope)
                } else {
                    Storage::Fast
                }
            }
            _ => self
                .enclosing_owner(scope, name)
                .map_or(Storage::Global, Storage::Cell),
        }
    }

    /// Mark every captured local: a name a nested scope reads or writes that
    /// resolves to an enclosing function's binding.
    fn mark_cells(&mut self, tree: &Tree) {
        let mut captured: Vec<(ScopeId, Box<str>)> = Vec::new();
        for index in 1..self.scopes.len() {
            let id = ScopeId(index as u32);
            // Inline comprehensions isolate their targets but read the
            // enclosing storage directly. Actual nested closures in their
            // bodies have their own scopes and still mark captures below.
            if matches!(
                tree.node(self.scope(id).node),
                Node::ListComp { .. } | Node::SetComp { .. } | Node::DictComp { .. }
            ) {
                continue;
            }
            for name in self.names_used(tree, id) {
                if self.binds(id, &name) && !self.scope(id).declarations.nonlocals.contains(&name) {
                    continue;
                }
                if self.scope(id).declarations.globals.contains(&name) {
                    continue;
                }
                if let Some(owner) = self.enclosing_owner(id, &name) {
                    captured.push((owner, name));
                }
            }
        }
        for (owner, name) in captured {
            self.scopes[owner.index()].cells.insert(name);
        }
    }

    /// The names a scope's own code reads or writes (not its nested scopes').
    fn names_used(&self, tree: &Tree, scope: ScopeId) -> BTreeSet<Box<str>> {
        let mut names = BTreeSet::new();
        let current = self.scope(scope);
        if let Some(regions) = &current.regions {
            for &node in &regions.body {
                self.names_in(tree, node, scope, &mut names);
            }
        }
        names.extend(current.declarations.nonlocals.iter().cloned());
        names
    }

    fn names_in(&self, tree: &Tree, node: NodeId, scope: ScopeId, out: &mut BTreeSet<Box<str>>) {
        if let Some(nested) = self.scope_of(node)
            && nested != scope
        {
            // Only the nested scope's enclosing expressions run here.
            if let Some(regions) = &self.scope(nested).regions {
                for &expression in &regions.enclosing {
                    self.names_in(tree, expression, scope, out);
                }
            }
            return;
        }
        match tree.node(node) {
            Node::Name { id, ctx } => {
                let _: &Ctx = ctx;
                out.insert(id.clone());
            }
            Node::TypeAlias { .. } => {}
            _ => tree
                .node(node)
                .for_each_child(|child| self.names_in(tree, child, scope, out)),
        }
    }
}
