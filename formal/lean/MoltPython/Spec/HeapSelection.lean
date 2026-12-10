import Lean.Data.Json

namespace HeapSelection
open Lean

structure Observation where
  events : List (List Json) := []
  seen : List Nat := []
  fault : Option String := none

def event (op : String) (i : Nat) : List Json := [toJson op, toJson i]

def traverse (limit : Nat) (keyFirst : Bool) (keyFault nextFault : Int)
    (start : Nat) (state : Observation) : Observation :=
  (List.range limit).foldl (fun s offset =>
    let i := start + offset
    if s.fault.isSome then s
    else
      let s := { s with events := s.events ++ [event "next" i] }
      if (i : Int) == nextFault then { s with fault := some "source" }
      else if i >= 4 then s
      else
        let s := { s with seen := s.seen ++ [i] }
        if !keyFirst then s
        else
          let s := { s with events := s.events ++ [event "key" i] }
          if (i : Int) == keyFault then { s with fault := some "key" } else s
  ) state

def replay (op : String) (size : Option Nat) (n keyFault nextFault : Int)
    (unclippedSort : Bool) : Json :=
  let addr : List Json := [toJson "iter"]
  let len : List Json := [toJson "len"]
  let sorted := n != 1 && size.any (fun v => n >= (v : Int))
  let leadIn := if n != 1 && size.isSome then [len] else []
  let init : Observation := { events := leadIn ++ if sorted then [addr, len] else [addr, addr] }
  let picked :=
    if sorted then
      let source := traverse 5 false keyFault nextFault 0 init
      if source.fault.isSome then source else
        source.seen.foldl (fun (s : Observation) (i : Nat) =>
          if s.fault.isSome then s
          else
            let s := { s with events := s.events ++ [event "key" i] }
            if (i : Int) == keyFault then { s with fault := some "key" } else s
        ) source
    else if n == 1 then traverse 5 true keyFault nextFault 0 init
    else
      let first := traverse (min n.toNat 5) true keyFault nextFault 0 init
      if first.fault.isSome || first.seen.isEmpty then first
      else
        let resumed := { first with events := first.events ++ [addr] }
        if n > 4 then traverse 1 true keyFault nextFault 5 resumed
        else traverse (5 - n.toNat) true keyFault nextFault n.toNat resumed
  let (lead, lag) := picked.seen.partition (fun i => if op == "nsmallest" then i % 2 == 0 else i % 2 == 1)
  let ordered := lead ++ lag
  let value := if sorted && unclippedSort then ordered else ordered.take n.toNat
  let result := match picked.fault with
    | some cause => [toJson "error", toJson cause]
    | none => [toJson "value", toJson value]
  toJson [toJson result, toJson picked.events]

def run (unclipped : Bool) (row : Json) : Except String Json := do
  let [op, kind, n, size, keyFault, nextFault] ← row.getArr?.map Array.toList
    | throw "heap selection: expected six fields"
  let op ← op.getStr?
  let kind ← kind.getStr?
  unless op == "nsmallest" || op == "nlargest" do throw "heap selection: invalid operation"
  unless kind == "stream" || kind == "sized" do throw "heap selection: invalid source"
  let size ← size.getNat?
  let n ← n.getInt?
  let keyFault ← keyFault.getInt?
  let nextFault ← nextFault.getInt?
  unless n >= -1 && n <= 5 && keyFault >= -1 && keyFault <= 3 &&
      nextFault >= -1 && nextFault <= 4 && (kind == "sized" || size == 0) do
    throw "heap selection: outside bounded trace model"
  pure (replay op (if kind == "sized" then some size else none) n keyFault nextFault unclipped)

def outputs (unclipped : Bool) (inputs : List Json) : Except String (List Json) :=
  inputs.mapM (run unclipped)

end HeapSelection
