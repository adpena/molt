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
    divisor is the reported length when sized, or the observed yield count
    when unsized, and is emitted only on successful reduction. -/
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
  divisor : Option Nat := none
  deriving DecidableEq

private def reduction (iterated : Bool) (iterFails pullFails reductionFails : Bool)
    (size : Option Nat) (yieldCount : Nat) (events : List String) (inLenHandler : Bool) : Observation :=
  let reduced := events ++ ["fsum"]
  if reductionFails then ⟨reduced, "reduction:error", inLenHandler, none⟩ else
    let acquired := if iterated then reduced else reduced ++ ["iter"]
    if !iterated && iterFails then ⟨acquired, "iter:error", inLenHandler, none⟩ else
      let pulled := acquired ++ List.replicate (yieldCount + 1) "next"
      if pullFails then ⟨pulled, "pull:error", inLenHandler, none⟩ else
        let divisor := size.getD yieldCount
        if divisor == 0 then ⟨pulled, "empty", false, none⟩ else
          ⟨pulled, "ok", false, some divisor⟩

def observe (minor : Nat) (length : Length) (iterFails pullFails reductionFails : Bool)
    (yieldCount : Nat := 1) : Observation :=
  match length with
  | .fault => ⟨["len"], "len:error", false, none⟩
  | .sized count =>
    reduction false iterFails pullFails reductionFails (some count) yieldCount ["len"] false
  | .unsized =>
    match acquisition minor with
    | .deferred => reduction false iterFails pullFails reductionFails none yieldCount ["len"] false
    | .eager =>
      if iterFails then ⟨["len", "iter"], "iter:error", true, none⟩ else
        reduction true iterFails pullFails reductionFails none yieldCount ["len", "iter"] true

theorem unsized_eager_acquisition_error_precedes_reduction
    (p f : Bool) (minor : Nat) (h : 14 ≤ minor) :
    observe minor .unsized true p f = ⟨["len", "iter"], "iter:error", true, none⟩ := by
  have h' : ¬ minor < 14 := by omega
  simp [observe, acquisition, h']

theorem unsized_deferred_reduction_error_precedes_acquisition
    (i p : Bool) (minor : Nat) (h : minor < 14) :
    observe minor .unsized i p true = ⟨["len", "fsum"], "reduction:error", false, none⟩ := by
  simp [observe, acquisition, h, reduction]

theorem sized_zero_does_not_skip_user_callbacks :
    observe 15 (.sized 0) false false false =
      ⟨["len", "fsum", "iter", "next", "next"], "empty", false, none⟩ := rfl

theorem non_type_length_error_never_calls_provider (minor : Nat) (i p f : Bool) :
    observe minor .fault i p f = ⟨["len"], "len:error", false, none⟩ := rfl

theorem sized_divisor_is_reported_length (minor n yields : Nat) :
    (observe minor (.sized (n + 1)) false false false yields).divisor = some (n + 1) := rfl

theorem unsized_divisor_is_successful_yield_count (minor count : Nat) :
    (observe minor .unsized false false false (count + 1)).divisor = some (count + 1) := by
  simp [observe, acquisition, reduction]
  split <;> simp

theorem failed_pull_precedes_empty (minor yields : Nat) :
    (observe minor (.sized 0) false true false yields).outcome = "pull:error" := rfl

open Lean

private def fails (row : Json) (name : String) : Except String Bool := do
  match ← row.getObjValAs? String name with
  | "ok" => pure false
  | "broken" => pure true
  | _ => throw "unmodeled stage result"

private def decode (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let explicitYields := row.getObjVal? "yield_count"
  let extended := match explicitYields with
    | .ok _ => true
    | .error _ => false
  let length ← match ← row.getObjValAs? String "length" with
    | "unsized" => pure .unsized
    | "broken" => pure .fault
    | text =>
      if !extended then
        match text with
        | "0" => pure (.sized 0)
        | "3" => pure (.sized 3)
        | _ => throw "unmodeled length"
      else
        match text.toNat? with
        | some n =>
          if toString n == text && n ≤ 9223372036854775807
          then pure (.sized n)
          else throw "unsupported length observation"
        | none => throw "unmodeled length"
  let iterFails ← fails row "iterator"
  let pullFails ← fails row "pull"
  let reductionFails ← fails row "reduction"
  let yields ← match explicitYields with
    | .ok v => fromJson? (α := Nat) v
    | .error _ => pure 1
  if yields > 64 then throw "yield count exceeds finite observation limit"
  let o := observe minor length iterFails pullFails reductionFails yields
  let fields := [("trace", toJson o.events), ("outcome", toJson o.outcome),
    ("retains_len_error_context", toJson o.retainsLenErrorContext)]
  return Json.mkObj (if extended then fields ++ [("divisor", toJson o.divisor)] else fields)

def outputs (rows : List Json) : Except String (List Json) := rows.mapM decode

end MoltPython.Spec.FMeanCustody.Unweighted
