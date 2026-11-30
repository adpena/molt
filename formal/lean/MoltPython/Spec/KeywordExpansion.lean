import Lean.Data.Json

/-! Observable mapping-protocol effects at an unpacking site. This models
one key (which may collide in the destination), not generic key equality,
iteration implementation, or call binding. -/
set_option autoImplicit false

namespace MoltPython.Spec

inductive MappingSite where
  | display
  | call
  deriving DecidableEq, Lean.FromJson

inductive KeysRecheck where
  | present
  | absent
  | raises
  deriving Lean.FromJson

inductive InitialMapping where
  | missingKeys
  | value (recheck : KeysRecheck) (fails : Bool)
  deriving Lean.FromJson

inductive UnpackOutcome where
  | installed
  | duplicate
  | notMapping
  | originalAttributeError
  | recheckWithOriginalContext
  deriving DecidableEq

structure UnpackTrace where
  invokeKeys : Bool := false
  lookupValue : Bool := false
  repeatLookup : Bool := false
  result : UnpackOutcome

def traceKeywordExpansion (modern : Bool) (site : MappingSite) (overlap : Bool) :
    InitialMapping → UnpackTrace
  | .missingKeys => { repeatLookup := modern, result := .notMapping }
  | .value recheck fails =>
    if site = .call ∧ overlap then
      { invokeKeys := true, result := .duplicate }
    else if !fails then
      { invokeKeys := true, lookupValue := true, result := .installed }
    else
      { invokeKeys := true, lookupValue := true, repeatLookup := modern,
        result := if modern then
          match recheck with
          | .present => .originalAttributeError
          | .absent => .notMapping
          | .raises => .recheckWithOriginalContext
        else .notMapping }

theorem duplicate_call_skips_value_and_recheck (modern : Bool) (recheck : KeysRecheck)
    (fails : Bool) :
    traceKeywordExpansion modern .call true (.value recheck fails) =
      { invokeKeys := true, result := .duplicate } := by
  simp [traceKeywordExpansion]

theorem display_duplicate_still_reads_value (modern : Bool) (recheck : KeysRecheck) :
    traceKeywordExpansion modern .display true (.value recheck false) =
      { invokeKeys := true, lookupValue := true, result := .installed } := by
  simp [traceKeywordExpansion]

open Lean

def keywordExpansionOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun row => do
    let minor ← row.getObjValAs? Nat "minor"
    if !([12, 13, 14, 15] : List Nat).contains minor then throw "unsupported Python minor"
    let site ← row.getObjValAs? MappingSite "site"
    let overlap ← row.getObjValAs? Bool "overlap"
    let initial ← row.getObjValAs? InitialMapping "initial"
    let trace := traceKeywordExpansion (minor == 15) site overlap initial
    let keyEvent := match initial with
      | .missingKeys => "missing:keys"
      | .value _ _ => "read:keys"
    let events := [keyEvent] ++ (if trace.invokeKeys then ["call:keys"] else []) ++
      (if trace.lookupValue then ["item:x"] else []) ++
      (if trace.repeatLookup then [keyEvent] else []) ++
      (if trace.result == .installed && site == .call then ["target"] else [])
    let outcome : Json := match trace.result with
      | .installed => Json.arr #[Json.arr #[toJson "x", toJson (2 : Nat)]]
      | .duplicate | .notMapping => Json.arr #[toJson "TypeError", toJson false, toJson false, toJson false]
      | .originalAttributeError => Json.arr #[toJson "AttributeError", toJson true, toJson false, toJson false]
      | .recheckWithOriginalContext => Json.arr #[toJson "RuntimeError", toJson false, toJson true, toJson true]
    return Json.mkObj [("events", toJson events), ("outcome", outcome)]

end MoltPython.Spec
