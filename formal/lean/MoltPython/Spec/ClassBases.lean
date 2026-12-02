import Lean.Data.Json

/-! PEP 560 selection before the class namespace body is executed. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive BaseAction where
  | type | replace | empty | malformed | throws | instance
  deriving DecidableEq

private def BaseAction.parse : String → Except String BaseAction
  | "type" => pure .type
  | "replace" => pure .replace
  | "empty" => pure .empty
  | "list" | "scalar" | "none" => pure .malformed
  | "raises" => pure .throws
  | "instance" => pure .instance
  | _ => throw "unknown base action"

private structure Bases where
  traces : List Lean.Json := []
  names : List String := ["Anchor"]
  error : Option (String × Bool) := none

private def handleBase (current : Bases) (index : Nat) (action : BaseAction) : Bases :=
  if current.error.isSome then current
  else
    let name := if index == 0 then "Left" else "Right"
    if action == .type then { current with names := current.names ++ [name] }
    else
      let event := Lean.Json.arr #[Lean.toJson "entries", Lean.toJson index,
        Lean.toJson true, Lean.toJson true]
      let stepped := { current with traces := current.traces ++ [event] }
      match action with
      | .malformed => { stepped with error := some ("TypeError", false) }
      | .throws => { stepped with error := some ("BaseFailure", true) }
      | .empty => stepped
      | _ => { stepped with names := stepped.names ++ [name] }

private theorem base_replacement_stops_after_error (current : Bases) (index : Nat)
    (action : BaseAction) (failed : current.error.isSome = true) :
    handleBase current index action = current := by
  simp [handleBase, failed]

private theorem actual_type_does_not_call_entries (current : Bases) (index : Nat) :
    (handleBase current index .type).traces = current.traces := by
  by_cases bad : current.error.isSome = true <;> simp [handleBase, bad]

private def baseReplacementProbe (input : Lean.Json) : Except String Lean.Json := do
  let left ← input.getObjValAs? String "left" >>= BaseAction.parse
  let right ← input.getObjValAs? String "right" >>= BaseAction.parse
  let resolved := handleBase (handleBase {} 0 left) 1 right
  if let some (kind, original) := resolved.error then
    return Lean.Json.arr #[Lean.toJson resolved.traces, Lean.Json.arr
      #[Lean.toJson "raise", Lean.toJson kind, Lean.toJson original]]
  let after := resolved.traces ++
    [Lean.Json.arr #[Lean.toJson "prepare", Lean.toJson resolved.names],
     Lean.toJson ["body"],
     Lean.Json.arr #[Lean.toJson "new", Lean.toJson true, Lean.toJson true]]
  return Lean.Json.arr #[Lean.toJson after, Lean.Json.arr
    #[Lean.toJson "return", Lean.toJson true, Lean.toJson true]]

def baseReplacementOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM baseReplacementProbe

end MoltPython.Spec
