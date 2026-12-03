import Lean.Data.Json
import MoltPython.Spec.IteratorStateAdmission

namespace MoltPython.Spec.ForwardSequence

open Lean

/-- None denotes a retired source, not merely an out-of-range position. -/
abbrev Cursor := Option Nat

private def restore (cursor : Cursor) (state : Except String Int) : Cursor × Json :=
  match state with
  | .error kind => (cursor, toJson kind)
  | .ok n => (cursor.map fun _ => n.toNat, Json.null)

private theorem retired_stays_retired (index : Int) :
    restore none (.ok index) = (none, Json.null) := rfl

private def encode (cursor : Cursor) : Json :=
  match cursor with
  | none => toJson "retired"
  | some index => toJson index

private def advance (limit length : Nat) (cursor : Cursor) : Cursor × Json × List Json :=
  match cursor with
  | none => (none, toJson "end", [])
  | some index =>
    if index == limit then (cursor, toJson "OverflowError", [])
    else
      let calls := [.arr #[toJson "get", toJson index]]
      if index < length then (some (index+1), toJson index, calls)
      else (none, toJson "end", calls)

private theorem limit_refuses_item_slot (limit length : Nat) :
    advance limit length (some limit) = (some limit, toJson "OverflowError", []) := by
  simp [advance]

private def hint (cursor : Cursor) (length : Option Nat) (useDefault : Bool) :
    Json × List Json :=
  match cursor, length with
  | none, _ => (toJson (0 : Nat), [])
  | some _, none => (if useDefault then toJson (19 : Nat) else toJson "NotImplemented", [])
  | some index, some size => (toJson (size-index), [.arr #[toJson "len"]])

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let width ← row.getObjValAs? Nat "width"
  let sized ← row.getObjValAs? Bool "sized"
  let phase ← row.getObjValAs? String "phase"
  let state ← row.getObjValAs? String "state"
  let operand ← row.getObjValAs? Int "operand"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let before : Cursor ← match phase with
    | "new" => pure (some 0)
    | "after-pull" => pure (some 1)
    | "retired" => pure none
    | _ => throw "unknown forward sequence state phase"
  let state ← IteratorStateAdmission.signed width state operand
  let (after, status) := restore before state
  let size := if sized then some 3 else none
  let (direct, firstTrace) := hint after size false
  let (overall, secondTrace) := hint after size true
  let (final, item, itemTrace) := advance (2^(width-1)-1) 3 after
  return .arr #[encode before, status, encode after, direct, overall, item, encode final,
    toJson (firstTrace ++ secondTrace ++ itemTrace),
    if minor == 12 then Json.null else toJson "($self, /)",
    if minor == 12 then Json.null else toJson "($self, object, /)"]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.ForwardSequence
