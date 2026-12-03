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
  | leafSet (keys : List String)

private def validClasses : List String :=
  ["ValueError", "TypeError", "KeyboardInterrupt", "GeneratorExit", "Exception",
   "BaseException", "ExceptionGroup", "BaseExceptionGroup"]

private def matchesTree (fuel : Nat) (matcher : Matcher) (value : ExceptionTree) : Bool :=
  match matcher with
  | .predicate key => value.label == key
  | .leafSet keys => match value with
    | .leaf id => keys.contains id
    | .group .. => false
  | .kind "Exception" => ordinary fuel value
  | .kind "BaseException" => true
  | .kind key =>
    match value with
    | .leaf id => leafKind id == some key
    | .group .. => key == "BaseExceptionGroup" || key == groupType fuel value

private def matchedObservation (matcher : Matcher) (value : ExceptionTree) : List String :=
  match matcher with
  | .predicate _ => [value.label]
  | .kind _ | .leafSet _ => []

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

/-! Note copying only on freshly derived subsets. Reuse the partition tree,
not a second selection algorithm. The input describes the existing
attribute/sequence protocol observation, not a Python object model. -/
private inductive GroupNotes where
  | absent | nonSequence | list | tuple | text | sequence | empty
  | getterError | iterationError | setterError

private def noteShape : String → Except String GroupNotes
  | "absent" => pure .absent
  | "iter-only" => pure .nonSequence
  | "list" => pure .list
  | "tuple" => pure .tuple
  | "text" => pure .text
  | "sequence" => pure .sequence
  | "empty" => pure .empty
  | "getter-error" => pure .getterError
  | "iteration-error" => pure .iterationError
  | "setter-error" => pure .setterError
  | _ => throw "unknown group note source"

private def copyGroupNotes (notes : GroupNotes) : List String × Option String :=
  match notes with
  | .absent | .nonSequence => (["get"], some "unchanged")
  | .list | .tuple => (["get", "set"], some "fresh/same-element")
  | .text => (["get", "set"], some "fresh/text-items")
  | .empty => (["get", "set"], some "fresh/empty")
  | .sequence => (["get", "iter", "length", "set"], some "fresh/same-element")
  | .getterError => (["get"], none)
  | .iterationError => (["get", "iter"], none)
  | .setterError => (["get", "set"], none)

private def observeDerived (notes : GroupNotes) :
    Option ExceptionTree → List String × Option String
  | none => ([], some "absent")
  | some (.leaf _) => ([], some "leaf")
  | some (.group _ true _) => ([], some "original")
  | some (.group _ false children) =>
    let (callbacks, result) := copyGroupNotes notes
    let first := children.head?.map (fun x => (leafKind x.label).getD x.label)
    (("derive-" ++ first.getD "empty") :: callbacks, result)

private theorem matched_group_keeps_notes_without_lookup (name : String)
    (members : List ExceptionTree) (notes : GroupNotes) :
    observeDerived notes (some (.group name true members)) = ([], some "original") := rfl

private theorem notes_read_failure_never_requests_copy :
    copyGroupNotes .getterError = (["get"], none) := rfl

private theorem arbitrary_iterable_does_not_copy :
    copyGroupNotes .nonSequence = (["get"], some "unchanged") := rfl

private def probeGroupNotes (row : Lean.Json) : Except String Lean.Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let action ← row.getObjValAs? String "action"
  if action != "split" && action != "subgroup" then throw "unknown group operation"
  let selector ← row.getObjValAs? String "selector"
  if !["ValueError", "Exception", "KeyboardInterrupt"].contains selector then
    throw "unknown group note selector"
  let notes ← row.getObjValAs? String "source" >>= noteShape
  let input := ExceptionTree.group "source" true [.leaf "v0", .leaf "t0"]
  let (matched, rest, _) := partitionTree 16 (.kind selector) input
  let (first, m) := observeDerived notes matched
  let failure := ["raise", "RuntimeError", "same-exception"]
  let (events, result) := match m with
    | none => (first, failure)
    | some left =>
      if action == "subgroup" then (first, ["return", left])
      else
        let (second, r) := observeDerived notes rest
        (first ++ second, r.map (fun right => ["return", left, right]) |>.getD failure)
  return Lean.Json.arr #[Lean.toJson events, Lean.toJson result]

def exceptionGroupNotesOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeGroupNotes

/-! Bounded ordered except-star custody. Naked reraises and the residual
project back into the original tree. Explicit subgroup raises are new
branches because raising adds traceback; they are not projected back. -/

