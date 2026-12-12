//! Family 4: the one region state machine.
//!
//! The emitter keeps ONE lexical stack of [`RegionKind`]. It replaces the
//! Python frontend's four parallel stacks (`try_scopes`, `try_end_labels`,
//! `active_exceptions`, `loop_scopes`) and the separate `HandlerLevel` enum.
//! An abrupt exit walks the stack from the innermost region outward and runs
//! each region's [`region_exit`] actions until a region terminates the exit.
//! This is CPython's `codegen_unwind_fblock_stack` (`Python/codegen.c`,
//! 3.13+; `compiler_unwind_fblock_stack` in 3.12 `Python/compile.c`).
//!
//! The emitter materializes every transfer into existing TIR: pending
//! completions and live values travel as block arguments on synchronous
//! edges, and in activation frame slots across a suspension
//! (`crate::tir::blocks`, `StateDispatch`). No consumer may rebuild region
//! semantics from operation sequences.
//!
//! CPython `fblocktype` correspondence: `WHILE_LOOP` -> [`RegionKind::WhileLoop`],
//! `FOR_LOOP` -> `ForLoop`, `ASYNC_COMPREHENSION_GENERATOR` -> `AsyncForLoop`,
//! `TRY_EXCEPT` -> `TryBody`/`TryStarBody`, `HANDLER_CLEANUP` -> `Handler`,
//! `EXCEPTION_GROUP_HANDLER` -> `StarHandler`, `FINALLY_TRY` -> `FinallyBody`,
//! `FINALLY_END` -> `FinallyCleanup`, `WITH`/`ASYNC_WITH` -> `With`/`AsyncWith`,
//! `STOP_ITERATION` -> `Activation`. `POP_VALUE` and `EXCEPTION_HANDLER` are
//! stack-machine artifacts with no SSA meaning. Molt adds
//! `InlineComprehension` for PEP 709 binding restoration.

use super::refusals::RefusalKind;

/// A region on the lexical region stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegionKind {
    WhileLoop,
    /// Owns the iterator from `GetIter`.
    ForLoop,
    /// `async for`; owns the asynchronous iterator from `__aiter__`.
    AsyncForLoop,
    /// The protected body of `try` with ordinary handlers.
    TryBody,
    /// The protected body of `try` with `except*` handlers.
    TryStarBody,
    /// An `except` clause body: the caught exception is active and the
    /// handler name, if any, is bound.
    Handler,
    /// An `except*` clause body: the matched subgroup is active.
    StarHandler,
    /// A body (and its handlers and `else`) protected by `finally`.
    FinallyBody,
    /// The `finally` suite, running with a parked completion.
    FinallyCleanup,
    /// A `with` item's body; owns the bound `__exit__` and the manager.
    With,
    /// An `async with` item's body; owns the bound `__aexit__`.
    AsyncWith,
    /// A PEP 709 inlined list, set or dict comprehension: its targets shadow
    /// enclosing bindings, which are restored on every exit.
    InlineComprehension,
    /// The function, generator, coroutine or async generator boundary.
    Activation,
}

/// A transition out of (or back into) a region.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Exit {
    /// The region's body completed and the region is popped.
    Normal,
    Break,
    Continue,
    Return,
    /// An exception propagates out of the region's body.
    Raise,
    /// The activation suspends (`yield`, `await`) inside the region.
    Suspend,
    /// The activation resumes inside the region by send, throw or close.
    Resume,
}

