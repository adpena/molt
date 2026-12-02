/- The formal check builds GeneratedBoxedWords from the shipping Rust generators. -/
import GeneratedBoxedWords
import Std.Tactic.BVDecide

namespace MoltTIR.Checks.BoxedWords
open MoltTIR.Runtime MoltTIR.Runtime.BoxedWordContract

theorem production_refines : Refines production where
  has_tag t x := by
    cases t <;> simp only [production, Tag.matches, IsInt, IsBool, IsNone_, IsPtr, IsPending,
      TAG_CHECK, QNAN, TAG_MASK, TAG_INT, TAG_BOOL, TAG_NONE, TAG_PTR, TAG_PEND] <;> bv_decide
  lacks_tag t x := by
    cases t <;> simp only [production, Tag.matches, IsInt, IsBool, IsNone_, IsPtr, IsPending,
      TAG_CHECK, QNAN, TAG_MASK, TAG_INT, TAG_BOOL, TAG_NONE, TAG_PTR, TAG_PEND] <;> bv_decide
  unpack x := by simp only [production, payload]; bv_decide
  fits x := by simp only [production, payload]; bv_decide
  truth x := by simp only [production]; bv_decide
  is_float x := by
    simp only [production, IsFloat, TAG_CHECK, FIRST_TAG_BOUNDARY, QNAN, TAG_INT, TAG_MASK]
    bv_decide
  pack x := by simp only [production, QNAN, TAG_INT]; bv_decide

end MoltTIR.Checks.BoxedWords
