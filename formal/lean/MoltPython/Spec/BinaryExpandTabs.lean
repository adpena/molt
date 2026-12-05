import Lean.Data.Json

set_option autoImplicit false

namespace MoltPython.Spec.BinaryExpandTabs
open Lean

def padWidth (size column : Nat) : Nat :=
  if size = 0 then 0 else size - column % size

theorem positive_pad_within_tab_size (size column : Nat) (h : 0 < size) :
    0 < padWidth size column ∧ padWidth size column ≤ size := by
  have bound := Nat.mod_lt column h
  simp [padWidth, Nat.ne_of_gt h]
  omega

theorem pad_reaches_next_tab_stop (size column : Nat) (h : 0 < size) :
    (column + padWidth size column) % size = 0 := by
  have bound := Nat.mod_lt column h
  have block : column % size + (size - column % size) = size := by omega
  have reduced : (size - column % size) % size =
      if column % size = 0 then 0 else size - column % size := by
    split
    · rename_i aligned
      simp [aligned]
    · rename_i unaligned
      exact Nat.mod_eq_of_lt (by omega)
  rw [padWidth, ite_eq_right (Nat.ne_of_gt h), Nat.add_mod, reduced]
  split
  · rename_i aligned
    simp [aligned]
  · rw [block, Nat.mod_self]

/-- Non-tab bytes are copied, and only LF and CR reset the column. -/
def expand (size column : Nat) (data : List Nat) : List Nat :=
  match data with
  | [] => []
  | byte :: tail =>
    if byte = 9 then
      let width := padWidth size column
      List.replicate width 32 ++ expand size (column + width) tail
    else
      byte :: expand size (if byte = 10 ∨ byte = 13 then 0 else column + 1) tail

theorem zero_deletes_only_tabs (column : Nat) (data : List Nat) :
    expand 0 column data = data.filter (· != 9) := by
  induction data generalizing column with
  | nil => rfl
  | cons byte tail ih =>
    by_cases isTab : byte = 9
    · simp [expand, padWidth, isTab, ih]
    · simp [expand, isTab, ih]

theorem reset_ignores_incoming_column (size column reset : Nat) (tail : List Nat)
    (h : reset = 10 ∨ reset = 13) :
    expand size column (reset :: tail) = reset :: expand size 0 tail := by
  have notTab : reset ≠ 9 := by omega
  simp [expand, notTab, h]

private def probe (row : Json) : Except String Json := do
  let kind ← row.getObjValAs? String "kind"
  if kind != "bytes" && kind != "bytearray" then
    throw "binary expandtabs requires an exact bytes or bytearray receiver"
  let data ← row.getObjValAs? (List Nat) "data"
  let tabsize ← row.getObjValAs? Int "tabsize"
  if data.length > 64 || data.any (· > 255) || tabsize < -64 || tabsize > 64 then
    throw "binary expandtabs input outside bounded wire domain"
  return Json.mkObj [("kind", toJson kind), ("data", toJson (expand tabsize.toNat 0 data))]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end MoltPython.Spec.BinaryExpandTabs
