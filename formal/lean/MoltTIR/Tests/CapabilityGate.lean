/- Consumer of the public decision contract for a resolved runtime policy. -/
import MoltTIR.Runtime.CapabilityGate
import Lean.Elab.Command
import Lean.Util.CollectAxioms

namespace MoltTIR.Tests

open MoltTIR.Runtime

/-- Pin the statement independently of the model's proof. The generated
    operation registry supplies the target and requirements at the boundary. -/
theorem frozenCapabilityDecisions (cfg : RuntimeConfig) (name : Capability)
    (supported : Bool) (required extra : List Capability) :
    (HasCapability cfg name ↔ cfg.grantedCaps.member name = true) ∧
    (operationAllowed cfg supported required extra = true ↔
      supported = true ∧ ∀ grant ∈ required ++ extra, cfg.grantedCaps.member grant = true) :=
  ⟨capability_iff_membership cfg name, operation_allowed_iff cfg supported required extra⟩

-- Check the transitive proof dependencies after elaboration. Stronger proofs
-- that eliminate an assumption remain admissible.
run_cmd do
  for assumption in ← Lean.collectAxioms ``frozenCapabilityDecisions do
    unless [``propext, ``Quot.sound].contains assumption do
      throwError "unapproved axiom in frozen capability decisions: {assumption}"

end MoltTIR.Tests
