//! Code object names follow source evaluation order, including names in code
//! branches the compiler can later remove. `SymbolTable` owns storage.

use indexmap::{IndexMap, IndexSet};

use super::{ScopeId, ScopeKind, ScopeTree, Storage};
use crate::lexical::AnnotationExecution;
use crate::symtable::ClassCells;
use crate::{Node, NodeId, TargetMinor, Tree};

/// One emitted copy of the statements of a namespace. CPython emits a
/// `finally` suite again for each exit through it, so one statement can be
/// in several copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SuiteCopy(usize);

impl SuiteCopy {
    /// The statements that are outside every `finally` suite.
    pub const BODY: Self = Self(0);
}

/// The exit that one copy of a `finally` suite serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FinallyExit {
    /// The `break`, `continue` or `return` that leaves the statement.
    Transfer(NodeId),
    Normal,
    Exception,
}

/// One entry of a namespace's deferred `__annotate__` mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeferredAnnotation<'a> {
    pub name: &'a str,
    /// What the statement records when it runs. A module records every
    /// annotation, a class only those inside a compound statement.
    pub ordinal: Option<usize>,
}

/// The deferred annotations of one namespace. As in CPython's
/// `_PyCompile_AddDeferredAnnotation`, each emitted copy of a statement has
/// its own entry. The entries are in CPython's emission order, including the
/// annotations of branches that never run.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DeferredAnnotations<'a> {
    entries: IndexMap<(SuiteCopy, NodeId), DeferredAnnotation<'a>>,
    /// The copies that hold an annotation, by the copy and the `try`
    /// statement that they come from.
    copies: IndexMap<(SuiteCopy, NodeId, FinallyExit), SuiteCopy>,
}

impl<'a> DeferredAnnotations<'a> {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (NodeId, DeferredAnnotation<'a>)> + '_ {
        self.entries.iter().map(|(&(_, id), &entry)| (id, entry))
    }

    pub fn get(&self, copy: SuiteCopy, annotation: NodeId) -> Option<DeferredAnnotation<'a>> {
        self.entries.get(&(copy, annotation)).copied()
    }

