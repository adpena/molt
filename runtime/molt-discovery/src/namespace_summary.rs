//! Which code can rebind a module's globals outside its own statements
//! (HF-226): the raw namespace-write summary of one source (HF-938 Q1).
//!
//! Spec 0216 admits scoped mutation of a module namespace and excludes
//! unrestricted `exec`/`eval`, monkeypatching and reflection. A module's
//! globals then change only through its own statements (including deferred
//! code that declares a name `global` and own-namespace item writes with
//! literal keys), through named writes from other modules, and through the
//! import system. This module is the one authority for that syntax. It is
//! conservative by spelling: it never narrows on a construct it cannot see.
//! Design: `docs/design/verified_namespace_premises.md`.
//!
//! The summary reads the canonical tree ([`crate::canonical`]) and depends
//! on the module's package only to resolve relative imports.

use std::collections::{BTreeSet, HashMap, HashSet};

use ruff_python_ast::{CmpOp, Operator, UnaryOp};

use crate::TargetMinor;
use crate::catalog_generated::{
    BUILTIN_OBSERVES_ARGUMENTS_IDENTITIES, BUILTIN_TYPE_TEST_IDENTITIES, BuiltinContainer,
    BuiltinMethodEffect, CODE_EXECUTION_CALL_IDENTITIES, DictLookup, FRAME_LOCALS,
    IMPORT_SPEC_ATTRIBUTES, IMPORT_SPEC_INITIALIZING, MappingWriteScope, NamespaceSource,
    builtin_method_effect, namespace_members, namespace_source,
};
use crate::lexical::{self, AnnotationExecution, RegionKind};
use crate::string_set::{SetPremises, StringSet, string_set};
use crate::tree::{Constant, Ctx, ImportMode, Node, NodeId, SourceKey, Tree};
use molt_python_identity::{IdentityMask, PythonIdentity, builtin_identity};

/// `PythonNamespaceWriteConstruct`. The derived order is irrelevant:
/// rows sort by [`WriteConstruct::name`], as Python sorts the literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WriteConstruct {
    Attribute,
    Setattr,
    Namespace,
    /// A namespace passed to a positional operand. Outside a closed
    /// program query it still permits a write of any key.
    Forward {
        position: usize,
    },
    ImportHooks,
    ImportBinding,
    GuardedImport,
    Reflection,
    Code,
    MemberStore,
    LocalDefinitionStore,
    ComputedMemberStore,
    FrameLocals,
    ModuleEscape,
    OwnModuleEscape,
}

impl WriteConstruct {
    /// The wire spelling (`PythonNamespaceWriteConstruct`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Attribute => "attribute",
            Self::Setattr => "setattr",
            Self::Namespace | Self::Forward { .. } => "namespace",
            Self::ImportHooks => "import_hooks",
            Self::ImportBinding => "import_binding",
            Self::GuardedImport => "guarded_import",
            Self::Reflection => "reflection",
            Self::Code => "code",
            Self::MemberStore => "member_store",
            Self::LocalDefinitionStore => "local_definition_store",
            Self::ComputedMemberStore => "computed_member_store",
            Self::FrameLocals => "frame_locals",
            Self::ModuleEscape => "module_escape",
            Self::OwnModuleEscape => "own_module_escape",
        }
    }
}

/// `PythonStringBound`: a computed string's mandatory prefix, suffix and
/// minimum length (in code points).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StringBound {
    pub prefix: Box<str>,
    pub suffix: Box<str>,
    pub minimum: u64,
}

impl StringBound {
    /// `PythonStringBound.admits`: whether `name` may be the string.
    pub fn admits(&self, name: &str) -> bool {
        name.chars().count() as u64 >= self.minimum
            && name.starts_with(&*self.prefix)
            && name.ends_with(&*self.suffix)
    }
}

/// `ModuleBorrowRequirement`: a call that must borrow its positional
/// argument for a module value to stay local.
pub type BorrowRequirement = (SourceKey, u32);

/// Registry sites identify import bindings across the protocol. Mapping
/// sinks identify local uses for the resident solver only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WriteSite {
    ImportBinding(SourceKey),
    Mapping(SourceKey),
}

/// `PythonNamespaceWrite`: one named write to a module namespace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteRow {
    /// The receiver's absolute dotted spelling; `None` for a namespace a
    /// computed `sys.modules` key reaches.
    pub module: Option<Box<str>>,
    /// The written name; `None` when it is computed.
    pub name: Option<Box<str>>,
    pub construct: WriteConstruct,
    pub line: u32,
    /// Operation in this summary's tree. Graph-derived writes have
    /// already been reached and need no lexical guard.
    pub operation: Option<NodeId>,
    /// True only for direct assignments of a literal bool. A computed
    /// value may execute arbitrary code when the import protocol tests it.
    pub stores_boolean: bool,
    pub source_owner: Option<SourceKey>,
    pub site: Option<WriteSite>,
    pub key_bound: Option<StringBound>,
    pub initialized: Vec<Box<str>>,
    pub key_source: Option<SourceKey>,
    pub borrowed_if: Vec<BorrowRequirement>,
    /// A name taken from a finite string set: the graph facts the set rests
    /// on (`crate::string_set`); `None` for a literal or computed name.
    pub name_premises: Option<SetPremises>,
}

/// Shadowing through the initializer's own namespace mapping. Lexical
/// bindings and callback writes are independent inputs to the same proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitializerBuiltinWrites {
    Names(IdentityMask),
    Computed,
    Builtins,
}

/// One statement of the initializer that stores through its own mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitializerWrite {
    /// The expression that yields the mapping. The store follows it.
    pub mapping: SourceKey,
    /// The names it may write; `None` for a computed name.
    pub names: Option<BTreeSet<Box<str>>>,
}

/// `PythonNamespaceSummary`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamespaceSummary {
    /// Globals the module's deferred code may rebind; `None` when it
    /// may write an unknown name through its own namespace.
    pub own_names: Option<BTreeSet<Box<str>>>,
    /// The stores the initializer makes through its own mapping. Such a store
    /// changes what every later read finds without making the name
    /// callback-writable.
    pub initializer_writes: Vec<InitializerWrite>,
    /// In `_source_order`.
    pub foreign_writes: Vec<WriteRow>,
    pub own_reflection_line: u32,
    /// The first line that reaches the module's own mapping outside the
    /// own-namespace effect table; 0 for none.
    pub own_namespace_line: u32,
    /// The table rows that reach no mapping if the program proves their
    /// premises (`OwnNamespaceDelete`), in source order.
    pub own_namespace_deletes: Vec<OwnNamespaceDeleteRow>,
}

/// One module-scope `globals().pop(k, d)` statement with its value unused.
/// It deletes each name of `names` that is bound, so it reaches no mapping
/// while `globals` is the builtin and the key set's premises hold. The
/// program decides both; until then the row stands for a reach at `line`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnNamespaceDeleteRow {
    pub statement: SourceKey,
    pub line: u32,
    pub names: StringSet,
}

/// The own-namespace effect table (HF-1189): one use of a module's own
/// `globals()` mapping that compiles to an operation on its globals. The
/// namespace summary and the module initializer both read it, so a use the
/// initializer cannot lower is never admitted. Every other use reaches the
/// mapping.
///
/// The one row today is `globals().pop(key, default)` as a statement: it
/// evaluates `key` and `default`, then deletes `key` if it is bound
/// (`module_del_global_if_present`). The key must be a finite string set
/// (`crate::string_set`); the default's form does not matter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnNamespaceDelete {
    /// The `globals()` call.
    pub globals: NodeId,
    pub key: NodeId,
    pub default: NodeId,
}

/// The table row `statement` is, if any. The caller proves that `globals`
/// names the builtin.
pub fn own_namespace_delete(tree: &Tree, statement: NodeId) -> Option<OwnNamespaceDelete> {
    let Node::Expr { value } = tree.node(statement) else {
        return None;
    };
    let (method, args, keywords) = call_parts(tree, *value)?;
    let [key, default] = *args else {
        return None;
    };
    let Node::Attribute {
        value: receiver,
        attr,
        ctx: Ctx::Load,
    } = tree.node(method)
    else {
        return None;
    };
    let (callee, globals_args, globals_keywords) = call_parts(tree, *receiver)?;
    (keywords.is_empty()
        && !is_starred(tree, key)
        && !is_starred(tree, default)
        && DictLookup::from_source(attr) == Some(DictLookup::Pop)
        && globals_args.is_empty()
        && globals_keywords.is_empty()
        && name_id(tree, callee)
            .and_then(builtin_identity)
            .is_some_and(|(identity, _)| identity == PythonIdentity::BUILTIN_GLOBALS))
    .then_some(OwnNamespaceDelete {
        globals: *receiver,
        key,
        default,
    })
}

/// Whether calling the namespace mapping's `method` only reads the mapping.
fn mapping_read(method: &str) -> bool {
    builtin_method_effect(BuiltinContainer::Dict, method) == Some(BuiltinMethodEffect::Observes)
}

/// Whether calling `method` on a `kind` receiver changes it or returns a
/// bound member that can change it.
fn exposes_writer(kind: BuiltinContainer, method: &str) -> bool {
    matches!(
        builtin_method_effect(kind, method),
        Some(BuiltinMethodEffect::Writes(_) | BuiltinMethodEffect::Binds)
    )
}

/// The standard import-hook objects and their native container kinds.
const IMPORT_HOOK_OBJECTS: [(&str, BuiltinContainer); 4] = [
    ("sys.modules", BuiltinContainer::Dict),
    ("sys.meta_path", BuiltinContainer::List),
    ("sys.path_hooks", BuiltinContainer::List),
    ("sys.path_importer_cache", BuiltinContainer::Dict),
];
const HOOK_ATTRIBUTES: [&str; 4] = ["modules", "meta_path", "path_hooks", "path_importer_cache"];
const CANDIDATE_CALLS: [&str; 9] = [
    "setattr",
    "delattr",
    "vars",
    "globals",
    "locals",
    "exec",
    "eval",
    "getattr",
    "__import__",
];
const GLOBALS_ATTRIBUTES: [&str; 2] = ["__globals__", "f_globals"];
fn namespace_accessor(name: &str) -> Option<PythonIdentity> {
    use PythonIdentity::{BUILTIN_GETATTR, BUILTIN_GLOBALS, BUILTIN_LOCALS, BUILTIN_VARS};
    let (identity, _) = builtin_identity(name)?;
    matches!(
        identity,
        BUILTIN_GETATTR | BUILTIN_GLOBALS | BUILTIN_LOCALS | BUILTIN_VARS
    )
    .then_some(identity)
}
const CODE_ATTRIBUTES: [&str; 5] = ["__code__", "f_code", "gi_code", "cr_code", "ag_code"];
const CODE_YIELDING_ATTRIBUTES: [&str; 3] = ["co_consts", "replace", "__replace__"];
/// Alias and conditional-expression hops followed before a value is kept.
const ESCAPE_ALIAS_DEPTH: u32 = 4;

fn is_hook_object(spelling: &str) -> bool {
    IMPORT_HOOK_OBJECTS
        .iter()
        .any(|(name, _)| *name == spelling)
}

/// `_INPLACE_METHODS`.
fn inplace_method(op: Operator) -> &'static str {
    match op {
        Operator::Add => "__iadd__",
        Operator::Sub => "__isub__",
        Operator::Mult => "__imul__",
        Operator::MatMult => "__imatmul__",
        Operator::Div => "__itruediv__",
        Operator::FloorDiv => "__ifloordiv__",
        Operator::Mod => "__imod__",
        Operator::Pow => "__ipow__",
        Operator::LShift => "__ilshift__",
        Operator::RShift => "__irshift__",
        Operator::BitAnd => "__iand__",
        Operator::BitOr => "__ior__",
        Operator::BitXor => "__ixor__",
    }
}

pub(crate) fn mapping_write_scope(method: &str) -> Option<MappingWriteScope> {
    match builtin_method_effect(BuiltinContainer::Dict, method)? {
        BuiltinMethodEffect::Writes(scope) => Some(scope),
        BuiltinMethodEffect::Observes | BuiltinMethodEffect::Binds => None,
    }
}

fn literal_string(tree: &Tree, node: Option<NodeId>) -> Option<&str> {
    match tree.node(node?) {
        Node::Constant {
            value: Constant::Str(value),
        } => value.as_utf8(),
        _ => None,
    }
}

pub(crate) fn is_dunder(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

fn call_parts(tree: &Tree, node: NodeId) -> Option<(NodeId, &[NodeId], &[NodeId])> {
    match tree.node(node) {
        Node::Call {
            func,
            args,
            keywords,
        } => Some((*func, args, keywords)),
        _ => None,
    }
}

fn keyword_parts(tree: &Tree, keyword: NodeId) -> (Option<&str>, NodeId) {
    match tree.node(keyword) {
        Node::Keyword { arg, value } => (arg.as_deref(), *value),
        _ => (None, keyword),
    }
}

fn is_starred(tree: &Tree, node: NodeId) -> bool {
    matches!(tree.node(node), Node::Starred { .. })
}

fn name_id(tree: &Tree, node: NodeId) -> Option<&str> {
    match tree.node(node) {
        Node::Name { id, .. } => Some(id),
        _ => None,
    }
}

fn is_function(tree: &Tree, node: NodeId) -> bool {
    matches!(tree.node(node), Node::FunctionDef { .. })
}

/// The spelling `python_string_spelling` proves for a string argument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Spelling {
    Exact(Box<str>),
    Bound(StringBound),
    /// One of a finite set of strings, valid under the set's graph
    /// premises (`crate::string_set`). A reader that cannot carry the
    /// premises reads it as `Unknown`.
    OneOf(StringSet),
    Unknown,
}

/// A name argument: a literal spelling, an expression, or absent.
#[derive(Clone, Copy)]
pub(crate) enum NameArg<'a> {
    Literal(&'a str),
    Expr(NodeId),
    Absent,
}

pub(crate) enum FormatPiece<'a> {
    Literal(&'a str),
    Field(NodeId),
    Opaque,
}

pub(crate) fn format_piece(tree: &Tree, part: NodeId) -> FormatPiece<'_> {
    use ruff_python_ast::ConversionFlag;

    match tree.node(part) {
        Node::Constant {
            value: Constant::Str(text),
        } => text
            .as_utf8()
            .map_or(FormatPiece::Opaque, FormatPiece::Literal),
        Node::FormattedValue {
            value,
            conversion,
            format_spec: None,
        } if *conversion == ConversionFlag::None || *conversion == ConversionFlag::Str => {
            FormatPiece::Field(*value)
        }
        _ => FormatPiece::Opaque,
    }
}

