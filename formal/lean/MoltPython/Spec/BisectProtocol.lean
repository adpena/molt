import Lean.Data.Json

/-! Argument and sequence admission for the versioned _bisect protocol. -/
set_option autoImplicit false

namespace MoltPython.Spec

private def raise (kind : String) (identity : Bool := false) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson "raise", Lean.toJson kind, Lean.toJson identity]

private def result (trace : List Lean.Json) (answer : Lean.Json) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson trace, answer]

private def hit (name : String) (index : Nat) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson name, Lean.toJson index]

private def scan : Nat → Nat → Nat → Bool → String →
    List Lean.Json → List Lean.Json × Except String Nat
  | 0, lo, _, _, _, trace => (trace, .ok lo)
  | ticks + 1, lo, hi, left, key, trace =>
    if lo >= hi then (trace, .ok lo)
    else
      let mid := lo + (hi - lo) / 2
      let afterItem := trace ++ [hit "get" mid]
      match ([1, 3, 3, 4, 7] : List Nat)[mid]? with
      | none => (afterItem, .error "IndexError")
      | some item =>
        let afterKey := if key == "none" then afterItem else afterItem ++ [hit "key" item]
        if key == "fail" then (afterKey, .error "Failure")
        else if (if left then item < 3 else item ≤ 3) then
          scan ticks (mid + 1) hi left key afterKey
        else scan ticks lo mid left key afterKey

private theorem empty_search_does_not_call_items
    (ticks lo hi : Nat) (left : Bool) (key : String) (trace : List Lean.Json)
    (closed : lo ≥ hi) : scan ticks lo hi left key trace = (trace, .ok lo) := by
  cases ticks <;> simp [scan, closed]

private inductive SequenceShape where
  | full | lengthOnly | itemOnly | mapping | proxy | pythonDict
  | installsItem | removesItem | failingLength

private def SequenceShape.parse : String → Except String SequenceShape
  | "full" => pure .full
  | "noindex" => pure .lengthOnly
  | "item-only" => pure .itemOnly
  | "mapping" => pure .mapping
  | "proxy" => pure .proxy
  | "python-dict" => pure .pythonDict
  | "installs-item" => pure .installsItem
  | "removes-item" => pure .removesItem
  | "failing-length" => pure .failingLength
  | _ => throw "unknown sequence shape"

private def lengthThenSlot (shape : SequenceShape) (needsLength : Bool) :
    List Lean.Json × Except String Unit :=
  let len := [Lean.toJson ["len"]]
  match shape, needsLength with
  | .mapping, _ | .proxy, _ | .itemOnly, true => ([], .error "TypeError")
  | .lengthOnly, true | .removesItem, true => (len, .error "TypeError")
  | .lengthOnly, false | .installsItem, false => ([], .error "TypeError")
  | .failingLength, true => (len, .error "Failure")
  | _, true => (len, .ok ())
  | _, false => ([], .ok ())

private theorem slot_installation_can_follow_length :
    (lengthThenSlot .installsItem false).2 = .error "TypeError" ∧
    (lengthThenSlot .installsItem true).2 = .ok () := ⟨rfl, rfl⟩

private theorem slot_removal_can_follow_length :
    (lengthThenSlot .removesItem false).2 = .ok () ∧
    (lengthThenSlot .removesItem true).2 = .error "TypeError" := ⟨rfl, rfl⟩

private def probe (row : Lean.Json) : Except String Lean.Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported bisect version"
  let operation ← row.getObjValAs? String "operation"
  if !["left", "right", "insert-left", "insert-right"].contains operation then
    throw "unknown bisect operation"
  let lo ← row.getObjValAs? String "lo"
  let hi ← row.getObjValAs? String "hi"
  let key ← row.getObjValAs? String "key"
  let seq ← row.getObjValAs? String "seq" >>= SequenceShape.parse
  if !["plain", "negative", "bad"].contains lo then throw "unknown lower bound"
  if !["default", "minus-one", "minus-two", "index", "overflow", "empty"].contains hi then
    throw "unknown upper bound"
  if !["none", "log", "fail"].contains key then throw "unknown key action"
  let tracedLo := if lo == "plain" then [] else [Lean.toJson ["index", "lo"]]
  if lo == "bad" then return result tracedLo (raise "TypeError")
  if lo == "negative" && minor >= 15 then return result tracedLo (raise "ValueError")
  let tracedHi := if hi == "index" || hi == "overflow" then tracedLo ++ [Lean.toJson ["index", "hi"]]
    else tracedLo
  if hi == "overflow" then return result tracedHi (raise "OverflowError")
  let insert := operation.startsWith "insert"
  let afterNeedle := if insert && key != "none" then tracedHi ++ [hit "key" 3] else tracedHi
  if insert && key == "fail" then return result afterNeedle (raise "Failure" true)
  if lo == "negative" then return result afterNeedle (raise "ValueError")
  let useLength := hi == "default" || hi == "minus-one"
  let (lengthEvents, slot) := lengthThenSlot seq useLength
  let afterLength := afterNeedle ++ lengthEvents
  if let .error kind := slot then
    return result afterLength (raise kind (kind == "Failure"))
  let bound := if useLength then 5 else if hi == "index" then 4 else 0
  let (trace, answer) := scan (bound + 1) 0 bound (operation.endsWith "left") key afterLength
  match answer with
  | .error err => return result trace (raise err (err == "Failure"))
  | .ok pos =>
    if insert then
      return result (trace ++ [Lean.Json.arr #[Lean.toJson "insert", Lean.toJson pos,
        Lean.toJson (3 : Nat)]]) (Lean.Json.arr #[Lean.toJson "return", Lean.Json.null])
    else return result trace (Lean.Json.arr #[Lean.toJson "return", Lean.toJson pos])

def bisectProtocolOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probe

end MoltPython.Spec
