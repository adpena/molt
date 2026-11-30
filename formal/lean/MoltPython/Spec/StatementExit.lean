/-!
A statement's control transfer at a cleanup boundary. This is not a second
statement interpreter. It composes the body and cleanup outcomes; the
existing expression evaluator is independent of this statement-level rule.
The exception payload is abstract; resumable frames are not modeled here.
-/
namespace MoltPython.Spec

inductive StatementExit (Value Exception : Type) where
  | fallthrough
  | returnValue (value : Value)
  | raiseException (exception : Exception)
  | breakLoop
  | continueLoop
  | diverge
  deriving DecidableEq, Repr

variable {V E : Type}

/-- Cleanup runs only after the body produces a control transfer. A normal
cleanup leaves that transfer pending. An abrupt cleanup replaces it. -/
def observeFinally (pending : StatementExit V E)
    (cleanup : Unit → StatementExit V E) : Bool × StatementExit V E :=
  match pending with
  | .diverge => (false, .diverge)
  | exit =>
    (true, match cleanup () with
      | .fallthrough => exit
      | replacement => replacement)

/-- A pending exception takes precedence over a surrounding handled exception. -/
def activeFinally (pending : StatementExit V E) (ambient : Option E) : Option E :=
  match pending with
  | .raiseException exception => some exception
  | _ => ambient

/-- Reuse the same exit composition, making the active exception available
to the cleanup action. This does not run cleanup on a diverging path. -/
def observeFinallyWithActive (pending : StatementExit V E) (ambient : Option E)
    (cleanup : Option E → StatementExit V E) : Bool × StatementExit V E :=
  observeFinally pending fun _ => cleanup (activeFinally pending ambient)

theorem finally_pending_is_active (exception : E) (ambient : Option E)
    (cleanup : Option E → StatementExit V E) :
    observeFinallyWithActive (.raiseException exception) ambient cleanup =
      observeFinally (.raiseException exception) (fun _ => cleanup (some exception)) := rfl

theorem finally_context_unreached (ambient : Option E) (cleanup : Option E → StatementExit V E) :
    observeFinallyWithActive .diverge ambient cleanup = (false, .diverge) := rfl

def finishFinally (pending : StatementExit V E)
    (cleanup : Unit → StatementExit V E) : StatementExit V E :=
  (observeFinally pending cleanup).2

theorem finally_fallthrough (pending : StatementExit V E) :
    finishFinally pending (fun _ => .fallthrough) = pending := by
  cases pending <;> rfl

theorem finally_overrides (pending replacement : StatementExit V E)
    (reached : pending ≠ .diverge) (abrupt : replacement ≠ .fallthrough) :
    finishFinally pending (fun _ => replacement) = replacement := by
  cases pending <;> cases replacement <;> simp_all [finishFinally, observeFinally]

theorem finally_unreached (cleanup : Unit → StatementExit V E) :
    finishFinally .diverge cleanup = .diverge := rfl

/-- Symbolic references stand for distinct, already allocated exception
identities. No traceback, cycle surgery, or repeated explicit raise is modeled. -/
structure ExceptionLinks (Identity : Type) where
  identity : Identity
  context : Option Identity
  cause : Option Identity
  suppressed : Bool

inductive RaiseCause (Identity : Type) where
  | implicit
  | explicit (identity : Identity)
  | suppress

def ExceptionLinks.fresh {Identity : Type} (identity : Identity) (active : Option (ExceptionLinks Identity))
    (mode : RaiseCause Identity) : ExceptionLinks Identity :=
  let context := active.map (·.identity)
  match mode with
  | .implicit => ⟨identity, context, none, false⟩
  | .explicit cause => ⟨identity, context, some cause, true⟩
  | .suppress => ⟨identity, context, none, true⟩

theorem fresh_raise_keeps_context {Identity : Type} (identity : Identity) (active : Option (ExceptionLinks Identity))
    (mode : RaiseCause Identity) :
    (ExceptionLinks.fresh identity active mode).context = active.map (·.identity) := by
  cases mode <;> rfl

/-- Running handled state owns its local levels and borrows the current
caller. Only the owned part is stored while suspended. -/
structure RunningHandlers (E : Type) where
  caller : Option E
  owned : List E

namespace RunningHandlers

def observe (state : RunningHandlers E) : Option E :=
  state.owned.head?.orElse (fun _ => state.caller)

def resume (saved : List E) (caller : Option E) : RunningHandlers E :=
  ⟨caller, saved⟩

def suspend (state : RunningHandlers E) : List E × Option E :=
  (state.owned, state.caller)

def enter (state : RunningHandlers E) (exception : E) : RunningHandlers E :=
  { state with owned := exception :: state.owned }

def leave (state : RunningHandlers E) : Option (RunningHandlers E) :=
  match state.owned with
  | [] => none
  | _ :: rest => some { state with owned := rest }

theorem resumed_local_takes_priority (exception : E) (rest : List E) (caller : Option E) :
    (resume (exception :: rest) caller).observe = some exception := rfl

theorem last_handler_restores_current_caller (exception : E) (caller : Option E) :
    ((resume [exception] caller).leave.bind observe) = caller := rfl

theorem suspend_returns_current_caller (state : RunningHandlers E) :
    state.suspend.2 = state.caller := rfl

end RunningHandlers

end MoltPython.Spec
