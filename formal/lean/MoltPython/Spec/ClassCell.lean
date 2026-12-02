import Lean.Data.Json

/-! Class namespace phases and closure cell custody (PEP 3135). -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive CellResult where
  | missing | empty | allocated | different
  deriving DecidableEq

private def CellResult.label : CellResult → String
  | .missing => "missing"
  | .empty => "empty"
  | .allocated => "returned"
  | .different => "other"

private def validateOriginal (wanted : Bool) (result : CellResult) : Option String :=
  if !wanted then none
  else match result with
  | .allocated => none
  | .different => some "TypeError"
  | .missing | .empty => some "RuntimeError"

private theorem mere_cell_replacement_does_not_satisfy_original :
    validateOriginal true .empty = some "RuntimeError" := rfl

private theorem wrong_class_is_not_the_allocated_class :
    validateOriginal true .different = some "TypeError" := rfl

private def phase (name : String) : Lean.Json := Lean.toJson [name]

private def write (key : String) : Lean.Json := Lean.toJson ["write", key]

private def phaseFailure (events : List Lean.Json) (reason : String) (same : Bool) :
    Lean.Json :=
  Lean.Json.arr #[Lean.toJson events, Lean.Json.arr
    #[Lean.toJson "raise", Lean.toJson reason, Lean.toJson same]]

private def cellProbe (input : Lean.Json) : Except String Lean.Json := do
  let needed ← input.getObjValAs? Bool "cell_needed"
  let prepare ← input.getObjValAs? String "prepare"
  let action ← input.getObjValAs? String "action"
  let bodyFault ← input.getObjValAs? Bool "body_fault"
  if !["ok", "raise", "invalid"].contains prepare then throw "unknown namespace preparation"
  if !["keep", "drop", "invalid", "fresh", "mismatch", "non-type"].contains action then
    throw "unknown class cell action"
  let prep := [Lean.Json.arr #[Lean.toJson "prepare", Lean.toJson true, Lean.toJson true]]
  if prepare == "raise" then return phaseFailure prep "PhaseFailure" true
  if prepare == "invalid" then return phaseFailure prep "TypeError" false
  let body := prep ++ [write "member", phase "body"]
  if bodyFault then return phaseFailure body "PhaseFailure" true
  let names := body ++ [write "method"] ++ (if needed then [write "__classcell__"] else [])
  let creating := names ++ [Lean.Json.arr #[Lean.toJson "new-start",
    Lean.toJson needed, Lean.toJson needed, Lean.toJson needed]]
  if action == "invalid" then return phaseFailure creating "TypeError" false
  if action == "non-type" then
    return Lean.Json.arr #[Lean.toJson (creating ++ [Lean.toJson ["new-end", "non-type"]]),
      Lean.Json.arr #[Lean.toJson "return-object", Lean.toJson true]]
  let result : CellResult :=
    if !needed then .missing
    else if action == "drop" || action == "fresh" then .empty
    else if action == "mismatch" then .different
    else .allocated
  let done := creating ++ [Lean.toJson ["new-end", result.label]]
  match validateOriginal needed result with
  | some failure => return phaseFailure done failure false
  | none => return Lean.Json.arr #[Lean.toJson done, Lean.Json.arr
      #[Lean.toJson "return", Lean.toJson true, Lean.toJson true]]

def classCellOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM cellProbe

end MoltPython.Spec
