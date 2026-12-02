import Lean.Data.Json

/-! PEP 487 hook ordering for a namespace with a frozen set-name traversal. -/
set_option autoImplicit false

namespace MoltPython.Spec

private def nameEvents (snapshot : List String) (fail : String) : List Lean.Json × Bool :=
  match snapshot with
  | [] => ([], false)
  | name :: rest =>
    let called := Lean.Json.arr #[Lean.toJson "set-name", Lean.toJson name,
      Lean.toJson name, Lean.toJson true, Lean.toJson true]
    if name == fail then ([called], true)
    else
      let (later, failed) := nameEvents rest fail
      (called :: later, failed)

private theorem failing_name_hook_stops_at_first (name : String) (remaining : List String) :
    (nameEvents (name :: remaining) name).1.length = 1 ∧
      (nameEvents (name :: remaining) name).2 = true := by
  simp [nameEvents]

private def classHookProbe (input : Lean.Json) : Except String Lean.Json := do
  let mutation ← input.getObjValAs? String "mutation"
  let fail ← input.getObjValAs? String "failure"
  let _ ← input.getObjValAs? Bool "overwrite"
  let decorate ← input.getObjValAs? Bool "decorate"
  if !(["none", "add", "replace", "delete"].contains mutation) then
    throw "unknown namespace mutation"
  if !(["none", "first", "second", "init"].contains fail) then
    throw "unknown class hook failure"
  let (names, failedName) := nameEvents ["first", "second"] fail
  let failure (note : Bool) := Lean.Json.arr #[Lean.toJson "raise",
    Lean.toJson true, Lean.toJson note]
  if failedName then return Lean.Json.arr #[Lean.toJson names, failure true]
  let second := mutation != "delete"
  let extra := mutation == "add"
  let init := Lean.Json.arr #[Lean.toJson "init", Lean.toJson true,
    Lean.toJson true, Lean.toJson second, Lean.toJson extra]
  let trace := names ++ [init]
  if fail == "init" then return Lean.Json.arr #[Lean.toJson trace, failure false]
  let done := if decorate then
    trace ++ [Lean.Json.arr #[Lean.toJson "decorator", Lean.toJson true]]
    else trace
  return Lean.Json.arr #[Lean.toJson done, Lean.Json.arr #[Lean.toJson "return",
    Lean.toJson true, Lean.toJson second, Lean.toJson extra]]

def classHookOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM classHookProbe

end MoltPython.Spec
