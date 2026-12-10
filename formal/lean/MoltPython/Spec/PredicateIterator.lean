import Lean.Data.Json
import MoltPython.Spec.PositionalExpansion

set_option autoImplicit false

namespace MoltPython.Spec.PredicateIterator
open Lean

inductive Mode where
  | take | done | drop | pass | filterFalse
  deriving DecidableEq, Repr

inductive Input where
  | value | end | error
  deriving DecidableEq, Repr

inductive Decision where
  | keep | stop | callError | truthError
  deriving DecidableEq, Repr

inductive Event where
  | pull (index : Nat) | call (index : Nat) | truth (result : Decision)
  deriving DecidableEq, Repr

inductive Reply where
  | value (index : Nat) | end (sourcePayload : Bool) | error
  deriving DecidableEq, Repr

structure Plan where
  input : Nat → Input
  predicate : Nat → Decision

structure State where
  mode : Mode
  cursor : Nat
  deriving DecidableEq, Repr

/-- Abstract sequential source with a supply of reads; no object identity beyond
    the traced source payload and distinguished failure marker. -/
def advance (p : Plan) : Nat → State → Reply × State × List Event
  | 0, s => (.end false, s, [])
  | fuel+1, s =>
    match s.mode with
    | .done => (.end false, s, [])
    | mode =>
      let i := s.cursor
      let next := {s with cursor := i + 1}
      match p.input i with
      | .end => (.end true, next, [.pull i])
      | .error => (.error, next, [.pull i])
      | .value =>
        if mode == .pass then (.value i, next, [.pull i])
        else
          match p.predicate i with
          | .callError => (.error, next, [.pull i, .call i])
          | .truthError => (.error, next, [.pull i, .call i, .truth .truthError])
          | .stop =>
            let events := [.pull i, .call i, .truth .stop]
            if mode == .take then (.end false, {next with mode := .done}, events)
            else if mode == .drop then (.value i, {next with mode := .pass}, events)
            else (.value i, next, events)
          | .keep =>
            let events := [.pull i, .call i, .truth .keep]
            if mode == .take then (.value i, next, events)
            else
              let (reply, state, more) := advance p fuel next
              (reply, state, events ++ more)

theorem done_never_pulls (p : Plan) (fuel i : Nat) :
    advance p fuel ⟨.done, i⟩ = (.end false, ⟨.done, i⟩, []) := by
  cases fuel <;> rfl

theorem source_end_does_not_latch_take (p : Plan) (fuel i : Nat)
    (h : p.input i = .end) :
    advance p (fuel+1) ⟨.take, i⟩ = (.end true, ⟨.take, i+1⟩, [.pull i]) := by
  simp [advance, h]

theorem pass_never_calls_predicate_on_value (p : Plan) (fuel i : Nat)
    (h : p.input i = .value) :
    advance p (fuel+1) ⟨.pass, i⟩ = (.value i, ⟨.pass, i+1⟩, [.pull i]) := by
  simp [advance, h]

theorem take_false_latches (p : Plan) (fuel i : Nat)
    (h : p.input i = .value) (decision : p.predicate i = .stop) :
    advance p (fuel+1) ⟨.take, i⟩ =
      (.end false, ⟨.done, i+1⟩, [.pull i, .call i, .truth .stop]) := by
  simp [advance, h, decision]

theorem drop_false_passes_then_disables_predicate (p : Plan) (fuel i : Nat)
    (h : p.input i = .value) (decision : p.predicate i = .stop) :
    advance p (fuel+1) ⟨.drop, i⟩ =
      (.value i, ⟨.pass, i+1⟩, [.pull i, .call i, .truth .stop]) := by
  simp [advance, h, decision]

private def emitReply : Reply → Json
  | .value i => Json.arr #[toJson "value", toJson i]
  | .end b => Json.arr #[toJson "end", toJson b]
  | .error => Json.arr #[toJson "error", toJson true]

private def emitEvent : Event → Json
  | .pull i => Json.arr #[toJson "pull", toJson i]
  | .call i => Json.arr #[toJson "predicate", toJson i]
  | .truth d => Json.arr #[toJson "truth", toJson (match d with
      | .keep => "keep" | .stop => "stop" | .truthError => "truth_error" | .callError => "call_error")]

private def replay (plan : Plan) : Nat → State → List Json
  | 0, _ => []
  | n+1, s =>
    let (r, t, ev) := advance plan 4 s
    Json.arr #[emitReply r, toJson (ev.map emitEvent), toJson true, toJson true] ::
      replay plan n t

def outputs (mode : Mode) (input : List Input) (pred : List Decision) : List Json :=
  replay ⟨fun i => (input[i]?).getD .end, fun i => (pred[i]?).getD .stop⟩ 5 ⟨mode, 0⟩

private def inputFromJson (j : Json) : Except String Input := do
  match ← j.getStr? with
  | "value" => pure .value
  | "end" => pure .end
  | "error" => pure .error
  | _ => throw "unknown source action"

