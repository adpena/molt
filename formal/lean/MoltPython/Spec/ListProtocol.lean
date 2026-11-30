import Lean.Data.Json
import MoltPython.Spec.ListStore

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

end MoltPython.Spec
