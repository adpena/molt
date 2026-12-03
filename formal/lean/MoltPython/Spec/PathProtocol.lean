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


/-! Opening a path with a valid binary mode consumes the conversion result
    above. This does not model descriptor creation or platform policy. -/

private inductive Constructor where
  | openBuiltin | fileIO
  deriving DecidableEq

private def parseConstructor : String → Except String Constructor
  | "open" => pure .openBuiltin
  | "FileIO" => pure .fileIO
  | _ => throw "unknown constructor"

private inductive NameOrigin where
  | resolved | supplied
  deriving DecidableEq

private def Constructor.origin : Constructor → NameOrigin
  | .openBuiltin => .resolved
  | .fileIO => .supplied

private def NameOrigin.label : NameOrigin → String
  | .resolved => "resolved"
  | .supplied => "supplied"

private inductive Opener where
  | none | raises | wrongType
  deriving DecidableEq

private def openPath (minor : Nat) (ctor : Constructor) (operand : Input) (closefd : Bool)
    (opener : Opener) : List String × List String :=
  let (events, outcome) := convert minor operand
  match outcome with
  | .propagated exc => (events, ["raise", exc, "path"])
  | .error message => (events, ["raise", "TypeError", message])
  | .owned _ =>
    if !closefd then (events, ["raise", "ValueError", "Cannot use closefd=False with file name"])
    else
      let source := match operand with
        | .direct _ => "direct"
        | .object .. => ctor.origin.label
      match opener with
      | .none => (events, ["name", source])
      | .raises => (events ++ ["opener:" ++ source], ["raise", "RuntimeError", "opener"])
      | .wrongType => (events ++ ["opener:" ++ source, "retired"], ["raise", "TypeError", "expected integer from opener"])

private theorem failed_conversion_skips_opener (minor : Nat) (ctor : Constructor)
    (closefd : Bool) (opener : Opener) (name : String) :
    openPath minor ctor (.object name (.method false (.raised "RuntimeError"))) closefd opener =
      (["callback"], ["raise", "RuntimeError", "path"]) := rfl

private theorem rejected_closefd_skips_opener (minor : Nat) (ctor : Constructor)
    (kind : Flavor) (opener : Opener) :
    openPath minor ctor (.direct kind) false opener =
      ([], ["raise", "ValueError", "Cannot use closefd=False with file name"]) := rfl

private def openRow (j : Json) : Except String Json := do
  let minor ← j.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let ctor ← j.getObjValAs? String "constructor" >>= parseConstructor
  let kind ← j.getObjValAs? String "value" >>= flavor
  let input ← match ← j.getObjValAs? String "path" with
    | "direct" => pure (Input.direct kind)
    | "wrapped" => pure (Input.object "PathOperand" (.method false (.path kind)))
    | "path-raises" => pure (Input.object "PathOperand" (.method false (.raised "RuntimeError")))
    | _ => throw "unknown path input"
  let opener ← match ← j.getObjValAs? String "opener" with
    | "none" => pure Opener.none
    | "raises" => pure Opener.raises
    | "wrong-type" => pure Opener.wrongType
    | _ => throw "unknown opener outcome"
  let closefd ← j.getObjValAs? Bool "closefd"
  let (events, result) := openPath minor ctor input closefd opener
  return Json.arr #[toJson events, toJson result]

def openOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM openRow


/-! Descriptor ownership at the raw-constructor and wrapper boundaries.
    Directory rejection is the witnessed POSIX raw failure. -/

private inductive DescriptorOrigin where
  | caller | opener
  deriving DecidableEq

private inductive DescriptorPhase where
  | closeSuccess | invalidMode | rawDirectoryError | wrapperEncodingError
  deriving DecidableEq

private structure DescriptorOutcome where
  openerCalls : Nat
  status : String
  aliveAfter : Bool
  deriving DecidableEq

