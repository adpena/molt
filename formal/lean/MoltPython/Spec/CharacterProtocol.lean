import Lean.Data.Json
import MoltPython.Spec.SurrogatePassWords

namespace MoltPython.Spec.CharacterProtocol

open Lean
open MoltPython.EncodedText.SurrogatePass (CodePoint)

inductive IndexInput where
  | integer (value : Int)
  | callback (value : Int)
  | callbackRaises | callbackNonInteger | unsupported

inductive OrdInput where
  | unicode (points : List CodePoint)
  | bytes (bytes : List (Fin 256))
  | bytearray (bytes : List (Fin 256))
  | unsupported

structure Observation where
  trace : List String
  result : String
  resultValue : Option Nat := none
  sameError : Bool := false
  deriving DecidableEq

private def character (minor : Nat) (trace : List String) (value : Int) : Observation :=
  if minor = 12 ∧ (value < -2147483648 ∨ 2147483647 < value) then
    ⟨trace, "OverflowError", none, false⟩
  else if 0 ≤ value ∧ value < 0x110000 then ⟨trace, "str", some value.toNat, false⟩
  else ⟨trace, "ValueError", none, false⟩

def chr (minor : Nat) (input : IndexInput) : Observation :=
  match input with
  | .integer value => character minor [] value
  | .callback value => character minor ["index"] value
  | .callbackRaises => ⟨["index"], "RuntimeError", none, true⟩
  | .callbackNonInteger => ⟨["index"], "TypeError", none, false⟩
  | .unsupported => ⟨[], "TypeError", none, false⟩

private def singleton {n : Nat} (units : List (Fin n)) : Observation :=
  match units with
  | [v] => ⟨[], "int", some v.val, false⟩
  | _ => ⟨[], "TypeError", none, false⟩

def ord (input : OrdInput) : Observation :=
  match input with
  | .unicode points => singleton points
  | .bytes bytes | .bytearray bytes => singleton bytes
  | .unsupported => ⟨[], "TypeError", none, false⟩

theorem unicode_round_trip (minor : Nat) (point : CodePoint) :
    (chr minor (.integer ((point.val : Int)))).resultValue =
      (ord (.unicode [point])).resultValue := by
  have hp : point.val < 0x110000 := point.isLt
  have h : (point.val : Int) < 0x110000 := by omega
  have low : ¬ ((point.val : Int) < -2147483648) := by omega
  have high : ¬ (2147483647 < (point.val : Int)) := by omega
  simp [chr, character, ord, singleton, h, low, high]

theorem index_callback_single_shot (minor : Nat) (value : Int) :
    (chr minor (.callback value)).trace = ["index"] := by
  simp [chr, character]
  split
  · rfl
  · split <;> rfl

theorem ord_no_callback (input : OrdInput) : (ord input).trace = [] := by
  cases input with
  | unsupported => rfl
  | unicode points => simp [ord, singleton]; split <;> rfl
  | bytes bytes => simp [ord, singleton]; split <;> rfl
  | bytearray bytes => simp [ord, singleton]; split <;> rfl

private def ordinal {bound : Nat} (value : Nat) : Except String (Fin bound) :=
  if ok : value < bound then .ok ⟨value, ok⟩ else .error "ordinal out of bounds"

private def observe (row : Json) : Except String Json := do
  let op ← row.getObjValAs? String "op"
  let kind ← row.getObjValAs? String "kind"
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let result ← match op, kind with
    | "chr", "int" | "chr", "int_subclass" =>
      (chr minor ∘ IndexInput.integer) <$> row.getObjValAs? Int "value"
    | "chr", "bool" => do
      let value ← row.getObjValAs? Int "value"
      if value ≠ 0 ∧ value ≠ 1 then throw "invalid bool ordinal"
      pure (chr minor (.integer value))
    | "chr", "index" | "chr", "float_subclass_index" => (chr minor ∘ IndexInput.callback) <$> row.getObjValAs? Int "value"
    | "chr", "callback_raises" => pure (chr minor .callbackRaises)
    | "chr", "index_invalid" => pure (chr minor .callbackNonInteger)
    | "chr", "only_int" | "chr", "instance_index" | "chr", "plain"
    | "chr", "float" | "chr", "float_subclass" => pure (chr minor .unsupported)
    | "ord", "str" | "ord", "str_subclass" => do
      let values ← row.getObjValAs? (List Nat) "values"
      pure (ord (.unicode (← values.mapM ordinal)))
    | "ord", "bytes" | "ord", "bytes_subclass" => do
      let values ← row.getObjValAs? (List Nat) "values"
      pure (ord (.bytes (← values.mapM ordinal)))
    | "ord", "bytearray" | "ord", "bytearray_subclass" => do
      let values ← row.getObjValAs? (List Nat) "values"
      pure (ord (.bytearray (← values.mapM ordinal)))
    | "ord", "memoryview" | "ord", "plain" => pure (ord .unsupported)
    | _, _ => throw "unknown character protocol operand"
  pure <| Json.mkObj [("trace", toJson result.trace), ("result", toJson result.result),
    ("value", toJson result.resultValue), ("same_error", toJson result.sameError)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.CharacterProtocol