/// `_string_parts`: the literal and computed parts, or `None`.
fn string_parts(
    tree: &Tree,
    node: NodeId,
    exact_value: &mut impl FnMut(NodeId) -> Option<Box<str>>,
) -> Option<Vec<Option<Box<str>>>> {
    let mut parts = Vec::new();
    let mut pending = vec![node];
    while let Some(expression) = pending.pop() {
        match tree.node(expression) {
            Node::Constant {
                value: Constant::Str(value),
            } => parts.push(Some(value.as_utf8()?.into())),
            Node::BinOp {
                left,
                op: Operator::Add,
                right,
            } => {
                pending.push(*right);
                pending.push(*left);
            }
            Node::JoinedStr { values } => {
                for &part in values {
                    match format_piece(tree, part) {
                        FormatPiece::Literal(text) => parts.push(Some(text.into())),
                        FormatPiece::Field(value) => {
                            let text = exact_value(value);
                            if text.is_none() && expression != node {
                                return None;
                            }
                            parts.push(text);
                        }
                        FormatPiece::Opaque
                            if expression == node
                                && matches!(tree.node(part), Node::FormattedValue { .. }) =>
                        {
                            parts.push(None);
                        }
                        _ => return None,
                    }
                }
            }
            _ => parts.push(Some(exact_value(expression)?)),
        }
    }
    Some(parts)
}

/// `python_string_spelling`.
pub(crate) fn string_spelling(tree: &Tree, name: NameArg<'_>) -> Spelling {
    string_spelling_with_facts(tree, name, |_| None)
}

/// Refine the spelled pieces with exact string values at their evaluation
/// sites. Spelling proves a value on successful evaluation, not its effects.
pub(crate) fn string_spelling_with_facts(
    tree: &Tree,
    name: NameArg<'_>,
    mut exact_value: impl FnMut(NodeId) -> Option<Box<str>>,
) -> Spelling {
    let node = match name {
        NameArg::Literal(text) => return Spelling::Exact(text.into()),
        NameArg::Absent => return Spelling::Unknown,
        NameArg::Expr(node) => node,
    };
    if let Node::Constant { value } = tree.node(node) {
        return value
            .as_str()
            .map_or(Spelling::Unknown, |text| Spelling::Exact(text.into()));
    }
    let unspelled = || string_set(tree, node).map_or(Spelling::Unknown, Spelling::OneOf);
    let Some(parts) = string_parts(tree, node, &mut exact_value) else {
        return unspelled();
    };
    if parts.iter().all(Option::is_some) {
        return Spelling::Exact(
            parts
                .iter()
                .flatten()
                .map(|part| &**part)
                .collect::<String>()
                .into(),
        );
    }
    let prefix: String = parts.iter().map_while(|part| part.as_deref()).collect();
    let mut trailing: Vec<&str> = parts
        .iter()
        .rev()
        .map_while(|part| part.as_deref())
        .collect();
    trailing.reverse();
    let suffix: String = trailing.concat();
    if prefix.is_empty() && suffix.is_empty() {
        return unspelled();
    }
    let minimum = parts
        .iter()
        .flatten()
        .map(|part| part.chars().count() as u64)
        .sum();
    Spelling::Bound(StringBound {
        prefix: prefix.into(),
        suffix: suffix.into(),
        minimum,
    })
}

/// `_absolute_module`.
fn absolute_module(name: &str, level: u32, package: Option<&str>) -> Option<String> {
    if level == 0 {
        return Some(name.to_string());
    }
    let package = package.filter(|package| !package.is_empty())?;
    let parts: Vec<&str> = package.split('.').collect();
    let up = (level - 1) as usize;
    if up >= parts.len() {
        return None;
    }
    let base = parts[..parts.len() - up].join(".");
    Some(if name.is_empty() {
        base
    } else {
        format!("{base}.{name}")
    })
}

/// `_literal_module_name`: a `sys.modules` key that names a module.
fn literal_module_name(tree: &Tree, node: Option<NodeId>, target: TargetMinor) -> Option<Box<str>> {
    let key = literal_string(tree, node)?;
    let unicode =
        molt_obj_model::unicode::UnicodeData::for_version((3, i64::from(target.minor())))?;
    key.split('.')
        .all(|part| unicode.is_identifier(part.as_bytes()))
        .then(|| key.into())
}

/// `_star_local_names`: lexical names module IMPORT_STAR cannot initialize.
fn star_local_names(tree: &Tree, annotation_execution: AnnotationExecution) -> HashSet<NodeId> {
    enum Item {
        Node(NodeId),
        Scope(Vec<NodeId>, Vec<(Box<str>, bool)>, bool),
        Restore(Vec<(Box<str>, Option<bool>)>, bool),
    }
    let mut bindings: HashMap<Box<str>, bool> = HashMap::new();
    let mut class_lookup = false;
    let mut local_names = HashSet::new();
    let mut pending = vec![Item::Node(Tree::ROOT)];
    while let Some(item) = pending.pop() {
        match item {
            Item::Restore(saved, lookup) => {
                for (name, previous) in saved {
                    match previous {
                        None => {
                            bindings.remove(&name);
                        }
                        Some(value) => {
                            bindings.insert(name, value);
                        }
                    }
                }
                class_lookup = lookup;
            }
            Item::Scope(nodes, scope_bindings, lookup) => {
                pending.push(Item::Restore(
                    scope_bindings
                        .iter()
                        .map(|(name, _)| (name.clone(), bindings.get(name).copied()))
                        .collect(),
                    class_lookup,
                ));
                for (name, value) in scope_bindings {
                    bindings.insert(name, value);
                }
                class_lookup = lookup;
                pending.extend(nodes.into_iter().rev().map(Item::Node));
            }
            Item::Node(node) => {
                if lexical::is_definition(tree, node) {
                    let regions = lexical::regions(tree, node, annotation_execution);
                    // `dict.update` semantics: a later declaration wins.
                    let mut body_bindings: HashMap<Box<str>, bool> = HashMap::new();
                    for name in &regions.type_parameters {
                        body_bindings.insert(name.clone(), false);
                    }
                    if regions.kind != RegionKind::Class {
                        let declarations =
                            lexical::definition_declarations(tree, node, annotation_execution);
                        for name in &declarations.bound {
                            body_bindings.insert(name.clone(), false);
                        }
                        for name in &declarations.globals {
                            body_bindings.insert(name.clone(), true);
                        }
                    }
                    if !regions.body.is_empty() {
                        pending.push(Item::Scope(
                            regions.body.clone(),
                            body_bindings.into_iter().collect(),
                            regions.kind == RegionKind::Class,
                        ));
                    }
                    if !regions.annotations.is_empty() {
                        pending.push(Item::Scope(
                            regions.annotations.clone(),
                            regions
                                .type_parameters
                                .iter()
                                .map(|name| (name.clone(), false))
                                .collect(),
                            class_lookup,
                        ));
                    }
                    pending.extend(regions.enclosing.iter().rev().copied().map(Item::Node));
                    continue;
                }
                match tree.node(node) {
                    Node::Name { id, .. } => {
                        if !class_lookup && bindings.get(id) == Some(&false) {
                            local_names.insert(node);
                        }
                    }
                    Node::Constant { .. } => {}
                    other => {
                        let mut children = Vec::new();
                        other.for_each_child(|child| children.push(child));
                        pending.extend(children.into_iter().rev().map(Item::Node));
                    }
                }
            }
        }
    }
    local_names
}

/// `_mapping_observation`: syntax that observes a mapping without exposing it.
fn mapping_observation(tree: &Tree, value: NodeId, parent: Option<NodeId>) -> bool {
    let Some(parent) = parent else {
        return false;
    };
    match tree.node(parent) {
        Node::Compare {
            left,
            ops,
            comparators,
        } => {
            let mut left = *left;
            for (operation, &right) in ops.iter().zip(comparators) {
                let identity = matches!(operation, CmpOp::Is | CmpOp::IsNot);
                let membership = matches!(operation, CmpOp::In | CmpOp::NotIn);
                if !identity && (left == value || (right == value && !membership)) {
                    return false;
                }
                left = right;
            }
            true
        }
        Node::For { iter, .. } | Node::Comprehension { iter, .. } => *iter == value,
        Node::Assert { test, .. } | Node::If { test, .. } | Node::While { test, .. } => {
            *test == value
        }
        Node::UnaryOp {
            op: UnaryOp::Not, ..
        } => true,
        Node::Expr { .. } => true,
        _ => false,
    }
}

type MappingSlot = (NodeId, Box<str>);

/// A terminal mapping use. A key expression is in the consumer's tree, not
/// necessarily the acquiring function. Retain the source of an open use too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MappingSink {
    Read(NodeId, Option<NodeId>),
    Forward(NodeId, usize),
    Key(NodeId, NodeId),
    Update(NodeId),
    Open(NodeId),
}

/// A direct dictionary write does not yield the prior contents. Leave
/// augmented assignments, value-returning mutators and saved methods open.
pub(crate) fn mapping_store_only(tree: &Tree, value: NodeId) -> bool {
    let parent = tree.parent(value);
    match MappingSink::at(tree, value, parent) {
        MappingSink::Update(_) => true,
        MappingSink::Key(site, _)
            if matches!(
                tree.node(site),
                Node::Subscript {
                    ctx: Ctx::Store,
                    ..
                }
            ) =>
        {
            tree.parent(site).is_some_and(|stmt| {
                matches!(
                    tree.node(stmt),
                    Node::Assign { .. } | Node::AnnAssign { .. }
                )
            })
        }
        _ => false,
    }
}

impl MappingSink {
    fn at(tree: &Tree, value: NodeId, parent: Option<NodeId>) -> Self {
        let Some(parent) = parent else {
            return Self::Open(value);
        };
        match tree.node(parent) {
            Node::Subscript {
                value: receiver,
                slice,
                ctx,
            } if *receiver == value => {
                if *ctx == Ctx::Load {
                    Self::Read(parent, Some(*slice))
                } else {
                    Self::Key(parent, *slice)
                }
            }
            Node::Call { func, args, .. } if *func != value => {
                match args.iter().position(|&arg| arg == value) {
                    Some(index) if !args[..index].iter().any(|&arg| is_starred(tree, arg)) => {
                        Self::Forward(parent, index)
                    }
                    _ => Self::Open(parent),
                }
            }
            Node::Compare {
                left,
                ops,
                comparators,
            } if comparators.as_slice() == [value]
                && matches!(ops.as_slice(), [CmpOp::In | CmpOp::NotIn]) =>
            {
                Self::Read(parent, Some(*left))
            }
            Node::Attribute {
                value: receiver,
                attr,
                ..
            } if *receiver == value => {
                if let Some(call) = tree.parent(parent)
                    && let Some((func, args, _)) = call_parts(tree, call)
                    && func == parent
                {
                    if mapping_read(attr) {
                        let key = (DictLookup::from_source(attr) == Some(DictLookup::Get))
                            .then(|| args.first().copied())
                            .flatten();
                        return Self::Read(call, key);
                    }
                    match mapping_write_scope(attr) {
                        Some(MappingWriteScope::Update) => return Self::Update(call),
                        Some(MappingWriteScope::Key) if !args.is_empty() => {
                            return Self::Key(call, args[0]);
                        }
                        _ => {}
                    }
                }
                Self::Open(parent)
            }
            _ => Self::Open(parent),
        }
    }
}

/// Terminal effects of one mapping operand. Unknown keys range over the
/// entire namespace. A forward stays opaque until its binding is proved.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MappingUse {
    Read(SourceKey, Option<StringSet>),
    Write(SourceKey, Option<StringSet>),
    Forward(SourceKey, usize),
    Escape(SourceKey),
}

impl MappingSink {
    fn effect(self, tree: &Tree) -> MappingUse {
        let keys = |node| match string_spelling(tree, NameArg::Expr(node)) {
            Spelling::Exact(name) => Some(StringSet::exact(name)),
            Spelling::OneOf(set) => Some(set),
            _ => None,
        };
        match self {
            Self::Read(site, key) => MappingUse::Read(tree.source_key(site), key.and_then(keys)),
            Self::Key(site, key) => MappingUse::Write(tree.source_key(site), keys(key)),
            Self::Update(call) => MappingUse::Write(
                tree.source_key(call),
                literal_mapping_update_keys(tree, call, false).map(|keys| StringSet {
                    names: keys.into_iter().collect(),
                    premises: SetPremises::default(),
                }),
            ),
            Self::Forward(call, index) => MappingUse::Forward(tree.source_key(call), index),
            Self::Open(site) => MappingUse::Escape(tree.source_key(site)),
        }
    }
}

/// `_MappingFlow`: which names a function writes through, to a fixed point
/// over the module's own functions.
pub struct MappingFlow<'tree> {
    tree: &'tree Tree,
    scopes: HashMap<NodeId, Option<NodeId>>,
    scope_bindings: HashMap<NodeId, HashMap<Box<str>, u32>>,
    functions: HashMap<Box<str>, NodeId>,
    mapping_readers: IdentityMask,
    /// Builtins a module binding or `global` declaration rebinds; every
    /// builtin when the module star-imports.
    shadowed: Option<IdentityMask>,
    sinks: HashMap<MappingSlot, BTreeSet<MappingSink>>,
    loads: Vec<NodeId>,
}

impl<'tree> MappingFlow<'tree> {
    /// Query a formal in the same tree as the binding. Absence means no
    /// positional binding was proved, distinct from an empty effect set.
    pub fn parameter(&self, owner: NodeId, index: usize) -> Option<BTreeSet<MappingUse>> {
        let Node::FunctionDef { args, .. } = self.tree.node(owner) else {
            return None;
        };
        let Node::Arguments {
            posonlyargs, args, ..
        } = self.tree.node(*args)
        else {
            return None;
        };
        let formal = *posonlyargs.iter().chain(args).nth(index)?;
        let Node::Arg { arg, .. } = self.tree.node(formal) else {
            return None;
        };
        Some(
            self.sinks
                .get(&(owner, arg.clone()))
                .into_iter()
                .flatten()
                .map(|sink| sink.effect(self.tree))
                .collect(),
        )
    }

    fn is_scope(tree: &Tree, node: NodeId) -> bool {
        matches!(
            tree.node(node),
            Node::FunctionDef { .. } | Node::Lambda { .. } | Node::ClassDef { .. }
        )
    }

    /// `_bound_names`: names one node binds in its own scope.
    fn bound_names(tree: &Tree, node: NodeId) -> Vec<Box<str>> {
        match tree.node(node) {
            Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => vec![name.clone()],
            Node::Name {
                id,
                ctx: Ctx::Store | Ctx::Del,
            } => vec![id.clone()],
            Node::Import { names, .. } | Node::ImportFrom { names, .. } => names
                .iter()
                .map(|&alias| tree.import_binding(alias).into())
                .collect(),
            Node::ExceptHandler {
                name: Some(name), ..
            }
            | Node::MatchAs {
                name: Some(name), ..
            }
            | Node::MatchStar { name: Some(name) }
            | Node::MatchMapping {
                rest: Some(name), ..
            } => vec![name.clone()],
            _ => Vec::new(),
        }
    }

