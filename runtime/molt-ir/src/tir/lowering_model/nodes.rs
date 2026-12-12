//! Family 1: node rules.
//!
//! [`rules`] gives, for each [`NodeKind`], its rules in priority order. The
//! emitter takes the first rule whose [`Key`] and [`Shape`]s match the node
//! and its context, then runs the rule's steps in order. Steps state the
//! evaluation order and the observable effects; a differential test and the
//! emitter read the same row. A refusal rule precedes the rules it guards.
//!
//! The `cpython` field names the pinned oracle function: `codegen_*` in
//! `Python/codegen.c` (3.13+), `compiler_*` with the same suffix in
//! `Python/compile.c` (3.12), `symtable_*` in `Python/symtable.c`.

use super::BornFact as Fact;
use super::Exit as X;
use super::ops::LoweringOp as Op;
use super::refusals::RefusalKind as R;
use super::regions::RegionKind as Region;
use super::{
    Activation, Cfg, Deferral, Element, Field as F, Form, Ident, Key, Minors, NodeKind, Operator,
    Owner, Plan, Protocol, Role, Shape as S, Step, Suspension,
};

/// One lowering rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeRule {
    pub key: Key,
    /// Every listed shape must hold.
    pub shape: &'static [S],
    pub steps: &'static [Step],
    /// The pinned CPython function that is the evaluation-order oracle.
    pub cpython: &'static str,
}

const fn rule(
    key: Key,
    shape: &'static [S],
    steps: &'static [Step],
    cpython: &'static str,
) -> NodeRule {
    NodeRule {
        key,
        shape,
        steps,
        cpython,
    }
}

const STMT: Key = Key::role(Role::Statement);
const LOAD: Key = Key::role(Role::Load);
const STORE: Key = Key::role(Role::Store);
const DEL: Key = Key::role(Role::Del);
const AUG_LOAD: Key = Key::role(Role::AugLoad);
const AUG_STORE: Key = Key::role(Role::AugStore);
const CHECK: Key = Key::role(Role::AnnotationCheck);
const PATTERN: Key = Key::role(Role::Pattern);
const PART: Key = Key::role(Role::Structural);

use Step::{
    ApplyDecorators, Attach, Bind, Cfg as C, Clauses, Collect, Defer, Discard, Each, Enter, Eval,
    EvalIn, Exit, Inner, Leave, LeaveEntered, Load, LoadSpecial, MakeFunction, Op as O, Plan as P,
    Refuse, Suite, Suspend, Unbind,
};

const fn refuse(key: Key, shape: &'static [S], steps: &'static [Step]) -> NodeRule {
    rule(key, shape, steps, "codegen_error")
}

// ---------------------------------------------------------------- module

const MODULE: &[NodeRule] = &[rule(
    PART,
    &[],
    &[P(Plan::ModuleInit), Suite(F::Body), P(Plan::Annotations)],
    "compiler_codegen",
)];

// ----------------------------------------------------------- definitions

const FUNCTION_DEF: &[NodeRule] = &[
    refuse(
        STMT,
        &[S::HasTypeParams, S::HasDefault],
        &[Refuse(R::TypeParameterDefaultBefore313)],
    ),
    // Generic: defaults evaluate in the enclosing scope and pass into the
    // type-parameter scope, which creates the parameters, the annotations
    // and the function.
    rule(
        STMT,
        &[S::HasTypeParams],
        &[
            Each(F::DecoratorList, Role::Load),
            EvalIn(F::Args, Role::Structural),
            Defer(Deferral::TypeParams),
            Attach(Fact::ActivationLayout),
            ApplyDecorators,
            Bind(Ident::Name),
        ],
        "codegen_function",
    ),
    rule(
        STMT,
        &[],
        &[
            Each(F::DecoratorList, Role::Load),
            EvalIn(F::Args, Role::Structural),
            P(Plan::Annotations),
            Defer(Deferral::FunctionBody),
            Attach(Fact::ActivationLayout),
            MakeFunction,
            ApplyDecorators,
            Bind(Ident::Name),
        ],
        "codegen_function",
    ),
];

const CLASS_DEF: &[NodeRule] = &[
    rule(
        STMT,
        &[S::HasTypeParams],
        &[
            Each(F::DecoratorList, Role::Load),
            Defer(Deferral::TypeParams),
            Attach(Fact::OwnFinalizer),
            Attach(Fact::ClassNamespaceLayout),
            ApplyDecorators,
            Bind(Ident::Name),
        ],
        "codegen_class",
    ),
    rule(
        STMT,
        &[],
        &[
            Each(F::DecoratorList, Role::Load),
            P(Plan::ClassBuild),
            Defer(Deferral::ClassBody),
            Attach(Fact::OwnFinalizer),
            Attach(Fact::ClassNamespaceLayout),
            MakeFunction,
            P(Plan::CallSchedule),
            ApplyDecorators,
            Bind(Ident::Name),
        ],
        "codegen_class",
    ),
];

const LAMBDA: &[NodeRule] = &[rule(
    LOAD,
    &[],
    &[
        EvalIn(F::Args, Role::Structural),
        Defer(Deferral::LambdaBody),
        Attach(Fact::ActivationLayout),
        MakeFunction,
    ],
    "codegen_lambda",
)];

/// Positional defaults, then keyword-only defaults (absent ones skipped).
/// Parameters bind at activation entry through their binding routes.
const ARGUMENTS: &[NodeRule] = &[rule(
    PART,
    &[],
    &[
        Each(F::Defaults, Role::Load),
        Each(F::KwDefaults, Role::Load),
    ],
    "codegen_default_arguments",
)];

/// Parameter annotations are owned by `Plan::Annotations`.
const ARG: &[NodeRule] = &[rule(PART, &[], &[], "codegen_annotations")];

const TYPE_ALIAS: &[NodeRule] = &[
    rule(
        STMT,
        &[S::HasTypeParams],
        &[Defer(Deferral::TypeParams), EvalIn(F::Name, Role::Store)],
        "codegen_typealias",
    ),
    rule(
        STMT,
        &[],
        &[
            Defer(Deferral::LazyValue),
            O(Op::TypeAliasNew),
            EvalIn(F::Name, Role::Store),
        ],
        "codegen_typealias",
    ),
];

/// `TypeVar`, `ParamSpec`, `TypeVarTuple` inside a type-parameter scope:
/// the bound/constraints and the default are lazy values.
const TYPE_PARAM: &[NodeRule] = &[
    refuse(
        PART.minors(Minors::UPTO_312),
        &[S::HasDefault],
        &[Refuse(R::TypeParameterDefaultBefore313)],
    ),
    rule(
        PART,
        &[],
        &[
            Defer(Deferral::LazyValue),
            O(Op::TypeParamNew),
            Bind(Ident::Name),
        ],
        "codegen_type_params",
    ),
];

