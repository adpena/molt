import Lean.Data.Json
set_option autoImplicit false

namespace MoltPython.Spec.Batched
open Lean

inductive Token where
  | item | stop | error
  deriving DecidableEq, Repr

inductive State where
  | active (cursor : Nat)
  | retired
  deriving DecidableEq, Repr

inductive Reply where
  | batch (members : List Nat)
  | end
  | sourceError
  | incomplete
  deriving DecidableEq, Repr

structure Plan where
  tokens : Array Token
  width : Nat
  strict : Bool

private def handlingStop (strict : Bool) (members : List Nat) (cursor : Nat) : Reply × State :=
  if members.isEmpty then (.end, .retired)
  else if strict then (.incomplete, .retired)
  else (.batch members.reverse, .active cursor)

private def collect (p : Plan) : Nat → Nat → List Nat → List (Int × Token) × Reply × State
  | 0, cursor, members => ([], .batch members.reverse, .active cursor)
  | n + 1, cursor, members =>
    let seen := cursor < p.tokens.size
    let token := (p.tokens[cursor]?).getD .stop
    let index : Int := if seen then cursor else -1
    let next := if seen then cursor + 1 else cursor
    match token with
    | .stop =>
      let (res, state) := handlingStop p.strict members next
      ([(index, .stop)], res, state)
    | .error => ([(index, .error)], .sourceError, .retired)
    | .item =>
      let (rest, res, state) := collect p n next (cursor :: members)
      ((index, .item) :: rest, res, state)

private def step (p : Plan) : State → List (Int × Token) × Reply × State
  | .retired => ([], .end, .retired)
  | .active cursor => collect p p.width cursor []

theorem retired_does_not_poll (p : Plan) : step p .retired = ([], .end, .retired) := rfl

theorem loose_short_stays_active (head : Nat) (tail : List Nat) (cursor : Nat) :
    handlingStop false (head :: tail) cursor = (.batch (head :: tail).reverse, .active cursor) := rfl

theorem strict_short_retires (head : Nat) (tail : List Nat) (cursor : Nat) :
    handlingStop true (head :: tail) cursor = (.incomplete, .retired) := rfl

theorem empty_stop_retires (strict : Bool) (cursor : Nat) :
    handlingStop strict [] cursor = (.end, .retired) := rfl

theorem source_error_retires (p : Plan) (n cursor : Nat) (members : List Nat)
    (h : p.tokens[cursor]? = some .error) :
    (collect p (n + 1) cursor members).2 = (.sourceError, .retired) := by
  simp [collect, h]

private def tokenName : Token → String
  | .item => "item"
  | .stop => "stop"
  | .error => "error"

private def reply : Reply → Json
  | .batch xs => .arr #[toJson "batch", toJson xs]
  | .end => .arr #[toJson "stop", .arr #[], toJson false]
  | .sourceError => .arr #[toJson "error", toJson ["upstream"], toJson true]
  | .incomplete => .arr #[toJson "error", toJson ["batched(): incomplete batch"], toJson false]

private def execute (p : Plan) : Nat → State → List Json
  | 0, _ => []
  | n + 1, s =>
    let (polls, result, state) := step p s
    let trace := polls.map fun (i, t) => Json.arr #[toJson "pull", toJson i, toJson (tokenName t)]
    [Json.arr #[toJson "request"]] ++ trace ++ [reply result] ++ execute p n state

private def parseToken (j : Json) : Except String Token := do
  match ← j.getStr? with
  | "item" => return .item
  | "stop" => return .stop
  | "error" => return .error
  | _ => throw "unknown batched source token"

private def row (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size = 3 do throw "expected source, width and strict flag"
  let tokens ← a[0]!.getArr?
  let n ← a[1]!.getNat?
  unless tokens.size = 4 && 0 < n && n ≤ 4 do throw "outside bounded batch schedule"
  let strict : Bool ← fromJson? a[2]!
  let tokens ← tokens.mapM parseToken
  return toJson (execute ⟨tokens, n, strict⟩ 6 (.active 0))

def requestOutputs (rows : List Json) : Except String (List Json) := rows.mapM row

inductive Width where
  | valid | nonpositive | overflow | failure
  deriving DecidableEq, Repr

inductive StrictInput where
  | omitted | truthy | falsey | failure
  deriving DecidableEq, Repr

private def enterBody (width : Width) (sourceOk : Bool) (trace : List String) :
    String × List String :=
  if width = .nonpositive then ("ValueError", trace)
  else (if sourceOk then "OK" else "UnicodeError", trace ++ ["iter"])

def construction (modern : Bool) (width : Width) (strict : StrictInput) (sourceOk : Bool) :
    String × List String :=
  if !modern && strict != .omitted then ("TypeError", [])
  else if width = .failure then ("ArithmeticError", ["index"])
  else if width = .overflow then ("OverflowError", ["index"])
  else match strict with
    | .omitted => enterBody width sourceOk ["index"]
    | .failure => ("LookupError", ["index", "truth"])
    | _ => enterBody width sourceOk ["index", "truth"]

theorem legacy_keyword_rejected_before_conversion (w : Width) (s : StrictInput) (ok : Bool)
    (h : s ≠ .omitted) : construction false w s ok = ("TypeError", []) := by
  simp [construction, h]

theorem index_failure_precedes_strict (s : StrictInput) (ok : Bool) :
    construction true .failure s ok = ("ArithmeticError", ["index"]) := by
  simp [construction]

theorem strict_failure_precedes_width_validation (ok : Bool) :
    construction true .nonpositive .failure ok = ("LookupError", ["index", "truth"]) := rfl

theorem strict_truth_precedes_iterator_acquisition (ok : Bool) :
    construction true .valid .truthy ok =
      (if ok then "OK" else "UnicodeError", ["index", "truth", "iter"]) := rfl

private def widthTag (j : Json) : Except String Width := do
  match ← j.getStr? with
  | "valid" => return .valid
  | "zero" | "negative" => return .nonpositive
  | "overflow" => return .overflow
  | "failure" => return .failure
  | _ => throw "unknown batched constructor width"

private def strictTag (j : Json) : Except String StrictInput := do
  match ← j.getStr? with
  | "omitted" => return .omitted
  | "true" => return .truthy
  | "false" => return .falsey
  | "failure" => return .failure
  | _ => throw "unknown batched constructor strict option"

private def constructorRow (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size = 4 do throw "expected target mode, width, strict input and iterator outcome"
  let modern : Bool ← fromJson? a[0]!
  let width ← widthTag a[1]!
  let strict ← strictTag a[2]!
  let sourceOk : Bool ← fromJson? a[3]!
  let (result, events) := construction modern width strict sourceOk
  return Json.arr #[toJson result, toJson events]

def constructionOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM constructorRow

end MoltPython.Spec.Batched
