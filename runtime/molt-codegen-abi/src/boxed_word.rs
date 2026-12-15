//! NaN-box word primitives, written once for every backend (HF-821).
//!
//! These are the bit-level meaning of the representation ops that the late
//! lowering stage of TIR emits, and of the boxing helpers backends call today.
//! They are primitives only: which branch to take and which runtime entry to
//! call stay in TIR, where the optimizer sees them. Each generator computes
//! exactly what its scalar authority in this crate computes (`tag_bits`,
//! `unbox_inline_int_bits`, `fits_inline_int`, `box_int_bits`); the tests
//! check that equality on every edge and on a word sweep.

use crate::word::{WordBuilder, WordComparison};
use crate::{
    BOOL_PAYLOAD_MASK, BOOL_PAYLOAD_SHIFT, INLINE_INT_BIAS, INLINE_INT_LIMIT, INT_MASK, INT_SHIFT,
    POINTER_MASK, QNAN, QNAN_TAG_MASK_I64, box_bool_bits, box_int_bits, box_ptr_bits,
};

/// Evaluates the primitives on concrete 64-bit words.
pub struct Evaluate;

impl WordBuilder for Evaluate {
    type Word = u64;
    type Predicate = bool;
    fn constant(&mut self, value: u64) -> u64 {
        value
    }
    fn and(&mut self, value: u64, mask: u64) -> u64 {
        value & mask
    }
    fn or(&mut self, value: u64, bits: u64) -> u64 {
        value | bits
    }
    fn shift_left(&mut self, value: u64, amount: u32) -> u64 {
        value << amount
    }
    fn shift_right_arithmetic(&mut self, value: u64, amount: u32) -> u64 {
        ((value as i64) >> amount) as u64
    }
    fn add_immediate(&mut self, value: u64, delta: i64) -> u64 {
        value.wrapping_add_signed(delta)
    }
    fn compare(&mut self, comparison: WordComparison, left: u64, right: u64) -> bool {
        match comparison {
            WordComparison::Equal => left == right,
            WordComparison::NotEqual => left != right,
            WordComparison::UnsignedLessThan => left < right,
        }
    }
    fn both(&mut self, left: bool, right: bool) -> bool {
        left && right
    }
}

/// The tag field of a boxed word that is not a float.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoxTag {
    Int,
    Bool,
    None,
    Ptr,
    Pending,
}

impl BoxTag {
    pub const fn bits(self) -> u64 {
        match self {
            Self::Int => crate::TAG_INT,
            Self::Bool => crate::TAG_BOOL,
            Self::None => crate::TAG_NONE,
            Self::Ptr => crate::TAG_PTR,
            Self::Pending => crate::TAG_PENDING,
        }
    }
}

/// True iff `word` carries `tag`: the runtime's `tag_bits(word) == QNAN | tag`.
pub fn generate_has_tag<B: WordBuilder>(b: &mut B, word: B::Word, tag: BoxTag) -> B::Predicate {
    let tag_field = b.and(word, QNAN_TAG_MASK_I64 as u64);
    let expected = b.constant(QNAN | tag.bits());
    b.compare(WordComparison::Equal, tag_field, expected)
}

/// The negation of [`generate_has_tag`]: `word` does not carry `tag`.
pub fn generate_lacks_tag<B: WordBuilder>(b: &mut B, word: B::Word, tag: BoxTag) -> B::Predicate {
    let tag_field = b.and(word, QNAN_TAG_MASK_I64 as u64);
    let expected = b.constant(QNAN | tag.bits());
    b.compare(WordComparison::NotEqual, tag_field, expected)
}

/// The sign-extended 47-bit payload of an inline-int word. Total: on a word
/// without the int tag the result is meaningless but defined, so it may be
/// speculated above the tag test.
pub fn generate_unbox_inline_int<B: WordBuilder>(b: &mut B, word: B::Word) -> B::Word {
    let shift = INT_SHIFT as u32;
    let shifted = b.shift_left(word, shift);
    b.shift_right_arithmetic(shifted, shift)
}

/// True iff the signed `value` fits the inline payload, [-2^46, 2^46): one
/// unsigned compare of the biased value.
pub fn generate_inline_int_fits<B: WordBuilder>(b: &mut B, value: B::Word) -> B::Predicate {
    let biased = b.add_immediate(value, INLINE_INT_BIAS);
    let limit = b.constant(INLINE_INT_LIMIT as u64);
    b.compare(WordComparison::UnsignedLessThan, biased, limit)
}

/// The truth value of a bool word: its low bit. Total: meaningful where
/// `generate_has_tag(.., BoxTag::Bool)` holds.
pub fn generate_unbox_bool<B: WordBuilder>(b: &mut B, word: B::Word) -> B::Predicate {
    let bit = b.and(word, BOOL_PAYLOAD_MASK);
    let zero = b.constant(0);
    b.compare(WordComparison::NotEqual, bit, zero)
}

/// True iff `word` is a float (`is_float_bits`, runtime spec 2.1.1): its
/// exponent and tag field are below the first tag. A float is its own IEEE
/// bits, read as an f64 by the backend's bit cast, and boxed by identity.
pub fn generate_is_float<B: WordBuilder>(b: &mut B, word: B::Word) -> B::Predicate {
    let shifted = b.shift_left(word, 1);
    let first_tag = b.constant(crate::SHIFTED_FIRST_TAG_BOUNDARY);
    b.compare(WordComparison::UnsignedLessThan, shifted, first_tag)
}

/// The inline-int word for `value`. Requires: `value` fits (a dominating
/// `generate_inline_int_fits` true edge); otherwise the payload wraps.
pub fn generate_box_inline_int<B: WordBuilder>(b: &mut B, value: B::Word) -> B::Word {
    let payload = b.and(value, INT_MASK);
    b.or(payload, box_int_bits(0) as u64)
}

/// Box a normalized boolean word from a raw boolean carrier.
pub fn generate_box_bool<B: WordBuilder>(b: &mut B, word: B::Word) -> B::Word {
    let payload = if BOOL_PAYLOAD_SHIFT == 0 {
        word
    } else {
        b.shift_left(word, BOOL_PAYLOAD_SHIFT)
    };
    b.or(payload, box_bool_bits(0) as u64)
}

/// Box an address already admitted into the pointer payload.
pub fn generate_box_ptr<B: WordBuilder>(b: &mut B, address: B::Word) -> B::Word {
    b.or(address, box_ptr_bits(0) as u64)
}

/// Extract the raw address. The caller proves the word is a boxed pointer.
pub fn generate_ptr_payload<B: WordBuilder>(b: &mut B, word: B::Word) -> B::Word {
    b.and(word, POINTER_MASK)
}

/// Test for a boxed integer in the nonnegative u32 range with a single
/// comparison. The cold path owns every other word.
pub fn generate_is_inline_u32<B: WordBuilder>(b: &mut B, word: B::Word) -> B::Predicate {
    const {
        assert!(crate::INT_MAX_INLINE >= u32::MAX as i64);
    }
    let prefix = b.and(word, !u64::from(u32::MAX));
    let expected = b.constant(box_int_bits(0) as u64);
    b.compare(WordComparison::Equal, prefix, expected)
}

#[cfg(test)]
mod tests;
