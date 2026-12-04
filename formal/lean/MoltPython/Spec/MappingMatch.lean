import Lean.Data.Json

/-! Mapping-pattern admission and key materialization for the pinned CPython
source order, before recursive subpattern dispatch. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive KeyFailure where
  | missing | duplicate | raised

private inductive KeyLookup (α : Type) where
  | missing | raised | raisedBeforeGet | got (value : α)

private inductive KeyStage (α : Type) where
  | failed (reason : KeyFailure) (ownedRev : List (String × α))
  | materialized (values : List (String × α))

/- Resolve key expressions before entering this stage. Fresh results remain
   owned until the complete lookup succeeds; on failure the partial tuple
   is released in reverse acquisition order. Key labels are exact strings. -/
private def fetchKeys {α : Type} (getter : String → KeyLookup α)
    (ownedRev : List (String × α)) :
    List String → List String × KeyStage α
  | [] => ([], .materialized ownedRev.reverse)
  | key :: rest =>
    if ownedRev.any (fun slot => slot.1 == key) then ([], .failed .duplicate ownedRev)
    else match getter key with
      | .missing => (["get:" ++ key], .failed .missing ownedRev)
      | .raised => (["get:" ++ key], .failed .raised ownedRev)
      | .raisedBeforeGet => ([], .failed .raised ownedRev)
      | .got value =>
        let (steps, result) := fetchKeys getter ((key, value) :: ownedRev) rest
        (("get:" ++ key) :: steps, result)

private theorem missing_first_stops_before_duplicate {α : Type} (key : String)
    (rest : List String) (getter : String → KeyLookup α) (miss : getter key = .missing) :
    fetchKeys getter [] (key :: rest) = (["get:" ++ key], .failed .missing []) := by
  simp [fetchKeys, miss]

private theorem duplicate_keeps_owned_and_skips_get {α : Type} (key : String)
    (rest : List String) (ownedRev : List (String × α)) (getter : String → KeyLookup α)
    (seen : ownedRev.any (fun slot => slot.1 == key) = true) :
    fetchKeys getter ownedRev (key :: rest) = ([], .failed .duplicate ownedRev) := by
  simp [fetchKeys, seen]

private def releaseKeys {α : Type} (owned : List (String × α)) : List String :=
  owned.map (fun slot => "drop:" ++ slot.1)

private def compareKeys (reject : Option String) :
    List (String × Unit) → List String × Bool
  | [] => ([], true)
  | (key, _) :: rest =>
    let compared := ["compare:" ++ key, "drop:" ++ key]
    if reject == some key then (compared ++ releaseKeys rest, false)
    else
      let (events, accepted) := compareKeys reject rest
      (compared ++ events, accepted)

private theorem rejected_slot_releases_unvisited_without_comparing
    (key : String) (rest : List (String × Unit)) :
    compareKeys (some key) ((key, ()) :: rest) =
      (["compare:" ++ key, "drop:" ++ key] ++ releaseKeys rest, false) := by
  simp [compareKeys]

private def releaseLookupFailure {α : Type}
    (getterDrops : List String) (reason : KeyFailure) (ownedRev : List (String × α)) :
    List String :=
  match reason with
  | .missing => releaseKeys ownedRev ++ getterDrops
  | .raised | .duplicate => getterDrops ++ releaseKeys ownedRev

private theorem missing_releases_values_before_getter {α : Type}
    (ownedRev : List (String × α)) :
    releaseLookupFailure ["drop:getter"] .missing ownedRev =
      releaseKeys ownedRev ++ ["drop:getter"] := rfl

private theorem raised_releases_getter_before_values {α : Type}
    (ownedRev : List (String × α)) :
    releaseLookupFailure ["drop:getter"] .raised ownedRev =
      "drop:getter" :: releaseKeys ownedRev := rfl

