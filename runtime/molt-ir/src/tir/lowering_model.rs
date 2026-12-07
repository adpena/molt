//! The lowering model: syntax tree to typed TIR, as data.
//!
//! The Rust frontend emitter reads these tables; it holds no lowering rule of
//! its own. Five families, each a closed type that rustc checks:
//!
//! 1. [`nodes`]: for each [`NodeKind`], the ordered rules ([`NodeRule`]) that
//!    lower it in each [`Role`]. [`nodes::rules`] is an exhaustive match, so a
//!    node kind without rules fails to compile.
//! 2. [`ops`]: [`LoweringOp`], one row per meaning, mapped to an existing
//!    [`OpCode`] and, where the TIR carrier needs it, an [`OpKind`] origin. A
//!    const assertion proves every origin agrees with the op-kind registry.
//! 3. [`refusals`]: [`RefusalKind`], the compile-time errors and warnings the
//!    pinned CPython raises after parsing, with phase, exception, message and
//!    target minors. A missing emitter is a readiness failure, never a row.
//! 4. [`regions`]: ONE region state machine. [`regions::region_exit`] is a
//!    total match over ([`RegionKind`], [`Exit`]).
//! 5. [`binding`]: [`binding::binding_route`] maps the Rust symbol table's
//!    answer (block, scope, context, class view) to a storage route. It
//!    consumes `molt_discovery::symtable`; it re-derives nothing.
//!
//! The emitter crate owns `node_kind(&molt_discovery::tree::Node) -> NodeKind`
//! and the mirrors of `Scope`/`Block`/`Ctx`; each is one exhaustive match, so
//! rustc proves the projection complete. molt-ir takes no dependency on
//! molt-discovery.
//!
//! Semantic oracle: the pinned CPython `Python/codegen.c` (3.13+) and
//! `Python/compile.c` (3.12) for each target minor
//! (`config/cpython_regrtest_sources.toml`), and `Python/symtable.c` for
//! binding. Design: `docs/design/rust_compiler_pipeline.md`, "Porting method".

pub mod binding;
pub mod nodes;
pub mod ops;
pub mod refusals;
pub mod regions;

pub use binding::{BindingBlock, BindingCtx, BindingRule, BindingScope, ClassView, StorageRoute};
pub use nodes::NodeRule;
pub use ops::{Emit, LoweringOp, MissingPrimitive};
pub use refusals::{Phase, RefusalKind, Severity};
pub use regions::{ExcState, Exit, Owned, RegionAction, RegionExit, RegionKind};

#[allow(unused_imports)]
use super::ops::OpCode;
#[allow(unused_imports)]
use crate::OpKind;

/// The discriminant of `molt_discovery::tree::Node` (CPython `ast` classes),
/// in that enum's order. `is_async`, `is_star` and `is_lazy` flags select a
/// [`Form`], not a separate kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeKind {
    Module,
    FunctionDef,
    ClassDef,
    Return,
    Delete,
    Assign,
    TypeAlias,
    AugAssign,
    AnnAssign,
    For,
    While,
    If,
    With,
    Match,
    Raise,
    Try,
    Assert,
    Import,
    ImportFrom,
    Global,
    Nonlocal,
    Expr,
    Pass,
    Break,
    Continue,
    BoolOp,
    NamedExpr,
    BinOp,
    UnaryOp,
    Lambda,
    IfExp,
    Dict,
    Set,
    ListComp,
    SetComp,
    DictComp,
    GeneratorExp,
    Await,
    Yield,
    YieldFrom,
    Compare,
    Call,
    FormattedValue,
    Interpolation,
    JoinedStr,
    TemplateStr,
    Constant,
    Attribute,
    Subscript,
    Starred,
    Name,
    List,
    Tuple,
    Slice,
    Comprehension,
    ExceptHandler,
    Arguments,
    Arg,
    Keyword,
    Alias,
    WithItem,
    MatchCase,
    MatchValue,
    MatchSingleton,
    MatchSequence,
    MatchMapping,
    MatchClass,
    MatchStar,
    MatchAs,
    MatchOr,
    TypeVar,
    ParamSpec,
    TypeVarTuple,
}

