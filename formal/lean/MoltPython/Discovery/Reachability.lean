/-!
# Discovery reachability certificates

This is the positive import-graph fragment of HF-938. Freeze package
resolution and regard resolved import edges as input. An incremental result
may be checked by root inclusion, closure under the current edges, and a
rooted derivation for every retained module. Closure alone cannot exclude
a stale, self-supporting cycle after root deletion. This is a specification
theorem, not a correspondence proof about the Rust implementation.
-/

namespace MoltPython.Discovery

variable {Node : Type}

inductive Reach (root : Node → Prop) (edge : Node → Node → Prop) : Node → Prop where
  | seed {n : Node} : root n → Reach root edge n
  | step {u v : Node} : Reach root edge u → edge u v → Reach root edge v

theorem reach_mem_of_closed {root : Node → Prop} {edge : Node → Node → Prop}
    {cached : Node → Prop} (hasRoot : ∀ n, root n → cached n)
    (closed : ∀ u v, cached u → edge u v → cached v)
    {n : Node} (path : Reach root edge n) : cached n := by
  induction path with
  | @seed n hn => exact hasRoot n hn
  | @step u v _ huv ih => exact closed u v ih huv

theorem replay_iff_fresh {root : Node → Prop} {edge : Node → Node → Prop}
    {cached : Node → Prop} (hasRoot : ∀ n, root n → cached n)
    (closed : ∀ u v, cached u → edge u v → cached v)
    (rooted : ∀ n, cached n → Reach root edge n) (n : Node) :
    cached n ↔ Reach root edge n :=
  ⟨rooted n, reach_mem_of_closed hasRoot closed⟩

theorem no_unrooted_cycle (edge : Node → Node → Prop) {n : Node}
    (path : Reach (fun _ => False) edge n) : False := by
  induction path with
  | seed h => exact h
  | step _ _ ih => exact ih

/- The affected region must contain changed roots and changed edge sources,
and be forward-closed in the old graph. Closure in the union of old and
new edges is a sufficient implementation strategy. -/
theorem retained_path_survives
    {oldRoot newRoot affected : Node → Prop} {oldEdge newEdge : Node → Node → Prop}
    (rootStable : ∀ n, ¬ affected n → oldRoot n → newRoot n)
    (edgeStable : ∀ u v, ¬ affected u → oldEdge u v → newEdge u v)
    (forwardClosed : ∀ u v, affected u → oldEdge u v → affected v)
    {n : Node} (path : Reach oldRoot oldEdge n) :
    ¬ affected n → Reach newRoot newEdge n := by
  induction path with
  | @seed n hn =>
      intro outside
      exact .seed (rootStable n outside hn)
  | @step u v _ huv ih =>
      intro outsideV
      have outsideU : ¬ affected u := fun h => outsideV (forwardClosed u v h huv)
      exact .step (ih outsideU) (edgeStable u v outsideU huv)

/-- Clearing affected facts, keeping old reachable facts outside the region,
and then taking the least closure over the new edges gives the clean result. -/
theorem rederive_eq_clean
    {oldRoot newRoot affected : Node → Prop} {oldEdge newEdge : Node → Node → Prop}
    (rootStable : ∀ n, ¬ affected n → oldRoot n → newRoot n)
    (edgeStable : ∀ u v, ¬ affected u → oldEdge u v → newEdge u v)
    (forwardClosed : ∀ u v, affected u → oldEdge u v → affected v)
    (n : Node) :
    Reach (fun u => newRoot u ∨ (Reach oldRoot oldEdge u ∧ ¬ affected u)) newEdge n
      ↔ Reach newRoot newEdge n := by
  constructor
  · intro replay
    apply reach_mem_of_closed (cached := Reach newRoot newEdge) ?_ (fun _ _ => Reach.step) replay
    intro u seed
    rcases seed with h | ⟨path, outside⟩
    · exact .seed h
    · exact retained_path_survives rootStable edgeStable forwardClosed path outside
  · intro clean
    exact reach_mem_of_closed
      (cached := Reach (fun u => newRoot u ∨ (Reach oldRoot oldEdge u ∧ ¬ affected u)) newEdge)
      (fun _ h => Reach.seed (Or.inl h)) (fun _ _ => Reach.step) clean

end MoltPython.Discovery
