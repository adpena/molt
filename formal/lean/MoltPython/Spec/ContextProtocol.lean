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

private def probeAsyncContext (row : Lean.Json) : Except String Lean.Json := do
  let order ← row.getObjValAs? String "version" >>= parseContextLookupOrder
  let scenario ← row.getObjValAs? String "scenario"
  let stage ← if scenario == "enter-await" then pure Scenario.normal else parseContextScenario scenario
  let exit ← row.getObjValAs? String "disposition" >>= parseExitChoice
  return Lean.toJson (asyncLifecycle order stage (scenario == "enter-await") exit)

def asyncContextOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeAsyncContext

end MoltPython.Spec
