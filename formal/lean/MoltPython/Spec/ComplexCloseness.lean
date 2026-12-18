import Lean.Data.Json
import MoltPython.Spec.FloatSignClass

set_option autoImplicit false

namespace MoltPython.Spec.ComplexCloseness
open Lean
open FloatFmod (magnitude signBit infMagnitude)
open FloatSignClass (classify)

private def negativeOrdered (w : Nat) : Bool :=
  decide (signBit ≤ w ∧ 0 < magnitude w ∧ magnitude w ≤ infMagnitude)

private def componentEqual (x y : Nat) : Bool :=
  decide (classify x ≠ .nan ∧ classify y ≠ .nan ∧
    (x = y ∨ (magnitude x = 0 ∧ magnitude y = 0)))

def beforeNorm (ar ai br bi rel abs : Nat) : String :=
  if negativeOrdered rel || negativeOrdered abs then "negative-tolerance"
  else if componentEqual ar br && componentEqual ai bi then "equal"
  else if [ar, ai, br, bi].any (fun w => decide (classify w = .infinity)) then "unequal-infinite"
  else "needs-norm"

theorem negativeOverridesEquality (ar ai br bi rel abs : Nat)
    (h : (negativeOrdered rel || negativeOrdered abs) = true) :
    beforeNorm ar ai br bi rel abs = "negative-tolerance" := by
  simp [beforeNorm, h]

theorem equalityOverridesInfinity (ar ai br bi rel abs : Nat)
    (h : (negativeOrdered rel || negativeOrdered abs) = false)
    (he : (componentEqual ar br && componentEqual ai bi) = true) :
    beforeNorm ar ai br bi rel abs = "equal" := by
  simp [beforeNorm, h, he]

private def probe (row : Json) : Except String Json := do
  let a ← row.getObjValAs? Nat "ar"
  let b ← row.getObjValAs? Nat "ai"
  let c ← row.getObjValAs? Nat "br"
  let d ← row.getObjValAs? Nat "bi"
  let r ← row.getObjValAs? Nat "rel"
  let t ← row.getObjValAs? Nat "abs"
  if [a,b,c,d,r,t].any (fun w => w ≥ 2^64) then
    throw "expected binary64 words"
  if [a,b,c,d,r,t].any (fun w => infMagnitude < magnitude w && magnitude w < infMagnitude + 2^51) then
    throw "signaling NaN is outside the observation"
  return toJson (beforeNorm a b c d r t)

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM probe

end MoltPython.Spec.ComplexCloseness
