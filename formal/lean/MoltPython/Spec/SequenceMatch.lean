import Lean.Data.Json

/-! Bounded selected sequence-pattern observations from pinned CPython. -/
set_option autoImplicit false

namespace MoltPython.Spec

private def allWildcardEffects (len : Nat) : List String := ["length:" ++ toString len]

private theorem all_wildcards_do_not_extract_items (len : Nat) :
    (allWildcardEffects len).length = 1 := rfl

private def observeSequence (mode : String) (len : Nat) (iterator : String) (shrinks : Bool) :
    Lean.Json :=
  let result (events : List String) (answer : Lean.Json) := Lean.Json.arr #[Lean.toJson events, answer]
  let raised (kind : String) (same : Bool) :=
    Lean.Json.arr #[Lean.toJson "error", Lean.toJson kind, Lean.toJson same]
  let trace := allWildcardEffects len
  if (if mode == "fixed" then len != 3 else len < 2) then
    result trace (Lean.toJson ["miss"])
  else if mode == "all-wildcards" then
    result trace (Lean.toJson ["all-wildcards"])
  else if mode == "drop-rest" then
    let n := if shrinks then len - 1 else len
    let final := n - 1
    result (trace ++ ["item:0", "length:" ++ toString n, "item:" ++ toString final])
      (Lean.Json.arr #[Lean.toJson mode, Lean.toJson (1 : Nat), Lean.toJson n])
  else
    let iterTrace := trace ++ ["iterator"]
    let values : List Nat := if iterator == "short" then [9] else if iterator == "long"
      then [9, 8, 7, 6] else [9, 8, 7]
    if iterator == "fail" then result iterTrace (raised "RuntimeError" true)
    else if (if mode == "fixed" then values.length != 3 else values.length < 2) then
      result iterTrace (raised "ValueError" false)
    else if mode == "fixed" then
      result iterTrace (.arr ((Lean.toJson mode :: values.map Lean.toJson).toArray))
    else
      result iterTrace (.arr #[Lean.toJson mode, Lean.toJson (values.headD 0),
        Lean.toJson ((values.drop 1).take (values.length - 2)), Lean.toJson (values.getLastD 0)])

private def sequenceProbe (row : Lean.Json) : Except String Lean.Json := do
  let mode ← row.getObjValAs? String "pattern"
  let len ← row.getObjValAs? Nat "length"
  let iterator ← row.getObjValAs? String "iterator"
  let shrinks ← row.getObjValAs? Bool "shrinks"
  if !["fixed", "capture-rest", "drop-rest", "all-wildcards"].contains mode then throw "bad sequence pattern"
  if len < 1 || len > 4 then throw "outside modeled lengths"
  if !["short", "normal", "long", "fail"].contains iterator then throw "bad unpack iterator"
  return observeSequence mode len iterator shrinks

def sequenceMatchOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM sequenceProbe

end MoltPython.Spec
