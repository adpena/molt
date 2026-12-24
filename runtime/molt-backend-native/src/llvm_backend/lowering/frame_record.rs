//! LLVM's spelling of the shared frame-record generators
//! (`molt_codegen_abi::frame_record`), in always-inlined LLVM bodies. As with
//! the RC transitions (`refcount.rs`), keeping the generated blocks in a
//! separate IR function leaves the caller's TIR/phi CFG intact; LLVM inlines
//! the body into the one entry and the one exit that call it.
use super::*;
use crate::codegen_ssa::frame::{self, FrameBody, FramePlacement};
#[cfg(feature = "llvm")]
use crate::llvm_backend::execution_abi::ExecutionBuilderExt;
#[cfg(feature = "llvm")]
use crate::llvm_backend::execution_abi::ExecutionModuleExt;
use inkwell::values::{BasicValue, InstructionValue, IntValue, PhiValue, PointerValue};
use molt_codegen_abi::frame_record::{AttemptExit, FrameBuilder, FrameProbe, FrameReservation};
use molt_codegen_abi::inline_refcount::RefcountOperation;
use molt_codegen_abi::list_item::TargetUsizeBuilder;
use molt_codegen_abi::thread_record::RecordWordBuilder;
use molt_codegen_abi::word::{WordBuilder, WordComparison};
use molt_ir::frame_entry::FrameEntryKind;

impl<'ctx> LlvmBackend<'ctx> {
    pub(super) fn frame_probe_helper(&self, probe: FrameProbe) -> FunctionValue<'ctx> {
        let name = match probe {
            FrameProbe::Entry(FrameReservation {
                arena_bytes,
                recursion_depth,
                virtual_exception_level,
                callable_admitted,
            }) => format!(
                "__molt_frame_entry_probe_{arena_bytes}_{recursion_depth}_{}_{}",
                u8::from(virtual_exception_level),
                u8::from(callable_admitted),
            ),
            FrameProbe::Region {
                arena_bytes,
                recursion_depth,
                virtual_exception_level,
            } => format!(
                "__molt_frame_region_probe_{arena_bytes}_{recursion_depth}_{}",
                u8::from(virtual_exception_level),
            ),
        };
        self.site_helper(&name, 4, |b, words| {
            let &[thread, function, code] = words else {
                unreachable!("frame entry probe arguments")
            };
            molt_codegen_abi::frame_record::generate_frame_probe(b, thread, function, code, probe)
        })
    }

    fn ensure_frame_helper(&self, helper: FrameBody) -> FunctionValue<'ctx> {
        let name = match helper {
            FrameBody::Push { homes } => format!("__molt_frame_push_{homes}"),
            FrameBody::Pop(shape) => format!(
                "__molt_frame_pop_{}_{}",
                shape.homes,
                if shape.descending { "down" } else { "up" }
            ),
            FrameBody::PopRuntimeLinked => "__molt_frame_pop_linked".to_string(),
            FrameBody::StatefulLink => "__molt_frame_link_stateful".to_string(),
            FrameBody::StatefulUnlink => "__molt_frame_unlink_stateful".to_string(),
        };
        let context = self.context;
        let i64_type = context.i64_type();
        let params = [i64_type.into(), i64_type.into(), i64_type.into()];
        let logical_signature = match helper {
            FrameBody::Push { .. } | FrameBody::StatefulLink => i64_type.fn_type(&params, false),
            FrameBody::Pop(_) | FrameBody::PopRuntimeLinked | FrameBody::StatefulUnlink => {
                context.void_type().fn_type(&params, false)
            }
        };
        let signature = prepend_execution_context(logical_signature);
        let name = self.site_body_symbol(&name);
        if let Some(function) = self.module.get_compiled_function(&name) {
            return require_llvm_function_type(&name, function, signature);
        }
        let function = self.module.add_compiled_function(
            &name,
            logical_signature,
            Some(inkwell::module::Linkage::Internal),
        );
        function.add_attribute(
            AttributeLoc::Function,
            context.create_enum_attribute(
                inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline"),
                0,
            ),
        );
        let entry = context.append_basic_block(function, "entry");
        let body = context.append_basic_block(function, "body");
        let builder = context.create_builder();
        builder.position_at_end(body);
        let param = |index| function.get_nth_param(index).unwrap().into_int_value();
        // A stateful link's third parameter is its code slot; the stateful
        // helpers retain and release nothing.
        let (thread, subject, admission) = (param(1), param(2), param(3));
        let mut frames = LlvmFrameBuilder {
            backend: self,
            words: LlvmWords {
                context,
                builder: &builder,
            },
            function,
            entry,
            admission,
            retain: self.site_body_refcount(RefcountOperation::Retain, None),
            release: self.site_body_refcount(RefcountOperation::Release, None),
            enter: self.runtime_import(RuntimeFn::FrameRecordEnter),
            exit: self.runtime_import(RuntimeFn::FrameRecordExit),
            attempts: Vec::new(),
            task_imports: None,
        };
        let result = helper.generate(&mut frames, thread, subject, admission);
        builder
            .build_return(result.as_ref().map(|word| word as &dyn BasicValue<'ctx>))
            .unwrap();
        // The locals were allocated in `entry` as the body asked for them.
        builder.position_at_end(entry);
        builder.build_unconditional_branch(body).unwrap();
        function
    }
}