// ------------------------------------------------------------ statements

const RETURN: &[NodeRule] = &[
    refuse(
        STMT.owner(Owner::Module),
        &[],
        &[Refuse(R::ReturnOutsideFunction)],
    ),
    refuse(
        STMT.owner(Owner::Class),
        &[],
        &[Refuse(R::ReturnOutsideFunction)],
    ),
    refuse(
        STMT.activation(Activation::AsyncGenerator),
        &[S::HasValue],
        &[Refuse(R::ReturnValueInAsyncGenerator)],
    ),
    rule(
        STMT,
        &[S::NoValue],
        &[O(Op::ConstNone), Exit(X::Return)],
        "codegen_return",
    ),
    rule(
        STMT,
        &[],
        &[Eval(F::Value), Attach(Fact::ReturnSeed), Exit(X::Return)],
        "codegen_return",
    ),
];

const DELETE: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[Each(F::Targets, Role::Del)],
    "codegen_visit_stmt",
)];

/// The value first, then each target left to right with the same value.
const ASSIGN: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[Eval(F::Value), Each(F::Targets, Role::Store)],
    "codegen_visit_stmt",
)];

/// The destination's receiver and index once, its current value, the right
/// operand, the in-place operator, then the store to the kept destination.
const AUG_ASSIGN: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[
        EvalIn(F::Target, Role::AugLoad),
        Eval(F::Value),
        Step::Operator(Operator::Inplace),
        EvalIn(F::Target, Role::AugStore),
    ],
    "codegen_augassign",
)];

const ANN_ASSIGN: &[NodeRule] = &[
    rule(
        STMT,
        &[S::HasValue],
        &[
            Eval(F::Value),
            EvalIn(F::Target, Role::Store),
            P(Plan::Annotations),
        ],
        "codegen_annassign",
    ),
    rule(
        STMT,
        &[S::SimpleTarget],
        &[P(Plan::Annotations)],
        "codegen_annassign",
    ),
    rule(
        STMT,
        &[],
        &[
            EvalIn(F::Target, Role::AnnotationCheck),
            P(Plan::Annotations),
        ],
        "codegen_annassign",
    ),
];

const FOR: &[NodeRule] = &[
    refuse(
        STMT.form(Form::Async).activation(Activation::Plain),
        &[],
        &[Refuse(R::AsyncForOutsideAsyncFunction)],
    ),
    refuse(
        STMT.form(Form::Async).activation(Activation::Generator),
        &[],
        &[Refuse(R::AsyncForOutsideAsyncFunction)],
    ),
    rule(
        STMT.form(Form::Async),
        &[],
        &[
            Eval(F::Iter),
            O(Op::AsyncIter),
            Enter(Region::AsyncForLoop),
            C(Cfg::LoopHead),
            Suspend(Suspension::AsyncNext),
            C(Cfg::LoopTest),
            EvalIn(F::Target, Role::Store),
            Suite(F::Body),
            C(Cfg::BackEdge),
            Leave(Region::AsyncForLoop),
            C(Cfg::LoopElse),
        ],
        "codegen_async_for",
    ),
    rule(
        STMT,
        &[],
        &[
            Eval(F::Iter),
            O(Op::GetIter),
            Enter(Region::ForLoop),
            C(Cfg::LoopHead),
            O(Op::IterNext),
            C(Cfg::LoopTest),
            EvalIn(F::Target, Role::Store),
            Suite(F::Body),
            C(Cfg::BackEdge),
            Leave(Region::ForLoop),
            C(Cfg::LoopElse),
        ],
        "codegen_for",
    ),
];

const WHILE: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[
        Enter(Region::WhileLoop),
        C(Cfg::LoopHead),
        Eval(F::Test),
        O(Op::Truth),
        C(Cfg::LoopTest),
        Suite(F::Body),
        C(Cfg::BackEdge),
        Leave(Region::WhileLoop),
        C(Cfg::LoopElse),
    ],
    "codegen_while",
)];

const IF: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[
        Eval(F::Test),
        O(Op::Truth),
        C(Cfg::Branch {
            then: F::Body,
            otherwise: F::Orelse,
        }),
    ],
    "codegen_if",
)];

/// Several items nest like single-item statements: each item enters its
/// region before the next item's context expression evaluates.
const WITH: &[NodeRule] = &[
    refuse(
        STMT.form(Form::Async).activation(Activation::Plain),
        &[],
        &[Refuse(R::AsyncWithOutsideAsyncFunction)],
    ),
    refuse(
        STMT.form(Form::Async).activation(Activation::Generator),
        &[],
        &[Refuse(R::AsyncWithOutsideAsyncFunction)],
    ),
    rule(
        STMT,
        &[],
        &[
            Each(F::Items, Role::Structural),
            Suite(F::Body),
            LeaveEntered,
        ],
        "codegen_with",
    ),
];

/// The item takes its parent's form. CPython 3.12 and 3.13 look up
/// `__enter__` before `__exit__`; 3.14+ looks up `__exit__` first. The
/// target binds inside the protected region, so a failing store exits the
/// manager.
const WITH_ITEM: &[NodeRule] = &[
    rule(
        PART.form(Form::Async).minors(Minors::UPTO_313),
        &[],
        &[
            Eval(F::ContextExpr),
            LoadSpecial(Protocol::AEnter),
            LoadSpecial(Protocol::AExit),
            Suspend(Suspension::AsyncEnter),
            Enter(Region::AsyncWith),
            EvalIn(F::OptionalVars, Role::Store),
        ],
        "codegen_async_with",
    ),
    rule(
        PART.form(Form::Async).minors(Minors::FROM_314),
        &[],
        &[
            Eval(F::ContextExpr),
            LoadSpecial(Protocol::AExit),
            LoadSpecial(Protocol::AEnter),
            Suspend(Suspension::AsyncEnter),
            Enter(Region::AsyncWith),
            EvalIn(F::OptionalVars, Role::Store),
        ],
        "codegen_async_with",
    ),
    rule(
        PART.minors(Minors::UPTO_313),
        &[S::NoOptionalVars],
        &[
            Eval(F::ContextExpr),
            LoadSpecial(Protocol::Enter),
            LoadSpecial(Protocol::Exit),
            O(Op::CallLoadedMethod),
            Enter(Region::With),
            Discard,
        ],
        "compiler_with",
    ),
    rule(
        PART.minors(Minors::UPTO_313),
        &[],
        &[
            Eval(F::ContextExpr),
            LoadSpecial(Protocol::Enter),
            LoadSpecial(Protocol::Exit),
            O(Op::CallLoadedMethod),
            Enter(Region::With),
            EvalIn(F::OptionalVars, Role::Store),
        ],
        "compiler_with",
    ),
    rule(
        PART,
        &[S::NoOptionalVars],
        &[
            Eval(F::ContextExpr),
            LoadSpecial(Protocol::Exit),
            LoadSpecial(Protocol::Enter),
            O(Op::CallLoadedMethod),
            Enter(Region::With),
            Discard,
        ],
        "codegen_with",
    ),
    rule(
        PART,
        &[],
        &[
            Eval(F::ContextExpr),
            LoadSpecial(Protocol::Exit),
            LoadSpecial(Protocol::Enter),
            O(Op::CallLoadedMethod),
            Enter(Region::With),
            EvalIn(F::OptionalVars, Role::Store),
        ],
        "codegen_with",
    ),
];

