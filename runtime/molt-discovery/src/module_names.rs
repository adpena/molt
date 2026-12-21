//! A module's namespace declarations: the names its code can spell, the
//! names its initialization binds, and its flat callable declarations.
//!
//! These are the facts discovery and integration read from a source alone
//! (formerly `python_source_module_names` in Python). They come from the
//! target minor's symbol table ([`crate::symtable`]) and the raw tree, before
//! canonicalization.

use std::collections::{BTreeMap, BTreeSet};

use crate::TargetMinor;
use crate::closed_world::scan::FunctionKind;
use crate::symtable::{self, DEF_IMPORT, DEF_LOCAL, Scope, SymbolTable};
use crate::tree::{Constant, Node, NodeId, SourceKey, Tree};

mod publications;
pub use publications::ModulePublications;

/// The loader entry that selects a frame's builtin namespace, for spelled
/// inputs. A module table names it `sym::DUNDER_BUILTINS`.
pub const MODULE_BUILTINS: &str =
    crate::symbol::sym::SPELLINGS[crate::symbol::sym::DUNDER_BUILTINS.index()];

/// The intrinsic id whose literal spelling admits isolate spawning.
const ISOLATE_SPAWN_INTRINSIC: &str = "molt_thread_spawn";

/// One module's namespace declarations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleNames {
    /// Every name the module's own code can reach in its namespace by
    /// spelling: module symbols, nested scopes' global symbols, identifiers
    /// in string literals, annotation names and the implicit module slots (`sym::IMPLICIT_MODULE`).
    pub universe: BTreeSet<Box<str>>,
    /// Module symbols that are assigned, imported or define a namespace.
    pub initializer_bindings: BTreeSet<Box<str>>,
    /// A star import can write bindings absent from the lexical symbols.
    pub has_star_import: bool,
    pub initializer: InitializerShape,
    /// The first line whose string literal names the isolate spawn intrinsic.
    pub isolate_spawn_line: Option<u32>,
    /// Top-level definitions used to bind calls from another module.
    pub functions: Vec<ModuleFunction>,
    /// Undecorated top-level `def`s whose bodies only bind plainly.
    pub callable_candidates: Vec<(SourceKey, Box<str>)>,
    /// A mixed source may need executable bodies or constant identities.
    pub needs_body_publication: bool,
    /// Deferred bodies whose spelling may admit a complete binding transfer.
    pub transfer_owners: Vec<SourceKey>,
    /// Every `from M import n` at any scope, except star imports: the read
    /// relation a provider's private names need from their importers.
    pub imported_names: BTreeSet<ImportedName>,
}

/// One name a `from` import reads, before relative resolution.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ImportedName {
    pub level: u32,
    pub module: Box<str>,
    pub name: Box<str>,
}

/// A lexical eligibility test, before lowering verifies the complete module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitializerShape {
    /// No imports, deferred writers, callable declarations or reads.
    Literal,
    /// Imports, declarations and expression evaluation need ordered emission.
    Ordered,
    Unsupported,
}

/// The compact projection of a source declaration needed by external callers.
/// Default values are owned by the function and evaluated at its definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleFunction {
    pub name: Box<str>,
    pub kind: FunctionKind,
    pub positional_only: u32,
    pub parameter_count: u32,
    pub keyword_only: u32,
    pub variadic: bool,
    pub decorated: bool,
    pub unambiguous_symbol: bool,
}

pub(crate) fn module_functions(
    tree: &Tree,
    table: &SymbolTable,
    selected: Option<&BTreeSet<NodeId>>,
) -> Vec<ModuleFunction> {
    let mut multiplicities: BTreeMap<&str, usize> = BTreeMap::new();
    let mut direct = BTreeMap::new();
    for (definition, kind) in table.module_functions() {
        if selected.is_some_and(|selected| !selected.contains(&definition)) {
            continue;
        }
        let Node::FunctionDef {
            name,
            args,
            decorator_list,
            ..
        } = tree.node(definition)
        else {
            unreachable!("function symtable entries retain their definition");
        };
        *multiplicities.entry(name).or_default() += 1;
        if tree.parent(definition) != Some(Tree::ROOT) {
            continue;
        }
        let Node::Arguments {
            posonlyargs,
            args,
            vararg,
            kwonlyargs,
            kwarg,
            ..
        } = tree.node(*args)
        else {
            unreachable!("function definition owns its arguments");
        };
        direct.insert(
            name.as_ref(),
            ModuleFunction {
                name: name.clone(),
                kind,
                positional_only: posonlyargs.len() as u32,
                parameter_count: (posonlyargs.len() + args.len() + kwonlyargs.len()) as u32,
                keyword_only: kwonlyargs.len() as u32,
                variadic: vararg.is_some() || kwarg.is_some(),
                decorated: !decorator_list.is_empty(),
                unambiguous_symbol: false,
            },
        );
    }
    let mut poll_aliases = BTreeSet::new();
    for &name in multiplicities.keys() {
        if let Some(base) = name.strip_suffix("_poll")
            && multiplicities.contains_key(base)
        {
            poll_aliases.extend([name, base]);
        }
    }
    for (&name, function) in &mut direct {
        function.unambiguous_symbol = multiplicities[name] == 1 && !poll_aliases.contains(name);
    }
    direct.into_values().collect()
}

