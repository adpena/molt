import Lean.Data.Json

namespace HeapReplaceCustody
open Lean

inductive Direction where
  | minRoot | maxRoot
  deriving DecidableEq

inductive Action where
  | regular | exception | clear | clearThenException | replaceChild | append | appendThenException
  deriving DecidableEq

inductive Exit where
  | returnsOld | index | comparator | resized
  deriving DecidableEq, Repr

structure Value where
  name : String
  key : Nat
  deriving DecidableEq, Repr

def compare (direction : Direction) (a b : Value) : Value × Value :=
  match direction with
  | .minRoot => (a,b)
  | .maxRoot => (b,a)

def exit (failed : Bool) (current expected : Nat) : Exit :=
  if failed then .comparator else if current != expected then .resized else .returnsOld

theorem exception_precedes_shape_check (current expected : Nat) :
    exit true current expected = .comparator := rfl

theorem changed_shape_cannot_return_old (current expected : Nat) (h : current ≠ expected) :
    exit false current expected = .resized := by simp [exit,h]

theorem living_shape_can_return_old (current : Nat) :
    exit false current current = .returnsOld := by simp [exit]

theorem direction_reverses_comparison (a b : Value) :
    compare .minRoot a b = (compare .maxRoot a b).swap := rfl

def names (objects : List Value) : List String := objects.map (·.name)

def event (direction : Direction) (a b : Value) (objects : List Value) : Json :=
  let (a', b') := compare direction a b
  toJson [toJson a'.name, toJson b'.name, toJson (names objects)]

def wire (result : Exit) (label : String) : Json :=
  match result with
  | .returnsOld => toJson [toJson "return", toJson "old", toJson true]
  | .index => toJson ["IndexError", "index out of range"]
  | .comparator => toJson ["ValueError", label]
  | .resized => toJson ["RuntimeError", "list changed size during iteration"]

def emit (result : Exit) (label : String) (objects : List Value) (events : List Json) : Json :=
  toJson [wire result label, toJson (names objects), toJson events]

def report (direction : Direction) (action : Action) (shape : Nat := 3) : Json :=
  let (incoming, left, right, replacement, extra, marker) := match direction with
    | .minRoot => (Value.mk "incoming" 9, Value.mk "left" 2, Value.mk "right" 4,
                   Value.mk "replacement" 0, Value.mk "added" 12, "compare failure")
    | .maxRoot => (Value.mk "incoming" 1, Value.mk "left" 6, Value.mk "right" 4,
                   Value.mk "left2" 8, Value.mk "extra" 9, "callback")
  if shape == 0 then emit .index marker [] []
  else if shape == 1 then emit .returnsOld marker [incoming] []
  else
    let installed := [incoming,left,right]
    let first := event direction left right installed
    let live := match action with
      | .clear | .clearThenException => []
      | .append | .appendThenException => installed ++ [extra]
      | .replaceChild => [incoming,replacement,right]
      | _ => installed
    let failed := action == .exception || action == .clearThenException || action == .appendThenException
    match exit failed live.length installed.length, live with
    | .returnsOld, [_,nextLeft,nextRight] =>
      let (a,b) := compare direction left right
      let takeLeft := a.key < b.key
      let chosen := if takeLeft then nextLeft else nextRight
      let swapped := if takeLeft then [chosen,incoming,nextRight] else [chosen,nextLeft,incoming]
      let second := event direction incoming chosen swapped
      let (a',b') := compare direction incoming chosen
      emit .returnsOld marker (if a'.key < b'.key then live else swapped) [first,second]
    | delivery, _ => emit delivery marker live [first]

def run (row : Json) : Except String Json := do
  let [direction, action, shape] ← row.getArr?.map Array.toList
    | throw "heap replace needs direction, callback and shape"
  let dir ← match ← direction.getStr? with
    | "min" => pure Direction.minRoot
    | "max" => pure Direction.maxRoot
    | _ => throw "unknown heap direction"
  let act ← match ← action.getStr? with
    | "regular" => pure Action.regular
    | "exception" => pure Action.exception
    | "clear" => pure Action.clear
    | "clear_then_exception" => pure Action.clearThenException
    | "replace_child" => pure Action.replaceChild
    | "append" => pure Action.append
    | "append_then_exception" => pure Action.appendThenException
    | _ => throw "unknown heap callback"
  let size ← shape.getNat?
  if !([0, 1, 3].contains size) then
    throw "unknown bounded heap shape"
  -- Reject unbenchmarked Cartesian products instead of silently inventing observations.
  let admitted :=
    if dir == .minRoot then
      if size == 3 then act != .appendThenException else act == .regular
    else
      size == 3 && ([.replaceChild, .append, .appendThenException].contains act)
  if !admitted then
    throw "unmodeled heap shape/callback combination"
  pure (report dir act size)

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM run

