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
  | "anext" =>
    let useDefault ← row.getObjValAs? Bool "default"
    let (result, awaited) := callNext minor useDefault (← parseAdvance scenario)
    let initial := ["aiter","anext"]
    return .arr #[toJson initial,result,toJson (initial ++ awaited)]
  | _ => throw "unknown async iteration route"

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.AsyncIterationBoundary