private def decisionFromJson (j : Json) : Except String Decision := do
  match ← j.getStr? with
  | "keep" => pure .keep
  | "stop" => pure .stop
  | "call_error" => pure .callError
  | "truth_error" => pure .truthError
  | _ => throw "unknown predicate action"

private def probe (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size = 3 do throw "expected an adapter, source schedule and predicate schedule"
  let mode ← match ← a[0]!.getStr? with
    | "takewhile" => pure Mode.take
    | "dropwhile" => pure Mode.drop
    | _ => throw "unsupported predicate adapter"
  let input ← a[1]!.getArr?
  let pred ← a[2]!.getArr?
  unless input.size = 3 && pred.size = 3 do throw "outside bounded sequential trace"
  return toJson (outputs mode (← input.toList.mapM inputFromJson) (← pred.toList.mapM decisionFromJson))

def requestOutputs (rows : List Json) : Except String (List Json) := rows.mapM probe


theorem filter_false_retains_testing (p : Plan) (fuel i : Nat)
    (item : p.input i = .value) (decision : p.predicate i = .stop) :
    advance p (fuel+1) ⟨.filterFalse, i⟩ =
      (.value i, ⟨.filterFalse, i+1⟩, [.pull i, .call i, .truth .stop]) := by
  simp [advance, item, decision]

private def proxyEvent (identity : Bool) : Event → Option Json
  | .pull i => some (Json.arr #[toJson "pull", toJson i])
  | .call _ => if identity then none else some (Json.arr #[toJson "call", toJson 1])
  | .truth _ => some (Json.arr #[toJson "truth"])

private def convertEvent : StarEvent → Option Json
  | .iter => some (Json.arr #[toJson "args_iter"])
  | .length => some (Json.arr #[toJson "args_len"])
  | .target => some (Json.arr #[toJson "call", toJson 2])
  | .next | .hint => none

private def starResult (minor : Nat) (action : String) : Json × List Json :=
  let script : StarScript := {
    iterFails := action == "iter_error"
    length := if action == "hint_error" then .raises else .valid
    hint := .missing
    values := [6, 7]
    nextFails := false
  }
  let (events, answer) := expandPositionals (minor >= 14) script
  let result := match answer with
    | .ok numbers =>
        if action == "call_error" then Json.arr #[toJson "error", toJson true]
        else Json.arr #[toJson "ok", toJson (numbers.foldl (· + ·) 0)]
    | .error _ => Json.arr #[toJson "error", toJson true]
  (result, events.filterMap convertEvent)

private def proxyStep (minor : Nat) (action : String) (filter identity : Bool)
    (plan : Plan) (state : State) : Json × State :=
  let (reply, next, ev) := advance plan 4 state
  let (result, tail) := match reply with
    | .value _ =>
      if filter then (Json.arr #[toJson "ok", toJson true], [])
      else starResult minor action
    | .end source =>
      (Json.arr #[toJson "end", toJson source, toJson source, toJson source], [])
    | .error => (Json.arr #[toJson "error", toJson true], [])
  (Json.arr #[result, toJson ((ev.filterMap (proxyEvent identity)) ++ tail)], next)

private def replayProxy (minor : Nat) (action : String) (filter identity : Bool)
    (plan : Plan) : Nat → State → List Json
  | 0, _ => []
  | n+1, state =>
    let (result, next) := proxyStep minor action filter identity plan state
    result :: replayProxy minor action filter identity plan n next

private def proxyInput (j : Json) : Except String Input := do
  match ← j.getStr? with
  | "item" => pure .value
  | "stop" => pure .end
  | "error" => pure .error
  | _ => throw "unknown proxy source action"

private def proxyRow (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size = 4 do throw "expected minor, proxy, source schedule and action"
  let minor : Nat ← fromJson? a[0]!
  unless ([12, 13, 14, 15] : List Nat).contains minor do throw "unsupported minor"
  let mode ← a[1]!.getStr?
  let values ← a[2]!.getArr?
  unless values.size = 3 do throw "exactly three scheduled source actions required"
  let source ← values.toList.mapM proxyInput
  let action ← a[3]!.getStr?
  let filter := mode != "starmap"
  let identity := mode == "none" || mode == "bool"
  let allowed : List String :=
    if mode == "starmap" then ["accept", "call_error", "iter_error", "hint_error"]
    else if identity then ["accept", "skip", "truth_error"]
    else if mode == "callable" then ["accept", "skip", "truth_error", "call_error"]
    else []
  unless allowed.contains action do throw "unsupported mode and action"
  let pred := match action with
    | "skip" => Decision.keep
    | "truth_error" => Decision.truthError
    | "call_error" => Decision.callError
    | _ => Decision.stop
  return toJson (replayProxy minor action filter identity
    ⟨fun i => (source[i]?).getD .end, fun _ => pred⟩ 4
    ⟨if filter then .filterFalse else .pass, 0⟩)

def proxyOutputs (rows : List Json) : Except String (List Json) := rows.mapM proxyRow

end MoltPython.Spec.PredicateIterator
