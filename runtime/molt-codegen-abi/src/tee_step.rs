//! The layout of `itertools.tee` readers and their shared cache blocks, and
//! one builder-parametric generator for `next(reader)` on a reader the
//! compiler proved (call_anatomy.md 4.5a, "Tee readers").
//!
//! The runtime (`molt-runtime-itertools`) allocates, steps, traverses and
//! retires these objects through the generated cursor and block layouts.
//!
//! ```text
//!   attempt {
//!     p = unbox_ptr(reader); q = unbox_ptr(load [p + CURSOR_BLOCK]) (required)
//!     i = load [p + CURSOR_INDEX]; len = load [q + BLOCK_LEN]
//!     if i <u len:                    the value another reader pulled
//!       item = load [q + BLOCK_VALUES + word_bytes * i], retained
//!     else:                           this reader leads
//!       require i <u TEE_BLOCK_CAPACITY      (a full block links the next)
//!       require load [q + BLOCK_RUNNING] == 0 (re-entrancy refuses)
//!       item = the shared sequence step of load [q + BLOCK_ITERATOR]
//!       store [q + BLOCK_VALUES + word_bytes * i] = item (the block's reference)
//!       retain item (the caller's); store [q + BLOCK_LEN] = i + 1
//!     store [p + CURSOR_INDEX] = i + 1
//!   } else {
//!     item = cold()                         ; next(reader): tee_next
//!   }
//! ```
//!
//! Invariants:
//!
//! 1. T1, one meaning: the runtime's `tee_next` stays the authority for every
//!    case this body does not admit: a block end, a non-sequence source,
//!    source exhaustion and re-entrancy. The inline body yields exactly the
//!    item and the cursor, block length and value slot `tee_next` yields.
//! 2. T2, re-entrancy: the leading pull runs only while the block's `running`
//!    flag is clear, as `tee_next` refuses a re-entrant pull. The shared
//!    sequence step runs no Python code, so the inline pull never sets it.
//! 3. T3, threading: under the GIL nothing between the loads and the stores
//!    runs Python code. A free-threaded build emits only `cold`: the block is
//!    shared by every reader, and an inline pull would need the block's
//!    per-object lock (or a biased refcount on its slots) that `tee_next`
//!    takes.
//! 4. T4: the reader is borrowed; the answered item is owned.

use crate::boxed_word::{BoxTag, generate_has_tag};
use crate::iter_step::step_sequence_item;
use crate::list_item::{ListLocking, TargetUsizeBuilder};
use crate::word::WordComparison;

use crate::{
    SEQUENCE_STORAGE_WORD_BYTES, TEE_BLOCK_CAPACITY, TEE_BLOCK_ITERATOR_OFFSET,
    TEE_BLOCK_LEN_OFFSET, TEE_BLOCK_RUNNING_OFFSET, TEE_BLOCK_VALUES_OFFSET,
    TEE_CURSOR_BLOCK_OFFSET, TEE_CURSOR_INDEX_OFFSET, TeeBlock, TeePullState,
};

impl TeeBlock {
    /// Takes one owned iterator reference.
    pub fn new(iterator_bits: u64) -> Self {
        Self {
            iterator_bits,
            next_bits: 0,
            values: [0; TEE_BLOCK_CAPACITY],
            len: 0,
            running: TeePullState::Idle,
        }
    }
}

/// `next(reader)` on a proven tee reader, as an owned word: the inline step
/// (module docs), whose miss calls `cold`, the runtime's `next`.
///
/// Requires: `reader` is a borrowed tee reader (the compiler proved it).
/// Raises: nothing on the fast path; `cold` may leave an exception pending
/// (StopIteration on exhaustion) and answer the `None` word.
pub fn generate_tee_next<B: TargetUsizeBuilder>(
    b: &mut B,
    reader: B::Word,
    locking: ListLocking,
    cold: impl FnOnce(&mut B) -> B::Word,
) -> B::Word {
    if locking == ListLocking::FreeThreaded {
        return cold(b);
    }
    let result = b.local();
    b.attempt(
        |b| {
            let is_ptr = generate_has_tag(b, reader, BoxTag::Ptr);
            b.require(is_ptr);
            let cursor = crate::boxed_word::generate_ptr_payload(b, reader);
            let block = b.load_word(cursor, TEE_CURSOR_BLOCK_OFFSET);
            let block_is_ptr = generate_has_tag(b, block, BoxTag::Ptr);
            b.require(block_is_ptr);
            let block = crate::boxed_word::generate_ptr_payload(b, block);
            let index = b.load_word(cursor, TEE_CURSOR_INDEX_OFFSET);
            let len = b.load_word(block, TEE_BLOCK_LEN_OFFSET);
            // A cursor past its block's length is no state `tee_next`
            // leaves; refuse it before any effect.
            let bound = b.add_immediate(len, 1);
            let within = b.compare(WordComparison::UnsignedLessThan, index, bound);
            b.require(within);
            let offset = b.shift_left(index, SEQUENCE_STORAGE_WORD_BYTES.trailing_zeros());
            let slot = b.add(block, offset);
            let hit = b.compare(WordComparison::UnsignedLessThan, index, len);
            let lead = b.compare(WordComparison::Equal, index, len);
            b.if_then(hit, |b| {
                let item = b.load_word(slot, TEE_BLOCK_VALUES_OFFSET);
                b.retain(item);
                b.set(result, item);
            });
            b.if_then(lead, |b| {
                let capacity = b.constant(TEE_BLOCK_CAPACITY as u64);
                let room = b.compare(WordComparison::UnsignedLessThan, index, capacity);
                b.require(room);
                let running = b.load_word(block, TEE_BLOCK_RUNNING_OFFSET);
                let idle = b.constant(TeePullState::Idle as u64);
                let idle = b.compare(WordComparison::Equal, running, idle);
                b.require(idle);
                let source = b.load_word(block, TEE_BLOCK_ITERATOR_OFFSET);
                let item = step_sequence_item(b, source);
                b.store_word(slot, TEE_BLOCK_VALUES_OFFSET, item);
                b.retain(item);
                let grown = b.add_immediate(index, 1);
                b.store_word(block, TEE_BLOCK_LEN_OFFSET, grown);
                b.set(result, item);
            });
            let next = b.add_immediate(index, 1);
            b.store_word(cursor, TEE_CURSOR_INDEX_OFFSET, next);
        },
        |b| {
            let item = cold(b);
            b.set(result, item);
        },
    );
    b.get(result)
}

#[cfg(test)]
mod tests;
