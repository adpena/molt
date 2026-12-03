import Lean.Data.Json

namespace MoltPython.Spec.DictFromKeys
open Lean

inductive Source where
  | exactDict | exactSet | exactFrozenSet | iterable
  deriving DecidableEq

inductive Target where
  | exact (initialSize : Nat) | subtype
  deriving DecidableEq

inductive Path where
  | cachedHash | ordinaryHash | overrideStore
  deriving DecidableEq

/-- A cached source hash never replaces the normal store on a subtype. The
decision is based on the constructed target object, not on the requested class. -/
def route (minor : Nat) (source : Source) (target : Target) : Path :=
  match target with
  | .subtype => .overrideStore
  | .exact count =>
    if source ≠ .iterable ∧ (count = 0 ∨ 13 ≤ minor) then .cachedHash
    else .ordinaryHash

theorem subtype_requires_its_store (m : Nat) (s : Source) :
    route m s .subtype = .overrideStore := rfl

theorem no_hash_provenance_from_generic_iterator (m n : Nat) :
    route m .iterable (.exact n) = .ordinaryHash := by simp [route]

theorem nonempty_exact_result_admits_hash_only_from_313 (m n : Nat)
    (existing : n ≠ 0) (s : Source) (known : s ≠ .iterable) :
    route m s (.exact n) = .cachedHash ↔ 13 ≤ m := by
  simp [route, existing, known]

private def upsert : List (String × Nat) → String → Nat → List (String × Nat)
  | [], key, value => [(key, value)]
  | (old, saved) :: tail, key, value =>
    if old = key then (old, value) :: tail
    else (old, saved) :: upsert tail key value

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let sourceName ← row.getObjValAs? String "source"
  let source : Source ← match sourceName with
    | "dict" => pure .exactDict | "set" => pure .exactSet
    | "frozenset" => pure .exactFrozenSet | "iterable" => pure .iterable
    | _ => throw "unsupported source"
  let kind ← row.getObjValAs? String "case"
  let count ← row.getObjValAs? Nat "initial_size"
  if source ≠ .iterable then
    if kind == "cached" && count == 0 then
      let trace := if route minor source (.exact count) = .cachedHash then [] else ["hash"]
      return Json.arr #[toJson "fromkeys-cached", toJson trace, toJson ([7] : List Nat), toJson true]
    if kind == "existing" && (count == 1 || count == 8) then
      let trace := if route minor source (.exact count) = .cachedHash then [] else ["hash"]
      return Json.arr #[toJson "fromkeys-existing", toJson sourceName, toJson count,
        toJson trace, toJson true, toJson (List.range count ++ [9]), toJson true]
  else if count == 0 && (kind == "generic" || kind == "subtype") then
    let keys := ["first", "second", "first"]
    let target := if kind == "subtype" then Target.subtype else Target.exact 0
    let override := route minor source target = .overrideStore
    let stored := if override then 10 else 9
    let pairs := keys.foldl (fun acc key => upsert acc key stored) []
    if override then
      let trace := #[toJson "iter"] ++ (keys.map (fun key =>
        Json.arr #[toJson "set", toJson key, toJson (9 : Nat)])).toArray
      let items := pairs.map (fun p => Json.arr #[toJson p.1, toJson p.2])
      return Json.arr #[toJson "fromkeys-subtype", toJson items, Json.arr trace, toJson true]
    return Json.arr #[toJson "fromkeys-generic",
      Json.mkObj (pairs.map (fun p => (p.1, toJson p.2))), toJson ["iter"]]
  throw "unsupported fromkeys scenario"

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.DictFromKeys
