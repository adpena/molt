import Init.Data.Nat.Lcm
import Lean.Data.Json

set_option autoImplicit false

namespace MoltPython.Spec.GcdLcm
open Lean

def gcd : List Int → Nat
  | [] => 0
  | x :: xs => Nat.gcd x.natAbs (gcd xs)

def lcm : List Int → Nat
  | [] => 1
  | x :: xs => Nat.lcm x.natAbs (lcm xs)

theorem dvd_gcd_iff (d : Nat) (xs : List Int) :
    d ∣ gcd xs ↔ ∀ x ∈ xs, d ∣ x.natAbs := by
  induction xs with
  | nil => simp [gcd]
  | cons x xs ih => simp [gcd, Nat.dvd_gcd_iff, ih, or_imp, forall_and]

theorem lcm_dvd_iff (d : Nat) (xs : List Int) :
    lcm xs ∣ d ↔ ∀ x ∈ xs, x.natAbs ∣ d := by
  induction xs with
  | nil => simp [lcm]
  | cons x xs ih => simp [lcm, Nat.lcm_dvd_iff, ih, or_imp, forall_and]

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => do
    let xs ← fromJson? (α := List Int) row
    return Json.mkObj [("gcd", toJson (gcd xs)), ("lcm", toJson (lcm xs))]

end MoltPython.Spec.GcdLcm
