import Lean.Data.Json
import MoltPython.Spec.CellStore

namespace MoltPython.Spec
open Lean

-- Store absence is distinct from both Python None and the finalizer probe.
private inductive CellValue where
  | noneValue
  | integer (value : Int)
  | finalizer (replacement : Int)
private abbrev Names := List (String × Nat)

private def lookup (names : Names) (name : String) : Except String Nat :=
  match names.findSome? (fun (key, loc) => if key == name then some loc else none) with
  | some loc => .ok loc
  | none => .error "unknown cell binding"

private def decodeContents (action : Json) : Except String (Option CellValue) := do
  match ← action.getObjValAs? String "contents" with
  | "empty" => pure none
  | "none" => pure (some .noneValue)
  | "int" => pure (some (.integer (← action.getObjValAs? Int "value")))
  | "finalizer" => pure (some (.finalizer (← action.getObjValAs? Int "value")))
  | _ => throw "unmodeled cell contents"

private def encodeRead : Except EmptyCellError CellValue → Json
  | .ok val => Json.mkObj [("return", match val with
    | .noneValue => Json.null
    | .integer value => toJson value
    | .finalizer _ => toJson "finalizer")]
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
        let some (updated, released) := heap.publishThenRelease loc current
          (fun old published => match old with
            | some (.finalizer replacement) =>
                let seen := (published.read loc).getD none
                let reentered := (published.publish loc (some (.integer replacement))).getD published
                (reentered, some (encodeRead (readCell .descriptor seen)))
            | _ => (published, none)) | throw "write to missing cell"
        heap := updated
        if let some observed := released then
          observations := observations.push (Json.mkObj [("release_observed", observed)])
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
