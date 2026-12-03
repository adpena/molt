import Lean.Data.Json

namespace MoltPython.Spec.AsyncIterationBoundary

open Lean

private def raised (kind message : String) : Json := .arr #[toJson kind, toJson message]

private def getIterFailure (forLoop : Bool) (minor : Nat) (missing : Bool)
    (received : String) (qualified : Bool := false) : Json :=
  if missing then
    if forLoop then raised "TypeError" "'async for' requires an object with __aiter__ method, got Source"
    else raised "TypeError" "'Source' object is not an async iterable"
  else if forLoop then
    raised "TypeError" ("'async for' received an object from __aiter__ that does not implement __anext__: " ++ received)
  else if minor >= 15 then
    let namePrefix := if qualified then "boundary_fixture." else ""
    raised "TypeError" (namePrefix ++ "Source.__aiter__() must return an async iterator, not " ++ namePrefix ++ received)
  else raised "TypeError" ("aiter() returned not an async iterator of type '" ++ received ++ "'")

private def callIterator (minor : Nat) (scenario : String) (qualified : Bool) : Except String Json := do
  let (result, trace) ← match scenario with
    | "missing" => pure (getIterFailure false minor true "", [])
    | "none-hook" => pure (raised "TypeError" "'NoneType' object is not callable", [])
    | "candidate-next-missing" => pure (getIterFailure false minor false "Candidate" qualified, ["aiter"])
    | "candidate-next-none" => pure (.arr #[toJson "ok",toJson "Candidate"], ["aiter"])
    | "awaitable-hook" => pure (getIterFailure false minor false "Awaitable" qualified, [])
    | _ => throw "unknown aiter scenario"
  return .arr #[result,toJson (trace : List String)]

inductive Advance where
  | value | callStop | callFail | awaitStop | awaitFail | invalidAwaitable
  deriving DecidableEq

private def phasedError (phase kind detail : String) : Json :=
  .arr #[toJson phase,toJson kind,toJson detail]

private def value (result : Int) : Json := .arr #[toJson "result",toJson result]

/-- A default applies to StopAsyncIteration raised by the awaitable, never
    to a failure while obtaining that awaitable from the source slot. -/
private def callNext (minor : Nat) (withDefault : Bool) (scenario : Advance) :
    Json × List String :=
  match scenario with
  | .callStop => (phasedError "call" "StopAsyncIteration" "sync", [])
  | .callFail => (phasedError "call" "LookupError" "sync", [])
  | .awaitStop => (if withDefault then value 45 else phasedError "await" "StopAsyncIteration" "await",
      ["await"])
  | .awaitFail => (phasedError "await" "LookupError" "await", ["await"])
  | .invalidAwaitable =>
    (phasedError "await" "TypeError" (if minor >= 14 then "'int' object can't be awaited"
     else "object int can't be used in 'await' expression"), [])
  | .value => (value 7, ["await"])

private theorem default_cannot_catch_call_stop (version : Nat) :
    callNext version true .callStop = callNext version false .callStop := rfl

private theorem awaited_stop_is_the_default_boundary (version : Nat) :
    callNext version true .awaitStop = (value 45, ["await"]) := rfl

private def parseAdvance (key : String) : Except String Advance :=
  match key with
  | "value" => .ok .value
  | "sync-stop" => .ok .callStop
  | "sync-fail" => .ok .callFail
  | "await-stop" => .ok .awaitStop
  | "await-fail" => .ok .awaitFail
  | "nonawaitable" => .ok .invalidAwaitable
  | _ => .error "unknown anext observation"

private def loopObservation (minor : Nat) (scenario : String) : Except String Json :=
  match scenario with
  | "missing" => pure (getIterFailure true minor true "")
  | "initial-none" | "next-none" => pure (raised "TypeError" "'NoneType' object is not callable")
  | "bad-result" => pure (getIterFailure true minor false "Candidate")
  | "non-awaitable" => pure (raised "TypeError" "'async for' received an invalid object from __anext__: int")
  | "sync-stop" | "await-stop" => pure (.arr #[toJson "result",toJson "end"])
  | _ => throw "unknown async for scenario"

private def invalidNextResult (name cause detail : String) : Json :=
  .arr #[toJson "TypeError",
    toJson ("'async for' received an invalid object from __anext__: " ++ name),
    raised cause detail, toJson true]

private def admissionObservation (minor : Nat) (scenario : String) : Except String Json := do
  let ended : Json := .arr #[toJson "result", toJson "end"]
  let (event, trace) ← match scenario with
    | "admission-stop" => pure (invalidNextResult "A" "StopAsyncIteration" "admission sentinel",
        ["anext", "await-lookup"])
    | "admission-lookup" => pure (invalidNextResult "A" "LookupError" "admission err",
        ["anext", "await-lookup"])
    | "anext-stop" => pure (ended, ["anext"])
    | "drive-stop" => pure (ended, ["anext", "await-lookup", "drive"])
    | "nonawaitable" =>
      let message := if minor >= 14 then "'int' object can't be awaited"
        else "object int can't be used in 'await' expression"
      pure (invalidNextResult "int" "TypeError" message, ["anext"])
    | "bad-await-result" =>
      let message := if minor >= 15 then "A.__await__() must return an iterator, not int"
        else "__await__() returned non-iterator of type 'int'"
      pure (invalidNextResult "A" "TypeError" message, ["anext", "await-lookup"])
    | _ => throw "unknown async loop await admission"
  return .arr #[event, toJson (trace : List String)]

private theorem admission_stop_is_not_loop_exhaustion (minor : Nat) :
    admissionObservation minor "admission-stop" ≠ admissionObservation minor "drive-stop" := by
  let rejected : Json := .arr #[
    invalidNextResult "A" "StopAsyncIteration" "admission sentinel",
    toJson (["anext", "await-lookup"] : List String)]
  let ended : Json := .arr #[
    .arr #[toJson "result", toJson "end"],
    toJson (["anext", "await-lookup", "drive"] : List String)]
  change (Except.ok rejected : Except String Json) ≠ .ok ended
  intro h
  let eventArity : Except String Json → Nat := fun x =>
    match x with
    | .ok (.arr a) =>
      match (a[0]? : Option Json) with | some (Json.arr e) => e.size | _ => 0
    | _ => 0
  have differs : eventArity (.ok rejected) ≠ eventArity (.ok ended) := by decide
  exact differs (congrArg eventArity h)

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let route ← row.getObjValAs? String "route"
  let scenario ← row.getObjValAs? String "case"
  if ![12,13,14,15].contains minor then throw "unsupported Python minor"
  match route with
  | "aiter" => do
    let qualified ← row.getObjValAs? Bool "qualified"
    callIterator minor scenario qualified
  | "loop" => loopObservation minor scenario
  | "admission" => admissionObservation minor scenario
  | "anext" =>
    let useDefault ← row.getObjValAs? Bool "default"
    let (result, awaited) := callNext minor useDefault (← parseAdvance scenario)
    let initial := ["aiter","anext"]
    return .arr #[toJson initial,result,toJson (initial ++ awaited)]
  | _ => throw "unknown async iteration route"

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.AsyncIterationBoundary
