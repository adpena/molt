/-
  Ranked closure certificates and admitted source discovery.

  For the source graph, module identities index a single admitted catalog.
  The roots are the admitted inputs for this solve. An edge goes from the
  source owning a current scan to a candidate that the catalog admits.
  In discover_program, these scans include the initializer and the local
  activations that it justifies under the supplied premises. The roots and
  edge relation are supplied facts. The theorem assumes this projection.
  Candidates that require a resolver and runtime import execution remain outside its scope.
-/
import Init

set_option autoImplicit false

namespace MoltTIR.AbstractInterp.DiscoveryCertificate

variable {Fact : Type}

/-- A positive inference stratum. A rule may require several facts or none. -/
abbrev Rules (Fact : Type) := (Fact → Prop) → Fact → Prop

def MonotoneRules (rules : Rules Fact) : Prop :=
  ∀ {p q : Fact → Prop}, (∀ a, p a → q a) → ∀ a, rules p a → rules q a

def Closed (rules : Rules Fact) (p : Fact → Prop) : Prop :=
  ∀ a, rules p a → p a

/-- For monotone rules, membership in every closed set characterizes the least closed set. -/
def Required (rules : Rules Fact) (a : Fact) : Prop :=
  ∀ p, Closed rules p → p a

/-- Closure includes every required fact. Strictly descending support proves
    each retained fact belongs to every closed set. -/
theorem rankedClosureExact (rules : Rules Fact) (mono : MonotoneRules rules)
    (kept : Fact → Prop) (rank : Fact → Nat) (closed : Closed rules kept)
    (support : ∀ a, kept a → rules (fun b => kept b ∧ rank b < rank a) a)
    (a : Fact) : kept a ↔ Required rules a := by
  constructor
  · intro ha p hp
    have byRank : ∀ n x, rank x = n → kept x → p x := by
      intro n
      induction n using Nat.strongRecOn with
      | ind n ih =>
        intro x hx hk
        apply hp
        apply mono (p := fun b => kept b ∧ rank b < rank x) (q := p)
        · intro b hb
          exact ih (rank b) (hx ▸ hb.2) b rfl hb.1
        · exact support x hk
    exact byRank (rank a) a rfl ha
  · intro h
    exact h kept closed

variable {ModuleId : Type}

/-- Directed reachability includes the zero-length path at each root. -/
def AdmittedReachable (roots : ModuleId → Prop) (edge : ModuleId → ModuleId → Prop)
    (target : ModuleId) : Prop :=
  ∃ root, roots root ∧ (root = target ∨ Relation.TransGen edge root target)

private def sourceRules (roots : ModuleId → Prop)
    (edge : ModuleId → ModuleId → Prop) : Rules ModuleId :=
  fun p target => roots target ∨ ∃ source, p source ∧ edge source target

private theorem sourceRulesMonotone (roots : ModuleId → Prop)
    (edge : ModuleId → ModuleId → Prop) : MonotoneRules (sourceRules roots edge) := by
  intro p q implies target step
  rcases step with root | ⟨source, hs, he⟩
  · exact Or.inl root
  · exact Or.inr ⟨source, implies source hs, he⟩

private theorem requiredIffAdmittedReachable (roots : ModuleId → Prop)
    (edge : ModuleId → ModuleId → Prop) (target : ModuleId) :
    Required (sourceRules roots edge) target ↔ AdmittedReachable roots edge target := by
  constructor
  · intro required
    apply required (AdmittedReachable roots edge)
    intro dst step
    rcases step with root | ⟨src, ⟨root, hr, path⟩, he⟩
    · exact ⟨dst, root, Or.inl rfl⟩
    · rcases path with rfl | path
      · exact ⟨root, hr, Or.inr (.single he)⟩
      · exact ⟨root, hr, Or.inr (.tail path he)⟩
  · intro ⟨root, hr, path⟩ p closed
    have hroot : p root := closed root (Or.inl hr)
    rcases path with rfl | path
    · exact hroot
    · induction path with
      | single he => exact closed _ (Or.inr ⟨root, hroot, he⟩)
      | tail _ he ih => exact closed _ (Or.inr ⟨_, ih, he⟩)

