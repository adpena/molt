import Lean.Data.Json
set_option autoImplicit false

namespace MoltPython.Spec.Compress
open Lean

inductive Role where
  | data | selector | truth
  deriving DecidableEq, Repr
inductive Token where
  | yes | no | badTruth | end | error
  deriving DecidableEq, Repr
inductive Event where
  | pull (r : Role) (i : Nat) | truth (r : Role) (i : Nat)
  deriving DecidableEq, Repr
inductive Reply where
  | item (i : Nat) | end (r : Role) | error (r : Role)
  deriving DecidableEq, Repr
structure State where
  dataCursor : Nat
  selectorCursor : Nat
  deriving DecidableEq, Repr
structure Plan where
  data : Nat → Token
  selectors : Nat → Token
  alias : Bool

def advance (p : Plan) : Nat → State → Reply × State × List Event
  | 0, s => (.end .data, s, [])
  | fuel+1, s =>
    let di := s.dataCursor
    let d := {s with dataCursor := di+1}
    let de := Event.pull .data di
    match p.data di with
    | .end => (.end .data, d, [de])
    | .error => (.error .data, d, [de])
    | _ =>
      let si := if p.alias then d.dataCursor else d.selectorCursor
      let role := if p.alias then Role.data else .selector
      let x := if p.alias then p.data si else p.selectors si
      let s' := if p.alias then {d with dataCursor := si+1} else {d with selectorCursor := si+1}
      let se := Event.pull role si
      match x with
      | .end => (.end role, s', [de, se])
      | .error => (.error role, s', [de, se])
      | .badTruth => (.error .truth, s', [de, se, .truth role si])
      | .yes => (.item di, s', [de, se, .truth role si])
      | .no =>
        let (out, doneState, trail) := advance p fuel s'
        (out, doneState, [de, se, .truth role si] ++ trail)

theorem data_end_does_not_pull_selector (p : Plan) (fuel : Nat) (s : State)
    (ended : p.data s.dataCursor = .end) :
    advance p (fuel+1) s =
      (.end .data, {s with dataCursor := s.dataCursor+1}, [.pull .data s.dataCursor]) := by
  simp [advance, ended]

theorem data_failure_precedes_selector (p : Plan) (fuel : Nat) (s : State)
    (failed : p.data s.dataCursor = .error) :
    advance p (fuel+1) s =
      (.error .data, {s with dataCursor := s.dataCursor+1}, [.pull .data s.dataCursor]) := by
  simp [advance, failed]

theorem separate_selector_end_consumes_datum (p : Plan) (fuel : Nat) (s : State)
    (apart : p.alias = false) (datum : p.data s.dataCursor = .yes)
    (ended : p.selectors s.selectorCursor = .end) :
    advance p (fuel+1) s =
      (.end .selector, ⟨s.dataCursor+1, s.selectorCursor+1⟩,
       [.pull .data s.dataCursor, .pull .selector s.selectorCursor]) := by
  simp [advance, apart, datum, ended]

theorem aliased_selector_uses_next_shared_position (p : Plan) (fuel : Nat) (s : State)
    (aliased : p.alias = true) (datum : p.data s.dataCursor = .yes)
    (ended : p.data (s.dataCursor+1) = .end) :
    advance p (fuel+1) s =
      (.end .data, ⟨s.dataCursor+2, s.selectorCursor⟩,
       [.pull .data s.dataCursor, .pull .data (s.dataCursor+1)]) := by
  simp [advance, aliased, datum, ended, Nat.add_assoc]

private def roleName : Role → String
  | .data => "data" | .selector => "selector" | .truth => "truth"
private def encodeReply : Reply → Json
  | .item i => Json.arr #[toJson "yield", toJson "data", toJson i]
  | .end r => Json.arr #[toJson "end", toJson (roleName r), toJson true, toJson true]
  | .error r => Json.arr #[toJson "error", toJson (roleName r)]
private def encodeEvent : Event → Json
  | .pull r i => Json.arr #[toJson "pull", toJson (roleName r), toJson i]
  | .truth r i => Json.arr #[toJson "truth", toJson (roleName r), toJson i]
private def outputs (p : Plan) : Nat → State → List Json
  | 0, _ => []
  | n+1, s =>
    let (reply, s', trace) := advance p 4 s
    Json.arr #[encodeReply reply, toJson (trace.map encodeEvent)] :: outputs p n s'

def trace (data sels : List Token) (alias : Bool) : List Json :=
  outputs ⟨fun i => (data[i]?).getD .end, fun i => (sels[i]?).getD .end, alias⟩ 5 ⟨0, 0⟩

private def parseToken (j : Json) : Except String Token := do
  match ← j.getStr? with
  | "true" => pure .yes
  | "false" => pure .no
  | "truth_error" => pure .badTruth
  | "end" => pure .end
  | "error" => pure .error
  | _ => throw "unknown compression input token"

private def row (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size = 3 do throw "expected data schedule, selector schedule, and alias flag"
  let data ← a[0]!.getArr?
  let sel ← a[1]!.getArr?
  let alias : Bool ← fromJson? a[2]!
  unless data.size = 3 && sel.size = (if alias then 0 else 2) do
    throw "outside the bounded source schedule"
  return toJson (trace (← data.toList.mapM parseToken) (← sel.toList.mapM parseToken) alias)

def requestOutputs (rows : List Json) : Except String (List Json) := rows.mapM row

end MoltPython.Spec.Compress
