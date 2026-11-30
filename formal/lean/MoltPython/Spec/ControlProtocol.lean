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

end MoltPython.Spec
