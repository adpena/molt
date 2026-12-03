import Lean.Data.Json

namespace MoltPython.Spec.TupleHashCustody

open Lean

/-- Keys name object identity; an alias is the same key, not an equal tuple. -/
inductive Key where
  | owner | distinct | wrapper
  deriving DecidableEq

abbrev Cache := Key → Option Nat

/-- A result is an observable symbolic hash lane, not the tuple hash formula. -/
def beginHash (minor : Nat) (cache : Cache) (key : Key) : Option Nat :=
  if minor < 14 then none else cache key

def finishHash (minor : Nat) (cache : Cache) (key : Key) (lane : Option Nat) : Cache :=
  match lane with
  | none => cache
  | some v => if minor < 14 then cache else fun query => if query = key then some v else cache query

theorem old_always_enters (m : Nat) (old : m < 14) (c : Cache) (k : Key) :
    beginHash m c k = none := by simp [beginHash, old]

theorem failure_keeps_reentrant_success (m : Nat) (c : Cache) (k : Key) :
    finishHash m c k none = c := rfl

theorem success_replaces_prior_result (m : Nat) (modern : ¬ m < 14) (c : Cache)
    (k : Key) (v : Nat) : beginHash m (finishHash m c k (some v)) k = some v := by
  simp [beginHash, finishHash, modern]

theorem publication_does_not_modify_other_identity (m : Nat) (c : Cache)
    (k q : Key) (ne : q ≠ k) (v : Nat) : finishHash m c k (some v) q = c q := by
  by_cases old : m < 14 <;> simp [finishHash, old, ne]

/-- A producer may replace the contents only when it has the sole ownership
needed for reuse. In that case the identity survives but the old lane does not. -/
def recycle (exclusive : Bool) (cache : Cache) (key : Key) : Key × Cache :=
  if exclusive then (key, fun query => if query = key then none else cache query)
  else (.distinct, cache)

theorem reuse_invalidates_lane (m : Nat) (c : Cache) (k : Key) :
    beginHash m (recycle true c k).2 (recycle true c k).1 = none := by
  simp [beginHash, recycle]

theorem reuse_preserves_other_lane (c : Cache) (k q : Key) (ne : q ≠ k) :
    (recycle true c k).2 q = c q := by simp [recycle, ne]

theorem held_result_keeps_its_lane (c : Cache) :
    (recycle false c .owner).1 ≠ Key.owner ∧
    (recycle false c .owner).2 .owner = c .owner := by
  simp [recycle]

private def hashRow (minor : Nat) (key : Key) (lane : Nat) (c : Cache) (calls : Nat) :
    Json × Cache × Nat :=
  let old := beginHash minor c key
  let n := if old.isSome then calls else calls + 1
  let next := if old.isSome then c else finishHash minor c key (some lane)
  (Json.arr #[toJson calls, toJson n, toJson (old.getD lane == lane)], next, n)

private def observeRecycle (minor : Nat) (exclusive : Bool) : Json :=
  let (first, c, n) := hashRow minor .owner 100 (fun _ => none) 0
  let (again, c, n) := hashRow minor .owner 100 c n
  let (key, c) := recycle exclusive c .owner
  let (second, c, n) := hashRow minor key 101 c n
  let (secondAgain, c, n) := hashRow minor key 101 c n
  let held := if exclusive then #[] else #[(hashRow minor .owner 100 c n).1]
  Json.arr (#[first, again, toJson (decide (key = Key.owner)), second, secondAgain] ++ held)

private inductive Script where
  | count | failFirst | outerSuccess | outerFail

private structure State where
  cache : Cache := fun _ => none
  calls : Nat := 0
  inner : Option Nat := none

/-- Finite probe driver: object graphs and reentry are explicit; hash lanes are
tagged by the hook invocation that supplied the element's value. -/
private def visit (minor : Nat) (script : Script) : Nat → Key → State → Option Nat × State
  | 0, _, s => (none, s)
  | fuel + 1, k, s =>
    match beginHash minor s.cache k with
    | some lane => (some lane, s)
    | none =>
      let (result, observed) :=
        match k with
        | .wrapper => visit minor script fuel .owner s
        | .owner | .distinct =>
          let lane := s.calls + 100
          let entered := { s with calls := s.calls + 1 }
          match s.calls, script with
          | 0, .failFirst => (none, entered)
          | 0, .outerSuccess =>
            let (child, after) := visit minor script fuel .owner entered
            (some lane, { after with inner := child })
          | 0, .outerFail =>
            let (child, after) := visit minor script fuel .owner entered
            (none, { after with inner := child })
          | _, _ => (some lane, entered)
      (result, { observed with cache := finishHash minor observed.cache k result })

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let name ← row.getObjValAs? String "case"
  if name == "enumerate_exclusive" || name == "zip_exclusive" then
    return observeRecycle minor true
  if name == "enumerate_held" || name == "zip_held" then
    return observeRecycle minor false
  let script : Script ← match name with
    | "count" => pure .count
    | "fail_first" => pure .failFirst
    | "outer_success" => pure .outerSuccess
    | "outer_fail" => pure .outerFail
    | _ => throw "unsupported tuple probe"
  let names : List (String × Key) :=
    [("first", .owner), ("alias", .owner), ("distinct", .distinct), ("nested", .wrapper),
     ("nested_again", .wrapper)]
  let mut state : State := {}
  let mut trail : List Json := []
  for (tag, key) in names do
    let (result, next) := visit minor script 4 key state
    if let some inner := next.inner then
      if state.inner.isNone then trail := trail ++ [Json.arr #[toJson "reentrant", toJson (inner == 101)]]
    let output := match result with
      | some lane => toJson lane
      | none => toJson true
    trail := trail ++ [Json.arr #[toJson tag, toJson state.calls, toJson next.calls, output]]
    state := next
  return toJson trail

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM observe

end MoltPython.Spec.TupleHashCustody
