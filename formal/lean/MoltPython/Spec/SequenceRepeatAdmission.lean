import Lean.Data.Json

/-! Bounded multiplication dispatch of a single exact sequence and count-side hook.
The phase boundary is observable: a numeric value or exception ends dispatch;
only NotImplemented admits the count's index hook. No allocation proof. -/
namespace MoltPython.Spec.SequenceRepeatAdmission
set_option autoImplicit false
open Lean

inductive Reply where
  | decline
  | value (value : String)
  | error (className detail : String)
  deriving DecidableEq

inductive IndexReply where
  | count (count : Int)
  | error (className detail : String)
  deriving DecidableEq

inductive Result where
  | value (value : String)
  | error (className detail : String)
  | repeat (count : Nat)
  deriving DecidableEq

def dispatch (before : List String) (numeric : Reply) (index : IndexReply) :
    List String × Result :=
  match numeric with
  | .value value => (before, .value value)
  | .error cls detail => (before, .error cls detail)
  | .decline => match index with
    | .count count => (before ++ ["index"], .repeat count.toNat)
    | .error cls detail => (before ++ ["index"], .error cls detail)

theorem numeric_value_does_not_read_index (trace : List String) (value : String)
    (index : IndexReply) :
    dispatch trace (.value value) index = (trace, .value value) := rfl

theorem numeric_fault_does_not_read_index (trace : List String) (cls detail : String)
    (index : IndexReply) :
    dispatch trace (.error cls detail) index = (trace, .error cls detail) := rfl

theorem negative_repeat_is_empty (trace : List String) :
    dispatch trace .decline (.count (-1)) = (trace ++ ["index"], .repeat 0) := rfl

private def encode (kind : String) (result : Result) : Json :=
  match result with
  | .value value => toJson ["value", value]
  | .error cls detail => toJson ["error", cls, detail]
  | .repeat count => toJson ["repeat", kind, toString count]

private def run (row : Json) : Except String Json := do
  let kind ← row.getObjValAs? String "sequence"
  let reflected ← row.getObjValAs? Bool "count_on_left"
  let mode ← row.getObjValAs? String "mode"
  let count ← row.getObjValAs? Int "count"
  if !["list", "tuple", "str", "bytes", "bytearray"].contains kind ||
      count < -8 || count > 8 then
    throw "unsupported sequence repeat request"
  let traceStart := ["left", "right", if reflected then "mul" else "rmul"]
  let (numeric, index) ←
    match mode with
    | "index" => pure (Reply.decline, IndexReply.count count)
    | "value" => pure (Reply.value (if reflected then "numeric left" else "numeric right"),
                       IndexReply.count count)
    | "raise" => pure (Reply.error "RuntimeError" "multiply", IndexReply.count count)
    | "index-raise" => pure (Reply.decline, IndexReply.error "ValueError" "count")
    | _ => throw "unsupported sequence repeat mode"
  let (trace, outcome) := dispatch traceStart numeric index
  return Json.arr #[toJson trace, encode kind outcome]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM run
inductive ListRoute where
  | inplaceSyntax
  | inplaceDescriptor
  | copyDescriptor
  deriving DecidableEq

private def materialize (items : List Int) (count : Nat) : List Int :=
  (List.replicate count items).flatten

private theorem empty_repeat_clears_shared_storage (items : List Int) :
    materialize items 0 = [] := rfl

