import Lean.Data.Json
import MoltPython.Spec.CallBinding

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


namespace ClassKeywords

open Lean

private abbrev Keywords := List (String × Int)
private abbrev HookTrace := List Json

private def sig (name : Option String) : Signature Int :=
  ⟨[⟨"cls", none⟩], [], name.toList.map (fun text => ⟨text, none⟩), false, name.isSome⟩

/-- Call the terminal object hook with no accepted class keywords. -/
def root (keywords : Keywords) : Except BindError (BoundCall Int) :=
  bindCall (sig none) [0] keywords

theorem root_rejects_residual (name : String) (value : Int) (tail : Keywords) :
    root ((name, value) :: tail) = .error .rejected := by
  simp [root, sig, bindCall, extraKeywords]
  rfl

private def walk (hooks : List String) (keywords : Keywords) (mode : String) :
    HookTrace × Except String Unit :=
  match hooks with
  | [] => ([], (root keywords).mapError (fun _ => "TypeError") |>.map (fun _ => ()))
  | hook :: later =>
    match bindCall (sig (some hook)) [0] keywords with
    | .error _ => ([], .error "TypeError")
    | .ok bound =>
      let record := Json.arr #[toJson hook, toJson bound.slots[1]!,
        toJson (bound.kwargs.map Prod.fst)]
      if mode == hook ++ "-fails" then ([record], .error "LookupError")
      else if hook == "right" && mode == "swallow" then ([record], .ok ())
      else
        let (rest, result) := walk later bound.kwargs mode
        (record :: rest, result)

def probe (input : Json) : Except String Json := do
  let order ← input.getObjValAs? String "order"
  let hooks ← match order with
    | "left-first" => pure ["left", "right"]
    | "right-first" => pure ["right", "left"]
    | _ => throw "unknown cooperative class hook order"
  let mode ← input.getObjValAs? String "mode"
  let kw : Keywords ← match mode with
    | "ok" | "left-fails" | "right-fails" => pure [("right", 2), ("left", 1)]
    | "missing-left" => pure [("right", 2)]
    | "missing-right" => pure [("left", 1)]
    | "extra" | "swallow" =>
        pure [("right", 2), ("left", 1), ("spare", 3), ("final", 4)]
    | _ => throw "unknown cooperative class hook mode"
  let (events, result) := walk hooks kw mode
  let finish : HookTrace := match result with
    | .ok () => [.arr #[toJson "decorator", toJson true],
                 .arr #[toJson "bound", toJson true, toJson true]]
    | .error kind => [.arr #[toJson "failure", toJson kind,
                            toJson (kind == "LookupError"), toJson true]]
  return toJson (toJson ["set-name", "attr"] :: events ++ finish)

end ClassKeywords

def classKeywordOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM ClassKeywords.probe

end MoltPython.Spec
