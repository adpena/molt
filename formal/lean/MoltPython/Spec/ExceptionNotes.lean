import Lean.Data.Json

/-! PEP 678 note-list acquisition and publication. Attribute protocol
observations are inputs rather than a second descriptor implementation. -/
namespace MoltPython.Spec.ExceptionNotes
open Lean
set_option autoImplicit false

private inductive Note where
  | text | subclass | number | none

private inductive Read where
  | plainMissing | existing | subclass | wrong | missing | raises | found

private inductive Write where
  | keep | replace | raises

private inductive Result where
  | accepted (destination : String)
  | typeError (message : String)
  | callbackError

private def invalid (minor : Nat) (name modern : String) : List String × Result :=
  ([], .typeError (if minor < 14 then "note must be a str, not '" ++ name ++ "'"
                   else "add_note() argument must be str, not " ++ modern))

private def appendNote (minor : Nat) (note : Note) (lookup : Read)
    (write : Write) : List String × Result :=
  match note with
  | .number => invalid minor "int" "int"
  | .none => invalid minor "NoneType" "None"
  | .text | .subclass =>
    match lookup with
    | .plainMissing => ([], .accepted "published")
    | .existing | .subclass => ([], .accepted "existing")
    | .wrong => ([], .typeError "Cannot add note: __notes__ is not a list")
    | .raises => (["get"], .callbackError)
    | .found => (["get"], .accepted "existing")
    | .missing =>
      match write with
      | .keep => (["get", "set-empty"], .accepted "published")
      | .replace => (["get", "set-empty"], .accepted "detached")
      | .raises => (["get", "set-empty"], .callbackError)

private theorem invalid_before_lookup (minor : Nat) (lookup : Read) (write : Write) :
    (appendNote minor .number lookup write).1 = [] := rfl

private theorem setter_replacement_does_not_retarget (minor : Nat) :
    appendNote minor .subclass .missing .replace =
      (["get", "set-empty"], .accepted "detached") := rfl

private theorem failed_setter_does_not_append (minor : Nat) :
    appendNote minor .text .missing .raises = (["get", "set-empty"], .callbackError) := rfl

private def noteOf : String → Except String Note
  | "text" => pure .text
  | "subclass" => pure .subclass
  | "number" => pure .number
  | "none" => pure .none
  | _ => throw "unknown note operand"

private def readOf : String → Except String Read
  | "plain-missing" => pure .plainMissing
  | "existing" => pure .existing
  | "subclass" => pure .subclass
  | "wrong" => pure .wrong
  | "missing" => pure .missing
  | "raises" => pure .raises
  | "found" => pure .found
  | _ => throw "unknown note storage observation"

private def writeOf : String → Except String Write
  | "keep" => pure .keep
  | "replace" => pure .replace
  | "raises" => pure .raises
  | _ => throw "unknown note setter observation"

private def row (request : Json) : Except String Json := do
  let minor ← request.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let note ← request.getObjValAs? String "note" >>= noteOf
  let read ← request.getObjValAs? String "lookup" >>= readOf
  let write ← request.getObjValAs? String "setter" >>= writeOf
  let (events, result) := appendNote minor note read write
  let payload := match result with
    | .accepted whereTo => ["return", whereTo, "same-note"]
    | .typeError msg => ["raise", "TypeError", msg]
    | .callbackError => ["raise", "RuntimeError", "same-exception"]
  return Json.arr #[toJson events, toJson payload]

def outputs (inputs : List Json) : Except String (List Json) := inputs.mapM row
end MoltPython.Spec.ExceptionNotes
