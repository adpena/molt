//! Native support slices (`molt.compiler_analysis.native_support_slice`):
//! the top-level statements a support module's binding roots reach.
//!
//! A slice keeps `from __future__` imports, the imports whose bound names
//! the reached definitions read, and the reached definitions themselves,
//! with decorators stripped from reached `def` and `class` statements.

use std::collections::{BTreeMap, BTreeSet};

use crate::tree::{Ctx, Node, NodeId, Tree};

/// `_assignment_bound_names`: names an assignment statement binds.
fn assignment_bound_names(tree: &Tree, statement: NodeId) -> BTreeSet<Box<str>> {
    fn add_target(tree: &Tree, target: NodeId, names: &mut BTreeSet<Box<str>>) {
        match tree.node(target) {
            Node::Name { id, .. } => {
                names.insert(id.clone());
            }
            Node::Tuple { elts, .. } | Node::List { elts, .. } => {
                for &element in elts {
                    add_target(tree, element, names);
                }
            }
            _ => {}
        }
    }
    let mut names = BTreeSet::new();
    match tree.node(statement) {
        Node::Assign { targets, .. } => {
            for &target in targets {
                add_target(tree, target, &mut names);
            }
        }
        Node::AnnAssign { target, .. } => add_target(tree, *target, &mut names),
        Node::TypeAlias { name, .. } => {
            if let Node::Name { id, .. } = tree.node(*name) {
                names.insert(id.clone());
            }
        }
        _ => {}
    }
    names
}

fn module_body(tree: &Tree) -> Vec<NodeId> {
    match tree.node(Tree::ROOT) {
        Node::Module { body } => body.clone(),
        _ => Vec::new(),
    }
}

fn definition_name(tree: &Tree, statement: NodeId) -> Option<&str> {
    match tree.node(statement) {
        Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => Some(name),
        _ => None,
    }
}

/// `top_level_support_bindings`: each top-level name and the statement
/// that last binds it.
fn support_bindings(tree: &Tree) -> BTreeMap<Box<str>, NodeId> {
    let mut bindings = BTreeMap::new();
    for statement in module_body(tree) {
        if let Some(name) = definition_name(tree, statement) {
            bindings.insert(name.into(), statement);
            continue;
        }
        for name in assignment_bound_names(tree, statement) {
            bindings.insert(name, statement);
        }
    }
    bindings
}

/// `used_names` over `_support_runtime_node`: name loads in a statement,
/// decorators of a `def` or `class` excluded.
fn used_names(tree: &Tree, statement: NodeId, out: &mut BTreeSet<Box<str>>) {
    let mut pending: Vec<NodeId> = match tree.node(statement) {
        Node::FunctionDef { decorator_list, .. } | Node::ClassDef { decorator_list, .. } => tree
            .children(statement)
            .into_iter()
            .filter(|child| !decorator_list.contains(child))
            .collect(),
        _ => vec![statement],
    };
    while let Some(node) = pending.pop() {
        if let Node::Name { id, ctx: Ctx::Load } = tree.node(node) {
            out.insert(id.clone());
        }
        tree.node(node).for_each_child(|child| pending.push(child));
    }
}

/// `import_bound_names`.
fn import_bound_names(tree: &Tree, statement: NodeId) -> BTreeSet<Box<str>> {
    match tree.node(statement) {
        Node::Import { names, .. } => names
            .iter()
            .filter(
                |&&alias| !matches!(tree.node(alias), Node::Alias { name, .. } if &**name == "*"),
            )
            .map(|&alias| tree.import_binding(alias).into())
            .collect(),
        Node::ImportFrom { names, .. } => names
            .iter()
            .filter_map(|&alias| match tree.node(alias) {
                Node::Alias { name, asname } if &**name != "*" => {
                    Some(asname.clone().unwrap_or_else(|| name.clone()))
                }
                _ => None,
            })
            .collect(),
        _ => BTreeSet::new(),
    }
}

/// Prune a canonical tree to the slice its support `roots` reach
/// (`prune_native_support_module`).
///
/// Returns the sorted roots no top-level statement binds; the tree is then
/// left unchanged, and Python refuses the selection.
pub fn prune_support_slice(tree: &mut Tree, roots: &[Box<str>]) -> Result<(), Vec<Box<str>>> {
    let bindings = support_bindings(tree);
    let root_set: BTreeSet<Box<str>> = roots
        .iter()
        .filter(|name| !name.is_empty())
        .cloned()
        .collect();
    let missing: Vec<Box<str>> = root_set
        .iter()
        .filter(|name| !bindings.contains_key(*name))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(missing);
    }
    let mut reachable = root_set.clone();
    let mut queue: Vec<Box<str>> = root_set.into_iter().collect();
    let mut needed_imports = BTreeSet::new();
    let mut visited = BTreeSet::new();
    while let Some(current) = queue.pop() {
        let definition = bindings[&current];
        if !visited.insert(definition) {
            continue;
        }
        let mut names = BTreeSet::new();
        used_names(tree, definition, &mut names);
        for reference in &names {
            if bindings.contains_key(reference) && reachable.insert(reference.clone()) {
                queue.push(reference.clone());
            }
        }
        needed_imports.append(&mut names);
    }
    let mut body = Vec::new();
    for statement in module_body(tree) {
        match tree.node(statement) {
            Node::ImportFrom {
                module: Some(module),
                ..
            } if &**module == "__future__" => body.push(statement),
            Node::Import { .. } | Node::ImportFrom { .. } => {
                if !import_bound_names(tree, statement).is_disjoint(&needed_imports) {
                    body.push(statement);
                }
            }
            Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => {
                if reachable.contains(name) {
                    body.push(statement);
                }
            }
            _ => {
                if !assignment_bound_names(tree, statement).is_disjoint(&reachable) {
                    body.push(statement);
                }
            }
        }
    }
    for &statement in &body {
        if let Node::FunctionDef { decorator_list, .. } | Node::ClassDef { decorator_list, .. } =
            &mut tree.nodes[statement.index()]
        {
            decorator_list.clear();
        }
    }
    tree.nodes[Tree::ROOT.index()] = Node::Module { body };
    Ok(())
}
