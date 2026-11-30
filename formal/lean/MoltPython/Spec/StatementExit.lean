/-!
A statement's control transfer at a cleanup boundary. This is not a second
statement interpreter. It composes the body and cleanup outcomes; the
existing expression evaluator is independent of this statement-level rule.
Exception cause/context and resumable frames are not modeled here.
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

end MoltPython.Spec
