import Lean.Data.Json

namespace MoltPython.Spec.SumLifecycle

open Lean

inductive Accumulator where
  | integer (value : Int)
  | custom
  deriving DecidableEq

inductive Pull where
  | integer (value : Int)
  | reflected
  | incompatible
  | raises
  deriving DecidableEq

inductive Entry where
  | iterates | raises | invalidIterator
  deriving DecidableEq

private def result : Accumulator → String
  | .integer n => toString n
  | .custom => "original-custom"

def consume (failAdd failReflected : Bool) : Accumulator → List Pull → List String × String
  | acc, [] => (["next"], result acc)
  | acc, pull :: tail =>
    let step (events : List String) (new : Accumulator) :=
      let (more, answer) := consume failAdd failReflected new tail
      (events ++ more, answer)
    match acc, pull with
    | _, .raises => (["next"], "PullError")
    | .integer x, .integer y => step ["next"] (.integer (x + y))
    | .integer _, .incompatible => (["next"], "TypeError")
    | .integer x, .reflected =>
      let events := ["next", "radd:" ++ toString x]
      if failReflected then (events, "ReflectedError") else step events .custom
    | .custom, other =>
      let operand := match other with
        | .integer n => toString n
        | .reflected => "right"
        | _ => "incompatible"
      let events := ["next", "add:" ++ operand]
      if failAdd then (events, "AddError") else step events .custom

def enter (entry : Entry) (start : Option Accumulator) (tail : List Pull)
    (failAdd failReflected : Bool) : List String × String :=
  match entry with
  | .raises => (["iter"], "IteratorError")
  | .invalidIterator => (["iter"], "TypeError")
  | .iterates =>
    match start with
    | none => (["iter"], "TypeError")
    | some acc =>
      let (events, answer) := consume failAdd failReflected acc tail
      ("iter" :: events, answer)

theorem iterator_failure_precedes_bad_start (tail : List Pull) (a r : Bool) :
    enter .raises none tail a r = (["iter"], "IteratorError") := rfl

theorem bad_start_does_not_pull (tail : List Pull) (a r : Bool) :
    enter .iterates none tail a r = (["iter"], "TypeError") := rfl

theorem add_failure_does_not_pull_tail (tail : List Pull) (n : Int) (r : Bool) :
    consume true r .custom (.integer n :: tail) = (["next", "add:" ++ toString n], "AddError") := rfl

theorem exact_prefix_reaches_reflection (x y : Int) (a : Bool) :
    consume a true (.integer x) [.integer y, .reflected] =
      (["next", "next", "radd:" ++ toString (x+y)], "ReflectedError") := rfl

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let entry : Entry ← match (← row.getObjValAs? String "iterator") with
    | "ok" => pure .iterates
    | "raises" => pure .raises
    | "invalid" => pure .invalidIterator
    | _ => throw "unknown iterator behavior"
  let start : Option Accumulator ← match (← row.getObjValAs? String "start") with
    | "omitted" => pure (some (.integer 0))
    | "small" => pure (some (.integer 9))
    | "wide" => pure (some (.integer (2^100)))
    | "custom" => pure (some .custom)
    | "str" | "str-derived" | "bytes" | "bytearray" => pure none
    | _ => throw "unknown sum start"
  let pulls ← (← row.getObjValAs? (List String) "pulls").mapM fun s =>
    match s with
    | "three" => pure (.integer 3 : Pull)
    | "wide" => pure (.integer (2^95))
    | "reflected" => pure .reflected
    | "incompatible" => pure .incompatible
    | "raises" => pure .raises
    | _ => throw "unknown sum pull"
  let add ← row.getObjValAs? Bool "fail_add"
  let reflected ← row.getObjValAs? Bool "fail_reflected"
  let (trace, outcome) := enter entry start pulls add reflected
  return Json.mkObj [("trace", toJson trace), ("outcome", toJson outcome)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.SumLifecycle
