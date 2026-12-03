import Lean.Data.Json

/-! The PEP 519 conversion boundary, not a filesystem operation.
    Lookups and calls are supplied observations, not a duplicate object model. -/
namespace MoltPython.Spec.PathProtocol
set_option autoImplicit false
open Lean

private inductive Flavor where
  | text | bytes
  deriving DecidableEq

private def Flavor.typeName : Flavor → String
  | .text => "str"
  | .bytes => "bytes"

private inductive Called where
  | path (kind : Flavor)
  | raised (exceptionType : String)
  | wrongType (typeName : String)

private inductive Lookup where
  | missing
  | failedBinding
  | nullMethod
  | method (viaDescriptor : Bool) (observed : Called)

private inductive Input where
  | direct (kind : Flavor)
  | object (typeName : String) (lookup : Lookup)

private inductive Outcome where
  | owned (kind : Flavor)
  | propagated (exceptionType : String)
  | error (message : String)
  deriving DecidableEq

private def operandError (typeName : String) : Outcome :=
  .error ("expected str, bytes or os.PathLike object, not " ++ typeName)

private def convert (minor : Nat) : Input → List String × Outcome
  | .direct kind => ([], .owned kind)
  | .object typeName .missing => ([], operandError typeName)
  | .object typeName .failedBinding => (["descriptor"], operandError typeName)
  | .object typeName .nullMethod =>
      ([], if minor < 13 then .error "'NoneType' object is not callable"
           else operandError typeName)
  | .object typeName (.method viaDescriptor observed) =>
      let events := if viaDescriptor then ["descriptor", "callback"] else ["callback"]
      match observed with
      | .path kind => (events, .owned kind)
      | .raised exceptionType => (events, .propagated exceptionType)
      | .wrongType actual =>
        (events, .error ("expected " ++ typeName ++ ".__fspath__() to return str or bytes, not " ++ actual))

private theorem direct_never_dispatches (minor : Nat) (kind : Flavor) :
    convert minor (.direct kind) = ([], .owned kind) := rfl

private theorem bind_failure_never_calls (minor : Nat) (name : String) :
    (convert minor (.object name .failedBinding)).1 = ["descriptor"] := rfl

private theorem callback_failure_is_not_normalized (minor : Nat) (name error : String)
    (descriptor : Bool) :
    (convert minor (.object name (.method descriptor (.raised error)))).2 = .propagated error := by
  cases descriptor <;> rfl

private def flavor : String → Except String Flavor
  | "str" => pure .text
  | "bytes" => pure .bytes
  | _ => throw "unknown path flavor"

private def row (j : Json) : Except String Json := do
  let minor ← j.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let tag ← j.getObjValAs? String "input"
  let input ← if tag == "direct" then
    pure (Input.direct (← j.getObjValAs? String "value" >>= flavor))
  else if tag == "object" then do
    let typ ← j.getObjValAs? String "type"
    let lookup ← j.getObjValAs? String "lookup"
    let bound ← match lookup with
      | "missing" => pure Lookup.missing
      | "failed-binding" => pure Lookup.failedBinding
      | "none" => pure Lookup.nullMethod
      | "method" => do
        let descriptor ← j.getObjValAs? Bool "descriptor"
        let action ← j.getObjValAs? String "action"
        let value ← j.getObjValAs? String "value"
        let call ← match action with
          | "return" => pure (Called.path (← flavor value))
          | "raise" => pure (Called.raised value)
          | "wrong-type" => pure (Called.wrongType value)
          | _ => throw "unknown callback observation"
        pure (Lookup.method descriptor call)
      | _ => throw "unknown lookup result"
    pure (Input.object typ bound)
  else throw "unknown path operand"
  let (events, outcome) := convert minor input
  let result := match outcome with
    | .owned kind => ["return", kind.typeName, "same"]
    | .propagated exc => ["raise", exc, "same"]
    | .error message => ["raise", "TypeError", message]
  return Json.arr #[toJson events, toJson result]

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM row

end MoltPython.Spec.PathProtocol
