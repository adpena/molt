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
//! Facts the emitter births ([`BornFact`]) attach through [`Step::Attach`].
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
pub use ops::{Emit, LoweringOp};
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
    /// A `match` pattern: test the pending subject and leave a truth value;
    /// a `Bind` collects a capture, published by the case after the whole
    /// pattern succeeds.
    Pattern,
    /// A non-simple annotated target without a value: evaluate its
    /// receiver (and index) for effects and discard them.
    AnnotationCheck,
    /// A node that only its parent's rule visits (arguments, aliases, items).
    Structural,
}

/// The variant of a node kind that a tree flag selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Form {
    /// A rule key that matches every form.
    Any,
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
    /// A rule key that matches `Coroutine` and `AsyncGenerator`.
    AnyAsync,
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
    /// Each name of `MatchMapping`/`MatchClass`/`MatchOr` captures, published
    /// after the whole pattern succeeds.
    Captures,
}

/// Special-method protocol slots that the language itself looks up on the
/// type (CPython `_PyObject_LookupSpecial`). Typed slots, not spellings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Protocol {
    Enter,
    Exit,
    AEnter,
    AExit,
}

/// A structural shape of the node, decidable from the tree alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    /// The destination child (`target`) is a `Name`.
    TargetName,
    TargetAttribute,
    TargetSubscript,
    /// The optional `value` field is absent.
    NoValue,
    /// The optional `value` field is present.
    HasValue,
    /// A `Tuple`/`List` display or target holds a `Starred` element.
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
    /// A bare `except:` that is not the last handler.
    BareHandlerNotLast,
    /// `Try` with a non-empty `finalbody`.
    HasFinally,
    /// `Try` with handlers.
    HasHandlers,
    /// `ImportFrom` of `*`.
    StarImport,
    /// `from __future__ import ...`.
    FutureImport,
    /// A definition, class or alias with type parameters.
    HasTypeParams,
    /// `WithItem` without `optional_vars`.
    NoOptionalVars,
    /// The body starts with a string-constant expression statement.
    HasDocstring,
    /// The scope holds simple-name annotations that publish at runtime.
    HasAnnotations,
    /// `AnnAssign.simple` (a bare `Name` target, not parenthesized).
    SimpleTarget,
    /// `DictComp` whose `value` is absent: `{**m for m in ms}` (PEP 798).
    DictUnpackComprehension,
    /// A comprehension whose element is `Starred` (PEP 798).
    StarredElement,
    /// A list, set or dict comprehension that the target inlines (PEP 709).
    Inlined,
    /// The comprehension has an `async for` clause or an `await`.
    AsyncComprehension,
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
    /// `FormattedValue`/`Interpolation` with a format spec.
    HasFormatSpec,
    /// A `Compare` with more than one operator.
    ChainedCompare,
    /// `is` with a `str`, `bytes`, `int`, `float`, `complex` or tuple
    /// literal operand.
    IsWithLiteral,
    /// `is not` with such a literal operand.
    IsNotWithLiteral,
    /// `Assert.test` is a non-empty tuple display.
    AssertTuple,
    /// A call whose callee is a literal that cannot be called.
    CallLiteral,
    /// A subscript whose receiver is a literal that cannot be subscripted.
    SubscriptLiteral,
    /// `MatchAs` without a pattern.
    NoPattern,
    /// `MatchAs` / `MatchStar` without a name: `_`.
    Wildcard,
    /// `MatchMapping` with `**rest`, `MatchSequence` with a `MatchStar`.
    HasRest,
    /// An irrefutable case that is not the last case.
    IrrefutableNotLast,
    /// `MatchCase` with a guard.
    HasGuard,
    /// A type parameter with a default value.
    HasDefault,
    /// A type parameter with a bound or constraints.
    HasBound,
    /// The target or value names `__debug__`.
    DebugName,
    /// A sequence target holds more than one `Starred`.
    MultipleStarred,
    /// A `Starred` store target whose parent is not a `Tuple`/`List` target.
    StarredOutsideSequence,
    /// `MatchOr` alternatives capture different name sets.
    AlternativesDiffer,
    /// A pattern captures one name twice.
    CaptureRepeated,
    /// A `MatchMapping` key that is neither a literal nor a dotted name.
    MappingKeyInvalid,
    /// A `MatchClass` keyword attribute repeated.
    KwdAttrRepeated,
    /// `from __future__` after other statements.
    FutureMisplaced,
    /// `from __future__ import` of an unknown feature.
    FutureUnknown,
    /// `from __future__ import braces`.
    FutureBraces,
    /// The first `Comprehension` clause, whose iterator the enclosing owner
    /// supplies.
    FirstClause,
}

