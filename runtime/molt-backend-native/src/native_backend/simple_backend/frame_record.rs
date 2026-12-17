//! Cranelift's spelling of the shared frame-record generators
//! (`molt_codegen_abi::frame_record`): a synchronous function pushes and pops
//! its own frame record inline.

use super::*;
use crate::codegen_ssa::frame::{self, FrameBody, FramePlacement};
use molt_codegen_abi::frame_record::{AttemptExit, FrameBuilder, FrameProbe};
use molt_codegen_abi::inline_refcount::RefcountOperation;
use molt_codegen_abi::list_item::TargetUsizeBuilder;
use molt_codegen_abi::thread_record::RecordWordBuilder;
use molt_codegen_abi::word::{WordBuilder, WordComparison};
use molt_ir::frame_entry::FrameEntryKind;

/// What one function's frame transitions call off their inline paths.
#[derive(Clone, Copy)]
pub(crate) struct NativeFrameSites {
    pub(crate) retain: NativeRefcountSite,
    pub(crate) release: NativeRefcountSite,
    /// `molt_frame_record_enter`.
    pub(crate) enter: FuncRef,
    /// `molt_frame_record_exit`.
    pub(crate) exit: FuncRef,
}

/// Cranelift's spelling of the shared control and word primitives, inline in
/// the function being compiled. The method site generators reuse it
/// (`method_site.rs`).
pub(crate) struct NativeFrameBuilder<'a, 'b> {
    pub(crate) words: NativeWords<'a, 'b>,
    pub(crate) sites: NativeFrameSites,
    /// Each open `attempt`, innermost last.
    pub(crate) attempts: Vec<NativeAttempt>,
    /// Set only for a task construction (`task_site.rs`).
    pub(crate) tasks: Option<NativeTaskSites>,
}

impl<'a, 'b> WordBuilder for NativeFrameBuilder<'a, 'b> {
    molt_codegen_abi::forward_word_builder!(words: NativeWords<'a, 'b>);
}

impl RecordWordBuilder for NativeFrameBuilder<'_, '_> {
    fn load_word(&mut self, address: Value, offset: i32) -> Value {
        self.words.load_word(address, offset)
    }
    fn store_word(&mut self, address: Value, offset: i32, value: Value) {
        self.words.store_word(address, offset, value)
    }
    fn load_shared_word(&mut self, address: Value, offset: i32) -> Value {
        self.words.load_shared_word(address, offset)
    }
}

impl TargetUsizeBuilder for NativeFrameBuilder<'_, '_> {
    fn load_target_usize(&mut self, address: Value, offset: i32) -> Value {
        self.load_word(address, offset)
    }

    fn store_target_usize(&mut self, address: Value, offset: i32, value: Value) {
        self.store_word(address, offset, value);
    }

    fn target_pointer_width(&self) -> molt_codegen_abi::PointerWidth {
        molt_codegen_abi::PointerWidth::Bits64
    }
}

pub(crate) fn emit_frame_probe(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    thread: Value,
    function: Value,
    code: Value,
    probe: FrameProbe,
) -> Value {
    let mut b = NativeFrameBuilder {
        words: NativeWords { builder },
        sites,
        attempts: Vec::new(),
        tasks: None,
    };
    molt_codegen_abi::frame_record::generate_frame_probe(&mut b, thread, function, code, probe)
}

/// One open `attempt`: the cold block of each exit some `require` took,
/// made on first use, and the exit in force with its words, innermost last.
pub(crate) struct NativeAttempt {
    arity: &'static [usize],
    exits: Vec<Option<Block>>,
    in_force: Vec<(usize, Vec<Value>)>,
}

fn exit_words<E: AttemptExit<Value>>(exit: &E) -> (usize, Vec<Value>) {
    let index = exit.index();
    (
        index,
        (0..E::ARITY[index]).map(|slot| exit.word(slot)).collect(),
    )
}

