import Lean.Data.Json

/-! Binding already evaluated arguments to a well-formed Python function.
The observable failure here is TypeError, not diagnostic text or precedence. -/
set_option autoImplicit false

namespace MoltPython.Spec

structure Parameter (Value : Type) where
  name : String
  fallback : Option Value
  deriving Lean.FromJson

structure Signature (Value : Type) where
  posonly : List (Parameter Value)
  named : List (Parameter Value)
  kwonly : List (Parameter Value)
  varargs : Bool
  varkw : Bool
  deriving Lean.FromJson

structure BoundCall (Value : Type) where
  slots : List Value
  args : List Value
  kwargs : List (String × Value)
  deriving Lean.ToJson

inductive BindError where
  | rejected
  deriving DecidableEq

private def positionalSlot {Value : Type} (actual : Option Value) (param : Parameter Value) :
    Except BindError Value :=
  match actual.or param.fallback with
  | some value => .ok value
  | none => .error .rejected

private def keywordSlot {Value : Type} (keywords : List (String × Value))
    (actual : Option Value) (param : Parameter Value) : Except BindError Value := do
  match keywords.lookup param.name with
  | some value =>
      if actual.isSome then throw .rejected else pure value
  | none => positionalSlot actual param

/-- A positional-only name does not claim a keyword; it can appear in **kwargs. -/
def extraKeywords {Value : Type} (sig : Signature Value) (keywords : List (String × Value)) :
    List (String × Value) :=
  let matchable := (sig.named ++ sig.kwonly).map (·.name)
  keywords.filter fun entry => !matchable.contains entry.1

theorem extra_keyword_for_posonly_name {Value : Type} (sig : Signature Value)
    (name : String) (value : Value)
    (notMatchable : ((sig.named ++ sig.kwonly).map (·.name)).contains name = false) :
    extraKeywords sig [(name, value)] = [(name, value)] := by
  unfold extraKeywords
  rw [List.filter_cons]
  change (if !((sig.named ++ sig.kwonly).map (·.name)).contains name then _ else _) = _
  rw [notMatchable]
  rfl

def bindCall {Value : Type} (sig : Signature Value) (args : List Value)
    (keywords : List (String × Value)) : Except BindError (BoundCall Value) := do
  let rest := args.drop (sig.posonly.length + sig.named.length)
  if !sig.varargs && !rest.isEmpty then throw .rejected
  let extras := extraKeywords sig keywords
  if !sig.varkw && !extras.isEmpty then throw .rejected
  let positional ← sig.posonly.zipIdx.mapM fun (p, i) => positionalSlot args[i]? p
  let named ← sig.named.zipIdx.mapM fun (p, i) =>
    keywordSlot keywords args[sig.posonly.length + i]? p
  let kw ← sig.kwonly.mapM fun p => keywordSlot keywords none p
  return ⟨positional ++ named ++ kw, rest, extras⟩

open Lean

def callBindingOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun request => do
    let sig ← request.getObjValAs? (Signature Int) "signature"
    let args ← request.getObjValAs? (List Int) "args"
    let kwargs ← request.getObjValAs? (List (String × Int)) "kwargs"
    let names := (sig.posonly ++ sig.named ++ sig.kwonly).map (·.name)
    if names.eraseDups.length != names.length then throw "duplicate parameter"
    let keys := kwargs.map Prod.fst
    if keys.eraseDups.length != keys.length then throw "duplicate expanded keyword"
    pure (match bindCall sig args kwargs with
      | .ok bound => Json.mkObj [("return", toJson bound)]
      | .error .rejected => Json.mkObj [("raise", toJson "TypeError")])

private inductive CapturedFunction where
  | original | replacement
  deriving DecidableEq

private inductive CapturedEdit where
  | unchanged | rebind | reset | emptyPos | emptyKw | customDict | reentrant | rebindAndReset
  | replaceCode | replaceCodeAndRebind
  deriving DecidableEq

private def decodeEdit : String → Except String CapturedEdit
  | "none" => pure .unchanged
  | "rebind" => pure .rebind
  | "reset" => pure .reset
  | "empty-pos" => pure .emptyPos
  | "empty-kw" => pure .emptyKw
  | "dict-subclass" => pure .customDict
  | "reenter-key" => pure .reentrant
  | "rebind-and-reset" => pure .rebindAndReset
  | "code" => pure .replaceCode
  | "code-and-rebind" => pure .replaceCodeAndRebind
  | _ => throw "unknown captured call metadata edit"

