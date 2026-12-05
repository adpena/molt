import Lean.Data.Json
import MoltPython.Spec.IntBitMeasures

set_option autoImplicit false

namespace MoltPython.Spec.FloatFrexp
open Lean

private abbrev hidden : Nat := 2^52
private abbrev mantissaExponent : Nat := 1022 * hidden

private def exponentField (bits : Nat) : Nat := bits / hidden % 2048

private def normalize (fraction : Nat) : Nat × Nat :=
  let width := (IntBitMeasures.measures fraction).1
  let shift := 53 - width
  (fraction * 2^shift, shift)

/-- Keep the sign, replace the exponent field, and normalize subnormals
    using the integer-width rule shared with the exact int model. -/
def decompose (bits : Nat) : Nat × Int :=
  let exponent := exponentField bits
  let fraction := bits % hidden
  let sign := (bits / 2^63) * 2^63
  if exponent = 2047 || (exponent = 0 && fraction = 0) then (bits, 0)
  else if exponent = 0 then
    let (significand, shift) := normalize fraction
    (sign + mantissaExponent + (significand - hidden), -1021 - (↑shift : Int))
  else
    (sign + mantissaExponent + fraction, (↑exponent : Int) - 1022)

private theorem binary_width_positive (n : Nat) (hn : n > 0) :
    (IntBitMeasures.measures n).1 > 0 := by
  rw [IntBitMeasures.step n (by omega)]
  omega

/-- Nonzero subnormal significands normalize to exactly 53 bits. -/
private theorem subnormal_significand_bounds (n : Nat) (hn : 0 < n) (hu : n < hidden) :
    hidden ≤ (normalize n).1 ∧ (normalize n).1 < 2^53 := by
  let width := (IntBitMeasures.measures n).1
  let shift := 53 - width
  have hw0 : width > 0 := binary_width_positive n hn
  have hlow : 2^(width-1) ≤ n := IntBitMeasures.shorter_width_cannot_fit n hn
  have hhigh : n < 2^width := IntBitMeasures.magnitude_fits n
  have hw : width ≤ 52 := by
    by_cases h : width ≤ 52
    · exact h
    · have hpower : 2^52 ≤ 2^(width-1) := Nat.pow_le_pow_right (by decide) (by omega)
      change n < 2^52 at hu
      omega
  have eLow : width-1+shift = 52 := by dsimp [shift]; omega
  have eHigh : width+shift = 53 := by dsimp [shift]; omega
  change 2^52 ≤ n * 2^shift ∧ n * 2^shift < 2^53
  constructor
  · rw [← eLow, Nat.pow_add]
    exact Nat.mul_le_mul_right _ hlow
  · rw [← eHigh, Nat.pow_add]
    exact Nat.mul_lt_mul_of_pos_right hhigh (Nat.pow_pos (by decide))

private theorem special_passthrough (bits : Nat)
    (h : exponentField bits = 2047 ∨ (exponentField bits = 0 ∧ bits % hidden = 0)) :
    decompose bits = (bits, 0) := by
  rcases h with h | ⟨h1,h2⟩
  · simp [decompose, h]
  · simp [decompose, h1, h2]

private def probe (row : Json) : Except String Json := do
  let bits ← row.getObjValAs? Nat "bits"
  if bits ≥ 2^64 then throw "expected a binary64 bit pattern"
  let fraction := bits % hidden
  if exponentField bits = 2047 && fraction > 0 && fraction < 2^51 then
    throw "signaling NaN is outside the bit-observation policy"
  let (mantissa, exponent) := decompose bits
  return .arr #[toJson mantissa, toJson exponent]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end MoltPython.Spec.FloatFrexp
