import MoltPython.Spec.NumericDispatch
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
  | userError | missingAfterAdmission | originalMissing | badPair

private inductive Source where
  | firstError | secondError | secondMissing
  | keyError | itemError | mapping | pairs | badPairs
  | exactDict | subclassStorage | subclassMissing | subclassError | subclassIterator
  | iteratorMissing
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
  | .originalMissing => ["raise", "AttributeError", "same"]
  | .badPair => ["raise", "ValueError", "dictionary update sequence element #1 has length 1; 2 is required"]

private def sourceUpdate (mode : Source) (strict : Bool := false) : List String × Entries × Option Stop :=
  let admitted := if strict then ["lookup0"] else ["lookup0", "lookup1"]
  let names := admitted ++ ["call", "key-x", "key-y"]
  let succeeded : List String × Entries × Option Stop := (names ++ ["get-x", "get-y"], [keyed "x" 2, keyed "y" 2], none)
  match mode with
  | .firstError => (["lookup0"], [], some .userError)
  | .secondError => if strict then succeeded else (admitted, [], some .userError)
  | .secondMissing => if strict then succeeded else (admitted, [], some .missingAfterAdmission)
  | .keyError => (admitted ++ ["call", "key-x"], [], some .userError)
  | .itemError => (names ++ ["get-x", "get-y"], [keyed "x" 2], some .userError)
  | .mapping | .subclassIterator => succeeded
  | .pairs => (["lookup0", "pair-x", "pair-y"], [keyed "x" 2, keyed "y" 3], none)
  | .iteratorMissing =>
    if strict then (["lookup0"], [], some .originalMissing)
    else (["lookup0", "pair-x", "pair-y"], [keyed "x" 2, keyed "y" 3], none)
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
private def unionScenario : String → Except String Source
  | "iterator-missing" => pure .iteratorMissing
  | shape => do
    let mode ← scenario shape
    if [.mapping, .pairs, .badPairs].contains mode then
      throw "binary dictionary union requires a covered dictionary operand"
    return mode

private def unionSource (mode : Source) (sourceOnLeft : Bool) :=
  sourceUpdate mode sourceOnLeft

private theorem left_copy_preserves_missing_keys_but_right_update_iterates :
    unionSource .iteratorMissing true = (["lookup0"], [], some .originalMissing) ∧
      unionSource .iteratorMissing false =
        (["lookup0", "pair-x", "pair-y"], [keyed "x" 2, keyed "y" 3], none) :=
  ⟨rfl, rfl⟩

/-- Binary union works in a new destination. Only the left copy skips the
    positional source-admission lookup; if it fails no right merge runs. -/
private def unionRow (j : Json) : Except String Json := do
  let minor ← j.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let mode ← j.getObjValAs? String "source" >>= unionScenario
  let side ← j.getObjValAs? String "side"
  if !["left", "right"].contains side then throw "unknown dictionary union source side"
  let sourceOnLeft := side == "left"
  let (events, inserted, failed) := unionSource mode sourceOnLeft
  let plain : Entries := [(.pair "x" 2, 1), keyed "left" 0, keyed "x" 0]
  let writes := if sourceOnLeft then inserted ++ plain else plain ++ inserted
  let result := match failed with
    | some stop => failure stop
    | none => ["return", "new-exact-dict"]
  let newRows := if failed.isNone then entriesJson (writes.foldl writeEntry []) else Json.null
  return Json.arr #[toJson events, entriesJson stored, entriesJson plain, toJson result, newRows]

def unionOutputs (inputs : List Json) : Except String (List Json) := inputs.mapM unionRow

end MoltPython.Spec.DictUpdate

namespace MoltPython.Spec.DictUpdate
open Lean
open MoltPython.Spec.ReflectedDispatch (Action Direction Relation schedule)

private inductive MixedShape where
  | exactDerived | inherited | sameType | foreign | forwardExact
  deriving DecidableEq

private def mixedRelation : MixedShape → Relation
  | .exactDerived => .overrides
  | .inherited => .inherits
  | .sameType => .same
  | .foreign | .forwardExact => .unrelated

private def nativeResult : Json :=
  let a := [keyed "order" 1, keyed "left" 2]
  let b := [keyed "order" 3, keyed "right" 4]
  .arr #[toJson "dict", toJson true, entriesJson (b.foldl writeEntry a)]

private def mixedAnswer (value : Json) (events : List Json) : Json :=
  .arr #[value, toJson events]

private def invokeMixed (shape : MixedShape) (action : Action) :
    List Direction → List Json → Json
  | [], events => mixedAnswer (toJson ["TypeError"]) events
  | direction :: rest, events =>
    let user := match shape, direction with
      | .exactDerived, .reflected | .foreign, .reflected | .forwardExact, .forward => true
      | _, _ => false
    if user then
      let right := direction == .reflected
      let dir := if right then "right reflected" else "left forward"
      let next := events ++ [Json.arr #[toJson dir, toJson right, toJson right]]
      match action with
      | .accepts => mixedAnswer (toJson [if right then "right" else "left"]) next
      | .raises => mixedAnswer (.arr #[toJson "error", toJson true]) next
      | .declines => invokeMixed shape action rest next
    else if shape == .foreign then
      invokeMixed shape action rest events
    else mixedAnswer nativeResult events

private def mixed (shape : MixedShape) (action : Action) : Json :=
  invokeMixed shape action (schedule (mixedRelation shape) (shape == .exactDerived)) []

private theorem changed_reflection_declines_into_native_union :
    mixed .exactDerived .declines =
      mixedAnswer nativeResult [.arr #[toJson "right reflected", toJson true, toJson true]] := rfl

private theorem inherited_reflection_does_not_run_after_native_accepts (action : Action) :
    mixed .inherited action = mixedAnswer nativeResult [] := rfl

private theorem forward_decline_can_reach_native_reflected_union :
    mixed .forwardExact .declines =
      mixedAnswer nativeResult [.arr #[toJson "left forward", toJson false, toJson false]] := rfl

def mixedSlotRow (j : Json) : Except String Json := do
  let row ← j.getArr?
  unless row.size = 2 do throw "expected mixed dictionary slot shape and callback action"
  let shape : MixedShape ← match ← row[0]!.getStr? with
    | "exact-derived" => pure .exactDerived
    | "ancestor-inherited" => pure .inherited
    | "same" => pure .sameType
    | "foreign" => pure .foreign
    | "forward-exact" => pure .forwardExact
    | _ => throw "unknown mixed dictionary slot shape"
  let action : Action ← match ← row[1]!.getStr? with
    | "decline" => pure .declines
    | "return" => pure .accepts
    | "error" => pure .raises
    | _ => throw "unknown mixed dictionary slot action"
  return mixed shape action

end MoltPython.Spec.DictUpdate


namespace MoltPython.Spec.DictUpdate
open Lean

def mixedSlotOutputs (rows : List Json) : Except String (List Json) := rows.mapM mixedSlotRow

end MoltPython.Spec.DictUpdate
