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

inductive ConstructorLookup where
  | builtin | replaced | reenterStop | missing | fail
  deriving DecidableEq

/-- The constructor is resolved before inspecting the held callable/sentinel.
    A lookup callback may itself retire the iterator. -/
private def reduce (live : Bool) (lookup : ConstructorLookup) : Bool × Json × List String :=
  let recipe (name : String) (held : Bool) :=
    .arr #[toJson name, toJson (if held then "producer-sentinel" else "empty-tuple")]
  match lookup with
  | .builtin => (live, recipe "iter" live, [])
  | .replaced => (live, recipe "replacement" live, ["lookup"])
  | .missing => (live, toJson "AttributeError", ["lookup"])
  | .fail => (live, toJson "ValueError", ["lookup"])
  | .reenterStop =>
    let step := advance live .stop .identity
    (step.live, recipe "replacement" step.live, ["lookup"] ++ step.trace)

private theorem reducer_uses_post_lookup_custody :
    reduce true .reenterStop =
      (false, .arr #[toJson "replacement", toJson "empty-tuple"], ["lookup", "produce"]) := rfl

private theorem stable_reduction_never_advances (live : Bool) :
    (reduce live .builtin).1 = live ∧ (reduce live .builtin).2.2 = [] := ⟨rfl, rfl⟩

private def observeReduction (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let phase ← row.getObjValAs? String "phase"
  let lookup ← row.getObjValAs? String "lookup"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let live ← match phase with
    | "fresh" | "none-sentinel" => pure true
    | "item" => pure (advance true .value .unequal).live
    | "producer-stop" => pure (advance true .stop .identity).live
    | "producer-fail" => pure (advance true .fail .identity).live
    | "equal" => pure (advance true .value .equal).live
    | "comparison-stop" => pure (advance true .value .stop).live
    | "comparison-fail" => pure (advance true .value .fail).live
    | _ => throw "unknown callable reduction phase"
  let lookup : ConstructorLookup ← match lookup with
    | "builtin" => pure .builtin
    | "replaced" => pure .replaced
    | "retire" => pure .reenterStop
    | "missing" => pure .missing
    | "raise" => pure .fail
    | _ => throw "unknown reducer constructor lookup"
  let (after, result, trace) := reduce live lookup
  return .arr #[result, toJson trace, toJson after,
    if minor == 12 then Json.null else toJson "($self, /)"]

def reductionOutputs (rows : List Json) : Except String (List Json) := rows.mapM observeReduction

end MoltPython.Spec.CallableIterator