    fn params(tree: &Tree, function: NodeId) -> Vec<Box<str>> {
        match tree.node(function) {
            Node::FunctionDef { args, .. } | Node::Lambda { args, .. } => {
                lexical::parameter_names(tree, *args)
            }
            _ => Vec::new(),
        }
    }

    pub fn new(tree: &'tree Tree) -> Self {
        let mut scopes = HashMap::new();
        let mut scope_bindings: HashMap<NodeId, HashMap<Box<str>, u32>> = HashMap::new();
        let mut directives: HashMap<NodeId, HashSet<Box<str>>> = HashMap::new();
        let mut loads: Vec<NodeId> = Vec::new();
        let mut bindings: HashMap<Box<str>, u32> = HashMap::new();
        let mut declared_global: HashSet<Box<str>> = HashSet::new();
        let mut has_star_import = false;
        let mut pending: Vec<(NodeId, Option<NodeId>)> = vec![(Tree::ROOT, None)];
        while let Some((node, scope)) = pending.pop() {
            scopes.insert(node, scope);
            if let Node::Global { names } = tree.node(node) {
                declared_global.extend(names.iter().cloned());
            }
            match scope {
                None => {
                    for name in Self::bound_names(tree, node) {
                        *bindings.entry(name).or_insert(0) += 1;
                    }
                    if let Node::ImportFrom { names, .. } = tree.node(node) {
                        has_star_import |= names.iter().any(|&alias| {
                            matches!(tree.node(alias), Node::Alias { name, .. } if &**name == "*")
                        });
                    }
                }
                Some(scope) => {
                    let names = Self::bound_names(tree, node);
                    if !names.is_empty() {
                        let counts = scope_bindings.entry(scope).or_default();
                        for name in names {
                            *counts.entry(name).or_default() += 1;
                        }
                    }
                    if let Node::Global { names } | Node::Nonlocal { names } = tree.node(node) {
                        directives
                            .entry(scope)
                            .or_default()
                            .extend(names.iter().cloned());
                    }
                    if let Node::Name { ctx, .. } = tree.node(node) {
                        let augmented = tree.parent(node).is_some_and(|parent| {
                            matches!(tree.node(parent), Node::AugAssign { target, .. } if *target == node)
                        });
                        if matches!(ctx, Ctx::Load) || augmented {
                            loads.push(node);
                        }
                    }
                }
            }
            if matches!(
                tree.node(node),
                Node::FunctionDef { .. } | Node::Lambda { .. }
            ) {
                let counts = scope_bindings.entry(node).or_default();
                for name in Self::params(tree, node) {
                    *counts.entry(name).or_default() += 1;
                }
            }
            let child_scope = if Self::is_scope(tree, node) {
                Some(node)
            } else {
                scope
            };
            tree.node(node)
                .for_each_child(|child| pending.push((child, child_scope)));
        }
        for (scope, names) in &directives {
            if let Some(bound) = scope_bindings.get_mut(scope) {
                bound.retain(|name, _| !names.contains(name));
            }
        }
        let mut functions = HashMap::new();
        if !has_star_import && let Node::Module { body } = tree.node(Tree::ROOT) {
            for &node in body {
                if let Node::FunctionDef {
                    name,
                    decorator_list,
                    ..
                } = tree.node(node)
                    && decorator_list.is_empty()
                    && bindings.get(name) == Some(&1)
                    && !declared_global.contains(name)
                {
                    functions.insert(name.clone(), node);
                }
            }
        }
        // The same shadowing rule applies to every reader. A local function
        // with a builtin's name must contribute its actual parameter effects.
        let mut mapping_readers = IdentityMask::EMPTY;
        let mut shadowed = None;
        if !has_star_import {
            let mut rebound = IdentityMask::EMPTY;
            for name in bindings.keys().chain(&declared_global) {
                if let Some((identity, _)) = builtin_identity(name) {
                    rebound |= identity.mask();
                }
            }
            mapping_readers =
                (CODE_EXECUTION_CALL_IDENTITIES | BUILTIN_OBSERVES_ARGUMENTS_IDENTITIES) & !rebound;
            shadowed = Some(rebound);
        }
        let mut flow = Self {
            tree,
            scopes,
            scope_bindings,
            functions,
            mapping_readers,
            shadowed,
            sinks: HashMap::new(),
            loads,
        };
        flow.sinks = flow.solve(tree, &flow.loads, &directives);
        flow
    }

    fn scope(&self, node: NodeId) -> Option<NodeId> {
        self.scopes.get(&node).copied().flatten()
    }

    fn enclosing(&self, tree: &Tree, node: NodeId) -> Option<NodeId> {
        self.scope(node).filter(|&scope| is_function(tree, scope))
    }

    fn scope_binds(&self, scope: NodeId, name: &str) -> bool {
        self.scope_bindings
            .get(&scope)
            .is_some_and(|names| names.contains_key(name))
    }

    fn local_consumers(
        &self,
        tree: &Tree,
        assignment: NodeId,
        name: &str,
        kind: NamespaceSource,
        pending: &mut Vec<(NodeId, NamespaceSource)>,
    ) -> bool {
        let Some(scope) = self.enclosing(tree, assignment) else {
            return false;
        };
        if !self.scope_binds(scope, name) {
            return false;
        }
        for &load in &self.loads {
            if name_id(tree, load) != Some(name) {
                continue;
            }
            let mut owner = self.scope(load);
            while let Some(current) = owner {
                if current == scope {
                    if self.scope(load) != Some(scope) {
                        return false;
                    }
                    pending.push((load, kind));
                    break;
                }
                if self.scope_binds(current, name) && is_function(tree, current) {
                    break;
                }
                owner = self.scope(current);
            }
        }
        true
    }

    /// The builtin `name` denotes at `node`: no enclosing scope, module
    /// binding, `global` declaration or star import rebinds it, and no class
    /// body's prepared mapping resolves it.
    fn builtin_at(&self, tree: &Tree, node: NodeId, name: &str) -> Option<PythonIdentity> {
        let (identity, _) = builtin_identity(name)?;
        if self.shadowed?.intersects(identity.mask()) {
            return None;
        }
        let mut scope = self.scope(node);
        if scope.is_some_and(|scope| matches!(tree.node(scope), Node::ClassDef { .. })) {
            return None;
        }
        while let Some(current) = scope {
            if self.scope_binds(current, name) {
                return None;
            }
            scope = self.scope(current);
        }
        Some(identity)
    }

    /// A class operand whose type test only reads the subject: builtins
    /// (their metaclass is `type`, or they are no class and the test raises)
    /// and tuples of them.
    fn builtin_class_operand(&self, tree: &Tree, node: NodeId) -> bool {
        match tree.node(node) {
            Node::Name { id, ctx: Ctx::Load } => self.builtin_at(tree, node, id).is_some(),
            Node::Tuple { elts, .. } => elts
                .iter()
                .all(|&element| self.builtin_class_operand(tree, element)),
            _ => false,
        }
    }

    /// `_call_write_dependencies`: `None` is an opaque write.
    fn call_write_dependencies(
        &self,
        tree: &Tree,
        call: NodeId,
        value: NodeId,
    ) -> Option<Vec<MappingSlot>> {
        let (func, args, keywords) = call_parts(tree, call)?;
        let func_name = name_id(tree, func)?;
        // A type test hands its subject to the class operand's metaclass.
        // A builtin class keeps `type.__instancecheck__`, which only reads.
        if let [subject, class] = args
            && *subject == value
            && keywords.is_empty()
            && self
                .builtin_at(tree, call, func_name)
                .is_some_and(|identity| BUILTIN_TYPE_TEST_IDENTITIES.intersects(identity.mask()))
            && self.builtin_class_operand(tree, *class)
        {
            return Some(Vec::new());
        }
        let mut scope = self.scope(call);
        while let Some(current) = scope {
            // LOAD_NAME consults a prepared class mapping even without a
            // lexical declaration. It cannot prove a builtin or module reader.
            if matches!(tree.node(current), Node::ClassDef { .. })
                && self.scope(call) == Some(current)
            {
                return None;
            }
            if self.scope_binds(current, func_name) {
                return None;
            }
            scope = self.scope(current);
        }
        if builtin_identity(func_name).is_some_and(|(identity, _)| {
            // Only a complete unary observation borrows this operand.
            // Multiple arguments can hand it to a metaclass, while a
            // keyword can make the result retain the mapping itself.
            self.mapping_readers.intersects(identity.mask())
                && (CODE_EXECUTION_CALL_IDENTITIES.intersects(identity.mask())
                    || (args == [value] && keywords.is_empty()))
        }) {
            return Some(Vec::new());
        }
        let callee = *self.functions.get(func_name)?;
        let Node::FunctionDef {
            args: arguments, ..
        } = tree.node(callee)
        else {
            return None;
        };
        let Node::Arguments {
            posonlyargs,
            args: plain,
            ..
        } = tree.node(*arguments)
        else {
            return None;
        };
        let params: Vec<Box<str>> = posonlyargs
            .iter()
            .chain(plain)
            .filter_map(|&arg| match tree.node(arg) {
                Node::Arg { arg, .. } => Some(arg.clone()),
                _ => None,
            })
            .collect();
        let mut slots = Vec::new();
        for (index, &argument) in args.iter().enumerate() {
            if is_starred(tree, argument) {
                return None;
            }
            if argument == value {
                let param = params.get(index)?;
                slots.push((callee, param.clone()));
            }
        }
        for &keyword in keywords {
            let (arg, keyword_value) = keyword_parts(tree, keyword);
            if keyword_value == value {
                let arg = arg?;
                if !params.iter().any(|param| &**param == arg) {
                    return None;
                }
                slots.push((callee, arg.into()));
            }
        }
        Some(slots)
    }

    /// `_write_dependencies`.
    fn write_dependencies(
        &self,
        tree: &Tree,
        mut value: NodeId,
        mut parent: Option<NodeId>,
    ) -> Option<Vec<MappingSlot>> {
        while let Some(current) = parent
            && let Node::IfExp { body, orelse, .. } = tree.node(current)
            && (value == *body || value == *orelse)
        {
            value = current;
            parent = tree.parent(current);
        }
        if mapping_observation(tree, value, parent) {
            return Some(Vec::new());
        }
        let parent_id = parent?;
        match tree.node(parent_id) {
            Node::Subscript {
                value: subject,
                ctx,
                ..
            } if *subject == value => {
                return matches!(ctx, Ctx::Load).then(Vec::new);
            }
            Node::Attribute {
                value: subject,
                attr,
                ..
            } if *subject == value => {
                let grandparent = tree.parent(parent_id);
                let read = grandparent.is_some_and(|grandparent| {
                    call_parts(tree, grandparent).is_some_and(|(func, _, _)| func == parent_id)
                }) && mapping_read(attr);
                return read.then(Vec::new);
            }
            Node::Call { func, .. } if *func != value => {
                return self.call_write_dependencies(tree, parent_id, value);
            }
            Node::Assign {
                targets,
                value: assigned,
                ..
            } if *assigned == value && targets.len() == 1 => {
                if let Some(target) = name_id(tree, targets[0])
                    && let Some(owner) = self.enclosing(tree, parent_id)
                {
                    return Some(vec![(owner, target.into())]);
                }
            }
            _ => {}
        }
        None
    }

    fn sinks_for(
        &self,
        tree: &Tree,
        value: NodeId,
        parent: Option<NodeId>,
    ) -> BTreeSet<MappingSink> {
        match self.write_dependencies(tree, value, parent) {
            None => BTreeSet::from([MappingSink::at(tree, value, parent)]),
            Some(deps) if deps.is_empty() => {
                BTreeSet::from([Self::observation(tree, value, parent)])
            }
            Some(deps) => deps
                .iter()
                .filter_map(|slot| self.sinks.get(slot))
                .flatten()
                .copied()
                .collect(),
        }
    }

    fn observation(tree: &Tree, value: NodeId, parent: Option<NodeId>) -> MappingSink {
        match MappingSink::at(tree, value, parent) {
            read @ MappingSink::Read(..) => read,
            _ => MappingSink::Read(parent.unwrap_or(value), None),
        }
    }

    fn escape_writes(&self, tree: &Tree, value: NodeId, parent: Option<NodeId>) -> bool {
        self.sinks_for(tree, value, parent)
            .iter()
            .any(|sink| !matches!(sink, MappingSink::Read(..)))
    }

    fn solve(
        &self,
        tree: &Tree,
        loads: &[NodeId],
        directives: &HashMap<NodeId, HashSet<Box<str>>>,
    ) -> HashMap<MappingSlot, BTreeSet<MappingSink>> {
        let mut pending = Vec::new();
        for (&scope, names) in directives {
            if is_function(tree, scope) {
                for name in names {
                    pending.push(((scope, name.clone()), MappingSink::Open(scope)));
                }
            }
        }
        let mut consumers: HashMap<MappingSlot, HashSet<MappingSlot>> = HashMap::new();
        let mut captures: HashSet<MappingSlot> = HashSet::new();
        for &node in loads {
            let Some(mut scope) = self.scope(node) else {
                continue;
            };
            let Some(id) = name_id(tree, node) else {
                continue;
            };
            let mut slot: MappingSlot = (scope, id.into());
            if is_function(tree, scope) {
                match self.write_dependencies(tree, node, tree.parent(node)) {
                    None => {
                        pending
                            .push((slot.clone(), MappingSink::at(tree, node, tree.parent(node))));
                    }
                    Some(dependencies) if dependencies.is_empty() => {
                        pending.push((
                            slot.clone(),
                            Self::observation(tree, node, tree.parent(node)),
                        ));
                    }
                    Some(dependencies) => {
                        for dependency in dependencies {
                            consumers
                                .entry(dependency)
                                .or_default()
                                .insert(slot.clone());
                        }
                    }
                }
            }
            while !self.scope_binds(scope, id) && !captures.contains(&slot) {
                captures.insert(slot.clone());
                let Some(outer) = self.scope(scope) else {
                    break;
                };
                scope = outer;
                slot = (scope, id.into());
                if is_function(tree, scope) {
                    pending.push((slot.clone(), MappingSink::Open(node)));
                }
            }
        }
        let mut sinks: HashMap<MappingSlot, BTreeSet<MappingSink>> = HashMap::new();
        while let Some((slot, sink)) = pending.pop() {
            if sinks.entry(slot.clone()).or_default().insert(sink)
                && let Some(users) = consumers.get(&slot)
            {
                pending.extend(users.iter().cloned().map(|user| (user, sink)));
            }
        }
        sinks
    }

    /// Alias stores and bound formal arguments use the same fixed point.
    /// A single unresolved consumer keeps the whole acquisition open.
    fn escape_keys(
        &self,
        tree: &Tree,
        value: NodeId,
        parent: Option<NodeId>,
    ) -> Option<BTreeSet<Box<str>>> {
        let mut keys = BTreeSet::new();
        for sink in self.sinks_for(tree, value, parent) {
            match sink.effect(tree) {
                MappingUse::Read(..) => {}
                MappingUse::Write(_, Some(set)) if set.premises.is_unconditional() => {
                    keys.extend(set.names)
                }
                _ => return None,
            }
        }
        Some(keys)
    }
}

