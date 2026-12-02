import Lean.Data.Json

/-! Completed Task and Future cancellation errors are distinct custody models. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive Observer where
  | await | result | exception

private def Observer.read : String → Except String Observer
  | "await" => pure .await
  | "result" => pure .result
  | "exception" => pure .exception
  | _ => throw "unmodeled cancellation observer"

private def Observer.name : Observer → String
  | .await => "await"
  | .result => "result"
  | .exception => "exception"

private structure CancelledCustody where
  original : Option (List Lean.Json)
  fallback : List Lean.Json

private structure SeenCancellation where
  observer : Observer
  original : Bool
  args : List Lean.Json

private def take (observer : Observer) (state : CancelledCustody) :
    SeenCancellation × CancelledCustody :=
  match state.original with
  | some args => (⟨observer, true, args⟩, { state with original := none })
  | none => (⟨observer, false, state.fallback⟩, state)

private def observeAll : List Observer → CancelledCustody → List SeenCancellation
  | [], _ => []
  | observer :: rest, state =>
    let (observed, remaining) := take observer state
    observed :: observeAll rest remaining

private theorem transferred_exception_is_not_retained (observer : Observer)
    (args fallback : List Lean.Json) :
    (take observer ⟨some args, fallback⟩).2.original = none := rfl

private theorem no_original_without_saved_exception (observers : List Observer)
    (fallback : List Lean.Json) :
    (observeAll observers ⟨none, fallback⟩).all (fun item => !item.original) = true := by
  induction observers with
  | nil => rfl
  | cons observer rest ih => simpa [observeAll, take] using ih

private def render (item : SeenCancellation) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson item.observer.name, Lean.toJson item.original,
    Lean.toJson false, Lean.toJson item.args, Lean.toJson true]

private def messageArgs : String → Except String (List Lean.Json)
  | "none" => pure []
  | "empty" => pure [Lean.toJson ""]
  | "text" => pure [Lean.toJson "distinct"]
  | "zero" => pure [Lean.toJson (0 : Nat)]
  | _ => throw "unmodeled cancellation message"

private def probe (row : Lean.Json) : Except String Lean.Json := do
  let args ← row.getObjValAs? String "message" >>= messageArgs
  let state ← match (← row.getObjValAs? String "kind") with
    | "task" => pure (⟨some args, []⟩ : CancelledCustody)
    | "future" => pure (⟨none, args⟩ : CancelledCustody)
    | _ => throw "unmodeled cancelled object"
  let names ← row.getObjValAs? (List String) "observers"
  if names.isEmpty then throw "at least one cancellation observer is required"
  let observers ← names.mapM Observer.read
  return Lean.toJson ((observeAll observers state).map render)

def cancelledObserverOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probe

end MoltPython.Spec
