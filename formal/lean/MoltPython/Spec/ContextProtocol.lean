import Lean.Data.Json

/-! Observable synchronous context-manager lookup, entry, and exit custody. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive Method where
  | enter | exit
  deriving DecidableEq

private def Method.name : Method → String
  | .enter => "enter"
  | .exit => "exit"

private inductive Scenario where
  | normal | returned | replaceExit | bodyFails | targetFails | enterFails
  | lookupFails (method : Method)
  deriving DecidableEq

private inductive ExitChoice where
  | suppress | propagate | truthFails | exitFails
  deriving DecidableEq

private def lookupTrace (failAt : Option Method) : List Method → List Method × Bool
  | [] => ([], true)
  | m :: next =>
    if failAt == some m then ([m], false)
    else let (rest, ok) := lookupTrace failAt next
         (m :: rest, ok)

private theorem first_failed_lookup_stops (m : Method) (later : List Method) :
    lookupTrace (some m) (m :: later) = ([m], false) := by
  simp [lookupTrace]

private def failure (replacement chaining : Bool) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson "escape",
    Lean.toJson (if replacement then "RuntimeError" else "ValueError"),
    Lean.toJson (!replacement), Lean.toJson replacement, Lean.toJson chaining]

private def result (bodyReturn : Bool) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson "result",
    Lean.toJson (if bodyReturn then "returned" else "finished")]


private inductive ExitDecision where
  | resume | preserve | replace
  deriving DecidableEq

private def resolveExit (raised : Bool) (choice : ExitChoice) : Bool × ExitDecision :=
  if choice = .exitFails then (false, .replace)
  else if !raised then (false, .resume)
  else (true, match choice with
    | .suppress => .resume
    | .propagate => .preserve
    | .truthFails | .exitFails => .replace)

