import Lean.Data.Json

set_option autoImplicit false

namespace MoltPython.Spec.IndexConversion
open Lean

inductive Argument where
  | immediate (value : Int)
  | callback (value : Int)
  | missing
  | nonInt
  | raises
  deriving Repr, DecidableEq

inductive Failure where
  | missing
  | nonInt
  | raises
  deriving Repr, DecidableEq

def decode (j : Json) : Except String Argument := do
  let mode ← j.getObjValAs? String "mode"
  let value ← j.getObjValAs? Int "value"
  match mode with
  | "int" => pure (.immediate value)
  | "bool" =>
    if value == 0 || value == 1 then pure (.immediate value)
    else throw "unsupported bool argument"
  | "index" => pure (.callback value)
  | "none" => pure .missing
  | "bad-return" => pure .nonInt
  | "raise" => pure .raises
  | _ => throw "unsupported index argument"

/-- Each visited protocol method is observed exactly once and in positional order.
    This stage is independent of whether a consumer already knows its final value. -/
def project : List Argument → Nat → List Nat × Except Failure (List Int)
  | [], _ => ([], .ok [])
  | .missing :: _, _ => ([], .error .missing)
  | .nonInt :: _, i => ([i], .error .nonInt)
  | .raises :: _, i => ([i], .error .raises)
  | .immediate n :: xs, i =>
    let (trace, result) := project xs (i + 1)
    (trace, result.map (n :: ·))
  | .callback n :: xs, i =>
    let (trace, result) := project xs (i + 1)
    (i :: trace, result.map (n :: ·))

theorem callback_position_is_observable (xs : List Argument) (i : Nat) (n : Int) :
    (project (.callback n :: xs) i).1 = i :: (project xs (i + 1)).1 := rfl

theorem callback_failure_does_not_observe_suffix (xs : List Argument) (i : Nat) :
    project (.raises :: xs) i = ([i], .error .raises) := rfl

theorem immediate_prefix_does_not_hide_failure (xs : List Argument) (i : Nat) (n : Int) :
    project (.immediate n :: .raises :: xs) i = ([i + 1], .error .raises) := rfl

theorem all_immediate (xs : List Int) (i : Nat) :
    project (xs.map Argument.immediate) i = ([], .ok xs) := by
  induction xs generalizing i with
  | nil => rfl
  | cons n xs ih => simp [project, ih, Except.map]

end MoltPython.Spec.IndexConversion
