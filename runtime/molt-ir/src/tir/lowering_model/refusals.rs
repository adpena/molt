//! Family 3: compile-time refusals.
//!
//! Each [`RefusalKind`] is an error or warning the pinned CPython raises for
//! source that Ruff parses: in a target minor's grammar, its symbol table or
//! its code generator. [`RefusalKind::message`] is CPython's exact text for
//! the target minor, checked against `compile()` on 3.12.16, 3.13.18,
//! 3.14.10 and 3.15.2 (2026-12-07); `{}` stands for the identifier,
//! literal type or scope description the diagnostic names.
//!
//! Three outcomes stay distinct:
//! - a refusal here: the target CPython rejects the source too;
//! - a missing emitter or TIR primitive: a readiness failure that blocks the
//!   cutover (`super::ops::MissingPrimitive`), never a refusal;
//! - a contract 0216 exclusion: every current 0216 clause (source
//!   `eval`/`exec`, `__bases__` reassignment, `__build_class__` replacement,
//!   elided class-frame `f_locals`, changed code-object execution fields) is
//!   a runtime `TypeError` raised by the runtime operation itself. Lowering
//!   emits the ordinary call or store; none is a compile-time refusal.

use super::Minors;

/// Where the pinned CPython detects the error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The grammar of one target minor rejects syntax a later minor accepts.
    Grammar,
    /// `Python/ast_preprocess.c` (3.14+), before the symbol table.
    Preprocess,
    /// `Python/symtable.c`.
    Symtable,
    /// `Python/codegen.c` (3.13+) / `Python/compile.c` (3.12).
    Codegen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// `SyntaxError`: the module does not compile.
    Error,
    /// `SyntaxWarning` at compile time: the module compiles.
    Warning,
}

/// A compile-time refusal class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefusalKind {
    // Control flow outside its owner.
    ReturnOutsideFunction,
    YieldOutsideFunction,
    YieldFromOutsideFunction,
    AwaitOutsideFunction,
    AwaitOutsideAsyncFunction,
    AsyncForOutsideAsyncFunction,
    AsyncWithOutsideAsyncFunction,
    AsyncComprehensionOutsideAsyncFunction,
    BreakOutsideLoop,
    ContinueOutsideLoop,
    ReturnValueInAsyncGenerator,
    YieldFromInAsyncFunction,
    YieldInComprehension,
    YieldInGeneratorExpression,
    ExceptStarBreak,
    ExceptStarContinue,
    ExceptStarReturn,
    /// PEP 765: `return`, `break` or `continue` leaving a `finally` suite.
    FinallyControlFlow,
    // Targets.
    MultipleStarredTargets,
    StarredTargetOutsideSequence,
    StarredExpressionHere,
    AssignDebug,
    DeleteDebug,
    // Declarations.
    NonlocalAtModuleLevel,
    ParameterAndGlobal,
    ParameterAndNonlocal,
    NonlocalAndGlobal,
    UsedBeforeGlobal,
    AssignedBeforeGlobal,
    UsedBeforeNonlocal,
    AssignedBeforeNonlocal,
    /// An annotated name declared `global`, in either order.
    AnnotatedGlobal,
    /// An annotated name declared `nonlocal`, in either order.
    AnnotatedNonlocal,
    NoBindingForNonlocal,
    NonlocalTypeParameter,
    DuplicateArgument,
    DuplicateTypeParameter,
    // Assignment expressions.
    NamedExprRebindsIterationVariable,
    NamedExprInComprehensionIterable,
    NamedExprInClassComprehension,
    // Annotation and type-parameter scopes.
    YieldInAnnotationScope,
    AwaitInAnnotationScope,
    NamedExprInAnnotationScope,
    TypeParameterDefaultBefore313,
    NonDefaultAfterDefaultTypeParameter,
    // Imports.
    ImportStarNotAtModule,
    FutureImportNotFirst,
    FutureFeatureUndefined,
    FutureBraces,
    LazyImportBefore315,
    // Handlers.
    BareExceptNotLast,
    UnparenthesizedExceptTypesBefore314,
    // Patterns.
    CaptureMakesRemainingUnreachable,
    WildcardMakesRemainingUnreachable,
    PatternNameRepeated,
    AlternativesBindDifferentNames,
    ClassPatternAttributeRepeated,
    // Version-gated expressions.
    TemplateStringBefore314,
    ComprehensionUnpackingBefore315,
    // Compile-time warnings.
    IsWithLiteral,
    IsNotWithLiteral,
    CallableNotCallable,
    SubscriptNotSubscriptable,
    AssertTuple,
}

