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
  | object | noneValue | notImplemented | raises | raisesAttribute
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
  | .raisesAttribute => "CallAttributeError"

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

/-- Integral-valued math entry points have a different fallback from builtin
    round. The finite exact-float grid is in quarters, not arbitrary IEEE
    conversion. A present special-method result does not undergo validation. -/
inductive IntegralOp where
  | floor | ceil | trunc
  deriving DecidableEq

def gridRound (op : IntegralOp) (quarters : Int) : Int :=
  match op with
  | .floor => quarters / 4
  | .ceil => -((-quarters) / 4)
  | .trunc => if quarters < 0 then -((-quarters) / 4) else quarters / 4

inductive IntegralCase where
  | finite (quarters : Int) | nan | infinity | hugeInt
  | floatFallback | indexFallback | bothFallback | brokenFloat | badIndex
  | plain | shadow | disabled | method | descriptor | bindFailure | bindOtherFailure
  deriving DecidableEq

def integralDispatch (minor : Nat) (op : IntegralOp) (input : IntegralCase) (result : Answer)
    (floatQuarters : Int := -7) : List String × String :=
  match input with
  | .finite n => ([], toString (gridRound op n))
  | .nan => ([], "ValueError")
  | .infinity => ([], "OverflowError")
  | .hugeInt => ([], toString (10 ^ 400 : Nat))
  | .floatFallback | .bothFallback =>
    if op == .trunc then ([], "TypeError") else (["float"], toString (gridRound op floatQuarters))
  | .indexFallback =>
    if op == .trunc then ([], "TypeError") else (["index"], "-7")
  | .brokenFloat =>
    if op == .trunc then ([], "TypeError") else (["float"], "FloatError")
  | .badIndex =>
    if op == .trunc then ([], "TypeError") else (["index"], "TypeError")
  | .plain | .shadow | .disabled => ([], "TypeError")
  | .method => (["call"], resultTag result)
  | .descriptor => (["bind", "call"], resultTag result)
  | .bindFailure =>
    if minor < 14 then (["bind"], "AttributeError")
    else if op == .trunc then (["bind"], "TypeError")
    else (["bind", "float"], toString (gridRound op floatQuarters))
  | .bindOtherFailure => (["bind"], "BindError")

theorem integral_trunc_never_uses_numeric_fallback (result : Answer) :
    integralDispatch 15 .trunc .bothFallback result = ([], "TypeError") ∧
    integralDispatch 15 .trunc .indexFallback result = ([], "TypeError") := ⟨rfl, rfl⟩

theorem integral_floor_and_ceil_use_float_before_index (result : Answer) :
    integralDispatch 15 .floor .bothFallback result = (["float"], "-2") ∧
    integralDispatch 15 .ceil .bothFallback result = (["float"], "-1") := ⟨rfl, rfl⟩

theorem integral_binding_attribute_error_cutoff :
    integralDispatch 13 .floor .bindFailure .object = (["bind"], "AttributeError") ∧
    integralDispatch 14 .floor .bindFailure .object = (["bind", "float"], "-2") ∧
    integralDispatch 14 .trunc .bindFailure .object = (["bind"], "TypeError") := ⟨rfl, rfl, rfl⟩

theorem integral_callback_attribute_error_still_propagates (minor : Nat) (op : IntegralOp) :
    integralDispatch minor op .descriptor .raisesAttribute =
      (["bind", "call"], "CallAttributeError") := rfl



/-- A binding error ends the current special lookup. A class mutation is
    already visible to numeric fallback and persists into the next call. -/
def integralBindingReplay (minor : Nat) (op : IntegralOp) (mutate : Bool) :
    (List String × String) × (List String × String) :=
  let (trace, outcome) := integralDispatch minor op .bindFailure .object (if mutate then -7 else -38)
  let first := (trace.map fun event => if event == "float" then
    if mutate then "float:new" else "float:old" else event, outcome)
  let second := if mutate then integralDispatch minor op .method .object else first
  (first, second)

theorem integral_mutation_is_visible_without_special_lookup_retry :
    integralBindingReplay 14 .floor true = ((["bind", "float:new"], "-2"), (["call"], "object")) ∧
    integralBindingReplay 15 .ceil false = ((["bind", "float:old"], "-9"), (["bind", "float:old"], "-9")) ∧
    integralBindingReplay 14 .trunc true = ((["bind"], "TypeError"), (["call"], "object")) ∧
    integralBindingReplay 13 .floor true = ((["bind"], "AttributeError"), (["call"], "object")) :=
  ⟨rfl, rfl, rfl, rfl⟩

private def integralTraceJson (trace : List String × String) : Json :=
  Json.mkObj [("trace", toJson trace.1), ("outcome", toJson trace.2)]

private def integralObserve (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let op ← match (← row.getObjValAs? String "function") with
    | "floor" => pure IntegralOp.floor
    | "ceil" => pure IntegralOp.ceil
    | "trunc" => pure IntegralOp.trunc
    | _ => throw "unsupported integral math operation"
  let receiver ← row.getObjValAs? String "receiver"
  if receiver == "binding-replay" then
    let mutate ← row.getObjValAs? Bool "mutate"
    let (first, second) := integralBindingReplay minor op mutate
    return Json.mkObj [("first", integralTraceJson first), ("second", integralTraceJson second)]
  let input : IntegralCase ← match receiver with
    | "finite" => do
      let n ← row.getObjValAs? Int "quarters"
      if n < -64 || n > 64 then throw "outside exact quarter grid"
      pure (.finite n)
    | "nan" => pure .nan
    | "infinity" => pure .infinity
    | "huge-int" => pure .hugeInt
    | "float" => pure .floatFallback
    | "index" => pure .indexFallback
    | "both" => pure .bothFallback
    | "float-fails" => pure .brokenFloat
    | "bad-index" => pure .badIndex
    | "plain" => pure .plain
    | "instance-shadow" => pure .shadow
    | "disabled" => pure .disabled
    | "method" => pure .method
    | "descriptor" => pure .descriptor
    | "bind-failure" => pure .bindFailure
    | "bind-other-failure" => pure .bindOtherFailure
    | _ => throw "unsupported integral math receiver"
  let result ← match (← row.getObjValAs? String "result") with
    | "object" => pure Answer.object
    | "none" => pure Answer.noneValue
    | "not-implemented" => pure Answer.notImplemented
    | "raises" => pure Answer.raises
    | "raises-attribute" => pure Answer.raisesAttribute
    | _ => throw "unsupported integral math hook answer"
  return integralTraceJson (integralDispatch minor op input result)

def integralOutputs (rows : List Json) : Except String (List Json) := rows.mapM integralObserve

end MoltPython.Spec.RoundDispatch