const RAISE: &[NodeRule] = &[
    rule(
        STMT,
        &[S::BareRaise],
        &[O(Op::Reraise), Exit(X::Raise)],
        "codegen_raise",
    ),
    rule(
        STMT,
        &[S::HasCause],
        &[
            Eval(F::Exc),
            Eval(F::Cause),
            O(Op::RaiseFrom),
            Exit(X::Raise),
        ],
        "codegen_raise",
    ),
    rule(
        STMT,
        &[],
        &[Eval(F::Exc), O(Op::Raise), Exit(X::Raise)],
        "codegen_raise",
    ),
];

/// Handlers run through the region actions `DispatchHandlers` and
/// `DispatchStarHandlers`, which lower `handlers` as `ExceptHandler` rules.
const TRY: &[NodeRule] = &[
    refuse(
        STMT,
        &[S::BareHandlerNotLast],
        &[Refuse(R::BareExceptNotLast)],
    ),
    rule(
        STMT.form(Form::Star),
        &[S::HasFinally],
        &[
            Enter(Region::FinallyBody),
            Enter(Region::TryStarBody),
            Suite(F::Body),
            Leave(Region::TryStarBody),
            Suite(F::Orelse),
            Leave(Region::FinallyBody),
        ],
        "codegen_try_star_finally",
    ),
    rule(
        STMT.form(Form::Star),
        &[],
        &[
            Enter(Region::TryStarBody),
            Suite(F::Body),
            Leave(Region::TryStarBody),
            Suite(F::Orelse),
        ],
        "codegen_try_star_except",
    ),
    rule(
        STMT,
        &[S::HasHandlers, S::HasFinally],
        &[
            Enter(Region::FinallyBody),
            Enter(Region::TryBody),
            Suite(F::Body),
            Leave(Region::TryBody),
            Suite(F::Orelse),
            Leave(Region::FinallyBody),
        ],
        "codegen_try_finally",
    ),
    rule(
        STMT,
        &[S::HasFinally],
        &[
            Enter(Region::FinallyBody),
            Suite(F::Body),
            Leave(Region::FinallyBody),
        ],
        "codegen_try_finally",
    ),
    rule(
        STMT,
        &[],
        &[
            Enter(Region::TryBody),
            Suite(F::Body),
            Leave(Region::TryBody),
            Suite(F::Orelse),
        ],
        "codegen_try_except",
    ),
];

/// The handler takes its `Try`'s form. A failed match continues with the
/// next handler; after the last, the pending exception re-raises.
const EXCEPT_HANDLER: &[NodeRule] = &[
    rule(
        PART.form(Form::Star),
        &[S::NamedHandler],
        &[
            Eval(F::Type),
            O(Op::ExceptionGroupMatch),
            C(Cfg::NextCase),
            Enter(Region::StarHandler),
            Bind(Ident::Name),
            Suite(F::Body),
            Leave(Region::StarHandler),
        ],
        "codegen_try_star_except",
    ),
    rule(
        PART.form(Form::Star),
        &[],
        &[
            Eval(F::Type),
            O(Op::ExceptionGroupMatch),
            C(Cfg::NextCase),
            Enter(Region::StarHandler),
            Suite(F::Body),
            Leave(Region::StarHandler),
        ],
        "codegen_try_star_except",
    ),
    rule(
        PART,
        &[S::BareHandler],
        &[
            Enter(Region::Handler),
            Suite(F::Body),
            Leave(Region::Handler),
        ],
        "codegen_try_except",
    ),
    rule(
        PART,
        &[S::NamedHandler],
        &[
            Eval(F::Type),
            O(Op::ExceptionMatch),
            C(Cfg::NextCase),
            Enter(Region::Handler),
            Bind(Ident::Name),
            Suite(F::Body),
            Leave(Region::Handler),
        ],
        "codegen_try_except",
    ),
    rule(
        PART,
        &[],
        &[
            Eval(F::Type),
            O(Op::ExceptionMatch),
            C(Cfg::NextCase),
            Enter(Region::Handler),
            Suite(F::Body),
            Leave(Region::Handler),
        ],
        "codegen_try_except",
    ),
];

/// Assertions are enabled (Molt has no `-O`); the message evaluates only
/// on failure.
const ASSERT: &[NodeRule] = &[
    rule(
        STMT,
        &[S::AssertTuple],
        &[
            Refuse(R::AssertTuple),
            Eval(F::Test),
            O(Op::Truth),
            C(Cfg::IfFalse),
            Eval(F::Msg),
            O(Op::ExceptionNewBuiltin),
            O(Op::Raise),
            Exit(X::Raise),
            C(Cfg::EndIf),
        ],
        "codegen_assert",
    ),
    rule(
        STMT,
        &[],
        &[
            Eval(F::Test),
            O(Op::Truth),
            C(Cfg::IfFalse),
            Eval(F::Msg),
            O(Op::ExceptionNewBuiltin),
            O(Op::Raise),
            Exit(X::Raise),
            C(Cfg::EndIf),
        ],
        "codegen_assert",
    ),
];

const IMPORT: &[NodeRule] = &[
    refuse(
        STMT.form(Form::Lazy).minors(Minors::UPTO_314),
        &[],
        &[Refuse(R::LazyImportBefore315)],
    ),
    rule(
        STMT,
        &[],
        &[Each(F::Names, Role::Structural)],
        "codegen_import",
    ),
];

