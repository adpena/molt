//! A module's syntax tree in CPython's `ast` shape, stored in one arena.
//!
//! Molt's analyses are specified against CPython's `ast` module: node kinds,
//! field order, which nodes carry positions, and the positions themselves
//! (1-based lines, UTF-8 byte columns). Source keys
//! (`(line, col, end_line, end_col, kind)`) cross the boundary to the Python
//! analyses that still match them against CPython trees, so they must be
//! exact. `lower` builds this tree from Ruff's AST; the CPython differential
//! (`tests/test_molt_discovery_syntax.py`) proves the shape and every
//! position against each target minor's own `ast`.
//!
//! Nodes are addressed by dense [`NodeId`]s in creation (pre-order) order.
//! Parent links and positions are parallel arrays.

use ruff_python_ast::{BoolOp, CmpOp, ConversionFlag, Operator, UnaryOp};

use crate::PythonString;
use crate::value::{PyInt, Scalar};

/// A node of one module's tree. Dense, assigned in pre-order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub u32);

impl NodeId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// CPython's location attributes: 1-based lines, UTF-8 byte columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Position {
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

/// `ast.expr_context`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ctx {
    Load,
    Store,
    Del,
}

/// The value of an `ast.Constant`.
#[derive(Clone, Debug)]
pub enum Constant {
    Str(PythonString),
    Bytes(Box<[u8]>),
    Int(PyInt),
    Float(f64),
    Complex(f64, f64),
    True,
    False,
    None,
    Ellipsis,
}

impl Constant {
    /// The Python type name, as `type(value).__name__` spells it.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Str(_) => "str",
            Self::Bytes(_) => "bytes",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Complex(..) => "complex",
            Self::True | Self::False => "bool",
            Self::None => "NoneType",
            Self::Ellipsis => "ellipsis",
        }
    }

    /// The scalar `StaticExpressionResult.scalar` folds; `None` for the
    /// `Ellipsis` singleton, which is no scalar.
    pub fn scalar(&self) -> Option<Scalar> {
        Some(match self {
            Self::Str(value) => Scalar::Str(value.clone()),
            Self::Bytes(value) => Scalar::Bytes(value.clone()),
            Self::Int(value) => Scalar::Int(value.clone()),
            Self::Float(value) => Scalar::Float(*value),
            Self::Complex(real, imag) => Scalar::Complex(*real, *imag),
            Self::True => Scalar::Bool(true),
            Self::False => Scalar::Bool(false),
            Self::None => Scalar::None,
            Self::Ellipsis => return None,
        })
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => value.as_utf8(),
            _ => None,
        }
    }
}

