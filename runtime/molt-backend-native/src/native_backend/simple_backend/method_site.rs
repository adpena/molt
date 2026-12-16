//! Cranelift's spelling of the shared method site generators (call_anatomy.md
//! 4.5 "Methods"; `molt_codegen_abi::method_site` owns the meaning): inline
//! in the function being compiled, against a record in writable local data.

use super::*;
use molt_codegen_abi::method_site::{
    MethodSiteBuilder, generate_method_site_call, generate_method_site_load,
};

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
    fn attempt_exits<E: molt_codegen_abi::frame_record::AttemptExit<Value>>(
        &mut self,
        entry: E,
        fast: impl FnOnce(&mut Self),
        slow: impl FnMut(&mut Self, E),
    ) {
        super::frame_record::native_attempt_exits(self, |b| &mut b.frames, entry, fast, slow);
    }
    fn leaving<E: molt_codegen_abi::frame_record::AttemptExit<Value>, R>(
        &mut self,
        exit: E,
        region: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.frames.open_exit_region(&exit);
        let result = region(self);
        self.frames.close_exit_region();
        result
    }
    fn require(&mut self, condition: Value) {
        self.frames.require(condition)
    }
    fn dispatch(&mut self, value: Value, cases: &[u64], arm: impl FnMut(&mut Self, usize)) {
        super::frame_record::native_dispatch(self, |b| &mut b.frames, value, cases, arm);
    }
    fn if_then(&mut self, condition: Value, then: impl FnOnce(&mut Self)) {
        let then_block = self.frames.words.builder.create_block();
        let done = self.frames.words.builder.create_block();
        self.frames
            .words
            .builder
            .ins()
            .brif(condition, then_block, &[], done, &[]);
        self.frames.enter_block(then_block);
        then(self);
        self.frames.words.builder.ins().jump(done, &[]);
        self.frames.enter_block(done);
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

impl MethodSiteBuilder for NativeMethodSiteBuilder<'_, '_> {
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
/// self_out)`).
pub(crate) fn emit_method_site_load(
    builder: &mut FunctionBuilder<'_>,
    sites: NativeFrameSites,
    record: Value,
    receiver: Value,
    self_out: Value,
    cold: FuncRef,
) -> Value {
    let mut emitter = NativeMethodSiteBuilder {
        frames: NativeFrameBuilder {
            words: NativeWords { builder },
            sites,
            attempts: Vec::new(),
            tasks: None,
        },
    };
    generate_method_site_load(&mut emitter, record, receiver, self_out, |b| {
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
    record: Value,
    words: &[Value],
    cold: FuncRef,
) -> Value {
    let mut emitter = NativeMethodSiteBuilder {
        frames: NativeFrameBuilder {
            words: NativeWords { builder },
            sites,
            attempts: Vec::new(),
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
