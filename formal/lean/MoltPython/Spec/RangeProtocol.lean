import Lean.Data.Json
import MoltPython.Spec.IndexConversion
import MoltPython.Spec.SliceGeometry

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
  let input ← args.mapM IndexConversion.decode
  let evaluated := input.zipIdx.map fun (_, i) => Json.arr #[toJson "arg", toJson i]
  let failed (events : List Json) (kind : String) (same : Bool := false) :=
    Json.arr #[toJson events, .arr #[toJson "raise", toJson kind, toJson same, toJson true]]
  if keyword || input.isEmpty || input.length > 3 then
    return failed evaluated "TypeError"
  let (indexed, converted) := IndexConversion.project input 0
  let trace := evaluated ++ indexed.map (fun i => .arr #[toJson "index", toJson i])
  let .ok values := converted |
    match converted with
    | .error .raises => return failed trace "LookupError" true
    | _ => return failed trace "TypeError"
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

/-- Both range slicing and direct indices convert step before endpoints.
    The sink decides when to obtain length and how to use the normalized fields. -/
private def decodeSliceFields (start stop step : Field) :
    List String × Except String SliceGeometry.Slice :=
  let (stepEvents, rawStep) := readField "step" step
  match rawStep with
  | .error kind => (stepEvents, .error kind)
  | .ok decoded =>
    let stride := decoded.getD 1
    if stride == 0 then (stepEvents, .error "ValueError") else
      let (startEvents, rawStart) := readField "start" start
      let seen := stepEvents ++ startEvents
      match rawStart with
      | .error kind => (seen, .error kind)
      | .ok first =>
        let (stopEvents, rawStop) := readField "stop" stop
        (seen ++ stopEvents, rawStop.map fun last => ⟨first, last, stride⟩)

private theorem zero_step_never_observes_bounds (start stop : Field) :
    decodeSliceFields start stop (.index 0) = (["step"], .error "ValueError") := rfl

private def observeSlice (row : Json) : Except String Json := do
  let values ← row.getObjValAs? (List Int) "range"
  let [start, stop, step] := values | throw "expected three range parameters"
  if step == 0 then throw "range step must be nonzero"
  let fields ← row.getObjValAs? (List Json) "fields" >>= List.mapM decodeField
  let [startField, stopField, stepField] := fields | throw "expected three slice fields"
  let (events, decoded) := decodeSliceFields startField stopField stepField
  match decoded with
  | .error kind => return indexFailure events kind
  | .ok bounds =>
    let normalized := SliceGeometry.normalize (length start stop step).toNat bounds
    let a := start + normalized.start*step
    let b := start + normalized.stop*step
    let c := step*normalized.step
    return .arr #[toJson events, .arr #[toJson "return", toJson [a,b,c],
      toJson (leadingValues a c (length a b c)), toJson true]]

def sliceOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM observeSlice

private def observeIndices (row : Json) : Except String Json := do
  let lengthField ← row.getObjVal? "length" >>= decodeField
  let fields ← row.getObjValAs? (List Json) "fields" >>= List.mapM decodeField
  let [startField, stopField, stepField] := fields | throw "expected three slice fields"
  let (lengthEvents, lengthResult) := readField "length" lengthField
  let n ← match lengthResult with
    | .ok (some value) => pure value
    | .ok none => return indexFailure lengthEvents "TypeError"
    | .error kind => return indexFailure lengthEvents kind
  if n < 0 then return indexFailure lengthEvents "ValueError"
  let (fieldEvents, decoded) := decodeSliceFields startField stopField stepField
  let events := lengthEvents ++ fieldEvents
  match decoded with
  | .error kind => return indexFailure events kind
  | .ok bounds =>
    let normalized := SliceGeometry.normalize n.toNat bounds
    return .arr #[toJson events, .arr #[toJson "return",
      toJson [normalized.start, normalized.stop, normalized.step], toJson true]]

def indicesOutputs (inputs : List Json) : Except String (List Json) :=
  inputs.mapM observeIndices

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

namespace HashGeometry
abbrev Lanes := Nat × Option Int × Option Int

