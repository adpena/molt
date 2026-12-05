import Lean.Data.Json

namespace MoltPython.Spec.ExceptionState
open Lean

inductive Value where
  | marker | old | replacement | keep | replace | fail
  deriving DecidableEq

inductive Key where
  | first | trigger | tail | invalid
  deriving DecidableEq

abbrev Entry := Key × Value

inductive Outcome where
  | done | typeError | setterError
  deriving DecidableEq

structure Projection where
  first : Bool := false
  tail : Option Value := none
  trace : List String := []
  outcome : Outcome := .done
  deriving DecidableEq

/-- Finite insertion-ordered dictionary with stable keys. A callback may replace an
    unvisited value, but may not insert or remove keys in this projection. -/
def restore : List Entry → Projection → Projection
  | [], result => result
  | (key, value) :: remaining, result =>
    match key with
    | .invalid => { result with outcome := .typeError }
    | .first => restore remaining { result with first := value == .marker }
    | .tail => restore remaining { result with tail := some value }
    | .trigger =>
      let tag := if result.first && result.tail.isNone then "trigger:prefix-only"
        else "trigger:out-of-order"
      let observed := { result with trace := result.trace ++ [tag] }
      if value == .fail then { observed with outcome := .setterError }
      else if value == .replace then
        restore (remaining.map fun row => if row.1 == .tail then (row.1, .replacement) else row) observed
      else restore remaining observed
termination_by entries _ => entries.length
decreasing_by all_goals simp_wf <;> simp <;> omega

inductive State where
  | noneValue | nonDictionary | dictionary (entries : List Entry)

def project : State → Projection
  | .noneValue => {}
  | .nonDictionary => { outcome := .typeError }
  | .dictionary entries => restore entries {}

theorem failure_retains_prefix_and_does_not_visit_suffix (later : List Entry) :
    project (.dictionary ((.first, .marker) :: (.trigger, .fail) :: later)) =
      { first := true, trace := ["trigger:prefix-only"], outcome := .setterError } := by
  simp [project, restore.eq_def]

theorem replacement_is_read_at_visit :
    (project (.dictionary [(.trigger, .replace), (.tail, .old)])).tail =
      some .replacement := by native_decide

private def input (row : Json) : Except String State := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let kind ← row.getObjValAs? String "kind"
  if kind != "dict" && kind != "State" then throw "unsupported state kind"
  let headRows : List Entry := [(.first, .marker)]
  let tail : List Entry := [(.tail, .old)]
  match ← row.getObjValAs? String "action" with
  | "none" => pure .noneValue
  | "non-dict" => pure .nonDictionary
  | "keep" => pure (.dictionary (headRows ++ [(.trigger, .keep)] ++ tail))
  | "replace" => pure (.dictionary (headRows ++ [(.trigger, .replace)] ++ tail))
  | "fail" => pure (.dictionary (headRows ++ [(.trigger, .fail)] ++ tail))
  | "bad-key" => pure (.dictionary (headRows ++ [(.trigger, .keep), (.invalid, .marker)] ++ tail))
  | _ => throw "unsupported state action"

private def encode (result : Projection) : Json :=
  Json.mkObj [
    ("first", toJson result.first),
    ("tail", toJson (match result.tail with
      | none => "absent" | some .old => "old" | some .replacement => "new" | _ => "other")),
    ("outcome", toJson (match result.outcome with
      | .done => "None" | .typeError => "TypeError" | .setterError => "same-error")),
    ("trace", toJson result.trace)]

def outputs (rows : List Json) : Except String (List Json) :=
  rows.mapM fun row => return encode (project (← input row))

end MoltPython.Spec.ExceptionState