impl NodeKind {
    pub const ALL: &'static [Self] = &[
        Self::Module,
        Self::FunctionDef,
        Self::ClassDef,
        Self::Return,
        Self::Delete,
        Self::Assign,
        Self::TypeAlias,
        Self::AugAssign,
        Self::AnnAssign,
        Self::For,
        Self::While,
        Self::If,
        Self::With,
        Self::Match,
        Self::Raise,
        Self::Try,
        Self::Assert,
        Self::Import,
        Self::ImportFrom,
        Self::Global,
        Self::Nonlocal,
        Self::Expr,
        Self::Pass,
        Self::Break,
        Self::Continue,
        Self::BoolOp,
        Self::NamedExpr,
        Self::BinOp,
        Self::UnaryOp,
        Self::Lambda,
        Self::IfExp,
        Self::Dict,
        Self::Set,
        Self::ListComp,
        Self::SetComp,
        Self::DictComp,
        Self::GeneratorExp,
        Self::Await,
        Self::Yield,
        Self::YieldFrom,
        Self::Compare,
        Self::Call,
        Self::FormattedValue,
        Self::Interpolation,
        Self::JoinedStr,
        Self::TemplateStr,
        Self::Constant,
        Self::Attribute,
        Self::Subscript,
        Self::Starred,
        Self::Name,
        Self::List,
        Self::Tuple,
        Self::Slice,
        Self::Comprehension,
        Self::ExceptHandler,
        Self::Arguments,
        Self::Arg,
        Self::Keyword,
        Self::Alias,
        Self::WithItem,
        Self::MatchCase,
        Self::MatchValue,
        Self::MatchSingleton,
        Self::MatchSequence,
        Self::MatchMapping,
        Self::MatchClass,
        Self::MatchStar,
        Self::MatchAs,
        Self::MatchOr,
        Self::TypeVar,
        Self::ParamSpec,
        Self::TypeVarTuple,
    ];
}

/// The evaluation role a node is lowered in. `ast.expr_context` gives
/// Load/Store/Del; the parent rule gives the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// A statement in a suite.
    Statement,
    /// An expression producing a value.
    Load,
    /// An assignment, `for`, `with ... as` or comprehension target.
    Store,
    /// A `del` target.
    Del,
    /// The destination of an augmented assignment: evaluate the receiver
    /// and index once, keep them, and load the current value.
    AugLoad,
    /// Write back to the destination kept by [`Role::AugLoad`].
    AugStore,
    /// A `match` pattern: test the subject, then bind captures.
    Pattern,
    /// A node that only its parent's rule visits (arguments, aliases, items).
    Structural,
}

/// The variant of a node kind that a tree flag selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Form {
    Plain,
    /// `async def`, `async for`, `async with`, async comprehension clause.
    Async,
    /// `try ... except*`.
    Star,
    /// `lazy import` (PEP 810, target 3.15).
    Lazy,
}

/// The typed lexical owner of the code being emitted, from the symbol
/// table's block kind. Replaces the spelled `molt_main` predicate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Owner {
    Any,
    Module,
    Class,
    Function,
    /// Annotation, type-parameter and type-alias scopes.
    Annotation,
}

/// The activation kind of the enclosing function body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Activation {
    Any,
    /// A plain function, lambda or module/class body.
    Plain,
    Generator,
    Coroutine,
    AsyncGenerator,
}

/// Target Python minors a row applies to, as a bit set over 3.12 to 3.15.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Minors(u8);

impl Minors {
    pub const ALL: Self = Self(0b1111);
    pub const NONE: Self = Self(0);
    pub const PY312: Self = Self(0b0001);
    pub const UPTO_312: Self = Self(0b0001);
    pub const UPTO_313: Self = Self(0b0011);
    pub const UPTO_314: Self = Self(0b0111);
    pub const FROM_313: Self = Self(0b1110);
    pub const FROM_314: Self = Self(0b1100);
    pub const FROM_315: Self = Self(0b1000);

    /// Whether the set holds `3.minor`.
    pub const fn contains(self, minor: u8) -> bool {
        minor >= 12 && minor <= 15 && self.0 & (1 << (minor - 12)) != 0
    }
}

/// A child field of a node, named as the CPython `ast` class names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Annotation,
    Args,
    Bases,
    Body,
    Bound,
    Cases,
    Cause,
    Cls,
    Comparators,
    ContextExpr,
    DecoratorList,
    DefaultValue,
    Defaults,
    Elt,
    Elts,
    Exc,
    Finalbody,
    FormatSpec,
    Func,
    Generators,
    Guard,
    Handlers,
    Ifs,
    Items,
    Iter,
    Key,
    Keys,
    KwDefaults,
    Kwarg,
    KwdPatterns,
    Keywords,
    Kwonlyargs,
    Left,
    Lower,
    Msg,
    Name,
    Names,
    Operand,
    OptionalVars,
    Orelse,
    Pattern,
    Patterns,
    Posonlyargs,
    Returns,
    Right,
    Slice,
    Step,
    Subject,
    Target,
    Targets,
    Test,
    Type,
    TypeParams,
    Upper,
    Value,
    Values,
    Vararg,
}

