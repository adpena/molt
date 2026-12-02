import Lean.Data.Json

/-! Built-in exception group partitioning with whole-subtree matches. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive ExceptionTree where
  | leaf (id : String)
  | group (name : String) (original : Bool) (members : List ExceptionTree)

private def leafKind : String → Option String
  | "v0" | "v1" => some "ValueError"
  | "t0" => some "TypeError"
  | "k0" => some "KeyboardInterrupt"
  | "e0" => some "GeneratorExit"
  | _ => none

private def parseTree : Nat → Lean.Json → Except String ExceptionTree
  | 0, _ => throw "exception tree exceeded supported depth"
  | fuel + 1, row => do
    match row.getStr? with
    | .ok id =>
      if (leafKind id).isSome then pure (.leaf id) else throw "unknown exception leaf"
    | .error _ =>
      let label ← row.getObjValAs? String "name"
      let children ← row.getObjValAs? (List Lean.Json) "items"
      if label.isEmpty || children.isEmpty then throw "expected named, nonempty exception group"
      return .group label true (← children.mapM (parseTree fuel))

private def ExceptionTree.label : ExceptionTree → String
  | .leaf id | .group id _ _ => id

private def labels : Nat → ExceptionTree → List String
  | 0, _ => []
  | _ + 1, .leaf id => [id]
  | fuel + 1, .group name _ members => name :: members.flatMap (labels fuel)

private def ordinary : Nat → ExceptionTree → Bool
  | 0, _ => false
  | _ + 1, .leaf id => id != "k0" && id != "e0"
  | fuel + 1, .group _ _ members => members.all (ordinary fuel)

private def groupType (fuel : Nat) (value : ExceptionTree) : String :=
  if ordinary fuel value then "ExceptionGroup" else "BaseExceptionGroup"

private inductive Matcher where
  | kind (key : String)
  | predicate (key : String)

private def validClasses : List String :=
  ["ValueError", "TypeError", "KeyboardInterrupt", "GeneratorExit", "Exception",
   "BaseException", "ExceptionGroup", "BaseExceptionGroup"]

private def matchesTree (fuel : Nat) (matcher : Matcher) (value : ExceptionTree) : Bool :=
  match matcher with
  | .predicate key => value.label == key
  | .kind "Exception" => ordinary fuel value
  | .kind "BaseException" => true
  | .kind key =>
    match value with
    | .leaf id => leafKind id == some key
    | .group .. => key == "BaseExceptionGroup" || key == groupType fuel value

private def matchedObservation (matcher : Matcher) (value : ExceptionTree) : List String :=
  match matcher with
  | .predicate _ => [value.label]
  | .kind _ => []

private def deriveTree (name : String) : List ExceptionTree → Option ExceptionTree
  | [] => none
  | nodes => some (.group name false nodes)

private theorem no_empty_derived_group (name : String) : deriveTree name [] = none := rfl

private abbrev PartitionResult := Option ExceptionTree × Option ExceptionTree × List String

private def partitionTree : Nat → Matcher → ExceptionTree → PartitionResult
  | 0, _, _ => (none, none, [])
  | fuel + 1, matcher, value =>
    let before := matchedObservation matcher value
    if matchesTree (fuel + 1) matcher value then (some value, none, before)
    else match value with
    | .leaf _ => (none, some value, before)
    | .group name _ members =>
      let splits := members.map (partitionTree fuel matcher)
      (deriveTree name (splits.filterMap (fun r => r.1)),
       deriveTree name (splits.filterMap (fun r => r.2.1)),
       before ++ splits.flatMap (fun r => r.2.2))

private theorem matching_whole_group_skips_children
    (fuel : Nat) (matcher : Matcher) (group : ExceptionTree)
    (h : matchesTree (fuel + 1) matcher group = true) :
    partitionTree (fuel + 1) matcher group = (some group, none, matchedObservation matcher group) := by
  simp [partitionTree, h]

private def describeTree : Nat → ExceptionTree → Lean.Json
  | 0, _ => Lean.Json.null
  | _ + 1, .leaf id => Lean.toJson id
  | fuel + 1, value@(.group name same members) =>
    Lean.Json.mkObj [("name", Lean.toJson name), ("kind", Lean.toJson (groupType (fuel + 1) value)),
      ("same", Lean.toJson same), ("items", Lean.toJson (members.map (describeTree fuel)))]

private def probeExceptionGroup (row : Lean.Json) : Except String Lean.Json := do
  let source ← row.getObjVal? "tree"
  let tree ← parseTree 16 source
  match tree with
  | .leaf _ => throw "partition requires a group root"
  | .group .. => pure ()
  let ids := labels 16 tree
  if ids.eraseDups.length != ids.length then throw "exception tree labels must be unique"
  let operation ← row.getObjValAs? String "operation"
  if operation != "split" && operation != "subgroup" then throw "unmodeled partition operation"
  let mode ← row.getObjValAs? String "mode"
  let target ← row.getObjValAs? String "match"
  let matcher ←
    if mode == "predicate" && !target.isEmpty then pure (Matcher.predicate target)
    else if mode == "class" && validClasses.contains target then pure (Matcher.kind target)
    else throw "unmodeled exception-group selector"
  let (matchTree, restTree, effects) := partitionTree 16 matcher tree
  let render := fun t => (t.map (describeTree 16)).getD Lean.Json.null
  return Lean.Json.mkObj [
    ("matched", render matchTree), ("rest", if operation == "split" then render restTree else Lean.Json.null),
    ("events", Lean.toJson effects)]

def exceptionGroupOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeExceptionGroup

end MoltPython.Spec
