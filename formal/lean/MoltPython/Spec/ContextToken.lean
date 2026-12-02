import Lean.Data.Json

/-! PEP 567: a token captures the identity of its context and variable, not
just a map entry or its previous value. This model does not model allocation. -/
set_option autoImplicit false

namespace MoltPython.Spec

private structure ContextToken where
  context : Nat
  varId : Nat
  old : Option Nat
  used : Bool := false

private inductive Projection where
  | keys | values | items

private structure ContextObservation where
  mode : Projection
  rows : List (Nat × Nat)

private def renderObservation (observer : ContextObservation) : Lean.Json :=
  match observer.mode with
  | .keys => Lean.toJson (observer.rows.map Prod.fst)
  | .values => Lean.toJson ((observer.rows.map Prod.snd).mergeSort)
  | .items => Lean.toJson observer.rows

private structure ContextTokenState where
  binding : Nat → Nat → Option Nat := fun _ _ => none
  tokens : Array ContextToken := #[]
  createdCopy : Bool := false
  observers : Array ContextObservation := #[]

private def ContextTokenState.write (state : ContextTokenState)
    (context varId : Nat) (value : Option Nat) : ContextTokenState :=
  { state with binding := fun c v =>
    if c == context && v == varId then value else state.binding c v }

private def ContextTokenState.copy (state : ContextTokenState) (source : Nat) :
    ContextTokenState :=
  { state with
    binding := fun c v => if c == 2 then state.binding source v else state.binding c v
    createdCopy := true }

private theorem copy_keeps_captured_bindings (state : ContextTokenState)
    (source v : Nat) :
    (state.copy source).binding 2 v = state.binding source v := by
  simp [ContextTokenState.copy]

private theorem copy_cannot_transfer_token_ownership (state : ContextTokenState)
    (source : Nat) : (state.copy source).tokens = state.tokens := rfl

private def ContextTokenState.watch (state : ContextTokenState)
    (context : Nat) (mode : Projection) : ContextTokenState :=
  let rows := ([0, 1] : List Nat).filterMap (fun v => (state.binding context v).map (v, ·))
  { state with observers := state.observers.push ⟨mode, rows⟩ }

private theorem writes_leave_observers_unchanged (state : ContextTokenState)
    (c v : Nat) (value : Option Nat) :
    (state.write c v value).observers = state.observers := rfl

private theorem copies_leave_observers_unchanged (state : ContextTokenState)
    (c : Nat) : (state.copy c).observers = state.observers := rfl

private def resetError (token : ContextToken) (context varId : Nat) : Option String :=
  if token.used then some "RuntimeError"
  else if token.varId != varId then some "variable"
  else if token.context != context then some "context"
  else none

private def reset (state : ContextTokenState) (index : Nat) (token : ContextToken)
    (context varId : Nat) : Lean.Json × ContextTokenState :=
  match resetError token context varId with
  | some reason => (Lean.toJson ["raise", reason], state)
  | none =>
    let consumed := { state with tokens := state.tokens.set! index { token with used := true } }
    if token.old.isNone && (state.binding context varId).isNone then
      (Lean.toJson ["raise", "LookupError"], consumed)
    else
      (Lean.toJson ["reset"], consumed.write context varId token.old)

private theorem rejected_reset_preserves_state (state : ContextTokenState) (index : Nat)
    (token : ContextToken) (context varId : Nat) (reason : String)
    (rejected : resetError token context varId = some reason) :
    (reset state index token context varId).2 = state := by
  simp [reset, rejected]

private theorem consumed_precedes_identity_checks (token : ContextToken)
    (context varId : Nat) (used : token.used = true) :
    resetError token context varId = some "RuntimeError" := by
  simp [resetError, used]

private theorem write_preserves_other_context (state : ContextTokenState)
    (context varId other v : Nat) (value : Option Nat) (distinct : other ≠ context) :
    (state.write context varId value).binding other v = state.binding other v := by
  simp [ContextTokenState.write, distinct]

private def ContextTokenState.setToken (state : ContextTokenState)
    (c v n : Nat) : ContextTokenState :=
  let old := state.binding c v
  let next := state.write c v (some n)
  { next with tokens := next.tokens.push ⟨c, v, old, false⟩ }

