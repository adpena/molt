import Lean.Data.Json

namespace MoltPython.Spec.CallableIterator

open Lean

inductive Producer where
  | value | stop | fail | reenter
  deriving DecidableEq

inductive Equality where
  | identity | equal | unequal | reflected | unhandled | fail | stop | reenter
  deriving DecidableEq

inductive Outcome where
  | item | exhausted | valueError | stopIteration
  deriving DecidableEq

structure Step where
  live : Bool
  outcome : Outcome
  trace : List String
  deriving DecidableEq

/-- One advancement. Exhaustion during the producer prevents comparison; exhaustion
    during comparison does not discard a value already known unequal. -/
def advance (live : Bool) (producer : Producer) (equality : Equality) : Step :=
  if !live then ⟨false, .exhausted, []⟩ else
    match producer with
    | .stop => ⟨false, .exhausted, ["produce"]⟩
    | .fail => ⟨true, .valueError, ["produce"]⟩
    | .reenter => ⟨false, .exhausted, ["produce", "inner-produce"]⟩
    | .value =>
      match equality with
      | .identity => ⟨false, .exhausted, ["produce"]⟩
      | .equal => ⟨false, .exhausted, ["produce", "sentinel-eq", "truth"]⟩
      | .unequal => ⟨true, .item, ["produce", "sentinel-eq", "truth"]⟩
      | .reflected | .unhandled => ⟨true, .item, ["produce", "sentinel-eq", "value-eq"]⟩
      | .fail => ⟨true, .valueError, ["produce", "sentinel-eq"]⟩
      | .stop => ⟨true, .stopIteration, ["produce", "sentinel-eq"]⟩
      | .reenter => ⟨false, .item, ["produce", "sentinel-eq", "inner-produce"]⟩

theorem retired_is_sticky (producer : Producer) (equality : Equality) :
    advance false producer equality = ⟨false, .exhausted, []⟩ := rfl

theorem producer_stop_retires (equality : Equality) :
    advance true .stop equality = ⟨false, .exhausted, ["produce"]⟩ := rfl

theorem comparison_stop_does_not_retire :
    advance true .value .stop = ⟨true, .stopIteration, ["produce", "sentinel-eq"]⟩ := rfl

private def parseProducer : String → Except String Producer
  | "value" => .ok .value | "stop" => .ok .stop | "fail" => .ok .fail
  | "reenter" => .ok .reenter | _ => .error "unknown callable result"

private def parseEquality : String → Except String Equality
  | "identity" => .ok .identity | "equal" => .ok .equal | "unequal" => .ok .unequal
  | "reflected" => .ok .reflected | "unhandled" => .ok .unhandled
  | "fail" => .ok .fail | "stop" => .ok .stop | "reenter" => .ok .reenter
  | _ => .error "unknown sentinel comparison"

private def encode (step : Step) (withDefault : Bool) : Json :=
  let tag := match step.outcome with
    | .item => "item"
    | .exhausted | .stopIteration => if withDefault then "default" else "StopIteration"
    | .valueError => "ValueError"
  toJson (tag, step.trace)

private def observe (row : Json) : Except String Json := do
  let callable ← row.getObjValAs? Bool "callable"
  let producer ← row.getObjValAs? String "producer" >>= parseProducer
  let equality ← row.getObjValAs? String "equality" >>= parseEquality
  let withDefault ← row.getObjValAs? Bool "default"
  if !callable then return Json.mkObj [("construct", toJson "TypeError")]
  let first := advance true producer equality
  let second := advance first.live .value .unequal
  let third := advance second.live .stop .unequal
  let fourth := advance third.live .value .unequal
  return Json.mkObj [
    ("construct", toJson "iterator"),
    ("creation_trace", toJson ([] : List String)),
    ("steps", toJson ([first, second, third, fourth].map (encode · withDefault)))]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.CallableIterator
