import Lean.Data.Json

/-! Python-visible shared backing and explicit buffer-export custody. -/
set_option autoImplicit false

namespace MoltPython.Spec.BufferCustody
open Lean

private structure View where
  identity : Nat
  origin : Option Nat := none
  offset : Nat := 0

private def heldByExport (views : List View) (live : List Nat) (identity : Nat) : Bool :=
  views.any fun v => v.origin == some identity && live.contains v.identity

private def release (views : List View) (live : List Nat) (identity : Nat) :
    Bool × List Nat :=
  if heldByExport views live identity then (false, live)
  else (true, live.filter (· != identity))

private theorem blocked_release_preserves_ownership
    (views : List View) (live : List Nat) (identity : Nat)
    (blocked : heldByExport views live identity = true) :
    release views live identity = (false, live) := by
  simp [release, blocked]

private def ok (value : Json := .null) : Json := .arr #[toJson "ok", value]
private def error (name : String) : Json := .arr #[toJson "error", toJson name]

private def observe (views : List View) (bytesIO : Bool) (data : List Nat)
    (live : List Nat) (name : String) (view : View) : Json × List Nat × List Nat :=
  let (released, next) := release views live view.identity
  let readbacks := views.map fun v =>
    if next.contains v.identity then ok (toJson (data.drop v.offset))
    else error "ValueError"
  let grow := next.isEmpty
  let resize := if grow then ok (if bytesIO then toJson (1 : Nat) else .null)
    else error "BufferError"
  let event := .arr #[toJson name, if released then ok .null else error "BufferError",
    toJson readbacks, resize]
  (event, next, if grow then data ++ [100] else data)

private def execute (views : List View) (bytesIO : Bool)
    (data : List Nat) (live : List Nat) : List (String × View) → List Json × List Nat
  | [] => ([], data)
  | (name, view) :: rest =>
    let (event, next, bytes) := observe views bytesIO data live name view
    let (events, finalBytes) := execute views bytesIO bytes next rest
    (event :: events, finalBytes)

private def probe (row : Json) : Except String Json := do
  let owner ← row.getObjValAs? String "owner"
  let relation ← row.getObjValAs? String "relation"
  let first ← row.getObjValAs? String "first"
  if !["bytearray", "array", "bytesio"].contains owner then throw "unknown buffer owner"
  let root : View := ⟨0, none, 0⟩
  let child : View ← match relation with
    | "alias" => pure root
    | "slice" | "export-of-child" => pure ⟨1, none, 1⟩
    | "cast" | "clone" => pure ⟨1, none, 0⟩
    | "export" => pure ⟨1, some 0, 0⟩
    | _ => throw "unknown buffer relation"
  let names := [("root", root), ("child", child)] ++
    (if relation == "export-of-child" then [("grandchild", ⟨2, some 1, 1⟩)] else [])
  let some firstView := names.find? (fun v => v.1 == first)
    | throw "unknown first release"
  let order := firstView :: (names.filter (fun v => v.1 != first)) ++ names.reverse
  let views := names.map Prod.snd
  let (events, data) := execute views (owner == "bytesio") [97, 98, 99]
    (views.map View.identity) order
  return .arr #[toJson events, toJson data]

def outputs (inputs : List Json) : Except String (List Json) := inputs.mapM probe

end MoltPython.Spec.BufferCustody
