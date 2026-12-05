import MoltPython.Spec.CombinatorialSelection

namespace MoltPython.Spec.Factorial

/-- Exact arithmetic shared with the full-ordering case of exact integer perm. -/
def factorial (n : Nat) : Nat := CombinatorialSelection.falling n n

theorem factorial_zero : factorial 0 = 1 := rfl

theorem factorial_succ (n : Nat) : factorial (n + 1) = (n + 1) * factorial n := by
  simp [factorial, CombinatorialSelection.falling]

theorem factorial_pos (n : Nat) : 0 < factorial n :=
  CombinatorialSelection.falling_pos (Nat.le_refl n)

inductive Result where
  | value (n : Nat)
  | negative
  | tooLarge
  deriving Repr, DecidableEq

/-- Exact built-in integer semantics after object admission.
`longMax` is the nonnegative maximum of the reference's C long. The model
describes the successful arithmetic without modeling allocation failure. -/
def eval (longMax : Nat) (n : Int) : Result :=
  if n < 0 then .negative
  else if (longMax : Int) < n then .tooLarge
  else .value (factorial n.toNat)

theorem eval_negative (longMax : Nat) {n : Int} (h : n < 0) :
    eval longMax n = .negative := by
  simp [eval, h]

theorem eval_overflow (longMax : Nat) {n : Int} (h : (longMax : Int) < n) :
    eval longMax n = .tooLarge := by
  have hn : ¬n < 0 := by omega
  simp [eval, hn, h]

theorem eval_success (longMax n : Nat) (h : n ≤ longMax) :
    eval longMax n = .value (factorial n) := by
  have h' : ¬(longMax : Int) < (n : Int) := by omega
  simp [eval, h']

theorem eval_value_positive {longMax : Nat} {n : Int} {r : Nat}
    (h : eval longMax n = .value r) : 0 < r := by
  unfold eval at h
  split at h
  · cases h
  · split at h
    · cases h
    · cases h
      exact factorial_pos n.toNat

open Lean (Json)

def lp64LongMax : Nat := 2^63 - 1

/-- Bound JSON magnitudes and return only inexpensive success cases or
immediate LP64 domain errors. Reject the untested gap [257, LONG_MAX]. -/
def supported (n : Int) : Bool :=
  decide (n.natAbs < 2^256 ∧ (n ≤ 256 ∨ (lp64LongMax : Int) < n))

private def errorResult (name message : String) : Json :=
  Json.mkObj [("raise", .str name), ("message", .str message)]

private def encode : Result → Json
  | .value n => Json.mkObj [("return", Lean.toJson n)]
  | .negative => errorResult "ValueError" "factorial() not defined for negative values"
  | .tooLarge => errorResult "OverflowError" s!"factorial() argument should not exceed {lp64LongMax}"

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun input => do
    let n ← input.getInt?
    if supported n then pure (encode (eval lp64LongMax n))
    else throw "factorial outside LP64 replay domain"

end MoltPython.Spec.Factorial
