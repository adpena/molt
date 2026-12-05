/-! Shared lockstep transition for map/zip. Child acquisition and ownership
    are policies of callers; this transition carries cursor state across pulls. -/
namespace MoltPython.Spec.Lockstep
set_option autoImplicit false

inductive Pull (α ε : Type) where
  | item (value : α)
  | end (observation : Option ε)
  | failure (error : ε)

inductive Outcome (α ε : Type) where
  | row (items : List α)
  | stopped (observation : Option ε)
  | fault (error : ε)
  | shorter (prior : Nat)
  | longer (prior : Nat)

structure Transition (σ event α ε : Type) where
  state : σ
  events : List event
  outcome : Outcome α ε

abbrev Take (σ ι event α ε : Type) := σ → ι → σ × event × Pull α ε

private def probe {σ ι event α ε : Type} (take : Take σ ι event α ε)
    (state : σ) (position : Nat) : List ι → Transition σ event α ε
  | [] => ⟨state, [], .stopped none⟩
  | source :: rest =>
    let (after, observed, result) := take state source
    match result with
    | .item _ => ⟨after, [observed], .longer position⟩
    | .failure err => ⟨after, [observed], .fault err⟩
    | .end _ =>
      let later := probe take after (position + 1) rest
      { later with events := observed :: later.events }

/-- Strictness is sampled after a child exhausts, permitting bounded
    projections with live state and preserving the pull's observed event. -/
def round {σ ι event α ε : Type} (take : Take σ ι event α ε)
    (strictAfter : event → Bool) (state : σ) (position : Nat) :
    List ι → Transition σ event α ε
  | [] => ⟨state, [], .row []⟩
  | source :: rest =>
    let (after, observed, result) := take state source
    match result with
    | .failure err => ⟨after, [observed], .fault err⟩
    | .end payload =>
      if !strictAfter observed then ⟨after, [observed], .stopped payload⟩
      else if position == 0 then
        let tail := probe take after 1 rest
        { tail with events := observed :: tail.events }
      else ⟨after, [observed], .shorter position⟩
    | .item value =>
      let later := round take strictAfter after (position + 1) rest
      let outcome := match later.outcome with
        | .row items => .row (value :: items)
        | other => other
      ⟨later.state, observed :: later.events, outcome⟩

end MoltPython.Spec.Lockstep
