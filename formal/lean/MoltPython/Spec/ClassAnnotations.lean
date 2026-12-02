import Lean.Data.Json

/-! Class annotation evaluation and cache identity, not annotation value types. -/
set_option autoImplicit false

namespace MoltPython.Spec

private structure AnnState where
  memo : Option String
  observed : Bool := false

private def event (phase channel : String) (payload : List String)
    (reused : Bool) (lazy : Bool) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson phase, Lean.toJson channel, Lean.toJson payload,
    Lean.toJson reused, Lean.toJson (!lazy)]

private def raw (value : Option String) : List String :=
  value.elim ["raise", "NameError"] (fun v => ["return", v])

private def read (state : AnnState) (phase channel : String)
    (lazy : Bool) (current : Option String) : Lean.Json × AnnState :=
  if channel == "direct" then
    (event phase channel (if lazy then raw current else ["raise", "AttributeError"])
      false lazy, state)
  else
    match state.memo with
    | some remembered =>
      (event phase channel (raw (some remembered)) state.observed lazy, {state with observed := true})
    | none =>
      (event phase channel (raw current) false lazy, ⟨current, current.isSome⟩)

private theorem direct_read_cannot_fill_ordinary_cache (s : AnnState)
    (phase : String) (lazy : Bool) (value : Option String) :
    (read s phase "direct" lazy value).2 = s := rfl

private theorem missing_name_remains_retryable (phase : String) :
    (read ⟨none, false⟩ phase "ordinary" true none).2.memo = none := rfl

private def phaseValue (prepared : Bool) (mutation : String) : Option String :=
  if prepared then
    if mutation == "prepared-change" then some "complex"
    else if mutation == "prepared-delete" then none
    else some "int"
  else
    if mutation == "class-change" then some "str"
    else if mutation == "class-delete" then none
    else some "int"

private def probe (row : Lean.Json) : Except String Lean.Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unmodeled class annotation version"
  let mode ← row.getObjValAs? String "mode"
  if !["keep", "drop", "fresh"].contains mode then throw "unknown class mapping custody"
  let early ← row.getObjValAs? String "early"
  if !["none", "ordinary", "direct"].contains early then throw "unknown annotation observer"
  let mutation ← row.getObjValAs? String "mutation"
  if !["class-change", "prepared-change", "class-delete", "prepared-delete"].contains mutation then
    throw "unknown annotation mutation"
  let lazy := decide (minor >= 14)
  let prepared := mode != "keep"
  let state : AnnState := ⟨(if lazy then none else some "int"), false⟩
  let (before, afterEarly) :=
    if early == "none" then ([], state)
    else let (one, next) := read state "early" early lazy (some "int")
         ([one], next)
  let middle := phaseValue prepared mutation
  let (midOrd, one) := read afterEarly "mid" "ordinary" lazy middle
  let (midDirect, two) := read one "mid" "direct" lazy middle
  let latest := some (if prepared then "bytes" else "float")
  let (lateOrd, three) := read two "late" "ordinary" lazy latest
  let (lateDirect, _) := read three "late" "direct" lazy latest
  let initial := Lean.toJson [lazy, lazy && prepared, false, !lazy]
  return Lean.Json.arr #[initial, Lean.toJson (before ++ [midOrd, midDirect, lateOrd, lateDirect])]

def classAnnotationOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probe

end MoltPython.Spec
