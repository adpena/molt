import Lean.Data.Json

/-! Mapping-pattern admission and key materialization for the pinned CPython
source order, before recursive subpattern dispatch. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive KeyStage where
  | missing | duplicate | materialized (first second : Int)

private def fetchKeys (first second : String) (getter : String → Option Int) :
    List String × KeyStage :=
  let events := ["get:" ++ first]
  match getter first with
  | none => (events, .missing)
  | some a =>
    if first == second then (events, .duplicate)
    else
      let events := events ++ ["get:" ++ second]
      match getter second with
      | none => (events, .missing)
      | some b => (events, .materialized a b)

private theorem missing_first_stops_before_duplicate (first second : String)
    (getter : String → Option Int) (miss : getter first = none) :
    fetchKeys first second getter = (["get:" ++ first], .missing) := by
  simp [fetchKeys, miss]

private def mappingProbe (r : Lean.Json) : Except String Lean.Json := do
  let receiver ← r.getObjValAs? String "receiver"
  let first ← r.getObjValAs? String "first"
  let second ← r.getObjValAs? String "second"
  let small ← r.getObjValAs? Bool "small"
  let literal ← r.getObjValAs? Bool "literal"
  if !["plain", "proxy", "mapping", "dict-subclass", "unmarked"].contains receiver then
    throw "invalid mapping receiver"
  if !["a", "b", "x"].contains first || !["a", "b", "x"].contains second then
    throw "invalid pattern key"
  let reply (events : List String) (value : Lean.Json) : Lean.Json :=
    Lean.Json.arr #[Lean.toJson events, value]
  let miss := Lean.toJson ["miss"]
  if receiver == "unmarked" then return reply [] miss
  let length := if receiver == "mapping" then ["length"] else []
  if small then return reply length miss
  let synth := receiver == "mapping" || receiver == "dict-subclass"
  let getter (key : String) : Option Int :=
    if key == "a" then some (if receiver == "dict-subclass" then 7 else 1)
    else if key == "b" then some 2 else none
  let (getEvents, branch) := fetchKeys first second getter
  let events := length ++ ["key:first", "key:second"] ++
    (if synth then ["acquire:get"] ++ getEvents else [])
  return reply events (match branch with
    | .missing => miss
    | .duplicate => Lean.toJson ["error", "ValueError"]
    | .materialized a b =>
      if literal && a != 99 then miss
      else Lean.Json.arr #[Lean.toJson "match", Lean.toJson a, Lean.toJson b])

def mappingMatchOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM mappingProbe

end MoltPython.Spec