/// `literal_mapping_update_keys`: keys an exact `dict.update` can write
/// from literal mappings and keywords, sorted.
fn literal_mapping_update_keys(tree: &Tree, call: NodeId, unbound: bool) -> Option<Vec<Box<str>>> {
    let (_, args, keywords) = call_parts(tree, call)?;
    let receivers = usize::from(unbound);
    if !(receivers <= args.len() && args.len() <= receivers + 1) {
        return None;
    }
    if unbound && is_starred(tree, args[0]) {
        return None;
    }
    if args.len() == receivers && keywords.is_empty() {
        return Some(Vec::new());
    }
    let mut mappings: Vec<NodeId> = args[receivers..].to_vec();
    if let Some(&first) = mappings.first()
        && !matches!(tree.node(first), Node::Dict { .. })
    {
        return None;
    }
    let mut names: BTreeSet<Box<str>> = BTreeSet::new();
    for &keyword in keywords {
        match keyword_parts(tree, keyword) {
            (None, value) => mappings.push(value),
            (Some(arg), _) => {
                names.insert(arg.into());
            }
        }
    }
    for mapping in mappings {
        let Node::Dict { keys, .. } = tree.node(mapping) else {
            return None;
        };
        for key in keys {
            names.insert(literal_string(tree, *key)?.into());
        }
    }
    Some(names.into_iter().collect())
}

/// `_statement_function`: the function whose body runs `node`.
fn statement_function(tree: &Tree, node: NodeId) -> Option<NodeId> {
    let mut child = node;
    let mut current = tree.parent(node);
    while let Some(owner) = current {
        match tree.node(owner) {
            Node::FunctionDef { body, .. } => {
                return body.contains(&child).then_some(owner);
            }
            Node::Lambda { .. } | Node::ClassDef { .. } | Node::Module { .. } => return None,
            _ => {}
        }
        child = owner;
        current = tree.parent(owner);
    }
    None
}

/// `_Site`.
#[derive(Clone, Copy, Debug)]
struct Site {
    node: NodeId,
    parent: Option<NodeId>,
    grandparent: Option<NodeId>,
    module_scope: bool,
    source_owner: Option<SourceKey>,
    executing: bool,
    callback_deferred: bool,
}

type WriteKey = (
    Option<Box<str>>,
    Option<Box<str>>,
    WriteConstruct,
    Option<SourceKey>,
    Option<WriteSite>,
    Option<StringBound>,
    Vec<Box<str>>,
    Option<SourceKey>,
    Vec<BorrowRequirement>,
    Option<SetPremises>,
);

impl WriteRow {
    fn effect_key(&self) -> WriteKey {
        (
            self.module.clone(),
            self.name.clone(),
            self.construct,
            self.source_owner,
            self.site,
            self.key_bound.clone(),
            self.initialized.clone(),
            self.key_source,
            self.borrowed_if.clone(),
            self.name_premises.clone(),
        )
    }
}

impl NamespaceSummary {
    /// What `initializer_writes` does to the builtins.
    pub fn initializer_builtin_writes(&self) -> InitializerBuiltinWrites {
        let mut shadows = IdentityMask::EMPTY;
        for write in &self.initializer_writes {
            let Some(names) = &write.names else {
                return InitializerBuiltinWrites::Computed;
            };
            if names.contains(crate::module_names::MODULE_BUILTINS) {
                return InitializerBuiltinWrites::Builtins;
            }
            for (identity, _) in names.iter().filter_map(|name| builtin_identity(name)) {
                shadows |= identity.mask();
            }
        }
        InitializerBuiltinWrites::Names(shadows)
    }

    /// The solver guards each operation separately. The syntax cache records
    /// the first occurrence of each effect per owner, in source order.
    pub fn project_write_effects(&mut self) {
        let mut seen = HashSet::new();
        self.foreign_writes.retain_mut(|row| {
            if matches!(row.site, Some(WriteSite::Mapping(_))) {
                row.site = None;
            }
            seen.insert(row.effect_key())
        });
    }
}

/// Optional arguments of `_record`.
#[derive(Default)]
struct RecordExtra {
    node: Option<NodeId>,
    site: Option<WriteSite>,
    key_bound: Option<StringBound>,
    initialized: Vec<Box<str>>,
    key_source: Option<SourceKey>,
    borrowed_if: Vec<BorrowRequirement>,
    name_premises: Option<SetPremises>,
}

/// `_NamespaceWriteCollector`.
struct Collector<'t> {
    tree: &'t Tree,
    package: Option<&'t str>,
    target: TargetMinor,
    annotation_execution: AnnotationExecution,
    references: HashMap<Box<str>, Box<str>>,
    has_star_import: bool,
    star_local_names: HashSet<NodeId>,
    own_names: BTreeSet<Box<str>>,
    initializer_writes: Vec<InitializerWrite>,
    own_reflection_line: u32,
    own_namespace_line: u32,
    own_namespace_deletes: Vec<OwnNamespaceDeleteRow>,
    mapping_flow: Option<MappingFlow<'t>>,
    local_definitions: HashMap<(NodeId, Box<str>), bool>,
    write_index: HashMap<(SourceKey, WriteKey), usize>,
    writes: Vec<WriteRow>,
    initialized_at: Option<HashMap<NodeId, Vec<Box<str>>>>,
    module_declarations: Option<lexical::Declarations>,
}

impl<'t> Collector<'t> {
    fn new(tree: &'t Tree, package: Option<&'t str>, target: TargetMinor) -> Self {
        let annotation_execution = lexical::module_annotation_execution(tree, target);
        Self {
            tree,
            package,
            target,
            annotation_execution,
            references: HashMap::new(),
            has_star_import: false,
            star_local_names: HashSet::new(),
            own_names: BTreeSet::new(),
            initializer_writes: Vec::new(),
            own_reflection_line: 0,
            own_namespace_line: 0,
            own_namespace_deletes: Vec::new(),
            mapping_flow: None,
            local_definitions: HashMap::new(),
            write_index: HashMap::new(),
            writes: Vec::new(),
            initialized_at: None,
            module_declarations: None,
        }
    }

    fn site(&self, node: NodeId) -> Site {
        let parent = self.tree.parent(node);
        Site {
            node,
            parent,
            grandparent: parent.and_then(|parent| self.tree.parent(parent)),
            module_scope: true,
            source_owner: None,
            executing: true,
            callback_deferred: false,
        }
    }

    fn collect(&mut self) {
        let tree = self.tree;
        let mut sites: Vec<Site> = Vec::new();
        let mut names: Vec<Site> = Vec::new();
        let mut stack = vec![self.site(Tree::ROOT)];
        let mut roots: HashMap<NodeId, (Option<SourceKey>, bool, bool)> = HashMap::new();
        while let Some(mut site) = stack.pop() {
            let node = site.node;
            if let Some((owner, scope, callback_deferred)) = roots.remove(&node) {
                site.source_owner = owner;
                site.module_scope = scope;
                site.executing = true;
                site.callback_deferred = callback_deferred;
            }
            // A pending declaration owns a dictionary row. A direct static
            // cell read would bypass its first-use resolution.
            if ImportMode::of(tree.node(node)) == Some(ImportMode::Deferred) {
                self.reaches_own_namespace(node);
            }
            let (parent, module_scope) = (site.parent, site.module_scope);
            match tree.node(node) {
                Node::Attribute { .. } => sites.push(site),
                Node::Subscript {
                    ctx: Ctx::Store | Ctx::Del,
                    ..
                } => sites.push(site),
                Node::Call {
                    func,
                    args,
                    keywords,
                } => {
                    if name_id(tree, *func).is_some_and(|name| CANDIDATE_CALLS.contains(&name)) {
                        sites.push(site);
                    }
                    let mentions_f_locals = args
                        .iter()
                        .copied()
                        .chain(
                            keywords
                                .iter()
                                .map(|&keyword| keyword_parts(tree, keyword).1),
                        )
                        .any(|argument| literal_string(tree, Some(argument)) == Some(FRAME_LOCALS));
                    if mentions_f_locals {
                        self.frame_locals_use(site);
                    }
                }
                Node::Name { ctx, .. } => {
                    let augmented = parent.is_some_and(|parent| {
                        matches!(tree.node(parent), Node::AugAssign { target, .. } if *target == node)
                    });
                    if matches!(ctx, Ctx::Load) || augmented {
                        names.push(site);
                    }
                    continue;
                }
                Node::Import { names: aliases, .. } => {
                    for &alias in aliases {
                        if let Node::Alias { name, asname } = tree.node(alias) {
                            let spelling: Box<str> = if asname.is_some() {
                                name.clone()
                            } else {
                                name.split('.').next().unwrap_or(name).into()
                            };
                            self.references
                                .insert(tree.import_binding(alias).into(), spelling);
                            self.guarded_import(site, NameArg::Literal(name), None);
                        }
                    }
                    continue;
                }
                Node::ImportFrom {
                    module,
                    names: aliases,
                    level,
                    ..
                } => {
                    let owner =
                        absolute_module(module.as_deref().unwrap_or(""), *level, self.package);
                    if owner.is_none() {
                        self.guarded_import(site, NameArg::Absent, None);
                    }
                    for &alias in aliases {
                        let Node::Alias { name, asname } = tree.node(alias) else {
                            continue;
                        };
                        if let Some(owner) = &owner {
                            let imported = if &**name == "*" {
                                owner.clone()
                            } else {
                                format!("{owner}.{name}")
                            };
                            self.guarded_import(site, NameArg::Literal(&imported), None);
                        }
                        if &**name == "*" {
                            self.has_star_import = true;
                        } else if let Some(owner) = &owner {
                            self.references.insert(
                                asname.clone().unwrap_or_else(|| name.clone()),
                                format!("{owner}.{name}").into(),
                            );
                        }
                    }
                    continue;
                }
                Node::Global { names: declared } => {
                    if site.callback_deferred {
                        self.own_names.extend(declared.iter().cloned());
                    }
                    continue;
                }
                _ => {}
            }
            let definition = lexical::is_definition(tree, node);
            if definition && site.executing {
                let (immediate, deferred) =
                    lexical::evaluation_regions(tree, node, self.annotation_execution);
                let regions = lexical::regions(tree, node, self.annotation_execution);
                let body: HashSet<NodeId> = regions.body.iter().copied().collect();
                for child in immediate {
                    let scope = if regions.kind == RegionKind::Class && body.contains(&child) {
                        false
                    } else {
                        module_scope
                    };
                    roots.insert(child, (site.source_owner, scope, site.callback_deferred));
                }
                for child in deferred {
                    let executable_body = body.contains(&child)
                        || matches!(tree.node(node), Node::TypeAlias { value, .. } if *value == child);
                    let owner = if executable_body {
                        Some(tree.source_key(node))
                    } else {
                        site.source_owner
                    };
                    roots.insert(child, (owner, false, true));
                }
            }
            let grandparent = parent;
            tree.node(node).for_each_child(|child| {
                stack.push(Site {
                    node: child,
                    parent: Some(node),
                    grandparent,
                    module_scope: if definition { false } else { module_scope },
                    source_owner: site.source_owner,
                    executing: site.executing && !definition,
                    callback_deferred: site.callback_deferred,
                });
            });
        }
        if self.has_star_import {
            self.star_local_names = star_local_names(tree, self.annotation_execution);
        }
        for &site in &sites {
            match tree.node(site.node) {
                Node::Attribute { .. } => self.visit_attribute(site),
                Node::Call { .. } => self.visit_call(site),
                _ => {}
            }
            self.visit_star_hook_mutation(site);
        }
        for &site in &names {
            let node = site.node;
            let id = name_id(tree, node).expect("name sites hold names");
            let direct_call = site.parent.is_some_and(|parent| {
                call_parts(tree, parent).is_some_and(|(func, _, _)| func == node)
            });
            if let Some(accessor) = namespace_accessor(id)
                && !self.references.contains_key(id)
                && !direct_call
                && self.resolves_to_builtin(node)
            {
                self.namespace_builtin_use(node, site, accessor);
            }
            let Some(spelling) = self.references.get(id).cloned() else {
                continue;
            };
            if is_hook_object(&spelling) {
                continue;
            }
            if &*spelling == "types.FunctionType" && direct_call {
                self.record(
                    None,
                    None,
                    WriteConstruct::Code,
                    site,
                    RecordExtra::default(),
                );
            }
            let (module_name, member) = spelling.rsplit_once('.').unwrap_or(("", &spelling));
            if let Some(source) = namespace_source(Some(module_name), member) {
                self.namespace_source_use(site, source);
            }
            if module_name == "builtins"
                && let Some(accessor) = namespace_accessor(member)
            {
                if !(direct_call && namespace_accessor(id) == Some(accessor)) {
                    self.namespace_builtin_use(node, site, accessor);
                }
                continue;
            }
            if &*spelling == "builtins"
                && let Some(owner) = tree.parent(node)
                && let Node::Attribute {
                    value,
                    attr,
                    ctx: Ctx::Load,
                } = tree.node(owner)
                && *value == node
                && let Some(accessor) = namespace_accessor(attr)
            {
                self.namespace_builtin_use(owner, site, accessor);
                continue;
            }
            if &*spelling == "importlib.import_module" {
                if let Some(call) = site.parent
                    && let Some((func, args, _)) = call_parts(tree, call)
                    && func == node
                {
                    let key = args.first().copied();
                    self.module_value_use(call, site, key, None);
                    self.guarded_import(
                        site,
                        key.map_or(NameArg::Absent, NameArg::Expr),
                        Some(call),
                    );
                }
                continue;
            }
            let mut value = node;
            let mut spelling: String = spelling.into();
            while let Some(owner) = tree.parent(value)
                && let Node::Attribute {
                    value: subject,
                    attr,
                    ctx: Ctx::Load,
                } = tree.node(owner)
                && *subject == value
                && !tree.parent(owner).is_some_and(|call| {
                    call_parts(tree, call).is_some_and(|(func, _, _)| func == owner)
                })
            {
                spelling = format!("{spelling}.{attr}");
                value = owner;
            }
            if is_hook_object(&spelling) {
                continue;
            }
            self.module_value_use(value, site, None, Some(&spelling));
        }
        let hook_names: HashSet<Box<str>> = self
            .references
            .iter()
            .filter(|(_, spelling)| is_hook_object(spelling))
            .map(|(name, _)| name.clone())
            .collect();
        if !hook_names.is_empty() {
            for &site in &names {
                let id = name_id(tree, site.node).expect("name sites hold names");
                if hook_names.contains(id) {
                    let spelling = self.references[id].clone();
                    self.import_hook_use(site, &spelling);
                }
            }
        }
        if self.has_star_import {
            for &site in &names {
                if let Some(parent) = site.parent
                    && let Node::AugAssign { target, op, .. } = tree.node(parent)
                    && *target == site.node
                {
                    self.star_hook_use(site, inplace_method(*op));
                }
            }
        }
    }