/// One node, with the fields of the CPython class of the same name.
/// Child references are [`NodeId`]s; identifiers are owned strings.
#[derive(Clone, Debug)]
pub enum Node {
    Module {
        body: Vec<NodeId>,
    },
    FunctionDef {
        is_async: bool,
        name: Box<str>,
        args: NodeId,
        body: Vec<NodeId>,
        decorator_list: Vec<NodeId>,
        returns: Option<NodeId>,
        type_params: Vec<NodeId>,
    },
    ClassDef {
        name: Box<str>,
        bases: Vec<NodeId>,
        keywords: Vec<NodeId>,
        body: Vec<NodeId>,
        decorator_list: Vec<NodeId>,
        type_params: Vec<NodeId>,
    },
    Return {
        value: Option<NodeId>,
    },
    Delete {
        targets: Vec<NodeId>,
    },
    /// `annotation` is not a field: canonicalization keeps a function-local
    /// annotated assignment's annotation here, off the tree (CPython's
    /// `ANNOTATION` attribute in `python_canonical_ast`).
    Assign {
        targets: Vec<NodeId>,
        value: NodeId,
        annotation: Option<NodeId>,
    },
    TypeAlias {
        name: NodeId,
        type_params: Vec<NodeId>,
        value: NodeId,
    },
    AugAssign {
        target: NodeId,
        op: Operator,
        value: NodeId,
    },
    AnnAssign {
        target: NodeId,
        annotation: NodeId,
        value: Option<NodeId>,
        simple: bool,
    },
    For {
        is_async: bool,
        target: NodeId,
        iter: NodeId,
        body: Vec<NodeId>,
        orelse: Vec<NodeId>,
    },
    While {
        test: NodeId,
        body: Vec<NodeId>,
        orelse: Vec<NodeId>,
    },
    If {
        test: NodeId,
        body: Vec<NodeId>,
        orelse: Vec<NodeId>,
    },
    With {
        is_async: bool,
        items: Vec<NodeId>,
        body: Vec<NodeId>,
    },
    Match {
        subject: NodeId,
        cases: Vec<NodeId>,
    },
    Raise {
        exc: Option<NodeId>,
        cause: Option<NodeId>,
    },
    Try {
        is_star: bool,
        body: Vec<NodeId>,
        handlers: Vec<NodeId>,
        orelse: Vec<NodeId>,
        finalbody: Vec<NodeId>,
    },
    Assert {
        test: NodeId,
        msg: Option<NodeId>,
    },
    Import {
        names: Vec<NodeId>,
        is_lazy: bool,
    },
    ImportFrom {
        module: Option<Box<str>>,
        names: Vec<NodeId>,
        level: u32,
        is_lazy: bool,
    },
    Global {
        names: Vec<Box<str>>,
    },
    Nonlocal {
        names: Vec<Box<str>>,
    },
    Expr {
        value: NodeId,
    },
    Pass,
    Break,
    Continue,
    BoolOp {
        op: BoolOp,
        values: Vec<NodeId>,
    },
    NamedExpr {
        target: NodeId,
        value: NodeId,
    },
    BinOp {
        left: NodeId,
        op: Operator,
        right: NodeId,
    },
    UnaryOp {
        op: UnaryOp,
        operand: NodeId,
    },
    Lambda {
        args: NodeId,
        body: NodeId,
    },
    IfExp {
        test: NodeId,
        body: NodeId,
        orelse: NodeId,
    },
    Dict {
        keys: Vec<Option<NodeId>>,
        values: Vec<NodeId>,
    },
    Set {
        elts: Vec<NodeId>,
    },
    ListComp {
        elt: NodeId,
        generators: Vec<NodeId>,
    },
    SetComp {
        elt: NodeId,
        generators: Vec<NodeId>,
    },
    DictComp {
        key: NodeId,
        value: Option<NodeId>,
        generators: Vec<NodeId>,
    },
    GeneratorExp {
        elt: NodeId,
        generators: Vec<NodeId>,
    },
    Await {
        value: NodeId,
    },
    Yield {
        value: Option<NodeId>,
    },
    YieldFrom {
        value: NodeId,
    },
    Compare {
        left: NodeId,
        ops: Vec<CmpOp>,
        comparators: Vec<NodeId>,
    },
    Call {
        func: NodeId,
        args: Vec<NodeId>,
        keywords: Vec<NodeId>,
    },
    FormattedValue {
        value: NodeId,
        conversion: ConversionFlag,
        format_spec: Option<NodeId>,
    },
    Interpolation {
        value: NodeId,
        text: Box<str>,
        conversion: ConversionFlag,
        format_spec: Option<NodeId>,
    },
    JoinedStr {
        values: Vec<NodeId>,
    },
    TemplateStr {
        values: Vec<NodeId>,
    },
    Constant {
        value: Constant,
    },
    Attribute {
        value: NodeId,
        attr: Box<str>,
        ctx: Ctx,
    },
    Subscript {
        value: NodeId,
        slice: NodeId,
        ctx: Ctx,
    },
    Starred {
        value: NodeId,
        ctx: Ctx,
    },
    Name {
        id: Box<str>,
        ctx: Ctx,
    },
    List {
        elts: Vec<NodeId>,
        ctx: Ctx,
    },
    Tuple {
        elts: Vec<NodeId>,
        ctx: Ctx,
    },
    Slice {
        lower: Option<NodeId>,
        upper: Option<NodeId>,
        step: Option<NodeId>,
    },
    Comprehension {
        target: NodeId,
        iter: NodeId,
        ifs: Vec<NodeId>,
        is_async: bool,
    },
    ExceptHandler {
        type_: Option<NodeId>,
        name: Option<Box<str>>,
        body: Vec<NodeId>,
    },
    Arguments {
        posonlyargs: Vec<NodeId>,
        args: Vec<NodeId>,
        vararg: Option<NodeId>,
        kwonlyargs: Vec<NodeId>,
        kw_defaults: Vec<Option<NodeId>>,
        kwarg: Option<NodeId>,
        defaults: Vec<NodeId>,
    },
    Arg {
        arg: Box<str>,
        annotation: Option<NodeId>,
    },
    Keyword {
        arg: Option<Box<str>>,
        value: NodeId,
    },
    Alias {
        name: Box<str>,
        asname: Option<Box<str>>,
    },
    WithItem {
        context_expr: NodeId,
        optional_vars: Option<NodeId>,
    },
    MatchCase {
        pattern: NodeId,
        guard: Option<NodeId>,
        body: Vec<NodeId>,
    },
    MatchValue {
        value: NodeId,
    },
    MatchSingleton {
        value: Constant,
    },
    MatchSequence {
        patterns: Vec<NodeId>,
    },
    MatchMapping {
        keys: Vec<NodeId>,
        patterns: Vec<NodeId>,
        rest: Option<Box<str>>,
    },
    MatchClass {
        cls: NodeId,
        patterns: Vec<NodeId>,
        kwd_attrs: Vec<Box<str>>,
        kwd_patterns: Vec<NodeId>,
    },
    MatchStar {
        name: Option<Box<str>>,
    },
    MatchAs {
        pattern: Option<NodeId>,
        name: Option<Box<str>>,
    },
    MatchOr {
        patterns: Vec<NodeId>,
    },
    TypeVar {
        name: Box<str>,
        bound: Option<NodeId>,
        default_value: Option<NodeId>,
    },
    ParamSpec {
        name: Box<str>,
        default_value: Option<NodeId>,
    },
    TypeVarTuple {
        name: Box<str>,
        default_value: Option<NodeId>,
    },
}

