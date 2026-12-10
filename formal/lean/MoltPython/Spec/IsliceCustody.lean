import Lean.Data.Json

/-! Bounded sequential islice source custody, after valid constructor admission. -/
set_option autoImplicit false

namespace MoltPython.Spec.IsliceCustody
open Lean

private structure Params where
  stop : Option Nat
  step : Nat
  length : Nat
  failAt : Option Nat

private structure State where
  cursor : Nat
  attempts : Nat
  target : Nat
  openSource : Bool
  deriving Inhabited, Repr, DecidableEq

private inductive Answer where
  | exhausted | callbackError | value (atIndex : Nat)
  deriving DecidableEq, Repr

private def nextTarget (p : Params) (old : Nat) : Nat :=
  p.stop.map (min (old+p.step)) |>.getD (old+p.step)

private def scan (p : Params) : Nat → State → State × Answer
  | 0, s => (s, .exhausted)
  | fuel+1, s =>
    if !s.openSource then (s, .exhausted)
    else
      let skipping := s.cursor < s.target
      if !skipping && (p.stop.any (· ≤ s.cursor)) then
        ({s with openSource := false}, .exhausted)
      else
        let attempted := {s with attempts := s.attempts+1}
        if p.failAt = some s.attempts then
          ({attempted with openSource := false}, .callbackError)
        else if s.cursor ≥ p.length then
          ({attempted with openSource := false}, .exhausted)
        else
          let advanced := {attempted with cursor := s.cursor+1}
          if skipping then scan p fuel advanced
          else ({advanced with target := nextTarget p s.target}, .value s.cursor)

private def step (p : Params) (s : State) : State × Answer :=
  scan p (s.target - s.cursor + 1) s

private theorem closed_state_never_pulls (p : Params) (s : State)
    (closed : s.openSource = false) : step p s = (s, .exhausted) := by
  simp [step, scan, closed]

private theorem callback_error_retires_source (p : Params) (s : State) (fuel : Nat)
    (err : (scan p fuel s).2 = .callbackError) :
    (scan p fuel s).1.openSource = false := by
  induction fuel generalizing s with
  | zero => simp [scan] at err
  | succ fuel ih =>
    by_cases opened : s.openSource = true
    · by_cases stopping : (!(s.cursor < s.target) && p.stop.any (· ≤ s.cursor)) = true
      · simp [scan, opened, stopping] at err
      · by_cases failed : p.failAt = some s.attempts
        · simp [scan, opened, stopping, failed]
        · by_cases done : p.length ≤ s.cursor
          · simp [scan, opened, stopping, failed, done] at err
          · by_cases skipping : s.cursor < s.target
            · simp [scan, opened, failed, done, skipping] at err ⊢
              exact ih _ err
            · simp [scan, opened, failed, done, skipping] at err
              split at err <;> simp at err
    · have closed : s.openSource = false := by cases h : s.openSource <;> simp_all
      simp [scan, closed] at err

private theorem initial_target_past_stop_still_pulls :
    step ⟨some 1, 1, 5, none⟩ ⟨0, 0, 3, true⟩ =
      (⟨3, 3, 3, false⟩, .exhausted) := by decide

private theorem stride_overshoot_clamped (p : Params) (n high : Nat)
    (bound : p.stop = some high) : nextTarget p n ≤ high := by
  simpa [nextTarget, bound] using Nat.min_le_right (n + p.step) high

private def tag : Answer → Int
  | .exhausted => -1
  | .callbackError => -2
  | .value n => Int.ofNat n

private def trace (p : Params) : Nat → State → List (List Int)
  | 0, _ => []
  | fuel+1, s =>
    let (next, out) := step p s
    [tag out, Int.ofNat next.cursor, Int.ofNat next.attempts] :: trace p fuel next

def probe (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size = 5 do throw "expected start, stop, stride, source length and exception attempt"
  let start : Nat ← fromJson? a[0]!
  let stop : Option Nat ← fromJson? a[1]!
  let stride : Nat ← fromJson? a[2]!
  let length : Nat ← fromJson? a[3]!
  let fail : Int ← fromJson? a[4]!
  unless start ≤ 32 && (stop.getD 0) ≤ 32 && stride > 0 && stride ≤ 32 && length ≤ 32 &&
      fail ≥ -1 && fail ≤ 32 do throw "outside bounded admitted iteration model"
  let errorAt := if fail < 0 then none else some fail.toNat
  return toJson (trace ⟨stop, stride, length, errorAt⟩ 8 ⟨0, 0, start, true⟩)

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe
end MoltPython.Spec.IsliceCustody
