import Lean.Data.Json

/-! A bounded observation point for math.dist. Numerical checking here uses
    integral unit differences, not a replacement for the floating norm. -/
namespace MoltPython.Spec.DistCustody
open Lean

inductive InputKind where
  | generic | tupleSubclass | rightAcquisitionFault
  deriving DecidableEq

def acquisition (minor : Nat) (kind : InputKind) : List String :=
  match kind with
  | .tupleSubclass => []
  | .rightAcquisitionFault => ["iter:p"] ++ (if minor ≤ 13 then ["len:p"] else []) ++ ["iter:q"]
  | .generic =>
    ["iter:p"] ++ (if minor ≤ 13 then ["len:p"] else []) ++
    ["iter:q"] ++ (if minor ≤ 13 then ["len:q"] else [])

def compare (minor : Nat) (kind : InputKind) (left right : Nat)
    (leftFault rightFault : Bool) : List String × String :=
  let acquired := acquisition minor kind
  if kind = .rightAcquisitionFault then (acquired, "same-iter-error")
  else if left ≠ right then (acquired, "ValueError")
  else if left = 0 then (acquired, "square:0")
  else if leftFault then (acquired ++ ["float:p0"], "same-float-error")
  else if rightFault then (acquired ++ ["float:p0", "float:q0"], "same-float-error")
  else
    (acquired ++ (List.range left).flatMap (fun i =>
      ["float:p" ++ toString i, "float:q" ++ toString i]), "square:" ++ toString left)

theorem mismatch_before_any_conversion (minor left right : Nat) (kind : InputKind)
    (lf rf : Bool) (h : left ≠ right) (ok : kind ≠ .rightAcquisitionFault) :
    compare minor kind left right lf rf = (acquisition minor kind, "ValueError") := by
  simp [compare, ok, h]

theorem right_acquisition_fault_beats_left_float (minor p q : Nat) (rf : Bool) :
    compare minor .rightAcquisitionFault p q true rf =
      (acquisition minor .rightAcquisitionFault, "same-iter-error") := by
  simp [compare]

theorem tuple_subclass_bypasses_iter_and_length (minor : Nat) :
    acquisition minor .tupleSubclass = [] := rfl

theorem versioned_hint :
    acquisition 13 .generic = ["iter:p", "len:p", "iter:q", "len:q"] ∧
    acquisition 14 .generic = ["iter:p", "iter:q"] := by decide

private def observe (row : Json) : Except String Json := do
  let version ← row.getObjValAs? Nat "minor"
  if version < 12 || version > 15 then throw "unsupported Python minor"
  let kind ← match (← row.getObjValAs? String "kind") with
    | "general" => pure InputKind.generic
    | "tuple-subclass" => pure InputKind.tupleSubclass
    | "right-iter-fault" => pure InputKind.rightAcquisitionFault
    | _ => throw "unsupported math.dist fixture kind"
  let left ← row.getObjValAs? Nat "left"
  let right ← row.getObjValAs? Nat "right"
  if left > 2 || right > 2 then throw "dist fixture length exceeds 2"
  let lf ← row.getObjValAs? Bool "left_fault"
  let rf ← row.getObjValAs? Bool "right_fault"
  let (trace, outcome) := compare version kind left right lf rf
  return Json.mkObj [("events", toJson trace), ("outcome", toJson outcome)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.DistCustody
