import Lean.Data.Json

/-! Instance read precedence for the generic Python attribute accessor. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive DescriptorKind where
  | absent | plain | nondata | setData | deleteData | setOnly | nullGet | readOnlyProperty
  deriving DecidableEq

private def DescriptorKind.parse : String → Except String DescriptorKind
  | "absent" => pure .absent
  | "plain" => pure .plain
  | "nondata" => pure .nondata
  | "set-data" => pure .setData
  | "delete-data" => pure .deleteData
  | "set-only" => pure .setOnly
  | "null-get" => pure .nullGet
  | _ => throw "unknown descriptor kind"

private def DescriptorKind.ownsMutation : DescriptorKind → Bool
  | .setData | .deleteData | .setOnly | .readOnlyProperty => true
  | _ => false

private def DescriptorKind.hasGet : DescriptorKind → Bool
  | .nondata | .setData | .deleteData | .nullGet | .readOnlyProperty => true
  | _ => false

private def DescriptorKind.isReadData (kind : DescriptorKind) : Bool :=
  kind.hasGet && kind.ownsMutation

private inductive Selection where
  | missing | instance | invoke (label : String) (kind : DescriptorKind)
  | raw (label : String) (kind : DescriptorKind)
  deriving DecidableEq

private def select (kind : DescriptorKind) (label : String) (hasInstance : Bool) : Selection :=
  if kind.isReadData then .invoke label kind
  else if hasInstance then .instance
  else if kind.hasGet then .invoke label kind
  else if kind == .absent then .missing
  else .raw label kind

private theorem data_descriptor_preempts_instance (kind : DescriptorKind)
    (label : String) (present : Bool) (isData : kind.isReadData = true) :
    select kind label present = .invoke label kind := by
  simp [select, isData]

private theorem nondata_never_hides_instance (kind : DescriptorKind)
    (label : String) (notData : kind.isReadData = false) :
    select kind label true = .instance := by
  simp [select, notData]

private def theDefinition (nearest inherited : DescriptorKind) : DescriptorKind × String :=
  if nearest == .absent then (inherited, "base") else (nearest, "nearest")

private theorem nearest_wins_before_descriptor_classification (nearest inherited : DescriptorKind)
    (present : nearest ≠ .absent) : theDefinition nearest inherited = (nearest, "nearest") := by
  simp [theDefinition, present]

