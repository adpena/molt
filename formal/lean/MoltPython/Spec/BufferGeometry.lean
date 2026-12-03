import Lean.Data.Json
import MoltPython.Spec.SliceGeometry

/-! One-dimensional byte view geometry and snapshot-before-publication. -/
set_option autoImplicit false
namespace MoltPython.Spec.BufferGeometry
open Lean

open SliceGeometry

private def decode (row : Json) : Except String Slice := do
  let start ← row.getObjValAs? (Option Int) "start"
  let stop ← row.getObjValAs? (Option Int) "stop"
  let step := (← row.getObjValAs? (Option Int) "step").getD 1
  if step == 0 then throw "zero step is outside this probe"
  return ⟨start, stop, step⟩

private def gather (data : List Nat) (slots : List Nat) : List Nat :=
  slots.filterMap fun slot => data[slot]?

private def writeAll (before : List Nat) : List (Nat × Nat) → List Nat
  | [] => before
  | (slot, value) :: rest => writeAll (before.set slot value) rest

private theorem writeAll_preserves_extent (before : List Nat) (pairs : List (Nat × Nat)) :
    (writeAll before pairs).length = before.length := by
  induction pairs generalizing before with
  | nil => rfl
  | cons pair rest ih =>
    cases pair with
    | mk slot value =>
      change (writeAll (before.set slot value) rest).length = before.length
      rw [ih, List.length_set]

private def readMove (before : List Nat) (move : Nat × Nat) : Nat × Nat :=
  (move.1, before[move.2]?.getD 0)

private def streamWrites (before : List Nat) : List (Nat × Nat) → List Nat
  | [] => before
  | move :: rest => streamWrites (before.set move.1 (readMove before move).2) rest

/-- A streaming transfer agrees with a snapshot if every destination byte
    is distinct from every source byte in the modeled backing. -/
private theorem streamWrites_eq_snapshot (before : List Nat) (moves : List (Nat × Nat))
    (disjoint : ∀ dst ∈ moves, ∀ src ∈ moves, dst.1 ≠ src.2) :
    streamWrites before moves = writeAll before (moves.map (readMove before)) := by
  induction moves generalizing before with
  | nil => rfl
  | cons move rest ih =>
    let next := before.set move.1 (readMove before move).2
    have sub : ∀ dst ∈ rest, ∀ src ∈ rest, dst.1 ≠ src.2 := by
      intro dst hd src hs
      exact disjoint dst (by simp [hd]) src (by simp [hs])
    have agrees : rest.map (readMove next) = rest.map (readMove before) := by
      apply List.map_congr_left
      intro src hs
      have apart := disjoint move (by simp) src (by simp [hs])
      simp [readMove, next, List.getElem?_set_ne apart]
    change streamWrites next rest = writeAll next (rest.map (readMove before))
    rw [ih next sub, agrees]

private def sourceWrite (before slots snapshot : List Nat) : Bool × List Nat :=
  if slots.length == snapshot.length then
    (true, writeAll before (slots.zip snapshot))
  else (false, before)

private theorem wrong_length_preserves_buffer (before slots snapshot : List Nat)
    (guard : slots.length ≠ snapshot.length) :
    sourceWrite before slots snapshot = (false, before) := by
  simp [sourceWrite, guard]

private def indexOrder : List String := ["step", "start", "stop"]

private def indexCallbackEvents (order : List String) (site : String)
    (raises keepBacking : Bool) : List Json :=
  match order with
  | [] => []
  | name :: rest =>
    let current := toJson ["index", name]
    if name == site then
      [current, toJson ["released"], toJson ["grow", if keepBacking then "blocked" else "ok"]] ++
        (if raises then [] else indexCallbackEvents rest site raises keepBacking)
    else current :: indexCallbackEvents rest site raises keepBacking

private def indexReleaseProbe (row : Json) : Except String Json := do
  let route ← row.getObjValAs? String "route"
  let site ← row.getObjValAs? String "site"
  let action ← row.getObjValAs? String "action"
  if !["read", "write"].contains route || !indexOrder.contains site ||
      !["return", "raise"].contains action then
    throw "unknown index-release geometry scenario"
  -- Read slices already own derived backing; assignment has only admitted its
  -- destination and must recheck its liveness after evaluating the bounds.
  let readSlice := route == "read"
  let raises := action == "raise"
  let before : List Nat := [97, 98, 99, 100]
  let after := if readSlice then before else before ++ [101]
  let result :=
    if raises then Json.arr #[toJson "error", toJson "LookupError", toJson "sentinel", toJson true]
    else if readSlice then Json.arr #[toJson "read",
      toJson (gather before (positions before.length ⟨some 1, some 3, 1⟩))]
    else Json.arr #[toJson "error", toJson "ValueError",
      toJson "operation forbidden on released memoryview object", toJson false]
  return toJson (indexCallbackEvents indexOrder site raises readSlice ++ [result,
      .arr #[toJson "owner", toJson after], .arr #[toJson "post-grow", toJson (after ++ [102])]])

private def probe (row : Json) : Except String Json := do
  if (row.getObjValAs? String "probe").toOption == some "index-release" then
    return ← indexReleaseProbe row
  let size ← row.getObjValAs? Nat "size"
  if size > 24 then throw "source exceeds controlled byte-view scope"
  let base ← decode (← row.getObjVal? "base")
  let destination ← decode (← row.getObjVal? "destination")
  let source ← decode (← row.getObjVal? "source")
  let alias ← row.getObjValAs? Bool "alias"
  let bytes := List.range size
  let external := bytes.map (· + 32)
  let root := positions size base
  let dst := gather root (positions root.length destination)
  let srcRoot := if alias then root else List.range size
  let src := gather srcRoot (positions srcRoot.length source)
  let snapshot := gather (if alias then bytes else external) src
  let before := toJson [gather bytes dst, snapshot]
  let (wrote, after) := sourceWrite bytes dst snapshot
  let result : Json := if wrote then .arr #[toJson "ok"]
    else .arr #[toJson "error", toJson "ValueError"]
  return .arr #[before, result, toJson after, toJson (gather after dst),
    toJson (gather (if alias then after else external) src)]

def outputs (inputs : List Json) : Except String (List Json) := inputs.mapM probe
end MoltPython.Spec.BufferGeometry