/// The element action at the innermost comprehension clause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Element {
    /// `[elt for ...]`: evaluate `elt`, `ListAppend`.
    ListAppend,
    /// `[*elt for ...]` (PEP 798): evaluate the starred value, `ListExtend`.
    ListExtend,
    SetAdd,
    SetUpdate,
    /// `{key: value for ...}`: evaluate `key`, then `value`, `DictSet`.
    DictSet,
    /// `{**m for ...}` (PEP 798): `DictUpdate`.
    DictUpdate,
    /// Generator expression: evaluate `elt`, yield it, discard the sent value.
    Yield,
    /// `(*elt for ...)` (PEP 798): `yield from` the starred value.
    YieldFrom,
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
    /// Look up a special method on the pending value's type, keeping both
    /// the bound method and the receiver.
    LoadSpecial(Protocol),
    /// Create the function object for the deferred body: `FunctionNew`, or
    /// `ClosureFunctionNew` when the code captures cells.
    MakeFunction,
    /// Call the evaluated decorators on the pending value, last first.
    ApplyDecorators,
    /// For each child of a display field, in order: a `Starred` child
    /// evaluates its value and emits `spread`; any other child evaluates and
    /// emits `item`. The display object is the pending value.
    Collect {
        field: Field,
        item: LoweringOp,
        spread: LoweringOp,
    },
    /// Lower the comprehension clauses of `field` as nested loops (each a
    /// `Comprehension` rule) with the element action at the innermost one.
    Clauses(Field, Element),
    /// Inside a `Comprehension` rule: the next clause, or the element action
    /// at the innermost clause.
    Inner,
    /// Run an ordered protocol whose order an existing authority owns.
    Plan(Plan),
    /// Emit control flow.
    Cfg(Cfg),
    /// Push a region on the one region stack.
    Enter(RegionKind),
    /// Pop the region with its [`Exit::Normal`] transition.
    Leave(RegionKind),
    /// Pop every region this rule entered, innermost first, each with its
    /// [`Exit::Normal`] transition.
    LeaveEntered,
    /// Leave through the region stack with an abrupt exit.
    Exit(Exit),
    /// Suspend the activation.
    Suspend(Suspension),
    /// Compile a child body as its own code object.
    Defer(Deferral),
    /// Discard the pending value (its release order is observable).
    Discard,
    /// Raise a compile-time refusal; a warning continues with the next step.
    Refuse(RefusalKind),
    /// Record a fact on the pending value when the node holds its evidence;
    /// without the evidence the step does nothing.
    Attach(BornFact),
}

/// The stable identity of a function, minted beside its dense
/// [`crate::FunctionId`] (HF-1070). The dense id is an index renumbered on
/// reorder; this key survives edits elsewhere and keys profiles and caches.
/// The builder mints it at [`Step::Defer`] from the symbol-table block.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FunctionKey {
    /// The admitted module path (`pkg.mod`).
    pub module: Box<str>,
    /// The block's `__qualname__` (`C.f.<locals>.g`, `<lambda>`, `<genexpr>`).
    pub qualname: Box<str>,
    /// Source-order index among the module's blocks with this qualname, so
    /// conditional redefinitions and sibling lambdas stay distinct.
    pub occurrence: u32,
}

/// The stable identity of a call site (HF-1070): its function's key and a
/// source-derived ordinal, never op order after optimization. The builder
/// mints it at [`Plan::CallSchedule`], [`Step::ApplyDecorators`] (one per
/// decorator) and [`Plan::ClassBuild`]; `ordinal` is the site's pre-order
/// index among those sites in the function's own tree (nested bodies
/// excluded).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CallSiteKey {
    pub function: FunctionKey,
    pub ordinal: u32,
}

/// A fact the emitter births from the tree and symbol table and records in a
/// typed side table keyed by op or value id, never in a string-keyed attr.
/// Facts every op gets (op ordinal, innermost region, minted function and
/// class ids) come from the builder, not from a rule; these need a node's
/// shape. Each is a seed: the fact engine proves or widens it.
/// Design: `docs/design/rust_compiler_pipeline.md`, "Facts born in the
/// front half".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BornFact {
    /// Evidence: every element is a literal constant or such a tuple. The
    /// display is an immutable literal for the image heap (CPython folds it
    /// to one constant).
    ImageLiteral,
    /// Evidence: every element is a literal of one exact builtin type. The
    /// container's element type is that type until a store widens it.
    ElementSeed,
    /// Evidence: the returned value is a tuple display without `Starred`.
    /// Seeds `ReturnShape::Tuple { arity }` (`79_virtual_objects.md`).
    ReturnSeed,
    /// Evidence: the class block binds `__del__` itself (HF-1065). The fact
    /// engine joins it over the MRO.
    OwnFinalizer,
    /// Evidence: the class block's symbol table lists the names its body
    /// binds, in first-binding order, and the `self.<name>` stores of its
    /// methods. Seeds the namespace and instance slot layout; writers outside
    /// the class are a fact-engine join.
    ClassNamespaceLayout,
    /// Evidence: the deferred body is a generator, coroutine or generator
    /// expression. Its frame layout (locals, cells, suspension points, live
    /// iterators) is static data emitted once (HF-1067).
    ActivationLayout,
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
    /// `FormattedValue.conversion`: none, `!s` (`FormatStr`), `!r`
    /// (`FormatRepr`) or `!a` (`FormatAscii`).
    Conversion,
}

