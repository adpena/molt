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

private def booleanOperator : String → Except String BoolOp
  | "and" => .ok .and
  | "or" => .ok .or
  | _ => .error "invalid observed Boolean operator"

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

private structure RichResultProbe where
  label : String
  truth : Option Bool
  compareFails : Bool

/-- Compare scripted result objects. This probes the comparison and truth
boundaries without claiming to implement Python's special-method dispatch. -/
def richComparisonOutputs (inputs : List Json) : Except String (List Json) := do
  inputs.mapM fun input => do
    let ops ← (← input.getObjValAs? (List String) "ops").mapM cmpOperator
    let probes ← input.getObjValAs? (Array Json) "operands" >>= decodeOperands
    let raw ← input.getObjValAs? (Array Json) "results"
    if ops.isEmpty || probes.size != ops.length + 1 || raw.size != ops.length then
      throw "invalid rich comparison arity"
    let results ← raw.mapM fun j => do
      let label ← j.getObjValAs? String "label"
      let truth ← j.getObjValAs? (Option Bool) "truth"
      let compareFails ← j.getObjValAs? Bool "compare_fails"
      pure (RichResultProbe.mk label truth compareFails)
    let eval (index : Nat) : TraceM (Nat × OperandProbe) := do
      let (probe, _) ← inspectOperand "eval:" probes index
      pure (index, probe)
    let compare (_ : CompareOp) (lv rv : Nat × OperandProbe) :
        TraceM (Option RichResultProbe) := do
      record ("compare:" ++ lv.2.label ++ ":" ++ rv.2.label)
      if lv.1 + 1 != rv.1 then failure else
        match results[lv.1]? with
        | some result => if result.compareFails then failure else pure (some result)
        | none => failure
    let truth (result : Option RichResultProbe) : TraceM Bool := do
      let some r := result | failure
      record ("truth:" ++ r.label)
      match r.truth with
      | some b => pure b
      | none => failure
    let rights := (List.range ops.length).map (· + 1)
    let (result, effects) :=
      (richCompareM eval compare truth none ops.length 0 ops rights).run.run []
    let outcome := (result.join).map fun r => Json.mkObj [("selected", toJson r.label)]
    return traceResult outcome effects

/-- Exercise the same Boolean rule with observable operand evaluation and
truth testing. A returned label witnesses selection, not general object identity. -/
def booleanOutputs (inputs : List Json) : Except String (List Json) := do
  inputs.mapM fun input => do
    let op ← input.getObjValAs? String "op" >>= booleanOperator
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

private def decodeBooleanFlow : Nat → Nat → Json → Except String (BoolFlow Nat)
  | 0, _, _ => .error "Boolean flow nesting limit exceeded"
  | depth + 1, capacity, j => do
    match ← j.getObjValAs? String "tag" with
    | "probe" =>
      let index ← j.getObjValAs? Nat "index"
      if index < capacity then pure (.leaf index) else throw "unknown Boolean probe index"
    | "and" | "or" =>
      let op ← j.getObjValAs? String "tag" >>= booleanOperator
      let raw ← j.getObjValAs? (List Json) "items"
      if raw.length < 2 then throw "invalid Boolean flow arity"
      return .branch op (← raw.mapM (decodeBooleanFlow depth capacity))
    | _ => throw "unsupported Boolean flow node"

private def leafIndices : BoolFlow Nat → List Nat
  | .leaf i => [i]
  | .branch _ opts => opts.flatMap leafIndices

