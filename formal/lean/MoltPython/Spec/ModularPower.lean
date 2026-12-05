import Lean.Data.Json
import MoltPython.Spec.IntDivMod

set_option autoImplicit false

namespace MoltPython.Spec.ModularPower
open Lean

private inductive Fault where
  | zeroModulus
  | notInvertible
  deriving DecidableEq

/-- Euclid over nonnegative remainders, keeping only the coefficient of
    the original base. Termination follows from the decreasing remainder. -/
private def inverseLoop (a b : Nat) (x y : Int) : Nat × Int :=
  if _h : b = 0 then (a, x)
  else inverseLoop b (a % b) y (x - (↑(a / b) : Int) * y)
termination_by b
decreasing_by exact Nat.mod_lt a (Nat.pos_of_ne_zero _h)

/-- The chained Euclidean remainder computation classifies invertibility
    independently of the coefficient arithmetic. -/
private theorem inverseLoop_gcd (a b : Nat) (x y : Int) :
    (inverseLoop a b x y).1 = Nat.gcd a b := by
  by_cases hb : b = 0
  · subst b
    rw [inverseLoop]
    simp
  · rw [inverseLoop, dite_eq_right hb]
    rw [inverseLoop_gcd b (a % b) y (x - (↑(a / b) : Int) * y)]
    rw [Nat.gcd_comm b (a % b), ← Nat.gcd_rec b a, Nat.gcd_comm b a]
termination_by b
decreasing_by exact Nat.mod_lt a (Nat.pos_of_ne_zero hb)

/-- Each Euclidean remainder keeps a linear combination of the original
    modulus and base; the returned base coefficient witnesses the gcd. -/
private theorem inverseLoop_coeff (a b : Nat) (x y m z u v : Int)
    (ha : (↑a : Int) = m*u + x*z) (hb : (↑b : Int) = m*v + y*z) :
    ∃ k : Int, (↑(inverseLoop a b x y).1 : Int) =
      m*k + (inverseLoop a b x y).2*z := by
  by_cases hz : b = 0
  · subst b
    rw [inverseLoop]
    simpa using Exists.intro u ha
  · rw [inverseLoop, dite_eq_right hz]
    have hr : (↑(a % b) : Int) = (↑a : Int) - (↑(a / b) : Int) * (↑b : Int) := by
      have h := congrArg (fun n : Nat => (↑n : Int)) (Nat.mod_add_div a b)
      simp only [Int.natCast_add, Int.natCast_mul] at h
      rw [Int.mul_comm (↑(a / b) : Int) (↑b : Int)]
      omega
    have hnext : (↑(a % b) : Int) =
        m*(u-(↑(a/b) : Int)*v) + (x-(↑(a/b) : Int)*y)*z := by
      rw [hr, ha, hb]
      simp only [Int.mul_sub, Int.add_mul, Int.mul_assoc, Int.mul_left_comm, Int.mul_comm] <;> omega
    exact inverseLoop_coeff b (a % b) y (x - (↑(a / b) : Int) * y) m z
      v (u - (↑(a / b) : Int) * v) hb hnext
termination_by b
decreasing_by exact Nat.mod_lt a (Nat.pos_of_ne_zero hz)

/-- For the initial values used by `power`, the computed coefficient
    satisfies the Bezout identity, including when the base is zero. -/
private theorem inverseLoop_initial_bezout (m b : Nat) :
    ∃ k : Int, (↑(Nat.gcd m b) : Int) =
      (↑m : Int)*k + (inverseLoop m b 0 1).2*(↑b : Int) := by
  have h := inverseLoop_coeff m b 0 1 (↑m) (↑b) 1 0 (by simp) (by simp)
  rwa [inverseLoop_gcd] at h

/-- The exponent is a natural, not an ABI-width integer or a fuel estimate. -/
private def powerLoop (exp : Nat) (base acc m : Int) : Int :=
  if _h : exp = 0 then acc
  else
    let next := if exp % 2 = 0 then acc else intFloorRemainder (acc * base) m
    powerLoop (exp / 2) (intFloorRemainder (base * base) m) next m
termination_by exp
decreasing_by omega

