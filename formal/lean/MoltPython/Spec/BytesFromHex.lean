import Lean.Data.Json

namespace MoltPython.Spec.BytesFromHex

open Lean

inductive Fault where
  | position (atIndex : Nat)
  | odd | wrongType | nonContiguous | released | callback
  deriving DecidableEq, Repr

inductive Input where
  | text (units : List Nat)
  | directBuffer (units : List Nat)
  | bufferProvider (units : List Nat)
  | providerRaises | nonContiguous | released | other
  deriving DecidableEq

inductive Receiver where
  | bytes | bytearray | bytesSubclass | arraySubclass | constructorRaises
  deriving DecidableEq

structure Observation where
  trace : List String
  fault : Option Fault := none
  result : Option String := none
  value : Option (List Nat) := none
  deriving DecidableEq

def asciiSpace (code : Nat) : Bool := code == 32 || (9 ≤ code && code ≤ 13)

def nibble (code : Nat) : Option Nat :=
  if 48 ≤ code ∧ code ≤ 57 then some (code - 48)
  else if 65 ≤ code ∧ code ≤ 70 then some (code - 55)
  else if 97 ≤ code ∧ code ≤ 102 then some (code - 87)
  else none

def firstWide : List Nat → Nat → Option Nat
  | [], _ => none
  | head :: tail, index => if head ≥ 128 then some index else firstWide tail (index + 1)

def scan (minor : Nat) : List Nat → Nat → Option Nat → List Nat → Except Fault (List Nat)
  | [], _, none, out => .ok out.reverse
  | [], index, some _, _ => .error (if minor < 14 then .position index else .odd)
  | head :: tail, index, none, out =>
      if asciiSpace head then scan minor tail (index + 1) none out
      else match nibble head with
        | none => .error (.position index)
        | some high => scan minor tail (index + 1) (some high) out
  | head :: tail, index, some high, out =>
      match nibble head with
      | none => .error (.position index)
      | some low => scan minor tail (index + 1) none ((16 * high + low) :: out)

def decode (minor : Nat) (checkPhysicalUnicode : Bool) (units : List Nat) :
    Except Fault (List Nat) :=
  match (if checkPhysicalUnicode then firstWide units 0 else none) with
  | some index => .error (.position index)
  | none => scan minor units 0 none []

theorem non_ascii_text_outranks_ascii_grammar (minor : Nat) (units : List Nat) (position : Nat)
    (found : firstWide units 0 = some position) :
    decode minor true units = .error (.position position) := by
  simp [decode, found]

theorem whitespace_is_never_allowed_within_a_byte (minor : Nat) (acc tail : List Nat)
    (pos high code : Nat) (space : asciiSpace code = true) :
    scan minor (code :: tail) pos (some high) acc = .error (.position pos) := by
  have n : code ≤ 32 := by
    simp [asciiSpace] at space
    omega
  have h1 : ¬ (48 ≤ code ∧ code ≤ 57) := by omega
  have h2 : ¬ (65 ≤ code ∧ code ≤ 70) := by omega
  have h3 : ¬ (97 ≤ code ∧ code ≤ 102) := by omega
  simp [scan, nibble, h1, h2, h3]

def finalize (receiver : Receiver) (prefixTrace : List String) (decoded : Except Fault (List Nat)) :
    Observation :=
  match decoded with
  | .error failure => ⟨prefixTrace, some failure, none, none⟩
  | .ok payload =>
      match receiver with
      | .bytes => ⟨prefixTrace, none, some "bytes", some payload⟩
      | .bytearray => ⟨prefixTrace, none, some "bytearray", some payload⟩
      | .bytesSubclass => ⟨prefixTrace ++ ["new:bytes"], none, some "B", some payload⟩
      | .arraySubclass =>
          ⟨prefixTrace ++ ["new:bytes", "init:bytes"], none, some "A", some payload⟩
      | .constructorRaises => ⟨prefixTrace ++ ["new:bytes"], some .callback, none, none⟩

theorem failed_decode_never_calls_constructor (receiver : Receiver) (before : List String)
    (fault : Fault) : (finalize receiver before (.error fault)).trace = before := rfl

def observe (minor : Nat) (receiver : Receiver) (input : Input) : Observation :=
  let fail := fun trace fault => finalize receiver trace (.error fault)
  match input with
  | .text units => finalize receiver [] (decode minor true units)
  | .other => fail [] .wrongType
  | _ => if minor < 14 then fail [] .wrongType else
      match input with
      | .directBuffer units => finalize receiver [] (decode minor false units)
      | .bufferProvider units =>
          finalize receiver ["acquire:0", "release"] (decode minor false units)
      | .providerRaises => fail ["acquire:0"] .callback
      | .nonContiguous => fail [] .nonContiguous
      | .released => fail [] .released
      | _ => fail [] .wrongType

theorem pre_buffer_versions_have_no_export (minor : Nat) (h : minor < 14)
    (receiver : Receiver) (units : List Nat) :
    (observe minor receiver (.bufferProvider units)).trace = [] := by
  simp [observe, h, finalize]

private def faultJson : Option Fault → Json
  | none => Json.null
  | some (.position atIndex) => Json.mkObj [("kind", toJson "ValueError:position"), ("index", toJson atIndex)]
  | some .odd => Json.mkObj [("kind", toJson "ValueError:odd")]
  | some .wrongType => Json.mkObj [("kind", toJson "TypeError:argument")]
  | some .nonContiguous => Json.mkObj [("kind", toJson "BufferError:contiguity")]
  | some .released => Json.mkObj [("kind", toJson "ValueError:released")]
  | some .callback => Json.mkObj [("kind", toJson "RuntimeError"), ("same", toJson true)]

private def rowObservation (row : Json) : Except String Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if minor < 12 || minor > 15 then throw "unsupported Python minor"
  let receiver ← match ← row.getObjValAs? String "receiver" with
    | "bytes" => pure Receiver.bytes
    | "bytearray" => pure Receiver.bytearray
    | "B" => pure Receiver.bytesSubclass
    | "A" => pure Receiver.arraySubclass
    | "raises" => pure Receiver.constructorRaises
    | _ => throw "unsupported fromhex receiver"
  let kind ← row.getObjValAs? String "input"
  let units ← row.getObjValAs? (List Nat) "units"
  let bound := if kind == "str" || kind == "str_sub" then 0x110000 else 256
  if !units.all (· < bound) then throw "invalid encoded units"
  let input ← match kind with
    | "str" | "str_sub" => pure (Input.text units)
    | "bytes" | "bytearray" | "memoryview" => pure (Input.directBuffer units)
    | "provider" => pure (Input.bufferProvider units)
    | "provider_raises" => pure Input.providerRaises
    | "noncontiguous" => do
        if units.length < 2 then throw "view cannot be noncontiguous"
        pure Input.nonContiguous
    | "released" => pure Input.released
    | "other" => pure Input.other
    | _ => throw "unsupported fromhex input"
  let observation := observe minor receiver input
  pure <| Json.mkObj [("trace", toJson observation.trace),
    ("result", toJson observation.result), ("error", faultJson observation.fault),
    ("value", toJson observation.value)]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM rowObservation

end MoltPython.Spec.BytesFromHex