/// The module imports once; each alias reads from it and binds; the module
/// reference is then released.
const IMPORT_FROM: &[NodeRule] = &[
    refuse(
        STMT.form(Form::Lazy).minors(Minors::UPTO_314),
        &[],
        &[Refuse(R::LazyImportBefore315)],
    ),
    refuse(STMT, &[S::FutureBraces], &[Refuse(R::FutureBraces)]),
    refuse(
        STMT,
        &[S::FutureUnknown],
        &[Refuse(R::FutureFeatureUndefined)],
    ),
    refuse(
        STMT,
        &[S::FutureMisplaced],
        &[Refuse(R::FutureImportNotFirst)],
    ),
    rule(STMT, &[S::FutureImport], &[], "codegen_from_import"),
    refuse(
        STMT.owner(Owner::Function),
        &[S::StarImport],
        &[Refuse(R::ImportStarNotAtModule)],
    ),
    refuse(
        STMT.owner(Owner::Class),
        &[S::StarImport],
        &[Refuse(R::ImportStarNotAtModule)],
    ),
    rule(
        STMT,
        &[S::StarImport],
        &[O(Op::Import), O(Op::ImportStar)],
        "codegen_from_import",
    ),
    rule(
        STMT,
        &[],
        &[O(Op::Import), Each(F::Names, Role::Store), Discard],
        "codegen_from_import",
    ),
];

/// `Structural` under `Import`; `Store` under `ImportFrom`.
const ALIAS: &[NodeRule] = &[
    rule(
        STORE,
        &[],
        &[P(Plan::ImportFromAlias), Bind(Ident::AliasBinding)],
        "codegen_from_import",
    ),
    rule(
        PART,
        &[],
        &[P(Plan::ImportAlias), Bind(Ident::AliasBinding)],
        "codegen_import",
    ),
];

/// Declarations take effect in the symbol table; they emit nothing.
const DECLARATION: &[NodeRule] = &[rule(STMT, &[], &[], "symtable_visit_stmt")];

const NONLOCAL: &[NodeRule] = &[
    refuse(
        STMT.owner(Owner::Module),
        &[],
        &[Refuse(R::NonlocalAtModuleLevel)],
    ),
    rule(STMT, &[], &[], "symtable_visit_stmt"),
];

const EXPR: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[Eval(F::Value), Discard],
    "codegen_visit_stmt_expr",
)];
const PASS: &[NodeRule] = &[rule(STMT, &[], &[], "codegen_visit_stmt")];
const BREAK: &[NodeRule] = &[rule(STMT, &[], &[Exit(X::Break)], "codegen_break")];
const CONTINUE: &[NodeRule] = &[rule(STMT, &[], &[Exit(X::Continue)], "codegen_continue")];

// ------------------------------------------------------------- matching

/// Match cases in order against one subject evaluation.
const MATCH: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[Eval(F::Subject), Each(F::Cases, Role::Structural), Discard],
    "codegen_match",
)];

/// Captures publish after the whole pattern succeeds and before the guard;
/// they stay bound when the guard fails.
const MATCH_CASE: &[NodeRule] = &[
    refuse(
        PART,
        &[S::IrrefutableNotLast, S::Wildcard],
        &[Refuse(R::WildcardMakesRemainingUnreachable)],
    ),
    refuse(
        PART,
        &[S::IrrefutableNotLast],
        &[Refuse(R::CaptureMakesRemainingUnreachable)],
    ),
    rule(
        PART,
        &[S::HasGuard],
        &[
            EvalIn(F::Pattern, Role::Pattern),
            C(Cfg::NextCase),
            Bind(Ident::Captures),
            Eval(F::Guard),
            O(Op::Truth),
            C(Cfg::NextCase),
            Suite(F::Body),
        ],
        "codegen_match_inner",
    ),
    rule(
        PART,
        &[],
        &[
            EvalIn(F::Pattern, Role::Pattern),
            C(Cfg::NextCase),
            Bind(Ident::Captures),
            Suite(F::Body),
        ],
        "codegen_match_inner",
    ),
];

const MATCH_VALUE: &[NodeRule] = &[rule(
    PATTERN,
    &[],
    &[Eval(F::Value), O(Op::Eq), O(Op::Truth)],
    "codegen_pattern_value",
)];

const MATCH_SINGLETON: &[NodeRule] = &[
    rule(
        PATTERN,
        &[S::ConstNone],
        &[O(Op::ConstNone), O(Op::Is)],
        "codegen_pattern_singleton",
    ),
    rule(
        PATTERN,
        &[],
        &[O(Op::ConstBool), O(Op::Is)],
        "codegen_pattern_singleton",
    ),
];

/// Type test, length test, then subpatterns on the unpacked items.
const MATCH_SEQUENCE: &[NodeRule] = &[
    refuse(
        PATTERN,
        &[S::CaptureRepeated],
        &[Refuse(R::PatternNameRepeated)],
    ),
    rule(
        PATTERN,
        &[S::HasRest],
        &[
            O(Op::MatchSequenceTest),
            C(Cfg::NextCase),
            O(Op::Len),
            O(Op::Ge),
            C(Cfg::NextCase),
            O(Op::UnpackStar),
            Each(F::Patterns, Role::Pattern),
        ],
        "codegen_pattern_sequence",
    ),
    rule(
        PATTERN,
        &[],
        &[
            O(Op::MatchSequenceTest),
            C(Cfg::NextCase),
            O(Op::Len),
            O(Op::Eq),
            C(Cfg::NextCase),
            O(Op::UnpackSequence),
            Each(F::Patterns, Role::Pattern),
        ],
        "codegen_pattern_sequence",
    ),
];

/// Type test, length test, keys in order, one `MatchKeys` lookup, then
/// value subpatterns; `**rest` captures the remaining items.
const MATCH_MAPPING: &[NodeRule] = &[
    refuse(
        PATTERN,
        &[S::CaptureRepeated],
        &[Refuse(R::PatternNameRepeated)],
    ),
    rule(
        PATTERN,
        &[S::HasRest],
        &[
            O(Op::MatchMappingTest),
            C(Cfg::NextCase),
            O(Op::Len),
            O(Op::Ge),
            C(Cfg::NextCase),
            Each(F::Keys, Role::Load),
            O(Op::MatchKeys),
            C(Cfg::NextCase),
            Each(F::Patterns, Role::Pattern),
            Bind(Ident::Rest),
        ],
        "codegen_pattern_mapping",
    ),
    rule(
        PATTERN,
        &[],
        &[
            O(Op::MatchMappingTest),
            C(Cfg::NextCase),
            O(Op::Len),
            O(Op::Ge),
            C(Cfg::NextCase),
            Each(F::Keys, Role::Load),
            O(Op::MatchKeys),
            C(Cfg::NextCase),
            Each(F::Patterns, Role::Pattern),
        ],
        "codegen_pattern_mapping",
    ),
];