impl RefusalKind {
    pub const fn phase(self) -> Phase {
        use RefusalKind as K;
        match self {
            K::TypeParameterDefaultBefore313
            | K::LazyImportBefore315
            | K::UnparenthesizedExceptTypesBefore314
            | K::TemplateStringBefore314
            | K::ComprehensionUnpackingBefore315 => Phase::Grammar,
            K::FinallyControlFlow => Phase::Preprocess,
            K::NonlocalAtModuleLevel
            | K::ParameterAndGlobal
            | K::ParameterAndNonlocal
            | K::NonlocalAndGlobal
            | K::UsedBeforeGlobal
            | K::AssignedBeforeGlobal
            | K::UsedBeforeNonlocal
            | K::AssignedBeforeNonlocal
            | K::AnnotatedGlobal
            | K::AnnotatedNonlocal
            | K::NoBindingForNonlocal
            | K::NonlocalTypeParameter
            | K::DuplicateArgument
            | K::DuplicateTypeParameter
            | K::NamedExprRebindsIterationVariable
            | K::NamedExprInComprehensionIterable
            | K::NamedExprInClassComprehension
            | K::YieldInAnnotationScope
            | K::AwaitInAnnotationScope
            | K::NamedExprInAnnotationScope
            | K::YieldInComprehension
            | K::YieldInGeneratorExpression
            | K::ImportStarNotAtModule
            | K::YieldOutsideFunction
            | K::YieldFromOutsideFunction
            | K::AwaitOutsideFunction => Phase::Symtable,
            K::ReturnOutsideFunction
            | K::AwaitOutsideAsyncFunction
            | K::AsyncForOutsideAsyncFunction
            | K::AsyncWithOutsideAsyncFunction
            | K::AsyncComprehensionOutsideAsyncFunction
            | K::BreakOutsideLoop
            | K::ContinueOutsideLoop
            | K::ReturnValueInAsyncGenerator
            | K::YieldFromInAsyncFunction
            | K::ExceptStarBreak
            | K::ExceptStarContinue
            | K::ExceptStarReturn
            | K::MultipleStarredTargets
            | K::StarredTargetOutsideSequence
            | K::StarredExpressionHere
            | K::AssignDebug
            | K::DeleteDebug
            | K::FutureImportNotFirst
            | K::FutureFeatureUndefined
            | K::FutureBraces
            | K::BareExceptNotLast
            | K::CaptureMakesRemainingUnreachable
            | K::WildcardMakesRemainingUnreachable
            | K::PatternNameRepeated
            | K::AlternativesBindDifferentNames
            | K::ClassPatternAttributeRepeated
            | K::NonDefaultAfterDefaultTypeParameter
            | K::IsWithLiteral
            | K::IsNotWithLiteral
            | K::CallableNotCallable
            | K::SubscriptNotSubscriptable
            | K::AssertTuple => Phase::Codegen,
        }
    }

    pub const fn severity(self) -> Severity {
        match self {
            Self::FinallyControlFlow
            | Self::IsWithLiteral
            | Self::IsNotWithLiteral
            | Self::CallableNotCallable
            | Self::SubscriptNotSubscriptable
            | Self::AssertTuple => Severity::Warning,
            _ => Severity::Error,
        }
    }

    /// The target minors in which CPython raises this.
    pub const fn minors(self) -> Minors {
        match self {
            Self::TypeParameterDefaultBefore313 => Minors::UPTO_312,
            Self::NonDefaultAfterDefaultTypeParameter => Minors::FROM_313,
            Self::UnparenthesizedExceptTypesBefore314 | Self::TemplateStringBefore314 => {
                Minors::UPTO_313
            }
            Self::FinallyControlFlow => Minors::FROM_314,
            Self::LazyImportBefore315 | Self::ComprehensionUnpackingBefore315 => Minors::UPTO_314,
            _ => Minors::ALL,
        }
    }

