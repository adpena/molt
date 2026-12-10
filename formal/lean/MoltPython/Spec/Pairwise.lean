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