private def tokenStep (state : ContextTokenState) (row : Lean.Json) :
    Except String (Lean.Json × ContextTokenState) := do
  let fields ← row.getArr?
  if fields.size != 4 then throw "invalid context token step"
  let op ← fields[0]!.getStr?
  let c ← fields[1]!.getNat?
  let v ← fields[2]!.getNat?
  let n ← fields[3]!.getNat?
  if (c >= 2 && !(c == 2 && state.createdCopy)) || v >= 2 then
    throw "context token identity out of range"
  match op with
  | "set" =>
    let old := state.binding c v
    let result := Lean.Json.arr #[Lean.toJson "set", Lean.toJson state.tokens.size,
      Lean.toJson true, Lean.toJson old]
    return (result, state.setToken c v n)
  | "watch-keys" | "watch-values" | "watch-items" | "watch-iter" =>
    if v != 0 || n != state.observers.size then throw "invalid context observer slot"
    let mode := if op == "watch-values" then Projection.values
      else if op == "watch-items" then Projection.items else Projection.keys
    return (Lean.toJson ["watch"], state.watch c mode)
  | "drain" =>
    match state.observers[n]? with
    | some observer =>
      let next := { state with observers := state.observers.set! n { observer with rows := [] } }
      return (Lean.Json.arr #[Lean.toJson "drain", renderObservation observer], next)
    | none => throw "unknown context observer"
  | "copy" =>
    if state.createdCopy || v != 0 || n != 2 then throw "invalid context copy"
    return (Lean.toJson ["copy"], state.copy c)
  | "reset" =>
    match state.tokens[n]? with
    | some token => return reset state n token c v
    | none => throw "unknown context token"
  | _ => throw "unmodeled context token operation"

private def contextTokenProbe (rows : List Lean.Json) : Except String Lean.Json := do
  let (_, outputs) ← rows.foldlM (fun (state, outputs) row => do
    let (observation, next) ← tokenStep state row
    let contexts := if next.createdCopy then [0, 1, 2] else [0, 1]
    let snapshot := Lean.toJson (contexts.map
      (fun c => ([0, 1] : List Nat).map (next.binding c)))
    return (next, outputs.push (Lean.Json.arr #[observation, snapshot])))
    (({} : ContextTokenState), (#[] : Array Lean.Json))
  return Lean.Json.arr outputs

def contextTokenOutputs (inputs : List (List Lean.Json)) : Except String (List Lean.Json) :=
  inputs.mapM contextTokenProbe

private def managerValue : Option Nat → Lean.Json
  | none => Lean.Json.null
  | some 1 => Lean.toJson "old"
  | some _ => Lean.toJson "new"

private def managerProbe (row : Lean.Json) : Except String Lean.Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unmodeled Python minor"
  let old ← row.getObjValAs? Bool "old"
  let used ← row.getObjValAs? Bool "used"
  let foreign ← row.getObjValAs? Bool "foreign"
  let failure ← row.getObjValAs? Bool "body_failure"
  let initial : ContextTokenState := {}
  let setOld := if old then initial.write 0 0 (some 1) else initial
  let installed := setOld.setToken 0 0 2
  let some t := installed.tokens[0]? | throw "context token manager invariant"
  let before := if used then (reset installed 0 t 0 0).2 else installed
  let some token := before.tokens[0]? | throw "context token manager invariant"
  let enabled := decide (minor >= 14)
  let ctx := if foreign then 1 else 0
  let body := if enabled then
    Lean.Json.arr #[Lean.toJson true,
      if (before.binding ctx 0).isNone then Lean.toJson "default"
      else managerValue (before.binding ctx 0), Lean.toJson true]
    else Lean.Json.arr #[]
  let (result, cause, after) :=
    if !enabled then ("TypeError", false, before)
    else
      let next := (reset before 0 token ctx 0).2
      match resetError token ctx 0 with
      | some "context" => ("ValueError", failure, next)
      | some reason => (reason, failure, next)
      | none => (if failure then "body" else "ok", false, next)
  let some post := after.tokens[0]? | throw "context token manager invariant"
  let replay := if post.used then "used" else "reset"
  let finalState := (reset after 0 post 0 0).2
  return Lean.Json.arr #[Lean.toJson enabled, Lean.toJson enabled, body,
    Lean.Json.arr #[Lean.toJson result, Lean.toJson cause],
    Lean.Json.arr #[managerValue (after.binding 0 0), managerValue (after.binding 1 0)],
    Lean.toJson replay, managerValue (finalState.binding 0 0)]

def contextTokenManagerOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM managerProbe

end MoltPython.Spec
