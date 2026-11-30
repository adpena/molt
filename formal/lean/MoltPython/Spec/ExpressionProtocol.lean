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

/-- Observe the shared chain rule with instrumented operand callbacks. The
callbacks evaluate the existing pure AST and append one label on entry. This
does not interpret Python calls or infer an exception class. -/
def comparisonOutputs (inputs : List Json) : Except String (List Json) := do
  inputs.mapM fun input => do
    let ops ← (← input.getObjValAs? (List String) "ops").mapM cmpOperator
    let raw ← input.getObjValAs? (Array Json) "operands"
    if ops.isEmpty || raw.size != ops.length + 1 then throw "invalid observed comparison chain"
    let probes ← raw.mapM fun j => do
      let label ← j.getObjValAs? String "label"
      let expr ← j.getObjVal? "value" >>= decodeExpr 128
      return (label, expr)
    let probe : Nat → OptionT (StateM (List String)) PyValue := fun index => do
      match probes[index]? with
      | none => failure
      | some (label, expr) =>
        OptionT.lift (modify (label :: ·))
        match evalPyExprDefault PyEnv.empty expr with
        | some value => pure value
        | none => failure
    let rights := (List.range ops.length).map (· + 1)
    let (result, effects) := (compareChainM probe ops.length 0 ops rights).run.run []
    let outcome := match result with
      | some b => Json.mkObj [("return", toJson b)]
      | none => Json.mkObj [("status", toJson "unclassified")]
    return Json.mkObj [("outcome", outcome), ("effects", toJson effects.reverse)]

end MoltPython.Spec
