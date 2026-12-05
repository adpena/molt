import Lean.Data.Json

set_option autoImplicit false

namespace MoltPython.Spec.SetPop
open Lean

/-- An observation of the public unordered operation, not a reference
    prediction of which internal bucket the interpreter should pick. -/
inductive Outcome where
  | returned (chosen : Int)
  | raised (kind detail : String)

def accepts (before after : List Int) : Outcome → Bool
  | .returned chosen => decide (chosen ∈ before ∧ after = before.erase chosen)
  | .raised kind detail =>
      decide (before = [] ∧ after = [] ∧ kind = "KeyError" ∧ detail = "pop from an empty set")

theorem every_member_allowed (before : List Int) (chosen : Int) (h : chosen ∈ before) :
    accepts before (before.erase chosen) (.returned chosen) = true := by
  simp [accepts, h]

theorem returns_removed_member (before after : List Int) (chosen : Int)
    (unique : before.Nodup) (h : accepts before after (.returned chosen) = true) :
    chosen ∈ before ∧ chosen ∉ after ∧ after.length + 1 = before.length ∧
      (∀ x : Int, x ∈ after ↔ x ≠ chosen ∧ x ∈ before) := by
  simp only [accepts, decide_eq_true_eq] at h
  obtain ⟨member, rfl⟩ := h
  have size := List.length_erase_of_mem member
  have nonempty : before.length > 0 := by cases before <;> simp_all
  exact ⟨member, unique.not_mem_erase, by omega, fun _ => unique.mem_erase_iff⟩

theorem empty_error_is_exact (before after : List Int) (kind detail : String) :
    accepts before after (.raised kind detail) = true ↔
      before = [] ∧ after = [] ∧ kind = "KeyError" ∧ detail = "pop from an empty set" := by
  simp [accepts]

private def probe (row : Json) : Except String Json := do
  let before ← row.getObjValAs? (List Int) "before"
  let after ← row.getObjValAs? (List Int) "after"
  if before.length > 256 || after.length > 256 then
    throw "set pop observation exceeds the 256-value wire limit"
  -- The JSON denotes an unordered set by a strictly ascending value vector.
  if ¬ before.Pairwise (· < ·) || ¬ after.Pairwise (· < ·) then
    throw "set pop observation requires sorted distinct value vectors"
  let status ← row.getObjValAs? String "status"
  let outcome ← if status = "returned" then
    .ok (.returned (← row.getObjValAs? Int "chosen"))
  else if status = "raised" then
    .ok (.raised (← row.getObjValAs? String "kind") (← row.getObjValAs? String "detail"))
  else throw "expected returned or raised set pop status"
  return toJson (accepts before after outcome)

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end MoltPython.Spec.SetPop
