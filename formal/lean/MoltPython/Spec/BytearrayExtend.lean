import MoltPython.Spec.NextProtocol

namespace MoltPython.Spec.BytearrayExtend
set_option autoImplicit false
open Lean

abbrev Byte := Fin 256
abbrev Bytes := List Byte
abbrev Trace := List String

structure HintObservation where
  events : Trace
  appended : Bytes
  verdict : Except String Nat

structure AdvanceObservation where
  events : Trace
  step : NextProtocol.Step
  conversion : Except String Byte

structure Input where
  acquireEvents : Trace
  acquisitionError : Option String
  original : Bytes
  borrowed : Bool
  hint : HintObservation
  advances : List AdvanceObservation

abbrev Answer := String × Bytes × Trace

def collect (steps : List AdvanceObservation) (trace : Trace) (staged : Bytes) :
    Except (String × Trace) (Bytes × Trace) :=
  match steps with
  | [] => .error ("missing-terminal-step", trace)
  | s :: rest =>
    let events := trace ++ s.events
    match s.step with
    | .item _ =>
      match s.conversion with
      | .ok value => collect rest events (value :: staged)
      | .error error => .error (error, events)
    | .cleanEnd | .stop _ _ => .ok (staged.reverse, events)
    | .failure _ witness => .error (witness, events)
    | .noSlot _ => .error ("TypeError", events)

def commit (borrowed : Bool) (destination staged : Bytes) (events : Trace) : Answer :=
  if borrowed && !staged.isEmpty then ("BufferError", destination, events)
  else ("ok", destination ++ staged, events)

def observe (x : Input) : Answer :=
  match x.acquisitionError with
  | some witness => (witness, x.original, x.acquireEvents)
  | none =>
    let events := x.acquireEvents ++ x.hint.events
    let destination := x.original ++ x.hint.appended
    match x.hint.verdict with
    | .error witness => (witness, destination, events)
    | .ok _ =>
      match collect x.advances events [] with
      | .error (witness, atEvents) => (witness, destination, atEvents)
      | .ok (staged, atEvents) => commit x.borrowed destination staged atEvents

theorem hint_failure_never_advances (orig appended : Bytes) (a h : Trace)
    (borrowed : Bool) (failure : String) (advances : List AdvanceObservation) :
    observe ⟨a, none, orig, borrowed, ⟨h, appended, .error failure⟩, advances⟩ =
      (failure, orig ++ appended, a ++ h) := rfl

theorem abort_keeps_hint_side_effect_only (orig appended : Bytes) (a h t : Trace)
    (borrowed : Bool) (capacity : Nat) (failure : String)
    (steps : List AdvanceObservation)
    (observed : collect steps (a ++ h) [] = .error (failure, t)) :
    observe ⟨a, none, orig, borrowed, ⟨h, appended, .ok capacity⟩, steps⟩ =
      (failure, orig ++ appended, t) := by
  simp [observe, observed]

theorem borrowed_nonempty_never_commits (orig : Bytes) (b : Byte) (tail : Bytes) (trace : Trace) :
    commit true orig (b :: tail) trace = ("BufferError", orig, trace) := by
  simp [commit]

private def bytes (xs : List Nat) : Except String Bytes :=
  xs.mapM (fun n => if h : n < 256 then pure ⟨n,h⟩ else throw "not a byte")

private def parseStep (x : Json) : Except String AdvanceObservation := do
  let events ← x.getObjValAs? Trace "events"
  let kind ← x.getObjValAs? String "kind"
  let converted : Except String Byte ← if kind == "item" then do
      let n ← x.getObjValAs? (Option Nat) "byte"
      match n with
      | none => pure (.error (← x.getObjValAs? String "conversion_error"))
      | some n => if h : n < 256 then pure (.ok ⟨n,h⟩) else throw "not a byte"
    else pure (.ok 0)
  let step : NextProtocol.Step ← match kind with
    | "item" => pure (.item "converted")
    | "clean" => pure .cleanEnd
    | "stop" => pure (.stop "StopIteration" "")
    | "failure" => pure (.failure "LookupError" (← x.getObjValAs? String "error"))
    | _ => throw "unknown advance kind"
  return ⟨events, step, converted⟩

def row (j : Json) : Except String Json := do
  let original ← j.getObjValAs? (List Nat) "original" >>= bytes
  let acquire ← j.getObjValAs? Trace "acquire_events"
  let acqError ← j.getObjValAs? (Option String) "acquisition_error"
  let borrowed ← j.getObjValAs? Bool "borrowed"
  let hint ← j.getObjValAs? Json "hint"
  let hintEvents ← hint.getObjValAs? Trace "events"
  let appended ← hint.getObjValAs? (List Nat) "appended" >>= bytes
  let cap ← hint.getObjValAs? (Option Nat) "capacity"
  let verdict : Except String Nat ← match cap with
    | some n => pure (.ok n)
    | none => pure (.error (← hint.getObjValAs? String "error"))
  let steps ← j.getObjValAs? (List Json) "steps" >>= List.mapM parseStep
  let (status, destination, trace) := observe ⟨acquire, acqError, original, borrowed,
    ⟨hintEvents, appended, verdict⟩, steps⟩
  if status == "missing-terminal-step" then throw "missing terminal advance"
  return Json.arr #[toJson status, toJson (destination.map Fin.val), toJson trace]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM row

end MoltPython.Spec.BytearrayExtend
