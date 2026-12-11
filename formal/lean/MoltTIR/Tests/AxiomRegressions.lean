/-
  MoltTIR.Tests.AxiomRegressions — counterexamples to three deleted axioms
  (HF-1120). Each axiom asserted a property of every program with no
  premise, and each proved `False`.

  1. `ssa_of_wellformed_tir`: a well-formed function need not be SSA, so
     CSE takes `FuncSSA` as a premise.
  2. `instrRhsTotal_of_welltyped`: a function whose instructions all
     execute can hold an RHS that does not evaluate in every environment.
  3. `sccpWorklist_env_sound`: the SCCP worklist records a constant that
     the empty environment does not bind.
-/
import MoltTIR.WellFormed
import MoltTIR.Simulation.PassSimulation
import MoltTIR.Passes.SCCPMulti
import MoltTIR.Passes.SCCPCorrect

namespace MoltTIR.Tests

/-- `x0 := 1; x0 := 2; return x0`: in scope everywhere, two definitions of x0. -/
def dupDefBlock : Block :=
  ⟨[], [⟨0, .val (.int 1)⟩, ⟨0, .val (.int 2)⟩], .ret (.var 0)⟩

def dupDefFunc : Func := ⟨0, [(0, dupDefBlock)]⟩

theorem dupDef_wellFormed :
    blockWellFormed dupDefBlock = true ∧ funcEntryExists dupDefFunc := by
  constructor
  · decide
  · simp [funcEntryExists, dupDefFunc, Func.blocks]

theorem dupDef_not_ssa : ¬ FuncSSA dupDefFunc := by
  intro h
  cases h 0 dupDefBlock rfl with
  | cons _ _ hfresh _ =>
    exact hfresh.dst_distinct ⟨0, .val (.int 2)⟩ (List.mem_singleton_self _) rfl

/-- `x0 := 1; x1 := x0`: every execution succeeds, but `x0` alone does not
    evaluate in the empty environment. -/
theorem instrTotal_not_rhsTotal :
    execInstrs Env.empty [⟨0, .val (.int 1)⟩, ⟨1, .var 0⟩] ≠ none ∧
    evalExpr Env.empty (.var 0) = none := by
  constructor
  · simp [execInstrs, evalExpr, Env.set]
  · rfl

/-- Block 0 defines `x3 := 5` and jumps to block 1. -/
def constJumpFunc : Func :=
  ⟨0, [(0, ⟨[], [⟨3, .val (.int 5)⟩], .jmp 1 []⟩), (1, ⟨[], [], .ret (.var 3)⟩)]⟩

theorem sccpWorklist_not_sound_for_every_env :
    ¬ AbsEnvStrongSound ((sccpWorklist constJumpFunc 2).blockStates 1 |>.inEnv) Env.empty := by
  intro h
  have := h.2 3 (.int 5) (by decide)
  simp [Env.empty] at this

end MoltTIR.Tests
