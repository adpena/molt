//! The canonical form every analysis reads (`molt.python_canonical_ast`).
//!
//! Two rewrites run in place, in order:
//!
//! 1. Class-private names resolve (`resolve_python_private_names`, after
//!    CPython's `_Py_Mangle`): identifiers spelled `__x` inside a class body
//!    become `_Class__x`.
//! 2. In a function body, an annotated assignment with a value becomes the
//!    plain assignment (PEP 526: the annotation is neither evaluated nor
//!    stored there). The annotation stays on the node as a hint, off the
//!    tree. A name the function declares `global` or `nonlocal` keeps its
//!    node.
//!
//! Source positions do not change, so source keys of rewritten nodes name
//! the new class (`Assign`), as Python's `ast.copy_location` gives them.

use std::collections::{HashMap, HashSet};

use crate::tree::{Node, NodeId, Tree};

/// `mangle_private_name`.
fn mangle_private_name(private: Option<&str>, name: &str) -> Option<Box<str>> {
    let private = private?;
    if !name.starts_with("__") || name.ends_with("__") || name.contains('.') {
        return None;
    }
    let stripped = private.trim_start_matches('_');
    if stripped.is_empty() {
        return None;
    }
    Some(format!("_{stripped}{name}").into())
}

struct PrivateNames<'t> {
    tree: &'t mut Tree,
    private: Option<Box<str>>,
    type_parameters: Option<HashSet<Box<str>>>,
}

