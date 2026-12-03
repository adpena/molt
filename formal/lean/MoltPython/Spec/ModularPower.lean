import Lean.Data.Json
import MoltPython.Spec.IntDivMod

set_option autoImplicit false

namespace MoltPython.Spec.ModularPower
open Lean

private inductive Fault where
  | zeroModulus
  | notInvertible
  | witnessFuel
  deriving DecidableEq

/-- Euclid on positive modulus/remainders; retain only the coefficient of
    the original base. The caller provides fuel proportional to bit length. -/
private def inverseLoop (m : Int) : Nat → Int → Int → Int → Int → Except Fault Int
  | 0, _, _, _, _ => .error .witnessFuel
  | fuel+1, a, b, x, y =>
    if b == 0 then
      if a == 1 then .ok (intFloorRemainder x m) else .error .notInvertible
    else
      let q := intFloorQuotient a b
      let r := intFloorRemainder a b
      inverseLoop m fuel b r y (x - q*y)

private def powerLoop (m : Int) : Nat → Nat → Int → Int → Except Fault Int
  | 0, _, _, _ => .error .witnessFuel
  | fuel+1, exp, base, acc =>
    if exp == 0 then .ok acc else
      let next := if exp % 2 == 0 then acc else intFloorRemainder (acc * base) m
      powerLoop m fuel (exp / 2) (intFloorRemainder (base * base) m) next

private def power (base exponent modulus : Int) : Except Fault Int := do
  if modulus == 0 then throw .zeroModulus
  let m := (Int.ofNat modulus.natAbs)
  if m == 1 then return 0
  let base := intFloorRemainder base m
  let base ← if exponent < 0 then
      inverseLoop m (2 * (modulus.natAbs.log2 + 2)) m base 0 1
    else .ok base
  let n := exponent.natAbs
  let r ← powerLoop m (n.log2 + 3) n base (intFloorRemainder 1 m)
  return intFloorRemainder r modulus

private theorem zero_modulus_precedes_conversion (b e : Int) :
    power b e 0 = .error .zeroModulus := rfl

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
  if [b,e,m].any (fun n => n.natAbs.log2 > 128) then throw "unmodeled modular power input"
  match power b e m with
  | .ok r => return .arr #[toJson "returned", toJson r, toJson true]
  | .error .zeroModulus =>
    return .arr #[toJson "raised", toJson "ValueError", toJson "pow() 3rd argument cannot be 0"]
  | .error .notInvertible =>
    return .arr #[toJson "raised", toJson "ValueError",
      toJson "base is not invertible for the given modulus"]
  | .error .witnessFuel => throw "modular power observer ran out of fuel"

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM probe

end MoltPython.Spec.ModularPower
