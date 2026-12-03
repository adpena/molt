//! A module's namespace declarations: the names its code can spell, the
//! names its initialization binds, and its flat callable declarations.
//!
//! These are the facts discovery and integration read from a source alone
//! (formerly `python_source_module_names` in Python). They come from the
//! target minor's symbol table ([`crate::symtable`]) and the raw tree, before
//! canonicalization.

use std::collections::BTreeSet;

use crate::TargetMinor;
use crate::symtable::{self, DEF_IMPORT, DEF_LOCAL, Scope, SymbolTable};
use crate::tree::{Constant, Node, NodeId, SourceKey, Tree};

/// Module names the binding analysis and export check consult without a
/// spelling in the source: loader metadata, builtins and export controls.
pub const IMPLICIT_MODULE_NAMES: [&str; 18] = [
    "__name__",
    "__package__",
    "__spec__",
    "__path__",
    "__file__",
    "__cached__",
    "__loader__",
    "__doc__",
    "__builtins__",
    "__all__",
    "__annotations__",
    "__annotate__",
    "__conditional_annotations__",
    "__dict__",
    "__getattr__",
    "__dir__",
    "__class__",
    "__debug__",
];

/// The intrinsic id whose literal spelling admits isolate spawning.
const ISOLATE_SPAWN_INTRINSIC: &str = "molt_thread_spawn";

/// One module's namespace declarations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleNames {
    /// Every name the module's own code can reach in its namespace by
    /// spelling: module symbols, nested scopes' global symbols, identifiers
    /// in string literals, annotation names and [`IMPLICIT_MODULE_NAMES`].
    pub universe: BTreeSet<Box<str>>,
    /// Module symbols that are assigned, imported or define a namespace.
    pub initializer_bindings: BTreeSet<Box<str>>,
    /// A star import can write bindings absent from the lexical symbols.
    pub has_star_import: bool,
    /// A self-contained literal initializer reads no binding premise.
    pub literal_initializer: bool,
    /// The first line whose string literal names the isolate spawn intrinsic.
    pub isolate_spawn_line: Option<u32>,
    /// Undecorated top-level `def`s whose bodies only bind plainly.
    pub callable_candidates: Vec<(SourceKey, Box<str>)>,
    /// Deferred bodies whose spelling may admit a complete binding transfer.
    pub transfer_owners: Vec<SourceKey>,
}

/// Compute a module's declarations, or `None` when its symbol table refuses
/// it (CPython raises `SyntaxError` from `symtable.symtable`).
pub fn module_names(tree: &Tree, target: TargetMinor) -> Option<ModuleNames> {
    let table = symtable::build(tree, target).ok()?;
    Some(from_symbols(tree, &table))
}

pub(crate) fn from_symbols(tree: &Tree, table: &SymbolTable) -> ModuleNames {
    let mut universe: BTreeSet<Box<str>> = BTreeSet::new();
    universe.extend(table.entry(SymbolTable::TOP).names().map(Box::from));
    let mut pending: Vec<usize> = table.children(SymbolTable::TOP).to_vec();
    while let Some(child) = pending.pop() {
        let entry = table.entry(child);
        universe.extend(
            entry
                .names()
                .filter(|name| {
                    matches!(
                        entry.scope(name),
                        Some(Scope::GlobalImplicit | Scope::GlobalExplicit)
                    )
                })
                .map(Box::from),
        );
        pending.extend(table.children(child));
    }
    universe.extend(IMPLICIT_MODULE_NAMES.iter().map(|name| Box::from(*name)));
    let mut isolate_spawn_line: Option<u32> = None;
    let mut has_star_import = false;
    let mut transfer_owners = Vec::new();
    for node in tree.walk(Tree::ROOT) {
        if matches!(
            tree.node(node),
            Node::FunctionDef { .. } | Node::Lambda { .. } | Node::GeneratorExp { .. }
        ) && crate::closed_world::program::owner_transfer_kind(tree, node).is_some()
        {
            transfer_owners.push(tree.source_key(node));
        }
        match tree.node(node) {
            Node::ImportFrom { .. } => has_star_import |= tree.star_import_alias(node).is_some(),
            Node::Constant {
                value: Constant::Str(text),
            } => {
                identifiers(text, &mut universe);
                if &**text == ISOLATE_SPAWN_INTRINSIC {
                    let line = tree.line(node);
                    isolate_spawn_line =
                        Some(isolate_spawn_line.map_or(line, |seen| seen.min(line)));
                }
            }
            Node::Arg {
                annotation: Some(annotation),
                ..
            }
            | Node::AnnAssign { annotation, .. }
            | Node::FunctionDef {
                returns: Some(annotation),
                ..
            } => annotation_names(tree, *annotation, &mut universe),
            _ => {}
        }
    }
    let top = table.entry(SymbolTable::TOP);
    let namespaces: BTreeSet<&str> = table
        .children(SymbolTable::TOP)
        .iter()
        .map(|&child| table.entry(child).name())
        .collect();
    let initializer_bindings = top
        .names()
        .filter(|name| {
            table.module_flags(name) & (DEF_LOCAL | DEF_IMPORT) != 0 || namespaces.contains(name)
        })
        .map(Box::from)
        .collect();
    ModuleNames {
        transfer_owners,
        universe,
        initializer_bindings,
        has_star_import,
        literal_initializer: literal_initializer(tree),
        isolate_spawn_line,
        callable_candidates: flat_callable_declarations(tree),
    }
}

