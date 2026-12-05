import MoltPython.Spec.NextProtocol

/-! Runtime-independent behavior of all/any after a single iterator acquisition.
    Ownership events release references, not necessarily objects: escaped aliases
    and traceback references may delay an actual Python finalizer. -/
namespace MoltPython.Spec.TruthFold
set_option autoImplicit false

inductive Truth where
  | value (result : Bool)
  | error (className identity : String)

inductive Effect where
  | pull
  | test (item : String)
  | releaseItem (item : String)
  | releaseIterator
  | clearDriverStop (identity : String)
  deriving DecidableEq, Repr

inductive Outcome where
  | result (value : Bool)
  | raise (className identity : String)
  deriving DecidableEq, Repr

structure Observation where
  outcome : Outcome
  effects : List Effect
  deriving DecidableEq, Repr

/-- The deciding truth value is false for all and true for any. An exhausted
    schedule defaults to the opposite. Iterator StopIteration and an exception
    from truth testing are different channels, even for the same object. -/
def consume (decisive : Bool) (truth : String → Truth) :
    List NextProtocol.Step → Observation
  | [] => ⟨.result (!decisive), [.pull, .releaseIterator]⟩
  | step :: rest =>
    match step with
    | .cleanEnd => ⟨.result (!decisive), [.pull, .releaseIterator]⟩
    | .stop _ identity =>
      ⟨.result (!decisive), [.pull, .releaseIterator, .clearDriverStop identity]⟩
    | .failure name identity =>
      ⟨.raise name identity, [.pull, .releaseIterator]⟩
    | .noSlot name =>
      ⟨.raise "TypeError" name, [.pull, .releaseIterator]⟩
    | .item item =>
      let itemEffects := [Effect.pull, .test item, .releaseItem item]
      match truth item with
      | .error name identity => ⟨.raise name identity, itemEffects ++ [.releaseIterator]⟩
      | .value value =>
        if value == decisive then
          ⟨.result value, itemEffects ++ [.releaseIterator]⟩
        else
          let next := consume decisive truth rest
          ⟨next.outcome, itemEffects ++ next.effects⟩

theorem decisive_result_leaves_tail (value : Bool) (item : String)
    (rest : List NextProtocol.Step) :
    consume value (fun _ => .value value) (.item item :: rest) =
      ⟨.result value, [.pull, .test item, .releaseItem item, .releaseIterator]⟩ := by
  cases value <;> rfl

theorem driver_stop_retires_iterator_before_normalization
    (decisive : Bool) (truth : String → Truth) (name identity : String)
    (rest : List NextProtocol.Step) :
    consume decisive truth (.stop name identity :: rest) =
      ⟨.result (!decisive), [.pull, .releaseIterator, .clearDriverStop identity]⟩ := rfl

theorem truth_stop_preserves_original_error_and_never_pulls_tail
    (decisive : Bool) (item identity : String) (rest : List NextProtocol.Step) :
    consume decisive (fun _ => .error "StopIteration" identity) (.item item :: rest) =
      ⟨.raise "StopIteration" identity, [.pull, .test item, .releaseItem item, .releaseIterator]⟩ := rfl

open Lean

private def traceName : Effect → String
  | .pull => "pull"
  | .test _ => "truth"
  | .releaseItem _ => "drop:item"
  | .releaseIterator => "drop:iterator"
  | .clearDriverStop witness => "stop-payload-retired:" ++ witness

private def outcomeName : Outcome → String
  | .result value => if value then "True" else "False"
  | .raise name witness => name ++ ":" ++ witness

private def replay (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if ![12, 13, 14, 15].contains minor then throw "unsupported Python minor"
  let fold ← row.getObjValAs? String "fold"
  if fold != "all" && fold != "any" then throw "unknown truth fold"
  let scenario ← row.getObjValAs? String "scenario"
  let steps : List NextProtocol.Step ← match scenario with
    | "stop" => pure [.stop "StopIteration" "stop-payload"]
    | "substop" => pure [.stop "StopSub" "substop-payload"]
    | "fail" => pure [.failure "ValueError" "same"]
    | "yes" | "no" | "truth-stop" => pure [.item scenario, .cleanEnd]
    | _ => throw "unknown truth fold scenario"
  let truth (item : String) : Truth :=
    if item == "truth-stop" then .error "StopIteration" "same"
    else .value (item == "yes")
  let result := consume (fold == "any") truth steps
  -- A traceback retains the truth-test item after the fold has released
  -- its reference. Keep the release in the proof, not the visible projection.
  let visible := result.effects.filter (fun effect => match effect with
    | .releaseItem _ => scenario != "truth-stop"
    | _ => true)
  return Json.arr #[toJson (outcomeName result.outcome), toJson (visible.map traceName)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM replay

end MoltPython.Spec.TruthFold
