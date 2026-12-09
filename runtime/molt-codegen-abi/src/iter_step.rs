//! One builder-parametric generator for a compiled sequence-iterator step: an
//! `IterNextUnboxed` whose iterator no type proves (call_anatomy.md 4.5a,
//! "Sequence iterator steps"). The meaning lives here once (G1); a backend
//! places it as a site helper, as it places the list item read.
//!
//! ```text
//!   attempt {
//!     require is_ptr(it); p = unbox_ptr(it); require type_id(p) == ITER
//!     t = load [p + ITER_TARGET_OFFSET]; require is_ptr(t); q = unbox_ptr(t)
//!     i = load [p + ITER_INDEX_OFFSET]          ; ITER_EXHAUSTED is u64::MAX
//!     LIST, LIST_INT: len, data = the MoltVec of q; if i <u len:
//!                     LIST: item = load [data + 8i], retained
//!                     LIST_INT: item = box_inline_int(load [data + 8i])
//!     TUPLE:          len, data = the tuple storage of q; if i <u len:
//!                     item = load [data + 8i], retained
//!     RANGE:          start, stop, step = the three words of q; if all are
//!                     inline ints, step == 1, i <u 2^47 and start + i <s stop:
//!                     item = box_inline_int(start + i)
//!     require an item was admitted
//!     store [p + ITER_INDEX_OFFSET] = i + 1; store [out] = item
//!     done = False
//!   } else {
//!     done = cold()                             ; molt_iter_next_unboxed
//!   }
//! ```
//!
//! Global invariants (the 2026-11-28 design, cited as G1-G7):
//!
//! 1. G1, one meaning: the inline step exists only here. The runtime's
//!    `sequence_iterator_next` stays the authority for every case this body
//!    does not admit, and for every exhaustion.
//! 2. G2: the fast path admits exactly the runtime's sequence-iterator kinds
//!    that `native_step` serves first (`TYPE_ID_ITER` over LIST, LIST_INT,
//!    TUPLE or RANGE), and yields the item and next index that
//!    `sequence_iterator_next` yields. Hash iterators share `TYPE_ID_ITER`, but
//!    their target is a dict, set or view, which no admitted kind matches.
//! 3. G3: exhaustion is never inline. `i == len`, an exhausted iterator (a
//!    None target or `ITER_EXHAUSTED`) and an empty range take `cold`, which
//!    releases the target exactly once.
//! 4. G4: the iterator and range payload offsets have one home, below; the
//!    runtime's accessors read through them.
//! 5. G5: under the GIL nothing between the length load and the element load
//!    runs Python code (list_item invariant 3). A free-threaded build emits
//!    only `cold`.
//! 6. G6: a range item is an inline int by construction: `start <= start + i
//!    < stop` with both bounds inline. Any other step takes `cold`.
//! 7. G7: the iterator is borrowed; the item written to `out` is owned.

use crate::boxed_word::{
    BoxTag, generate_box_inline_int, generate_has_tag, generate_unbox_inline_int,
};
use crate::frame_record::FrameBuilder;
use crate::list_item::ListLocking;
use crate::word::WordComparison;
use crate::{
    HEADER_TYPE_ID_OFFSET, INLINE_INT_LIMIT, LIST_OBJECT_STORAGE_OFFSET, LIST_STORAGE_DATA_OFFSET,
    LIST_STORAGE_LEN_OFFSET, SEQUENCE_STORAGE_WORD_SHIFT, TUPLE_STORAGE_ITEMS_OFFSET,
    TUPLE_STORAGE_LEN_OFFSET, TYPE_ID_ITER, TYPE_ID_LIST, TYPE_ID_LIST_INT, TYPE_ID_RANGE,
    TYPE_ID_TUPLE, box_int_bits,
};

/// `TYPE_ID_ITER` payload: the target's boxed word, None once exhausted (G4).
pub const ITER_TARGET_OFFSET: i32 = 0;
/// `TYPE_ID_ITER` payload: the next index, a `usize`; `ITER_EXHAUSTED` is MAX.
pub const ITER_INDEX_OFFSET: i32 = 8;
/// `TYPE_ID_RANGE` payload: start, stop and step as boxed words (G4).
pub const RANGE_START_OFFSET: i32 = 0;
pub const RANGE_STOP_OFFSET: i32 = 8;
pub const RANGE_STEP_OFFSET: i32 = 16;

