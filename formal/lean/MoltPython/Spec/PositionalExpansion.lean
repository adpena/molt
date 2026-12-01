import Lean.Data.Json

/-! Callback observations for a generic iterable used as one `*arg`.
The script starts after operand evaluation and does not model exact-list
or tuple fast paths, allocator failures, or finalizer timing. -/
set_option autoImplicit false

namespace MoltPython.Spec

inductive LengthReply where
  | missing
  | valid
  | typeError
  | raises
  deriving Lean.FromJson

inductive HintReply where
  | missing
  | valid
  | typeError
  | notImplemented
  | nonInteger
  | negative
  | raises
  deriving Lean.FromJson

inductive StarFailure where
  | iter | length | hint | hintType | hintValue | next

inductive StarEvent where
  | iter | length | hint | next | target
  deriving DecidableEq

structure StarScript where
  iterFails : Bool
  length : LengthReply
  hint : HintReply
  values : List Int
  nextFails : Bool
  deriving Lean.FromJson

private def consumeIterator (events : List StarEvent) (script : StarScript) :
    List StarEvent × Except StarFailure (List Int) :=
  let consumed := events ++ List.replicate (script.values.length + 1) .next
  if script.nextFails then (consumed, .error .next)
  else (consumed ++ [.target], .ok script.values)

private def consumeWithHint (events : List StarEvent) (script : StarScript) :
    List StarEvent × Except StarFailure (List Int) :=
  match script.hint with
  | .missing => consumeIterator events script
  | .valid | .notImplemented | .typeError => consumeIterator (events ++ [.hint]) script
  | .nonInteger => (events ++ [.hint], .error .hintType)
  | .negative => (events ++ [.hint], .error .hintValue)
  | .raises => (events ++ [.hint], .error .hint)

def expandPositionals (skipLength : Bool) (script : StarScript) : List StarEvent × Except StarFailure (List Int) :=
  if script.iterFails then ([.iter], .error .iter)
  else if skipLength then consumeIterator [.iter] script else
  match script.length with
  | .missing => consumeWithHint [.iter] script
  | .valid => consumeIterator [.iter, .length] script
  | .typeError => consumeWithHint [.iter, .length] script
  | .raises => ([.iter, .length], .error .length)

theorem iterator_failure_precedes_length_and_target (skipLength : Bool) (script : StarScript)
    (failure : script.iterFails = true) :
    expandPositionals skipLength script = ([.iter], .error .iter) := by
  simp [expandPositionals, failure]

theorem valid_length_suppresses_hint (script : StarScript)
    (ready : script.iterFails = false) (lengthOK : script.length = .valid) :
    expandPositionals false script =
      expandPositionals false { script with hint := .missing } := by
  simp [expandPositionals, ready, lengthOK, consumeIterator]

theorem direct_modern_ignores_size_methods (script : StarScript) :
    expandPositionals true script =
      expandPositionals true { script with length := .missing, hint := .missing } := by
  simp [expandPositionals, consumeIterator]

open Lean

private def eventString : StarEvent → String
  | .iter => "iter"
  | .length => "len"
  | .hint => "hint"
  | .next => "next"
  | .target => "target"

private def errorRecord : StarFailure → String × Option String
  | .iter => ("RuntimeError", some "iter")
  | .length => ("RuntimeError", some "len")
  | .hint => ("RuntimeError", some "hint")
  | .hintType => ("TypeError", none)
  | .hintValue => ("ValueError", none)
  | .next => ("RuntimeError", some "next")

def positionalExpansionOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun row => do
    let minor ← row.getObjValAs? Nat "minor"
    if !([12, 13, 14, 15] : List Nat).contains minor then throw "unsupported Python minor"
    let script ← row.getObjValAs? StarScript "script"
    let leading ← row.getObjValAs? (List Int) "prefix"
    let (trace, outcome) := expandPositionals (minor >= 14 && leading.isEmpty) script
    let result := match outcome with
      | .ok values => Json.mkObj [("return", toJson (leading ++ values))]
      | .error tag =>
        let (name, origin) := errorRecord tag
        Json.mkObj [("raise", toJson name), ("identity", toJson origin)]
    return Json.mkObj [("events", toJson (trace.map eventString)), ("outcome", result)]

end MoltPython.Spec
