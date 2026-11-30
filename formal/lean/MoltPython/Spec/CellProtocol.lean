import Lean.Data.Json
import MoltPython.Spec.CellStore

namespace MoltPython.Spec
open Lean

-- Inner none is the admitted Python None value; outer none is an empty slot.
private abbrev CellValue := Option Int
private abbrev Names := List (String × Nat)

private def lookup (names : Names) (name : String) : Except String Nat :=
  match names.findSome? (fun (key, loc) => if key == name then some loc else none) with
  | some loc => .ok loc
  | none => .error "unknown cell binding"

private def decodeContents (action : Json) : Except String (Option CellValue) := do
  match ← action.getObjValAs? String "contents" with
  | "empty" => pure none
  | "none" => pure (some none)
  | "int" => pure (some (some (← action.getObjValAs? Int "value")))
  | _ => throw "unmodeled cell contents"

private def encodeRead : Except EmptyCellError CellValue → Json
  | .ok val => Json.mkObj [("return", toJson val)]
  | .error reason =>
    Json.mkObj [("raise", toJson (match reason with
      | .valueError => "ValueError"
      | .nameError => "NameError"
      | .unboundLocalError => "UnboundLocalError" : String))]

def cellStoreOutputs (inputs : List (List Json)) : Except String (List Json) :=
  inputs.mapM fun actions => do
    let mut heap : CellStore CellValue := []
    let mut names : Names := []
    let mut observations : Array Json := #[]
    for action in actions do
      let kind ← action.getObjValAs? String "event"
      let name ← action.getObjValAs? String "name"
      match kind with
      | "alloc" =>
        let contents ← decodeContents action
        let (loc, updated) := heap.alloc contents
        names := (name, loc) :: names
        heap := updated
      | "bind" =>
        let loc ← action.getObjValAs? String "source" >>= lookup names
        names := (name, loc) :: names
      | "write" =>
        let loc ← lookup names name
        let current ← decodeContents action
        let some updated := heap.publish loc current | throw "write to missing cell"
        heap := updated
      | "read" =>
        let loc ← lookup names name
        let some current := heap.read loc | throw "read missing cell"
        let mode ← match ← action.getObjValAs? String "mode" with
          | "descriptor" => pure CellReadMode.descriptor
          | "free" => pure CellReadMode.free
          | "owner" => pure CellReadMode.owner
          | _ => throw "unmodeled cell access mode"
        observations := observations.push (encodeRead (readCell mode current))
      | "same" =>
        let left ← lookup names name
        let right ← action.getObjValAs? String "other" >>= lookup names
        observations := observations.push (toJson (left == right))
      | _ => throw "unmodeled cell action"
    return toJson observations

end MoltPython.Spec
