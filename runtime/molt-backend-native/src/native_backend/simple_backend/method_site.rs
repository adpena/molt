//! Cranelift's spelling of the shared method site generators (call_anatomy.md
//! 4.5 "Methods"; `molt_codegen_abi::method_site` owns the meaning): inline
//! in the function being compiled, against a record in writable local data.

use super::*;
use crate::codegen_ssa::SiteRecord;
use cranelift_codegen::ir::GlobalValue;
use molt_codegen_abi::list_item::{ItemContainers, ListLocking, TargetUsizeBuilder};
use molt_codegen_abi::method_site::{
    MethodSiteBuilder, generate_method_site_call, generate_method_site_load,
    generate_operator_item_get, generate_operator_item_miss,
};

/// The record `CodegenBuilder::site_record` declared in this function.
pub(crate) fn site_record_global(record: SiteRecord) -> GlobalValue {
    GlobalValue::from_u32(record.index())
}

/// The address of site record `record`, emitted at the builder's position.
/// Native targets address data with a 64-bit word.
pub(crate) fn emit_site_record_address(
    builder: &mut FunctionBuilder<'_>,
    record: GlobalValue,
) -> Value {
    builder.ins().symbol_value(types::I64, record)
}

struct NativeMethodSiteBuilder<'a, 'b> {
    frames: NativeFrameBuilder<'a, 'b>,
}

impl<'a, 'b> molt_codegen_abi::word::WordBuilder for NativeMethodSiteBuilder<'a, 'b> {
    molt_codegen_abi::forward_word_builder!(frames: NativeFrameBuilder<'a, 'b>);
}

impl molt_codegen_abi::thread_record::RecordWordBuilder for NativeMethodSiteBuilder<'_, '_> {
    fn load_word(&mut self, address: Value, offset: i32) -> Value {
        self.frames.load_word(address, offset)
    }
    fn store_word(&mut self, address: Value, offset: i32, value: Value) {
        self.frames.store_word(address, offset, value)
    }
    fn load_shared_word(&mut self, address: Value, offset: i32) -> Value {
        self.frames.load_shared_word(address, offset)
    }
}

impl TargetUsizeBuilder for NativeMethodSiteBuilder<'_, '_> {
    fn load_target_usize(&mut self, address: Value, offset: i32) -> Value {
        self.frames.load_target_usize(address, offset)
    }
    fn store_target_usize(&mut self, address: Value, offset: i32, value: Value) {
        self.frames.store_target_usize(address, offset, value)
    }
    fn target_pointer_width(&self) -> molt_codegen_abi::PointerWidth {
        self.frames.target_pointer_width()
    }
}

impl molt_codegen_abi::frame_record::FrameBuilder for NativeMethodSiteBuilder<'_, '_> {
    type Local = Variable;

    fn local(&mut self) -> Variable {
        self.frames.local()
    }
    fn set(&mut self, local: Variable, value: Value) {
        self.frames.set(local, value)
    }
    fn get(&mut self, local: Variable) -> Value {
        self.frames.get(local)
    }
    fn load_header_u32(&mut self, pointer: Value, offset: i32) -> Value {
        self.frames.load_header_u32(pointer, offset)
    }
    fn add(&mut self, left: Value, right: Value) -> Value {
        self.frames.add(left, right)
    }
    fn retain(&mut self, bits: Value) {
        self.frames.retain(bits)
    }
    fn release(&mut self, bits: Value) {
        self.frames.release(bits)
    }
    fn enter_slow(&mut self, code_slot: Value) -> Value {
        self.frames.enter_slow(code_slot)
    }
    fn exit_slow(&mut self, base: Value) {
        self.frames.exit_slow(base)
    }
    fn attempt(&mut self, fast: impl FnOnce(&mut Self), slow: impl FnOnce(&mut Self)) {
        // The frame builder's attempt, run on this wrapper: the same blocks.
        let slow_block = self.frames.words.builder.create_block();
        let done = self.frames.words.builder.create_block();
        self.frames.words.builder.set_cold_block(slow_block);
        self.frames.slow_blocks.push(slow_block);
        fast(self);
        self.frames.slow_blocks.pop();
        self.frames.words.builder.ins().jump(done, &[]);
        enter_private_block(self.frames.words.builder, slow_block);
        slow(self);
        self.frames.words.builder.ins().jump(done, &[]);
        enter_private_block(self.frames.words.builder, done);
    }
    fn require(&mut self, condition: Value) {
        self.frames.require(condition)
    }
    fn if_then(&mut self, condition: Value, then: impl FnOnce(&mut Self)) {
        let then_block = self.frames.words.builder.create_block();
        let done = self.frames.words.builder.create_block();
        self.frames
            .words
            .builder
            .ins()
            .brif(condition, then_block, &[], done, &[]);
        enter_private_block(self.frames.words.builder, then_block);
        then(self);
        self.frames.words.builder.ins().jump(done, &[]);
        enter_private_block(self.frames.words.builder, done);
    }
    fn counted_loop(
        &mut self,
        _count: Value,
        _descending: bool,
        _body: impl FnMut(&mut Self, Value),
    ) {
        unreachable!("a method site has no loop")
    }
}

/// Every block a generator opens is private to it and entered once all its
/// predecessors exist.
fn enter_private_block(builder: &mut FunctionBuilder<'_>, block: Block) {
    builder.switch_to_block(block);
    builder.seal_block(block);
}