private def exitTrace (raised bodyReturn : Bool) (choice : ExitChoice) : List Lean.Json :=
  let exit := Lean.Json.arr #[Lean.toJson "exit", Lean.toJson raised, Lean.toJson raised,
    Lean.toJson true, Lean.toJson raised]
  let (testsTruth, decision) := resolveExit raised choice
  let truth := if testsTruth then [Lean.Json.arr #[Lean.toJson "truth", Lean.toJson true]] else []
  [exit] ++ truth ++ [match decision with
    | .resume => result bodyReturn
    | .preserve => failure false false
    | .replace => failure true raised]

private theorem normal_exit_ignores_truth_callback (bodyReturn : Bool) :
    exitTrace false bodyReturn .truthFails = exitTrace false bodyReturn .propagate := rfl

private def lifecycle (order : List Method) (scenario : Scenario) (choice : ExitChoice) :
    List Lean.Json :=
  let failAt := match scenario with | .lookupFails m => some m | _ => none
  let (lookups, admitted) := lookupTrace failAt order
  let lookupEvents := lookups.map (fun m => Lean.Json.arr #[Lean.toJson "lookup", Lean.toJson m.name])
  if !admitted then lookupEvents ++ [failure false false]
  else
    let entry := lookupEvents ++ [Lean.Json.arr #[Lean.toJson "enter"]]
    if scenario = .enterFails then entry ++ [failure false false]
    else
      let entered := entry ++ [Lean.Json.arr #[Lean.toJson "bind", Lean.toJson "value",
        Lean.toJson (41 : Nat)]]
      if scenario = .targetFails then entered ++ exitTrace true false choice
      else entered ++ [Lean.Json.arr #[Lean.toJson "body"]] ++
        exitTrace (scenario == .bodyFails) (scenario == .returned) choice

private def parseExitChoice : String → Except String ExitChoice
  | "suppress" => pure .suppress
  | "propagate" => pure .propagate
  | "truth-raise" => pure .truthFails
  | "exit-raise" => pure .exitFails
  | _ => throw "unmodeled context-manager exit"

private def parseContextLookupOrder : String → Except String (List Method)
  | "3.12" | "3.13" => pure [Method.enter, Method.exit]
  | "3.14" | "3.15" => pure [Method.exit, Method.enter]
  | _ => throw "unmodeled context-manager target Python"

private def parseContextScenario : String → Except String Scenario
  | "normal" => pure .normal
  | "return" => pure .returned
  | "replace" => pure .replaceExit
  | "body" => pure .bodyFails
  | "bind" => pure .targetFails
  | "enter" => pure .enterFails
  | "enter-lookup" => pure (.lookupFails .enter)
  | "exit-lookup" => pure (.lookupFails .exit)
  | _ => throw "unmodeled context-manager entry"

private def probeContextProtocol (row : Lean.Json) : Except String Lean.Json := do
  let order ← row.getObjValAs? String "version" >>= parseContextLookupOrder
  let scenario ← row.getObjValAs? String "scenario" >>= parseContextScenario
  let choice ← row.getObjValAs? String "disposition" >>= parseExitChoice
  return Lean.toJson (lifecycle order scenario choice)

def contextProtocolOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeContextProtocol


/-! Type-only acquisition distinguishes a missing slot from a failing descriptor. -/

private def specialAnswer (trace : List String) (answer : Lean.Json) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson trace, answer]

private def specialError (kind message : String) (same : Bool := false) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson "error", Lean.toJson kind, Lean.toJson message, Lean.toJson same]

private def missingSpecial (modern asynchronous : Bool) (method : Method) : Lean.Json :=
  let receiver := if modern then "with_special_lookup_reference.observe.<locals>.Manager" else "Manager"
  let protocolWord := if asynchronous then "asynchronous " else ""
  let methodPrefix := if asynchronous then "a" else ""
  let extra := if modern || method = .exit then
    " (missed __" ++ methodPrefix ++ method.name ++ "__ method)" else ""
  specialError "TypeError" ("'" ++ receiver ++ "' object does not support the " ++ protocolWord ++
    "context manager protocol" ++ extra)

private def bindSpecial (modern asynchronous : Bool) (mode : Method → String) :
    List Method → List String × Option Lean.Json
  | [] => ([], none)
  | method :: rest =>
    match mode method with
    | "absent" => ([], some (missingSpecial modern asynchronous method))
    | "attribute-error" => (["lookup-" ++ method.name],
        some (specialError "AttributeError" (method.name ++ " descriptor attribute error") true))
    | "failing" => (["lookup-" ++ method.name],
        some (specialError "ValueError" (method.name ++ " descriptor failed") true))
    | _ =>
      let (trace, error) := bindSpecial modern asynchronous mode rest
      (("lookup-" ++ method.name) :: trace, error)

private def contextSpecialProbe (row : Lean.Json) : Except String Lean.Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let order ← parseContextLookupOrder ("3." ++ toString minor)
  let protocolKind ← match row.getObjVal? "syntax" with
    | .ok value => value.getStr?
    | .error _ => pure "sync"
  if !["sync", "async"].contains protocolKind then throw "unknown context manager syntax"
  let enter ← row.getObjValAs? String "enter"
  let leave ← row.getObjValAs? String "leave"
  let supported := ["working", "absent", "attribute-error", "failing", "noncallable"]
  if !(supported ++ ["raises-on-call", "replaces-exit"]).contains enter then
    throw "unknown enter descriptor result"
  if !supported.contains leave then throw "unknown exit descriptor result"
  let (trace, bindingError) := bindSpecial (minor ≥ 14) (protocolKind == "async")
    (fun m => if m = .enter then enter else leave) order
  if let some failure := bindingError then return specialAnswer trace failure
  let notCallable := specialError "TypeError" "'int' object is not callable"
  if enter == "noncallable" then return specialAnswer trace notCallable
  let entered := trace ++ ["call-enter"]
  if enter == "raises-on-call" then
    return specialAnswer entered (specialError "LookupError" "enter call failed" true)
  let body := entered ++ ["body"]
  if leave == "noncallable" then return specialAnswer body notCallable
  return specialAnswer (body ++ ["call-original-exit"]) (Lean.toJson ["return"])

def contextSpecialLookupOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM contextSpecialProbe


/-! An admitted stack acquires outer-to-inner; unwinding folds in reverse. -/

private structure Manager where
  name : String
  exit : ExitChoice

private abbrev PendingChain := List String

private def enterStack (stop : String) :
    List Manager → List Lean.Json × List Manager × PendingChain
  | [] => ([Lean.Json.arr #[Lean.toJson "body"]], [],
          if stop == "body" then ["original"] else [])
  | m :: tail =>
    let entered := Lean.Json.arr #[Lean.toJson "enter", Lean.toJson m.name]
    if stop == m.name ++ "-enter" then ([entered], [], ["original"])
    else
      let bound := Lean.Json.arr #[Lean.toJson "bind", Lean.toJson m.name]
      if stop == m.name ++ "-bind" then ([entered, bound], [m], ["original"])
      else
        let (events, owners, pending) := enterStack stop tail
        (entered :: bound :: events, owners ++ [m], pending)

private def leaveStack : List Manager → PendingChain → List Lean.Json × PendingChain
  | [], pending => ([], pending)
  | m :: tail, pending =>
    let incoming := Lean.toJson pending.head?
    let exit := Lean.Json.arr #[Lean.toJson "exit", Lean.toJson m.name, incoming,
      incoming, Lean.toJson true, Lean.toJson true]
    let (testsTruth, decision) := resolveExit (!pending.isEmpty) m.exit
    let truth := if testsTruth then [Lean.Json.arr #[Lean.toJson "truth", Lean.toJson m.name, incoming]] else []
    let newPending := match decision with
      | .resume => []
      | .preserve => pending
      | .replace => (m.name ++ "-marker") :: pending
    let (events, finalPending) := leaveStack tail newPending
    (exit :: (truth ++ events), finalPending)

private theorem entry_failure_never_admits_the_failed_manager (m : Manager) (tail : List Manager) :
    (enterStack (m.name ++ "-enter") (m :: tail)).2.1 = [] := by
  simp [enterStack]

private def probeManagerStack (row : Lean.Json) : Except String Lean.Json := do
  let stop ← row.getObjValAs? String "stop"
  if !["none", "outer-enter", "outer-bind", "inner-enter", "inner-bind", "body"].contains stop then
    throw "unmodeled context-stack failure stage"
  let inner ← row.getObjValAs? String "inner" >>= parseExitChoice
  let outer ← row.getObjValAs? String "outer" >>= parseExitChoice
  let (entry, owners, pending) := enterStack stop [⟨"outer", outer⟩, ⟨"inner", inner⟩]
  let (exits, raised) := leaveStack owners pending
  let done := if raised.isEmpty then Lean.Json.arr #[Lean.toJson "after"] else
    Lean.Json.arr #[Lean.toJson "escape", Lean.toJson raised[0]?, Lean.toJson raised[1]?, Lean.toJson raised[2]?]
  return Lean.toJson (entry ++ exits ++ [done])

def managerStackOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeManagerStack


/-! Async entry owns cleanup only after its awaited value is delivered.
Await and resume events wrap the same acquisition and exit decisions. -/

private def awaitEvents (site : String) (active : Bool) : List Lean.Json :=
  [Lean.Json.arr #[Lean.toJson "await", Lean.toJson site, Lean.toJson active],
   Lean.Json.arr #[Lean.toJson "suspend", Lean.toJson site],
   Lean.Json.arr #[Lean.toJson "resume", Lean.toJson site, Lean.toJson active]]

private def asyncExitTrace (raised bodyReturn : Bool) (choice : ExitChoice) :
    List Lean.Json :=
  let sync := exitTrace raised bodyReturn choice
  sync.take 1 ++ awaitEvents "exit" raised ++ sync.drop 1

private def asyncLifecycle (order : List Method) (scenario : Scenario)
    (awaitEntryFails : Bool) (choice : ExitChoice) : List Lean.Json :=
  let failAt := match scenario with | .lookupFails m => some m | _ => none
  let (lookups, admitted) := lookupTrace failAt order
  let observed := lookups.map (fun m => Lean.Json.arr #[Lean.toJson "lookup", Lean.toJson m.name])
  if !admitted then observed ++ [failure false false]
  else
    let entry := observed ++ [Lean.Json.arr #[Lean.toJson "enter"]]
    if scenario = .enterFails then entry ++ [failure false false]
    else
      let awaited := entry ++ awaitEvents "enter" false
      if awaitEntryFails then awaited ++ [failure false false]
      else
        let bound := awaited ++ [Lean.Json.arr #[Lean.toJson "bind", Lean.toJson "value",
          Lean.toJson (41 : Nat)]]
        if scenario = .targetFails then bound ++ asyncExitTrace true false choice
        else bound ++ [Lean.Json.arr #[Lean.toJson "body"]] ++ awaitEvents "body" false ++
          asyncExitTrace (scenario == .bodyFails) (scenario == .returned) choice

private theorem exit_await_precedes_truth (choice : ExitChoice) :
    ((asyncExitTrace true false choice).drop 1).take 3 = awaitEvents "exit" true := by
  cases choice <;> rfl

/-! Nested async exits preserve separate handled states for the suspended
coroutine and its caller. A replacement extends the active context chain,
including on a normal exit when another exception is being handled. -/
private def leaveAsyncCustody (manager : Manager) (pending : PendingChain) :
    List Lean.Json × PendingChain :=
  let active := pending.headD "ambient"
  let (testsTruth, decision) := resolveExit (!pending.isEmpty) manager.exit
  let events := [
    Lean.Json.arr #[Lean.toJson "exit", Lean.toJson manager.name, Lean.toJson active,
      Lean.toJson pending.head?, Lean.toJson true, Lean.toJson true],
    Lean.toJson ["caller-yield", manager.name, "caller"],
    Lean.toJson ["resume", manager.name, active]
  ]
  let truth := if testsTruth then [Lean.toJson ["truth", manager.name, active]] else []
  let chain := match decision with
    | .resume => []
    | .preserve => pending
    | .replace => manager.name :: (if pending.isEmpty then ["ambient", "caller"] else pending)
  (events ++ truth, chain)

private theorem suppression_releases_only_body_custody (name : String) :
    (leaveAsyncCustody ⟨name, .suppress⟩ ["body", "ambient", "caller"]).2 = [] := rfl

private theorem normal_async_exit_replacement_keeps_ambient (name : String) :
    (leaveAsyncCustody ⟨name, .exitFails⟩ []).2 = [name, "ambient", "caller"] := rfl

private def probeAsyncCustody (row : Lean.Json) : Except String Lean.Json := do
  let bodyFault ← row.getObjValAs? Bool "body_fault"
  let inner ← row.getObjValAs? String "inner" >>= parseExitChoice
  let outer ← row.getObjValAs? String "outer" >>= parseExitChoice
  let body := if bodyFault then ["body", "ambient", "caller"] else []
  let (innerEvents, afterInner) := leaveAsyncCustody ⟨"inner", inner⟩ body
  let middle := if afterInner.isEmpty then [Lean.toJson ["middle", "ambient"]] else []
  let (outerEvents, afterOuter) := leaveAsyncCustody ⟨"outer", outer⟩ afterInner
  let ending := match afterOuter with
    | [] => Lean.toJson ["after", "ambient"]
    | error :: _ => Lean.Json.arr #[Lean.toJson "caught", Lean.toJson error,
        Lean.toJson error, Lean.toJson afterOuter]
  return Lean.toJson ([
      Lean.toJson ["enter", "outer", "ambient"], Lean.toJson ["enter", "inner", "ambient"],
      Lean.toJson ["body", "ambient"]
    ] ++ innerEvents ++ middle ++ outerEvents ++ [ending,
      Lean.toJson ["restored", "ambient"], Lean.toJson ["leaving", "caller"],
      Lean.toJson ["caller-done", "caller"]])

private def probeAsyncContext (row : Lean.Json) : Except String Lean.Json := do
  let order ← row.getObjValAs? String "version" >>= parseContextLookupOrder
  let scenario ← row.getObjValAs? String "scenario"
  if scenario == "exception-custody" then return ← probeAsyncCustody row
  let stage ← if scenario == "enter-await" then pure Scenario.normal else parseContextScenario scenario
  let exit ← row.getObjValAs? String "disposition" >>= parseExitChoice
  return Lean.toJson (asyncLifecycle order stage (scenario == "enter-await") exit)

def asyncContextOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeAsyncContext


/-! Injection while awaiting entry is outside the cleanup region, while
injection in the body is inside it. Exit can itself be interrupted. -/

private inductive AsyncSite where
  | enter | body | exit
  deriving DecidableEq

private def AsyncSite.name : AsyncSite → String
  | .enter => "enter"
  | .body => "body"
  | .exit => "exit"

private def tagged (tag name : String) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson tag, Lean.toJson name]

private def transfer (tag subject : String) (active : Option String) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson tag, Lean.toJson subject, Lean.toJson active]


private inductive CancelDriver where
  | coroutine | task

private def requestEvent (driver : CancelDriver) (site : AsyncSite) : Lean.Json :=
  match driver with
  | .coroutine => tagged "inject" site.name
  | .task => Lean.Json.arr #[Lean.toJson "request", Lean.toJson site.name, Lean.toJson true]

private def deliveredEvent (driver : CancelDriver) (site : AsyncSite) : Lean.Json :=
  let fields := #[Lean.toJson "delivered", Lean.toJson site.name, Lean.toJson "cancel", Lean.Json.null]
  Lean.Json.arr (match driver with
    | .coroutine => fields
    | .task => fields.push (Lean.toJson "cancel"))

private def taskRequestCount (injection : Option AsyncSite) : Nat :=
  if injection.isSome then 1 else 0

private def escapeEvent (driver : CancelDriver) (injection : Option AsyncSite)
    (subject : String) (context : Option String) : Lean.Json :=
  match driver with
  | .coroutine => transfer "escape" subject context
  | .task => Lean.Json.arr #[Lean.toJson "escape", Lean.toJson subject, Lean.toJson context,
      Lean.toJson (taskRequestCount injection), Lean.toJson (subject == "cancel")]