impl PrivateNames<'_> {
    /// `_PrivateNames.mangle`: the resolved spelling, if it changes.
    fn mangle(&self, name: &str) -> Option<Box<str>> {
        if let Some(parameters) = &self.type_parameters
            && !parameters.contains(name)
        {
            return None;
        }
        mangle_private_name(self.private.as_deref(), name)
    }

    /// `_PrivateNames.field` for one identifier slot.
    fn resolve(&self, name: &mut Box<str>) {
        if self.private.is_none() {
            return;
        }
        if let Some(mangled) = self.mangle(name) {
            *name = mangled;
        }
    }

    fn resolve_node(&mut self, id: NodeId, edit: impl FnOnce(&Self, &mut Node)) {
        let mut node = std::mem::replace(&mut self.tree.nodes[id.index()], Node::Pass);
        edit(self, &mut node);
        self.tree.nodes[id.index()] = node;
    }

    fn resolve_definition(&mut self, id: NodeId, name: &str) {
        let Some(mangled) = self.mangle(name) else {
            return;
        };
        let (Node::ClassDef { name, .. } | Node::FunctionDef { name, .. }) =
            &mut self.tree.nodes[id.index()]
        else {
            unreachable!("definition name belongs to a class or function");
        };
        let original = std::mem::replace(name, mangled);
        self.tree.definition_names.insert(id, original);
    }

    fn generic(&mut self, id: NodeId) {
        for child in self.tree.children(id) {
            self.visit(child);
        }
    }

    fn visit_all(&mut self, ids: &[NodeId]) {
        for &id in ids {
            self.visit(id);
        }
    }

    fn parameter_bindings(&mut self, arguments: NodeId) {
        let Node::Arguments {
            posonlyargs,
            args,
            vararg,
            kwonlyargs,
            kwarg,
            ..
        } = self.tree.node(arguments).clone()
        else {
            return;
        };
        let ordered = posonlyargs
            .iter()
            .chain(&args)
            .chain(&kwonlyargs)
            .chain(vararg.iter())
            .chain(kwarg.iter());
        for &arg in ordered {
            self.visit(arg);
        }
    }

    fn defaults(&mut self, arguments: NodeId) {
        let Node::Arguments {
            defaults,
            kw_defaults,
            ..
        } = self.tree.node(arguments).clone()
        else {
            return;
        };
        self.visit_all(&defaults);
        for default in kw_defaults.into_iter().flatten() {
            self.visit(default);
        }
    }

    fn type_parameter_bindings(&mut self, parameters: &[NodeId]) {
        self.visit_all(parameters);
    }

    fn visit(&mut self, id: NodeId) {
        match self.tree.node(id).clone() {
            Node::ClassDef {
                name,
                bases,
                keywords,
                body,
                decorator_list,
                type_params,
            } => {
                let private: Box<str> = name;
                self.resolve_definition(id, &private);
                self.visit_all(&decorator_list);
                let previous = (self.private.take(), self.type_parameters.take());
                self.private = previous.0.clone();
                self.type_parameters = previous.1.clone();
                if !type_params.is_empty() {
                    self.private = Some(private.clone());
                    self.type_parameters = Some(
                        type_params
                            .iter()
                            .filter_map(|&parameter| type_parameter_name(self.tree, parameter))
                            .collect(),
                    );
                    self.type_parameter_bindings(&type_params);
                }
                self.visit_all(&bases);
                self.visit_all(&keywords);
                self.private = Some(private);
                self.type_parameters = None;
                self.visit_all(&body);
                (self.private, self.type_parameters) = previous;
            }
            Node::FunctionDef {
                name,
                args,
                body,
                decorator_list,
                returns,
                type_params,
                ..
            } => {
                self.resolve_definition(id, &name);
                self.visit_all(&decorator_list);
                self.defaults(args);
                self.type_parameter_bindings(&type_params);
                self.parameter_bindings(args);
                if let Some(returns) = returns {
                    self.visit(returns);
                }
                self.visit_all(&body);
            }
            Node::Arguments { .. } => {
                self.parameter_bindings(id);
                self.defaults(id);
            }
            Node::Name { .. } => self.resolve_node(id, |this, node| {
                if let Node::Name { id, .. } = node {
                    this.resolve(id);
                }
            }),
            Node::Attribute { value, .. } => {
                self.visit(value);
                self.resolve_node(id, |this, node| {
                    if let Node::Attribute { attr, .. } = node {
                        this.resolve(attr);
                    }
                });
            }
            Node::Arg { .. } => {
                self.resolve_node(id, |this, node| {
                    if let Node::Arg { arg, .. } = node {
                        this.resolve(arg);
                    }
                });
                self.generic(id);
            }
            Node::Global { .. } | Node::Nonlocal { .. } => self.resolve_node(id, |this, node| {
                if let Node::Global { names } | Node::Nonlocal { names } = node {
                    for name in names {
                        this.resolve(name);
                    }
                }
            }),
            Node::ExceptHandler { .. }
            | Node::MatchAs { .. }
            | Node::MatchStar { .. }
            | Node::MatchMapping { .. } => {
                self.resolve_node(id, |this, node| match node {
                    Node::ExceptHandler {
                        name: Some(name), ..
                    }
                    | Node::MatchAs {
                        name: Some(name), ..
                    }
                    | Node::MatchStar { name: Some(name) }
                    | Node::MatchMapping {
                        rest: Some(name), ..
                    } => this.resolve(name),
                    _ => {}
                });
                self.generic(id);
            }
            Node::Import { names, .. } => {
                for alias in names {
                    let mut binding: Option<Box<str>> = None;
                    self.resolve_node(alias, |this, node| {
                        if let Node::Alias { name, asname } = node {
                            this.resolve(name);
                            if let Some(asname) = asname {
                                this.resolve(asname);
                            }
                            let plain: &str = match asname {
                                Some(asname) => asname,
                                None => name.split('.').next().unwrap_or(name),
                            };
                            binding = this.mangle(plain);
                        }
                    });
                    if let Some(binding) = binding {
                        self.tree.import_bindings.insert(alias, binding);
                    }
                }
            }
            Node::ImportFrom { names, .. } => {
                self.resolve_node(id, |this, node| {
                    if let Node::ImportFrom {
                        module: Some(module),
                        ..
                    } = node
                    {
                        this.resolve(module);
                    }
                });
                for alias in names {
                    self.resolve_node(alias, |this, node| {
                        if let Node::Alias { name, asname } = node {
                            this.resolve(name);
                            if let Some(asname) = asname {
                                this.resolve(asname);
                            }
                        }
                    });
                }
            }
            Node::TypeVar { name, .. }
            | Node::ParamSpec { name, .. }
            | Node::TypeVarTuple { name, .. } => {
                if let Some(parameters) = &mut self.type_parameters {
                    parameters.insert(name);
                }
                self.resolve_node(id, |this, node| {
                    if let Node::TypeVar { name, .. }
                    | Node::ParamSpec { name, .. }
                    | Node::TypeVarTuple { name, .. } = node
                    {
                        this.resolve(name);
                    }
                });
                self.generic(id);
            }
            Node::TypeAlias {
                name,
                type_params,
                value,
            } => {
                self.visit(name);
                self.type_parameter_bindings(&type_params);
                self.visit(value);
            }
            _ => self.generic(id),
        }
    }
}