/// The one Cranelift spelling of `FrameBuilder::attempt_exits`, for every
/// builder that wraps a `NativeFrameBuilder` (`frames` reaches it).
pub(crate) fn native_attempt_exits<'a, 'b, S, E: AttemptExit<Value>>(
    s: &mut S,
    frames: for<'s> fn(&'s mut S) -> &'s mut NativeFrameBuilder<'a, 'b>,
    entry: E,
    fast: impl FnOnce(&mut S),
    mut slow: impl FnMut(&mut S, E),
) {
    frames(s).attempts.push(NativeAttempt {
        arity: E::ARITY,
        exits: vec![None; E::ARITY.len()],
        in_force: vec![exit_words(&entry)],
    });
    fast(s);
    let attempt = frames(s).attempts.pop().expect("attempt closed twice");
    let done = frames(s).words.builder.create_block();
    frames(s).words.builder.ins().jump(done, &[]);
    // Every block `slow` makes is cold, not only the exits: Cranelift lays
    // out the rest in creation order, so an unmarked miss block would sit
    // between the fast path and `done`.
    let first_slow = frames(s).words.builder.func.dfg.num_blocks();
    // Every `require` of the fast path has branched to its exit by now.
    for (index, exit) in attempt.exits.into_iter().enumerate() {
        let Some(exit) = exit else { continue };
        frames(s).enter_block(exit);
        let words = frames(s).words.builder.block_params(exit).to_vec();
        slow(s, E::rebuild(index, &words));
        frames(s).words.builder.ins().jump(done, &[]);
    }
    let builder = &mut *frames(s).words.builder;
    for block in first_slow..builder.func.dfg.num_blocks() {
        builder.set_cold_block(Block::from_u32(block as u32));
    }
    frames(s).enter_block(done);
}

/// The one Cranelift spelling of `FrameBuilder::dispatch`: the compare chain
/// in the stated order, each arm laid out right after its test, the last
/// miss leaving by the attempt's exit (a cold block).
pub(crate) fn native_dispatch<'a, 'b, S: FrameBuilder<Word = Value, Predicate = Value>>(
    s: &mut S,
    frames: for<'s> fn(&'s mut S) -> &'s mut NativeFrameBuilder<'a, 'b>,
    value: Value,
    cases: &[u64],
    mut arm: impl FnMut(&mut S, usize),
) {
    let (&last, earlier) = cases.split_last().expect("a dispatch has a case");
    let join = frames(s).words.builder.create_block();
    for (index, &case) in earlier.iter().enumerate() {
        let case = s.constant(case);
        let hit = s.compare(WordComparison::Equal, value, case);
        let builder = &mut *frames(s).words.builder;
        let arm_block = builder.create_block();
        let next = builder.create_block();
        builder.ins().brif(hit, arm_block, &[], next, &[]);
        frames(s).enter_block(arm_block);
        arm(s, index);
        frames(s).words.builder.ins().jump(join, &[]);
        frames(s).enter_block(next);
    }
    let last = s.constant(last);
    let hit = s.compare(WordComparison::Equal, value, last);
    s.require(hit);
    arm(s, earlier.len());
    frames(s).words.builder.ins().jump(join, &[]);
    frames(s).enter_block(join);
}

impl NativeFrameBuilder<'_, '_> {
    pub(crate) fn enter_block(&mut self, block: Block) {
        // Every block here is private to the generator and entered once all
        // its predecessors exist.
        self.words.builder.switch_to_block(block);
        self.words.builder.seal_block(block);
    }

    /// The innermost attempt's block for the exit in force, made on first
    /// use, and the words it receives: the one exit table `require` and
    /// `abandon` both branch through.
    fn exit_in_force(&mut self) -> (Block, Vec<BlockArg>) {
        let attempt = self
            .attempts
            .last_mut()
            .expect("an exit outside a frame attempt");
        let (index, words) = attempt
            .in_force
            .last()
            .expect("an attempt has an entry exit");
        let index = *index;
        let args: Vec<BlockArg> = words.iter().copied().map(BlockArg::Value).collect();
        let exit = match attempt.exits[index] {
            Some(exit) => exit,
            None => {
                let builder = &mut *self.words.builder;
                let exit = builder.create_block();
                builder.set_cold_block(exit);
                for &word in words {
                    let ty = builder.func.dfg.value_type(word);
                    builder.append_block_param(exit, ty);
                }
                attempt.exits[index] = Some(exit);
                exit
            }
        };
        (exit, args)
    }

