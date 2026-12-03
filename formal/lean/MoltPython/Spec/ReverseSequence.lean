import Lean.Data.Json

namespace MoltPython.Spec.ReverseSequence

open Lean

inductive Access where
  | item | indexError | stop | fail
  deriving DecidableEq

structure Cursor where
  position : Int
  holdsSource : Bool
  deriving DecidableEq

/-- A fallback reverse cursor is retired by exhaustion or any item error.
    IndexError and StopIteration are consumed; other errors are observable. -/
def advance (c : Cursor) (access : Access) : Cursor × List String × Json :=
  let index := c.position
  if index < 0 then (⟨-1, false⟩, [], Json.str "end")
  else
    let observe := ["get:" ++ toString index]
    match access with
    | .item => (⟨index - 1, true⟩, observe, toJson index)
    | .indexError | .stop => (⟨-1, false⟩, observe, Json.str "end")
    | .fail => (⟨-1, false⟩, observe, Json.str "RuntimeError")

theorem retired_has_no_callbacks (access : Access) :
    advance ⟨-1, false⟩ access = (⟨-1, false⟩, [], Json.str "end") := rfl

theorem item_error_retires (n : Nat) :
    (advance ⟨(n : Int), true⟩ .fail).1 = ⟨-1, false⟩ := by
  by_cases h : (n : Int) < 0 <;> simp [advance, h]

/-- Reading the hint does not change the stored index. A shrunken sequence
    reports zero rather than clipping the remaining position. -/
def hint (c : Cursor) (length : Nat) : Int :=
  let remaining := c.position + 1
  if (length : Int) < remaining then 0 else remaining

/-- Before 3.14, reversal consults length while the iterator still holds
    the source. From 3.14, a negative position is already inert. -/
private def stateActive (minor : Nat) (c : Cursor) : Bool :=
  if minor < 14 then c.holdsSource else decide (c.position ≥ 0)

private def hintEvents (minor : Nat) (c : Cursor) : List String :=
  if stateActive minor c then ["len"] else []

/-- The length callback may advance the iterator. Legacy CPython reads
    the cursor after it runs; newer CPython uses the pre-callback position. -/
private def callbackPosition (minor : Nat) (before after : Cursor) : Cursor :=
  if minor < 14 then after else before

private theorem legacy_hint_uses_live_cursor :
    hint (callbackPosition 13 ⟨2, true⟩ ⟨1, true⟩) 3 = 2 := rfl

private theorem modern_hint_uses_saved_cursor :
    hint (callbackPosition 14 ⟨2, true⟩ ⟨1, true⟩) 3 = 3 := rfl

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
  let cursor : Cursor := ⟨sourceLen - 1, true⟩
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

private def restoreCursor (minor : Nat) (c : Cursor) (requested : Int)
    (length : Except String Nat) : Cursor × List String × String :=
  if !stateActive minor c then (c, [], "none")
  else match length with
    | .error reason => (c, ["len"], reason)
    | .ok n =>
      let upper : Int := (n : Int) - 1
      let clipped := max (-1) (min requested upper)
      (⟨clipped, c.holdsSource⟩,
        ["len"], "none")

private theorem released_cursor_cannot_restore (minor : Nat) (value : Int)
    (length : Except String Nat) :
    restoreCursor minor ⟨-1, false⟩ value length = (⟨-1, false⟩, [], "none") := by
  simp [restoreCursor, stateActive]

private theorem positionless_cursor_cannot_restore_modern (minor : Nat) (held : Bool)
    (h : ¬minor < 14) (value : Int) (length : Except String Nat) :
    restoreCursor minor ⟨-1, held⟩ value length = (⟨-1, held⟩, [], "none") := by
  simp [restoreCursor, stateActive, h]

private theorem legacy_held_empty_can_restore :
    restoreCursor 13 ⟨-1, true⟩ 1 (.ok 3) = (⟨1, true⟩, ["len"], "none") := rfl

private def recipe (minor : Nat) (subclass : Bool) (c : Cursor) : Json :=
  let kind := if subclass then "subclass" else "reversed"
  if stateActive minor c then
    .arr #[toJson kind, toJson "source", toJson c.position]
  else
    .arr #[toJson kind, toJson "empty-tuple", Json.null]

private def observeState (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let width ← row.getObjValAs? Nat "width"
  let subclass ← row.getObjValAs? Bool "subclass"
  let phase ← row.getObjValAs? String "phase"
  let mode ← row.getObjValAs? String "state"
  let index ← row.getObjValAs? Int "index"
  let len ← row.getObjValAs? Int "length"
  let failLen ← row.getObjValAs? Bool "fail_length"
  if ![12, 13, 14, 15].contains minor || ![32, 64].contains width then
    throw "unsupported reverse state coordinate"
  let before : Cursor ← match phase with
    | "full" => pure ⟨2, true⟩
    | "empty" => pure ⟨-1, true⟩
    | "after-last-item" => pure (advance ⟨0, true⟩ .item).1
    | "after-stop" => pure (advance ⟨-1, true⟩ .item).1
    | "after-fault" => pure (advance ⟨0, true⟩ .fail).1
    | _ => throw "unknown reverse state phase"
  let accepted : Except String Int ← match mode with
    | "integer" | "subclass" => pure (.ok index)
    | "bool" => pure (.ok (if index == 0 then 0 else 1))
    | "index-only" | "other" => pure (.error "TypeError")
    | _ => throw "unknown reverse state operand"
  let front : Except String Nat := if failLen then .error "LookupError"
    else if len < 0 then .error "ValueError" else .ok len.toNat
  let limit : Int := (2 : Int) ^ (width - 1)
  let (after, events, outcome) := match accepted with
    | .error e => (before, [], e)
    | .ok n => if n < -limit || n ≥ limit then (before, [], "OverflowError")
        else restoreCursor minor before n front
  let (advanced, event, value) := advance after .item
  return .arr #[recipe minor subclass before, toJson events, toJson outcome,
    recipe minor subclass after, toJson event, value, recipe minor subclass advanced,
    if minor == 12 then Json.null else toJson "($self, /)",
    if minor == 12 then Json.null else toJson "($self, object, /)"]

