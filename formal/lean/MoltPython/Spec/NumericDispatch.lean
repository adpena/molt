import Lean.Data.Json

/-! Reflected arithmetic for user-defined numeric slots, after shape selection. -/
set_option autoImplicit false

namespace MoltPython.Spec
open Lean
namespace ReflectedDispatch

inductive Relation where
  | same | inherits | overrides | unrelated
  deriving DecidableEq

inductive Comparison where
  | equal | unequal | compareRaises | truthRaises | rightGetRaises | leftGetRaises
  deriving DecidableEq

inductive Action where
  | accepts | declines | raises
  deriving DecidableEq

inductive Direction where
  | forward | reflected
  deriving DecidableEq

def schedule (relation : Relation) (priority : Bool) : List Direction :=
  match relation with
  | .same => [.forward]
  | _ => if priority then [.reflected, .forward] else [.forward, .reflected]

theorem same_never_tries_reflection (priority : Bool) :
    schedule .same priority = [.forward] := rfl

theorem subtype_priority_tries_reflection_only_once :
    schedule .overrides true = [.reflected, .forward] := rfl

private def name (relation : Relation) : String :=
  match relation with
  | .same => "Base"
  | .inherits => "Inherits"
  | .overrides => "Overrides"
  | .unrelated => "Unrelated"

private def rightSlot (relation : Relation) : String :=
  match relation with
  | .overrides => "derived-radd"
  | .unrelated => "unrelated-radd"
  | .same | .inherits => "base-radd"

private def get (slot scope cls : String) : Json := toJson ["get", slot, scope, cls]

/-- Compare class-visible values in right-lookup then left-lookup order.
    Getting the same object bypasses inequality, but not descriptor lookup. -/
def overload (relation : Relation) (comparison : Comparison) : List Json × Option Bool :=
  if relation == .same || relation == .unrelated then ([], some false)
  else
    let right := get (rightSlot relation) "class" (name relation)
    let left := get "base-radd" "class" "Base"
    if comparison == .rightGetRaises then ([right], none)
    else if comparison == .leftGetRaises then ([right, left], none)
    else if relation == .inherits then ([right, left], some false)
    else
      let events := [right, left, toJson ["ne", "base-radd", "derived-radd"]]
      if comparison == .compareRaises then (events, none)
      else let withTruth := events ++ [toJson "bool"]
           (withTruth, if comparison == .truthRaises then none else some (comparison == .unequal))

private def answer (events : List Json) (result : Json) : Json :=
  .arr #[toJson events, result]

private def callbackError (events : List Json) : Json :=
  answer events (.arr #[toJson "callback-error", toJson true])

private def invoke (relation : Relation) (direct reflected : Action) :
    List Direction → List Json → Json
  | [], events => answer events (toJson ["unsupported"])
  | direction :: rest, events =>
    let (action, observed) := if direction == .forward then
          (direct, [toJson "add"])
        else (reflected, [get (rightSlot relation) "instance" (name relation),
                          toJson (rightSlot relation)])
    let now := events ++ observed
    match action with
    | .accepts => answer now (.arr #[toJson "returned", toJson true])
    | .raises => callbackError now
    | .declines => invoke relation direct reflected rest now

private def parseAction (name : String) : Except String Action :=
  match name with
  | "return" => .ok .accepts
  | "decline" => .ok .declines
  | "raise" => .ok .raises
  | _ => .error "unknown numeric callback action"

private def probe (row : Json) (inplace : String := "omit") : Except String Json := do
  let relation : Relation ← match ← row.getObjValAs? String "relation" with
    | "same" => pure .same
    | "inherits" => pure .inherits
    | "overrides" => pure .overrides
    | "unrelated" => pure .unrelated
    | _ => throw "unknown operand relation"
  let comparison : Comparison ← match ← row.getObjValAs? String "compare" with
    | "same" => pure .equal
    | "different" => pure .unequal
    | "raise" => pure .compareRaises
    | "bool-raise" => pure .truthRaises
    | "right-get-raise" => pure .rightGetRaises
    | "left-get-raise" => pure .leftGetRaises
    | _ => throw "unknown overload comparison"
  let direct ← row.getObjValAs? String "forward" >>= parseAction
  let reflected ← row.getObjValAs? String "reflected" >>= parseAction
  let entered := [toJson "iadd"]
  if inplace == "return" then return answer entered (.arr #[toJson "returned", toJson true])
  if inplace == "self" then return answer entered (.arr #[toJson "returned", toJson false])
  if inplace == "raise" then return callbackError entered
  if inplace == "none" then return answer [] (toJson ["unsupported"])
  let prior := if inplace == "decline" then entered else []
  let (events, priority) := overload relation comparison
  return match priority with
    | none => callbackError (prior ++ events)
    | some preferred => invoke relation direct reflected (schedule relation preferred) (prior ++ events)

/-- Python-wrapper power only. The numeric C slot selection and descriptor
    observation semantics are separate from this plain-method schedule. -/
def powerSchedule (minor : Nat) (ternary : Bool) (relation : Relation) : List Direction :=
  if ternary && minor < 14 then [.forward]
  else schedule relation (relation == .overrides)

theorem old_ternary_power_cannot_reflect
    (minor : Nat) (relation : Relation) (legacy : minor < 14) :
    powerSchedule minor true relation = [.forward] := by
  simp [powerSchedule, legacy]

theorem same_type_power_cannot_reflect (minor : Nat) (ternary : Bool) :
    powerSchedule minor ternary .same = [.forward] := by
  unfold powerSchedule
  split <;> rfl

private def invokePower (ternary : Bool) (direct reflected : Action) :
    List Direction → List Json → Json
  | [], events => answer events (toJson ["unsupported"])
  | direction :: rest, events =>
    let (slot, action) := if direction == .forward then ("pow", direct) else ("rpow", reflected)
    let argc : Nat := if ternary then 1 else 0
    let now := events ++ [.arr #[toJson slot, toJson true, toJson true, toJson argc, toJson ternary]]
    match action with
    | .accepts => answer now (.arr #[toJson "returned", toJson true])
    | .raises => callbackError now
    | .declines => invokePower ternary direct reflected rest now

def powerProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unknown power target minor"
  let ternary ← match ← row.getObjValAs? String "form" with
    | "binary" | "explicit-none" => pure false
    | "ternary" | "ternary-slot" => pure true
    | _ => throw "unknown power call form"
  let relation ← match ← row.getObjValAs? String "relation" with
    | "same" => pure Relation.same
    | "inherits" => pure Relation.inherits
    | "overrides" => pure Relation.overrides
    | "unrelated" => pure Relation.unrelated
    | _ => throw "unknown power operand relation"
  let direct ← row.getObjValAs? String "forward" >>= parseAction
  let reflected ← row.getObjValAs? String "reflected" >>= parseAction
  return invokePower ternary direct reflected (powerSchedule minor ternary relation) []

end ReflectedDispatch

def powerDispatchOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM ReflectedDispatch.powerProbe

def reflectedDispatchOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun row => ReflectedDispatch.probe row

def inplaceDispatchOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun row => do
    let action ← row.getObjValAs? String "inplace"
    if !["omit", "return", "self", "raise", "none", "decline"].contains action then
      throw "unknown in-place arithmetic action"
    ReflectedDispatch.probe row action
end MoltPython.Spec
