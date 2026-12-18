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

/-! Function closure construction and code publication after argument binding.
Raw tuple reads have already resolved backing storage. They do not run Python
sequence overrides. Audit/warning outcomes are supplied after any external
callbacks; this layer does not model callback reentrancy. -/
namespace FunctionClosure

inductive Capture where
  | cell (id : Nat)
  | other
  deriving DecidableEq, Repr

inductive ClosureArg where
  | absent
  | nonTuple
  | tupleStorage (identity : Nat) (captures : List Capture)
  deriving DecidableEq, Repr

inductive AdmissionError where
  | tupleRequired
  | noneOrTupleRequired
  | wrongArity (expected actual : Nat)
  | notCell
  deriving DecidableEq, Repr

def captureId : Capture → Except AdmissionError Nat
  | .cell id => .ok id
  | .other => .error .notCell

def admit (freevars : Nat) : ClosureArg → Except AdmissionError (Option (Nat × List Nat))
  | .absent => if freevars = 0 then .ok none else .error .tupleRequired
  | .nonTuple => .error .noneOrTupleRequired
  | .tupleStorage identity captures =>
      if freevars = captures.length then
        (captures.mapM captureId).map fun ids => some (identity, ids)
      else .error (.wrongArity freevars captures.length)

theorem wrong_arity_precedes_member_check (freevars identity : Nat) (captures : List Capture)
    (h : freevars ≠ captures.length) :
    admit freevars (.tupleStorage identity captures) = .error (.wrongArity freevars captures.length) := by
  simp [admit, h]

theorem empty_tuple_not_absent (identity : Nat) :
    admit 0 (.tupleStorage identity []) ≠ admit 0 .absent := by
  intro h
  change Except.ok (some (identity, [])) = Except.ok none at h
  cases h

/-- Preserve all three CPython bits independently. The reference may observe
    arbitrary CodeType/co_flags inputs; Molt's AOT admission policy is separate. -/
structure CodeKind where
  generator : Bool
  coroutine : Bool
  asyncGenerator : Bool
  deriving DecidableEq, Repr

def CodeKind.fromFlags (flags : Nat) : CodeKind :=
  ⟨flags.testBit 5, flags.testBit 7, flags.testBit 9⟩

structure CodeRef where
  id : Nat
  freevars : Nat
  kind : CodeKind
  deriving DecidableEq, Repr

structure FunctionState where
  code : CodeRef
  closure : Option (Nat × List Nat)
  globalsId : Nat
  defaultsId : Option Nat
  kwdefaultsId : Option Nat
  deriving DecidableEq, Repr

inductive ReplacementError (Token : Type) where
  | notCode
  | auditError (token : Token)
  | arityMismatch (expected actual : Nat)
  | warningError (token : Token)
  deriving DecidableEq, Repr

def closureSize (f : FunctionState) : Nat := (f.closure.map (·.2.length)).getD 0

def replacementAdmission {Token : Type}
    (warnOnKindChange : Bool) (f : FunctionState) (code : Option CodeRef)
    (audit warning : Except Token Unit) : Except (ReplacementError Token) CodeRef :=
  match code, audit with
  | none, _ => .error .notCode
  | some _, .error token => .error (.auditError token)
  | some proposed, .ok () =>
    if proposed.freevars ≠ closureSize f then
      .error (.arityMismatch (closureSize f) proposed.freevars)
    else if warnOnKindChange && proposed.kind ≠ f.code.kind then
      match warning with
      | .error token => .error (.warningError token)
      | .ok () => .ok proposed
    else .ok proposed

def replaceCode {Token : Type}
    (warnOnKindChange : Bool) (f : FunctionState) (code : Option CodeRef)
    (audit warning : Except Token Unit) : Except (ReplacementError Token) FunctionState :=
  (replacementAdmission warnOnKindChange f code audit warning).map fun next =>
    { f with code := next }

theorem replace_preserves_storage {Token : Type} (warn : Bool) (f published : FunctionState)
    (candidate : Option CodeRef) (a w : Except Token Unit)
    (h : replaceCode warn f candidate a w = .ok published) :
    published.closure = f.closure ∧ published.globalsId = f.globalsId ∧
      published.defaultsId = f.defaultsId ∧ published.kwdefaultsId = f.kwdefaultsId := by
  unfold replaceCode at h
  cases hr : replacementAdmission warn f candidate a w with
  | error e => simp [hr, Except.map] at h
  | ok next =>
    simp [hr, Except.map] at h
    subst published
    simp

theorem audit_precedes_arity {Token : Type} (warn : Bool) (f : FunctionState) (code : CodeRef)
    (token : Token) (w : Except Token Unit) :
    replaceCode warn f (some code) (.error token) w = .error (.auditError token) := by
  rfl

end FunctionClosure

end MoltPython.Spec