private def retainFunction (captured : CapturedFunction) (edit : CapturedEdit) :
    CapturedFunction × CapturedFunction :=
  (captured, if edit == .rebind || edit == .rebindAndReset ||
    edit == .replaceCodeAndRebind then .replacement else .original)

private theorem argumentRebindDoesNotChangeFunction (captured : CapturedFunction) (edit : CapturedEdit) :
    (retainFunction captured edit).1 = captured := rfl

-- The callable object survives argument evaluation; its executable body need not.
private def liveBody (captured : CapturedFunction) (edit : CapturedEdit) : String :=
  match captured with
  | .replacement => "replacement"
  | .original =>
    if edit == .replaceCode || edit == .replaceCodeAndRebind
    then "updated" else "original"

private theorem replaceCodeKeepsFunctionButChangesBody (edit : CapturedEdit)
    (mutates : edit = .replaceCode ∨ edit = .replaceCodeAndRebind) :
    (retainFunction .original edit).1 = .original ∧
    liveBody (retainFunction .original edit).1 edit = "updated" := by
  rcases mutates with h | h <;> subst edit <;> decide

private structure LiveDefaults where
  positional : Option Int
  key : Option Int
  extra : Option Int

private def defaultsAfterFirst : CapturedEdit → LiveDefaults
  | .reset | .rebindAndReset => ⟨some 7, some 11, some 13⟩
  | .emptyPos => ⟨none, some 3, some 4⟩
  | .emptyKw => ⟨some 2, none, none⟩
  | .customDict => ⟨some 2, some 31, some 37⟩
  | .reentrant => ⟨some 2, some 41, some 43⟩
  | _ => ⟨some 2, some 3, some 4⟩

private def lookupKeywordSlots (defaults : LiveDefaults) (edit : CapturedEdit)
    (two explicit : Bool) : LiveDefaults × Bool :=
  let compare := edit == .reentrant && !explicit
  let extra := if compare then some 29 else if two && defaults.extra.isSome
    then some 17 else defaults.extra
  ({ defaults with extra }, compare)

private theorem reentrant_lookup_reads_new_second_default (two : Bool) :
    let (defaults, compared) := lookupKeywordSlots (defaultsAfterFirst .reentrant) .reentrant two false
    compared = true ∧ defaults.key = some 41 ∧ defaults.extra = some 29 := by
  cases two <;> decide

private def capturedSignature (defaults : LiveDefaults) : Signature Int :=
  ⟨[], [⟨"first", none⟩, ⟨"second", defaults.positional⟩],
    [⟨"key", defaults.key⟩, ⟨"extra", defaults.extra⟩], false, false⟩

private def capturedDefaultsProbe (row : Json) : Except String Json := do
  let callee ← row.getObjValAs? String "callee"
  let edit ← decodeEdit (← row.getObjValAs? String "effect")
  let two ← row.getObjValAs? Bool "two"
  let explicit ← row.getObjValAs? Bool "explicit"
  if !["attribute", "alias", "replacement"].contains callee then
     throw "unknown captured call route"
  let snapshot := if callee == "replacement" then CapturedFunction.replacement else .original
  let (captured, moduleFunction) := retainFunction snapshot edit
  let trace := ["first"] ++ (if two then ["second"] else []) ++
    (if explicit then ["keyword"] else [])
  let args : List Int := if two then [5, 6] else [5]
  let kwargs : List (String × Int) := if explicit then [("key", 19)] else []
  let returned (value : Json) : Json := .arr #[toJson "return", value]
  let pair := match captured with
    | .replacement =>
      (trace ++ ["replacement"], returned (.arr #[toJson args, toJson (kwargs.lookup "key")]))
    | .original =>
      let (defaults, compared) := lookupKeywordSlots (defaultsAfterFirst edit) edit two explicit
      let entered := trace ++ if compared then ["compare-key"] else []
      match bindCall (capturedSignature defaults) args kwargs with
      | .ok bound => (entered ++ [liveBody captured edit], returned (toJson bound.slots))
      | .error _ => (entered, toJson ["error", "TypeError"])
  return .arr #[toJson pair.1, pair.2, toJson (moduleFunction == .original)]

def capturedDefaultsOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM capturedDefaultsProbe

end MoltPython.Spec
