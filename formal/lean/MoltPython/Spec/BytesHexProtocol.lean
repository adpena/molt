import Lean.Data.Json

namespace MoltPython.Spec.BytesHexProtocol

open Lean

abbrev Octet := Fin 256

inductive Group where
  | default | integer (value : Int) | index (value : Int)
  | badIndex | raises | unsupported
  deriving DecidableEq

inductive LengthSlotResult where
  | returned (value : Int) | indexed (value : Int)
  | invalidReturn | invalidIndex | raisedDuringIndex
  deriving DecidableEq

inductive LengthProbe where
  | physical (length : Nat) | callback (length : Nat)
  | slotResult (outcome : LengthSlotResult) | raises | unsupported
  deriving DecidableEq

inductive Separator where
  | omitted
  | supplied (probe : LengthProbe) (first : Option Nat) (wideUnicode : Bool)
  deriving DecidableEq

structure Outcome where
  trace : List String
  error : Option String := none
  output : Option (List Nat) := none
  sameError : Bool := false
  deriving DecidableEq

def lowerHexDigit (n : Nat) : Nat :=
  if n < 10 then 48 + n else 87 + n

def hexDigits (value : Octet) : List Nat :=
  [lowerHexDigit (value.val / 16), lowerHexDigit (value.val % 16)]

def beforeSeparator (size index : Nat) (width : Int) : Bool :=
  index != 0 && width != 0 &&
    (if 0 < width then (size - index) % width.natAbs == 0
     else index % width.natAbs == 0)

def render (bytes : List Octet) (separator : Option Nat) (width : Int) : List Nat :=
  bytes.zipIdx.flatMap fun (byte, index) =>
    let pad := if beforeSeparator bytes.length index width then separator.toList else []
    pad ++ hexDigits byte

theorem no_separator_at_start (size : Nat) (width : Int) :
    beforeSeparator size 0 width = false := by simp [beforeSeparator]

private theorem flat_hex_length (bytes : List (Octet × Nat)) :
    (bytes.flatMap fun pair => hexDigits pair.1).length = 2 * bytes.length := by
  induction bytes with
  | nil => rfl
  | cons h t ih =>
    rw [List.flatMap_cons, List.length_append, ih]
    change 2 + 2 * t.length = 2 * (t.length + 1)
    omega

theorem no_separator_length_is_two_per_byte (bytes : List Octet) (width : Int) :
    (render bytes none width).length = 2 * bytes.length := by
  unfold render
  simp only [Option.toList_none, ite_self, List.nil_append]
  rw [flat_hex_length, List.length_zipIdx]

theorem digit_is_lower_hex (n : Nat) (bound : n < 16) :
    (48 ≤ lowerHexDigit n ∧ lowerHexDigit n ≤ 57) ∨
    (97 ≤ lowerHexDigit n ∧ lowerHexDigit n ≤ 102) := by
  unfold lowerHexDigit
  split <;> omega

def checkedWidth (minor ssizeBits : Nat) (width : Int) : Bool :=
  let bits := if minor < 15 then 32 else ssizeBits
  let limit : Int := Int.ofNat (2 ^ (bits - 1))
  decide (-limit ≤ width ∧ width < limit)

/-- Before the 3.15 Argument Clinic change, target pointer width does not affect
    admission of `bytes_per_sep`. -/
theorem legacy_width_independent (minor narrow wide : Nat) (h : minor < 15)
    (width : Int) : checkedWidth minor narrow width = checkedWidth minor wide width := by
  simp [checkedWidth, h]

/-- The 3.15 64-bit boundary may admit values rejected by the 32-bit boundary,
    but narrowing the target never admits a width that 64-bit rejects. -/
