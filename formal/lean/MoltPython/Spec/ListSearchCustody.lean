import Lean.Data.Json

namespace MoltPython.Spec.ListSearchCustody
open Lean

inductive Elem where
  | probe | needle | tail | replacement
  deriving DecidableEq, Repr

inductive Mode where
  | contains | count | index | remove
  deriving DecidableEq

inductive Effect where
  | appendFalse | dropFalse | replaceTrue | clearTrue | appendRaise | silent
  deriving DecidableEq

inductive Verdict where
  | yes | no | raised
  deriving DecidableEq

structure State where
  items : List Elem
  events : List String := []
  deriving DecidableEq

private def compare (effect : Effect) (item : Elem) (state : State) : Verdict × State :=
  if item = .needle then (.yes, state) else
    let name := if item = .probe then "probe" else if item = .tail then "tail" else "replacement"
    let traced := {state with events := state.events ++ [name]}
    if item ≠ .probe then (.no, traced) else
      match effect with
      | .appendFalse => (.no, {traced with items := traced.items ++ [.needle]})
      | .dropFalse => (.no, {traced with items := traced.items.drop 1})
      | .replaceTrue => (.yes, {traced with items := .replacement :: traced.items.drop 1})
      | .clearTrue => (.yes, {traced with items := []})
      | .appendRaise => (.raised, {traced with items := traced.items ++ [.needle]})
      | .silent => (.no, traced)

private inductive Progress where
  | matched (index : Nat)
  | done (count : Nat)
  | raised
  deriving DecidableEq

/-- Read each slot from the live list. Legal callbacks may invalidate the old
object-to-slot relation, but not rewind the cursor or renormalize its stop. -/
private def walk (mode : Mode) (effect : Effect) (stop : Nat) :
    Nat → Nat → Nat → State → Progress × State
  | 0, _, count, state => (.done count, state)
  | fuel + 1, index, count, state =>
    if index ≥ stop then (.done count, state) else
      match state.items[index]? with
      | none => (.done count, state)
      | some item =>
        match compare effect item state with
        | (.raised, updated) => (.raised, updated)
        | (.no, updated) => walk mode effect stop fuel (index + 1) count updated
        | (.yes, updated) =>
          if mode = .count then walk mode effect stop fuel (index + 1) (count + 1) updated
          else (.matched index, updated)

private def deleteMatched (state : State) (index : Nat) : State :=
  {state with items := state.items.eraseIdx index}

theorem identity_never_runs_compare (effect : Effect) (state : State) :
    compare effect .needle state = (.yes, state) := rfl

theorem remove_cannot_delete_after_clear (ev : List String) (index : Nat) :
    (deleteMatched ⟨[], ev⟩ index).items = [] := by
  cases index <;> rfl

theorem remove_deletes_current_slot (ev : List String) (rest : List Elem) :
    (deleteMatched ⟨.replacement :: rest, ev⟩ 0).items = rest := rfl

private def elemName : Elem → String
  | .probe => "probe"
  | .needle => "needle"
  | .tail => "tail"
  | .replacement => "replacement"

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let mode : Mode ← match (← row.getObjValAs? String "mode") with
    | "contains" => pure .contains | "count" => pure .count
    | "index" => pure .index | "remove" => pure .remove
    | _ => throw "unsupported list search"
  let name ← row.getObjValAs? String "case"
  let (e, items, reprRaises, bound) : Effect × List Elem × Bool × Option Int ← match name with
    | "identity" => pure (.silent, [.needle, .needle], false, none)
    | "append" => pure (.appendFalse, [.probe], false, none)
    | "drop" => pure (.dropFalse, [.probe, .needle, .tail], false, none)
    | "replace" => pure (.replaceTrue, [.probe, .tail], false, none)
    | "clear" => pure (.clearTrue, [.probe, .tail], false, none)
    | "raise" => pure (.appendRaise, [.probe], false, none)
    | "miss" => pure (.silent, [.tail], false, none)
    | "repr_raises" => pure (.silent, [], true, none)
    | "positive_stop" => pure (.appendFalse, [.probe], false, some 1)
    | "negative_stop" => pure (.appendFalse, [.probe, .tail], false, some (-1))
    | _ => throw "unsupported list search case"
  if bound.isSome && mode ≠ .index then throw "only index admits a bound"
  let stop := match bound with
    | none => 8
    | some s => (if s < 0 then s + (items.length : Int) else s).toNat
  let (progress, state) := walk mode e stop 8 0 0 ⟨items, []⟩
  let ret (v : Json) := Json.arr #[toJson "return", v]
  let err (msg : String) := Json.arr #[toJson "ValueError", toJson msg]
  let failure (where_ : String) := Json.arr #[toJson where_, toJson true]
  let (result, final) := match progress with
    | .raised => (failure "compare_error", state)
    | .matched index =>
      match mode with
      | .remove => (ret Json.null, deleteMatched state index)
      | .index => (ret (toJson index), state)
      | _ => (ret (toJson true), state)
    | .done count =>
      match mode with
      | .count => (ret (toJson count), state)
      | .contains => (ret (toJson false), state)
      | .remove => (err "list.remove(x): x not in list", state)
      | .index =>
        if minor < 14 then
          (if reprRaises then failure "repr_error" else err "needle is not in list",
           {state with events := state.events ++ ["repr"]})
        else (err "list.index(x): x not in list", state)
  return Json.arr #[toJson final.events, result, toJson (final.items.map elemName)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.ListSearchCustody
