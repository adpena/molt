/-! Shared signed Py_ssize_t admission for sequence iterator __setstate__. -/
namespace MoltPython.Spec.IteratorStateAdmission

/-- This is measured PyLong storage admission, not Python's __index__ protocol. -/
def signed (width : Nat) (kind : String) (value : Int) : Except String (Except String Int) := do
  if ![32, 64].contains width then throw "unsupported signed iterator width"
  let represented : Except String Int ← match kind with
    | "integer" | "subclass" => pure (.ok value)
    | "bool" => pure (.ok (if value == 0 then 0 else 1))
    | "index-only" | "other" => pure (.error "TypeError")
    | _ => throw "unknown iterator state operand"
  let limit : Int := (2 : Int) ^ (width - 1)
  return match represented with
    | .error kind => .error kind
    | .ok n => if n < -limit || n ≥ limit then .error "OverflowError" else .ok n

theorem rejects_index_slot_without_calling (value : Int) :
    signed 64 "index-only" value = .ok (.error "TypeError") := rfl

end MoltPython.Spec.IteratorStateAdmission
