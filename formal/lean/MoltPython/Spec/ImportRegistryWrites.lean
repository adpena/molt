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

/-- Legacy loaders are a separate versioned transition of the same publication
    operation. A failing legacy callback can leave an entry that is moved, not
    rolled back. Metadata is initialized only after successful publication. -/
inductive LegacySchedule where
  | rebind | rebindError | missingEntry | readonlyLoader | metadataError
  deriving DecidableEq, Repr

structure LegacyResult where
  state : State
  events : List String
  outcome : String
  importedMetadata : Bool
  order : List String
  deriving Repr

def legacyTerminal (minor : Nat) (mode : LegacySchedule) : LegacyResult :=
  if minor >= 15 then
    ⟨empty, ["create"], "AttributeError", false, []⟩
  else
    let live := if mode == .rebind || mode == .rebindError then rebind empty else empty
    let loaded := if mode == .missingEntry then live else write live (some .substituted)
    let events := ["ImportWarning", "load"]
    let lateKey := "later"
    let key := "module"
    let loadedOrder := (if (read loaded).isSome then [key] else []) ++ [lateKey]
    match read loaded with
    | none => ⟨loaded, events, "KeyError", false, loadedOrder⟩
    | some published =>
      let current := write (write loaded none) (some published)
      let order := loadedOrder.filter (· != key) ++ [key]
      if mode == .rebindError then ⟨current, events, "marker", false, order⟩
      else
        let metadata := events ++ ["get:__loader__", "set:__loader__", "get:__package__"]
        if mode == .metadataError then ⟨current, metadata, "marker", false, order⟩
        else
          ⟨current, metadata ++ ["get:__name__", "set:__package__", "get:__path__",
            "set:__package__", "get:__spec__", "set:__spec__"], "registry-module", true, order⟩

theorem legacy_failure_preserves_current_entry_without_initializing_metadata :
    (legacyTerminal 14 .rebindError).state.replacement = some .substituted ∧
    (legacyTerminal 14 .rebindError).outcome = "marker" ∧
    (legacyTerminal 14 .rebindError).importedMetadata = false ∧
    (legacyTerminal 14 .rebindError).order = ["later", "module"] := ⟨rfl, rfl, rfl, rfl⟩

theorem legacy_metadata_failure_does_not_rollback :
    (legacyTerminal 14 .metadataError).state.original = some .substituted ∧
    (legacyTerminal 14 .metadataError).outcome = "marker" := ⟨rfl, rfl⟩

theorem removed_legacy_path_never_calls_legacy_loader (mode : LegacySchedule) :
    (legacyTerminal 15 mode).events = ["create"] ∧
    (legacyTerminal 15 mode).state = empty := ⟨rfl, rfl⟩

/-- A selected exact-dict receiver keeps its witness alive through the
    operation. Here the public slot and (optionally) a held test reference
    are its only other owners. This is not a general object-lifetime model. -/
inductive ReceiverPhase where
  | insert | pop | finalSet
  deriving DecidableEq, Repr

def receiverCutoff (phase : ReceiverPhase) : Nat :=
  match phase with
  | .insert => 1
  | .pop => 2
  | .finalSet => 3

def receive (current : State) (phase : ReceiverPhase) (held : Bool)
    (ordinal : Nat) (update : State → Registry → State) : State × List String :=
  let owner := current.active
  let changed := ordinal == receiverCutoff phase
  let selected := if changed then rebind current else current
  let completed := update selected owner
  let effect := if changed then ["switched"] else []
  let retirement := if changed && !held && owner == .original then ["retire-receiver"] else []
  (completed, ["name:" ++ toString ordinal] ++ effect ++ retirement)

def receiverTerminal (phase : ReceiverPhase) (held : Bool) : List String × Bool :=
  let (inserted, begin) := receive empty phase held 1
    (fun state owner => writeAt state owner (some .created))
  -- Only the insertion-switch fixture supplies a value in the new registry.
  let afterExec := if phase == .insert then write inserted (some .created) else inserted
  let poppedValue := read afterExec
  let (popped, during) := receive afterExec phase held 2 (fun state owner => writeAt state owner none)
  let (written, finish) := receive popped phase held 3 (fun state owner => writeAt state owner poppedValue)
  (begin ++ ["exec"] ++ during ++ finish ++ ["name:4"],
    written.replacement == some .created)

theorem insertion_receiver_retires_before_exec :
    (receiverTerminal .insert false).1.take 4 =
      ["name:1", "switched", "retire-receiver", "exec"] := rfl

theorem popped_receiver_retires_before_final_set :
    (receiverTerminal .pop false).1.drop 2 =
      ["name:2", "switched", "retire-receiver", "name:3", "name:4"] ∧
    (receiverTerminal .pop false).2 = true := ⟨rfl, rfl⟩

theorem retired_set_receiver_does_not_redirect_store :
    (receiverTerminal .finalSet false).1.drop 3 =
      ["name:3", "switched", "retire-receiver", "name:4"] ∧
    (receiverTerminal .finalSet false).2 = false := ⟨rfl, rfl⟩