def lanes (length : Nat) (first stride : Int) : Lanes :=
  match length with
  | 0 => (0, none, none)
  | 1 => (1, some first, none)
  | n+2 => (n+2, some first, some stride)

@[simp] theorem lane_count (n : Nat) (a s : Int) : (lanes n a s).1 = n := by
  cases n with
  | zero => rfl
  | succ n => cases n <;> rfl

theorem lanes_eq_iff (n m : Nat) (a b s t : Int) :
    lanes n a s = lanes m b t ↔
      n = m ∧ (n = 0 ∨ a = b ∧ (n = 1 ∨ s = t)) := by
  constructor
  · intro h
    have lens : n = m := by simpa only [lane_count] using congrArg Prod.fst h
    subst m
    refine ⟨rfl, ?_⟩
    cases n with
    | zero => simp
    | succ n => cases n <;> simp_all [lanes]
  · rintro ⟨rfl, h⟩
    cases n with
    | zero => rfl
    | succ n => cases n <;> simp_all [lanes]

def observes (n : Nat) (first stride : Int) : List Int :=
  (List.range n).map (fun i => first + Int.ofNat i * stride)

theorem equal_lanes_all_observations (n m : Nat) (a b s t : Int)
    (h : lanes n a s = lanes m b t) :
    observes n a s = observes m b t := by
  have shape := (lanes_eq_iff n m a b s t).mp h
  clear h
  rcases shape with ⟨rfl, eq⟩
  rcases eq with h0 | ⟨rfl, h⟩
  · subst n; rfl
  · rcases h with h1 | rfl
    · subst n; simp [observes]
    · rfl

theorem observes_eq_lanes (n m : Nat) (a b s t : Int)
    (h : observes n a s = observes m b t) :
    lanes n a s = lanes m b t := by
  have nn : n = m := by
    simpa [observes, List.length_map, List.length_range] using congrArg List.length h
  subst m
  apply (lanes_eq_iff n n a b s t).mpr
  refine ⟨rfl, ?_⟩
  by_cases zero : n = 0
  · exact Or.inl zero
  have p0 : 0 < n := by omega
  have ab : a = b := by
    have w := congrArg (fun xs : List Int => xs[0]?) h
    simpa [observes, List.getElem?_map, List.getElem?_range p0] using w
  refine Or.inr ⟨ab, ?_⟩
  by_cases one : n = 1
  · exact Or.inl one
  have p1 : 1 < n := by omega
  have w := congrArg (fun xs : List Int => xs[1]?) h
  have next : a + s = b + t := by
    simpa [observes, List.getElem?_map, List.getElem?_range p1] using w
  exact Or.inr (by omega)

theorem observes_iff_lanes (n m : Nat) (a b s t : Int) :
    observes n a s = observes m b t ↔ lanes n a s = lanes m b t :=
  ⟨observes_eq_lanes n m a b s t, equal_lanes_all_observations n m a b s t⟩

theorem equal_lanes_equal_hash {α : Type} (mix : Lanes → α) (n m : Nat) (a b s t : Int)
    (h : n = m ∧ (n = 0 ∨ a = b ∧ (n = 1 ∨ s = t))) :
    mix (lanes n a s) = mix (lanes m b t) := congrArg mix ((lanes_eq_iff n m a b s t).mpr h)

private def decodeLanes (values : List Int) : Except String Lanes := do
  let [start, stop, step] := values | throw "expected three range parameters"
  if step = 0 then throw "range step must be nonzero"
  return lanes (length start stop step).toNat start step

private def encode (r : Lanes) : Json :=
  .arr #[toJson r.1, toJson r.2.1, toJson r.2.2]

private def observePair (row : Json) : Except String Json := do
  let left ← row.getObjValAs? (List Int) "left" >>= decodeLanes
  let right ← row.getObjValAs? (List Int) "right" >>= decodeLanes
  return .arr #[encode left, encode right, toJson (decide (left = right))]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM observePair
end HashGeometry

end MoltPython.Spec.RangeProtocol
