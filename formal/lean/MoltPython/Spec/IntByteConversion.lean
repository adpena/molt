import Lean.Data.Json

set_option autoImplicit false

namespace MoltPython.Spec.IntByteConversion
open Lean

def digits : Nat → Nat → List Nat
  | 0, _ => []
  | width + 1, value => value % 256 :: digits width (value / 256)

def readDigits : List Nat → Nat
  | [] => 0
  | byte :: rest => byte + 256 * readDigits rest

theorem digits_length (width n : Nat) : (digits width n).length = width := by
  induction width generalizing n with
  | zero => rfl
  | succ width ih => simp [digits, ih]

theorem emitted_digits_are_bytes (width n : Nat) :
    ∀ x ∈ digits width n, x < 256 := by
  induction width generalizing n with
  | zero => simp [digits]
  | succ width ih =>
    intro x member
    simp only [digits, List.mem_cons] at member
    rcases member with h | h
    · simpa [h] using Nat.mod_lt n (by decide : 0 < 256)
    · exact ih (n / 256) x h

theorem read_digits_exact (width n : Nat) (fit : n < 256 ^ width) :
    readDigits (digits width n) = n := by
  induction width generalizing n with
  | zero =>
    have : n = 0 := by simpa using fit
    simp [this, digits, readDigits]
  | succ width ih =>
    have h : n / 256 < 256 ^ width := by
      apply (Nat.div_lt_iff_lt_mul (by decide : 0 < 256)).2
      simpa [Nat.pow_succ] using fit
    simp only [digits, readDigits, ih _ h]
    exact Nat.mod_add_div n 256

theorem read_digits_bound (data : List Nat) (bytes : ∀ x ∈ data, x < 256) :
    readDigits data < 256 ^ data.length := by
  induction data with
  | nil => decide
  | cons x xs ih =>
    have hx := bytes x (by simp)
    have hr := ih (fun y hy => bytes y (by simp [hy]))
    simp only [readDigits, List.length_cons, Nat.pow_succ]
    omega

/-- The wire passes only exact integer values, order, signed flag, and bounded
    lengths. No Python argument admission or user code is executed here. -/
def encode (legacyZero : Bool) (n : Int) (width : Nat) (little signed : Bool) :
    Except String (List Nat) := do
  if !signed && n < 0 then throw "can't convert negative int to unsigned"
  if width = 0 then
    if n = 0 || (signed && legacyZero && n = -1) then return []
    else throw "int too big to convert"
  let modulus : Int := Int.ofNat (256 ^ width)
  let half := modulus / 2
  if (signed && (n < -half || n ≥ half)) || (!signed && n ≥ modulus) then
    throw "int too big to convert"
  let raw := digits width (if n < 0 then (n + modulus).toNat else n.toNat)
  return if little then raw else raw.reverse

def decode (data : List Nat) (little signed : Bool) : Int :=
  let value : Int := Int.ofNat (readDigits (if little then data else data.reverse))
  let modulus : Int := Int.ofNat (256 ^ data.length)
  if signed && !data.isEmpty && value ≥ modulus / 2 then value - modulus else value

theorem unsigned_decode_nonnegative (data : List Nat) (little : Bool) :
    0 ≤ decode data little false := by
  simp [decode]

theorem unsigned_little_endian_roundtrip (width n : Nat) (fit : n < 256 ^ width) :
    decode (digits width n) true false = Int.ofNat n := by
  simp [decode, read_digits_exact width n fit]

theorem unsigned_big_endian_roundtrip (width n : Nat) (fit : n < 256 ^ width) :
    decode (digits width n).reverse false false = Int.ofNat n := by
  simp [decode, read_digits_exact width n fit]

theorem signed_little_endian_nonnegative_roundtrip (width n : Nat)
    (positiveWidth : 0 < width)
    (fit : (Int.ofNat n : Int) < (Int.ofNat (256 ^ width) : Int) / 2) :
    decode (digits width n) true true = Int.ofNat n := by
  have modPos : 0 < 256 ^ width := Nat.pow_pos (by decide)
  have unsignedFit : n < 256 ^ width := by
    have modPosInt : 0 < Int.ofNat (256 ^ width) := Int.ofNat_lt.mpr modPos
    have hn : (Int.ofNat n : Int) < Int.ofNat (256 ^ width) := by omega
    exact Int.ofNat_lt.mp hn
  have nonempty : (digits width n).isEmpty = false := by
    cases width with
    | zero => omega
    | succ w => rfl
  simp only [decode, ite_true, read_digits_exact width n unsignedFit, digits_length, nonempty,
    Bool.not_false, Bool.and_true, Bool.true_and, decide_eq_true_eq]
  rw [ite_eq_right (Int.not_le.mpr fit)]

theorem signed_little_endian_negative_roundtrip (width mapped : Nat)
    (positiveWidth : 0 < width)
    (atOrAboveSign : (Int.ofNat (256 ^ width) : Int) / 2 ≤ (Int.ofNat mapped : Int))
    (fit : mapped < 256 ^ width) :
    decode (digits width mapped) true true = Int.ofNat mapped - Int.ofNat (256 ^ width) := by
  have nonempty : (digits width mapped).isEmpty = false := by
    cases width with
    | zero => omega
    | succ w => rfl
  simp only [decode, ite_true, read_digits_exact width mapped fit, digits_length, nonempty,
    Bool.not_false, Bool.and_true, Bool.true_and, decide_eq_true_eq]
  rw [ite_eq_left atOrAboveSign]

theorem equivalent_endianness (data : List Nat) (signed : Bool) :
    decode data.reverse false signed = decode data true signed := by
  simp [decode, List.isEmpty_reverse]

theorem decode_empty (little signed : Bool) : decode [] little signed = 0 := by
  cases little <;> cases signed <;> rfl

theorem signed_minus_one_zero_width (little : Bool) :
    encode true (-1) 0 little true = .ok [] ∧
    encode false (-1) 0 little true = .error "int too big to convert" := by
  cases little <;> exact ⟨rfl, rfl⟩

private def runRow (row : Json) : Except String Json := do
  let op ← row.getObjValAs? String "kind"
  let order ← row.getObjValAs? String "order"
  if order != "little" && order != "big" then throw "invalid byte order"
  let little := order = "little"
  let signed ← row.getObjValAs? Bool "signed"
  if op = "to" then
    let value ← row.getObjValAs? Int "value"
    let width ← row.getObjValAs? Nat "width"
    let version ← row.getObjValAs? Nat "python_minor"
    if width > 32 || value.natAbs ≥ 256 ^ 33 || version < 12 || version > 15 then
      throw "integer byte-conversion wire bound exceeded"
    match encode (version = 12) value width little signed with
    | .ok data => return Json.mkObj [("return", toJson data)]
    | .error detail =>
      return Json.mkObj [("raise", toJson "OverflowError"), ("detail", toJson detail)]
  else if op = "from" then
    let data ← row.getObjValAs? (List Nat) "data"
    if data.length > 32 || data.any (fun b => b ≥ 256) then
      throw "invalid byte vector"
    return Json.mkObj [("return", toJson (decode data little signed))]
  else
    throw "invalid integer byte-conversion direction"

def outputs (rows : List Json) : Except String (List Json) := rows.mapM runRow

end MoltPython.Spec.IntByteConversion
