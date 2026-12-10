import Lean.Data.Json

/-! PEP 380 for a bounded generic iterator, with observable optional methods. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive DelegationStage where
  | fresh | active | afterDelegate | closed

private inductive DelegationAction where
  | next | sendNone | sendValue | throwError | close
  deriving DecidableEq

private def DelegationAction.parse (s : String) : Except String DelegationAction :=
  match s with
  | "next" => pure .next
  | "send_none" => pure .sendNone
  | "send_value" => pure .sendValue
  | "throw" => pure .throwError
  | "close" => pure .close
  | _ => throw "unmodeled delegation action"

private inductive MethodResult where
  | absent | yields | stops | fails

private def MethodResult.parse (s : String) : Except String MethodResult :=
  match s with
  | "absent" => pure .absent
  | "yield" => pure .yields
  | "stop" => pure .stops
  | "fail" => pure .fails
  | _ => throw "unmodeled delegation method result"

private inductive SendLookup where
  | ordinary | binds | stops | fails | noncallable | missing

private def SendLookup.parse (s : String) : Except String SendLookup :=
  match s with
  | "ordinary" => pure .ordinary
  | "binds" => pure .binds
  | "stops" => pure .stops
  | "fails" => pure .fails
  | "noncallable" => pure .noncallable
  | "missing" => pure .missing
  | _ => throw "unmodeled delegate send lookup"

private inductive DelegateClose where
  | absent | returns | fails

private def DelegateClose.parse (s : String) : Except String DelegateClose :=
  match s with
  | "absent" => pure .absent
  | "return" => pure .returns
  | "fail" => pure .fails
  | _ => throw "unmodeled delegation close result"

private structure Projection where
  stage : DelegationStage
  events : List String
  result : String

private def finishDelegate (events : List String) (value : String) : Projection :=
  ⟨.afterDelegate, events ++ ["delegate_result:" ++ value], "yield:" ++ value⟩

private def finishOuter (events : List String) (result : String) : Projection :=
  ⟨.closed, events ++ ["outer_finally"], result⟩

private def onMethod (result : MethodResult) (effect : String) (absent : String) :
    Projection :=
  match result with
  | .absent => finishOuter [] absent
  | .yields => ⟨.active, [effect], "yield:13"⟩
  | .stops => finishDelegate [effect] "17"
  | .fails => finishOuter [effect] "same:ValueError"

private def onSend (lookup : SendLookup) (method : MethodResult) : Projection :=
  match lookup with
  | .ordinary => onMethod method "send:7" "raise:AttributeError"
  | .binds =>
    let called := onMethod method "send:7" "raise:AttributeError"
    { called with events := "lookup:send" :: called.events }
  | .stops => finishDelegate ["lookup:send"] "29"
  | .fails => finishOuter ["lookup:send"] "same:ValueError"
  | .noncallable => finishOuter ["lookup:send"] "raise:TypeError"
  | .missing => finishOuter ["lookup:send"] "raise:AttributeError"

private def activeDelegation (sendLookup : SendLookup) (sendMethod throwMethod : MethodResult)
    (closeMethod : DelegateClose) (continued : Projection) (action : DelegationAction) : Projection :=
  match action with
  | .next | .sendNone => continued
  | .sendValue => onSend sendLookup sendMethod
  | .throwError => onMethod throwMethod "throw:same" "same:LookupError"
  | .close =>
    match closeMethod with
    | .absent => finishOuter [] "close:none"
    | .returns => finishOuter ["close"] "close:none"
    | .fails => finishOuter ["close"] "same:ValueError"

private def delegationTransition (sendLookup : SendLookup) (sendMethod throwMethod : MethodResult)
    (closeMethod : DelegateClose)
    (stage : DelegationStage) (action : DelegationAction) : Projection :=
  match stage, action with
  | .fresh, .sendValue => ⟨.fresh, [], "raise:TypeError"⟩
  | .fresh, .throwError | .closed, .throwError => ⟨.closed, [], "same:LookupError"⟩
  | .fresh, .close | .closed, .close => ⟨.closed, [], "close:none"⟩
  | .fresh, _ => ⟨.active, ["outer_enter", "iter", "next"], "yield:11"⟩
  | .closed, _ => ⟨.closed, [], "stop:none"⟩
  | .afterDelegate, .throwError => finishOuter [] "same:LookupError"
  | .afterDelegate, .close => finishOuter [] "close:none"
  | .afterDelegate, _ => finishOuter [] "stop:23"
  | .active, command =>
    activeDelegation sendLookup sendMethod throwMethod closeMethod
      (finishDelegate ["next"] "19") command

private theorem never_reenters_exhausted_delegate
    (lookup : SendLookup) (sendMethod throwMethod : MethodResult) (closeMethod : DelegateClose)
    (action : DelegationAction) :
    (delegationTransition lookup sendMethod throwMethod closeMethod .afterDelegate action).events =
      ["outer_finally"] := by cases action <;> rfl

private theorem none_resumes_next_without_resolving_send
    (lookup : SendLookup) (sendMethod throwMethod : MethodResult) (closeMethod : DelegateClose) :
    delegationTransition lookup sendMethod throwMethod closeMethod .active .sendNone =
      finishDelegate ["next"] "19" := rfl

