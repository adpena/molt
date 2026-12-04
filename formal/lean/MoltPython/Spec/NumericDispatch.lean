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

/-- Results of a public optional class lookup, not raw MRO presence. -/
inductive ClassProbe where
  | missing | raised | owned
  deriving DecidableEq

inductive ClassComparison where
  | identical | booleanResult (value : Bool) | truthResult (value : Bool)
  | comparisonRaised | truthRaised
  deriving DecidableEq

/-- `compare` is the PyObject_RichCompare attempt inside RichCompareBool
    after its identity guard, not a guarantee of Python special-method order.
    `releaseComparison` models an owned nonboolean result only. Releases are
    reference drops, not guarantees of object finalization. Error classification
    does not identify the raised object. -/
inductive ClassStep where
  | lookupRight | lookupLeft | compare | truth | releaseComparison | releaseLeft | releaseRight
  deriving DecidableEq

/-- No invocation is saved by this admission decision. If reflection is chosen,
    special-method resolution occurs when that direction executes. -/
def classPriority (eligible : Bool) (right left : ClassProbe)
    (comparison : ClassComparison) : List ClassStep × Option Bool :=
  if !eligible then ([], some false)
  else match right with
  | .missing => ([.lookupRight], some false)
  | .raised => ([.lookupRight], none)
  | .owned =>
    let head := [ClassStep.lookupRight, .lookupLeft]
    match left with
    | .missing => (head ++ [.releaseRight], some true)
    | .raised => (head ++ [.releaseRight], none)
    | .owned =>
      let tail := [ClassStep.releaseLeft, .releaseRight]
      match comparison with
      | .identical => (head ++ tail, some false)
      | .booleanResult value => (head ++ [.compare] ++ tail, some value)
      | .truthResult value => (head ++ [.compare, .truth, .releaseComparison] ++ tail, some value)
      | .comparisonRaised => (head ++ [.compare] ++ tail, none)
      | .truthRaised => (head ++ [.compare, .truth, .releaseComparison] ++ tail, none)

theorem classPriority_ineligible_has_no_callbacks (right left : ClassProbe)
    (comparison : ClassComparison) : classPriority false right left comparison = ([], some false) :=
  rfl

theorem classPriority_missing_right_short_circuits (left : ClassProbe)
    (comparison : ClassComparison) :
    classPriority true .missing left comparison = ([.lookupRight], some false) := rfl

theorem classPriority_failed_left_releases_only_owned_right (comparison : ClassComparison) :
    classPriority true .owned .raised comparison = ([.lookupRight, .lookupLeft, .releaseRight], none) :=
  rfl

theorem classPriority_two_owned_release_in_left_right_order (comparison : ClassComparison) :
    ∃ consumed, (classPriority true .owned .owned comparison).1 =
      [.lookupRight, .lookupLeft] ++ consumed ++ [.releaseLeft, .releaseRight] := by
  cases comparison with
  | identical => exact ⟨[], rfl⟩
  | booleanResult _ => exact ⟨[.compare], rfl⟩
  | truthResult _ => exact ⟨[.compare, .truth, .releaseComparison], rfl⟩
  | comparisonRaised => exact ⟨[.compare], rfl⟩
  | truthRaised => exact ⟨[.compare, .truth, .releaseComparison], rfl⟩

private def classStepText : ClassStep → String
  | .lookupRight => "lookupRight"
  | .lookupLeft => "lookupLeft"
  | .compare => "compare"
  | .truth => "truth"
  | .releaseComparison => "releaseComparison"
  | .releaseLeft => "releaseLeft"
  | .releaseRight => "releaseRight"

private def powerSupportsReflection (minor : Nat) (ternary : Bool) : Bool :=
  !(ternary && minor < 14)

/-- The same admission semantics apply to addition and Python-managed power
    once the caller's version and slot guards admit subtype preference. -/
def classPriorityProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unknown reflected class priority target minor"
  let form ← row.getObjValAs? String "form"
  if !["add", "pow_binary", "pow2", "pow3"].contains form then throw "unknown reflected class priority form"
  let strictSubtype ← row.getObjValAs? Bool "strict_subtype"
  let bothPythonWrappers ← row.getObjValAs? Bool "both_python_wrappers"
  let eligible := strictSubtype && bothPythonWrappers && powerSupportsReflection minor (form == "pow3")
  let lookup := fun (s : String) => match s with
    | "missing" => Except.ok ClassProbe.missing
    | "raises" => Except.ok ClassProbe.raised
    | "owned" => Except.ok ClassProbe.owned
    | _ => Except.error "unknown class lookup"
  let right ← row.getObjValAs? String "right" >>= lookup
  let left ← row.getObjValAs? String "left" >>= lookup
  let comparison ← match ← row.getObjValAs? String "comparison" with
    | "identical" => pure ClassComparison.identical
    | "equal" => pure (.booleanResult false)
    | "truth-false" => pure (.truthResult false)
    | "unequal" => pure (.booleanResult true)
    | "truth-true" => pure (.truthResult true)
    | "compare-raises" => pure .comparisonRaised
    | "truth-raises" => pure .truthRaised
    | _ => throw "unknown class comparison"
  let (steps, preference) := classPriority eligible right left comparison
  pure (Json.arr #[toJson (steps.map classStepText), toJson preference])

/-- Plain reflection fixtures project only the observable events of the generic
    class-visible overload decision (their comparison values have no finalizers). -/
def overload (relation : Relation) (comparison : Comparison) : List Json × Option Bool :=
  let right : ClassProbe := if comparison == .rightGetRaises then .raised else .owned
  let left : ClassProbe := if comparison == .leftGetRaises then .raised else .owned
  let outcome : ClassComparison :=
    if relation == .inherits then .identical
    else match comparison with
      | .compareRaises => .comparisonRaised
      | .truthRaises => .truthRaised
      | .unequal => .truthResult true
      | _ => .truthResult false
  let (steps, preferred) := classPriority (relation != .same && relation != .unrelated)
    right left outcome
  (steps.filterMap fun
      | .lookupRight => some (get (rightSlot relation) "class" (name relation))
      | .lookupLeft => some (get "base-radd" "class" "Base")
      | .compare => some (toJson ["ne", "base-radd", "derived-radd"])
      | .truth => some (toJson "bool")
      | .releaseLeft | .releaseRight | .releaseComparison => none,
    preferred)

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
  if powerSupportsReflection minor ternary then schedule relation (relation == .overrides)
  else [.forward]

theorem old_ternary_power_cannot_reflect
    (minor : Nat) (relation : Relation) (legacy : minor < 14) :
    powerSchedule minor true relation = [.forward] := by
  simp [powerSchedule, powerSupportsReflection, legacy]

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

/-- Continuation of a Python numeric slot wrapper after a forward attempt.
    Reflection eligibility is captured on entry by the wrapper. Even when
    initially eligible, forward decline can make the operand types equal.
    A preferred reflected attempt that already declined is not replayed. -/
def postForwardReflection (rightAdmitted reflectedTried nowSame : Bool)
    (forward : Action) : Bool :=
  forward == .declines && rightAdmitted && !reflectedTried && !nowSame

theorem postForwardReflection_same_type (admitted tried : Bool) (forward : Action) :
    postForwardReflection admitted tried true forward = false := by
  simp [postForwardReflection]

theorem postForwardReflection_no_second_attempt (admitted nowSame : Bool) (forward : Action) :
    postForwardReflection admitted true nowSame forward = false := by
  simp [postForwardReflection]

theorem postForwardReflection_no_late_admission (tried nowSame : Bool) (forward : Action) :
    postForwardReflection false tried nowSame forward = false := by
  simp [postForwardReflection]

theorem postForwardReflection_live_peer :
    postForwardReflection true false false .declines = true := rfl

/-- Bounded witness request. Admission is supplied as the wrapper's predicate,
    then filtered by the already shared power-version gate. -/
def postForwardProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unknown reflected continuation target minor"
  let form ← row.getObjValAs? String "form"
  if !["add", "pow2", "pow3"].contains form then throw "unknown reflected continuation form"
  let admitted ← row.getObjValAs? Bool "right_admitted"
  let tried ← row.getObjValAs? Bool "reflected_tried"
  let same ← row.getObjValAs? Bool "same_after_forward"
  let forward ← row.getObjValAs? String "forward" >>= parseAction
  if tried && (!admitted || !powerSupportsReflection minor (form == "pow3")) then
    throw "ineligible reflected attempt"
  return toJson (postForwardReflection
    (admitted && powerSupportsReflection minor (form == "pow3")) tried same forward)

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
def postForwardDispatchOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM ReflectedDispatch.postForwardProbe

def reflectedClassPriorityOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM ReflectedDispatch.classPriorityProbe

end MoltPython.Spec

