import Lean.Data.Json

/-! Ordered exact dictionaries with pure controlled key probes. -/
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

end MoltPython.Spec.DictKeyIdentity