    /// The copy of the `finally` suite of `owner` that serves `exit`. None
    /// means that no annotation is in it.
    pub fn copy(&self, from: SuiteCopy, owner: NodeId, exit: FinallyExit) -> Option<SuiteCopy> {
        self.copies.get(&(from, owner, exit)).copied()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct CodeNameLayout<'a> {
    pub frame: crate::symtable::FrameBindings,
    pub variables: Vec<&'a str>,
    pub names: Vec<&'a str>,
    pub captures: Vec<(crate::symtable::BindingId, Storage)>,
    pub freevars: Vec<&'a str>,
    pub cellvars: Vec<&'a str>,
    pub class_cells: ClassCells,
    pub setup_annotations: bool,
    pub shared_annotation_state: bool,
    pub deferred_annotations: DeferredAnnotations<'a>,
}

impl ScopeTree {
    pub(in crate::closed_world) fn code_name_layout<'a>(
        &'a self,
        tree: &'a Tree,
        owner: ScopeId,
        target: TargetMinor,
        class_cells: ClassCells,
        freevars: &'a [crate::symbol::LocalSymbol],
        cellvars: &'a [Box<str>],
    ) -> Option<CodeNameLayout<'a>> {
        let scope = self.scope(owner);
        let (namespace, body, parameters) = match (scope.kind, tree.node(scope.node)) {
            (ScopeKind::Module, Node::Module { body }) => (true, body.as_ref(), &[][..]),
            (ScopeKind::Comprehension, _) if !self.symbols.inline_comprehension(scope.node) => {
                (false, scope.regions.as_ref()?.body.as_slice(), &[][..])
            }
            (ScopeKind::Class | ScopeKind::Function, _) => {
                let regions = scope.regions.as_ref()?;
                (
                    scope.kind == ScopeKind::Class,
                    regions.body.as_slice(),
                    regions.parameters.as_slice(),
                )
            }
            _ => return None,
        };
        let mut layout = Layout {
            tree,
            scopes: self,
            unresolved: false,
            regions: Vec::new(),
            namespace,
            freevars,
            variables: parameters.iter().map(Box::as_ref).collect(),
            names: IndexSet::new(),
            namespace_annotations: false,
            recorded_annotations: 0,
            deferred_annotations: DeferredAnnotations::default(),
            copy: SuiteCopy::BODY,
        };
        if scope.kind == ScopeKind::Comprehension {
            layout.variables.insert(crate::symtable::OUTER_ITERATOR);
        }
        let class_scope = scope.kind == ScopeKind::Class;
        if class_scope {
            layout
                .names
                .extend(["__name__", "__module__", "__qualname__"]);
            if target.minor() >= 13 {
                layout.names.insert("__firstlineno__");
            }
            if matches!(tree.node(scope.node), Node::ClassDef { type_params, .. } if !type_params.is_empty())
            {
                layout.names.insert("__type_params__");
            }
        }
        if namespace
            && body
                .first()
                .is_some_and(|&first| tree.statement_docstring(first).is_some())
        {
            layout.names.insert("__doc__");
        }
        layout.visit_all(body);
        let shared_annotation_state =
            scope.kind == ScopeKind::Module && target.minor() >= 14 && layout.namespace_annotations;
        if shared_annotation_state {
            layout
                .names
                .shift_remove(crate::symtable::CONDITIONAL_ANNOTATIONS);
            layout
                .names
                .shift_insert(0, crate::symtable::CONDITIONAL_ANNOTATIONS);
        }
        if !layout.deferred_annotations.is_empty() {
            layout.names.insert(if class_scope {
                crate::symtable::CLASS_ANNOTATE
            } else {
                "__annotate__"
            });
        }
        if class_scope {
            if target.minor() >= 13 {
                layout.names.insert("__static_attributes__");
            }
            if class_cells.namespace {
                layout.names.insert("__classdictcell__");
            }
            if class_cells.class {
                layout.names.insert("__classcell__");
            }
        }
        let mut cells: Vec<_> = cellvars.iter().map(Box::as_ref).collect();
        if shared_annotation_state && !cells.contains(&crate::symtable::CONDITIONAL_ANNOTATIONS) {
            cells.push(crate::symtable::CONDITIONAL_ANNOTATIONS);
        }
        self.project_layout(
            layout,
            self.symbols.block_for(scope.node, false)?,
            cells,
            class_cells,
            shared_annotation_state,
        )
    }

    /// The code object of a definition's type parameters. It evaluates what
    /// CPython compiles beside them: the bases and keywords of a class, and
    /// the eager annotations of a function.
    pub(in crate::closed_world) fn type_parameter_layout<'a>(
        &'a self,
        tree: &'a Tree,
        owner: NodeId,
        freevars: &'a [crate::symbol::LocalSymbol],
        cellvars: &'a [Box<str>],
    ) -> Option<CodeNameLayout<'a>> {
        let block = self.symbols.type_parameter_block(owner)?;
        let mut layout = Layout {
            tree,
            scopes: self,
            unresolved: false,
            regions: Vec::new(),
            namespace: false,
            freevars,
            variables: self.symbols.type_parameter_locals(block).collect(),
            names: IndexSet::new(),
            namespace_annotations: false,
            recorded_annotations: 0,
            deferred_annotations: DeferredAnnotations::default(),
            copy: SuiteCopy::BODY,
        };
        match tree.node(owner) {
            Node::ClassDef {
                bases, keywords, ..
            } => {
                layout.variables.insert(crate::symtable::GENERIC_BASE);
                layout.visit_all(bases);
                layout.visit_all(keywords);
            }
            Node::FunctionDef { .. } if self.annotation_execution.is_eager() => {
                layout.visit_all(&crate::lexical::function_annotations(tree, owner));
            }
            _ => {}
        }
        let cells = cellvars.iter().map(Box::as_ref).collect();
        self.project_layout(layout, block, cells, ClassCells::default(), false)
    }

    /// CPython folds a fast local's cell into that local's slot and appends
    /// the remaining cells in name order.
    fn project_layout<'a>(
        &'a self,
        layout: Layout<'a>,
        block: usize,
        mut cells: Vec<&'a str>,
        class_cells: ClassCells,
        shared_annotation_state: bool,
    ) -> Option<CodeNameLayout<'a>> {
        cells.sort_by_key(|name| layout.variables.get_index_of(name).unwrap_or(usize::MAX));
        if layout.unresolved {
            return None;
        }
        Some(CodeNameLayout {
            frame: self.symbols.frame_bindings(
                block,
                layout.variables.iter().copied(),
                cells.iter().copied(),
            )?,
            variables: layout.variables.into_iter().collect(),
            names: layout.names.into_iter().collect(),
            class_cells,
            captures: self
                .symbols
                .capture_ids(block, layout.freevars)?
                .into_iter()
                .map(|(key, storage)| (key, self.project(storage)))
                .collect(),
            freevars: layout
                .freevars
                .iter()
                .map(|&id| self.symbols.writes.names.get(id))
                .collect(),
            cellvars: cells,
            setup_annotations: layout.namespace_annotations
                && self.annotation_execution != AnnotationExecution::Deferred,
            shared_annotation_state,
            deferred_annotations: layout.deferred_annotations,
        })
    }
}

enum Region<'a> {
    Loop,
    Finally { owner: NodeId, body: &'a [NodeId] },
}

