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

private inductive NextBindFailure where
  | replacementAttribute | callableException | endLoop
  deriving DecidableEq

private def nextBindFailure (minor : Nat) (inLoop stop : Bool) : NextBindFailure :=
  if minor < 14 then .replacementAttribute
  else if inLoop && stop then .endLoop
  else .callableException

private theorem legacy_descriptor_stop_is_not_exhaustion :
    nextBindFailure 13 true true ≠ .endLoop := by decide

private theorem modern_descriptor_stop_is_exhaustion_only_in_loop :
    nextBindFailure 14 true true = .endLoop ∧
    nextBindFailure 14 false true = .callableException := by decide

private def legacySlotName (name : String) : String :=
  let bytes := name.toUTF8
  match String.fromUTF8? (bytes.extract 0 50) with
  | some clipped => clipped
  | none =>
    let clipped := [49,48,47].findSome? fun n => String.fromUTF8? (bytes.extract 0 n)
    clipped.getD "" ++ "�"

private def legacyNextMessage (name : String) : String :=
  "object " ++ legacySlotName name ++ " does not have __anext__ method"

private def observeNextDescriptor (minor : Nat) (call scenario : String) : Except String Json := do
  if !["loop", "plain", "default"].contains call then throw "unknown next call route"
  let inLoop := call == "loop"
  let initialTrace : Array Json :=
    (if inLoop then #[toJson "aiter"] else #[]) ++ #[.arr #[toJson "bind",toJson true,toJson true]]
  let fail kind message same := Json.arr #[
    toJson "raise", toJson (kind : String), toJson (message : String), toJson (same : Bool),
    toJson false, toJson false, Json.null]
  let result value := Json.arr #[toJson "result", value]
  let (event,trace) ← match scenario with
    | "bind-stop" | "bind-lookup" =>
      let stop := scenario == "bind-stop"
      let event := match nextBindFailure minor inLoop stop with
        | .replacementAttribute => fail "AttributeError" (legacyNextMessage "Iterator") false
        | .endLoop => result (.arr #[])
        | .callableException =>
          if stop then fail "StopAsyncIteration" "slot stop" true
          else fail "LookupError" "slot error" true
      pure (event, initialTrace)
    | "non-callable" => pure (fail "TypeError" "'int' object is not callable" false, initialTrace)
    | "value" | "replacement" =>
      let value := if inLoop then Json.arr #[toJson "value"] else toJson "value"
      let trace := initialTrace ++ #[toJson "call",toJson "drive"]
      let trace := if inLoop && scenario == "replacement" then trace.push (toJson "replacement") else trace
      pure (result value, trace)
    | _ => throw "unknown next descriptor scenario"
  return .arr #[event,.arr trace]

private def nextDescriptorDiagnostic (minor : Nat) (name slot : String) : Json :=
  let (kind, message) :=
    if minor < 14 then ("AttributeError", "object " ++ legacySlotName name ++ " does not have " ++ slot ++ " method")
    else ("LookupError", "lookup failed")
  .arr #[toJson kind,toJson message,toJson true,toJson true]

private inductive AnextDriverBoundary where
  | admission | iteration
  deriving DecidableEq

private def usesDefault (useDefault stopping : Bool) (phase : AnextDriverBoundary) : Bool :=
  useDefault && stopping && decide (phase = .iteration)

private theorem no_default_on_admission (stop : Bool) :
    usesDefault true stop .admission = false := by
  cases stop <;> decide

private theorem iteration_stop_uses_default :
    usesDefault true true .iteration = true := by decide

private def anextWrapperObservation (minor : Nat) (useDefault : Bool)
    (scenario : String) : Except String Json := do
  let err kind text same := Json.arr #[
    toJson "await-error",
    .arr #[toJson (kind : String), toJson (text : String), toJson (same : Bool), toJson false, toJson false]]
  let result verb value := Json.arr #[toJson (verb : String), toJson (value : String)]
  let admitted := ["anext", "await-admission"]
  let driven := admitted ++ ["drive-first"]
  let finalized := driven ++ ["drive-finally"]
  let retired := if useDefault then finalized ++ ["await-admission"] else finalized
  let stop (phase : AnextDriverBoundary) :=
    if usesDefault useDefault true phase then result "return" "fallback"
    else err "StopAsyncIteration" "stop" true
  let (event,trace) ← match scenario with
    | "admission-stop" => pure (stop .admission,admitted)
    | "admission-error" => pure (err "LookupError" "error" true,admitted)
    | "drive-stop" => pure (stop .iteration,finalized)
    | "drive-error" => pure (err "LookupError" "error" true,finalized)
    | "nonawaitable" =>
      let message := if minor >= 14 then "'int' object can't be awaited"
        else "object int can't be used in 'await' expression"
      pure (err "TypeError" message false,["anext"])
    | "bad-result" =>
      let message := if minor >= 15 then "observe.<locals>.Gate.__await__() must return an iterator, not int"
        else "__await__() returned non-iterator of type 'int'"
      pure (err "TypeError" message false,admitted)
    | "resume" =>
      if useDefault then
        pure (.arr #[toJson "yield-again",toJson "suspend",toJson "suspend"],
           retired ++ ["drive-first","drive-finally","await-admission"])
      else pure (result "return" "ready",driven ++ ["drive-resume","drive-finally"])
    | "close" => pure (result "closed" "suspend",retired)
    | "throw" => pure (err "LookupError" "error" true,retired)
    | _ => throw "unknown anext wrapper scenario"
  return .arr #[event,toJson (trace : List String)]

private inductive WrapperAuthority where
  | nativeCoroutine | freshAwaitable | failedAdmission
  deriving DecidableEq

private inductive WrapperDriverOutcome where
  | ready | reusedNative | fresh (turn : Nat) | originalError
  deriving DecidableEq

private def wrapperStep (authority : WrapperAuthority) (turn : Nat) : WrapperDriverOutcome :=
  match authority with
  | .nativeCoroutine => if turn == 0 then .ready else .reusedNative
  | .freshAwaitable => .fresh (turn * 2)
  | .failedAdmission => .originalError

private theorem custom_wrapper_has_no_terminal_replay :
    wrapperStep .freshAwaitable 0 ≠ wrapperStep .freshAwaitable 1 := by decide

private def wrapperResult : WrapperDriverOutcome → Json
  | .ready => .arr #[toJson "return", toJson "ready"]
  | .reusedNative => .arr #[toJson "raise", toJson "RuntimeError",
      toJson "cannot reuse already awaited coroutine"]
  | .fresh index => .arr #[toJson "return", toJson index]
  | .originalError => .arr #[toJson "StopAsyncIteration", toJson "admission", toJson true]