theorem modern_32_width_refines_64 (minor : Nat) (h : 15 ≤ minor) (width : Int)
    (admitted : checkedWidth minor 32 width = true) :
    checkedWidth minor 64 width = true := by
  have old : ¬ minor < 15 := by omega
  simp only [checkedWidth, ite_eq_right old, decide_eq_true_eq] at admitted ⊢
  change -(2147483648 : Int) ≤ width ∧ width < 2147483648 at admitted
  change -(9223372036854775808 : Int) ≤ width ∧ width < 9223372036854775808
  omega

private def err (trace : List String) (kind : String) (same := false) : Outcome :=
  ⟨trace, some kind, none, same⟩

private def finish (ssizeBits : Nat) (bytes : List Octet) (trace : List String)
    (width : Int) (sep : Separator) : Outcome :=
  let ok := fun tr code => ⟨tr, none, some (render bytes code width), false⟩
  let validate := fun tr len first wide =>
    if len != 1 then err tr "ValueError:length"
    else match first with
      | none => err tr "TypeError:separator_type"
      | some n => if wide || n > 127 then err tr "ValueError:ascii" else ok tr (some n)
  match sep with
  | .omitted => ok trace none
  | .supplied probe first wide =>
    match probe with
    | .unsupported => err trace "TypeError:no_length"
    | .raises => err (trace ++ ["length"]) "RuntimeError" true
    | .physical value => validate trace value first wide
    | .callback value => validate (trace ++ ["length"]) value first wide
    | .slotResult outcome =>
      let tr := trace ++ ["length"]
      let indexTrace := tr ++ ["length-result-index"]
      let resume := fun observed (n : Int) =>
        if n < 0 then err observed "ValueError:length_negative"
        else if Int.ofNat (2 ^ (ssizeBits - 1)) ≤ n then err observed "OverflowError:length"
        else validate observed n.toNat first wide
      match outcome with
      | .returned n => resume tr n
      | .indexed n => resume indexTrace n
      | .invalidReturn => err tr "TypeError:length_result"
      | .invalidIndex => err indexTrace "TypeError:length_result_index"
      | .raisedDuringIndex => err indexTrace "RuntimeError" true

def observe (minor ssizeBits : Nat) (bytes : List Octet) (group : Group) (sep : Separator)
    (released : Bool := false) : Outcome :=
  let complete := fun tr n =>
    if released then err tr "ValueError:released" else finish ssizeBits bytes tr n sep
  let proceed := fun tr n =>
    if checkedWidth minor ssizeBits n then complete tr n
    else err tr (if minor < 15 then "OverflowError:c_int" else "OverflowError:ssize")
  match group with
  | .default => complete [] 1
  | .integer value => proceed [] value
  | .index value => proceed ["index"] value
  | .badIndex => err ["index"] "TypeError:bad_index"
  | .raises => err ["index"] "RuntimeError" true
  | .unsupported => err [] "TypeError:not_indexable"

theorem failing_group_never_calls_separator (minor ssizeBits : Nat) (bytes : List Octet)
    (sep : Separator) : (observe minor ssizeBits bytes .raises sep).trace = ["index"] := rfl

/-- An out-of-range index terminates immediately and does not observe the
    separator's length or other callbacks, regardless of receiver bytes. -/
theorem overflowing_index_never_observes_separator (minor ssizeBits : Nat)
    (bytes : List Octet) (width : Int) (sep : Separator)
    (rejected : checkedWidth minor ssizeBits width = false) :
    observe minor ssizeBits bytes (.index width) sep =
      ⟨["index"], some (if minor < 15 then "OverflowError:c_int" else "OverflowError:ssize"),
        none, false⟩ := by
  simp [observe, rejected, err]

/-- Receiver-state rejection follows successful width conversion and does not
    perform the separator length probe. -/
theorem successful_index_then_reject_released_view (minor ssizeBits : Nat)
    (width : Int) (sep : Separator) (accepted : checkedWidth minor ssizeBits width = true) :
    observe minor ssizeBits [] (.index width) sep true =
      ⟨["index"], some "ValueError:released", none, false⟩ := by
  simp [observe, accepted, err]