private def doneEvent (driver : CancelDriver) (injection : Option AsyncSite) : Lean.Json :=
  match driver with
  | .coroutine => Lean.Json.arr #[Lean.toJson "done"]
  | .task => Lean.Json.arr #[Lean.toJson "done",
      Lean.toJson (taskRequestCount injection), Lean.toJson false]

private def suspendAt (driver : CancelDriver) (injection : Option AsyncSite) (site : AsyncSite)
    (active : Option String) : List Lean.Json × Bool :=
  let waiting := [transfer "await" site.name active, tagged "suspend" site.name]
  if injection == some site then
    (waiting ++ [requestEvent driver site, deliveredEvent driver site], true)
  else (waiting ++ [transfer "resume" site.name active], false)

private def cancelWith (driver : CancelDriver) (injection : Option AsyncSite) (bodyFault : Bool)
    (choice : ExitChoice) : List Lean.Json :=
  let (enterWait, enterCancelled) := suspendAt driver injection .enter none
  let entering := Lean.Json.arr #[Lean.toJson "enter"] :: enterWait
  let escaped := escapeEvent driver injection
  if enterCancelled then entering ++ [escaped "cancel" none]
  else
    let (bodyWait, bodyCancelled) := suspendAt driver injection .body none
    let incoming : Option String :=
      if bodyCancelled then some "cancel" else if bodyFault then some "body" else none
    let exit := Lean.Json.arr #[Lean.toJson "exit", Lean.toJson incoming, Lean.toJson incoming,
      Lean.toJson true, Lean.toJson true]
    let (exitWait, exitCancelled) := suspendAt driver injection .exit incoming
    let exiting := entering ++ (Lean.Json.arr #[Lean.toJson "body"] :: bodyWait) ++ [exit] ++ exitWait
    if exitCancelled then exiting ++ [escaped "cancel" incoming]
    else
      let (testTruth, decision) := resolveExit incoming.isSome choice
      let truth := if testTruth then [Lean.Json.arr #[Lean.toJson "truth", Lean.toJson incoming]] else []
      let terminal := match decision with
        | .resume => [Lean.Json.arr #[Lean.toJson "after"], doneEvent driver injection]
        | .preserve => [escaped (incoming.getD "") none]
        | .replace => [escaped "exit" incoming]
      exiting ++ truth ++ terminal

private def cancelInside := cancelWith .coroutine

private theorem suppressed_task_cancellation_retains_request_count :
    (cancelWith .task (some .body) false .suppress).getLast? =
      some (Lean.Json.arr #[Lean.toJson "done", Lean.toJson (1 : Nat), Lean.toJson false]) := rfl

private theorem cancelled_entry_does_not_consult_body_or_exit (bodyFault : Bool)
    (choice : ExitChoice) :
    cancelInside (some .enter) bodyFault choice =
      cancelInside (some .enter) false .propagate := rfl

private theorem cancelled_exit_does_not_consult_the_exit_result (bodyFault : Bool)
    (choice : ExitChoice) :
    cancelInside (some .exit) bodyFault choice =
      cancelInside (some .exit) bodyFault .propagate := by
  cases bodyFault <;> rfl

private def parseInjection : String → Except String (Option AsyncSite)
  | "none" => pure none
  | "enter" => pure (some .enter)
  | "body" => pure (some .body)
  | "exit" => pure (some .exit)
  | _ => throw "unmodeled async context cancellation site"

private def probeContextCancel (driver : CancelDriver) (row : Lean.Json) : Except String Lean.Json := do
  let site ← row.getObjValAs? String "cancel_at" >>= parseInjection
  let body ← row.getObjValAs? Bool "body_fault"
  let exit ← row.getObjValAs? String "exit_action" >>= parseExitChoice
  return Lean.toJson (cancelWith driver site body exit)

def asyncContextCancelOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM (probeContextCancel .coroutine)

def asyncContextTaskCancelOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM (probeContextCancel .task)


/-! ExitStack's explicit registration and transfer protocol. This does not
re-model the exception-aware with-statement or manager-stack exit rules. -/
private inductive TransferMode where
  | noPop | base | subclass | failingSubclass
  deriving DecidableEq

private inductive RegisteredExit where
  | plain (pushesNew : Bool) | pushed | reentrant

private def drainRegistered : Nat → List RegisteredExit → List String
  | 0, _ => []
  | _ + 1, [] => []
  | fuel + 1, .plain pushesNew :: rest =>
    "plain/arguments" :: drainRegistered fuel
      (if pushesNew then .reentrant :: rest else rest)
  | fuel + 1, .pushed :: rest => "exit/no-exception" :: drainRegistered fuel rest
  | fuel + 1, .reentrant :: rest => "reentrant" :: drainRegistered fuel rest

private def transferRegistered (mode : TransferMode) (registered : List RegisteredExit) :
    List RegisteredExit × List RegisteredExit × List String :=
  match mode with
  | .noPop => (registered, [], ["no-transfer"])
  | .base => ([], registered, ["pop/base"])
  | .subclass => ([], registered, ["subclass/init", "pop/subclass"])
  | .failingSubclass => (registered, [], ["subclass/init", "pop/same-exception"])

private theorem failed_pop_preserves_source (entries : List RegisteredExit) :
    (transferRegistered .failingSubclass entries).1 = entries := rfl

private theorem successful_pop_transfers_without_draining (entries : List RegisteredExit) :
    transferRegistered .subclass entries = ([], entries, ["subclass/init", "pop/subclass"]) := rfl

private theorem reentrant_registration_precedes_earlier_exit :
    drainRegistered 4 [.plain true, .pushed] =
      ["plain/arguments", "reentrant", "exit/no-exception"] := rfl

private def probeExitStackRegistration (row : Lean.Json) : Except String Lean.Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let tag ← row.getObjValAs? String "mode"
  let mode ← match tag with
    | "no-pop" => pure TransferMode.noPop
    | "base" => pure .base
    | "subclass" => pure .subclass
    | "failing-subclass" => pure .failingSubclass
    | _ => throw "unknown ExitStack transfer mode"
  let reentrant ← row.getObjValAs? Bool "reentrant"
  let initial := if mode == .subclass || mode == .failingSubclass then ["subclass/init"] else []
  let (source, target, transfer) := transferRegistered mode [.plain reentrant, .pushed]
  let trace := initial ++ ["push/same", "callback/same"] ++ transfer ++
    ["close/source"] ++ drainRegistered 4 source ++
    (if mode == .base || mode == .subclass then ["close/target"] ++ drainRegistered 4 target else []) ++
    ["close/again"]
  return Lean.toJson trace

def exitStackRegistrationOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeExitStackRegistration

end MoltPython.Spec
