import MoltPython.Spec.FloatFmod

/-! Word-level binary64 truncation into fractional and integral parts.
    Reuse the smallest-subnormal units and magnitude encoder of the
    exact remainder model. The boundary starts after float conversion. -/
namespace MoltPython.Spec.ModfBits
open Lean FloatFmod

def oneUnits : Nat := 2^1074

def scaledParts (units : Nat) : Nat × Nat :=
  (units % oneUnits, oneUnits * (units / oneUnits))

theorem scaled_parts_reconstruct (units : Nat) :
    (scaledParts units).1 + (scaledParts units).2 = units :=
  Nat.mod_add_div _ _

set_option exponentiation.threshold 1074 in
theorem scaled_fraction_below_one (units : Nat) :
    (scaledParts units).1 < oneUnits := by
  apply Nat.mod_lt
  unfold oneUnits
  exact Nat.two_pow_pos _

def split (word : Nat) : Nat × Nat :=
  let m := magnitude word
  let s := signOffset word
  if infMagnitude < m then (word, word)
  else if m = infMagnitude then (s, word)
  else
    let (f, i) := scaledParts (magnitudeUnits m)
    (s + encodeMagnitude f, s + encodeMagnitude i)

theorem nan_complete_word_copies (w : Nat) (h : infMagnitude < magnitude w) :
    split w = (w, w) := by simp [split, h]

theorem infinity_signed_zero (w : Nat) (h : magnitude w = infMagnitude) :
    split w = (signOffset w, w) := by simp [split, h]

theorem integral_has_signed_fractional_zero (w : Nat) (h : magnitude w < infMagnitude)
    (q : (scaledParts (magnitudeUnits (magnitude w))).1 = 0) :
    (split w).1 = signOffset w := by
  have hn : ¬ infMagnitude < magnitude w := by omega
  have he : magnitude w ≠ infMagnitude := by omega
  simp [split, hn, he, q, encodeMagnitude, fractionBase]

theorem subunit_has_signed_integral_zero (w : Nat) (h : magnitude w < infMagnitude)
    (q : magnitudeUnits (magnitude w) < oneUnits) :
    (split w).2 = signOffset w := by
  have hn : ¬ infMagnitude < magnitude w := by omega
  have he : magnitude w ≠ infMagnitude := by omega
  simp [split, hn, he, scaledParts, Nat.div_eq_of_lt q, encodeMagnitude, fractionBase]

private def observe (row : Json) : Except String Json := do
  let word ← row.getObjValAs? Nat "x_bits"
  if word ≥ 2 * signBit then throw "expected a binary64 word"
  let (fractional, integral) := split word
  return Json.mkObj [("fractional_bits", toJson fractional), ("integral_bits", toJson integral)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.ModfBits