theorem overflowing_index_precedes_released_view (minor ssizeBits : Nat)
    (width : Int) (sep : Separator) (rejected : checkedWidth minor ssizeBits width = false) :
    observe minor ssizeBits [] (.index width) sep true =
      ⟨["index"], some (if minor < 15 then "OverflowError:c_int" else "OverflowError:ssize"),
        none, false⟩ := by
  simp [observe, rejected, err]

private def octet (n : Nat) : Except String Octet :=
  if valid : n < 256 then .ok ⟨n, valid⟩ else .error "invalid octet"

private def parseGroup (row : Json) : Except String Group := do
  match ← row.getObjValAs? String "group" with
  | "default" => pure .default
  | "int" => Group.integer <$> row.getObjValAs? Int "width"
  | "index" => Group.index <$> row.getObjValAs? Int "width"
  | "bad_index" => pure .badIndex
  | "raises" => pure .raises
  | "float" => pure .unsupported
  | _ => throw "invalid group"

private def parseSep (ssize : Nat) (row : Json) : Except String Separator := do
  let choice ← row.getObjValAs? String "sep"
  if choice == "omitted" then return .omitted
  if choice == "none" then return .supplied .unsupported none false
  if choice == "raises" then return .supplied .raises none false
  let slotChoice := ["str_len_result", "bytes_len_result", "other_len_result",
    "bytearray_len_result"].contains choice
  let strType := ["str", "str_sub", "str_len_result"].contains choice
  let bytesType := ["bytes", "bytes_sub", "bytes_len_result"].contains choice
  let validType := strType || bytesType
  if !(validType || choice == "list" || choice == "other_len" || slotChoice) then
    throw "invalid separator"
  let payload ← row.getObjValAs? (List Nat) "units"
  let bound := if bytesType || choice == "bytearray_len_result" then 256 else 0x110000
  if !payload.all (· < bound) then throw "invalid separator storage"
  let probe ←
    if slotChoice then do
      let result ← row.getObjValAs? String "length_result"
      let item ← match result with
        | "returned" => LengthSlotResult.returned <$> row.getObjValAs? Int "length_value"
        | "indexed" => LengthSlotResult.indexed <$> row.getObjValAs? Int "length_value"
        | "invalid_return" => pure .invalidReturn
        | "invalid_index" => pure .invalidIndex
        | "index_raises" => pure .raisedDuringIndex
        | _ => throw "invalid length result"
      if validType && payload.head?.isNone then throw "missing separator storage"
      pure (.slotResult item)
    else if choice == "str_sub" || choice == "bytes_sub" || choice == "other_len" then do
      let length ← row.getObjValAs? Nat "length"
      if length ≥ 2 ^ (ssize - 1) then throw "separator observation exceeds ssize"
      if validType && length == 1 && payload.head?.isNone then throw "missing single separator storage"
      pure (.callback length)
    else pure (.physical payload.length)
  let wide := strType && payload.any (256 ≤ ·)
  pure (.supplied probe (if validType then payload.head? else none) wide)

private def rowObservation (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  let ssize ← row.getObjValAs? Nat "ssize"
  if minor < 12 || minor > 15 || (ssize != 32 && ssize != 64) then throw "invalid Python coordinate"
  let receiver ← row.getObjValAs? String "receiver"
  if !["bytes", "bytearray", "memoryview", "strided", "released_memoryview"].contains receiver then
    throw "unsupported receiver"
  let bytes ← (← row.getObjValAs? (List Nat) "input").mapM octet
  let released := receiver == "released_memoryview"
  if released && !bytes.isEmpty then throw "released receiver has no accessible payload"
  let outcome := observe minor ssize bytes (← parseGroup row) (← parseSep ssize row) released
  pure <| Json.mkObj [("trace", toJson outcome.trace), ("error", toJson outcome.error),
    ("output", toJson outcome.output), ("same_error", toJson outcome.sameError)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM rowObservation

end MoltPython.Spec.BytesHexProtocol
