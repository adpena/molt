import Lean.Data.Json
import MoltPython.Spec.SplitLines

set_option autoImplicit false

namespace MoltPython.Spec.ByteIdentity

/-- CPython implementation parity at four independently tested reference pins,
    not an identity guarantee of the Python language. -/
inductive Pin where
  | py312 | py313 | py314 | py315
  deriving DecidableEq, Repr

/-- Producer paths with independently measured exact-bytes observations. -/
inductive Producer where
  | literal | listInput | tupleInput | fromHex | copiedSlice | copiedLine
  deriving DecidableEq, Repr

inductive ObjectId where
  | sharedOctet (octet : Fin 256)
  | fresh (allocation : Nat)
  deriving DecidableEq, Repr

/-- Intentionally only one output octet. A surviving exact whole receiver is
    not a fresh producer and is handled by `rowIdentity`. -/
def produced (pin : Pin) (path : Producer) (octet : Fin 256) (allocation : Nat) : ObjectId :=
  match path, pin with
  | .tupleInput, .py312 | .tupleInput, .py313 | .tupleInput, .py314 => .fresh allocation
  | _, _ => .sharedOctet octet

/-- Reuse takes precedence over the canonical copying operation. The caller
    supplies the actual receiver identity only when exact whole-row reuse holds. -/
def rowIdentity (pin : Pin) (octet : Fin 256) (allocation : Nat)
    (wholeReceiver : Option ObjectId) : ObjectId :=
  wholeReceiver.getD (produced pin .copiedLine octet allocation)

/-- Thin composition with the existing splitter. No duplicate line predicate.
    Observes only the identity of a one-octet first bytes line. -/
def firstByteLineIdentity (pin : Pin) (keep : Bool) (input : List Nat)
    (receiver : ObjectId) (allocation : Nat) : Option ObjectId :=
  match SplitLines.split .bytes keep input with
  | [b] :: _ =>
    if h : b < 256 then
      some (rowIdentity pin ⟨b, h⟩ allocation
        (if SplitLines.reusesFirst .bytes keep input then some receiver else none))
    else none
  | _ => none

theorem copiedLine_matches_literal (pin : Pin) (octet : Fin 256) (lhs rhs : Nat) :
    rowIdentity pin octet lhs none = produced pin .literal octet rhs := by
  cases pin <;> rfl

theorem whole_line_preserves_even_noncanonical_receiver (pin : Pin) (octet : Fin 256)
    (rowAllocation receiverAllocation : Nat) :
    rowIdentity pin octet rowAllocation (some (.fresh receiverAllocation)) =
      .fresh receiverAllocation := rfl

theorem distinct_copied_octets (pin : Pin) (a b : Fin 256) (n m : Nat) (h : a ≠ b) :
    rowIdentity pin a n none ≠ rowIdentity pin b m none := by
  cases pin <;> simp [rowIdentity, produced, h]

theorem older_tuple_materialization_is_not_literal (pin : Pin) (hp : pin ≠ .py315)
    (octet : Fin 256) (n m : Nat) :
    produced pin .tupleInput octet n ≠ produced pin .literal octet m := by
  cases pin <;> simp_all [produced]

theorem new_tuple_matches_literal (octet : Fin 256) (n m : Nat) :
    produced .py315 .tupleInput octet n = produced .py315 .literal octet m := rfl


open Lean

private def probe (row : Json) : Except String Json := do
  let version ← row.getObjValAs? Nat "pin"
  let pin ← match version with
    | 312 => pure Pin.py312
    | 313 => pure Pin.py313
    | 314 => pure Pin.py314
    | 315 => pure Pin.py315
    | _ => throw "unsupported bytes identity reference pin"
  let code ← row.getObjValAs? Nat "octet"
  if h : code < 256 then
    let octet : Fin 256 := ⟨code, h⟩
    let literal := produced pin .literal octet 3
    let keep := code == 10 || code == 13
    let input := if keep then [code, 105] else [code, 10, 105]
    return toJson [firstByteLineIdentity pin keep input (.fresh 1) 2 == some literal,
      produced pin .listInput octet 4 == literal,
      produced pin .tupleInput octet 5 == literal,
      produced pin .fromHex octet 6 == literal,
      produced pin .copiedSlice octet 7 == literal]
  else
    throw "bytes identity octet out of range"

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end MoltPython.Spec.ByteIdentity
