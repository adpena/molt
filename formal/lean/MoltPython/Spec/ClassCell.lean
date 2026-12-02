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

namespace MoltPython.Spec
open Lean

namespace SuperFrame

inductive Receiver where
  | deleted | instance | noneValue | unrelated
  deriving DecidableEq

inductive Anchor where
  | missing | empty | notType | classType
  deriving DecidableEq

inductive Failure where
  | noArguments | deletedReceiver | missingCell | emptyCell | nonType | unrelated
  deriving DecidableEq

/-- The current positional slot is consulted before the lexical class cell.
    Direct and cell-backed slots share this rule after reading the live slot. -/
def bind (count : Nat) (receiver : Receiver) (anchor : Anchor) : Except Failure Bool :=
  if count == 0 then .error .noArguments
  else if receiver == .deleted then .error .deletedReceiver
  else match anchor with
    | .missing => .error .missingCell
    | .empty => .error .emptyCell
    | .notType => .error .nonType
    | .classType => match receiver with
      | .instance => .ok true
      | .noneValue => .ok false
      | .unrelated => .error .unrelated
      | .deleted => .error .deletedReceiver

theorem positional_count_precedes_cell (receiver : Receiver) (anchor : Anchor) :
    bind 0 receiver anchor = .error .noArguments := rfl

theorem deleted_receiver_precedes_cell (count : Nat) (anchor : Anchor) :
    bind (count + 1) .deleted anchor = .error .deletedReceiver := by
  simp [bind]

theorem argument_none_is_not_deleted (count : Nat) :
    bind (count + 1) .noneValue .classType = .ok false := by simp [bind]

private def failureOutput (version : Nat) (reason : Failure) : Json :=
  let detail := match reason with
    | .noArguments => "super(): no arguments"
    | .deletedReceiver => "super(): arg[0] deleted"
    | .missingCell => "super(): __class__ cell not found"
    | .emptyCell => "super(): empty __class__ cell"
    | .nonType => "super(): __class__ is not a type (int)"
    | .unrelated => if version == 12 then
        "super(type, obj): obj must be an instance or subtype of type"
      else "super(type, obj): obj (instance of int) is not an instance or subtype of type (Anchor)."
  toJson [if reason == .unrelated then "TypeError" else "RuntimeError", detail]

private def probe (row : Json) : Except String Json := do
  let shape ← row.getObjValAs? String "shape"
  let mode ← row.getObjValAs? String "mode"
  let cell ← row.getObjValAs? String "cell"
  let version ← row.getObjValAs? Nat "minor"
  unless 12 ≤ version && version ≤ 15 do throw "unsupported Python minor"
  let count : Nat ← match shape with
    | "ordinary" | "captured" => pure 2
    | "keyword" | "variadic" => pure 0
    | _ => throw "unknown super frame shape"
  if count == 0 && mode != "original" then throw "no positional slot to change"
  let receiver : Receiver ← match mode with
    | "original" => pure .instance
    | "deleted" => pure .deleted
    | "none" => pure .noneValue
    | "wrong" => pure .unrelated
    | _ => throw "unknown receiver mode"
  let anchor : Anchor ← match cell with
    | "present" => pure .classType
    | "empty" => pure .empty
    | "nontype" => pure .notType
    | "missing" => pure .missing
    | _ => throw "unknown lexical class cell state"
  return match bind count receiver anchor with
    | .ok same => .arr #[toJson "return", toJson "Anchor", toJson same, toJson (!same)]
    | .error error => failureOutput version error

end SuperFrame

def superFrameOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM SuperFrame.probe

end MoltPython.Spec
