import Lean.Data.Json

/-! Bounded asynchronous generator control and linear ownership of each awaitable.
No internal suspension on a second awaitable is modeled here. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive AsyncStage where
  | fresh | first | second | closed

private inductive AsyncAction where
  | next | sendNone | sendValue | throwError | close
  deriving DecidableEq

private def AsyncAction.parse (s : String) : Except String AsyncAction :=
  match s with
  | "next" => pure .next
  | "send_none" => pure .sendNone
  | "send_value" => pure .sendValue
  | "throw" => pure .throwError
  | "close" => pure .close
  | _ => throw "unmodeled asynchronous generator action"

private inductive AwaitableKind where
  | iteration | control

private def AsyncAction.awaitableKind : AsyncAction → AwaitableKind
  | .throwError | .close => .control
  | _ => .iteration

private def AwaitableKind.reuseMessage : AwaitableKind → String
  | .iteration => "cannot reuse already awaited __anext__()/asend()"
  | .control => "cannot reuse already awaited aclose()/athrow()"

private structure AsyncStep where
  stage : AsyncStage
  events : List String
  result : String

private def advanceAsync (stage : AsyncStage) (action : AsyncAction) : AsyncStep :=
  match stage, action with
  | .fresh, .sendValue => ⟨.fresh, [], "raise:TypeError"⟩
  | .fresh, .throwError => ⟨.closed, [], "same:LookupError"⟩
  | .fresh, .close => ⟨.closed, [], "return:none"⟩
  | .fresh, _ => ⟨.first, ["enter"], "return:11"⟩
  | .closed, .throwError | .closed, .close => ⟨.closed, [], "return:none"⟩
  | .closed, _ => ⟨.closed, [], "raise:StopAsyncIteration"⟩
  | _, .throwError => ⟨.closed, ["finally"], "same:LookupError"⟩
  | _, .close => ⟨.closed, ["caught_close", "finally"], "return:none"⟩
  | .first, _ =>
      let value := if action == .sendValue then "7" else "none"
      ⟨.second, ["receive:" ++ value], "return:" ++ value⟩
  | .second, _ => ⟨.closed, ["after_second", "finally"], "raise:StopAsyncIteration"⟩

private inductive AsyncAwaitable where
  | ready (action : AsyncAction)
  | spent (kind : AwaitableKind)

private def pollAsync (stage : AsyncStage) (awaitable : AsyncAwaitable) :
    AsyncStep × AsyncAwaitable :=
  match awaitable with
  | .ready action => (advanceAsync stage action, .spent action.awaitableKind)
  | .spent kind => (⟨stage, [], "raise:RuntimeError:" ++ kind.reuseMessage⟩, .spent kind)

private theorem spent_awaitable_preserves_generator (stage : AsyncStage) (kind : AwaitableKind) :
    (pollAsync stage (.spent kind)).1.stage = stage ∧
    (pollAsync stage (.spent kind)).1.events = [] := by
  exact ⟨rfl, rfl⟩

private def probeAsync (row : Lean.Json) : Except String Lean.Json := do
  let keys ← row.getObjValAs? (List String) "actions"
  if keys.length != 3 then throw "expected three asynchronous generator actions"
  let actions ← keys.mapM AsyncAction.parse
  let (_, observations) := (actions ++ (List.replicate 3 AsyncAction.next)).foldl
    (fun (stage, out) action =>
      let (step, spent) := pollAsync stage (.ready action)
      let (retry, _) := pollAsync step.stage spent
      let frameClosed := match step.stage with | .closed => true | _ => false
      (retry.stage, out ++ [Lean.Json.mkObj [
        ("create", Lean.toJson ([] : List String)), ("events", Lean.toJson step.events),
        ("result", Lean.toJson step.result), ("reuse_events", Lean.toJson retry.events),
        ("reuse_result", Lean.toJson retry.result), ("frame_closed", Lean.toJson frameClosed)]]))
    (AsyncStage.fresh, [])
  return Lean.toJson observations

def asyncGeneratorOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probeAsync

/-! Cancellation while a child awaits a pending Future. Only the observed
single cancellation delivery is modeled, not event-loop scheduling. -/

private inductive CancellationHandler where
  | propagate | recover | replace

private structure CancellationOutcome where
  result : Lean.Json
  taskCancelled : Bool
  frameClosed : Bool

private def handleCancellation : CancellationHandler → CancellationOutcome
  | .propagate =>
      ⟨Lean.Json.mkObj [("raise", Lean.toJson "CancelledError"), ("same", Lean.toJson true)],
        true, true⟩
  | .recover => ⟨Lean.Json.mkObj [("yield", Lean.toJson "recovered")], false, false⟩
  | .replace =>
      ⟨Lean.Json.mkObj [("raise", Lean.toJson "LookupError"), ("context_same", Lean.toJson true)],
        false, true⟩

private def generatorCleanup (closed : Bool) : List String :=
  if closed then [] else ["generator_finally"]

private theorem cleanup_is_not_repeated_after_cancellation (handler : CancellationHandler) :
    generatorCleanup (!(handleCancellation handler).frameClosed) ++
    generatorCleanup (handleCancellation handler).frameClosed = ["generator_finally"] := by
  cases handler <;> rfl

private def probeAsyncCancellation (row : Lean.Json) : Except String Lean.Json := do
  let mode ← row.getObjValAs? String "mode"
  let handler ← match mode with
    | "propagate" => pure CancellationHandler.propagate
    | "recover" => pure CancellationHandler.recover
    | "replace" => pure CancellationHandler.replace
    | _ => throw "unmodeled cancellation handler"
  let message ← row.getObjValAs? (Option String) "message"
  let result := handleCancellation handler
  return Lean.Json.mkObj [
    ("events", Lean.toJson (["generator_enter", "child_enter", "child_finally", "cancel_caught"] ++
      generatorCleanup (!result.frameClosed))),
    ("args", Lean.toJson (message.toList)),
    ("result", result.result),
    ("task_cancelled", Lean.toJson result.taskCancelled),
    ("child_cancelled", Lean.toJson true),
    ("frame_closed", Lean.toJson result.frameClosed),
    ("close_events", Lean.toJson (generatorCleanup result.frameClosed))]

def asyncGeneratorCancellationOutputs (inputs : List Lean.Json) :
    Except String (List Lean.Json) :=
  inputs.mapM probeAsyncCancellation

end MoltPython.Spec
