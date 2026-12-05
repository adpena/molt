import Lean.Data.Json

/-! Python-visible shared backing and explicit buffer-export custody. -/
set_option autoImplicit false

namespace MoltPython.Spec.BufferCustody
open Lean

private structure View where
  identity : Nat
  origin : Option Nat := none
  offset : Nat := 0

private def heldByExport (views : List View) (live : List Nat) (identity : Nat) : Bool :=
  views.any fun v => v.origin == some identity && live.contains v.identity

private def release (views : List View) (live : List Nat) (identity : Nat) :
    Bool × List Nat :=
  if heldByExport views live identity then (false, live)
  else (true, live.filter (· != identity))

private theorem blocked_release_preserves_ownership
    (views : List View) (live : List Nat) (identity : Nat)
    (blocked : heldByExport views live identity = true) :
    release views live identity = (false, live) := by
  simp [release, blocked]

private def ok (value : Json := .null) : Json := .arr #[toJson "ok", value]
private def error (name : String) : Json := .arr #[toJson "error", toJson name]

private def observe (views : List View) (bytesIO : Bool) (data : List Nat)
    (live : List Nat) (name : String) (view : View) : Json × List Nat × List Nat :=
  let (released, next) := release views live view.identity
  let readbacks := views.map fun v =>
    if next.contains v.identity then ok (toJson (data.drop v.offset))
    else error "ValueError"
  let grow := next.isEmpty
  let resize := if grow then ok (if bytesIO then toJson (1 : Nat) else .null)
    else error "BufferError"
  let event := .arr #[toJson name, if released then ok .null else error "BufferError",
    toJson readbacks, resize]
  (event, next, if grow then data ++ [100] else data)

private def execute (views : List View) (bytesIO : Bool)
    (data : List Nat) (live : List Nat) : List (String × View) → List Json × List Nat
  | [] => ([], data)
  | (name, view) :: rest =>
    let (event, next, bytes) := observe views bytesIO data live name view
    let (events, finalBytes) := execute views bytesIO bytes next rest
    (event :: events, finalBytes)

-- A slice and its cast are backing siblings, not direct exports from each
-- other. Each explicit export blocks only its own origin view.
private def castExportTail : List (String × View) :=
  [("grandchild", ⟨2, none, 1⟩), ("root-export", ⟨3, some 0, 0⟩),
   ("cast-export", ⟨4, some 2, 1⟩)]

private theorem slice_can_release_while_both_exports_are_live :
    release (castExportTail.map Prod.snd) [0, 1, 2, 3, 4] 1 =
      (true, [0, 2, 3, 4]) := by decide

private theorem releasing_root_export_does_not_unblock_cast :
    release (castExportTail.map Prod.snd) [0, 2, 4] 2 =
      (false, [0, 2, 4]) := by decide

private def probe (row : Json) : Except String Json := do
  let owner ← row.getObjValAs? String "owner"
  let relation ← row.getObjValAs? String "relation"
  let first ← row.getObjValAs? String "first"
  if !["bytearray", "array", "bytesio"].contains owner then throw "unknown buffer owner"
  let root : View := ⟨0, none, 0⟩
  let child : View ← match relation with
    | "alias" => pure root
    | "slice" | "export-of-child" | "cast-export-chain" => pure ⟨1, none, 1⟩
    | "cast" | "clone" => pure ⟨1, none, 0⟩
    | "export" => pure ⟨1, some 0, 0⟩
    | _ => throw "unknown buffer relation"
  let names := [("root", root), ("child", child)] ++
    (if relation == "export-of-child" then [("grandchild", ⟨2, some 1, 1⟩)]
     else if relation == "cast-export-chain" then castExportTail else [])
  let some firstView := names.find? (fun v => v.1 == first)
    | throw "unknown first release"
  let order := firstView :: (names.filter (fun v => v.1 != first)) ++ names.reverse
  let views := names.map Prod.snd
  let (events, data) := execute views (owner == "bytesio") [97, 98, 99]
    (views.map View.identity) order
  return .arr #[toJson events, toJson data]

