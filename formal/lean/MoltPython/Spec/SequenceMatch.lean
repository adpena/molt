import Lean.Data.Json
import MoltPython.Spec.SliceGeometry

/-! Bounded selected sequence-pattern observations from pinned CPython. -/
set_option autoImplicit false

namespace MoltPython.Spec

private def allWildcardEffects (len : Nat) : List String := ["length:" ++ toString len]

private theorem all_wildcards_do_not_extract_items (len : Nat) :
    (allWildcardEffects len).length = 1 := rfl

private def observeSequence (mode : String) (len : Nat) (iterator : String) (shrinks : Bool) :
    Lean.Json :=
  let result (events : List String) (answer : Lean.Json) := Lean.Json.arr #[Lean.toJson events, answer]
  let raised (kind : String) (same : Bool) :=
    Lean.Json.arr #[Lean.toJson "error", Lean.toJson kind, Lean.toJson same]
  let trace := allWildcardEffects len
  if mode == "sole-discard" then
    result [] (Lean.toJson ["sole-discard"])
  else if (if mode == "fixed" then len != 3 else len < 2) then
    result trace (Lean.toJson ["miss"])
  else if mode == "all-wildcards" then
    result trace (Lean.toJson ["all-wildcards"])
  else if mode == "drop-rest" then
    let n := if shrinks then len - 1 else len
    let final := n - 1
    result (trace ++ ["item:0", "length:" ++ toString n, "item:" ++ toString final])
      (Lean.Json.arr #[Lean.toJson mode, Lean.toJson (1 : Nat), Lean.toJson n])
  else
    let iterTrace := trace ++ ["iterator"]
    let values : List Nat := if iterator == "short" then [9] else if iterator == "long"
      then [9, 8, 7, 6] else [9, 8, 7]
    if iterator == "fail" then result iterTrace (raised "RuntimeError" true)
    else if (if mode == "fixed" then values.length != 3 else values.length < 2) then
      result iterTrace (raised "ValueError" false)
    else if mode == "fixed" then
      result iterTrace (.arr ((Lean.toJson mode :: values.map Lean.toJson).toArray))
    else
      result iterTrace (.arr #[Lean.toJson mode, Lean.toJson (values.headD 0),
        Lean.toJson ((values.drop 1).take (values.length - 2)), Lean.toJson (values.getLastD 0)])

private theorem sole_discard_never_reads_length_or_items (len : Nat)
    (iterator : String) (shrinks : Bool) :
    observeSequence "sole-discard" len iterator shrinks =
      Lean.Json.arr #[Lean.toJson ([] : List String), Lean.toJson ["sole-discard"]] := rfl

private def liveSuffixIndex (currentLength distance : Nat) : Int :=
  (currentLength : Int) - (distance : Int)

private theorem live_suffix_index_is_negative (currentLength distance : Nat)
    (shortened : currentLength < distance) :
    liveSuffixIndex currentLength distance < 0 := by
  unfold liveSuffixIndex
  omega

/-! Selected two-suffix observation. Each read uses a distinct live length and
a throwing hook prevents every later callback. The index sent to the subject
is signed: admission does not ensure a later callback returns enough items. -/
private def observeLiveSuffixPair (initial first second : Nat) (fault : String) :
    Lean.Json := Id.run do
  let output (trace : List String) (answer : Lean.Json) :=
    Lean.Json.arr #[Lean.toJson trace, answer]
  let failure := Lean.Json.arr #[Lean.toJson "error", Lean.toJson "RuntimeError", Lean.toJson true]
  let mut trace : List String := ["length:admission"]
  if fault == "admission" then return output trace failure
  trace := trace ++ allWildcardEffects initial
  if initial < 2 then return output trace (Lean.toJson ["miss"])
  let mut results : Array Lean.Json := #[Lean.toJson "live-suffix"]
  for (position, length, distance) in [("first", first, 2), ("second", second, 1)] do
    trace := trace ++ ["length:" ++ position]
    if fault == "length-" ++ position then return output trace failure
    trace := trace ++ allWildcardEffects length
    let index := liveSuffixIndex length distance
    trace := trace ++ ["item:" ++ toString index]
    if fault == "item-" ++ position then return output trace failure
    results := results.push (Lean.toJson (100 + index))
  return output trace (.arr results)

