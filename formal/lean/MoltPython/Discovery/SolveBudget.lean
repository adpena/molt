import Lean

set_option autoImplicit false

namespace MoltPython.Discovery.SolveBudget

/-- A failed budget is not a stable state. The final unchanged sweep costs one check. -/
def checkedSolve {α : Type} [DecidableEq α] (step : α → α) : Nat → α → Option α
  | 0, _ => none
  | fuel + 1, state =>
    let next := step state
    if next = state then some state else checkedSolve step fuel next

theorem success_stops_at_fixed_point {α : Type} [DecidableEq α] (step : α → α)
    (fuel : Nat) (initial fixed : α)
    (passed : checkedSolve step fuel initial = some fixed) : step fixed = fixed := by
  induction fuel generalizing initial with
  | zero => simp [checkedSolve] at passed
  | succ n ih =>
    by_cases unchanged : step initial = initial
    · have eq : initial = fixed := by simpa [checkedSolve, unchanged] using passed
      simpa [eq] using unchanged
    · exact ih (step initial) (by simpa [checkedSolve, unchanged] using passed)

/-- This is a contract on semantic state, not on a result allocator or observed IDs.
    Each unequal solver sweep must increase a natural-valued finite-height rank. -/
theorem sufficient_checked_fuel {α : Type} [DecidableEq α] (step : α → α)
    (rank : α → Nat) (bound : Nat)
    (bounded : ∀ s, rank s ≤ bound)
    (progress : ∀ s, step s ≠ s → rank s < rank (step s))
    (fuel : Nat) (initial : α)
    (enough : bound < rank initial + fuel) :
    ∃ fixed, checkedSolve step fuel initial = some fixed := by
  induction fuel generalizing initial with
  | zero =>
    have h := bounded initial
    omega
  | succ n ih =>
    by_cases unchanged : step initial = initial
    · exact ⟨initial, by simp [checkedSolve, unchanged]⟩
    · have growing := progress initial unchanged
      have enoughNext : bound < rank (step initial) + n := by omega
      obtain ⟨fixed, done⟩ := ih (step initial) enoughNext
      exact ⟨fixed, by simpa [checkedSolve, unchanged] using done⟩

theorem remaining_height_plus_final_check {α : Type} [DecidableEq α] (step : α → α)
    (rank : α → Nat) (bound : Nat) (initial : α)
    (bounded : ∀ s, rank s ≤ bound)
    (progress : ∀ s, step s ≠ s → rank s < rank (step s)) :
    ∃ fixed, checkedSolve step (bound - rank initial + 1) initial = some fixed :=
  sufficient_checked_fuel step rank bound bounded progress _ initial (by omega)

/-- A warm seed can converge to the same least solution as a cold seed only
    when it starts below that reference and transfer preserves the order. -/
theorem success_below_fixed_reference {α : Type} [DecidableEq α] (step : α → α)
    (below : α → α → Prop)
    (monotonic : ∀ x y, below x y → below (step x) (step y))
    (fuel : Nat) (initial found reference : α)
    (seed : below initial reference) (stableReference : step reference = reference)
    (passed : checkedSolve step fuel initial = some found) : below found reference := by
  induction fuel generalizing initial with
  | zero => simp [checkedSolve] at passed
  | succ n ih =>
    by_cases unchanged : step initial = initial
    · have eq : initial = found := by simpa [checkedSolve, unchanged] using passed
      simpa [eq] using seed
    · have nextSeed : below (step initial) reference := by
        simpa [stableReference] using monotonic initial reference seed
      exact ih (step initial) nextSeed (by simpa [checkedSolve, unchanged] using passed)

private def advanceCounter (n : Nat) : Nat := min 64 (n + 1)

theorem final_check_requires_an_extra_round :
    checkedSolve advanceCounter 64 0 = none ∧
    checkedSolve advanceCounter 65 0 = some 64 := by decide

theorem oscillation_is_not_success : checkedSolve Bool.not 64 false = none := by decide

end MoltPython.Discovery.SolveBudget
