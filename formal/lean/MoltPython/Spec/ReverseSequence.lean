import Lean.Data.Json

namespace MoltPython.Spec.ReverseSequence

open Lean

inductive Access where
  | item | indexError | stop | fail
  deriving DecidableEq

structure Cursor where
  position : Option Nat
  holdsSource : Bool
  deriving DecidableEq

/-- A fallback reverse cursor is retired by exhaustion or any item error.
    IndexError and StopIteration are consumed; other errors are observable. -/
def advance (c : Cursor) (access : Access) : Cursor × List String × Json :=
  match c.position with
  | none => (⟨none, false⟩, [], Json.str "end")
  | some i =>
    let observe := ["get:" ++ toString i]
    match access with
    | .item =>
      (⟨if i == 0 then none else some (i - 1), true⟩, observe, toJson i)
    | .indexError | .stop => (⟨none, false⟩, observe, Json.str "end")
    | .fail => (⟨none, false⟩, observe, Json.str "RuntimeError")

theorem retired_has_no_callbacks (access : Access) :
    advance ⟨none, false⟩ access = (⟨none, false⟩, [], Json.str "end") := rfl

theorem item_error_retires (n : Nat) :
    (advance ⟨some n, true⟩ .fail).1 = ⟨none, false⟩ := rfl

/-- Reading the hint does not change the stored index. A shrunken sequence
    reports zero rather than clipping the remaining position. -/
def hint (c : Cursor) (length : Nat) : Nat :=
  match c.position with
  | none => 0
  | some i => if length < i + 1 then 0 else i + 1

private def hintEvents (minor : Nat) (c : Cursor) : List String :=
  if (if minor < 14 then c.holdsSource else c.position.isSome) then ["len"] else []

private def payload (tag : String) (trace : List String) : Json :=
  Json.mkObj [("construct", toJson tag), ("trace", toJson trace)]

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let hook ← row.getObjValAs? String "hook"
  let itemSlot ← row.getObjValAs? Bool "item_slot"
  let sourceLen ← row.getObjValAs? Int "length"
  let observedLen ← row.getObjValAs? Nat "hint_length"
  let fault ← row.getObjValAs? String "fault"
  let access : Access ← match fault with
    | "item" => pure .item
    | "index-error" => pure .indexError
    | "stop" => pure .stop
    | "fail" => pure .fail
    | _ => throw "unknown item outcome"
  match hook with
  | "value" => return payload "value" ["reversed"]
  | "fail" => return payload "ValueError" ["reversed"]
  | "disabled" => return payload "TypeError" []
  | "absent" => pure ()
  | _ => throw "unknown reversed hook"
  if !itemSlot then return payload "TypeError" []
  if sourceLen < 0 then return payload "ValueError" ["len"]
  let cursor : Cursor := ⟨if sourceLen == 0 then none else some (sourceLen.toNat - 1), true⟩
  let (next, trace, first) := advance cursor access
  let step (result : Json) (events : List String) (c : Cursor) :=
    Json.mkObj [("next", result), ("trace", toJson events), ("hint", toJson (hint c observedLen)),
      ("hint_trace", toJson (hintEvents minor c))]
  let steps := [step first trace next]
  let (rest, _) := ([.item, .item, .item, .item] : List Access).foldl (fun (acc, c) pull =>
    let (new, trace, result) := advance c pull
    (acc ++ [step result trace new], new)) (steps, next)
  return Json.mkObj [("construct", toJson "cursor"), ("trace", toJson (["len"] : List String)),
    ("hint", toJson (hint cursor observedLen)),
    ("hint_trace", toJson (hintEvents minor cursor)),
    ("steps", toJson rest)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.ReverseSequence