/// The word an advanced step answers: `False`, "not done".
const NOT_DONE: u64 = crate::box_bool_bits(0) as u64;
/// Flips the sign bit, so an unsigned compare orders signed words.
const SIGN_FLIP: i64 = i64::MIN;

fn compare_immediate<B: FrameBuilder>(
    b: &mut B,
    comparison: WordComparison,
    value: B::Word,
    immediate: u64,
) -> B::Predicate {
    let immediate = b.constant(immediate);
    b.compare(comparison, value, immediate)
}

fn set_one<B: FrameBuilder>(b: &mut B, flag: B::Local) {
    let one = b.constant(1);
    b.set(flag, one);
}

/// One step of a borrowed iterator, writing one owned item to `out` and
/// answering the runtime entry's `done` word (G7).
///
/// Requires: `iterator` is a borrowed boxed word; `out` is the address of one
/// writable word that no Python code reads until this returns.
/// Ensures: on the fast path the item is the one `sequence_iterator_next`
/// would produce, the iterator's index advanced by one, `out` holds the owned
/// item and the result is the `False` word (G2); otherwise the result and
/// `out` are exactly what `cold` produced (G3), and the fast path changed
/// nothing. Under `ListLocking::FreeThreaded` only `cold` is emitted (G5).
/// Raises: nothing on the fast path; `cold` may leave an exception pending
/// and answer the `None` word.
pub fn generate_iter_step<B: FrameBuilder>(
    b: &mut B,
    iterator: B::Word,
    out: B::Word,
    locking: ListLocking,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    if locking == ListLocking::FreeThreaded {
        return cold(b);
    }
    let done = b.local();
    b.attempt(
        |b| {
            let item = step_sequence_item(b, iterator);
            b.store_word(out, 0, item);
            let not_done = b.constant(NOT_DONE);
            b.set(done, not_done);
        },
        |b| {
            let word = cold(b);
            b.set(done, word);
        },
    );
    b.get(done)
}

/// Inside `attempt`: one inline step of a sequence iterator. Requires an
/// admitted kind with an item at the iterator's index (else it has branched
/// to the attempt's miss with nothing stored), advances the index and answers
/// the owned item (G2, G3, G6, G7). The tee reader's leading pull shares it
/// (`tee_step`).
pub(crate) fn step_sequence_item<B: FrameBuilder>(b: &mut B, iterator: B::Word) -> B::Word {
    let (pointer, target, index) = admit_sequence_iterator(b, iterator);
    let kind = b.load_header_u32(target, HEADER_TYPE_ID_OFFSET);
    let kind_is = |b: &mut B, type_id: u32| {
        compare_immediate(b, WordComparison::Equal, kind, u64::from(type_id))
    };
    let [item, admitted] = [(); 2].map(|()| b.local());
    let zero = b.constant(0);
    b.set(admitted, zero);
    // Admit the kind before any storage load: only a list's payload
    // word is a MoltVec pointer, and only a tuple keeps items inline.
    let is_list = kind_is(b, TYPE_ID_LIST);
    let is_list_int = kind_is(b, TYPE_ID_LIST_INT);
    let is_tuple = kind_is(b, TYPE_ID_TUPLE);
    let is_range = kind_is(b, TYPE_ID_RANGE);
    let element = |b: &mut B, len: B::Word, data: B::Word, boxed: bool| {
        let in_bounds = b.compare(WordComparison::UnsignedLessThan, index, len);
        b.if_then(in_bounds, |b| {
            let offset = b.shift_left(index, SEQUENCE_STORAGE_WORD_SHIFT);
            let slot = b.add(data, offset);
            let word = b.load_word(slot, 0);
            let value = if boxed {
                b.retain(word);
                word
            } else {
                // A compact int list holds only inline ints.
                generate_box_inline_int(b, word)
            };
            b.set(item, value);
            set_one(b, admitted);
        });
    };
    for (is_kind, boxed) in [(is_list, true), (is_list_int, false)] {
        b.if_then(is_kind, |b| {
            let storage = b.load_word(target, LIST_OBJECT_STORAGE_OFFSET);
            let len = b.load_word(storage, LIST_STORAGE_LEN_OFFSET);
            let data = b.load_word(storage, LIST_STORAGE_DATA_OFFSET);
            element(b, len, data, boxed);
        });
    }
    b.if_then(is_tuple, |b| {
        let len = b.load_word(target, TUPLE_STORAGE_LEN_OFFSET);
        let data = b.add_immediate(target, i64::from(TUPLE_STORAGE_ITEMS_OFFSET));
        element(b, len, data, true);
    });
    b.if_then(is_range, |b| {
        let value = b.local();
        let admit = unit_range_item(b, target, index, value);
        b.if_then(admit, |b| {
            let raw = b.get(value);
            let word = generate_box_inline_int(b, raw);
            b.set(item, word);
            set_one(b, admitted);
        });
    });
    let admitted = b.get(admitted);
    let admitted = compare_immediate(b, WordComparison::NotEqual, admitted, 0);
    b.require(admitted);
    let next = b.add_immediate(index, 1);
    b.store_word(pointer, ITER_INDEX_OFFSET, next);
    b.get(item)
}

