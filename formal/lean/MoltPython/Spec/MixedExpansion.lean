import MoltPython.Spec.PositionalExpansion
import MoltPython.Spec.KeywordExpansion

/-! Compose the existing star and keyword phases without repeating their
callback rules. The scope is one generic star, optionally prefixed by one
plain argument, and one keyword mapping. -/
set_option autoImplicit false

namespace MoltPython.Spec

inductive MixedPhase where
  | positional
  | keyword

def mixedExpansionOrder (prefixed : Bool) : List MixedPhase :=
  if prefixed then [.positional, .keyword] else [.keyword, .positional]

def runExpansionPhases {Event Error : Type}
    (run : MixedPhase → List Event × Except Error Unit) :
    List MixedPhase → List Event × Except Error Unit
  | [] => ([], .ok ())
  | phase :: rest =>
    let (events, result) := run phase
    match result with
    | .error err => (events, .error err)
    | .ok () =>
        let (more, outcome) := runExpansionPhases run rest
        (events ++ more, outcome)

theorem first_failure_stops_expansion {Event Error : Type}
    (run : MixedPhase → List Event × Except Error Unit)
    (phase : MixedPhase) (rest : List MixedPhase) (events : List Event) (err : Error)
    (first : run phase = (events, .error err)) :
    runExpansionPhases run (phase :: rest) = (events, .error err) := by
  simp [runExpansionPhases, first]

open Lean

def mixedExpansionOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM fun row => do
    let minor ← row.getObjValAs? Nat "minor"
    if !([12, 13, 14, 15] : List Nat).contains minor then throw "unsupported Python minor"
    let prefixed ← row.getObjValAs? Bool "prefixed"
    let posFails ← row.getObjValAs? Bool "pos_fails"
    let kwFails ← row.getObjValAs? Bool "kw_fails"
    let star : StarScript := ⟨posFails, .missing, .missing, [11], false⟩
    let (starEvents, starResult) := expandPositionals (minor >= 14 && !prefixed) star
    let kw := traceKeywordExpansion (minor == 15) .call false (.value .present kwFails)
    let run : MixedPhase → List String × Except (String × Bool × Bool) Unit
      | .positional =>
        let names := starEvents.filterMap fun event =>
          if event == .target then none else some ("star." ++ starEventName event)
        (names, match starResult with
          | .ok _ => .ok ()
          | .error _ => .error ("RuntimeError", true, false))
      | .keyword =>
        let names := ["keyword.expression", "keyword.keys"] ++
          (if kw.invokeKeys then ["keyword.enumerate"] else []) ++
          (if kw.lookupValue then ["keyword.item"] else []) ++
          (if kw.repeatLookup then ["keyword.keys"] else [])
        (names, match kw.result with
          | .installed => .ok ()
          | .originalAttributeError => .error ("AttributeError", false, true)
          | _ => .error ("TypeError", false, false))
    let (events, result) := runExpansionPhases run (mixedExpansionOrder prefixed)
    let (tail, output) := match result with
      | .ok () =>
        let args : List Int := if prefixed then [99, 11] else [11]
        (["target"], Json.mkObj [
          ("return", Json.arr #[toJson args, Json.arr #[Json.arr #[toJson "x", toJson (22 : Nat)]]])])
      | .error (kind, sameStar, sameKw) =>
        ([], Json.mkObj [("raise", toJson kind), ("star", toJson sameStar), ("keyword", toJson sameKw)])
    return Json.mkObj [("events", toJson (["star.expression"] ++ events ++ tail)), ("outcome", output)]

end MoltPython.Spec