    fn star_receiver_root(&self, mut node: NodeId) -> Option<NodeId> {
        if !self.has_star_import {
            return None;
        }
        let tree = self.tree;
        while let Node::Attribute { value, .. } | Node::Subscript { value, .. } = tree.node(node) {
            node = *value;
        }
        if let Some((func, _, _)) = call_parts(tree, node)
            && let Node::Attribute { value, attr, .. } = tree.node(func)
            && &**attr == "get"
        {
            return self.star_receiver_root(*value);
        }
        matches!(tree.node(node), Node::Name { .. }).then_some(node)
    }

    fn visit_star_hook_mutation(&mut self, site: Site) {
        let tree = self.tree;
        let (value, method): (NodeId, &str) = match tree.node(site.node) {
            Node::Subscript { value, ctx, .. } => match ctx {
                Ctx::Store => (*value, "__setitem__"),
                Ctx::Del => (*value, "__delitem__"),
                Ctx::Load => return,
            },
            Node::Attribute { value, attr, .. }
                if site.parent.is_some_and(|parent| {
                    call_parts(tree, parent).is_some_and(|(func, _, _)| func == site.node)
                }) =>
            {
                (*value, attr)
            }
            _ => return,
        };
        // A local binding can still receive the imported object as an argument.
        if self.star_receiver_root(value).is_some() {
            self.star_hook_use(
                Site {
                    node: value,
                    parent: Some(site.node),
                    grandparent: site.parent,
                    ..site
                },
                method,
            );
        }
    }

    fn star_hook_use(&mut self, site: Site, method: &str) {
        for (spelling, kind) in IMPORT_HOOK_OBJECTS {
            if exposes_writer(kind, method) {
                self.import_hook_use(site, spelling);
            }
        }
    }

    fn record(
        &mut self,
        module: Option<Box<str>>,
        name: Option<Box<str>>,
        construct: WriteConstruct,
        site: Site,
        extra: RecordExtra,
    ) {
        if !site.executing {
            return;
        }
        let line = self.tree.line(extra.node.unwrap_or(site.node));
        let row = WriteRow {
            module,
            name,
            construct,
            line,
            operation: Some(site.node),
            stores_boolean: site.parent.is_some_and(|parent| matches!(
                self.tree.node(parent),
                Node::Assign {targets, value, ..} if targets.contains(&site.node)
                    && matches!(self.tree.node(*value), Node::Constant {value: Constant::True | Constant::False})
            )),
            source_owner: site.source_owner,
            site: extra.site,
            key_bound: extra.key_bound,
            initialized: extra.initialized,
            key_source: extra.key_source,
            borrowed_if: extra.borrowed_if,
            name_premises: extra.name_premises,
        };
        let key = (
            self.tree.source_key(extra.node.unwrap_or(site.node)),
            row.effect_key(),
        );
        match self.write_index.get(&key) {
            Some(&index) => {
                if line < self.writes[index].line {
                    self.writes[index] = row;
                }
            }
            None => {
                self.write_index.insert(key, self.writes.len());
                self.writes.push(row);
            }
        }
    }

    /// One named attribute store: on a local proven to hold a definition, or
    /// on any receiver.
    fn named_member_store(
        &mut self,
        name: Box<str>,
        site: Site,
        receiver: Option<NodeId>,
        name_premises: Option<SetPremises>,
    ) {
        // A store replaces a function's body, whatever made the code object.
        if &*name == "__code__" {
            self.record(
                None,
                None,
                WriteConstruct::Code,
                site,
                RecordExtra::default(),
            );
        }
        let conservative =
            IMPORT_SPEC_ATTRIBUTES.contains(&&*name) || &*name == IMPORT_SPEC_INITIALIZING;
        let construct = if let Some(receiver) = receiver
            && !conservative
            && self.local_definition(receiver)
        {
            WriteConstruct::LocalDefinitionStore
        } else {
            WriteConstruct::MemberStore
        };
        self.record(
            None,
            Some(name),
            construct,
            site,
            RecordExtra {
                name_premises,
                ..RecordExtra::default()
            },
        );
    }

    /// `_member_store`: an attribute write on a receiver that is not a
    /// module reference.
    fn member_store(&mut self, name: NameArg<'_>, site: Site, receiver: Option<NodeId>) {
        match string_spelling(self.tree, name) {
            Spelling::Exact(name) => self.named_member_store(name, site, receiver, None),
            Spelling::OneOf(set) => {
                for name in set.names {
                    self.named_member_store(name, site, receiver, Some(set.premises.clone()));
                }
            }
            spelling => {
                let key_source = match (&spelling, name) {
                    (Spelling::Unknown, NameArg::Expr(node)) => Some(self.tree.source_key(node)),
                    _ => None,
                };
                let key_bound = match spelling {
                    Spelling::Bound(bound) => Some(bound),
                    _ => None,
                };
                self.record(
                    None,
                    None,
                    WriteConstruct::ComputedMemberStore,
                    site,
                    RecordExtra {
                        key_bound,
                        key_source,
                        ..RecordExtra::default()
                    },
                );
            }
        }
    }

    /// `_local_definition`.
    fn local_definition(&mut self, receiver: NodeId) -> bool {
        let tree = self.tree;
        let Some(id) = name_id(tree, receiver) else {
            return false;
        };
        let mut function = None;
        let mut child = receiver;
        let mut current = tree.parent(receiver);
        while let Some(owner) = current {
            match tree.node(owner) {
                Node::FunctionDef { body, .. } => {
                    if body.contains(&child) {
                        function = Some(owner);
                    }
                    break;
                }
                Node::Lambda { .. } | Node::ClassDef { .. } | Node::Module { .. } => break,
                _ => {}
            }
            child = owner;
            current = tree.parent(owner);
        }
        let Some(function) = function else {
            return false;
        };
        let key = (function, Box::<str>::from(id));
        if let Some(&known) = self.local_definitions.get(&key) {
            return known;
        }
        let known = self.binds_only_definitions(function, id);
        self.local_definitions.insert(key, known);
        known
    }

    /// `_binds_only_definitions`.
    fn binds_only_definitions(&self, function: NodeId, name: &str) -> bool {
        let tree = self.tree;
        let mut definitions = 0;
        for node in tree.walk(function) {
            if node == function {
                continue;
            }
            match tree.node(node) {
                Node::Arg { arg, .. } if &**arg == name => return false,
                Node::Global { names } | Node::Nonlocal { names }
                    if names.iter().any(|item| &**item == name) =>
                {
                    return false;
                }
                Node::FunctionDef {
                    name: defined,
                    decorator_list,
                    ..
                } => {
                    if &**defined != name {
                        continue;
                    }
                    if !decorator_list.is_empty()
                        || statement_function(tree, node) != Some(function)
                    {
                        return false;
                    }
                    definitions += 1;
                    continue;
                }
                Node::ClassDef {
                    name: defined,
                    decorator_list,
                    bases,
                    keywords,
                    ..
                } => {
                    if &**defined != name {
                        continue;
                    }
                    let plain =
                        decorator_list.is_empty() && bases.is_empty() && keywords.is_empty();
                    if !plain || statement_function(tree, node) != Some(function) {
                        return false;
                    }
                    definitions += 1;
                    continue;
                }
                Node::Name {
                    id,
                    ctx: ctx @ (Ctx::Store | Ctx::Del),
                } => {
                    if &**id != name {
                        continue;
                    }
                    if matches!(ctx, Ctx::Store)
                        && let Some(assign) = tree.parent(node)
                        && let Node::Assign { targets, value, .. } = tree.node(assign)
                        && targets.as_slice() == [node]
                        && matches!(tree.node(*value), Node::Lambda { .. })
                        && statement_function(tree, assign) == Some(function)
                    {
                        definitions += 1;
                        continue;
                    }
                    return false;
                }
                _ => {}
            }
            if Self::other_bindings(tree, node)
                .iter()
                .any(|bound| &**bound == name)
            {
                return false;
            }
        }
        definitions > 0
    }

    /// `_other_bindings`: names bound by an import, an except clause or a
    /// match pattern.
    fn other_bindings(tree: &Tree, node: NodeId) -> Vec<Box<str>> {
        match tree.node(node) {
            Node::Import { names, .. } | Node::ImportFrom { names, .. } => names
                .iter()
                .map(|&alias| tree.import_binding(alias).into())
                .collect(),
            Node::ExceptHandler {
                name: Some(name), ..
            }
            | Node::MatchAs {
                name: Some(name), ..
            }
            | Node::MatchStar { name: Some(name) }
            | Node::MatchMapping {
                rest: Some(name), ..
            } => vec![name.clone()],
            _ => Vec::new(),
        }
    }

    fn reflects_own_namespace(&mut self, node: NodeId) {
        let line = self.tree.line(node).max(1);
        if self.own_reflection_line == 0 || line < self.own_reflection_line {
            self.own_reflection_line = line;
        }
        self.reaches_own_namespace(node);
    }

    fn reaches_own_namespace(&mut self, node: NodeId) {
        let line = self.tree.line(node).max(1);
        if self.own_namespace_line == 0 || line < self.own_namespace_line {
            self.own_namespace_line = line;
        }
    }

    fn reflection_use(&mut self, site: Site, module: Option<Box<str>>) {
        let (value, parent, grandparent) = Self::consumer(self.tree, site);
        if !self.dunder_only_use(value, parent, grandparent, true) {
            self.record(
                module,
                None,
                WriteConstruct::Reflection,
                site,
                RecordExtra::default(),
            );
        }
    }

    fn code_use(&mut self, site: Site) {
        let (value, parent, grandparent) = Self::consumer(self.tree, site);
        // `type(code)` answers the class of the code object and keeps nothing.
        let class_read = parent
            .and_then(|parent| call_parts(self.tree, parent))
            .is_some_and(|(func, args, keywords)| {
                args == [value]
                    && keywords.is_empty()
                    && name_id(self.tree, func) == Some("type")
                    && self.resolves_to_builtin(func)
            });
        if !class_read && !self.code_metadata_use(value, parent, grandparent, true) {
            self.record(
                None,
                None,
                WriteConstruct::Code,
                site,
                RecordExtra::default(),
            );
        }
    }

    /// `_code_metadata_use`.
    fn code_metadata_use(
        &self,
        value: NodeId,
        parent: Option<NodeId>,
        _grandparent: Option<NodeId>,
        alias: bool,
    ) -> bool {
        let tree = self.tree;
        let Some(parent) = parent else {
            return false;
        };
        match tree.node(parent) {
            Node::Expr { .. } => true,
            Node::Attribute {
                value: subject,
                attr,
                ctx,
            } if *subject == value => {
                matches!(ctx, Ctx::Load)
                    && (&**attr == "__class__"
                        || (attr.starts_with("co_")
                            && !CODE_YIELDING_ATTRIBUTES.contains(&&**attr)))
            }
            Node::Return { .. } => {
                let mut scope = tree.parent(parent);
                while let Some(current) = scope
                    && !matches!(
                        tree.node(current),
                        Node::FunctionDef { .. } | Node::Lambda { .. }
                    )
                {
                    scope = tree.parent(current);
                }
                scope.is_some_and(|scope| {
                    matches!(tree.node(scope), Node::FunctionDef { name, .. } if CODE_ATTRIBUTES.contains(&&**name))
                })
            }
            Node::Compare { ops, .. } => {
                ops.iter().all(|op| matches!(op, CmpOp::Is | CmpOp::IsNot))
            }
            Node::If { test, .. } | Node::While { test, .. } | Node::IfExp { test, .. }
                if *test == value =>
            {
                true
            }
            Node::UnaryOp {
                op: UnaryOp::Not, ..
            } => true,
            Node::Call { func, args, .. }
                if name_id(tree, *func) == Some("getattr")
                    && args.len() >= 2
                    && args[0] == value =>
            {
                literal_string(tree, Some(args[1])).is_some_and(|attribute| {
                    attribute.starts_with("co_") && !CODE_YIELDING_ATTRIBUTES.contains(&attribute)
                })
            }
            Node::Assign {
                targets,
                value: assigned,
                ..
            } if alias && *assigned == value && targets.len() == 1 => {
                match name_id(tree, targets[0]) {
                    Some(target) => {
                        self.alias_only_used_as(parent, target, Use::CodeMetadata, false)
                    }
                    None => false,
                }
            }
            _ => false,
        }
    }

    fn module_declarations(&mut self) -> &lexical::Declarations {
        if self.module_declarations.is_none() {
            let tree = self.tree;
            let body = match tree.node(Tree::ROOT) {
                Node::Module { body } => body.clone(),
                _ => Vec::new(),
            };
            let empty: [Box<str>; 0] = [];
            self.module_declarations = Some(lexical::scope_declarations(
                tree,
                &body,
                &empty,
                self.annotation_execution,
            ));
        }
        self.module_declarations.as_ref().expect("computed above")
    }

    /// `_resolves_to_builtin`.
    fn resolves_to_builtin(&mut self, node: NodeId) -> bool {
        let tree = self.tree;
        let name = name_id(tree, node).expect("a name load");
        let mut child = node;
        let mut scope = tree.parent(node);
        while let Some(current) = scope {
            match tree.node(current) {
                Node::FunctionDef { body, args, .. } if body.contains(&child) => {
                    let parameters = lexical::parameter_names(tree, *args);
                    let declarations = lexical::scope_declarations(
                        tree,
                        body,
                        &parameters,
                        self.annotation_execution,
                    );
                    if declarations.globals.contains(name) {
                        break;
                    }
                    if declarations.bound.contains(name) || declarations.nonlocals.contains(name) {
                        return false;
                    }
                }
                Node::Lambda { args, body }
                    if *body == child
                        && lexical::parameter_names(tree, *args)
                            .iter()
                            .any(|param| &**param == name) =>
                {
                    return false;
                }
                _ => {}
            }
            child = current;
            scope = tree.parent(current);
        }
        !self.module_declarations().bound.contains(name)
    }

