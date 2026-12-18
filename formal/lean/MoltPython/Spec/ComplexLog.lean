import Lean.Data.Json
import MoltPython.Spec.FloatSignClass

set_option autoImplicit false

/- Executable composition at the conversion/numeric-kernel boundary.
   The fields are supplied by the floating-point kernels; no classification by
   the original input value and no claim about the quotient's output bits. -/
namespace MoltPython.Spec.ComplexLog
open Lean
variable {Error : Type}

inductive Status where
  | clear | domain | range
  deriving DecidableEq, Repr

structure KernelLog where
  status : Status
  zeroOutputPair : Bool
  deriving DecidableEq, Repr

inductive Conversion (Error : Type) where
  | numeric (result : KernelLog)
  | raised (error : Error)
  deriving DecidableEq, Repr

inductive BaseArg (Error : Type) where
  | omitted
  | supplied (conversion : Conversion Error)
  deriving DecidableEq, Repr

inductive Event where
  | convertNumerator | convertBase
  deriving DecidableEq, Repr

inductive Outcome (Error : Type) where
  | value
  | numericDomain
  | numericRange
  | conversionError (error : Error)
  deriving DecidableEq, Repr

structure Trace (Error : Type) where
  conversionAttempts : List Event
  outcome : Outcome Error
  deriving DecidableEq, Repr

def outcomeOfStatus : Status → Outcome Error
  | .clear => .value
  | .domain => .numericDomain
  | .range => .numericRange

def finalStatus (baseLog : KernelLog) : Status :=
  if baseLog.zeroOutputPair then .domain else baseLog.status

def observe (numerator : Conversion Error) (base : BaseArg Error) : Trace Error :=
  match numerator with
  | .raised err => ⟨[.convertNumerator], .conversionError err⟩
  | .numeric x => match base with
    | .omitted => ⟨[.convertNumerator], outcomeOfStatus x.status⟩
    | .supplied (.raised err) => ⟨[.convertNumerator, .convertBase], .conversionError err⟩
    | .supplied (.numeric y) => ⟨[.convertNumerator, .convertBase], outcomeOfStatus (finalStatus y)⟩

theorem suppliedIgnoresNumeratorStatus
    (x x' : KernelLog) (b : Conversion Error) :
    observe (.numeric x) (.supplied b) = observe (.numeric x') (.supplied b) := by
  cases b <;> rfl

theorem suppliedBaseConsultedAfterSuccessfulConversion (x : KernelLog) (b : Conversion Error) :
    (observe (.numeric x) (.supplied b)).conversionAttempts = [.convertNumerator, .convertBase] := by
  cases b <;> rfl

theorem numeratorErrorSkipsBase (e : Error) (b : BaseArg Error) :
    observe (.raised e) b = ⟨[.convertNumerator], .conversionError e⟩ := rfl

theorem baseErrorRetainsIdentity (x : KernelLog) (e : Error) :
    observe (.numeric x) (.supplied (.raised e)) =
    ⟨[.convertNumerator, .convertBase], .conversionError e⟩ := rfl

theorem omittedIsNotExplicitFailure (x : KernelLog) (e : Error) :
    (observe (.numeric x) .omitted).outcome ≠
    (observe (.numeric x) (.supplied (.raised e))).outcome := by
  cases x with
  | mk s output => cases s <;> simp [observe, outcomeOfStatus]

theorem zeroDenominatorForcesDomain (s : Status) :
    finalStatus ⟨s, true⟩ = .domain := rfl

theorem nonzeroDenominatorKeepsBaseStatus (s : Status) :
    finalStatus ⟨s, false⟩ = s := rfl

def resultToken : Outcome String → String
  | .value => "value"
  | .numericDomain => "ValueError"
  | .numericRange => "OverflowError"
  | .conversionError token => token

def eventToken : Event → String
  | .convertNumerator => "x"
  | .convertBase => "base"


private def parseStatus : String → Except String Status
  | "clear" => pure .clear
  | "domain" => pure .domain
  | "range" => pure .range
  | _ => throw "invalid complex log numeric status"

private def parseConversion (input : Json) : Except String (Conversion String) := do
  match ← input.getObjValAs? String "kind" with
  | "numeric" =>
    let status ← input.getObjValAs? String "status" >>= parseStatus
    let zero ← input.getObjValAs? Bool "zero_output_pair"
    return .numeric ⟨status,zero⟩
  | "raised" =>
    let error ← input.getObjValAs? String "error"
    if error.isEmpty then throw "empty conversion error token"
    return .raised error
  | _ => throw "invalid complex log conversion"

private def parseBase (input : Json) : Except String (BaseArg String) :=
  if input == Json.null then pure .omitted else BaseArg.supplied <$> parseConversion input

private def probe (input : Json) : Except String Json := do
  let x ← input.getObjVal? "numerator" >>= parseConversion
  let b ← input.getObjVal? "base" >>= parseBase
  let run := observe x b
  return Json.mkObj [("attempts", toJson (run.conversionAttempts.map eventToken)),
                     ("result", toJson (resultToken run.outcome))]

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM probe

namespace Nonfinite
open FloatSignClass (classify)
open FloatFmod (magnitude signOffset infMagnitude)

inductive Route where
  | finite
  | nanPair
  | infiniteNaN
  | infiniteAngle (piQuarters : Nat) (negative : Bool)
  deriving DecidableEq, Repr

private def select (x y : Nat) : Route :=
  match classify x, classify y with
  | .finite, .finite => .finite
  | .infinity, .nan | .nan, .infinity => .infiniteNaN
  | .nan, _ | _, .nan => .nanPair
  | .finite, .infinity => .infiniteAngle 2 (signOffset y ≠ 0)
  | .infinity, .finite => .infiniteAngle (if signOffset x = 0 then 0 else 4) (signOffset y ≠ 0)
  | .infinity, .infinity => .infiniteAngle (if signOffset x = 0 then 1 else 3) (signOffset y ≠ 0)

theorem finiteInputsDelegate (x y : Nat)
    (hx : classify x = .finite) (hy : classify y = .finite) :
    select x y = .finite := by
  simp [select,hx,hy]

theorem positiveInfiniteRealUsesImaginarySign (x y : Nat)
    (hx : classify x = .infinity) (hs : signOffset x = 0) (hy : classify y = .finite) :
    select x y = .infiniteAngle 0 (signOffset y ≠ 0) := by
  simp [select,hx,hs,hy]

theorem infinityDoesNotLoseRadiusToNaN (x y : Nat)
    (h : (classify x = .infinity ∧ classify y = .nan) ∨
         (classify x = .nan ∧ classify y = .infinity)) :
    select x y = .infiniteNaN := by
  rcases h with h | h
  · simp [select,h.1,h.2]
  · simp [select,h.1,h.2]

private def render : Route → String
  | .finite => "finite"
  | .nanPair => "nan,nan"
  | .infiniteNaN => "inf,nan"
  | .infiniteAngle q neg => s!"inf,{if neg then "-" else "+"}{q}"


private def requireQuietBinary64 (word : Nat) : Except String Nat :=
  if word ≥ 2^64 then
    .error "expected binary64 word"
  else if infMagnitude < magnitude word && magnitude word < infMagnitude + 2^51 then
    .error "signaling NaN is outside the log special-value observation"
  else
    pure word

private def probeSpecial (row : Json) : Except String Json := do
  let x ← row.getObjValAs? Nat "re" >>= requireQuietBinary64
  let y ← row.getObjValAs? Nat "im" >>= requireQuietBinary64
  return toJson (render (select x y))

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM probeSpecial

end Nonfinite

end MoltPython.Spec.ComplexLog
