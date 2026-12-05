import Lean.Data.Json

set_option autoImplicit false

namespace MoltPython.Spec.SplitLines
open Lean

inductive Receiver where
  | text
  | bytes
  | bytearray
  deriving DecidableEq, Repr

/-- The binary stringlib and Unicode line predicates intentionally differ. -/
def isBreak (r : Receiver) (x : Nat) : Bool :=
  x == 10 || x == 13 || (r == .text &&
    ([11, 12, 28, 29, 30, 133, 8232, 8233] : List Nat).contains x)

abbrev Line := List Nat × List Nat

/-- Retain content and exact terminator separately. CR LF is one terminator;
    the empty input and the suffix after a final terminator contribute no row. -/
def segments (r : Receiver) : List Nat → List Line
  | [] => []
  | 13 :: 10 :: xs => ([], [13, 10]) :: segments r xs
  | x :: xs =>
    if isBreak r x then ([], [x]) :: segments r xs
    else
      match segments r xs with
      | [] => [([x], [])]
      | (line, term) :: rest => (x :: line, term) :: rest

def unpack (rows : List Line) : List Nat :=
  rows.flatMap (fun row => row.1 ++ row.2)

theorem segments_preserve_units (r : Receiver) (input : List Nat) :
    unpack (segments r input) = input := by
  fun_induction segments r input
  case case1 => rfl
  case case2 xs ih =>
    change 13 :: 10 :: unpack (segments r xs) = 13 :: 10 :: xs
    rw [ih]
  all_goals
    simp_all [unpack, List.flatMap_cons]

def split (r : Receiver) (keep : Bool) (input : List Nat) : List (List Nat) :=
  (segments r input).map (fun row => if keep then row.1 ++ row.2 else row.1)

theorem keepends_recovers_input (r : Receiver) (input : List Nat) :
    (split r true input).flatten = input := by
  simpa [split, unpack, List.flatMap] using segments_preserve_units r input

/-- For exact immutable receivers, one row covering all source units returns
    the receiver itself. Mutable bytearray lines never alias their receiver. -/
def reusesFirst (r : Receiver) (keep : Bool) (input : List Nat) : Bool :=
  match segments r input with
  | [(_, term)] => r != .bytearray && (keep || term.isEmpty)
  | _ => false

theorem bytearray_never_reuses (keep : Bool) (input : List Nat) :
    reusesFirst .bytearray keep input = false := by
  unfold reusesFirst
  split <;> rfl

private def probe (row : Json) : Except String Json := do
  let kind ← row.getObjValAs? String "receiver"
  let receiver ← match kind with
    | "str" => pure Receiver.text
    | "bytes" => pure Receiver.bytes
    | "bytearray" => pure Receiver.bytearray
    | _ => throw "unsupported splitlines receiver"
  let input ← row.getObjValAs? (List Nat) "units"
  let keep ← row.getObjValAs? Bool "keep"
  if input.length > 4096 || input.any (· > if receiver == .text then 0x10FFFF else 255) then
    throw "splitlines wire units are out of domain"
  return .arr #[
    toJson ((split receiver keep input).map fun line => Json.arr #[toJson kind, toJson line]),
    toJson (reusesFirst receiver keep input)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end MoltPython.Spec.SplitLines
