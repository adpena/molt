import MoltPython.Spec.SumLifecycle
import MoltPython.Spec.Lockstep

/-! Pairwise pull order and generic Python numeric custody for math.sumprod.
    Exact integer rows model mathematical products and additions, not CPython's
    optimization decisions. The bounded integer admission witness uses a fixed
    float tail; general float arithmetic remains a separate obligation. -/
namespace MoltPython.Spec.SumProdLifecycle
open Lean

abbrev Entry := SumLifecycle.Entry

inductive LeftPull where
  | integer (value : Int)
  | raises | multiplyError | additionError

inductive RightPull where
  | integer (value : Int)
  | raises

private inductive PairOperand where
  | left (value : LeftPull)
  | right (value : Int)

private abbrev Streams := List LeftPull × List RightPull

private def pullOperand : Lockstep.Take Streams Bool String PairOperand String :=
  fun (left, right) fromRight =>
    if fromRight then
      match right with
      | [] => ((left, []), "next:q", .end none)
      | .raises :: tail => ((left, tail), "next:q", .failure "RightPullError")
      | .integer value :: tail => ((left, tail), "next:q", .item (.right value))
    else
      match left with
      | [] => (([], right), "next:p", .end none)
      | .raises :: tail => ((tail, right), "next:p", .failure "LeftPullError")
      | value :: tail => ((tail, right), "next:p", .item (.left value))

private def pairedFuel : Nat → Int → Streams → List String × String
  | 0, _, _ => ([], "UnreachableFuelExhaustion")
  | fuel+1, total, streams =>
    let round := Lockstep.round pullOperand (fun _ => true) streams 0 [false, true]
    match round.outcome with
    | .fault error => (round.events, error)
    | .stopped _ => (round.events, toString total)
    | .shorter _ | .longer _ => (round.events, "UnequalLengths")
    | .row [.left .multiplyError, .right _] => (round.events ++ ["mul"], "MultiplyError")
    | .row [.left .additionError, .right _] => (round.events ++ ["mul", "add"], "AdditionError")
    | .row [.left (.integer x), .right y] =>
      let (rest, result) := pairedFuel fuel (total + x * y) round.state
      (round.events ++ rest, result)
    | .row _ => (round.events, "UnreachablePairShape")

def paired (total : Int) (left : List LeftPull) (right : List RightPull) : List String × String :=
  pairedFuel (left.length + 1) total (left, right)

/-- Every successful numeric round consumes one left pull; neither errors nor
    the final strict exhaustion probe recurse. The observation is independent
    of surplus fuel, including the order and number of callbacks. -/
private theorem pairedFuel_agrees (left : List LeftPull) (right : List RightPull)
    (total : Int) (f g : Nat) (hf : left.length < f) (hg : left.length < g) :
    pairedFuel f total (left, right) = pairedFuel g total (left, right) := by
  induction left generalizing right total f g with
  | nil =>
    cases f with
    | zero => omega
    | succ f =>
      cases g with
      | zero => omega
      | succ g =>
        cases right with
        | nil => rfl
        | cons b bs => cases b <;> rfl
  | cons a as ih =>
    cases f with
    | zero => omega
    | succ f =>
      cases g with
      | zero => omega
      | succ g =>
        cases a with
        | raises => rfl
        | multiplyError =>
          cases right with
          | nil => rfl
          | cons b bs => cases b <;> rfl
        | additionError =>
          cases right with
          | nil => rfl
          | cons b bs => cases b <;> rfl
        | integer x =>
          cases right with
          | nil => rfl
          | cons b bs =>
            cases b with
            | raises => rfl
            | integer y =>
              have rest := ih bs (total + x * y) f g
                (by simpa using hf) (by simpa using hg)
              change (let r := pairedFuel f (total + x*y) (as, bs)
                      (["next:p", "next:q"] ++ r.1, r.2)) =
                     (let r := pairedFuel g (total + x*y) (as, bs)
                      (["next:p", "next:q"] ++ r.1, r.2))
              rw [rest]

def enter (streams : List LeftPull × List RightPull) : Entry → Entry → List String × String
  | .raises, _ => (["iter:p"], "LeftIteratorError")
  | .invalidIterator, _ => (["iter:p"], "TypeError")
  | .iterates, .raises => (["iter:p", "iter:q"], "RightIteratorError")
  | .iterates, .invalidIterator => (["iter:p", "iter:q"], "TypeError")
  | .iterates, .iterates =>
    let (trace, outcome) := paired 0 streams.1 streams.2
    ("iter:p" :: "iter:q" :: trace, outcome)

theorem left_failure_never_pulls_right (p : List LeftPull) (q : List RightPull) :
    paired 0 (.raises :: p) q = (["next:p"], "LeftPullError") := rfl

