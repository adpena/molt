import Lean.Data.Json

open Lean

namespace MoltSetResultCustody

inductive Receiver where
  | frozen | frozenSubclass | mutable | mutableSubclass
  deriving DecidableEq, Repr

inductive Operation where
  | constructor | copy | union | intersection | difference
  | unionSelf | intersectionSelf | unionEmptyTuple
  deriving DecidableEq, Repr

def alias (receiver : Receiver) (op : Operation) : Bool :=
  receiver == .frozen && (op == .constructor || op == .copy)

def frozen (receiver : Receiver) (op : Operation) : Bool :=
  op == .constructor || receiver == .frozen || receiver == .frozenSubclass

theorem alias_requires_exact_immutable (r : Receiver) (op : Operation) :
    alias r op = true → r = .frozen := by
  cases r <;> cases op <;> decide

theorem neutral_algebra_never_aliases (r : Receiver) :
    alias r .union = false ∧ alias r .intersection = false ∧ alias r .difference = false ∧
    alias r .unionSelf = false ∧ alias r .intersectionSelf = false ∧ alias r .unionEmptyTuple = false := by
  cases r <;> decide

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => do
    let rawReceiver ← row.getObjValAs? String "receiver"
    let rawOperation ← row.getObjValAs? String "operation"
    let values ← row.getObjValAs? (List Nat) "storage"
    if values != (values.mergeSort).eraseDups then
      throw "storage requires ordered distinct natural keys"
    let receiver ← match rawReceiver with
      | "frozen" => pure Receiver.frozen
      | "frozen_sub" => pure Receiver.frozenSubclass
      | "set" => pure Receiver.mutable
      | "set_sub" => pure Receiver.mutableSubclass
      | _ => throw "unknown set storage"
    let op ← match rawOperation with
      | "constructor" => pure Operation.constructor
      | "copy" => pure Operation.copy
      | "union" => pure Operation.union
      | "intersection" => pure Operation.intersection
      | "difference" => pure Operation.difference
      | "union_self" => pure Operation.unionSelf
      | "intersection_self" => pure Operation.intersectionSelf
      | "union_empty_tuple" => pure Operation.unionEmptyTuple
      | _ => throw "unmodeled neutral set operation"
    pure (Json.mkObj [("base", toJson (if frozen receiver op then "frozenset" else "set")),
      ("same", toJson (alias receiver op)), ("contents", toJson values),
      ("callbacks", toJson ([] : List String))])

end MoltSetResultCustody
