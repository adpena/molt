//! Word checks for compiler proof witnesses (HF-1029,
//! `docs/design/foundation/typed_identity_state_machines.md`, "Self-checking
//! proofs"). A proof lets later passes and codegen remove work; its witness
//! is a cheap test of exactly what the proof claims, which the checked build
//! places beside the operation that carries the proof. These generators are
//! the word-level tests every backend shares. The walker chooses which proof
//! a test witnesses and where its failure path goes.
//!
//! The boxed-word tests the witnesses also use (`generate_has_tag`,
//! `generate_is_float`, `generate_inline_int_fits`) live in
//! [`crate::boxed_word`].

use crate::word::{WordBuilder, WordComparison};

/// True iff the signed 64-bit `value` lies in `lo..=hi`: one unsigned
/// compare of `value - lo` against the span, so the test costs one
/// subtraction and one compare whatever the bounds' signs. Answers `None`
/// when the range holds every word (there is nothing to check), and for an
/// empty range, which no proof records.
pub fn generate_signed_range_holds<B: WordBuilder>(
    b: &mut B,
    value: B::Word,
    lo: i64,
    hi: i64,
) -> Option<B::Predicate> {
    if lo > hi {
        return None;
    }
    // `hi - lo` as an unsigned span: exact for every lo <= hi.
    let span = (hi as u64).wrapping_sub(lo as u64);
    let bound = span.checked_add(1)?;
    let offset = b.add_immediate(value, lo.wrapping_neg());
    let bound = b.constant(bound);
    Some(b.compare(WordComparison::UnsignedLessThan, offset, bound))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_machine::Machine;

    fn holds(value: i64, lo: i64, hi: i64) -> Option<bool> {
        let mut machine = Machine::default();
        generate_signed_range_holds(&mut machine, value as u64, lo, hi)
    }

    /// The generated test agrees with `lo <= value <= hi` at every edge,
    /// including bounds at both ends of the signed range.
    #[test]
    fn signed_range_test_matches_the_interval() {
        let edges = [
            i64::MIN,
            i64::MIN + 1,
            crate::INT_MIN_INLINE - 1,
            crate::INT_MIN_INLINE,
            -2,
            -1,
            0,
            1,
            2,
            crate::INT_MAX_INLINE,
            crate::INT_MAX_INLINE + 1,
            i64::MAX - 1,
            i64::MAX,
        ];
        for &lo in &edges {
            for &hi in &edges {
                if lo > hi || (lo == i64::MIN && hi == i64::MAX) {
                    continue;
                }
                for &value in &edges {
                    assert_eq!(
                        holds(value, lo, hi),
                        Some(lo <= value && value <= hi),
                        "value {value} in {lo}..={hi}"
                    );
                }
            }
        }
    }

    /// A range over every word needs no test, and an empty range has none.
    #[test]
    fn total_and_empty_ranges_have_no_test() {
        assert_eq!(holds(0, i64::MIN, i64::MAX), None);
        assert_eq!(holds(0, 1, 0), None);
    }
}
