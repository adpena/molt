import Lean.Data.Json

/-! Observable effects of a bounded, synchronous, single-clause materialized
comprehension. The iteration slot and the enclosing walrus binding have
different owners. This is not an implementation of collection insertion. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive CompShape where
  | list | set | dict
  deriving DecidableEq

private structure CompInput where
  minor : Nat
  shape : CompShape
  size : Nat
  acceptZero : Bool
  fail : String
  atIndex : Nat
  deriving DecidableEq

private structure CompProgress where
  events : List String := []
  items : List Nat := []
  walrus : Int := -1
  iterationHome : Option Nat := none
  failed : Bool := false

/-- The temporary iteration target is not the enclosing binding. Closing
the region exposes the saved binding and the already-committed effects. -/
private structure CompScope (α : Type) where
  savedHome : α
  progress : CompProgress

private def CompScope.close {α : Type} (scope : CompScope α) : α × CompProgress :=
  (scope.savedHome, scope.progress)

private theorem close_preserves_home_and_effects {α : Type} (saved : α)
    (progress : CompProgress) :
    (CompScope.mk saved progress).close = (saved, progress) := rfl

private def CompProgress.step (s : CompProgress) (event : String) (fault : Bool) :
    CompProgress :=
  { s with events := s.events ++ [event], failed := fault }

private def CompProgress.beforeValue (s : CompProgress) (i : Nat)
    (keyFails valueFails : Bool) : CompProgress :=
  let k := s.step s!"key:{i}" keyFails
  if k.failed then k else k.step s!"value:{i}" valueFails

private theorem failing_key_has_no_value_effect (s : CompProgress) (i : Nat)
    (valueFails : Bool) :
    (s.beforeValue i true valueFails).events = s.events ++ [s!"key:{i}"] := rfl

private def loopItem (input : CompInput) (s : CompProgress) (i : Nat) : CompProgress := Id.run do
  let fails := fun phase => input.fail == phase && input.atIndex == i
  if s.failed then return s
  let s := s.step s!"next:{i}" (fails "next")
  if s.failed || i == input.size then return s
  let s := ({ s with iterationHome := some i }).step s!"guard:{i}" (fails "guard")
  if s.failed || (i == 0 && !input.acceptZero) then return s
  let s := if input.shape == .dict then s.beforeValue i (fails "key") (fails "value")
    else s.step s!"value:{i}" (fails "value")
  if s.failed then return s
  return { s with items := s.items ++ [i], walrus := Int.ofNat i }

/-- Observed for these custom iterators on the pinned CPython minors. -/
private def needsSecondAcquisition (minor : Nat) : Bool := minor == 13

private def compTrace (input : CompInput) (savedHome : Int) : Lean.Json := Id.run do
  let start : CompProgress := {}
  let s := start.step s!"outer:{savedHome}" (input.fail == "outer")
  let s := if s.failed then s else s.step "iter:1" (input.fail == "iter")
  let s := if s.failed || !needsSecondAcquisition input.minor then s
    else s.step "iter:2" (input.fail == "iter_again")
  let progress := (List.range (input.size + 1)).foldl (loopItem input) s
  let (after, progress) := (CompScope.mk savedHome progress).close
  let value := if input.shape == .dict
    then Lean.toJson (progress.items.map fun i => [i, i])
    else Lean.toJson progress.items
  let outcome := if progress.failed then
    Lean.Json.mkObj [("raise", Lean.toJson "RuntimeError"), ("same", Lean.toJson true)]
    else Lean.Json.mkObj [("return", value)]
  return Lean.Json.mkObj [
    ("events", Lean.toJson progress.events), ("after", Lean.toJson after),
    ("walrus", Lean.toJson progress.walrus), ("outcome", outcome)]

private def compOutput (row : Lean.Json) : Except String Lean.Json := do
  let shapeName ← row.getObjValAs? String "shape"
  let shape ← match shapeName with
    | "list" => pure CompShape.list
    | "set" => pure CompShape.set
    | "dict" => pure CompShape.dict
    | _ => throw "unmodeled comprehension shape"
  let minor ← row.getObjValAs? Nat "minor"
  if !([12, 13, 14, 15].contains minor) then throw "unmodeled comprehension minor"
  let size ← row.getObjValAs? Nat "size"
  let index ← row.getObjValAs? Nat "index"
  let acceptZero ← row.getObjValAs? Bool "accept_zero"
  let fail ← row.getObjValAs? String "fail"
  let saved ← row.getObjValAs? Int "saved_home"
  if size > 4 || index > size ||
      !(["none", "outer", "iter", "iter_again", "next", "guard", "key", "value"].contains fail) then
    throw "unmodeled comprehension input"
  if fail == "key" && shape != .dict then throw "key phase requires dictionary"
  if fail == "iter_again" && minor != 13 then throw "second iterator acquisition is 3.13-only"
  return compTrace ⟨minor, shape, size, acceptZero, fail, index⟩ saved

def comprehensionOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM compOutput

private structure GeneratorInput where
  minor : Nat
  empty : Bool
  accept : Bool
  fail : String
  closeAt : Nat

private inductive GeneratorState where
  | suspended
  | yielded
  | closed
  deriving DecidableEq

private def resume (input : GeneratorInput) :
    GeneratorState → List String × String × GeneratorState
  | .closed => ([], "stop", .closed)
  | .yielded => (["next:1"], "stop", .closed)
  | .suspended =>
    let acquisition := if needsSecondAcquisition input.minor then ["iter:2"] else []
    if input.fail == "iter_again" then (acquisition, "same:RuntimeError", .closed)
    else
      let first := acquisition ++ ["next:0"]
      if input.fail == "next" then (first, "same:RuntimeError", .closed)
      else if input.empty then (first, "stop", .closed)
      else
        let filtered := first ++ ["filter"]
        if input.fail == "stop_filter" then (filtered, "cause:RuntimeError", .closed)
        else if !input.accept then (filtered ++ ["next:1"], "stop", .closed)
        else
          let value := filtered ++ ["value"]
          if input.fail == "value" then (value, "same:RuntimeError", .closed)
          else (value, "yield:0", .yielded)

private theorem closed_generator_does_not_execute (input : GeneratorInput) :
    resume input .closed = ([], "stop", .closed) := rfl

private def generatorTrace (input : GeneratorInput) : Lean.Json := Id.run do
  let visited := ["outer", "iter:1"]
  let result := if input.fail == "outer" then (["outer"], ["same:RuntimeError"])
    else if input.fail == "iter" then (visited, ["same:RuntimeError"])
    else Id.run do
      let mut events := visited ++ ["created"]
      let mut results := ["created"]
      let mut state := GeneratorState.suspended
      for i in List.range 3 do
        if i == input.closeAt then
          events := events ++ ["close"]
          state := .closed
        let (effects, result, nextState) := resume input state
        events := events ++ [s!"resume:{i}"] ++ effects
        results := results ++ [result]
        state := nextState
      return (events, results)
  return Lean.Json.mkObj [("events", Lean.toJson result.1), ("outcomes", Lean.toJson result.2)]

private def generatorOutput (row : Lean.Json) : Except String Lean.Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let empty ← row.getObjValAs? Bool "empty"
  let accept ← row.getObjValAs? Bool "accept"
  let fail ← row.getObjValAs? String "fail"
  let closeAt ← row.getObjValAs? Nat "close_at"
  if !([12, 13, 14, 15].contains minor) || closeAt > 3 ||
      !(["none", "outer", "iter", "iter_again", "next", "stop_filter", "value"].contains fail) then
    throw "unmodeled generator expression input"
  if fail == "iter_again" && !needsSecondAcquisition minor then
    throw "second iterator acquisition is 3.13-only"
  return generatorTrace ⟨minor, empty, accept, fail, closeAt⟩

def generatorExpressionOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM generatorOutput

/- Each named receiver exposes identity in its effects, independently of its
values. A second acquisition can return a different iterator. -/
private structure ChainInput where
  minor : Nat
  mode : String
  outerSize : Nat
  innerSize : Nat
  fail : String
  replace : Bool

