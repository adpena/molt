import Lean.Data.Json

set_option autoImplicit false

namespace MoltPython.Spec.Pairwise
open Lean

inductive Token where
  | item (value : Option Nat)
  | stop
  | error
  deriving DecidableEq, Repr

inductive State where
  | active (remaining : List Token) (previous : Option (Option Nat))
  | retired
  deriving DecidableEq, Repr

inductive Reply where
  | pair (previous current : Option Nat)
  | upstreamStop
  | upstreamError
  | exhausted
  deriving DecidableEq, Repr

abbrev Step := List Token × Reply × State

private def finish (previous : Option Nat) : List Token → Step
  | [] => ([.stop], .upstreamStop, .retired)
  | .stop :: _ => ([.stop], .upstreamStop, .retired)
  | .error :: _ => ([.error], .upstreamError, .retired)
  | .item value :: tail => ([.item value], .pair previous value, .active tail (some value))

private def step : State → Step
  | .retired => ([], .exhausted, .retired)
  | .active tokens (some previous) => finish previous tokens
  | .active tokens none => match tokens with
    | [] => ([.stop], .upstreamStop, .retired)
    | .stop :: _ => ([.stop], .upstreamStop, .retired)
    | .error :: _ => ([.error], .upstreamError, .retired)
    | .item previous :: tail =>
      let (events, reply, state) := finish previous tail
      (.item previous :: events, reply, state)

theorem retired_cannot_poll : step .retired = ([], .exhausted, .retired) := rfl

theorem stop_discards_source (tail : List Token) (previous : Option (Option Nat)) :
    (step (.active (.stop :: tail) previous)).2.2 = .retired := by
  cases previous <;> rfl

theorem exception_discards_source (tail : List Token) (previous : Option (Option Nat)) :
    (step (.active (.error :: tail) previous)).2.2 = .retired := by
  cases previous <;> rfl

theorem valid_None_is_previous (tail : List Token) (previous : Option Nat) :
    step (.active (.item none :: tail) (some previous)) =
      ([.item none], .pair previous none, .active tail (some none)) := rfl

private def tokenName : Token → String
  | .item none => "none"
  | .item (some 1) => "one"
  | .item (some _) => "two"
  | .stop => "stop"
  | .error => "error"

private def render : Reply → Json
  | .pair a b => .arr #[toJson "pair", toJson a, toJson b]
  | .upstreamStop => .arr #[toJson "stop", toJson ["upstream"], toJson true]
  | .upstreamError => .arr #[toJson "error", toJson ["upstream"], toJson true]
  | .exhausted => .arr #[toJson "stop", .arr #[], toJson false]