/// Control-flow steps. Each lowers to TIR terminators and block arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cfg {
    /// Branch on the pending truth value: lower `then` as a suite on true and
    /// `otherwise` as a suite on false, then join.
    Branch {
        then: Field,
        otherwise: Field,
    },
    /// Branch on the pending truth value and evaluate only the selected
    /// expression; join its value.
    Select {
        then: Field,
        otherwise: Field,
    },
    /// The steps up to the matching [`Cfg::EndIf`] run only when the pending
    /// truth value is false.
    IfFalse,
    EndIf,
    /// Evaluate `BoolOp.values` left to right, testing each value's truth
    /// once; the first value whose truth decides the result is the result.
    ShortCircuit,
    /// `Compare`: evaluate `left`, then for each operator its comparator once
    /// and the comparison; a false result skips the rest and is the result.
    CompareChain,
    /// The head of a loop; `continue` targets it.
    LoopHead,
    /// Leave the loop when the pending truth is false or the iterator is
    /// exhausted: control goes to the step after the matching `BackEdge`.
    LoopTest,
    /// The back edge to the loop head.
    BackEdge,
    /// Lower `orelse`; reached only through `LoopTest`'s exit edge.
    LoopElse,
    /// On a false pending truth value, fail the current pattern, handler
    /// match or case: continue with the next alternative, handler or case;
    /// after the last, fall through (a handler search re-raises).
    NextCase,
    /// Evaluate each `Comprehension.ifs` condition in order and test its
    /// truth; a false one continues the clause's loop.
    Filters,
    /// `MatchOr`: try each pattern of `patterns` in order against the same
    /// subject; the first success succeeds.
    Alternatives,
}

/// Ordered protocols whose order an existing authority owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Call argument schedule: `crate::call_argument_form` and the call
    /// argument binding contract own evaluation, expansion, merge, binding
    /// and retirement order. The callee is evaluated first; an `Attribute`
    /// callee takes the method form (`MethodLoad`, `CallMethod`).
    CallSchedule,
    /// Module initializer entry: register the module, bind `__doc__` from a
    /// docstring, and prepare annotation publication for the target minor.
    ModuleInit,
    /// Load the class builder (`builtins.__build_class__`; a missing binding
    /// raises `NameError`, contract 0216). It precedes the body function.
    /// The builder call that follows (`CallSchedule` over bases and keywords)
    /// selects the metaclass, runs `__prepare__`, then the body with
    /// `__module__`, `__qualname__`, `__firstlineno__` and
    /// `__static_attributes__` (3.13+) and `__classcell__`. A proven static
    /// layout emits `ClassDef`; otherwise `NamespaceBody` runs the body.
    ClassBuild,
    /// Annotation publication by the scope's annotation execution: eager
    /// `__annotations__` stores, a deferred `__annotate__` function (3.14+),
    /// or stringized values.
    Annotations,
    /// Import of one alias through the settled provider: `ModuleImportClosed`
    /// for the full dotted name, then the binding of the top package or the
    /// `asname` (submodule attribute walk for `import a.b as c`).
    ImportAlias,
    /// `from M import a as b`: `ImportFrom` reads `a` on the module, falling
    /// back to the `M.a` submodule, and raises `ImportError` with CPython's
    /// message.
    ImportFromAlias,
    /// Comprehension creation: evaluate the first `iter` in the enclosing
    /// owner and take its iterator, then run the clauses inline (PEP 709) or
    /// pass the iterator to the generator body.
    Comprehension,
    /// Dict display: for each entry, key then value (a `**m` entry evaluates
    /// `m`). Up to 16 plain pairs are evaluated before they are inserted
    /// with `DictBuild`; later pairs insert with `DictSet` as evaluated; a
    /// `**m` entry flushes the pending pairs, then merges with `DictUpdate`.
    /// Hash and equality callbacks therefore run after a batch's evaluation.
    DictDisplay,
}

/// Suspension points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suspension {
    /// `yield value`: the sent value is the result.
    Yield,
    /// `yield from iterable` / `await`: delegate send, throw and close to the
    /// sub-iterator until it returns.
    YieldFrom,
    /// `await value`: `__await__` (coroutine fast path), then delegation.
    Await,
    /// `async for` step: `__anext__`, then await; `StopAsyncIteration` from
    /// this await alone is exhaustion.
    AsyncNext,
    /// `async with` entry: call `__aenter__`, then await.
    AsyncEnter,
}

/// Bodies compiled as their own code object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deferral {
    FunctionBody,
    LambdaBody,
    ClassBody,
    /// A generator expression body, or a comprehension not inlined.
    GeneratorBody,
    /// A type-parameter scope (generic function, class or alias). It creates
    /// the parameters, then the definition, and returns it. A generic class
    /// also makes its implicit base there (`RuntimeFn::GenericBase`).
    TypeParams,
    /// A lazily evaluated `TypeAlias` value or type-parameter bound,
    /// constraints or default.
    LazyValue,
}

/// A rule's context key. A rule matches when the role is equal, the form,
/// owner and activation are equal or the key holds the wildcard (`Any`,
/// `AnyAsync`), and the target minor is in `minors`. The rule identity is
/// its position in [`nodes::rules`] for its node kind; rules are tried in
/// order and the first match wins.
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
            form: Form::Any,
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