private def descriptorCustody (origin : DescriptorOrigin) (closefd : Bool)
    (phase : DescriptorPhase) : DescriptorOutcome :=
  if phase == .invalidMode || (origin == .opener && !closefd) then
    ⟨0, "ValueError", true⟩
  else
    let openedHere := origin == .opener
    let calls := if openedHere then 1 else 0
    match phase with
    | .rawDirectoryError => ⟨calls, "IsADirectoryError", !openedHere⟩
    | .wrapperEncodingError => ⟨calls, "LookupError", !closefd⟩
    | .closeSuccess => ⟨calls, "ok", !closefd⟩
    | .invalidMode => ⟨0, "ValueError", true⟩

private theorem rejectedCallerDescriptorIsNotConsumed (closefd : Bool) :
    (descriptorCustody .caller closefd .rawDirectoryError).aliveAfter = true := by
  cases closefd <;> rfl

private theorem rejectedOpenerDescriptorIsRetired :
    descriptorCustody .opener true .rawDirectoryError = ⟨1, "IsADirectoryError", false⟩ := rfl

private theorem borrowedDescriptorSurvivesWrapperFailure :
    (descriptorCustody .caller false .wrapperEncodingError).aliveAfter = true := rfl

private def descriptorRow (j : Json) : Except String Json := do
  let minor ← j.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let ctor ← j.getObjValAs? String "constructor" >>= parseConstructor
  let origin ← match ← j.getObjValAs? String "origin" with
    | "caller" => pure DescriptorOrigin.caller
    | "opener" => pure DescriptorOrigin.opener
    | _ => throw "unknown descriptor origin"
  let phase ← match ← j.getObjValAs? String "phase" with
    | "close" => pure DescriptorPhase.closeSuccess
    | "invalid-mode" => pure DescriptorPhase.invalidMode
    | "directory" => pure DescriptorPhase.rawDirectoryError
    | "encoding" =>
      if ctor == .openBuiltin then pure DescriptorPhase.wrapperEncodingError
      else throw "FileIO has no text wrapper"
    | _ => throw "unknown lifecycle phase"
  let observed := descriptorCustody origin (← j.getObjValAs? Bool "closefd") phase
  return Json.arr #[toJson observed.openerCalls, toJson observed.status, toJson observed.aliveAfter]

def descriptorOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM descriptorRow


private inductive DirectoryInput where
  | descriptor | directPath | pathLike
  deriving DecidableEq

private def directoryFilenameOrigin (ctor : Constructor) : DirectoryInput → NameOrigin
  | .pathLike => ctor.origin
  | _ => .supplied

private theorem directory_pathlike_uses_stream_name_policy (ctor : Constructor) :
    directoryFilenameOrigin ctor .pathLike = ctor.origin := rfl

private def directoryFields (j : Json) : Except String Json := do
  let minor ← j.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let ctor ← j.getObjValAs? String "constructor" >>= parseConstructor
  let input ← match ← j.getObjValAs? String "input" with
    | "descriptor" => pure DirectoryInput.descriptor
    | "direct" => pure DirectoryInput.directPath
    | "pathlike" => pure DirectoryInput.pathLike
    | _ => throw "unknown directory input"
  let origin := directoryFilenameOrigin ctor input
  let filenameType ← match input with
    | .descriptor => pure "int"
    | _ => do
      let pathFlavor ← j.getObjValAs? String "flavor" >>= flavor
      if input == .pathLike && origin == .supplied then pure "pathlike"
      else pure pathFlavor.typeName
  return Json.mkObj [
    ("error", toJson (descriptorCustody .caller true .rawDirectoryError).status),
    ("errno", toJson "EISDIR"),
    ("filename_origin", toJson origin.label),
    ("filename_type", toJson filenameType),
    ("filename2", Json.null),
    ("args_length", toJson (2 : Nat))]

def directoryErrorOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM directoryFields

end MoltPython.Spec.PathProtocol