    /// CPython's message on target `3.minor`.
    pub const fn message(self, minor: u8) -> &'static str {
        use RefusalKind as K;
        match self {
            K::ReturnOutsideFunction => "'return' outside function",
            K::YieldOutsideFunction => "'yield' outside function",
            K::YieldFromOutsideFunction => "'yield from' outside function",
            K::AwaitOutsideFunction => "'await' outside function",
            K::AwaitOutsideAsyncFunction => "'await' outside async function",
            K::AsyncForOutsideAsyncFunction => "'async for' outside async function",
            K::AsyncWithOutsideAsyncFunction => "'async with' outside async function",
            K::AsyncComprehensionOutsideAsyncFunction => {
                "asynchronous comprehension outside of an asynchronous function"
            }
            K::BreakOutsideLoop => "'break' outside loop",
            K::ContinueOutsideLoop => "'continue' not properly in loop",
            K::ReturnValueInAsyncGenerator => "'return' with value in async generator",
            K::YieldFromInAsyncFunction => "'yield from' inside async function",
            K::YieldInComprehension => "'yield' inside list comprehension",
            K::YieldInGeneratorExpression => "'yield' inside generator expression",
            K::ExceptStarBreak | K::ExceptStarContinue | K::ExceptStarReturn => {
                "'break', 'continue' and 'return' cannot appear in an except* block"
            }
            K::FinallyControlFlow => "'{}' in a 'finally' block",
            K::MultipleStarredTargets => "multiple starred expressions in assignment",
            K::StarredTargetOutsideSequence => {
                "starred assignment target must be in a list or tuple"
            }
            K::StarredExpressionHere => "can't use starred expression here",
            K::AssignDebug => "cannot assign to __debug__",
            K::DeleteDebug => "cannot delete __debug__",
            K::NonlocalAtModuleLevel => "nonlocal declaration not allowed at module level",
            K::ParameterAndGlobal => "name '{}' is parameter and global",
            K::ParameterAndNonlocal => "name '{}' is parameter and nonlocal",
            K::NonlocalAndGlobal => "name '{}' is nonlocal and global",
            K::UsedBeforeGlobal => "name '{}' is used prior to global declaration",
            K::AssignedBeforeGlobal => "name '{}' is assigned to before global declaration",
            K::UsedBeforeNonlocal => "name '{}' is used prior to nonlocal declaration",
            K::AssignedBeforeNonlocal => "name '{}' is assigned to before nonlocal declaration",
            K::AnnotatedGlobal => "annotated name '{}' can't be global",
            K::AnnotatedNonlocal => "annotated name '{}' can't be nonlocal",
            K::NoBindingForNonlocal => "no binding for nonlocal '{}' found",
            K::NonlocalTypeParameter => "nonlocal binding not allowed for type parameter '{}'",
            K::DuplicateArgument => {
                if minor >= 15 {
                    "duplicate parameter '{}' in function definition"
                } else {
                    "duplicate argument '{}' in function definition"
                }
            }
            K::DuplicateTypeParameter => "duplicate type parameter '{}'",
            K::NamedExprRebindsIterationVariable => {
                "assignment expression cannot rebind comprehension iteration variable '{}'"
            }
            K::NamedExprInComprehensionIterable => {
                "assignment expression cannot be used in a comprehension iterable expression"
            }
            K::NamedExprInClassComprehension => {
                "assignment expression within a comprehension cannot be used in a class body"
            }
            K::YieldInAnnotationScope => "yield expression cannot be used within {}",
            K::AwaitInAnnotationScope => "await expression cannot be used within {}",
            K::NamedExprInAnnotationScope => "named expression cannot be used within {}",
            K::TypeParameterDefaultBefore313 => "expected '('",
            K::NonDefaultAfterDefaultTypeParameter => {
                "non-default type parameter '{}' follows default type parameter"
            }
            K::ImportStarNotAtModule => "import * only allowed at module level",
            K::FutureImportNotFirst => {
                "from __future__ imports must occur at the beginning of the file"
            }
            K::FutureFeatureUndefined => "future feature {} is not defined",
            K::FutureBraces => "not a chance",
            K::LazyImportBefore315 | K::TemplateStringBefore314 => "invalid syntax",
            K::BareExceptNotLast => "default 'except:' must be last",
            K::UnparenthesizedExceptTypesBefore314 => {
                "multiple exception types must be parenthesized"
            }
            K::CaptureMakesRemainingUnreachable => {
                "name capture '{}' makes remaining patterns unreachable"
            }
            K::WildcardMakesRemainingUnreachable => "wildcard makes remaining patterns unreachable",
            K::PatternNameRepeated => "multiple assignments to name '{}' in pattern",
            K::AlternativesBindDifferentNames => "alternative patterns bind different names",
            K::ClassPatternAttributeRepeated => "attribute name repeated in class pattern: {}",
            K::ComprehensionUnpackingBefore315 => {
                "iterable unpacking cannot be used in comprehension"
            }
            K::IsWithLiteral => "\"is\" with '{}' literal. Did you mean \"==\"?",
            K::IsNotWithLiteral => "\"is not\" with '{}' literal. Did you mean \"!=\"?",
            K::CallableNotCallable => "'{}' object is not callable; perhaps you missed a comma?",
            K::SubscriptNotSubscriptable => {
                "'{}' object is not subscriptable; perhaps you missed a comma?"
            }
            K::AssertTuple => "assertion is always true, perhaps remove parentheses?",
        }
    }
}
