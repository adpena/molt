import Lean.Data.Json
import MoltPython.Spec.ControlProtocol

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

private inductive Child
  | missing
  | cachedNone
  | cachedValue

private def childFor (nameAvailable : Bool) (child : Child) : Option Json :=
  if !nameAvailable then none
  else match child with
    | .missing => none
    | .cachedNone => some .null
    | .cachedValue => some (toJson "cached")

private theorem cached_none_is_a_value : childFor true .cachedNone = some Json.null := rfl

private def resolveReply (trace : List String) (result : Json) : Json :=
  .arr #[toJson trace, result]

private def returned (trace : List String) (value : Json) : Json :=
  resolveReply trace (.arr #[toJson "return", value])

private def resolutionError (trace : List String) (kind : String) (same : Bool)
    (name imported : Option String) : Json :=
  resolveReply trace (.arr #[toJson "error", toJson kind, toJson same, toJson name, toJson imported])

private def resolution (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let attr ← row.getObjValAs? String "attribute"
  let name ← row.getObjValAs? String "name"
  let cache ← row.getObjValAs? String "cache"
  if minor < 12 || minor > 15 then throw "unsupported import-from version"
  if !["direct", "hook-value", "attribute-error", "failing-hook"].contains attr then
    throw "unknown import attribute result"
  if !["text", "invalid", "absent", "error"].contains name then throw "unknown module name result"
  let child ← match cache with
    | "missing" => pure Child.missing
    | "none" => pure Child.cachedNone
    | "value" => pure Child.cachedValue
    | _ => throw "unknown child cache result"
  if attr == "direct" then return returned [] (toJson "attribute")
  let trace := ["attribute-hook"]
  if attr == "hook-value" then return returned trace (toJson "attribute")
  if attr == "failing-hook" then return resolutionError trace "ValueError" true none none
  let trace := trace ++ ["module-name"]
  if name == "error" && minor >= 13 then
    return resolutionError trace "LookupError" true none none
  let nameAvailable := name == "text"
  match childFor nameAvailable child with
  | some value => return returned trace value
  | none =>
    let receiver := if nameAvailable then some "_molt_formal_receiver" else none
    return resolutionError trace "ImportError" false receiver (some "wanted")

def resolutionOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM resolution


namespace Binding

private abbrev Export := Nat × Option String

/-- The receiver has already been acquired. A failed export load is not a
store, but preceding successful aliases stay committed. -/
def attempt (entry : Export) (locals : CellStore String) : Bool × CellStore String :=
  match entry.2 with
  | none => (false, locals)
  | some value =>
    match locals.publish entry.1 (some value) with
    | none => (false, locals)
    | some updated => (true, updated)

theorem failed_export_performs_no_store (slot : Nat) (rest : List Export)
    (locals : CellStore String) :
    runTargetLeaves attempt ((slot, none) :: rest) locals = (false, locals) := by
  exact failed_target_retains_its_effects attempt (slot, none) rest locals locals rfl

private def observe (failureAt : Nat) (repeatAlias : Bool) : Json :=
  let slots := [0, if repeatAlias then 0 else 1, 2]
  let values := ["flags", "version_info", "implementation"].zipIdx
  let exports := slots.zip (values.map (fun (value, idx) =>
    if failureAt == idx then none else some value))
  let initial : CellStore String := [some "old-first", some "old-second", some "old-third"]
  let (done, locals) := runTargetLeaves attempt exports initial
  let error := if done then Json.null
    else .arr #[toJson "ImportError", toJson "sys", toJson true]
  .arr #[error, toJson locals]

def probe (row : Json) : Except String Json := do
  let failureAt ← row.getObjValAs? Nat "failure_at"
  if failureAt > 3 then throw "unknown import export failure position"
  return observe failureAt (← row.getObjValAs? Bool "repeat_alias")

end Binding

def bindingOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM Binding.probe


namespace BodyRollback

private abbrev Cache := CellStore Nat

/-- Imports own a resolved cache slot while running the module body. Only
that slot is cleared on failure; completed nested imports are not undone. -/
def rollback (cache : Cache) (slot : Nat) : Option Cache :=
  cache.publish slot none

theorem rollback_preserves_dependency (cache : Cache) (failed dependency : Nat)
    (old : Option Nat) (existsAt : cache.read failed = some old)
    (distinct : failed ≠ dependency) :
    (rollback cache failed).bind (·.read dependency) = cache.read dependency :=
  CellStore.write_preserves_distinct_cell cache failed dependency old none existsAt distinct

private def get (cache : Cache) (slot : Nat) := (cache.read slot).join

private def observe (preloaded retry : Bool) : Json := Id.run do
  let initial : Cache := [none, if preloaded then some 1 else none]
  let cold := get initial 1 |>.isNone
  let dependency := (initial.publish 1 (some 1)).getD initial
  let parent : Cache := [none, some 1]
  let running := (dependency.publish 0 (some 2)).getD dependency
  let failed := (rollback running 0).getD running
  let previous : ExceptionLinks String := ⟨"ambient", none, none, false⟩
  let propagated := ExceptionLinks.fresh "body" (some previous) .implicit
  let handlers : RunningHandlers String := ⟨none, ["ambient"]⟩
  let restored := (handlers.enter "body").leave.bind RunningHandlers.observe
  let counter : Nat := if preloaded then 2 else 1
  let stillOwned := get failed 1 == some 1
  let initialTrace : List Json := [
    .arr #[toJson "initially-cold", toJson (get initial 0 |>.isNone), toJson cold],
    .arr #[toJson "failure", toJson (propagated.identity == "body"),
           toJson (propagated.context == some "ambient"), toJson (get failed 0 |>.isNone),
           toJson (get parent 0 |>.isNone)],
    .arr #[toJson "survives", toJson stillOwned, toJson (get parent 1 == some 1), toJson counter],
    .arr #[toJson "ambient", toJson (restored == some "ambient")]]
  if !retry then return toJson initialTrace
  let committed := (failed.publish 0 (some 3)).getD failed
  let attached := (parent.publish 0 (some 3)).getD parent
  let published := get committed 0 == some 3
  let fresh := get committed 0 != get running 0
  return toJson (initialTrace ++ [
    .arr #[toJson "retry", toJson published, toJson (get attached 0 == some 3), toJson fresh,
           toJson fresh, toJson (get committed 1 == some 1), toJson (counter + 1)],
    .arr #[toJson "cache-hit", toJson published, toJson (counter + 1)]])

def probe (row : Json) : Except String Json := do
  return observe (← row.getObjValAs? Bool "preloaded") (← row.getObjValAs? Bool "retry")

end BodyRollback

def bodyRollbackOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM BodyRollback.probe

namespace StatementHook

private inductive Mapping where
  | first | second
  deriving DecidableEq

private inductive Hook where
  | original | custom (name : String) | missing

private structure State where
  current : Mapping
  first : Hook
  second : Hook

private def hookAt (state : State) (mapping : Mapping) : Hook :=
  match mapping with
  | .first => state.first
  | .second => state.second

private def rebind (s : State) (mapping : Mapping) : State :=
  { s with current := mapping }

private def rewriteSecond (s : State) (hook : Hook) : State :=
  { s with second := hook }

private theorem rebind_preserves_captured_hook (s : State) (new captured : Mapping) :
    hookAt (rebind s new) captured = hookAt s captured := by
  cases captured <;> rfl

private theorem rewrite_mutates_second_only (s : State) (hook : Hook) :
    hookAt (rewriteSecond s hook) .first = hookAt s .first ∧
    hookAt (rewriteSecond s hook) .second = hook := by
  constructor <;> rfl

private def observe (s : State) (captured : Mapping) (fromImport : Bool) : Json :=
  let fromlist := if fromImport then toJson ["sep"] else Json.null
  match hookAt s captured with
  | .original => Json.arr #[toJson "returned", toJson "original", toJson ([] : List Json)]
  | .missing =>
    Json.arr #[toJson "raised", toJson "ImportError", toJson ([] : List Json)]
  | .custom name =>
    let call := Json.arr #[toJson name, toJson "os", toJson true, toJson true, fromlist, toJson (0 : Nat)]
    Json.arr #[toJson "returned", toJson name, toJson [call]]

private def probe (row : Json) : Except String Json := do
  let fromImport ← row.getObjValAs? Bool "from_import"
  let mutation ← row.getObjValAs? String "mutation"
  let first : State := ⟨.first, .custom "old", .custom "new"⟩
  let previousCapture := first.current
  let rebound := rebind first .second
  let newCapture := rebound.current
  let restored := rebind rebound .first
  let changed ← match mutation with
    | "replace" => pure (rewriteSecond restored (.custom "updated"))
    | "delete" => pure (rewriteSecond restored .missing)
    | "restore" => pure (rewriteSecond restored .original)
    | _ => throw "unknown captured import hook mutation"
  return toJson [
    observe restored previousCapture fromImport,
    observe restored newCapture fromImport,
    observe changed previousCapture fromImport,
    observe changed newCapture fromImport
  ]

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM probe

end StatementHook

end MoltPython.Spec.ImportFromMetadata

namespace MoltPython.Spec.ImportFromMetadata
open Lean

private def exposedRegistryResult (retained exposed : String) : String :=
  match exposed with
  | "same" => if retained == "live" then "original" else "ModuleNotFoundError"
  | "deleted" | "none" => "AttributeError"
  | "shadow" => "shadow"
  | _ => "ModuleNotFoundError"

private def absoluteRegistryResult (byBuiltin : Bool) (retained exposed : String) : String :=
  if byBuiltin && retained == "live" then "original"
  else exposedRegistryResult retained exposed

private theorem builtin_live_registry_ignores_visible_replacement (exposed : String) :
    absoluteRegistryResult true "live" exposed = "original" := rfl

private theorem builtin_miss_consults_visible_registry (exposed : String) :
    absoluteRegistryResult true "absent" exposed =
      absoluteRegistryResult false "absent" exposed := rfl

/-- Selects the registry for an absolute cached import with the default import
hook, and no finder for a missing synthetic name. Does not model arbitrary
mapping callbacks or module initialization. -/
def registryOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => do
    let retained ← row.getObjValAs? String "retained"
    let exposed ← row.getObjValAs? String "exposed"
    let api ← row.getObjValAs? String "api"
    if !["absent", "blocked", "live"].contains retained ||
        !["same", "deleted", "empty", "shadow", "blocked", "none"].contains exposed ||
        !["builtin", "importlib"].contains api then throw "unmodeled import registry coordinate"
    return toJson (absoluteRegistryResult (api == "builtin") retained exposed)

private def publicGetTrace (minor : Nat) (warmBuiltin : Bool)
    (action : String) : List String × String :=
  if warmBuiltin then ([], "retained")
  else if action == "fail" then (["visible.get"], "same-error")
  else if minor == 12 then (["visible.get"], "old")
  else if action == "hide" then (["visible.get"], "AttributeError")
  else if action == "replace" then
    (["visible.get", "rebound.get", "rebound.get", "rebound.get"], "new")
  else (["visible.get", "visible.get"], "old")

private theorem public_get_failure_is_not_retried (minor : Nat) :
    publicGetTrace minor false "fail" = (["visible.get"], "same-error") := rfl

private theorem warm_builtin_does_not_invoke_public_get (minor : Nat) (action : String) :
    publicGetTrace minor true action = ([], "retained") := rfl

/-- One public get can expose a replacement registry, delete it or raise.
The versioned trace contains only this scenario's callback observations. -/
def registryGetOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => do
    let minor ← row.getObjValAs? Nat "minor"
    let retained ← row.getObjValAs? Bool "retained"
    let api ← row.getObjValAs? String "api"
    let action ← row.getObjValAs? String "action"
    if ![12, 13, 14, 15].contains minor ||
        !["builtin", "importlib"].contains api ||
        !["stable", "replace", "hide", "fail"].contains action then
      throw "unmodeled public module get coordinate"
    let (events, outcome) := publicGetTrace minor (retained && api == "builtin") action
    return Json.arr #[toJson events, toJson outcome]

end MoltPython.Spec.ImportFromMetadata
