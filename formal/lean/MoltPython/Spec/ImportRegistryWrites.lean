import Lean.Data.Json

set_option autoImplicit false

namespace MoltPython.Spec.ImportRegistryWrites

/-- One cached name and two distinct ordinary dict objects. No custom mapping,
    custom key hashing, reload, or multi-module publication is modeled. -/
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

def readAt (state : State) (owner : Registry) : Option Value :=
  match owner with
  | .original => state.original
  | .replacement => state.replacement

def writeAt (state : State) (owner : Registry) (value : Option Value) : State :=
  match owner with
  | .original => {state with original := value}
  | .replacement => {state with replacement := value}

def read (state : State) : Option Value := readAt state state.active

def write (state : State) (value : Option Value) : State :=
  writeAt state state.active value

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

/-- A callback on spec.name may rebind the live dict after the expression
    has already captured its receiver. An insertion name failure is before
    the loader's rollback handler. A replaced local may retire after pop;
    general finalizer liveness and custom mappings are outside the model. -/
inductive NameSchedule where
  | insertError | insertSwitch | popSwitch | setSwitch
  | retainCreated | replaceCreated | retireRebind
  deriving DecidableEq, Repr

def retiresCreated (mode : NameSchedule) : Bool :=
  mode == .replaceCreated || mode == .retireRebind

/-- The popped value becomes the current local before the next dict is chosen. -/
def afterLocalAssignment (mode : NameSchedule) (popped : State) : State :=
  if mode == .retireRebind then rebind popped else popped

def nameTerminal (mode : NameSchedule) : State × String × Nat :=
  let insertReceiver := empty.active
  if mode == .insertError then
    (writeAt empty insertReceiver (some .substituted), "original-error", 1)
  else
    let inserted := writeAt (if mode == .insertSwitch then rebind empty else empty)
      insertReceiver (some .created)
    let afterExec := if retiresCreated mode then write inserted (some .substituted) else inserted
    let popReceiver := afterExec.active
    let atPop := if mode == .popSwitch then rebind afterExec else afterExec
    match readAt atPop popReceiver with
    | none => (atPop, "KeyError", 2)
    | some value =>
      let popped := writeAt atPop popReceiver none
      let afterAssignment := afterLocalAssignment mode popped
      let setReceiver := afterAssignment.active
      let atSet := if mode == .setSwitch then rebind afterAssignment else afterAssignment
      let returnLabel := if retiresCreated mode && value == .substituted then
        "replacement" else "module"
      (writeAt atSet setReceiver (some value), returnLabel, 4)

theorem insert_name_error_preserves_callback_write :
    (nameTerminal .insertError).1.original = some .substituted := rfl

theorem pop_reads_captured_receiver_but_set_uses_new_registry :
    (nameTerminal .popSwitch).1.original = none ∧
    (nameTerminal .popSwitch).1.replacement = some .created := ⟨rfl, rfl⟩

theorem set_receiver_is_captured_before_name_callback :
    (nameTerminal .setSwitch).1.original = some .created ∧
    (nameTerminal .setSwitch).1.replacement = none := ⟨rfl, rfl⟩

theorem reentrant_local_retirement_changes_set_receiver :
    (nameTerminal .retireRebind).1.original = none ∧
    (nameTerminal .retireRebind).1.replacement = some .substituted := ⟨rfl, rfl⟩

theorem replacing_created_without_rebind_keeps_original_receiver :
    (nameTerminal .replaceCreated).1.original = some .substituted ∧
    (nameTerminal .replaceCreated).1.replacement = none := ⟨rfl, rfl⟩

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

private def nameRender (label : String) (mode : NameSchedule) : Json :=
  let (state, result, count) := nameTerminal mode
  let event (n : Nat) := "name:" ++ toString n
  let events := ["initializing:True", event 1] ++
    (if count == 1 then [] else ["exec", event 2]) ++
    (if count == 4 then (if retiresCreated mode then ["release-created"] else []) ++
      [event 3, event 4] else []) ++ ["initializing:False"]
  let slot : Option Value → String
    | none => "missing"
    | some .created => "module"
    | some .substituted => if retiresCreated mode then "replacement" else "prior"
  Json.mkObj [("mode", toJson label), ("events", toJson events),
    ("result", toJson result), ("final", toJson [slot state.original, slot state.replacement])]

private def row (request : Json) : Except String Json := do
  let label ← request.getObjValAs? String "mode"
  let nameMode : Option NameSchedule := match label with
    | "insert-name-error" => some .insertError
    | "insert-switch" => some .insertSwitch
    | "pop-switch" => some .popSwitch
    | "set-switch" => some .setSwitch
    | "retain-created" => some .retainCreated
    | "replace-created" => some .replaceCreated
    | "retire-rebind" => some .retireRebind
    | _ => none
  if let some mode := nameMode then
    return nameRender label mode
  let schedule ← match label with
    | "unchanged" => pure Schedule.unchanged
    | "create-rebind" => pure Schedule.createRebind
    | "exec-rebind" => pure Schedule.execRebind
    | "exec-rebind-error" => pure Schedule.execRebindError
    | _ => throw "unsupported import registry write schedule"
  return render label schedule

def outputs (rows : List Json) : Except String (List Json) := rows.mapM row

end MoltPython.Spec.ImportRegistryWrites
