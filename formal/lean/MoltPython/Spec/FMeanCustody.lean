import Lean.Data.Json

/-! Orchestration of the pinned upstream weighted fmean, independent of the
    arithmetic and iterator providers. The observations of delegated operations
    are parameters, not an alternative implementation of sumprod or fsum. -/
namespace MoltPython.Spec.FMeanCustody
open Lean

inductive Fault where
  | value | type | unequal | zero
  deriving DecidableEq

def Fault.label : Fault → String
  | .value => "ValueError"
  | .type => "TypeError"
  | .unequal => "length"
  | .zero => "zero"

structure Case where
  -- none is the list/tuple fast path; some is list(weights)'s observation.
  materialize : Option (Except Fault Unit)
  numerator : Except Fault Unit
  denominator : Except Fault Bool
  division : Except Fault Unit

def weighted (input : Case) : List String × Except Fault Unit :=
  let prepared : List String × Except Fault Unit := match input.materialize with
    | none => ([], .ok ())
    | some result => (["materialize"], result)
  match prepared.2 with
  | .error e => (prepared.1, .error e)
  | .ok _ =>
    let events := prepared.1 ++ ["sumprod"]
    match input.numerator with
    | .error .value => (events, .error .unequal)
    | .error e => (events, .error e)
    | .ok _ =>
      let events := events ++ ["fsum"]
      match input.denominator with
      | .error e => (events, .error e)
      | .ok false => (events, .error .zero)
      | .ok true => (events ++ ["divide"], input.division)

theorem materialization_error_short_circuits (c : Case) (e : Fault) :
    weighted { c with materialize := some (.error e) } =
      (["materialize"], .error e) := rfl

theorem numerator_value_error_remaps (c : Case) :
    weighted { c with materialize := none, numerator := .error .value } =
      (["sumprod"], .error .unequal) := rfl

theorem denominator_value_error_preserved (c : Case) :
    weighted { c with materialize := none, numerator := .ok (), denominator := .error .value } =
      (["sumprod", "fsum"], .error .value) := rfl

theorem zero_never_divides (c : Case) :
    weighted { c with materialize := none, numerator := .ok (), denominator := .ok false } =
      (["sumprod", "fsum"], .error .zero) := rfl

private def result (key : String) : Except String (Except Fault Unit) :=
  match key with
  | "ok" => .ok (.ok ())
  | "value" => .ok (.error .value)
  | "type" => .ok (.error .type)
  | _ => .error "unmodeled stage result"

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let mat ← row.getObjValAs? String "materialize"
  let materialize ←
    if ["list", "list-subclass", "tuple", "tuple-subclass"].contains mat
    then pure none
    else some <$> result mat
  let numerator ← row.getObjValAs? String "numerator" >>= result
  let den ← row.getObjValAs? String "denominator"
  let denominator ← if den == "zero" then pure (.ok false) else
    (fun x => x.map (fun _ => true)) <$> result den
  let division ← row.getObjValAs? String "division" >>= result
  let (trace, outcome) := weighted ⟨materialize, numerator, denominator, division⟩
  let label := match outcome with
    | .ok _ => "ok"
    | .error e => e.label
  return Json.mkObj [("trace", toJson trace), ("outcome", toJson label)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.FMeanCustody