private inductive HandlerOutcome where
  | handled | naked | explicit | new
  deriving DecidableEq

private def HandlerOutcome.parse : String → Except String HandlerOutcome
  | "handle" => pure .handled
  | "bare" => pure .naked
  | "explicit" => pure .explicit
  | "new" => pure .new
  | _ => throw "unmodeled except-star outcome"

private def partitionMaybe (key : String) : Option ExceptionTree → Option ExceptionTree × Option ExceptionTree
  | none => (none, none)
  | some t =>
    let (hit, rest, _) := partitionTree 16 (.kind key) t
    (hit, rest)

private abbrev RaisedBranch := ExceptionTree × List Nat

private def newRaisedBranch (index : Nat) (outcome : HandlerOutcome) (subset : ExceptionTree) :
    Option RaisedBranch :=
  match outcome with
  | .handled | .naked => none
  | .explicit => some (subset, [index])
  | .new => some (.leaf ("new" ++ toString index), [])

private theorem naked_reraise_does_not_create_new_branch (index : Nat) (t : ExceptionTree) :
    newRaisedBranch index .naked t = none := rfl

private def originalLabels (outcome : HandlerOutcome) (subset : ExceptionTree) : List String :=
  if outcome == .naked then labels 16 subset else []

private def reintegrationShape : Nat → ExceptionTree → List Nat → Lean.Json
  | 0, _, _ => Lean.Json.null
  | _ + 1, .leaf id, _ => Lean.toJson id
  | fuel + 1, value@(.group name _ members), explicit =>
    let fields := [("name", Lean.toJson name), ("kind", Lean.toJson (groupType (fuel + 1) value)),
      ("items", Lean.toJson (members.map (fun x => reintegrationShape fuel x [])))]
    Lean.Json.mkObj (if name == "root" then fields ++ [("explicit", Lean.toJson explicit)] else fields)

private def finalRaisedShape : List RaisedBranch → Lean.Json
  | [] => Lean.Json.null
  | [(branch, explicit)] => reintegrationShape 16 branch explicit
  | branches =>
    let wrapper := ExceptionTree.group "" false (branches.map Prod.fst)
    Lean.Json.mkObj [("name", Lean.toJson ""), ("kind", Lean.toJson (groupType 17 wrapper)),
      ("items", Lean.toJson (branches.map (fun (branch, index) => reintegrationShape 16 branch index)))]

private def probeExceptionReintegration (row : Lean.Json) : Except String Lean.Json := do
  let order ← row.getObjValAs? String "order"
  let keys ← match order with
    | "vt" => pure ("ValueError", "TypeError")
    | "tv" => pure ("TypeError", "ValueError")
    | _ => throw "unmodeled handler class order"
  let nested ← row.getObjValAs? Bool "nested"
  let unmatched ← row.getObjValAs? Bool "unmatched"
  let choices ← row.getObjValAs? (List String) "actions" >>= List.mapM HandlerOutcome.parse
  let [a, b] := choices | throw "expected two handler outcomes"
  let members : List ExceptionTree :=
    if nested then [.leaf "v0", .group "inner" true [.leaf "t0", .leaf "v1"]]
    else [.leaf "v0", .leaf "t0", .leaf "v1"]
  let root := ExceptionTree.group "root" true (members ++ if unmatched then [.leaf "k0"] else [])
  let (hit0, rest0) := partitionMaybe keys.1 (some root)
  let (hit1, rest1) := partitionMaybe keys.2 rest0
  let some hit0 := hit0 | throw "expected first subset"
  let some hit1 := hit1 | throw "expected second subset"
  let kept := originalLabels a hit0 ++ originalLabels b hit1 ++ (rest1.map (labels 16)).getD []
  let (residual, _, _) := partitionTree 16 (.leafSet kept) root
  let result := (newRaisedBranch 0 a hit0).toList ++ (newRaisedBranch 1 b hit1).toList ++
    (residual.map (fun t => (t, []))).toList
  return Lean.Json.mkObj [
    ("handlers", Lean.toJson [reintegrationShape 16 hit0 [], reintegrationShape 16 hit1 []]),
    ("final", finalRaisedShape result)]

def exceptionReintegrationOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeExceptionReintegration

private inductive NakedSelector where
  | hit | miss | reject

private def NakedSelector.parse : String → Except String NakedSelector
  | "hit" => pure .hit
  | "miss" => pure .miss
  | "reject" => pure .reject
  | _ => throw "unmodeled naked except-star selector"

