import MoltPython.Spec.NextProtocol
import MoltPython.Spec.Lockstep

/-! The transition for a public zip advance after iterator acquisition.
    Child slot observations reuse NextProtocol; streams may alias. The
    specification does not model result tuple allocation or reentrancy. -/
namespace MoltPython.Spec.ZipProtocol
set_option autoImplicit false
open Lean

abbrev StreamState := List (List NextProtocol.Step)

inductive Outcome where
  | row (items : List String)
  | child (step : NextProtocol.Step)
  | shorter (prior : Nat)
  | longer (prior : Nat)
  | exhausted
  deriving DecidableEq

structure Transition where
  remaining : StreamState
  visited : List Nat
  outcome : Outcome

private def takeStep (state : StreamState) (iterator : Nat) :
    NextProtocol.Step × StreamState :=
  match state[iterator]? with
  | some (head :: tail) => (head, state.set iterator tail)
  | _ => (.cleanEnd, state)

private def childStep : Lockstep.Take StreamState Nat Nat String NextProtocol.Step :=
  fun state iterator =>
    let (step, after) := takeStep state iterator
    let observed := match step with
      | .item value => Lockstep.Pull.item value
      | .cleanEnd | .stop _ _ => Lockstep.Pull.end (some step)
      | .failure _ _ | .noSlot _ => Lockstep.Pull.failure step
    (after, iterator, observed)

def advance (strict : Bool) (routes : List Nat) (state : StreamState) : Transition :=
  if routes.isEmpty then ⟨state, [], .exhausted⟩
  else
    let result := Lockstep.round childStep (fun _ => strict) state 0 routes
    ⟨result.state, result.events, match result.outcome with
      | .row values => .row values
      | .stopped (some step) | .fault step => .child step
      | .stopped none => .exhausted
      | .shorter prior => .shorter prior
      | .longer prior => .longer prior⟩

theorem empty_zip_has_no_child_observations (strict : Bool) (state : StreamState) :
    advance strict [] state = ⟨state, [], .exhausted⟩ := rfl

theorem strict_shorter_leaves_suffix_unvisited (v : String) (suffix : List Nat)
    (last : List NextProtocol.Step) :
    advance true (0 :: 1 :: suffix) [[.item v], [], last] =
      ⟨[[], [], last], [0, 1], .shorter 1⟩ := rfl

theorem strict_longer_consumes_one_witness_and_stops (v : String) (suffix : List Nat)
    (last tail : List NextProtocol.Step) :
    advance true (0 :: 1 :: suffix) [[], .item v :: tail, last] =
      ⟨[[], tail, last], [0, 1], .longer 1⟩ := rfl

theorem aliases_consume_the_same_stream (a b : String) (tail : List NextProtocol.Step) :
    advance true [0, 0] [.item a :: .item b :: tail] =
      ⟨[tail], [0, 0], .row [a, b]⟩ := rfl

theorem strict_probe_propagates_non_stop_failure (name witness : String)
    (tail : List Nat) :
    (advance true (0 :: 1 :: tail) [[], [.failure name witness]]).outcome =
      .child (.failure name witness) := rfl

private def display (outcome : Outcome) : List String :=
  match outcome with
  | .row items => "return" :: items
  | .child step => NextProtocol.observe false step
  | .exhausted => NextProtocol.observe false .cleanEnd
  | .shorter prior => mismatch "shorter" prior
  | .longer prior => mismatch "longer" prior
where
  mismatch (reason : String) (prior : Nat) : List String :=
    let referent := if prior == 1 then "argument 1" else s!"arguments 1-{prior}"
    ["raise", "ValueError", s!"zip() argument {prior + 1} is {reason} than {referent}"]

private def parseStep (input : String) : Except String NextProtocol.Step :=
  match input.splitOn ":" with
  | ["item", value] => pure (.item value)
  | ["stop", witness] => pure (.stop "StopIteration" witness)
  | ["error", witness] => pure (.failure "RuntimeError" witness)
  | ["end"] => pure .cleanEnd
  | _ => throw "unknown zip child observation"

private def repeatAdvance (strict : Bool) (routes : List Nat) :
    Nat → StreamState → List Json
  | 0, _ => []
  | count + 1, state =>
    let result := advance strict routes state
    Json.arr #[toJson result.visited, toJson (display result.outcome)] ::
      repeatAdvance strict routes count result.remaining

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let strict ← row.getObjValAs? Bool "strict"
  let routes ← row.getObjValAs? (List Nat) "routes"
  let streams ← row.getObjValAs? (List (List String)) "streams"
  let calls ← row.getObjValAs? Nat "calls"
  if calls == 0 || calls > 16 || routes.length > 8 || streams.length > 8 ||
      !(routes.all fun index => index < streams.length) then
    throw "invalid or unbounded zip input"
  let decoded ← streams.mapM fun stream => do
    if stream.length > 16 then throw "zip child schedule exceeds its bound"
    stream.mapM parseStep
  pure (Json.arr (repeatAdvance strict routes calls decoded).toArray)

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.ZipProtocol