private def mappingCustodyProbe (r : Lean.Json) : Except String Lean.Json := do
  let mode ← r.getObjValAs? String "custody"
  if !["missing", "error", "duplicate", "reject", "normal", "hash-error"].contains mode then
    throw "invalid mapping custody case"
  let count ← r.getObjValAs? Nat "arity"
  if count != 3 && count != 4 then throw "invalid mapping custody arity"
  let observableGetter ← match r.getObjVal? "getter_custody" with
    | .ok v => Lean.fromJson? v
    | .error _ => pure false
  let getterDrops := if observableGetter then ["drop:getter"] else []
  let rejectKey ← match r.getObjVal? "reject_key" with
    | .ok v => Lean.fromJson? v
    | .error _ => pure "b"
  if !["a", "b"].contains rejectKey then throw "invalid mapping rejection slot"
  let earlyKeys := if count == 3 then ["a", "b"] else ["a", "b", "c"]
  let last := if count == 3 then "c" else "d"
  let lastKey := if mode == "duplicate" then (if count == 3 then "b" else "c") else last
  let getter (key : String) : KeyLookup Unit :=
    if key == last && mode == "hash-error" then .raisedBeforeGet
    else if key == last && mode == "error" then .raised
    else if key == last && mode == "missing" then .missing else .got ()
  let (gets, branch) := fetchKeys getter [] (earlyKeys ++ [lastKey])
  let miss := Lean.toJson "miss"
  let err (kind : String) (same : Bool) :=
    Lean.Json.arr #[Lean.toJson kind, Lean.toJson same]
  let (tail, outcome) := match branch with
    | .failed .missing ownedRev => (releaseLookupFailure getterDrops .missing ownedRev, miss)
    | .failed .raised ownedRev => (releaseLookupFailure getterDrops .raised ownedRev, err "RuntimeError" true)
    | .failed .duplicate ownedRev => (releaseLookupFailure getterDrops .duplicate ownedRev, err "ValueError" false)
    | .materialized owned =>
      let (events, ok) := compareKeys (if mode == "reject" then some rejectKey else none) owned
      (getterDrops ++ events, if ok then Lean.toJson "matched" else miss)
  return Lean.Json.arr #[Lean.toJson (["length", "bind"] ++ gets ++ tail), outcome]

private def mappingProbe (r : Lean.Json) : Except String Lean.Json := do
  let receiver ← r.getObjValAs? String "receiver"
  let first ← r.getObjValAs? String "first"
  let second ← r.getObjValAs? String "second"
  let small ← r.getObjValAs? Bool "small"
  let literal ← r.getObjValAs? Bool "literal"
  if !["plain", "proxy", "mapping", "dict-subclass", "unmarked"].contains receiver then
    throw "invalid mapping receiver"
  if !["a", "b", "x"].contains first || !["a", "b", "x"].contains second then
    throw "invalid pattern key"
  let reply (events : List String) (value : Lean.Json) : Lean.Json :=
    Lean.Json.arr #[Lean.toJson events, value]
  let miss := Lean.toJson ["miss"]
  if receiver == "unmarked" then return reply [] miss
  let length := if receiver == "mapping" then ["length"] else []
  if small then return reply length miss
  let synth := receiver == "mapping" || receiver == "dict-subclass"
  let getter (key : String) : KeyLookup Int :=
    if key == "a" then .got (if receiver == "dict-subclass" then 7 else 1)
    else if key == "b" then .got 2 else .missing
  let (getEvents, branch) := fetchKeys getter [] [first, second]
  let events := length ++ ["key:first", "key:second"] ++
    (if synth then ["acquire:get"] ++ getEvents else [])
  match branch with
  | .failed .missing _ => return reply events miss
  | .failed .duplicate _ => return reply events (Lean.toJson ["error", "ValueError"])
  | .materialized [(_, a), (_, b)] =>
    return reply events (if literal && a != 99 then miss
      else Lean.Json.arr #[Lean.toJson "match", Lean.toJson a, Lean.toJson b])
  | _ => throw "invalid two-key model state"

def mappingMatchOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM fun row => do
    match row.getObjVal? "custody" with
    | .ok _ => mappingCustodyProbe row
    | .error _ => mappingProbe row

/-! Marked pattern collections have a single inherited flag, independent of
the possibly overlapping virtual ABC relationships. A bounded chain suffices
to witness recursion stopping at a descendent that already has the flag. -/

private inductive Marker where
  | neither | mapping | sequence
  deriving DecidableEq

private def Marker.label : Marker → String
  | .neither => "neither"
  | .mapping => "mapping"
  | .sequence => "sequence"

private structure CollectionNode where
  marker : Marker
  virtualABC : List Marker

private def propagate (marker : Marker) : List CollectionNode → List CollectionNode
  | [] => []
  | x :: rest =>
    if x.marker == marker then x :: rest
    else { x with marker } :: propagate marker rest

private theorem same_flag_stops_recursion (node : CollectionNode) (rest : List CollectionNode) :
    propagate node.marker (node :: rest) = node :: rest := by
  simp [propagate]

private def memberships (nodes : List CollectionNode) (i : Nat) : List Marker :=
  (nodes.take (i + 1)).flatMap (·.virtualABC)

private def register (nodes : List CollectionNode) (i : Nat) (marker : Marker) :
    List CollectionNode :=
  if (memberships nodes i).contains marker then nodes
  else
    let flagged := propagate marker (nodes.drop i)
    match flagged with
    | [] => nodes
    | x :: rest => nodes.take i ++ ({ x with virtualABC := marker :: x.virtualABC } :: rest)

private theorem duplicate_registration_preserves_markers (nodes : List CollectionNode)
    (i : Nat) (marker : Marker) (already : (memberships nodes i).contains marker = true) :
    register nodes i marker = nodes := by unfold register; rw [already]; rfl

private def readRegistration (raw : String) : Except String (Nat × Marker) :=
  match raw with
  | "root-map" => pure (0, .mapping)
  | "root-seq" => pure (0, .sequence)
  | "child-map" => pure (1, .mapping)
  | "child-seq" => pure (1, .sequence)
  | "deep-map" => pure (2, .mapping)
  | "deep-seq" => pure (2, .sequence)
  | _ => throw "invalid registration"

private def readNodes (nodes : List CollectionNode) : Lean.Json :=
  Lean.toJson (nodes.zipIdx.map fun (node, i) =>
    let m := memberships nodes i
    Lean.Json.arr #[Lean.toJson node.marker.label, Lean.toJson (m.contains .mapping),
      Lean.toJson (m.contains .sequence)])

