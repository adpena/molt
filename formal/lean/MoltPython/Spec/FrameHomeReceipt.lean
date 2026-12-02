import Lean.Data.Json

/-! Check a proposed raw frame-home join after dataflow has settled. -/
set_option autoImplicit false

namespace MoltPython.Spec.FrameHomeReceipt
open Lean

private structure Edge where
  key : Nat
  normal : Bool
  binding : String
  ty : String
  refcountNoop : Bool
  value : Nat
  deriving DecidableEq

private def supported (ty : String) : Bool := ["i64", "f64", "bool"].contains ty

private def admissible (ty : String) (edge : Edge) : Bool :=
  edge.normal && (edge.binding == "raw" || edge.binding == "joined") &&
    edge.ty == ty && edge.refcountNoop

private def certifies (ty : String) (expected : List Nat) (edges : List Edge) : Bool :=
  supported ty && !expected.isEmpty && expected.eraseDups == expected &&
    edges.map Edge.key == expected && edges.all (admissible ty)

private def materialize (ty : String) (expected : List Nat) (edges : List Edge) :
    Option (List Nat) :=
  if certifies ty expected edges then some (edges.map Edge.value) else none

private theorem certified_publication_is_original
    (ty : String) (expected : List Nat) (edges : List Edge) (values : List Nat)
    (checked : materialize ty expected edges = some values) :
    certifies ty expected edges = true ∧ values = edges.map Edge.value := by
  simp only [materialize] at checked
  split at checked
  · exact ⟨by assumption, (Option.some.inj checked).symm⟩
  · contradiction

private theorem certified_read_comes_from_that_edge
    (ty : String) (expected : List Nat) (edges : List Edge) (values : List Nat)
    (checked : materialize ty expected edges = some values) (i : Nat) :
    values[i]? = edges[i]?.map Edge.value := by
  rw [(certified_publication_is_original ty expected edges values checked).2]
  simp

private def getEdge (row : Json) : Except String Edge := do
  let key ← row.getObjValAs? Nat "key"
  let normal ← row.getObjValAs? Bool "normal"
  let binding ← row.getObjValAs? String "binding"
  if !["raw", "joined", "top", "unknown", "unbound"].contains binding then
    throw "unknown frame-home binding"
  let ty ← row.getObjValAs? String "type"
  let noRef ← row.getObjValAs? Bool "refcount_noop"
  let value ← row.getObjValAs? Nat "value"
  return ⟨key, normal, binding, ty, noRef, value⟩

private def probe (row : Json) : Except String Json := do
  let ty ← row.getObjValAs? String "type"
  let expected ← row.getObjValAs? (List Nat) "edges"
  let edges ← row.getObjValAs? (List Json) "arrivals" >>= List.mapM getEdge
  return toJson (materialize ty expected edges)

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM probe

end MoltPython.Spec.FrameHomeReceipt