private def probeDelegation (row : Lean.Json) : Except String Lean.Json := do
  let sendMethod ← row.getObjValAs? String "send" >>= MethodResult.parse
  let sendLookup ← match row.getObjVal? "send_lookup" with
    | .ok raw => Lean.fromJson? raw >>= SendLookup.parse
    | .error _ => pure SendLookup.ordinary
  match sendLookup, sendMethod with
  | .binds, .absent => throw "descriptor must bind a modeled callable"
  | _, _ => pure ()
  let throwMethod ← row.getObjValAs? String "throw" >>= MethodResult.parse
  let closeMethod ← row.getObjValAs? String "close" >>= DelegateClose.parse
  let keys ← row.getObjValAs? (List String) "actions"
  if keys.length != 3 then throw "expected three delegation actions"
  let actions ← keys.mapM DelegationAction.parse
  let (_, observations) := (actions ++ (List.replicate 4 DelegationAction.next)).foldl
    (fun (stage, out) action =>
      let step := delegationTransition sendLookup sendMethod throwMethod closeMethod stage action
      (step.stage, out ++ [Lean.Json.mkObj [
        ("events", Lean.toJson step.events), ("result", Lean.toJson step.result)]]))
    (DelegationStage.fresh, [])
  return Lean.toJson observations

def generatorDelegationOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeDelegation

/-! The heap's own final head is not a currently delegating suspension.
The active region reuses the same PEP 380 control dispatcher. -/
namespace HeapMergeTail
open Lean

private inductive Phase where
  | head | delegated
  deriving DecidableEq

private inductive Reopen where
  | normal | stop | fail
  deriving DecidableEq

private def rowObservation (value : Json) (events : List Json) : Json :=
  .arr #[value, toJson events]

private def returned (value : Json) : Json := .arr #[toJson "returned", value]

private def activated (action : DelegationAction) (method : MethodResult)
    (close : DelegateClose) : Projection :=
  activeDelegation .ordinary method method close ⟨.active, ["next"], "yield:20"⟩ action

private def activeEvent (event : String) : Option Json :=
  match event with
  | "next" => some (.arr #[toJson "next", toJson (2 : Nat)])
  | "send:7" => some (.arr #[toJson "send", toJson (7 : Nat)])
  | "throw:same" => some (.arr #[toJson "throw", toJson true])
  | "close" => some (toJson ["close"])
  | _ => none

private def activeResult (result : String) : Except String Json :=
  match result with
  | "yield:20" => pure (returned (toJson (20 : Nat)))
  | "yield:13" => pure (returned (toJson (13 : Nat)))
  | "close:none" => pure (returned .null)
  | "same:LookupError" | "same:ValueError" => pure (toJson ["marker"])
  | "raise:AttributeError" => pure (toJson ["missing-send"])
  | _ => throw "unmodeled tail activation result"

private def headObservation (reopen : Reopen) (action : DelegationAction) : Json :=
  match action with
  | .close => rowObservation (returned .null) []
  | .throwError => rowObservation (toJson ["marker"]) []
  | _ =>
    let opening := toJson ["iter"]
    match reopen with
    | .stop => rowObservation (toJson ["reopen-stop-cause"]) [opening]
    | .fail => rowObservation (toJson ["marker"]) [opening]
    | .normal =>
      rowObservation (returned (toJson (10 : Nat)))
        [opening, .arr #[toJson "next", toJson (1 : Nat)]]

private theorem head_send_is_not_forwarded (mode : Reopen) :
    headObservation mode .sendValue = headObservation mode .next := by
  cases mode <;> rfl

private theorem head_close_does_not_reopen (mode : Reopen) :
    headObservation mode .close = rowObservation (returned .null) [] := by
  cases mode <;> rfl

private theorem delegated_close_calls_the_cursor_even_when_it_fails :
    (activated .close .yields .fails).events.filterMap activeEvent =
    [toJson ["close"]] := rfl

private def project (j : Json) : Except String Json := do
  let fields ← j.getArr?
  unless fields.size == 4 do throw "expected tail phase, action, protocol and reopen behavior"
  let phase : Phase ← match ← fields[0]!.getStr? with
    | "head" => pure .head
    | "delegated" => pure .delegated
    | _ => throw "unknown heap tail phase"
  let action ← DelegationAction.parse (← fields[1]!.getStr?)
  let methods ← match ← fields[2]!.getStr? with
    | "missing" => pure (MethodResult.absent, DelegateClose.absent)
    | "present" => pure (.yields, .returns)
    | "close-fail" => pure (.yields, .fails)
    | _ => throw "unknown heap tail cursor protocol"
  let reopen : Reopen ← match ← fields[3]!.getStr? with
    | "normal" => pure .normal
    | "stop" => pure .stop
    | "fail" => pure .fail
    | _ => throw "unknown tail reopening behavior"
  match phase, reopen with
  | .head, _ => pure (headObservation reopen action)
  | .delegated, .normal =>
    let projected := activated action methods.1 methods.2
    pure (rowObservation (← activeResult projected.result) (projected.events.filterMap activeEvent))
  | .delegated, _ => throw "failed reopening cannot reach active delegation"

def outputs (inputs : List Json) : Except String (List Json) := inputs.mapM project

end HeapMergeTail

end MoltPython.Spec
