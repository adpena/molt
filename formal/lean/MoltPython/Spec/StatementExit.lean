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
identities. Tracebacks are outside this representation. -/
structure ExceptionLinks (Identity : Type) where
  identity : Identity
  context : Option Identity
  cause : Option Identity
  suppressed : Bool

inductive RaiseCause (Identity : Type) where
  | implicit
  | explicit (identity : Identity)
  | suppress

/-- An implicit raise leaves explicit cause and suppression as supplied.
    In particular, repeated raise does not reset either flag. -/
def ExceptionLinks.applyCause {Identity : Type} (links : ExceptionLinks Identity)
    (mode : RaiseCause Identity) : ExceptionLinks Identity :=
  match mode with
  | .implicit => links
  | .explicit cause => { links with cause := some cause, suppressed := true }
  | .suppress => { links with cause := none, suppressed := true }

def ExceptionLinks.fresh {Identity : Type} (identity : Identity) (active : Option (ExceptionLinks Identity))
    (mode : RaiseCause Identity) : ExceptionLinks Identity :=
  (⟨identity, active.map (·.identity), none, false⟩ : ExceptionLinks Identity).applyCause mode

theorem fresh_raise_keeps_context {Identity : Type} (identity : Identity) (active : Option (ExceptionLinks Identity))
    (mode : RaiseCause Identity) :
    (ExceptionLinks.fresh identity active mode).context = active.map (·.identity) := by
  cases mode <;> rfl

/-- A bounded context graph is a projection of already allocated exception
    owners, not a second interpreter or a physical C field layout. -/
abbrev ContextGraph (Identity : Type) := List (Identity × Option Identity)

def ContextGraph.read {Identity : Type} [DecidableEq Identity]
    (graph : ContextGraph Identity) (owner : Identity) : Option Identity :=
  (graph.find? (fun entry => entry.1 == owner)).bind Prod.snd

def ContextGraph.cutBefore {Identity : Type} [DecidableEq Identity]
    (graph : ContextGraph Identity) (target : Identity) :
    Nat → Identity → Option Identity
  | 0, _ => none
  | fuel+1, cursor =>
    match graph.read cursor with
    | none => none
    | some next => if next = target then some cursor else cutBefore graph target fuel next

theorem ContextGraph.cutBefore_names_target {Identity : Type} [DecidableEq Identity]
    (graph : ContextGraph Identity) (target owner : Identity) (fuel : Nat) (cursor : Identity)
    (found : graph.cutBefore target fuel cursor = some owner) : graph.read owner = some target := by
  induction fuel generalizing cursor with
  | zero => simp [ContextGraph.cutBefore] at found
  | succ fuel ih =>
    cases link : graph.read cursor with
    | none => simp [ContextGraph.cutBefore, link] at found
    | some next =>
      by_cases chosen : next = target
      · have ownerEq : cursor = owner := by
          simpa [ContextGraph.cutBefore, link, chosen] using found
        subst owner
        simpa [chosen] using link
      · apply ih next
        simpa [ContextGraph.cutBefore, link, chosen] using found

/-- The selected owner retains its identity. A distinct active exception
    replaces its stale context, and precisely one predecessor may be detached
    before publication to avoid creating a new directed cycle. The finite
    search ignores unrelated pre-existing cycles. -/
def ExceptionLinks.repeat {Identity : Type} [DecidableEq Identity]
    (links : ExceptionLinks Identity) (active : Option Identity) (graph : ContextGraph Identity)
    (mode : RaiseCause Identity) : ExceptionLinks Identity × Option Identity :=
  let selected := links.applyCause mode
  match active with
  | none => (selected, none)
  | some current =>
    if current = links.identity then (selected, none)
    else ({ selected with context := some current },
          graph.cutBefore links.identity (graph.length + 1) current)

theorem repeat_raise_does_not_link_to_itself {Identity : Type} [DecidableEq Identity]
    (links : ExceptionLinks Identity) (graph : ContextGraph Identity) (mode : RaiseCause Identity) :
    links.repeat (some links.identity) graph mode = (links.applyCause mode, none) := by
  simp [ExceptionLinks.repeat]

theorem repeat_raise_replaces_stale_context {Identity : Type} [DecidableEq Identity]
    (links : ExceptionLinks Identity) (current : Identity) (graph : ContextGraph Identity)
    (different : current ≠ links.identity) (mode : RaiseCause Identity) :
    (links.repeat (some current) graph mode).1.context = some current := by
  simp [ExceptionLinks.repeat, different]

theorem repeat_suppress_does_not_delete_context {Identity : Type} [DecidableEq Identity]
    (links : ExceptionLinks Identity) (current : Identity) (graph : ContextGraph Identity)
    (different : current ≠ links.identity) :
    let next := (links.repeat (some current) graph .suppress).1
    next.context = some current ∧ next.cause = none ∧ next.suppressed = true := by
  simp [ExceptionLinks.repeat, ExceptionLinks.applyCause, different]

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

/-- A resumed task raises against its own retained handled exception, not
    the ambient caller. This is a link law, not a scheduler equivalence. -/
theorem repeated_raise_uses_resumed_owned_handler
    {Identity : Type} [DecidableEq Identity]
    (selected : ExceptionLinks Identity) (own : Identity) (rest : List Identity)
    (caller : Option Identity) (graph : ContextGraph Identity) (mode : RaiseCause Identity)
    (different : own ≠ selected.identity) :
    let state := RunningHandlers.resume (own :: rest) caller
    (selected.repeat state.observe graph mode).1.context = some own := by
  simpa [RunningHandlers.resume, RunningHandlers.observe] using
    repeat_raise_replaces_stale_context selected own graph different mode

end MoltPython.Spec