    /// Follow the capability, not its spelling. Reading metadata through
    /// a saved factory or frame is no more a locals write than the same
    /// read on a fresh call. A capture, indirect call or unclassified use
    /// exposes the frame. Reassignments and loops join all local uses.
    fn namespace_source_use(&mut self, site: Site, source: NamespaceSource) {
        // Private execution selects a registry body by a runtime value.
        // Its globals belong to that execution, even when the ordinary
        // import already ran. Until a target is proved, any admitted body
        // can be selected. The returned mapping need not escape for the
        // second execution to overwrite the first execution's cells.
        if source == NamespaceSource::PrivateExecution {
            self.record(
                None,
                None,
                WriteConstruct::Reflection,
                site,
                RecordExtra::default(),
            );
            return;
        }
        if self.target < TargetMinor::Py313 {
            return;
        }
        let tree = self.tree;
        let mut pending = vec![(site.node, source)];
        let mut visited = HashSet::new();
        while let Some((value, kind)) = pending.pop() {
            let Some(parent) = tree.parent(value) else {
                continue;
            };
            if !visited.insert((value, kind)) {
                continue;
            }
            if kind != NamespaceSource::Callback {
                match tree.node(parent) {
                    Node::Expr { .. } => continue,
                    Node::Compare { .. } if mapping_observation(tree, value, Some(parent)) => {
                        continue;
                    }
                    Node::Assign {
                        targets,
                        value: rhs,
                        ..
                    } if *rhs == value && targets.len() == 1 => {
                        if let Some(name) = name_id(tree, targets[0])
                            && self.mapping_flow().local_consumers(
                                tree,
                                parent,
                                name,
                                kind,
                                &mut pending,
                            )
                        {
                            continue;
                        }
                    }
                    Node::Call { func, .. }
                        if kind == NamespaceSource::Factory && *func == value =>
                    {
                        pending.push((parent, NamespaceSource::Link));
                        continue;
                    }
                    Node::Call {
                        func,
                        args,
                        keywords,
                    } if args.first() == Some(&value)
                        && keywords.is_empty()
                        && name_id(tree, *func).is_some()
                        && self.resolves_to_builtin(*func) =>
                    {
                        let identity = name_id(tree, *func)
                            .and_then(builtin_identity)
                            .map(|(identity, _)| identity);
                        if identity == Some(PythonIdentity::BUILTIN_CALLABLE) && args.len() == 1 {
                            continue;
                        }
                        if identity == Some(PythonIdentity::BUILTIN_GETATTR)
                            && kind != NamespaceSource::Factory
                            && (args
                                .get(1)
                                .is_some_and(|&key| literal_string(tree, Some(key)).is_some())
                                || !self.escape_writes(self.site(parent)))
                        {
                            continue;
                        }
                    }
                    // Attribute reads have their own consumers. A link to
                    // another frame starts its own traversal.
                    Node::Attribute {
                        value: receiver,
                        ctx: Ctx::Load,
                        ..
                    } if kind != NamespaceSource::Factory && *receiver == value => continue,
                    // Forwarding the frame of a suspended activation does
                    // not select the locals of its caller. An access to
                    // its locals or a back-link is inventoried separately.
                    Node::Return { .. } if kind == NamespaceSource::Suspension => continue,
                    _ => {}
                }
            }
            self.record(
                None,
                None,
                WriteConstruct::FrameLocals,
                site,
                RecordExtra::default(),
            );
            return;
        }
    }

    /// An unknown attribute being returned is not evidence of a store.
    /// Preserve item writes and bound mutators, including local aliases.
    /// Escaping frames and escaped getter functions are handled at source.
    fn computed_proxy_use(&mut self, site: Site) {
        let tree = self.tree;
        let (value, parent, _) = Self::consumer(tree, site);
        let Some(parent) = parent else { return };
        let mutates = match tree.node(parent) {
            Node::Subscript {
                value: subject,
                ctx,
                ..
            } => *subject == value && !matches!(ctx, Ctx::Load),
            Node::Attribute {
                value: subject,
                attr,
                ..
            } => *subject == value && mapping_write_scope(attr).is_some(),
            Node::Assign { .. } => self.escape_keys(site).is_some_and(|keys| !keys.is_empty()),
            _ => false,
        };
        if mutates {
            self.frame_locals_use(site);
        }
    }

    /// Follow the selected attribute to its consumer, including imported getters.
    fn getter_use(&mut self, site: Site, args: &[NodeId]) {
        let tree = self.tree;
        if args.len() < 2 || args[..2].iter().any(|&arg| is_starred(tree, arg)) {
            if args.iter().any(|&arg| is_starred(tree, arg)) {
                self.frame_locals_use(site);
            }
            return;
        }
        let attribute = literal_string(tree, Some(args[1]));
        let (_, receiver) = self.module_receiver(args[0]);
        let module = receiver.as_deref();
        let spelling = string_spelling(tree, NameArg::Expr(args[1]));
        match spelling {
            Spelling::Exact(name) => {
                if let Some(source) = namespace_source(module, &name) {
                    self.namespace_source_use(site, source);
                }
                if attribute.is_none() && name.as_ref() == FRAME_LOCALS {
                    self.frame_locals_use(site);
                }
            }
            other => {
                // A computed selector can acquire any admitted member of
                // this provider. Use the same effects as an exact lookup.
                if let Some(module) = module {
                    for &member in namespace_members(module) {
                        if !matches!(&other, Spelling::Bound(bound) if !bound.admits(member))
                            && let Some(effect) = namespace_source(Some(module), member)
                        {
                            self.namespace_source_use(site, effect);
                        }
                    }
                }
                if !matches!(other,Spelling::Bound(bound) if !bound.admits(FRAME_LOCALS)) {
                    self.computed_proxy_use(site);
                }
            }
        }
        match attribute {
            Some(attribute) if GLOBALS_ATTRIBUTES.contains(&attribute) => {
                self.namespace_use(site, None)
            }
            Some(attribute) if CODE_ATTRIBUTES.contains(&attribute) => self.code_use(site),
            Some("__dict__") => {
                let (is_module, module) = self.module_receiver(args[0]);
                if is_module {
                    self.namespace_use(site, module);
                }
            }
            Some(crate::module_names::MODULE_BUILTINS) => {
                self.namespace_use(site, Some("builtins".into()))
            }
            _ if attribute.is_none_or(|attribute| namespace_accessor(attribute).is_some()) => {
                let (is_module, module) = self.module_receiver(args[0]);
                if is_module && module.as_deref() == Some("builtins") {
                    self.escaped_frame_reader(site);
                }
            }
            _ => {}
        }
    }

    fn namespace_builtin_use(&mut self, value: NodeId, site: Site, builtin: PythonIdentity) {
        let tree = self.tree;
        if let Some(call) = tree.parent(value)
            && let Some((func, args, keywords)) = call_parts(tree, call)
            && func == value
        {
            let parent = tree.parent(call);
            let call_site = Site {
                node: call,
                parent,
                grandparent: parent.and_then(|node| tree.parent(node)),
                ..site
            };
            if builtin == PythonIdentity::BUILTIN_GETATTR {
                self.getter_use(call_site, args);
                return;
            }
            if !args.is_empty() || !keywords.is_empty() {
                if builtin == PythonIdentity::BUILTIN_VARS {
                    self.escaped_namespace_builtin(site);
                }
                return;
            }
            if builtin == PythonIdentity::BUILTIN_GLOBALS || site.module_scope {
                self.reaches_own_namespace(call);
                self.own_namespace_use(call_site);
            }
            return;
        }
        // The result of an escaped getter is no longer visible here. A
        // consumer can ask it for the frame proxy and write through it.
        if builtin == PythonIdentity::BUILTIN_GETATTR {
            self.record(
                None,
                None,
                WriteConstruct::FrameLocals,
                site,
                RecordExtra::default(),
            );
            return;
        }
        if builtin == PythonIdentity::BUILTIN_GLOBALS {
            self.escaped_namespace_builtin(site);
        } else {
            self.escaped_frame_reader(site);
        }
    }

    /// An escaped `locals` or `vars`: a call without operands returns the
    /// calling frame's own mapping, a class body's dictionary included.
    fn escaped_frame_reader(&mut self, site: Site) {
        self.escaped_namespace_builtin(site);
        self.record(
            None,
            None,
            WriteConstruct::FrameLocals,
            site,
            RecordExtra::default(),
        );
    }

    /// A namespace builtin whose result this traversal cannot follow (an
    /// escaped `vars`/`globals`/`locals`, or `vars(x)` through an alias):
    /// the mapping it returns belongs to an unknown module and its uses are
    /// unknown. It is a read by identity and a writer of any name of any
    /// module.
    fn escaped_namespace_builtin(&mut self, site: Site) {
        for construct in [WriteConstruct::Reflection, WriteConstruct::Namespace] {
            self.record(None, None, construct, site, RecordExtra::default());
        }
    }

    /// `_module_value_use`.
    fn module_value_use(
        &mut self,
        value: NodeId,
        site: Site,
        key: Option<NodeId>,
        module: Option<&str>,
    ) {
        let borrows = self.module_borrow_requirements(value, 0);
        if borrows.as_ref().is_some_and(Vec::is_empty) {
            return;
        }
        let borrowed_if = borrows.unwrap_or_default();
        let tree = self.tree;
        if module.is_none() && key.is_some_and(|key| name_id(tree, key) == Some("__name__")) {
            self.record(
                None,
                None,
                WriteConstruct::OwnModuleEscape,
                site,
                RecordExtra {
                    borrowed_if,
                    ..RecordExtra::default()
                },
            );
        } else {
            let module = match module {
                Some(module) => Some(module.into()),
                None => literal_module_name(tree, key, self.target),
            };
            self.record(
                module,
                None,
                WriteConstruct::ModuleEscape,
                site,
                RecordExtra {
                    borrowed_if,
                    ..RecordExtra::default()
                },
            );
        }
    }

    /// `_module_borrow_requirements`: `Some(empty)` keeps the value local,
    /// `None` is an unconditional escape.
    fn module_borrow_requirements(
        &self,
        value: NodeId,
        depth: u32,
    ) -> Option<Vec<BorrowRequirement>> {
        let tree = self.tree;
        let parent = tree.parent(value)?;
        match tree.node(parent) {
            Node::Attribute {
                value: subject,
                ctx,
                ..
            } if *subject == value => {
                if depth > 0 && matches!(ctx, Ctx::Store | Ctx::Del) {
                    None
                } else {
                    Some(Vec::new())
                }
            }
            Node::Expr { .. } => Some(Vec::new()),
            Node::Assert { test, .. } if *test == value => Some(Vec::new()),
            Node::Compare {
                left,
                ops,
                comparators,
            } => {
                let position = std::iter::once(*left)
                    .chain(comparators.iter().copied())
                    .position(|operand| operand == value)?;
                let start = position.saturating_sub(1);
                let end = (position + 1).min(ops.len());
                ops[start..end]
                    .iter()
                    .all(|op| matches!(op, CmpOp::Is | CmpOp::IsNot))
                    .then(Vec::new)
            }
            Node::Call { func, .. } if *func == value => Some(Vec::new()),
            Node::If { test, .. } | Node::While { test, .. } | Node::IfExp { test, .. }
                if *test == value =>
            {
                Some(Vec::new())
            }
            Node::IfExp { .. } | Node::BoolOp { .. } => {
                if depth < ESCAPE_ALIAS_DEPTH {
                    self.module_borrow_requirements(parent, depth + 1)
                } else {
                    None
                }
            }
            Node::UnaryOp {
                op: UnaryOp::Not, ..
            } => Some(Vec::new()),
            Node::Call { args, .. } if args.contains(&value) => {
                let position = args.iter().position(|&argument| argument == value)?;
                Some(vec![(tree.source_key(parent), position as u32)])
            }
            Node::Assign {
                targets,
                value: assigned,
                ..
            } if *assigned == value && targets.len() == 1 && depth < ESCAPE_ALIAS_DEPTH => {
                let target = name_id(tree, targets[0])?;
                self.alias_borrow_requirements(target, parent, depth + 1)
            }
            _ => None,
        }
    }

    /// `_alias_borrow_requirements`.
    fn alias_borrow_requirements(
        &self,
        name: &str,
        binding: NodeId,
        depth: u32,
    ) -> Option<Vec<BorrowRequirement>> {
        let tree = self.tree;
        let mut scope = tree.parent(binding);
        while let Some(current) = scope {
            match tree.node(current) {
                Node::FunctionDef { .. } | Node::Lambda { .. } | Node::Module { .. } => break,
                Node::ClassDef { .. } => return None,
                _ => scope = tree.parent(current),
            }
        }
        let scope = scope.filter(|&scope| is_function(tree, scope))?;
        let mut borrows: BTreeSet<BorrowRequirement> = BTreeSet::new();
        for node in tree.walk(scope) {
            match tree.node(node) {
                Node::Global { names } | Node::Nonlocal { names }
                    if names.iter().any(|item| &**item == name) =>
                {
                    return None;
                }
                Node::Name { id, ctx } if &**id == name => {
                    let mut owner = tree.parent(node);
                    while let Some(current) = owner
                        && !matches!(
                            tree.node(current),
                            Node::FunctionDef { .. } | Node::Lambda { .. } | Node::ClassDef { .. }
                        )
                    {
                        owner = tree.parent(current);
                    }
                    if owner != Some(scope) {
                        return None;
                    }
                    if matches!(ctx, Ctx::Load) {
                        borrows.extend(self.module_borrow_requirements(node, depth)?);
                    }
                }
                _ => {}
            }
        }
        Some(borrows.into_iter().collect())
    }

    /// `_dunder_only_use`.
    fn dunder_only_use(
        &self,
        value: NodeId,
        parent: Option<NodeId>,
        grandparent: Option<NodeId>,
        alias: bool,
    ) -> bool {
        let tree = self.tree;
        let dunder = |node: Option<NodeId>| literal_string(tree, node).is_some_and(is_dunder);
        let Some(parent) = parent else {
            return false;
        };
        match tree.node(parent) {
            Node::Expr { .. } => true,
            Node::Subscript {
                value: subject,
                slice,
                ctx,
            } if *subject == value => matches!(ctx, Ctx::Load) && dunder(Some(*slice)),
            Node::Attribute {
                value: subject,
                attr,
                ..
            } if *subject == value => grandparent.is_some_and(|grandparent| {
                call_parts(tree, grandparent).is_some_and(|(func, args, _)| {
                    func == parent
                        && matches!(&**attr, "get" | "__contains__" | "__getitem__")
                        && !args.is_empty()
                        && dunder(Some(args[0]))
                })
            }),
            Node::Compare {
                left,
                ops,
                comparators,
            } => {
                if ops.iter().all(|op| matches!(op, CmpOp::Is | CmpOp::IsNot)) {
                    return true;
                }
                ops.len() == 1
                    && matches!(ops[0], CmpOp::In | CmpOp::NotIn)
                    && comparators[0] == value
                    && dunder(Some(*left))
            }
            Node::Assign {
                targets,
                value: assigned,
                ..
            } if alias && *assigned == value && targets.len() == 1 => {
                match name_id(tree, targets[0]) {
                    Some(target) => self.alias_only_used_as(parent, target, Use::DunderOnly, true),
                    None => false,
                }
            }
            _ => false,
        }
    }

