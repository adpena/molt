import Lean.Data.Json
import MoltPython.Spec.FloatSignClass

set_option autoImplicit false

namespace MoltPython.Spec.ComplexCloseness
open Lean
open FloatFmod (magnitude signBit infMagnitude)
open FloatSignClass (classify)

private def negativeOrdered (w : Nat) : Bool :=
  decide (signBit ≤ w ∧ 0 < magnitude w ∧ magnitude w ≤ infMagnitude)

private def componentEqual (x y : Nat) : Bool :=
  decide (classify x ≠ .nan ∧ classify y ≠ .nan ∧
    (x = y ∨ (magnitude x = 0 ∧ magnitude y = 0)))

def beforeNorm (ar ai br bi rel abs : Nat) : String :=
  if negativeOrdered rel || negativeOrdered abs then "negative-tolerance"
  else if componentEqual ar br && componentEqual ai bi then "equal"
  else if [ar, ai, br, bi].any (fun w => decide (classify w = .infinity)) then "unequal-infinite"
  else "needs-norm"

theorem negativeOverridesEquality (ar ai br bi rel abs : Nat)
    (h : (negativeOrdered rel || negativeOrdered abs) = true) :
    beforeNorm ar ai br bi rel abs = "negative-tolerance" := by
  simp [beforeNorm, h]

theorem equalityOverridesInfinity (ar ai br bi rel abs : Nat)
    (h : (negativeOrdered rel || negativeOrdered abs) = false)
    (he : (componentEqual ar br && componentEqual ai bi) = true) :
    beforeNorm ar ai br bi rel abs = "equal" := by
  simp [beforeNorm, h, he]

private def isSignaling (w : Nat) : Bool :=
  infMagnitude < magnitude w && magnitude w < infMagnitude + 2^51

private def requireQuietWord (w : Nat) : Except String Nat :=
  if w ≥ 2^64 then throw "expected binary64 words"
  else if isSignaling w then
    throw "signaling NaN is outside the observation"
  else pure w

private def probe (row : Json) : Except String Json := do
  let a ← row.getObjValAs? Nat "ar"
  let b ← row.getObjValAs? Nat "ai"
  let c ← row.getObjValAs? Nat "br"
  let d ← row.getObjValAs? Nat "bi"
  let r ← row.getObjValAs? Nat "rel"
  let t ← row.getObjValAs? Nat "abs"
  let words := [a,b,c,d,r,t]
  if words.any (fun w => w ≥ 2^64) then
    throw "expected binary64 words"
  if words.any isSignaling then
    throw "signaling NaN is outside the observation"
  return toJson (beforeNorm a b c d r t)

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM probe

/-! The argument clinic converts two complex numbers, then the supplied
    keyword tolerances. Conversion outcomes and exception tokens come from
    their protocol owners. Omission does not run a callback. The successful
    branch joins the existing post-conversion model and still delegates norms. -/
namespace Admission
variable {Error : Type}

def defaultRelative : Nat := 4472406533629990549 -- binary64 bits of 1e-9

inductive Outcome (Error : Type) where
  | raised (error : Error)
  | numericRoute (route : String)
  deriving DecidableEq, Repr

def observe (a b : Except Error (Nat × Nat))
    (rel abs : Option (Except Error Nat)) : List String × Outcome Error :=
  match a with
  | .error err => (["a"], .raised err)
  | .ok aw =>
    match b with
    | .error err => (["a", "b"], .raised err)
    | .ok bw =>
      let trace := ["a", "b"] ++ (if rel.isSome then ["rel_tol"] else [])
      match rel.getD (.ok defaultRelative) with
      | .error err => (trace, .raised err)
      | .ok rw =>
        let trace := trace ++ (if abs.isSome then ["abs_tol"] else [])
        match abs.getD (.ok 0) with
        | .error err => (trace, .raised err)
        | .ok tw => (trace, .numericRoute (beforeNorm aw.1 aw.2 bw.1 bw.2 rw tw))

theorem firstFailureStops (e : Error) (b : Except Error (Nat × Nat))
    (rel abs : Option (Except Error Nat)) :
    observe (.error e) b rel abs = (["a"], .raised e) := rfl

theorem secondFailureStops (a : Nat × Nat) (e : Error)
    (rel abs : Option (Except Error Nat)) :
    observe (.ok a) (.error e) rel abs = (["a", "b"], .raised e) := rfl

theorem relativeFailureStops (a b : Nat × Nat) (e : Error) (abs : Option (Except Error Nat)) :
    observe (.ok a) (.ok b) (some (.error e)) abs =
      (["a", "b", "rel_tol"], .raised e) := rfl

theorem absoluteFailurePrecedesNumericChecks (a b : Nat × Nat) (r : Nat) (e : Error) :
    observe (.ok a) (.ok b) (some (.ok r)) (some (.error e)) =
      (["a", "b", "rel_tol", "abs_tol"], .raised e) := rfl

theorem defaultsDoNotConvert (ar ai br bi : Nat) :
    observe (Error := Error) (.ok (ar, ai)) (.ok (br, bi)) none none =
      (["a", "b"], .numericRoute (beforeNorm ar ai br bi defaultRelative 0)) := rfl

private def stage {α : Type} (f : Json → Except String α) (j : Json) :
    Except String (Except String α) := do
  match ← j.getObjValAs? String "kind" with
  | "numeric" => return .ok (← f j)
  | "raised" =>
    let name ← j.getObjValAs? String "error"
    if name.isEmpty then throw "empty conversion error token"
    return .error name
  | _ => throw "unknown conversion outcome"

private def pair (j : Json) : Except String (Nat × Nat) := do
  return (← j.getObjValAs? Nat "real" >>= requireQuietWord,
    ← j.getObjValAs? Nat "imag" >>= requireQuietWord)

private def tolerance (j : Json) : Except String (Option (Except String Nat)) :=
  if j == .null then pure none
  else some <$> stage (fun v => v.getObjValAs? Nat "word" >>= requireQuietWord) j

private def decode (row : Json) : Except String Json := do
  let a ← row.getObjVal? "a" >>= stage pair
  let b ← row.getObjVal? "b" >>= stage pair
  let rel ← row.getObjVal? "rel_tol" >>= tolerance
  let abs ← row.getObjVal? "abs_tol" >>= tolerance
  let (trace, outcome) := observe a b rel abs
  let result := match outcome with
    | .raised token => Json.arr #[toJson "conversion-error", toJson token]
    | .numericRoute name => Json.arr #[toJson "numeric-route", toJson name]
  return Json.mkObj [("attempts", toJson trace), ("outcome", result)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM decode

end Admission

end MoltPython.Spec.ComplexCloseness