impl<'ctx> frame::RecordPlacement for LlvmCodegen<'_, 'ctx> {
    fn push_frame(
        &mut self,
        code: IntValue<'ctx>,
        kind: Option<FrameEntryKind>,
        payload: Option<IntValue<'ctx>>,
    ) -> IntValue<'ctx> {
        frame::enter(self, code, kind, |_| {
            payload.expect("stateful frame payload")
        })
    }
}

impl<'ctx> FramePlacement for LlvmCodegen<'_, 'ctx> {
    type Word = IntValue<'ctx>;

    fn thread(&mut self) -> Self::Word {
        self.thread_record_word()
    }
    fn admission(&mut self, _op: RefcountOperation) -> Self::Word {
        self.site_body_admission()
    }
    fn zero(&mut self) -> Self::Word {
        self.backend.context.i64_type().const_zero()
    }
    fn enter_runtime(&mut self, code: Self::Word) -> Self::Word {
        let callee = self.backend.runtime_import(RuntimeFn::FrameRecordEnter);
        self.backend
            .builder
            .build_execution_call(callee, &[code.into()], "frame_record_enter")
            .unwrap()
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value()
    }
    fn place(&mut self, body: FrameBody, args: [Self::Word; 3]) -> Option<Self::Word> {
        let callee = self
            .backend
            .in_form(self.state.inline_fast_paths.get(), || {
                self.backend.ensure_frame_helper(body)
            });
        let name = if callee.get_type().get_return_type().is_some() {
            "frame_base"
        } else {
            ""
        };
        self.backend
            .builder
            .build_execution_call(callee, &args.map(Into::into), name)
            .unwrap()
            .try_as_basic_value()
            .basic()
            .map(|value| value.into_int_value())
    }
}

/// LLVM's spelling of the shared control and word primitives, in an
/// always-inlined helper body. The method site generators reuse it
/// (`method_site.rs`).
pub(super) struct LlvmFrameBuilder<'a, 'ctx> {
    pub(super) backend: &'a LlvmBackend<'ctx>,
    pub(super) words: LlvmWords<'a, 'ctx>,
    pub(super) function: FunctionValue<'ctx>,
    /// Holds only the helper's local slots; it branches to the body last.
    pub(super) entry: BasicBlock<'ctx>,
    pub(super) admission: IntValue<'ctx>,
    pub(super) retain: FunctionValue<'ctx>,
    pub(super) release: FunctionValue<'ctx>,
    pub(super) enter: FunctionValue<'ctx>,
    pub(super) exit: FunctionValue<'ctx>,
    /// Each open `attempt`, innermost last.
    pub(super) attempts: Vec<LlvmAttempt<'ctx>>,
    /// Set only in a task helper (`task_site.rs`).
    pub(super) task_imports: Option<super::task_site::LlvmTaskImports<'ctx>>,
}

/// One open `attempt`: the cold block of each exit some `require` took, with
/// one phi per word it carries, made on first use; and the exit in force with
/// its words, innermost last.
pub(super) struct LlvmAttempt<'ctx> {
    arity: &'static [usize],
    exits: Vec<Option<(BasicBlock<'ctx>, Vec<PhiValue<'ctx>>)>>,
    in_force: Vec<(usize, Vec<IntValue<'ctx>>)>,
}