/// Project the CPython class of a node. Both the typed protocol and
/// source locations use this exhaustive dispatch. A second argument gives
/// the CPython spelling when it differs from the variant identifier.
#[macro_export]
macro_rules! syntax_node_class {
    ($node:expr, $project:ident) => {{
        use $crate::Node as SyntaxNode;
        match $node {
            SyntaxNode::Module { .. } => $project!(Module),
            SyntaxNode::FunctionDef {
                is_async: false, ..
            } => $project!(FunctionDef),
            SyntaxNode::FunctionDef { is_async: true, .. } => $project!(AsyncFunctionDef),
            SyntaxNode::ClassDef { .. } => $project!(ClassDef),
            SyntaxNode::Return { .. } => $project!(Return),
            SyntaxNode::Delete { .. } => $project!(Delete),
            SyntaxNode::Assign { .. } => $project!(Assign),
            SyntaxNode::TypeAlias { .. } => $project!(TypeAlias),
            SyntaxNode::AugAssign { .. } => $project!(AugAssign),
            SyntaxNode::AnnAssign { .. } => $project!(AnnAssign),
            SyntaxNode::For {
                is_async: false, ..
            } => $project!(For),
            SyntaxNode::For { is_async: true, .. } => $project!(AsyncFor),
            SyntaxNode::While { .. } => $project!(While),
            SyntaxNode::If { .. } => $project!(If),
            SyntaxNode::With {
                is_async: false, ..
            } => $project!(With),
            SyntaxNode::With { is_async: true, .. } => $project!(AsyncWith),
            SyntaxNode::Match { .. } => $project!(Match),
            SyntaxNode::Raise { .. } => $project!(Raise),
            SyntaxNode::Try { is_star: false, .. } => $project!(Try),
            SyntaxNode::Try { is_star: true, .. } => $project!(TryStar),
            SyntaxNode::Assert { .. } => $project!(Assert),
            SyntaxNode::Import { .. } => $project!(Import),
            SyntaxNode::ImportFrom { .. } => $project!(ImportFrom),
            SyntaxNode::Global { .. } => $project!(Global),
            SyntaxNode::Nonlocal { .. } => $project!(Nonlocal),
            SyntaxNode::Expr { .. } => $project!(Expr),
            SyntaxNode::Pass => $project!(Pass),
            SyntaxNode::Break => $project!(Break),
            SyntaxNode::Continue => $project!(Continue),
            SyntaxNode::BoolOp { .. } => $project!(BoolOp),
            SyntaxNode::NamedExpr { .. } => $project!(NamedExpr),
            SyntaxNode::BinOp { .. } => $project!(BinOp),
            SyntaxNode::UnaryOp { .. } => $project!(UnaryOp),
            SyntaxNode::Lambda { .. } => $project!(Lambda),
            SyntaxNode::IfExp { .. } => $project!(IfExp),
            SyntaxNode::Dict { .. } => $project!(Dict),
            SyntaxNode::Set { .. } => $project!(Set),
            SyntaxNode::ListComp { .. } => $project!(ListComp),
            SyntaxNode::SetComp { .. } => $project!(SetComp),
            SyntaxNode::DictComp { .. } => $project!(DictComp),
            SyntaxNode::GeneratorExp { .. } => $project!(GeneratorExp),
            SyntaxNode::Await { .. } => $project!(Await),
            SyntaxNode::Yield { .. } => $project!(Yield),
            SyntaxNode::YieldFrom { .. } => $project!(YieldFrom),
            SyntaxNode::Compare { .. } => $project!(Compare),
            SyntaxNode::Call { .. } => $project!(Call),
            SyntaxNode::FormattedValue { .. } => $project!(FormattedValue),
            SyntaxNode::Interpolation { .. } => $project!(Interpolation),
            SyntaxNode::JoinedStr { .. } => $project!(JoinedStr),
            SyntaxNode::TemplateStr { .. } => $project!(TemplateStr),
            SyntaxNode::Constant { .. } => $project!(Constant),
            SyntaxNode::Attribute { .. } => $project!(Attribute),
            SyntaxNode::Subscript { .. } => $project!(Subscript),
            SyntaxNode::Starred { .. } => $project!(Starred),
            SyntaxNode::Name { .. } => $project!(Name),
            SyntaxNode::List { .. } => $project!(List),
            SyntaxNode::Tuple { .. } => $project!(Tuple),
            SyntaxNode::Slice { .. } => $project!(Slice),
            SyntaxNode::Comprehension { .. } => $project!(Comprehension, "comprehension"),
            SyntaxNode::ExceptHandler { .. } => $project!(ExceptHandler),
            SyntaxNode::Arguments { .. } => $project!(Arguments, "arguments"),
            SyntaxNode::Arg { .. } => $project!(Arg, "arg"),
            SyntaxNode::Keyword { .. } => $project!(Keyword, "keyword"),
            SyntaxNode::Alias { .. } => $project!(Alias, "alias"),
            SyntaxNode::WithItem { .. } => $project!(Withitem, "withitem"),
            SyntaxNode::MatchCase { .. } => $project!(MatchCase, "match_case"),
            SyntaxNode::MatchValue { .. } => $project!(MatchValue),
            SyntaxNode::MatchSingleton { .. } => $project!(MatchSingleton),
            SyntaxNode::MatchSequence { .. } => $project!(MatchSequence),
            SyntaxNode::MatchMapping { .. } => $project!(MatchMapping),
            SyntaxNode::MatchClass { .. } => $project!(MatchClass),
            SyntaxNode::MatchStar { .. } => $project!(MatchStar),
            SyntaxNode::MatchAs { .. } => $project!(MatchAs),
            SyntaxNode::MatchOr { .. } => $project!(MatchOr),
            SyntaxNode::TypeVar { .. } => $project!(TypeVar),
            SyntaxNode::ParamSpec { .. } => $project!(ParamSpec),
            SyntaxNode::TypeVarTuple { .. } => $project!(TypeVarTuple),
        }
    }};
}

