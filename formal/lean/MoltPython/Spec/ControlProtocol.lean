import Lean.Data.Json
import MoltPython.Spec.StatementExit

namespace MoltPython.Spec

open Lean

private abbrev Token := StatementExit String String

private def decode (j : Json) : Except String Token := do
  let kind ← j.getObjValAs? String "kind"
  match kind with
  | "fallthrough" => return .fallthrough
  | "return" => return .returnValue (← j.getObjValAs? String "payload")
  | "raise" => return .raiseException (← j.getObjValAs? String "payload")
  | "break" => return .breakLoop
  | "continue" => return .continueLoop
  | "diverge" => return .diverge
  | _ => throw "unmodeled statement exit"

private def encode : Token → Json
  | .fallthrough => Json.mkObj [("kind", toJson "fallthrough")]
  | .returnValue v => Json.mkObj [("kind", toJson "return"), ("payload", toJson v)]
  | .raiseException e => Json.mkObj [("kind", toJson "raise"), ("payload", toJson e)]
  | .breakLoop => Json.mkObj [("kind", toJson "break")]
  | .continueLoop => Json.mkObj [("kind", toJson "continue")]
  | .diverge => Json.mkObj [("kind", toJson "diverge")]

def finallyOutputs (inputs : List (Json × Json)) : Except String (List Json) :=
  inputs.mapM fun (p, c) => do
    let pending ← decode p
    let cleanup ← decode c
    let (entered, outcome) := observeFinally pending fun _ => cleanup
    return Json.mkObj [("cleanup_entered", toJson entered), ("outcome", encode outcome)]

private abbrev LinkedException := ExceptionLinks String

private def encodeException (e : LinkedException) : Json :=
  Json.mkObj [("identity", toJson e.identity), ("context", toJson e.context),
    ("cause", toJson e.cause), ("suppressed", toJson e.suppressed)]

/-- Controlled try/finally observations using the existing statement-exit
rule. Optional identities name an outer handled exception and a fresh
exception raised from the try body. -/
def finallyExceptionOutputs (inputs : List Json) : Except String (List Json) := do
  inputs.mapM fun input => do
    let ambientId ← input.getObjValAs? (Option String) "ambient"
    let pendingId ← input.getObjValAs? (Option String) "pending"
    if pendingId.isSome && pendingId == ambientId then throw "pending exception must be distinct"
    let ambient := ambientId.map fun identity => ExceptionLinks.fresh identity none .implicit
    let pending : StatementExit Unit LinkedException :=
      match pendingId with
      | some identity => .raiseException (ExceptionLinks.fresh identity ambient .implicit)
      | none => .fallthrough
    let active := activeFinally pending ambient
    let action ← input.getObjVal? "cleanup"
    let kind ← action.getObjValAs? String "kind"
    let cleanup : Option LinkedException → StatementExit Unit LinkedException ← match kind with
      | "normal" => pure fun _ => .fallthrough
      | "reraise" =>
        if active.isNone then throw "bare re-raise without an active exception is outside this probe"
        else pure fun current => current.map StatementExit.raiseException |>.getD .fallthrough
      | "raise" => do
        let identity ← action.getObjValAs? String "identity"
        if some identity == pendingId || some identity == ambientId then
          throw "replacement exception must be fresh"
        let mode ← action.getObjValAs? String "cause_mode"
        let cause ← match mode with
          | "implicit" => pure RaiseCause.implicit
          | "suppress" => pure RaiseCause.suppress
          | "explicit" => do
            let cause ← action.getObjValAs? String "cause"
            if cause == identity then throw "self-cause is outside this probe"
            pure (RaiseCause.explicit cause)
          | _ => throw "unmodeled exception cause mode"
        pure fun current => .raiseException (ExceptionLinks.fresh identity current cause)
      | _ => throw "unmodeled finally exception action"
    let (entered, outcome) := observeFinallyWithActive pending ambient cleanup
    let raised := match outcome with
      | .raiseException e => some (encodeException e)
      | _ => none
    return Json.mkObj [("cleanup_entered", toJson entered),
      ("active", toJson (active.map (·.identity))), ("exception", toJson raised)]

end MoltPython.Spec
