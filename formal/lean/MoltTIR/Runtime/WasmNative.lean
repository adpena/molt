/- The native and LLVM wasm32 lowering share the boxed word layout.
   The payload width is generated from runtime/runtime_abi.toml. -/
import MoltTIR.Runtime.NanBox

namespace MoltTIR.Runtime.WasmNative

open MoltTIR.Runtime

-- ══════════════════════════════════════════════════════════════════
-- Section 1: Additional constants from molt-obj-model
-- ══════════════════════════════════════════════════════════════════

/-- Sign extension shifts over the portion outside the inline integer payload. -/
def INT_SHIFT : Nat := 64 - INT_WIDTH

-- ══════════════════════════════════════════════════════════════════
-- Section 2: WASM-specific derived constants (from wasm.rs:22-27)
-- ══════════════════════════════════════════════════════════════════

/-- QNAN ||| TAG_MASK as used in WASM type checks (wasm.rs:22). -/
def QNAN_TAG_MASK : UInt64 := QNAN ||| TAG_MASK

/-- QNAN ||| TAG_PTR as used in WASM pointer checks (wasm.rs:23). -/
def QNAN_TAG_PTR : UInt64 := QNAN ||| TAG_PTR

/-- Minimum inline integer: -(2^46) (wasm.rs:25). -/
def INT_MIN_INLINE : Int := -(1 <<< (INT_WIDTH - 1) : Nat)

/-- Maximum inline integer: 2^46 - 1 (wasm.rs:26). -/
def INT_MAX_INLINE : Int := (1 <<< (INT_WIDTH - 1) : Nat) - 1

/-- The shared late-TIR integer lane may add and subtract any inline pair
    in a signed machine word, even when boxing the result needs a heap int.
    Negating a boxed right operand for checked subtraction is safe too. -/
theorem inline_add_sub_exact (x y : Int)
    (hx : INT_MIN_INLINE ≤ x ∧ x ≤ INT_MAX_INLINE)
    (hy : INT_MIN_INLINE ≤ y ∧ y ≤ INT_MAX_INLINE) :
    (-(2^63) ≤ x + y ∧ x + y < 2^63) ∧
    (-(2^63) ≤ x - y ∧ x - y < 2^63) ∧
    (-(2^63) ≤ -y ∧ -y < 2^63) := by
  have lo : INT_MIN_INLINE = -70368744177664 := by decide
  have hi : INT_MAX_INLINE = 70368744177663 := by decide
  rw [lo, hi] at hx hy
  omega

/-- The same permission for an unchecked product is unsound. -/
theorem inline_mul_needs_check :
    INT_MIN_INLINE * INT_MIN_INLINE ≥ (2^63 : Int) := by decide


-- ══════════════════════════════════════════════════════════════════
-- Section 4: Derived constant correctness
-- ══════════════════════════════════════════════════════════════════

/-- TAG_CHECK = QNAN ||| TAG_MASK (used in all is_*() checks). -/
theorem tag_check_eq : TAG_CHECK = QNAN ||| TAG_MASK := rfl

/-- QNAN_TAG_MASK is TAG_CHECK (same combined mask). -/
theorem qnan_tag_mask_eq : QNAN_TAG_MASK = TAG_CHECK := rfl

-- ══════════════════════════════════════════════════════════════════
-- Section 5: Operation agreement — WASM and native produce same bits
-- ══════════════════════════════════════════════════════════════════

/-- box_int in WASM (wasm.rs) matches fromInt in the formal model.
    Both compute: QNAN ||| TAG_INT ||| (val &&& INT_MASK). -/
def wasmBoxInt (val : UInt64) : UInt64 :=
  QNAN ||| TAG_INT ||| (val &&& INT_MASK)

/-- box_bool in WASM matches the expected encoding. -/
def wasmBoxBool (val : Bool) : UInt64 :=
  QNAN ||| TAG_BOOL ||| (if val then BOOL_PAYLOAD_MASK else 0)

/-- box_none in WASM matches the expected encoding. -/
def wasmBoxNone : UInt64 := QNAN ||| TAG_NONE

/-- box_pending in WASM matches the expected encoding. -/
def wasmBoxPending : UInt64 := QNAN ||| TAG_PEND

