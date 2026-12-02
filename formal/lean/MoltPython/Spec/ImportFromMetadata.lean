import Lean.Data.Json

/-! Missing-name IMPORT_FROM diagnostics after module selection. -/
set_option autoImplicit false

namespace MoltPython.Spec.ImportFromMetadata
open Lean

private def filePath := "/molt-formal/file.py"
private def specPath := "/molt-formal/origin.py"

private structure NameState where
  selected : String
  current : String

private def nameChange (state : NameState) (value : String) : NameState :=
  { state with current := value }

private theorem changing_current_name_preserves_selected_name (state : NameState) (value : String) :
    (nameChange state value).selected = state.selected := rfl

private def reply (trace : List String) (outcome : Json) (state : NameState) : Json :=
  .arr #[toJson trace, outcome, toJson state.current]

private def metadataError (trace : List String) (kind message : String)
    (state : NameState) : Json :=
  reply trace (.arr #[toJson kind, toJson message, .null, .null, .null, toJson true, toJson false]) state

private def importError (trace : List String) (path : Option String)
    (rendered : Option String) (initializing : Bool) (state : NameState)
    (originalOriginObject : Bool := false) : Json :=
  let lead := if initializing then " from partially initialized module " else " from "
  let circular := if initializing then " (most likely due to a circular import)" else ""
  let location := match rendered with
    | some text => " (" ++ text ++ ")"
    | none => if initializing then "" else " (unknown location)"
  let message := "cannot import name 'wanted'" ++ lead ++ "'" ++ state.selected ++ "'" ++
    circular ++ location
  reply trace (.arr #[toJson "ImportError", toJson message, toJson state.selected,
    toJson path, toJson "wanted", toJson false, toJson originalOriginObject]) state

private def probe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let file ← row.getObjValAs? String "file"
  let spec ← row.getObjValAs? String "spec"
  let origin ← row.getObjValAs? String "origin"
  if minor < 12 || minor > 15 then throw "unsupported import-from version"
  if !["missing", "text", "nonstring"].contains file then throw "unknown module file kind"
  if !["absent", "none", "plain", "false", "loc-error", "init-error", "circular"].contains spec then
    throw "unknown module spec kind"
  if !["normal", "mutate", "origin-error", "nonstring", "render"].contains origin then
    throw "unknown module spec origin kind"
  if ["absent", "none", "false", "loc-error"].contains spec && origin != "normal" then
    throw "unused module spec origin"
  let start : NameState := ⟨"authored_receiver", "authored_receiver"⟩
  let fileOrigin := if file == "text" then some filePath else none
  if minor == 12 then
    let checkInit := fileOrigin.isSome && spec != "absent" && spec != "none"
    let trace := if checkInit then ["initializing"] else []
    return importError trace fileOrigin fileOrigin (checkInit && spec == "circular") start
  if spec == "absent" then return importError [] none none false start
  if spec == "none" then return importError [] fileOrigin fileOrigin false start
  let location := ["location"]
  if spec == "loc-error" then return metadataError location "ValueError" "location check" start
  let located := spec != "false"
  let afterOrigin := if located then location ++ ["origin"] else location
  if located && origin == "origin-error" then
    return metadataError afterOrigin "LookupError" "origin read" start
  let name := if located && origin == "mutate" then nameChange start "name_changed_in_origin" else start
  let trace := afterOrigin ++ ["initializing"]
  if spec == "init-error" then return metadataError trace "ValueError" "initialization check" name
  let path := if located && origin != "nonstring" then some specPath else fileOrigin
  let customRendering := located && origin == "render"
  let (trace, rendering) := if customRendering then (trace ++ ["render-origin"], some "rendered origin")
    else (trace, path)
  return importError trace path rendering (spec == "circular") name customRendering

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM probe

end MoltPython.Spec.ImportFromMetadata
