import MoltPython.Spec.NextProtocol

/-! Filter owns the iterator once; each next operation consumes items until
a selected item or an exception. Public exhaustion is delegated to NextProtocol. -/
namespace MoltPython.Spec.FilterProtocol
set_option autoImplicit false
open Lean

private inductive Predicate where | item | boolean | callback
  deriving DecidableEq

private inductive Trial where
  | drop | accept | predicateError | predicateStop | truthError | truthStop
  | sourceError | sourceStop | noneItem
  deriving DecidableEq

private def predicate (name : String) : Except String Predicate :=
  match name with
  | "none" => pure .item
  | "bool" => pure .boolean
  | "custom" => pure .callback
  | _ => throw "unknown filter predicate"

private def trial (name : String) : Except String Trial :=
  match name with
  | "drop" => pure .drop
  | "accept" => pure .accept
  | "predicate-error" => pure .predicateError
  | "predicate-stop" => pure .predicateStop
  | "truth-error" => pure .truthError
  | "truth-stop" => pure .truthStop
  | "source-error" => pure .sourceError
  | "source-stop" => pure .sourceStop
  | "none-item" => pure .noneItem
  | _ => throw "unknown filter trial"

private abbrev Events := List (List String)
private abbrev Cursor := List Trial × Nat

private def advance (mode : Predicate) : List Trial → Nat → Events × NextProtocol.Step × Cursor
  | [], index => ([["pull", toString index]], .cleanEnd, ([], index))
  | current :: rest, index =>
    let pos := toString index
    let tail := (rest, index + 1)
    let start := [["pull", pos]]
    let events := start ++ (if mode == .callback then [["predicate", pos]] else [])
    let truthEvents := events ++ [["truth", pos]]
    match current with
    | .sourceError => (start, .failure "LookupError" "same-source-error", tail)
    | .sourceStop => (start, .stop "Finished" "same-source-stop", tail)
    | .predicateError => (events, .failure "LookupError" "same-predicate-error", tail)
    | .predicateStop => (events, .stop "Finished" "same-predicate-stop", tail)
    | .truthError => (truthEvents, .failure "LookupError" "same-truth-error", tail)
    | .truthStop => (truthEvents, .stop "Finished" "same-truth-stop", tail)
    | .accept => (truthEvents, .item s!"item:{pos}", tail)
    | .noneItem =>
      if mode == .callback then (truthEvents, .item "None", tail)
      else
        let (trace, result, cursor) := advance mode rest (index + 1)
        (events ++ trace, result, cursor)
    | .drop =>
      let (trace, result, cursor) := advance mode rest (index + 1)
      (truthEvents ++ trace, result, cursor)

private theorem dropped_and_failed_items_are_not_replayed :
    (advance .callback [.drop, .truthStop, .accept] 0).2.2 = ([.accept], 2) := rfl

private theorem true_predicate_returns_the_item_even_when_none :
    NextProtocol.observe true (advance .callback [.noneItem] 0).2.1 = ["return", "None"] := rfl

private def attempts (mode : Predicate) :
    List Bool → Cursor → List Json
  | [], _ => []
  | default :: later, (trials, index) =>
    let (trace, result, cursor) := advance mode trials index
    Json.arr #[toJson trace, toJson (NextProtocol.observe default result)] ::
      attempts mode later cursor

private def run (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let acquire ← row.getObjValAs? String "acquire"
  let mode ← row.getObjValAs? String "predicate" >>= predicate
  let trials ← row.getObjValAs? (List String) "trials" >>= List.mapM trial
  let defaults ← row.getObjValAs? (List Bool) "defaults"
  if ![12, 13, 14, 15].contains minor || !["ok", "error", "stop"].contains acquire ||
      trials.length > 12 || defaults.length > 8 ||
      (mode != .callback && trials.any (fun t => t == .predicateError || t == .predicateStop)) then
    throw "unsupported filter observation"
  let error : Json :=
    if acquire == "error" then toJson ["raise", "LookupError", "same-acquire-error"]
    else if acquire == "stop" then toJson ["raise", "Finished", "same-acquire-stop"]
    else Json.null
  let observed := if acquire == "ok" then attempts mode defaults (trials, 0) else []
  return Json.arr #[toJson [["iter"]], error, toJson observed]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM run
end MoltPython.Spec.FilterProtocol
