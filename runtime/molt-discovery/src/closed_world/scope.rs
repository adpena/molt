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
//! The symbol table owns declarations, storage and captures. The lexical
//! plan only partitions executable regions and maps them to those entries.

use std::collections::{BTreeSet, HashMap};

use crate::lexical::{self, AnnotationExecution, Declarations, RegionKind, Regions};
use crate::tree::{Node, NodeId, Tree};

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

use crate::symtable::SymbolTable;
pub type Storage = crate::symtable::Storage<ScopeId>;

/// One scope: its defining node and the names it binds.
#[derive(Clone, Debug)]
pub struct Scope {
    pub node: NodeId,
    pub kind: ScopeKind,
    pub parent: Option<ScopeId>,
    pub regions: Option<Regions>,
    pub declarations: std::sync::Arc<Declarations>,
    /// Bound locals of this function scope that a nested scope captures.
    pub cells: BTreeSet<Box<str>>,
    /// The exclusive end of this scope's depth-first subtree.
    subtree_end: usize,
}

/// Every scope of one module, with name resolution.
#[derive(Clone, Debug)]
pub struct ScopeTree {
    symbols: std::sync::Arc<SymbolTable>,
    owners: HashMap<usize, ScopeId>,
    pub scopes: Vec<Scope>,
    /// Global slots that an explicit declaration may populate with a deferred
    /// import. Shared by the module and all scopes that read its namespace.
    pub(super) deferred_globals: BTreeSet<Box<str>>,
    /// Only these class definitions need an incoming package environment.
    pub(super) package_captures: BTreeSet<NodeId>,
    /// Global slots that can be written by the eager body, including nested
    /// classes. A declaration in a deferred function belongs to its activation.
    pub(super) class_globals: HashMap<NodeId, BTreeSet<Box<str>>>,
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
    pub(crate) fn build(
        tree: &Tree,
        symbols: std::sync::Arc<SymbolTable>,
        annotation_execution: AnnotationExecution,
    ) -> Self {
        let module_body: &[NodeId] = match tree.node(Tree::ROOT) {
            Node::Module { body } => body,
            _ => &[],
        };
        let declarations = symbols.entry(SymbolTable::TOP).declarations.clone();
        let mut built = ScopeTree {
            symbols,
            owners: HashMap::new(),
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
            package_captures: BTreeSet::new(),
            class_globals: HashMap::new(),
            by_node: HashMap::from([(Tree::ROOT, ScopeId::MODULE)]),
            annotations: HashMap::new(),
            annotation_execution,
        };
        for &statement in module_body {
            built.collect(tree, statement, ScopeId::MODULE);
        }
        built.finish_scope(ScopeId::MODULE);
        for (idx, scope) in built.scopes.iter_mut().enumerate() {
            if let Some(entry) = built
                .symbols
                .block_for(scope.node, scope.kind == ScopeKind::Annotation)
            {
                built.owners.insert(entry, ScopeId(idx as u32));
                scope.cells = built.symbols.cells(entry);
            }
        }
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
            declarations: self
                .symbols
                .block_for(node, true)
                .map(|id| self.symbols.entry(id).declarations.clone())
                .unwrap_or_default(),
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
        if let Node::Global { names } = tree.node(node) {
            let mut enclosing = parent;
            while self.scope(enclosing).kind == ScopeKind::Class {
                let definition = self.scope(enclosing).node;
                self.class_globals
                    .entry(definition)
                    .or_default()
                    .extend(names.iter().cloned());
                enclosing = self.scope(enclosing).parent.expect("a class has a definer");
            }
        }
        if super::cfg::reads_import_metadata(tree, node) {
            let mut enclosing = self.inline_chain(parent).last().unwrap_or(parent);
            while self.scope(enclosing).kind == ScopeKind::Class {
                if !self.package_captures.insert(self.scope(enclosing).node) {
                    break;
                }
                enclosing = self.scope(enclosing).parent.expect("a class has a definer");
            }
        }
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
        let mut regions = lexical::regions(tree, node, self.annotation_execution);
        if kind == ScopeKind::Comprehension {
            regions.parameters = self.symbols.comprehension_targets(node);
        }
        let Some(index) = self.symbols.block_for(node, false) else {
            // Leave just this definition out of by_node. Its owner will
            // refuse the layout, while siblings retain their own scopes.
            return;
        };
        let declarations = self.symbols.entry(index).declarations.clone();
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

    pub fn symbols(&self) -> &SymbolTable {
        &self.symbols
    }

    /// An evaluator without executable source regions has no graph index.
    pub fn execution_scope(&self, entry: usize) -> Option<ScopeId> {
        self.owners.get(&entry).copied()
    }

    pub(super) fn uses(
        &self,
        scope: ScopeId,
    ) -> impl Iterator<Item = (crate::symtable::LexicalName, Storage)> {
        let block = self.scope(scope);
        self.symbols
            .block_for(block.node, block.kind == ScopeKind::Annotation)
            .into_iter()
            .flat_map(|id| self.symbols.uses(id))
            .map(|(name, storage)| (name, self.project(storage)))
    }

    pub fn resolve(&self, node: NodeId) -> Storage {
        self.project(self.symbols.resolve(node).storage)
    }

    /// The name of the global that this read or write uses, if it uses one.
    pub(super) fn global(&self, node: NodeId) -> Option<crate::symtable::LexicalName> {
        let (name, access) = self.symbols.occurrence(node);
        name.filter(|_| self.project(access.storage) == Storage::Global)
    }

    pub(super) fn project(&self, binding: crate::symtable::Storage<usize>) -> Storage {
        use crate::symtable::Storage as Place;
        match binding {
            Place::Cell(owner) => self
                .execution_scope(owner)
                .map_or(Storage::UnresolvedOwner, Storage::Cell),
            Place::Fast => Storage::Fast,
            Place::TypeParameterCell(owner) => Storage::TypeParameterCell(owner),
            Place::Global => Storage::Global,
            Place::ClassNamespace => Storage::ClassNamespace,
            Place::UnresolvedOwner => Storage::UnresolvedOwner,
        }
    }

    /// For an inline comprehension, the scopes whose storage its code reads
    /// directly: the inline comprehensions enclosing it and their host, the
    /// first enclosing scope that is not an inline comprehension. Empty for
    /// any other scope.
    pub(super) fn inline_chain(&self, scope: ScopeId) -> impl Iterator<Item = ScopeId> + '_ {
        // A deferred evaluator and its root expression can share a node.
        // Only the actual comprehension is inlined into that evaluator.
        std::iter::successors(Some(scope), |&id| {
            let scope = self.scope(id);
            if scope.kind == ScopeKind::Comprehension
                && self.symbols.inline_comprehension(scope.node)
            {
                scope.parent
            } else {
                None
            }
        })
        .skip(1)
    }
}