/-! Ownership of fresh iterator values after fixed unpack. Overflow
releases the rejected extra value first, then unwinds the held outputs in
reverse acquisition order. Successful matching consumes positions left to right. -/
private def unpackRollbackOrder (held : Nat) : List Nat := (List.range held).reverse

private theorem unpack_rollback_order_length (held : Nat) :
    (unpackRollbackOrder held).length = held := by
  simp [unpackRollbackOrder]

private def fixedCustodyOutput (answer : Lean.Json) (events : List Lean.Json) : Lean.Json :=
  Lean.Json.arr #[answer, .arr events.toArray]

private def fixedCustodyEvent (label : String) (n : Nat) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson label, Lean.toJson n]

private def fixedCompareEvent (position : Nat) : Lean.Json :=
  Lean.Json.arr #[Lean.toJson "eq", Lean.toJson position, Lean.toJson (42 : Nat)]

private def observeFixedCustody (position : Nat) (behavior : String) : Lean.Json := Id.run do
  let output := fixedCustodyOutput
  let event := fixedCustodyEvent
  let compareEvent := fixedCompareEvent
  let dropEvent := event "drop"
  let trace := [Lean.toJson "len"]
  if behavior == "length-mismatch" then return output (Lean.toJson false) trace
  let acquired := trace ++ [Lean.toJson "iter", event "next" 0, event "next" 1]
  if behavior == "short" then
    return output (Lean.toJson ["ValueError", "not enough values to unpack (expected 2, got 1)"])
      (acquired ++ (unpackRollbackOrder 1).map dropEvent)
  if behavior == "raise" then
    return output (Lean.toJson ["RuntimeError", "iterator witness"])
      (acquired ++ (unpackRollbackOrder 1).map dropEvent)
  let checked := acquired ++ [event "next" 2]
  if behavior == "long" then
    return output (Lean.toJson ["ValueError", "too many values to unpack (expected 2)"])
      (checked ++ [dropEvent 2] ++ (unpackRollbackOrder 2).map dropEvent)
  let consumed := (List.range 2).flatMap fun i =>
    (if i == position then [compareEvent i] else []) ++ [dropEvent i]
  return output (Lean.toJson true) (checked ++ consumed ++ [Lean.toJson "body"])

/-! Observable finalizers for the fixture's Python-defined comparison.
The comparison traceback may retain the compared value after unwinding starts:
finalization order is not a claim about VM stack release order or C callbacks. -/
private def observeFixedComparisonCustody (position : Nat) (behavior : String) : Lean.Json :=
  let dropEvent := fixedCustodyEvent "drop"
  let before := [Lean.toJson "len", Lean.toJson "iter"]
    ++ (List.range position).map dropEvent ++ [fixedCompareEvent position]
  let suffix := (List.range (2 - position)).map fun i => dropEvent (position + i + 1)
  if behavior == "error" then
    fixedCustodyOutput (Lean.toJson ["LookupError", "comparison witness"])
      (before ++ suffix ++ [dropEvent position])
  else
    let accepted := behavior == "accept"
    fixedCustodyOutput (Lean.toJson accepted)
      (before ++ [dropEvent position] ++ suffix ++ if accepted then [Lean.toJson "body"] else [])

/-! After admitting and unpacking a child sequence, the owned child subject
is no longer live for its descendants' comparisons. The fixture's Python
comparison can retain its receiver in a traceback; the child subject is not
that receiver. Keep the two ownership boundaries separate. -/
private def nestedChildEntry (lengthMatches : Bool) : List Lean.Json :=
  ["outer-len", "outer-iter", "inner-len"].map Lean.toJson ++
    (if lengthMatches then [Lean.toJson "inner-iter"] else []) ++
    [Lean.toJson "inner-drop"]

private def nestedComparisonEntry : List Lean.Json :=
  nestedChildEntry true ++ [fixedCompareEvent 10]

private theorem nested_child_drops_before_comparison :
    nestedComparisonEntry.drop 4 = [Lean.toJson "inner-drop", fixedCompareEvent 10] := rfl