/// The first module-lowering family needs only the lexical layout and literal
/// evaluation. Every initializer in this family owns its complete source.
pub fn literal_initializer(tree: &Tree) -> bool {
    fn literal(tree: &Tree, node: NodeId) -> bool {
        match tree.node(node) {
            Node::Constant { .. } => true,
            Node::Tuple { elts, .. } => {
                // A recursively immutable tuple can live in the code object's
                // constant pool. This emitter constructs tuples per evaluation.
                // A contained mutable display rules out that shared constant.
                elts.iter().all(|&item| literal(tree, item))
                    && elts
                        .iter()
                        .any(|&item| !matches!(tree.node(item), Node::Constant { .. }))
            }
            Node::List { elts, .. } | Node::Set { elts } => {
                elts.iter().all(|&item| literal(tree, item))
            }
            Node::Dict { keys, values } => {
                keys.iter()
                    .all(|key| key.is_some_and(|id| literal(tree, id)))
                    && values.iter().all(|&id| literal(tree, id))
            }
            _ => false,
        }
    }
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        return false;
    };
    body.iter().all(|&statement| match tree.node(statement) {
        Node::Pass => true,
        Node::Expr { value } => matches!(tree.node(*value), Node::Constant { .. }),
        Node::Assign { targets, value, .. } => match targets.as_slice() {
            [target] => matches!(tree.node(*target), Node::Name { .. }) && literal(tree, *value),
            _ => false,
        },
        _ => false,
    })
}

/// `re.findall(r"[A-Za-z_][A-Za-z0-9_]*", text)`.
fn identifiers(text: &str, out: &mut BTreeSet<Box<str>>) {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
            let start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            out.insert(text[start..index].into());
        } else {
            index += 1;
        }
    }
}

fn annotation_names(tree: &Tree, annotation: NodeId, out: &mut BTreeSet<Box<str>>) {
    for node in tree.walk(annotation) {
        if let Node::Name { id, .. } = tree.node(node) {
            out.insert(id.clone());
        }
    }
}

/// `flat_callable_declarations`: an undecorated top-level `def` whose body
/// only passes, declares globals, returns a constant or name, evaluates a
/// constant, or assigns a constant or name to plain names.
pub fn flat_callable_declarations(tree: &Tree) -> Vec<(SourceKey, Box<str>)> {
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        return Vec::new();
    };
    let plain =
        |value: NodeId| matches!(tree.node(value), Node::Constant { .. } | Node::Name { .. });
    let mut declarations: Vec<(SourceKey, Box<str>)> = body
        .iter()
        .filter_map(|&stmt| match tree.node(stmt) {
            Node::FunctionDef {
                is_async: false,
                name,
                body,
                decorator_list,
                ..
            } if decorator_list.is_empty()
                && body.iter().all(|&statement| match tree.node(statement) {
                    Node::Pass | Node::Global { .. } => true,
                    Node::Return { value } => value.is_none_or(plain),
                    Node::Expr { value } => matches!(tree.node(*value), Node::Constant { .. }),
                    Node::Assign { targets, value, .. } => {
                        plain(*value)
                            && targets
                                .iter()
                                .all(|&target| matches!(tree.node(target), Node::Name { .. }))
                    }
                    _ => false,
                }) =>
            {
                Some((tree.source_key(stmt), name.clone()))
            }
            _ => None,
        })
        .collect();
    declarations.sort();
    declarations
}