private def wrapperReuseObservation (scenario : String) : Except String Json := do
  let authority ← match scenario with
    | "native" => pure WrapperAuthority.nativeCoroutine
    | "fresh" => pure WrapperAuthority.freshAwaitable
    | "failing" => pure WrapperAuthority.failedAdmission
    | _ => throw "unknown async wrapper reuse"
  let turns := .arr ((#[0,1] : Array Nat).map fun index => wrapperResult (wrapperStep authority index))
  return match authority with
  | .nativeCoroutine => .arr #[.arr #[toJson "anext_awaitable",toJson true,toJson true],turns]
  | .freshAwaitable => .arr #[turns, .arr ((#[0,1] : Array Nat).flatMap fun index =>
      #[.arr #[toJson "admit",toJson (index * 2)],.arr #[toJson "advance",toJson (index * 2)]])]
  | .failedAdmission => .arr #[turns,toJson (["admit","admit"] : List String)]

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
  | "anext-wrapper-reuse" => wrapperReuseObservation scenario
  | "anext-wrapper" =>
    anextWrapperObservation minor (← row.getObjValAs? Bool "default") scenario
  | "next-descriptor" =>
    observeNextDescriptor minor (← row.getObjValAs? String "call") scenario
  | "next-descriptor-diagnostic" =>
    let slot ← row.getObjValAs? String "slot"
    if !["__aiter__", "__anext__", "__await__"].contains slot then throw "unknown async descriptor slot"
    return nextDescriptorDiagnostic minor (← row.getObjValAs? String "name") slot
  | "anext" =>
    let useDefault ← row.getObjValAs? Bool "default"
    let (result, awaited) := callNext minor useDefault (← parseAdvance scenario)
    let initial := ["aiter","anext"]
    return .arr #[toJson initial,result,toJson (initial ++ awaited)]
  | _ => throw "unknown async iteration route"

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.AsyncIterationBoundary
