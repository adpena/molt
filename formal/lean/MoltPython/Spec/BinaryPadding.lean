import Lean.Data.Json
import MoltPython.Spec.BinaryAffix

set_option autoImplicit false

namespace MoltPython.Spec.BinaryPadding

open BinaryAffix (Octet Receiver)

inductive Mode where
  | center | left | right | zero
  deriving DecidableEq, Repr

/-- The spare center byte is placed on the left exactly when both the width
    and margin are odd. Width has already passed Python argument conversion. -/
def leftSpace (mode : Mode) (width length : Nat) : Nat :=
  let margin := width - length
  match mode with
  | .center => margin / 2 + (margin % 2) * (width % 2)
  | .left => 0
  | .right | .zero => margin

def payload (mode : Mode) (width : Nat) (fill : Octet) (data : List Octet) : List Octet :=
  if width ≤ data.length then data else
  let margin := width - data.length
  match mode with
  | .zero =>
    let zeros := List.replicate margin (⟨48, by decide⟩ : Octet)
    match data with
    | x :: xs => if x.val == 43 || x.val == 45 then x :: zeros ++ xs else zeros ++ data
    | [] => zeros
  | _ =>
    let lhs := leftSpace mode width data.length
    List.replicate lhs fill ++ data ++ List.replicate (margin - lhs) fill

def observesReceiver (receiver : Receiver) (width length : Nat) : Bool :=
  receiver == .exactBytes && width ≤ length

theorem no_truncation (mode : Mode) (width : Nat) (fill : Octet) (data : List Octet)
    (h : width ≤ data.length) : payload mode width fill data = data := by
  simp [payload, h]

theorem exact_noop_reuses (width length : Nat) (h : width ≤ length) :
    observesReceiver .exactBytes width length = true := by
  simp [observesReceiver, h]

theorem other_receivers_never_reuse (receiver : Receiver) (width length : Nat)
    (h : receiver ≠ .exactBytes) : observesReceiver receiver width length = false := by
  cases receiver <;> simp_all [observesReceiver]

theorem padded_receivers_never_reuse (receiver : Receiver) (width length : Nat)
    (h : length < width) : observesReceiver receiver width length = false := by
  simp [observesReceiver, Nat.not_le_of_gt h]

open Lean

private def readOctet (n : Nat) : Except String Octet :=
  if h : n < 256 then pure ⟨n, h⟩ else throw "invalid padding octet"

private def probe (row : Json) : Except String Json := do
  let raw ← row.getObjValAs? (List Nat) "data"
  if raw.length > 64 then throw "padding input outside bounded wire"
  let data ← raw.mapM readOctet
  let width ← row.getObjValAs? Int "width"
  if width < -64 || width > 64 then throw "padding width outside bounded wire"
  let receiver ← match (← row.getObjValAs? String "receiver") with
    | "bytes" => pure Receiver.exactBytes
    | "bytes-subclass" => pure Receiver.bytesSubclass
    | "bytearray" => pure Receiver.exactBytearray
    | "bytearray-subclass" => pure Receiver.bytearraySubclass
    | _ => throw "unknown padding receiver"
  let mode ← match (← row.getObjValAs? String "method") with
    | "center" => pure Mode.center
    | "ljust" => pure Mode.left
    | "rjust" => pure Mode.right
    | "zfill" => pure Mode.zero
    | _ => throw "unknown padding method"
  let fill ← readOctet (← row.getObjValAs? Nat "fill")
  return Json.mkObj [("payload", toJson ((payload mode width.toNat fill data).map Fin.val)),
    ("aliases", toJson (observesReceiver receiver width.toNat data.length)),
    ("type", toJson (if receiver == .exactBytes || receiver == .bytesSubclass then "bytes" else "bytearray"))]

def outputs (rows : List Json) : Except String (List Json) := rows.mapM probe

end MoltPython.Spec.BinaryPadding
