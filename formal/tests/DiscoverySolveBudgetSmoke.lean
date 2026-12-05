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
  let sweep := fun n : Nat => (min 64 (n + 1), [n, n + 1, n])
  let rows := fun (_ : Nat) (scratch : List Nat) => scratch
  unless (settledProjection sweep rows 64 0).isNone do
    throw (IO.userError "exhausted solve incorrectly published projected rows")
  let stable := settledProjection sweep rows 65 0
  unless stable == some (64, [64, 65, 64]) && stable == eagerProjection sweep rows 65 0 do
    throw (IO.userError "settled projection dropped, duplicated or reordered rows")
  -- All split points of each budget around the cutoff, including zero.
  for total in [63, 64, 65, 66, 80] do
    for first in List.range (total + 1) do
      let resumed := resumeChunk sweep rows (total - first) (runChunk sweep rows first 0)
      unless publishChunk resumed == settledProjection sweep rows total 0 do
        throw (IO.userError "chunk split changed admission, state or ordered rows")
  let checkpoint := runChunk sweep rows 32 0
  unless (publishChunk checkpoint).isNone &&
      (publishChunk (runChunk sweep rows 33 0)).isNone &&
      publishChunk (resumeChunk sweep rows 33 checkpoint) == some (64, [64, 65, 64]) do
    throw (IO.userError "partial cursor was published, discarded, or treated as fixed")
  let oscillate := fun b : Bool => (!b, [b])
  let boolRows := fun (_ : Bool) (scratch : List Bool) => scratch
  unless (publishChunk (resumeChunk oscillate boolRows 33 (runChunk oscillate boolRows 32 false))).isNone do
    throw (IO.userError "a chunk boundary incorrectly certified an oscillation")
  IO.println "Discovery solve-budget controls passed, including 343 chunk splits"