private def probeMarkers (r : Lean.Json) : Except String Lean.Json := do
  let actions ← r.getObjValAs? (List String) "actions"
  if actions.length != 3 then throw "expected three registrations"
  let actions ← actions.mapM readRegistration
  let initial := List.replicate 3 (CollectionNode.mk .neither [])
  let (final, trace) := actions.foldl (fun (state, trace) (i, want) =>
    let next := register state i want
    (next, trace ++ [readNodes next])) (initial, [readNodes initial])
  -- A new child of the old deepest class inherits its marker and ABC lineage.
  let fresh : CollectionNode := ⟨(final.getLast?.map (·.marker)).getD .neither, []⟩
  return Lean.toJson (trace ++ [readNodes (final ++ [fresh])])

/-! A class namespace declaration ORs one explicit bit into the inherited
state. The registration path above replaces the mask instead. Even though a
declaration with both bits is rejected, inherited and explicit bits may differ. -/
private def declarationBits (inherited explicit : Marker) : Bool × Bool :=
  (inherited == .sequence || explicit == .sequence,
    inherited == .mapping || explicit == .mapping)

private theorem opposite_declaration_can_coexist :
    declarationBits .sequence .mapping = (true, true) := rfl

private def probeCollectionDeclaration (r : Lean.Json) : Except String Lean.Json := do
  let inherited ← match (← r.getObjValAs? String "inherited") with
    | "none" => pure Marker.neither
    | "seq" => pure Marker.sequence
    | "map" => pure Marker.mapping
    | _ => throw "invalid inherited marker"
  let declaration ← r.getObjValAs? String "declaration"
  if declaration == "both" then
    return Lean.toJson ["error", "TypeError",
      "__abc_tpflags__ cannot be both Py_TPFLAGS_SEQUENCE and Py_TPFLAGS_MAPPING"]
  if declaration == "overflow" then
    return Lean.toJson ["error", "OverflowError", "Python int too large to convert to C long"]
  let explicit ← match declaration with
    | "seq" => pure Marker.sequence
    | "map" => pure Marker.mapping
    | "absent" | "zero" | "int-subclass" | "bool" | "text" => pure Marker.neither
    | _ => throw "invalid collection declaration"
  let (sequence, mapping) := declarationBits inherited explicit
  return .arr #[Lean.toJson "ok", Lean.toJson sequence, Lean.toJson mapping, Lean.toJson false]

def collectionMarkerOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM fun row => do
    match row.getObjVal? "form" with
    | .error _ => probeMarkers row
    | .ok (.str "declaration") => probeCollectionDeclaration row
    | .ok _ => throw "invalid collection marker form"

/-! Rest capture executes after subpattern success. Its copy and deletion
are separate from the earlier get operation and can observe its mutations. -/

private inductive RestDecision where
  | failPattern (trace : List String)
  | errorFromGet (trace : List String)
  | makeRest (trace : List String) (matched : Bool) (live : List (String × Int))

