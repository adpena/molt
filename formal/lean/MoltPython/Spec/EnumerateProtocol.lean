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

end MoltPython.Spec.EnumerateProtocol
