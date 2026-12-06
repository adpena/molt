import Lean.Data.Json

set_option autoImplicit false

namespace MoltPython.Spec.ImportRegistryWrites

/-- One cached name and two distinct ordinary dict objects. No custom mapping,
    reentrant spec-name callback, reload, or multi-module publication is modeled. -/
inductive Registry where
  | original | replacement
  deriving DecidableEq, Repr

inductive Value where
  | created | substituted
  deriving DecidableEq, Repr

structure State where
  active : Registry
  original : Option Value
  replacement : Option Value
  deriving DecidableEq, Repr

def empty : State := ⟨.original, none, none⟩

def read (state : State) : Option Value :=
  match state.active with
  | .original => state.original
  | .replacement => state.replacement

def write (state : State) (value : Option Value) : State :=
  match state.active with
  | .original => {state with original := value}
  | .replacement => {state with replacement := value}

def rebind (state : State) : State :=
  {state with active := .replacement}

inductive Schedule where
  | unchanged | createRebind | execRebind | execRebindError
  deriving DecidableEq, Repr

def beforeExec (schedule : Schedule) : State :=
  write (if schedule == .createRebind then rebind empty else empty) (some .created)

def afterCallback (schedule : Schedule) : State :=
  let current := beforeExec schedule
  if schedule == .execRebind || schedule == .execRebindError then
    write (rebind current) (some .substituted)
  else current

def failure (schedule : Schedule) : Bool := schedule == .execRebindError

def terminal (schedule : Schedule) : State × Option Value :=
  let current := afterCallback schedule
  if failure schedule then (write current none, none)
  else
    let value := read current
    (write (write current none) value, value)

theorem creation_uses_then_current_registry :
    (beforeExec .createRebind).original = none ∧
    (beforeExec .createRebind).replacement = some .created := ⟨rfl, rfl⟩

theorem success_reads_the_registry_after_execution :
    (terminal .execRebind).2 = some .substituted := rfl

theorem failure_leaves_old_registry_and_rolls_back_active_slot :
    (terminal .execRebindError).1.original = some .created ∧
    (terminal .execRebindError).1.replacement = none := ⟨rfl, rfl⟩

open Lean

private def render (label : String) (schedule : Schedule) : Json :=
  let entry := beforeExec schedule
  let (last, returnValue) := terminal schedule
  let events := [Json.arr #[toJson "find", toJson true],
    Json.arr #[toJson "create", toJson true, toJson false, toJson false],
    Json.arr #[toJson "exec", toJson (entry.active == .original),
      toJson (entry.original == some .created), toJson (entry.replacement == some .created)]]
  let outcome := if failure schedule then Json.arr #[toJson "error", toJson true]
    else Json.arr #[toJson "return", toJson (returnValue == some .created),
      toJson (returnValue == some .substituted)]
  Json.mkObj [("mode", toJson label), ("events", toJson events), ("result", outcome),
    ("final", toJson [last.active == .replacement, last.original == some .created,
      last.replacement == some .created, last.replacement == some .substituted])]

private def row (request : Json) : Except String Json := do
  let label ← request.getObjValAs? String "mode"
  let schedule ← match label with
    | "unchanged" => pure Schedule.unchanged
    | "create-rebind" => pure Schedule.createRebind
    | "exec-rebind" => pure Schedule.execRebind
    | "exec-rebind-error" => pure Schedule.execRebindError
    | _ => throw "unsupported import registry write schedule"
  return render label schedule

def outputs (rows : List Json) : Except String (List Json) := rows.mapM row

end MoltPython.Spec.ImportRegistryWrites
