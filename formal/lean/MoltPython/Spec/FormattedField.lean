import Lean.Data.Json

namespace MoltPython.Spec.FormattedField

open Lean

inductive Stage where
  | value | specValue | specFormat | convert | format | later
  deriving DecidableEq

inductive Conversion where
  | none | str | repr | ascii
  deriving DecidableEq

def schedule (minor : Nat) (conv : Conversion) (nested : Bool) : List Stage :=
  let spec := if nested then [Stage.specValue, Stage.specFormat] else []
  let convert := if conv == .none then [] else [Stage.convert]
  .value :: (if minor == 12 then spec ++ convert else convert ++ spec) ++ [.format, .later]

theorem legacy_spec_before_conversion :
    schedule 12 .repr true = [.value, .specValue, .specFormat, .convert, .format, .later] := rfl

theorem split_opcode_conversion_before_spec (minor : Nat) (h : minor ≠ 12) :
    schedule minor .repr true = [.value, .convert, .specValue, .specFormat, .format, .later] := by
  simp [schedule, h]

def run : List Stage → (Stage → Bool) → List Stage × Bool
  | [], _ => ([], true)
  | s :: rest, fails =>
    if fails s then ([s], false)
    else let (log, ok) := run rest fails; (s :: log, ok)

theorem failing_stage_cannot_run_tail (s : Stage) (rest : List Stage)
    (fails : Stage → Bool) (h : fails s = true) : run (s :: rest) fails = ([s], false) := by
  simp [run, h]

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let conv : Conversion ← match (← row.getObjValAs? String "conversion") with
    | "none" => pure .none
    | "str" => pure .str
    | "repr" => pure .repr
    | "ascii" => pure .ascii
    | _ => throw "unsupported conversion"
  let nested ← row.getObjValAs? Bool "nested"
  let valueFails ← row.getObjValAs? Bool "value_fails"
  let specValueFails ← row.getObjValAs? Bool "spec_value_fails"
  let specFormatFails ← row.getObjValAs? Bool "spec_format_fails"
  let convFails ← row.getObjValAs? Bool "conversion_fails"
  let finalFails ← row.getObjValAs? Bool "format_fails"
  let fails : Stage → Bool
    | .value => valueFails
    | .specValue => specValueFails
    | .specFormat => specFormatFails
    | .convert => convFails
    | .format => conv == .none && finalFails
    | .later => false
  let (log, ok) := run (schedule minor conv nested) fails
  let event : Stage → Option String
    | .value => some "value"
    | .specValue => some "spec-value"
    | .specFormat => some "spec-format"
    | .convert => some (if conv == .str then "str" else "repr")
    | .format => if conv == .none then some "format" else none
    | .later => some "later"
  let value := match conv with
    | .none => "formatted"
    | .str => "text"
    | .repr => "répr"
    | .ascii => "r\\xe9pr"
  return Json.mkObj [("trace", toJson (log.filterMap event)),
    ("outcome", toJson (if ok then value ++ "/later" else "MarkerError"))]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.FormattedField