/// `MatchClass` extracts every positional and keyword attribute in order
/// before any subpattern compares.
const MATCH_CLASS: &[NodeRule] = &[
    refuse(
        PATTERN,
        &[S::KwdAttrRepeated],
        &[Refuse(R::ClassPatternAttributeRepeated)],
    ),
    refuse(
        PATTERN,
        &[S::CaptureRepeated],
        &[Refuse(R::PatternNameRepeated)],
    ),
    rule(
        PATTERN,
        &[],
        &[
            Eval(F::Cls),
            O(Op::MatchClass),
            C(Cfg::NextCase),
            Each(F::Patterns, Role::Pattern),
            Each(F::KwdPatterns, Role::Pattern),
        ],
        "codegen_pattern_class",
    ),
];

const MATCH_STAR: &[NodeRule] = &[
    rule(PATTERN, &[S::Wildcard], &[Discard], "codegen_pattern_star"),
    rule(PATTERN, &[], &[Bind(Ident::Name)], "codegen_pattern_star"),
];

const MATCH_AS: &[NodeRule] = &[
    rule(
        PATTERN,
        &[S::NoPattern, S::Wildcard],
        &[Discard, O(Op::ConstBool)],
        "codegen_pattern_as",
    ),
    rule(
        PATTERN,
        &[S::NoPattern],
        &[Bind(Ident::Name), O(Op::ConstBool)],
        "codegen_pattern_as",
    ),
    rule(
        PATTERN,
        &[],
        &[
            EvalIn(F::Pattern, Role::Pattern),
            C(Cfg::NextCase),
            Bind(Ident::Name),
            O(Op::ConstBool),
        ],
        "codegen_pattern_as",
    ),
];

const MATCH_OR: &[NodeRule] = &[
    refuse(
        PATTERN,
        &[S::AlternativesDiffer],
        &[Refuse(R::AlternativesBindDifferentNames)],
    ),
    rule(PATTERN, &[], &[C(Cfg::Alternatives)], "codegen_pattern_or"),
];

// ----------------------------------------------------------- expressions

const BOOL_OP: &[NodeRule] = &[rule(LOAD, &[], &[C(Cfg::ShortCircuit)], "codegen_boolop")];

/// The value is the expression's result and is bound before it is used.
const NAMED_EXPR: &[NodeRule] = &[rule(
    LOAD,
    &[],
    &[Eval(F::Value), EvalIn(F::Target, Role::Store)],
    "codegen_visit_expr1",
)];

const BIN_OP: &[NodeRule] = &[rule(
    LOAD,
    &[],
    &[
        Eval(F::Left),
        Eval(F::Right),
        Step::Operator(Operator::Binary),
    ],
    "codegen_visit_expr1",
)];

const UNARY_OP: &[NodeRule] = &[rule(
    LOAD,
    &[],
    &[Eval(F::Operand), Step::Operator(Operator::Unary)],
    "codegen_visit_expr1",
)];

const IF_EXP: &[NodeRule] = &[rule(
    LOAD,
    &[],
    &[
        Eval(F::Test),
        O(Op::Truth),
        C(Cfg::Select {
            then: F::Body,
            otherwise: F::Orelse,
        }),
    ],
    "codegen_ifexp",
)];

const DICT: &[NodeRule] = &[rule(
    LOAD,
    &[],
    &[P(Plan::DictDisplay), Attach(Fact::ElementSeed)],
    "codegen_dict",
)];

const SET: &[NodeRule] = &[
    rule(
        LOAD,
        &[S::HasStarred],
        &[
            O(Op::SetBuild),
            Collect {
                field: F::Elts,
                item: Op::SetAdd,
                spread: Op::SetUpdate,
            },
        ],
        "starunpack_helper",
    ),
    rule(
        LOAD,
        &[],
        &[
            Each(F::Elts, Role::Load),
            O(Op::SetBuild),
            Attach(Fact::ElementSeed),
        ],
        "starunpack_helper",
    ),
];

const LIST: &[NodeRule] = &[
    refuse(
        STORE,
        &[S::MultipleStarred],
        &[Refuse(R::MultipleStarredTargets)],
    ),
    rule(
        STORE,
        &[S::HasStarred],
        &[O(Op::UnpackStar), Each(F::Elts, Role::Store)],
        "unpack_helper",
    ),
    rule(
        STORE,
        &[],
        &[O(Op::UnpackSequence), Each(F::Elts, Role::Store)],
        "unpack_helper",
    ),
    rule(DEL, &[], &[Each(F::Elts, Role::Del)], "codegen_list"),
    rule(
        LOAD,
        &[S::HasStarred],
        &[
            O(Op::ListBuild),
            Collect {
                field: F::Elts,
                item: Op::ListAppend,
                spread: Op::ListExtend,
            },
        ],
        "starunpack_helper",
    ),
    rule(
        LOAD,
        &[],
        &[
            Each(F::Elts, Role::Load),
            O(Op::ListBuild),
            Attach(Fact::ElementSeed),
        ],
        "starunpack_helper",
    ),
];

const TUPLE: &[NodeRule] = &[
    refuse(
        STORE,
        &[S::MultipleStarred],
        &[Refuse(R::MultipleStarredTargets)],
    ),
    rule(
        STORE,
        &[S::HasStarred],
        &[O(Op::UnpackStar), Each(F::Elts, Role::Store)],
        "unpack_helper",
    ),
    rule(
        STORE,
        &[],
        &[O(Op::UnpackSequence), Each(F::Elts, Role::Store)],
        "unpack_helper",
    ),
    rule(DEL, &[], &[Each(F::Elts, Role::Del)], "codegen_tuple"),
    rule(
        LOAD,
        &[S::HasStarred],
        &[
            O(Op::ListBuild),
            Collect {
                field: F::Elts,
                item: Op::ListAppend,
                spread: Op::ListExtend,
            },
            O(Op::TupleFromList),
        ],
        "starunpack_helper",
    ),
    rule(
        LOAD,
        &[],
        &[
            Each(F::Elts, Role::Load),
            O(Op::TupleBuild),
            Attach(Fact::ImageLiteral),
            Attach(Fact::ElementSeed),
        ],
        "starunpack_helper",
    ),
];

/// Displays and calls lower their `Starred` children themselves
/// (`Collect`, `CallSchedule`); a `Starred` reached on its own is refused.
const STARRED: &[NodeRule] = &[
    refuse(
        STORE,
        &[S::StarredOutsideSequence],
        &[Refuse(R::StarredTargetOutsideSequence)],
    ),
    rule(
        STORE,
        &[],
        &[EvalIn(F::Value, Role::Store)],
        "unpack_helper",
    ),
    refuse(LOAD, &[], &[Refuse(R::StarredExpressionHere)]),
];

