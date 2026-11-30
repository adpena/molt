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

end MoltPython.Spec
