import Lean.Data.Json

/-! Ordered dictionary entries and exact/subclass lookup observations. -/
set_option autoImplicit false

namespace MoltPython.Spec.DictKeyIdentity
open Lean

private structure Entry where
  key : String
  value : Nat

private def overwrite (key : String) (value : Nat) (entry : Entry) : Entry :=
  if entry.key == key then { entry with value := value } else entry

private theorem overwrite_preserves_entry_identity
    (key : String) (value : Nat) (entry : Entry) :
    (overwrite key value entry).key = entry.key := by
  unfold overwrite
  split <;> rfl

private theorem overwrite_preserves_order
    (key : String) (value : Nat) (entries : List Entry) :
    (entries.map (overwrite key value)).map Entry.key = entries.map Entry.key := by
  induction entries with
  | nil => rfl
  | cons head tail ih =>
    simp [overwrite_preserves_entry_identity, ih]

private def returnValue (value : Json) : Json := .arr #[toJson "return", value]

private def fault : Json :=
  .arr #[toJson "raise", toJson "ValueError", toJson true, toJson false]

private def missing : Json :=
  .arr #[toJson "raise", toJson "KeyError", toJson false, toJson true]

private def answer (trace : List Json) (result : Json) (entries : List Entry) : Json :=
  .arr #[toJson trace, result, toJson
    (entries.map (fun e => Json.arr #[toJson e.key, toJson e.value]))]

private def probe (row : Json) : Except String Json := do
  let op ← row.getObjValAs? String "operation"
  let relation ← row.getObjValAs? String "relation"
  let failure ← row.getObjValAs? String "failure"
  if !["assign", "setdefault", "pop", "reinsert", "getitem", "get"].contains op then
    throw "unknown dictionary operation"
  if !["same", "equal", "collision", "absent"].contains relation then
    throw "unknown dictionary key relation"
  if !["none", "hash", "equality"].contains failure then
    throw "unknown dictionary hook outcome"
  let entries : List Entry := [⟨"first", 1⟩, ⟨"other", 2⟩]
  let query := if relation == "same" then "first" else "query"
  let hash := toJson ["hash", query]
  if failure == "hash" then return answer [hash] fault entries
  let compared := relation == "equal" || relation == "collision"
  let trace := if compared then [hash, toJson ["eq", "first", query]] else [hash]
  if compared && failure == "equality" then return answer trace fault entries
  let found := relation == "same" || relation == "equal"
  let nine := toJson (9 : Nat)
  let one := toJson (1 : Nat)
  let appended := entries ++ [⟨query, 9⟩]
  let otherOnly := entries.drop 1
  match op with
  | "assign" =>
    let next := if found then entries.map (overwrite "first" 9) else appended
    return answer trace (returnValue .null) next
  | "setdefault" =>
    return answer trace (returnValue (if found then one else nine))
      (if found then entries else appended)
  | "pop" =>
    return if found then answer trace (returnValue one) otherOnly else answer trace missing entries
  | "reinsert" =>
    return if found then answer (trace ++ [hash]) (returnValue one) (otherOnly ++ [⟨query, 9⟩])
      else answer trace missing entries
  | "getitem" =>
    return if found then answer trace (returnValue one) entries else answer trace missing entries
  | _ =>
    return answer trace (returnValue (if found then one else toJson "fallback")) entries

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM probe

private inductive MissingOperation where
  | subscript | get | pop | popDefault | setDefault | contains
  deriving DecidableEq

private def decodeMissingOperation (op : String) : Except String MissingOperation :=
  match op with
  | "getitem" => .ok .subscript
  | "get" => .ok .get
  | "pop" => .ok .pop
  | "pop-default" => .ok .popDefault
  | "setdefault" => .ok .setDefault
  | "contains" => .ok .contains
  | _ => .error "unknown dictionary missing operation"

private def consultMissing (op : MissingOperation) (present : Bool) : Bool :=
  !present && decide (op = .subscript)

private theorem consultMissing_iff (op : MissingOperation) (present : Bool) :
    consultMissing op present = true ↔ present = false ∧ op = .subscript := by
  cases present <;> cases op <;> decide

private def methodError (name : String) (original : Bool := false) : Json :=
  .arr #[toJson "error", toJson name, toJson original]

private def probeMissing (row : Json) : Except String Json := do
  let op ← decodeMissingOperation (← row.getObjValAs? String "operation")
  let hook ← row.getObjValAs? String "hook"
  let present ← row.getObjValAs? Bool "present"
  if !["absent", "bound", "raises", "inserts", "instance", "noncallable"].contains hook then
    throw "unknown dictionary missing hook"
  let oneEntry (value : Nat) : List Entry := [⟨"key", value⟩]
  let entries := if present then oneEntry 5 else []
  let answerValue (value : Json) (next : List Entry := entries) :=
    answer [] (returnValue value) next
  let five := toJson (5 : Nat)
  if consultMissing op present then
    let descriptor := toJson "descriptor"
    let called := [descriptor, toJson "missing-call"]
    return match hook with
    | "bound" => answer called (returnValue (toJson (42 : Nat))) entries
    | "raises" => answer called (methodError "RuntimeError" true) entries
    | "inserts" => answer called (returnValue (toJson (42 : Nat))) (oneEntry 81)
    | "noncallable" => answer [descriptor] (methodError "TypeError") entries
    | _ => answer [] (methodError "KeyError") entries
  return match op with
  | .subscript => answerValue five
  | .get => answerValue (if present then five else toJson "fallback")
  | .pop => if present then answerValue five [] else answer [] (methodError "KeyError") []
  | .popDefault => answerValue (if present then five else toJson "fallback") []
  | .setDefault => if present then answerValue five else answerValue (toJson (9 : Nat)) (oneEntry 9)
  | .contains => answerValue (toJson present)

def missingOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM probeMissing

private inductive KeyMutation where
  | none | clear | changeValue | replaceKey | deleteKey | deleteOther

private def decodeMutation (mutation : String) : Except String KeyMutation :=
  match mutation with
  | "none" => .ok .none
  | "clear" => .ok .clear
  | "keep-key-change-value" => .ok .changeValue
  | "replace-key" => .ok .replaceKey
  | "delete-key" => .ok .deleteKey
  | "delete-other" => .ok .deleteOther
  | _ => .error "unknown dictionary comparison mutation"

private def keepComparison : KeyMutation → Bool
  | .none | .changeValue | .deleteOther => true
  | .clear | .replaceKey | .deleteKey => false

private def resolveMatch (mutation : KeyMutation) (equal : Bool) : Option String :=
  if keepComparison mutation then
    if equal then some "resident" else none
  else
    match mutation with
    | .replaceKey => some "replacement"
    | _ => none

private theorem invalidated_comparison_discards_result
    (mutation : KeyMutation) (guard : keepComparison mutation = false) :
    resolveMatch mutation true = resolveMatch mutation false := by
  simp [resolveMatch, guard]

private def reentrantProbe (row : Json) : Except String Json := do
  let op ← row.getObjValAs? String "operation"
  let mutation ← decodeMutation (← row.getObjValAs? String "mutation")
  let outcome ← row.getObjValAs? String "outcome"
  if !["getitem", "get", "contains", "setdefault", "assign", "pop"].contains op then
    throw "unknown dictionary reentrant operation"
  if !["false", "true", "raises"].contains outcome then
    throw "unknown dictionary reentrant outcome"
  let hash (name : String) := toJson ["hash", name]
  let equality (left : String) := toJson ["eq", left, "query"]
  let ordinary : Entry := ⟨"ordinary", 22⟩
  let original : Entry := ⟨"resident", 11⟩
  let (callback, entries) :=
    match mutation with
    | .none => ([], [original, ordinary])
    | .clear => ([], [])
    | .changeValue => ([hash "resident"], [overwrite "resident" 33 original, ordinary])
    | .replaceKey => ([hash "replacement"], [⟨"replacement", 44⟩])
    | .deleteKey => ([hash "resident"], [ordinary])
    | .deleteOther => ([], [original])
  let trace := [hash "query", equality "resident"] ++ callback
  -- The mutation is already visible when the callback raises, but no outer
  -- write or comparison retry can occur after the exception.
  if outcome == "raises" then
    return answer trace (methodError "RuntimeError" true) entries
  let trace := trace ++ (match mutation with
    | .replaceKey => [equality "replacement"]
    | _ => [])
  let found := (resolveMatch mutation (outcome == "true")).bind fun name =>
    entries.find? fun entry => entry.key == name
  let fallback := toJson "fallback"
  let value := found.map (fun entry => toJson entry.value)
  let appended := entries ++ [⟨"query", 66⟩]
  let missingKey := methodError "KeyError"
  let (result, next) := match op with
    | "getitem" => ((value.map returnValue).getD missingKey, entries)
    | "get" => (returnValue (value.getD fallback), entries)
    | "contains" => (returnValue (toJson found.isSome), entries)
    | "setdefault" => (returnValue (value.getD (toJson (66 : Nat))),
        if found.isSome then entries else appended)
    | "assign" => (returnValue .null, match found with
        | some entry => entries.map (overwrite entry.key 66)
        | none => appended)
    | _ => ((value.map returnValue).getD missingKey, match found with
        | some entry => entries.filter (fun e => e.key != entry.key)
        | none => entries)
  return answer trace result next

def reentrantOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM reentrantProbe

end MoltPython.Spec.DictKeyIdentity
