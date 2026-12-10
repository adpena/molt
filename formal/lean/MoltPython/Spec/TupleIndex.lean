import Lean.Data.Json
import MoltPython.Spec.SliceGeometry

/-! Bounded tuple.index callback observations using shared forward slice geometry. -/
set_option autoImplicit false

namespace MoltPython.Spec.TupleIndex

open Lean

private inductive Bound where
  | omitted | converted (n : Int) | bad | raises

private inductive Result where
  | found (atIndex : Nat) | missing | badBound | callbackError
  deriving DecidableEq

private inductive Mode where
  | identity | eqRaises | truth | falsy | truthRaises | reflected | miss
  deriving DecidableEq

private def convert (name : String) : Bound → List String × Except Result (Option Int)
  | .omitted => ([], .ok none)
  | .converted n => ([name], .ok (some n))
  | .bad => ([name], .error .badBound)
  | .raises => ([name], .error .callbackError)

private def compareItem (mode : Mode) (pos : Nat) : List String × Except Result Bool :=
  if mode = .identity then ([], .ok true)
  else
    let eq := "eq:" ++ toString pos
    if pos ≠ 1 then ([eq], .ok false)
    else match mode with
      | .eqRaises => ([eq], .error .callbackError)
      | .truthRaises => ([eq, "truth"], .error .callbackError)
      | .truth => ([eq, "truth"], .ok true)
      | .falsy => ([eq, "truth"], .ok false)
      | .reflected => ([eq, "reflected:1"], .ok true)
      | _ => ([eq], .ok false)

private def search (comparison : Nat → List String × Except Result Bool) :
    List Nat → List String × Result
  | [] => ([], .missing)
  | pos :: rest =>
    let (called, evaluated) := comparison pos
    match evaluated with
    | .error err => (called, err)
    | .ok true => (called, .found pos)
    | .ok false =>
      let (effects, outcome) := search comparison rest
      (called ++ effects, outcome)

private theorem hit_stops_before_suffix
    (comparison : Nat → List String × Except Result Bool) (pos : Nat)
    (rest : List Nat) (trace : List String) (h : comparison pos = (trace, .ok true)) :
    search comparison (pos :: rest) = (trace, .found pos) := by simp [search, h]

private theorem error_stops_before_suffix
    (comparison : Nat → List String × Except Result Bool) (pos : Nat)
    (rest : List Nat) (trace : List String) (err : Result)
    (h : comparison pos = (trace, .error err)) :
    search comparison (pos :: rest) = (trace, err) := by simp [search, h]

private theorem miss_continues
    (comparison : Nat → List String × Except Result Bool) (pos : Nat)
    (rest : List Nat) (trace : List String) (h : comparison pos = (trace, .ok false)) :
    search comparison (pos :: rest) =
      (trace ++ (search comparison rest).1, (search comparison rest).2) := by
  simp [search, h]

private def observe (left right : Bound) (mode : Mode) : List String × Result :=
  let (started, lo) := convert "start" left
  match lo with
  | .error err => (started, err)
  | .ok enter =>
    let (stopped, hi) := convert "stop" right
    match hi with
    | .error err => (started ++ stopped, err)
    | .ok leave =>
      let (effects, result) := search (compareItem mode) (SliceGeometry.positions 3 ⟨enter, leave, 1⟩)
      (started ++ stopped ++ effects, result)

private theorem start_error_precedes_stop (right : Bound) (mode : Mode) :
    observe .raises right mode = (["start"], .callbackError) := rfl

private def bound (x : Json) : Except String Bound := do
  match x with
  | .null => return .omitted
  | .str "bad" => return .bad
  | .str "raise" => return .raises
  | _ => return .converted (← fromJson? x)

private def parseMode : String → Except String Mode
  | "identity" => .ok .identity
  | "eq-raises" => .ok .eqRaises
  | "truth" => .ok .truth
  | "falsy" => .ok .falsy
  | "truth-raises" => .ok .truthRaises
  | "reflected" => .ok .reflected
  | "miss" => .ok .miss
  | _ => .error "unknown tuple index comparison"

private def encode : Result → Json
  | .found index => toJson index
  | .missing => toJson "ValueError"
  | .badBound => toJson "TypeError"
  | .callbackError => toJson "same-error"

def probe (row : Json) : Except String Json := do
  let fields ← row.getArr?
  unless fields.size = 4 do throw "expected two bounds, comparison mode and tuple kind"
  if fields[0]! == .null && fields[1]! != .null then throw "stop without start"
  let left ← bound fields[0]!
  let right ← bound fields[1]!
  let mode ← parseMode (← fromJson? fields[2]!)
  let _ : Bool ← fromJson? fields[3]!
  let (events, answer) := observe left right mode
  return Json.arr #[toJson events, encode answer]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end MoltPython.Spec.TupleIndex
