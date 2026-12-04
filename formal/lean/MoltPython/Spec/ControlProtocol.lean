import Lean.Data.Json
import MoltPython.Spec.CellStore
import MoltPython.Spec.StatementExit

namespace MoltPython.Spec

open Lean

private abbrev Token := StatementExit String String

private def decode (j : Json) : Except String Token := do
  let kind ← j.getObjValAs? String "kind"
  match kind with
  | "fallthrough" => return .fallthrough
  | "return" => return .returnValue (← j.getObjValAs? String "payload")
  | "raise" => return .raiseException (← j.getObjValAs? String "payload")
  | "break" => return .breakLoop
  | "continue" => return .continueLoop
  | "diverge" => return .diverge
  | _ => throw "unmodeled statement exit"

private def encode : Token → Json
  | .fallthrough => Json.mkObj [("kind", toJson "fallthrough")]
  | .returnValue v => Json.mkObj [("kind", toJson "return"), ("payload", toJson v)]
  | .raiseException e => Json.mkObj [("kind", toJson "raise"), ("payload", toJson e)]
  | .breakLoop => Json.mkObj [("kind", toJson "break")]
  | .continueLoop => Json.mkObj [("kind", toJson "continue")]
  | .diverge => Json.mkObj [("kind", toJson "diverge")]

def finallyOutputs (inputs : List (Json × Json)) : Except String (List Json) :=
  inputs.mapM fun (p, c) => do
    let pending ← decode p
    let cleanup ← decode c
    let (entered, outcome) := observeFinally pending fun _ => cleanup
    return Json.mkObj [("cleanup_entered", toJson entered), ("outcome", encode outcome)]

private abbrev LinkedException := ExceptionLinks String

private def encodeException (e : LinkedException) : Json :=
  Json.mkObj [("identity", toJson e.identity), ("context", toJson e.context),
    ("cause", toJson e.cause), ("suppressed", toJson e.suppressed)]

/-- The probe makes a repeated explicit raise through either lowering. A
    handler graph is finite and has one row per owner. Missing leaves have no
    context. Local/callee selection is preserved in the audit input. -/
def repeatedRaiseOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun input => do
    let minor ← input.getObjValAs? Nat "minor"
    if !([12, 13, 14, 15] : List Nat).contains minor then
      throw "unsupported semantic raise minor"
    let placement ← input.getObjValAs? String "placement"
    let id ← input.getObjValAs? String "identity"
    let active ← if placement == "resumed" then do
      if (input.getObjVal? "active").isOk then
        throw "resumed raise cannot supply active directly"
      let activation ← input.getObjVal? "activation"
      let owned ← activation.getObjValAs? (List String) "owned"
      let caller ← activation.getObjValAs? (Option String) "caller"
      if owned.contains "" || caller == some "" then
        throw "invalid resumed handler identity"
      pure (RunningHandlers.resume owned caller).observe
    else if placement == "local" || placement == "callee" then do
      if (input.getObjVal? "activation").isOk then
        throw "activation requires resumed placement"
      input.getObjValAs? (Option String) "active"
    else throw "unknown semantic raise placement"
    let graph ← input.getObjValAs? (ContextGraph String) "graph"
    let owners := graph.map Prod.fst
    if id.isEmpty || active == some "" ||
        owners.contains "" || owners.length != owners.eraseDups.length then
      throw "invalid exception graph owner"
    if graph.any (fun entry => entry.2 == some "") then
      throw "invalid context identity"
    let mode ← match ← input.getObjValAs? String "mode" with
      | "implicit" => pure RaiseCause.implicit
      | "suppress" => pure RaiseCause.suppress
      | _ => throw "unmodeled repeated cause"
    let current : LinkedException := ⟨id, graph.read id, none, false⟩
    let (chosen, cut) := current.repeat active graph mode
    let restored := (RunningHandlers.resume [chosen.identity] active).leave.bind
      RunningHandlers.observe
    return Json.mkObj [("exception", encodeException chosen),
      ("cut", toJson cut), ("restored", toJson restored)]

