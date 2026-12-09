//! The step runs on the interpreting builder over byte-addressed memory that
//! holds real iterator, list, tuple and range payloads. The oracle is the
//! sequence iterator's rule written directly from Python: the item at the
//! iterator's index while the index is in range, else the runtime's step
//! (exhaustion, a refused kind or an unusual state).

use super::*;
use crate::test_machine::{Event, Machine};
use crate::{
    HEADER_TYPE_ID_OFFSET, LIST_STORAGE_DATA_OFFSET, LIST_STORAGE_LEN_OFFSET,
    TUPLE_STORAGE_ITEMS_OFFSET, TUPLE_STORAGE_LEN_OFFSET, TYPE_ID_DICT, TYPE_ID_ITER, TYPE_ID_LIST,
    TYPE_ID_LIST_BOOL, TYPE_ID_LIST_INT, TYPE_ID_RANGE, TYPE_ID_TUPLE, box_int_bits,
};

const ITER: u64 = 0x1_0000;
const TARGET: u64 = 0x2_0000;
const STORAGE: u64 = 0x3_0000;
const DATA: u64 = 0x4_0000;
const OUT: u64 = 0x5_0000;
const COLD: u64 = 0xC01D;
const UNTOUCHED: u64 = 0xDEAD;

const OBJECTS: [u64; 3] = [
    crate::box_ptr_bits(0x0000_00a0_0000) as u64,
    crate::box_ptr_bits(0x0000_00b0_0000) as u64,
    crate::box_ptr_bits(0x0000_00c0_0000) as u64,
];

fn boxed(address: u64) -> u64 {
    crate::box_ptr_bits(address) as u64
}

fn int(value: i64) -> u64 {
    box_int_bits(value) as u64
}

/// An iterator at `ITER` over the target at `TARGET`, at `index`.
fn iterator(target_type: u32, index: u64) -> Machine {
    let mut m = Machine::default();
    m.write_u32(ITER, HEADER_TYPE_ID_OFFSET, TYPE_ID_ITER);
    m.write_word(ITER, ITER_TARGET_OFFSET, boxed(TARGET));
    m.write_word(ITER, ITER_INDEX_OFFSET, index);
    m.write_u32(TARGET, HEADER_TYPE_ID_OFFSET, target_type);
    m.write_word(OUT, 0, UNTOUCHED);
    m
}

fn list(target_type: u32, elements: &[u64], index: u64) -> Machine {
    let mut m = iterator(target_type, index);
    m.write_word(TARGET, 0, STORAGE);
    m.write_word(STORAGE, LIST_STORAGE_DATA_OFFSET, DATA);
    m.write_word(STORAGE, LIST_STORAGE_LEN_OFFSET, elements.len() as u64);
    for (at, &element) in elements.iter().enumerate() {
        m.write_word(DATA, 8 * at as i32, element);
    }
    m
}

fn tuple(items: &[u64], index: u64) -> Machine {
    let mut m = iterator(TYPE_ID_TUPLE, index);
    m.write_word(TARGET, TUPLE_STORAGE_LEN_OFFSET, items.len() as u64);
    for (at, &item) in items.iter().enumerate() {
        m.write_word(TARGET, TUPLE_STORAGE_ITEMS_OFFSET + 8 * at as i32, item);
    }
    m
}

fn range(start: u64, stop: u64, step: u64, index: u64) -> Machine {
    let mut m = iterator(TYPE_ID_RANGE, index);
    m.write_word(TARGET, RANGE_START_OFFSET, start);
    m.write_word(TARGET, RANGE_STOP_OFFSET, stop);
    m.write_word(TARGET, RANGE_STEP_OFFSET, step);
    m
}

impl Machine {
    fn step(&mut self) -> u64 {
        generate_iter_step(self, boxed(ITER), OUT, ListLocking::Gil, |m| {
            m.events.push(Event::Cold);
            COLD
        })
    }

    fn index(&self) -> u64 {
        self.read_bytes(ITER, ITER_INDEX_OFFSET, 8)
    }

    fn out(&self) -> u64 {
        self.read_bytes(OUT, 0, 8)
    }
}

/// Assert one advanced step: the item, the next index and the events.
fn assert_advanced(m: &mut Machine, item: u64, index: u64, events: &[Event]) {
    assert_eq!(
        m.step(),
        crate::box_bool_bits(0) as u64,
        "an advanced step is not done"
    );
    assert_eq!(
        (m.out(), m.index(), &m.events[..]),
        (item, index + 1, events)
    );
}

