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

end MoltPython.Spec