impl MethodSiteBuilder for NativeMethodSiteBuilder<'_, '_> {
    type Record = GlobalValue;

    fn record_address(&mut self, record: GlobalValue) -> Value {
        emit_site_record_address(self.frames.words.builder, record)
    }
    fn call_entry(
        &mut self,
        entry: Value,
        self_word: Value,
        args: &[Value],
        defaults: &[Value],
    ) -> Value {
        let builder = &mut *self.frames.words.builder;
        // The fixed-arity entry: the execution context, then boxed words.
        let mut signature = cranelift_codegen::ir::Signature::new(builder.func.signature.call_conv);
        let count = 1 + args.len() + defaults.len();
        for _ in 0..=count {
            signature.params.push(AbiParam::new(types::I64));
        }
        signature.returns.push(AbiParam::new(types::I64));
        let signature = builder.import_signature(signature);
        let mut physical = Vec::with_capacity(count + 1);
        physical.push(compiled_context(builder));
        physical.push(self_word);
        physical.extend_from_slice(args);
        physical.extend_from_slice(defaults);
        let call = builder.ins().call_indirect(signature, entry, &physical);
        builder.inst_results(call)[0]
    }
}

/// A method load at the site whose record is `record`: the shared load body,
/// whose miss calls `cold` (`molt_method_site_load(record, receiver,
/// self_out)`). The generator makes the record's address.
pub(crate) fn emit_method_site_load(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    record: GlobalValue,
    receiver: Value,
    self_out: Value,
    cold: FuncRef,
) -> Value {
    let mut emitter = NativeMethodSiteBuilder {
        frames: NativeFrameBuilder {
            words: NativeWords { builder },
            sites,
            slow_blocks: Vec::new(),

            tasks: None,
        },
    };
    generate_method_site_load(&mut emitter, record, receiver, self_out, |b, record| {
        let call = b
            .frames
            .words
            .builder
            .ins()
            .call(cold, &[record, receiver, self_out]);
        b.frames.words.builder.inst_results(call)[0]
    })
}

/// The call that consumes a method site's pair, `words` = [callable,
/// self_or_null, args...], all adopted: the shared call body, whose miss
/// calls `cold` (the runtime's loaded-method call) with the same words.
pub(crate) fn emit_method_site_call(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    thread: Value,
    record: GlobalValue,
    words: &[Value],
    cold: FuncRef,
) -> Value {
    let mut emitter = NativeMethodSiteBuilder {
        frames: NativeFrameBuilder {
            words: NativeWords { builder },
            sites,
            slow_blocks: Vec::new(),

            tasks: None,
        },
    };
    generate_method_site_call(
        &mut emitter,
        thread,
        record,
        words[0],
        words[1],
        &words[2..],
        |b| {
            let call = b.frames.words.builder.ins().call(cold, words);
            b.frames.words.builder.inst_results(call)[0]
        },
    )
}

/// `sequence[index]` at an operator site whose record is `record`: the
/// shared operator read, whose generic state calls `generic`
/// (`molt_getitem_method(sequence, index)`) and whose class-edge path calls
/// `stub`, the program's operator item miss, with the record's address, the
/// sequence, the header flags and class bits the edge test read, and the
/// index. Both words are borrowed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_operator_item_get(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    record: GlobalValue,
    sequence: Value,
    index: Value,
    containers: ItemContainers,
    generic: FuncRef,
    stub: FuncRef,
) -> Value {
    let mut emitter = NativeMethodSiteBuilder {
        frames: NativeFrameBuilder {
            words: NativeWords { builder },
            sites,
            slow_blocks: Vec::new(),

            tasks: None,
        },
    };
    generate_operator_item_get(
        &mut emitter,
        record,
        sequence,
        index,
        containers,
        ListLocking::BUILD,
        |b| {
            let call = b
                .frames
                .words
                .builder
                .ins()
                .call(generic, &[sequence, index]);
            b.frames.words.builder.inst_results(call)[0]
        },
        |b, record, header, class| {
            let call = b
                .frames
                .words
                .builder
                .ins()
                .call(stub, &[record, sequence, header, class, index]);
            b.frames.words.builder.inst_results(call)[0]
        },
    )
}

/// The program's operator item miss over the record at `record`: the shared
/// miss, whose generic state calls `generic` (`molt_getitem_method(sequence,
/// index)`) and whose miss calls `cold` (`molt_item_site_miss(record,
/// sequence, index)`). Both words are borrowed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_operator_item_miss(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    thread: Value,
    record: Value,
    sequence: Value,
    header: Value,
    class: Value,
    index: Value,
    generic: FuncRef,
    cold: FuncRef,
) -> Value {
    let mut emitter = NativeMethodSiteBuilder {
        frames: NativeFrameBuilder {
            words: NativeWords { builder },
            sites,
            slow_blocks: Vec::new(),

            tasks: None,
        },
    };
    generate_operator_item_miss(
        &mut emitter,
        thread,
        record,
        sequence,
        header,
        class,
        index,
        |b| {
            let call = b
                .frames
                .words
                .builder
                .ins()
                .call(generic, &[sequence, index]);
            b.frames.words.builder.inst_results(call)[0]
        },
        |b, record| {
            let call = b
                .frames
                .words
                .builder
                .ins()
                .call(cold, &[record, sequence, index]);
            b.frames.words.builder.inst_results(call)[0]
        },
    )
}
