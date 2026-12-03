import Lean.Data.Json

/-! A single public next() observation is a slot call followed by an
exhaustion-policy decision. This model does not acquire an iterator. -/
namespace MoltPython.Spec.NextProtocol
set_option autoImplicit false
open Lean

private inductive Step where
  | item (witness : String)
  | cleanEnd
  | stop (className : String) (witness : String)
  | failure (className : String) (witness : String)
  | noSlot (typeName : String)
  deriving DecidableEq

private abbrev Trace := List String

private def observe (default : Bool) : Step → List String
  | .item witness => ["return", witness]
  | .cleanEnd => if default then ["return", "default"] else ["raise", "StopIteration", "empty"]
  | .stop name witness => if default then ["return", "default"] else ["raise", name, witness]
  | .failure name witness => ["raise", name, witness]
  | .noSlot name => ["raise", "TypeError", s!"'{name}' object is not an iterator"]

private def slot (scenario : String) : Except String (Trace × Step) :=
  match scenario with
  | "item" => pure (["slot"], .item "payload")
  | "none-item" => pure (["slot"], .item "None")
  | "slot-stop" => pure (["slot"], .stop "Finished" "same-stop")
  | "slot-user" => pure (["slot"], .failure "ValueError" "same-user")
  | "descriptor-item" => pure (["descriptor", "call"], .item "payload")
  | "descriptor-stop" => pure (["descriptor"], .stop "Finished" "same-stop")
  | "descriptor-user" => pure (["descriptor"], .failure "ValueError" "same-user")
  | "instance-only" => pure ([], .noSlot "OnlyInstance")
  | "iter-only" => pure ([], .noSlot "OnlyIter")
  | "none-slot" => pure ([], .failure "TypeError" "'NoneType' object is not callable")
  | "native-empty" => pure ([], .cleanEnd)
  | "native-return" => pure (["generator"], .stop "StopIteration" "payload")
  | _ => throw "unknown next scenario"

private theorem default_masks_only_exhaustion (name value : String) :
    observe true (.failure name value) = observe false (.failure name value) := rfl

private theorem no_default_preserves_raised_stop_witness (name value : String) :
    observe false (.stop name value) = ["raise", name, value] := rfl

private theorem none_value_is_distinct_from_clean_end :
    observe true (.item "None") = ["return", "None"] ∧
    observe true .cleanEnd = ["return", "default"] := ⟨rfl, rfl⟩

private def run (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let default ← row.getObjValAs? Bool "default"
  let (trace, step) ← row.getObjValAs? String "scenario" >>= slot
  return Json.arr #[toJson trace, toJson (observe default step)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM run
end MoltPython.Spec.NextProtocol