/-- Observable nested Boolean composition, explicitly pinned to an admitted
Python minor. Scripted truth is a probe, not Python class execution. -/
def booleanFlowOutputs (inputs : List Json) : Except String (List Json) := do
  inputs.mapM fun input => do
    let minor ← input.getObjValAs? Nat "python_minor"
    if minor < 12 || minor > 15 then throw "unsupported Boolean flow Python minor"
    let mode ← input.getObjValAs? String "mode"
    let demand ← match mode with
      | "value" => pure BoolDemand.value
      | "condition" => pure BoolDemand.condition
      | _ => throw "unsupported Boolean flow mode"
    let raw ← input.getObjValAs? (Array Json) "operands"
    let probes ← decodeOperands raw
    let scores ← raw.mapM fun j => j.getObjValAs? (Array (Option Bool)) "truth_script"
    let labels := probes.toList.map (·.label)
    let tree ← input.getObjVal? "tree" >>= decodeBooleanFlow 128 probes.size
    let indices := leafIndices tree
    if labels.eraseDups.length != labels.length || indices.eraseDups.length != indices.length then
      throw "Boolean flow probes must be unique"
    let eval (index : Nat) : TraceM (Nat × OperandProbe × PyValue) := do
      let (probe, v) ← inspectOperand "eval:" probes index
      pure (index, probe, v)
    let truth (entry : Nat × OperandProbe × PyValue) : TraceM Bool := do
      let event := "truth:" ++ entry.2.1.label
      let earlier ← OptionT.lift (get : StateM (List String) (List String))
      record event
      let ordinal := earlier.count event
      match scores[entry.1]? >>= (·[ordinal]?) with
      | some (some b) => pure b
      | _ => failure
    let (result, effects) := (boolFlowM eval truth (minor < 14) 1000 demand tree).run.run []
    let outcome := result.bind fun ((_, probe, v), observed) =>
      match demand with
      | .condition => observed.map fun b => Json.mkObj [("return", toJson b)]
      | .value | .tested => (encodeValue 128 v).map fun j =>
          Json.mkObj [("selected", toJson probe.label), ("return", j)]
    return traceResult outcome effects


namespace KeyedExtremum

private abbrev Item := String × Nat

/-- Strict comparison replaces the incumbent; a false result preserves its
identity, including a tied key. Payload and key are separate in the runtime. -/
def select {Item : Type} (strict : Bool) (current candidate : Item) : Item :=
  if strict then candidate else current

theorem false_comparison_preserves_incumbent {Item : Type} (current candidate : Item) :
    select false current candidate = current := rfl

private def fold (minMode : Bool) (mode : String)
    (left : List Item) (best : Option Item) :
    List String × Except String (Option Item) :=
  match left with
  | [] => (["next:stop"], .ok best)
  | item :: rest =>
    let name := item.1
    if name == "B" && mode == "next-fails" then
      (["next:failure"], .error "LookupError")
    else
      let staged := ["next:" ++ name, "key:" ++ name]
      if name == "B" && mode == "key-fails" then
        (staged, .error "LookupError")
      else match best with
      | none =>
        let (log, result) := fold minMode mode rest (some item)
        (staged ++ log, result)
      | some current =>
        let op := if minMode then "lt:" else "gt:"
        let compared := staged ++ [op ++ name ++ ":" ++ current.1]
        if mode == "compare-fails" then (compared, .error "LookupError")
        else
          let tested := compared ++ ["truth:" ++ name]
          if mode == "truth-fails" then (tested, .error "LookupError")
          else
            let strict := if minMode then item.2 < current.2 else current.2 < item.2
            let (log, result) := fold minMode mode rest (some (select strict current item))
            (tested ++ log, result)

private def observe (minMode : Bool) (mode : String) : Json :=
  let failure (name : String) :=
    Json.arr #[toJson "raise", toJson name, toJson (name == "LookupError"), toJson true]
  let result (name : String) := Json.arr #[toJson "return", toJson name, toJson true]
  let finish (events : List String) (outcome : Json) := Json.arr #[toJson events, outcome, toJson true]
  if mode == "variadic-default" then finish [] (failure "TypeError")
  else if mode == "iter-fails" then finish ["iter"] (failure "LookupError")
  else
    let items := if mode == "empty" || mode == "default" then []
      else [("A",2),("B",2),("C",1),("D",3)]
    let (events, folded) := fold minMode mode items none
    let outcome := match folded with
      | .error kind => failure kind
      | .ok (some winner) => result winner.1
      | .ok none => if mode == "default" then result "default" else failure "ValueError"
    finish ("iter" :: events) outcome