impl Node {
    /// The CPython class name (`type(node).__name__`).
    pub fn kind(&self) -> &'static str {
        macro_rules! spelling {
            ($class:ident) => {
                stringify!($class)
            };
            ($class:ident, $name:literal) => {
                $name
            };
        }
        crate::syntax_node_class!(self, spelling)
    }

    /// Statement nodes (`isinstance(node, ast.stmt)`).
    pub fn is_stmt(&self) -> bool {
        matches!(
            self,
            Self::FunctionDef { .. }
                | Self::ClassDef { .. }
                | Self::Return { .. }
                | Self::Delete { .. }
                | Self::Assign { .. }
                | Self::TypeAlias { .. }
                | Self::AugAssign { .. }
                | Self::AnnAssign { .. }
                | Self::For { .. }
                | Self::While { .. }
                | Self::If { .. }
                | Self::With { .. }
                | Self::Match { .. }
                | Self::Raise { .. }
                | Self::Try { .. }
                | Self::Assert { .. }
                | Self::Import { .. }
                | Self::ImportFrom { .. }
                | Self::Global { .. }
                | Self::Nonlocal { .. }
                | Self::Expr { .. }
                | Self::Pass
                | Self::Break
                | Self::Continue
        )
    }

    /// Expression nodes (`isinstance(node, ast.expr)`).
    pub fn is_expr(&self) -> bool {
        matches!(
            self,
            Self::BoolOp { .. }
                | Self::NamedExpr { .. }
                | Self::BinOp { .. }
                | Self::UnaryOp { .. }
                | Self::Lambda { .. }
                | Self::IfExp { .. }
                | Self::Dict { .. }
                | Self::Set { .. }
                | Self::ListComp { .. }
                | Self::SetComp { .. }
                | Self::DictComp { .. }
                | Self::GeneratorExp { .. }
                | Self::Await { .. }
                | Self::Yield { .. }
                | Self::YieldFrom { .. }
                | Self::Compare { .. }
                | Self::Call { .. }
                | Self::FormattedValue { .. }
                | Self::Interpolation { .. }
                | Self::JoinedStr { .. }
                | Self::TemplateStr { .. }
                | Self::Constant { .. }
                | Self::Attribute { .. }
                | Self::Subscript { .. }
                | Self::Starred { .. }
                | Self::Name { .. }
                | Self::List { .. }
                | Self::Tuple { .. }
                | Self::Slice { .. }
        )
    }

    /// Visit the child nodes in CPython's field order (`ast.iter_child_nodes`).
    pub fn for_each_child(&self, mut f: impl FnMut(NodeId)) {
        let opt = |child: &Option<NodeId>, f: &mut dyn FnMut(NodeId)| {
            if let Some(child) = child {
                f(*child);
            }
        };
        let f: &mut dyn FnMut(NodeId) = &mut f;
        let all = |children: &[NodeId], f: &mut dyn FnMut(NodeId)| {
            for child in children {
                f(*child);
            }
        };
        match self {
            Self::Module { body } => all(body, f),
            Self::FunctionDef {
                args,
                body,
                decorator_list,
                returns,
                type_params,
                ..
            } => {
                f(*args);
                all(body, f);
                all(decorator_list, f);
                opt(returns, f);
                all(type_params, f);
            }
            Self::ClassDef {
                bases,
                keywords,
                body,
                decorator_list,
                type_params,
                ..
            } => {
                all(bases, f);
                all(keywords, f);
                all(body, f);
                all(decorator_list, f);
                all(type_params, f);
            }
            Self::Return { value } => opt(value, f),
            Self::Delete { targets } => all(targets, f),
            Self::Assign { targets, value, .. } => {
                all(targets, f);
                f(*value);
            }
            Self::TypeAlias {
                name,
                type_params,
                value,
            } => {
                f(*name);
                all(type_params, f);
                f(*value);
            }
            Self::AugAssign { target, value, .. } => {
                f(*target);
                f(*value);
            }
            Self::AnnAssign {
                target,
                annotation,
                value,
                ..
            } => {
                f(*target);
                f(*annotation);
                opt(value, f);
            }
            Self::For {
                target,
                iter,
                body,
                orelse,
                ..
            } => {
                f(*target);
                f(*iter);
                all(body, f);
                all(orelse, f);
            }
            Self::While { test, body, orelse } | Self::If { test, body, orelse } => {
                f(*test);
                all(body, f);
                all(orelse, f);
            }
            Self::With { items, body, .. } => {
                all(items, f);
                all(body, f);
            }
            Self::Match { subject, cases } => {
                f(*subject);
                all(cases, f);
            }
            Self::Raise { exc, cause } => {
                opt(exc, f);
                opt(cause, f);
            }
            Self::Try {
                body,
                handlers,
                orelse,
                finalbody,
                ..
            } => {
                all(body, f);
                all(handlers, f);
                all(orelse, f);
                all(finalbody, f);
            }
            Self::Assert { test, msg } => {
                f(*test);
                opt(msg, f);
            }
            Self::Import { names, .. } | Self::ImportFrom { names, .. } => all(names, f),
            Self::Global { .. }
            | Self::Nonlocal { .. }
            | Self::Pass
            | Self::Break
            | Self::Continue
            | Self::Constant { .. }
            | Self::Name { .. }
            | Self::Alias { .. }
            | Self::MatchSingleton { .. }
            | Self::MatchStar { .. } => {}
            Self::Expr { value }
            | Self::Await { value }
            | Self::YieldFrom { value }
            | Self::MatchValue { value } => f(*value),
            Self::BoolOp { values, .. } => all(values, f),
            Self::NamedExpr { target, value } => {
                f(*target);
                f(*value);
            }
            Self::BinOp { left, right, .. } => {
                f(*left);
                f(*right);
            }
            Self::UnaryOp { operand, .. } => f(*operand),
            Self::Lambda { args, body } => {
                f(*args);
                f(*body);
            }
            Self::IfExp { test, body, orelse } => {
                f(*test);
                f(*body);
                f(*orelse);
            }
            Self::Dict { keys, values } => {
                for key in keys {
                    opt(key, f);
                }
                all(values, f);
            }
            Self::Set { elts } => all(elts, f),
            Self::ListComp { elt, generators }
            | Self::SetComp { elt, generators }
            | Self::GeneratorExp { elt, generators } => {
                f(*elt);
                all(generators, f);
            }
            Self::DictComp {
                key,
                value,
                generators,
            } => {
                f(*key);
                opt(value, f);
                all(generators, f);
            }
            Self::Yield { value } => opt(value, f),
            Self::Compare {
                left, comparators, ..
            } => {
                f(*left);
                all(comparators, f);
            }
            Self::Call {
                func,
                args,
                keywords,
            } => {
                f(*func);
                all(args, f);
                all(keywords, f);
            }
            Self::FormattedValue {
                value, format_spec, ..
            }
            | Self::Interpolation {
                value, format_spec, ..
            } => {
                f(*value);
                opt(format_spec, f);
            }
            Self::JoinedStr { values } | Self::TemplateStr { values } => all(values, f),
            Self::Attribute { value, .. } | Self::Starred { value, .. } => f(*value),
            Self::Subscript { value, slice, .. } => {
                f(*value);
                f(*slice);
            }
            Self::List { elts, .. } | Self::Tuple { elts, .. } => all(elts, f),
            Self::Slice { lower, upper, step } => {
                opt(lower, f);
                opt(upper, f);
                opt(step, f);
            }
            Self::Comprehension {
                target, iter, ifs, ..
            } => {
                f(*target);
                f(*iter);
                all(ifs, f);
            }
            Self::ExceptHandler { type_, body, .. } => {
                opt(type_, f);
                all(body, f);
            }
            Self::Arguments {
                posonlyargs,
                args,
                vararg,
                kwonlyargs,
                kw_defaults,
                kwarg,
                defaults,
            } => {
                all(posonlyargs, f);
                all(args, f);
                opt(vararg, f);
                all(kwonlyargs, f);
                for default in kw_defaults {
                    opt(default, f);
                }
                opt(kwarg, f);
                all(defaults, f);
            }
            Self::Arg { annotation, .. } => opt(annotation, f),
            Self::Keyword { value, .. } => f(*value),
            Self::WithItem {
                context_expr,
                optional_vars,
            } => {
                f(*context_expr);
                opt(optional_vars, f);
            }
            Self::MatchCase {
                pattern,
                guard,
                body,
            } => {
                f(*pattern);
                opt(guard, f);
                all(body, f);
            }
            Self::MatchSequence { patterns } | Self::MatchOr { patterns } => all(patterns, f),
            Self::MatchMapping { keys, patterns, .. } => {
                all(keys, f);
                all(patterns, f);
            }
            Self::MatchClass {
                cls,
                patterns,
                kwd_patterns,
                ..
            } => {
                f(*cls);
                all(patterns, f);
                all(kwd_patterns, f);
            }
            Self::MatchAs { pattern, .. } => opt(pattern, f),
            Self::TypeVar {
                bound,
                default_value,
                ..
            } => {
                opt(bound, f);
                opt(default_value, f);
            }
            Self::ParamSpec { default_value, .. } | Self::TypeVarTuple { default_value, .. } => {
                opt(default_value, f)
            }
        }
    }
}