theorem right_failure_after_left_exhaustion_is_not_length_error (q : List RightPull) :
    paired 0 [] (.raises :: q) = (["next:p", "next:q"], "RightPullError") := rfl

theorem multiply_failure_precedes_later_length_mismatch :
    paired 0 [.multiplyError, .integer 2] [.integer 3] =
      (["next:p", "next:q", "mul"], "MultiplyError") := rfl

theorem right_acquisition_failure_precedes_any_pull
    (p : List LeftPull) (q : List RightPull) :
    enter (p,q) .iterates .raises = (["iter:p", "iter:q"], "RightIteratorError") := rfl

private def entry : String → Except String Entry
  | "ok" => .ok .iterates
  | "raises" => .ok .raises
  | "invalid" => .ok .invalidIterator
  | _ => .error "unknown sumprod iterator admission"

/-- A native next slot denotes a concrete advance; the generic Python slot
    resolves the class's current method on each call. It is not a bound method. -/
inductive NextSlot where
  | native | generic
  deriving DecidableEq

def capturedSlot (hadPython acquisitionRebind : Bool) : NextSlot :=
  if hadPython || acquisitionRebind then .generic else .native

def observedMethod (slot : NextSlot) (rebound : Bool) : Option String :=
  match slot with
  | .native => none
  | .generic => some (if rebound then "new" else "old")

theorem native_slot_survives_mutation (later : Bool) :
    observedMethod (capturedSlot false false) later = none := rfl

theorem generic_slot_reads_live_replacement :
    observedMethod (capturedSlot true false) false = some "old" ∧
    observedMethod (capturedSlot true false) true = some "new" := by decide

theorem mutation_during_both_acquisitions_is_admitted :
    observedMethod (capturedSlot false true) true = some "new" := rfl

def slotWitness (hadPython acquisitionRebind mapOnRight : Bool) : List String × String :=
  let slot := capturedSlot hadPython acquisitionRebind
  let trace := (List.range 3).flatMap fun i =>
    let method := (observedMethod slot (acquisitionRebind || mapOnRight || i > 0)).toList
    let mapped := method ++ (if i < 2 then ["map:" ++ toString (3 + 2*i)] else [])
    let other := ["other:" ++ toString (i+1)]
    if mapOnRight then other ++ mapped else mapped ++ other
  let (left, right) : List LeftPull × List RightPull :=
    if mapOnRight then ([.integer 1, .integer 2], [.integer 3, .integer 5])
    else ([.integer 3, .integer 5], [.integer 1, .integer 2])
  (trace, (paired 0 left right).2)

private def observeSlot (row : Json) : Except String Json := do
  let position ← row.getObjValAs? String "map_side"
  let right ← match position with
    | "right" => pure true
    | "left" => pure false
    | _ => throw "unknown sumprod map side"
  let mode ← row.getObjValAs? String "mode"
  let (hadPython, admission) ← match mode with
    | "native" => pure (false, false)
    | "python" => pure (true, false)
    | "during-acquisition" => pure (false, true)
    | _ => throw "unknown sumprod slot mode"
  let (trace, result) := slotWitness hadPython admission right
  return Json.mkObj [("trace", toJson trace), ("outcome", toJson result)]

/-- Check the signed C long corridor, not the object's internal digit count.
    The selected reference ABI supplies the bounds. After departure the prefix
    cannot start a fresh compensated float run. -/
def admitIntegerPair (lo hi x y total : Int) : Option Int :=
  let inRange := fun (n : Int) => lo ≤ n ∧ n ≤ hi
  let term := x * y
  if inRange x ∧ inRange y ∧ inRange term ∧ inRange (total + term)
  then some (total + term)
  else none

def integerPrefix (lo hi : Int) (rows : List (Int × Int)) : Option Int :=
  rows.foldl (fun acc (x, y) => acc.bind (admitIntegerPair lo hi x y)) (some 0)

theorem admitted_integer_pair_preserves_exact_sum (lo hi x y total out : Int)
    (h : admitIntegerPair lo hi x y total = some out) : out = total + x * y := by
  simp only [admitIntegerPair] at h
  split at h
  · exact (Option.some.inj h).symm
  · contradiction