/-- Controlled try/finally observations using the existing statement-exit
rule. Optional identities name an outer handled exception and a fresh
exception raised from the try body. -/
def finallyExceptionOutputs (inputs : List Json) : Except String (List Json) := do
  inputs.mapM fun input => do
    let ambientId ← input.getObjValAs? (Option String) "ambient"
    let pendingId ← input.getObjValAs? (Option String) "pending"
    if pendingId.isSome && pendingId == ambientId then throw "pending exception must be distinct"
    let ambient := ambientId.map fun identity => ExceptionLinks.fresh identity none .implicit
    let pending : StatementExit Unit LinkedException :=
      match pendingId with
      | some identity => .raiseException (ExceptionLinks.fresh identity ambient .implicit)
      | none => .fallthrough
    let active := activeFinally pending ambient
    let action ← input.getObjVal? "cleanup"
    let kind ← action.getObjValAs? String "kind"
    let cleanup : Option LinkedException → StatementExit Unit LinkedException ← match kind with
      | "normal" => pure fun _ => .fallthrough
      | "reraise" =>
        if active.isNone then throw "bare re-raise without an active exception is outside this probe"
        else pure fun current => current.map StatementExit.raiseException |>.getD .fallthrough
      | "raise" => do
        let identity ← action.getObjValAs? String "identity"
        if some identity == pendingId || some identity == ambientId then
          throw "replacement exception must be fresh"
        let mode ← action.getObjValAs? String "cause_mode"
        let cause ← match mode with
          | "implicit" => pure RaiseCause.implicit
          | "suppress" => pure RaiseCause.suppress
          | "explicit" => do
            let cause ← action.getObjValAs? String "cause"
            if cause == identity then throw "self-cause is outside this probe"
            pure (RaiseCause.explicit cause)
          | _ => throw "unmodeled exception cause mode"
        pure fun current => .raiseException (ExceptionLinks.fresh identity current cause)
      | _ => throw "unmodeled finally exception action"
    let (entered, outcome) := observeFinallyWithActive pending ambient cleanup
    let raised := match outcome with
      | .raiseException e => some (encodeException e)
      | _ => none
    return Json.mkObj [("cleanup_entered", toJson entered),
      ("active", toJson (active.map (·.identity))), ("exception", toJson raised)]

/-- The observer supplies an already admitted callback failure. Scheduling
eligibility belongs to the custody model, not this exception adapter. -/
private def finallyObservedError (pending : LinkedException) (supplied : String) :
    StatementExit Unit LinkedException :=
  let body := StatementExit.raiseException pending
  (observeFinallyWithActive body none fun active =>
    .raiseException (ExceptionLinks.fresh supplied active .implicit)).2

private theorem finally_observed_error_links_original (pending : LinkedException)
    (supplied : String) :
    finallyObservedError pending supplied =
      .raiseException (ExceptionLinks.fresh supplied (some pending) .implicit) := rfl

def deliveredFinallyOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun row => do
    let id ← row.getObjValAs? String "pending"
    let explicit ← row.getObjValAs? (Option String) "explicit"
    let delivered ← row.getObjValAs? (Option String) "delivered"
    if explicit.isSome && delivered.isSome then
      throw "competing final errors not covered by the observer fixture"
    let pending := ExceptionLinks.fresh id none .implicit
    let replacement := explicit.or delivered
    if replacement == some id then throw "replacement identity must be fresh"
    let outcome : StatementExit Unit LinkedException := match replacement with
      | some supplied => finallyObservedError pending supplied
      | none => finishFinally (.raiseException pending) (fun _ => .fallthrough)
    match outcome with
    | .raiseException e => return encodeException e
    | _ => throw "modeled observer did not propagate an error"

private inductive ActivationPhase where
  | suspended (owned : List LinkedException)
  | running (handlers : RunningHandlers LinkedException)
  | finished

