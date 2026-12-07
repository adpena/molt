//! Family 1: node rules.
//!
//! [`rules`] gives, for each [`NodeKind`], its rules in priority order. The
//! emitter takes the first rule whose [`Key`] and [`Shape`]s match the node
//! and its context, then runs the rule's steps in order. Steps state the
//! evaluation order and the observable effects; a differential test and the
//! emitter read the same row.

use super::ops::LoweringOp as Op;
use super::refusals::RefusalKind;
use super::regions::RegionKind as Region;
#[allow(unused_imports)]
use super::{Activation, Deferral, Form, Minors, Owner, Plan, Suspension};
use super::{Cfg, Field as F, Ident, Key, NodeKind, Operator, Role, Shape, Step};

/// One lowering rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeRule {
    pub key: Key,
    /// Every listed shape must hold.
    pub shape: &'static [Shape],
    pub steps: &'static [Step],
    /// The pinned CPython function that is the evaluation-order oracle.
    pub cpython: &'static str,
}

const fn rule(
    key: Key,
    shape: &'static [Shape],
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

use Step::{Bind, Cfg as C, Each, Eval, EvalIn, Exit, Load, Op as O, Refuse, Suite, Unbind};
#[allow(unused_imports)]
use Step::{Defer, Discard, Enter, Leave, Plan as P, Suspend};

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

const WHILE: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[
        C(Cfg::LoopHead),
        Eval(F::Test),
        O(Op::Truth),
        C(Cfg::LoopTest),
        Enter(Region::WhileLoop),
        Suite(F::Body),
        Leave(Region::WhileLoop),
        C(Cfg::BackEdge),
        C(Cfg::LoopElse),
    ],
    "codegen_while",
)];

const BREAK: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[Exit(super::Exit::Break)],
    "codegen_break",
)];
const CONTINUE: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[Exit(super::Exit::Continue)],
    "codegen_continue",
)];

const RETURN: &[NodeRule] = &[
    rule(
        STMT.owner(Owner::Module),
        &[],
        &[Refuse(RefusalKind::ReturnOutsideFunction)],
        "codegen_return",
    ),
    rule(
        STMT.owner(Owner::Class),
        &[],
        &[Refuse(RefusalKind::ReturnOutsideFunction)],
        "codegen_return",
    ),
    rule(
        STMT.activation(Activation::AsyncGenerator),
        &[Shape::HasValue],
        &[Refuse(RefusalKind::ReturnValueInAsyncGenerator)],
        "codegen_return",
    ),
    rule(
        STMT,
        &[Shape::NoValue],
        &[O(Op::ConstNone), Exit(super::Exit::Return)],
        "codegen_return",
    ),
    rule(
        STMT,
        &[],
        &[Eval(F::Value), Exit(super::Exit::Return)],
        "codegen_return",
    ),
];

const NAME: &[NodeRule] = &[
    rule(LOAD, &[], &[Load(Ident::Id)], "codegen_nameop"),
    rule(STORE, &[], &[Bind(Ident::Id)], "codegen_nameop"),
    rule(DEL, &[], &[Unbind(Ident::Id)], "codegen_nameop"),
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
];

const ASSIGN: &[NodeRule] = &[rule(
    STMT,
    &[],
    &[Eval(F::Value), Each(F::Targets, Role::Store)],
    "codegen_visit_stmt",
)];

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

/// Placeholder for a node kind whose rows land in the next commit.
const UNFILLED: &[NodeRule] = &[];

/// The rules for a node kind, first match wins. Exhaustive over [`NodeKind`].
pub const fn rules(node: NodeKind) -> &'static [NodeRule] {
    use NodeKind as N;
    match node {
        N::If => IF,
        N::While => WHILE,
        N::Break => BREAK,
        N::Continue => CONTINUE,
        N::Return => RETURN,
        N::Name => NAME,
        N::Attribute => ATTRIBUTE,
        N::Assign => ASSIGN,
        N::AugAssign => AUG_ASSIGN,
        N::Module
        | N::FunctionDef
        | N::ClassDef
        | N::Delete
        | N::TypeAlias
        | N::AnnAssign
        | N::For
        | N::With
        | N::Match
        | N::Raise
        | N::Try
        | N::Assert
        | N::Import
        | N::ImportFrom
        | N::Global
        | N::Nonlocal
        | N::Expr
        | N::Pass
        | N::BoolOp
        | N::NamedExpr
        | N::BinOp
        | N::UnaryOp
        | N::Lambda
        | N::IfExp
        | N::Dict
        | N::Set
        | N::ListComp
        | N::SetComp
        | N::DictComp
        | N::GeneratorExp
        | N::Await
        | N::Yield
        | N::YieldFrom
        | N::Compare
        | N::Call
        | N::FormattedValue
        | N::Interpolation
        | N::JoinedStr
        | N::TemplateStr
        | N::Constant
        | N::Subscript
        | N::Starred
        | N::List
        | N::Tuple
        | N::Slice
        | N::Comprehension
        | N::ExceptHandler
        | N::Arguments
        | N::Arg
        | N::Keyword
        | N::Alias
        | N::WithItem
        | N::MatchCase
        | N::MatchValue
        | N::MatchSingleton
        | N::MatchSequence
        | N::MatchMapping
        | N::MatchClass
        | N::MatchStar
        | N::MatchAs
        | N::MatchOr
        | N::TypeVar
        | N::ParamSpec
        | N::TypeVarTuple => UNFILLED,
    }
}