private def chainOutput (row : Lean.Json) : Except String Lean.Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let mode ← row.getObjValAs? String "mode"
  let outerSize ← row.getObjValAs? Nat "outer_size"
  let innerSize ← row.getObjValAs? Nat "inner_size"
  let fail ← row.getObjValAs? String "fail"
  let replace ← row.getObjValAs? Bool "replace"
  if !([12, 13, 14, 15].contains minor) ||
      !(["list", "generator", "mixed_async"].contains mode) ||
      outerSize > 2 || innerSize > 2 ||
      !(["none", "outer:first", "outer:again", "inner0:first", "inner0:again",
        "inner1:first", "inner1:again"].contains fail) then
    throw "unmodeled comprehension chain"
  if (!needsSecondAcquisition minor && fail.endsWith ":again") ||
      (mode == "mixed_async" && fail.startsWith "outer:") then
    throw "invalid acquisition fault for comprehension chain"
  let c : ChainInput := ⟨minor, mode, outerSize, innerSize, fail, replace⟩
  let (events, pairs, failure) := Id.run do
    let asyncOuter := c.mode == "mixed_async"
    let mut events := [if asyncOuter then "outer:aiter" else "outer:first"]
    let mut pairs : List (List Nat) := []
    if c.fail == "outer:first" then return (events, pairs, true)
    if c.mode != "list" then events := events ++ ["created"]
    let outerAgain := !asyncOuter && needsSecondAcquisition c.minor
    if outerAgain then
      events := events ++ ["outer:again"]
      if c.fail == "outer:again" then return (events, pairs, true)
    let outerStep :=
      if asyncOuter then "outer:anext"
      else if outerAgain && c.replace then "outer:replacement:next" else "outer:next"
    for a in List.range (c.outerSize + 1) do
      events := events ++ [outerStep]
      if a == c.outerSize then break
      let inner := s!"inner{a}"
      let first := inner ++ ":first"
      events := events ++ [first]
      if c.fail == first then return (events, pairs, true)
      let again := inner ++ ":again"
      if needsSecondAcquisition c.minor then
        events := events ++ [again]
        if c.fail == again then return (events, pairs, true)
      let innerStep := inner ++
        (if needsSecondAcquisition c.minor && c.replace then ":replacement:next" else ":next")
      for b in List.range (c.innerSize + 1) do
        events := events ++ [innerStep]
        if b == c.innerSize then break
        pairs := pairs ++ [[a, b]]
    return (events, pairs, false)
  return Lean.Json.mkObj [
    ("events", Lean.toJson events), ("values", Lean.toJson (if mode == "list" && failure then [] else pairs)),
    ("same_failure", Lean.toJson failure)]

def comprehensionChainOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM chainOutput

namespace TruthReduction
open Lean

private inductive Supply where
  | endOfInput | pullError | boolResult (result : Bool) | truthError | truthStop

private def supply (label : String) : Except String Supply :=
  match label with
  | "false" => .ok (.boolResult false)
  | "true" => .ok (.boolResult true)
  | "stop" => .ok .endOfInput
  | "pull-error" => .ok .pullError
  | "truth-error" => .ok .truthError
  | "truth-stop" => .ok .truthStop
  | _ => .error "unknown iterable truth observation"

private def event (name : String) (i : Nat) : Json :=
  .arr #[toJson name, toJson i]

private def returned (value : Bool) : Json :=
  .arr #[toJson "returned", toJson value, toJson true]

private def raised (kind : String) : Json :=
  .arr #[toJson "raised", toJson kind, toJson true]

private def run (all : Bool) (i : Nat) : List Supply → List Json × Json
  | [] => ([event "pull" i], returned all)
  | .endOfInput :: _ => ([event "pull" i], returned all)
  | .pullError :: _ => ([event "pull" i], raised "LookupError")
  | .truthError :: _ => ([event "pull" i, event "truth" i], raised "LookupError")
  | .truthStop :: _ => ([event "pull" i, event "truth" i], raised "StopIteration")
  | .boolResult result :: tail =>
    let trace := [event "pull" i, event "truth" i]
    if result != all then (trace, returned result)
    else let (events, answer) := run all (i+1) tail; (trace ++ events, answer)

private theorem any_stops_before_next (i : Nat) (tail : List Supply) :
    run false i (.boolResult true :: tail) =
      ([event "pull" i, event "truth" i], returned true) := rfl

private theorem all_stops_before_next (i : Nat) (tail : List Supply) :
    run true i (.boolResult false :: tail) =
      ([event "pull" i, event "truth" i], returned false) := rfl

private theorem truth_stop_is_not_exhaustion (all : Bool) (i : Nat) (tail : List Supply) :
    run all i (.truthStop :: tail) =
      ([event "pull" i, event "truth" i], raised "StopIteration") := rfl

private def probe (row : Json) : Except String Json := do
  let kind ← row.getObjValAs? String "quantifier"
  unless ["any", "all"].contains kind do throw "unknown truth quantifier"
  let minor ← row.getObjValAs? Nat "minor"
  unless [12,13,14,15].contains minor do throw "unsupported Python minor"
  let wrapped ← row.getObjValAs? Bool "wrapped"
  let steps ← row.getObjValAs? (List String) "plan" >>= List.mapM supply
  if steps.length > 8 then throw "bounded observation exceeded"
  let enter : Json := .arr #[toJson "iter"]
  let acquire := if wrapped && needsSecondAcquisition minor then [enter, enter] else [enter]
  let (events, outcome) := run (kind == "all") 0 steps
  return .arr #[toJson (acquire ++ events), outcome]

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM probe

end TruthReduction

end MoltPython.Spec