/-- A single activation trace. Exception identities are fresh symbolic names;
only the local handled stack survives a suspend event. -/
def handledActivationOutputs (inputs : List (List Json)) : Except String (List Json) :=
  inputs.mapM fun actions => do
    let mut phase := ActivationPhase.suspended []
    let mut identities : List String := []
    let mut observations : Array (Option Json) := #[]
    for action in actions do
      let event ← action.getObjValAs? String "event"
      match phase, event with
      | .suspended owned, "resume" =>
        let caller ← action.getObjValAs? (Option String) "caller"
        if let some identity := caller then
          if identities.contains identity then throw "caller probe identity must be fresh"
          identities := identity :: identities
        phase := .running (RunningHandlers.resume owned
          (caller.map fun id => ExceptionLinks.fresh id none .implicit))
      | .running state, "enter" =>
        let id ← action.getObjValAs? String "identity"
        if identities.contains id then throw "handler probe identity must be fresh"
        identities := id :: identities
        phase := .running (state.enter (ExceptionLinks.fresh id state.observe .implicit))
      | .running state, "observe" =>
        observations := observations.push (state.observe.map encodeException)
      | .running state, "leave" =>
        let some next := state.leave | throw "no local handled exception to leave"
        phase := .running next
      | .running state, "suspend" =>
        let (owned, caller) := state.suspend
        observations := observations.push (caller.map encodeException)
        phase := .suspended owned
      | .running state, "finish" =>
        if !state.owned.isEmpty then throw "activation finished within an owned handler"
        observations := observations.push (state.caller.map encodeException)
        phase := .finished
      | _, _ => throw "invalid handled activation transition"
    return toJson observations

end MoltPython.Spec

namespace MoltPython.Spec
open Lean

namespace AugmentedSlice

inductive AbortAt where
  | load | rhs | operator | store | normal
  deriving DecidableEq

/-- Shared execution boundary: a failure stops at the failed phase,
    including that phase's own observations. -/
def traceStages (load ops store : List Json) : AbortAt → List Json × Bool
  | .load => (load, false)
  | .rhs => (load ++ [toJson "rhs"], false)
  | .operator => (load ++ [toJson "rhs"] ++ ops, false)
  | .store => (load ++ [toJson "rhs"] ++ ops ++ store, false)
  | .normal => (load ++ [toJson "rhs"] ++ ops ++ store, true)

/-- Does the observable setter receive the key object used by the getter?
    An implicit-step literal moves to the shared path starting in 3.14;
    the dynamic-bound implicit path continues to make two keys. -/
def sameKey (minor : Nat) (explicitStep constantSlice : Bool) : Bool :=
  explicitStep || (constantSlice && 14 ≤ minor)

theorem explicit_step_retains_key (minor : Nat) (constantSlice : Bool) :
    sameKey minor true constantSlice = true := rfl

theorem implicit_step_literal_changes_after_313 :
    sameKey 13 false true = false ∧ sameKey 14 false true = true := ⟨rfl, rfl⟩

theorem implicit_step_dynamic_keeps_separate_keys (minor : Nat) :
    sameKey minor false false = false := rfl

private def error (events : List Json) : Json :=
  .arr #[toJson events, .arr #[toJson "error", toJson true]]