/// An identifier field. Identifiers bind or load through
/// [`binding::binding_route`]; the spelling is only a diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ident {
    /// `FunctionDef.name`, `ClassDef.name`, `ExceptHandler.name`,
    /// `MatchAs.name`, `MatchStar.name`, type-parameter names.
    Name,
    /// `Name.id`.
    Id,
    /// `Arg.arg`.
    Arg,
    /// `Alias.asname`, else the first dotted component of `Alias.name`.
    AliasBinding,
    /// `MatchMapping.rest`.
    Rest,
    /// `Global.names` / `Nonlocal.names`: declarations, no runtime effect.
    Names,
}

/// A structural shape of the node, decidable from the tree alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    /// The rule's target or destination child is a `Name`.
    TargetName,
    TargetAttribute,
    TargetSubscript,
    /// A `Tuple` or `List` target.
    TargetSequence,
    /// `AnnAssign.simple` with a `Name` target.
    SimpleAnnotation,
    /// The optional `value` field is absent.
    NoValue,
    /// The optional `value` field is present.
    HasValue,
    /// A display or target holds a `Starred` element.
    HasStarred,
    /// A `Dict` display holds a `**` entry (key `None`).
    HasDoubleStar,
    /// `Raise` with neither `exc` nor `cause`.
    BareRaise,
    /// `Raise` with a `cause`.
    HasCause,
    /// `ExceptHandler` with no `type`.
    BareHandler,
    /// `ExceptHandler` with a `name`.
    NamedHandler,
    /// `Try` with a non-empty `finalbody`.
    HasFinally,
    /// `Try` with handlers.
    HasHandlers,
    /// `ImportFrom` of `*`.
    StarImport,
    /// `ImportFrom` with `level > 0`.
    RelativeImport,
    /// `Alias.name` is dotted and has no `asname`.
    DottedNoAsname,
    /// `DictComp` whose `value` is absent: `{**m for m in ms}` (PEP 798).
    DictUnpackComprehension,
    /// A comprehension whose element is `Starred` (PEP 798).
    StarredElement,
    /// A `Constant` by its value variant.
    ConstStr,
    ConstBytes,
    /// An `int` constant that fits the inline integer representation.
    ConstIntSmall,
    /// An `int` constant outside the inline representation.
    ConstIntWide,
    ConstFloat,
    ConstComplex,
    ConstTrue,
    ConstFalse,
    ConstNone,
    ConstEllipsis,
    /// `FormattedValue.conversion` / `Interpolation.conversion`.
    ConversionNone,
    ConversionStr,
    ConversionRepr,
    ConversionAscii,
    /// A `Compare` with more than one operator.
    ChainedCompare,
    /// `MatchAs` without a pattern: a capture or wildcard.
    CapturePattern,
    /// `MatchAs` / `MatchStar` without a name: `_`.
    Wildcard,
    /// A `MatchMapping` / `MatchSequence` with a rest capture.
    HasRest,
}

/// A lowering step. A rule's steps run in order; each step's effects are
/// observable in that order. An absent `Option` field is skipped unless a
/// [`Shape`] selects a rule for its absence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Lower an expression child in [`Role::Load`]; its value is the next
    /// operand of the following op.
    Eval(Field),
    /// Lower a child in the given role.
    EvalIn(Field, Role),
    /// Lower each child of a list field, in order, in the given role.
    Each(Field, Role),
    /// Lower a statement suite.
    Suite(Field),
    /// Emit one TIR operation on the pending operands.
    Op(LoweringOp),
    /// Emit the operation the node's own `op`/`ops` field selects.
    Operator(Operator),
    /// Store the pending value to an identifier through its binding route.
    Bind(Ident),
    /// Load an identifier through its binding route.
    Load(Ident),
    /// Delete an identifier binding through its binding route.
    Unbind(Ident),
    /// Run an ordered protocol whose order an existing authority owns.
    Plan(Plan),
    /// Emit control flow.
    Cfg(Cfg),
    /// Push a region on the one region stack.
    Enter(RegionKind),
    /// Pop the region with its [`Exit::Normal`] transition.
    Leave(RegionKind),
    /// Leave through the region stack with an abrupt exit.
    Exit(Exit),
    /// Suspend the activation.
    Suspend(Suspension),
    /// Compile a child body as its own code object.
    Defer(Deferral),
    /// Discard the pending value (its release order is observable).
    Discard,
    /// Raise a compile-time refusal.
    Refuse(RefusalKind),
}

