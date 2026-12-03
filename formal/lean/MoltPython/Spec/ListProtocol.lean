import Lean.Data.Json
import MoltPython.Spec.ListStore
import MoltPython.Spec.SliceGeometry

namespace MoltPython.Spec
open Lean

private abbrev Names := List (String × Nat)

private def lookup (names : Names) (name : String) : Except String Nat :=
  match names.findSome? (fun (key, loc) => if key == name then some loc else none) with
  | some loc => .ok loc
  | none => .error "unknown list binding"

private def decodeItem (names : Names) (j : Json) : Except String ListItem := do
  match ← j.getObjValAs? String "kind" with
  | "int" => return .int (← j.getObjValAs? Int "value")
  | "ref" => return .ref (← j.getObjValAs? String "name" >>= lookup names)
  | _ => throw "unmodeled mutable list item"

private def encodeItem : ListItem → Json
  | .int value => Json.mkObj [("int", toJson value)]
  | .ref location => Json.mkObj [("ref", toJson location)]

/-- Replay a restricted sequence of exact-list and binding operations.
The environment stores locations, not container snapshots. -/
def listStoreOutputs (inputs : List (List Json)) : Except String (List Json) :=
  inputs.mapM fun actions => do
    let mut heap : ListStore := []
    let mut names : Names := []
    let mut observed : Array Json := #[]
    for action in actions do
      let kind ← action.getObjValAs? String "event"
      let name ← action.getObjValAs? String "name"
      match kind with
      | "alloc" =>
        let raw ← action.getObjValAs? (List Json) "items"
        let items ← raw.mapM (decodeItem names)
        let (loc, updated) := heap.alloc items
        names := (name, loc) :: names
        heap := updated
      | "alias" =>
        let source ← action.getObjValAs? String "source" >>= lookup names
        names := (name, source) :: names
      | "copy" =>
        let source ← action.getObjValAs? String "source" >>= lookup names
        let some (loc, updated) := heap.copy source | throw "copy from missing list"
        names := (name, loc) :: names
        heap := updated
      | "append" =>
        let loc ← lookup names name
        let item ← action.getObjVal? "item" >>= decodeItem names
        let some updated := heap.append loc item | throw "append to missing list"
        heap := updated
      | "read" =>
        let loc ← lookup names name
        let some items := heap.read loc | throw "read from missing list"
        observed := observed.push (toJson (items.map encodeItem))
      | "same" =>
        let left ← lookup names name
        let right ← action.getObjValAs? String "other" >>= lookup names
        observed := observed.push (toJson (left == right))
      | _ => throw "unmodeled mutable list action"
    return toJson observed

private def clearSortView (visible : List String) (modified : Bool) : List String × Bool :=
  ([], modified || !visible.isEmpty)

private theorem clearing_detached_empty_list_has_no_mutation :
    clearSortView [] false = ([], false) := rfl

private def keyReleaseOrder (entries : List (String × Nat)) (rev : Bool) :
    List (String × Nat) :=
  (if rev then entries.reverse else entries).mergeSort
    (fun a b => decide (a.2 ≤ b.2))

private def sortCustodyProbe (row : Json) : Except String Json := do
  let reverse ← row.getObjValAs? Bool "reverse"
  let mode ← row.getObjValAs? String "mode"
  let scores ← row.getObjValAs? (List Nat) "scores"
  if scores.length != 4 || !["plain","append-pop","mutate-fail","drop-mutation",
       "empty-clear"].contains mode then throw "unknown sort custody scenario"
  let entries := ["A", "B", "C", "D"].zip scores
  let makeEvent (kind label : String) (visible : List String) :=
    Json.arr #[toJson kind, toJson label, toJson visible]
  let cap := if mode == "mutate-fail" then entries.take 2 else entries
  let mut events := cap.map fun (label, _) => makeEvent "key" label []
  if mode == "mutate-fail" then
    events := events ++ [makeEvent "drop" "A" []]
    return .arr #[toJson events, toJson "same", toJson (entries.map Prod.fst)]
  let mut visible : List String := []
  let mut modified := mode == "append-pop"
  if mode == "empty-clear" then
    let (after, changed) := clearSortView visible modified
    visible := after
    modified := changed
  let internal := keyReleaseOrder entries reverse
  for (label, _) in internal do
    events := events ++ [makeEvent "drop" label visible]
    if mode == "drop-mutation" && label == "A" then
      visible := visible ++ ["temporary"]
      modified := true
  let final := if reverse then internal.reverse else internal
  return .arr #[toJson events, toJson (if modified then "mutated" else "ok"),
    toJson (final.map Prod.fst)]

def sortCustodyOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM sortCustodyProbe

end MoltPython.Spec

namespace MoltPython.Spec
open Lean

private def sliceHeapProbe (row : Json) : Except String Json := do
  let index ← row.getObjValAs? Nat "slice"
  let mode ← row.getObjValAs? String "mode"
  let reenter ← row.getObjValAs? Bool "reenter"
  let geometry : SliceGeometry.Slice ← match index with
    | 0 => pure ⟨some 1, some 2, 1⟩
    | 1 => pure ⟨some 1, some 4, 2⟩
    | 2 => pure ⟨some 3, some 0, -2⟩
    | 3 => pure ⟨none, none, 1⟩
    | _ => throw "unknown slice heap fixture"
  let positions := SliceGeometry.positions 5 geometry
  let some victim := positions.getLast? | throw "empty slice heap fixture"
  let original := ["a", "b", "c", "d", "e"].set victim "victim"
  if mode == "mismatch" then
    if geometry.step == 1 then throw "mismatch requires an extended slice"
    return .arr #[toJson true, toJson true, toJson true, .arr #[], toJson original, .arr #[]]
  unless ["copy", "excluded", "replace", "delete"].contains mode do
    throw "unknown list slice heap mode"
  let copyPositions := if mode == "excluded" then [if victim == 0 then 4 else 0] else positions
  let held := ListSliceOwnership.copyOwns copyPositions victim (mode == "copy" || mode == "excluded")
  let published := original.zipIdx.filterMap fun (item, i) =>
    if positions.contains i then
      if mode == "replace" then some "replacement" else none
    else some item
  let (observed, final) := ListSliceOwnership.releaseLastOwner published reenter
  let events : Json := .arr #[.arr #[toJson "finalizer", toJson observed], .arr #[toJson "weakref"]]
  return .arr #[toJson true, toJson held, toJson held, if held then .arr #[] else events,
    toJson final, events]

def sliceHeapOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM sliceHeapProbe

private def clearSlot (slot : Bool) : Json :=
  if slot then toJson "live" else .null

private def clearCheckpoint (when : String) (events : List Json)
    (visible : List String) (slot : Bool) : Json :=
  .arr #[toJson when, toJson events, toJson visible, clearSlot slot]

private def publishClearedReceiver (occupied : Bool) : Except String (List String) := do
  let (loc, heap) := ListStore.alloc [] (if occupied then [.ref 1] else [])
  let some cleared := heap.clear loc | throw "missing receiver"
  let some elements := cleared.read loc | throw "missing destination"
  return elements.map fun _ => "prior"

private def clearPublicationProbe (row : Json) : Except String Json := do
  let slot ← row.getObjValAs? Bool "subclass"
  let held ← row.getObjValAs? Bool "held"
  let append ← row.getObjValAs? Bool "append"
  let occupied ← row.getObjValAs? Bool "occupied"
  if held && !occupied then throw "no victim to hold"
  let visible ← publishClearedReceiver occupied
  let (observed, final) := ListSliceOwnership.releaseLastOwner visible append
  let callback := Json.arr #[toJson observed.length, clearSlot slot]
  let atClear := if occupied && !held then [callback] else []
  let atRelease := if occupied then [callback] else []
  return toJson [
    clearCheckpoint "clear" atClear (if occupied && !held then final else visible) slot,
    clearCheckpoint "release" atRelease (if occupied then final else visible) slot,
  ]

def listClearPublicationOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM clearPublicationProbe

end MoltPython.Spec

namespace MoltPython.Spec
open Lean

private def extendEvent (name : String) (visible : List Nat) : Json :=
  Json.arr #[toJson name, toJson visible]

