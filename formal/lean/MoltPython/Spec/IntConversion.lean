import Lean.Data.Json

namespace MoltPython.Spec.IntConversion

open Lean

inductive Callback where
  | absent | exact | subtype | nonInt | fail
  deriving DecidableEq

inductive Truncation where
  | absent | exact | subtype | indexable | badIndex | nonIntegral | fail
  deriving DecidableEq

inductive WarningMode where
  | show | error | ignore
  deriving DecidableEq

structure Observation where
  trace : List String
  result : String
  value : Option Int := none
  deriving DecidableEq

private def warning (mode : WarningMode) (name : String) (before : List String)
    (after : List String → Observation) : Observation :=
  match mode with
  | .show => after (before ++ [name])
  | .ignore => after before
  | .error => ⟨before, "DeprecationWarning", none⟩

private def slot (label : String) (callback : Callback) (mode : WarningMode)
    (before : List String) : Observation :=
  let trace := before ++ [label]
  match callback with
  | .exact => ⟨trace, "int", some 71⟩
  | .subtype => warning mode (label ++ "-warning") trace (fun events => ⟨events, "int", some 73⟩)
  | .fail => ⟨trace, "ValueError", none⟩
  | .nonInt | .absent => ⟨trace, "TypeError", none⟩

/-- Selection and post-callback normalization are separate. Only absence can select a
    lower priority slot; a selected callback's exception or malformed result is final. -/
def convert (minor : Nat) (intSlot indexSlot : Callback) (trunc : Truncation)
    (mode : WarningMode) : Observation :=
  if intSlot != .absent then slot "int" intSlot mode []
  else if indexSlot != .absent then slot "index" indexSlot mode []
  else if minor >= 14 || trunc == .absent then ⟨[], "TypeError", none⟩
  else warning mode "trunc-warning" [] fun events =>
    let trace := events ++ ["trunc"]
    match trunc with
    | .exact => ⟨trace, "int", some 71⟩
    | .subtype => ⟨trace, "int", some 73⟩
    | .indexable => slot "result-index" .exact mode trace
    | .badIndex => slot "result-index" .nonInt mode trace
    | .fail => ⟨trace, "ValueError", none⟩
    | .nonIntegral | .absent => ⟨trace, "TypeError", none⟩

theorem int_failure_has_no_fallback (minor : Nat) (idx : Callback) (trunc : Truncation)
    (mode : WarningMode) : convert minor .nonInt idx trunc mode = ⟨["int"], "TypeError", none⟩ :=
  rfl

theorem modern_trunc_ignored (minor : Nat) (h : minor ≥ 14) (trunc : Truncation)
    (mode : WarningMode) : convert minor .absent .absent trunc mode = ⟨[], "TypeError", none⟩ := by
  simp [convert, h]

theorem legacy_deprecation_error_blocks_callback (minor : Nat) (h : minor < 14) :
    convert minor .absent .absent .exact .error = ⟨[], "DeprecationWarning", none⟩ := by
  simp [convert, warning, Nat.not_le.mpr h]

private def parseCallback : String → Except String Callback
  | "absent" => .ok .absent | "exact" => .ok .exact | "subtype" => .ok .subtype
  | "non-int" => .ok .nonInt | "fail" => .ok .fail | _ => .error "unknown slot observation"

private def parseTruncation : String → Except String Truncation
  | "absent" => .ok .absent | "exact" => .ok .exact | "subtype" => .ok .subtype
  | "indexable" => .ok .indexable | "bad-index" => .ok .badIndex
  | "non-integral" => .ok .nonIntegral | "fail" => .ok .fail
  | _ => .error "unknown truncation observation"

private def parseWarning : String → Except String WarningMode
  | "always" => .ok .show | "error" => .ok .error | "ignore" => .ok .ignore
  | _ => .error "unknown warning mode"

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let intSlot ← row.getObjValAs? String "int_slot" >>= parseCallback
  let indexSlot ← row.getObjValAs? String "index_slot" >>= parseCallback
  let trunc ← row.getObjValAs? String "trunc_slot" >>= parseTruncation
  let mode ← row.getObjValAs? String "warnings" >>= parseWarning
  let observed := convert minor intSlot indexSlot trunc mode
  return Json.mkObj [("trace", toJson observed.trace), ("result", toJson observed.result),
    ("value", toJson observed.value)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.IntConversion