def probe (row : Json) : Except String Json := do
  let kind ← row.getObjValAs? String "kind"
  let mode ← row.getObjValAs? String "mode"
  if !["min", "max"].contains kind then throw "unknown extremum"
  if !["normal", "empty", "default", "iter-fails", "next-fails", "key-fails",
      "compare-fails", "truth-fails", "variadic-default"].contains mode then
    throw "unknown extremum observation mode"
  return observe (kind == "min") mode

end KeyedExtremum

def keyedExtremumOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM KeyedExtremum.probe


namespace ParallelZip

private abbrev Source := Nat × Nat
private abbrev Position := Nat × Nat

inductive Pull where | exhausted | value (value : Position) | failure
  deriving DecidableEq

private def pull (source : Source) (step : Nat) (fault : Position) : Pull :=
  if (source.1, step) == fault then .failure
  else if source.2 == step then .exhausted
  else .value (source.1, step)

private inductive Round where
  | stop | fault | mismatch | row (items : List Position)

private def probeTail (cursor : Nat → Nat) (fault : Position) :
    List Source → List Position × Round
  | [] => ([], .stop)
  | source :: tail =>
    let step := cursor source.1
    let position := (source.1, step)
    match pull source step fault with
    | .exhausted =>
      let (later, state) := probeTail cursor fault tail
      (position :: later, state)
    | .failure => ([position], .fault)
    | .value _ => ([position], .mismatch)

-- Strictness belongs to the observation after an exhausting pull and any
-- retirement before policy sampling. Immutable policies supply a constant.
private def roundAt (strictAfter : Position → Bool) (atStart : Bool)
    (cursor : Nat → Nat) (fault : Position) :
    List Source → List Position × Round
  | [] => ([], .row [])
  | source :: tail =>
    let step := cursor source.1
    let position := (source.1, step)
    match pull source step fault with
    | .failure => ([position], .fault)
    | .exhausted =>
      if !strictAfter position then ([position], .stop)
      else if atStart then
        let (probes, state) := probeTail cursor fault tail
        (position :: probes, state)
      else ([position], .mismatch)
    | .value item =>
      let (later, state) := roundAt strictAfter false cursor fault tail
      (position :: later, match state with
        | .row values => .row (item :: values)
        | _ => state)

private def round (strict atStart : Bool) (step : Nat) (fault : Position)
    (sources : List Source) : List Position × Round :=
  roundAt (fun _ => strict) atStart (fun _ => step) fault sources

private theorem nonstrict_exhaustion_skips_tail (source : Source) (tail : List Source)
    (atStart : Bool) (step : Nat) (fault : Position)
    (stopped : pull source step fault = .exhausted) :
    (round false atStart step fault (source :: tail)).1 = [(source.1, step)] := by
  simp [round, roundAt, stopped]

private def rounds (strict : Bool) (sources : List Source) (fault : Position) :
    Nat → Nat → List Position × List (List Position) × Round
  | 0, _ => ([], [], .stop)
  | fuel + 1, step =>
    let (calls, state) := round strict true step fault sources
    match state with
    | .row values =>
      let (laterCalls, laterRows, terminal) := rounds strict sources fault fuel (step + 1)
      (calls ++ laterCalls, values :: laterRows, terminal)
    | _ => (calls, [], state)

def probe (row : Json) : Except String Json := do
  let lengths ← row.getObjValAs? (List Nat) "lengths"
  let bad ← row.getObjValAs? Nat "fault"
  let when ← row.getObjValAs? Nat "when"
  let strict ← row.getObjValAs? Bool "strict"
  if lengths.length != 3 || lengths.any (· > 2) || bad > 3 || when > 3 then
    throw "unsupported zip observation"
  let sources := lengths.zipIdx.map fun (n, i) => (i, n)
  let (positions, outputs, state) := rounds strict sources (bad, when) 3 0
  let acquires := sources.map fun (i, _) => Json.arr #[toJson "iter", toJson i]
  let pulls := positions.map fun (i, n) => Json.arr #[toJson "next", toJson i, toJson n]
  let outcome : Json := match state with
    | .fault => .arr #[toJson "raise", toJson "LookupError", toJson true, toJson true]
    | .mismatch => .arr #[toJson "raise", toJson "ValueError", toJson false, toJson true]
    | _ => toJson ["stop"]
  return .arr #[toJson (acquires ++ pulls), toJson outputs, outcome, toJson true]


