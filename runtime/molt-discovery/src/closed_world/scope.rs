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

use crate::lexical::{self, AnnotationExecution, Declarations, RegionKind, Regions};
use crate::tree::{Ctx, Node, NodeId, Tree};

mod code_layout;
pub use code_layout::CodeNameLayout;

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
    /// A deferred annotation expression, with the lexical definer as parent.
    Annotation,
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
    /// target of a nested `nonlocal`), or the implicit `__class__` cell of the
    /// class a method reads it from.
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
    /// The exclusive end of this scope's depth-first subtree.
    subtree_end: usize,
}

/// Every scope of one module, with name resolution.
#[derive(Clone, Debug)]
pub struct ScopeTree {
    pub scopes: Vec<Scope>,
    /// Global slots that an explicit declaration may populate with a deferred
    /// import. Shared by the module and all scopes that read its namespace.
    pub(super) deferred_globals: BTreeSet<Box<str>>,
    by_node: HashMap<NodeId, ScopeId>,
    annotations: HashMap<NodeId, ScopeId>,
    pub annotation_execution: AnnotationExecution,
}

impl ScopeTree {
    /// Build the scope tree of a canonical module tree.
    ///
    /// Requires: `tree` is canonical and admitted. Ensures: one scope per
    /// definition node that opens a code block (`def`, `lambda`, `class`,
    /// comprehensions). Deferred annotation expression scopes contribute
    /// provenance without executing in their definer.
    pub fn build(tree: &Tree, annotation_execution: AnnotationExecution) -> Self {
        let module_body = match tree.node(Tree::ROOT) {
            Node::Module { body } => body.clone(),
            _ => Vec::new(),
        };
        let mut declarations = lexical::scope_declarations(
            tree,
            &module_body,
            std::iter::empty::<&Box<str>>(),
            annotation_execution,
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
                subtree_end: 1,
            }],
            deferred_globals: BTreeSet::new(),
            by_node: HashMap::from([(Tree::ROOT, ScopeId::MODULE)]),
            annotations: HashMap::new(),
            annotation_execution,
        };
        for statement in module_body {
            built.collect(tree, statement, ScopeId::MODULE);
        }
        built.finish_scope(ScopeId::MODULE);
        built.mark_cells(tree);
        built
    }

    /// The scope a definition node opens, if it opens one.
    pub fn scope_of(&self, node: NodeId) -> Option<ScopeId> {
        self.by_node.get(&node).copied()
    }

    pub(super) fn annotation_scope(&self, node: NodeId) -> Option<ScopeId> {
        self.annotations.get(&node).copied()
    }

    pub(super) fn defined_annotation(&self, parent: ScopeId, node: NodeId) -> Option<ScopeId> {
        self.annotation_scope(node)
            .filter(|&scope| self.scope(scope).parent == Some(parent))
    }

    /// Annotation code reads its owning class's live namespace. An ordinary
    /// function, lambda or generator starts a new lexical boundary.
    pub(super) fn annotation_class(&self, mut scope: ScopeId) -> Option<&Scope> {
        if self.scope(scope).kind != ScopeKind::Annotation {
            return None;
        }
        while self.scope(scope).kind == ScopeKind::Annotation {
            scope = self.scope(scope).parent?;
        }
        (self.scope(scope).kind == ScopeKind::Class).then(|| self.scope(scope))
    }

    pub(super) fn subtree(&self, id: ScopeId) -> std::ops::Range<usize> {
        id.index()..self.scope(id).subtree_end
    }

    /// Lexical descendants already indexed by the settled scope tree.
    pub fn nested_scopes(&self, id: ScopeId) -> &[Scope] {
        &self.scopes[id.index() + 1..self.scope(id).subtree_end]
    }

    fn finish_scope(&mut self, id: ScopeId) {
        self.scopes[id.index()].subtree_end = self.scopes.len();
    }

    fn collect_annotation(
        &mut self,
        tree: &Tree,
        node: NodeId,
        parent: ScopeId,
        parameters: &BTreeSet<Box<str>>,
    ) {
        let id = ScopeId(u32::try_from(self.scopes.len()).expect("fewer than 2**32 scopes"));
        self.scopes.push(Scope {
            node,
            kind: ScopeKind::Annotation,
            parent: Some(parent),
            regions: Some(Regions {
                enclosing: Vec::new(),
                annotations: Vec::new(),
                body: vec![node],
                kind: RegionKind::Annotation,
                parameters: Vec::new(),
                type_parameters: parameters.clone(),
            }),
            declarations: lexical::scope_declarations(tree, &[node], [], self.annotation_execution),
            cells: BTreeSet::new(),
            subtree_end: id.index() + 1,
        });
        self.annotations.insert(node, id);
        self.collect(tree, node, id);
        self.finish_scope(id);
    }

    pub fn scope(&self, id: ScopeId) -> &Scope {
        &self.scopes[id.index()]
    }

    fn collect(&mut self, tree: &Tree, node: NodeId, parent: ScopeId) {
        let kind = match tree.node(node) {
            Node::Import {
                names,
                is_lazy: true,
            }
            | Node::ImportFrom {
                names,
                is_lazy: true,
                ..
            } => {
                // The symbol table admits explicit lazy imports at module
                // scope only. An alias has no nested lexical regions.
                self.deferred_globals
                    .extend(names.iter().map(|&alias| tree.import_binding(alias).into()));
                return;
            }
            Node::FunctionDef { .. } | Node::Lambda { .. } => ScopeKind::Function,
            Node::ClassDef { .. } => ScopeKind::Class,
            Node::ListComp { .. }
            | Node::SetComp { .. }
            | Node::DictComp { .. }
            | Node::GeneratorExp { .. } => ScopeKind::Comprehension,
            Node::AnnAssign {
                target,
                annotation,
                value,
                simple,
            } if self.annotation_execution == AnnotationExecution::Deferred
                && matches!(
                    self.scope(parent).kind,
                    ScopeKind::Module | ScopeKind::Class
                ) =>
            {
                self.collect(tree, *target, parent);
                if let Some(value) = value {
                    self.collect(tree, *value, parent);
                }
                if *simple {
                    self.collect_annotation(tree, *annotation, parent, &BTreeSet::new());
                }
                return;
            }
            Node::TypeAlias { .. } => {
                let regions = lexical::regions(tree, node, self.annotation_execution);
                for &expr in &regions.annotations {
                    self.collect_annotation(tree, expr, parent, &regions.type_parameters);
                }
                return;
            }
            _ => {
                tree.node(node)
                    .for_each_child(|child| self.collect(tree, child, parent));
                return;
            }
        };
        let regions = lexical::regions(tree, node, self.annotation_execution);
        let declarations = lexical::definition_declarations(tree, node, self.annotation_execution);
        // The enclosing expressions run in the parent scope.
        for &expression in &regions.enclosing {
            self.collect(tree, expression, parent);
        }
        for &expression in &regions.annotations {
            self.collect_annotation(tree, expression, parent, &regions.type_parameters);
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
            subtree_end: id.index() + 1,
        });
        self.by_node.insert(node, id);
        for statement in body {
            self.collect(tree, statement, id);
        }
        self.finish_scope(id);
    }

    /// Whether `scope` binds `name` as its own local or namespace entry.
    pub fn binds(&self, scope: ScopeId, name: &str) -> bool {
        self.scope(scope).declarations.bound.contains(name)
    }

    /// The function scope (or module) that owns `name` for a read or write
    /// in `scope` that `scope` does not bind itself.
    fn enclosing_owner(&self, scope: ScopeId, name: &str) -> Option<ScopeId> {
        // A generic declaration introduces parameter cells between its
        // body and its definer. Never promote a same-spelled outer local.
        let mut child = self.scope(scope);
        while let Some(id) = child.parent {
            if child
                .regions
                .as_ref()
                .is_some_and(|r| r.type_parameters.contains(name))
            {
                return None;
            }
            let candidate = self.scope(id);
            if child.kind == ScopeKind::Annotation
                && candidate.kind == ScopeKind::Class
                && self.binds(id, name)
                && !candidate.declarations.nonlocals.contains(name)
            {
                // The evaluator consults the prepared mapping and globals.
                return None;
            }
            match candidate.kind {
                ScopeKind::Module => return None,
                ScopeKind::Class => {}
                ScopeKind::Function | ScopeKind::Comprehension | ScopeKind::Annotation => {
                    if candidate.declarations.globals.contains(name) {
                        return None;
                    }
                    if self.binds(id, name) || candidate.declarations.nonlocals.contains(name) {
                        return Some(self.cell_owner(id, name));
                    }
                }
            }
            child = candidate;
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

    /// The scope whose cell a free `name` in `scope` reads: the enclosing
    /// function that binds it, else, for `__class__`, the enclosing class's
    /// implicit cell (`symtable.c` `drop_class_free`).
    fn free_owner(&self, scope: ScopeId, name: &str) -> Option<ScopeId> {
        self.enclosing_owner(scope, name).or_else(|| {
            (name == "__class__")
                .then(|| self.enclosing_class(scope))
                .flatten()
        })
    }

    /// The storage of `name` as `scope`'s code reads or writes it.
    pub fn storage(&self, scope: ScopeId, name: &str) -> Storage {
        let current = self.scope(scope);
        match current.kind {
            ScopeKind::Module => Storage::Global,
            _ if current.declarations.globals.contains(name) => Storage::Global,
            _ if current.declarations.nonlocals.contains(name) => self
                .free_owner(scope, name)
                .map_or(Storage::Global, Storage::Cell),
            ScopeKind::Class if self.binds(scope, name) => Storage::ClassNamespace,
            ScopeKind::Function | ScopeKind::Comprehension if self.binds(scope, name) => {
                if current.cells.contains(name) {
                    Storage::Cell(scope)
                } else {
                    Storage::Fast
                }
            }
            // A function nested in a class reads an unbound `__class__` from
            // the class's implicit cell.
            ScopeKind::Function | ScopeKind::Comprehension | ScopeKind::Annotation
                if name == "__class__" =>
            {
                self.free_owner(scope, name)
                    .map_or(Storage::Global, Storage::Cell)
            }
            _ => self
                .enclosing_owner(scope, name)
                .map_or(Storage::Global, Storage::Cell),
        }
    }

    /// For an inline comprehension, the scopes whose storage its code reads
    /// directly: the inline comprehensions enclosing it and their host, the
    /// first enclosing scope that is not an inline comprehension. Empty for
    /// any other scope.
    pub(super) fn inline_chain(&self, tree: &Tree, scope: ScopeId) -> Vec<ScopeId> {
        // A deferred evaluator and its root expression can share a node.
        // Only the actual comprehension is inlined into that evaluator.
        let inline = |id: ScopeId| {
            let scope = self.scope(id);
            scope.kind == ScopeKind::Comprehension
                && matches!(
                    tree.node(scope.node),
                    Node::ListComp { .. } | Node::SetComp { .. } | Node::DictComp { .. }
                )
        };
        let mut chain = Vec::new();
        if !inline(scope) {
            return chain;
        }
        let mut current = self.scope(scope).parent;
        while let Some(id) = current {
            chain.push(id);
            if !inline(id) {
                break;
            }
            current = self.scope(id).parent;
        }
        chain
    }

    /// The nearest class enclosing `scope`, crossing function scopes: the
    /// owner of the implicit `__class__` cell its methods read.
    fn enclosing_class(&self, scope: ScopeId) -> Option<ScopeId> {
        let mut current = self.scope(scope).parent;
        while let Some(id) = current {
            match self.scope(id).kind {
                ScopeKind::Class => return Some(id),
                ScopeKind::Module => return None,
                _ => current = self.scope(id).parent,
            }
        }
        None
    }

    /// Mark every captured local: a name a nested scope reads or writes that
    /// resolves to an enclosing function's binding.
    fn mark_cells(&mut self, tree: &Tree) {
        let mut captured: Vec<(ScopeId, Box<str>)> = Vec::new();
        for index in 1..self.scopes.len() {
            let id = ScopeId(index as u32);
            // Inline comprehensions (PEP 709) isolate their targets but read
            // their host's storage directly: a read that resolves to the host
            // or to an inline comprehension between is no capture. A read that
            // resolves past the host captures from the host's enclosing
            // function, as CPython's merged symbol table does.
            let inline_chain = self.inline_chain(tree, id);
            for name in self.names_used(tree, id) {
                if self.binds(id, &name) && !self.scope(id).declarations.nonlocals.contains(&name) {
                    continue;
                }
                if self.scope(id).declarations.globals.contains(&name) {
                    continue;
                }
                if let Some(owner) = self.enclosing_owner(id, &name)
                    && !inline_chain.contains(&owner)
                {
                    captured.push((owner, name));
                }
            }
        }
        for (owner, name) in captured {
            // An inlined target contributes a cell slot to its host. A
            // same-named local already bound there must also use deref
            // storage on both sides of the comprehension.
            if self.scope(owner).kind == ScopeKind::Comprehension {
                for host in self.inline_chain(tree, owner) {
                    if self.storage(host, &name) == Storage::Fast {
                        self.scopes[host.index()].cells.insert(name.clone());
                    }
                }
            }
            self.scopes[owner.index()].cells.insert(name);
        }
    }

    /// The names a scope's own code reads or writes (not its nested scopes').
    pub fn names_used(&self, tree: &Tree, scope: ScopeId) -> BTreeSet<Box<str>> {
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
        if self.annotation_scope(node).is_some() && self.annotation_scope(node) != Some(scope) {
            return;
        }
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
                // `symtable.c`: a function-like scope that loads `super` uses
                // `__class__`, the cell zero-argument `super()` reads.
                if matches!(ctx, Ctx::Load)
                    && id.as_ref() == "super"
                    && self.scope(scope).kind != ScopeKind::Class
                    && self.scope(scope).kind != ScopeKind::Module
                {
                    out.insert("__class__".into());
                }
                out.insert(id.clone());
            }
            Node::TypeAlias { .. } => {}
            _ => tree
                .node(node)
                .for_each_child(|child| self.names_in(tree, child, scope, out)),
        }
    }
}
