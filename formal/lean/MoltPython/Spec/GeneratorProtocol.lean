import Lean.Data.Json

/-! Bounded synchronous generator control with a live exception handler and
comparison of return payloads across the 3.13 close result change. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive Stage where
  | fresh | firstYield | secondYield | ignoredClose | closed
  deriving DecidableEq

private inductive Action where
  | next | sendNone | sendValue | throwError | close
  deriving DecidableEq

private inductive CloseHandler where
  | propagate | returnValue | ignore
  deriving DecidableEq

private def Action.parse (key : String) : Except String Action :=
  match key with
  | "next" => pure .next
  | "send_none" => pure .sendNone
  | "send_value" => pure .sendValue
  | "throw" => pure .throwError
  | "close" => pure .close
  | _ => throw "unmodeled generator action"

private def transition (minor : Nat) (handler : CloseHandler) (stage : Stage) (action : Action) :
    Stage × List String × String :=
  match stage, action with
  | .closed, .throwError => (.closed, [], "same:LookupError")
  | .closed, .close => (.closed, [], "close:none")
  | .closed, _ => (.closed, [], "stop:none")
  | .fresh, .sendValue => (.fresh, [], "raise:TypeError")
  | .fresh, .throwError => (.closed, [], "same:LookupError")
  | .fresh, .close => (.closed, [], "close:none")
  | .fresh, _ => (.firstYield, ["enter"], "yield:11")
  | .ignoredClose, .close => (.closed, ["finally"], "close:none")
  | _, .throwError => (.closed, ["finally"], "same:LookupError")
  | _, .close =>
      match handler with
      | .propagate => (.closed, ["caught_close", "finally"], "close:none")
      | .returnValue =>
          (.closed, ["caught_close", "finally"], if minor >= 13 then "close:17" else "close:none")
      | .ignore => (.ignoredClose, ["caught_close"], "raise:RuntimeError")
  | .firstYield, _ =>
      let value := if action == .sendValue then "7" else "none"
      (.secondYield, ["received:" ++ value], "yield:" ++ value)
  | .secondYield, _ => (.closed, ["after_second", "finally"], "stop:23")
  | .ignoredClose, _ => (.closed, ["after_ignored", "finally"], "stop:29")

private theorem closed_never_executes (minor : Nat) (handler : CloseHandler) (action : Action) :
    (transition minor handler .closed action).2.1 = [] := by
  cases action <;> rfl

private def probe (row : Lean.Json) : Except String Lean.Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if !([12, 13, 14, 15].contains minor) then throw "unmodeled generator minor"
  let variation ← row.getObjValAs? String "handler"
  let handler ← match variation with
    | "propagate" => pure CloseHandler.propagate
    | "return" => pure CloseHandler.returnValue
    | "ignore" => pure CloseHandler.ignore
    | _ => throw "unmodeled generator close handler"
  let keys ← row.getObjValAs? (List String) "actions"
  if keys.length != 3 then throw "expected three generator actions"
  let actions ← keys.mapM Action.parse
  let (_, observations) := (actions ++ [Action.next, Action.next, Action.next]).foldl
    (fun (stage, out) action =>
      let (next, events, result) := transition minor handler stage action
      (next, out ++ [Lean.Json.mkObj [
        ("events", Lean.toJson events), ("result", Lean.toJson result)]]))
    (Stage.fresh, [])
  return Lean.toJson observations

def generatorControlOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probe

end MoltPython.Spec