/// List, set and dict comprehensions are inlined on every target minor
/// (PEP 709). An async comprehension needs an async activation.
const LIST_COMP: &[NodeRule] = &[
    refuse(
        LOAD.activation(Activation::Plain),
        &[S::AsyncComprehension],
        &[Refuse(R::AsyncComprehensionOutsideAsyncFunction)],
    ),
    refuse(
        LOAD.activation(Activation::Generator),
        &[S::AsyncComprehension],
        &[Refuse(R::AsyncComprehensionOutsideAsyncFunction)],
    ),
    refuse(
        LOAD.minors(Minors::UPTO_314),
        &[S::StarredElement],
        &[Refuse(R::ComprehensionUnpackingBefore315)],
    ),
    rule(
        LOAD,
        &[S::StarredElement],
        &[
            P(Plan::Comprehension),
            Enter(Region::InlineComprehension),
            O(Op::ListBuild),
            Clauses(F::Generators, Element::ListExtend),
            Leave(Region::InlineComprehension),
        ],
        "codegen_listcomp",
    ),
    rule(
        LOAD,
        &[],
        &[
            P(Plan::Comprehension),
            Enter(Region::InlineComprehension),
            O(Op::ListBuild),
            Clauses(F::Generators, Element::ListAppend),
            Leave(Region::InlineComprehension),
        ],
        "codegen_listcomp",
    ),
];

const SET_COMP: &[NodeRule] = &[
    refuse(
        LOAD.activation(Activation::Plain),
        &[S::AsyncComprehension],
        &[Refuse(R::AsyncComprehensionOutsideAsyncFunction)],
    ),
    refuse(
        LOAD.activation(Activation::Generator),
        &[S::AsyncComprehension],
        &[Refuse(R::AsyncComprehensionOutsideAsyncFunction)],
    ),
    refuse(
        LOAD.minors(Minors::UPTO_314),
        &[S::StarredElement],
        &[Refuse(R::ComprehensionUnpackingBefore315)],
    ),
    rule(
        LOAD,
        &[S::StarredElement],
        &[
            P(Plan::Comprehension),
            Enter(Region::InlineComprehension),
            O(Op::SetBuild),
            Clauses(F::Generators, Element::SetUpdate),
            Leave(Region::InlineComprehension),
        ],
        "codegen_setcomp",
    ),
    rule(
        LOAD,
        &[],
        &[
            P(Plan::Comprehension),
            Enter(Region::InlineComprehension),
            O(Op::SetBuild),
            Clauses(F::Generators, Element::SetAdd),
            Leave(Region::InlineComprehension),
        ],
        "codegen_setcomp",
    ),
];

const DICT_COMP: &[NodeRule] = &[
    refuse(
        LOAD.activation(Activation::Plain),
        &[S::AsyncComprehension],
        &[Refuse(R::AsyncComprehensionOutsideAsyncFunction)],
    ),
    refuse(
        LOAD.activation(Activation::Generator),
        &[S::AsyncComprehension],
        &[Refuse(R::AsyncComprehensionOutsideAsyncFunction)],
    ),
    refuse(
        LOAD.minors(Minors::UPTO_314),
        &[S::DictUnpackComprehension],
        &[Refuse(R::ComprehensionUnpackingBefore315)],
    ),
    rule(
        LOAD,
        &[S::DictUnpackComprehension],
        &[
            P(Plan::Comprehension),
            Enter(Region::InlineComprehension),
            O(Op::DictBuild),
            Clauses(F::Generators, Element::DictUpdate),
            Leave(Region::InlineComprehension),
        ],
        "codegen_dictcomp",
    ),
    rule(
        LOAD,
        &[],
        &[
            P(Plan::Comprehension),
            Enter(Region::InlineComprehension),
            O(Op::DictBuild),
            Clauses(F::Generators, Element::DictSet),
            Leave(Region::InlineComprehension),
        ],
        "codegen_dictcomp",
    ),
];

/// The outer iterator is taken now; the body runs when the generator runs.
/// The deferred body is `Clauses(generators, Yield)`.
const GENERATOR_EXP: &[NodeRule] = &[
    refuse(
        LOAD.minors(Minors::UPTO_314),
        &[S::StarredElement],
        &[Refuse(R::ComprehensionUnpackingBefore315)],
    ),
    rule(
        LOAD,
        &[],
        &[
            P(Plan::Comprehension),
            Defer(Deferral::GeneratorBody),
            Attach(Fact::ActivationLayout),
            MakeFunction,
            O(Op::Call),
        ],
        "codegen_genexp",
    ),
];

/// One clause: the first clause's iterator comes from `Plan::Comprehension`.
const COMPREHENSION: &[NodeRule] = &[
    rule(
        PART.form(Form::Async),
        &[S::FirstClause],
        &[
            Enter(Region::AsyncForLoop),
            C(Cfg::LoopHead),
            Suspend(Suspension::AsyncNext),
            C(Cfg::LoopTest),
            EvalIn(F::Target, Role::Store),
            C(Cfg::Filters),
            Inner,
            C(Cfg::BackEdge),
            Leave(Region::AsyncForLoop),
        ],
        "codegen_async_comprehension_generator",
    ),
    rule(
        PART.form(Form::Async),
        &[],
        &[
            Eval(F::Iter),
            O(Op::AsyncIter),
            Enter(Region::AsyncForLoop),
            C(Cfg::LoopHead),
            Suspend(Suspension::AsyncNext),
            C(Cfg::LoopTest),
            EvalIn(F::Target, Role::Store),
            C(Cfg::Filters),
            Inner,
            C(Cfg::BackEdge),
            Leave(Region::AsyncForLoop),
        ],
        "codegen_async_comprehension_generator",
    ),
    rule(
        PART,
        &[S::FirstClause],
        &[
            Enter(Region::ForLoop),
            C(Cfg::LoopHead),
            O(Op::IterNext),
            C(Cfg::LoopTest),
            EvalIn(F::Target, Role::Store),
            C(Cfg::Filters),
            Inner,
            C(Cfg::BackEdge),
            Leave(Region::ForLoop),
        ],
        "codegen_sync_comprehension_generator",
    ),
    rule(
        PART,
        &[],
        &[
            Eval(F::Iter),
            O(Op::GetIter),
            Enter(Region::ForLoop),
            C(Cfg::LoopHead),
            O(Op::IterNext),
            C(Cfg::LoopTest),
            EvalIn(F::Target, Role::Store),
            C(Cfg::Filters),
            Inner,
            C(Cfg::BackEdge),
            Leave(Region::ForLoop),
        ],
        "codegen_sync_comprehension_generator",
    ),
];

