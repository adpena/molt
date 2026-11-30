/-!
The Python integer floor-division contract, independent of compiler IR and
CPython's digit representation. Inputs are exact built-in integers.
Reference: https://docs.python.org/3.15/reference/expressions.html#binary-arithmetic-operations
-/
namespace MoltPython.Spec

inductive ArithmeticError where
  | zeroDivision
  deriving DecidableEq, Repr

abbrev intFloorQuotient (a b : Int) : Int := a.fdiv b
abbrev intFloorRemainder (a b : Int) : Int := a.fmod b

def intDivMod (a b : Int) : Except ArithmeticError (Int × Int) :=
  if b = 0 then .error .zeroDivision else .ok (intFloorQuotient a b, intFloorRemainder a b)

theorem intDivMod_zero (a : Int) :
    intDivMod a 0 = .error .zeroDivision := rfl

/-- The quotient and remainder are uniquely specified by reconstruction and
the interval for the divisor's sign. Reconstruction alone does not distinguish
Python's rounding from truncated or Euclidean division. -/
theorem intDivMod_ok_iff (a b q r : Int) :
    intDivMod a b = .ok (q, r) ↔
      r + b * q = a ∧ ((0 < b ∧ 0 ≤ r ∧ r < b) ∨ (b < 0 ∧ b < r ∧ r ≤ 0)) := by
  rcases Int.lt_trichotomy b 0 with hn | hz | hp
  · have hz : b ≠ 0 := by omega
    have notPos : ¬ 0 < b := by omega
    simpa [intDivMod, hz, hn, notPos] using
      (Int.fdiv_fmod_unique' (a := a) (r := r) (q := q) hn)
  · subst b
    simp [intDivMod]
  · have hz : b ≠ 0 := by omega
    have notNeg : ¬ b < 0 := by omega
    simpa [intDivMod, hz, hp, notNeg] using
      (Int.fdiv_fmod_unique (a := a) (r := r) (q := q) hp)

end MoltPython.Spec
