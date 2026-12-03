import Lean.Data.Json

namespace MoltPython.Spec.EnumerateProtocol

open Lean

inductive Start where
  | omitted | exact (value : Int) | indexed (value : Int) | nonInt | fail
  deriving DecidableEq

inductive Source where
  | iterator | nonIterator | fail
  deriving DecidableEq

inductive Pull where
  | item (value : Int) | stop (payload : Int) | fail
  deriving DecidableEq

inductive Result where
  | pair (index value : Int) | stop (payload : Int) | fail
  deriving DecidableEq

private def admitSource (index : Int) (source : Source) (trace : List String) :
    List String × Except String Int :=
  let events := trace ++ ["iter"]
  match source with
  | .iterator => (events, .ok index)
  | .nonIterator => (events, .error "TypeError")
  | .fail => (events, .error "LookupError")

/-- Convert a provided counter before invoking the source's iteration protocol. -/
def construct (start : Start) (source : Source) : List String × Except String Int :=
  match start with
  | .omitted => admitSource 0 source []
  | .exact n => admitSource n source []
  | .indexed n => admitSource n source ["index"]
  | .nonInt => (["index"], .error "TypeError")
  | .fail => (["index"], .error "ValueError")

/-- Only successful source advancement consumes a counter. A source's stop or
    exception does not itself retire the enumerate wrapper. -/
def advance (index : Int) (pull : Pull) : Int × Result :=
  match pull with
  | .item x => (index + 1, .pair index x)
  | .stop x => (index, .stop x)
  | .fail => (index, .fail)

theorem bad_index_does_not_iterate (source : Source) :
    construct .nonInt source = (["index"], .error "TypeError") := rfl

theorem stop_preserves_counter (index payload : Int) :
    advance index (.stop payload) = (index, .stop payload) := rfl

theorem error_preserves_counter (index : Int) :
    advance index .fail = (index, .fail) := rfl

private def encode : Result → Json
  | .pair i v => Json.mkObj [("item", toJson ([i,v] : List Int))]
  | .stop v => Json.mkObj [("stop", toJson v)]
  | .fail => Json.mkObj [("raise", toJson "RuntimeError")]

private def parsePull (j : Json) : Except String Pull := do
  match ← j.getObjValAs? String "kind" with
  | "item" => return .item (← j.getObjValAs? Int "payload")
  | "stop" => return .stop (← j.getObjValAs? Int "payload")
  | "fail" => return .fail
  | _ => throw "unknown source result"

private def observe (row : Json) : Except String Json := do
  let start : Start ← match ← row.getObjValAs? String "start" with
    | "omitted" => pure .omitted
    | "exact" => pure (.exact (← row.getObjValAs? Int "index"))
    | "indexed" => pure (.indexed (← row.getObjValAs? Int "index"))
    | "non-int" => pure .nonInt
    | "fail" => pure .fail
    | _ => throw "unknown start shape"
  let source : Source ← match ← row.getObjValAs? String "source" with
    | "iterator" => pure .iterator
    | "non-iterator" => pure .nonIterator
    | "fail" => pure .fail
    | _ => throw "unknown source shape"
  let pulls ← (← row.getObjValAs? (List Json) "pulls").mapM parsePull
  let (trace, result) := construct start source
  match result with
  | .error e => return Json.mkObj [("trace", toJson trace), ("construct", toJson e)]
  | .ok i =>
    let (_, rev) := pulls.foldl (fun (n, out) pull =>
      let (n', result) := advance n pull
      (n', encode result :: out)) (i, [])
    return Json.mkObj [("trace", toJson (trace ++ pulls.map (fun _ => "next"))),
      ("construct", toJson "enumerate"), ("steps", toJson rev.reverse)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observe

/-- The recipe captures the next index and the existing source identity.
    A replay shares source progress, not the wrapper's counter. -/
private def resumePair (indexes : Int × Int) (original : Bool) (pull : Pull) :
    (Int × Int) × Result :=
  if original then
    let (next, output) := advance indexes.1 pull
    ((next, indexes.2), output)
  else
    let (next, output) := advance indexes.2 pull
    ((indexes.1, next), output)

private theorem replay_preserves_original_index (indexes : Int × Int) (pull : Pull) :
    (resumePair indexes false pull).1.1 = indexes.1 := rfl

private theorem original_preserves_replay_index (indexes : Int × Int) (pull : Pull) :
    (resumePair indexes true pull).1.2 = indexes.2 := rfl

private def observeReduction (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let index ← row.getObjValAs? Int "index"
  let subclass ← row.getObjValAs? Bool "subclass"
  if ![12, 13, 14, 15].contains minor then
    throw "unsupported enumerate reduction observation"
  let warmup ← (← row.getObjValAs? (List Json) "warmup").mapM parsePull
  let pulls ← (← row.getObjValAs? (List Json) "schedule").mapM fun event => do
    let original ← event.getObjValAs? Bool "original"
    return (original, ← parsePull event)
  let (atReplay, warmupOutput) := warmup.foldl (fun (n, out) pull =>
    let (next, result) := advance n pull
    (next, encode result :: out)) (index, [])
  let (final, outputs) := pulls.foldl (fun (counters, out) (original, pull) =>
    let (next, result) := resumePair counters original pull
    (next, encode result :: out)) ((atReplay, atReplay), [])
  let shape := Json.arr #[
    toJson (if subclass then "subclass" else "enumerate"),
    toJson (2 : Nat), toJson (2 : Nat), toJson true, toJson false]
  return Json.mkObj [
    ("shape", shape), ("before", toJson index), ("atReplay", toJson atReplay),
    ("warmup", toJson warmupOutput.reverse), ("steps", toJson outputs.reverse),
    ("after", toJson [final.1, final.2]),
    ("trace", toJson (["iter"] ++ warmup.map (fun _ => "next") ++
      ["iter"] ++ pulls.map (fun _ => "next"))),
    ("signature", if minor == 12 then Json.null else toJson "($self, /)")]

def reductionOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM observeReduction

end MoltPython.Spec.EnumerateProtocol
