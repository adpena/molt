import Lean.Data.Json

namespace MoltPython.Spec.FormatDispatch

open Lean

inductive Lookup where
  | object | method | descriptor | lookupError | disabled
  deriving DecidableEq

inductive Spec where
  | omitted | empty | literal | derivedEmpty | derivedLiteral | invalid
  deriving DecidableEq

inductive Return where
  | text | derived | invalid | raises
  deriving DecidableEq

def admit (value : Return) : String :=
  match value with
  | .text => "text"
  | .derived => "derived"
  | .invalid => "TypeError"
  | .raises => "CallError"

def dispatch (lookup : Lookup) (spec : Spec) (value : Return) : List String × String :=
  if spec == .invalid then ([], "TypeError")
  else
    let nonempty := spec == .literal || spec == .derivedLiteral
    let derived := spec == .derivedEmpty || spec == .derivedLiteral
    let call := "format:" ++ (if derived then "derived" else "exact") ++
      (if nonempty then ":nonempty" else ":empty")
    match lookup with
    | .object => if nonempty then ([], "TypeError") else (["str"], admit value)
    | .method => ([call], admit value)
    | .descriptor => (["bind", call], admit value)
    | .lookupError => (["bind"], "LookupErrorMarker")
    | .disabled => ([], "TypeError")

theorem invalid_spec_does_not_lookup (lookup : Lookup) (result : Return) :
    dispatch lookup .invalid result = ([], "TypeError") := rfl

theorem binding_error_does_not_call (spec : Spec) (value : Return) (h : spec ≠ .invalid) :
    dispatch .lookupError spec value = (["bind"], "LookupErrorMarker") := by
  simp [dispatch, h]

theorem result_subclass_not_projected (spec : Spec) (h : spec ≠ .invalid) :
    (dispatch .descriptor spec .derived).2 = "derived" := by
  simp [dispatch, h, admit]

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let lookup : Lookup ← match (← row.getObjValAs? String "lookup") with
    | "object" => pure .object
    | "method" => pure .method
    | "descriptor" => pure .descriptor
    | "lookup-error" => pure .lookupError
    | "disabled" => pure .disabled
    | _ => throw "unsupported format lookup"
  let spec : Spec ← match (← row.getObjValAs? String "spec") with
    | "omitted" => pure .omitted
    | "empty" => pure .empty
    | "literal" => pure .literal
    | "derived-empty" => pure .derivedEmpty
    | "derived-literal" => pure .derivedLiteral
    | "bad" => pure .invalid
    | _ => throw "unsupported format specifier type"
  let result : Return ← match (← row.getObjValAs? String "result") with
    | "text" => pure .text
    | "derived" => pure .derived
    | "bad" => pure .invalid
    | "error" => pure .raises
    | _ => throw "unsupported format return kind"
  let _ ← row.getObjValAs? Bool "shadow"
  -- Special method lookup never takes the instance's shadow as input.
  let (trace, outcome) := dispatch lookup spec result
  return Json.mkObj [("trace", toJson trace), ("outcome", toJson outcome)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.FormatDispatch
