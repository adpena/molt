import Lean.Data.Json
import MoltPython.Spec.IntDivMod

/-! IEEE-style math.remainder on bounded common-scale dyadics.
    The wire observation never rounds or runs floating-point code in Lean. -/
namespace MoltPython.Spec.MathRemainder
open Lean

private inductive Input where
  | finite (coefficient : Int) (negativeZero : Bool)
  | infinity
  | nan (quietBits : Option Nat)

private def decode (row : Json) : Except String Input := do
  let kind ← row.getObjValAs? String "kind"
  if kind == "nan" then return .nan none
  if kind == "qnan" then
    let bits ← row.getObjValAs? Nat "bits"
    if bits ≥ 2^64 || bits / 2^52 % 2048 != 2047 || bits % 2^52 < 2^51 then
      throw "expected a quiet binary64 NaN"
    return .nan (some bits)
  if kind == "inf" || kind == "-inf" then return .infinity
  if kind == "-zero" then return .finite 0 true
  unless kind == "finite" do throw "unknown remainder input kind"
  let n ← row.getObjValAs? Int "n"
  if n < -64 || n > 64 then throw "unmodeled dyadic coefficient"
  return .finite n false

/-- Given the floor pair for a positive magnitude, round the quotient to
    nearest with even parity on a tie. Return the associated remainder. -/
def center (q r d : Int) : Int :=
  if d < 2 * r ∨ (2 * r = d ∧ q % 2 ≠ 0) then r - d else r

theorem center_in_half_interval (q r d : Int) (lo : 0 ≤ r) (hi : r < d) :
    -d ≤ 2 * center q r d ∧ 2 * center q r d ≤ d := by
  unfold center
  split <;> omega

theorem even_floor_tie_keeps_lower_quotient
    (q r d : Int) (tie : 2 * r = d) (even : q % 2 = 0) :
    center q r d = r := by
  unfold center
  simp [tie, even]

private def finiteOutput (n : Int) (negative : Bool) : Json :=
  if n = 0 then toJson ["zero", if negative then "neg" else "pos"]
  else Json.arr #[toJson "finite", toJson n]

private def domain : Json := toJson ["error", "ValueError"]

private def nanOutput : Option Nat → Json
  | none => toJson ["nan"]
  | some bits => Json.arr #[toJson "qnan", toJson bits]

private def observe : Input → Input → Json
  | .nan bits, _ => nanOutput bits
  | _, .nan bits => nanOutput bits
  | .infinity, _ => domain
  | .finite x neg, .infinity => finiteOutput x (neg || x < 0)
  | .finite x neg, .finite y _ =>
    let magnitude := Int.ofNat y.natAbs
    match intDivMod x magnitude with
    | .error _ => domain
    | .ok (q, r) => finiteOutput (center q r magnitude) (neg || x < 0)

private theorem x_nan_has_priority (bits : Option Nat) (y : Input) :
    observe (.nan bits) y = nanOutput bits := by
  cases y <;> rfl

private theorem finite_dividend_propagates_y_nan (n : Int) (sign : Bool) (bits : Option Nat) :
    observe (.finite n sign) (.nan bits) = nanOutput bits := rfl

private theorem infinite_dividend_propagates_y_nan (bits : Option Nat) :
    observe .infinity (.nan bits) = nanOutput bits := rfl

private def probe (row : Json) : Except String Json := do
  let exponent ← row.getObjValAs? Int "exp"
  if exponent < -16 || exponent > 16 then throw "unmodeled common dyadic exponent"
  let x ← row.getObjValAs? Json "x" >>= decode
  let y ← row.getObjValAs? Json "y" >>= decode
  return observe x y

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM probe
end MoltPython.Spec.MathRemainder