private def observeNestedSubject (behavior : String) : Lean.Json :=
  let dropEvent := fixedCustodyEvent "drop"
  if behavior == "length-mismatch" then
    fixedCustodyOutput (Lean.toJson false) (nestedChildEntry false ++ [dropEvent 20])
  else if behavior == "error" then
    fixedCustodyOutput (Lean.toJson ["LookupError", "nested comparison"])
      (nestedComparisonEntry ++ [dropEvent 11, dropEvent 20, dropEvent 10])
  else
    let accepted := behavior == "accept"
    fixedCustodyOutput (Lean.toJson accepted)
      (nestedComparisonEntry ++ [dropEvent 10, dropEvent 11, dropEvent 20] ++
        if accepted then [Lean.toJson "body"] else [])

private def sequenceProbe (row : Lean.Json) : Except String Lean.Json := do
  let mode ← row.getObjValAs? String "pattern"
  if mode == "nested-fixed-subject-custody" then
    let behavior ← row.getObjValAs? String "behavior"
    if !["accept", "reject", "error", "length-mismatch"].contains behavior then
      throw "outside modeled nested sequence subject custody"
    return observeNestedSubject behavior
  if mode == "fixed-comparison-custody" then
    let position ← row.getObjValAs? Nat "position"
    let behavior ← row.getObjValAs? String "behavior"
    if position > 1 || !["accept", "reject", "error"].contains behavior then
      throw "outside modeled fixed comparison custody"
    return observeFixedComparisonCustody position behavior
  if mode == "fixed-custody" then
    let position ← row.getObjValAs? Nat "position"
    let behavior ← row.getObjValAs? String "behavior"
    if position > 1 || !["success", "length-mismatch", "short", "long", "raise"].contains behavior then
      throw "outside modeled fixed output custody"
    return observeFixedCustody position behavior
  if mode == "two-live-suffixes" then
    let initial ← row.getObjValAs? Nat "initial"
    let first ← row.getObjValAs? Nat "first"
    let second ← row.getObjValAs? Nat "second"
    let fault ← row.getObjValAs? String "fault"
    if initial > 4 || first > 4 || second > 4 then throw "outside modeled live suffix lengths"
    if !["none", "admission", "length-first", "item-first", "length-second", "item-second"].contains fault then
      throw "bad live suffix fault"
    return observeLiveSuffixPair initial first second fault
  let len ← row.getObjValAs? Nat "length"
  let iterator ← row.getObjValAs? String "iterator"
  let shrinks ← row.getObjValAs? Bool "shrinks"
  if !["fixed", "capture-rest", "drop-rest", "all-wildcards", "sole-discard"].contains mode then
    throw "bad sequence pattern"
  if (mode != "sole-discard" && len < 1) || len > 4 then throw "outside modeled lengths"
  if !["short", "normal", "long", "fail"].contains iterator then throw "bad unpack iterator"
  return observeSequence mode len iterator shrinks

def sequenceMatchOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM sequenceProbe

/-! The fixed and extended forms share prefix iteration. Extended unpack
hands the acquired iterator to list materialization, not the original source.
This proof seam is shared by assignment and sequence patterns. -/

private def unpackNextEvents (owner : String) (start count : Nat) : List String :=
  (List.range count).map fun i => "next:" ++ owner ++ ":" ++ toString (start + i)

private def extendedListEntry (prefixCount : Nat) : List String :=
  ["iter:original", "hint:original:" ++ toString prefixCount]

private theorem remainder_hint_is_after_prefix (prefixCount : Nat) :
    (extendedListEntry prefixCount)[1]? = some ("hint:original:" ++ toString prefixCount) := rfl

