import Lean.Data.Json
set_option autoImplicit false

namespace MoltPython.Spec.GroupBy
open Lean

inductive Token where
  | item (label : Nat)
  | stop | sourceError | keyError
  deriving DecidableEq, Repr

inductive TruthMode where
  | direct | convert | fail
  deriving DecidableEq, Repr

inductive Request where
  | outer
  | inner (id : Nat)
  deriving DecidableEq, Repr

structure Key where
  index : Nat
  label : Nat
  deriving DecidableEq, Repr

structure Current where
  key : Key
  index : Nat
  deriving DecidableEq, Repr

structure State where
  cursor : Nat := 0
  current : Option Current := none
  target : Option Key := none
  groups : Array Key := #[]
  active : Option Nat := none
  key0 : Option Key := none
  key1 : Option Key := none
  deriving DecidableEq, Repr

structure Plan where
  tokens : Array Token
  shared : Bool
  truth : TruthMode

private def event (name : String) (args : Array Json := #[]) : Json :=
  .arr (#[toJson name] ++ args)

private def emitToken : Token → Json
  | .item n => toJson n
  | .stop => toJson "stop"
  | .sourceError => toJson "source_error"
  | .keyError => toJson "key_error"

private def advance (p : Plan) (s : State) : State × Bool × List Json :=
  let token := (p.tokens[s.cursor]?).getD .stop
  let inBounds := s.cursor < p.tokens.size
  let i : Int := if inBounds then s.cursor else -1
  let pull := event "pull" #[toJson i, emitToken token]
  let next := if inBounds then { s with cursor := s.cursor + 1 } else s
  match token with
  | .stop => (next, false, [pull, event "end"])
  | .sourceError => (next, false, [pull, event "error" #[toJson "source"]])
  | .keyError =>
    (next, false, [pull, event "key" #[toJson i, emitToken token], event "error" #[toJson "key"]])
  | .item label =>
    let first := if label = 0 then s.key0 else s.key1
    let k := (if p.shared then first else none).getD ⟨s.cursor, label⟩
    let st := if label = 0 then { next with key0 := some k } else { next with key1 := some k }
    ({ st with current := some ⟨k, s.cursor⟩ }, true, [pull, event "key" #[toJson i, toJson label]])

private def equal (p : Plan) (target current : Key) : Option Bool × List Json :=
  if target == current then (some true, []) else
  let eq := event "eq" #[toJson target.index, toJson current.index]
  let same := target.label == current.label && target.index ≤ current.index
  match p.truth with
  | .direct => (some same, [eq])
  | .convert => (some same, [eq, event "truth" #[toJson same]])
  | .fail => (none, [eq, event "truth" #[toJson same], event "error" #[toJson "truth"]])

private def publish (s : State) (k : Key) : State × List Json :=
  let id := s.groups.size
  ({ s with target := some k, groups := s.groups.push k, active := some id },
    [event "group" #[toJson k.label, toJson id]])

private def requestOuter (p : Plan) : Nat → State → State × List Json
  | 0, s => (s, [event "budget"])
  | n + 1, s =>
    let (skip, trace) := match s.current, s.target with
      | none, _ => (some true, [])
      | some _, none => (some false, [])
      | some c, some t => equal p t c.key
    match skip, s.current with
    | none, _ => (s, trace)
    | some false, some c =>
      let (s', more) := publish s c.key
      (s', trace ++ more)
    | _, _ =>
      let (s', ok, more) := advance p s
      if ok then
        let (s'', finish) := requestOuter p n s'
        (s'', trace ++ more ++ finish)
      else (s', trace ++ more)

private def requestInner (p : Plan) (s : State) (id : Nat) : State × List Json :=
  match s.groups[id]? with
  | none => (s, [event "value" #[toJson "missing"]])
  | some target =>
    if s.active != some id then (s, [event "end"]) else
    let (s', ok, trace) :=
      if s.current.isSome then (s, true, []) else advance p s
    if !ok then (s', trace) else
    match s'.current with
    | none => (s', trace)
    | some c =>
      let (same, more) := equal p target c.key
      match same with
      | none => (s', trace ++ more)
      | some false => (s', trace ++ more ++ [event "end"])
      | some true =>
        ({ s' with current := none }, trace ++ more ++
          [event "value" #[.arr #[toJson c.index, toJson c.key.label]]])

private def run (p : Plan) : List Request → State → List Json
  | [], _ => []
  | q :: qs, s =>
    let (s', ask, trace) := match q with
      | .outer =>
        let (s', trace) := requestOuter p 5 { s with active := none }
        (s', toJson "outer", trace)
      | .inner id =>
        let (s', trace) := requestInner p s id
        (s', toJson id, trace)
    event "ask" #[ask] :: (trace ++ run p qs s')

theorem same_key_no_callback (p : Plan) (k : Key) : equal p k k = (some true, []) := by
  simp [equal]

theorem stale_cannot_pull (p : Plan) (s : State) (id : Nat) (k : Key)
    (existsGroup : s.groups[id]? = some k) (notActive : s.active ≠ some id) :
    requestInner p s id = (s, [event "end"]) := by
  simp [requestInner, existsGroup, notActive]

theorem stop_preserves_current (s : State) :
    (advance ⟨#[], false, .direct⟩ s).1.current = s.current := by
  simp [advance]

private def parseToken (j : Json) : Except String Token := do
  if let .ok n := j.getNat? then
    if n ≤ 1 then return .item n else throw "outside bounded labels"
  match ← j.getStr? with
  | "stop" => return .stop
  | "source_error" => return .sourceError
  | "key_error" => return .keyError
  | _ => throw "unknown source token"

private def parseRequest (j : Json) : Except String Request := do
  if let .ok n := j.getNat? then
    if n ≤ 3 then return .inner n else throw "outside bounded groups"
  if (← j.getStr?) = "outer" then return .outer
  throw "unknown request"

private def row (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size = 4 do throw "expected source, requests, share flag and truth mode"
  let input ← a[0]!.getArr?
  let requests ← a[1]!.getArr?
  unless input.size = 3 && requests.size ≤ 11 do throw "outside the bounded schedule"
  let shared : Bool ← fromJson? a[2]!
  let mode ← match ← a[3]!.getStr? with
    | "bool" => pure TruthMode.direct
    | "truth" => pure TruthMode.convert
    | "fail" => pure TruthMode.fail
    | _ => throw "unknown truth mode"
  let tokens ← input.mapM parseToken
  return toJson (run ⟨tokens, shared, mode⟩ (← requests.toList.mapM parseRequest) {})

def requestOutputs (rows : List Json) : Except String (List Json) := rows.mapM row

end MoltPython.Spec.GroupBy
