import Lean.Data.Json

/-! CPython binary percent payload admission, not general formatting. -/
set_option autoImplicit false

namespace MoltPython.Spec.BytesPercent
open Lean

private inductive Source where
  | storage | converted | invalid | fault | buffer | unsupported

private def run (kind : Source) (precision : Option Nat) (mutable : Bool) : Json :=
  let result (effects : List String) (answer : List Json) :=
    Json.arr #[toJson effects, .arr answer.toArray]
  let success (effects : List String) (data : List Nat) :=
    result effects [toJson "return", toJson (if mutable then "bytearray" else "bytes"),
      toJson (data.take (precision.getD data.length))]
  let failure (effects : List String) (error : String) (same : Bool) :=
    result effects [toJson "error", toJson error, toJson same]
  match kind with
  | .storage => success [] [82, 65, 87]
  | .converted => success ["bytes"] [67, 79, 78, 86]
  | .invalid => failure ["bytes"] "TypeError" false
  | .fault => failure ["bytes"] "RuntimeError" true
  | .buffer => success ["buffer", "release"] [82, 65, 87]
  | .unsupported => failure [] "TypeError" false

private theorem bytes_error_does_not_fall_back (precision : Option Nat) (mutable : Bool) :
    run .fault precision mutable =
      Json.arr #[toJson (["bytes"] : List String),
        .arr #[toJson "error", toJson "RuntimeError", toJson true]] := rfl

private def probe (row : List String) : Except String Json := do
  let [operand, receiver, conversion, prec] := row
    | throw "expected four binary format inputs"
  if !["bytes", "bytearray"].contains receiver then throw "invalid receiver"
  if !["b", "s"].contains conversion then throw "invalid conversion"
  let precision ← match prec with
    | "all" => pure none
    | "0" => pure (some 0)
    | "2" => pure (some 2)
    | _ => throw "invalid precision"
  let kind ← match operand with
    | "bytes-subclass" | "bytearray-subclass" => pure Source.storage
    | "both-good" => pure Source.converted
    | "both-bad" => pure Source.invalid
    | "both-raises" => pure Source.fault
    | "buffer" => pure Source.buffer
    | "unsupported" => pure Source.unsupported
    | _ => throw "invalid operand"
  return run kind precision (receiver == "bytearray")

def outputs (inputs : List (List String)) : Except String (List Json) :=
  inputs.mapM probe

end MoltPython.Spec.BytesPercent
