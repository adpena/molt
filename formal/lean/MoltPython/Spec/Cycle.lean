import Lean.Data.Json
set_option autoImplicit false

/- GIL-bound bounded source and finalizer reentry. The source is owned solely
   by the cycle. The finalizer may request replay values but cannot mutate
   the cache or start another callback. -/
namespace MoltPython.Spec.Cycle
open Lean

inductive Era where
  | legacy
  | atomicIndex
  deriving DecidableEq, Repr

inductive SourceStep where
  | value (n : Nat)
  | error
  | stop
  deriving DecidableEq, Repr

inductive Result where
  | value (n : Nat)
  | error
  | stop
  deriving DecidableEq, Repr

inductive Event where
  | source (step : SourceStep)
  | release
  | inner (result : Result)
  | outer (result : Result)
  deriving DecidableEq, Repr

inductive State where
  | capture (rest : List SourceStep) (cache : Array Nat)
  | replay (cache : Array Nat) (index : Nat)
  deriving Repr

def read (cache : Array Nat) (index : Nat) : Result × Nat :=
  if cache.isEmpty then (.stop, 0)
  else
    let i := index % cache.size
    (.value (cache[i]?.getD 0), (i + 1) % cache.size)

def reenter (cache : Array Nat) : Nat → Nat → List Event × Nat
  | 0, index => ([], index)
  | n + 1, index =>
    let (x, next) := read cache index
    let (trace, final) := reenter cache n next
    (.inner x :: trace, final)

def step (era : Era) (callbacks : Nat) : State → List Event × State
  | .replay cache index =>
    let (x, next) := read cache index
    ([.outer x], .replay cache next)
  | .capture (.value n :: rest) cache =>
    ([.source (.value n), .outer (.value n)], .capture rest (cache.push n))
  | .capture (.error :: rest) cache =>
    ([.source .error, .outer .error], .capture rest cache)
  | .capture (.stop :: _) cache =>
    let (trace, live) := reenter cache callbacks 0
    let (x, next) := read cache (if era = .legacy then live else 0)
    ([.source .stop, .release] ++ trace ++ [.outer x], .replay cache next)
  | .capture [] cache =>
    let (trace, live) := reenter cache callbacks 0
    let (x, next) := read cache (if era = .legacy then live else 0)
    ([.source .stop, .release] ++ trace ++ [.outer x], .replay cache next)

def runSteps (era : Era) (callbacks : Nat) : Nat → State → List Event
  | 0, _ => []
  | n + 1, state =>
    let (events, next) := step era callbacks state
    events ++ runSteps era callbacks n next

def run (era : Era) (callbacks steps : Nat) (source : List SourceStep) : List Event :=
  runSteps era callbacks steps (.capture source #[])

theorem replay_has_no_source (era : Era) (callbacks : Nat) (cache : Array Nat) (index : Nat) :
    (step era callbacks (.replay cache index)).1 = [.outer (read cache index).1] := by
  simp [step]

theorem arbitrary_error_preserves_cache (era : Era) (callbacks : Nat)
    (rest : List SourceStep) (cache : Array Nat) :
    step era callbacks (.capture (.error :: rest) cache) =
      ([.source .error, .outer .error], .capture rest cache) := rfl

theorem no_callback_same_transition (cache : Array Nat) :
    step .legacy 0 (.capture [] cache) = step .atomicIndex 0 (.capture [] cache) := rfl

theorem reentry_distinguishes_eras :
    (step .legacy 1 (.capture [] #[0, 1])).1 ≠
      (step .atomicIndex 1 (.capture [] #[0, 1])).1 := by decide

private def encodeSource : SourceStep → String
  | .value n => "v" ++ toString n
  | .error => "error"
  | .stop => "stop"

private def encodeResult : Result → Json
  | .value n => toJson n
  | .error => toJson "error"
  | .stop => toJson "stop"

private def encodeEvent : Event → Json
  | .source e => Json.arr #[toJson "source", toJson (encodeSource e)]
  | .release => Json.arr #[toJson "release"]
  | .inner r => Json.arr #[toJson "inner", encodeResult r]
  | .outer r => Json.arr #[toJson "outer", encodeResult r]

private def decodeSource (j : Json) : Except String SourceStep := do
  if let .ok n := j.getNat? then
    if n ≤ 4 then return .value n
    else throw "outside the bounded source values"
  match ← j.getStr? with
  | "error" => return .error
  | "stop" => return .stop
  | _ => throw "unknown source token"

private def row (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size = 4 do throw "expected version flag, callback count, step count and source"
  let modern : Bool ← fromJson? a[0]!
  let callbacks ← a[1]!.getNat?
  let steps ← a[2]!.getNat?
  let source ← a[3]!.getArr?
  unless callbacks ≤ 4 && steps ≤ 9 && source.size ≤ 6 do throw "outside the bounded schedule"
  let source ← source.toList.mapM decodeSource
  let era := if modern then Era.atomicIndex else Era.legacy
  return toJson ((run era callbacks steps source).map encodeEvent)

def requestOutputs (rows : List Json) : Except String (List Json) := rows.mapM row

end MoltPython.Spec.Cycle
