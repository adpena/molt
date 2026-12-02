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
  | .active, .next | .active, .sendNone => finishDelegate ["next"] "19"
  | .active, .sendValue => onSend sendLookup sendMethod
  | .active, .throwError => onMethod throwMethod "throw:same" "same:LookupError"
  | .active, .close =>
    match closeMethod with
    | .absent => finishOuter [] "close:none"
    | .returns => finishOuter ["close"] "close:none"
    | .fails => finishOuter ["close"] "same:ValueError"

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

end MoltPython.Spec
