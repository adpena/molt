import Lean.Data.Json

namespace MoltPython.Spec.BinaryAffix

abbrev Octet := Fin 256

inductive Receiver where
  | exactBytes | bytesSubclass | exactBytearray | bytearraySubclass
  deriving DecidableEq

inductive Edge where
  | prefix | suffix
  deriving DecidableEq

inductive Affix where
  | admitted (payload : List Octet)
  | typeError
  deriving DecidableEq

inductive Output where
  | reuseReceiver
  | fresh (payload : List Octet)
  | typeError
  deriving DecidableEq

def strips (edge : Edge) (hay affix : List Octet) : Bool :=
  !affix.isEmpty && match edge with
    | .prefix => affix.isPrefixOf hay
    | .suffix => affix.isSuffixOf hay

def stripPayload (edge : Edge) (hay affix : List Octet) : List Octet :=
  match edge with
  | .prefix => hay.drop affix.length
  | .suffix => hay.take (hay.length - affix.length)

def observe (receiver : Receiver) (edge : Edge) (hay : List Octet) : Affix → Output
  | .typeError => .typeError
  | .admitted affix =>
    if strips edge hay affix then
      .fresh (stripPayload edge hay affix)
    else
      match receiver with
      | .exactBytes => .reuseReceiver
      | .bytesSubclass | .exactBytearray | .bytearraySubclass => .fresh hay

theorem admission_precedes_reuse (receiver : Receiver) (edge : Edge) (hay : List Octet) :
    observe receiver edge hay .typeError = .typeError := rfl

theorem immutable_reuse_iff_nonmatch (edge : Edge) (hay affix : List Octet) :
    observe .exactBytes edge hay (.admitted affix) = .reuseReceiver ↔
      strips edge hay affix = false := by
  cases decision : strips edge hay affix <;> simp [observe, decision]

theorem mutable_admitted_never_reuses (edge : Edge) (hay affix : List Octet) :
    observe .exactBytearray edge hay (.admitted affix) ≠ .reuseReceiver := by
  cases decision : strips edge hay affix <;> simp [observe, decision]

theorem admitted_reuses_iff_exact_noop (receiver : Receiver) (edge : Edge)
    (hay affix : List Octet) :
    observe receiver edge hay (.admitted affix) = .reuseReceiver ↔
      receiver = .exactBytes ∧ strips edge hay affix = false := by
  cases receiver <;> cases decision : strips edge hay affix <;> simp [observe, decision]

theorem empty_never_strips (edge : Edge) (hay : List Octet) :
    strips edge hay [] = false := by simp [strips]

theorem payload_length_matches_strip (edge : Edge) (hay affix : List Octet) :
    (stripPayload edge hay affix).length = hay.length - affix.length := by
  cases edge
  · simp [stripPayload]
  · simp only [stripPayload, List.length_take]
    omega

open Lean

private def octets (json : Json) : Except String (List Octet) := do
  let arr ← json.getArr?
  arr.toList.mapM fun j => do
    let n ← j.getNat?
    if bound : n < 256 then pure ⟨n,bound⟩ else throw "invalid octet"

private def probe (j : Json) : Except String Json := do
  let n ← j.getObjValAs? String "receiver"
  let receiver ← match n with
    | "bytes" => pure Receiver.exactBytes | "bytearray" => pure Receiver.exactBytearray
    | "bytes-subclass" => pure Receiver.bytesSubclass
    | "bytearray-subclass" => pure Receiver.bytearraySubclass
    | _ => throw "invalid receiver"
  let d ← j.getObjValAs? String "edge"
  let edge ← match d with
    | "prefix" => pure Edge.prefix | "suffix" => pure Edge.suffix
    | _ => throw "invalid edge"
  let hay ← octets (← j.getObjVal? "hay")
  let arg ← j.getObjVal? "affix"
  let affix ← if arg == Json.null then pure Affix.typeError else Affix.admitted <$> octets arg
  let resultType := match receiver with
    | .exactBytes | .bytesSubclass => "bytes"
    | .exactBytearray | .bytearraySubclass => "bytearray"
  pure <| match observe receiver edge hay affix with
    | .reuseReceiver => Json.mkObj [("kind", toJson "reuse"), ("type", toJson resultType), ("payload", toJson (hay.map Fin.val))]
    | .fresh out => Json.mkObj [("kind", toJson "fresh"), ("type", toJson resultType), ("payload", toJson (out.map Fin.val))]
    | .typeError => Json.mkObj [("kind", toJson "TypeError")]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end MoltPython.Spec.BinaryAffix
