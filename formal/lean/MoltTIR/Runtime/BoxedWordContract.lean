/- Independent interface for the production NaN-box word generators. -/
import MoltTIR.Runtime.NanBox

namespace MoltTIR.Runtime.BoxedWordContract

inductive Tag where | int | bool | none | ptr | pending

def Tag.matches (tag : Tag) (x : UInt64) : Prop :=
  match tag with
  | .int => IsInt x
  | .bool => IsBool x
  | .none => IsNone_ x
  | .ptr => IsPtr x
  | .pending => IsPending x

structure Operations where
  hasTag : Tag → BitVec 64 → Bool
  lacksTag : Tag → BitVec 64 → Bool
  unpack : BitVec 64 → BitVec 64
  fits : BitVec 64 → Bool
  truth : BitVec 64 → Bool
  isFloat : BitVec 64 → Bool
  pack : BitVec 64 → BitVec 64

/-- The signed inline payload occupies the low 47 bits. -/
def payload (x : BitVec 64) := (x.truncate 47).signExtend 64

/-- The independent specification covers every input word. The raw payload
    may be read speculatively; interpreting it as a Python integer requires
    the appropriate tag. -/
structure Refines (ops : Operations) : Prop where
  has_tag (tag : Tag) (x : BitVec 64) :
    ops.hasTag tag x = true ↔ tag.matches (UInt64.ofBitVec x)
  lacks_tag (tag : Tag) (x : BitVec 64) :
    ops.lacksTag tag x = true ↔ ¬ tag.matches (UInt64.ofBitVec x)
  unpack (x : BitVec 64) : ops.unpack x = payload x
  fits (x : BitVec 64) : ops.fits x = true ↔ payload x = x
  truth (x : BitVec 64) : ops.truth x = x.getLsbD 0
  is_float (x : BitVec 64) : ops.isFloat x = true ↔ IsFloat (UInt64.ofBitVec x)
  pack (x : BitVec 64) : ops.pack x =
    (QNAN ||| TAG_INT).toBitVec ||| (x.truncate 47).zeroExtend 64

end MoltTIR.Runtime.BoxedWordContract
