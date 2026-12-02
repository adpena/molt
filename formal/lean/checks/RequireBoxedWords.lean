/- Admission of the actual exported claim, including its transitive assumptions. -/
import BoxedWords
import Lean.Elab.Command
import Lean.Meta.Native
import Lean.Util.CollectAxioms

open Lean MoltTIR.Runtime.BoxedWordContract

private theorem admitted : Refines production := MoltTIR.Checks.BoxedWords.production_refines

-- Lean 4.35's bv_decide can introduce a local axiom for the result of its
-- compiled LRAT checker. Only admit a closed invocation of that checker,
-- and replay it. A fabricated axiom name cannot certify a false verdict.
run_cmd do
  for ax in ← collectAxioms ``admitted do
    unless [``propext, ``Classical.choice, ``Quot.sound].contains ax do
      let info ← getConstInfo ax
      let some (_, lhs, rhs) := info.type.eq? | throwError "unexpected proof assumption: {ax}"
      unless lhs.isAppOfArity ``Std.Tactic.BVDecide.Reflect.verifyBVExpr 2 && rhs.isConstOf ``Bool.true do
        throwError "unexpected proof assumption: {ax}"
      Lean.Elab.Command.liftTermElabM do
        let .success _ ← Lean.Meta.nativeEqTrue `boxedWordReplay lhs
          | throwError "invalid bitvector certificate: {ax}"
