import Lean.Data.Json

namespace MoltPython.Spec.SumCompensated

open Lean

structure Compensated where
  hi : Float
  lo : Float

def Compensation (x : Float) : Compensated := ⟨x, 0⟩

def Compensated.extend (acc : Compensated) (x : Float) : Compensated :=
  let t := acc.hi + x
  let error := if acc.hi.abs >= x.abs then (acc.hi - t) + x else (x - t) + acc.hi
  ⟨t, acc.lo + error⟩

def Compensated.finish (acc : Compensated) : Float :=
  if acc.lo != 0 && acc.lo.isFinite then acc.hi + acc.lo else acc.hi

inductive Term where
  | integer (n : Int)
  | real (x : Float)
  | complex (re im : Float)

inductive Phase where
  | real (value : Compensated)
  | legacyComplex (re im : Float)
  | modernComplex (re im : Compensated)

def step (modern : Bool) : Phase → Term → Phase
  | .real acc, .integer n =>
    if modern then .real (acc.extend n.toFloat) else .real ⟨acc.hi + n.toFloat, acc.lo⟩
  | .real acc, .real x => .real (acc.extend x)
  | .real acc, .complex r i =>
    if modern then .modernComplex (Compensation (acc.finish + r)) (Compensation i)
    else .legacyComplex (acc.finish + r) (0 + i)
  | .legacyComplex re im, .integer n => .legacyComplex (re + n.toFloat) (im + 0)
  | .legacyComplex re im, .real r => .legacyComplex (re + r) (im + 0)
  | .legacyComplex re im, .complex r i => .legacyComplex (re + r) (im + i)
  | .modernComplex re im, .integer n => .modernComplex (re.extend n.toFloat) im
  | .modernComplex re im, .real r => .modernComplex (re.extend r) im
  | .modernComplex re im, .complex r i => .modernComplex (re.extend r) (im.extend i)

theorem modern_real_item_preserves_imaginary (r i : Compensated) (x : Float) :
    step true (.modernComplex r i) (.real x) = .modernComplex (r.extend x) i := rfl

theorem legacy_integer_does_not_accumulate_residual (r : Compensated) (n : Int) :
    step false (.real r) (.integer n) = .real ⟨r.hi + n.toFloat, r.lo⟩ := rfl

theorem nonfinite_residual_is_not_published (acc : Compensated) (h : acc.lo.isFinite = false) :
    acc.finish = acc.hi := by simp [Compensated.finish, h]

private def decode (encoded : String) : Except String Float := do
  let some n := encoded.toNat? | throw "expected decimal bit pattern"
  if n >= 2^64 then throw "float bit pattern exceeds 64 bits"
  return Float.ofBits n.toUInt64

private def parse (row : Json) : Except String Term := do
  match (← row.getObjValAs? String "kind") with
  | "float" => return .real (← (row.getObjValAs? String "re" >>= decode))
  | "complex" =>
    let re ← row.getObjValAs? String "re" >>= decode
    let im ← row.getObjValAs? String "im" >>= decode
    return .complex re im
  | "int" =>
    let n ← row.getObjValAs? Int "value"
    if n < -(2^31) || n >= 2^31 then throw "int input is outside portable C long slice"
    return .integer n
  | _ => throw "unknown numeric term"

private def project (x : Float) : String :=
  if x.isNaN then "nan" else toString x.toBits

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let modern := minor >= 14
  let start ← row.getObjValAs? Json "start" >>= parse
  let phase ← match start with
    | .real x => pure (.real (Compensation x))
    | .complex r i =>
      pure (if modern then .modernComplex (Compensation r) (Compensation i)
            else .legacyComplex r i)
    | .integer _ => throw "this operation requires a floating or complex start"
  let terms ← (← row.getObjValAs? (List Json) "items").mapM parse
  let encodeComplex := fun re im => Json.mkObj [
    ("kind", toJson "complex"), ("re", toJson (project re)), ("im", toJson (project im))]
  return match terms.foldl (step modern) phase with
  | .real x => Json.mkObj [("kind", toJson "float"), ("re", toJson (project x.finish))]
  | .legacyComplex re im => encodeComplex re im
  | .modernComplex re im => encodeComplex re.finish im.finish

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.SumCompensated