private def nakedLeaf (kind label : String) (original replacement : Bool)
    (context : Option String) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson kind, Lean.toJson label, Lean.toJson original,
    Lean.toJson replacement, Lean.toJson context]

private def nakedWrapper (ordinary : Bool) (leaf : Lean.Json) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson (if ordinary then "ExceptionGroup" else "BaseExceptionGroup"),
     Lean.toJson "", Lean.Json.arr #[leaf], Lean.toJson true]

private def nakedOutcome (ordinary : Bool) (selector : NakedSelector) (action : HandlerOutcome) :
    Lean.Json × Lean.Json :=
  let leaf := nakedLeaf (if ordinary then "ValueError" else "KeyboardInterrupt") "leaf" true false none
  match selector with
  | .miss => (Lean.Json.null, leaf)
  | .reject =>
    (Lean.Json.null, nakedLeaf "TypeError"
      "catching ExceptionGroup with except* is not allowed. Use except instead." false false (some "original"))
  | .hit =>
    let wrapped := nakedWrapper ordinary leaf
    (wrapped, match action with
      | .handled => Lean.Json.null
      | .naked | .explicit => wrapped
      | .new => nakedLeaf "RuntimeError" "new" false true (some "handler"))

private theorem missed_naked_selector_preserves_original (ordinary : Bool) (action : HandlerOutcome) :
    (nakedOutcome ordinary .miss action).2 =
      nakedLeaf (if ordinary then "ValueError" else "KeyboardInterrupt") "leaf" true false none := rfl

private def probeNakedException (row : Lean.Json) : Except String Lean.Json := do
  let kind ← row.getObjValAs? String "kind"
  if kind != "ordinary" && kind != "base" then throw "unmodeled naked exception kind"
  let selector ← row.getObjValAs? String "selector" >>= NakedSelector.parse
  let action ← row.getObjValAs? String "action" >>= HandlerOutcome.parse
  let (seen, raised) := nakedOutcome (kind == "ordinary") selector action
  return Lean.Json.arr #[seen, raised]

def nakedExceptionOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeNakedException


/-! Partial except-star matching is a virtual split, not a second recursive
partition authority. The admitted override delegates to the existing fold;
we observe the dispatch boundary, result validation, and active exception. -/

private inductive SplitReply where
  | pair | extra | short | list | tupleSubclass | raised

private def SplitReply.parse : String → Except String SplitReply
  | "normal" => pure .pair
  | "three" => pure .extra
  | "one" => pure .short
  | "list" => pure .list
  | "tuple-subclass" => pure .tupleSubclass
  | "raise" => pure .raised
  | _ => throw "unmodeled except-star split reply"

private def dispatchError (kind message : String) (same : Bool) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson "error", Lean.toJson kind, Lean.toJson message,
    Lean.toJson same, Lean.toJson true]

private def handlerObservation (group : ExceptionTree) (same : Bool) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson "handler", Lean.toJson same, Lean.toJson true,
    Lean.toJson ((labels 16 group).drop 1)]

private def splitDispatch (selector : String) (reply : SplitReply) (root : ExceptionTree) :
    List Lean.Json :=
  if matchesTree 16 (.kind selector) root then [handlerObservation root true]
  else
    let call := Lean.Json.arr #[Lean.toJson "split", Lean.toJson selector, Lean.toJson true]
    call :: match reply with
    | .short => [dispatchError "TypeError" "ObservedGroup.split must return a 2-tuple, got tuple of size 1" false]
    | .list => [dispatchError "TypeError" "ObservedGroup.split must return a tuple, not list" false]
    | .tupleSubclass => [dispatchError "TypeError" "ObservedGroup.split must return a tuple, not SplitTuple" false]
    | .raised => [dispatchError "LookupError" "split marker" true]
    | .pair | .extra =>
      let (yes, no, _) := partitionTree 16 (.kind selector) root
      (yes.map (fun hit => handlerObservation hit false)).toList ++
        (no.map (fun rest =>
          Lean.Json.arr #[Lean.toJson "rest", Lean.toJson (groupType 16 rest),
            Lean.toJson rest.label, Lean.toJson ((labels 16 rest).drop 1), Lean.toJson false])).toList

private theorem full_match_suppresses_virtual_split
    (selector : String) (reply : SplitReply) (root : ExceptionTree)
    (h : matchesTree 16 (.kind selector) root = true) :
    splitDispatch selector reply root = [handlerObservation root true] := by
  simp [splitDispatch, h]

private theorem excess_split_items_are_not_observed (selector : String) (root : ExceptionTree) :
    splitDispatch selector .extra root = splitDispatch selector .pair root := rfl

