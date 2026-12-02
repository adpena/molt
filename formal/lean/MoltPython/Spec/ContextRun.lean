import Lean.Data.Json

/-! Single-threaded Context.run activation and exceptional cleanup. -/
set_option autoImplicit false

namespace MoltPython.Spec

private def runScoped {α : Type} (stack : List Nat) (requested : Nat)
    (callback : List Nat → α) : Except String (α × List Nat) :=
  if requested ∈ stack then .error "reentry"
  else .ok (callback (requested :: stack), stack)

private theorem rejected_context_does_not_install_callback {α : Type}
    (stack : List Nat) (requested : Nat) (callback : List Nat → α)
    (live : requested ∈ stack) :
    runScoped stack requested callback = .error "reentry" := by
  simp [runScoped, live]

private theorem accepted_context_always_restores_predecessor {α : Type}
    (stack : List Nat) (requested : Nat) (callback : List Nat → α)
    (available : requested ∉ stack) :
    runScoped stack requested callback = .ok (callback (requested :: stack), stack) := by
  simp [runScoped, available]

private def note (label : String) (stack : List Nat) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson label, Lean.toJson (stack.headD 0), Lean.toJson true]

private def resultEvent (label : String) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson label, Lean.toJson true]

private def errorEvent (label : String) (same : Option Bool) (reason : String) : Lean.Json :=
  let tail := #[Lean.toJson reason, Lean.toJson true]
  let row := #[Lean.toJson label]
  Lean.Json.arr ((same.elim row (fun flag => row.push (Lean.toJson flag))) ++ tail)

private def contextRunProbe (input : Lean.Json) : Except String Lean.Json := do
  let outer ← input.getObjValAs? Nat "outer"
  let inner ← input.getObjValAs? Nat "inner"
  let fault ← input.getObjValAs? Bool "fault"
  let propagate ← input.getObjValAs? Bool "propagate"
  let _ ← input.getObjValAs? Bool "ambient"
  if outer > 2 || inner > 2 then throw "unknown Context identity"
  let base := [0]
  let (events, restored) :=
    match runScoped base outer (fun outerStack =>
      let (innerEvents, raised, predecessor) :=
        match runScoped outerStack inner (fun innerStack =>
          [note "inner-body" innerStack, Lean.Json.arr #[Lean.toJson "inner-args", Lean.toJson true, Lean.toJson true]]) with
        | .error reason => ([errorEvent "inner-error" none reason], some reason, outerStack)
        | .ok (seen, predecessor) =>
            if fault then (seen ++ [errorEvent "inner-error" none "body"], some "body", predecessor)
            else (seen ++ [resultEvent "inner-return"], none, predecessor)
      let prior := note "outer-body" outerStack :: innerEvents
      if propagate && raised.isSome then (prior, raised)
      else (prior ++ [note "outer-resumed" predecessor], none)) with
    | .error reason => ([errorEvent "outer-error" (some false) reason], base)
    | .ok ((events, raised), restored) =>
      match raised with
      | some reason => (events ++ [errorEvent "outer-error" (some true) reason], restored)
      | none => (events ++ [resultEvent "outer-return"], restored)
  let retried ← [1, 2].mapM (fun identity => do
    let (retry, _) ← runScoped restored identity (note "retry")
    return retry)
  return Lean.toJson (note "ambient-before" base :: events ++ [note "ambient-restored" restored] ++ retried)

def contextRunOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM contextRunProbe

end MoltPython.Spec