universe u
variable {α : Type u}

/-- A successful rich comparison releases its result and the two pinned
    operands before the observer reads the live heap length. These functional
    updates stand for effects on the observable heap, not for a refcount model.
    The separate comparator-error path is not simulated by this witness. -/
def retireCompareOperands (initial : List α)
    (releaseResult releaseLeft releaseRight : List α → List α) : List α :=
  releaseRight (releaseLeft (releaseResult initial))

def afterRetirement (expected : Nat) (afterTruth : List α)
    (releaseResult releaseLeft releaseRight : List α → List α) : Exit :=
  exit false (retireCompareOperands afterTruth releaseResult releaseLeft releaseRight).length expected

theorem retirement_resize_stops (expected : Nat) (afterTruth : List α)
    (releaseResult releaseLeft releaseRight : List α → List α)
    (changed : (retireCompareOperands afterTruth releaseResult releaseLeft releaseRight).length ≠ expected) :
    afterRetirement expected afterTruth releaseResult releaseLeft releaseRight = .resized :=
  changed_shape_cannot_return_old _ _ changed

theorem early_recheck_disagrees_on_late_resize (afterTruth : List α)
    (releaseResult releaseLeft releaseRight : List α → List α)
    (changed : (retireCompareOperands afterTruth releaseResult releaseLeft releaseRight).length ≠ afterTruth.length) :
    exit false afterTruth.length afterTruth.length ≠
      afterRetirement afterTruth.length afterTruth releaseResult releaseLeft releaseRight := by
  rw [living_shape_can_return_old, retirement_resize_stops _ _ _ _ _ changed]
  decide

theorem matched_length_permits_sifting_no_matter_which_slot_changed
    (expected : Nat) (afterTruth : List α)
    (releaseResult releaseLeft releaseRight : List α → List α)
    (matched : (retireCompareOperands afterTruth releaseResult releaseLeft releaseRight).length = expected) :
    afterRetirement expected afterTruth releaseResult releaseLeft releaseRight = .returnsOld := by
  simp [afterRetirement, exit, matched]

def retirementDiagnostics : List (List Nat × Exit) :=
  let initial := [8, 2, 3]
  let effectSets : List ((List Nat → List Nat) × (List Nat → List Nat) × (List Nat → List Nat)) :=
    [(id, id, id), ((· ++ [40]), id, id), (id, (· ++ [50]), id)]
  effectSets.map fun (result, left, right) =>
    (retireCompareOperands initial result left right, afterRetirement 3 initial result left right)

/-- Exact bounded rich-result witness for the successful min comparison in
    the retirement regression. Direct comparison failure and max heaps are
    distinct protocols and are deliberately not admitted by this entry. -/
def retirementWitness (kind : String) : Except String Json := do
  let (res, lhs) : (List Nat → List Nat) × (List Nat → List Nat) ←
    match kind with
    | "none" => pure (id, id)
    | "result" => pure ((· ++ [40]), id)
    | "child" => pure (id, (· ++ [50]))
    | _ => throw "unknown heap retirement effect"
  let afterTruth : List Nat := [8, 2, 3]
  let live := retireCompareOperands afterTruth res lhs id
  let stages := toJson (["result", "left", "right"] : List String)
  match afterRetirement 3 afterTruth res lhs id, live with
  | .returnsOld, [incoming, left, right] =>
    pure (toJson [toJson [toJson "return", toJson (1 : Nat)],
                  toJson [left, incoming, right], stages])
  | .resized, _ =>
    pure (toJson [toJson ["RuntimeError", "list changed size during iteration"],
                  toJson live, stages])
  | _, _ => throw "inconsistent bounded heap retirement observation"

def retirementOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun x => x.getStr? >>= retirementWitness

end HeapReplaceCustody
