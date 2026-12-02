import Lean.Data.Json

namespace MoltPython.Spec.RangeProtocol

open Lean

/-- Exact mathematical range length; conversion to a host length is a separate observation. -/
def length (start stop step : Int) : Int :=
  if step > 0 && start < stop then 1 + (stop - start - 1) / step
  else if step < 0 && start > stop then 1 + (start - stop - 1) / (-step)
  else 0

theorem length_positive_empty (start stop step : Int) (positive : step > 0)
    (empty : start ≥ stop) : length start stop step = 0 := by
  have hlt : ¬ start < stop := by omega
  have hn : ¬ step < 0 := by omega
  simp [length, hlt, hn]

private def leadingValues (start step n : Int) : List Int :=
  (List.range (min n.toNat 3)).map fun (i : Nat) => start + Int.ofNat i * step

private def observe (row : Json) : Except String Json := do
  let args ← row.getObjValAs? (List Json) "arguments"
  let keyword ← row.getObjValAs? Bool "keyword"
  let maxLen ← row.getObjValAs? Int "maxLen"
  if args.length > 4 || ![2147483647, 9223372036854775807].contains maxLen then
    throw "unsupported range observation"
  let input ← args.mapM fun arg => do
    let mode ← arg.getObjValAs? String "mode"
    let value ← arg.getObjValAs? Int "value"
    if !["int", "bool", "index", "bad-return", "raise", "none"].contains mode ||
        (mode == "bool" && value != 0 && value != 1) then
      throw "unsupported range argument"
    return (mode, value)
  let evaluated := input.zipIdx.map fun (_, i) => Json.arr #[toJson "arg", toJson i]
  let failed (events : List Json) (kind : String) (same : Bool := false) :=
    Json.arr #[toJson events, .arr #[toJson "raise", toJson kind, toJson same, toJson true]]
  if keyword || input.isEmpty || input.length > 3 then
    return failed evaluated "TypeError"
  let mut trace := evaluated
  for ((mode, _), i) in input.zipIdx do
    if ["index", "bad-return", "raise"].contains mode then
      trace := trace ++ [.arr #[toJson "index", toJson i]]
    if mode == "raise" then
      return failed trace "LookupError" true
    if mode == "none" || mode == "bad-return" then
      return failed trace "TypeError"
  let values := input.map Prod.snd
  let (start, stop, step) := match values with
    | [stop] => (0, stop, 1)
    | [start, stop] => (start, stop, 1)
    | [start, stop, step] => (start, stop, step)
    | _ => (0, 0, 0)
  if step == 0 then
    return failed trace "ValueError"
  let n := length start stop step
  let front := leadingValues start step n
  let size := if n > maxLen then toJson ["overflow"] else Json.arr #[toJson "len", toJson n]
  return .arr #[toJson trace, .arr #[toJson "return", toJson [start, stop, step],
    toJson front, size, toJson true]]

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM observe

private def clampBound (n low high x : Int) : Int :=
  max low (min high (if x < 0 then x+n else x))

private theorem clamp_stays_in_window {n low high x : Int} (bounds : low ≤ high) :
    low ≤ clampBound n low high x ∧ clampBound n low high x ≤ high := by
  simp only [clampBound]
  omega

private inductive Field where
  | omitted
  | exact (value : Int)
  | index (value : Int)
  | malformed
  | failure

private def decodeField (j : Json) : Except String Field := do
  let mode ← j.getObjValAs? String "mode"
  let value ← j.getObjValAs? Int "value"
  match mode with
  | "none" => return .omitted
  | "int" => return .exact value
  | "index" => return .index value
  | "bad-return" => return .malformed
  | "raise" => return .failure
  | _ => throw "unsupported slice index field"

private def readField (name : String) (f : Field) : List String × Except String (Option Int) :=
  match f with
  | .omitted => ([], .ok none)
  | .exact n => ([], .ok (some n))
  | .index n => ([name], .ok (some n))
  | .malformed => ([name], .error "TypeError")
  | .failure => ([name], .error "LookupError")

private def indexFailure (events : List String) (kind : String) : Json :=
  Json.arr #[toJson events, .arr #[toJson "raise", toJson kind,
    toJson (kind == "LookupError"), toJson true]]

private def observeSlice (row : Json) : Except String Json := do
  let values ← row.getObjValAs? (List Int) "range"
  let [start, stop, step] := values | throw "expected three range parameters"
  if step == 0 then throw "range step must be nonzero"
  let fields ← row.getObjValAs? (List Json) "fields" >>= List.mapM decodeField
  let [startField, stopField, stepField] := fields | throw "expected three slice fields"
  let (events, decodedStep) := readField "step" stepField
  let stride ← match decodedStep with
    | .ok value => pure value
    | .error kind => return indexFailure events kind
  let stride := stride.getD 1
  if stride == 0 then return indexFailure events "ValueError"
  let n := length start stop step
  let low := if stride < 0 then -1 else 0
  let high := if stride < 0 then n-1 else n
  let (startEvents, decodedStart) := readField "start" startField
  let events := events ++ startEvents
  match decodedStart with
  | .error kind => return indexFailure events kind
  | .ok fromBound =>
    let (stopEvents, decodedStop) := readField "stop" stopField
    let events := events ++ stopEvents
    match decodedStop with
    | .error kind => return indexFailure events kind
    | .ok toBound =>
      let first := fromBound.map (clampBound n low high) |>.getD (if stride < 0 then high else low)
      let last := toBound.map (clampBound n low high) |>.getD (if stride < 0 then low else high)
      let a := start + first*step
      let b := start + last*step
      let c := step*stride
      return .arr #[toJson events, .arr #[toJson "return", toJson [a,b,c],
        toJson (leadingValues a c (length a b c)), toJson true]]

def sliceOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM observeSlice

def normalizeScalarIndex (n index : Int) : Int :=
  if index < 0 then index + n else index

theorem last_index_uses_exact_length (n : Int) :
    normalizeScalarIndex n (-1) = n - 1 := by
  simp [normalizeScalarIndex]
  omega

private def observeScalar (row : Json) : Except String Json := do
  let values ← row.getObjValAs? (List Int) "range"
  let [start, stop, step] := values | throw "expected three range parameters"
  if step == 0 then throw "range step must be nonzero"
  let field ← row.getObjVal? "index" >>= decodeField
  let (events, decoded) := readField "index" field
  let i ← match decoded with
    | .ok (some value) => pure value
    | .ok none => return indexFailure events "TypeError"
    | .error kind => return indexFailure events kind
  let n := length start stop step
  let i := normalizeScalarIndex n i
  if i < 0 || i ≥ n then return indexFailure events "IndexError"
  return .arr #[toJson events, .arr #[toJson "return", toJson (start + i*step), toJson true]]

def scalarOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM observeScalar

end MoltPython.Spec.RangeProtocol
