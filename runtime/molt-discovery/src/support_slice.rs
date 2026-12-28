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

fn module_body(tree: &Tree) -> &[NodeId] {
    match tree.node(Tree::ROOT) {
        Node::Module { body } => body,
        _ => &[],
    }
}

fn definition_name(tree: &Tree, statement: NodeId) -> Option<&str> {
    match tree.node(statement) {
        Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => Some(name),
        _ => None,
    }
}

/// The top-level names a support module binds: the names a slice root or
/// a cross-module read can select.
pub fn support_binding_names(tree: &Tree) -> BTreeSet<Box<str>> {
    support_bindings(tree).into_keys().collect()
}

/// `top_level_support_bindings`: each top-level name and the statement
/// that last binds it.
fn support_bindings(tree: &Tree) -> BTreeMap<Box<str>, NodeId> {
    let mut bindings = BTreeMap::new();
    for &statement in module_body(tree) {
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

/// The top-level statements `roots` reach, and every name their bodies load.
struct Reach {
    bindings: BTreeMap<Box<str>, NodeId>,
    reachable: BTreeSet<Box<str>>,
    loaded: BTreeSet<Box<str>>,
}

/// Returns the sorted roots no top-level statement binds.
fn reach(tree: &Tree, roots: &[Box<str>]) -> Result<Reach, Vec<Box<str>>> {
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
    let mut loaded = BTreeSet::new();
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
        loaded.append(&mut names);
    }
    Ok(Reach {
        bindings,
        reachable,
        loaded,
    })
}

/// One read of another module's top-level name: `(module, name)`.
pub type ImportRead = (Box<str>, Box<str>);

/// The top-level names a slice reads from other modules
/// (`_native_support_function_roots_by_module`): `(module, name)` for each
/// load in a reached statement of a name `from module import name` binds,
/// and for each `alias.name` where `import module as alias` binds `alias`.
/// `from . import child` binds a module. Relative imports resolve against
/// `package`; one that leaves it reads nothing.
pub fn support_import_reads(
    tree: &Tree,
    roots: &[Box<str>],
    package: Option<&str>,
) -> Result<BTreeSet<ImportRead>, Vec<Box<str>>> {
    let reach = reach(tree, roots)?;
    let mut names: BTreeMap<Box<str>, (Box<str>, Box<str>)> = BTreeMap::new();
    let mut modules: BTreeMap<Box<str>, Box<str>> = BTreeMap::new();
    for &statement in module_body(tree) {
        match tree.node(statement) {
            Node::Import { names: aliases, .. } => {
                for &alias in aliases {
                    if let Node::Alias { name, asname } = tree.node(alias) {
                        let module = match asname {
                            Some(_) => name.clone(),
                            None => name.split('.').next().unwrap_or(name).into(),
                        };
                        modules.insert(tree.import_binding(alias).into(), module);
                    }
                }
            }
            Node::ImportFrom {
                module,
                names: aliases,
                level,
                ..
            } => {
                let Some(source) = resolve_import_from(module.as_deref(), *level, package) else {
                    continue;
                };
                for &alias in aliases {
                    let Node::Alias { name, asname } = tree.node(alias) else {
                        continue;
                    };
                    if &**name == "*" {
                        continue;
                    }
                    let bound = asname.clone().unwrap_or_else(|| name.clone());
                    if module.is_none() {
                        modules.insert(bound, format!("{source}.{name}").into());
                    } else {
                        names.insert(bound, (source.clone(), name.clone()));
                    }
                }
            }
            _ => {}
        }
    }
    let mut reads: BTreeSet<(Box<str>, Box<str>)> = reach
        .loaded
        .iter()
        .filter_map(|name| names.get(name).cloned())
        .collect();
    let definitions: BTreeSet<NodeId> = reach
        .reachable
        .iter()
        .map(|name| reach.bindings[name])
        .collect();
    for definition in definitions {
        let mut pending: Vec<NodeId> = match tree.node(definition) {
            Node::FunctionDef { decorator_list, .. } | Node::ClassDef { decorator_list, .. } => {
                tree.children(definition)
                    .into_iter()
                    .filter(|child| !decorator_list.contains(child))
                    .collect()
            }
            _ => vec![definition],
        };
        while let Some(node) = pending.pop() {
            if let Node::Attribute { value, attr, .. } = tree.node(node)
                && let Node::Name { id, .. } = tree.node(*value)
                && let Some(module) = modules.get(id)
            {
                reads.insert((module.clone(), attr.clone()));
            }
            tree.node(node).for_each_child(|child| pending.push(child));
        }
    }
    Ok(reads)
}

/// The absolute module an `ImportFrom` names: `level` dots strip
/// `level - 1` trailing parts of `package`.
fn resolve_import_from(
    module: Option<&str>,
    level: u32,
    package: Option<&str>,
) -> Option<Box<str>> {
    if level == 0 {
        return module.map(Into::into);
    }
    let mut parts: Vec<&str> = package?.split('.').collect();
    for _ in 1..level {
        parts.pop()?;
    }
    if parts.is_empty() {
        return None;
    }
    let base = parts.join(".");
    Some(match module {
        Some(module) => format!("{base}.{module}").into(),
        None => base.into(),
    })
}

/// Prune a canonical tree to the slice its support `roots` reach
/// (`prune_native_support_module`).
///
/// Returns the sorted roots no top-level statement binds; the tree is then
/// left unchanged, and Python refuses the selection.
pub fn prune_support_slice(tree: &mut Tree, roots: &[Box<str>]) -> Result<(), Vec<Box<str>>> {
    let Reach {
        reachable,
        loaded: needed_imports,
        ..
    } = reach(tree, roots)?;
    let mut body = Vec::new();
    for &statement in module_body(tree) {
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
            *decorator_list = Box::default();
        }
    }
    tree.nodes[Tree::ROOT.index()] = Node::Module {
        body: body.into_boxed_slice(),
    };
    Ok(())
}