    /// `_alias_only_used_as`.
    fn alias_only_used_as(
        &self,
        assign: NodeId,
        name: &str,
        use_: Use,
        single_store: bool,
    ) -> bool {
        let tree = self.tree;
        let mut scope = tree.parent(assign);
        while let Some(current) = scope {
            match tree.node(current) {
                Node::FunctionDef { .. } => break,
                Node::ClassDef { .. } | Node::Lambda { .. } | Node::Module { .. } => return false,
                _ => scope = tree.parent(current),
            }
        }
        let Some(scope) = scope else {
            return false;
        };
        let mut stores = 0;
        for node in tree.walk(scope) {
            match tree.node(node) {
                Node::Global { names } | Node::Nonlocal { names }
                    if names.iter().any(|item| &**item == name) =>
                {
                    return false;
                }
                Node::Name { id, ctx } if &**id == name => {
                    if !matches!(ctx, Ctx::Load) {
                        stores += 1;
                        continue;
                    }
                    let parent = tree.parent(node);
                    let grandparent = parent.and_then(|parent| tree.parent(parent));
                    let allowed = match use_ {
                        Use::DunderOnly => self.dunder_only_use(node, parent, grandparent, false),
                        Use::CodeMetadata => {
                            self.code_metadata_use(node, parent, grandparent, false)
                        }
                    };
                    if !allowed {
                        return false;
                    }
                }
                _ => {}
            }
        }
        stores == 1 || (!single_store && stores > 0)
    }

    /// `_reference`: the dotted spelling of a module reference expression.
    fn reference(&self, node: NodeId) -> Option<String> {
        match self.tree.node(node) {
            Node::Name { id, .. } => {
                if &**id == crate::module_names::MODULE_BUILTINS {
                    return Some("builtins".into());
                }
                self.references.get(id).map(|spelling| spelling.to_string())
            }
            Node::Attribute { value, attr, .. } => {
                let base = self.reference(*value)?;
                Some(format!("{base}.{attr}"))
            }
            _ => None,
        }
    }

    /// `_module_receiver`: whether `node` evaluates to a module, and its
    /// spelling if known.
    fn module_receiver(&self, node: NodeId) -> (bool, Option<Box<str>>) {
        let tree = self.tree;
        if let Some(root) = self.star_receiver_root(node)
            && !self.star_local_names.contains(&root)
        {
            return (true, None);
        }
        if let Some(reference) = self.reference(node) {
            return (true, Some(reference.into()));
        }
        if let Node::Subscript {
            value,
            slice,
            ctx: Ctx::Load,
        } = tree.node(node)
            && self.reference(*value).as_deref() == Some("sys.modules")
        {
            return (true, literal_module_name(tree, Some(*slice), self.target));
        }
        if let Some((func, args, _)) = call_parts(tree, node)
            && let Node::Attribute { value, attr, .. } = tree.node(func)
            && &**attr == "get"
            && self.reference(*value).as_deref() == Some("sys.modules")
            && !args.is_empty()
        {
            return (true, literal_module_name(tree, Some(args[0]), self.target));
        }
        // An `import_module` result is the module its name imports: a
        // positional literal names it; a keyword, starred or relative name
        // (resolved against a run-time package) may be any module.
        if let Some((func, args, _)) = call_parts(tree, node)
            && self.reference(func).as_deref() == Some("importlib.import_module")
        {
            return (
                true,
                literal_module_name(tree, args.first().copied(), self.target),
            );
        }
        (false, None)
    }

    /// `_visit_attribute`.
    fn visit_attribute(&mut self, site: Site) {
        let tree = self.tree;
        let node = site.node;
        let Node::Attribute { value, attr, ctx } = tree.node(node) else {
            return;
        };
        let (value, attr, ctx) = (*value, &**attr, *ctx);
        let parent_call = site.parent.and_then(|parent| {
            call_parts(tree, parent)
                .filter(|(func, _, _)| *func == node)
                .map(|_| parent)
        });
        if matches!(ctx, Ctx::Store | Ctx::Del) {
            if attr == crate::module_names::MODULE_BUILTINS
                && site.parent.is_some_and(|parent| {
                    matches!(tree.node(parent), Node::AugAssign { target, .. } if *target == node)
                })
            {
                self.namespace_use(site, Some("builtins".into()));
            }
            let (is_module, module) = self.module_receiver(value);
            if is_module {
                let name = (!matches!(attr, "__class__" | "__dict__")).then(|| attr.into());
                self.record(
                    module,
                    name,
                    WriteConstruct::Attribute,
                    site,
                    RecordExtra::default(),
                );
            } else {
                self.member_store(NameArg::Literal(attr), site, Some(value));
            }
            return;
        }
        let module = name_id(tree, value).and_then(|name| self.references.get(name));
        if let Some(source) = namespace_source(module.map(AsRef::as_ref), attr) {
            self.namespace_source_use(site, source);
        }
        if attr == "FunctionType"
            && self.reference(value).as_deref() == Some("types")
            && parent_call.is_some()
        {
            self.record(
                None,
                None,
                WriteConstruct::Code,
                site,
                RecordExtra::default(),
            );
        }
        if attr == "import_module"
            && self.reference(value).as_deref() == Some("importlib")
            && let Some(call) = parent_call
        {
            let key = call_parts(tree, call).and_then(|(_, args, _)| args.first().copied());
            self.module_value_use(call, site, key, None);
            self.guarded_import(site, key.map_or(NameArg::Absent, NameArg::Expr), Some(call));
        }
        if attr == "__dict__" {
            let (is_module, module) = self.module_receiver(value);
            if is_module {
                self.namespace_use(site, module);
            }
        } else if attr == crate::module_names::MODULE_BUILTINS {
            self.namespace_use(site, Some("builtins".into()));
        } else if GLOBALS_ATTRIBUTES.contains(&attr) {
            self.namespace_use(site, None);
        } else if CODE_ATTRIBUTES.contains(&attr) {
            self.code_use(site);
        } else if attr == FRAME_LOCALS {
            self.frame_locals_use(site);
        } else if attr == "__setattr__" || attr == "__delattr__" {
            if let Some(call) = parent_call {
                let (is_module, module) = self.module_receiver(value);
                let (_, args, _) = call_parts(tree, call).expect("a call");
                if is_module {
                    let name = literal_string(tree, args.first().copied()).map(Box::from);
                    self.record(
                        module,
                        name,
                        WriteConstruct::Setattr,
                        site,
                        RecordExtra {
                            node: Some(call),
                            ..RecordExtra::default()
                        },
                    );
                } else {
                    let unbound = args.len() >= if attr == "__setattr__" { 3 } else { 2 };
                    let index = usize::from(unbound);
                    let name =
                        if args.len() <= index || args.iter().any(|&arg| is_starred(tree, arg)) {
                            NameArg::Absent
                        } else {
                            NameArg::Expr(args[index])
                        };
                    self.member_store(name, site, None);
                }
            }
        } else if HOOK_ATTRIBUTES.contains(&attr)
            && let Some(spelling) = self.reference(node)
            && is_hook_object(&spelling)
        {
            self.import_hook_use(site, &spelling);
        }
    }

    /// `_visit_call`.
    fn visit_call(&mut self, site: Site) {
        if !site.executing {
            return;
        }
        let tree = self.tree;
        let node = site.node;
        let Some((func_node, args, _)) = call_parts(tree, node) else {
            return;
        };
        let Some(func) = name_id(tree, func_node) else {
            return;
        };
        match func {
            "getattr" => self.getter_use(site, args),
            "setattr" | "delattr" if !args.is_empty() => {
                let (is_module, module) = self.module_receiver(args[0]);
                let name = if args.len() > 1 && !args[..2].iter().any(|&arg| is_starred(tree, arg))
                {
                    NameArg::Expr(args[1])
                } else {
                    NameArg::Absent
                };
                if is_module {
                    let (names, name_premises) = match string_spelling(tree, name) {
                        Spelling::Exact(name) => (vec![Some(name)], None),
                        Spelling::OneOf(set) => (
                            set.names.into_iter().map(Some).collect(),
                            Some(set.premises),
                        ),
                        Spelling::Bound(_) | Spelling::Unknown => (vec![None], None),
                    };
                    for spelled in names {
                        self.record(
                            module.clone(),
                            spelled,
                            WriteConstruct::Setattr,
                            site,
                            RecordExtra {
                                name_premises: name_premises.clone(),
                                ..RecordExtra::default()
                            },
                        );
                    }
                } else {
                    self.member_store(name, site, Some(args[0]));
                }
            }
            "vars" if !args.is_empty() => {
                let (is_module, module) = self.module_receiver(args[0]);
                if is_module {
                    self.namespace_use(site, module);
                }
            }
            "globals" | "vars" | "locals" if args.is_empty() => {
                if func == "globals" && self.own_namespace_delete(site) {
                    return;
                }
                if func == "globals" || site.module_scope {
                    self.reaches_own_namespace(node);
                    self.own_namespace_use(site);
                }
            }
            "__import__" if self.resolves_to_builtin(func_node) => {
                let key = args.first().copied().map_or(NameArg::Absent, NameArg::Expr);
                self.guarded_import(site, key, None);
            }
            "exec" | "eval" if args.len() < 2 => self.reflects_own_namespace(node),
            _ => {}
        }
    }

    /// Record a module-scope `globals()` call that is a row of the
    /// own-namespace effect table with a finite key set. Its names are
    /// initialization writes, as for any immediate item write.
    fn own_namespace_delete(&mut self, site: Site) -> bool {
        let tree = self.tree;
        if !site.module_scope || !site.executing || site.callback_deferred {
            return false;
        }
        let Some(statement) = site.grandparent.and_then(|call| tree.parent(call)) else {
            return false;
        };
        let Some(row) =
            own_namespace_delete(tree, statement).filter(|row| row.globals == site.node)
        else {
            return false;
        };
        let Some(names) = string_set(tree, row.key) else {
            return false;
        };
        self.initializer_write(site.node, Some(names.names.clone()));
        self.own_namespace_deletes.push(OwnNamespaceDeleteRow {
            statement: tree.source_key(statement),
            line: tree.line(statement).max(1),
            names,
        });
        true
    }

    /// `_consumer`: the expression as its consumer sees it.
    fn consumer(tree: &Tree, site: Site) -> (NodeId, Option<NodeId>, Option<NodeId>) {
        if let Some(parent) = site.parent
            && matches!(tree.node(parent), Node::Starred { .. })
        {
            return (parent, site.grandparent, None);
        }
        (site.node, site.parent, site.grandparent)
    }

    /// `_reads_whole`: a builtin the call resolves to, past every binding
    /// that could shadow it, only reads the mapping.
    fn reads_whole(&mut self, value: NodeId, parent: Option<NodeId>) -> bool {
        let tree = self.tree;
        if mapping_observation(tree, value, parent) {
            return true;
        }
        // Use the same resolution and argument proof for a direct mapping
        // as for its aliases and forwarded parameters.
        parent.is_some_and(|call| {
            call_parts(tree, call).is_some()
                && !self.mapping_flow().escape_writes(tree, value, parent)
        })
    }

    /// `_item_write` with its literal key.
    fn item_write_literal(&mut self, site: Site) -> (bool, Option<Box<str>>) {
        let (writes, key) = self.item_write(site);
        (writes, literal_string(self.tree, key).map(Box::from))
    }

    /// `_item_write`: (writes, the key expression).
    fn item_write(&mut self, site: Site) -> (bool, Option<NodeId>) {
        let tree = self.tree;
        let (value, parent, grandparent) = Self::consumer(tree, site);
        let Some(parent_id) = parent else {
            return (true, None);
        };
        match tree.node(parent_id) {
            Node::Expr { .. } => return (false, None),
            Node::Subscript {
                value: subject,
                slice,
                ctx,
            } if *subject == value => {
                if matches!(ctx, Ctx::Load) {
                    return (false, None);
                }
                return (true, Some(*slice));
            }
            Node::Attribute {
                value: subject,
                attr,
                ..
            } if *subject == value => {
                if let Some(grandparent) = grandparent
                    && let Some((func, args, _)) = call_parts(tree, grandparent)
                    && func == parent_id
                {
                    if mapping_read(attr) {
                        return (false, None);
                    }
                    if mapping_write_scope(attr) == Some(MappingWriteScope::Key) {
                        return (true, args.first().copied());
                    }
                }
                return (true, None);
            }
            _ => {}
        }
        if self.reads_whole(value, parent) {
            return (false, None);
        }
        (true, None)
    }

    /// `_namespace_use`.
    fn namespace_use(&mut self, site: Site, module: Option<Box<str>>) {
        self.reflection_use(site, module.clone());
        let (writes, _) = self.item_write(site);
        if !writes {
            return;
        }
        let tree = self.tree;
        let (value, parent, _) = Self::consumer(tree, site);
        if let Some(parent) = parent
            && let Some((func, args, _)) = call_parts(tree, parent)
            && let Node::Attribute { attr, .. } = tree.node(func)
            && mapping_write_scope(attr) == Some(MappingWriteScope::Update)
            && args.first() == Some(&value)
            && let Some(keys) = literal_mapping_update_keys(tree, parent, true)
        {
            for key in keys {
                self.record(
                    module.clone(),
                    Some(key),
                    WriteConstruct::Namespace,
                    site,
                    RecordExtra::default(),
                );
            }
            self.record(
                module,
                None,
                WriteConstruct::Namespace,
                site,
                RecordExtra {
                    borrowed_if: vec![(tree.source_key(parent), 0)],
                    ..RecordExtra::default()
                },
            );
            return;
        }
        for sink in self.mapping_flow().sinks_for(tree, value, parent) {
            let (consumer, set) = match sink.effect(tree) {
                MappingUse::Read(..) => continue,
                MappingUse::Write(consumer, set) => (consumer, set),
                MappingUse::Forward(call, position) => {
                    self.record(
                        module.clone(),
                        None,
                        WriteConstruct::Forward { position },
                        site,
                        RecordExtra {
                            site: Some(WriteSite::Mapping(call)),
                            ..RecordExtra::default()
                        },
                    );
                    continue;
                }
                MappingUse::Escape(consumer) => (consumer, None),
            };
            let mut emit = |name, premises| {
                self.record(
                    module.clone(),
                    name,
                    WriteConstruct::Namespace,
                    site,
                    RecordExtra {
                        site: Some(WriteSite::Mapping(consumer)),
                        name_premises: premises,
                        ..RecordExtra::default()
                    },
                )
            };
            match set {
                None => emit(None, None),
                Some(set) => {
                    for name in set.names {
                        emit(
                            Some(name),
                            (!set.premises.is_unconditional()).then(|| set.premises.clone()),
                        );
                    }
                }
            }
        }
    }