private def observeStarred (shape behavior : String) : Lean.Json :=
  let output (events : List String) (value : Lean.Json) := Lean.Json.arr #[Lean.toJson events, value]
  let failure (kind : String) (same : Bool) := Lean.Json.arr #[
    Lean.toJson "error", Lean.toJson kind, Lean.toJson same]
  let subject := (if shape == "fixed" || shape == "bound-star" then ["length:subject"] else []) ++
    ["iter:subject"]
  let values : List Nat := if behavior == "empty" then [] else if behavior == "short" then [9]
    else [9, 8, 7]
  if shape == "fixed" then
    if behavior == "tail-error" then
      output (subject ++ unpackNextEvents "original" 0 2) (failure "RuntimeError" true)
    else
      let trace := subject ++ unpackNextEvents "original" 0 (values.length + 1)
      if values.length != 3 then output trace (failure "ValueError" false)
      else output trace (.arr ((Lean.toJson "out" :: values.map Lean.toJson).toArray))
  else
    let prefixCount : Nat := if shape == "star-only" then 0 else 1
    let initial := subject ++ unpackNextEvents "original" 0 prefixCount
    if values.length < prefixCount then output initial (failure "ValueError" false)
    else
      let listEntry := initial ++ extendedListEntry prefixCount
      if behavior == "hint-error" then output listEntry (failure "RuntimeError" true)
      else if behavior == "tail-error" then
        output (listEntry ++ unpackNextEvents "original" prefixCount (2 - prefixCount))
          (failure "RuntimeError" true)
      else
        let alternate := behavior == "alternate"
        let live := if alternate then [60, 50, 40] else values.drop prefixCount
        let trace := listEntry ++ unpackNextEvents (if alternate then "alternate" else "original")
          (if alternate then 0 else prefixCount) (live.length + 1)
        if shape == "star-only" then output trace (.arr #[Lean.toJson "out", Lean.toJson live])
        else if live.isEmpty then output trace (failure "ValueError" false)
        else output trace (.arr #[Lean.toJson "out", Lean.toJson (9 : Nat),
          Lean.toJson (live.take (live.length - 1)), Lean.toJson (live.getLastD 0)])

private def starredProbe (row : Lean.Json) : Except String Lean.Json := do
  let form ← row.getObjValAs? String "form"
  let behavior ← row.getObjValAs? String "behavior"
  if !["fixed", "bound-star", "star-only", "assign"].contains form then throw "bad extended unpack form"
  if !["plain", "alternate", "hint-error", "tail-error", "short", "empty"].contains behavior then
    throw "bad iterator behavior"
  return observeStarred form behavior

def starredUnpackOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM starredProbe

private def reuseSliceTuple (exactTuple : Bool) (size : Nat)
    (normalized : SliceGeometry.Normalized) : Bool :=
  -- An exact empty receiver in this source model is the canonical empty tuple.
  exactTuple && (size == 0 || SliceGeometry.wholeForward size normalized)

private theorem inherited_slice_cannot_return_subclass (size : Nat)
    (normalized : SliceGeometry.Normalized) :
    reuseSliceTuple false size normalized = false := rfl

private theorem canonical_empty_exact_tuple_aliases (normalized : SliceGeometry.Normalized) :
    reuseSliceTuple true 0 normalized = true := rfl

private def tupleSliceProbe (row : Lean.Json) : Except String Lean.Json := do
  let exactTuple ← row.getObjValAs? Bool "exact"
  let size ← row.getObjValAs? Nat "size"
  let start ← row.getObjValAs? (Option Int) "start"
  let stop ← row.getObjValAs? (Option Int) "stop"
  let step ← row.getObjValAs? (Option Int) "step"
  let wrapped ← row.getObjValAs? Bool "wrapped"
  let fault ← row.getObjValAs? String "fault"
  let args := [("step", step), ("start", start), ("stop", stop)]
  if ![0, 1, 3].contains size || !["none", "step", "start", "stop"].contains fault ||
    (fault != "none" && (!wrapped || !(args.any fun (name, value) => name == fault && value.isSome)))
    then throw "unsupported tuple slice scenario"
  let mut events : List String := []
  for (name, value) in args do
    if wrapped && value.isSome then
      events := events ++ [name]
      if name == fault then
        return Lean.Json.arr #[Lean.toJson events, Lean.toJson ["error", "same"]]
    if name == "step" && value == some 0 then
      return Lean.Json.arr #[Lean.toJson events, Lean.toJson ["error", "ValueError"]]
  let normalized := SliceGeometry.normalize size ⟨start, stop, step.getD 1⟩
  let same := reuseSliceTuple exactTuple size normalized
  return Lean.Json.arr #[Lean.toJson events, Lean.Json.arr #[Lean.toJson "tuple",
    Lean.toJson same, Lean.toJson (SliceGeometry.selected size normalized)]]

def tupleSliceOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM tupleSliceProbe


