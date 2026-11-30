/-!
Exact lexical-cell state after the frontend has resolved binding identity.
None in the outer Option means an empty cell, not the Python value None.
-/
set_option autoImplicit false

namespace MoltPython.Spec

inductive CellReadMode where
  | descriptor
  | free
  | owner
  deriving DecidableEq

inductive EmptyCellError where
  | valueError
  | nameError
  | unboundLocalError
  deriving DecidableEq, Repr

def readCell {Value : Type} (mode : CellReadMode) :
    Option Value → Except EmptyCellError Value
  | some value => .ok value
  | none => .error (match mode with
      | .descriptor => .valueError
      | .free => .nameError
      | .owner => .unboundLocalError)

abbrev CellStore (Value : Type) := List (Option Value)

namespace CellStore

variable {Value : Type}

def alloc (store : CellStore Value) (contents : Option Value) : Nat × CellStore Value :=
  (store.length, store ++ [contents])

def read (store : CellStore Value) (location : Nat) : Option (Option Value) :=
  store[location]?

def publish (store : CellStore Value) (location : Nat) (contents : Option Value) :
    Option (CellStore Value) :=
  (store.read location).map fun _ => store.set location contents

/-- Release observes the published store and owns any resulting reentrant writes.
    This starts at the release boundary, not at reference-count eligibility. -/
def publishThenRelease {Observation : Type} (store : CellStore Value) (location : Nat)
    (contents : Option Value)
    (release : Option Value → CellStore Value → CellStore Value × Observation) :
    Option (CellStore Value × Observation) := do
  let previous ← store.read location
  let updated ← store.publish location contents
  return release previous updated

theorem publish_then_release_exact {Observation : Type} (store : CellStore Value)
    (location : Nat) (old current : Option Value) (existsAt : store.read location = some old)
    (release : Option Value → CellStore Value → CellStore Value × Observation) :
    store.publishThenRelease location current release =
      some (release old (store.set location current)) := by
  simp [publishThenRelease, publish, existsAt]

theorem write_visible_at_shared_location (store : CellStore Value)
    (location : Nat) (old current : Option Value) (existsAt : store.read location = some old) :
    (store.publish location current).bind (·.read location) = some current := by
  have h : location < store.length := List.getElem?_eq_some_iff.mp existsAt |>.choose
  rw [publish, existsAt]
  simp [read, h]

theorem write_preserves_distinct_cell (store : CellStore Value)
    (location other : Nat) (old current : Option Value)
    (existsAt : store.read location = some old) (distinct : location ≠ other) :
    (store.publish location current).bind (·.read other) = store.read other := by
  rw [publish, existsAt]
  simp [read, List.getElem?_set_ne distinct]

end CellStore

theorem full_cell_read {Value : Type} (mode : CellReadMode) (value : Value) :
    readCell mode (some value) = .ok value := rfl

end MoltPython.Spec