private def probeSplitDispatch (row : Lean.Json) : Except String Lean.Json := do
  let selector ← row.getObjValAs? String "selector"
  if !["ValueError", "TypeError", "Exception", "BaseException"].contains selector then
    throw "unmodeled dispatch selector"
  let reply ← row.getObjValAs? String "mode" >>= SplitReply.parse
  let root := ExceptionTree.group "outer" true [.leaf "t0", .leaf "v0"]
  return Lean.toJson (splitDispatch selector reply root)

def splitDispatchOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeSplitDispatch


/-! Selectors are evaluated independently of the residual tree. The most
recent matched subgroup is the active exception until another handler matches. -/

private def leafLabels : Nat → ExceptionTree → List String
  | 0, _ => []
  | _ + 1, .leaf id => [id]
  | fuel + 1, .group _ _ children => children.flatMap (leafLabels fuel)

private inductive SelectorReply where
  | valid (key : String)
  | rejected (kind diagnostic : String) (identityPreserved : Bool)

private def nextSelector (active : String) (reply : SelectorReply) (rest : Option ExceptionTree) :
    List Lean.Json :=
  let evaluated := Lean.Json.arr #[Lean.toJson "selector", Lean.toJson (1 : Nat), Lean.toJson active]
  evaluated :: match reply with
  | .rejected kind diagnostic same =>
    [Lean.Json.arr #[Lean.toJson "error", Lean.toJson kind, Lean.toJson diagnostic,
      Lean.toJson same, Lean.toJson active]]
  | .valid key =>
    let (hit, remainder) := partitionMaybe key rest
    let describe := fun identity tree =>
      Lean.Json.arr #[Lean.toJson identity, Lean.toJson (leafLabels 16 tree)]
    (hit.map (fun tree => Lean.Json.arr #[Lean.toJson "handler", Lean.toJson (1 : Nat),
                                         Lean.toJson true, Lean.toJson (leafLabels 16 tree)])).toList ++
    (remainder.map (describe "residual")).toList

private theorem exhausted_selectors_still_validate
    (active kind diagnostic : String) (same : Bool) :
    (nextSelector active (.rejected kind diagnostic same) none).length = 2 := rfl

private theorem matched_active_identity_is_reported_after_exhaustion
    (active : String) (key : String) :
    nextSelector active (.valid key) none =
      [Lean.Json.arr #[Lean.toJson "selector", Lean.toJson (1 : Nat), Lean.toJson active]] := rfl

private def probeSelectorCustody (row : Lean.Json) : Except String Lean.Json := do
  let v := ExceptionTree.leaf "v0"
  let t := ExceptionTree.leaf "t0"
  let root ← match (← row.getObjValAs? String "root") with
    | "naked" => pure v
    | "flat" => pure (.group "root" true [v, t])
    | "nested" => pure (.group "root" true [v, .group "inner" true [t]])
    | _ => throw "unmodeled selector initial tree"
  let key ← match (← row.getObjValAs? String "first") with
    | "miss" => pure "KeyError"
    | "whole" => pure "Exception"
    | "partial" => pure "ValueError"
    | _ => throw "unmodeled initial selector"
  let reply ← match (← row.getObjValAs? String "later") with
    | "value" => pure (.valid "ValueError")
    | "type" => pure (.valid "TypeError")
    | "all" => pure (.valid "Exception")
    | "miss" => pure (.valid "KeyError")
    | "number" => pure (.rejected "TypeError"
        "catching classes that do not inherit from BaseException is not allowed" false)
    | "group" => pure (.rejected "TypeError"
        "catching ExceptionGroup with except* is not allowed. Use except instead." false)
    | "raise" => pure (.rejected "LookupError" "selector marker" true)
    | _ => throw "unmodeled later selector"
  let (hit, remainder) := partitionMaybe key (some root)
  let active := match hit with
    | some (.group _ true _) => "original"
    | some _ => "first"
    | none => "original"
  let selected := (hit.map (fun tree =>
    Lean.Json.arr #[Lean.toJson "handler", Lean.toJson (0 : Nat), Lean.toJson true,
      Lean.toJson (leafLabels 16 tree)])).toList
  let before := Lean.Json.arr #[Lean.toJson "selector", Lean.toJson (0 : Nat), Lean.toJson "original"]
  return Lean.toJson ([before] ++ selected ++ nextSelector active reply remainder)

def selectorCustodyOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeSelectorCustody

end MoltPython.Spec