fn exit_words<'ctx, E: AttemptExit<IntValue<'ctx>>>(exit: &E) -> (usize, Vec<IntValue<'ctx>>) {
    let index = exit.index();
    (
        index,
        (0..E::ARITY[index]).map(|slot| exit.word(slot)).collect(),
    )
}

impl<'ctx> LlvmFrameBuilder<'_, 'ctx> {
    /// Continue only when `condition` holds; else leave by the exit in force,
    /// whose words reach it as phi inputs. `weights` (taken, missed) states
    /// the branch's likelihood when its caller knows it.
    fn leave_unless(&mut self, condition: IntValue<'ctx>, weights: Option<(u32, u32)>) {
        let here = self.words.builder.get_insert_block().unwrap();
        let next = self.block("frame_next");
        let exit = self.exit_in_force(here);
        let branch = self
            .words
            .builder
            .build_conditional_branch(condition, next, exit)
            .unwrap();
        if let Some((taken, missed)) = weights {
            self.weigh(branch, taken, missed);
        }
        self.words.builder.position_at_end(next);
    }

    /// The innermost attempt's block for the exit in force, made on first
    /// use, with the exit's words added as phi inputs from `here`: the one
    /// exit table `require` and `abandon` both branch through.
    fn exit_in_force(&mut self, here: BasicBlock<'ctx>) -> BasicBlock<'ctx> {
        let attempt = self
            .attempts
            .last_mut()
            .expect("an exit outside a frame attempt");
        let (index, words) = attempt
            .in_force
            .last()
            .expect("an attempt has an entry exit");
        let index = *index;
        if attempt.exits[index].is_none() {
            let block = self
                .words
                .context
                .append_basic_block(self.function, "frame_slow");
            self.words.builder.position_at_end(block);
            let phis = words
                .iter()
                .map(|word| {
                    self.words
                        .builder
                        .build_phi(word.get_type(), "exit_word")
                        .unwrap()
                })
                .collect();
            self.words.builder.position_at_end(here);
            attempt.exits[index] = Some((block, phis));
        }
        let (block, phis) = attempt.exits[index].as_ref().unwrap();
        for (phi, word) in phis.iter().zip(words) {
            phi.add_incoming(&[(word, here)]);
        }
        *block
    }

    /// Attach `!prof branch_weights` (taken, missed) to a conditional branch.
    fn weigh(&self, branch: InstructionValue<'ctx>, taken: u32, missed: u32) {
        let context = self.words.context;
        let i32_type = context.i32_type();
        let weights = context.metadata_node(&[
            context.metadata_string("branch_weights").into(),
            i32_type.const_int(u64::from(taken), false).into(),
            i32_type.const_int(u64::from(missed), false).into(),
        ]);
        branch
            .set_metadata(weights, context.get_kind_id("prof"))
            .unwrap();
    }

    fn block(&self, name: &str) -> BasicBlock<'ctx> {
        self.words.context.append_basic_block(self.function, name)
    }

    fn address(&self, pointer: IntValue<'ctx>, offset: i32) -> PointerValue<'ctx> {
        self.words.address(pointer, offset)
    }
}

impl<'ctx> LlvmWords<'_, 'ctx> {
    pub(super) fn address(&self, pointer: IntValue<'ctx>, offset: i32) -> PointerValue<'ctx> {
        let i64_type = self.context.i64_type();
        let address = self
            .builder
            .build_int_add(
                pointer,
                i64_type.const_int(offset as u64, true),
                "record_address",
            )
            .unwrap();
        self.builder
            .build_int_to_ptr(
                address,
                self.context.ptr_type(inkwell::AddressSpace::default()),
                "record_word",
            )
            .unwrap()
    }
}