theorem holding_popped_receiver_defers_witness :
    (receiverTerminal .pop true).1.drop 2 = ["name:2", "switched", "name:3", "name:4"] := rfl

/-- Only the caught exception and a separately saved traceback can keep
    this particular suspended loader frame alive. These handles do not own
    the transient registry receiver. -/
inductive TracebackOwner where
  | exceptionField | savedTraceback
  deriving DecidableEq, Repr

inductive TracebackPoint where
  | insertName | exec
  deriving DecidableEq, Repr

def releaseTraceback (owners : List TracebackOwner) (who : TracebackOwner) : List TracebackOwner × List String :=
  let remaining := owners.filter (· != who)
  (remaining, if !owners.isEmpty && remaining.isEmpty then ["retire-module"] else [])

structure TracebackResult where
  atCatch : List String
  afterClear : List String
  final : List String
  registry : State
  deriving Repr

def tracebackTerminal (point : TracebackPoint) (saved : Bool) : TracebackResult :=
  let (before, callback) := match point with
    | .insertName => (empty, "name")
    | .exec => (beforeExec .unchanged, "exec")
  -- The failed name read unwinds the original receiver; an execution error
  -- rebinds later and rolls back only the newly selected public registry.
  let selected := writeAt (rebind before) .original none
  let afterRollback := if point == .exec then write selected none else selected
  let caught := ["init:True", callback, "retire-receiver", "init:False", "caught:original"]
  let owners := if saved then [.exceptionField, .savedTraceback] else [.exceptionField]
  let (remaining, clearEffects) := releaseTraceback owners .exceptionField
  let cleared := caught ++ clearEffects ++ ["clear-done"]
  let (_, dropEffects) := releaseTraceback remaining .savedTraceback
  ⟨caught, cleared, if saved then cleared ++ dropEffects ++ ["drop-done"] else cleared, afterRollback⟩

theorem failed_receiver_does_not_wait_for_caller_traceback_release (point : TracebackPoint) :
    (tracebackTerminal point false).atCatch.drop 2 =
      ["retire-receiver", "init:False", "caught:original"] := by cases point <;> rfl

theorem clear_last_traceback_owner_retires_loader_module (point : TracebackPoint) :
    (tracebackTerminal point false).afterClear.drop 5 =
      ["retire-module", "clear-done"] := by cases point <;> rfl

theorem saved_traceback_defers_retirement_past_clear :
    (tracebackTerminal .exec true).afterClear.drop 5 = ["clear-done"] ∧
    (tracebackTerminal .exec true).final.drop 5 = ["clear-done", "retire-module", "drop-done"] :=
  ⟨rfl, rfl⟩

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

private def legacyRender (label : String) (minor : Nat) (schedule : LegacySchedule) : Json :=
  let r := legacyTerminal minor schedule
  Json.mkObj [("mode", toJson label), ("minor", toJson minor), ("events", toJson r.events),
    ("result", toJson r.outcome),
    ("final", toJson [r.state.original.isSome, r.state.replacement.isSome]),
    ("order", toJson r.order),
    ("metadata", if r.importedMetadata then
      toJson [toJson (schedule != .readonlyLoader), toJson "_molt_legacy", toJson true]
      else Json.null)]

private def row (request : Json) : Except String Json := do
  let label ← request.getObjValAs? String "mode"
  let traceback : Option (TracebackPoint × Bool) := match label with
    | "traceback-name-error" => some (.insertName, false)
    | "traceback-exec-error" => some (.exec, false)
    | "traceback-held-exec-error" => some (.exec, true)
    | _ => none
  if let some (point, saved) := traceback then
    let trace := tracebackTerminal point saved
    return Json.mkObj [("mode", toJson label), ("caught", toJson trace.atCatch),
      ("after_clear", toJson trace.afterClear), ("final", toJson trace.final),
      ("alternate_has_module", toJson trace.registry.replacement.isSome)]
  let receiver : Option (ReceiverPhase × Bool) := match label with
    | "release-insert-receiver" => some (.insert, false)
    | "release-pop-receiver" => some (.pop, false)
    | "release-set-receiver" => some (.finalSet, false)
    | "hold-pop-receiver" => some (.pop, true)
    | _ => none
  if let some (phase, held) := receiver then
    let (events, moved) := receiverTerminal phase held
    return Json.mkObj [("mode", toJson label), ("events", toJson events),
      ("alternate_has_result", toJson moved)]
  let legacyMode : Option LegacySchedule := match label with
    | "legacy-rebind" => some .rebind
    | "legacy-rebind-error" => some .rebindError
    | "legacy-missing-entry" => some .missingEntry
    | "legacy-readonly-loader" => some .readonlyLoader
    | "legacy-metadata-error" => some .metadataError
    | _ => none
  if let some mode := legacyMode then
    let minor ← request.getObjValAs? Nat "minor"
    if minor < 12 || minor > 15 then throw "unsupported CPython minor for legacy loader"
    return legacyRender label minor mode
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