private def mappedRounds (strict : Bool) (sources : List Source) (fault : Position)
    (mode : String) : Nat → Nat → List Json × List Nat × Round × Bool
  | 0, _ => ([], [], .stop, false)
  | fuel + 1, step =>
    let (positions, state) := round strict true step fault sources
    let pulls := positions.map fun (i, n) => Json.arr #[toJson "next", toJson i, toJson n]
    match state with
    | .row values =>
      let events := pulls ++ [.arr ((toJson "call" :: values.map toJson).toArray)]
      if mode == "call-error" then (events, [], .fault, false)
      else if mode == "call-stop" then (events, [], .stop, true)
      else
        let (later, results, terminal, callback) :=
          mappedRounds strict sources fault mode fuel (step + 1)
        (events ++ later, (values.map Prod.snd).sum :: results, terminal, callback)
    | _ => (pulls, [], state, false)

def mapProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let keyword ← row.getObjValAs? String "keyword"
  let mode ← row.getObjValAs? String "mode"
  let lengths ← row.getObjValAs? (List Nat) "lengths"
  let bad ← row.getObjValAs? Nat "fault"
  let when ← row.getObjValAs? Nat "when"
  if minor < 12 || minor > 15 || !["omitted", "false", "true", "bool-error"].contains keyword ||
      !["equal", "first-short", "early-short", "late-short", "probe-error", "pull-error",
        "call-error", "call-stop"].contains mode ||
      lengths.length != 3 || lengths.any (· > 2) || bad > 3 || when > 3 then
    throw "unsupported map observation"
  let failure (kind : String) :=
    Json.arr #[toJson "raise", toJson kind, toJson (kind == "LookupError"), toJson true]
  if minor < 14 && keyword != "omitted" then
    return .arr #[.arr #[], .arr #[], failure "TypeError", toJson true]
  if keyword == "bool-error" then
    return .arr #[toJson [["strict-bool"]], .arr #[], failure "LookupError", toJson true]
  let sources := lengths.zipIdx.map fun (n, i) => (i, n)
  let (events, results, state, callback) :=
    mappedRounds (keyword == "true") sources (bad, when) mode 3 0
  let acquires := sources.map fun (i, _) => Json.arr #[toJson "iter", toJson i]
  let outcome : Json := match state with
    | .fault => failure "LookupError"
    | .mismatch => failure "ValueError"
    | _ => .arr #[toJson "stop", toJson callback]
  return .arr #[toJson (acquires ++ [toJson ["ready"]] ++ events), toJson results, outcome,
    toJson true]

/-- Failed truth conversion does not install a new map policy. -/
private def restorePolicy (current : Bool) (truth : Option Bool) : Bool :=
  truth.getD current

private theorem restore_failure_keeps_policy (current : Bool) :
    restorePolicy current none = current := rfl

