import Lean.Data.Json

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

end MoltPython.Spec.ComplexLog