/// Inside `attempt`: require a `TYPE_ID_ITER` whose target is a heap object,
/// and answer the iterator's pointer, its target's pointer and its index; a
/// failed test has branched to `cold` (G2, G3: an exhausted iterator's None
/// target fails here).
fn admit_sequence_iterator<B: FrameBuilder>(
    b: &mut B,
    iterator: B::Word,
) -> (B::Word, B::Word, B::Word) {
    let is_ptr = generate_has_tag(b, iterator, BoxTag::Ptr);
    b.require(is_ptr);
    let pointer = crate::boxed_word::generate_ptr_payload(b, iterator);
    let kind = b.load_header_u32(pointer, HEADER_TYPE_ID_OFFSET);
    let is_iter = compare_immediate(b, WordComparison::Equal, kind, u64::from(TYPE_ID_ITER));
    b.require(is_iter);
    let target = b.load_word(pointer, ITER_TARGET_OFFSET);
    let target_is_ptr = generate_has_tag(b, target, BoxTag::Ptr);
    b.require(target_is_ptr);
    let target = crate::boxed_word::generate_ptr_payload(b, target);
    let index = b.load_word(pointer, ITER_INDEX_OFFSET);
    (pointer, target, index)
}

/// The admission of a unit range's item at `index`: true when the range's
/// three words are inline ints, its step is 1, `index` is below 2^47 (so an
/// exhausted index fails) and `start + index <s stop`. The item's raw value is
/// set in `value` either way; it is meaningful only where the answer holds
/// (G3, G6). Loads only the range's own payload.
fn unit_range_item<B: FrameBuilder>(
    b: &mut B,
    target: B::Word,
    index: B::Word,
    value: B::Local,
) -> B::Predicate {
    let start = b.load_word(target, RANGE_START_OFFSET);
    let stop = b.load_word(target, RANGE_STOP_OFFSET);
    let step = b.load_word(target, RANGE_STEP_OFFSET);
    let unit_step = compare_immediate(b, WordComparison::Equal, step, box_int_bits(1) as u64);
    let start_int = generate_has_tag(b, start, BoxTag::Int);
    let stop_int = generate_has_tag(b, stop, BoxTag::Int);
    let index_small = compare_immediate(
        b,
        WordComparison::UnsignedLessThan,
        index,
        INLINE_INT_LIMIT as u64,
    );
    let start = generate_unbox_inline_int(b, start);
    let stop = generate_unbox_inline_int(b, stop);
    let item = b.add(start, index);
    b.set(value, item);
    let item_ordered = b.add_immediate(item, SIGN_FLIP);
    let stop_ordered = b.add_immediate(stop, SIGN_FLIP);
    let below_stop = b.compare(WordComparison::UnsignedLessThan, item_ordered, stop_ordered);
    let words = b.both(unit_step, start_int);
    let words = b.both(words, stop_int);
    let bounded = b.both(index_small, below_stop);
    b.both(words, bounded)
}

#[cfg(test)]
mod tests;