impl<'ctx> RecordWordBuilder for LlvmWords<'_, 'ctx> {
    fn load_word(&mut self, address: Self::Word, offset: i32) -> Self::Word {
        self.builder
            .build_load(
                self.context.i64_type(),
                self.address(address, offset),
                "record_load",
            )
            .unwrap()
            .into_int_value()
    }
    fn store_word(&mut self, address: Self::Word, offset: i32, value: Self::Word) {
        self.builder
            .build_store(self.address(address, offset), value)
            .unwrap();
    }
    /// A monotonic atomic load: LLVM gives a racing plain load no meaning.
    fn load_shared_word(&mut self, address: Self::Word, offset: i32) -> Self::Word {
        let load = self
            .builder
            .build_load(
                self.context.i64_type(),
                self.address(address, offset),
                "record_shared_load",
            )
            .unwrap();
        let instruction = load
            .as_instruction_value()
            .expect("a load is an instruction");
        instruction.set_alignment(8).unwrap();
        instruction
            .set_atomic_ordering(inkwell::AtomicOrdering::Monotonic)
            .unwrap();
        load.into_int_value()
    }
}

impl<'a, 'ctx> WordBuilder for LlvmFrameBuilder<'a, 'ctx> {
    molt_codegen_abi::forward_word_builder!(words: LlvmWords<'a, 'ctx>);
}

impl<'ctx> RecordWordBuilder for LlvmFrameBuilder<'_, 'ctx> {
    fn load_word(&mut self, address: Self::Word, offset: i32) -> Self::Word {
        self.words.load_word(address, offset)
    }
    fn store_word(&mut self, address: Self::Word, offset: i32, value: Self::Word) {
        self.words.store_word(address, offset, value)
    }
    fn load_shared_word(&mut self, address: Self::Word, offset: i32) -> Self::Word {
        self.words.load_shared_word(address, offset)
    }
}

impl<'ctx> TargetUsizeBuilder for LlvmFrameBuilder<'_, 'ctx> {
    fn load_target_usize(&mut self, address: IntValue<'ctx>, offset: i32) -> IntValue<'ctx> {
        let target_type = self.backend.pointer_sized_int_type();
        let value = self
            .words
            .builder
            .build_load(target_type, self.address(address, offset), "target_usize")
            .unwrap()
            .into_int_value();
        self.words
            .builder
            .build_int_z_extend_or_bit_cast(value, self.words.context.i64_type(), "usize_as_word")
            .unwrap()
    }

    fn store_target_usize(&mut self, address: IntValue<'ctx>, offset: i32, value: IntValue<'ctx>) {
        let target_type = self.backend.pointer_sized_int_type();
        let value = if value.get_type() == target_type {
            value
        } else {
            self.words
                .builder
                .build_int_truncate(value, target_type, "word_as_usize")
                .unwrap()
        };
        self.words
            .builder
            .build_store(self.address(address, offset), value)
            .unwrap();
    }

    fn target_pointer_width(&self) -> molt_codegen_abi::PointerWidth {
        self.backend.target_pointer_width()
    }
}

