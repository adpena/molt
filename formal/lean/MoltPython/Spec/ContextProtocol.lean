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

private def exitTrace (raised bodyReturn : Bool) (choice : ExitChoice) : List Lean.Json :=
  let exit := Lean.Json.arr #[Lean.toJson "exit", Lean.toJson raised, Lean.toJson raised,
    Lean.toJson true, Lean.toJson raised]
  let truth := Lean.Json.arr #[Lean.toJson "truth", Lean.toJson true]
  exit :: if choice = .exitFails then [failure true raised]
          else if raised then truth :: match choice with
            | .suppress => [result false]
            | .propagate => [failure false false]
            | .truthFails => [failure true true]
            | .exitFails => []
          else [result bodyReturn]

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

private def probeContextProtocol (row : Lean.Json) : Except String Lean.Json := do
  let order ← match (← row.getObjValAs? String "version") with
    | "3.12" | "3.13" => pure [Method.enter, Method.exit]
    | "3.14" | "3.15" => pure [Method.exit, Method.enter]
    | _ => throw "unmodeled context-manager target Python"
  let scenario ← match (← row.getObjValAs? String "scenario") with
    | "normal" => pure Scenario.normal
    | "return" => pure Scenario.returned
    | "replace" => pure Scenario.replaceExit
    | "body" => pure Scenario.bodyFails
    | "bind" => pure Scenario.targetFails
    | "enter" => pure Scenario.enterFails
    | "enter-lookup" => pure (Scenario.lookupFails Method.enter)
    | "exit-lookup" => pure (Scenario.lookupFails Method.exit)
    | _ => throw "unmodeled context-manager entry"
  let choice ← match (← row.getObjValAs? String "disposition") with
    | "suppress" => pure ExitChoice.suppress
    | "propagate" => pure ExitChoice.propagate
    | "truth-raise" => pure ExitChoice.truthFails
    | "exit-raise" => pure ExitChoice.exitFails
    | _ => throw "unmodeled context-manager exit"
  return Lean.toJson (lifecycle order scenario choice)

def contextProtocolOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeContextProtocol

end MoltPython.Spec