/// How a node's operator field selects a [`LoweringOp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    /// `BinOp.op` through [`ops::BINARY_OPERATORS`].
    Binary,
    /// `AugAssign.op` through [`LoweringOp::inplace`].
    Inplace,
    /// `UnaryOp.op` through [`ops::UNARY_OPERATORS`].
    Unary,
    /// One `Compare.ops` entry through [`ops::COMPARE_OPERATORS`].
    Compare,
}

/// Control-flow steps. Each lowers to TIR terminators and block arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cfg {
    /// Branch on the pending truth value: lower `then` as a suite on true and
    /// `otherwise` as a suite on false, then join.
    Branch { then: Field, otherwise: Field },
    /// Branch on the pending truth value and select an expression value.
    Select { then: Field, otherwise: Field },
    /// Evaluate `BoolOp.values` left to right; stop at the first value whose
    /// truth decides the result and join that value.
    ShortCircuit,
    /// Compare chain: each comparator evaluated once; a false result skips the
    /// rest and joins `False`-like result.
    CompareChain,
    /// The head of a loop; `continue` targets it.
    LoopHead,
    /// Leave the loop to its `else` suite when the pending truth is false or
    /// the iterator is exhausted.
    LoopTest,
    /// The back edge to the loop head.
    BackEdge,
    /// The loop's `orelse` suite, entered only by exhaustion or a false test.
    LoopElse,
    /// Try the next `match` case or pattern alternative on failure.
    NextCase,
    /// Fail the current pattern unless the pending truth is true.
    PatternGuard,
}

/// Ordered protocols with an existing authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Call argument schedule: `crate::call_argument_form` and the call
    /// argument binding contract own evaluation, expansion, merge, binding
    /// and retirement order.
    CallSchedule,
    /// Function creation: defaults, keyword defaults, annotations (by the
    /// module's annotation execution), closure capture, type parameters,
    /// then decorators applied in reverse.
    FunctionBuild,
    /// Class creation: type parameters, bases, keywords, metaclass and
    /// `__prepare__`, the body, `__classcell__`, then decorators in reverse.
    ClassBuild,
    /// Annotation publication by the module's annotation execution (eager,
    /// deferred `__annotate__`, or stringized).
    Annotations,
    /// Import of one alias through the settled provider.
    ImportAlias,
    /// Comprehension creation: the outer iterable in the enclosing owner,
    /// then the body inline (3.12+ list/set/dict) or as a generator.
    Comprehension,
    /// Template string construction (PEP 750): strings and interpolations
    /// in order.
    Template,
}

/// Suspension points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suspension {
    Yield,
    YieldFrom,
    Await,
    /// `async for` next step: `__anext__` then await.
    AsyncNext,
    /// `async with` enter: `__aenter__` then await.
    AsyncEnter,
    /// `async with` exit: `__aexit__` then await.
    AsyncExit,
}

/// Bodies compiled as their own code object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deferral {
    FunctionBody,
    LambdaBody,
    ClassBody,
    /// A generator expression body, or a comprehension not inlined.
    GeneratorBody,
    /// A deferred annotation body (`__annotate__`, 3.14+).
    AnnotationBody,
    /// A type-parameter scope (generic function, class or alias).
    TypeParams,
    /// A lazily evaluated `TypeAlias` value or type-parameter bound/default.
    LazyValue,
}

/// The rule identity is the rule's position in [`nodes::rules`] for its
/// node kind; rules are tried in order, first match wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub role: Role,
    pub form: Form,
    pub owner: Owner,
    pub activation: Activation,
    pub minors: Minors,
}

impl Key {
    /// Any form, owner and activation, all minors.
    pub const fn role(role: Role) -> Self {
        Self {
            role,
            form: Form::Plain,
            owner: Owner::Any,
            activation: Activation::Any,
            minors: Minors::ALL,
        }
    }

    pub const fn form(self, form: Form) -> Self {
        Self { form, ..self }
    }

    pub const fn owner(self, owner: Owner) -> Self {
        Self { owner, ..self }
    }

    pub const fn activation(self, activation: Activation) -> Self {
        Self { activation, ..self }
    }

    pub const fn minors(self, minors: Minors) -> Self {
        Self { minors, ..self }
    }
}

/// `ALL` lists every variant once, in declaration order.
const fn node_kinds_complete() -> bool {
    let mut index = 0;
    while index < NodeKind::ALL.len() {
        if NodeKind::ALL[index] as usize != index {
            return false;
        }
        index += 1;
    }
    NodeKind::ALL.len() == NodeKind::TypeVarTuple as usize + 1
}

const _: () = assert!(
    node_kinds_complete(),
    "NodeKind::ALL must list every variant in order"
);