private def execute : Nat → State → List Json
  | 0, _ => []
  | n + 1, s =>
    let (polls, result, s') := step s
    [Json.arr #[toJson "request"]] ++
      polls.map (fun t => .arr #[toJson "pull", toJson (tokenName t)]) ++
      [render result] ++ execute n s'

private def parseToken (j : Json) : Except String Token := do
  match ← j.getStr? with
  | "none" => return .item none
  | "one" => return .item (some 1)
  | "two" => return .item (some 2)
  | "stop" => return .stop
  | "error" => return .error
  | _ => throw "unknown pairwise source token"

private def row (j : Json) : Except String Json := do
  let tokens ← j.getArr?
  unless tokens.size ≤ 4 do throw "outside bounded pairwise schedule"
  let tokens ← tokens.mapM parseToken
  return toJson (execute 5 (.active tokens.toList none))

def requestOutputs (rows : List Json) : Except String (List Json) := rows.mapM row
end MoltPython.Spec.Pairwise

namespace MoltPython.Spec.Pairwise
open Lean

/-- This model gives each source operand a fresh observable identity. A held
    first result aliases the private cache exactly when that cache stores it. -/
structure Custody where
  cursor : Nat := 0
  live : Bool := true
  previous : Option Nat := none
  cache : Option (Nat × Nat) := none
  held : Option (Nat × Nat) := none
  deriving DecidableEq, Repr

private def publishPair (modern keep : Bool) (s : Custody) (pair : Nat × Nat) : Custody :=
  let pinned := s.cache.isSome && s.cache == s.held
  { s with
    cursor := pair.2 + 1
    previous := some pair.2
    cache := if modern && !pinned then some pair else s.cache
    held := if keep then some pair else s.held }

private def nextOwned (length : Nat) (modern keep : Bool) (s : Custody) :
    Option (Nat × Nat) × Custody :=
  if !s.live then (none, s)
  else
    let first := s.previous.getD s.cursor
    let second := if s.previous.isSome then s.cursor else s.cursor + 1
    if second < length then
      let pair := (first, second)
      (some pair, publishPair modern keep s pair)
    else
      (none, {s with live := false, previous := none})

theorem terminal_keeps_cache (length : Nat) (modern keep : Bool) (s : Custody)
    (h : (nextOwned length modern keep s).1 = none) :
    (nextOwned length modern keep s).2.cache = s.cache := by
  by_cases hl : s.live = false
  · simp [nextOwned, hl]
  · by_cases hp : (if s.previous.isSome then s.cursor else s.cursor + 1) < length
    · simp [nextOwned, hl, hp] at h
    · simp [nextOwned, hl, hp]

theorem held_alias_blocks_cache_replacement (s : Custody) (p : Nat × Nat)
    (hc : s.cache.isSome = true) (hh : s.cache = s.held) :
    (publishPair true false s p).cache = s.cache := by
  have hh' : s.held.isSome = true := hh ▸ hc
  simp [publishPair, hh', hh]

private def inPair (id : Nat) (p : Option (Nat × Nat)) : Bool :=
  p.any fun (a, b) => id == a || id == b

private def observable (length : Nat) (s : Custody) : List Nat :=
  (List.range length).filter fun id => s.previous == some id || inPair id s.cache || inPair id s.held

private def nSteps (length duration : Nat) (modern : Bool) :
    Nat → Nat → Custody → List Json
  | 0, _, s =>
      [Json.arr #[toJson "release_held", toJson (observable length {s with held := none})],
       Json.arr #[toJson "release_wrapper", Json.arr #[]]]
  | remaining + 1, request, s =>
      let (reply, stepped) := nextOwned length modern (duration > 0 && request == 1) s
      let edited := if duration == request then {stepped with held := none} else stepped
      let output := match reply with
        | some (first, second) => toJson [first, second]
        | none => .null
      let trace := Json.arr #[toJson "request", output, toJson (observable length stepped)]
      let after := if duration == request then
          [Json.arr #[toJson "release_held", toJson (observable length edited)]]
        else []
      [trace] ++ after ++ nSteps length duration modern remaining (request + 1) edited

private def custodyRow (j : Json) : Except String Json := do
  let row ← j.getArr?
  unless row.size = 3 do throw "expected pairwise length, holding duration, and version mode"
  let length ← row[0]!.getNat?
  let duration ← row[1]!.getNat?
  let modern : Bool ← fromJson? row[2]!
  unless length ≤ 10 && duration ≤ length + 3 do throw "outside bounded pairwise ownership schedule"
  return toJson (nSteps length duration modern (length + 2) 1 {})

def custodyOutputs (rows : List Json) : Except String (List Json) := rows.mapM custodyRow
end MoltPython.Spec.Pairwise

namespace MoltPython.Spec.Pairwise

namespace PairwiseGCGraph

inductive Node where
  | pair | result | first | second
  deriving BEq, DecidableEq, Repr

def allNodes : List Node := [.pair, .result, .first, .second]

def edges (cache back : Bool) : List (Node × Node) :=
  [(.result, .first), (.result, .second)] ++
  (if cache then [(.pair, .result)] else []) ++
  (if back then [(.first, .pair)] else [])

def step (only : List Node) (graph : List (Node × Node)) (roots : List Node) :
    List Node :=
  allNodes.filter (fun x => roots.contains x ||
    graph.any (fun (u,v) => only.contains u && v == x))

def steps (graph : List (Node × Node)) (roots : List Node) (start : List Node) :
    List Node :=
  (List.range 4).foldl (fun state _ => step state graph roots) start

def liveOperands (live : List Node) : Bool × Bool :=
  (live.contains .first, live.contains .second)

def trace (cache back hold : Bool) : List (Bool × Bool) :=
  let g := edges cache back
  let held := if hold then [.result] else []
  let wrapper := steps g (.pair :: held) allNodes
  let afterWrapper := steps g held wrapper
  let afterResult := steps g [] afterWrapper
  [liveOperands wrapper, liveOperands afterWrapper, liveOperands afterResult,
    liveOperands (steps g [] [])]

theorem ownershipTrace (cache back hold : Bool) :
    trace cache back hold =
      [ (cache || hold, cache || hold)
      , (hold || (cache && back), hold || (cache && back))
      , (cache && back, cache && back)
      , (false, false)] := by
  cases cache <;> cases back <;> cases hold <;> decide

theorem collectorTracesCacheEdge (back : Bool) :
    liveOperands (steps (edges true back) [.pair] []) = (true, true) ∧
    liveOperands (steps (edges false back) [.pair] []) = (false, false) := by
  cases back <;> decide

theorem fixedPointsForEightTraces (cache back hold : Bool) :
    let g := edges cache back
    let held := if hold then [.result] else []
    let wrapper := steps g (.pair :: held) allNodes
    let afterWrapper := steps g held wrapper
    let afterResult := steps g [] afterWrapper
    step wrapper g (.pair :: held) = wrapper ∧
    step afterWrapper g held = afterWrapper ∧
    step afterResult g [] = afterResult := by
  cases cache <;> cases back <;> cases hold <;> decide

end PairwiseGCGraph

/-- Re-use the existing cache-custody transition, then attach the observed
two-operand ownership graph at exhaustion. This is not a second iterator. -/
def exhaustedGraph (modern back hold : Bool) : List (Bool × Bool) :=
  let yielded := (nextOwned 2 modern hold {}).2
  let exhausted := (nextOwned 2 modern false yielded).2
  PairwiseGCGraph.trace exhausted.cache.isSome back exhausted.held.isSome

theorem exhaustedGraphUsesExistingCustody (modern back hold : Bool) :
    exhaustedGraph modern back hold = PairwiseGCGraph.trace modern back hold := by
  cases modern <;> cases back <;> cases hold <;> decide

open Lean

private def graphRow (j : Json) : Except String Json := do
  let row ← j.getArr?
  unless row.size = 3 do throw "expected version mode, operand backedge, and held result"
  let modern : Bool ← fromJson? row[0]!
  let back : Bool ← fromJson? row[1]!
  let hold : Bool ← fromJson? row[2]!
  return toJson ((exhaustedGraph modern back hold).map fun (a, b) => [a, b])

def graphOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM graphRow

end MoltPython.Spec.Pairwise