struct Layout<'a> {
    regions: Vec<Region<'a>>,
    tree: &'a Tree,
    scopes: &'a ScopeTree,
    unresolved: bool,
    namespace: bool,
    freevars: &'a [crate::symbol::LocalSymbol],
    variables: IndexSet<&'a str>,
    names: IndexSet<&'a str>,
    namespace_annotations: bool,
    recorded_annotations: usize,
    deferred_annotations: DeferredAnnotations<'a>,
    copy: SuiteCopy,
}

impl<'a> Layout<'a> {
    fn binding(&mut self, site: NodeId, name: &'a str) {
        self.record_binding(name, self.scopes.resolve(site));
    }

    fn record_binding(&mut self, name: &'a str, storage: Storage) {
        if storage == Storage::UnresolvedOwner {
            self.unresolved = true;
            return;
        }
        // The load is a constant, so no namespace name reaches the code object.
        if crate::lexical::is_debug_constant(name) {
            return;
        }
        // The class frame can pass an outer cell to a method while the
        // class body uses a same-name namespace or global binding.
        let has_name_storage = matches!(storage, Storage::Global | Storage::ClassNamespace);
        let is_free = self
            .freevars
            .binary_search_by(|&free| self.scopes.symbols.writes.names.get(free).cmp(name))
            .is_ok();
        if is_free && !(self.namespace && has_name_storage) {
            return;
        }
        match storage {
            Storage::Fast => {
                self.variables.insert(name);
            }
            Storage::Global | Storage::ClassNamespace => {
                self.names.insert(name);
            }
            Storage::Cell(_) if self.namespace => {
                self.names.insert(name);
            }
            Storage::Cell(_) | Storage::TypeParameterCell(_) | Storage::UnresolvedOwner => {}
        }
    }

    fn visit_all(&mut self, nodes: &[NodeId]) {
        for &node in nodes {
            self.visit(node);
        }
    }

    // CPython codegen_unwind_fblock_stack emits cleanup on the first
    // transfer through a finally, which can allocate its slots before
    // later statements in the try. Only that first emission adds names.
    fn unwind(&mut self, site: NodeId, through_loops: bool) {
        for index in (0..self.regions.len()).rev() {
            match self.regions[index] {
                Region::Loop if !through_loops => break,
                Region::Finally { owner, body } if !body.is_empty() => {
                    let mut pending = self.regions.split_off(index);
                    if !self.finally_copy(owner, FinallyExit::Transfer(site), body) {
                        pending[0] = Region::Finally { owner, body: &[] };
                    }
                    self.regions.extend(pending);
                }
                Region::Loop | Region::Finally { .. } => {}
            }
        }
    }

    /// Visit one emitted copy of a `finally` suite. The result tells whether
    /// the copy holds an annotation. If it does not, no later copy adds
    /// anything to the layout.
    fn finally_copy(&mut self, owner: NodeId, exit: FinallyExit, body: &'a [NodeId]) -> bool {
        let entries = self.deferred_annotations.entries.len();
        let copies = self.deferred_annotations.copies.len();
        let copy = SuiteCopy(copies + 1);
        self.deferred_annotations
            .copies
            .insert((self.copy, owner, exit), copy);
        let from = std::mem::replace(&mut self.copy, copy);
        self.visit_all(body);
        self.copy = from;
        let annotated = self.deferred_annotations.entries.len() > entries;
        if !annotated {
            self.deferred_annotations.copies.truncate(copies);
        }
        annotated
    }

    fn visit_loop(&mut self, body: &[NodeId], orelse: &[NodeId]) {
        self.regions.push(Region::Loop);
        self.visit_all(body);
        self.regions.pop();
        self.visit_all(orelse);
    }

