import Lean.Data.Json

set_option autoImplicit false

namespace MoltPython.Spec.IntBitMeasures
open Lean

/-- The only shared traversal strips one low bit from the magnitude per step. -/
def measures (n : Nat) : Nat × Nat :=
  if h : n = 0 then (0, 0)
  else
    let previous := measures (n / 2)
    (previous.1 + 1, previous.2 + n % 2)
termination_by n
decreasing_by omega

theorem zero : measures 0 = (0, 0) := by rw [measures]; rfl

theorem step (n : Nat) (h : n ≠ 0) :
    measures n = ((measures (n / 2)).1 + 1, (measures (n / 2)).2 + n % 2) := by
  rw [measures, dite_eq_right h]

theorem count_le_length (n : Nat) : (measures n).2 ≤ (measures n).1 := by
  by_cases h : n = 0
  · subst n
    rw [zero]; decide
  · rw [step n h]
    have previous := count_le_length (n / 2)
    have low : n % 2 ≤ 1 := by omega
    change (measures (n / 2)).2 + n % 2 ≤ (measures (n / 2)).1 + 1
    omega
termination_by n
decreasing_by omega

/-- Length is the smallest bit width that can represent the magnitude. -/
theorem magnitude_fits (n : Nat) : n < 2 ^ (measures n).1 := by
  by_cases h : n = 0
  · subst n
    rw [zero]; decide
  · have smaller := magnitude_fits (n / 2)
    rw [step n h]
    change n < 2 ^ ((measures (n / 2)).1 + 1)
    rw [Nat.pow_succ]
    omega
termination_by n
decreasing_by omega

theorem shorter_width_cannot_fit (n : Nat) (h : 0 < n) :
    2 ^ ((measures n).1 - 1) ≤ n := by
  rw [step n (by omega)]
  change 2 ^ ((measures (n / 2)).1 + 1 - 1) ≤ n
  simp only [Nat.add_sub_cancel]
  by_cases hq : n / 2 = 0
  · rw [hq, zero]; change 1 ≤ n; exact h
  · have previous := shorter_width_cannot_fit (n / 2) (by omega)
    have width : 0 < (measures (n / 2)).1 := by
      rw [step (n / 2) hq]; omega
    have e : (measures (n / 2)).1 = (measures (n / 2)).1 - 1 + 1 := by omega
    conv => lhs; rw [e, Nat.pow_succ]
    omega
termination_by n
decreasing_by omega

def signedMeasures (n : Int) : Nat × Nat := measures n.natAbs

theorem magnitude_sign (n : Int) : signedMeasures (-n) = signedMeasures n := by
  simp [signedMeasures]

private def probe (row : Json) : Except String Json := do
  let value ← row.getObjValAs? Int "value"
  -- Bound protocol work, not the domain of the reference arithmetic.
  if value.natAbs ≥ 2^256 then
    throw "integer bit-measure observation exceeds the 256-bit wire limit"
  let (length, count) := signedMeasures value
  return .arr #[toJson length, toJson count]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end MoltPython.Spec.IntBitMeasures