/-- Publish a slice replacement after successful RHS materialization. A length
    mismatch in a strided write leaves the live (possibly reentered) list. -/
private def replaceListSlice (before items : List Nat) (bounds : SliceGeometry.Slice) :
    Bool × List Nat :=
  let norm := SliceGeometry.normalize before.length bounds
  if norm.step == 1 then
    let low := norm.start.toNat
    let high := max low norm.stop.toNat
    (true, before.take low ++ items ++ before.drop high)
  else
    let slots := SliceGeometry.selected before.length norm
    if slots.length != items.length then (false, before)
    else (true, (slots.zip items).foldl (fun acc (i,v) => acc.set i v) before)

private def listSliceRhsProbe (row : Lean.Json) : Except String Lean.Json := do
  let step ← row.getObjValAs? Int "step"
  let kind ← row.getObjValAs? String "kind"
  if ![1,2,-1].contains step ||
    !["plain", "grow", "shrink", "hint-error", "next-error", "self", "tuple"].contains kind
    then throw "unknown slice scenario"
  let bounds : SliceGeometry.Slice := ⟨none, if step < 0 then none else some 3, step⟩
  let before : List Nat := [1,2,3,4]
  let exact := kind == "self" || kind == "tuple"
  let entry := if exact then [] else "iter:subject" :: extendedListEntry 0
  let live := if kind == "shrink" then [1] else
    if ["grow","hint-error","next-error"].contains kind then before ++ [5] else before
  let eventCount := if kind == "hint-error" then 0 else if kind == "next-error" then 2 else 3
  let events := entry ++ (if exact then [] else unpackNextEvents "alternate" 0 eventCount)
  let items := if kind == "self" then before else [71,72]
  let (status, result) := if kind == "hint-error" || kind == "next-error" then ("same", live)
    else let (ok, out) := replaceListSlice live items bounds
         (if ok then "ok" else "ValueError", out)
  return .arr #[Lean.toJson events, Lean.toJson status, Lean.toJson result]

def listSliceRhsOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM listSliceRhsProbe


/-- The diagnostic replacement is limited to initial acquisition. A TypeError
    reported by the hint means fallback capacity; later iterator failures
    instead retain the original exception. -/
private def fastFailureMessage (api : String) : String :=
  if api == "fast" then "fast message"
  else if api == "c-slice" then "can only assign an iterable"
  else "must assign iterable to extended slice"

private def fastFailureProbe (row : Lean.Json) : Except String Lean.Json := do
  let api ← row.getObjValAs? String "api"
  let stage ← row.getObjValAs? String "stage"
  let kind ← row.getObjValAs? String "error"
  let ambient ← row.getObjValAs? Bool "ambient"
  let stages := ["first", "second", "hint", "next"]
  if !["fast", "c-slice", "syntax", "strided"].contains api ||
     !stages.contains stage || !["type", "lookup"].contains kind then
    throw "unknown fast materialization scenario"
  let baseline : List Nat := [1, 2, 3, 9]
  let result (trace : List String) (error message : String)
      (same context : Bool) (items : List Nat) :=
    Lean.Json.arr #[Lean.toJson trace, Lean.toJson error, Lean.toJson message,
      Lean.toJson same, Lean.toJson same, Lean.toJson context, Lean.toJson false,
      Lean.toJson same, Lean.toJson items]
  if stage == "hint" && kind == "type" then
    if api == "fast" then return result stages "ok" "" false false baseline
    let step : Int := if api == "strided" then 2 else 1
    let stop : Int := if api == "strided" then 3 else 2
    let bounds : SliceGeometry.Slice := ⟨none, some stop, step⟩
    let (success, final) := replaceListSlice baseline [] bounds
    if success then return result stages "ok" "" false false final
    else
      let message := "attempt to assign sequence of size 0 to extended slice of size 2"
      return result stages "ValueError" message false ambient final
  let trace := stages.take ((stages.idxOf stage) + 1)
  let replace := stage == "first" && kind == "type"
  return result trace (if kind == "type" then "TypeError" else "LookupError")
    (if replace then fastFailureMessage api else "original") (!replace) ambient baseline

def fastMaterializationFailureOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM fastFailureProbe

end MoltPython.Spec
