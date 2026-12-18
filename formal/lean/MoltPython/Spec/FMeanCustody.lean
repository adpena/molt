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

/-! A finite observation of the unweighted fmean wrapper. The input
    supplies outcomes of len, iterator entry, pull, and reduction, rather
    than modeling any of those protocols or floating point twice. The
    successful unsized witness consumes one value and then exhaustion. -/
namespace MoltPython.Spec.FMeanCustody.Unweighted

inductive Length where
  | sized (size : Nat)
  | unsized
  | fault

inductive Acquisition where
  | deferred | eager
  deriving DecidableEq

def acquisition (minor : Nat) : Acquisition :=
  if minor < 14 then .deferred else .eager

structure Observation where
  events : List String
  outcome : String
  retainsLenErrorContext : Bool
  deriving DecidableEq

private def reduction (iterated : Bool) (iterFails pullFails reductionFails : Bool)
    (size : Nat) (events : List String) (inLenHandler : Bool) : Observation :=
  let reduced := events ++ ["fsum"]
  if reductionFails then ⟨reduced, "reduction:error", inLenHandler⟩ else
    let acquired := if iterated then reduced else reduced ++ ["iter"]
    if !iterated && iterFails then ⟨acquired, "iter:error", inLenHandler⟩ else
      let pulled := acquired ++ ["next", "next"]
      if pullFails then ⟨pulled, "pull:error", inLenHandler⟩ else
        if size == 0 then ⟨pulled, "empty", false⟩ else
          ⟨pulled, "ok", false⟩

def observe (minor : Nat) (length : Length) (iterFails pullFails reductionFails : Bool) :
    Observation :=
  match length with
  | .fault => ⟨["len"], "len:error", false⟩
  | .sized count =>
    reduction false iterFails pullFails reductionFails count ["len"] false
  | .unsized =>
    match acquisition minor with
    | .deferred => reduction false iterFails pullFails reductionFails 1 ["len"] false
    | .eager =>
      if iterFails then ⟨["len", "iter"], "iter:error", true⟩ else
        reduction true iterFails pullFails reductionFails 1 ["len", "iter"] true

theorem unsized_eager_acquisition_error_precedes_reduction
    (p f : Bool) (minor : Nat) (h : 14 ≤ minor) :
    observe minor .unsized true p f = ⟨["len", "iter"], "iter:error", true⟩ := by
  have h' : ¬ minor < 14 := by omega
  simp [observe, acquisition, h']

theorem unsized_deferred_reduction_error_precedes_acquisition
    (i p : Bool) (minor : Nat) (h : minor < 14) :
    observe minor .unsized i p true = ⟨["len", "fsum"], "reduction:error", false⟩ := by
  simp [observe, acquisition, h, reduction]

theorem sized_zero_does_not_skip_user_callbacks :
    observe 15 (.sized 0) false false false =
      ⟨["len", "fsum", "iter", "next", "next"], "empty", false⟩ := rfl

theorem non_type_length_error_never_calls_provider (minor : Nat) (i p f : Bool) :
    observe minor .fault i p f = ⟨["len"], "len:error", false⟩ := rfl

open Lean

private def fails (row : Json) (name : String) : Except String Bool := do
  match ← row.getObjValAs? String name with
  | "ok" => pure false
  | "broken" => pure true
  | _ => throw "unmodeled stage result"

private def decode (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let length ← match ← row.getObjValAs? String "length" with
    | "0" => pure (.sized 0)
    | "3" => pure (.sized 3)
    | "unsized" => pure .unsized
    | "broken" => pure .fault
    | _ => throw "unmodeled length"
  let iterFails ← fails row "iterator"
  let pullFails ← fails row "pull"
  let reductionFails ← fails row "reduction"
  let o := observe minor length iterFails pullFails reductionFails
  return Json.mkObj [("trace", toJson o.events), ("outcome", toJson o.outcome),
    ("retains_len_error_context", toJson o.retainsLenErrorContext)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM decode

end MoltPython.Spec.FMeanCustody.Unweighted
