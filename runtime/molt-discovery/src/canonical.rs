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
pub(crate) fn mangle_private_name(private: Option<&str>, name: &str) -> Option<Box<str>> {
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

    /// Split a node from its descendants for an exclusive traversal. Only
    /// child IDs are visited while the parent slot is vacant. Even arguments
    /// and definitions are edited through the loan, never reloaded by ID.
    fn with_node(&mut self, id: NodeId, edit: impl FnOnce(&mut Self, &mut Node)) {
        let mut node = std::mem::replace(&mut self.tree.nodes[id.index()], Node::Pass);
        edit(self, &mut node);
        self.tree.nodes[id.index()] = node;
    }

    fn resolve_definition(&mut self, id: NodeId, name: &mut Box<str>) {
        if let Some(mangled) = self.mangle(name) {
            let original = std::mem::replace(name, mangled);
            self.tree.definition_names.insert(id, original);
        }
    }

    fn visit_all(&mut self, ids: &[NodeId]) {
        for &id in ids {
            self.visit(id);
        }
    }

    fn parameter_bindings(&mut self, node: &Node) {
        let Node::Arguments {
            posonlyargs,
            args,
            vararg,
            kwonlyargs,
            kwarg,
            ..
        } = node
        else {
            return;
        };
        for &arg in posonlyargs
            .iter()
            .chain(args)
            .chain(kwonlyargs)
            .chain(vararg)
            .chain(kwarg)
        {
            self.visit(arg);
        }
    }

    fn defaults(&mut self, node: &Node) {
        let Node::Arguments {
            defaults,
            kw_defaults,
            ..
        } = node
        else {
            return;
        };
        self.visit_all(defaults);
        for &default in kw_defaults.iter().flatten() {
            self.visit(default);
        }
    }

    fn visit(&mut self, id: NodeId) {
        self.with_node(id, |this, node| this.visit_fields(id, node));
    }

    fn visit_fields(&mut self, id: NodeId, node: &mut Node) {
        match node {
            Node::ClassDef {
                name,
                bases,
                keywords,
                body,
                decorator_list,
                type_params,
            } => {
                // A nested class uses its original spelling as the private
                // prefix even when its binding in the outer class is mangled.
                let private = name.clone();
                self.resolve_definition(id, name);
                self.visit_all(decorator_list);
                let previous = if type_params.is_empty() {
                    self.visit_all(bases);
                    self.visit_all(keywords);
                    (self.private.replace(private), self.type_parameters.take())
                } else {
                    let parameters = type_params
                        .iter()
                        .filter_map(|&parameter| type_parameter_name(self.tree, parameter))
                        .collect();
                    let previous = (
                        self.private.replace(private),
                        self.type_parameters.replace(parameters),
                    );
                    self.visit_all(type_params);
                    self.visit_all(bases);
                    self.visit_all(keywords);
                    self.type_parameters = None;
                    previous
                };
                self.visit_all(body);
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
                self.resolve_definition(id, name);
                self.visit_all(decorator_list);
                self.with_node(*args, |this, arguments| {
                    this.defaults(arguments);
                    this.visit_all(type_params);
                    this.parameter_bindings(arguments);
                });
                if let Some(returns) = *returns {
                    self.visit(returns);
                }
                self.visit_all(body);
            }
            Node::Arguments { .. } => {
                self.parameter_bindings(node);
                self.defaults(node);
            }
            Node::Name { id, .. } => self.resolve(id),
            Node::Attribute { value, attr, .. } => {
                self.visit(*value);
                self.resolve(attr);
            }
            Node::Global { names } | Node::Nonlocal { names } => {
                for name in names {
                    self.resolve(name);
                }
            }
            Node::Import { names, .. } => {
                for &alias in names.iter() {
                    self.visit(alias);
                    if let Some(binding) = self.mangle(self.tree.import_binding(alias)) {
                        self.tree.import_bindings.insert(alias, binding);
                    }
                }
            }
            Node::ImportFrom { module, names, .. } => {
                if let Some(module) = module {
                    self.resolve(module);
                }
                self.visit_all(names);
            }
            Node::Alias { name, asname } => {
                self.resolve(name);
                if let Some(asname) = asname {
                    self.resolve(asname);
                }
            }
            Node::TypeAlias {
                name,
                type_params,
                value,
            } => {
                if let Node::Name { id: alias, .. } = self.tree.node(*name)
                    && self.mangle(alias).is_some()
                {
                    let alias = alias.clone();
                    self.tree.definition_names.insert(id, alias);
                }
                self.visit(*name);
                self.visit_all(type_params);
                self.visit(*value);
            }
            _ => {
                match node {
                    Node::Arg { arg: name, .. }
                    | Node::ExceptHandler {
                        name: Some(name), ..
                    }
                    | Node::MatchAs {
                        name: Some(name), ..
                    }
                    | Node::MatchStar { name: Some(name) }
                    | Node::MatchMapping {
                        rest: Some(name), ..
                    } => self.resolve(name),
                    Node::TypeVar { name, .. }
                    | Node::ParamSpec { name, .. }
                    | Node::TypeVarTuple { name, .. } => {
                        if let Some(parameters) = &mut self.type_parameters {
                            parameters.insert(name.clone());
                        }
                        self.resolve_definition(id, name);
                    }
                    _ => {}
                }
                node.for_each_child(|child| self.visit(child));
            }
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

/// `_FunctionAnnotatedAssignments`: the annotated assignments to rewrite.
fn function_annotated_assignments(tree: &Tree) -> Vec<NodeId> {
    // (node, inside a function, the function's declared names)
    let mut rewrites = Vec::new();
    let Ok(symbols) = tree.symbol_table() else {
        return rewrites;
    };
    let mut pending: Vec<(NodeId, Option<usize>)> = vec![(Tree::ROOT, None)];
    while let Some((node, scope)) = pending.pop() {
        let child_scope = match tree.node(node) {
            Node::FunctionDef { .. } => symbols.definitions.get(&node).copied(),
            Node::ClassDef { .. } => None,
            Node::AnnAssign {
                target,
                value: Some(_),
                ..
            } => {
                if let Some(scope) = scope {
                    let declarations = &symbols.entry(scope).declarations;
                    let kept = matches!(
                        tree.node(*target),
                        Node::Name { id, .. } if declarations.globals.contains(id) || declarations.nonlocals.contains(id)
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
        let start = pending.len();
        tree.node(node)
            .for_each_child(|child| pending.push((child, child_scope)));
        pending[start..].reverse();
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
                targets: Box::new([target]),
                value,
                annotation: Some(annotation),
            };
        }
    }
}

/// The import bindings that private-name resolution changed.
pub type ImportBindings = HashMap<NodeId, Box<str>>;
