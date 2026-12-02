import Lean.Data.Json

namespace MoltPython.Spec.HashDispatch

open Lean

inductive HashWidth where
  | word32 | word64
  deriving DecidableEq

def HashWidth.bits : HashWidth → Nat
  | .word32 => 32
  | .word64 => 64

def HashWidth.modulus : HashWidth → Nat
  | .word32 => 2^31 - 1
  | .word64 => 2^61 - 1

def remap (h : Int) : Int :=
  if h = -1 then -2 else h

def integerHash (width : HashWidth) (n : Int) : Int :=
  let remainder := Int.ofNat (n.natAbs % width.modulus)
  remap (if n < 0 then -remainder else remainder)

/-- A user hook's result is already a hash if it fits the signed hash word. -/
def userHash (width : HashWidth) (n : Int) : Int :=
  let half : Int := 2^(width.bits - 1)
  if -half ≤ n && n < half then remap n else integerHash width n

theorem remap_reserves_error (h : Int) : remap h ≠ -1 := by
  by_cases e : h = -1
  · simp [remap, e]
  · simp [remap, e]

theorem user_minus_one_is_minus_two (width : HashWidth) :
    userHash width (-1) = -2 := by
  cases width <;> decide

theorem user_result_and_plain_integer_can_differ :
    userHash .word64 (2^61 - 1) ≠ integerHash .word64 (2^61 - 1) := by decide

inductive Receiver where
  | plainInt | method | descriptor | bindingError | disabled | eqOnly
  deriving DecidableEq

inductive Payload where
  | intValue (n : Int)
  | badIndexable
  | raises

def lookup (minor : Nat) (receiver : Receiver) (width : HashWidth) (n : Int)
    (payload : Payload) : List String × String :=
  let doHash := fun events =>
    (events ++ ["hash"], match payload with
      | .intValue raw => toString (userHash width raw)
      | .badIndexable => "TypeError"
      | .raises => "HookError")
  match receiver with
  | .plainInt => ([], toString (integerHash width n))
  | .method => doHash []
  | .descriptor => doHash ["bind"]
  | .bindingError => (["bind"], if minor < 14 then "TypeError" else "BindError")
  | .disabled | .eqOnly => ([], "TypeError")

theorem invalid_result_is_not_indexed (m : Nat) (w : HashWidth) (n : Int) :
    lookup m .descriptor w n .badIndexable = (["bind", "hash"], "TypeError") := rfl

theorem descriptor_failure_changes_at_python_314 (w : HashWidth) (n : Int) (p : Payload) :
    (lookup 13 .bindingError w n p).2 = "TypeError" ∧
    (lookup 14 .bindingError w n p).2 = "BindError" := by
  exact ⟨rfl, rfl⟩

private def observe (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let width : HashWidth ← match (← row.getObjValAs? Nat "width") with
    | 32 => pure .word32
    | 64 => pure .word64
    | _ => throw "unsupported hash width"
  let receiver : Receiver ← match (← row.getObjValAs? String "receiver") with
    | "int" => pure .plainInt
    | "method" => pure .method
    | "descriptor" => pure .descriptor
    | "bind-failure" => pure .bindingError
    | "disabled" => pure .disabled
    | "eq-only" => pure .eqOnly
    | _ => throw "unsupported hash receiver"
  let n ← row.getObjValAs? Int "value"
  let payload : Payload ← match (← row.getObjValAs? String "result") with
    | "int" | "subclass" => pure (.intValue n)
    | "bool" => pure (.intValue (if n = 0 then 0 else 1))
    | "indexable" => pure .badIndexable
    | "raises" => pure .raises
    | _ => throw "unsupported hash result"
  let _ ← row.getObjValAs? Bool "shadow"
  let (log, outcome) := lookup minor receiver width n payload
  return Json.mkObj [("trace", toJson log), ("outcome", toJson outcome)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.HashDispatch
