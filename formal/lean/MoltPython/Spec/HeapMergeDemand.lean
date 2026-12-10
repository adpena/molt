import Lean.Data.Json

/-! Observable demand frontier for sorted exact natural keys.
The selector determines a stable winner, not a rich-comparison transcript.
The model tracks ordered cursor calls, key calls, and the source of an error. -/
namespace MoltPython.Spec.HeapMergeDemand
open Lean
set_option autoImplicit false

inductive End where
  | stop | fail
  deriving DecidableEq, Repr

structure Source where
  values : Array Nat
  ending : End
  initial : Option End := none
  keyFaults : List (Nat × End) := []
  deriving Repr

structure Entry where
  source : Nat
  index : Nat
  value : Nat
  deriving DecidableEq, Repr

inductive Event where
  | iter (source : Nat)
  | pull (source index : Nat)
  | key (source index : Nat)
  deriving DecidableEq, Repr

private def eventJson : Event → Json
  | .iter s => .arr #[toJson "iter", toJson s]
  | .pull s i => .arr #[toJson "pull", toJson s, toJson i]
  | .key s i => .arr #[toJson "key", toJson s, toJson i]

private def entryJson (r : Entry) : Json :=
  .arr #[toJson r.source, toJson r.index, toJson r.value]

private def cursorAt (sources : Array Source) (s i : Nat) : Except Nat (Option Entry) := do
  match sources[s]? with
  | none => pure none
  | some row =>
    match row.values[i]? with
    | some value => pure (some ⟨s, i, value⟩)
    | none => if row.ending == .fail then throw s else pure none

private def keyed (key : Bool) (source index : Nat) : List Event :=
  if key then [.key source index] else []

private def admitKey (sources : Array Source) (key : Bool) (hit : Entry) :
    Except Nat (Option Entry) :=
  if !key then .ok (some hit) else
    match sources[hit.source]? >>= fun source => source.keyFaults.lookup hit.index with
    | some .stop => .ok none
    | some .fail => .error hit.source
    | none => .ok (some hit)

private def seed (sources : Array Source) (key : Bool) :
    List Nat → List Entry → List Event → Except Nat (List Entry) × List Event
  | [], entries, trace => (.ok entries, trace)
  | s :: rest, entries, trace =>
    let opened := trace ++ [.iter s]
    match sources[s]? >>= Source.initial with
    | some .stop => (.ok entries, opened)
    | some .fail => (.error s, opened)
    | none =>
      let trace := opened ++ [.pull s 0]
      match cursorAt sources s 0 with
      | .error err => (.error err, trace)
      | .ok none => seed sources key rest entries trace
      | .ok (some item) =>
        let noted := trace ++ keyed key s 0
        match admitKey sources key item with
        | .error err => (.error err, noted)
        | .ok none => seed sources key rest entries noted
        | .ok (some staged) => seed sources key rest (staged :: entries) noted

private def before (reverse : Bool) (a b : Entry) : Bool :=
  if a.value == b.value then a.source < b.source
  else if reverse then b.value < a.value else a.value < b.value

private def pick (reverse : Bool) : List Entry → Option Entry
  | [] => none
  | first :: rest => some (rest.foldl (fun a b => if before reverse b a then b else a) first)

private inductive Pending where
  | seed | requeue (winner : Entry) | delegate (winner : Entry) | stream (winner : Entry) | done

private inductive Outcome where
  | item (entry : Entry) | stop | marked (source : Nat)

private def takeWinner (reverse : Bool) (entries : List Entry) (trace : List Event) :
    Outcome × Pending × List Entry × List Event :=
  match pick reverse entries with
  | none => (.stop, .done, [], trace)
  | some winner =>
    let remaining := entries.filter (fun item => item.source != winner.source)
    (.item winner, if remaining.isEmpty then .delegate winner else .requeue winner,
     remaining, trace)

private def nextDemand (sources : Array Source) (key reverse : Bool)
    (pending : Pending) (entries : List Entry) :
    Outcome × Pending × List Entry × List Event :=
  match pending with
  | .done => (.stop, .done, [], [])
  | .seed =>
    match seed sources key (List.range sources.size) [] [] with
    | (.ok active, trace) => takeWinner reverse active trace
    | (.error s, trace) => (.marked s, .done, [], trace)
  | .requeue winner =>
    let i := winner.index + 1
    let trace := [.pull winner.source i]
    match cursorAt sources winner.source i with
    | .error s => (.marked s, .done, [], trace)
    | .ok none => takeWinner reverse entries trace
    | .ok (some item) =>
      let noted := trace ++ keyed key winner.source i
      match admitKey sources key item with
      | .ok (some staged) => takeWinner reverse (staged :: entries) noted
      | .ok none => takeWinner reverse entries noted
      | .error err => (.marked err, .done, [], noted)
  | .delegate winner | .stream winner =>
    let i := winner.index + 1
    let openTail := match pending with | .delegate _ => [.iter winner.source] | _ => []
    let trace := openTail ++ [.pull winner.source i]
    match cursorAt sources winner.source i with
    | .error s => (.marked s, .done, [], trace)
    | .ok none => (.stop, .done, [], trace)
    | .ok (some item) => (.item item, .stream item, [], trace)

private def outcomeJson : Outcome → Json
  | .item entry => .arr #[toJson "item", entryJson entry]
  | .stop => toJson ["stop"]
  | .marked source => .arr #[toJson "marker", toJson source]

