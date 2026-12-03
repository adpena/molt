import Lean.Data.Json

/-! Source admission and storage selection in update-style dictionary merges.
    Mapping-only dictionary unpacking is a bounded contrast, not keyword
    expansion. Admission can observe a descriptor even when storage is used. -/
namespace MoltPython.Spec.DictUpdate
set_option autoImplicit false
open Lean

private inductive Destination where
  | update | inplace | constructor | unpack
  deriving DecidableEq

private inductive Stop where
  | userError | missingAfterAdmission | badPair

private inductive Source where
  | firstError | secondError | secondMissing
  | keyError | itemError | mapping | pairs | badPairs
  | exactDict | subclassStorage | subclassMissing | subclassError | subclassIterator
  deriving DecidableEq

private inductive Key where
  | str (value : String)
  | pair (key : String) (value : Nat)
  deriving DecidableEq

private abbrev Entries := List (Key × Nat)

private def keyed (name : String) (value : Nat) : Key × Nat := (.str name, value)

private def keyJson : Key → Json
  | .str value => toJson value
  | .pair name value => Json.arr #[toJson name, toJson value]

private def entriesJson (rows : Entries) : Json :=
  toJson (rows.map fun (key, value) => Json.arr #[keyJson key, toJson value])

private def writeEntry (rows : Entries) (entry : Key × Nat) : Entries :=
  match rows with
  | [] => [entry]
  | head :: tail =>
    if head.1 == entry.1 then entry :: tail else head :: writeEntry tail entry

private def stored : Entries := [(.pair "x" 2, 5)]

private def failure (stop : Stop) : List String :=
  match stop with
  | .userError => ["raise", "RuntimeError", "same"]
  | .missingAfterAdmission => ["raise", "AttributeError", "missing"]
  | .badPair => ["raise", "ValueError", "dictionary update sequence element #1 has length 1; 2 is required"]

private def sourceUpdate (mode : Source) (strict : Bool := false) : List String × Entries × Option Stop :=
  let admitted := if strict then ["lookup0"] else ["lookup0", "lookup1"]
  let names := admitted ++ ["call", "key-x", "key-y"]
  match mode with
  | .firstError => (["lookup0"], [], some .userError)
  | .secondError => (admitted, [], some .userError)
  | .secondMissing => (admitted, [], some .missingAfterAdmission)
  | .keyError => (admitted ++ ["call", "key-x"], [], some .userError)
  | .itemError => (names ++ ["get-x", "get-y"], [keyed "x" 2], some .userError)
  | .mapping | .subclassIterator =>
    (names ++ ["get-x", "get-y"], [keyed "x" 2, keyed "y" 2], none)
  | .pairs => (["lookup0", "pair-x", "pair-y"], [keyed "x" 2, keyed "y" 3], none)
  | .badPairs => (["lookup0", "pair-x", "pair-y"], [keyed "x" 2], some .badPair)
  | .exactDict => ([], stored, none)
  | .subclassStorage => (if strict then [] else ["lookup0"], stored, none)
  | .subclassMissing => if strict then ([], stored, none) else (["lookup0"], [keyed "x" 2], none)
  | .subclassError => if strict then ([], stored, none) else (["lookup0"], [], some .userError)

private theorem vanished_keys_after_admission_does_not_fall_back :
    sourceUpdate .secondMissing = (["lookup0", "lookup1"], [], some .missingAfterAdmission) := rfl

private theorem key_enumeration_failure_precedes_first_write :
    (sourceUpdate .keyError).2.1 = [] := rfl

private theorem value_failure_preserves_completed_prefix :
    (sourceUpdate .itemError).2.1 = [keyed "x" 2] := rfl

private theorem inherited_iterator_does_not_elide_positional_admission :
    sourceUpdate .subclassStorage = (["lookup0"], stored, none) := rfl

private theorem mapping_only_merge_does_not_probe_inherited_storage :
    sourceUpdate .subclassError true = ([], stored, none) := rfl

private def scenario : String → Except String Source
  | "lookup-error" => pure .firstError
  | "second-error" => pure .secondError
  | "second-missing" => pure .secondMissing
  | "keys-yield-fail" => pure .keyError
  | "item-error" => pure .itemError
  | "success" => pure .mapping
  | "lookup-missing" => pure .pairs
  | "bad-pairs" => pure .badPairs
  | "exact-dict" => pure .exactDict
  | "subclass-storage" => pure .subclassStorage
  | "subclass-missing" => pure .subclassMissing
  | "subclass-error" => pure .subclassError
  | "subclass-iterator" => pure .subclassIterator
  | _ => throw "unknown dictionary source behavior"

private def destination : String → Except String Destination
  | "update" => pure .update
  | "ior" => pure .inplace
  | "ctor" => pure .constructor
  | "unpack" => pure .unpack
  | _ => throw "unknown dictionary update destination"

private def row (j : Json) : Except String Json := do
  let minor ← j.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let mode ← j.getObjValAs? String "source" >>= scenario
  let dest ← j.getObjValAs? String "method" >>= destination
  let strict := dest == .unpack
  if strict && ![.exactDict, .subclassStorage, .subclassMissing, .subclassError, .subclassIterator].contains mode then
    throw "dictionary unpacking requires a covered storage contrast"
  let (events, inserted, failed) := sourceUpdate mode strict
  let entries := if failed.isNone && (dest == .update || dest == .constructor) then
    inserted ++ [keyed "z" 3] else inserted
  let initial : Entries := [keyed "x" 0]
  let buildsNew := dest == .constructor || strict
  let visible := if buildsNew then initial else entries.foldl writeEntry initial
  let newRows := if buildsNew && failed.isNone then entriesJson (entries.foldl writeEntry []) else Json.null
  let result := match failed with
    | some stop => failure stop
    | none => ["return", if dest == Destination.inplace then "same" else if dest == Destination.update then "none" else "new"]
  return Json.arr #[toJson events, entriesJson visible, toJson result, newRows]

def outputs (inputs : List Json) : Except String (List Json) := inputs.mapM row
end MoltPython.Spec.DictUpdate