def observe (same constantSlice : Bool) (abort : AbortAt) : Json :=
  let bounds := if constantSlice then [] else [toJson "stop"]
  let load := [toJson "receiver"] ++ bounds ++
    [.arr #[toJson "get", .null, toJson (5 : Nat), .null]]
  let op := [.arr #[toJson "iadd", toJson (2 : Nat)]]
  let store := [.arr #[toJson "set", .null, toJson (5 : Nat), .null, toJson same, toJson "new"]]
  let (events, success) := traceStages load op store abort
  if success then .arr #[toJson events, toJson ["return"]] else error events

theorem load_failure_does_not_depend_on_store_key (first second constantSlice : Bool) :
    observe first constantSlice .load = observe second constantSlice .load := rfl

theorem operator_failure_does_not_depend_on_store_key (first second constantSlice : Bool) :
    observe first constantSlice .operator = observe second constantSlice .operator := rfl

private def probe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  unless 12 ≤ minor && minor ≤ 15 do throw "unsupported Python minor"
  let explicit ← row.getObjValAs? Bool "explicit"
  let constantSlice ← row.getObjValAs? Bool "constant"
  let abort : AbortAt ← match ← row.getObjValAs? String "failure" with
    | "load" => pure .load
    | "rhs" => pure .rhs
    | "operator" => pure .operator
    | "store" => pure .store
    | "normal" => pure .normal
    | _ => throw "unknown augmented slice failure phase"
  return observe (sameKey minor explicit constantSlice) constantSlice abort

end AugmentedSlice

def augmentedSliceOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM AugmentedSlice.probe
end MoltPython.Spec

namespace MoltPython.Spec
open Lean

namespace SliceConstantScope

/-- Observed safe atom family; using Python == here would wrongly unify
    False, 0, and 0.0. No structural rule for arbitrary constants is assumed. -/
inductive Bound where
  | integer (n : Nat) | falseValue | floatZero
  deriving DecidableEq

structure Place where
  unit : Nat
  stop : Bound
  literal : Bool
  explicit : Bool

inductive Key where
  | pooled (unit : Nat) (stop : Bound)
  | temporary (call : Nat) (phase : Nat)
  deriving DecidableEq

def keys (minor call : Nat) (site : Place) : List Key :=
  if site.literal && 14 ≤ minor then
    [.pooled site.unit site.stop, .pooled site.unit site.stop]
  else if AugmentedSlice.sameKey minor site.explicit false then
    [.temporary call 0, .temporary call 0]
  else
    [.temporary call 0, .temporary call 1]

theorem pooled_different_compile_units (bound : Bound) :
    Key.pooled 0 bound ≠ Key.pooled 1 bound := by intro h; cases h

theorem pooled_does_not_alias_bool_and_int (unit : Nat) :
    Key.pooled unit .falseValue ≠ Key.pooled unit (.integer 0) := by
  intro h
  cases h

private def aliasClasses (items : List Key) : List Nat :=
  (items.foldl (fun (seen, result) key =>
    match seen.idxOf? key with
    | some i => (seen, result ++ [i])
    | none => (seen ++ [key], result ++ [seen.length])) (([], []) : List Key × List Nat)).2

private def sites (name : String) : Except String (Place × Place) :=
  let five : Place := ⟨0, .integer 5, true, false⟩
  let explicit := { five with explicit := true }
  let dynamic := { five with literal := false }
  match name with
  | "same-function" | "sibling-functions" => pure (five, five)
  | "other-bound" => pure (five, { five with stop := .integer 6 })
  | "explicit-literal" => pure (explicit, explicit)
  | "explicit-dynamic" =>
    let site := { dynamic with explicit := true }
    pure (site, site)
  | "mixed-step" => pure (five, explicit)
  | "implicit-dynamic" => pure (dynamic, dynamic)
  | "separate-compilations" => pure (five, { five with unit := 1 })
  | "bool-int" => pure ({ five with stop := .falseValue }, { five with stop := .integer 0 })
  | "float-int" => pure ({ five with stop := .floatZero }, { five with stop := .integer 0 })
  | "negative-zero" =>
    pure ({ dynamic with stop := .floatZero }, { five with stop := .floatZero })
  | "literal-then-dynamic" => pure (five, dynamic)
  | _ => throw "unknown slice constant fixture"

private def probe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  unless 12 ≤ minor && minor ≤ 15 do throw "unsupported Python minor"
  let (a, b) ← row.getObjValAs? String "case" >>= sites
  return toJson (aliasClasses (keys minor 0 a ++ keys minor 1 b))

end SliceConstantScope

def sliceConstantScopeOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM SliceConstantScope.probe
end MoltPython.Spec

namespace MoltPython.Spec
open Lean

namespace AugmentedTarget

inductive Target where
  | attribute | subscript
  deriving DecidableEq

inductive Failure where
  | load | rhs | inplaceOp | fallbackOp | store | normal
  deriving DecidableEq

/-- Values returned by the fixture's operator callbacks. -/
def resultToken (fallback : Bool) : String :=
  if fallback then "binary" else "inplace"

private def loadEvents (target : Target) : List Json :=
  [toJson "receiver"] ++ match target with
  | .attribute => [toJson ["get", "old"]]
  | .subscript => [toJson "key", .arr #[toJson "index", toJson (0 : Nat)]]

private def storeEvents (target : Target) (token : String) : List Json :=
  match target with
  | .attribute => [toJson ["set", "new", token]]
  | .subscript => [.arr #[toJson "index", toJson (1 : Nat)]]

private def failureOutput (events : List Json) : Json :=
  .arr #[toJson events, .arr #[toJson "error", toJson true], toJson ["first", "second"]]

def observe (target : Target) (fallback : Bool) (failure : Failure) : Json :=
  let ops := [toJson "iadd"] ++
    (if fallback && failure != .inplaceOp then [toJson "add"] else [])
  let phase : AugmentedSlice.AbortAt := match failure with
    | .load => .load
    | .rhs => .rhs
    | .inplaceOp | .fallbackOp => .operator
    | .store => .store
    | .normal => .normal
  let token := resultToken fallback
  let (events, success) :=
    AugmentedSlice.traceStages (loadEvents target) ops (storeEvents target token) phase
  if success then .arr #[toJson events, toJson ["returned"], toJson ["first", token]]
  else failureOutput events

theorem rhs_abort_never_invokes_operator (target : Target) (fallback : Bool) :
    observe target fallback .rhs = failureOutput (loadEvents target ++ [toJson "rhs"]) := rfl

theorem store_uses_live_descriptor (token : String) :
    storeEvents .attribute token = [toJson ["set", "new", token]] := rfl

theorem subscript_write_converts_again :
    storeEvents .subscript "value" =
      [.arr #[toJson "index", toJson (1 : Nat)]] := rfl

def targetProbe (row : Json) : Except String Json := do
  let target : Target ← match ← row.getObjValAs? String "target" with
    | "attribute" => pure .attribute
    | "subscript" => pure .subscript
    | _ => throw "unknown augmented target"
  let fallback ← row.getObjValAs? Bool "fallback"
  let failure : Failure ← match ← row.getObjValAs? String "failure" with
    | "none" => pure .normal
    | "load" => pure .load
    | "rhs" => pure .rhs
    | "iadd" => pure .inplaceOp
    | "add" => pure .fallbackOp
    | "store" => pure .store
    | _ => throw "unknown augmented target failure"
  if !fallback && failure == .fallbackOp then throw "fallback is not reachable"
  return observe target fallback failure

end AugmentedTarget

def augmentedTargetOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM AugmentedTarget.targetProbe
end MoltPython.Spec

namespace MoltPython.Spec
open Lean

/-- An observer failure stops the recursive target list without undoing
    effects that the failing or earlier target already committed. -/
def runTargetLeaves {Target State : Type}
    (attempt : Target → State → Bool × State) : List Target → State → Bool × State
  | [], state => (true, state)
  | target :: more, state =>
    let (keepGoing, next) := attempt target state
    if keepGoing then runTargetLeaves attempt more next else (false, next)

theorem failed_target_retains_its_effects {Target State : Type}
    (attempt : Target → State → Bool × State) (name : Target)
    (targets : List Target) (before after : State)
    (failed : attempt name before = (false, after)) :
    runTargetLeaves attempt (name :: targets) before = (false, after) := by
  simp [runTargetLeaves, failed]

namespace NestedAssignment

abbrev Publication := String × Json

structure State where
  events : List Json
  published : List Publication

/-- The setter attempt is visible. Failure stops before publication of this
    leaf, preserving any prior leaves and their effects. -/
def assignLeaves (fail : String) : List Publication → State → Bool × State :=
  runTargetLeaves fun (name, value) state =>
    let witnessed := { state with events := state.events ++
      [.arr #[toJson "store", toJson name, value]] }
    if name == fail then (false, witnessed)
    else (true, {witnessed with published := state.published ++ [(name, value)]})

theorem denied_leaf_keeps_publication (name : String) (value : Json)
    (rest : List Publication) (state : State) :
    (assignLeaves name ((name, value) :: rest) state).2.published = state.published := by
  simp [assignLeaves, runTargetLeaves]

theorem empty_group_publishes_nothing (fail : String) (state : State) :
    (assignLeaves fail [] state).2.published = state.published := rfl

private def finish (state : State) (outcome : Json) : Json :=
  .arr #[toJson state.events, toJson (state.published.map fun (k, v) =>
    Json.arr #[toJson k, v]), outcome]

private def raised : Json := .arr #[toJson "raised", toJson true]

private def arity (tooMany : Bool) : Json := .arr #[toJson "arity", toJson tooMany]

private def innerEvent (value : Nat) : Json :=
  .arr #[toJson "inner", toJson value]

def observe (starred : Bool) (phase : String) : Json := Id.run do
  let outer := [toJson "outer-start", toJson "outer-inner"]
  if phase == "outer-short" then
    return finish ⟨outer ++ [toJson "outer-end"], []⟩ (arity false)
  let tail := outer ++ [toJson "outer-tail"]
  if phase == "outer-long" then
    return finish ⟨tail ++ [toJson "outer-extra"], []⟩ (arity true)
  let (keepGoing, afterHead) :=
    assignLeaves phase [("head", toJson (10 : Nat))] ⟨tail ++ [toJson "outer-end"], []⟩
  if !keepGoing then return finish afterHead raised
  let started := afterHead.events ++ [toJson "inner-start"]
  if phase == "inner-short" then
    return finish {afterHead with events := started ++ [innerEvent 21, toJson "inner-end"]}
      (arity false)
  if phase == "inner-raise" then
    return finish {afterHead with events := started ++ [innerEvent 21, toJson "inner-error"]}
      raised
  -- The committed head setter can change an input not yet unpacked.
  let original : List Nat := if starred then [21, 22, 23] else [21, 22]
  let live := if phase == "grow" then 20 :: original else original
  let read := started ++ live.map innerEvent
  if !starred && live.length > 2 then
    return finish {afterHead with events := read} (arity true)
  let leaves := [("left", toJson (live.headD 0))] ++
    (if starred then [("rest", toJson ((live.drop 1).take (live.length - 2)))] else []) ++
    [("right", toJson (live.getLastD 0)), ("tail", toJson (40 : Nat))]
  let (success, done) :=
    assignLeaves phase leaves {afterHead with events := read ++ [toJson "inner-end"]}
  return finish done (if success then toJson ["returned"] else raised)

private def probe (row : Json) : Except String Json := do
  let starred ← row.getObjValAs? Bool "starred"
  let phase ← row.getObjValAs? String "phase"
  unless ["none", "outer-short", "outer-long", "inner-short", "inner-raise", "head",
      "left", "rest", "right", "tail", "grow"].contains phase do
    throw "unknown nesting failure"
  if phase == "rest" && !starred then throw "rest target absent"
  return observe starred phase

/-- The two-target ordinary iterator lane. No target is evaluated before
    the two required reads and the extra exhaustion probe have succeeded. -/
def fixedPreflight (length : Nat) (phase : String) : List Json × Except Json (List Publication) :=
  let trace := [toJson "iter"]
  if phase == "iter" then (trace, .error raised)
  else
    let steps := if phase == "next" && length > 0 then 2 else min 3 (length + 1)
    let read := trace ++ (List.range steps).map
      (fun n => Json.arr #[toJson "next", toJson n])
    if phase == "next" && length > 0 then (read, .error raised)
    else if length != 2 then (read, .error (arity (length > 2)))
    else (read, .ok [("x", toJson (1 : Nat)), ("y", toJson (2 : Nat))])

def fixedCommit (phase : String) (events : List Json)
    (preflight : Except Json (List Publication)) : State × Json :=
  match preflight with
  | .error error => (⟨events, []⟩, error)
  | .ok values =>
    let (success, done) := assignLeaves phase values ⟨events, []⟩
    (done, if success then toJson ["returned"] else raised)

theorem failed_fixed_preflight_publishes_nothing
    (phase : String) (events : List Json) (error : Json) :
    (fixedCommit phase events (.error error)).1 = ⟨events, []⟩ := rfl

def probeFixed (row : Json) : Except String Json := do
  let length ← row.getObjValAs? Nat "length"
  let phase ← row.getObjValAs? String "phase"
  if length > 4 then throw "unmodeled finite iterator length"
  unless ["none", "iter", "next", "x", "y"].contains phase do
    throw "unmodeled iterator or assignment failure"
  let (prelude, preflight) := fixedPreflight length phase
  let (state, outcome) := fixedCommit phase prelude preflight
  return finish state outcome

end NestedAssignment

def nestedAssignmentOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM NestedAssignment.probe

def fixedAssignmentOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM NestedAssignment.probeFixed
end MoltPython.Spec

namespace MoltPython.Spec
open Lean

namespace NestedDelete

structure State where
  events : List Json
  live : List String

def attempt (slice : Bool) (failure leaf : String) (state : State) : Bool × State := Id.run do
  let entered := {state with events := state.events ++ [toJson ["receiver", leaf]]}
  if failure == "recv-" ++ leaf then return (false, entered)
  let item := leaf == "item"
  let keyed := if item then
    {entered with events := entered.events ++ [toJson ["key", if slice then "slice" else "scalar"]]}
    else entered
  if item && failure == "key" then return (false, keyed)
  let index : Json := if slice then .arr #[.null, toJson (7 : Nat), .null] else toJson (7 : Nat)
  let event : Json := if item then
    .arr #[toJson "subscript", toJson leaf, index]
    else .arr #[toJson "attr", toJson leaf, .null]
  let attempted := {keyed with events := keyed.events ++ [event]}
  if failure == leaf ++ "-before" then return (false, attempted)
  let removed := {attempted with live := attempted.live.filter (· != leaf)}
  return (failure != leaf ++ "-after", removed)

theorem a_delete_that_mutates_then_raises_keeps_the_mutation
    (slice : Bool) (state : State) :
    (attempt slice "head-after" "head" state).2.live =
      state.live.filter (· != "head") := rfl

private def probe (row : Json) : Except String Json := do
  let access ← row.getObjValAs? String "access"
  unless ["slice", "scalar"].contains access do throw "unknown deletion kind"
  let failure ← row.getObjValAs? String "failure"
  let targets := ["head", "item", "tail", "final"]
  let phases := targets.flatMap fun name => ["recv-" ++ name, name ++ "-before", name ++ "-after"]
  unless (["none", "key"] ++ phases).contains failure do throw "unknown deletion failure"
  let (success, state) := runTargetLeaves (attempt (access == "slice") failure) targets ⟨[], targets⟩
  let result : Json := if success then toJson ["return"]
    else .arr #[toJson "error", toJson true]
  return .arr #[toJson state.events, toJson state.live, result]

end NestedDelete

def nestedDeleteOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM NestedDelete.probe
end MoltPython.Spec

namespace MoltPython.Spec
open Lean

namespace HandlerTarget

inductive Exit where
  | fallthrough | returnValue | breakLoop | continueLoop | freshRaise | reraise
  deriving DecidableEq

/-- CPython clears the named cell on exiting the handler, not a restoration
    of the overwritten value, even if the body rebound the alias. -/
def clearNamed (store : CellStore String) (location : Nat) : Option (CellStore String) :=
  store.publish location none

theorem named_cleanup_unbinds (store : CellStore String) (location : Nat)
    (old : Option String) (existsAt : store.read location = some old) :
    (clearNamed store location).bind (·.read location) = some none :=
  CellStore.write_visible_at_shared_location store location old none existsAt

private def closedLabel (value : Option String) : String :=
  match readCell .free value with
  | .ok s => s
  | .error _ => "closure-unbound"

def observe (controlled : Exit) (replace : Bool) : Json :=
  let body := if replace then "replacement" else "caught"
  let state : CellStore String := [some body]
  let cleared := (clearNamed state 0).bind (·.read 0)
  let cell := cleared.join
  let after := closedLabel cell
  let trace := [["entry", "caught"], ["body", body]] ++
    (if controlled == .fallthrough then [["after-handler", after]] else []) ++
    [["cleanup", after]]
  let trace := trace ++ if [.fallthrough, .breakLoop, .continueLoop].contains controlled then
      match readCell .owner cell with
      | .error .unboundLocalError => [["owner-unbound"]]
      | _ => []
    else []
  let result : Json := match controlled with
    | .freshRaise => .arr #[toJson "raise", toJson true, toJson false, toJson true]
    | .reraise => .arr #[toJson "raise", toJson false, toJson true, toJson false]
    | _ => toJson ["return", after]
  .arr #[toJson trace, result]

private def probe (row : Json) : Except String Json := do
  let controlled : Exit ← match ← row.getObjValAs? String "mode" with
    | "fallthrough" => pure .fallthrough
    | "return" => pure .returnValue
    | "break" => pure .breakLoop
    | "continue" => pure .continueLoop
    | "raise" => pure .freshRaise
    | "reraise" => pure .reraise
    | _ => throw "unknown exception handler exit"
  return observe controlled (← row.getObjValAs? Bool "replace")

end HandlerTarget

def handlerTargetOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM HandlerTarget.probe

namespace HandlerSelection

/-- A flat vector of canonical class matches, with none denoting an invalid
entry. The runtime must validate every entry before using any match. -/
def decide (entries : List (Option Bool)) : Except String Bool :=
  if entries.contains none then .error "TypeError"
  else .ok (entries.contains (some true))

theorem invalid_entry_wins (before suffix : List (Option Bool)) :
    decide (before ++ none :: suffix) = .error "TypeError" := by
  simp [decide]

private def observed (entries : Except String (List (Option Bool))) : List String :=
  let stack : RunningHandlers String := ⟨some "ambient", []⟩
  let handler := stack.enter "original"
  let current := handler.observe.getD "missing"
  let result := entries >>= decide
  let outcome := match result with
    | .ok true => ["first:original:" ++ current]
    | .ok false => ["fallback:" ++ current, "second:original:" ++ current]
    | .error error =>
        let original : ExceptionLinks String := ⟨current, none, none, false⟩
        let replacement := ExceptionLinks.fresh error (some original) .implicit
        ["out:" ++ replacement.identity ++ ":" ++ replacement.context.getD "missing"]
  ["header:" ++ current] ++ outcome ++
    ["restored:" ++ ((handler.leave.bind RunningHandlers.observe).getD "missing")]

def probe (row : Json) : Except String Json := do
  let derived ← match ← row.getObjValAs? String "original" with
    | "derived" => pure true
    | "system" => pure false
    | _ => throw "unknown original exception"
  let inputs : Except String (List (Option Bool)) ← match ← row.getObjValAs? String "selector" with
    | "base" => pure (.ok [some derived])
    | "overridden_subclass" | "other" => pure (.ok [some false])
    | "empty" => pure (.ok [])
    | "both" | "tuple_subclass" => pure (.ok [some false, some true])
    | "invalid_tail" | "nested" => pure (.ok [some true, none])
    | "invalid_head" => pure (.ok [none, some true])
    | "instance" => pure (.ok [none])
    | "failing_header" => pure (.error "header_failure")
    | _ => throw "unknown ordinary exception selector"
  return toJson (observed inputs)

end HandlerSelection

def handlerSelectionOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM HandlerSelection.probe


namespace AssertProtocol

/-- The condition's truth test already ran. A detail thunk belongs only
to the false-success edge. Its raised exception is not an AssertionError. -/
def run (truth : Except String Bool) (detail : Unit → Except String (List Json)) :
    Bool × StatementExit Unit (String × List Json) :=
  match truth with
  | .error kind => (false, .raiseException (kind, []))
  | .ok true => (false, .fallthrough)
  | .ok false =>
      (true, match detail () with
        | .ok values => .raiseException ("AssertionError", values)
        | .error kind => .raiseException (kind, []))

theorem successful_condition_ignores_detail (detail : Unit → Except String (List Json)) :
    run (.ok true) detail = (false, .fallthrough) := rfl

theorem failed_truth_ignores_detail (kind : String) (detail : Unit → Except String (List Json)) :
    run (.error kind) detail = (false, .raiseException (kind, [])) := rfl

private def argShape (selected : String) : List Json :=
  match selected with
  | "omitted" => []
  | _ => [toJson (1 : Nat), toJson (selected == "object"),
          toJson (selected == "tuple"), toJson (selected == "none")]

private def observe (condition detail : String) : Json :=
  let before := ["operand", "truth"].take (if condition == "operand-fails" then 1 else 2)
  let known := condition == "true" || condition == "false"
  let test := if known then .ok (condition == "true") else .error "LookupError"
  let (reached, result) := run test fun _ =>
    if detail == "fails" then .error "LookupError" else .ok (argShape detail)
  let ambient : ExceptionLinks String := ⟨"ambient", none, none, false⟩
  let trace : List Json := before.map (fun n => .arr #[toJson n, toJson true])
  let message : List Json := if reached && detail != "omitted" then
    [.arr #[toJson "message", toJson true]]
    else []
  let report : Json := match result with
    | .raiseException (kind, payload) =>
        let fresh := ExceptionLinks.fresh kind (some ambient) .implicit
        let builtin := fresh.identity == "AssertionError"
        .arr #[toJson "error", toJson fresh.identity, toJson builtin,
          toJson (!builtin), toJson (fresh.context == some "ambient"),
          if builtin then toJson payload else .null]
    | _ => toJson ["continues"]
  toJson (trace ++ message ++ [report, .arr #[toJson "restored", toJson true]])

def probe (row : Json) : Except String Json := do
  let condition ← row.getObjValAs? String "condition"
  let detail ← row.getObjValAs? String "detail"
  if !["true", "false", "operand-fails", "truth-fails"].contains condition then
    throw "unknown assert condition"
  if !["omitted", "none", "tuple", "object", "fails"].contains detail then
    throw "unknown assert detail"
  return observe condition detail

end AssertProtocol

def assertionOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM AssertProtocol.probe

end MoltPython.Spec