/// One module's tree.
pub struct Tree {
    pub(crate) nodes: Vec<Node>,
    pub(crate) positions: Vec<Option<Position>>,
    pub(crate) parents: Vec<Option<NodeId>>,
    /// Import aliases whose root binding private-name resolution changed
    /// (`python_import_binding`); see [`crate::canonical`].
    pub(crate) import_bindings: std::collections::HashMap<NodeId, Box<str>>,
    /// Python-visible names of definitions whose lexical binding was mangled.
    pub(crate) definition_names: std::collections::HashMap<NodeId, Box<str>>,
    pub(crate) future_annotations: bool,
    pub(crate) annotation_text: std::collections::HashMap<NodeId, Box<str>>,
}

impl Tree {
    pub const ROOT: NodeId = NodeId(0);

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.index()]
    }

    /// The original Python-visible function or class name, even when its
    /// binding uses a private name.
    pub fn definition_name(&self, id: NodeId) -> Option<&str> {
        if let Some(name) = self.definition_names.get(&id) {
            return Some(name);
        }
        match self.node(id) {
            Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => Some(name),
            _ => None,
        }
    }

    /// A first statement contributes a docstring only if it is a string literal.
    pub fn statement_docstring(&self, statement: NodeId) -> Option<&Constant> {
        let Node::Expr { value } = self.node(statement) else {
            return None;
        };
        match self.node(*value) {
            Node::Constant {
                value: doc @ Constant::Str(_),
            } => Some(doc),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Whether this target's admitted source uses stringized annotations.
    pub fn future_annotations(&self) -> bool {
        self.future_annotations
    }

    /// Canonical spelling generated from the original parsed expression.
    pub fn annotation_text(&self, id: NodeId) -> Option<&str> {
        self.annotation_text.get(&id).map(Box::as_ref)
    }

    pub fn position(&self, id: NodeId) -> Option<Position> {
        self.positions[id.index()]
    }

    /// The node's `lineno`, or 0 when CPython gives the node none.
    pub fn line(&self, id: NodeId) -> u32 {
        self.positions[id.index()].map_or(0, |position| position.line)
    }

    /// `python_import_binding`: the name an `import` alias binds.
    pub fn import_binding(&self, alias: NodeId) -> &str {
        if let Some(binding) = self.import_bindings.get(&alias) {
            return binding;
        }
        match self.node(alias) {
            Node::Alias {
                asname: Some(asname),
                ..
            } => asname,
            Node::Alias { name, .. } => name.split('.').next().unwrap_or(name),
            _ => "",
        }
    }

    /// The binding of an import-all statement, when present.
    pub fn star_import_alias(&self, statement: NodeId) -> Option<NodeId> {
        let Node::ImportFrom { names, .. } = self.node(statement) else {
            return None;
        };
        names
            .iter()
            .copied()
            .find(|&alias| matches!(self.node(alias), Node::Alias { name, .. } if &**name == "*"))
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.parents[id.index()]
    }

    pub fn children(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        self.node(id).for_each_child(|child| out.push(child));
        out
    }

    /// `ast.walk`: breadth-first, the node itself first.
    pub fn walk(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = vec![root];
        let mut next = 0;
        while next < out.len() {
            let id = out[next];
            next += 1;
            self.node(id).for_each_child(|child| out.push(child));
        }
        out
    }

    /// `molt.compiler_analysis.python_source_keys.python_node_source_key`.
    pub fn source_key(&self, id: NodeId) -> SourceKey {
        if let Node::Comprehension {
            target, iter, ifs, ..
        } = self.node(id)
        {
            let start = self.source_key(*target);
            let end = self.source_key(*ifs.last().unwrap_or(iter));
            return SourceKey {
                line: start.line,
                col: start.col,
                end_line: end.end_line,
                end_col: end.end_col,
                kind: "comprehension",
            };
        }
        let kind = self.node(id).kind();
        match self.position(id) {
            Some(position) => SourceKey {
                line: position.line,
                col: position.col,
                end_line: position.end_line,
                end_col: position.end_col,
                kind,
            },
            None => SourceKey {
                line: 0,
                col: 0,
                end_line: 0,
                end_col: 0,
                kind,
            },
        }
    }
}

/// `PythonSourceKey`: a node's location and class name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceKey {
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub kind: &'static str,
}
