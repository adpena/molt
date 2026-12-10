import Lean.Data.Json

open Lean

namespace MoltPython.Spec.FloatFmod

/-! The operation starts after both operands have converted to binary64.
    Finite magnitudes use integer units of the smallest subnormal. -/
def fractionBase : Nat := 0x10000000000000
def signBit : Nat := 0x8000000000000000
def infMagnitude : Nat := 0x7ff0000000000000

def magnitude (w : Nat) : Nat := w % signBit
def signOffset (w : Nat) : Nat := if signBit ≤ w then signBit else 0

def magnitudeUnits (m : Nat) : Nat :=
  let exponent := m / fractionBase
  let fraction := m % fractionBase
  if exponent = 0 then fraction else (fractionBase + fraction) <<< (exponent - 1)

def encodeMagnitude (u : Nat) : Nat :=
  if u < fractionBase then u
  else
    let shift := u.log2 - 52
    (shift + 1) * fractionBase + ((u >>> shift) - fractionBase)

def finiteResidue (x y : Nat) : Nat := magnitudeUnits x % magnitudeUnits y

theorem finiteResidue_lt (x y : Nat) (positive : 0 < magnitudeUnits y) :
    finiteResidue x y < magnitudeUnits y := Nat.mod_lt _ positive

theorem finiteResidue_quotient (x y : Nat) :
    finiteResidue x y + magnitudeUnits y * (magnitudeUnits x / magnitudeUnits y) =
      magnitudeUnits x := Nat.mod_add_div _ _

inductive Outcome where
  | domain
  | nan
  | word (result : Nat)
  deriving DecidableEq

def evaluate (x y : Nat) : Outcome :=
  let a := magnitude x
  let b := magnitude y
  if infMagnitude < a || infMagnitude < b then .nan
  else if a = infMagnitude || b = 0 then .domain
  else if b = infMagnitude then .word x
  else .word (signOffset x + encodeMagnitude (finiteResidue a b))

theorem leftNaNDominates (x y : Nat) (h : infMagnitude < magnitude x) :
    evaluate x y = .nan := by simp [evaluate, h]

theorem rightNaNDominates (x y : Nat) (h : infMagnitude < magnitude y) :
    evaluate x y = .nan := by simp [evaluate, h]

theorem signedZero (x y : Nat) (hx : magnitude x < infMagnitude)
    (hy : 0 < magnitude y) (hy' : magnitude y < infMagnitude)
    (h : finiteResidue (magnitude x) (magnitude y) = 0) :
    evaluate x y = .word (signOffset x) := by
  have ha : ¬ infMagnitude < magnitude x := by omega
  have hb : ¬ infMagnitude < magnitude y := by omega
  have he : magnitude x ≠ infMagnitude := by omega
  have hz : magnitude y ≠ 0 := by omega
  have hf : magnitude y ≠ infMagnitude := by omega
  simp [evaluate, ha, hb, he, hz, hf, h, encodeMagnitude, fractionBase]

theorem finiteOverInfinity (x y : Nat)
    (h : magnitude x < infMagnitude) (hy : magnitude y = infMagnitude) :
    evaluate x y = .word x := by
  have hn : ¬ infMagnitude < magnitude x := by omega
  have he : magnitude x ≠ infMagnitude := by omega
  have hg : infMagnitude ≠ 0 := by decide
  simp [evaluate, hn, he, hy, hg]

/-- Exact examples distinguish truncation from floor and nearest-even division. -/
theorem truncationExamples :
    evaluate 0x8000000000000005 3 = .word 0x8000000000000002 ∧
    evaluate 5 3 = .word 2 := by decide

private def observe (row : Json) : Except String Json := do
  let x ← row.getObjValAs? Nat "x_bits"
  let y ← row.getObjValAs? Nat "y_bits"
  if x ≥ 2 * signBit || y ≥ 2 * signBit then throw "binary64 bits out of bounds"
  pure <| match evaluate x y with
    | .domain => Json.mkObj [("raise", toJson "ValueError")]
    | .nan => Json.mkObj [("nan", toJson true)]
    | .word w => Json.mkObj [("bits", toJson w)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.FloatFmod
