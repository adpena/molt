import Lean.Data.Json

open Lean

/-! Finite binary64 spacing expressed as multiples of the least subnormal.
    A gap is stored either as a subnormal significand or a normal encoded
    exponent with a zero fraction. -/
namespace MoltPython.Spec.FloatUlp
inductive Gap where
  | subnormal (fraction : Nat)
  | normalPower (exponentField : Nat)
  deriving DecidableEq

def units : Gap → Nat
  | .subnormal fraction => fraction
  | .normalPower encodedExponent => 2 ^ 52 * 2 ^ (encodedExponent - 1)

def gap (operandExponent : Nat) : Gap :=
  if operandExponent ≤ 52 then .subnormal (2 ^ (operandExponent - 1))
  else .normalPower (operandExponent - 52)

theorem exactGap (exponent : Nat) : units (gap exponent) = 2 ^ (exponent - 1) := by
  unfold gap
  split
  · rfl
  · simp only [units, ← Nat.pow_add]
    congr 1
    omega

theorem minimumGap : gap 0 = .subnormal 1 ∧ gap 1 = .subnormal 1 := by decide
theorem transition :
    gap 52 = .subnormal (2 ^ 51) ∧ gap 53 = .normalPower 1 := by decide
theorem maxFiniteGap : gap 2046 = .normalPower 1994 := by decide

def signlessExponent (bits : Nat) : Nat := bits / 2 ^ 52 % 2 ^ 11

def payload (bits : Nat) : Nat := bits % 2 ^ 52

def resultBits (bits : Nat) : Nat :=
  let exponent := signlessExponent bits
  if exponent = 2047 then
    if payload bits = 0 then 2047 * 2 ^ 52 else bits
  else
    match gap exponent with
    | .subnormal fraction => fraction
    | .normalPower encodedExponent => encodedExponent * 2 ^ 52

theorem maxFiniteEncoding :
    resultBits 0x7fefffffffffffff = 0x7ca0000000000000 ∧
    resultBits 0xffefffffffffffff = 0x7ca0000000000000 := by decide

theorem signedZeroEncoding :
    resultBits 0 = 1 ∧ resultBits 0x8000000000000000 = 1 := by decide

private def observe (row : Json) : Except String Json := do
  let bits ← row.getObjValAs? Nat "bits"
  if bits ≥ 2 ^ 64 then throw "binary64 bits out of bounds"
  pure (toJson (resultBits bits))

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.FloatUlp
