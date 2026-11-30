import Lean.Data.Json
import MoltPython.Semantics.EvalExpr

namespace MoltPython.Spec

open Lean

private def binOperator : String → Except String BinOp
  | "+" => .ok .add
  | "-" => .ok .sub
  | "*" => .ok .mul
  | "//" => .ok .floorDiv
  | "%" => .ok .mod
  | other => .error s!"unmodeled expression operator: {other}"

private def cmpOperator : String → Except String CompareOp
  | "==" => .ok .eq
  | "!=" => .ok .notEq
  | "<" => .ok .lt
  | "<=" => .ok .ltE
  | ">" => .ok .gt
  | ">=" => .ok .gtE
  | other => .error s!"unmodeled comparison operator: {other}"

/-- Decode into the existing source AST. This function owns JSON syntax only. -/
def decodeExpr : Nat → Json → Except String PyExpr
  | 0, _ => .error "expression nesting limit exceeded"
  | fuel + 1, j => do
    let tag ← j.getObjValAs? String "tag"
    let child := fun k => j.getObjVal? k >>= decodeExpr fuel
    let children := fun k => do
      let xs ← j.getObjValAs? (List Json) k
      xs.mapM (decodeExpr fuel)
    match tag with
    | "int" => return .intLit (← j.getObjValAs? Int "value")
    | "bool" => return .boolLit (← j.getObjValAs? Bool "value")
    | "str" => return .strLit (← j.getObjValAs? String "value")
    | "none" => return .noneLit
    | "list" => return .listExpr (← children "items")
    | "tuple" => return .tupleExpr (← children "items")
    | "binary" =>
      return .binOp (← j.getObjValAs? String "op" >>= binOperator)
        (← child "left") (← child "right")
    | "neg" => return .unaryOp .neg (← child "value")
    | "not" => return .unaryOp .not (← child "value")
    | "if" => return .ifExpr (← child "test") (← child "then") (← child "else")
    | "and" | "or" =>
      return .boolOp (if tag == "and" then .and else .or) [← child "left", ← child "right"]
    | "compare" =>
      let ops ← (← j.getObjValAs? (List String) "ops").mapM cmpOperator
      let rights ← children "rights"
      if ops.isEmpty || ops.length != rights.length then throw "invalid comparison chain"
      return .compare (← child "left") ops rights
    | "subscript" => return .subscript (← child "value") (← child "index")
    | _ => throw s!"unmodeled expression tag: {tag}"

private def scalar (tag : String) (value : Json) : Json :=
  Json.mkObj [("tag", toJson tag), ("value", value)]

private def encodeValue : Nat → PyValue → Option Json
  | 0, _ => none
  | fuel + 1, value => do
    match value with
    | .intVal n => return scalar "int" (toJson n)
    | .boolVal b => return scalar "bool" (toJson b)
    | .strVal s => return scalar "str" (toJson s)
    | .noneVal => return Json.mkObj [("tag", toJson "none")]
    | .listVal elts | .tupleVal elts =>
      let tag := match value with | .listVal _ => "list" | _ => "tuple"
      return Json.mkObj [("tag", toJson tag), ("items", toJson (← elts.mapM (encodeValue fuel)))]
    | _ => none

def expressionOutputs (inputs : List Json) : Except String (List Json) := do
  inputs.mapM fun input => do
    let expr ← decodeExpr 128 input
    match evalPyExprDefault PyEnv.empty expr >>= encodeValue 128 with
    | some value => return Json.mkObj [("return", value)]
    | none =>
      -- The legacy evaluator cannot distinguish exceptions from unsupported
      -- behavior. Do not fabricate an exception class or a value.
      return Json.mkObj [("status", toJson "unclassified")]

private structure OperandProbe where
  label : String
  expression : PyExpr
  truthFails : Bool

private abbrev TraceM := OptionT (StateM (List String))

private def decodeOperands (raw : Array Json) : Except String (Array OperandProbe) :=
  raw.mapM fun j => do
    let label ← j.getObjValAs? String "label"
    let expression ← j.getObjVal? "value" >>= decodeExpr 128
    let truthFails ← match j.getObjVal? "truth_fails" with
      | .error _ => pure false
      | .ok v => fromJson? v
    return ⟨label, expression, truthFails⟩

private def record (label : String) : TraceM Unit :=
  OptionT.lift (modify (label :: ·))

private def inspectOperand (eventKind : String) (probes : Array OperandProbe) (index : Nat) :
    TraceM (OperandProbe × PyValue) := do
  let some probe := probes[index]? | failure
  record (eventKind ++ probe.label)
  match evalPyExprDefault PyEnv.empty probe.expression with
  | some value => pure (probe, value)
  | none => failure

private def traceResult (outcome : Option Json) (effects : List String) : Json :=
  let outcome := outcome.getD (Json.mkObj [("status", toJson "unclassified")])
  Json.mkObj [("outcome", outcome), ("effects", toJson effects.reverse)]

/-- Observe the shared comparison rule with instrumented operand callbacks. -/
def comparisonOutputs (inputs : List Json) : Except String (List Json) := do
  inputs.mapM fun input => do
    let ops ← (← input.getObjValAs? (List String) "ops").mapM cmpOperator
    let raw ← input.getObjValAs? (Array Json) "operands"
    if ops.isEmpty || raw.size != ops.length + 1 then throw "invalid observed comparison chain"
    let probes ← decodeOperands raw
    let probe : Nat → TraceM PyValue := fun index => Prod.snd <$> inspectOperand "" probes index
    let rights := (List.range ops.length).map (· + 1)
    let (result, effects) := (compareChainM probe ops.length 0 ops rights).run.run []
    return traceResult (result.map fun b => Json.mkObj [("return", toJson b)]) effects

/-- Exercise the same Boolean rule with observable operand evaluation and
truth testing. A returned label witnesses selection, not general object identity. -/
def booleanOutputs (inputs : List Json) : Except String (List Json) := do
  inputs.mapM fun input => do
    let op ← input.getObjValAs? String "op"
    let op ← match op with
      | "and" => pure BoolOp.and
      | "or" => pure BoolOp.or
      | _ => throw "invalid observed Boolean operator"
    let probes ← input.getObjValAs? (Array Json) "operands" >>= decodeOperands
    let some first := probes[0]? | throw "invalid observed Boolean chain"
    if probes.size < 2 then throw "invalid observed Boolean chain"
    let truth : OperandProbe × PyValue → TraceM Bool := fun (probe, value) => do
      record ("truth:" ++ probe.label)
      if probe.truthFails then failure else pure value.truthy
    let (result, effects) :=
      (boolChainM (inspectOperand "eval:" probes) truth (boolContinuesOn op)
        (first, .noneVal) probes.size (List.range probes.size)).run.run []
    let outcome := result.bind fun (probe, value) =>
      (encodeValue 128 value).map fun j => Json.mkObj [("selected", toJson probe.label), ("return", j)]
    return traceResult outcome effects

end MoltPython.Spec