const AWAIT: &[NodeRule] = &[
    refuse(
        LOAD.owner(Owner::Module),
        &[],
        &[Refuse(R::AwaitOutsideFunction)],
    ),
    refuse(
        LOAD.owner(Owner::Class),
        &[],
        &[Refuse(R::AwaitOutsideFunction)],
    ),
    refuse(
        LOAD.owner(Owner::Annotation),
        &[],
        &[Refuse(R::AwaitInAnnotationScope)],
    ),
    rule(
        LOAD.activation(Activation::AnyAsync),
        &[],
        &[Eval(F::Value), Suspend(Suspension::Await)],
        "codegen_visit_expr1",
    ),
    refuse(LOAD, &[], &[Refuse(R::AwaitOutsideAsyncFunction)]),
];

const YIELD: &[NodeRule] = &[
    refuse(
        LOAD.owner(Owner::Module),
        &[],
        &[Refuse(R::YieldOutsideFunction)],
    ),
    refuse(
        LOAD.owner(Owner::Class),
        &[],
        &[Refuse(R::YieldOutsideFunction)],
    ),
    refuse(
        LOAD.owner(Owner::Annotation),
        &[],
        &[Refuse(R::YieldInAnnotationScope)],
    ),
    rule(
        LOAD,
        &[S::NoValue],
        &[O(Op::ConstNone), Suspend(Suspension::Yield)],
        "codegen_visit_expr1",
    ),
    rule(
        LOAD,
        &[],
        &[Eval(F::Value), Suspend(Suspension::Yield)],
        "codegen_visit_expr1",
    ),
];

/// `iter()` of the operand unless it is a coroutine, then delegation.
const YIELD_FROM: &[NodeRule] = &[
    refuse(
        LOAD.owner(Owner::Module),
        &[],
        &[Refuse(R::YieldFromOutsideFunction)],
    ),
    refuse(
        LOAD.owner(Owner::Class),
        &[],
        &[Refuse(R::YieldFromOutsideFunction)],
    ),
    refuse(
        LOAD.owner(Owner::Annotation),
        &[],
        &[Refuse(R::YieldInAnnotationScope)],
    ),
    refuse(
        LOAD.activation(Activation::AnyAsync),
        &[],
        &[Refuse(R::YieldFromInAsyncFunction)],
    ),
    rule(
        LOAD,
        &[],
        &[
            Eval(F::Value),
            O(Op::GetIter),
            Suspend(Suspension::YieldFrom),
        ],
        "codegen_visit_expr1",
    ),
];

const COMPARE: &[NodeRule] = &[
    rule(
        LOAD,
        &[S::IsWithLiteral],
        &[Refuse(R::IsWithLiteral), C(Cfg::CompareChain)],
        "codegen_compare",
    ),
    rule(
        LOAD,
        &[S::IsNotWithLiteral],
        &[Refuse(R::IsNotWithLiteral), C(Cfg::CompareChain)],
        "codegen_compare",
    ),
    rule(LOAD, &[], &[C(Cfg::CompareChain)], "codegen_compare"),
];

const CALL: &[NodeRule] = &[
    rule(
        LOAD,
        &[S::CallLiteral],
        &[Refuse(R::CallableNotCallable), P(Plan::CallSchedule)],
        "codegen_call",
    ),
    rule(LOAD, &[], &[P(Plan::CallSchedule)], "codegen_call"),
];

/// Under `CallSchedule` and class keywords: the value; `**m` has no name.
const KEYWORD: &[NodeRule] = &[rule(PART, &[], &[Eval(F::Value)], "codegen_call_helper")];

/// Value, conversion, then `format(value, spec)` (an empty spec when absent).
const FORMATTED_VALUE: &[NodeRule] = &[
    rule(
        LOAD,
        &[S::HasFormatSpec],
        &[
            Eval(F::Value),
            Step::Operator(Operator::Conversion),
            Eval(F::FormatSpec),
            O(Op::FormatSpec),
        ],
        "codegen_formatted_value",
    ),
    rule(
        LOAD,
        &[],
        &[
            Eval(F::Value),
            Step::Operator(Operator::Conversion),
            O(Op::FormatSpec),
        ],
        "codegen_formatted_value",
    ),
];

const JOINED_STR: &[NodeRule] = &[rule(
    LOAD,
    &[],
    &[Each(F::Values, Role::Load), O(Op::StringJoin)],
    "codegen_joined_str",
)];

/// An interpolation keeps its value, source text, conversion and spec
/// unformatted for the template.
const INTERPOLATION: &[NodeRule] = &[rule(
    LOAD,
    &[],
    &[Eval(F::Value), Eval(F::FormatSpec), O(Op::Call)],
    "codegen_interpolation",
)];

const TEMPLATE_STR: &[NodeRule] = &[
    refuse(
        LOAD.minors(Minors::UPTO_313),
        &[],
        &[Refuse(R::TemplateStringBefore314)],
    ),
    rule(
        LOAD,
        &[],
        &[Each(F::Values, Role::Load), O(Op::Call)],
        "codegen_template_str",
    ),
];

const CONSTANT: &[NodeRule] = &[
    rule(LOAD, &[S::ConstStr], &[O(Op::ConstStr)], "codegen_constant"),
    rule(
        LOAD,
        &[S::ConstBytes],
        &[O(Op::ConstBytes)],
        "codegen_constant",
    ),
    rule(
        LOAD,
        &[S::ConstIntSmall],
        &[O(Op::ConstInt)],
        "codegen_constant",
    ),
    rule(
        LOAD,
        &[S::ConstIntWide],
        &[O(Op::ConstBigInt)],
        "codegen_constant",
    ),
    rule(
        LOAD,
        &[S::ConstFloat],
        &[O(Op::ConstFloat)],
        "codegen_constant",
    ),
    rule(
        LOAD,
        &[S::ConstComplex],
        &[O(Op::ConstComplex)],
        "codegen_constant",
    ),
    rule(
        LOAD,
        &[S::ConstTrue],
        &[O(Op::ConstBool)],
        "codegen_constant",
    ),
    rule(
        LOAD,
        &[S::ConstFalse],
        &[O(Op::ConstBool)],
        "codegen_constant",
    ),
    rule(
        LOAD,
        &[S::ConstNone],
        &[O(Op::ConstNone)],
        "codegen_constant",
    ),
    rule(
        LOAD,
        &[S::ConstEllipsis],
        &[O(Op::ConstEllipsis)],
        "codegen_constant",
    ),
];