/-- Algebraic helpers for bitwise proofs (same pattern as NanBox.lean). -/
private theorem u64_and_assoc (a b c : UInt64) : a &&& b &&& c = a &&& (b &&& c) := by
  cases a with | ofBitVec av => cases b with | ofBitVec bv => cases c with | ofBitVec cv =>
  show UInt64.ofBitVec _ = UInt64.ofBitVec _; congr 1; exact BitVec.and_assoc av bv cv

private theorem u64_and_or_distrib (a b c : UInt64) :
    (a ||| b) &&& c = (a &&& c) ||| (b &&& c) := by
  cases a with | ofBitVec av => cases b with | ofBitVec bv => cases c with | ofBitVec cv =>
  show UInt64.ofBitVec _ = UInt64.ofBitVec _; congr 1
  ext i; simp [BitVec.getLsbD_and, BitVec.getLsbD_or, Bool.and_or_distrib_right]

theorem u64_or_zero (a : UInt64) : a ||| 0 = a := by
  cases a with | ofBitVec av => show UInt64.ofBitVec _ = UInt64.ofBitVec _; congr 1; exact BitVec.or_zero

private theorem u64_and_zero (a : UInt64) : a &&& 0 = 0 := by
  cases a with | ofBitVec av => show UInt64.ofBitVec _ = UInt64.ofBitVec _; congr 1; exact BitVec.and_zero

private theorem int_mask_and_tag_check_wasm : INT_MASK &&& TAG_CHECK = 0 := by native_decide
private theorem qnan_or_int_and_tag_check' :
    (QNAN ||| TAG_INT) &&& TAG_CHECK = QNAN ||| TAG_INT := by native_decide

/-- WASM box_int produces an int-tagged value.
    The generated integer payload and the tag mask are disjoint,
    so the payload vanishes under the tag check mask. -/
theorem wasmBoxInt_isInt (val : UInt64) : IsInt (wasmBoxInt val) := by
  unfold IsInt wasmBoxInt
  rw [u64_and_or_distrib, qnan_or_int_and_tag_check']
  rw [u64_and_assoc, int_mask_and_tag_check_wasm, u64_and_zero, u64_or_zero]

-- Concrete agreement: WASM boxing matches formal model for all tag types
theorem wasmBoxBool_true : wasmBoxBool true = QNAN ||| TAG_BOOL ||| BOOL_PAYLOAD_MASK := rfl
theorem wasmBoxBool_false : wasmBoxBool false = QNAN ||| TAG_BOOL ||| 0 := rfl
theorem wasmBoxNone_val : wasmBoxNone = QNAN ||| TAG_NONE := rfl
theorem wasmBoxPending_val : wasmBoxPending = QNAN ||| TAG_PEND := rfl

/-- is_int check: the WASM backend uses (v & QNAN_TAG_MASK) == (QNAN | TAG_INT).
    This is identical to IsInt since QNAN_TAG_MASK = TAG_CHECK. -/
theorem wasm_is_int_equiv (v : UInt64) :
    (v &&& QNAN_TAG_MASK = QNAN ||| TAG_INT) ↔ IsInt v := by
  unfold IsInt; rw [qnan_tag_mask_eq, tag_check_eq]

/-- is_ptr check: the WASM backend uses (v & QNAN_TAG_MASK) == QNAN_TAG_PTR. -/
theorem wasm_is_ptr_equiv (v : UInt64) :
    (v &&& QNAN_TAG_MASK = QNAN_TAG_PTR) ↔ IsPtr v := by
  unfold IsPtr QNAN_TAG_PTR; rw [qnan_tag_mask_eq, tag_check_eq]

/-- The WASM float test `(v & QNAN_TAG_MASK) < QNAN | TAG_INT` is IsFloat:
    the WASM box is a bit reinterpret, so a NaN keeps its bits iff its tag
    field is clear (runtime spec 2.1.1). -/
theorem wasm_is_float_equiv (v : UInt64) :
    (v &&& QNAN_TAG_MASK < QNAN ||| TAG_INT) ↔ IsFloat v := by
  unfold IsFloat FIRST_TAG_BOUNDARY; rw [qnan_tag_mask_eq, tag_check_eq]

end MoltTIR.Runtime.WasmNative
