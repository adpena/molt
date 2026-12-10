import Lean.Data.Json

/-! Ordered dictionary entries and exact/subclass lookup observations. -/
set_option autoImplicit false

namespace MoltPython.Spec.DictKeyIdentity
open Lean

private structure Entry where
  key : String
  value : Nat

private def overwrite (key : String) (value : Nat) (entry : Entry) : Entry :=
  if entry.key == key then { entry with value := value } else entry

private theorem overwrite_preserves_entry_identity
    (key : String) (value : Nat) (entry : Entry) :
    (overwrite key value entry).key = entry.key := by
  unfold overwrite
  split <;> rfl

private theorem overwrite_preserves_order
    (key : String) (value : Nat) (entries : List Entry) :
    (entries.map (overwrite key value)).map Entry.key = entries.map Entry.key := by
  induction entries with
  | nil => rfl
  | cons head tail ih =>
    simp [overwrite_preserves_entry_identity, ih]

private def returnValue (value : Json) : Json := .arr #[toJson "return", value]

private def fault : Json :=
  .arr #[toJson "raise", toJson "ValueError", toJson true, toJson false]

private def missing : Json :=
  .arr #[toJson "raise", toJson "KeyError", toJson false, toJson true]

private def answer (trace : List Json) (result : Json) (entries : List Entry) : Json :=
  .arr #[toJson trace, result, toJson
    (entries.map (fun e => Json.arr #[toJson e.key, toJson e.value]))]

private def probe (row : Json) : Except String Json := do
  let op ← row.getObjValAs? String "operation"
  let relation ← row.getObjValAs? String "relation"
  let failure ← row.getObjValAs? String "failure"
  if !["assign", "setdefault", "pop", "reinsert", "getitem", "get"].contains op then
    throw "unknown dictionary operation"
  if !["same", "equal", "collision", "absent"].contains relation then
    throw "unknown dictionary key relation"
  if !["none", "hash", "equality"].contains failure then
    throw "unknown dictionary hook outcome"
  let entries : List Entry := [⟨"first", 1⟩, ⟨"other", 2⟩]
  let query := if relation == "same" then "first" else "query"
  let hash := toJson ["hash", query]
  if failure == "hash" then return answer [hash] fault entries
  let compared := relation == "equal" || relation == "collision"
  let trace := if compared then [hash, toJson ["eq", "first", query]] else [hash]
  if compared && failure == "equality" then return answer trace fault entries
  let found := relation == "same" || relation == "equal"
  let nine := toJson (9 : Nat)
  let one := toJson (1 : Nat)
  let appended := entries ++ [⟨query, 9⟩]
  let otherOnly := entries.drop 1
  match op with
  | "assign" =>
    let next := if found then entries.map (overwrite "first" 9) else appended
    return answer trace (returnValue .null) next
  | "setdefault" =>
    return answer trace (returnValue (if found then one else nine))
      (if found then entries else appended)
  | "pop" =>
    return if found then answer trace (returnValue one) otherOnly else answer trace missing entries
  | "reinsert" =>
    return if found then answer (trace ++ [hash]) (returnValue one) (otherOnly ++ [⟨query, 9⟩])
      else answer trace missing entries
  | "getitem" =>
    return if found then answer trace (returnValue one) entries else answer trace missing entries
  | _ =>
    return answer trace (returnValue (if found then one else toJson "fallback")) entries

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM probe

private inductive MissingOperation where
  | subscript | get | pop | popDefault | setDefault | contains
  deriving DecidableEq

private def decodeMissingOperation (op : String) : Except String MissingOperation :=
  match op with
  | "getitem" => .ok .subscript
  | "get" => .ok .get
  | "pop" => .ok .pop
  | "pop-default" => .ok .popDefault
  | "setdefault" => .ok .setDefault
  | "contains" => .ok .contains
  | _ => .error "unknown dictionary missing operation"

private def consultMissing (op : MissingOperation) (present : Bool) : Bool :=
  !present && decide (op = .subscript)

private theorem consultMissing_iff (op : MissingOperation) (present : Bool) :
    consultMissing op present = true ↔ present = false ∧ op = .subscript := by
  cases present <;> cases op <;> decide

private def methodError (name : String) (original : Bool := false) : Json :=
  .arr #[toJson "error", toJson name, toJson original]

private def probeMissing (row : Json) : Except String Json := do
  let op ← decodeMissingOperation (← row.getObjValAs? String "operation")
  let hook ← row.getObjValAs? String "hook"
  let present ← row.getObjValAs? Bool "present"
  if !["absent", "bound", "raises", "inserts", "instance", "noncallable",
      "descriptor-attribute-error", "descriptor-runtime-error"].contains hook then
    throw "unknown dictionary missing hook"
  let oneEntry (value : Nat) : List Entry := [⟨"key", value⟩]
  let entries := if present then oneEntry 5 else []
  let answerValue (value : Json) (next : List Entry := entries) :=
    answer [] (returnValue value) next
  let five := toJson (5 : Nat)
  if consultMissing op present then
    let descriptor := toJson "descriptor"
    let called := [descriptor, toJson "missing-call"]
    return match hook with
    | "bound" => answer called (returnValue (toJson (42 : Nat))) entries
    | "raises" => answer called (methodError "RuntimeError" true) entries
    | "inserts" => answer called (returnValue (toJson (42 : Nat))) (oneEntry 81)
    | "noncallable" => answer [descriptor] (methodError "TypeError") entries
    | "descriptor-attribute-error" => answer [descriptor] (methodError "AttributeError" true) entries
    | "descriptor-runtime-error" => answer [descriptor] (methodError "RuntimeError" true) entries
    | _ => answer [] (methodError "KeyError") entries
  return match op with
  | .subscript => answerValue five
  | .get => answerValue (if present then five else toJson "fallback")
  | .pop => if present then answerValue five [] else answer [] (methodError "KeyError") []
  | .popDefault => answerValue (if present then five else toJson "fallback") []
  | .setDefault => if present then answerValue five else answerValue (toJson (9 : Nat)) (oneEntry 9)
  | .contains => answerValue (toJson present)

def missingOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM probeMissing

private inductive KeyMutation where
  | none | clear | changeValue | replaceKey | deleteKey | deleteOther

private def decodeMutation (mutation : String) : Except String KeyMutation :=
  match mutation with
  | "none" => .ok .none
  | "clear" => .ok .clear
  | "keep-key-change-value" => .ok .changeValue
  | "replace-key" => .ok .replaceKey
  | "delete-key" => .ok .deleteKey
  | "delete-other" => .ok .deleteOther
  | _ => .error "unknown dictionary comparison mutation"

private def keepComparison : KeyMutation → Bool
  | .none | .changeValue | .deleteOther => true
  | .clear | .replaceKey | .deleteKey => false

private def resolveMatch (mutation : KeyMutation) (equal : Bool) : Option String :=
  if keepComparison mutation then
    if equal then some "resident" else none
  else
    match mutation with
    | .replaceKey => some "replacement"
    | _ => none

private theorem invalidated_comparison_discards_result
    (mutation : KeyMutation) (guard : keepComparison mutation = false) :
    resolveMatch mutation true = resolveMatch mutation false := by
  simp [resolveMatch, guard]

private def reentrantProbe (row : Json) : Except String Json := do
  let op ← row.getObjValAs? String "operation"
  let mutation ← decodeMutation (← row.getObjValAs? String "mutation")
  let outcome ← row.getObjValAs? String "outcome"
  if !["getitem", "get", "contains", "setdefault", "assign", "pop"].contains op then
    throw "unknown dictionary reentrant operation"
  if !["false", "true", "raises"].contains outcome then
    throw "unknown dictionary reentrant outcome"
  let hash (name : String) := toJson ["hash", name]
  let equality (left : String) := toJson ["eq", left, "query"]
  let ordinary : Entry := ⟨"ordinary", 22⟩
  let original : Entry := ⟨"resident", 11⟩
  let (callback, entries) :=
    match mutation with
    | .none => ([], [original, ordinary])
    | .clear => ([], [])
    | .changeValue => ([hash "resident"], [overwrite "resident" 33 original, ordinary])
    | .replaceKey => ([hash "replacement"], [⟨"replacement", 44⟩])
    | .deleteKey => ([hash "resident"], [ordinary])
    | .deleteOther => ([], [original])
  let trace := [hash "query", equality "resident"] ++ callback
  -- The mutation is already visible when the callback raises, but no outer
  -- write or comparison retry can occur after the exception.
  if outcome == "raises" then
    return answer trace (methodError "RuntimeError" true) entries
  let trace := trace ++ (match mutation with
    | .replaceKey => [equality "replacement"]
    | _ => [])
  let found := (resolveMatch mutation (outcome == "true")).bind fun name =>
    entries.find? fun entry => entry.key == name
  let fallback := toJson "fallback"
  let value := found.map (fun entry => toJson entry.value)
  let appended := entries ++ [⟨"query", 66⟩]
  let missingKey := methodError "KeyError"
  let (result, next) := match op with
    | "getitem" => ((value.map returnValue).getD missingKey, entries)
    | "get" => (returnValue (value.getD fallback), entries)
    | "contains" => (returnValue (toJson found.isSome), entries)
    | "setdefault" => (returnValue (value.getD (toJson (66 : Nat))),
        if found.isSome then entries else appended)
    | "assign" => (returnValue .null, match found with
        | some entry => entries.map (overwrite entry.key 66)
        | none => appended)
    | _ => ((value.map returnValue).getD missingKey, match found with
        | some entry => entries.filter (fun e => e.key != entry.key)
        | none => entries)
  return answer trace result next

def reentrantOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM reentrantProbe

private inductive IterState where
  | live (cursor : Nat) (remaining : Nat) (used : Nat)
  | sizeFault
  | retired

private def iterationFault (message : String) : Json :=
  .arr #[toJson "error", toJson message]

private def yieldEntry (view : String) (entry : Entry) : Json :=
  let payload := if view == "values" then toJson entry.value
    else if view == "items" then .arr #[toJson entry.key, toJson entry.value]
    else toJson entry.key
  .arr #[toJson "value", payload]

private def stopIteration : Json := .arr #[toJson "stop"]

private def gatherRow (slots : List (Option Entry)) (reverse : Bool) (cursor : Nat) :
    Option (Nat × Entry) :=
  let available := slots.zipIdx.filter fun (_, i) => if reverse then i < cursor else i ≥ cursor
  let ordered := if reverse then available.reverse else available
  ordered.findSome? fun (entry, i) => entry.map fun value => (i, value)

-- Both mutable hash iterators attach for a size fault and detach on stop.
private def guardHashSize (state : IterState) (used : Nat) : Option IterState :=
  match state with
  | .live _ _ expected => if expected == used then none else some .sizeFault
  | .sizeFault => some .sizeFault
  | .retired => some .retired

private def iterStep (view : String) (reverse : Bool) (modern : Bool)
    (slots : List (Option Entry)) (state : IterState) : Json × IterState :=
  let badSize := iterationFault "dictionary changed size during iteration"
  match guardHashSize state (slots.filterMap id).length, state with
  | some .sizeFault, _ => (badSize, .sizeFault)
  | none, .live cursor remaining used =>
    if reverse && modern && cursor > slots.length then (stopIteration, .retired)
    else match gatherRow slots reverse cursor with
      | none => (stopIteration, .retired)
      | some (index, entry) =>
        if (!reverse || modern) && remaining == 0 then
          (iterationFault "dictionary keys changed during iteration", .retired)
        else (yieldEntry view entry, .live (if reverse then index else index+1) (remaining-1) used)
  | _, _ => (stopIteration, .retired)

private theorem retired_stays_retired
    (view : String) (reverse modern : Bool) (slots : List (Option Entry)) :
    iterStep view reverse modern slots .retired = (stopIteration, .retired) := rfl

private theorem size_fault_survives_mutation
    (view : String) (reverse modern : Bool) (slots : List (Option Entry)) :
    (iterStep view reverse modern slots .sizeFault).2 = .sizeFault := rfl

private def pullIter (step : IterState → Json × IterState) :
    Nat → IterState → List Json × IterState
  | 0, state => ([], state)
  | count+1, state =>
    let (value, after) := step state
    let (values, terminal) := pullIter step count after
    (value :: values, terminal)

private def iterProbe (row : Json) : Except String Json := do
  let direction ← row.getObjValAs? String "direction"
  let view ← row.getObjValAs? String "view"
  let beforeCount ← row.getObjValAs? Nat "prefix"
  let action ← row.getObjValAs? String "action"
  let minor ← row.getObjValAs? Nat "minor"
  let layout ← row.getObjValAs? String "layout"
  if !["forward", "reverse"].contains direction || !["direct", "keys", "values", "items"].contains view
      || ![0, 1, 3, 4].contains beforeCount || minor < 12 || minor > 15 then
    throw "unsupported dictionary iterator scenario"
  let a : Entry := ⟨"a", 11⟩
  let b : Entry := ⟨"b", 22⟩
  let c : Entry := ⟨"c", 33⟩
  let z : Entry := ⟨"z", 77⟩
  let original : List (Option Entry) := [some a, some b, some c]
  let regular := layout == "regular"
  let reverse := direction == "reverse"
  let slots := if regular then original else [none, none, some a, some b]
  if !regular && (!reverse || beforeCount != 1 || action != "repack") then
    throw "unsupported dictionary repack setup"
  let after ← if regular then match action with
    | "none" => pure original
    | "overwrite" => pure [some a, some (overwrite "b" 99 b), some c]
    | "insert" => pure (original ++ [some z])
    | "delete" => pure [some a, none, some c]
    | "replace-first" => pure [none, some b, some c, some z]
    | "replace-middle" => pure [some a, none, some c, some z]
    | "replace-last" => pure [some a, some b, none, some z]
    | "clear" => pure []
    | _ => throw "unknown dictionary iterator mutation"
  else match layout with
    | "repacked-extra" => pure [some a, none, some b]
    | "repacked-short" => pure [some a, some b]
    | _ => throw "unknown dictionary iterator layout"
  let observed := (slots.filterMap id).length
  let init : IterState := .live (if reverse then slots.length else 0) observed observed
  let (before, state) := pullIter (iterStep view reverse (minor ≥ 13) slots) beforeCount init
  let (rest, _) := pullIter (iterStep view reverse (minor ≥ 13) after) 6 state
  return .arr #[toJson before, toJson rest, toJson
    ((after.filterMap id).map fun entry => Json.arr #[toJson entry.key, toJson entry.value])]

def iteratorOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM iterProbe

private def setHint (state : IterState) (used : Nat) : Nat :=
  match guardHashSize state used, state with
  | none, .live _ remaining _ => remaining
  | _, _ => 0

private def setStep (state : IterState) (used : Nat) : Json × IterState :=
  match guardHashSize state used, state with
  | some .sizeFault, _ =>
    (iterationFault "Set changed size during iteration", .sizeFault)
  | none, .live cursor (remaining+1) expected =>
    (.arr #[toJson "value", toJson (1 : Nat)], .live (cursor+1) remaining expected)
  | _, _ => (stopIteration, .retired)

private theorem faulted_set_hint_is_zero (used : Nat) :
    setHint .sizeFault used = 0 := rfl

private def setIterProbe (row : Json) : Except String Json := do
  let initial ← row.getObjValAs? Nat "initial"
  let minor ← row.getObjValAs? Nat "minor"
  let actions ← row.getObjValAs? (List String) "actions"
  if initial > 1 || minor < 12 || minor > 15 || actions.length > 16 ||
      !actions.all (fun a => ["clear", "restore", "grow", "hint", "next", "fresh"].contains a) then
    throw "unsupported set iterator scenario"
  let (_, _, out) ← actions.foldlM (fun (used, iter, out) action => do
    match action with
    | "clear" => pure (0, iter, out)
    | "restore" => pure (initial, iter, out)
    | "grow" => pure (initial+1, iter, out)
    | "fresh" => pure (used, .live 0 used used, out)
    | "hint" => pure (used, iter, out ++ [.arr #[toJson "hint", toJson (setHint iter used)]])
    | _ =>
      if used > initial && (guardHashSize iter used).isNone then
        throw "cannot observe order of grown set"
      let (event, next) := setStep iter used
      pure (used, next, out ++ [event])) (initial, .live 0 initial initial, [])
  return toJson out

def setIteratorOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM setIterProbe

private inductive ViewKind where
  | keys | items

/-- A retained view selects a projection, not a snapshot. Each consumption
    reads the owner's current entries; active cursors are modeled separately. -/
private def refresh (view : ViewKind) (owner : List Entry) : Json :=
  match view with
  | .keys => toJson (owner.map Entry.key)
  | .items => toJson (owner.map (fun e => Json.arr #[toJson e.key, toJson e.value]))

private theorem fresh_keys_keep_order_on_replacement
    (key : String) (value : Nat) (owner : List Entry) :
    refresh .keys (owner.map (overwrite key value)) = refresh .keys owner := by
  simp only [refresh]
  rw [overwrite_preserves_order]

private def viewStep (state : List Entry × List Json) (action : Json) :
    Except String (List Entry × List Json) := do
  let (owner, events) := state
  let op ← action.getObjValAs? String "op"
  if op == "keys" then return (owner, events ++ [refresh .keys owner])
  if op == "items" then return (owner, events ++ [refresh .items owner])
  unless ["put", "pop"].contains op do throw "unknown dictionary view operation"
  let key ← action.getObjValAs? String "key"
  unless ["a", "b", "c"].contains key do throw "unmodeled exact string key"
  if op == "pop" then return (owner.filter (fun e => e.key != key), events)
  let value ← action.getObjValAs? Nat "value"
  let next := if owner.any (fun entry => entry.key == key)
    then owner.map (overwrite key value) else owner ++ [⟨key, value⟩]
  return (next, events)

private def viewRefresh (actions : Json) : Except String Json := do
  let steps ← fromJson? (α := List Json) actions
  if steps.length > 16 then throw "unmodeled trace length"
  let (_, observed) ← steps.foldlM viewStep ([⟨"a", 1⟩, ⟨"b", 2⟩], [])
  return toJson observed

def viewRefreshOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM viewRefresh

namespace ItemMembership

private inductive Shape where
  | pair | tupleSubclassPair | malformed
  deriving DecidableEq

private inductive Relation where
  | missing | identical | distinct
  deriving DecidableEq

private inductive Comparison where
  | truth (holds : Bool) | raised

private inductive Event where
  | compareStored | observeClear | coerceTruth | releaseStored
  deriving DecidableEq, Repr

private def admitted : Shape → Bool
  | .malformed => false
  | _ => true

/-- Bounded present-value membership observation: the stored value's
    equality callback drops the dictionary's owning reference. The lookup
    result remains held through coercion of a normal comparison result. We
    omit release on the raising trace because its traceback can retain it. -/
private def observe (shape : Shape) (relation : Relation) (comparison : Comparison) :
    Option Bool × List Event :=
  if !admitted shape then (some false, []) else
    match relation with
    | .missing => (some false, [])
    | .identical => (some true, [])
    | .distinct =>
      match comparison with
      | .truth holds => (some holds, [.compareStored, .observeClear, .coerceTruth, .releaseStored])
      | .raised => (none, [.compareStored, .observeClear])

private theorem malformed_never_compares (relation : Relation) (comparison : Comparison) :
    observe .malformed relation comparison = (some false, []) := rfl

private theorem miss_never_compares (comparison : Comparison) :
    observe .pair .missing comparison = (some false, []) := rfl

private theorem identical_value_never_compares (comparison : Comparison) :
    observe .tupleSubclassPair .identical comparison = (some true, []) := rfl

private theorem same_physical_shape (relation : Relation) (comparison : Comparison) :
    observe .tupleSubclassPair relation comparison = observe .pair relation comparison := rfl

private theorem normal_comparison_releases_after_coercion (holds : Bool) :
    observe .pair .distinct (.truth holds) =
      (some holds, [.compareStored, .observeClear, .coerceTruth, .releaseStored]) := rfl

private def eventName : Event → String
  | .compareStored => "compare"
  | .observeClear => "after-clear"
  | .coerceTruth => "truth"
  | .releaseStored => "release"

private def probe (row : Json) : Except String Json := do
  let shape ← match ← row.getObjValAs? String "shape" with
    | "pair" => .ok Shape.pair
    | "tuple-subclass" => .ok Shape.tupleSubclassPair
    | "list" | "singleton" => .ok Shape.malformed
    | _ => .error "unknown item membership query shape"
  let relation ← match ← row.getObjValAs? String "relation" with
    | "missing" => .ok Relation.missing
    | "identical" => .ok Relation.identical
    | "distinct" => .ok Relation.distinct
    | _ => .error "unknown item membership value relation"
  let comparison ← match ← row.getObjValAs? String "outcome" with
    | "true" => .ok (Comparison.truth true)
    | "false" => .ok (Comparison.truth false)
    | "raise" => .ok Comparison.raised
    | _ => .error "unknown item membership comparison outcome"
  let (answer, events) := observe shape relation comparison
  let outcome := match answer with
    | .some holds => Json.arr #[toJson "returned", toJson holds]
    | .none => Json.arr #[toJson "raised", toJson true]
  let encode (e : Event) :=
    Json.arr #[toJson (eventName e), toJson (if e = .compareStored then [(1 : Nat)] else [])]
  return Json.arr #[outcome, toJson (events.map encode)]

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM probe

end ItemMembership

namespace PopItem

/-- Newest-first physical slots. Empty trailing slots cannot be selected. -/
private def removeNewest : List (Option Entry) → Option Entry × List (Option Entry)
  | [] => (none, [])
  | none :: entries => removeNewest entries
  | some head :: entries => (some head, entries)

private theorem removes_exactly_one_live_entry (slots : List (Option Entry)) :
    (removeNewest slots).1.toList ++ (removeNewest slots).2.filterMap id =
      slots.filterMap id := by
  induction slots with
  | nil => rfl
  | cons head tail ih =>
    cases head with
    | none => simpa [removeNewest, List.filterMap_cons] using ih
    | some e => simp [removeNewest]

private theorem newest_live (e : Entry) (suffix older : List (Option Entry))
    (holes : suffix.filterMap id = []) :
    removeNewest (suffix ++ some e :: older) = (some e, older) := by
  induction suffix with
  | nil => rfl
  | cons head rest ih =>
    cases head with
    | none =>
      have h : rest.filterMap id = [] := by simpa [List.filterMap_cons] using holes
      simpa [removeNewest] using ih h
    | some e' => simp [List.filterMap_cons] at holes

private def parseSlot (i : Nat) (slot : Json) : Except String (Option Entry) := do
  if slot == .null then return none
  return some ⟨toString i, ← fromJson? slot⟩

private def probe (row : Json) : Except String Json := do
  let input ← row.getObjValAs? (List Json) "slots"
  let slotPairs ← input.zipIdx.mapM (fun (slot,i) => parseSlot i slot)
  let reverseSlots := slotPairs.reverse
  let (removed, kept) := removeNewest reverseSlots
  let result := match removed with
    | none => .arr #[toJson "raise", toJson "KeyError"]
    | some e => returnValue (.arr #[toJson e.key, toJson e.value])
  return answer [] result (kept.filterMap id).reverse

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end PopItem

namespace SetDefault

private inductive Action where
  | idle | clear | change | publishQuery | grow | fail
  deriving DecidableEq

private def noise : List Entry := (List.range 6).map (fun n => ⟨toString n, 3⟩)

private def callback (act : Action) (state : List Entry) : List Entry × List String × Bool :=
  match act with
  | .idle => (state, [], false)
  | .clear => ([], [], false)
  | .change => (state.map (overwrite "stored" 1), ["hash:stored"], false)
  | .publishQuery => ([⟨"probe", 1⟩], ["hash:probe"], false)
  | .grow => (if state.length = 1 then state ++ noise else state, [], false)
  | .fail => (state ++ [⟨"side", 3⟩], [], true)

private def settle (live : List Entry) (hit : Option Entry) (fallback : Nat) (failed : Bool) :
    List Entry × Option Nat :=
  if failed then (live, none)
  else match hit with
  | some e => (live, some e.value)
  | none => (live ++ [⟨"probe", fallback⟩], some fallback)

private theorem preserves_callback_effects_on_error (live : List Entry) (hit : Option Entry)
    (fallback : Nat) : settle live hit fallback true = (live, none) := rfl

private theorem returns_live_value_without_overwrite (live : List Entry) (entry : Entry)
    (fallback : Nat) : settle live (some entry) fallback false = (live, some entry.value) := rfl

private theorem appends_once_after_live_miss (live : List Entry) (fallback : Nat) :
    settle live none fallback false = (live ++ [⟨"probe", fallback⟩], some fallback) := rfl

private def observe (hashAction eqAction : Action) (omitted : Bool) :
    (List Entry × Option Nat) × List String :=
  let (afterHash, hashEffects, hashFailed) := callback hashAction [⟨"stored", 0⟩]
  let before := "hash:probe" :: hashEffects
  let fallback := if omitted then 4 else 2
  if hashFailed then (settle afterHash none fallback true, before)
  else if afterHash.any (·.key == "stored") then
    let (afterEq, eqEffects, eqFailed) := callback eqAction afterHash
    let hit := afterEq.find? (fun e => e.key == "stored" || e.key == "probe")
    let retry := if eqAction = .grow && afterHash.length = 1 then ["eq:stored:probe"] else []
    (settle afterEq hit fallback eqFailed, before ++ ["eq:stored:probe"] ++ eqEffects ++ retry)
  else
    (settle afterHash (afterHash.find? (·.key == "probe")) fallback false, before)

private def readAction : String → Except String Action
  | "none" => .ok .idle
  | "clear" => .ok .clear
  | "change" => .ok .change
  | "add-query" => .ok .publishQuery
  | "add-noise" => .ok .grow
  | "raise" => .ok .fail
  | _ => .error "unknown bounded setdefault callback"

private def name (v : Nat) : String :=
  ["original", "changed", "default", "noise", "none"][v]?.getD "invalid"

private def probe (row : Json) : Except String Json := do
  let items ← row.getArr?
  unless items.size = 4 do throw "expected two callbacks and two flags"
  let h : String ← fromJson? items[0]!
  let e : String ← fromJson? items[1]!
  let subclass : Bool ← fromJson? items[2]!
  let omitted : Bool ← fromJson? items[3]!
  let ((live, outcome), events) := observe (← readAction h) (← readAction e) omitted
  let rows := live.map (fun e => Json.arr #[toJson e.key, toJson (name e.value)])
  let label := outcome.map name |>.getD "same-error"
  return Json.arr #[toJson h, toJson e, toJson subclass, toJson omitted,
    toJson events, toJson label, toJson rows]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end SetDefault

end MoltPython.Spec.DictKeyIdentity