/// Compute a module's declarations, or `None` when its symbol table refuses
/// it (CPython raises `SyntaxError` from `symtable.symtable`).
pub fn module_names(tree: &Tree, target: TargetMinor) -> Option<ModuleNames> {
    let table = symtable::build(tree, target).ok()?;
    Some(from_symbols(tree, &table, initializer_shape(tree)))
}

pub(crate) fn from_symbols(
    tree: &Tree,
    table: &SymbolTable,
    initializer: InitializerShape,
) -> ModuleNames {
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
    universe.extend(
        crate::symbol::sym::IMPLICIT_MODULE
            .iter()
            .filter_map(|symbol| symbol.catalog_spelling())
            .map(Box::from),
    );
    let mut isolate_spawn_line: Option<u32> = None;
    let mut has_star_import = false;
    let mut needs_body_publication = false;
    let mut transfer_owners = Vec::new();
    let mut imported_names = BTreeSet::new();
    for node in tree.walk(Tree::ROOT) {
        let callable = matches!(
            tree.node(node),
            Node::FunctionDef { .. } | Node::Lambda { .. }
        );
        needs_body_publication |= callable
            || matches!(
                tree.node(node),
                Node::ImportFrom { .. }
                    | Node::Tuple {
                        ctx: crate::Ctx::Load,
                        ..
                    }
            );
        if (callable || matches!(tree.node(node), Node::GeneratorExp { .. }))
            && crate::closed_world::program::owner_transfer_kind(tree, node).is_some()
        {
            transfer_owners.push(tree.source_key(node));
        }
        match tree.node(node) {
            Node::ImportFrom {
                module,
                names,
                level,
                ..
            } => {
                let star = tree.star_import_alias(node);
                has_star_import |= star.is_some();
                for &alias in names {
                    if let Node::Alias { name, .. } = tree.node(alias)
                        && Some(alias) != star
                    {
                        imported_names.insert(ImportedName {
                            level: *level,
                            module: module.as_deref().unwrap_or("").into(),
                            name: name.clone(),
                        });
                    }
                }
            }
            Node::Constant {
                value: Constant::Str(text),
            } => {
                identifiers(text.as_surrogatepass_bytes(), &mut universe);
                if text == ISOLATE_SPAWN_INTRINSIC {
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
        needs_body_publication,
        transfer_owners,
        imported_names,
        universe,
        initializer_bindings,
        has_star_import,
        initializer,
        isolate_spawn_line,
        functions: module_functions(tree, table, None),
        callable_candidates: flat_callable_declarations(tree),
    }
}

/// Classify the source once. Only the literal result can skip import and
/// deferred writer premises. Ordered candidates still require full lowering.
pub fn initializer_shape(tree: &Tree) -> InitializerShape {
    fn literal(tree: &Tree, node: NodeId) -> bool {
        match tree.node(node) {
            Node::Constant { .. } => true,
            Node::Tuple { elts, .. } | Node::List { elts, .. } | Node::Set { elts } => {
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
        return InitializerShape::Unsupported;
    };
    let mut shape = InitializerShape::Literal;
    for &statement in body {
        match tree.node(statement) {
            Node::Pass => (),
            Node::Expr { value } if matches!(tree.node(*value), Node::Constant { .. }) => (),
            Node::Assign { targets, value, .. }
                if targets
                    .iter()
                    .all(|target| matches!(tree.node(*target), Node::Name { .. })) =>
            {
                if targets.len() != 1 || !literal(tree, *value) {
                    shape = InitializerShape::Ordered;
                }
            }
            Node::ImportFrom { names, .. }
                if names.iter().any(|&alias| matches!(tree.node(alias), Node::Alias { name, .. } if name.as_ref() == "*")) =>
            {
                return InitializerShape::Unsupported;
            }
            Node::AnnAssign { target, simple: true, .. }
                if tree.future_annotations() && matches!(tree.node(*target), Node::Name { .. }) =>
            {
                shape = InitializerShape::Ordered;
            }
            Node::Expr { .. }
            | Node::If { .. }
            | Node::Global { .. }
            | Node::Import { is_lazy: false, .. }
            | Node::ImportFrom { is_lazy: false, .. }
            | Node::FunctionDef { .. }
            | Node::ClassDef { .. } => shape = InitializerShape::Ordered,
            _ => return InitializerShape::Unsupported,
        }
    }
    shape
}

/// `re.findall(r"[A-Za-z_][A-Za-z0-9_]*", text)`.
fn identifiers(bytes: &[u8], out: &mut BTreeSet<Box<str>>) {
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
            let start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            out.insert(
                std::str::from_utf8(&bytes[start..index])
                    .expect("ASCII identifier")
                    .into(),
            );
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::closed_world::program::ProgramSyntax;

    #[test]
    fn callable_publications_exclude_shadowed_imports_and_definitions() {
        let source = concat!(
            "import library as café, alternate, overwritten, library.child\n",
            "def good(name): return café.load(name)\n",
            "def replaced(name): return alternate.load(name)\n",
            "def removed(): pass\n",
            "def writer():\n",
            "    global removed\n",
            "    return unrelated.load('ignore')\n",
            "if condition:\n",
            "    alternate = overwritten\n",
            "    def replaced(name): return name\n",
            "del overwritten\n",
            "import too_late\n",
            "def __getattr__(name): return name\n",
            "class Scope:\n",
            "    def call(self): return café.__load('input')\n",
        );
        for target in TargetMinor::ALL {
            let syntax = ProgramSyntax::parse(source, target).unwrap();
            let names = syntax.declarations().unwrap();
            let syntax = syntax.into_canonical();
            let facts = ModulePublications::collect(syntax.tree(), names.has_star_import);
            assert_eq!(
                facts.leading_imports,
                BTreeMap::from([("café".into(), "library".into())])
            );
            assert_eq!(
                facts.functions.keys().map(Box::as_ref).collect::<Vec<_>>(),
                ["__getattr__", "good", "writer"]
            );
            assert!(facts.module_getattr);
            let [
                (site, (binding, member)),
                (_, (private_binding, private_member)),
            ] = facts.qualified_calls.iter().collect::<Vec<_>>()[..]
            else {
                panic!("expected one qualified call: {:?}", facts.qualified_calls);
            };
            assert_eq!((site.line, site.col, site.end_col), (2, 23, 39));
            assert_eq!((binding.as_ref(), member.as_ref()), ("café", "load"));
            assert_eq!(
                (private_binding.as_ref(), private_member.as_ref()),
                ("café", "_Scope__load")
            );
        }
    }

    #[test]
    fn external_declarations_reuse_the_lexical_owner_and_exclude_default_values() {
        let source = concat!(
            "@decorate\n",
            "def generator(a, /, b=1, *, marker=[]):\n",
            "    def hidden():\n",
            "        return marker\n",
            "    yield a\n",
            "def ordinary():\n",
            "    def nested():\n",
            "        yield 1\n",
            "    return nested\n",
            "if active:\n",
            "    def generator(a):\n",
            "        return a\n",
            "def sibling(): pass\n",
            "def sibling_poll(): pass\n",
            "async def active_task(*items, **options): pass\n",
        );
        for minor in [12, 13, 14, 15] {
            let syntax =
                ProgramSyntax::parse(source, TargetMinor::from_minor(minor).unwrap()).unwrap();
            let names = syntax.declarations().unwrap();
            let functions: BTreeMap<_, _> = names
                .functions
                .iter()
                .map(|function| (function.name.as_ref(), function))
                .collect();
            assert_eq!(functions.len(), 5);
            let generator = functions["generator"];
            assert_eq!(generator.kind, FunctionKind::Generator);
            assert_eq!(generator.parameter_count, 3);
            assert_eq!(generator.positional_only, 1);
            assert_eq!(generator.keyword_only, 1);
            assert!(generator.decorated);
            assert!(!generator.unambiguous_symbol);
            assert_eq!(functions["ordinary"].kind, FunctionKind::Sync);
            assert!(functions["ordinary"].unambiguous_symbol);
            assert!(!functions["sibling"].unambiguous_symbol);
            assert!(!functions["sibling_poll"].unambiguous_symbol);
            assert_eq!(functions["active_task"].kind, FunctionKind::Async);
            assert!(functions["active_task"].variadic);
        }
    }
    #[test]
    fn support_selection_reuses_kind_and_only_publishes_retained_symbols() {
        let source = concat!(
            "@decorate\n",
            "def keep(value, /, *, marker=[]):\n",
            "    yield value\n",
            "def keep_poll(): pass\n",
            "def discard(): pass\n",
        );
        for target in TargetMinor::ALL {
            let syntax = ProgramSyntax::parse(source, target).unwrap();
            let complete = syntax.declarations().unwrap().functions;
            let original = complete
                .iter()
                .find(|function| &*function.name == "keep")
                .unwrap();
            assert!(original.decorated);
            assert!(!original.unambiguous_symbol);
            let mut syntax = syntax.into_canonical();
            let selected = syntax.select_support(&["keep".into()]).unwrap().unwrap();
            assert_eq!(selected.len(), 1);
            let function = &selected[0];
            assert_eq!(&*function.name, "keep");
            assert_eq!(function.kind, FunctionKind::Generator);
            assert_eq!(function.positional_only, 1);
            assert_eq!(function.keyword_only, 1);
            assert!(!function.decorated);
            assert!(function.unambiguous_symbol);
        }
    }
}