private def extendFinish (events : Array Json) (outcome : String)
    (visible : List Nat) : Json :=
  Json.arr #[.arr events, toJson outcome, toJson visible]

private def extendPulls (actions : List String) (index : Nat) (visible : List Nat)
    (events : Array Json) : Json :=
  let events := events.push (extendEvent "next" visible)
  match actions with
  | [] | "stop" :: _ => extendFinish events "none" visible
  | "error" :: _ => extendFinish events "same-error" visible
  | "clear" :: rest => extendPulls rest (index+1) [index] events
  | _ :: rest => extendPulls rest (index+1) (visible ++ [index]) events

private theorem extend_does_not_read_after_stop (tail : List String) (index : Nat)
    (visible : List Nat) (events : Array Json) :
    extendPulls ("stop" :: tail) index visible events =
      extendPulls [] index visible events := rfl

private theorem extend_keeps_committed_prefix_on_error (index : Nat)
    (visible : List Nat) (events : Array Json) :
    extendPulls ["error"] index visible events =
      extendFinish (events.push (extendEvent "next" visible)) "same-error" visible := rfl

private def validExtendPlan (entry hint : String) (pulls : List String) : Bool :=
  ["plain", "error"].contains entry &&
    ["plain", "clear", "error", "type-error"].contains hint &&
    pulls.all (fun action => ["yield", "clear", "stop", "error"].contains action)

private def extendProtocol (entry hint : String) (pulls : List String)
    (visible : List Nat) (prior : Array Json) : Json :=
  let events := prior.push (extendEvent "iter" visible)
  if entry == "error" then extendFinish events "same-error" visible
  else
    let events := events.push (extendEvent "hint" visible)
    if hint == "error" then extendFinish events "same-error" visible
    else extendPulls pulls 0 (if hint == "clear" then [] else visible) events

/-- Generic list.extend observes the source hint after acquiring the iterator
and publishes each append before the next pull. Allocation is not modeled. -/
def listExtendOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => do
    let entry ← row.getObjValAs? String "entry"
    let hint ← row.getObjValAs? String "hint"
    let pulls ← row.getObjValAs? (List String) "pulls"
    unless validExtendPlan entry hint pulls do throw "unmodeled list extension protocol"
    return extendProtocol entry hint pulls [90] #[]

private def finishReinitialization (argument entry hint : String) (pulls : List String)
    (visible : List Nat) (events : Array Json) : Json :=
  match argument with
  | "omitted" => extendFinish events "none" visible
  | "none" => extendFinish events "type-error" visible
  | "self" => extendFinish events "none" (visible ++ visible)
  | _ => extendProtocol entry hint pulls visible events

private theorem reinitializing_from_self_uses_published_storage (entry hint : String)
    (pulls : List String) (visible : List Nat) (events : Array Json) :
    finishReinitialization "self" entry hint pulls visible events =
      extendFinish events "none" (visible ++ visible) := rfl

/-- Bound list.__init__ empties the receiver before retiring the old item and
only then consumes the argument. Rejected arity never enters that operation. -/
def listReinitializeOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => do
    let argument ← row.getObjValAs? String "argument"
    let retire ← row.getObjValAs? String "retire"
    let entry ← row.getObjValAs? String "entry"
    let hint ← row.getObjValAs? String "hint"
    let pulls ← row.getObjValAs? (List String) "pulls"
    unless ["bad-arity", "omitted", "none", "self", "generic"].contains argument &&
        ["empty", "watch", "append"].contains retire && validExtendPlan entry hint pulls &&
        (argument == "generic" || (entry == "plain" && hint == "plain" && pulls.isEmpty)) do
      throw "unmodeled list reinitialization protocol"
    let occupied := retire != "empty"
    if argument == "bad-arity" then
      return extendFinish #[] "type-error" (if occupied then [90] else [])
    let published ← publishClearedReceiver occupied
    let (observed, final) := ListSliceOwnership.releaseLastOwner published (retire == "append")
    let labels := fun labels : List String => labels.map fun s => if s == "callback" then 91 else 90
    let events := if occupied then #[extendEvent "drop" (labels observed)] else #[]
    return finishReinitialization argument entry hint pulls (labels final) events

end MoltPython.Spec
