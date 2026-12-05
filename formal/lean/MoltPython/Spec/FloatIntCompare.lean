import Lean.Data.Json
import Lean.Elab.Tactic.Omega
namespace MoltPython.Spec.FloatIntCompare
open Lean
set_option autoImplicit false

inductive FloatClass where
  | dyadic (coefficient exponent : Int)
  | infinity (negative : Bool)
  | nan
  deriving DecidableEq, Repr

inductive Result where
  | lt | eq | gt | unordered
  deriving DecidableEq, Repr

def decode (bits : Nat) : FloatClass :=
  let negative := bits / 2^63 == 1
  let rawExponent := (bits / 2^52) % 2048
  let fraction := bits % 2^52
  if rawExponent == 2047 then
    if fraction == 0 then .infinity negative else .nan
  else
    let significand := Int.ofNat ((if rawExponent == 0 then 0 else 2^52) + fraction)
    let exponent := if rawExponent == 0 then -1074 else Int.ofNat rawExponent - 1075
    .dyadic (if negative then -significand else significand) exponent

def order (lhs rhs : Int) : Result :=
  if lhs < rhs then .lt else if lhs > rhs then .gt else .eq

def compareDyadic (coefficient exponent integer : Int) : Result :=
  if exponent ≥ 0 then order (coefficient * 2^exponent.toNat) integer
  else order coefficient (integer * 2^(-exponent).toNat)

def compareToInteger (value : FloatClass) (integer : Int) : Result :=
  match value with
  | .dyadic coefficient exponent => compareDyadic coefficient exponent integer
  | .infinity negative => if negative then .lt else .gt
  | .nan => .unordered

def invert : Result → Result
  | .lt => .gt
  | .gt => .lt
  | .eq => .eq
  | .unordered => .unordered

def comparisons : Result → List Bool
  | .lt => [false, true, true, true, false, false]
  | .eq => [true, false, false, true, false, true]
  | .gt => [false, true, false, false, true, true]
  | .unordered => [false, true, false, false, false, false]

theorem reversing_twice (r : Result) : invert (invert r) = r := by
  cases r <;> rfl

theorem nan_never_compares (integer : Int) :
    comparisons (compareToInteger .nan integer) = [false, true, false, false, false, false] := rfl

theorem signed_zero_same_comparison (integer : Int) :
    compareToInteger (decode 0) integer = compareToInteger (decode (2^63)) integer := rfl

theorem exact_integer_payload_at_zero_exponent (integer : Int) :
    compareDyadic integer 0 integer = .eq := by
  simp [compareDyadic, order]

/-- Truncation with a remainder smaller than one unit is sufficient
for mixed comparison. This is the arithmetic part of the runtime
algorithm; actual truncation, remainder sign, and lane selection are
separate implementation obligations. -/
theorem truncation_comparison_contract (q i r d : Int)
    (positive : 0 < d) (lower : -d < r) (upper : r < d) :
    order (q * d + r) (i * d) =
      (if q < i then .lt else if q > i then .gt else order r 0) := by
  by_cases less : q < i
  · have gap : q + 1 ≤ i := by omega
    have lifted := Int.mul_le_mul_of_nonneg_right gap (Int.le_of_lt positive)
    rw [Int.add_mul, Int.one_mul] at lifted
    have ltScaled : q * d + r < i * d := by omega
    simp [order, less, ltScaled]
  · by_cases greater : q > i
    · have gap : i + 1 ≤ q := by omega
      have lifted := Int.mul_le_mul_of_nonneg_right gap (Int.le_of_lt positive)
      rw [Int.add_mul, Int.one_mul] at lifted
      have gtScaled : i * d < q * d + r := by omega
      have notLess : ¬ (q * d + r < i * d) := by omega
      simp [order, less, greater, gtScaled, notLess]
    · have same : q = i := by omega
      subst i
      have lt' : (q * d + r < q * d) ↔ r < 0 := by omega
      have gt' : (q * d < q * d + r) ↔ 0 < r := by omega
      simp [order, lt', gt']

def row (j : Json) : Except String Json := do
  let bits ← j.getObjValAs? Nat "bits"
  if bits ≥ 2^64 then throw "binary64 payload exceeds 64 bits"
  let integer ← j.getObjValAs? Int "integer"
  let left := compareToInteger (decode bits) integer
  pure (Json.arr #[toJson (comparisons left), toJson (comparisons (invert left))])

def outputs (rows : List Json) : Except String (List Json) := rows.mapM row
end MoltPython.Spec.FloatIntCompare
