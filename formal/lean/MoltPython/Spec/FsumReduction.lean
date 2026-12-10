import Lean.Data.Json
import MoltPython.Spec.MathRemainder

/-! Finite sums on exact binary64 lattice points whose bounded magnitudes
    prevent overflow, and a separate observable rule for nonfinite values.
    The lattice unit is 2^-1074. No host Float arithmetic is used. -/
namespace MoltPython.Spec.FsumReduction
open Lean

def roundUnits (x : Int) : Int :=
  let units := x.natAbs
  let d := Int.ofNat (2 ^ (units.log2 - 52))
  let n := Int.ofNat units
  let rounded := n - MathRemainder.center (n / d) (n % d) d
  if x < 0 then -rounded else rounded

theorem zero_is_canonical : roundUnits 0 = 0 := by decide
theorem lower_even_halfway_stays :
    roundUnits (2^54 + 2) = 2^54 := by decide
theorem lower_odd_halfway_rounds_up :
    roundUnits (2^54 + 6) = 2^54 + 8 := by decide
theorem negative_near_halfway_rounds_to_nearest :
    roundUnits (-(2^55 + 5)) = -(2^55 + 8) := by decide

inductive Event where
  | positiveInf | negativeInf | nan | zero | negativeZero | pullError | conversionError
  deriving DecidableEq

structure Infinities where
  positive : Bool := false
  negative : Bool := false
  nan : Bool := false

private def finish (seen : Infinities) : String :=
  if seen.positive && seen.negative then "MixedInfinity"
  else if seen.nan then "nan"
  else if seen.positive then "inf"
  else if seen.negative then "-inf"
  else "+zero"

private def atom : Event → String
  | .positiveInf => "inf"
  | .negativeInf => "-inf"
  | .nan => "nan"
  | .zero => "+zero"
  | .negativeZero => "-zero"
  | .pullError => "pull-error"
  | .conversionError => "conversion-error"

def traceRun (seen : Infinities) : List Event → List String × String
  | [] => (["exhausted"], finish seen)
  | .pullError :: _ => (["pull:pull-error"], "PullError")
  | .conversionError :: _ => (["pull:conversion-error", "float:conversion-error"], "ConversionError")
  | x :: rest =>
    let next := match x with
      | .positiveInf => {seen with positive := true}
      | .negativeInf => {seen with negative := true}
      | .nan => {seen with nan := true}
      | _ => seen
    let (events, out) := traceRun next rest
    (("pull:" ++ atom x) :: ("float:" ++ atom x) :: events, out)

theorem mixed_infinity_does_not_hide_conversion_failure (tail : List Event) :
    traceRun {} (.positiveInf :: .negativeInf :: .conversionError :: tail) =
      (["pull:inf", "float:inf", "pull:-inf", "float:-inf", "pull:conversion-error",
        "float:conversion-error"], "ConversionError") := rfl

theorem mixed_infinity_dominates_nan_at_exhaustion :
    traceRun {} [.nan, .positiveInf, .negativeInf] =
      (["pull:nan", "float:nan", "pull:inf", "float:inf", "pull:-inf", "float:-inf",
        "exhausted"], "MixedInfinity") := rfl

theorem negative_zero_terms_still_finish_positive :
    traceRun {} [.negativeZero] = (["pull:-zero", "float:-zero", "exhausted"], "+zero") := rfl

private def event : String → Except String Event
  | "inf" => .ok .positiveInf
  | "-inf" => .ok .negativeInf
  | "nan" => .ok .nan
  | "+zero" => .ok .zero
  | "-zero" => .ok .negativeZero
  | "pull-error" => .ok .pullError
  | "conversion-error" => .ok .conversionError
  | _ => .error "unknown fsum event"

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  match (← row.getObjValAs? String "kind") with
  | "finite" =>
    let terms ← row.getObjValAs? (List Int) "terms"
    if terms.length > 24 then throw "too many finite fsum terms"
    for n in terms do
      if n.natAbs >= 2^1800 then throw "finite term outside reviewed magnitude"
      if roundUnits n != n then throw "not an exact binary64 term"
    return Json.mkObj [("units", toJson (roundUnits (terms.foldl (· + ·) 0)))]
  | "events" =>
    let tags ← row.getObjValAs? (List String) "terms"
    if tags.length > 24 then throw "too many fsum events"
    let events ← tags.mapM event
    let (trace, outcome) := traceRun {} events
    return Json.mkObj [("trace", toJson trace), ("outcome", toJson outcome)]
  | _ => throw "unknown fsum mode"

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.FsumReduction
