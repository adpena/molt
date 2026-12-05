import MoltPython.Discovery.SolveBudget

open MoltPython.Discovery.SolveBudget

private def reverseRingSweep (bits : Array Bool) : Array Bool :=
  ((List.range bits.size).reverse).foldl (fun state i =>
    state.set! i ((i == 0) || state[(i + state.size - 1) % state.size]!)) bits

-- This finite synthetic ring is only a bounded executable witness, not a
-- proof about admissible Molt SSA order or the identity/lifetime lattice.
def main : IO Unit := do
  unless (checkedSolve reverseRingSweep 64 (Array.replicate 64 false)).isNone do
    throw (IO.userError "64-round budget incorrectly certified convergence")
  unless (checkedSolve reverseRingSweep 65 (Array.replicate 64 false)) ==
      some (Array.replicate 64 true) do
    throw (IO.userError "65-round synthetic ring failed to reach its stable state")
  unless (checkedSolve Bool.not 64 false).isNone do
    throw (IO.userError "oscillation incorrectly certified convergence")
  IO.println "3 discovery solve-budget smoke controls passed"