    pub(crate) fn open_exit_region<E: AttemptExit<Value>>(&mut self, exit: &E) {
        let attempt = self
            .attempts
            .last_mut()
            .expect("an exit region outside a frame attempt");
        assert_eq!(attempt.arity, E::ARITY, "an exit of another attempt");
        attempt.in_force.push(exit_words(exit));
    }

    pub(crate) fn close_exit_region(&mut self) {
        let attempt = self
            .attempts
            .last_mut()
            .expect("an exit region closed outside a frame attempt");
        attempt.in_force.pop();
        assert!(
            !attempt.in_force.is_empty(),
            "closed the attempt's entry exit"
        );
    }
}

impl FrameBuilder for NativeFrameBuilder<'_, '_> {
    type Local = Variable;

    fn local(&mut self) -> Variable {
        self.words.builder.declare_var(types::I64)
    }
    fn set(&mut self, local: Variable, value: Value) {
        self.words.builder.def_var(local, value);
    }
    fn get(&mut self, local: Variable) -> Value {
        self.words.builder.use_var(local)
    }
    fn load_header_u32(&mut self, pointer: Value, offset: i32) -> Value {
        let value =
            self.words
                .builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), pointer, offset);
        self.words.builder.ins().uextend(types::I64, value)
    }
    fn add(&mut self, left: Value, right: Value) -> Value {
        self.words.builder.ins().iadd(left, right)
    }
    fn retain(&mut self, bits: Value) {
        emit_refcount(self.words.builder, bits, self.sites.retain);
    }
    fn release(&mut self, bits: Value) {
        emit_refcount(self.words.builder, bits, self.sites.release);
    }
    fn frame_owner_refcount(
        &mut self,
        bits: Value,
        operation: RefcountOperation,
        owner: molt_codegen_abi::frame_record::FrameOwner,
    ) {
        let site = match operation {
            RefcountOperation::Retain => self.sites.retain,
            RefcountOperation::Release => self.sites.release,
        };
        super::refcount::emit_refcount_for_owner(self.words.builder, bits, site, Some(owner));
    }
    fn enter_slow(&mut self, code_slot: Value) -> Value {
        let call = self
            .words
            .builder
            .ins()
            .call(self.sites.enter, &[code_slot]);
        self.words.builder.inst_results(call)[0]
    }
    fn exit_slow(&mut self, base: Value) {
        self.words.builder.ins().call(self.sites.exit, &[base]);
    }
    fn attempt_exits<E: AttemptExit<Value>>(
        &mut self,
        entry: E,
        fast: impl FnOnce(&mut Self),
        slow: impl FnMut(&mut Self, E),
    ) {
        native_attempt_exits(self, |b| b, entry, fast, slow);
    }
    fn leaving<E: AttemptExit<Value>, R>(
        &mut self,
        exit: E,
        region: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.open_exit_region(&exit);
        let result = region(self);
        self.close_exit_region();
        result
    }
    fn require(&mut self, condition: Value) {
        let (exit, args) = self.exit_in_force();
        let next = self.words.builder.create_block();
        self.words
            .builder
            .ins()
            .brif(condition, next, &[], exit, &args);
        self.enter_block(next);
    }
    fn abandon(&mut self) {
        let (exit, args) = self.exit_in_force();
        self.words.builder.ins().jump(exit, &args);
        // No edge enters this block: code generation never reaches it.
        let dead = self.words.builder.create_block();
        self.words.builder.set_cold_block(dead);
        self.enter_block(dead);
    }
    fn dispatch(&mut self, value: Value, cases: &[u64], arm: impl FnMut(&mut Self, usize)) {
        native_dispatch(self, |b| b, value, cases, arm);
    }
    fn if_then(&mut self, condition: Value, then: impl FnOnce(&mut Self)) {
        let then_block = self.words.builder.create_block();
        let done = self.words.builder.create_block();
        self.words
            .builder
            .ins()
            .brif(condition, then_block, &[], done, &[]);
        self.enter_block(then_block);
        then(self);
        self.words.builder.ins().jump(done, &[]);
        self.enter_block(done);
    }
    fn counted_loop(
        &mut self,
        count: Value,
        descending: bool,
        mut body: impl FnMut(&mut Self, Value),
    ) {
        let builder = &mut *self.words.builder;
        // Ascending: the next index. Descending: how many indices remain.
        let cursor = builder.declare_var(types::I64);
        let start = if descending {
            count
        } else {
            builder.ins().iconst(types::I64, 0)
        };
        builder.def_var(cursor, start);
        let header = builder.create_block();
        let body_block = builder.create_block();
        let done = builder.create_block();
        builder.ins().jump(header, &[]);
        builder.switch_to_block(header);
        let current = builder.use_var(cursor);
        let finished = if descending {
            builder.ins().icmp_imm_s(IntCC::Equal, current, 0)
        } else {
            builder.ins().icmp(IntCC::Equal, current, count)
        };
        builder.ins().brif(finished, done, &[], body_block, &[]);
        self.enter_block(body_block);
        let builder = &mut *self.words.builder;
        let index = if descending {
            let index = builder.ins().iadd_imm_s(current, -1);
            builder.def_var(cursor, index);
            index
        } else {
            let next = builder.ins().iadd_imm_s(current, 1);
            builder.def_var(cursor, next);
            current
        };
        body(self, index);
        self.words.builder.ins().jump(header, &[]);
        // The back edge is in: the header has all its predecessors.
        self.words.builder.seal_block(header);
        self.enter_block(done);
    }
}