/-- Reducing a factor before multiplication preserves its residue. -/
private theorem mul_emod_left_reduced (a b m : Int) :
    (a % m * b) % m = (a * b) % m := by
  calc
    _ = ((a % m) % m * (b % m)) % m := Int.mul_emod (a % m) b m
    _ = ((a % m) * (b % m)) % m := by rw [Int.emod_emod]
    _ = _ := (Int.mul_emod a b m).symm

private theorem pow_emod_reduced (a m : Int) (n : Nat) :
    ((a % m)^n) % m = (a^n) % m := by
  induction n with
  | zero => simp
  | succ n ih =>
    rw [Int.pow_succ, Int.pow_succ, Int.mul_emod ((a % m)^n) (a % m) m, ih,
      Int.emod_emod]
    exact (Int.mul_emod (a^n) a m).symm

/-- Repeated squaring and odd-bit accumulation preserve the residue of
    the entire unprocessed power, for arbitrary starting accumulators. -/
private theorem powerLoop_congruent (exp : Nat) (base acc m : Int) (hm : 0 ≤ m) :
    powerLoop exp base acc m % m = (acc * base^exp) % m := by
  by_cases h : exp = 0
  · subst exp
    rw [powerLoop]
    simp
  · rw [powerLoop, dite_eq_right h, powerLoop_congruent (exp/2) _ _ m hm]
    have hpow :
        ((intFloorRemainder (base * base) m) ^ (exp / 2)) % m =
          (base ^ (2 * (exp / 2))) % m := by
      rw [show intFloorRemainder (base * base) m = (base * base) % m from Int.fmod_eq_emod_of_nonneg _ hm, pow_emod_reduced, Int.pow_mul]
      rw [Int.pow_succ base 1, Int.pow_one]
    split
    · rename_i hEven
      rw [Int.mul_emod acc _ m, hpow]
      rw [← Int.mul_emod]
      have heq : exp = 2*(exp/2) := by omega
      conv => rhs; rw [heq]
    · rename_i hOdd
      rw [show intFloorRemainder (acc * base) m = (acc * base) % m from Int.fmod_eq_emod_of_nonneg _ hm,
        Int.mul_emod ((acc * base) % m) _ m, hpow]
      rw [← Int.mul_emod, mul_emod_left_reduced, Int.mul_assoc]
      have heq : exp = 1 + 2*(exp/2) := by omega
      conv => rhs; rw [heq, Int.pow_add, Int.pow_one]
termination_by exp
decreasing_by omega

/-- Starting from a canonical residue, every accumulator remains reduced. -/
private theorem powerLoop_reduced (exp : Nat) (base acc m : Int)
    (hm : 0 ≤ m) (ha : acc % m = acc) :
    powerLoop exp base acc m % m = powerLoop exp base acc m := by
  by_cases h : exp = 0
  · subst exp
    rw [powerLoop]
    simpa using ha
  · rw [powerLoop, dite_eq_right h]
    apply powerLoop_reduced (exp / 2) _ _ m hm
    split
    · exact ha
    · have hr : intFloorRemainder (acc * base) m = (acc * base) % m :=
        Int.fmod_eq_emod_of_nonneg _ hm
      rw [hr, Int.emod_emod]
termination_by exp
decreasing_by omega

/-- The actual identity-initialized loop returns the canonical residue of
    the mathematical power, not merely an arbitrary congruent integer. -/
private theorem powerLoop_exact (exp : Nat) (base m : Int) (hm : 0 ≤ m) :
    powerLoop exp base (intFloorRemainder 1 m) m = (base ^ exp) % m := by
  have hr : intFloorRemainder 1 m = 1 % m := Int.fmod_eq_emod_of_nonneg _ hm
  have ha : intFloorRemainder 1 m % m = intFloorRemainder 1 m := by
    rw [hr, Int.emod_emod]
  have h := powerLoop_congruent exp base (intFloorRemainder 1 m) m hm
  rw [hr]; rwa [powerLoop_reduced exp base _ m hm ha, hr, mul_emod_left_reduced, Int.one_mul] at h

