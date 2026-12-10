import Lean.Data.Json
set_option autoImplicit false

namespace MoltPython.Spec.AccumulateCustody
open Lean

inductive Mode where
  | releaseOperand | releaseDisplaced | failedWithTraceback
  deriving DecidableEq, Repr

private def publish (total newTotal : Int) (mode : Mode) : Int × Option Int :=
  match mode with
  | .releaseOperand => (newTotal, some total)
  | .releaseDisplaced => (newTotal, some newTotal)
  | .failedWithTraceback => (total, none)

theorem acquired_operand_observes_old_total (oldTotal newTotal : Int) :
    publish oldTotal newTotal .releaseOperand = (newTotal, some oldTotal) := rfl

theorem displaced_total_observes_replacement (oldTotal newTotal : Int) :
    publish oldTotal newTotal .releaseDisplaced = (newTotal, some newTotal) := rfl

theorem rooted_failed_operand_leaves_total_untouched (oldTotal newTotal : Int) :
    publish oldTotal newTotal .failedWithTraceback = (oldTotal, none) := rfl

private def ev (name : String) (args : List Int) : Json :=
  .arr ((toJson name :: args.map toJson).toArray)

private def trace (mode : Mode) (seed : Int) : Json :=
  let combine := ev "combine"
  let pull := fun i => ev "pull" [i]
  let newTotal := match mode with
    | .releaseDisplaced => seed + 2
    | _ => seed + 100
  let (published, observed) := publish seed newTotal mode
  let entry := match mode with
    | .releaseDisplaced => ev "combine-old" [2]
    | _ => ev "combine-probe" [seed]
  let (outer, tail, events) := match observed with
    | none => (toJson "raised", published + 3, [pull 3, combine [published, 3]])
    | some visible =>
      let nested := visible + 3
      let live := if mode = Mode.releaseDisplaced then nested else published
      (toJson newTotal, live + 4, [
        toJson "finalizer", pull 3, combine [visible, 3], ev "nested" [nested],
        pull 4, combine [live, 4]])
  .arr #[outer, toJson tail, toJson ([pull 1, pull 2, entry] ++ events)]

private def row (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size = 2 do throw "expected a release mode and bounded integer seed"
  let mode ← match ← a[0]!.getStr? with
    | "operand" => pure Mode.releaseOperand
    | "displaced" => pure Mode.releaseDisplaced
    | "error" => pure Mode.failedWithTraceback
    | _ => throw "unknown accumulate release mode"
  let seed ← a[1]!.getInt?
  unless -1000 ≤ seed && seed ≤ 1000 do throw "outside bounded accumulate seed"
  return trace mode seed

def requestOutputs (rows : List Json) : Except String (List Json) := rows.mapM row

end MoltPython.Spec.AccumulateCustody
