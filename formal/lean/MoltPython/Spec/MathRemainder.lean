import Lean.Data.Json
import MoltPython.Spec.IntDivMod

/-! IEEE-style math.remainder on bounded common-scale dyadics.
    The wire observation never rounds or runs floating-point code in Lean. -/
namespace MoltPython.Spec.MathRemainder
open Lean

private inductive Input where
  | finite (coefficient : Int) (negativeZero : Bool)
  | infinity
  | nan

private def decode (row : Json) : Except String Input := do
  let kind ← row.getObjValAs? String "kind"
  if kind == "nan" then return .nan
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

private def observe : Input → Input → Json
  | .nan, _ | _, .nan => toJson ["nan"]
  | .infinity, _ => domain
  | .finite x neg, .infinity => finiteOutput x (neg || x < 0)
  | .finite x neg, .finite y _ =>
    let magnitude := Int.ofNat y.natAbs
    match intDivMod x magnitude with
    | .error _ => domain
    | .ok (q, r) => finiteOutput (center q r magnitude) (neg || x < 0)

private def probe (row : Json) : Except String Json := do
  let exponent ← row.getObjValAs? Int "exp"
  if exponent < -16 || exponent > 16 then throw "unmodeled common dyadic exponent"
  let x ← row.getObjValAs? Json "x" >>= decode
  let y ← row.getObjValAs? Json "y" >>= decode
  return observe x y

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM probe
end MoltPython.Spec.MathRemainder
