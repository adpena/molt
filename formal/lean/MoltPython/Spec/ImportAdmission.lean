import Lean.Data.Json

open Lean

/- Bounded reference for a missing public dotted child.
   Intentionally excludes an already-initializing child, arbitrary registry callbacks,
   audit, relative name conversion, and concurrent ownership. Lock events record requests, not ownership. -/
namespace MoltImportAdmission

inductive Epoch where
  | before315 | since315
  deriving DecidableEq, Repr

inductive Parent where
  | ready | loads | publishesChild | refuses
  deriving DecidableEq, Repr

inductive Event where
  | requestParentLock | findParent | execParent | requestChildLock | findChild | execChild
  | removeParent
  deriving DecidableEq, Repr

inductive Outcome where
  | loaded | published | parentFailure
  deriving DecidableEq, Repr

def parentEffects : Parent → List Event
  | .ready => []
  | .refuses => [.requestParentLock, .findParent]
  | _ => [.requestParentLock, .findParent, .execParent]

def childEffects : Parent → List Event
  | .ready | .loads => [.findChild, .execChild]
  | _ => []

def outcome : Parent → Outcome
  | .ready | .loads => .loaded
  | .publishesChild => .published
  | .refuses => .parentFailure

def admission (epoch : Epoch) (p : Parent) : List Event :=
  match epoch with
  | .before315 => .requestChildLock :: (parentEffects p ++ childEffects p)
  | .since315 => parentEffects p ++
      (if p = .refuses then [] else .requestChildLock :: childEffects p)

theorem parent_failure_no_child_finder (epoch : Epoch) :
    Event.findChild ∉ admission epoch .refuses := by
  cases epoch <;> decide

theorem no_child_lock_request_on_modern_parent_failure :
    Event.requestChildLock ∉ admission .since315 .refuses := by decide

theorem published_child_never_executes (epoch : Epoch) :
    Event.execChild ∉ admission epoch .publishesChild := by
  cases epoch <;> decide

theorem child_finder_requires_prior_child_lock_request (epoch : Epoch) (p : Parent) :
    Event.findChild ∈ admission epoch p →
      ∃ before between after, admission epoch p =
        before ++ Event.requestChildLock :: between ++ Event.findChild :: after := by
  cases epoch <;> cases p <;> simp [admission, parentEffects, childEffects] <;>
    first
      | exact ⟨[], [], [.execChild], rfl⟩
      | exact ⟨[], [.requestParentLock, .findParent, .execParent], [.execChild], rfl⟩
      | exact ⟨[.requestParentLock, .findParent, .execParent], [], [.execChild], rfl⟩

def renderEvent : Event → String
  | .requestParentLock => "lock:parent"
  | .findParent => "find:parent"
  | .execParent => "exec:parent"
  | .requestChildLock => "lock:child"
  | .findChild => "find:child"
  | .execChild => "exec:child"
  | .removeParent => "remove:parent"

/- When the second child registry lookup removes a parent that pre-resolution
   loaded, the locked fallback must observe the removal and reload. The older
   route has not loaded a parent at that lookup, so the callback is a no-op.
   This case starts cold and assumes ordinary parent and child loaders. -/
def admissionWithParentDrop (epoch : Epoch) (drop : Bool) : List Event :=
  match epoch, drop with
  | .since315, true =>
    parentEffects .loads ++
      (Event.requestChildLock :: Event.removeParent :: parentEffects .loads) ++
      childEffects .loads
  | _, _ => admission epoch .loads

theorem parent_drop_unchanged_before_315 (drop : Bool) :
    admissionWithParentDrop .before315 drop = admission .before315 .loads := by
  cases drop <;> rfl

theorem modern_parent_drop_reloads_before_child_finder :
    admissionWithParentDrop .since315 true =
      [.requestParentLock, .findParent, .execParent, .requestChildLock,
       .removeParent, .requestParentLock, .findParent, .execParent, .findChild, .execChild] := by
  rfl

def observedRegistryEffects (events : List Event) : List String :=
  (events.filter (fun e => e != .requestParentLock && e != .requestChildLock)).map renderEvent

def registryOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => do
    let minor ← row.getObjValAs? Nat "minor"
    let drop ← row.getObjValAs? Bool "drop_parent"
    if ![12, 13, 14, 15].contains minor then
      throw "unsupported dotted import version"
    let epoch := if minor == 15 then Epoch.since315 else Epoch.before315
    pure (toJson (observedRegistryEffects (admissionWithParentDrop epoch drop)))

def renderOutcome : Outcome → String
  | .loaded => "registered"
  | .published => "supplied"
  | .parentFailure => "parent refused"

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => do
    let minor ← row.getObjValAs? Nat "minor"
    let scenario ← row.getObjValAs? String "scenario"
    if ![12, 13, 14, 15].contains minor then
      throw "unsupported dotted import version"
    let p ← match scenario with
      | "warm_parent" => pure Parent.ready
      | "ordinary" => pure Parent.loads
      | "publish_child" => pure Parent.publishesChild
      | "parent_error" => pure Parent.refuses
      | _ => throw "unsupported dotted import parent scenario"
    let epoch := if minor == 15 then Epoch.since315 else Epoch.before315
    let result := match outcome p with
      | .parentFailure => toJson (["RuntimeError", renderOutcome (outcome p)] : List String)
      | other => toJson (renderOutcome other)
    pure (Json.mkObj [("events", toJson ((admission epoch p).map renderEvent)),
      ("result", result)])

/- One holder and one waiter, already initializing child with an ordinary ready
   parent; no circular dependency, third contender or observer registry mutation.
   An acquire-entry observes a registry state, not a wait duration or lock proof. -/
inductive BusyApi where
  | importlib | builtin
  deriving DecidableEq, Repr

inductive BusyEpoch where
  | py312 | py313and314 | py315
  deriving DecidableEq, Repr

inductive BusyOutcome where
  | returnedOriginal | returnedOrphan | reloaded
  deriving DecidableEq, Repr

inductive AcquireView where
  | initializing | ready | absent
  deriving DecidableEq, Repr

def busyOutcome (epoch : BusyEpoch) (api : BusyApi) (failed : Bool) : BusyOutcome :=
  if failed then
    if epoch = .py312 ∧ api = .builtin then .returnedOrphan else .reloaded
  else .returnedOriginal

def busyAcquireViews (epoch : BusyEpoch) (api : BusyApi) (failed : Bool) :
    List AcquireView :=
  .initializing :: match epoch, api, failed with
  | .py312, .importlib, false | .py313and314, .importlib, false => [.ready]
  | .py313and314, .builtin, true | .py315, _, true => [.absent]
  | _, _, _ => []

def busyRegistered : BusyOutcome → Bool
  | .returnedOrphan => false
  | _ => true

theorem busy_orphan_iff (epoch : BusyEpoch) (api : BusyApi) (failed : Bool) :
    busyOutcome epoch api failed = .returnedOrphan ↔
      epoch = .py312 ∧ api = .builtin ∧ failed = true := by
  cases epoch <;> cases api <;> cases failed <;> decide

theorem busy_retry_on_modern_failure (api : BusyApi) :
    busyOutcome .py315 api true = .reloaded ∧
      busyAcquireViews .py315 api true = [.initializing, .absent] := by
  cases api <;> decide

def renderAcquireView : AcquireView → String
  | .initializing => "initializing"
  | .ready => "ready"
  | .absent => "absent"

def renderBusyOutcome : BusyOutcome → String
  | .returnedOriginal => "original"
  | .returnedOrphan => "orphan"
  | .reloaded => "reloaded"

def busyOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => do
    let minor ← row.getObjValAs? Nat "minor"
    let name ← row.getObjValAs? String "api"
    let failed ← row.getObjValAs? Bool "holder_fails"
    let epoch ← match minor with
      | 12 => pure BusyEpoch.py312
      | 13 | 14 => pure BusyEpoch.py313and314
      | 15 => pure BusyEpoch.py315
      | _ => throw "unsupported busy child version"
    let api ← match name with
      | "importlib" => pure BusyApi.importlib
      | "builtin" => pure BusyApi.builtin
      | _ => throw "unsupported busy child API"
    let result := busyOutcome epoch api failed
    pure (Json.mkObj [("outcome", toJson (renderBusyOutcome result)),
      ("registered", toJson (busyRegistered result)),
      ("acquires", toJson ((busyAcquireViews epoch api failed).map renderAcquireView))])

end MoltImportAdmission