fn type_parameter_name(tree: &Tree, parameter: NodeId) -> Option<Box<str>> {
    match tree.node(parameter) {
        Node::TypeVar { name, .. }
        | Node::ParamSpec { name, .. }
        | Node::TypeVarTuple { name, .. } => Some(name.clone()),
        _ => None,
    }
}

/// `_declared_global_or_nonlocal`: names a function body declares, nested
/// definitions and lambdas excluded.
fn declared_global_or_nonlocal(tree: &Tree, body: &[NodeId]) -> HashSet<Box<str>> {
    let mut names = HashSet::new();
    let mut stack: Vec<NodeId> = body.to_vec();
    while let Some(node) = stack.pop() {
        match tree.node(node) {
            Node::FunctionDef { .. } | Node::ClassDef { .. } | Node::Lambda { .. } => continue,
            Node::Global { names: declared } | Node::Nonlocal { names: declared } => {
                names.extend(declared.iter().cloned());
            }
            _ => {}
        }
        tree.node(node).for_each_child(|child| stack.push(child));
    }
    names
}

/// `_FunctionAnnotatedAssignments`: the annotated assignments to rewrite.
fn function_annotated_assignments(tree: &Tree) -> Vec<NodeId> {
    // (node, inside a function, the function's declared names)
    let mut rewrites = Vec::new();
    let mut declared: Vec<HashSet<Box<str>>> = Vec::new();
    let mut pending: Vec<(NodeId, Option<usize>)> = vec![(Tree::ROOT, None)];
    while let Some((node, scope)) = pending.pop() {
        let child_scope = match tree.node(node) {
            Node::FunctionDef { body, .. } => {
                declared.push(declared_global_or_nonlocal(tree, body));
                Some(declared.len() - 1)
            }
            Node::ClassDef { .. } => None,
            Node::AnnAssign {
                target,
                value: Some(_),
                ..
            } => {
                if let Some(scope) = scope {
                    let kept = matches!(
                        tree.node(*target),
                        Node::Name { id, .. } if declared[scope].contains(id)
                    );
                    if !kept {
                        rewrites.push(node);
                    }
                }
                // The transformer returns the new node without visiting it.
                continue;
            }
            _ => scope,
        };
        let mut children = tree.children(node);
        children.reverse();
        pending.extend(children.into_iter().map(|child| (child, child_scope)));
    }
    rewrites
}

/// Bring a module's tree to its canonical form in place.
pub fn canonicalize(tree: &mut Tree) {
    PrivateNames {
        tree,
        private: None,
        type_parameters: None,
    }
    .visit(Tree::ROOT);
    for node in function_annotated_assignments(tree) {
        if let Node::AnnAssign {
            target,
            annotation,
            value: Some(value),
            ..
        } = *tree.node(node)
        {
            tree.nodes[node.index()] = Node::Assign {
                targets: vec![target],
                value,
                annotation: Some(annotation),
            };
        }
    }
}

/// The import bindings that private-name resolution changed.
pub type ImportBindings = HashMap<NodeId, Box<str>>;