def outputs (inputs : List Json) : Except String (List Json) := inputs.mapM probe

private def notifyLast (before after : List Nat) : Bool :=
  !before.isEmpty && after.isEmpty

private theorem retired_never_notifies (after : List Nat) :
    notifyLast [] after = false := rfl

private theorem blocked_never_notifies (views : List View) (before : List Nat)
    (identity : Nat) (guard : heldByExport views before identity = true) :
    notifyLast before (release views before identity).2 = false := by
  rw [blocked_release_preserves_ownership views before identity guard]
  cases before <;> rfl

private def sourceData : List Nat := [97, 98, 99]

private def callbackEvents (raises : Bool) : List Json :=
  [ .arr #[toJson "release", toJson true, toJson sourceData]
  , .arr #[toJson "reentry", ok .null, error "ValueError"] ] ++
  (if raises then [.arr #[toJson "unraisable", toJson true, toJson "OSError"]] else [])

private def releaseAttempts (views : List View) (raises : Bool) :
    List Nat → List (String × View) → List Json
  | _, [] => []
  | before, (name, view) :: tail =>
    let (released, after) := release views before view.identity
    let attempts : List Json := [.arr #[toJson "attempt", toJson name]]
    let callbacks := if notifyLast before after then callbackEvents raises else []
    let outcome : Json := if released then .arr #[toJson "result", toJson "ok", .null]
      else .arr #[toJson "result", toJson "error", toJson "BufferError"]
    attempts ++ callbacks ++ [outcome] ++ releaseAttempts views raises after tail

private def hooksProbe (row : Json) : Except String Json := do
  let child ← row.getObjValAs? String "child"
  let result ← row.getObjValAs? String "release"
  let order ← row.getObjValAs? String "order"
  if !["none", "slice", "export"].contains child || !["normal", "raise"].contains result ||
      !["root-first", "child-first"].contains order || child == "none" && order == "child-first" then
    throw "unsupported buffer callback scenario"
  let root : View := ⟨0, none, 0⟩
  let views := [("root", root)] ++ if child == "none" then []
    else [("child", ⟨1, if child == "export" then some 0 else none, 0⟩)]
  let attempts := if order == "child-first" then views.reverse else views
  let live := views.map fun (_, v) => v.identity
  let ending : List Json :=
    [ .arr #[toJson "after", error "ValueError", ok (toJson sourceData)]
    , .arr #[toJson "grow-before", error "BufferError"]
    , .arr #[toJson "exporter-release", ok .null]
    , .arr #[toJson "grow-after", ok .null] ]
  return toJson ([.arr #[toJson "acquire", toJson (284 : Nat)]] ++
    releaseAttempts (views.map Prod.snd) (result == "raise") live (attempts ++ attempts) ++ ending)

def hookOutputs (inputs : List Json) : Except String (List Json) := inputs.mapM hooksProbe

private structure ViewProvenance where
  view : View
  exporter : Nat

private def releaseFrom (receiver : Nat) (view : ViewProvenance)
    (knownViews : List View) (live : List Nat) : Json × List Nat :=
  if view.exporter != receiver || !live.contains view.view.identity then
    (error "ValueError", live)
  else
    let (released, next) := release knownViews live view.view.identity
    (if released then ok .null else error "BufferError", next)

private theorem foreign_export_cannot_change_custody
    (receiver : Nat) (view : ViewProvenance) (knownViews : List View)
    (live : List Nat) (guard : view.exporter != receiver) :
    (releaseFrom receiver view knownViews live).2 = live := by
  simp [releaseFrom, guard]

private def originProbe (row : Json) : Except String Json := do
  let owner ← row.getObjValAs? String "owner"
  let mode ← row.getObjValAs? String "supplied"
  if !["bytearray", "array", "view"].contains owner ||
      !["origin", "constructor", "foreign", "foreign-constructor", "slice", "clone",
        "not-view", "already-released", "wrong-owner"].contains mode then
    throw "unsupported direct buffer release scenario"
  let direct : View := ⟨0, none, 0⟩
  let receiver := if mode == "wrong-owner" then 1 else 0
  let exporter := if ["foreign", "foreign-constructor"].contains mode ||
      (owner == "view" && mode == "constructor") then 1 else 0
  let supplied := if ["origin", "already-released", "wrong-owner"].contains mode then direct
    else ⟨1, none, if mode == "slice" then 1 else 0⟩
  let views := [direct, supplied]
  let live := if mode == "already-released" then [] else views.map View.identity
  let provenance : ViewProvenance := ⟨supplied, exporter⟩
  let drop (active : List Nat) :=
    if mode == "not-view" then (error "TypeError", active)
    else releaseFrom receiver provenance views active
  let (first, next) := drop live
  let read (view : View) := if next.contains view.identity then ok (toJson (sourceData.drop view.offset))
    else error "ValueError"
  let observed := if mode == "not-view" then ok (toJson ([120] : List Nat)) else read supplied
  return .arr #[first, read direct, observed, (drop next).1]

def originOutputs (inputs : List Json) : Except String (List Json) := inputs.mapM originProbe

private inductive Acquisition where
  | admitted
  | rejected (name : String) (original : Bool)

private def acquisitionEvents (data : List Nat) : Acquisition → List Json
  | .admitted => [.arr #[toJson "release", toJson data]]
  | .rejected .. => []

private theorem failed_acquisition_cannot_notify_release (name : String) (original : Bool) :
    acquisitionEvents sourceData (.rejected name original) = [] := rfl

private def acquiredResult : Acquisition → Json
  | .admitted => ok (toJson sourceData)
  | .rejected name original => .arr #[toJson "error", toJson name, toJson original]

/-- Admission through the simple buffer slot, independent of its consuming
operation. A successful synthetic exporter releases the admitted view itself;
failure has no such completion callback. Built-in views add no Python trace. -/
inductive SimpleBufferSource where
  | directView | directStrided | directReleased | unsupported
  | hookView | hookStrided | hookReleased | hookWrongReturn | hookRaises
  deriving DecidableEq

private def simpleBufferDecision : SimpleBufferSource → Bool × Acquisition
  | .directView => (false, .admitted)
  | .directStrided => (false, .rejected "BufferError" false)
  | .directReleased => (false, .rejected "ValueError" false)
  | .unsupported => (false, .rejected "TypeError" false)
  | .hookView => (true, .admitted)
  | .hookStrided => (true, .rejected "BufferError" false)
  | .hookReleased => (true, .rejected "ValueError" false)
  | .hookWrongReturn => (true, .rejected "TypeError" false)
  | .hookRaises => (true, .rejected "OSError" true)

private def simpleGet : Json := Json.arr #[toJson "get", toJson (0 : Nat)]

def observeSimpleBuffer (source : SimpleBufferSource) :
    List Json × Except (String × Bool) Unit :=
  let (external, decision) := simpleBufferDecision source
  let opening := if external then [simpleGet] else []
  match decision with
  | .admitted =>
    (opening ++ if external then [Json.arr #[toJson "release", toJson true]] else [], .ok ())
  | .rejected error same => (opening, .error (error, same))

theorem simple_buffer_rejection_only_observes_request (source : SimpleBufferSource)
    (error : String × Bool) (rejected : (observeSimpleBuffer source).2 = .error error) :
    (observeSimpleBuffer source).1 = [] ∨
      (observeSimpleBuffer source).1 = [Json.arr #[toJson "get", toJson (0 : Nat)]] := by
  cases source <;> simp_all [observeSimpleBuffer, simpleBufferDecision, simpleGet]

private def acquireProbe (row : Json) : Except String Json := do
  let kind ← row.getObjValAs? String "kind"
  let result ← row.getObjValAs? String "return_kind"
  if !["ordinary", "descriptor", "descriptor-raises", "instance", "noncallable"].contains kind ||
      !["view", "released-view", "bytes", "raises"].contains result then
    throw "unsupported buffer acquisition scenario"
  let bind : Json := .arr #[toJson "bind", toJson true]
  let enter : Json := .arr #[toJson "acquire", toJson (284 : Nat)]
  let (trace, decision) := match kind with
    | "instance" | "noncallable" => ([], Acquisition.rejected "TypeError" false)
    | "descriptor-raises" => ([bind], Acquisition.rejected "OSError" true)
    | _ =>
      let actions := if kind == "descriptor" then [bind, enter] else [enter]
      (actions, match result with
        | "view" => .admitted
        | "released-view" => .rejected "ValueError" false
        | "bytes" => .rejected "TypeError" false
        | _ => .rejected "OSError" true)
  return .arr #[toJson (trace ++ acquisitionEvents sourceData decision), acquiredResult decision]

def acquireOutputs (inputs : List Json) : Except String (List Json) := inputs.mapM acquireProbe

private def subsequencePresent (needle : List Nat) : List Nat → Bool
  | [] => needle.isEmpty
  | x :: tail => (x :: tail).take needle.length == needle || subsequencePresent needle tail

private def membershipProbe (row : Json) : Except String Json := do
  let hay ← row.getObjValAs? (List Nat) "hay"
  let data ← row.getObjValAs? (List Nat) "data"
  let mode ← row.getObjValAs? String "index_mode"
  let exporter ← row.getObjValAs? String "buffer_mode"
  let flavor ← row.getObjValAs? String "hay_kind"
  let value ← row.getObjValAs? Int "value"
  if hay.length > 16 || data.length > 16 || (hay ++ data).any (· > 255) ||
      !["absent", "int", "ok", "error", "bad"].contains mode ||
      !["absent", "view", "noncontiguous", "hook", "raises", "bad-return"].contains exporter ||
      !["bytes", "bytearray"].contains flavor ||
      (mode == "int" && exporter != "absent") ||
      (["view", "noncontiguous"].contains exporter && mode != "absent") then
    throw "unsupported bytes membership observation"
  let trace := if ["ok", "error", "bad"].contains mode then [toJson ["index"]] else []
  let result (events : List Json) (ok : Bool) :=
    Json.arr #[toJson events, .arr #[toJson "return", toJson ok, toJson true]]
  let fail (events : List Json) (kind : String) (same : Bool := false) :=
    Json.arr #[toJson events, .arr #[toJson "raise", toJson kind, toJson same, toJson true]]
  if mode == "int" || mode == "ok" then
    if value < 0 || value > 255 then return fail trace "ValueError"
    return result trace (hay.contains value.toNat)
  -- Index conversion failures are discarded before requesting a simple buffer.
  let source : SimpleBufferSource := match exporter with
    | "view" => .directView
    | "noncontiguous" => .directStrided
    | "hook" => .hookView
    | "raises" => .hookRaises
    | "bad-return" => .hookWrongReturn
    | _ => .unsupported
  let (external, decision) := simpleBufferDecision source
  let trace := if external then trace ++ [.arr #[toJson "acquire", toJson (0 : Nat)]] else trace
  match decision with
  | .admitted =>
    let trace := trace ++ if external then acquisitionEvents data decision else []
    return result trace (subsequencePresent data hay)
  | .rejected error same => return fail trace error same

def membershipOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM membershipProbe

private def constructBytesProbe (row : Json) : Except String Json := do
  let target ← row.getObjValAs? String "target"
  let bytesMode ← row.getObjValAs? String "bytes_mode"
  let countMode ← row.getObjValAs? String "count_mode"
  let buffer ← row.getObjValAs? String "buffer_mode"
  let iterable ← row.getObjValAs? String "iter_mode"
  let count ← row.getObjValAs? Int "count"
  let payload ← row.getObjValAs? (List Nat) "payload"
  if !["bytes", "bytearray"].contains target ||
      !["omit", "ok", "bad", "raise"].contains bytesMode ||
      !["omit", "raw", "ok", "bad", "type-error", "raise"].contains countMode ||
      !["omit", "ok", "bad", "raise"].contains buffer ||
      !["omit", "ok", "raise"].contains iterable ||
      count < -8 || count > 8 || payload.length > 8 || payload.any (· > 255) ||
      (countMode == "raw" && (bytesMode != "omit" || buffer != "omit" || iterable != "omit")) then
    throw "unsupported bytes constructor observation"
  let success (events : List Json) (value : List Nat) :=
    Json.arr #[toJson events, .arr #[toJson "return", toJson value, toJson target, toJson true]]
  let fail (events : List Json) (kind : String) (source : String := "") :=
    Json.arr #[toJson events, .arr #[toJson "raise", toJson kind, toJson source, toJson true]]
  let viaBytes := [toJson ["bytes"]]
  if target == "bytes" && bytesMode != "omit" then
    if bytesMode == "ok" then return success viaBytes payload
    if bytesMode == "raise" then return fail viaBytes "LookupError" "bytes"
    return fail viaBytes "TypeError"
  let trace := if countMode == "omit" || countMode == "raw" then [] else [toJson ["index"]]
  if countMode == "raise" then return fail trace "LookupError" "index"
  if countMode == "ok" || countMode == "raw" then
    if count < 0 then return fail trace "ValueError"
    return success trace (List.replicate count.toNat 0)
  if buffer != "omit" then
    let trace := trace ++ [.arr #[toJson "acquire", toJson (284 : Nat)]]
    if buffer == "raise" then return fail trace "OSError" "buffer"
    if buffer == "bad" then return fail trace "TypeError"
    return success (trace ++ acquisitionEvents payload .admitted) payload
  if iterable == "omit" then return fail trace "TypeError"
  let trace := trace ++ [toJson ["iter"]]
  if iterable == "raise" then return fail trace "RuntimeError" "iter"
  let pulls := (List.range (payload.length + 1)).map fun i =>
    Json.arr #[toJson "next", toJson i]
  return success (trace ++ pulls) payload

def constructionOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM constructBytesProbe

/-- The separator lease starts before iterable materialization, unlike leases
for individual items. Retiring it after success or failure permits resizing. -/
private inductive JoinPhase where
  | before | collecting | copying | finished
  deriving DecidableEq

private def separatorResizeAllowed (mutable : Bool) (phase : JoinPhase) : Bool :=
  !mutable || phase == .before || phase == .finished

private theorem mutable_separator_is_pinned_during_collection :
    separatorResizeAllowed true .collecting = false := rfl

private theorem finished_separator_can_resize (mutable : Bool) :
    separatorResizeAllowed mutable .finished = true := by cases mutable <;> rfl

private def binary (kind hex : String) : Json :=
  Json.mkObj [("kind", toJson kind), ("hex", toJson hex)]

private def bufferJoinProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let label ← row.getObjValAs? String "case"
  match label with
  | "edited_separator" =>
    return Json.arr #[toJson "join-separator", binary "bytearray" "612b62", toJson ([] : List String)]
  | "blocked_resize" =>
    let events := if separatorResizeAllowed true .collecting then [] else ["pinned"]
    return Json.arr #[toJson "join-separator", binary "bytearray" "612d62", toJson events]
  | "edited_release" =>
    return Json.arr #[toJson "join-separator-released", binary "bytearray" "2b21"]
  | "blocked_release" =>
    return Json.arr #[toJson "join-separator-released", binary "bytearray" "2d21"]
  | "error_release" =>
    return Json.arr #[toJson "join-error-release", binary "bytearray" "2d21"]
  | "bytes_exporter_error" | "array_exporter_error" =>
    return Json.arr #[toJson "join-exporter-memory-error", toJson "TypeError"]
  | "repeated_result" =>
    return Json.arr #[toJson "managed-result", toJson "join", binary "bytes" "6162632f616263"]
  | "repeated_leases" =>
    let owned := [0, 0] -- PYBUF_SIMPLE, one lease for each request, even on the same exporter.
    let get := owned.map (fun flag => Json.arr #[toJson "source", toJson "get", toJson flag])
    let releases := owned.map (fun _ => Json.arr #[toJson "source", toJson "release", toJson true])
    return Json.arr #[toJson "managed-events", toJson "join", toJson (get ++ releases)]
  | _ => throw "unsupported join custody case"

def joinOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM bufferJoinProbe

end MoltPython.Spec.BufferCustody
