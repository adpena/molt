import MoltLowering.ASTtoTIR
import MoltPython.Semantics.EvalExpr
import MoltTIR.Semantics.EvalExpr

namespace MoltLowering

/-- Exact integer floor division and modulo agree across the model boundary,
including its shared failure projection. The source specification itself
retains ZeroDivisionError; the older evaluators still project failure to none. -/
theorem exactIntDivMod_agrees (a b : Int) :
    ((MoltPython.evalBinOp .floorDiv (.intVal a) (.intVal b)).bind lowerValue =
      MoltTIR.evalBinOp (lowerBinOp .floorDiv) (.int a) (.int b)) ∧
    ((MoltPython.evalBinOp .mod (.intVal a) (.intVal b)).bind lowerValue =
      MoltTIR.evalBinOp (lowerBinOp .mod) (.int a) (.int b)) := by
  by_cases h : b = 0 <;>
    simp [MoltPython.evalBinOp, MoltTIR.evalBinOp, lowerValue, lowerBinOp, h]

/-- The modeled source operations project the same typed specification
result, rather than defining a second division semantics. -/
theorem sourceIntDivMod_projects (a b : Int) :
    (MoltPython.evalBinOp .floorDiv (.intVal a) (.intVal b) =
      ((MoltPython.Spec.intDivMod a b).map (fun qr => MoltPython.PyValue.intVal qr.1)).toOption) ∧
    (MoltPython.evalBinOp .mod (.intVal a) (.intVal b) =
      ((MoltPython.Spec.intDivMod a b).map (fun qr => MoltPython.PyValue.intVal qr.2)).toOption) := by
  by_cases h : b = 0 <;>
    simp [MoltPython.evalBinOp, MoltPython.Spec.intDivMod, Except.map, Except.toOption, h]

end MoltLowering