private def observedRead (plan : Selection) (fallback : Bool) (action : String) : Lean.Json :=
  let ret (value : String) := Lean.toJson ["return", value]
  let err (name : String) := Lean.toJson ["raise", name]
  let noGet (events : Array Lean.Json) :=
    if fallback then (events.push (Lean.Json.arr #[Lean.toJson "fallback", Lean.toJson "x",
      Lean.toJson true]), ret "fallback")
    else (events, err "AttributeError")
  let (events, result) :=
    match plan with
    | .missing => noGet #[]
    | .instance => (#[], ret "instance")
    | .raw label kind =>
      (#[], ret ((if kind == .plain then "plain-" else "raw-") ++ label))
    | .invoke label kind =>
      if kind == .nullGet then (#[], err "TypeError")
      else
        let seen := #[Lean.Json.arr #[Lean.toJson "get", Lean.toJson label,
          Lean.toJson true, Lean.toJson true]]
        if action == "missing" then noGet seen
        else if action == "fail" then (seen, err "RuntimeError")
        else (seen, ret ("descriptor-" ++ label))
  Lean.Json.arr #[Lean.Json.arr events, result]

private def classSelect (metaKind localClass : DescriptorKind) (label : String) : Selection :=
  if metaKind.isReadData then .invoke "meta" metaKind
  else if localClass != .absent then select localClass label false
  else select metaKind "meta" false

private theorem metaclass_data_preempts_class (metaKind localClass : DescriptorKind)
    (label : String) (isData : metaKind.isReadData = true) :
    classSelect metaKind localClass label = .invoke "meta" metaKind := by
  simp [classSelect, isData]

private theorem class_definition_preempts_nondata_metaclass (metaKind localClass : DescriptorKind)
    (label : String) (notData : metaKind.isReadData = false) (present : localClass ≠ .absent) :
    classSelect metaKind localClass label = select localClass label false := by
  simp [classSelect, notData, present]

private def probe (row : Lean.Json) : Except String Lean.Json := do
  let nearest ← row.getObjValAs? String "nearest" >>= DescriptorKind.parse
  let inherited ← row.getObjValAs? String "inherited" >>= DescriptorKind.parse
  let instancePresent ← row.getObjValAs? Bool "instance"
  let fallback ← row.getObjValAs? Bool "fallback"
  let action ← row.getObjValAs? String "action"
  if !["return", "missing", "fail"].contains action then throw "unknown getter result"
  let (kind, label) := theDefinition nearest inherited
  let first := observedRead (select kind label instancePresent) fallback action
  let mutation ← row.getObjValAs? String "mutation"
  let next ← match mutation, nearest with
    | "keep", _ => pure none
    | "add-set", .nondata => pure (some DescriptorKind.setData)
    | "drop-set", .setData => pure (some DescriptorKind.nondata)
    | _, _ => throw "unmodeled descriptor mutation"
  return Lean.Json.arr (match next with
    | none => #[first]
    | some current => #[first, observedRead (select current "nearest" instancePresent) fallback action])

def descriptorReadOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probe

private def classProbe (row : Lean.Json) : Except String Lean.Json := do
  let metaKind ← row.getObjValAs? String "meta" >>= DescriptorKind.parse
  let nearest ← row.getObjValAs? String "nearest" >>= DescriptorKind.parse
  let inherited ← row.getObjValAs? String "inherited" >>= DescriptorKind.parse
  let fallback ← row.getObjValAs? Bool "fallback"
  let action ← row.getObjValAs? String "action"
  if !["return", "missing", "fail"].contains action then throw "unknown getter result"
  let (kind, label) := theDefinition nearest inherited
  return observedRead (classSelect metaKind kind label) fallback action

def classDescriptorReadOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM classProbe

private inductive Mutator where
  | set | delete
  deriving DecidableEq

private def DescriptorKind.hasMutator : DescriptorKind → Mutator → Bool
  | .setData, .set | .setOnly, .set | .deleteData, .delete => true
  | _, _ => false

private inductive WritePlan where
  | descriptor | refuse | ordinarySet | ordinaryDelete
  deriving DecidableEq

private def chooseWrite (kind : DescriptorKind) (op : Mutator) : WritePlan :=
  if kind.ownsMutation then
    if kind.hasMutator op then .descriptor else .refuse
  else if op == .set then .ordinarySet else .ordinaryDelete

private theorem missing_mutator_does_not_use_dictionary (kind : DescriptorKind)
    (op : Mutator) (owner : kind.ownsMutation = true) (missing : kind.hasMutator op = false) :
    chooseWrite kind op = .refuse := by
  simp [chooseWrite, owner, missing]

private def readWriteKind (name : String) : Except String DescriptorKind :=
  if name == "property" then pure .readOnlyProperty else DescriptorKind.parse name

private def writeProbe (row : Lean.Json) : Except String Lean.Json := do
  let nearest ← row.getObjValAs? String "nearest" >>= readWriteKind
  let inherited ← row.getObjValAs? String "inherited" >>= readWriteKind
  let present ← row.getObjValAs? Bool "present"
  let action ← row.getObjValAs? String "action"
  if !["return", "raise", "mutate-return", "mutate-raise"].contains action then
    throw "unknown descriptor mutation result"
  let op ← match (← row.getObjValAs? String "operation") with
    | "set" => pure Mutator.set
    | "delete" => pure Mutator.delete
    | _ => throw "unknown attribute mutation"
  let (kind, label) := theDefinition nearest inherited
  let old := if present then Lean.toJson "old" else Lean.Json.null
  let err (name : String) := Lean.toJson ["raise", name]
  let ok := Lean.Json.arr #[Lean.toJson "return", Lean.toJson true]
  let (events, outcome, field) :=
    match chooseWrite kind op with
    | .descriptor =>
      (#[Lean.Json.arr #[Lean.toJson "callback", Lean.toJson label, Lean.toJson true, Lean.toJson true]],
        if action.endsWith "raise" then err "RuntimeError" else ok,
        if action.startsWith "mutate-" then Lean.toJson "callback" else old)
    | .refuse => (#[], err "AttributeError", old)
    | .ordinarySet => (#[], ok, Lean.toJson "inserted")
    | .ordinaryDelete => (#[], if present then ok else err "AttributeError", Lean.Json.null)
  return Lean.Json.arr #[Lean.Json.arr events, outcome, field]

def descriptorWriteOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM writeProbe

private inductive LookupSignal where
  | found (source : String)
  | fault (name : String) (isAttributeError : Bool) (getter : Bool)

private def throwSignal (name : String) (getter active : Bool) : Lean.Json :=
  .arr #[Lean.toJson "error", Lean.toJson name, Lean.toJson getter,
    Lean.toJson (!getter), Lean.toJson active, Lean.toJson false]

private def optionalProjection (method : String) (active : Bool) (signal : LookupSignal) :
    Lean.Json :=
  let ret (value : Lean.Json) : Lean.Json := .arr #[Lean.toJson "result", value]
  match signal with
  | .found source => ret (if method == "hasattr" then Lean.toJson true else Lean.toJson source)
  | .fault name missing getter =>
    if missing && method != "required" then
      ret (if method == "hasattr" then Lean.toJson false else Lean.toJson "default")
    else throwSignal name getter active

private theorem optional_lookup_never_consumes_non_attribute_errors
    (method name : String) (active getter : Bool) :
    optionalProjection method active (.fault name false getter) =
      throwSignal name getter active := rfl

private def optionalProbe (row : Lean.Json) : Except String Lean.Json := do
  let method ← row.getObjValAs? String "operation"
  let route ← row.getObjValAs? String "route"
  let fallback ← row.getObjValAs? String "fallback"
  let active ← row.getObjValAs? Bool "active"
  if !["required", "default", "hasattr"].contains method ||
      !["value", "attribute", "subclass", "failure"].contains route ||
      !["none", "value", "attribute", "failure"].contains fallback then
    throw "unsupported optional lookup scenario"
  let getter : Lean.Json := .arr #[Lean.toJson "getter", Lean.toJson active]
  let miss (name : String) := LookupSignal.fault name true true
  let initial : LookupSignal := match route with
    | "value" => .found "getter"
    | "attribute" => miss "AttributeError"
    | "subclass" => miss "Absent"
    | _ => .fault "RuntimeError" false true
  let fallbackSignal : LookupSignal := match fallback with
    | "value" => .found "fallback"
    | "attribute" => .fault "Absent" true false
    | _ => .fault "ValueError" false false
  let (events, selected) : List Lean.Json × LookupSignal := match initial with
    | .fault _ true _ =>
      if fallback == "none" then ([getter], initial)
      else ([getter, .arr #[Lean.toJson "fallback", Lean.toJson "name", Lean.toJson active,
        Lean.toJson false]], fallbackSignal)
    | _ => ([getter], initial)
  return .arr #[Lean.toJson events, optionalProjection method active selected, Lean.toJson active]

def optionalAttributeOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM optionalProbe

private inductive FallbackHook where
  | absent | old | fresh
  deriving DecidableEq

private inductive HookEdit where
  | install | remove | keep

private def editedHook (hook : FallbackHook) : HookEdit → FallbackHook
  | .install => .fresh
  | .remove => .absent
  | .keep => hook

private def selectFallback (initial : FallbackHook) (result : String) : FallbackHook :=
  if result == "missing" then initial else .absent

private theorem nonmissing_never_calls_fallback (hook : FallbackHook)
    (result : String) (guard : result ≠ "missing") :
    selectFallback hook result = .absent := by
  simp [selectFallback, guard]

private def stepRead (before : FallbackHook) (edit : HookEdit) (result : String) :
    FallbackHook × FallbackHook :=
  (selectFallback before result, editedHook before edit)

private theorem firstLookupUsesCapturedHook (before : FallbackHook) (edit : HookEdit) :
    (stepRead before edit "missing").1 = before := rfl

private def observeCapturedRead (hook : FallbackHook) (result : String) (first : Bool) :
    List Lean.Json × Lean.Json :=
  let getter : Lean.Json := .arr #[Lean.toJson "getter", Lean.toJson first]
  let ret (label : String) := Lean.toJson ["return", label]
  let fail (name : String) := Lean.toJson ["error", name]
  match hook with
  | .absent =>
    ([getter], if result == "missing" then fail "AttributeError"
      else if result == "failure" then fail "RuntimeError" else ret "property")
  | .old | .fresh =>
    let label := if hook == .old then "old" else "new"
    ([getter, Lean.toJson ["fallback", label, "x"]], ret label)

private def captureProbe (row : Lean.Json) : Except String Lean.Json := do
  let dispatch ← row.getObjValAs? String "dispatch"
  if !["property", "override"].contains dispatch then throw "unknown lookup dispatch"
  let initial := if (← row.getObjValAs? Bool "original") then FallbackHook.old else .absent
  let edit ← match (← row.getObjValAs? String "edit") with
    | "install" => pure HookEdit.install
    | "remove" => pure HookEdit.remove
    | "keep" => pure HookEdit.keep
    | _ => throw "unknown fallback edit"
  let result ← row.getObjValAs? String "result"
  if !["missing", "value", "failure"].contains result then throw "unknown getter result"
  let (captured, current) := stepRead initial edit result
  let (firstTrace, first) := observeCapturedRead captured result true
  let (nextTrace, next) := observeCapturedRead (selectFallback current result) result false
  return .arr #[Lean.toJson (firstTrace ++ nextTrace), Lean.toJson [first, next]]

def fallbackCaptureOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM captureProbe


/-- Stage MATCH_CLASS reads. Optional lookup supplies values or failure; this
    rule does not choose descriptors or recursively evaluate subpatterns. -/
private def patternNames (shape : String) : Option (List String) :=
  match shape with
  | "exact" => some ["x", "y"]
  | "name-subclass" => some ["x", ""]
  | "duplicate" => some ["x", "x"]
  | "empty" | "absent" => some []
  | _ => none

private def stagePatternAttrs (names seen events : List String) (route : String) :
    List String × List String :=
  match names with
  | [] => (events, ["match"])
  | name :: later =>
    if name == "" then (events, ["type", "name"])
    else if seen.contains name then (events, ["type", "duplicate"])
    else
      let next := events ++ [name]
      if name == "x" && route == "missing" then (next, ["miss"])
      else if name == "x" && route == "failure" then (next, ["error", "same"])
      else if name != "x" && route == "compare-later-missing" then (next, ["miss"])
      else if name != "x" && route == "compare-later-error" then (next, ["error", "same"])
      else stagePatternAttrs later (name :: seen) next route

private theorem duplicate_pattern_name_does_not_read (name : String) (later seen trace : List String)
    (route : String) (nonempty : name ≠ "") (seenName : name ∈ seen) :
    stagePatternAttrs (name :: later) seen trace route = (trace, ["type", "duplicate"]) := by
  simp [stagePatternAttrs, nonempty, seenName]

private def finishPatternAttrs (events status : List String) (literal : Bool) (route : String) :
    List String × List String :=
  if literal && (status == ["match"] || status == ["self"]) then
    (if route == "compare-all" then events ++ ["compare"] else events, ["miss"])
  else (events, status)

private theorem successful_batch_runs_literal_after_all_events (events : List String) :
    finishPatternAttrs events ["match"] true "compare-all" =
      (events ++ ["compare"], ["miss"]) := by simp [finishPatternAttrs]

private theorem missing_attribute_prevents_literal_comparison (events : List String)
    (route : String) : finishPatternAttrs events ["miss"] true route = (events, ["miss"]) := rfl

private theorem attribute_error_prevents_literal_comparison (events : List String)
    (route : String) : finishPatternAttrs events ["error", "same"] true route =
      (events, ["error", "same"]) := rfl

/-- The inherited flag comes from the selected physical base at readiness.
    Linearization evidence may disagree and must not rescue or suppress it. -/
private def matchSelfWhenMissing (physicalBase : Bool) (_visibleMro : Bool) (shape : String) : Bool :=
  physicalBase && shape == "absent"

private theorem hidden_physical_base_retains_match_self :
    matchSelfWhenMissing true false "absent" = true := rfl

private theorem absent_trait_is_not_created_by_visible_mro :
    matchSelfWhenMissing false true "absent" = false := rfl

private theorem explicit_empty_args_disables_inherited_match_self
    (visibleMro : Bool) : matchSelfWhenMissing true visibleMro "empty" = false := rfl


private def stageOwnedMatchArgs (route : String) (keywords : List String) :
    List String × List String :=
  let posRoute := if route == "owned-missing" then "missing"
    else if route == "owned-error" then "failure" else "normal"
  let (pos, status) := stagePatternAttrs ["x"] [] ["args"] posRoute
  let released := pos ++ ["release-args"]
  if status == ["match"] then stagePatternAttrs keywords ["x"] released "normal"
  else (released, status)

private theorem retained_tuple_disposed_before_keyword :
    stageOwnedMatchArgs "owned-accept" ["z"] =
      (["args", "x", "release-args", "z"], ["match"]) := rfl

private theorem miss_disposes_without_keyword :
    stageOwnedMatchArgs "owned-missing" ["z"] =
      (["args", "x", "release-args"], ["miss"]) := rfl

private theorem exception_disposes_without_replacement :
    stageOwnedMatchArgs "owned-error" ["z"] =
      (["args", "x", "release-args"], ["error", "same"]) := rfl

private def classPatternProbe (row : Lean.Json) : Except String Lean.Json := do
  let shape ← row.getObjValAs? String "shape"
  let route ← row.getObjValAs? String "route"
  let count ← row.getObjValAs? Nat "positional"
  let kw ← row.getObjValAs? String "keyword"
  let mode ← row.getObjValAs? String "mode"
  let literal ← row.getObjValAs? Bool "literal"
  let admitted ← row.getObjValAs? Bool "admitted"
  if !["exact", "name-subclass", "duplicate", "empty", "absent", "tuple-subclass"].contains shape ||
    !["normal", "missing", "failure", "edit", "compare-all",
      "compare-later-missing", "compare-later-error", "owned-accept", "owned-reject",
      "owned-missing", "owned-error", "owned-keyword"].contains route || count > 3 ||
    !["none", "x", "z"].contains kw || !["ordinary", "int-child", "hidden-int", "hidden-object"].contains mode ||
    (literal && count == 0) || (route.startsWith "compare-" &&
      !(shape == "exact" && mode == "ordinary" && literal && admitted &&
        ((count == 2 && kw == "none") || (count == 1 && kw == "z")))) ||
    (route.startsWith "owned-" &&
      !(shape == "exact" && mode == "ordinary" && admitted && kw == "z" &&
        ((route == "owned-keyword" && count == 0 && !literal) ||
         (route != "owned-keyword" && count == 1 && literal)))) then
    throw "unsupported class pattern scenario"
  let keywords := if kw == "none" then [] else [kw]
  let physical := mode == "int-child" || mode == "hidden-int"
  let visible := mode == "int-child"
  let (events, status) :=
    if !admitted then ([], ["miss"])
    else if count == 0 then stagePatternAttrs keywords [] [] route
    else if route.startsWith "owned-" then stageOwnedMatchArgs route keywords
    else
      match patternNames shape with
      | none => ([], ["type", "tuple"])
      | some names =>
        if matchSelfWhenMissing physical visible shape then
          if count == 1 then
            let (trace, action) := stagePatternAttrs keywords [] [] route
            (trace, if action == ["match"] then ["self"] else action)
          else ([], ["type", "arity"])
        else if count > names.length then ([], ["type", "arity"])
        else stagePatternAttrs (names.take count ++ keywords) [] [] route
  let (trace, result) :=
    if route.startsWith "owned-" && literal && status == ["match"] then
      (events ++ ["compare"], if route == "owned-accept" then ["match"] else ["miss"])
    else finishPatternAttrs events status literal route
  return Lean.toJson [trace, result]

def classPatternOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM classPatternProbe

/-- Class admission controls whether the existing attribute stage can run. -/
private inductive ClassEntry where
  | invalid | miss | fault (source : String) | enter (argsRoute : String)

private def selectClassEntry (operand : String) (exactSubject : Bool)
    (predicate argsRoute : String) : List String × ClassEntry :=
  if operand != "type" then ([], .invalid)
  else if exactSubject then ([], .enter argsRoute)
  else
    match predicate with
    | "yes" => (["instance"], .enter argsRoute)
    | "no" => (["instance"], .miss)
    | "instance-error" => (["instance"], .fault "instance")
    | "truth-yes" => (["instance", "bool"], .enter argsRoute)
    | "truth-no" => (["instance", "bool"], .miss)
    | "truth-edit" => (["instance", "bool"], .enter "fallback")
    | _ => (["instance", "bool"], .fault "bool")

private theorem non_type_skips_instance_protocol (operand predicate argsRoute : String)
    (exactSubject : Bool) (notType : operand ≠ "type") :
    selectClassEntry operand exactSubject predicate argsRoute = ([], .invalid) := by
  simp [selectClassEntry, notType]

private def collectClassEntry (trace : List String) (entry : ClassEntry)
    (form : String) : List String × List String :=
  let finish (prior : List String) (names : List String) :=
    stagePatternAttrs names [] prior "normal"
  match entry with
  | .invalid => (trace, ["type", "operand"])
  | .miss => (trace, ["miss"])
  | .fault source => (trace, ["error", source, "same"])
  | .enter argsRoute =>
    if form == "empty" then finish trace []
    else if form == "keyword" then finish trace ["x"]
    else
      let afterArgs := trace ++ ["args"]
      match argsRoute with
      | "value" => finish afterArgs ["x"]
      | "bad-tuple" => (afterArgs, ["type", "tuple"])
      | "error" => (afterArgs, ["error", "args", "same"])
      | "fallback" => finish (afterArgs ++ ["fallback"]) ["x"]
      | "fallback-error" => (afterArgs ++ ["fallback"], ["error", "fallback", "same"])
      | _ => (afterArgs ++ ["fallback"], ["type", "arity"])

private theorem kw_only_class_pattern_never_reads_match_args (tr : List String) (arg : String) :
    collectClassEntry tr (.enter arg) "keyword" = (tr ++ ["x"], ["match"]) := rfl

private def classAdmissionProbe (row : Lean.Json) : Except String Lean.Json := do
  let operand ← row.getObjValAs? String "operand"
  let exactSubject ← row.getObjValAs? Bool "exact_subject"
  let predicate ← row.getObjValAs? String "predicate"
  let argsRoute ← row.getObjValAs? String "args"
  let form ← row.getObjValAs? String "form"
  if !["type", "tuple", "pretender"].contains operand ||
    !["yes", "no", "instance-error", "truth-yes", "truth-no", "truth-edit",
      "truth-error"].contains predicate ||
    !["value", "bad-tuple", "error", "fallback", "fallback-error", "missing"].contains argsRoute ||
    !["empty", "keyword", "positional"].contains form ||
    (exactSubject && operand != "type") then throw "unsupported class admission scenario"
  let (trace, entry) := selectClassEntry operand exactSubject predicate argsRoute
  let (events, outcome) := collectClassEntry trace entry form
  return Lean.toJson [events, outcome]

def classAdmissionOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM classAdmissionProbe

end MoltPython.Spec

namespace MoltPython.Spec
open Lean

namespace AttributeRetirement

inductive Change where
  | delete | replace
  deriving DecidableEq

private def nextFallback (change : Change) (fallbackChanged : Bool) : Option FallbackHook :=
  if change == .replace then none
  else some (editedHook .old (if fallbackChanged then .install else .keep))

private theorem deletion_and_rebinding_visible_on_next_access :
    nextFallback .delete true = some .fresh ∧ nextFallback .replace true = none :=
  ⟨rfl, rfl⟩

private def hookOutcome (hook : FallbackHook) : String × String :=
  if hook == .fresh then ("new-result", "new-fallback")
  else ("fallback-result", "fallback")

private def value (result : String) : Json := toJson ["value", result]

private def probe (row : Json) : Except String Json := do
  let change : Change ← match ← row.getObjValAs? String "change" with
    | "delete" => pure .delete
    | "replace" => pure .replace
    | _ => throw "unknown getattribute change"
  let result ← row.getObjValAs? String "result"
  unless ["success", "missing", "error"].contains result do
    throw "unknown getattribute outcome"
  let fallbackChanged ← row.getObjValAs? Bool "fallback_change"
  let captured := selectFallback .old result
  let trace := ["bind", "call", "retire"]
  let (first, events) :=
    if captured == .absent then
      (if result == "success" then value "first-result"
       else .arr #[toJson "error", toJson "LookupError", toJson true], trace)
    else
      let (valueStr, event) := hookOutcome captured
      (value valueStr, trace ++ [event])
  let (next, event) := match nextFallback change fallbackChanged with
    | none => ("replacement-result", "replacement")
    | some hook => hookOutcome hook
  return .arr #[first, toJson events, value next, toJson [event]]

end AttributeRetirement

def attributeRetirementOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM AttributeRetirement.probe
end MoltPython.Spec

namespace MoltPython.Spec
open Lean

namespace MetaclassSnapshot

private def classResult (kind : DescriptorKind) (classHit : Bool) (label : String) :
    Json × List Json :=
  let localKind := if classHit then DescriptorKind.plain else .absent
  let plan := classSelect kind localKind "class"
  match plan with
  | .raw _ _ => (toJson ["value", "class-value"], [])
  | .invoke _ _ => (toJson ["value", label],
      [.arr #[toJson "get", toJson label, toJson true, toJson true]])
  | _ => (.arr #[toJson "error", toJson "AttributeError", toJson false], [])

private theorem no_namespace_hit_uses_retained_nondata_descriptor :
    (classResult .nondata false "old").1 = toJson ["value", "old"] := rfl

private theorem a_real_class_hit_beats_retained_nondata_descriptor :
    (classResult .nondata true "old").1 = toJson ["value", "class-value"] := rfl

private def probe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  unless 12 ≤ minor && minor ≤ 15 do throw "unsupported Python minor"
  let kind : DescriptorKind ← match ← row.getObjValAs? String "kind" with
    | "absent" => pure .absent
    | "nondata" => pure .nondata
    | "data" => pure .setData
    | _ => throw "unknown metaclass descriptor fixture"
  let action ← row.getObjValAs? String "action"
  unless ["delete", "replace"].contains action do throw "unknown metaclass edit"
  let equality ← row.getObjValAs? String "equality"
  unless ["miss", "hit", "raise"].contains equality do throw "unknown class equality outcome"
  let compares := !kind.isReadData
  let classHit := compares && equality == "hit"
  let trace := if compares then [toJson ["class-eq", equality]] else []
  let (first, accesses) := classResult kind classHit "old"
  let (nextKind, nextLabel) :=
    if !compares then (kind, "old")
    else if action == "replace" then (DescriptorKind.nondata, "new") else (.absent, "new")
  -- 3.12 retains the successful equality result for the second lookup in
  -- this exact namespace; this is not a general cache policy.
  let (second, nextTrace) := classResult nextKind (minor == 12 && classHit) nextLabel
  return .arr #[first, toJson (trace ++ accesses), second, toJson nextTrace]

end MetaclassSnapshot

def metaclassSnapshotOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM MetaclassSnapshot.probe
end MoltPython.Spec
