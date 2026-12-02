import Lean.Data.Json

namespace MoltPython.Spec.RoundDispatch

open Lean

inductive Receiver where
  | missing | disabled | method | descriptor | failedBinding | exactInt
  deriving DecidableEq

inductive Digits where
  | omitted | noneValue | negative | plain | index | badIndex | raisedIndex
  deriving DecidableEq

inductive Answer where
  | object | noneValue | notImplemented | raises
  deriving DecidableEq

def callTag (digits : Digits) : String :=
  match digits with
  | .omitted | .noneValue => "call:zero"
  | .negative => "call:int"
  | .plain => "call:plain"
  | .index | .badIndex | .raisedIndex => "call:indexable"

def resultTag : Answer → String
  | .object => "object"
  | .noneValue => "None"
  | .notImplemented => "NotImplemented"
  | .raises => "CallError"

def dispatch (receiver : Receiver) (digits : Digits) (result : Answer) : List String × String :=
  match receiver with
  | .missing | .disabled => ([], "TypeError")
  | .failedBinding => (["bind"], "BindError")
  | .method => ([callTag digits], resultTag result)
  | .descriptor => (["bind", callTag digits], resultTag result)
  | .exactInt =>
    match digits with
    | .omitted | .noneValue => ([], "125")
    | .negative => ([], "120")
    | .plain => ([], "TypeError")
    | .index => (["index"], "120")
    | .badIndex => (["index"], "TypeError")
    | .raisedIndex => (["index"], "IndexErrorMarker")

theorem explicit_none_and_omission_share_arity (receiver : Receiver) (result : Answer) :
    dispatch receiver .noneValue result = dispatch receiver .omitted result := by
  cases receiver <;> rfl

theorem custom_hook_gets_indexable_without_conversion (result : Answer) :
    dispatch .descriptor .raisedIndex result = (["bind", "call:indexable"], resultTag result) := rfl

theorem index_failure_is_only_observed_on_exact_integer (result : Answer) :
    dispatch .exactInt .raisedIndex result = (["index"], "IndexErrorMarker") := rfl

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let receiver : Receiver ← match (← row.getObjValAs? String "receiver") with
    | "missing" => pure .missing
    | "disabled" => pure .disabled
    | "method" => pure .method
    | "descriptor" => pure .descriptor
    | "bind-failure" => pure .failedBinding
    | "int" => pure .exactInt
    | _ => throw "unsupported round receiver"
  let digits : Digits ← match (← row.getObjValAs? String "digits") with
    | "omitted" => pure .omitted
    | "none" => pure .noneValue
    | "negative" => pure .negative
    | "plain" => pure .plain
    | "index" => pure .index
    | "bad-index" => pure .badIndex
    | "raises-index" => pure .raisedIndex
    | _ => throw "unsupported digits case"
  let result : Answer ← match (← row.getObjValAs? String "result") with
    | "object" => pure .object
    | "none" => pure .noneValue
    | "not-implemented" => pure .notImplemented
    | "raises" => pure .raises
    | _ => throw "unsupported callback result"
  let _ ← row.getObjValAs? Bool "shadow"
  let (trace, outcome) := dispatch receiver digits result
  return Json.mkObj [("trace", toJson trace), ("outcome", toJson outcome)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.RoundDispatch
