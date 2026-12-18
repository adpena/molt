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

/-- The pattern has succeeded. The first OR arm chooses publication order;
    the successful arm supplies the values by binding identity. -/
private def capturePlan (firstZ rightArm : Bool) : List (Nat × String) :=
  if firstZ then
    [(0, if rightArm then "2" else "1"), (1, if rightArm then "1" else "2")]
  else [(1, if rightArm then "2" else "1"), (0, if rightArm then "1" else "2")]

private theorem capture_order_does_not_depend_on_successful_arm
    (firstZ rightArm : Bool) :
    (capturePlan firstZ rightArm).map Prod.fst = if firstZ then [0, 1] else [1, 0] := by
  cases firstZ <;> rfl

private def captureSnapshot (label : String) (state : CellStore String) : List String :=
  [label, (state.read 0).join.getD "empty", (state.read 1).join.getD "empty"]

private def releaseCaptured (writeOwn : Bool) (slot : Nat)
    (old : Option String) (store : CellStore String) :
    CellStore String × Option (List String) :=
  match old with
  | some v =>
    if v.startsWith "old:" then
      let event := captureSnapshot ("drop:" ++ (v.drop 4).toString) store
      let state := if writeOwn then (store.publish slot (some (if slot == 0 then "71" else "72"))).getD store
        else store
      (state, some event)
    else (store, none)
  | none => (store, none)

private def publishCapture (setOwn : String)
    (state : CellStore String × List (List String)) (binding : Nat × String) :
    Option (CellStore String × List (List String)) := do
  let (store, events) := state
  let (slot, value) := binding
  let rewrite := setOwn == "both" || (setOwn == "z" && slot == 0) ||
    (setOwn == "a" && slot == 1)
  let (updated, emitted) ← store.publishThenRelease slot (some value) (releaseCaptured rewrite slot)
  return (updated, events ++ emitted.toList)

private def matchCaptureProbe (row : Lean.Json) : Except String Lean.Json := do
  let first ← row.getObjValAs? String "first"
  let arm ← row.getObjValAs? String "arm"
  let release ← row.getObjValAs? String "release"
  let guard ← row.getObjValAs? String "guard"
  if !["z", "a"].contains first || !["left", "right"].contains arm ||
      !["none", "z", "a", "both"].contains release ||
      !["yes", "no", "rewrite", "raise"].contains guard then throw "unknown capture scenario"
  let initial : CellStore String := [some "old:z", some "old:a"]
  let (published, events) ←
    match (capturePlan (first == "z") (arm == "right")).foldlM (publishCapture release) (initial, []) with
    | some result => pure result
    | none => throw "invalid capture cell"
  let observation := captureSnapshot "guard" published
  let final := if guard == "rewrite" then (published.publish 0 (some "91")).getD published else published
  let continuation := if guard == "raise" then "caught:same" else if guard == "yes" then "body" else "next"
  return Lean.toJson (events ++ [observation, captureSnapshot continuation final, captureSnapshot "after" final])

def matchCaptureOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM matchCaptureProbe

-- This wire operation observes the warning-as-error boundary. The caller has
-- already supplied an ordinary function, compatible free-variable arity and a
-- successful audit outcome. No code object is executed.
private def functionCodeMaskProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "python_minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let oldFlags ← row.getObjValAs? Nat "old_flags"
  let newFlags ← row.getObjValAs? Nat "new_flags"
  if oldFlags > 2147483647 || newFlags > 2147483647 then
    throw "code flags outside reference wire range"
  let previous : FunctionClosure.CodeRef := ⟨0, 0, .fromFlags oldFlags⟩
  let proposed : FunctionClosure.CodeRef := ⟨1, 0, .fromFlags newFlags⟩
  let original : FunctionClosure.FunctionState := ⟨previous, none, 0, none, none⟩
  let out : Except (FunctionClosure.ReplacementError Unit) FunctionClosure.FunctionState :=
    FunctionClosure.replaceCode (minor ≥ 13) original (some proposed) (.ok ()) (.error ())
  match out with
  | .ok published => return Json.mkObj [("published", toJson (published.code.id == proposed.id))]
  | .error (.warningError ()) =>
    return Json.mkObj [("published", toJson false), ("raise", toJson "DeprecationWarning")]
  | _ => throw "unexpected code replacement outcome for this schema"

def functionCodeMaskOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM functionCodeMaskProbe

end MoltPython.Spec
