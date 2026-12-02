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
  let front := (List.range (min n.toNat 3)).map fun (i : Nat) => start + Int.ofNat i * step
  let size := if n > maxLen then toJson ["overflow"] else Json.arr #[toJson "len", toJson n]
  return .arr #[toJson trace, .arr #[toJson "return", toJson [start, stop, step],
    toJson front, size, toJson true]]

def outputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM observe

end MoltPython.Spec.RangeProtocol
