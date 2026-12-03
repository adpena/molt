import Lean.Data.Json

namespace MoltPython.Spec.SetDisjointness
open Lean

inductive Outcome where
  | disjoint | intersects | failure
  deriving DecidableEq

inductive Compare where
  | hit | miss | throws
  deriving DecidableEq

/-- The caller may supply a stored hash only when the other operand is an
exact set. On ties, keep the receiver as the lookup target. -/
def scanReceiver (receiverCount otherCount : Nat) : Bool :=
  decide (receiverCount < otherCount)

theorem ties_probe_receiver (size : Nat) : scanReceiver size size = false := by
  simp [scanReceiver]

inductive Step where
  | candidate (name : String) (compare : Compare)
  | hashError (name : String)
  | endIteration | nextError
  deriving DecidableEq

/-- A generic operand delivers one value at a time. A successful probe or a
failure must not read the unconsumed suffix, even when the receiver is empty. -/
def walk : List Step → List String × Outcome
  | [] => ([], .disjoint)
  | .endIteration :: _ => (["tail"], .disjoint)
  | .nextError :: _ => (["tail"], .failure)
  | .hashError name :: _ => (["pull", "hash:" ++ name], .failure)
  | .candidate name result :: rest =>
    let here := ["pull", "hash:" ++ name, "eq:left:" ++ name]
    match result with
    | .hit => (here, .intersects)
    | .throws => (here, .failure)
    | .miss => let (events, out) := walk rest; (here ++ events, out)

theorem successful_probe_leaves_tail (name : String) (tail : List Step) :
    walk (.candidate name .hit :: tail) = walk [.candidate name .hit] := rfl

theorem hash_error_does_not_probe (name : String) (tail : List Step) :
    walk (.hashError name :: tail) = (["pull", "hash:" ++ name], .failure) := rfl

private def exactProbe (left right : Nat) (rightKey : String) (matched : Bool) :
    List String × Outcome :=
  let eq := if scanReceiver left right then "eq:" ++ rightKey ++ ":left" else "eq:left:" ++ rightKey
  ([eq], if matched then .intersects else .disjoint)

private def tagged (start : String) (trail : List Step) : List String × Outcome :=
  let (events, result) := walk trail
  (start :: events, result)

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let name ← row.getObjValAs? String "case"
  let (events, result) : List String × Outcome ← match name with
  | "same" => pure ([], .intersects)
  | "same_empty" => pure ([], .disjoint)
  | "left_larger" => pure (exactProbe 2 1 "right" true)
  | "right_larger" => pure (exactProbe 1 2 "right" true)
  | "exact_miss" => pure (exactProbe 1 1 "unequal" false)
  | "hit" => pure (tagged "iter" [.candidate "right" .hit, .nextError])
  | "iterator_failure" => pure (tagged "iter" [.candidate "unequal" .miss, .nextError])
  | "empty_hash_failure" => pure (tagged "iter" [.hashError "bad", .endIteration])
  | "equality_failure" => pure (tagged "iter" [.candidate "right" .throws, .nextError])
  | "subtype" => pure (tagged "subtype" [.candidate "unequal" .miss, .endIteration])
  | _ => throw "unsupported disjointness scenario"
  let tail := match result with
    | .disjoint => Json.arr #[toJson "return", toJson true]
    | .intersects => Json.arr #[toJson "return", toJson false]
    | .failure => Json.arr #[toJson "failure", toJson true]
  return Json.arr #[toJson events, tail]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

namespace Update

inductive CommitMode where
  | staged | eager
  deriving DecidableEq

/-- A failed staged mutation does not publish its scratch state, whereas
    writes already applied to an eager target are not rolled back. -/
def published {State : Type} (mode : CommitMode) (original current : State)
    (success : Bool) : State :=
  if decide (mode = .staged) && !success then original else current

theorem staged_failure_keeps_owner {State : Type} (before scratch : State) :
    published .staged before scratch false = before := rfl

theorem eager_failure_keeps_prefix {State : Type} (before progress : State) :
    published .eager before progress false = progress := rfl

private inductive Entry where
  | zero | stored | requested
  deriving DecidableEq, BEq

private def result (success : Bool) : Json :=
  Json.arr #[toJson (if success then "returned" else "raised"), toJson true]

private def intersectionCase (fails : Bool) : Json :=
  let before : List Nat := [1, 2]
  let first : List Nat := [1]
  let second : List Nat := if fails then [2] else [2, 1]
  let proposed := before.filter (fun x => first.contains x && second.contains x)
  let during := published .staged before proposed false
  Json.arr #[
    toJson [during, during], toJson (published .staged before proposed (!fails)), result (!fails),
  ]

private def differenceCase (symmetric fails : Bool) : Json :=
  let before : List Entry := [.zero, .stored]
  -- The controlled exact-set fixture processes literal zero before the
  -- colliding pair. Other hash/slot visitation orders are outside this probe.
  let afterZero := before.filter (· != .zero)
  let comparison := if fails then Compare.throws else Compare.miss
  let extend := symmetric && decide (comparison = .miss)
  let progressed := if extend then afterZero ++ [.requested] else afterZero
  let current := published .eager before progressed (!fails)
  let during := afterZero.contains .zero
  let events := if extend then [during, during] else [during]
  Json.arr #[toJson events,
    Json.arr #[toJson (current.contains .zero), toJson current.length,
      toJson (current.contains .stored), toJson (current.contains .requested)], result (!fails)]

/-- Generic symmetric difference materializes its input before applying
    changes to the receiver. Generic difference consumes and removes in
    lockstep. This does not apply to the exact-set fast path above. -/
private def iteratorMode (symmetric : Bool) : CommitMode :=
  if symmetric then .staged else .eager

private def iteratorPrefix (before : List Nat) (symmetric : Bool) : List Nat :=
  published (iteratorMode symmetric) before (before.filter (· != 0)) false

theorem iterator_difference_publishes_yielded_removal (before : List Nat) :
    iteratorPrefix before false = before.filter (· != 0) := rfl

theorem iterator_symmetric_failure_never_publishes_prefix (before : List Nat) :
    iteratorPrefix before true = before := rfl

private def iteratorCase (symmetric fails : Bool) : Json :=
  let before : List Nat := [0, 1]
  let during := iteratorPrefix before symmetric
  let removed := before.filter (· != 0)
  let after := if fails then during else if symmetric then removed ++ [2] else removed
  Json.arr #[toJson [before, during], toJson after, result (!fails)]

private def probe (row : Json) : Except String Json := do
  let operation ← row.getObjValAs? String "mode"
  let fails ← row.getObjValAs? Bool "raises"
  match operation with
  | "intersection" => return intersectionCase fails
  | "difference" => return differenceCase false fails
  | "symmetric" => return differenceCase true fails
  | "difference_iterator" => return iteratorCase false fails
  | "symmetric_iterator" => return iteratorCase true fails
  | _ => throw "unknown set update mode"

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe
end Update

end MoltPython.Spec.SetDisjointness