/// Assert the runtime owns the step and the fast path changed nothing.
fn assert_cold(m: &mut Machine, index: u64) {
    assert_eq!(m.step(), COLD);
    assert_eq!(
        (m.out(), m.index(), &m.events[..]),
        (UNTOUCHED, index, &[Event::Cold][..])
    );
}

#[test]
fn a_list_iterator_yields_each_element_retained_then_leaves_exhaustion_to_the_runtime() {
    for index in 0..OBJECTS.len() as u64 {
        let mut m = list(TYPE_ID_LIST, &OBJECTS, index);
        let item = OBJECTS[index as usize];
        assert_advanced(&mut m, item, index, &[Event::Retain(item)]);
    }
    assert_cold(&mut list(TYPE_ID_LIST, &OBJECTS, 3), 3);
    assert_cold(&mut list(TYPE_ID_LIST, &[], 0), 0);
    // An exhausted iterator keeps the sentinel index.
    assert_cold(&mut list(TYPE_ID_LIST, &OBJECTS, u64::MAX), u64::MAX);
}

#[test]
fn a_compact_int_list_and_a_tuple_step_inline() {
    let mut m = list(TYPE_ID_LIST_INT, &[7, (-3i64) as u64], 1);
    assert_advanced(&mut m, int(-3), 1, &[]);
    let mut m = tuple(&OBJECTS, 2);
    assert_advanced(&mut m, OBJECTS[2], 2, &[Event::Retain(OBJECTS[2])]);
    assert_cold(&mut tuple(&OBJECTS, 3), 3);
}

/// Python's rule for `range(start, stop)`: the item `start + index` while it
/// is below `stop`.
#[test]
fn a_unit_range_matches_pythons_rule_on_every_edge() {
    let limit = crate::INT_MAX_INLINE;
    for (start, stop) in [
        (0, 3),
        (-5, -2),
        (5, 5),
        (5, 0),
        (-limit, limit),
        (limit - 2, limit),
    ] {
        for index in 0..4u64 {
            let mut m = range(int(start), int(stop), int(1), index);
            let item = start + index as i64;
            if item < stop {
                assert_advanced(&mut m, int(item), index, &[]);
            } else {
                assert_cold(&mut m, index);
            }
        }
    }
}

#[test]
fn other_steps_bounds_and_exhaustion_take_the_runtime() {
    assert_cold(&mut range(int(0), int(10), int(2), 0), 0);
    assert_cold(&mut range(int(10), int(0), int(-1), 0), 0);
    assert_cold(&mut range(boxed(0x9_0000), int(10), int(1), 0), 0);
    assert_cold(&mut range(int(0), boxed(0x9_0000), int(1), 0), 0);
    assert_cold(&mut range(int(0), int(10), int(1), u64::MAX), u64::MAX);
}

#[test]
fn every_other_iterator_or_target_takes_the_runtime() {
    // A hash iterator shares the iterator type id; its target is a dict.
    assert_cold(&mut iterator(TYPE_ID_DICT, 0), 0);
    // Compact bool lists are the runtime's.
    assert_cold(&mut list(TYPE_ID_LIST_BOOL, &[1], 0), 0);
    // An exhausted iterator released its target.
    let mut m = list(TYPE_ID_LIST, &OBJECTS, 0);
    m.write_word(ITER, ITER_TARGET_OFFSET, crate::box_none_bits() as u64);
    assert_cold(&mut m, 0);
    // Not an iterator object, and not a pointer at all.
    let mut m = list(TYPE_ID_LIST, &OBJECTS, 0);
    m.write_u32(ITER, HEADER_TYPE_ID_OFFSET, TYPE_ID_LIST);
    assert_cold(&mut m, 0);
    let mut m = list(TYPE_ID_LIST, &OBJECTS, 0);
    let word = generate_iter_step(&mut m, int(4), OUT, ListLocking::Gil, |m| {
        m.events.push(Event::Cold);
        COLD
    });
    assert_eq!((word, &m.events[..]), (COLD, &[Event::Cold][..]));
}

#[test]
fn a_free_threaded_build_emits_only_the_runtime_step() {
    let mut m = list(TYPE_ID_LIST, &OBJECTS, 0);
    let word = generate_iter_step(&mut m, boxed(ITER), OUT, ListLocking::FreeThreaded, |m| {
        m.events.push(Event::Cold);
        COLD
    });
    assert_eq!(
        (word, m.index(), &m.events[..]),
        (COLD, 0, &[Event::Cold][..])
    );
}
