import Lean.Data.Json
import MoltPython.Discovery.Receipt

open Lean
open MoltPython.Discovery

private def parseGraph (j : Json) : Except String (List Nat × Graph) := do
  let version ← j.getObjValAs? Nat "version"
  if version != 1 then throw "unsupported graph format version"
  let roots ← j.getObjValAs? (List Nat) "roots"
  let edges ← j.getObjValAs? Graph "edges"
  return (roots, edges)

private def parseRows (j : Json) : Except String (List ReceiptRow) := do
  let version ← j.getObjValAs? Nat "version"
  if version != 1 then throw "unsupported receipt format version"
  let rows ← j.getObjValAs? (List Json) "rows"
  rows.mapM fun row => do
    let node ← row.getObjValAs? Nat "node"
    let parentJson ← row.getObjVal? "parent"
    let parent ← fromJson? (α := Option Nat) parentJson
    return ⟨node, parent⟩

private def readJson (file : String) : IO Json := do
  let input ← IO.FS.readFile file
  IO.ofExcept (Json.parse input)

def main (args : List String) : IO UInt32 := do
  match args with
  | [graph, receipt] =>
    try
      let (roots, edges) ← IO.ofExcept (parseGraph (← readJson graph))
      let rows ← IO.ofExcept (parseRows (← readJson receipt))
      if checkReceipt roots edges rows then
        IO.println "accepted: receipt equals reachability in the supplied graph"
        return 0
      else
        IO.eprintln "rejected: receipt does not prove reachability and closure"
        return 1
    catch e =>
      IO.eprintln s!"invalid discovery evidence: {e}"
      return 2
  | _ =>
    IO.eprintln "usage: discovery_receipt TRUSTED_GRAPH.json RECEIPT.json"
    return 2
