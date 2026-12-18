import Lean.Data.Json
import MoltPython.Spec.FloatSignClass

set_option autoImplicit false

namespace MoltPython.Spec.ComplexRect
open Lean
open FloatSignClass (classify)
open FloatFmod (magnitude signOffset infMagnitude)

inductive Route where
  | exact (real imag : Option Nat)
  | domain
  | finiteTrig
  | infiniteTrig (negativeRadius : Bool)
  deriving DecidableEq, Repr

private def isZero (bits : Nat) : Bool := magnitude bits == 0

private def signedProductZero (r phi : Nat) : Nat :=
  if signOffset r = signOffset phi then 0 else 2^63

def select (r phi : Nat) : Route :=
  match classify phi with
  | .infinity =>
    if isZero r then .exact (some 0) (some 0)
    else if classify r = .nan then .exact none none
    else .domain
  | .nan =>
    if isZero r then .exact (some 0) (some 0)
    else if classify r = .infinity then .exact (some infMagnitude) none
    else .exact none none
  | .finite =>
    match classify r with
    | .nan => .exact none (if isZero phi then some 0 else none)
    | .finite =>
      if isZero phi then .exact (some r) (some (signedProductZero r phi)) else .finiteTrig
    | .infinity =>
      if isZero phi then .exact (some r) (some (signedProductZero r phi))
      else .infiniteTrig (signOffset r ≠ 0)

theorem infiniteAngleDomain (r phi : Nat)
    (hp : classify phi = .infinity) (hn : classify r ≠ .nan)
    (hz : magnitude r ≠ 0) : select r phi = .domain := by
  simp [select, hp, hn, isZero, hz]

theorem zeroRadiusRetainsValueForInfiniteAngle (r phi : Nat)
    (hp : classify phi = .infinity) (hz : magnitude r = 0) :
    select r phi = .exact (some 0) (some 0) := by
  simp [select, hp, isZero, hz]

theorem nanRadiusNeverRaisesDomainForInfiniteAngle (r phi : Nat)
    (hp : classify phi = .infinity) (hn : classify r = .nan) :
    select r phi ≠ .domain := by
  simp [select, hp, hn]
  split <;> simp

theorem finiteNonzeroAngleDelegates (r phi : Nat)
    (hr : classify r = .finite) (hp : classify phi = .finite) (hz : magnitude phi ≠ 0) :
    select r phi = .finiteTrig := by
  simp [select, hr, hp, isZero, hz]

theorem infiniteRadiusZeroAngleKeepsRadius (r phi : Nat)
    (hr : classify r = .infinity) (hp : classify phi = .finite) (hz : magnitude phi = 0) :
    select r phi = .exact (some r) (some (signedProductZero r phi)) := by
  simp [select, hr, hp, isZero, hz]

private def render (route : Route) : Json :=
  match route with
  | .exact r i => .arr #[toJson r, toJson i]
  | .domain => toJson "ValueError"
  | .finiteTrig => toJson "finite_trig"
  | .infiniteTrig neg => toJson (if neg then "negative_infinite_trig" else "positive_infinite_trig")

private def requireQuietWord (bits : Nat) : Except String Nat :=
  if bits ≥ 2^64 then .error "expected binary64 word"
  else if infMagnitude < magnitude bits && magnitude bits < infMagnitude + 2^51 then
    .error "signaling NaN is outside the rectangular observation"
  else pure bits

private def probe (row : Json) : Except String Json := do
  let r ← row.getObjValAs? Nat "r" >>= requireQuietWord
  let p ← row.getObjValAs? Nat "phi" >>= requireQuietWord
  return render (select r p)

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM probe

end MoltPython.Spec.ComplexRect