impl<'ctx> FrameBuilder for LlvmFrameBuilder<'_, 'ctx> {
    type Local = PointerValue<'ctx>;

    fn local(&mut self) -> Self::Local {
        let slots = self.words.context.create_builder();
        slots.position_at_end(self.entry);
        slots
            .build_alloca(self.words.context.i64_type(), "frame_local")
            .unwrap()
    }
    fn set(&mut self, local: Self::Local, value: Self::Word) {
        self.words.builder.build_store(local, value).unwrap();
    }
    fn get(&mut self, local: Self::Local) -> Self::Word {
        self.words
            .builder
            .build_load(self.words.context.i64_type(), local, "frame_local_value")
            .unwrap()
            .into_int_value()
    }
    fn load_header_u32(&mut self, pointer: Self::Word, offset: i32) -> Self::Word {
        let value = self
            .words
            .builder
            .build_load(
                self.words.context.i32_type(),
                self.address(pointer, offset),
                "frame_header",
            )
            .unwrap()
            .into_int_value();
        self.words
            .builder
            .build_int_z_extend(value, self.words.context.i64_type(), "frame_header_word")
            .unwrap()
    }
    fn add(&mut self, left: Self::Word, right: Self::Word) -> Self::Word {
        self.words
            .builder
            .build_int_add(left, right, "frame_add")
            .unwrap()
    }
    fn retain(&mut self, bits: Self::Word) {
        self.words
            .builder
            .build_execution_call(self.retain, &[bits.into(), self.admission.into()], "")
            .unwrap();
    }
    fn release(&mut self, bits: Self::Word) {
        self.words
            .builder
            .build_execution_call(self.release, &[bits.into(), self.admission.into()], "")
            .unwrap();
    }
    fn frame_owner_refcount(
        &mut self,
        bits: Self::Word,
        operation: RefcountOperation,
        owner: molt_codegen_abi::frame_record::FrameOwner,
    ) {
        let callee = self.backend.site_body_refcount(operation, Some(owner));
        self.words
            .builder
            .build_execution_call(callee, &[bits.into(), self.admission.into()], "")
            .unwrap();
    }
    fn enter_slow(&mut self, code_slot: Self::Word) -> Self::Word {
        self.words
            .builder
            .build_execution_call(self.enter, &[code_slot.into()], "frame_record_enter")
            .unwrap()
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value()
    }
    fn exit_slow(&mut self, base: Self::Word) {
        self.words
            .builder
            .build_execution_call(self.exit, &[base.into()], "")
            .unwrap();
    }
    fn attempt_exits<E: AttemptExit<IntValue<'ctx>>>(
        &mut self,
        entry: E,
        fast: impl FnOnce(&mut Self),
        mut slow: impl FnMut(&mut Self, E),
    ) {
        let done = self.block("frame_done");
        self.attempts.push(LlvmAttempt {
            arity: E::ARITY,
            exits: (0..E::ARITY.len()).map(|_| None).collect(),
            in_force: vec![exit_words(&entry)],
        });
        fast(self);
        let attempt = self.attempts.pop().expect("attempt closed twice");
        self.words.builder.build_unconditional_branch(done).unwrap();
        // Every `require` of the fast path has branched to its exit by now.
        for (index, exit) in attempt.exits.into_iter().enumerate() {
            let Some((block, phis)) = exit else { continue };
            block.move_before(done).unwrap();
            self.words.builder.position_at_end(block);
            let words: Vec<IntValue<'ctx>> = phis
                .iter()
                .map(|phi| phi.as_basic_value().into_int_value())
                .collect();
            slow(self, E::rebuild(index, &words));
            self.words.builder.build_unconditional_branch(done).unwrap();
        }
        self.words.builder.position_at_end(done);
    }
    fn leaving<E: AttemptExit<IntValue<'ctx>>, R>(
        &mut self,
        exit: E,
        region: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let attempt = self
            .attempts
            .last_mut()
            .expect("an exit region outside a frame attempt");
        assert_eq!(attempt.arity, E::ARITY, "an exit of another attempt");
        attempt.in_force.push(exit_words(&exit));
        let result = region(self);
        let attempt = self
            .attempts
            .last_mut()
            .expect("the region's attempt is open");
        attempt.in_force.pop();
        result
    }
    fn require(&mut self, condition: Self::Predicate) {
        self.leave_unless(condition, None);
    }
    fn abandon(&mut self) {
        let here = self.words.builder.get_insert_block().unwrap();
        let exit = self.exit_in_force(here);
        self.words.builder.build_unconditional_branch(exit).unwrap();
        // No edge enters this block; LLVM deletes it with its code.
        let dead = self.block("frame_dead");
        self.words.builder.position_at_end(dead);
    }
    fn dispatch(
        &mut self,
        value: Self::Word,
        cases: &[u64],
        mut arm: impl FnMut(&mut Self, usize),
    ) {
        // Case i weighs (n - i); the miss weighs 1 against the cases' unit,
        // so LLVM keeps the stated order and treats the miss as cold.
        const UNIT: u32 = 1 << 10;
        let weight = |index: usize| (cases.len() - index) as u32 * UNIT;
        let (&last, earlier) = cases.split_last().expect("a dispatch has a case");
        let join = self.block("dispatch_join");
        let mut first_arm_end = None;
        for (index, &case) in earlier.iter().enumerate() {
            let case = self.constant(case);
            let hit = self.compare(WordComparison::Equal, value, case);
            let arm_block = self.block("dispatch_arm");
            let next = self.block("dispatch_next");
            let branch = self
                .words
                .builder
                .build_conditional_branch(hit, arm_block, next)
                .unwrap();
            let rest = (index + 1..cases.len()).map(weight).sum::<u32>() + 1;
            self.weigh(branch, weight(index), rest);
            self.words.builder.position_at_end(arm_block);
            arm(self, index);
            first_arm_end.get_or_insert(self.words.builder.get_insert_block().unwrap());
            self.words.builder.build_unconditional_branch(join).unwrap();
            self.words.builder.position_at_end(next);
        }
        let last = self.constant(last);
        let hit = self.compare(WordComparison::Equal, value, last);
        self.leave_unless(hit, Some((weight(earlier.len()), 1)));
        arm(self, earlier.len());
        self.words.builder.build_unconditional_branch(join).unwrap();
        // The continuation follows the most likely arm, which falls into it.
        let first_arm_end =
            first_arm_end.unwrap_or_else(|| self.words.builder.get_insert_block().unwrap());
        join.move_after(first_arm_end).unwrap();
        self.words.builder.position_at_end(join);
    }
    fn if_then(&mut self, condition: Self::Predicate, then: impl FnOnce(&mut Self)) {
        let then_block = self.block("frame_then");
        let done = self.block("frame_after");
        self.words
            .builder
            .build_conditional_branch(condition, then_block, done)
            .unwrap();
        self.words.builder.position_at_end(then_block);
        then(self);
        self.words.builder.build_unconditional_branch(done).unwrap();
        self.words.builder.position_at_end(done);
    }
    fn counted_loop(
        &mut self,
        count: Self::Word,
        descending: bool,
        mut body: impl FnMut(&mut Self, Self::Word),
    ) {
        let i64_type = self.words.context.i64_type();
        // Ascending: the next index. Descending: how many indices remain.
        let cursor = self.local();
        let start = if descending {
            count
        } else {
            i64_type.const_zero()
        };
        self.set(cursor, start);
        let header = self.block("frame_loop");
        let body_block = self.block("frame_loop_body");
        let done = self.block("frame_loop_done");
        self.words
            .builder
            .build_unconditional_branch(header)
            .unwrap();
        self.words.builder.position_at_end(header);
        let current = self.get(cursor);
        let finished = self
            .words
            .builder
            .build_int_compare(
                inkwell::IntPredicate::EQ,
                current,
                if descending {
                    i64_type.const_zero()
                } else {
                    count
                },
                "frame_loop_finished",
            )
            .unwrap();
        self.words
            .builder
            .build_conditional_branch(finished, done, body_block)
            .unwrap();
        self.words.builder.position_at_end(body_block);
        let index = if descending {
            let index = self.add_immediate(current, -1);
            self.set(cursor, index);
            index
        } else {
            let next = self.add_immediate(current, 1);
            self.set(cursor, next);
            current
        };
        body(self, index);
        self.words
            .builder
            .build_unconditional_branch(header)
            .unwrap();
        self.words.builder.position_at_end(done);
    }
}

