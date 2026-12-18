import MoltPython.Spec.FloatSignClass

set_option autoImplicit false

/-! Binary64 complex-radius policy, after input conversion and before boxing.
    A finite-kernel observation is a parameter, not a rounding specification.
    The reusable Nat selector and finisher are unchecked; observations below
    validate input words and the norm supplied by the finite kernel.
    NaN quietness, sign, payload, traps, and floating-point flags are unobserved. -/
namespace MoltPython.Spec.ComplexRadius
open FloatSignClass (classify)

inductive Route where
  | finiteKernel | positiveInfinity | nanClass
  deriving DecidableEq, Repr

def select (re im : Nat) : Route :=
  match classify re, classify im with
  | .finite, .finite => .finiteKernel
  | .infinity, _ | _, .infinity => .positiveInfinity
  | _, _ => .nanClass

inductive Consumer where
  | abs | polar
  deriving DecidableEq, Repr

def Consumer.overflowText (consumer : Consumer) : String :=
  match consumer with
  | .abs => "absolute value too large"
  | .polar => "math range error"

inductive Observation where
  | finiteRadius (word : Nat)
  | positiveInfinity
  | nanClass
  | overflowError (message : String)
  deriving DecidableEq, Repr

/-- The callback represents only a selected finite kernel, with its original words.
    The positive overflow report is distinguished from nonfinite-input infinity. -/
def finish (consumer : Consumer) (kernel : Nat → Nat → Nat) (re im : Nat) :
    Observation :=
  match select re im with
  | .finiteKernel =>
    let radius := kernel re im
    match classify radius with
    | .infinity => .overflowError consumer.overflowText
    | .nan => .nanClass
    | .finite => .finiteRadius radius
  | .positiveInfinity => .positiveInfinity
  | .nanClass => .nanClass

def validInput (bits : Nat) : Bool :=
  let mag := FloatFmod.magnitude bits
  bits < 2^64 && (mag ≤ FloatFmod.infMagnitude || FloatFmod.infMagnitude + 2^51 ≤ mag)

/-- A report from a nonnegative finite-argument hypot kernel is an unsigned
    finite word (including +0) or +∞. With two zero inputs it must be +0.
    This is an admission contract, not proof of the kernel's rounding. -/
def validFiniteReport (re im norm : Nat) : Bool :=
  norm ≤ FloatFmod.infMagnitude &&
    (!(FloatFmod.magnitude re == 0 && FloatFmod.magnitude im == 0) || norm == 0)

def checkedObservation (consumer : Consumer) (re im report : Nat) :
    Option Observation :=
  if !(validInput re && validInput im) then none
  else if select re im == .finiteKernel && !validFiniteReport re im report then none
  else some (finish consumer (fun _ _ => report) re im)

theorem rejectsInvalidInput (consumer : Consumer) (re im report : Nat)
    (h : validInput re = false) : checkedObservation consumer re im report = none := by
  simp [checkedObservation, h]

theorem rejectsInvalidFiniteReport (consumer : Consumer) (re im report : Nat)
    (h : select re im = .finiteKernel) (bad : validFiniteReport re im report = false) :
    checkedObservation consumer re im report = none := by
  by_cases hr : validInput re <;> by_cases hi : validInput im <;>
    simp [checkedObservation, hr, hi, h, bad]

theorem finiteRoute (re im : Nat) (hr : classify re = .finite)
    (hi : classify im = .finite) : select re im = .finiteKernel := by
  simp [select, hr, hi]

theorem infinityDominatesLeft (re im : Nat) (h : classify re = .infinity) :
    select re im = .positiveInfinity := by
  simp [select, h]

theorem infinityDominatesRight (re im : Nat) (h : classify im = .infinity) :
    select re im = .positiveInfinity := by
  cases hr : classify re <;> simp [select, hr, h]

theorem nonfiniteIgnoresKernel (consumer : Consumer) (k₁ k₂ : Nat → Nat → Nat)
    (re im : Nat) (h : select re im ≠ .finiteKernel) :
    finish consumer k₁ re im = finish consumer k₂ re im := by
  cases hr : select re im <;> simp_all [finish]

theorem finiteKernelOverflow (consumer : Consumer) (kernel : Nat → Nat → Nat)
    (re im : Nat) (hr : classify re = .finite) (hi : classify im = .finite)
    (hk : classify (kernel re im) = .infinity) :
    finish consumer kernel re im = .overflowError consumer.overflowText := by
  simp [finish, finiteRoute re im hr hi, hk]

theorem finiteKernelBits (consumer : Consumer) (kernel : Nat → Nat → Nat)
    (re im : Nat) (hr : classify re = .finite) (hi : classify im = .finite)
    (hk : classify (kernel re im) = .finite) :
    finish consumer kernel re im = .finiteRadius (kernel re im) := by
  simp [finish, finiteRoute re im hr hi, hk]

theorem consumersOnlyDifferOnOverflow (kernel : Nat → Nat → Nat)
    (re im : Nat) (h : select re im = .finiteKernel →
      classify (kernel re im) ≠ .infinity) :
    finish .abs kernel re im = finish .polar kernel re im := by
  cases hr : select re im with
  | finiteKernel =>
    have hn := h hr
    cases hk : classify (kernel re im) <;> simp_all [finish]
  | positiveInfinity => simp [finish, hr]
  | nanClass => simp [finish, hr]


open Lean

private def decodeRow (row : Json) : Except String Json := do
  let operation ← row.getObjValAs? String "consumer"
  let consumer ← match operation with
    | "abs" => pure Consumer.abs
    | "polar" => pure Consumer.polar
    | _ => throw "unknown complex radius consumer"
  let re ← row.getObjValAs? Nat "real"
  let im ← row.getObjValAs? Nat "imag"
  let report ← row.getObjValAs? Nat "finite_kernel_report"
  let some observation := checkedObservation consumer re im report
    | throw "inadmissible binary64 radius observation"
  return match observation with
  | .finiteRadius word => .arr #[toJson "finite", toJson word]
  | .positiveInfinity => .arr #[toJson "positive_infinity"]
  | .nanClass => .arr #[toJson "nan"]
  | .overflowError message => .arr #[toJson "OverflowError", toJson message]

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM decodeRow

end MoltPython.Spec.ComplexRadius
