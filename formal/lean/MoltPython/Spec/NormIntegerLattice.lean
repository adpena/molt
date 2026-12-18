import Lean

set_option autoImplicit false

namespace MoltPython.Spec.NormIntegerLattice

theorem oddSquareModFour (r : Nat) : ((2*r+1)*(2*r+1)) % 4 = 1 := by
  have h : (2*r+1)*(2*r+1) = 4*(r*r+r)+1 := by
    simp [Nat.add_mul, Nat.mul_add, Nat.mul_assoc, Nat.mul_comm, Nat.mul_left_comm]
    omega
  rw [h]
  omega

/-- The square of a fractional dyadic midpoint has an odd numerator;
    therefore it cannot equal an integer squared norm after denominator clearing.
    This only eliminates exact midpoint ties, not near-midpoint error. -/
theorem noIntegerAtFractionalMidpoint (r numeratorScale total : Nat) :
    (2*r+1)*(2*r+1) ≠ 4*numeratorScale*total := by
  intro h
  have hh := oddSquareModFour r
  rw [h, Nat.mul_assoc] at hh
  omega

/-- On the rational grid, the squared rounding midpoint and the Newton
    crossing threshold are adjacent integer numerators. Exact divisibility and
    finite hardware rounding are separate obligations. -/
theorem noScaledIntegerStrictlyBetweenNewtonAndMidpoint (r adjusted : Nat) :
    ¬ (4 * (r * (r + 1)) < adjusted ∧ adjusted < (2*r+1)*(2*r+1)) := by
  have h : (2*r+1)*(2*r+1) = 4*(r*(r+1))+1 := by
    simp [Nat.add_mul, Nat.mul_add, Nat.mul_assoc, Nat.mul_comm, Nat.mul_left_comm]
    omega
  rw [h]
  omega

private theorem powersOfTwoDivideRightOfOdd (a b k : Nat) (odd : a % 2 = 1)
    (h : 2^k ∣ a*b) : 2^k ∣ b := by
  induction k generalizing b with
  | zero => simp
  | succ k ih =>
    have htwo : 2 ∣ a*b :=
      Nat.dvd_trans (by rw [Nat.pow_succ]; exact Nat.dvd_mul_left 2 (2^k)) h
    have hmod := Nat.mod_eq_zero_of_dvd htwo
    rw [Nat.mul_mod, odd, Nat.one_mul, Nat.mod_mod] at hmod
    have hb : b = 2 * (b/2) := by omega
    have hd : 2 * 2^k ∣ 2 * (a*(b/2)) := by
      rw [Nat.pow_succ] at h
      rw [hb] at h
      simpa [Nat.mul_comm, Nat.mul_assoc, Nat.mul_left_comm] using h
    have hor := ih (b/2) (Nat.dvd_of_mul_dvd_mul_left (by decide : 0 < 2) hd)
    rw [Nat.pow_succ, hb, Nat.mul_comm (2^k) 2]
    exact Nat.mul_dvd_mul_left 2 hor

/-- The exact Newton crossing threshold cannot coincide with an integer
    radicand for positive binary64 significands in the guarded binades. -/
theorem noIntegerAtNewtonThreshold (r k total : Nat)
    (positive : 0 < r) (small : r < 2^53) (wide : 54 ≤ k) :
    r*(r+1) ≠ 2^k*total := by
  intro eq
  have h : 2^k ∣ r*(r+1) := ⟨total,eq⟩
  have hp : 2^54 ≤ 2^k := Nat.pow_le_pow_right (by decide) wide
  have hs : r+1 < 2^k := by omega
  by_cases odd : r % 2 = 1
  · exact (Nat.not_dvd_of_pos_of_lt (by omega : 0 < r+1) hs)
      (powersOfTwoDivideRightOfOdd r (r+1) k odd h)
  · have odd' : (r+1) % 2 = 1 := by omega
    rw [Nat.mul_comm] at h
    exact (Nat.not_dvd_of_pos_of_lt positive (by omega : r < 2^k))
      (powersOfTwoDivideRightOfOdd (r+1) r k odd' h)

/-- On the guarded integer lattice, an integer radicand strictly below the
    squared upper midpoint is at least one unit of ULP squared below the exact
    Newton crossing threshold. This is a statement in integers after scaling. -/
theorem oneUnitBelowNewtonThreshold (r k total : Nat)
    (positive : 0 < r) (small : r < 2^53) (wide : 54 ≤ k)
    (below : 4*(2^k*total) < (2*r+1)*(2*r+1)) :
    2^k*total + 1 ≤ r*(r+1) := by
  have sep := noIntegerAtNewtonThreshold r k total positive small wide
  have gap := noScaledIntegerStrictlyBetweenNewtonAndMidpoint r (4*(2^k*total))
  omega

/-- Symmetric lower-side margin in a uniform-spacing binade. Here the lower
    neighbor's significand is r, and the chosen root's significand is r+1. -/
theorem oneUnitAboveLowerNewtonThreshold (r k total : Nat)
    (above : (2*r+1)*(2*r+1) < 4*(2^k*total)) :
    r*(r+1) + 1 ≤ 2^k*total := by
  have h : (2*r+1)*(2*r+1) = 4*(r*(r+1))+1 := by
    simp [Nat.add_mul, Nat.mul_add, Nat.mul_assoc, Nat.mul_comm, Nat.mul_left_comm]
    omega
  rw [h] at above
  omega

end MoltPython.Spec.NormIntegerLattice