private def power (base exponent modulus : Int) : Except Fault Int := do
  if modulus = 0 then throw .zeroModulus
  if modulus.natAbs = 1 then return 0
  let m := (Int.ofNat modulus.natAbs)
  let base := intFloorRemainder base m
  let base ← if exponent < 0 then
      let (g, coefficient) := inverseLoop modulus.natAbs base.toNat 0 1
      if g = 1 then .ok (intFloorRemainder coefficient m) else .error .notInvertible
    else .ok base
  let r := powerLoop exponent.natAbs base (intFloorRemainder 1 m) m
  return intFloorRemainder r modulus

/-- For a nonnegative exponent and nonunit signed modulus, the public
    model computes the mathematical power residue and projects its sign. -/
private theorem nonnegative_exponent_exact (b e m : Int) (hm : 1 < m.natAbs) (he : 0 ≤ e) :
    power b e m = .ok (intFloorRemainder (b^e.natAbs % (↑m.natAbs : Int)) m) := by
  have hm0 : m ≠ 0 := by intro h; subst m; simp at hm
  have hm1 : m.natAbs ≠ 1 := by omega
  have hp : (0 : Int) ≤ (↑m.natAbs : Int) := Int.natCast_nonneg _
  have hn : ¬ e < 0 := by omega
  simp only [power, hm0, hm1, hn, ite_false]
  change Except.ok (intFloorRemainder
    (powerLoop e.natAbs (intFloorRemainder b (↑m.natAbs : Int))
      (intFloorRemainder 1 (↑m.natAbs : Int)) (↑m.natAbs : Int)) m) = _
  rw [powerLoop_exact _ _ _ hp,
    show intFloorRemainder b (↑m.natAbs : Int) = b % (↑m.natAbs : Int)
      from Int.fmod_eq_emod_of_nonneg _ hp, pow_emod_reduced]

/-- For a negative exponent with a coprime reduced base, the actual model
    raises the normalized inverse coefficient to the absolute exponent.
    The inverse relation for this same coefficient is proved separately. -/
private theorem negative_exponent_exact (b e m : Int) (hm : 1 < m.natAbs) (he : e < 0)
    (hg : Nat.gcd m.natAbs (intFloorRemainder b (↑m.natAbs : Int)).toNat = 1) :
    let p : Int := ↑m.natAbs
    let c := (inverseLoop m.natAbs (intFloorRemainder b p).toNat 0 1).2
    power b e m = .ok (intFloorRemainder (c^e.natAbs % p) m) := by
  have hm0 : m ≠ 0 := by intro h; subst m; simp at hm
  have hm1 : m.natAbs ≠ 1 := by omega
  have hp : (0 : Int) ≤ (↑m.natAbs : Int) := Int.natCast_nonneg _
  dsimp
  have hg₀ : Nat.gcd m.natAbs (intFloorRemainder b (Int.ofNat m.natAbs)).toNat = 1 := hg
  simp only [power, hm0, hm1, he, ite_false, ite_true, inverseLoop_gcd, hg₀]
  change Except.ok (intFloorRemainder
    (powerLoop e.natAbs (intFloorRemainder
        (inverseLoop m.natAbs (intFloorRemainder b (↑m.natAbs : Int)).toNat 0 1).2
        (↑m.natAbs : Int))
      (intFloorRemainder 1 (↑m.natAbs : Int)) (↑m.natAbs : Int)) m) = _
  rw [powerLoop_exact _ _ _ hp]
  rw [show ∀ a : Int, intFloorRemainder a (↑m.natAbs : Int) = a % (↑m.natAbs : Int)
        from fun a => Int.fmod_eq_emod_of_nonneg a hp, pow_emod_reduced]

private theorem zero_modulus_precedes_conversion (b e : Int) :
    power b e 0 = .error .zeroModulus := rfl

private theorem unit_modulus_absorbs (b e m : Int) (h : m.natAbs = 1) :
    power b e m = .ok 0 := by
  have hn : m ≠ 0 := by
    intro hm
    subst m
    contradiction
  simp [power, hn, h] <;> rfl

private theorem signed_projection (a m : Int) (h : m ≠ 0) :
    (0 < m ∧ 0 ≤ intFloorRemainder a m ∧ intFloorRemainder a m < m) ∨
    (m < 0 ∧ m < intFloorRemainder a m ∧ intFloorRemainder a m ≤ 0) := by
  have result : intDivMod a m = .ok (intFloorQuotient a m, intFloorRemainder a m) := by
    simp [intDivMod, h]
  exact (intDivMod_ok_iff a m _ _).mp result |>.2