/-- Retaining all roots and following all current admitted edges from retained
    sources gives coverage. Supporting each retained non-root by one incoming
    edge from a lower-ranked retained source excludes stale support cycles.
    Other edges may participate in cycles. -/
theorem rankedAdmittedReachabilityExact (roots : ModuleId → Prop)
    (edge : ModuleId → ModuleId → Prop) (kept : ModuleId → Prop) (rank : ModuleId → Nat)
    (keepRoot : ∀ m, roots m → kept m)
    (followEdge : ∀ source target, kept source → edge source target → kept target)
    (support : ∀ target, kept target →
      roots target ∨ ∃ source, kept source ∧ rank source < rank target ∧ edge source target)
    (target : ModuleId) : kept target ↔ AdmittedReachable roots edge target := by
  have closed : Closed (sourceRules roots edge) kept := by
    intro m step
    rcases step with root | ⟨source, hs, he⟩
    · exact keepRoot m root
    · exact followEdge source m hs he
  have rankedSupport : ∀ m, kept m →
      sourceRules roots edge (fun source => kept source ∧ rank source < rank m) m := by
    intro m hm
    rcases support m hm with root | ⟨source, hs, smaller, he⟩
    · exact Or.inl root
    · exact Or.inr ⟨source, ⟨hs, smaller⟩, he⟩
  exact (rankedClosureExact _ (sourceRulesMonotone roots edge) kept rank closed
    rankedSupport target).trans (requiredIffAdmittedReachable roots edge target)

/- In one generation the cursors of a value's candidate/demand row delimit
   its previously joined prefixes. At each drain the two delta arms emit the
   newly enabled product. A later resolver or source generation starts fresh. -/
namespace Incidence

variable {C D : Type}
abbrev Pred (α : Type) := α → Prop

def Joined (eligible : C → D → Prop) (candidates : Pred C) (demands : Pred D)
    (c : C) (d : D) : Prop := candidates c ∧ demands d ∧ eligible c d

/-- The old side and the newly admitted side use the same semantic identity. -/
def Added {α : Type} (old arrivals : Pred α) (x : α) : Prop := arrivals x ∧ ¬old x

def Present {α : Type} (old arrivals : Pred α) (x : α) : Prop := old x ∨ arrivals x

/-- Old demands see new candidates. New demands see every present candidate. -/
def Dispatch (c₀ newC : Pred C) (d₀ newD : Pred D) (c : C) (d : D) : Prop :=
  (Added c₀ newC c ∧ d₀ d) ∨ (Present c₀ newC c ∧ Added d₀ newD d)

theorem delta_exact (eligible : C → D → Prop) (c₀ newC : Pred C) (d₀ newD : Pred D)
    (c : C) (d : D) [Decidable (d₀ d)] :
    (Dispatch c₀ newC d₀ newD c d ∧ eligible c d) ↔
      (Joined eligible (Present c₀ newC) (Present d₀ newD) c d ∧
        ¬Joined eligible c₀ d₀ c d) := by
  constructor
  · rintro ⟨(⟨⟨arrived, absent⟩, oldD⟩ | ⟨present, ⟨arrived, absent⟩⟩), ok⟩
    · exact ⟨⟨Or.inr arrived, Or.inl oldD, ok⟩, fun old => absent old.1⟩
    · exact ⟨⟨present, Or.inr arrived, ok⟩, fun old => absent old.2.1⟩
  · rintro ⟨⟨presentC, presentD, ok⟩, missing⟩
    refine ⟨?_, ok⟩
    by_cases oldD : d₀ d
    · have absent : ¬c₀ c := fun oldC => missing ⟨oldC, oldD, ok⟩
      exact Or.inl ⟨⟨presentC.resolve_left absent, absent⟩, oldD⟩
    · exact Or.inr ⟨presentC, presentD.resolve_left oldD, oldD⟩

theorem disjoint_arms (c₀ newC : Pred C) (d₀ newD : Pred D) (c : C) (d : D) :
    (Added c₀ newC c ∧ d₀ d) → ¬(Present c₀ newC c ∧ Added d₀ newD d) :=
  fun first second => second.2.2 first.2

end Incidence

end MoltTIR.AbstractInterp.DiscoveryCertificate
