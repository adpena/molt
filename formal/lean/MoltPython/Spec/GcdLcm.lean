import Init.Data.Nat.Lcm
import Lean.Data.Json
import MoltPython.Spec.IndexConversion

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

/-- A bounded observer around the existing mathematical fold, not a second fold.
    Wire failure tags project fixed observer classes, not arbitrary exception state. -/
def indexOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => do
    let operation ← row.getObjValAs? String "operation"
    let version ← row.getObjValAs? Nat "minor"
    let encoded ← row.getObjValAs? (List Json) "arguments"
    if encoded.length > 16 || ![12, 13, 14, 15].contains version ||
        !["gcd", "lcm"].contains operation then
      throw "unsupported gcd/lcm index observation"
    let args ← encoded.mapM IndexConversion.decode
    let (seen, result) := IndexConversion.project args 0
    let out := match result with
      | .ok values => .arr #[toJson "return",
          toJson (if operation == "gcd" then gcd values else lcm values)]
      | .error .missing =>
        .arr #[toJson "raise", toJson "TypeError",
          toJson "'NoIndex' object cannot be interpreted as an integer", toJson false]
      | .error .nonInt =>
        .arr #[toJson "raise", toJson "TypeError",
          toJson (if version ≥ 15 then "BadIndex.__index__() must return an int, not str"
            else "__index__ returned non-int (type str)"), toJson false]
      | .error .raises =>
        .arr #[toJson "raise", toJson "ObserverError", toJson "index callback", toJson true]
    return .arr #[toJson seen, out]

end MoltPython.Spec.GcdLcm
