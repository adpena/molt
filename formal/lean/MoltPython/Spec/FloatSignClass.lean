import Lean.Data.Json
import MoltPython.Spec.FloatFmod

set_option autoImplicit false

namespace MoltPython.Spec.FloatSignClass
open Lean
open FloatFmod (magnitude signBit signOffset infMagnitude)

def copySign (value donor : Nat) : Nat :=
  magnitude value + signOffset donor

theorem absClearsSign (value : Nat) : magnitude value < signBit :=
  Nat.mod_lt _ (by decide)

theorem absIdempotent (value : Nat) : magnitude (magnitude value) = magnitude value :=
  Nat.mod_eq_of_lt (absClearsSign value)

theorem copyPreservesMagnitude (value donor : Nat) :
    magnitude (copySign value donor) = magnitude value := by
  unfold copySign signOffset
  split
  · unfold magnitude at *
    rw [Nat.add_mod]
    simp
  · simp [absIdempotent]

theorem copyUsesDonorSign (value donor : Nat) :
    signOffset (copySign value donor) = signOffset donor := by
  have h := absClearsSign value
  by_cases hd : signBit ≤ donor
  · have bound : signBit ≤ magnitude value + signBit := by omega
    simp [copySign, signOffset, hd, bound]
  · have bound : ¬ signBit ≤ magnitude value := by omega
    simp [copySign, signOffset, hd, bound]

inductive Classification where
  | finite | infinity | nan
  deriving DecidableEq

def classify (value : Nat) : Classification :=
  let mag := magnitude value
  if mag < infMagnitude then .finite
  else if mag = infMagnitude then .infinity
  else .nan

theorem classificationIgnoresSign (value donor : Nat) :
    classify (copySign value donor) = classify value := by
  simp [classify, copyPreservesMagnitude]

private def quietWord (bits : Nat) : Bool :=
  let mag := magnitude bits
  mag ≤ infMagnitude || infMagnitude + 2^51 ≤ mag

private def probe (row : Json) : Except String Json := do
  let value ← row.getObjValAs? Nat "value"
  let donor ← row.getObjValAs? Nat "donor"
  if value ≥ 2^64 || donor ≥ 2^64 then
    throw "expected binary64 words"
  if !(quietWord value && quietWord donor) then
    throw "signaling NaN is outside the bit observation"
  let kind := classify value
  return .arr #[toJson (magnitude value), toJson (copySign value donor),
    toJson (decide (kind = .finite)), toJson (decide (kind = .infinity)),
    toJson (decide (kind = .nan))]

def outputs (rows : List Json) : Except String (List Json) := do
  rows.mapM probe

end MoltPython.Spec.FloatSignClass
