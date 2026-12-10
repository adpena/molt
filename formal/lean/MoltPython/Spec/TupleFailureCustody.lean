import Lean.Data.Json

/-! Observable cleanup after a next callback fails while constructing a tuple.
The same acquisition boundary is used for non-tuple operands of math.dist. -/
namespace MoltPython.Spec.TupleFailureCustody
open Lean

inductive Release where
  | iterator
  | item (index : Nat)
  deriving DecidableEq, Repr

def retire (minor count : Nat) : List Release :=
  let items := (List.range count).reverse.map Release.item
  if minor ≥ 14 ∧ count < 8 then .iterator :: items
  else items ++ [.iterator]

theorem legacy_items_then_iterator (minor count : Nat) (h : minor < 14) :
    retire minor count = (List.range count).reverse.map Release.item ++ [.iterator] := by
  simp [retire, Nat.not_le.mpr h]

theorem modern_buffer_iterator_then_items (minor count : Nat)
    (h : minor ≥ 14) (n : count < 8) :
    retire minor count = .iterator :: (List.range count).reverse.map Release.item := by
  simp [retire, h, n]

theorem modern_materialized_items_then_iterator (minor count : Nat)
    (n : count ≥ 8) :
    retire minor count = (List.range count).reverse.map Release.item ++ [.iterator] := by
  simp [retire, Nat.not_lt.mpr n]

private def render : Release → String
  | .iterator => "iterator"
  | .item index => "value-" ++ toString index

def observe (minor count : Nat) : List String :=
  (if minor ≤ 13 then ["hint"] else []) ++
  (retire minor count).map render ++ ["raised"]

private def fromRow (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let count ← row.getObjValAs? Nat "count"
  if count > 32 then throw "tuple custody count exceeds 32"
  let consumer ← row.getObjValAs? String "consumer"
  if consumer != "tuple" && consumer != "dist-left" && consumer != "dist-right" then
    throw "unsupported tuple acquisition consumer"
  pure (toJson (observe minor count))

def outputs (rows : List Json) : Except String (List Json) := rows.mapM fromRow

end MoltPython.Spec.TupleFailureCustody