private def storageResult (route : ListRoute) (ownerKind : String)
    (before : List Int) (index : IndexReply) (indexMutation : List Int)
    (numeric : Reply) : Json :=
  let (trace, result) := match route with
    | .inplaceSyntax => dispatch ["rmul"] numeric index
    | .inplaceDescriptor | .copyDescriptor => dispatch [] .decline index
  let live := if trace.contains "index" then before ++ indexMutation else before
  let (after, outcome) := match result with
    | .repeat count =>
      let result := materialize live count
      if route == ListRoute.copyDescriptor then
        (live, Json.arr #[toJson "list", toJson result, toJson false])
      else (result, Json.arr #[toJson ownerKind, toJson result, toJson true])
    | .value value => (live, Json.arr #[toJson "str", toJson value, toJson false])
    | .error cls detail => (live, Json.arr #[toJson "error", toJson cls, toJson detail])
  Json.arr #[toJson trace, toJson after, outcome]

private theorem physical_copy_retains_reentrant_owner (before events : List Int)
    (count : Int) (numeric : Reply) :
    storageResult .copyDescriptor "list" before (.count count) events numeric =
      Json.arr #[toJson (["index"] : List String), toJson (before ++ events),
        Json.arr #[toJson "list", toJson (materialize (before ++ events) count.toNat), toJson false]] := rfl

private def storage (row : Json) : Except String Json := do
  let kind ← row.getObjValAs? String "owner"
  let routeName ← row.getObjValAs? String "route"
  let mode ← row.getObjValAs? String "mode"
  let count ← row.getObjValAs? Int "count"
  let before ← row.getObjValAs? (List Int) "before"
  let mutation ← row.getObjValAs? (List Int) "on_index"
  if !["list", "RepeatList"].contains kind || count < -8 || count > 8 ||
      before.length > 8 || mutation.length > 8 then throw "unsupported list repeat storage request"
  let route ← match routeName with
    | "syntax" => pure ListRoute.inplaceSyntax
    | "bound" | "unbound" => pure ListRoute.inplaceDescriptor
    | "direct-copy" | "reflected-copy" => pure ListRoute.copyDescriptor
    | _ => throw "unsupported repeat storage route"
  let (numeric, index) ← match mode with
    | "index" => pure (Reply.decline, IndexReply.count count)
    | "value" => pure (Reply.value "numeric right", IndexReply.count count)
    | "raise" => pure (Reply.error "RuntimeError" "multiply", IndexReply.count count)
    | "index-raise" => pure (Reply.decline, IndexReply.error "ValueError" "count")
    | _ => throw "unsupported repeat storage mode"
  return storageResult route kind before index mutation numeric

def storageOutputs (rows : List Json) : Except String (List Json) := rows.mapM storage


/-! Bytearray's physical repeat consumes the storage and export state after
the count hook. This is a bounded observable model, not an allocator model. -/
inductive ExportState where
  | none
  | active
  | released
  deriving DecidableEq

inductive ByteAdmission where
  | ready
  | countOverflow
  | sizeOverflow
  | pinnedResize
  deriving DecidableEq

def admitByteStorage (maxIndex byteCount count : Nat) (inPlace : Bool)
    (view : ExportState) : ByteAdmission :=
  if count > maxIndex then .countOverflow
  else if byteCount * count > maxIndex then .sizeOverflow
  else if inPlace && view == .active && decide (byteCount * count ≠ byteCount) then
    .pinnedResize
  else .ready

theorem byte_storage_size_before_export (limit length count : Nat)
    (countFits : ¬ count > limit) (sizeFails : length * count > limit)
    (inPlace : Bool) (view : ExportState) :
    admitByteStorage limit length count inPlace view = .sizeOverflow := by
  simp [admitByteStorage, countFits, sizeFails]

theorem byte_storage_same_size_does_not_resize (limit length count : Nat)
    (countFits : ¬ count > limit) (sizeFits : ¬ length * count > limit)
    (sameSize : length * count = length) :
    admitByteStorage limit length count true .active = .ready := by
  have noOverflow : length ≤ limit := by simpa [sameSize] using sizeFits
  simp [admitByteStorage, countFits, sameSize, noOverflow]

private def byteSetup (mode : String) (maxIndex : Nat) :
    Except String (List Int × ExportState × IndexReply) :=
  let original : List Int := [97, 98, 99]
  let count (n : Nat) := IndexReply.count (Int.ofNat n)
  match mode with
  | "append" => pure (original ++ [120], .none, count 2)
  | "append_raise" => pure (original ++ [120], .none, .error "LookupError" "")
  | "export" => pure ([122, 98, 99], .active, count 2)
  | "release" => pure (original, .released, count 2)
  | "export_same_size" => pure (original, .active, count 1)
  | "export_clear" => pure (original, .active, count 0)
  | "empty_export_clear" => pure ([], .active, count 0)
  | "product_overflow" => pure (original, .none, count maxIndex)
  | "exported_product_overflow" => pure (original, .active, count maxIndex)
  | "exported_count_overflow" => pure (original, .active, count (maxIndex + 1))
  | _ => throw "unsupported bytearray repeat mode"

private def byteStorage (row : Json) : Except String Json := do
  let route ← row.getObjValAs? String "route"
  let passive ← row.getObjValAs? Bool "passive"
  let mode ← row.getObjValAs? String "mode"
  let pointerBits ← row.getObjValAs? Nat "pointer_bits"
  if !["left", "right", "syntax", "bound"].contains route ||
      (pointerBits != 32 && pointerBits != 64) then
    throw "unsupported bytearray repeat coordinate"
  let maxIndex := 2 ^ (pointerBits - 1) - 1
  let inPlace := route == "syntax" || route == "bound"
  let (live, view, index) ← byteSetup mode maxIndex
  let (trace, accepted) := dispatch [] .decline index
  let error (className : String) (original : Bool := false) :=
    Json.arr #[toJson "error", toJson className, toJson original]
  let (after, outcome) ← match accepted with
    | .error className _ => pure (live, error className true)
    | .value _ => throw "unexpected numeric dispatch result"
    | .repeat count =>
      match admitByteStorage maxIndex live.length count inPlace view with
      | .countOverflow => pure (live, error "OverflowError")
      | .sizeOverflow => pure (live, error "MemoryError")
      | .pinnedResize => pure (live, error "BufferError")
      | .ready =>
        let payload := materialize live count
        pure (if inPlace then payload else live,
          Json.arr #[toJson "value", toJson (!(inPlace && passive)),
            toJson (inPlace && passive), toJson inPlace, toJson payload])
  let (viewClass, viewData) := match view with
    | .none => ("none", [])
    | .active => ("active", after)
    | .released => ("released", [])
  return Json.arr #[toJson trace, outcome, toJson after, toJson true,
    Json.arr #[toJson viewClass, toJson viewData]]

def byteStorageOutputs (rows : List Json) : Except String (List Json) :=
  rows.mapM byteStorage

end MoltPython.Spec.SequenceRepeatAdmission
