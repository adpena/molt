import Lean.Data.Json

/-! Update-style dictionary merge, not keyword unpacking or binary union.
    Two observation stages are separate: admitting the mapping protocol and
    acquiring keys for it. Entries are ordinary strings in this bounded model. -/
namespace MoltPython.Spec.DictUpdate
set_option autoImplicit false
open Lean

private inductive Destination where
  | update | inplace | constructor
  deriving DecidableEq

private inductive Stop where
  | userError | missingAfterAdmission | badPair

private inductive Source where
  | firstError | secondError | secondMissing
  | keyError | itemError | mapping | pairs | badPairs

private abbrev Entries := List (String × Nat)

private def failure (stop : Stop) : List String :=
  match stop with
  | .userError => ["raise", "RuntimeError", "same"]
  | .missingAfterAdmission => ["raise", "AttributeError", "missing"]
  | .badPair => ["raise", "ValueError", "dictionary update sequence element #1 has length 1; 2 is required"]

private def sourceUpdate (mode : Source) : List String × Entries × Option Stop :=
  let admitted := ["lookup0", "lookup1"]
  let names := admitted ++ ["call", "key-x", "key-y"]
  match mode with
  | .firstError => (["lookup0"], [], some .userError)
  | .secondError => (admitted, [], some .userError)
  | .secondMissing => (admitted, [], some .missingAfterAdmission)
  | .keyError => (admitted ++ ["call", "key-x"], [], some .userError)
  | .itemError => (names ++ ["get-x", "get-y"], [("x", 2)], some .userError)
  | .mapping => (names ++ ["get-x", "get-y"], [("x", 2), ("y", 2)], none)
  | .pairs => (["lookup0", "pair-x", "pair-y"], [("x", 2), ("y", 3)], none)
  | .badPairs => (["lookup0", "pair-x", "pair-y"], [("x", 2)], some .badPair)

private theorem vanished_keys_after_admission_does_not_fall_back :
    sourceUpdate .secondMissing = (["lookup0", "lookup1"], [], some .missingAfterAdmission) := rfl

private theorem key_enumeration_failure_precedes_first_write :
    (sourceUpdate .keyError).2.1 = [] := rfl

private theorem value_failure_preserves_completed_prefix :
    (sourceUpdate .itemError).2.1 = [("x", 2)] := rfl

private def scenario : String → Except String Source
  | "lookup-error" => pure .firstError
  | "second-error" => pure .secondError
  | "second-missing" => pure .secondMissing
  | "keys-yield-fail" => pure .keyError
  | "item-error" => pure .itemError
  | "success" => pure .mapping
  | "lookup-missing" => pure .pairs
  | "bad-pairs" => pure .badPairs
  | _ => throw "unknown dictionary source behavior"

private def destination : String → Except String Destination
  | "update" => pure .update
  | "ior" => pure .inplace
  | "ctor" => pure .constructor
  | _ => throw "unknown dictionary update destination"

private def row (j : Json) : Except String Json := do
  let minor ← j.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let mode ← j.getObjValAs? String "source" >>= scenario
  let dest ← j.getObjValAs? String "method" >>= destination
  let (events, inserted, failed) := sourceUpdate mode
  let entries := if failed.isNone && dest != .inplace then inserted ++ [("z", 3)] else inserted
  let initial : Entries := [("x", 0)]
  let visible := if dest == .constructor || entries.isEmpty then initial else entries
  let newRows := if dest == .constructor && failed.isNone then toJson entries else Json.null
  let result := match failed with
    | some stop => failure stop
    | none => ["return", if dest == Destination.inplace then "same" else if dest == Destination.update then "none" else "new"]
  return Json.arr #[toJson events, toJson visible, toJson result, newRows]

def outputs (inputs : List Json) : Except String (List Json) := inputs.mapM row
end MoltPython.Spec.DictUpdate