/// One action of a region transition, run in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionAction {
    /// The region does not consume the exit; continue with the next region
    /// outward.
    PassOutward,
    /// `continue` ends here: branch to the loop head.
    GotoLoopHead,
    /// `break` ends here: branch past the loop, skipping its `else`.
    GotoLoopExit,
    /// Release the loop's owned iterator.
    ReleaseIterator,
    /// Close the protected range (`TryEnd`).
    CloseProtected,
    /// Re-open the protected range after resumption (`TryStart`).
    ReopenProtected,
    /// Normal completion of a `try` body enters its `else` suite.
    EnterElse,
    /// Match the pending exception against handlers in order; the first match
    /// installs it as the caught exception and enters [`RegionKind::Handler`].
    /// No match re-raises it outward.
    DispatchHandlers,
    /// Split the pending exception group against `except*` clauses in order;
    /// each non-empty match enters [`RegionKind::StarHandler`].
    DispatchStarHandlers,
    /// Collect an exception raised in an `except*` body for recombination.
    CollectRaised,
    /// After the last `except*` clause: combine raised and unmatched parts
    /// (`ExceptionGroupCombine`) and re-raise if non-empty.
    Recombine,
    /// Continue with the next `except*` clause.
    NextStarClause,
    /// Restore the previously caught exception (`ExceptionPop`).
    RestoreCaught,
    /// `name = None; del name` for `except ... as name`.
    ClearHandlerName,
    /// Hold the pending completion (return value, exception or loop target)
    /// while cleanup runs.
    ParkCompletion,
    /// Lower a copy of the `finally` suite for this edge inside
    /// [`RegionKind::FinallyCleanup`].
    RunFinalbody,
    /// Re-issue the parked completion after cleanup falls through.
    ResumeCompletion,
    /// A new completion replaced the parked one: release its payload now.
    DropParkedCompletion,
    /// Call the bound exit with `(None, None, None)` and discard the result.
    CallExitNormal,
    /// Call the bound exit with the pending exception's type, value and
    /// traceback while that exception is the caught exception.
    CallExitException,
    /// Await the exit call's result (`async with`).
    AwaitExit,
    /// Test the exit result's truth: true suppresses the exception and
    /// continues after the statement; false re-raises it.
    TestSuppress,
    /// Restore the bindings an inlined comprehension shadowed.
    RestoreInlineBindings,
    /// Complete the activation: `Return` terminator, or `StopIteration(value)`
    /// for a generator, or the coroutine result.
    CompleteActivation,
    /// PEP 479: a `StopIteration` (or `StopAsyncIteration` in an async
    /// generator) leaving the body becomes `RuntimeError`.
    StopIterationToRuntimeError,
    /// Store the region's owned values in activation frame slots.
    SaveFrameState,
    /// Reload the region's owned values from frame slots.
    ReloadFrameState,
    /// The pair cannot occur: the syntax cannot place this exit here.
    Unreachable,
    /// The pair is a compile-time error.
    Refuse(RefusalKind),
}

/// Exception state on the outgoing edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExcState {
    Unchanged,
    /// A pending (raised, not caught) exception propagates.
    Raised,
    /// The pending exception is installed as the caught exception for the
    /// duration of the actions.
    Handled,
    /// The previously caught exception is restored.
    Restored,
}

/// Values a region owns across its edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owned {
    Iterator,
    AsyncIterator,
    /// The bound `__exit__`/`__aexit__` and the manager.
    ExitMethod,
    /// The caught exception and the one it replaced.
    CaughtException,
    /// The parked completion and its payload.
    ParkedCompletion,
    /// The enclosing bindings an inlined comprehension shadows.
    ShadowedBindings,
}

/// One region transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionExit {
    pub actions: &'static [RegionAction],
    pub exc: ExcState,
    /// Values live on the edge that the actions consume or carry.
    pub owns: &'static [Owned],
}

use ExcState as X;
use Owned as O;
use RegionAction as A;

const fn row(
    actions: &'static [RegionAction],
    exc: ExcState,
    owns: &'static [Owned],
) -> RegionExit {
    RegionExit { actions, exc, owns }
}

const PASS: RegionExit = row(&[A::PassOutward], X::Unchanged, &[]);
const PASS_RAISED: RegionExit = row(&[A::PassOutward], X::Raised, &[]);
const POP: RegionExit = row(&[], X::Unchanged, &[]);
const UNREACHABLE: RegionExit = row(&[A::Unreachable], X::Unchanged, &[]);

