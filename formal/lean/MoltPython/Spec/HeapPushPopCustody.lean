import Lean.Data.Json

namespace HeapPushPopCustody
open Lean

inductive ComparePath where
  | direct | rich
  deriving DecidableEq

inductive Outcome where
  | truth | falsehood | failed
  deriving DecidableEq

inductive RetireAction where
  | neither | rootClears | resultClears
  deriving DecidableEq

inductive Identity where
  | original | replacement | incoming | empty
  deriving DecidableEq

def Identity.label : Identity → String
  | .original => "original"
  | .replacement => "replacement"
  | .incoming => "incoming"
  | .empty => "empty"

inductive Delivery where
  | returned (which : Identity) | raisedIndex | raisedMarker
  deriving DecidableEq

def Delivery.wire : Delivery → List String
  | .returned which => ["return", which.label]
  | .raisedIndex => ["raise", "IndexError"]
  | .raisedMarker => ["raise", "marker"]

/-- Only true results consult the live root; a callback's failure wins even when the root clears. -/
def settle (outcome : Outcome) (live : Identity) : Delivery × Identity :=
  match outcome, live with
  | .failed, _ => (.raisedMarker, live)
  | .falsehood, _ => (.returned .incoming, live)
  | .truth, .empty => (.raisedIndex, .empty)
  | .truth, root => (.returned root, .incoming)

theorem false_result_keeps_live_root (root : Identity) :
    settle .falsehood root = (.returned .incoming, root) := by
  cases root <;> rfl

theorem marker_beats_live_root (root : Identity) :
    settle .failed root = (.raisedMarker, root) := by
  cases root <;> rfl

theorem truth_rechecks_empty : settle .truth .empty = (.raisedIndex, .empty) := rfl

def report (path : ComparePath) (outcome : Outcome) (action : RetireAction) : Json :=
  let initialLive := Identity.replacement
  let events := [["compare", Identity.original.label]]
  let events := if path == .rich then events ++ [["truth", initialLive.label]] else events
  -- A failing truth callback retains the result through its traceback, not the old receiver.
  let canRetireResult := path == .rich && outcome != .failed
  let events := if canRetireResult then events ++ [["result_retire", initialLive.label]] else events
  let afterResult := if canRetireResult && action == .resultClears then Identity.empty else initialLive
  -- A failing comparator itself retains its old receiver through the traceback.
  let canRetireRoot := path == .rich || outcome != .failed
  let events := if canRetireRoot then events ++ [["root_retire", afterResult.label]] else events
  let live := if canRetireRoot && action == .rootClears then Identity.empty else afterResult
  let (delivery, finalRoot) := settle outcome live
  toJson [toJson delivery.wire, toJson events, toJson finalRoot.label]

def run (row : Json) : Except String Json := do
  let [path, outcome, action] ← row.getArr?.map Array.toList
    | throw "heap root custody requires three fields"
  let path ← match ← path.getStr? with
    | "direct" => pure ComparePath.direct
    | "rich" => pure ComparePath.rich
    | _ => throw "invalid comparison path"
  let outcome ← match ← outcome.getStr? with
    | "true" => pure Outcome.truth
    | "false" => pure Outcome.falsehood
    | "raise" => pure Outcome.failed
    | _ => throw "invalid comparison outcome"
  let action ← match ← action.getStr? with
    | "neither" => pure RetireAction.neither
    | "top_clears" => pure RetireAction.rootClears
    | "result_clears" => pure RetireAction.resultClears
    | _ => throw "invalid retirement action"
  if path == .direct && action == .resultClears then
    throw "direct Boolean cannot have a retirement callback"
  pure (report path outcome action)

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM run

end HeapPushPopCustody
