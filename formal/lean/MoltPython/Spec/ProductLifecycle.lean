import MoltPython.Spec.SumLifecycle

namespace MoltPython.Spec.ProductLifecycle

open Lean

abbrev Entry := SumLifecycle.Entry

inductive Accumulator where
  | integer (value : Int)
  | custom
  | noneValue

inductive Operand where
  | integer (value : Int)
  | reflected
  | incompatible
  | raises

inductive Answer where
  | keep | noneValue | raises

private def result : Accumulator → String
  | .integer n => toString n
  | .custom => "original-custom"
  | .noneValue => "None"

def consume (answer : Answer) : Accumulator → List Operand → List String × String
  | acc, [] => (["next"], result acc)
  | acc, item :: rest =>
    let continueWith (events : List String) (nextAcc : Accumulator) :=
      let (more, out) := consume answer nextAcc rest
      (events ++ more, out)
    let callback (events : List String) :=
      match answer with
      | .keep => continueWith events .custom
      | .noneValue => continueWith events .noneValue
      | .raises => (events, "MultiplyError")
    match acc, item with
    | _, .raises => (["next"], "PullError")
    | .integer x, .integer y => continueWith ["next"] (.integer (x*y))
    | .custom, .integer y => callback ["next", "mul:" ++ toString y]
    | .custom, .reflected => callback ["next", "mul:right"]
    | .custom, .incompatible => callback ["next", "mul:incompatible"]
    | other, .reflected => callback ["next", "rmul:" ++ result other]
    | _, _ => (["next"], "TypeError")

def enter (answer : Answer) (start : Accumulator) (items : List Operand) :
    Entry → List String × String
  | .raises => (["iter"], "IteratorError")
  | .invalidIterator => (["iter"], "TypeError")
  | .iterates =>
    let (events, out) := consume answer start items
    ("iter" :: events, out)

theorem none_result_is_a_real_accumulator :
    consume .noneValue .custom [.integer 3, .reflected] =
      (["next", "mul:3", "next", "rmul:None", "next"], "None") := rfl

theorem callback_error_stops_before_another_pull (tail : List Operand) (n : Int) :
    consume .raises .custom (.integer n :: tail) =
      (["next", "mul:" ++ toString n], "MultiplyError") := rfl

theorem empty_keeps_original_custom (answer : Answer) :
    enter answer .custom [] .iterates = (["iter", "next"], "original-custom") := rfl

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let entry : Entry ← match (← row.getObjValAs? String "iterator") with
    | "ok" => pure .iterates
    | "raises" => pure .raises
    | "invalid" => pure .invalidIterator
    | _ => throw "unknown product iterator"
  let start : Accumulator ← match (← row.getObjValAs? String "start") with
    | "omitted" => pure (.integer 1)
    | "small" => pure (.integer (-7))
    | "wide" => pure (.integer (2^100))
    | "custom" => pure .custom
    | "none" => pure .noneValue
    | _ => throw "unknown product start"
  let answer : Answer ← match (← row.getObjValAs? String "answer") with
    | "keep" => pure .keep
    | "none" => pure .noneValue
    | "raises" => pure .raises
    | _ => throw "unknown product callback result"
  let pulls ← (← row.getObjValAs? (List String) "pulls").mapM fun s =>
    match s with
    | "three" => pure (.integer 3 : Operand)
    | "zero" => pure (.integer 0)
    | "wide" => pure (.integer (2^95))
    | "reflected" => pure .reflected
    | "incompatible" => pure .incompatible
    | "raises" => pure .raises
    | _ => throw "unknown product operand"
  let (trace, result) := enter answer start pulls entry
  return Json.mkObj [("trace", toJson trace), ("outcome", toJson result)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.ProductLifecycle