const ATTRIBUTE: &[NodeRule] = &[
    rule(
        LOAD,
        &[],
        &[Eval(F::Value), O(Op::AttrLoad)],
        "codegen_visit_expr1",
    ),
    rule(
        STORE,
        &[],
        &[Eval(F::Value), O(Op::AttrStore)],
        "codegen_visit_expr1",
    ),
    rule(
        DEL,
        &[],
        &[Eval(F::Value), O(Op::AttrDel)],
        "codegen_visit_expr1",
    ),
    rule(
        AUG_LOAD,
        &[],
        &[Eval(F::Value), O(Op::AttrLoad)],
        "codegen_augassign",
    ),
    rule(AUG_STORE, &[], &[O(Op::AttrStore)], "codegen_augassign"),
    rule(
        CHECK,
        &[],
        &[Eval(F::Value), Discard],
        "codegen_check_ann_expr",
    ),
];

const SUBSCRIPT: &[NodeRule] = &[
    rule(
        LOAD,
        &[S::SubscriptLiteral],
        &[
            Refuse(R::SubscriptNotSubscriptable),
            Eval(F::Value),
            Eval(F::Slice),
            O(Op::ItemLoad),
        ],
        "codegen_subscript",
    ),
    rule(
        LOAD,
        &[],
        &[Eval(F::Value), Eval(F::Slice), O(Op::ItemLoad)],
        "codegen_subscript",
    ),
    rule(
        STORE,
        &[],
        &[Eval(F::Value), Eval(F::Slice), O(Op::ItemStore)],
        "codegen_subscript",
    ),
    rule(
        DEL,
        &[],
        &[Eval(F::Value), Eval(F::Slice), O(Op::ItemDel)],
        "codegen_subscript",
    ),
    rule(
        AUG_LOAD,
        &[],
        &[Eval(F::Value), Eval(F::Slice), O(Op::ItemLoad)],
        "codegen_augassign",
    ),
    rule(AUG_STORE, &[], &[O(Op::ItemStore)], "codegen_augassign"),
    rule(
        CHECK,
        &[],
        &[Eval(F::Value), Discard, Eval(F::Slice), Discard],
        "codegen_check_ann_expr",
    ),
];

/// Absent bounds are `None`.
const SLICE: &[NodeRule] = &[rule(
    LOAD,
    &[],
    &[
        Eval(F::Lower),
        Eval(F::Upper),
        Eval(F::Step),
        O(Op::SliceBuild),
    ],
    "codegen_slice",
)];

const NAME: &[NodeRule] = &[
    refuse(STORE, &[S::DebugName], &[Refuse(R::AssignDebug)]),
    refuse(DEL, &[S::DebugName], &[Refuse(R::DeleteDebug)]),
    rule(LOAD, &[], &[Load(Ident::Id)], "codegen_nameop"),
    rule(STORE, &[], &[Bind(Ident::Id)], "codegen_nameop"),
    rule(DEL, &[], &[Unbind(Ident::Id)], "codegen_nameop"),
    rule(AUG_LOAD, &[], &[Load(Ident::Id)], "codegen_augassign"),
    rule(AUG_STORE, &[], &[Bind(Ident::Id)], "codegen_augassign"),
    rule(CHECK, &[], &[], "codegen_check_ann_expr"),
];

/// The rules for a node kind, first match wins. Exhaustive over [`NodeKind`].
pub const fn rules(node: NodeKind) -> &'static [NodeRule] {
    use NodeKind as N;
    match node {
        N::Module => MODULE,
        N::FunctionDef => FUNCTION_DEF,
        N::ClassDef => CLASS_DEF,
        N::Return => RETURN,
        N::Delete => DELETE,
        N::Assign => ASSIGN,
        N::TypeAlias => TYPE_ALIAS,
        N::AugAssign => AUG_ASSIGN,
        N::AnnAssign => ANN_ASSIGN,
        N::For => FOR,
        N::While => WHILE,
        N::If => IF,
        N::With => WITH,
        N::Match => MATCH,
        N::Raise => RAISE,
        N::Try => TRY,
        N::Assert => ASSERT,
        N::Import => IMPORT,
        N::ImportFrom => IMPORT_FROM,
        N::Global => DECLARATION,
        N::Nonlocal => NONLOCAL,
        N::Expr => EXPR,
        N::Pass => PASS,
        N::Break => BREAK,
        N::Continue => CONTINUE,
        N::BoolOp => BOOL_OP,
        N::NamedExpr => NAMED_EXPR,
        N::BinOp => BIN_OP,
        N::UnaryOp => UNARY_OP,
        N::Lambda => LAMBDA,
        N::IfExp => IF_EXP,
        N::Dict => DICT,
        N::Set => SET,
        N::ListComp => LIST_COMP,
        N::SetComp => SET_COMP,
        N::DictComp => DICT_COMP,
        N::GeneratorExp => GENERATOR_EXP,
        N::Await => AWAIT,
        N::Yield => YIELD,
        N::YieldFrom => YIELD_FROM,
        N::Compare => COMPARE,
        N::Call => CALL,
        N::FormattedValue => FORMATTED_VALUE,
        N::Interpolation => INTERPOLATION,
        N::JoinedStr => JOINED_STR,
        N::TemplateStr => TEMPLATE_STR,
        N::Constant => CONSTANT,
        N::Attribute => ATTRIBUTE,
        N::Subscript => SUBSCRIPT,
        N::Starred => STARRED,
        N::Name => NAME,
        N::List => LIST,
        N::Tuple => TUPLE,
        N::Slice => SLICE,
        N::Comprehension => COMPREHENSION,
        N::ExceptHandler => EXCEPT_HANDLER,
        N::Arguments => ARGUMENTS,
        N::Arg => ARG,
        N::Keyword => KEYWORD,
        N::Alias => ALIAS,
        N::WithItem => WITH_ITEM,
        N::MatchCase => MATCH_CASE,
        N::MatchValue => MATCH_VALUE,
        N::MatchSingleton => MATCH_SINGLETON,
        N::MatchSequence => MATCH_SEQUENCE,
        N::MatchMapping => MATCH_MAPPING,
        N::MatchClass => MATCH_CLASS,
        N::MatchStar => MATCH_STAR,
        N::MatchAs => MATCH_AS,
        N::MatchOr => MATCH_OR,
        N::TypeVar | N::ParamSpec | N::TypeVarTuple => TYPE_PARAM,
    }
}

/// Every node kind has at least one rule.
const fn every_kind_has_rules() -> bool {
    let mut index = 0;
    while index < NodeKind::ALL.len() {
        if rules(NodeKind::ALL[index]).is_empty() {
            return false;
        }
        index += 1;
    }
    true
}

const _: () = assert!(every_kind_has_rules(), "a NodeKind has no lowering rule");