theorem outside_operand_rejects_even_zero (lo hi x total : Int)
    (h : hi < x) : admitIntegerPair lo hi x 0 total = none := by
  have h' : ¬ x ≤ hi := by omega
  simp [admitIntegerPair, h']

private def integerAdmissionWitness (row : Json) : Except String Json := do
  let bits ← row.getObjValAs? Nat "long_bits"
  if bits != 64 then throw "only the tested LP64 reference is admitted"
  let terms ← row.getObjValAs? (List (Int × Int)) "pairs"
  if terms.length > 12 then throw "too many integer prefix pairs"
  if terms.foldl (fun a (x, y) => a + x * y) 0 != 0 then
    throw "admission witness requires a zero-sum integer prefix"
  let bound : Int := 2 ^ (bits - 1)
  let admitted := (integerPrefix (-bound) (bound - 1) terms).isSome
  -- For this exact suffix, compensated evaluation returns 1.0 and generic
  -- left-fold evaluation returns 0.0. This is not a general float model.
  let outcome := if admitted then "0x1.0000000000000p+0" else "0x0.0p+0"
  return Json.mkObj [("outcome", toJson outcome)]

private inductive SecondPair
  | replaced | multiplyFailed | additionFailed | unequal | aliased
  deriving DecidableEq, BEq

/-- Successful commit retires a replaced accumulator before operands, but
    neither an aliased result nor a product transferred into the result drops. -/
private def retirePair (i : Nat) (prior : Option Nat) (ownsProduct : Bool) :
    List String :=
  (prior.toList.map fun n => "drop:total:" ++ toString n) ++
  ["drop:p:" ++ toString i, "drop:q:" ++ toString i] ++
  (if ownsProduct then [] else ["drop:term:" ++ toString i])

private def iteratorDrops := ["drop:iter:p", "drop:iter:q"]

private def failSecond (qWasPulled termWasMade : Bool) : List String :=
  iteratorDrops ++ ["drop:total:1", "drop:p:2"] ++
  (if qWasPulled then ["drop:q:2"] else []) ++
  (if termWasMade then ["drop:term:2"] else [])

private theorem error_retires_iterators_first (q t : Bool) :
    (failSecond q t).take 2 = iteratorDrops := rfl

private theorem aliased_current_product_is_not_retired (n : Nat) :
    retirePair n none true = ["drop:p:" ++ toString n, "drop:q:" ++ toString n] := rfl

private def retirementWitness (mode : SecondPair) : List String × String :=
  let alias := mode == .aliased
  let first := ["iter:p", "iter:q", "next:p:1", "next:q:1", "mul:1", "radd:0:1"] ++
    retirePair 1 none alias ++ ["next:p:2", "next:q:2"]
  let exhausted := ["next:p:3", "next:q:3"] ++ iteratorDrops
  let (tail, outcome) := match mode with
    | .unequal => (failSecond false false ++ ["caught:ValueError"], "ValueError")
    | .multiplyFailed => (["mul:2"] ++ failSecond true false ++ ["caught:TypeError"], "TypeError")
    | .additionFailed => (["mul:2", "add:1:2", "radd:Total:2"] ++
        failSecond true true ++ ["caught:TypeError"], "TypeError")
    | .replaced => (["mul:2", "add:1:2"] ++ retirePair 2 (some 1) false ++
        exhausted ++ ["return:Total:2", "drop:total:2"], "Total:2")
    | .aliased => (["mul:2", "reuse:term:1"] ++ retirePair 2 none false ++
        exhausted ++ ["return:Term:1", "drop:term:1"], "Term:1")
  (first ++ tail, outcome)

private def observeRetirement (row : Json) : Except String Json := do
  let mode ← row.getObjValAs? String "mode"
  let mode ← match mode with
    | "normal" => pure SecondPair.replaced
    | "add-fail" => pure .additionFailed
    | "mul-fail" => pure .multiplyFailed
    | "mismatch" => pure .unequal
    | "owned-result-alias" => pure .aliased
    | _ => throw "unknown sumprod retirement scenario"
  let (trace, outcome) := retirementWitness mode
  return Json.mkObj [("outcome", toJson outcome), ("trace", toJson trace)]

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  match row.getObjVal? "scenario" with
  | .ok (.str "slot-snapshot") => return ← observeSlot row
  | .ok (.str "integer-admission") => return ← integerAdmissionWitness row
  | .ok (.str "generic-retirement") => return ← observeRetirement row
  | .ok _ => throw "unknown sumprod scenario"
  | .error _ => pure ()
  let p ← row.getObjValAs? (List String) "p"
  let q ← row.getObjValAs? (List String) "q"
  if p.length > 12 || q.length > 12 then throw "too many sumprod pulls"
  let left ← p.mapM fun t =>
    match t with
    | "small" => pure (.integer (-2) : LeftPull)
    | "wide" => pure (.integer (2^147))
    | "pull-error" => pure .raises
    | "multiply-error" => pure .multiplyError
    | "addition-error" => pure .additionError
    | _ => throw "unknown left sumprod pull"
  let right ← q.mapM fun t =>
    match t with
    | "small" => pure (.integer 3 : RightPull)
    | "wide" => pure (.integer (2^173))
    | "pull-error" => pure .raises
    | _ => throw "unknown right sumprod pull"
  let l ← row.getObjValAs? String "p_entry" >>= entry
  let r ← row.getObjValAs? String "q_entry" >>= entry
  let (trace, outcome) := enter (left,right) l r
  return Json.mkObj [("trace", toJson trace), ("outcome", toJson outcome)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.SumProdLifecycle