    fn visit(&mut self, id: NodeId) {
        let tree = self.tree;
        let scopes = self.scopes;
        match tree.node(id) {
            Node::Name { id: name, .. } => {
                // Inline targets already own their save slots. A nested
                // code object can capture one without making it a local.
                if scopes.symbols().inline_owner(id).is_none() {
                    self.record_binding(name, scopes.resolve(id));
                }
            }
            Node::Attribute { value, attr, .. } => {
                self.visit(*value);
                self.names.insert(attr);
            }
            Node::Assign { targets, value, .. } => {
                self.visit(*value);
                self.visit_all(targets);
            }
            Node::NamedExpr { target, value } => {
                self.visit(*value);
                self.visit(*target);
            }
            Node::AnnAssign {
                target,
                annotation,
                value,
                simple,
            } => {
                if let Some(value) = value {
                    self.visit(*value);
                    self.visit(*target);
                } else {
                    match tree.node(*target) {
                        Node::Attribute { value, .. } => self.visit(*value),
                        Node::Subscript { value, slice, .. } => {
                            self.visit(*value);
                            self.visit(*slice);
                        }
                        _ => {}
                    }
                }
                if self.namespace {
                    self.namespace_annotations = true;
                    if scopes.annotation_execution.is_eager() {
                        self.visit(*annotation);
                    }
                    if *simple && let Node::Name { id: name, .. } = tree.node(*target) {
                        if scopes.annotation_execution == AnnotationExecution::Deferred {
                            let recorded = scopes.symbols.writes.records_annotation(*annotation);
                            let ordinal = recorded.then_some(self.recorded_annotations);
                            self.recorded_annotations += usize::from(recorded);
                            self.deferred_annotations.entries.insert(
                                (self.copy, *annotation),
                                DeferredAnnotation { name, ordinal },
                            );
                        } else {
                            self.names.insert("__annotations__");
                        }
                    }
                }
            }
            Node::Dict { keys, values } => {
                for (key, value) in keys.iter().zip(values) {
                    if let Some(key) = key {
                        self.visit(*key);
                    }
                    self.visit(*value);
                }
            }
            Node::For {
                iter,
                target,
                body,
                orelse,
                ..
            } => {
                self.visit(*iter);
                self.visit(*target);
                self.visit_loop(body, orelse);
            }
            Node::While { test, body, orelse } => {
                self.visit(*test);
                self.visit_loop(body, orelse);
            }
            Node::Return { value } => {
                if let Some(value) = value {
                    self.visit(*value);
                }
                self.unwind(id, true);
            }
            Node::Continue | Node::Break => self.unwind(id, false),
            Node::Try {
                is_star,
                body,
                handlers,
                orelse,
                finalbody,
            } => {
                self.regions.push(Region::Finally {
                    owner: id,
                    body: finalbody,
                });
                self.visit_all(body);
                // codegen_try_except emits the `else` suite before the
                // handlers, codegen_try_star_except after them.
                let rest = if *is_star {
                    [handlers, orelse]
                } else {
                    [orelse, handlers]
                };
                for statements in rest {
                    self.visit_all(statements);
                }
                if let Some(Region::Finally { owner, body }) = self.regions.pop()
                    && self.finally_copy(owner, FinallyExit::Normal, body)
                {
                    self.finally_copy(owner, FinallyExit::Exception, body);
                }
            }
            Node::ExceptHandler { type_, name, body } => {
                if let Some(type_) = type_ {
                    self.visit(*type_);
                }
                if let Some(name) = name {
                    self.binding(id, name);
                }
                self.visit_all(body);
            }
            Node::ListComp { .. } | Node::SetComp { .. } | Node::DictComp { .. } => {
                let Some(regions) = scopes
                    .scope_of(id)
                    .and_then(|id| scopes.scope(id).regions.as_ref())
                else {
                    return;
                };
                self.visit_all(&regions.enclosing);
                if scopes.symbols().inline_comprehension(id) {
                    self.variables.extend(scopes.symbols().inline_locals(id));
                    self.visit_all(&regions.body);
                }
            }
            Node::FunctionDef { .. }
            | Node::ClassDef { .. }
            | Node::Lambda { .. }
            | Node::GeneratorExp { .. } => {
                if let Some(regions) = scopes
                    .scope_of(id)
                    .and_then(|id| scopes.scope(id).regions.as_ref())
                {
                    self.visit_all(&regions.enclosing);
                }
                if let Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } = tree.node(id)
                {
                    self.binding(id, name);
                }
            }
            Node::TypeAlias { name, .. } => self.visit(*name),
            Node::MatchAs { pattern, name } => {
                if let Some(pattern) = pattern {
                    self.visit(*pattern);
                }
                if let Some(name) = name {
                    self.binding(id, name);
                }
            }
            Node::MatchStar { name } => {
                if let Some(name) = name {
                    self.binding(id, name);
                }
            }
            Node::MatchMapping {
                keys,
                patterns,
                rest,
            } => {
                self.visit_all(keys);
                self.visit_all(patterns);
                if let Some(rest) = rest {
                    self.binding(id, rest);
                }
            }
            Node::Import { names, .. } => {
                for &alias in names {
                    if let Node::Alias { name, asname } = tree.node(alias) {
                        self.names.insert(name);
                        if asname.is_some() {
                            self.names.extend(name.split('.').skip(1));
                        }
                        self.binding(alias, tree.import_binding(alias));
                    }
                }
            }
            Node::ImportFrom { module, names, .. } => {
                self.names.insert(module.as_deref().unwrap_or(""));
                for &alias in names {
                    if let Node::Alias { name, .. } = tree.node(alias)
                        && name.as_ref() != "*"
                    {
                        self.names.insert(name);
                        self.binding(alias, tree.import_binding(alias));
                    }
                }
            }
            other => other.for_each_child(|child| self.visit(child)),
        }
    }
}
