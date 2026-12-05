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

/-- Each sweep returns the next solver state plus transient emission data.  Only
    the data belonging to the final unchanged sweep may be published. -/
def settledProjection {α χ β : Type} [DecidableEq α]
    (sweep : α → α × χ) (project : α → χ → β) : Nat → α → Option (α × β)
  | 0, _ => none
  | fuel + 1, state =>
    let receipt := sweep state
    if receipt.1 = state then some (state, project state receipt.2)
    else settledProjection sweep project fuel receipt.1

/-- Reference schedule evaluates projection eagerly after each sweep.  Emitted
    rows are not inputs to later sweeps.  This is essential: use this model only
    for projections that leave the solver state and other live inputs untouched. -/
def eagerProjection {α χ β : Type} [DecidableEq α]
    (sweep : α → α × χ) (project : α → χ → β) : Nat → α → Option (α × β)
  | 0, _ => none
  | fuel + 1, state =>
    let receipt := sweep state
    let rows := project receipt.1 receipt.2
    if receipt.1 = state then some (receipt.1, rows)
    else eagerProjection sweep project fuel receipt.1

/-- Removing the provisional projections leaves exact returned state and
    ordered output equal, including refusal on an exhausted budget. -/
theorem discard_provisional_projections {α χ β : Type} [DecidableEq α]
    (sweep : α → α × χ) (project : α → χ → β) (fuel : Nat) (state : α) :
    settledProjection sweep project fuel state = eagerProjection sweep project fuel state := by
  induction fuel generalizing state with
  | zero => rfl
  | succ n ih =>
    by_cases h : (sweep state).1 = state
    · simp [settledProjection, eagerProjection, h]
    · simp [settledProjection, eagerProjection, h, ih]

/-- Ignoring the rows gives the existing checked solve, so the same last
    equality check and same budget/refusal still apply. -/
theorem settled_projection_same_solve {α χ β : Type} [DecidableEq α]
    (sweep : α → α × χ) (project : α → χ → β) (fuel : Nat) (state : α) :
    (settledProjection sweep project fuel state).map Prod.fst =
      checkedSolve (fun s => (sweep s).1) fuel state := by
  induction fuel generalizing state with
  | zero => rfl
  | succ n ih =>
    by_cases h : (sweep state).1 = state
    · simp [settledProjection, checkedSolve, h]
    · simp [settledProjection, checkedSolve, h, ih]

/-- Synthetic ordered rows show why one must keep the last unchanged sweep,
    not the first empty output or the rows from the last changing state. -/
theorem settled_projection_keeps_last_ordered_rows :
    let sweep := fun n : Nat => (min 64 (n + 1), [n, n + 1, n])
    settledProjection sweep (fun _ rows => rows) 64 0 = none ∧
    settledProjection sweep (fun _ rows => rows) 65 0 = some (64, [64, 65, 64]) := by
  decide

private def advanceCounter (n : Nat) : Nat := min 64 (n + 1)

theorem final_check_requires_an_extra_round :
    checkedSolve advanceCounter 64 0 = none ∧
    checkedSolve advanceCounter 65 0 = some 64 := by decide

theorem oscillation_is_not_success : checkedSolve Bool.not 64 false = none := by decide

/-- A local pause retains semantic transfer state, not a publishable scan.
    Only a full unchanged sweep yields a settled state and its rows. -/
inductive SweepChunk (α β : Type) where
  | pending (cursor : α)
  | settled (value : α × β)
  deriving DecidableEq

/-- Continue from a private cursor. This model requires the same total sweep,
    input revision, and all mutable transfer state across both chunks. -/
def runChunk {α χ β : Type} [DecidableEq α]
    (sweep : α → α × χ) (project : α → χ → β) : Nat → α → SweepChunk α β
  | 0, cursor => .pending cursor
  | fuel + 1, state =>
    let receipt := sweep state
    if receipt.1 = state then .settled (state, project state receipt.2)
    else runChunk sweep project fuel receipt.1

def resumeChunk {α χ β : Type} [DecidableEq α]
    (sweep : α → α × χ) (project : α → χ → β) (fuel : Nat) :
    SweepChunk α β → SweepChunk α β
  | .pending cursor => runChunk sweep project fuel cursor
  | .settled value => .settled value

def publishChunk {α β : Type} : SweepChunk α β → Option (α × β)
  | .pending _ => none
  | .settled value => some value

theorem publish_chunk_eq_settled_projection {α χ β : Type} [DecidableEq α]
    (sweep : α → α × χ) (project : α → χ → β) (fuel : Nat) (state : α) :
    publishChunk (runChunk sweep project fuel state) = settledProjection sweep project fuel state := by
  induction fuel generalizing state with
  | zero => rfl
  | succ n ih =>
    by_cases h : (sweep state).1 = state
    · simp [publishChunk, runChunk, settledProjection, h]
    · simp [runChunk, settledProjection, h, ih]

theorem resume_chunks_eq_one_shot {α χ β : Type} [DecidableEq α]
    (sweep : α → α × χ) (project : α → χ → β) (first remaining : Nat) (initial : α) :
    resumeChunk sweep project remaining (runChunk sweep project first initial) =
      runChunk sweep project (first + remaining) initial := by
  induction first generalizing initial with
  | zero => simp [runChunk, resumeChunk]
  | succ n ih =>
    rw [Nat.succ_add]
    by_cases h : (sweep initial).1 = initial
    · simp [runChunk, resumeChunk, h]
    · simp [runChunk, h, ih]

end MoltPython.Discovery.SolveBudget