    fn mapping_flow(&mut self) -> &MappingFlow<'t> {
        if self.mapping_flow.is_none() {
            self.mapping_flow = Some(MappingFlow::new(self.tree));
        }
        self.mapping_flow.as_ref().expect("built above")
    }

    fn escape_writes(&mut self, site: Site) -> bool {
        let tree = self.tree;
        let (value, parent, _) = Self::consumer(tree, site);
        self.mapping_flow().escape_writes(tree, value, parent)
    }

    fn escape_keys(&mut self, site: Site) -> Option<BTreeSet<Box<str>>> {
        let tree = self.tree;
        let (value, parent, _) = Self::consumer(tree, site);
        self.mapping_flow().escape_keys(tree, value, parent)
    }

    /// `_frame_locals_use`.
    fn frame_locals_use(&mut self, site: Site) {
        let (writes, name) = self.item_write_literal(site);
        if writes && name.is_none() && !self.escape_writes(site) {
            return;
        }
        if writes {
            self.record(
                None,
                None,
                WriteConstruct::FrameLocals,
                site,
                RecordExtra::default(),
            );
        }
    }

    fn initializer_write(&mut self, mapping: NodeId, names: Option<BTreeSet<Box<str>>>) {
        self.initializer_writes.push(InitializerWrite {
            mapping: self.tree.source_key(mapping),
            names,
        });
    }

    /// `_own_namespace_use`.
    fn own_namespace_use(&mut self, site: Site) {
        let tree = self.tree;
        let (writes, name) = self.item_write_literal(site);
        if !writes {
            return;
        }
        if !site.callback_deferred {
            let (value, parent, grandparent) = Self::consumer(tree, site);
            let immediate = parent.is_some_and(|parent| match tree.node(parent) {
                Node::Subscript {
                    value: subject,
                    ctx: Ctx::Store | Ctx::Del,
                    ..
                } => *subject == value,
                Node::Attribute {
                    value: subject,
                    attr,
                    ..
                } => {
                    *subject == value
                        && grandparent.is_some_and(|grandparent| {
                            call_parts(tree, grandparent).is_some_and(|(func, _, _)| func == parent)
                        })
                        && mapping_write_scope(attr).is_some()
                }
                _ => false,
            });
            if immediate {
                let names = match name {
                    Some(name) => Some(BTreeSet::from([name])),
                    None => self.escape_keys(site),
                };
                self.initializer_write(site.node, names);
                return;
            }
        }
        if let Some(name) = name {
            self.own_names.insert(name);
            return;
        }
        // A forwarded writer needs a graph binding proof. A rebound alias
        // joins loads from different definitions, so it cannot bound the keys
        // of this acquisition either. Read-only escapes need neither proof.
        if self.escape_writes(site) {
            let (value, parent, _) = Self::consumer(tree, site);
            let bounded = match parent.map(|id| tree.node(id)) {
                Some(Node::Call { .. }) => false,
                Some(Node::Assign {
                    targets,
                    value: rhs,
                    ..
                }) if *rhs == value && targets.len() == 1 => {
                    let flow = self.mapping_flow();
                    flow.scope(targets[0])
                        .and_then(|scope| flow.scope_bindings.get(&scope))
                        .and_then(|names| names.get(name_id(tree, targets[0])?))
                        == Some(&1)
                }
                _ => true,
            };
            if !bounded {
                self.reflects_own_namespace(site.node);
                return;
            }
        }
        match self.escape_keys(site) {
            None => self.reflects_own_namespace(site.node),
            Some(keys) => self.own_names.extend(keys),
        }
    }

    /// `_import_hook_use`.
    fn import_hook_use(&mut self, site: Site, spelling: &str) {
        let tree = self.tree;
        let (value, parent, grandparent) = Self::consumer(tree, site);
        let modules = spelling == "sys.modules";
        if let Some(parent_id) = parent {
            match tree.node(parent_id) {
                Node::Subscript {
                    value: subject,
                    slice,
                    ctx,
                } if *subject == value => {
                    if matches!(ctx, Ctx::Load) {
                        if modules {
                            self.module_value_use(parent_id, site, Some(*slice), None);
                        }
                        return;
                    }
                    if modules {
                        self.record_import_binding(site, NameArg::Expr(*slice));
                        return;
                    }
                }
                Node::Attribute {
                    value: subject,
                    attr,
                    ..
                } if *subject == value => {
                    if let Some(call) = grandparent
                        && let Some((func, args, keywords)) = call_parts(tree, call)
                        && func == parent_id
                    {
                        if !(exposes_writer(BuiltinContainer::List, attr)
                            || exposes_writer(BuiltinContainer::Dict, attr))
                        {
                            if modules && &**attr == "get" {
                                self.module_value_use(call, site, args.first().copied(), None);
                            }
                            return;
                        }
                        if modules {
                            if mapping_write_scope(attr) == Some(MappingWriteScope::Key) {
                                let key =
                                    args.first().copied().map_or(NameArg::Absent, NameArg::Expr);
                                self.record_import_binding(site, key);
                            } else if matches!(&**attr, "update" | "__ior__" | "__init__") {
                                for &argument in args {
                                    self.record_import_binding_mapping(site, argument);
                                }
                                for &keyword in keywords {
                                    match keyword_parts(tree, keyword) {
                                        (None, mapping) => {
                                            self.record_import_binding_mapping(site, mapping)
                                        }
                                        (Some(arg), _) => {
                                            self.record_import_binding(site, NameArg::Literal(arg))
                                        }
                                    }
                                }
                            } else {
                                self.record_import_binding(site, NameArg::Absent);
                            }
                            return;
                        }
                    }
                }
                _ => {
                    if self.reads_whole(value, parent) {
                        return;
                    }
                }
            }
        }
        if modules {
            self.record_import_binding(site, NameArg::Absent);
            return;
        }
        let (module, name) = spelling.rsplit_once('.').unwrap_or(("", spelling));
        self.record(
            Some(module.into()),
            Some(name.into()),
            WriteConstruct::ImportHooks,
            site,
            RecordExtra::default(),
        );
    }

    fn record_import_binding_mapping(&mut self, site: Site, mapping: NodeId) {
        let tree = self.tree;
        if let Node::Dict { keys, .. } = tree.node(mapping) {
            for key in keys.clone() {
                self.record_import_binding(site, key.map_or(NameArg::Absent, NameArg::Expr));
            }
        } else {
            self.record_import_binding(site, NameArg::Absent);
        }
    }

    /// `_record_import_binding`.
    fn record_import_binding(&mut self, site: Site, key: NameArg<'_>) {
        let tree = self.tree;
        let (value, parent, grandparent) = Self::consumer(tree, site);
        let operation = match parent {
            Some(parent_id) if matches!(tree.node(parent_id), Node::Subscript { value: subject, .. } if *subject == value) => {
                parent_id
            }
            _ => match grandparent {
                Some(call)
                    if call_parts(tree, call).is_some_and(|(func, _, _)| Some(func) == parent) =>
                {
                    call
                }
                _ => site.node,
            },
        };
        let binding = WriteSite::ImportBinding(tree.source_key(operation));
        let spelled = string_spelling(tree, key);
        let key_source = match (&spelled, key) {
            (Spelling::Unknown | Spelling::OneOf(_), NameArg::Expr(node)) => {
                Some(tree.source_key(node))
            }
            _ => None,
        };
        let (name, key_bound) = match spelled {
            Spelling::Exact(name) => (Some(name), None),
            Spelling::Bound(bound) => (None, Some(bound)),
            // Neither row carries the set's premises: unwired (no site).
            Spelling::OneOf(_) | Spelling::Unknown => (None, None),
        };
        self.record(
            Some("sys.modules".into()),
            name,
            WriteConstruct::ImportBinding,
            site,
            RecordExtra {
                site: Some(binding),
                key_source,
                key_bound,
                ..RecordExtra::default()
            },
        );
    }

    /// `_guarded`: a handler in the node's own scope can swallow its failure.
    fn guarded(&self, node: NodeId) -> bool {
        let tree = self.tree;
        let mut child = node;
        let mut current = tree.parent(node);
        while let Some(owner) = current {
            match tree.node(owner) {
                Node::FunctionDef { .. } | Node::Lambda { .. } | Node::Module { .. } => break,
                Node::Try { handlers, body, .. } => {
                    if !handlers.is_empty() && body.contains(&child) {
                        return true;
                    }
                }
                Node::With { body, .. } if body.contains(&child) => return true,
                _ => {}
            }
            child = owner;
            current = tree.parent(owner);
        }
        false
    }

    /// `_guarded_import`.
    fn guarded_import(&mut self, site: Site, key: NameArg<'_>, node: Option<NodeId>) {
        let at = node.unwrap_or(site.node);
        if !site.executing || !self.guarded(at) {
            return;
        }
        let (module, key_bound) = match string_spelling(self.tree, key) {
            Spelling::Exact(name) => (Some(name), None),
            Spelling::Bound(bound) => (None, Some(bound)),
            // Neither row carries the set's premises: unwired (no site).
            Spelling::OneOf(_) | Spelling::Unknown => (None, None),
        };
        let initialized = self.initialized_before(at);
        self.record(
            module,
            None,
            WriteConstruct::GuardedImport,
            site,
            RecordExtra {
                node,
                key_bound,
                initialized,
                ..RecordExtra::default()
            },
        );
    }

    /// `_initialized_before`: modules whose bodies completed whenever `node`
    /// runs.
    fn initialized_before(&mut self, node: NodeId) -> Vec<Box<str>> {
        let tree = self.tree;
        if self.initialized_at.is_none() {
            let mut at = HashMap::new();
            let mut done: BTreeSet<Box<str>> = BTreeSet::new();
            if let Node::Module { body } = tree.node(Tree::ROOT) {
                for &statement in body {
                    at.insert(statement, done.iter().cloned().collect::<Vec<_>>());
                    let names: Vec<String> = match tree.node(statement) {
                        Node::Import { names, .. } => names
                            .iter()
                            .filter_map(|&alias| match tree.node(alias) {
                                Node::Alias { name, .. } => Some(name.to_string()),
                                _ => None,
                            })
                            .collect(),
                        Node::ImportFrom { module, level, .. }
                            if module.as_deref() != Some("__future__") =>
                        {
                            absolute_module(module.as_deref().unwrap_or(""), *level, self.package)
                                .into_iter()
                                .collect()
                        }
                        _ => continue,
                    };
                    for name in names {
                        let parts: Vec<&str> = name.split('.').collect();
                        for end in 1..=parts.len() {
                            done.insert(parts[..end].join(".").into());
                        }
                    }
                }
            }
            self.initialized_at = Some(at);
        }
        let mut statement = node;
        while let Some(parent) = tree.parent(statement)
            && parent != Tree::ROOT
        {
            statement = parent;
        }
        self.initialized_at
            .as_ref()
            .expect("computed above")
            .get(&statement)
            .cloned()
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy)]
enum Use {
    DunderOnly,
    CodeMetadata,
}

/// `_source_order`.
fn source_order(row: &WriteRow) -> impl Ord + '_ {
    (
        row.line,
        row.module.as_deref().unwrap_or(""),
        row.name.as_deref().unwrap_or(""),
        row.construct.name(),
        row.source_owner,
        row.site,
        row.key_source,
        row.key_bound
            .as_ref()
            .map(|bound| (&*bound.prefix, &*bound.suffix, bound.minimum)),
        &row.borrowed_if,
    )
}

/// Summarize a canonical tree (`python_namespace_summary`); `package`
/// resolves its relative imports.
///
/// Requires: `tree` is canonical ([`crate::canonical::canonicalize`]) and
/// admitted for `target`.
pub fn namespace_summary(
    tree: &Tree,
    package: Option<&str>,
    target: TargetMinor,
) -> NamespaceSummary {
    let mut collector = Collector::new(tree, package, target);
    collector.collect();
    let mut foreign_writes = collector.writes;
    foreign_writes.sort_by(|left, right| source_order(left).cmp(&source_order(right)));
    let mut own_namespace_deletes = collector.own_namespace_deletes;
    own_namespace_deletes.sort_by_key(|row| row.statement);
    NamespaceSummary {
        initializer_writes: collector.initializer_writes,
        own_names: (collector.own_reflection_line == 0).then_some(collector.own_names),
        foreign_writes,
        own_reflection_line: collector.own_reflection_line,
        own_namespace_line: collector.own_namespace_line,
        own_namespace_deletes,
    }
}

/// Whoever receives `locals` or `vars` can call it without operands and
/// write the calling frame, a class body's dictionary included. `globals`
/// never answers with a frame's locals.
#[test]
fn an_escaped_frame_reader_is_a_frame_locals_writer() {
    use crate::closed_world::program::ProgramSource;
    for (text, writes) in [
        ("hook(locals)\n", true),
        ("hook(vars)\n", true),
        ("hook(globals)\n", false),
    ] {
        let source = ProgramSource::parse(text, TargetMinor::Py315).unwrap();
        let summary = namespace_summary(source.tree(), None, TargetMinor::Py315);
        assert_eq!(
            summary
                .foreign_writes
                .iter()
                .any(|row| matches!(row.construct, WriteConstruct::FrameLocals)),
            writes,
            "{text}"
        );
    }
}

#[test]
fn forwarded_mapping_keeps_the_writer_keys_until_an_opaque_use() {
    use crate::closed_world::program::ProgramSource;
    for (effect, expected) in [
        (
            "alias.setdefault('a', 0)\n    mapping['b'] = 1",
            vec![Some("a"), Some("b")],
        ),
        ("alias[key] = 1", vec![None]),
        (
            "alias['a'] = 0\n    unknown(mapping)",
            vec![None, Some("a")],
        ),
    ] {
        let text = format!(
            "def sink(mapping):\n    alias = mapping\n    {effect}\ndef caller(frame):\n    ns = frame.f_globals\n    sink(ns)\n"
        );
        let source = ProgramSource::parse(&text, TargetMinor::Py312).unwrap();
        let summary = namespace_summary(source.tree(), None, TargetMinor::Py312);
        let mut names = summary
            .foreign_writes
            .iter()
            .filter(|row| {
                matches!(
                    row.construct,
                    WriteConstruct::Namespace | WriteConstruct::Forward { .. }
                )
            })
            .map(|row| row.name.as_deref())
            .collect::<Vec<_>>();
        names.sort_unstable();
        assert_eq!(names, expected, "{effect}");
        let tree = source.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!()
        };
        let effects = MappingFlow::new(tree).parameter(body[0], 0).unwrap();
        for row in summary.foreign_writes.iter().filter(|row| {
            matches!(
                row.construct,
                WriteConstruct::Namespace | WriteConstruct::Forward { .. }
            )
        }) {
            assert!(effects.iter().any(|effect| match effect {
                MappingUse::Write(site, _)
                | MappingUse::Forward(site, _)
                | MappingUse::Escape(site) => Some(WriteSite::Mapping(*site)) == row.site,
                MappingUse::Read(..) => false,
            }));
        }
    }
    let source = ProgramSource::parse(
        "def inspect(d):\n    a=d.get('first')\n    b=d['second']\n    return (a,b)\n",
        TargetMinor::Py312,
    )
    .unwrap();
    let tree = source.tree();
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        unreachable!()
    };
    let effects = MappingFlow::new(tree).parameter(body[0], 0).unwrap();
    let reads = effects
        .iter()
        .map(|effect| match effect {
            MappingUse::Read(_, Some(keys)) => keys.exact_name(),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(reads, [Some("first"), Some("second")]);
}
