//! The tee step runs on the interpreting builder over byte-addressed memory
//! that holds a real reader, block and range iterator laid out by the
//! runtime's own types. The oracle is `tee_next`'s rule written directly: a
//! value another reader pulled is shared; the leading reader pulls the
//! source's next item into the block; everything else is the runtime's.

use super::*;
use crate::iter_step::{
    ITER_INDEX_OFFSET, ITER_TARGET_OFFSET, RANGE_START_OFFSET, RANGE_STEP_OFFSET, RANGE_STOP_OFFSET,
};
use crate::test_machine::{Event, Machine};
use crate::{HEADER_TYPE_ID_OFFSET, QNAN, TAG_PTR, TYPE_ID_ITER, TYPE_ID_RANGE, box_int_bits};

const READER: u64 = 0x1_0000;
const BLOCK: u64 = 0x2_0000;
const ITER: u64 = 0x3_0000;
const RANGE: u64 = 0x4_0000;
const COLD: u64 = 0xC01D;
const SHARED: u64 = 0x7ffc_0000_00a0_0000;

fn boxed(address: u64) -> u64 {
    QNAN | TAG_PTR | address
}

fn int(value: i64) -> u64 {
    box_int_bits(value) as u64
}

/// A reader at `index` in a block holding `len` values (each `SHARED`),
/// whose source is a sequence iterator over `range(start, stop)` at `next`.
fn reader(index: u64, len: u64, running: u64, start: i64, stop: i64, next: u64) -> Machine {
    let mut m = Machine::default();
    m.write_word(READER, CURSOR_BLOCK_OFFSET, boxed(BLOCK));
    m.write_word(READER, CURSOR_INDEX_OFFSET, index);
    m.write_word(BLOCK, BLOCK_ITERATOR_OFFSET, boxed(ITER));
    for at in 0..len {
        m.write_word(BLOCK, BLOCK_VALUES_OFFSET + 8 * at as i32, SHARED);
    }
    m.write_word(BLOCK, BLOCK_LEN_OFFSET, len);
    m.write_word(BLOCK, BLOCK_RUNNING_OFFSET, running);
    m.write_u32(ITER, HEADER_TYPE_ID_OFFSET, TYPE_ID_ITER);
    m.write_word(ITER, ITER_TARGET_OFFSET, boxed(RANGE));
    m.write_word(ITER, ITER_INDEX_OFFSET, next);
    m.write_u32(RANGE, HEADER_TYPE_ID_OFFSET, TYPE_ID_RANGE);
    m.write_word(RANGE, RANGE_START_OFFSET, int(start));
    m.write_word(RANGE, RANGE_STOP_OFFSET, int(stop));
    m.write_word(RANGE, RANGE_STEP_OFFSET, int(1));
    m
}

impl Machine {
    fn next(&mut self, locking: ListLocking) -> u64 {
        generate_tee_next(self, boxed(READER), locking, |m| {
            m.events.push(Event::Cold);
            COLD
        })
    }

    fn word(&self, base: u64, offset: i32) -> u64 {
        self.read_bytes(base, offset, 8)
    }

    /// (reader index, block length, source index)
    fn state(&self) -> (u64, u64, u64) {
        (
            self.word(READER, CURSOR_INDEX_OFFSET),
            self.word(BLOCK, BLOCK_LEN_OFFSET),
            self.word(ITER, ITER_INDEX_OFFSET),
        )
    }
}

#[test]
fn a_trailing_reader_shares_the_value_its_peer_pulled() {
    let mut m = reader(1, 3, 0, 0, 10, 3);
    assert_eq!(m.next(ListLocking::Gil), SHARED);
    assert_eq!(m.state(), (2, 3, 3), "only this reader advances");
    assert_eq!(m.events, [Event::Retain(SHARED)]);
}

#[test]
fn the_leading_reader_pulls_the_sources_next_item_into_the_block() {
    let mut m = reader(3, 3, 0, 100, 200, 3);
    let item = int(103);
    assert_eq!(m.next(ListLocking::Gil), item);
    assert_eq!(m.state(), (4, 4, 4));
    assert_eq!(m.word(BLOCK, BLOCK_VALUES_OFFSET + 8 * 3), item);
    // The block owns one reference and the caller another.
    assert_eq!(m.events, [Event::Retain(item)]);
}

#[test]
fn every_state_the_inline_step_does_not_own_goes_to_the_runtime() {
    let full = TEE_BLOCK_CAPACITY as u64;
    for (name, mut m) in [
        // A full block: the runtime links the next one.
        ("full block", reader(full, full, 0, 0, 1000, full)),
        // A pull in progress: the runtime raises the re-entrancy error.
        ("running", reader(2, 2, 1, 0, 10, 2)),
        // The source is exhausted: the runtime raises StopIteration.
        ("exhausted source", reader(4, 4, 0, 0, 4, 4)),
        // No state `tee_next` leaves.
        ("cursor past length", reader(5, 3, 0, 0, 10, 3)),
    ] {
        let before = m.state();
        assert_eq!(m.next(ListLocking::Gil), COLD, "{name}");
        assert_eq!(m.state(), before, "{name}: the fast path changed nothing");
        assert_eq!(m.events, [Event::Cold], "{name}");
    }
}

#[test]
fn a_free_threaded_build_takes_the_runtime_step() {
    let mut m = reader(0, 1, 0, 0, 10, 1);
    assert_eq!(m.next(ListLocking::FreeThreaded), COLD);
    assert_eq!(m.state(), (0, 1, 1));
}

#[test]
fn the_layout_is_the_types() {
    assert_eq!(CURSOR_BLOCK_OFFSET, 0);
    assert_eq!(CURSOR_INDEX_OFFSET, 8);
    assert_eq!(BLOCK_ITERATOR_OFFSET, 0);
    assert_eq!(BLOCK_VALUES_OFFSET, 16);
    assert_eq!(BLOCK_LEN_OFFSET, 16 + 8 * TEE_BLOCK_CAPACITY as i32);
    assert_eq!(BLOCK_RUNNING_OFFSET, BLOCK_LEN_OFFSET + 8);
}
