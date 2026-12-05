import Lean.Data.Json
import Init.Data.Nat.Sqrt.Lemmas

namespace MoltPython.Spec.IntegerSqrt

/-- Exact built-in integer semantics; index conversion is outside this model. -/
def eval (n : Int) : Except String Nat :=
  if n < 0 then .error "isqrt() argument must be nonnegative" else .ok n.toNat.sqrt

theorem rejects_negative {n : Int} (negative : n < 0) :
    eval n = .error "isqrt() argument must be nonnegative" := by
  simp [eval, negative]

/-- A returned root is the greatest natural whose square does not exceed the input. -/
theorem floor_bounds {n : Int} (nonnegative : 0 ≤ n) :
    ∃ r : Nat, eval n = .ok r ∧ r * r ≤ n.toNat ∧ n.toNat < (r + 1) * (r + 1) := by
  refine ⟨n.toNat.sqrt, ?_, Nat.sqrt_le _, Nat.lt_succ_sqrt _⟩
  simp [eval, Int.not_lt.mpr nonnegative]

open Lean

def maxMagnitude : Int := 2 ^ (512 : Nat) - 1

private def output (input : Json) : Except String Json := do
  let n ← input.getInt?
  if n < -maxMagnitude || n > maxMagnitude then
    throw "integer square root outside replay domain"
  return match eval n with
    | .ok r => Json.mkObj [("return", toJson r)]
    | .error message => Json.mkObj [("raise", .str "ValueError"), ("message", .str message)]

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM output

end MoltPython.Spec.IntegerSqrt