private def decideRest (mode getter : String) : RestDecision :=
  let rows : List (String × Int) := [("a", 1), ("b", 2)]
  if mode == "whole" then .makeRest [] false rows
  else
    let trace := ["length", "get:a"]
    if getter == "raises" then .errorFromGet trace
    else if getter == "missing" || mode == "literal-miss" then .failPattern trace
    else .makeRest trace true (if getter == "deletes" then [("b", 2)] else rows)

private def restProjection (decision : RestDecision) (copier : String) : Lean.Json :=
  let reply (trace : List String) (value : Lean.Json) : Lean.Json :=
    Lean.Json.arr #[Lean.toJson trace, value]
  let err (kind : String) (same : Bool) :=
    Lean.Json.arr #[Lean.toJson "error", Lean.toJson kind, Lean.toJson same]
  match decision with
  | .failPattern trace => reply trace (Lean.toJson ["miss"])
  | .errorFromGet trace => reply trace (err "RuntimeError" true)
  | .makeRest trace matched live =>
    let keys := trace ++ ["keys"]
    if copier == "keys-fail" then reply keys (err "RuntimeError" true)
    else
      let items := live.map fun row => "item:" ++ row.1
      if copier == "item-fail" then reply (keys ++ items.take 1) (err "RuntimeError" true)
      else
        let doneCopy := keys ++ items
        if matched && !(live.any (fun row => row.1 == "a")) then
          reply doneCopy (err "KeyError" false)
        else
          let remaining := if matched then live.filter (fun row => row.1 != "a") else live
          reply doneCopy (Lean.Json.arr #[Lean.toJson "match",
            if matched then Lean.toJson (1 : Int) else .null, Lean.toJson remaining])

private theorem failed_pattern_never_calls_copy (getter copier : String)
    (notRaised : (getter == "raises") = false) :
    restProjection (decideRest "literal-miss" getter) copier =
      restProjection (.failPattern ["length", "get:a"]) copier := by
  simp [decideRest, notRaised]

private def restProbe (r : Lean.Json) : Except String Lean.Json := do
  let mode ← r.getObjValAs? String "mode"
  let getter ← r.getObjValAs? String "getter"
  let copier ← r.getObjValAs? String "copier"
  if !["whole", "capture", "literal-miss"].contains mode then throw "invalid rest mode"
  if !["present", "missing", "deletes", "raises"].contains getter then throw "invalid rest getter"
  if !["normal", "keys-fail", "item-fail"].contains copier then throw "invalid rest copier"
  return restProjection (decideRest mode getter) copier

private inductive CopyAttributeRetry where
  | present | absent | raised

private def copyAttributeError (minor : Nat) (retry : CopyAttributeRetry) :
    List String × (String × Bool × Bool × Bool) :=
  let first := ["bind:1", "call"]
  let converted := ("TypeError", false, false, false)
  if minor < 15 then (first, converted)
  else
    let both := first ++ ["bind:2"]
    match retry with
    | .present => (both, ("AttributeError", true, false, false))
    | .absent => (both, converted)
    | .raised => (both, ("RuntimeError", false, true, true))

private theorem legacy_copy_does_not_observe_second_binding (minor : Nat) (retry : CopyAttributeRetry)
    (legacy : minor < 15) :
    copyAttributeError minor retry = (["bind:1", "call"], ("TypeError", false, false, false)) := by
  simp [copyAttributeError, legacy]

private def copyAttributeProbe (row : Lean.Json) : Except String Lean.Json := do
  let form ← row.getObjValAs? String "copy_attribute"
  let minor ← row.getObjValAs? Nat "minor"
  if !(12 ≤ minor && minor ≤ 15) then throw "invalid copy target minor"
  if !["display", "rest", "unmatched"].contains form then throw "invalid copy route"
  let retry ← match ← row.getObjValAs? String "retry" with
    | "present" => pure CopyAttributeRetry.present
    | "absent" => pure CopyAttributeRetry.absent
    | "raise" => pure CopyAttributeRetry.raised
    | _ => throw "invalid copy attribute retry"
  if form == "unmatched" then return .arr #[Lean.toJson ([] : List String), Lean.toJson "miss"]
  let (events, (kind, first, second, context)) := copyAttributeError minor retry
  return .arr #[Lean.toJson events,
    .arr #[Lean.toJson kind, Lean.toJson first, Lean.toJson second, Lean.toJson context]]

def mappingRestOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM fun row =>
    match row.getObjVal? "copy_attribute" with
    | .ok _ => copyAttributeProbe row
    | .error _ => restProbe row

end MoltPython.Spec