/-- With a nonunit modulus and negative exponent, the model reports
    noninvertibility exactly when the reduced base is not coprime to it. -/
private theorem negative_exponent_not_invertible_iff (b e m : Int)
    (hm : 1 < m.natAbs) (he : e < 0) :
    power b e m = .error .notInvertible ↔
      Nat.gcd m.natAbs (intFloorRemainder b (↑m.natAbs)).toNat ≠ 1 := by
  have hm0 : m ≠ 0 := by intro h; subst m; simp at hm
  have hm1 : m.natAbs ≠ 1 := by omega
  simp only [power, hm0, hm1, he, ite_false, ite_true, inverseLoop_gcd]
  split <;> simp_all <;> (first | rfl | (intro h; contradiction))

/-- Normalizing the base and the computed coefficient does not change
    the inverse relation to the original, potentially negative base. -/
private theorem normalized_inverse_witness (base : Int) (m : Nat) (hm : 0 < m)
    (hgcd : Nat.gcd m (intFloorRemainder base (↑m : Int)).toNat = 1) :
    let r := intFloorRemainder base (↑m : Int)
    let c := (inverseLoop m r.toNat 0 1).2
    ∃ k : Int, 1 = (↑m : Int) * k + intFloorRemainder c (↑m : Int) * base := by
  dsimp
  let p : Int := (↑m : Int)
  let r := intFloorRemainder base p
  let c := (inverseLoop m r.toNat 0 1).2
  have hp : 0 < p := by exact Int.ofNat_lt.mpr hm
  have hp0 : p ≠ 0 := by omega
  have divBase : intDivMod base p = .ok (intFloorQuotient base p, r) := by
    simp [intDivMod, hp0, r]
  have divCoeff : intDivMod c p = .ok (intFloorQuotient c p, intFloorRemainder c p) := by
    simp [intDivMod, hp0]
  obtain ⟨hb, rb⟩ := (intDivMod_ok_iff base p _ _).mp divBase
  have hc := ((intDivMod_ok_iff c p _ _).mp divCoeff).1
  have hr : 0 ≤ r := by rcases rb with h | h <;> omega
  obtain ⟨k, hk⟩ := inverseLoop_initial_bezout m r.toNat
  change (↑(Nat.gcd m r.toNat) : Int) = p * k + c * (↑r.toNat : Int) at hk
  change Nat.gcd m r.toNat = 1 at hgcd
  rw [hgcd, Int.toNat_of_nonneg hr] at hk
  refine ⟨k + intFloorQuotient c p * r -
      intFloorRemainder c p * intFloorQuotient base p, ?_⟩
  change 1 = p * _ + intFloorRemainder c p * base
  calc
    1 = p * k + c * r := hk
    _ = p * k + (intFloorRemainder c p + p * intFloorQuotient c p) * r := by
      rw [hc]
    _ = p * (k + intFloorQuotient c p * r -
          intFloorRemainder c p * intFloorQuotient base p) +
        intFloorRemainder c p * (r + p * intFloorQuotient base p) := by
      simp only [Int.mul_sub, Int.mul_add, Int.add_mul, Int.mul_assoc, Int.mul_left_comm, Int.mul_comm] <;> omega
    _ = _ := by rw [hb]

private def probe (row : Json) : Except String Json := do
  let b ← row.getObjValAs? Int "base"
  let e ← row.getObjValAs? Int "exponent"
  let m ← row.getObjValAs? Int "modulus"
  -- Bound a single JSON observation, not the executable core or Python's integers.
  if [b, e, m].any (fun n => n.natAbs ≥ 2^256) then
    throw "modular power observation exceeds the 256-bit wire limit"
  match power b e m with
  | .ok r => return .arr #[toJson "returned", toJson r, toJson true]
  | .error .zeroModulus =>
    return .arr #[toJson "raised", toJson "ValueError", toJson "pow() 3rd argument cannot be 0"]
  | .error .notInvertible =>
    return .arr #[toJson "raised", toJson "ValueError",
      toJson "base is not invertible for the given modulus"]

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM probe

end MoltPython.Spec.ModularPower