/// Enter a linked frame and return the record base or zero on failure.
pub(crate) fn emit_frame_record_push(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    record: Option<Value>,
    code: Value,
    kind: Option<FrameEntryKind>,
    payload: Option<Value>,
) -> Value {
    let mut placement = NativeFramePlacement::new(builder, sites, record);
    frame::enter(&mut placement, code, kind, |_| {
        payload.expect("stateful frame payload")
    })
}

/// Pop the frame `base` names, if this invocation entered one.
pub(crate) fn emit_frame_record_pop(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    thread_record: Option<Value>,
    base: Value,
    kind: Option<FrameEntryKind>,
) {
    let mut placement = NativeFramePlacement::new(builder, sites, thread_record);
    frame::leave(&mut placement, base, kind);
}

struct NativeFramePlacement<'a, 'b> {
    frames: NativeFrameBuilder<'a, 'b>,
    thread_record: Option<Value>,
}

impl<'a, 'b> NativeFramePlacement<'a, 'b> {
    fn new(
        builder: &'a mut FunctionBuilder<'b>,
        sites: NativeFrameSites,
        thread_record: Option<Value>,
    ) -> Self {
        Self {
            frames: NativeFrameBuilder {
                words: NativeWords { builder },
                sites,
                attempts: Vec::new(),
                tasks: None,
            },
            thread_record,
        }
    }
}

impl FramePlacement for NativeFramePlacement<'_, '_> {
    type Word = Value;

    fn thread(&mut self) -> Value {
        self.thread_record
            .expect("inline frame links need the attached record")
    }
    fn admission(&mut self, op: RefcountOperation) -> Value {
        match op {
            RefcountOperation::Retain => self.frames.sites.retain.admission,
            RefcountOperation::Release => self.frames.sites.release.admission,
        }
    }
    fn zero(&mut self) -> Value {
        self.frames.constant(0)
    }
    fn enter_runtime(&mut self, code: Value) -> Value {
        self.frames.enter_slow(code)
    }
    fn place(&mut self, body: FrameBody, [thread, subject, third]: [Value; 3]) -> Option<Value> {
        body.generate(&mut self.frames, thread, subject, third)
    }
}

impl molt_codegen_abi::field_slot::FieldSlotBuilder for NativeFrameBuilder<'_, '_> {
    fn or_header_flag(&mut self, pointer: Value, flag: u32) {
        let builder = &mut *self.words.builder;
        let at = builder
            .ins()
            .iadd_imm_s(pointer, i64::from(molt_codegen_abi::HEADER_FLAGS_OFFSET));
        let flag = builder.ins().iconst(types::I32, i64::from(flag));
        builder.ins().atomic_rmw(
            types::I32,
            MemFlagsData::trusted(),
            cranelift_codegen::ir::AtomicRmwOp::Or,
            at,
            flag,
        );
    }
}