/-- Observe reduced cursor identity and the remaining rounds after a state update. -/
def mapStateProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let initial ← row.getObjValAs? Bool "initial"
  let state ← row.getObjValAs? String "state"
  let shape ← row.getObjValAs? String "shape"
  let stop ← row.getObjValAs? Bool "callStop"
  if minor < 12 || minor > 15 || !["skip", "false", "true", "error"].contains state ||
      !["first-short", "late-short", "equal"].contains shape then
    throw "unsupported map state observation"
  let startStrict := minor >= 14 && initial
  let converted := if state == "true" then some true
    else if state == "false" then some false else none
  let strict := if minor >= 14 then restorePolicy startStrict converted else false
  let reduction (flag : Bool) : Json :=
    .arr #[toJson (if flag then (3 : Nat) else 2), toJson true, toJson true, toJson flag]
  let (events, outcome) :=
    if state == "skip" then ([], "skipped")
    else if minor < 14 then ([], "missing")
    else ([toJson ["state-bool"]], if state == "error" then "same-error" else "none")
  let lengths := if shape == "first-short" then [1, 2, 2]
    else if shape == "late-short" then [2, 1, 2] else [2, 2, 2]
  let sources := lengths.zipIdx.map fun (n, i) => (i, n)
  let (rest, results, terminal, callback) :=
    mappedRounds strict sources (3, 3) (if stop then "call-stop" else "equal") 2 1
  let endState := match terminal with
    | .mismatch => "mismatch"
    | _ => if callback then "same-stop" else "stop"
  return .arr #[reduction startStrict, toJson outcome, reduction strict,
    toJson (events ++ rest), toJson results, toJson endState]

/-- The detailed mismatch is determined by the first and final attempted
    pulls, not by declared source lengths or a preflight length check. -/
private def mismatchText (consumer : String) (sources : List Source) (fault : Position)
    (positions : List Position) : String :=
  let first := positions.headD (0, 0)
  let last := positions.getLastD first
  let longer := pull (sources[first.1]?.getD first) first.2 fault == .exhausted
  let comparison := if last.1 <= 1 then "argument 1" else s!"arguments 1-{last.1}"
  s!"{consumer}() argument {last.1 + 1} is {if longer then "longer" else "shorter"} than {comparison}"

/-- Advance only where a pull produced an owned element, including a
    discarded partial row and the first extra item consumed by a tail probe. -/
private def commitCursors (sources : List Source) (fault : Position)
    (cursors : List Nat) (positions : List Position) : List Nat :=
  positions.foldl (fun state (i, step) =>
    match pull (sources[i]?.getD (i, step)) step fault with
    | .value _ => state.set i (step + 1)
    | _ => state) cursors

private theorem discarded_tail_value_still_advances :
    commitCursors [(0, 0), (1, 0), (2, 2)] (3, 3) [0, 0, 0] [(0, 0), (1, 0), (2, 0)] =
      [0, 0, 1] := rfl

private def resumeMap (strict : Bool) (sources : List Source) (fault : Position)
    (callback : String) : Nat → List Nat → List Json
  | 0, _ => []
  | fuel + 1, cursors =>
    let (positions, result) := roundAt (fun _ => strict) true (fun i => cursors[i]?.getD 0) fault sources
    let pulls := positions.map fun (i, n) => toJson ["next", toString i, toString n]
    let raised (name detail : String) := toJson ["raise", name, detail]
    let (trace, outcome) := match result with
      | .row items =>
        let observed := pulls ++ [toJson ["call"]]
        if callback == "error" then (observed, raised "LookupError" "same-call")
        else if callback == "stop" then (observed, raised "StopIteration" "same-stop")
        else (observed, toJson ["return", toString ((items.map (fun (item : Position) => item.2 + 1)).sum)])
      | .stop => (pulls, raised "StopIteration" "")
      | .fault => (pulls, raised "LookupError" "same-input")
      | .mismatch => (pulls, raised "ValueError" (mismatchText "map" sources fault positions))
    .arr #[toJson trace, outcome] ::
      resumeMap strict sources fault callback fuel (commitCursors sources fault cursors positions)

def mapResumeProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let keyword ← row.getObjValAs? String "keyword"
  let callback ← row.getObjValAs? String "callback"
  let lengths ← row.getObjValAs? (List Nat) "lengths"
  let bad ← row.getObjValAs? Nat "fault"
  let when ← row.getObjValAs? Nat "when"
  if minor < 12 || minor > 15 || !["omitted", "false", "true", "bool-error"].contains keyword ||
      !["normal", "error", "stop"].contains callback ||
      lengths.length != 3 || lengths.any (· > 2) || bad > 3 || when > 3 then
    throw "unsupported repeated map observation"
  if minor < 14 && keyword != "omitted" then
    return .arr #[.arr #[], .arr #[], toJson ["raise", "TypeError", "map() takes no keyword arguments"]]
  let truth := if keyword == "omitted" then [] else [toJson ["strict-bool"]]
  if keyword == "bool-error" then
    return .arr #[toJson truth, .arr #[], toJson ["raise", "LookupError", "same-flag"]]
  let sources := lengths.zipIdx.map fun (n, i) => (i, n)
  let acquires := sources.map fun (i, _) => toJson ["iter", toString i]
  let attempts := resumeMap (keyword == "true") sources (bad, when) callback 4 [0, 0, 0]
  return .arr #[toJson (truth ++ acquires), toJson attempts, Json.null]

private def policyAfter (initial : Bool) (changed : Position) (nextPolicy : Bool)
    (pulled : Position) : Bool :=
  if pulled == changed then nextPolicy else initial

private theorem reentrant_first_stop_rechecks_policy :
    (roundAt (policyAfter false (0, 0) true) true (fun _ => 0) (2, 0)
      [(0, 0), (1, 1)]).1 = [(0, 0), (1, 0)] ∧
    (roundAt (policyAfter true (0, 0) false) true (fun _ => 0) (2, 0)
      [(0, 0), (1, 1)]).1 = [(0, 0)] := by
  exact ⟨rfl, rfl⟩

def mapReentrantProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let initial ← row.getObjValAs? Bool "initial"
  let updated ← row.getObjValAs? Bool "updated"
  let stopping ← row.getObjValAs? Nat "stopping"
  let useDefault ← row.getObjValAs? Bool "default"
  if minor < 12 || minor > 15 || stopping > 1 then
    throw "unsupported reentrant map observation"
  if minor < 14 then
    return .arr #[toJson false, toJson ([] : List Json), Json.null, Json.null]
  let sources := (if stopping == 0 then [0, 1] else [1, 0]).zipIdx.map
    fun (n, i) => (i, n)
  let changed := (stopping, 0)
  let fault := (2, 0)
  let (positions, result) := roundAt (policyAfter initial changed updated) true
    (fun _ => 0) fault sources
  let trace := positions.flatMap fun (i, n) =>
    let event := Json.arr #[toJson "pull", toJson i]
    if (i, n) == changed then [event, Json.arr #[toJson "setstate", toJson updated]]
    else [event]
  let cursors := commitCursors sources fault [0, 0] positions
  let outcome : Json := match result with
    | .stop => if useDefault then toJson ["return", "default"]
      else toJson ["StopIteration", "same-stop"]
    | .mismatch => toJson ["ValueError", mismatchText "map" sources fault positions]
    | _ => Json.null
  return .arr #[toJson true, toJson trace, outcome, toJson (cursors[1 - stopping]?.getD 0)]

/-- The zip reduction borrows the cached iterator tuple itself. The
    restore and post-callback policy rules are shared with map. -/
def zipStateProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let initial ← row.getObjValAs? Bool "initial"
  let setter ← row.getObjValAs? String "setter"
  let changed ← row.getObjValAs? (Option Bool) "reentrant"
  let stopping ← row.getObjValAs? Nat "stopping"
  let useDefault ← row.getObjValAs? Bool "default"
  if ![12, 13, 14, 15].contains minor || stopping > 1 ||
      !["skip", "true", "false", "error"].contains setter then
    throw "unsupported zip state observation"
  let conversion := if setter == "true" then some true
    else if setter == "false" then some false else none
  let strict := restorePolicy initial conversion
  let sources := (if stopping == 0 then [0, 1] else [1, 0]).zipIdx.map
    fun (n, i) => (i, n)
  let focus := (stopping, 0)
  let fault := (2, 0)
  let (positions, result) := roundAt (policyAfter strict focus (changed.getD strict))
    true (fun _ => 0) fault sources
  let after := restorePolicy strict changed
  let trace := positions.flatMap fun (i, step) =>
    let event := Json.arr #[toJson "pull", toJson i]
    if (i, step) == focus then match changed with
      | some flag => [event, Json.arr #[toJson "setstate", toJson flag]]
      | none => [event]
    else [event]
  let reducer (flag : Bool) :=
    Json.arr #[toJson (if flag then (3 : Nat) else 2), toJson true, toJson true, toJson flag]
  let setup := if setter == "skip" then []
    else [Json.arr #[toJson "truth"]]
  let setterOutcome := if setter == "error" then "same-error"
    else if setter == "skip" then "skipped" else "none"
  let cursors := commitCursors sources fault [0, 0] positions
  let outcome : Json := match result with
    | .stop => if useDefault then toJson ["return", "default"]
      else toJson ["StopIteration", "same-stop"]
    | .mismatch => toJson ["ValueError", mismatchText "zip" sources fault positions]
    | _ => Json.null
  return .arr #[reducer initial, toJson setup, toJson setterOutcome, reducer strict,
    toJson trace, outcome, reducer after, toJson true, toJson (cursors[1 - stopping]?.getD 0)]

/-- A stopped round may own a temporary prefix or retain it in the zip cache.
    Only releasing the temporary prefix can run the modeled item finalizer. -/
private def retireBeforeZipDecision (heldOutput hasPrefix : Bool)
    (finalizerPolicy : Bool) : Option Bool :=
  if heldOutput && hasPrefix then some finalizerPolicy else none

private theorem retained_prefix_does_not_apply_finalizer_policy
    (initial hasPrefix updated : Bool) :
    restorePolicy initial (retireBeforeZipDecision false hasPrefix updated) = initial := by
  rfl

private theorem released_temporary_prefix_applies_finalizer_policy
    (initial updated : Bool) :
    restorePolicy initial (retireBeforeZipDecision true true updated) = updated := by
  rfl

private theorem no_prefix_has_no_finalizer_policy (initial held updated : Bool) :
    restorePolicy initial (retireBeforeZipDecision held false updated) = initial := by
  simp [retireBeforeZipDecision, restorePolicy]

/-- The second pull stops after one successful row, leaving the first item
    of the incomplete row. A finalizer may change strictness, never turn a
    non-exhaustion error into a normal completion. -/
def zipRetirementProbe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let initial ← row.getObjValAs? Bool "initial"
  let updated ← row.getObjValAs? Bool "updated"
  let held ← row.getObjValAs? Bool "held"
  let useDefault ← row.getObjValAs? Bool "default"
  let failure ← row.getObjValAs? Bool "failure"
  if ![12, 13, 14, 15].contains minor then
    throw "unsupported zip retirement observation"
  let focus := (1, 1)
  let retirement := retireBeforeZipDecision held true updated
  let strict := restorePolicy initial retirement
  let sources := [(0, 2), (1, 1)]
  let fault := if failure then focus else (2, 1)
  let (positions, result) := roundAt (policyAfter initial focus strict) true
    (fun _ => 1) fault sources
  let trace := positions.flatMap fun p =>
    if p != focus then []
    else if retirement.isSome then ["stop", "retire"] else ["stop"]
  let outcome : Json := match result with
    | .stop => if useDefault then toJson ["return", "fallback"]
      else .arr #[toJson "StopIteration", toJson true]
    | .mismatch => toJson ["ValueError", mismatchText "zip" sources fault positions]
    | .fault => .arr #[toJson "LookupError", toJson true]
    | .row _ => Json.null
  return .arr #[toJson trace, outcome, toJson (if strict then (3 : Nat) else 2)]

end ParallelZip

def parallelZipOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM ParallelZip.probe

def parallelMapOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM ParallelZip.mapProbe

def parallelMapStateOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM ParallelZip.mapStateProbe

def parallelMapResumeOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM ParallelZip.mapResumeProbe

def parallelMapReentrantOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM ParallelZip.mapReentrantProbe

def parallelZipStateOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM ParallelZip.zipStateProbe

def parallelZipRetirementOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM ParallelZip.zipRetirementProbe

end MoltPython.Spec
