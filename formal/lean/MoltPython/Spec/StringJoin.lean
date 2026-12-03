import Lean.Data.Json

namespace MoltPython.Spec.StringJoin

open Lean

inductive Piece where
  | ascii | unicode | subtype | foreign
  deriving DecidableEq

private def label : Piece → String
  | .ascii => "ascii"
  | .unicode => "unicode"
  | .subtype => "subtype"
  | .foreign => "foreign"

private def text : Piece → Option String
  | .ascii => some "alpha"
  | .unicode => some "β😀"
  | .subtype => some "sub"
  | .foreign => none

private def scan (start : Nat) : List Piece → Except Nat (List String)
  | [] => .ok []
  | p :: ps =>
    match text p with
    | none => .error start
    | some s => (scan (start + 1) ps).map (s :: ·)

inductive Outcome where
  | interrupted
  | badItem (atIndex : Nat)
  | joined (value : String) (originalExactSingleton : Bool)
  deriving DecidableEq

/-- Run only after the shared iterable materializer has supplied its outcome.
The join cannot validate or coercively stringify a prefix that never committed. -/
def finish (sep : String) (materialized : Except Unit (List Piece)) : Outcome :=
  match materialized with
  | .error _ => .interrupted
  | .ok items =>
    match scan 0 items with
    | .error i => .badItem i
    | .ok strings => .joined (String.intercalate sep strings)
        (decide (items = [.ascii] ∨ items = [.unicode]))

theorem iterator_error_owns_result (sep : String) :
    finish sep (.error ()) = .interrupted := rfl

theorem first_foreign_indexes_after_valid_prefix (sep : String) (p : Piece)
    (admitted : p ≠ .foreign) (suffix : List Piece) :
    finish sep (.ok (p :: .foreign :: suffix)) = .badItem 1 := by
  cases p <;> simp_all [finish, scan, text, Except.map]

theorem subtype_singleton_is_not_reused (sep : String) :
    finish sep (.ok [.subtype]) = .joined "sub" false := rfl

private def parsePiece (name : String) : Except String Piece :=
  match name with
  | "ascii" => .ok .ascii
  | "unicode" => .ok .unicode
  | "subtype" => .ok .subtype
  | "foreign" => .ok .foreign
  | _ => .error "unsupported piece"

private def observe (input : Json) : Except String Json := do
  let minor ← input.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let items ← (← input.getObjValAs? (List String) "items").mapM parsePiece
  let interrupted ← input.getObjValAs? Bool "interrupt"
  let sep ← input.getObjValAs? String "separator"
  let trace := items.map (fun p => "yield:" ++ label p) ++
    [if interrupted then "abort" else "exhaust"]
  let result := match finish sep (if interrupted then .error () else .ok items) with
    | .interrupted => Json.arr #[toJson "interrupt", toJson true]
    | .badItem i => Json.arr #[toJson "TypeError",
        toJson s!"sequence item {i}: expected str instance, int found"]
    | .joined s reuse => Json.arr #[toJson "return", toJson s, toJson true, toJson reuse]
  return Json.arr #[toJson trace, result]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

end MoltPython.Spec.StringJoin