private def observations (sources : Array Source) (key reverse : Bool) :
    Nat → Pending → List Entry → List Json
  | 0, _, _ => []
  | n + 1, pending, entries =>
    let (value, next, rest, trace) := nextDemand sources key reverse pending entries
    .arr #[outcomeJson value, toJson (trace.map eventJson)] ::
      observations sources key reverse n next rest

private theorem tied_sources_remain_stable (k i j s t : Nat) (h : s < t) (rev : Bool) :
    before rev ⟨s, i, k⟩ ⟨t, j, k⟩ = true := by
  simp [before, h]

private theorem takeWinner_trace (rev : Bool) (entries : List Entry) (trace : List Event) :
    (takeWinner rev entries trace).2.2.2 = trace := by
  unfold takeWinner
  split <;> rfl

private theorem requeue_visits_only_prior_winner (sources : Array Source)
    (key rev : Bool) (winner : Entry) (entries : List Entry) :
    (nextDemand sources key rev (.requeue winner) entries).2.2.2 =
        [.pull winner.source (winner.index + 1)] ∨
      (nextDemand sources key rev (.requeue winner) entries).2.2.2 =
        [.pull winner.source (winner.index + 1), .key winner.source (winner.index + 1)] := by
  cases h : cursorAt sources winner.source (winner.index + 1) with
  | error s => simp [nextDemand, h]
  | ok result =>
    cases result with
    | none => simp [nextDemand, h, takeWinner_trace]
    | some entry =>
      cases admission : admitKey sources key entry with
      | error s => cases key <;> simp [nextDemand, h, admission, keyed]
      | ok accepted => cases accepted <;> cases key <;> simp [nextDemand, h, admission, takeWinner_trace, keyed]

private theorem prefixed_tail_suppresses_key (sources : Array Source)
    (key rev : Bool) (winner : Entry) :
    (nextDemand sources key rev (.delegate winner) []).2.2.2 =
      [.iter winner.source, .pull winner.source (winner.index + 1)] := by
  cases h : cursorAt sources winner.source (winner.index + 1) with
  | error s => simp [nextDemand, h]
  | ok res => cases res <;> simp [nextDemand, h]

private def parseSource (j : Json) : Except String Source := do
  let a ← j.getArr?
  unless a.size == 2 do throw "expected input values and a terminal behavior"
  let items ← (← a[0]!.getArr?).mapM Json.getNat?
  let raw ← a[1]!.getStr?
  let ending : End ← match raw with
    | "stop" => pure .stop
    | "fail" => pure .fail
    | _ => throw "unknown iterator terminal behavior"
  unless items.size ≤ 64 do throw "source too long"
  pure ⟨items, ending, none, []⟩

private def row (parse : Json → Except String Source) (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size == 4 do throw "expected sources, keyed, reverse, and demand"
  let srcs ← (← a[0]!.getArr?).mapM parse
  let key ← a[1]!.getBool?
  let rev ← a[2]!.getBool?
  let demand ← a[3]!.getNat?
  unless srcs.size ≤ 16 && demand ≤ 128 do throw "merge reference wire limit exceeded"
  unless srcs.all (fun s => (s.values.toList.zip s.values.toList.tail).all fun (a, b) =>
    if rev then b ≤ a else a ≤ b) do throw "source is not sorted"
  pure (toJson (observations srcs key rev demand .seed []))

def outputs (rows : List Json) : Except String (List Json) := rows.mapM (row parseSource)

private def readFault : String → Except String End
  | "stop" => pure .stop
  | "fail" => pure .fail
  | _ => throw "unknown callback fault"

private def parseFaultSource (j : Json) : Except String Source := do
  let a ← j.getArr?
  unless a.size == 4 do throw "expected source values, ending, admission, and key faults"
  let src ← parseSource (.arr #[a[0]!, a[1]!])
  let kind ← a[2]!.getStr?
  let initial ← if kind == "normal" then pure none else some <$> readFault kind
  let faults ← (← a[3]!.getArr?).toList.mapM fun raw => do
    let pair ← raw.getArr?
    unless pair.size == 2 do throw "expected key input index and behavior"
    let i ← pair[0]!.getNat?
    unless i < src.values.size do throw "key fault index does not identify an admitted value"
    let fault ← readFault (← pair[1]!.getStr?)
    pure (i, fault)
  let indexes := faults.map Prod.fst
  unless indexes.Nodup do throw "duplicate key fault"
  pure { src with initial, keyFaults := faults }

private theorem iter_stop_preserves_preceding_frontier
    (srcs : Array Source) (key : Bool) (s : Nat) (rest : List Nat)
    (entries : List Entry) (trace : List Event)
    (h : (srcs[s]? >>= Source.initial) = some .stop) :
    seed srcs key (s :: rest) entries trace = (.ok entries, trace ++ [.iter s]) := by
  simp [seed, h]

private theorem key_stop_rejects_only_tested_item
    (srcs : Array Source) (item : Entry)
    (h : (srcs[item.source]? >>= fun row => row.keyFaults.lookup item.index) = some .stop) :
    admitKey srcs true item = .ok none := by
  simp [admitKey, h]

def faultOutputs (rows : List Json) : Except String (List Json) := rows.mapM (row parseFaultSource)

end MoltPython.Spec.HeapMergeDemand