impl<'ctx> molt_codegen_abi::field_slot::FieldSlotBuilder for LlvmFrameBuilder<'_, 'ctx> {
    fn or_header_flag(&mut self, pointer: Self::Word, flag: u32) {
        let i32_type = self.words.context.i32_type();
        let flags = self.address(pointer, molt_codegen_abi::HEADER_FLAGS_OFFSET);
        self.words
            .builder
            .build_atomicrmw(
                inkwell::AtomicRMWBinOp::Or,
                flags,
                i32_type.const_int(u64::from(flag), false),
                inkwell::AtomicOrdering::Monotonic,
            )
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_probe_helpers_key_callable_admission() {
        let reservation = FrameReservation::from_counts(2, 1).unwrap();
        let admitted = FrameProbe::Entry(FrameReservation {
            callable_admitted: true,
            ..reservation
        });
        let checked = FrameProbe::Entry(reservation);
        for [first, second] in [[admitted, checked], [checked, admitted]] {
            let context = inkwell::context::Context::create();
            let backend = LlvmBackend::new(Default::default(), &context, "frame_probe_admission");
            let first_helper = backend.frame_probe_helper(first);
            let second_helper = backend.frame_probe_helper(second);
            assert_ne!(first_helper, second_helper);
            assert_eq!(first_helper, backend.frame_probe_helper(first));
            assert_eq!(second_helper, backend.frame_probe_helper(second));
            backend.module.verify().unwrap();
        }
    }
}
