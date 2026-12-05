import Lean.Data.Json

/-! Bounded multiplication dispatch of a single exact sequence and count-side hook.
The phase boundary is observable: a numeric value or exception ends dispatch;
only NotImplemented admits the count's index hook. No allocation proof. -/
namespace MoltPython.Spec.SequenceRepeatAdmission
set_option autoImplicit false
open Lean

inductive Reply where
  | decline
  | value (value : String)
  | error (className detail : String)
  deriving DecidableEq

inductive IndexReply where
  | count (count : Int)
  | error (className detail : String)
  deriving DecidableEq

inductive Result where
  | value (value : String)
  | error (className detail : String)
  | repeat (count : Nat)
  deriving DecidableEq

def dispatch (before : List String) (numeric : Reply) (index : IndexReply) :
    List String × Result :=
  match numeric with
  | .value value => (before, .value value)
  | .error cls detail => (before, .error cls detail)
  | .decline => match index with
    | .count count => (before ++ ["index"], .repeat count.toNat)
    | .error cls detail => (before ++ ["index"], .error cls detail)

theorem numeric_value_does_not_read_index (trace : List String) (value : String)
    (index : IndexReply) :
    dispatch trace (.value value) index = (trace, .value value) := rfl

theorem numeric_fault_does_not_read_index (trace : List String) (cls detail : String)
    (index : IndexReply) :
    dispatch trace (.error cls detail) index = (trace, .error cls detail) := rfl

theorem negative_repeat_is_empty (trace : List String) :
    dispatch trace .decline (.count (-1)) = (trace ++ ["index"], .repeat 0) := rfl

private def encode (kind : String) (result : Result) : Json :=
  match result with
  | .value value => toJson ["value", value]
  | .error cls detail => toJson ["error", cls, detail]
  | .repeat count => toJson ["repeat", kind, toString count]

private def run (row : Json) : Except String Json := do
  let kind ← row.getObjValAs? String "sequence"
  let reflected ← row.getObjValAs? Bool "count_on_left"
  let mode ← row.getObjValAs? String "mode"
  let count ← row.getObjValAs? Int "count"
  if !["list", "tuple", "str", "bytes", "bytearray"].contains kind ||
      count < -8 || count > 8 then
    throw "unsupported sequence repeat request"
  let traceStart := ["left", "right", if reflected then "mul" else "rmul"]
  let (numeric, index) ←
    match mode with
    | "index" => pure (Reply.decline, IndexReply.count count)
    | "value" => pure (Reply.value (if reflected then "numeric left" else "numeric right"),
                       IndexReply.count count)
    | "raise" => pure (Reply.error "RuntimeError" "multiply", IndexReply.count count)
    | "index-raise" => pure (Reply.decline, IndexReply.error "ValueError" "count")
    | _ => throw "unsupported sequence repeat mode"
  let (trace, outcome) := dispatch traceStart numeric index
  return Json.arr #[toJson trace, encode kind outcome]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM run
end MoltPython.Spec.SequenceRepeatAdmission
