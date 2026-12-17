//! An interpreting `FrameBuilder` over byte-addressed memory, shared by the
//! generator model tests. A generator runs on it exactly as a backend spells
//! it: a failed `require` abandons the fast path's effects and runs the slow
//! path, and every retain, release and cold call is recorded in order.

use std::collections::HashMap;
use std::vec;
use std::vec::Vec;

use crate::frame_record::FrameBuilder;
use crate::thread_record::RecordWordBuilder;
use crate::word::{WordBuilder, WordComparison};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Retain(u64),
    Release(u64),
    Cold,
    /// A header flag ORed in (`field_slot::FieldSlotBuilder`).
    Flag(u32),
    /// A task-construction runtime call (`task_site::TaskSiteBuilder`) and
    /// its arguments.
    Call(&'static str, Vec<u64>),
}

#[derive(Default)]
pub(crate) struct Machine {
    pub(crate) bytes: HashMap<u64, u8>,
    pub(crate) locals: Vec<u64>,
    pub(crate) events: Vec<Event>,
    pub(crate) exits: crate::frame_record::InterpretedExits,
    /// What `molt_task_new` returns (`task_site::TaskSiteBuilder`).
    pub(crate) task_new_result: u64,
}

impl Machine {
    pub(crate) fn write_bytes(&mut self, address: u64, offset: i32, value: u64, width: usize) {
        let at = address.wrapping_add_signed(offset.into());
        for byte in 0..width {
            self.bytes
                .insert(at + byte as u64, (value >> (8 * byte)) as u8);
        }
    }

    pub(crate) fn read_bytes(&self, address: u64, offset: i32, width: usize) -> u64 {
        let at = address.wrapping_add_signed(offset.into());
        (0..width).fold(0, |value, byte| {
            let bits = *self
                .bytes
                .get(&(at + byte as u64))
                .expect("generated code read memory nothing wrote");
            value | (u64::from(bits) << (8 * byte))
        })
    }

    pub(crate) fn word(&self, address: u64, offset: i32) -> u64 {
        self.read_bytes(address, offset, 8)
    }

    pub(crate) fn write_word(&mut self, address: u64, offset: i32, value: u64) {
        self.write_bytes(address, offset, value, 8);
    }

    pub(crate) fn write_u32(&mut self, address: u64, offset: i32, value: u32) {
        self.write_bytes(address, offset, value.into(), 4);
    }
}

impl WordBuilder for Machine {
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

impl crate::thread_record::RecordWordBuilder for Machine {
    fn load_word(&mut self, address: u64, offset: i32) -> u64 {
        if self.exits.failed() {
            return 0;
        }
        self.read_bytes(address, offset, 8)
    }
    fn store_word(&mut self, address: u64, offset: i32, value: u64) {
        if !self.exits.failed() {
            self.write_word(address, offset, value);
        }
    }
    fn load_shared_word(&mut self, address: u64, offset: i32) -> u64 {
        self.load_word(address, offset)
    }
}

impl crate::list_item::TargetUsizeBuilder for Machine {
    fn load_target_usize(&mut self, address: u64, offset: i32) -> u64 {
        self.load_word(address, offset)
    }

    fn store_target_usize(&mut self, address: u64, offset: i32, value: u64) {
        self.store_word(address, offset, value);
    }

    fn target_pointer_width(&self) -> crate::PointerWidth {
        crate::PointerWidth::Bits64
    }
}

impl FrameBuilder for Machine {
    type Local = usize;

    fn local(&mut self) -> usize {
        self.locals.push(0);
        self.locals.len() - 1
    }
    fn set(&mut self, local: usize, value: u64) {
        if !self.exits.failed() {
            self.locals[local] = value;
        }
    }
    fn get(&mut self, local: usize) -> u64 {
        self.locals[local]
    }
    fn load_header_u32(&mut self, pointer: u64, offset: i32) -> u64 {
        if self.exits.failed() {
            return 0;
        }
        self.read_bytes(pointer, offset, 4)
    }
    fn add(&mut self, left: u64, right: u64) -> u64 {
        left.wrapping_add(right)
    }
    fn retain(&mut self, bits: u64) {
        if !self.exits.failed() {
            self.events.push(Event::Retain(bits));
        }
    }
    fn release(&mut self, bits: u64) {
        if !self.exits.failed() {
            self.events.push(Event::Release(bits));
        }
    }
    fn enter_slow(&mut self, _code_slot: u64) -> u64 {
        unreachable!("the modeled sites push no frame")
    }
    fn exit_slow(&mut self, _base: u64) {
        unreachable!("the modeled sites pop no frame")
    }
    fn attempt_exits<E: crate::frame_record::AttemptExit<u64>>(
        &mut self,
        entry: E,
        fast: impl FnOnce(&mut Self),
        mut slow: impl FnMut(&mut Self, E),
    ) {
        self.exits.open(&entry);
        fast(self);
        if let Some(exit) = self.exits.close::<E>() {
            slow(self, exit);
        }
    }
    fn leaving<E: crate::frame_record::AttemptExit<u64>, R>(
        &mut self,
        exit: E,
        region: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.exits.enter(&exit);
        let result = region(self);
        self.exits.leave();
        result
    }
    fn require(&mut self, condition: bool) {
        if !condition {
            self.exits.fail();
        }
    }
    fn abandon(&mut self) {
        self.exits.fail();
    }
    fn dispatch(&mut self, value: u64, cases: &[u64], mut arm: impl FnMut(&mut Self, usize)) {
        if self.exits.failed() {
            return;
        }
        match cases.iter().position(|&case| case == value) {
            Some(index) => arm(self, index),
            None => self.exits.fail(),
        }
    }
    fn if_then(&mut self, condition: bool, then: impl FnOnce(&mut Self)) {
        if condition && !self.exits.failed() {
            then(self);
        }
    }
    fn counted_loop(&mut self, count: u64, descending: bool, mut body: impl FnMut(&mut Self, u64)) {
        if self.exits.failed() {
            return;
        }
        for step in 0..count {
            body(self, if descending { count - 1 - step } else { step });
        }
    }
}

/// The cancel token and async generator words the modeled runtime returns.
pub(crate) const MODEL_CANCEL_TOKEN: u64 = 0x7ff4_0000_0000_c0de;
pub(crate) const MODEL_ASYNCGEN: u64 = crate::box_ptr_bits(0x0000_0000_a5a5) as u64;

impl crate::task_site::TaskSiteBuilder for Machine {
    fn task_new(&mut self, poll: u64, frame_bytes: u64, kind: u64, function: u64) -> u64 {
        self.events.push(Event::Call(
            "task_new",
            vec![poll, frame_bytes, kind, function],
        ));
        self.task_new_result
    }
    fn cancel_token_get_current(&mut self) -> u64 {
        self.events
            .push(Event::Call("cancel_token_get_current", vec![]));
        MODEL_CANCEL_TOKEN
    }
    fn task_register_execution(&mut self, task: u64, token: u64) {
        self.events
            .push(Event::Call("task_register_execution", vec![task, token]));
    }
    fn asyncgen_new(&mut self, generator: u64) -> u64 {
        self.events
            .push(Event::Call("asyncgen_new", vec![generator]));
        MODEL_ASYNCGEN
    }
    fn int_from_i64(&mut self, raw: u64) -> u64 {
        self.events.push(Event::Call("int_from_i64", vec![raw]));
        MODEL_BIG_INT
    }
}

/// The heap integer the modeled runtime mints for a raw value outside the
/// inline range.
pub(crate) const MODEL_BIG_INT: u64 = crate::box_ptr_bits(0x0000_0000_b161) as u64;
