import Lean.Data.Json

open Lean
namespace MoltStringTranslate

inductive Reply where
  | copy | erase | code (value : Int) | str (values : List Nat)
  | invalid | failure
  deriving Repr

inductive Result where
  | text (values : List Nat) | rangeError | typeError | callbackError | limit
  deriving Repr

inductive Mode where
  | ascii | slow | skipDeleted

abbrev Scripts := List (Nat × List Reply)
abbrev Cache := List (Nat × List Nat)

def replace (reply : Reply) (key : Nat) : Result :=
  match reply with
  | .copy => .text [key]
  | .erase => .text []
  | .code value =>
    if value < 0 || value > 0x10ffff then .rangeError else .text [value.toNat]
  | .str values => .text values
  | .invalid => .typeError
  | .failure => .callbackError

def ask (scripts : Scripts) (key : Nat) : Reply × Scripts :=
  match scripts with
  | [] => (.copy, [])
  | (k, actions) :: tail =>
    if k = key then
      match actions with
      | [] => (.copy, scripts)
      | [a] => (a, scripts)
      | a :: next => (a, (k, next) :: tail)
    else
      let (reply, next) := ask tail key
      (reply, (k, actions) :: next)

def loop (fuel : Nat) (mode : Mode) (input : List Nat) (scripts : Scripts)
    (cache : Cache) (events acc : List Nat) : List Nat × Result :=
  match fuel, input with
  | _, [] => (events.reverse, .text acc.reverse)
  | 0, _ :: _ => (events.reverse, .limit)
  | f + 1, key :: rest =>
    let cached : Option (List Nat) := match mode with
      | .ascii => cache.lookup key
      | _ => none
    match cached with
    | some replacement =>
      loop f mode rest scripts cache events (replacement.reverse ++ acc)
    | none =>
      let (reply, scripts') := ask scripts key
      let events' := key :: events
      match replace reply key with
      | .text replacement =>
        match mode, reply with
        | .ascii, .erase => loop f mode rest scripts' ((key, []) :: cache) events' acc
        | .ascii, _ =>
          match replacement with
          | [c] =>
            if c < 128 then
              loop f mode rest scripts' ((key, [c]) :: cache) events' (c :: acc)
            else
              loop f .slow input scripts' [] events' acc
          | _ => loop f .slow input scripts' [] events' acc
        | .slow, .erase => loop f .skipDeleted rest scripts' [] events' acc
        | .slow, _ => loop f .slow rest scripts' [] events' (replacement.reverse ++ acc)
        | .skipDeleted, .erase => loop f .skipDeleted rest scripts' [] events' acc
        | .skipDeleted, _ => loop f .slow input scripts' [] events' acc
      | error => (events'.reverse, error)

def codepoint (n : Nat) : Bool := n ≤ 0x10ffff

def rows (script : Json) : Except String (Nat × List Reply) := do
  let key ← script.getObjValAs? Nat "key"
  let inputs ← script.getObjValAs? (List Json) "replies"
  if !codepoint key || inputs.isEmpty then throw "invalid script key or reply list"
  let actions ← inputs.mapM fun x => do
    let kind ← x.getObjValAs? String "kind"
    match kind with
    | "copy" => pure Reply.copy
    | "erase" => pure Reply.erase
    | "code" => pure (Reply.code (← x.getObjValAs? Int "value"))
    | "str" =>
      let values ← x.getObjValAs? (List Nat) "value"
      if !values.all codepoint then throw "invalid replacement codepoint"
      pure (Reply.str values)
    | "invalid" => pure Reply.invalid
    | "failure" => pure Reply.failure
    | _ => throw "unknown mapping reply"
  pure (key, actions)

def errorOutput (name message : String) (original : Bool) : Json :=
  Json.mkObj [("error", toJson name), ("message", toJson message), ("original",toJson original)]

def outputs (cases : List Json) : Except String (List Json) := cases.mapM fun entry => do
  let input ← entry.getObjValAs? (List Nat) "text"
  let scripts ← (← entry.getObjValAs? (List Json) "scripts").mapM rows
  if !input.all codepoint || scripts.length != (scripts.map Prod.fst).eraseDups.length then
    throw "invalid source codepoint or duplicate script"
  let mode := if input.all (· < 128) then Mode.ascii else Mode.slow
  let (events, result) := loop (2 * input.length + 2) mode input scripts [] [] []
  let out ← match result with
    | .text values => pure (Json.mkObj [("text",toJson values)])
    | .rangeError => pure (errorOutput "ValueError" "character mapping must be in range(0x110000)" false)
    | .typeError => pure (errorOutput "TypeError" "character mapping must return integer, None or str" false)
    | .callbackError => pure (errorOutput "RuntimeError" "mapping failed" true)
    | .limit => throw "translation reference fuel exhausted"
  pure (Json.mkObj [("events",toJson events), ("result",out)])

end MoltStringTranslate

namespace MoltStringTranslate

def phaseWeight : Mode → Nat
  | .ascii => 2
  | .skipDeleted => 1
  | .slow => 0

theorem loop_not_limit (fuel : Nat) (mode : Mode) (input : List Nat)
    (scripts : Scripts) (cache : Cache) (events acc : List Nat)
    (enough : 2 * input.length + phaseWeight mode ≤ fuel) :
    (loop fuel mode input scripts cache events acc).2 ≠ .limit := by
  induction fuel generalizing mode input scripts cache events acc with
  | zero =>
    cases input with
    | nil => simp [loop]
    | cons key rest => simp at enough
  | succ fuel ih =>
    cases input with
    | nil => simp [loop]
    | cons key rest =>
      simp only [List.length_cons] at enough
      cases mode
      all_goals simp only [phaseWeight] at enough
      all_goals simp only [loop]
      all_goals
        repeat first
          | (apply ih; simp only [List.length_cons, phaseWeight]; omega)
          | contradiction
          | split
      all_goals
        change replace (ask scripts key).1 key ≠ .limit
        generalize (ask scripts key).1 = r
        cases r <;> simp [replace]
        split <;> simp

theorem initial_fuel_suffices (ascii : Bool) (input : List Nat) (scripts : Scripts) :
    (loop (2 * input.length + 2) (if ascii then .ascii else .slow)
      input scripts [] [] []).2 ≠ .limit := by
  apply loop_not_limit
  cases ascii <;> simp [phaseWeight]

end MoltStringTranslate