/// The region transition for `(region, exit)`. Total: rustc rejects a
/// missing pair.
pub const fn region_exit(region: RegionKind, exit: Exit) -> RegionExit {
    use Exit as E;
    use RegionKind as R;
    match (region, exit) {
        // Loops. A false test or exhaustion leaves through `Cfg::LoopElse`,
        // not through a region transition.
        (R::WhileLoop, E::Normal) => POP,
        (R::WhileLoop, E::Break) => row(&[A::GotoLoopExit], X::Unchanged, &[]),
        (R::WhileLoop, E::Continue) => row(&[A::GotoLoopHead], X::Unchanged, &[]),
        (R::WhileLoop, E::Return) => PASS,
        (R::WhileLoop, E::Raise) => PASS_RAISED,
        (R::WhileLoop, E::Suspend | E::Resume) => POP,

        (R::ForLoop, E::Normal) => row(&[A::ReleaseIterator], X::Unchanged, &[O::Iterator]),
        (R::ForLoop, E::Break) => row(
            &[A::ReleaseIterator, A::GotoLoopExit],
            X::Unchanged,
            &[O::Iterator],
        ),
        (R::ForLoop, E::Continue) => row(&[A::GotoLoopHead], X::Unchanged, &[O::Iterator]),
        (R::ForLoop, E::Return) => row(
            &[A::ReleaseIterator, A::PassOutward],
            X::Unchanged,
            &[O::Iterator],
        ),
        (R::ForLoop, E::Raise) => row(
            &[A::ReleaseIterator, A::PassOutward],
            X::Raised,
            &[O::Iterator],
        ),
        (R::ForLoop, E::Suspend) => row(&[A::SaveFrameState], X::Unchanged, &[O::Iterator]),
        (R::ForLoop, E::Resume) => row(&[A::ReloadFrameState], X::Unchanged, &[O::Iterator]),

        (R::AsyncForLoop, E::Normal) => {
            row(&[A::ReleaseIterator], X::Unchanged, &[O::AsyncIterator])
        }
        (R::AsyncForLoop, E::Break) => row(
            &[A::ReleaseIterator, A::GotoLoopExit],
            X::Unchanged,
            &[O::AsyncIterator],
        ),
        (R::AsyncForLoop, E::Continue) => {
            row(&[A::GotoLoopHead], X::Unchanged, &[O::AsyncIterator])
        }
        (R::AsyncForLoop, E::Return) => row(
            &[A::ReleaseIterator, A::PassOutward],
            X::Unchanged,
            &[O::AsyncIterator],
        ),
        (R::AsyncForLoop, E::Raise) => row(
            &[A::ReleaseIterator, A::PassOutward],
            X::Raised,
            &[O::AsyncIterator],
        ),
        (R::AsyncForLoop, E::Suspend) => {
            row(&[A::SaveFrameState], X::Unchanged, &[O::AsyncIterator])
        }
        (R::AsyncForLoop, E::Resume) => {
            row(&[A::ReloadFrameState], X::Unchanged, &[O::AsyncIterator])
        }

        // `try` bodies.
        (R::TryBody | R::TryStarBody, E::Normal) => {
            row(&[A::CloseProtected, A::EnterElse], X::Unchanged, &[])
        }
        (R::TryBody | R::TryStarBody, E::Break | E::Continue | E::Return) => {
            row(&[A::CloseProtected, A::PassOutward], X::Unchanged, &[])
        }
        (R::TryBody, E::Raise) => row(&[A::CloseProtected, A::DispatchHandlers], X::Raised, &[]),
        (R::TryStarBody, E::Raise) => row(
            &[A::CloseProtected, A::DispatchStarHandlers],
            X::Raised,
            &[],
        ),
        (R::TryBody | R::TryStarBody, E::Suspend) => row(&[A::SaveFrameState], X::Unchanged, &[]),
        (R::TryBody | R::TryStarBody, E::Resume) => row(
            &[A::ReloadFrameState, A::ReopenProtected],
            X::Unchanged,
            &[],
        ),

        // On success and nonlocal control flow CPython pops the caught
        // exception before replacing and deleting the handler target. A
        // propagating exception instead cleans the name before reraising.
        (R::Handler, E::Normal) => row(
            &[A::RestoreCaught, A::ClearHandlerName],
            X::Restored,
            &[O::CaughtException],
        ),
        (R::Handler, E::Break | E::Continue | E::Return) => row(
            &[A::RestoreCaught, A::ClearHandlerName, A::PassOutward],
            X::Restored,
            &[O::CaughtException],
        ),
        (R::Handler, E::Raise) => row(
            &[A::ClearHandlerName, A::RestoreCaught, A::PassOutward],
            X::Raised,
            &[O::CaughtException],
        ),
        (R::Handler | R::StarHandler, E::Suspend) => {
            row(&[A::SaveFrameState], X::Unchanged, &[O::CaughtException])
        }
        (R::Handler | R::StarHandler, E::Resume) => row(
            &[A::ReloadFrameState, A::ReopenProtected],
            X::Unchanged,
            &[O::CaughtException],
        ),
        // CHECK_EG_MATCH replaces the handled exception on a hit.
        // The following matcher still observes it. POP_EXCEPT follows
        // PREP_RERAISE_STAR, once for the entire dispatch.
        (R::StarHandler, E::Normal) => row(
            &[A::ClearHandlerName, A::NextStarClause],
            X::Handled,
            &[O::CaughtException],
        ),
        (R::StarHandler, E::Break) => row(
            &[A::Refuse(RefusalKind::ExceptStarBreak)],
            X::Unchanged,
            &[],
        ),
        (R::StarHandler, E::Continue) => row(
            &[A::Refuse(RefusalKind::ExceptStarContinue)],
            X::Unchanged,
            &[],
        ),
        (R::StarHandler, E::Return) => row(
            &[A::Refuse(RefusalKind::ExceptStarReturn)],
            X::Unchanged,
            &[],
        ),
        (R::StarHandler, E::Raise) => row(
            &[A::ClearHandlerName, A::CollectRaised, A::NextStarClause],
            X::Handled,
            &[O::CaughtException],
        ),

        // `finally`.
        (R::FinallyBody, E::Normal) => {
            row(&[A::CloseProtected, A::RunFinalbody], X::Unchanged, &[])
        }
        (R::FinallyBody, E::Break | E::Continue | E::Return) => row(
            &[
                A::CloseProtected,
                A::ParkCompletion,
                A::RunFinalbody,
                A::ResumeCompletion,
            ],
            X::Unchanged,
            &[O::ParkedCompletion],
        ),
        (R::FinallyBody, E::Raise) => row(
            &[
                A::CloseProtected,
                A::ParkCompletion,
                A::RunFinalbody,
                A::ResumeCompletion,
            ],
            X::Handled,
            &[O::ParkedCompletion],
        ),
        (R::FinallyBody, E::Suspend) => row(&[A::SaveFrameState], X::Unchanged, &[]),
        (R::FinallyBody, E::Resume) => row(
            &[A::ReloadFrameState, A::ReopenProtected],
            X::Unchanged,
            &[],
        ),
        (R::FinallyCleanup, E::Normal) => {
            row(&[A::ResumeCompletion], X::Unchanged, &[O::ParkedCompletion])
        }
        // A new exit replaces the parked completion (3.14+ also warns, see
        // `RefusalKind::FinallyControlFlow`).
        (R::FinallyCleanup, E::Break | E::Continue | E::Return) => row(
            &[A::DropParkedCompletion, A::RestoreCaught, A::PassOutward],
            X::Restored,
            &[O::ParkedCompletion],
        ),
        (R::FinallyCleanup, E::Raise) => row(
            &[A::DropParkedCompletion, A::RestoreCaught, A::PassOutward],
            X::Raised,
            &[O::ParkedCompletion],
        ),
        (R::FinallyCleanup, E::Suspend) => {
            row(&[A::SaveFrameState], X::Unchanged, &[O::ParkedCompletion])
        }
        (R::FinallyCleanup, E::Resume) => row(
            &[A::ReloadFrameState, A::ReopenProtected],
            X::Unchanged,
            &[O::ParkedCompletion],
        ),

        // Context managers. An ordinary exit stays pending across the exit
        // call; a failure in the exit call replaces it.
        (R::With, E::Normal) => row(
            &[A::CloseProtected, A::CallExitNormal],
            X::Unchanged,
            &[O::ExitMethod],
        ),
        (R::With, E::Break | E::Continue | E::Return) => row(
            &[
                A::CloseProtected,
                A::ParkCompletion,
                A::CallExitNormal,
                A::ResumeCompletion,
            ],
            X::Unchanged,
            &[O::ExitMethod, O::ParkedCompletion],
        ),
        (R::With, E::Raise) => row(
            &[A::CloseProtected, A::CallExitException, A::TestSuppress],
            X::Handled,
            &[O::ExitMethod],
        ),
        (R::AsyncWith, E::Normal) => row(
            &[A::CloseProtected, A::CallExitNormal, A::AwaitExit],
            X::Unchanged,
            &[O::ExitMethod],
        ),
        (R::AsyncWith, E::Break | E::Continue | E::Return) => row(
            &[
                A::CloseProtected,
                A::ParkCompletion,
                A::CallExitNormal,
                A::AwaitExit,
                A::ResumeCompletion,
            ],
            X::Unchanged,
            &[O::ExitMethod, O::ParkedCompletion],
        ),
        (R::AsyncWith, E::Raise) => row(
            &[
                A::CloseProtected,
                A::CallExitException,
                A::AwaitExit,
                A::TestSuppress,
            ],
            X::Handled,
            &[O::ExitMethod],
        ),
        (R::With | R::AsyncWith, E::Suspend) => {
            row(&[A::SaveFrameState], X::Unchanged, &[O::ExitMethod])
        }
        (R::With | R::AsyncWith, E::Resume) => row(
            &[A::ReloadFrameState, A::ReopenProtected],
            X::Unchanged,
            &[O::ExitMethod],
        ),

        // Inlined comprehensions are expressions: no statement exit occurs.
        (R::InlineComprehension, E::Normal) => row(
            &[A::RestoreInlineBindings],
            X::Unchanged,
            &[O::ShadowedBindings],
        ),
        (R::InlineComprehension, E::Break | E::Continue | E::Return) => UNREACHABLE,
        (R::InlineComprehension, E::Raise) => row(
            &[A::RestoreInlineBindings, A::PassOutward],
            X::Raised,
            &[O::ShadowedBindings],
        ),
        (R::InlineComprehension, E::Suspend) => {
            row(&[A::SaveFrameState], X::Unchanged, &[O::ShadowedBindings])
        }
        (R::InlineComprehension, E::Resume) => {
            row(&[A::ReloadFrameState], X::Unchanged, &[O::ShadowedBindings])
        }

        // The activation boundary.
        (R::Activation, E::Normal | E::Return) => row(&[A::CompleteActivation], X::Unchanged, &[]),
        (R::Activation, E::Break) => row(
            &[A::Refuse(RefusalKind::BreakOutsideLoop)],
            X::Unchanged,
            &[],
        ),
        (R::Activation, E::Continue) => row(
            &[A::Refuse(RefusalKind::ContinueOutsideLoop)],
            X::Unchanged,
            &[],
        ),
        (R::Activation, E::Raise) => row(
            &[A::StopIterationToRuntimeError, A::PassOutward],
            X::Raised,
            &[],
        ),
        (R::Activation, E::Suspend) => row(&[A::SaveFrameState], X::Unchanged, &[]),
        (R::Activation, E::Resume) => row(&[A::ReloadFrameState], X::Unchanged, &[]),
    }
}
