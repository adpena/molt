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

/-- The exponent is a natural, not an ABI-width integer or a fuel estimate. -/
private def powerLoop (exp : Nat) (base acc m : Int) : Int :=
  if _h : exp = 0 then acc
  else
    let next := if exp % 2 = 0 then acc else intFloorRemainder (acc * base) m
    powerLoop (exp / 2) (intFloorRemainder (base * base) m) next m
termination_by exp
decreasing_by omega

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