def stateOutputs (rows : List Json) : Except String (List Json) := rows.mapM observeState

private def publicHintValue (count : Int) (throughOperator : Bool) : Json :=
  if throughOperator && count < 0 then toJson "ValueError" else toJson count

private def observeHint (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let phase ← row.getObjValAs? String "phase"
  let result ← row.getObjValAs? String "length_result"
  let reenter ← row.getObjValAs? Bool "reenter"
  let throughOperator ← row.getObjValAs? Bool "operator"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let before : Cursor ← match phase with
    | "full" => pure ⟨2, true⟩
    | "empty" => pure ⟨-1, true⟩
    | "after-last-item" => pure (advance ⟨0, true⟩ .item).1
    | "after-stop" => pure (advance ⟨-1, true⟩ .item).1
    | _ => throw "unknown reverse hint phase"
  let length : Except String Nat ← match result with
    | "normal" => pure (.ok 3)
    | "shrink" => pure (.ok 1)
    | "zero" => pure (.ok 0)
    | "negative" => pure (.error "ValueError")
    | "lookup-error" => pure (.error "LookupError")
    | "type-error" => pure (.error "TypeError")
    | _ => throw "unknown reverse length result"
  let (value, trace, after) :=
    if !stateActive minor before then (toJson (0 : Nat), [], before)
    else match length with
      | .error kind =>
        (if throughOperator && kind == "TypeError" then toJson (99 : Nat) else toJson kind,
          ["len"], before)
      | .ok size =>
        let (after, events, _) :=
          if reenter then advance before .item else (before, [], Json.null)
        (publicHintValue (hint (callbackPosition minor before after) size) throughOperator,
          ["len"] ++ events, after)
  let (_, afterTrace, afterValue) := advance after .item
  return .arr #[value, toJson trace, afterValue, toJson afterTrace,
    if minor == 12 then Json.null else toJson "($self, /)"]

def hintOutputs (rows : List Json) : Except String (List Json) := rows.mapM observeHint

/-- Write back a successful get only after callback effects. Legacy CPython
    decrements the live cursor, including a negative retained position. -/
private def finishItem (minor : Nat) (before after : Cursor) : Cursor :=
  ⟨(callbackPosition minor before after).position - 1, after.holdsSource⟩

private theorem legacy_reentrant_negative_position :
    finishItem 13 ⟨3, true⟩ ⟨-1, true⟩ = ⟨-2, true⟩ := rfl

private theorem modern_reentrant_negative_position :
    finishItem 14 ⟨3, true⟩ ⟨-1, true⟩ = ⟨2, true⟩ := rfl

private def observeReentrantItem (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let length ← row.getObjValAs? Nat "length"
  let action ← row.getObjValAs? String "action"
  let amount ← row.getObjValAs? Int "amount"
  if ![12, 13, 14, 15].contains minor || length < 3 || length > 64 then
    throw "unsupported reentrant reverse item coordinate"
  let before : Cursor := ⟨(length : Int) - 1, true⟩
  let (during, callback) ← match action with
    | "pull" =>
      if amount < 0 || amount ≥ (length : Int) then throw "unsupported nested pull count"
      else pure <| (List.replicate amount.toNat Access.item).foldl (fun (c, trace) access =>
        let (following, newTrace, _) := advance c access
        (following, trace ++ newTrace)) (before, [])
    | "set" =>
      if amount < -100 || amount > 100 then throw "unsupported nested state"
      else
        let (restored, trace, _) := restoreCursor minor before amount (.ok length)
        pure (restored, trace)
    | _ => throw "unknown reentrant reverse item action"
  let after := finishItem minor before during
  let events := ["get:" ++ toString before.position] ++ callback
  let observedHint := if stateActive minor after then hint after length else 0
  let hints := hintEvents minor after ++ hintEvents minor after
  let (results, trace, _) := (List.replicate (length + 1) Access.item).foldl
    (fun (items, trace, c) access =>
      let (following, events, value) := advance c access
      (items ++ [value], trace ++ events, following)) ([], [], after)
  return .arr #[toJson before.position, recipe minor false after, toJson observedHint,
    publicHintValue observedHint true, toJson results, toJson (events ++ hints ++ trace)]

def reentrantItemOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM observeReentrantItem

end MoltPython.Spec.ReverseSequence
