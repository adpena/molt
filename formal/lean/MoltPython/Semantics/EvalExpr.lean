/-
  MoltPython.Semantics.EvalExpr -- Python expression evaluation.

  Pure, deterministic evaluation of Python expressions in an environment.
  Uses Option for partiality (type errors, missing variables) and fuel
  for recursion termination.

  This is the source-level analog of MoltTIR.Semantics.EvalExpr.
-/
import MoltPython.Env
import MoltPython.Spec.IntDivMod

set_option autoImplicit false

namespace MoltPython

/-- Evaluate a binary arithmetic/bitwise operator on two Python values.
    Handles int+int, int+float, float+float promotion, and string concatenation.
    Bitwise ops on Int are omitted (Lean's Int lacks HAnd/HOr/HXor instances);
    same approach as MoltTIR: fall to catch-all, add when needed. -/
def evalBinOp (op : BinOp) (a b : PyValue) : Option PyValue :=
  match op, a, b with
  -- int * int -> int
  | .add, .intVal x, .intVal y => some (.intVal (x + y))
  | .sub, .intVal x, .intVal y => some (.intVal (x - y))
  | .mul, .intVal x, .intVal y => some (.intVal (x * y))
  | .mod, .intVal x, .intVal y =>
      if y == 0 then none else some (.intVal (Spec.intFloorRemainder x y))
  | .floorDiv, .intVal x, .intVal y =>
      if y == 0 then none else some (.intVal (Spec.intFloorQuotient x y))
  | .pow, .intVal x, .intVal y =>
      if y < 0 then none    -- negative exponent yields float in CPython; model as error
      else some (.intVal (x ^ y.toNat))
  -- int * float -> float (promotion)
  | .add, .intVal x, .floatVal y => some (.floatVal (x + y))
  | .sub, .intVal x, .floatVal y => some (.floatVal (x - y))
  | .mul, .intVal x, .floatVal y => some (.floatVal (x * y))
  | .add, .floatVal x, .intVal y => some (.floatVal (x + y))
  | .sub, .floatVal x, .intVal y => some (.floatVal (x - y))
  | .mul, .floatVal x, .intVal y => some (.floatVal (x * y))
  -- float * float -> float
  | .add, .floatVal x, .floatVal y => some (.floatVal (x + y))
  | .sub, .floatVal x, .floatVal y => some (.floatVal (x - y))
  | .mul, .floatVal x, .floatVal y => some (.floatVal (x * y))
  -- string concatenation
  | .add, .strVal x, .strVal y => some (.strVal (x ++ y))
  -- string repetition (str * int)
  | .mul, .strVal s, .intVal n =>
      if n ≤ 0 then some (.strVal "")
      else some (.strVal (String.join (List.replicate n.toNat s)))
  | .mul, .intVal n, .strVal s =>
      if n ≤ 0 then some (.strVal "")
      else some (.strVal (String.join (List.replicate n.toNat s)))
  -- list concatenation
  | .add, .listVal x, .listVal y => some (.listVal (x ++ y))
  -- tuple concatenation
  | .add, .tupleVal x, .tupleVal y => some (.tupleVal (x ++ y))
  -- catch-all: type mismatch or unmodeled op (including bitwise)
  | _, _, _ => none

/-- Evaluate a unary operator. -/
def evalUnaryOp (op : UnaryOp) (a : PyValue) : Option PyValue :=
  match op, a with
  | .neg, .intVal x => some (.intVal (-x))
  | .neg, .floatVal x => some (.floatVal (-x))
  | .not, v => some (.boolVal (!v.truthy))
  | _, _ => none

-- Equation lemmas for evalUnaryOp (needed for nested inductive reduction)
@[simp] theorem evalUnaryOp_not (v : PyValue) :
    evalUnaryOp .not v = some (.boolVal (!v.truthy)) := rfl

/-- Evaluate a single comparison operator. -/
def evalCompareOp (op : CompareOp) (a b : PyValue) : Option Bool :=
  match op with
  | .eq => PyValue.pyEq a b
  | .notEq => (PyValue.pyEq a b).map (!·)
  | .lt => PyValue.pyLt a b
  | .gtE => (PyValue.pyLt a b).map (!·)
  | .gt => PyValue.pyLt b a
  | .ltE => (PyValue.pyLt b a).map (!·)
  | .is =>
      match a, b with
      | .noneVal, .noneVal => some true
      | .boolVal x, .boolVal y => some (x == y)
      | _, _ => some false
  | .isNot =>
      match a, b with
      | .noneVal, .noneVal => some false
      | .boolVal x, .boolVal y => some (x != y)
      | _, _ => some true
  | .«in» =>
      match b with
      | .listVal elts => some (elts.any fun e => PyValue.pyEq a e == some true)
      | .tupleVal elts => some (elts.any fun e => PyValue.pyEq a e == some true)
      | _ => none
  | .notIn =>
      match b with
      | .listVal elts => some (elts.all fun e => PyValue.pyEq a e != some true)
      | .tupleVal elts => some (elts.all fun e => PyValue.pyEq a e != some true)
      | _ => none

/-- List subscript with Python-style negative indexing. -/
def listSubscript (elts : List PyValue) (idx : Int) : Option PyValue :=
  let len : Int := elts.length
  let i := if idx < 0 then idx + len else idx
  if 0 ≤ i ∧ i < len then elts[i.toNat]? else none

/-- Dict lookup by key equality. -/
def dictLookup (entries : List (PyValue × PyValue)) (key : PyValue) : Option PyValue :=
  match entries with
  | [] => none
  | (k, v) :: rest =>
      if PyValue.pyEq key k == some true then some v
      else dictLookup rest key

/-- Evaluate a subscript operation. -/
def evalSubscript (container index : PyValue) : Option PyValue :=
  match container, index with
  | .listVal elts, .intVal idx => listSubscript elts idx
  | .tupleVal elts, .intVal idx => listSubscript elts idx
  | .dictVal entries, key => dictLookup entries key
  | _, _ => none

/-- Carry each evaluated right operand forward. Intermediate comparison
results may be truth-tested; the stopping false-y result and the final
result are returned as produced. -/
def richCompareFromM {operand value result : Type} {m : Type → Type}
    [Monad m] [Alternative m] (evaluate : operand → m value)
    (compare : CompareOp → value → value → m result) (truth : result → m Bool)
    (empty : result) : Nat → value → List CompareOp → List operand → m result
  | _, _, [], _ | _, _, _, [] => pure empty
  | 0, _, _ :: _, _ :: _ => failure
  | fuel + 1, lv, op :: ops, expr :: rest => do
      let rv ← evaluate expr
      let compareResult := compare op lv rv
      if ops.isEmpty || rest.isEmpty then compareResult
      else
        let verdict ← compareResult
        if ← truth verdict then
          richCompareFromM evaluate compare truth empty fuel rv ops rest
        else pure verdict

/-- Evaluate a comparison chain in value position using caller effects. -/
def richCompareM {operand value result : Type} {m : Type → Type}
    [Monad m] [Alternative m] (evaluate : operand → m value)
    (compare : CompareOp → value → value → m result) (truth : result → m Bool)
    (empty : result) : Nat → operand → List CompareOp → List operand → m result
  | _, _, [], _ | _, _, _, [] => pure empty
  | 0, _, _ :: _, _ :: _ => failure
  | fuel + 1, left, ops@(_ :: _), comps@(_ :: _) => do
      let lv ← evaluate left
      richCompareFromM evaluate compare truth empty (fuel + 1) lv ops comps

theorem richCompareFromM_last_not_tested {operand value result : Type} {m : Type → Type}
    [Monad m] [Alternative m] (evaluate : operand → m value)
    (compare : CompareOp → value → value → m result) (truth : result → m Bool)
    (empty : result) (fuel : Nat) (lv : value) (op : CompareOp) (last : operand) :
    richCompareFromM evaluate compare truth empty (fuel + 1) lv [op] [last] =
      (do compare op lv (← evaluate last)) := rfl

def builtinComparisonM {m : Type → Type} [Monad m] [Alternative m]
    (op : CompareOp) (lv rv : PyValue) : m Bool :=
  match evalCompareOp op lv rv with
  | some b => pure b
  | none => failure

def compareChainFromM {operand : Type} {m : Type → Type} [Monad m] [Alternative m]
    (evaluate : operand → m PyValue) :
    Nat → PyValue → List CompareOp → List operand → m Bool :=
  richCompareFromM evaluate builtinComparisonM pure true

/-- Exact built-in comparison is a specialization of the rich value rule. -/
def compareChainM {operand : Type} {m : Type → Type} [Monad m] [Alternative m]
    (evaluate : operand → m PyValue) :
    Nat → operand → List CompareOp → List operand → m Bool :=
  richCompareM evaluate builtinComparisonM pure true

/-- One short-circuit selection rule. Non-final operands provide their
observed truth; only the final operand runs the caller's final action. -/
def boolSelectM {operand result : Type} {m : Type → Type} [Monad m] [Alternative m]
    (test : operand → m (result × Bool)) (last : operand → m result)
    (continueOn : Bool) (empty : m result) : Nat → List operand → m result
  | _, [] => empty
  | 0, _ :: _ => failure
  | _ + 1, [e] => last e
  | fuel + 1, e :: next :: rest => do
      let (value, observed) ← test e
      if observed == continueOn then
        boolSelectM test last continueOn empty fuel (next :: rest)
      else pure value

/-- Return the selected operand, and only truth-test operands with a successor. -/
def boolChainM {operand value : Type} {m : Type → Type} [Monad m] [Alternative m]
    (evaluate : operand → m value) (truth : value → m Bool)
    (continueOn : Bool) (empty : value) : Nat → List operand → m value :=
  boolSelectM (fun e => do
    let v ← evaluate e
    return (v, ← truth v)) evaluate continueOn (pure empty)

theorem boolChainM_last_not_tested {operand value : Type} {m : Type → Type}
    [Monad m] [Alternative m] (evaluate : operand → m value) (truth : value → m Bool)
    (continueOn : Bool) (empty : value) (fuel : Nat) (last : operand) :
    boolChainM evaluate truth continueOn empty (fuel + 1) [last] = evaluate last := rfl

def boolContinuesOn : BoolOp → Bool
  | .and => true
  | .or => false

/-- Only the Boolean composition layer; leaves use the caller's evaluator. -/
inductive BoolFlow (operand : Type) where
  | leaf : operand → BoolFlow operand
  | branch : BoolOp → List (BoolFlow operand) → BoolFlow operand

/-- An expression can return a value or supply truth to its consumer. A
syntactic condition can propagate truth even on versions that retest nested
Boolean values. -/
inductive BoolDemand where
  | value
  | tested
  | condition
  deriving DecidableEq

/-- Nested value truth could be observed twice before Python 3.14. Both
contexts and both version families share the same short-circuit selector. -/
def boolFlowM {operand value : Type} {m : Type → Type} [Monad m] [Alternative m]
    (evaluate : operand → m value) (truth : value → m Bool) (legacy : Bool) :
    Nat → BoolDemand → BoolFlow operand → m (value × Option Bool)
  | 0, _, _ => failure
  | _ + 1, demand, .leaf e => do
      let v ← evaluate e
      if demand = .value then pure (v, none) else pure (v, some (← truth v))
  | fuel + 1, demand, tree@(.branch op operands) => do
      if legacy && decide (demand = .tested) then
        let (v, _) ← boolFlowM evaluate truth legacy fuel .value tree
        pure (v, some (← truth v))
      else
        let observe e := do
          let (v, t) ← boolFlowM evaluate truth legacy fuel
            (if demand = .condition then .condition else .tested) e
          let some b := t | failure
          pure ((v, if demand = .value then none else some b), b)
        boolSelectM observe (boolFlowM evaluate truth legacy fuel demand)
          (boolContinuesOn op) failure (fuel + 1) operands

/-- The nested version split belongs to value-to-truth conversion, not
syntactic conditions. The same condition computation is obtained for either
version family, including any caller-observable truth effects. -/
theorem boolFlowM_condition_version_independent {operand value : Type} {m : Type → Type}
    [Monad m] [Alternative m] (evaluate : operand → m value) (truth : value → m Bool)
    (fuel : Nat) (tree : BoolFlow operand) :
    boolFlowM evaluate truth true fuel .condition tree =
      boolFlowM evaluate truth false fuel .condition tree := by
  induction fuel generalizing tree with
  | zero => rfl
  | succ fuel ih =>
    cases tree with
    | leaf => rfl
    | branch op operands =>
      simp [boolFlowM, ih, funext ih]

mutual

/-- Evaluate a Python expression. Uses fuel for termination.
    Returns none on type errors, missing variables, or fuel exhaustion. -/
def evalPyExpr : Nat → PyEnv → PyExpr → Option PyValue
  | 0, _, _ => none
  | _ + 1, _, .intLit n => some (.intVal n)
  | _ + 1, _, .floatLit f => some (.floatVal f)
  | _ + 1, _, .boolLit b => some (.boolVal b)
  | _ + 1, _, .strLit s => some (.strVal s)
  | _ + 1, _, .noneLit => some .noneVal
  | _ + 1, env, .name x => env.lookup x
  | fuel + 1, env, .binOp op left right =>
      match evalPyExpr fuel env left, evalPyExpr fuel env right with
      | some va, some vb => evalBinOp op va vb
      | _, _ => none
  | fuel + 1, env, .unaryOp op operand =>
      match evalPyExpr fuel env operand with
      | some va => evalUnaryOp op va
      | none => none
  | fuel + 1, env, .compare left ops comparators =>
      evalCompareChain fuel env left ops comparators
  | fuel + 1, env, .boolOp op values =>
      evalBoolOp fuel env op values
  | fuel + 1, env, .ifExpr test body orElse =>
      match evalPyExpr fuel env test with
      | some vt => if vt.truthy then evalPyExpr fuel env body
                   else evalPyExpr fuel env orElse
      | none => none
  | _ + 1, _, .call _func _args =>
      -- Function call requires statement-level eval (executing the body).
      -- Placeholder: return none. Full call semantics added with statement eval.
      none
  | fuel + 1, env, .subscript value slice =>
      match evalPyExpr fuel env value, evalPyExpr fuel env slice with
      | some vv, some sv => evalSubscript vv sv
      | _, _ => none
  | fuel + 1, env, .listExpr elts =>
      match evalExprList fuel env elts with
      | some vs => some (.listVal vs)
      | none => none
  | fuel + 1, env, .tupleExpr elts =>
      match evalExprList fuel env elts with
      | some vs => some (.tupleVal vs)
      | none => none
  | fuel + 1, env, .dictExpr keys values =>
      match evalExprList fuel env keys, evalExprList fuel env values with
      | some ks, some vs => some (.dictVal (ks.zip vs))
      | _, _ => none

/-- Evaluate a list of expressions. -/
def evalExprList : Nat → PyEnv → List PyExpr → Option (List PyValue)
  | _, _, [] => some []
  | 0, _, _ :: _ => none
  | fuel + 1, env, e :: rest =>
      match evalPyExpr fuel env e, evalExprList fuel env rest with
      | some v, some vs => some (v :: vs)
      | _, _ => none

/-- The existing pure evaluator and effect-aware observations use the same
comparison rule. The fuel supplied to each operand bounds its own evaluation. -/
def evalCompareChain : Nat → PyEnv → PyExpr → List CompareOp → List PyExpr → Option PyValue
  | 0, _, left, ops, comps => (compareChainM (m := Option) (fun _ => none) 0 left ops comps).map .boolVal
  | fuel + 1, env, left, ops, comps =>
      (compareChainM (evalPyExpr fuel env) (fuel + 1) left ops comps).map .boolVal

/-- Pure projection of the shared short-circuit rule. -/
def evalBoolOp : Nat → PyEnv → BoolOp → List PyExpr → Option PyValue
  | 0, _, op, es =>
      boolChainM (fun _ => none) (some ∘ PyValue.truthy)
        (boolContinuesOn op) (.boolVal (boolContinuesOn op)) 0 es
  | fuel + 1, env, op, es =>
      boolChainM (evalPyExpr fuel env) (some ∘ PyValue.truthy)
        (boolContinuesOn op) (.boolVal (boolContinuesOn op)) (fuel + 1) es

end

/-- Top-level expression evaluator with default fuel. -/
def evalPyExprDefault (env : PyEnv) (e : PyExpr) : Option PyValue :=
  evalPyExpr 1000 env e

end MoltPython
