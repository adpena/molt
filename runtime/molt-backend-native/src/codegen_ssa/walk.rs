//! The walk over a function's final TIR (design:
//! `docs/design/foundation/codegen_walker.md`, W2 and W3): the one dispatch
//! table from terminal TIR to the codegen builder on every target.

use molt_ir::runtime_fn_generated::RuntimeFn;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use molt_ir::deterministic_hash::HashMap;
use molt_ir::linkage_abi::NativeFunctionLinkageAbi;
use molt_ir::runtime_callable_symbols::RuntimeFnSet;

use super::builder::CodegenBuilder;
use super::builder::{MachineKind, RecursionCharge, RichCompareOp, SiteBody};
use super::control::{self, Edges};
use super::custody::{CallTarget, RuntimeArg};
use super::frame::RecordPlacement;
use super::function::{FunctionCx, ResultCustody};
use super::value_table::{HeldCarrier, ValueTable};
use super::{constants, pending, returns};
use crate::representation_plan::ProducerCarrierPlan;
use crate::tir::blocks::{BlockId, Terminator};
use crate::tir::function::TirFunction;
use crate::tir::ops::{ExceptionEdgeBody, OpCode, TirOp};

/// Where in the walk an op lowers: its block and the function's blocks,
/// for the ops that end their block with an edge.
pub(crate) struct Position<'a, B: CodegenBuilder> {
    pub(crate) source: BlockId,
    pub(crate) op_index: usize,
    pub(crate) frame: super::frame::ActiveFrame<B::Slot>,
    pub(crate) unowned_homes: &'a super::frame::UnownedHomeReleases,
    /// A compiled poll's raw frame address from its physical parameter.
    pub(crate) poll_frame: Option<B::Word>,
    pub(crate) blocks: &'a HashMap<BlockId, B::Block>,
    /// Each exceptional successor label's block, from the one shared
    /// resolver (`exception_labels_to_blocks`), which refuses an ambiguous
    /// label instead of picking one in hash order.
    pub(crate) exception_targets: &'a HashMap<i64, BlockId>,
}

impl<B: RecordPlacement> FunctionCx<'_, B> {
    /// Lower one operation, or diagnose a violated terminal TIR invariant.
    pub(crate) fn lower_op(&mut self, b: &mut B, at: &Position<'_, B>, op: &TirOp) {
        match op.opcode {
            OpCode::ExceptionPending => self.exception_pending_op(b, op),
            OpCode::FrameEntryAdmits | OpCode::FrameRegionAdmits => self.frame_admits(b, op),
            OpCode::TryAcquirePackedBuffer2d => self.acquire_packed_buffer(b, op),
            OpCode::SplicedFrameSlot => {
                let slot = b.entry_slot("spliced_frame_identity");
                let zero = b.constant(0);
                b.store_slot(slot, zero);
                let address = b.slot_pointer(slot);
                let address = b.address_to_word(address);
                self.bind(op.results[0], b.word_value(address), HeldCarrier::RawI64);
            }
            OpCode::SplicedFrameObserved => {
                let address = self.operands().resolve(b, op.operands[0]);
                let address = b.expect_word(address);
                let address = b.word_to_address(address);
                let bindings = b.load_word(address, 0);
                let zero = b.constant(0);
                let observed = b.int_compare(RichCompareOp::Ne, bindings, zero);
                self.bind(op.results[0], b.bit_value(observed), HeldCarrier::RawBool);
            }
            OpCode::AsyncWorkPending => {
                let pending = b.async_work_pending();
                if let Some(&result) = op.results.first() {
                    let pending = b.bit_value(pending);
                    self.bind(result, pending, HeldCarrier::RawBool);
                }
            }
            OpCode::CheckException => self.check_exception_op(b, at, op),
            OpCode::Copy if op.origin == Some(molt_ir::OpKind::CallAsync) => {
                if !self.call_async(b, op) {
                    self.fatal("call_async requires a result and a valid task constructor");
                }
            }
            OpCode::AllocTask => self.alloc_task(b, op),
            OpCode::FrameContextSet => self.frame_context_set(b, op),
            OpCode::IsPending => self.is_pending(b, op),
            OpCode::StateSet | OpCode::TaskWait => {
                let Some(frame) = at.poll_frame else {
                    self.fatal(format!(
                        "{:?} requires exactly one word-sized poll frame parameter",
                        op.opcode
                    ));
                    return;
                };
                if op.opcode == OpCode::StateSet {
                    self.state_set(b, op, frame);
                } else {
                    self.task_wait(b, op, frame);
                }
            }
            OpCode::ImportFrom => self.module_call(b, op, RuntimeFn::ModuleGetAttr, 2),
            OpCode::ClosureLoad | OpCode::ClosureStore => self.closure_slot_op(b, op),
            // A direct call's inline recursion charge.
            OpCode::RecursionAdmits | OpCode::RecursionCount | OpCode::RecursionRelease => {
                let thread = b.thread_record_word();
                let charge = match op.opcode {
                    OpCode::RecursionAdmits => RecursionCharge::Admits,
                    OpCode::RecursionCount => RecursionCharge::Count,
                    OpCode::RecursionRelease => RecursionCharge::Release,
                    other => unreachable!("{other:?} is not a recursion charge op"),
                };
                if let Some(admitted) = b.recursion_charge(charge, thread) {
                    let admitted = b.bit_value(admitted);
                    self.bind(op.results[0], admitted, HeldCarrier::RawBool);
                }
            }
            OpCode::UnpackSequence | OpCode::UnpackStar => assert!(
                self.unpack_op(b, op),
                "verified {:?} must lower through the canonical runtime ABI",
                op.opcode
            ),
            OpCode::ObjectNewBound | OpCode::ObjectAllocPlanned => {
                let Some(&class) = op.operands.first() else {
                    panic!("{:?} requires class operand", op.opcode);
                };
                self.object_alloc(b, op, Some(class));
            }
            molt_ir::terminal_runtime_call_opcodes!() => self.fatal(format!(
                "{:?} must lower to CallRuntime before code generation",
                op.opcode
            )),
            // `next(iterator)`: the next value, or the exhaustion sentinel.
            OpCode::IterNext | OpCode::ForIter => {
                let abi = RuntimeFn::IterNext
                    .boxed_abi()
                    .filter(|abi| abi.arity() == 1)
                    .expect("molt_iter_next must have a generated boxed ABI");
                self.boxed_runtime_call(b, op, abi);
            }
            OpCode::IterNextUnboxed => assert!(
                self.iterator_out_words(b, op, RuntimeFn::IterNextUnboxed, 1, "iter_next_unboxed"),
                "IterNextUnboxed requires exactly one iterator operand"
            ),
            OpCode::SequenceIterStep => self.sequence_iter_step(b, op),
            OpCode::IterNextUnpack2 => assert!(
                op.results.len() == 3
                    && self.iterator_out_words(
                        b,
                        op,
                        RuntimeFn::IterNextUnpack2,
                        2,
                        "iter_next_unpack2"
                    ),
                "IterNextUnpack2 requires one iterator operand and three results"
            ),
            OpCode::ConstInt
            | OpCode::ModuleSlot
            | OpCode::ConstFloat
            | OpCode::ConstBool
            | OpCode::ConstNone
            | OpCode::ConstStr
            | OpCode::ConstBigInt
            | OpCode::ConstBytes
            | OpCode::StringLiteralCellReady => constants::lower(self, b, op),
            // Arithmetic, comparison, bitwise, unary, identity, membership,
            // selection, truth and the late stage's word primitives.
            OpCode::Add
            | OpCode::InplaceAdd
            | OpCode::Sub
            | OpCode::InplaceSub
            | OpCode::Mul
            | OpCode::InplaceMul
            | OpCode::Div
            | OpCode::FloorDiv
            | OpCode::Mod
            | OpCode::Pow
            | OpCode::CheckedAdd
            | OpCode::CheckedMul
            | OpCode::TryBuffer2dLoadI64
            | OpCode::TryBuffer2dStoreI64
            | OpCode::LoadPackedBuffer2d
            | OpCode::StorePackedBuffer2d
            | OpCode::Neg
            | OpCode::Pos
            | OpCode::Not
            | OpCode::BitNot
            | OpCode::Eq
            | OpCode::Ne
            | OpCode::Lt
            | OpCode::Le
            | OpCode::Gt
            | OpCode::Ge
            | OpCode::Is
            | OpCode::IsNot
            | OpCode::In
            | OpCode::NotIn
            | OpCode::BitAnd
            | OpCode::BitOr
            | OpCode::BitXor
            | OpCode::Shl
            | OpCode::Shr
            | OpCode::And
            | OpCode::Or
            | OpCode::Bool
            | OpCode::IsInlineInt
            | OpCode::UnboxInlineInt
            | OpCode::IsFloatWord
            | OpCode::UnboxFloatWord
            | OpCode::IntToFloat
            | OpCode::FloatSqrt
            | OpCode::IsBoolWord
            | OpCode::UnboxBoolWord
            | OpCode::BoxInlineInt => self.operator_op(b, op),
            OpCode::CodeIs => self.code_is_op(b, op),
            OpCode::DirectCall => self.guarded_direct_call_op(b, op),
            OpCode::FunctionClosure => self.function_closure_op(b, op),
            OpCode::CallRuntime => {
                let runtime = op
                    .runtime
                    .expect("verified: CallRuntime carries its runtime entry");
                match runtime {
                    RuntimeFn::SplicedFrameLink | RuntimeFn::SplicedFrameFinish => {
                        self.spliced_frame_call(b, op, runtime);
                    }
                    RuntimeFn::CpythonAbiRunStaticExtensionInit | RuntimeFn::NativeForwardF32 => {
                        self.native_transaction(b, op, runtime);
                    }
                    _ => match runtime.boxed_abi() {
                        Some(abi) => self.boxed_runtime_call(b, op, abi),
                        None => self.raw_runtime_call(b, op, runtime),
                    },
                }
            }
            OpCode::BoxVal => self.box_op(b, op),
            OpCode::UnboxVal => self.unbox_op(b, op),
            OpCode::IncRef | OpCode::DecRef => {
                assert!(self.apply_reference_effect(b, op));
            }
            // No opcode table names the backend's lowering set, so this stays
            // an assertion; the check is the verifier at entry (walk.rs
            // verify_operation_shapes), which refuses a custody end here.
            OpCode::CustodyEnd => self.fatal(
                "a custody end reached code generation; drop insertion resolves every custody end",
            ),
            OpCode::LoadAttr
            | OpCode::ProbeInlineField
            | OpCode::StoreAttr
            | OpCode::DelAttr
            | OpCode::Index
            | OpCode::StoreIndex
            | OpCode::DelIndex => self.object_op(b, op),
            OpCode::Call if op.origin == Some(molt_ir::OpKind::InvokeFfi) => {
                self.invoke_ffi_op(b, op)
            }
            OpCode::Call | OpCode::CallClassCandidate => self.call_op(b, op),
            // DeleteVar defines the local's new SSA value as the missing
            // sentinel; the drop fact plane owns the previous occupant.
            OpCode::DeleteVar => self.delete_var_op(b, op),
            OpCode::Alloc => self.alloc_op(b, op),
            OpCode::CallMethod => {
                if let Some(builtin) = op.runtime {
                    if !self.runtime.contains(builtin) {
                        self.fatal(format!(
                            "bound builtin {} is unavailable in this runtime",
                            builtin.symbol()
                        ));
                    } else {
                        let result = self.operands().bound_builtin_call(b, op, builtin);
                        let value = b.word_value(result);
                        self.bind_owned(b, op, value);
                    }
                } else {
                    self.call_method_op(b, op);
                }
            }
            OpCode::LoadMethod | OpCode::LoadSpecialMethod | OpCode::LoadSuperMethod => {
                self.load_method_op(b, op)
            }
            OpCode::CallLoadedMethod => self.call_loaded_method_op(b, op),
            OpCode::CallargsPushMethodReceiver => self.push_method_receiver_op(b, op),
            OpCode::CallBuiltin => self.call_builtin_op(b, op),
            OpCode::StringSplitFieldSpan => self.split_field_span_op(b, op),
            OpCode::StringSplitFieldOrdAtBounds | OpCode::StringSplitFieldEqAtBounds => {
                self.split_field_read_op(b, op);
            }
            // Raw boxed frame allocation is not implemented: a naked word of
            // stack cannot stand in for a tagged object payload.
            OpCode::StackAlloc => {
                self.fatal(crate::tir::target_info::BOXED_STACK_ALLOCATION_UNSUPPORTED);
            }
            // Stack storage is reclaimed by the epilogue: nothing to emit.
            OpCode::Free => {}
            OpCode::BuildList | OpCode::BuildDict | OpCode::BuildTuple | OpCode::BuildSlice => {
                self.container_op(b, op)
            }
            OpCode::BuildSet => self.set_aggregate_op(b, op, RuntimeFn::SetNew, RuntimeFn::SetAdd),
            OpCode::Raise => self.raise_op(b, op),
            OpCode::FrameSetLocation => {
                self.frame_op(b, op, at.frame, at.poll_frame, false);
            }
            OpCode::Copy => {
                let previous_unowned = at.unowned_homes.contains(&(at.source, at.op_index));
                if !self.frame_op(b, op, at.frame, at.poll_frame, previous_unowned)
                    && !self.preserved_op(b, op, at.frame.record())
                {
                    self.copy_op(b, op);
                }
            }
            OpCode::NativeSymbolAddr => self.native_symbol_addr_op(b, op),
            OpCode::CallNative => self.call_native_op(b, op),
            OpCode::WarnStderr => self.warn_stderr_op(b, op),
            // A function object's defaults mutation stamp; it observes
            // mutable runtime state, so the read always survives.
            OpCode::FunctionDefaultsVersion => self.function_defaults_version_op(b, op),
            OpCode::ModuleImportClosed
            | OpCode::GlobalSlotBase
            | OpCode::GlobalSlotGet
            | OpCode::StaticCellBase
            | OpCode::StaticCellLoad
            | OpCode::StaticCellSet => self.global_op(b, op),
            // Region markers: control flow already carries their meaning.
            OpCode::TryStart | OpCode::TryEnd | OpCode::StateBlockStart | OpCode::StateBlockEnd => {
            }
            OpCode::ScfFor | OpCode::ScfIf | OpCode::ScfWhile | OpCode::ScfYield => {
                self.fatal(format!(
                    "{:?} must lower to CFG before code generation",
                    op.opcode
                ));
            }
            OpCode::StateSwitch => {
                self.fatal("StateSwitch must lower to a StateDispatch terminator")
            }
            OpCode::StateYield | OpCode::StateTransition => self.fatal(format!(
                "{:?} must lower to explicit activation exits before code generation",
                op.opcode
            )),
            OpCode::Yield | OpCode::YieldFrom => self.fatal(format!(
                "{:?} must lower to explicit poll/resume blocks before code generation",
                op.opcode
            )),
        }
    }
}

impl<B: CodegenBuilder> FunctionCx<'_, B> {
    /// `ExceptionPending`: whether an exception is pending, as an exact
    /// raw bool. It observes mutable runtime state, so it never folds.
    fn exception_pending_op(&mut self, b: &mut B, op: &TirOp) {
        let thread = b.thread_record_word();
        let word = pending::exception_pending_word(b, thread);
        let named = b.word_value(word);
        b.set_name(named, "exc_pending_word");
        if let Some(&result) = op.results.first() {
            let zero = b.constant(0);
            let pending = b.int_compare(RichCompareOp::Ne, word, zero);
            let pending = b.bit_value(pending);
            b.set_name(pending, "exc_pending_bool");
            self.bind(result, pending, HeldCarrier::RawBool);
        }
    }
}

impl<B: CodegenBuilder> FunctionCx<'_, B> {
    /// `CheckException`: when an exception is pending, take the op's
    /// explicit exceptional successor with its handler payload. An
    /// async-work poll services pending work first and answers its own
    /// pending word. An unwind edge branches straight to the successor; an
    /// origin edge first publishes the site's location and captures the
    /// frame's traceback entry (`molt_exception_frame_origin`), which reads
    /// the frame's homes, or none when the function has none.
    fn check_exception_op(&mut self, b: &mut B, at: &Position<'_, B>, op: &TirOp) {
        let Some(label) = op.exception_label() else {
            self.fatal("check_exception requires an explicit exceptional successor label");
            return;
        };
        let pending = if op.is_async_work_poll() {
            self.async_work_poll(b, false, at.frame.record(), op.frame_location())
        } else {
            let thread = b.thread_record_word();
            pending::exception_pending_word(b, thread)
        };
        let named = b.word_value(pending);
        b.set_name(named, "check_exc_word");
        if let Some(&result) = op.results.first() {
            self.bind(result, named, HeldCarrier::Boxed);
        }
        let Some(&target) = at.exception_targets.get(&label) else {
            self.fatal(format!(
                "check_exception target label {label} has no unique block in the label map"
            ));
            return;
        };
        let Some(&target_block) = at.blocks.get(&target) else {
            self.fatal(format!(
                "check_exception target block {target:?} is not present in the block map"
            ));
            return;
        };
        let edge = op
            .exception_edge_body()
            .expect("verified exceptional edge body");
        let continued = b.create_block("check_exc_cont");
        let zero = b.constant(0);
        let raised = b.int_compare(RichCompareOp::Ne, pending, zero);
        let named = b.bit_value(raised);
        b.set_name(named, "check_exc_pending");
        let mut diagnostics = Vec::new();
        match edge {
            ExceptionEdgeBody::Unwind => {
                let passed = self.edges(at).arguments(
                    b,
                    at.source,
                    "check-exception-unwind-edge",
                    target,
                    op.exception_payload(),
                    &mut diagnostics,
                );
                b.branch_if(raised, (target_block, &passed), (continued, &[]));
            }
            ExceptionEdgeBody::Origin { location, capture } => {
                let origin = b.create_block("check_exc_origin");
                b.branch_if(raised, (origin, &[]), (continued, &[]));
                b.switch_to_block(origin);
                let homes = at.frame.record();
                // The site's own location; the normal path stores nothing.
                if let Some(location) = location {
                    let homes = homes.expect("location publication requires a frame");
                    super::frame::store_location(b, homes, location);
                }
                let homes = match homes {
                    Some(slot) => b.load_slot(slot),
                    None => b.constant(0),
                };
                let capture = b.runtime_callee(capture);
                let homes = b.word_value(homes);
                b.call(capture, &[homes]);
                let passed = self.edges(at).arguments(
                    b,
                    at.source,
                    "check-exception-origin-edge",
                    target,
                    op.exception_payload(),
                    &mut diagnostics,
                );
                b.jump(target_block, &passed);
            }
        }
        for diagnostic in diagnostics {
            self.fatal(diagnostic);
        }
        b.switch_to_block(continued);
    }

    /// The edges of the function being walked, at `at`.
    fn edges<'e>(&'e self, at: &'e Position<'_, B>) -> Edges<'e, B> {
        Edges {
            func: self.func,
            plan: self.plan,
            values: self.values,
            blocks: at.blocks,
        }
    }

    /// Service pending async work, then answer the pending-exception word: a
    /// cold call when the thread's work word is set (it publishes the
    /// frame's `location` first, since serviced work is Python code that can
    /// read this frame), else the thread record's exception byte. With
    /// `payload` the answer is the pending exception itself, or None.
    pub(crate) fn async_work_poll(
        &mut self,
        b: &mut B,
        payload: bool,
        record: Option<B::Slot>,
        location: Option<i64>,
    ) -> B::Word {
        let has_work = b.async_work_pending();
        let thread = b.thread_record_word();
        let cold = b.create_block("async_poll_cold");
        let fast = b.create_block("async_poll_fast");
        let done = b.create_block("async_poll_done");
        let answer = b.append_block_param(done, MachineKind::Word);
        b.branch_if(has_work, (cold, &[]), (fast, &[]));
        b.switch_to_block(cold);
        if let Some(location) = location {
            let homes = record.expect("location publication requires a frame");
            super::frame::store_location(b, homes, location);
        }
        let service = b.runtime_callee(if payload {
            RuntimeFn::AsyncWorkPollAndExceptionLastPending
        } else {
            RuntimeFn::AsyncWorkPollAndExceptionPending
        });
        let serviced = b
            .call_cold(service, &[])
            .expect("the async-work service answers a word");
        b.jump(done, &[serviced]);
        b.switch_to_block(fast);
        if payload {
            let byte = b.load_byte(
                thread,
                molt_codegen_abi::THREAD_RECORD_EXCEPTION_PENDING_OFFSET,
            );
            let byte = b.zero_extend(byte);
            let capture = b.create_block("async_poll_capture_exception");
            let zero = b.constant(0);
            let raised = b.int_compare(RichCompareOp::Ne, byte, zero);
            let none = b.constant(molt_codegen_abi::box_none_bits() as u64);
            b.branch_if(raised, (capture, &[]), (done, &[b.word_value(none)]));
            b.switch_to_block(capture);
            let observed = b
                .call_runtime(RuntimeFn::ExceptionLastPending, &[])
                .expect("the pending-exception reader answers a word");
            b.jump(done, &[b.word_value(observed)]);
        } else {
            // A set hint can belong to a stale task; the shared reader
            // confirms the current task, as ordinary exception checks do.
            let observed = pending::exception_pending_word(b, thread);
            b.jump(done, &[b.word_value(observed)]);
        }
        b.switch_to_block(done);
        b.expect_word(answer)
    }
}

impl<B: CodegenBuilder> FunctionCx<'_, B> {
    /// A module or import operation: a positional boxed runtime call of
    /// `function` over the first `arity` operands, each borrowed through one
    /// custody; the owned result is bound or released.
    fn module_call(&mut self, b: &mut B, op: &TirOp, function: RuntimeFn, arity: usize) {
        let callee = b.runtime_callee(function);
        let args: Vec<RuntimeArg<B::Value>> = op.operands[..arity]
            .iter()
            .map(|&operand| RuntimeArg::Operand(operand))
            .collect();
        self.runtime_call(
            b,
            op,
            CallTarget::Callee(callee),
            &args,
            ResultCustody::canonical(function, arity),
            "module_call",
            function.symbol(),
        );
    }

    /// `ClosureLoad` and `ClosureStore`: the shared closure slot bodies
    /// address the owner's payload directly, so the owner's first word is an
    /// object address (a boxed pointer unboxed; a poll frame's raw `self`
    /// unchanged), and the typed payload carries the slot's byte offset. A load is
    /// returned retained; a store retains the borrowed value and answers
    /// None.
    fn closure_slot_op(&mut self, b: &mut B, op: &TirOp) {
        let owner = self.operands().resolve(b, op.operands[0]);
        let owner = super::scalar::word_of(b, owner);
        let owner = molt_codegen_abi::boxed_word::generate_ptr_payload(b, owner);
        let offset = op.activation_slot_offset().unwrap_or(0) as u64;
        let offset = b.constant(offset);
        let admission = b.refcount_admission();
        if op.opcode == OpCode::ClosureLoad {
            let args = [
                b.word_value(owner),
                b.word_value(offset),
                b.word_value(admission),
            ];
            let loaded = b.site(SiteBody::ClosureLoad, &args);
            b.set_name(loaded, "closure_load");
            self.bind_owned(b, op, loaded);
        } else {
            let words = [owner, offset].map(|word| RuntimeArg::Word(b.word_value(word)));
            let admission = RuntimeArg::Word(b.word_value(admission));
            self.runtime_call(
                b,
                op,
                CallTarget::Site(SiteBody::ClosureStore),
                &[
                    words[0],
                    words[1],
                    RuntimeArg::Operand(op.operands[1]),
                    admission,
                ],
                ResultCustody::Unowned,
                "closure_store",
                "closure_store",
            );
        }
    }
}

/// Validate the body before either backend allocates its machine function.
pub(crate) struct PreparedFunction<'a> {
    func: &'a TirFunction,
    frame: super::frame::FrameLayout,
}

impl<'a> PreparedFunction<'a> {
    pub(crate) fn new(func: &'a TirFunction) -> Result<Self, Vec<String>> {
        crate::tir::verify::verify_operation_shapes(func).map_err(|errors| {
            errors
                .into_iter()
                .map(|error| format!("{}: {error}", func.name))
                .collect::<Vec<_>>()
        })?;
        if !func.contains_block(func.entry_block) {
            return Err(vec![format!(
                "{}: entry block {:?} is missing from TIR block map",
                func.name, func.entry_block
            )]);
        }
        let frame = super::frame::FrameLayout::for_function(func)
            .map_err(|error| vec![error.diagnostic(&func.name)])?;
        Ok(Self { func, frame })
    }
}

/// What a backend lends the walk for one function.
pub(crate) struct FunctionInput<'a, B: CodegenBuilder> {
    pub(crate) body: PreparedFunction<'a>,
    pub(crate) own_abi: &'a NativeFunctionLinkageAbi,
    pub(crate) plan: &'a ProducerCarrierPlan,
    pub(crate) physical_entry: B::Block,
    /// The function's physical parameters after the execution context, in
    /// its linkage row's order.
    pub(crate) entry: &'a [B::Value],
    /// Each compiled function's frozen linkage row, by linker symbol; the
    /// function's own row declares its parameters and result.
    pub(crate) linkage: &'a BTreeMap<String, NativeFunctionLinkageAbi>,
    pub(crate) functions: &'a molt_ir::FunctionTable,
    pub(crate) runtime: &'a RuntimeFnSet,
}

/// A daemon may serve requests with different instrumentation settings.
fn trace_stride(
    environment: &molt_ir::backend_environment::BackendEnvironment,
    name: &str,
) -> Option<usize> {
    use molt_ir::backend_environment::BackendEnv;
    let setting = environment.var(BackendEnv::MOLT_TRACE_OP_PROGRESS).ok()?;
    let (filter, stride) = setting
        .trim()
        .split_once(':')
        .unwrap_or((setting.trim(), ""));
    let filter = filter.trim();
    if filter.is_empty()
        || !(filter == "1" || filter.eq_ignore_ascii_case("all") || name.contains(filter))
    {
        return None;
    }
    Some(
        stride
            .trim()
            .parse()
            .ok()
            .filter(|&stride| stride > 0)
            .unwrap_or(5000),
    )
}

/// Lower the prepared function through `b`, which stands in the function's empty
/// physical entry block. The physical entry converts parameters from their
/// linkage carriers. A TIR entry with incoming edges receives them through
/// block parameters; a predecessor-free entry uses them directly. Blocks
/// are walked in reverse postorder; each takes its parameters before any
/// branch to it is built. Invalid terminal operations refuse the function.
pub(crate) fn lower_function<B: super::frame::RecordPlacement>(
    environment: &molt_ir::backend_environment::BackendEnvironment,
    b: &mut B,
    input: FunctionInput<'_, B>,
) -> Result<(), Vec<String>> {
    let FunctionInput {
        body: PreparedFunction {
            func,
            frame: layout,
        },
        own_abi: own,
        plan,
        physical_entry,
        entry,
        linkage,
        functions,
        runtime,
    } = input;
    use crate::tir::dominators::{
        build_pred_map, exception_labels_to_blocks, exception_transfer_target,
        executable_reverse_postorder,
    };
    let entry_id = func.entry_block;
    let rpo = executable_reverse_postorder(func);
    let exception_targets = exception_labels_to_blocks(&func.label_id_map);
    let predecessors = std::cell::LazyCell::new(|| build_pred_map(func));
    let loops = std::cell::OnceCell::new();
    let inline_blocks = crate::tir::passes::fast_path_expansion::FastPathBlocks::of(func, || {
        loops.get_or_init(|| {
            <crate::tir::analysis::LoopForest as crate::tir::analysis::Analysis>::compute(func)
        })
    });
    b.set_inline_fast_paths(inline_blocks.contains(entry_id));
    let exceptional_entry = exception_targets.values().any(|&target| target == entry_id);
    let entry_has_predecessor = rpo.iter().any(|id| {
        let block = func.block(*id);
        block.terminator.has_successor(entry_id)
            || exceptional_entry
                && block
                    .ops
                    .iter()
                    .any(|op| exception_transfer_target(op, &exception_targets) == Some(entry_id))
    });

    // The TIR entry first, then every other block by id.
    let mut ids: Vec<BlockId> = func.block_ids().collect();
    ids.sort_by_key(|id| (*id != entry_id, id.0));
    let blocks: HashMap<BlockId, B::Block> = ids
        .iter()
        .map(|&id| {
            let block = if id == entry_id && !entry_has_predecessor {
                physical_entry
            } else {
                b.create_block(&format!("bb{}", id.0))
            };
            (id, block)
        })
        .collect();
    let mut values = ValueTable::with_capacity(func.next_value);
    for &id in &rpo {
        if id == entry_id && !entry_has_predecessor {
            continue;
        }
        for arg in &func.block(id).args {
            let held = HeldCarrier::of(&plan.effective_value_type(arg.id, &arg.ty));
            let value = b.append_block_param(blocks[&id], control::carrier_kind(held));
            values.set_value(arg.id, value);
            values.set_repr(arg.id, held);
        }
    }
    let diagnostics = RefCell::new(Vec::new());
    let fatal = |message: String| {
        diagnostics
            .borrow_mut()
            .push(format!("{}: {message}", func.name))
    };
    // The physical entry: each parameter in the TIR entry's carrier.
    let entry_block = func.block(entry_id);
    let mut entry_args = Vec::new();
    for (index, arg) in entry_block.args.iter().enumerate() {
        let effective = plan.effective_value_type(arg.id, &arg.ty);
        let held = HeldCarrier::of(&effective);
        let kind = control::carrier_kind(held);
        let value = match (entry.get(index), own.param_types.get(index)) {
            (Some(&param), Some(ty)) => {
                control::coerce(b, plan, param, HeldCarrier::of(ty), None, &effective)
                    .unwrap_or_else(|| {
                        fatal(format!(
                            "entry parameter {index} of linkage type {ty:?} cannot hold %{} as {effective:?}",
                            arg.id.0
                        ));
                        b.placeholder(kind)
                    })
            }
            // Initial invocation has no predecessor value for these resume
            // phis. Each real backedge passes its own typed values.
            (None, None) if entry_has_predecessor => b.placeholder(kind),
            _ => {
                fatal(format!(
                    "entry block argument %{} at index {index} has no corresponding function parameter",
                    arg.id.0
                ));
                b.placeholder(kind)
            }
        };
        if entry_has_predecessor {
            entry_args.push(value);
        } else {
            values.set_value(arg.id, value);
            values.set_repr(arg.id, held);
        }
    }
    let call_sites = Cell::new(0);
    let poll_frame = match entry {
        [value] if b.kind(*value) == MachineKind::Word => Some(b.expect_word(*value)),
        _ => None,
    };
    let frame = layout.activate(b, func.execution_context, |b| {
        let mut cx = FunctionCx {
            func,
            plan,
            values: &mut values,
            diagnostics: &diagnostics,
            runtime,
            linkage,
            functions,
            call_sites: &call_sites,
        };
        returns::emit_return(&mut cx, b, own, returns::FunctionExit::EntryAbort, None);
    });
    let trace = trace_stride(environment, &func.name).map(|stride| {
        use molt_ir::backend_environment::BackendEnv;
        let verbose = environment
            .var(BackendEnv::MOLT_TRACE_OP_PROGRESS_STDERR)
            .as_deref()
            == Ok("1");
        let name = b.bytes_constant(func.name.as_bytes(), "__molt_trace_name_", "");
        let name = b.address_to_word(name);
        let len = b.constant(func.name.len() as u64);
        (stride, verbose, name, len)
    });
    let unowned_homes = if trace.is_none() {
        layout.unowned_home_releases(func, &rpo, &exception_targets, plan)
    } else {
        Default::default()
    };
    let witnesses = super::proof_witness::witnesses_enabled(environment);
    if witnesses {
        // Every executed Python body enters a compiled prologue, so this one
        // count sees finalizers, weakref callbacks and C-API callbacks too.
        super::proof_witness::count_python_entry(b);
    }
    let mut op_index = 0usize;
    if entry_has_predecessor {
        b.jump(blocks[&entry_id], &entry_args);
    }
    let packed_branches =
        super::checked_control::CheckedBranch::packed(func, &rpo, &exception_targets, || {
            &predecessors
        });
    'block: for &id in &rpo {
        if id != entry_id || entry_has_predecessor {
            b.switch_to_block(blocks[&id]);
        }
        b.set_inline_fast_paths(inline_blocks.contains(id));
        let block = func.block(id);
        let mut at = Position {
            source: id,
            op_index: 0,
            frame,
            unowned_homes: &unowned_homes,
            poll_frame,
            blocks: &blocks,
            exception_targets: &exception_targets,
        };
        let mut cx = FunctionCx {
            func,
            plan,
            values: &mut values,
            diagnostics: &diagnostics,
            runtime,
            linkage,
            functions,
            call_sites: &call_sites,
        };
        for (index_in_block, op) in block.ops.iter().enumerate() {
            if let Some((stride, verbose, name, len)) = trace
                && op_index.is_multiple_of(stride)
            {
                if verbose {
                    eprintln!(
                        "[molt-native-op] func={} op={op_index} kind={:?} block={id:?} filled=false",
                        func.name, op.opcode
                    );
                }
                let index = b.constant(op_index as u64);
                b.call_runtime(RuntimeFn::DebugTrace, &[name, len, index]);
            }
            let ordinal = op_index;
            op_index += 1;
            at.op_index = index_in_block;
            // The checked build (HF-1029) tests each proof the op carries on
            // its successful continuation. The flag adds witness code only;
            // it gates no lowering decision, so the checked build compiles
            // what the unchecked build compiles.
            let before = witnesses.then(|| cx.witness_before(b, op));
            if index_in_block + 1 == block.ops.len()
                && let Some(branch) = packed_branches.get(&id)
                && cx.try_buffer_branch(b, op, blocks[&branch.miss], branch.raw)
            {
                // A fused op continues to its hit block: witness it there.
                if let Some(before) = before {
                    cx.witness_after(b, op, before, ordinal);
                }
                b.jump(blocks[&branch.hit], &[]);
                continue 'block;
            }
            cx.lower_op(b, &at, op);
            if let Some(before) = before {
                cx.witness_after(b, op, before, ordinal);
            }
        }
        let mut edge_diagnostics = Vec::new();
        let edges = Edges {
            func,
            plan,
            values: cx.values,
            blocks: &blocks,
        };
        if edges.terminator(b, id, &block.terminator, &mut edge_diagnostics) {
            diagnostics.borrow_mut().extend(edge_diagnostics);
            continue;
        }
        match &block.terminator {
            Terminator::Return { values: returned } => {
                returns::emit_return(
                    &mut cx,
                    b,
                    own,
                    returns::FunctionExit::Return(returned.first().copied()),
                    frame.owned(),
                );
            }
            Terminator::Unwind => {
                returns::emit_return(
                    &mut cx,
                    b,
                    own,
                    returns::FunctionExit::Unwind,
                    frame.owned(),
                );
            }
            Terminator::StateDispatch {
                cases,
                default,
                default_args,
            } => match poll_frame {
                Some(frame) => {
                    edges.dispatch_state(
                        b,
                        id,
                        frame,
                        cases,
                        (*default, default_args),
                        &mut edge_diagnostics,
                    );
                }
                None => {
                    cx.fatal("a state dispatch needs the poll's frame parameter");
                    b.unreachable();
                }
            },
            other => unreachable!("Edges lowers {other:?}"),
        }
        diagnostics.borrow_mut().extend(edge_diagnostics);
    }
    // A block the walk never reaches still ends in a terminator.
    if rpo.len() != ids.len() {
        let reachable: molt_ir::deterministic_hash::HashSet<_> = rpo.into_iter().collect();
        for id in &ids {
            if !reachable.contains(id) {
                b.switch_to_block(blocks[id]);
                b.unreachable();
            }
        }
    }
    let diagnostics = diagnostics.into_inner();
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(diagnostics)
    }
}

#[cfg(all(test, feature = "native-backend"))]
mod tests {
    //! Whole functions through the walk, compiled as Cranelift machine code
    //! and called. The oracle is each function's Python meaning.

    use super::*;
    use crate::codegen_ssa::scalar::tests::Value;
    use crate::native_backend::codegen_builder::machine::{
        ThreadState, linked_runtime_entries, run_function, run_function_in,
    };
    use crate::tir::blocks::TirBlock;
    use crate::tir::ops::OpPayload;
    use crate::tir::types::TirType;
    use crate::tir::values::{TirValue, ValueId};
    use molt_codegen_abi::inline_refcount::RefcountOperation;

    const OBJECT: u64 = molt_codegen_abi::box_ptr_bits(0x2000) as u64;

    /// The test function's own linkage row: boxed parameters and a boxed result.
    fn row(func: &TirFunction) -> BTreeMap<String, NativeFunctionLinkageAbi> {
        let abi = NativeFunctionLinkageAbi {
            source_signature: crate::ir::ExternFunctionSignature {
                arity: func.param_types.len(),
                has_closure: false,
                returns_value: true,
                execution_context: func.execution_context,
            },
            parameter_custody: Vec::new(),
            param_types: vec![TirType::DynBox; func.param_types.len()],
            return_type: Some(TirType::DynBox),
            return_availability: Default::default(),
        };
        BTreeMap::from([(func.name.clone(), abi)])
    }

    /// Walk `func` and call it on `args`; the fact is the walk's verdict.
    fn walk(
        func: &TirFunction,
        args: &[u64],
    ) -> crate::codegen_ssa::differential::Run<Result<(), Vec<String>>> {
        walk_in(func, args, ThreadState::default())
    }

    fn walk_in(
        func: &TirFunction,
        args: &[u64],
        state: ThreadState,
    ) -> crate::codegen_ssa::differential::Run<Result<(), Vec<String>>> {
        walk_linked(
            func,
            args,
            state,
            &row(func),
            &molt_ir::FunctionTable::default(),
        )
    }

    fn walk_linked(
        func: &TirFunction,
        args: &[u64],
        state: ThreadState,
        linkage: &BTreeMap<String, NativeFunctionLinkageAbi>,
        functions: &molt_ir::FunctionTable,
    ) -> crate::codegen_ssa::differential::Run<Result<(), Vec<String>>> {
        run_function_in(args, state, |b, params| {
            lower_probe(func, linkage, functions, b, params)
        })
    }

    fn lower_probe(
        func: &TirFunction,
        linkage: &BTreeMap<String, NativeFunctionLinkageAbi>,
        functions: &molt_ir::FunctionTable,
        b: &mut crate::native_backend::codegen_builder::NativeCodegen<'_, '_>,
        params: &[cranelift_codegen::ir::Value],
    ) -> Result<(), Vec<String>> {
        let plan = ProducerCarrierPlan::default();
        let runtime = crate::codegen_ssa::differential::every_runtime_entry();
        let physical_entry = b.words.builder.current_block().unwrap();
        lower_function(
            &Default::default(),
            b,
            FunctionInput {
                body: PreparedFunction::new(func).unwrap(),
                own_abi: &linkage[&func.name],
                plan: &plan,
                physical_entry,
                entry: params,
                linkage,
                functions,
                runtime: &runtime,
            },
        )
    }

    fn op(opcode: OpCode, operands: &[u32], results: &[u32], payload: Option<OpPayload>) -> TirOp {
        TirOp::new(
            opcode,
            operands.iter().map(|&id| ValueId(id)).collect(),
            results.iter().map(|&id| ValueId(id)).collect(),
        )
        .with_payload(payload.unwrap_or_default())
    }

    #[test]
    fn an_unlegalized_required_call_cannot_enter_runtime_dispatch() {
        let mut func = TirFunction::new(
            "walk_required_call".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let result = func.fresh_value();
        let mut call = op(OpCode::Call, &[0], &[result.0], None);
        call.origin = Some(molt_ir::OpKind::CallGuarded);
        call.callee = Some(molt_ir::FunctionId(0));
        call.set_proven_target(true);
        let block = func.block_mut(func.entry_block);
        block.ops.push(call);
        block.terminator = Terminator::Return {
            values: vec![ValueId(0)],
        };
        let run = walk(&func, &[OBJECT]);
        let errors = run
            .fact
            .expect_err("required call must have been legalized");
        assert!(
            errors
                .iter()
                .any(|error| error.contains("required compiled call"))
        );
        assert!(run.runtime_calls.is_empty());
    }

    #[test]
    fn a_parameter_crosses_a_block_parameter_to_the_return() {
        let mut func = TirFunction::new(
            "walk_identity".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let next = func.fresh_block();
        func.block_mut(func.entry_block).terminator = Terminator::Branch {
            target: next,
            args: vec![ValueId(0)],
        };
        let arg = func.fresh_value();
        func.value_types.insert(arg, TirType::DynBox);
        func.insert_block(TirBlock {
            id: next,
            args: vec![TirValue {
                id: arg,
                ty: TirType::DynBox,
            }],
            ops: vec![],
            terminator: Terminator::Return { values: vec![arg] },
        });
        let run = walk(&func, &[OBJECT]);
        assert_eq!(run.fact, Ok(()));
        assert_eq!(run.results, [Value::Word(OBJECT)]);
        assert!(run.runtime_calls.is_empty());
    }

    #[test]
    fn a_resume_entry_takes_its_extra_phi_from_the_backedge() {
        let mut func = TirFunction::new(
            "resume_entry".into(),
            vec![TirType::DynBox; 2],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let entry = func.entry_block;
        let seed = func.fresh_block();
        let finished = func.fresh_block();
        let carried = func.fresh_value();
        let stop = func.fresh_value();
        func.value_types.insert(carried, TirType::DynBox);
        func.value_types.insert(stop, TirType::Bool);
        let block = func.block_mut(entry);
        block.args.push(TirValue {
            id: carried,
            ty: TirType::DynBox,
        });
        block.terminator = Terminator::CondBranch {
            cond: ValueId(0),
            then_block: seed,
            then_args: vec![],
            else_block: finished,
            else_args: vec![],
        };
        func.insert_block(TirBlock {
            id: seed,
            args: vec![],
            ops: vec![TirOp::const_bool(false, stop)],
            terminator: Terminator::Branch {
                target: entry,
                args: vec![stop, ValueId(1), ValueId(1)],
            },
        });
        func.insert_block(TirBlock {
            id: finished,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Return {
                values: vec![carried],
            },
        });
        let yes = molt_codegen_abi::box_bool_bits(1) as u64;
        let run = walk(&func, &[yes, OBJECT]);
        assert_eq!(run.fact, Ok(()));
        assert_eq!(run.results, [Value::Word(OBJECT)]);
    }

    #[test]
    fn a_local_return_before_frame_entry_skips_runtime_cleanup() {
        let mut func = TirFunction::new(
            "early_return".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        func.execution_context = crate::ir::ExecutionContextPolicy::Local;
        func.block_mut(func.entry_block).terminator = Terminator::Return {
            values: vec![ValueId(0)],
        };
        let run = walk(&func, &[OBJECT]);
        assert_eq!(run.fact, Ok(()));
        assert_eq!(run.results, [Value::Word(OBJECT)]);
        assert!(run.runtime_calls.is_empty());
    }

    #[test]
    fn an_unproven_raw_constant_is_boxed_by_the_runtime_for_the_boxed_return() {
        let mut func = TirFunction::new(
            "walk_constant".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let seven = func.fresh_value();
        func.value_types.insert(seven, TirType::I64);
        let entry = func.block_mut(func.entry_block);
        entry.ops.push(TirOp::const_int(7, seven));
        entry.terminator = Terminator::Return {
            values: vec![seven],
        };
        let run = walk(&func, &[]);
        assert_eq!(run.fact, Ok(()));
        // No plan fact proves 7 inline-safe, so the runtime boxes it.
        assert_eq!(
            run.results,
            [Value::Word(crate::codegen_ssa::scalar::tests::HEAP_INT)]
        );
        assert_eq!(
            run.runtime_calls,
            [molt_ir::runtime_fn_generated::RuntimeFn::IntFromI64]
        );
    }

    #[test]
    fn an_op_the_walker_does_not_own_refuses_the_function_by_name() {
        let mut func = TirFunction::new(
            "walk_refused".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let iterator = func.fresh_value();
        func.value_types.insert(iterator, TirType::DynBox);
        let entry = func.block_mut(func.entry_block);
        entry
            .ops
            .push(op(OpCode::ScfYield, &[0], &[iterator.0], None));
        entry.terminator = Terminator::Return {
            values: vec![ValueId(0)],
        };
        let linkage = row(&func);
        let plan = ProducerCarrierPlan::default();
        let runtime = crate::codegen_ssa::differential::every_runtime_entry();
        let functions = molt_ir::FunctionTable::default();
        // A refused function is never called; it must still verify.
        let run = run_function(&[OBJECT], |b, params| {
            let physical_entry = b.words.builder.current_block().unwrap();
            lower_function(
                &Default::default(),
                b,
                FunctionInput {
                    body: PreparedFunction::new(&func).unwrap(),
                    own_abi: &linkage[&func.name],
                    plan: &plan,
                    physical_entry,
                    entry: params,
                    linkage: &linkage,
                    functions: &functions,
                    runtime: &runtime,
                },
            )
        });
        let Err(diagnostics) = run.fact else {
            panic!("the walk refuses ScfYield")
        };
        assert_eq!(
            diagnostics,
            ["walk_refused: ScfYield must lower to CFG before code generation"]
        );
    }

    const BOXED_NONE: u64 = molt_codegen_abi::box_none_bits() as u64;

    #[test]
    fn split_frame_publishes_location_and_returns_an_owned_capture() {
        let mut func = TirFunction::new(
            "chunk".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        func.execution_context = molt_ir::ir::ExecutionContextPolicy::Inherited;
        let (view, result) = (func.fresh_value(), func.fresh_value());
        let block = func.block_mut(func.entry_block);
        block.ops.push(TirOp::publish_location(13));
        let mut load = op(OpCode::Copy, &[], &[view.0], Some(OpPayload::FrameHome(0)));
        load.origin = Some(molt_ir::OpKind::FrameHomeLoad);
        block.ops.push(load);
        let mut capture = op(OpCode::Copy, &[view.0], &[result.0], None);
        capture.origin = Some(molt_ir::OpKind::BindingAlias);
        block.ops.push(capture);
        block.terminator = Terminator::Return {
            values: vec![result],
        };
        let mut record = [
            57u64,
            molt_codegen_abi::FrameHomeKind::Plain.code() as u64,
            OBJECT,
        ];
        let run = walk_in(
            &func,
            &[],
            ThreadState {
                frame_top: record[1..].as_mut_ptr() as u64,
                ..Default::default()
            },
        );
        assert_eq!(run.fact, Ok(()));
        assert_eq!(run.results, [Value::Word(OBJECT)]);
        assert_eq!(
            record,
            [
                13,
                molt_codegen_abi::FrameHomeKind::Plain.code() as u64,
                OBJECT
            ]
        );
        assert_eq!(run.refcounts, [(RefcountOperation::Retain, OBJECT)]);
        let missing = walk(&func, &[]);
        assert_eq!(missing.fact, Ok(()));
        assert_eq!(missing.results, [Value::Word(BOXED_NONE)]);
        assert!(missing.refcounts.is_empty());
    }

    /// The boxed bool `bit`.
    fn boxed_bool(bit: bool) -> u64 {
        molt_codegen_abi::box_bool_bits(bit as i64) as u64
    }

    /// `f()` that returns the raw bool `opcode` answers, boxed.
    fn probe(name: &str, opcode: OpCode) -> TirFunction {
        let mut func = TirFunction::new(
            name.into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let answer = func.fresh_value();
        func.value_types.insert(answer, TirType::Bool);
        let entry = func.block_mut(func.entry_block);
        entry.ops.push(op(opcode, &[], &[answer.0], None));
        entry.terminator = Terminator::Return {
            values: vec![answer],
        };
        func
    }

    #[test]
    fn exception_pending_confirms_a_set_hint_against_the_current_exception() {
        use molt_ir::runtime_fn_generated::RuntimeFn;
        let func = probe("walk_exception_pending", OpCode::ExceptionPending);
        // A clear hint answers without the runtime; a stale hint confirms
        // clear; a current exception confirms set.
        for (hint, raised, pending, confirms) in [
            (0, false, false, 0),
            (0xff, false, false, 1),
            (1, true, true, 1),
        ] {
            let state = ThreadState {
                hint,
                raised,
                work: 0,
                ..ThreadState::default()
            };
            let run = walk_in(&func, &[], state);
            assert_eq!(run.fact, Ok(()));
            assert_eq!(run.results, [Value::Word(boxed_bool(pending))]);
            assert_eq!(
                run.runtime_calls,
                vec![RuntimeFn::ExceptionPending; confirms]
            );
        }
    }

    #[test]
    fn async_work_pending_reads_the_threads_pending_work_word() {
        let func = probe("walk_async_work", OpCode::AsyncWorkPending);
        for (work, pending) in [(0, false), (1, true), (0x8000_0000, true)] {
            let state = ThreadState {
                hint: 0,
                raised: false,
                work,
                ..ThreadState::default()
            };
            let run = walk_in(&func, &[], state);
            assert_eq!(run.fact, Ok(()));
            assert_eq!(run.results, [Value::Word(boxed_bool(pending))]);
            assert!(run.runtime_calls.is_empty());
        }
    }

    /// `f(x)`: an exception check whose unwind successor (label 7) takes `x`
    /// and returns None; the normal path returns `x`.
    fn checked() -> TirFunction {
        use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
        let mut func = TirFunction::new(
            "walk_check".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let handler = func.fresh_block();
        let caught = func.fresh_value();
        let none = func.fresh_value();
        func.value_types.insert(caught, TirType::DynBox);
        func.value_types.insert(none, TirType::None);
        let mut check = op(OpCode::CheckException, &[0], &[], None).with_exception_label(7);
        check.set_exception_edge_kind(ExceptionEdgeKind::Unwind);
        let entry = func.block_mut(func.entry_block);
        entry.ops.push(check);
        entry.terminator = Terminator::Return {
            values: vec![ValueId(0)],
        };
        func.insert_block(TirBlock {
            id: handler,
            args: vec![TirValue {
                id: caught,
                ty: TirType::DynBox,
            }],
            ops: vec![op(OpCode::ConstNone, &[], &[none.0], None)],
            terminator: Terminator::Return { values: vec![none] },
        });
        func.label_id_map.insert(handler.0, 7);
        func
    }

    #[test]
    fn an_exception_check_unwinds_only_on_a_confirmed_exception() {
        let func = checked();
        for (hint, raised, answer) in [
            (0, false, OBJECT),
            (0xff, false, OBJECT),
            (1, true, BOXED_NONE),
        ] {
            let state = ThreadState {
                hint,
                raised,
                work: 0,
                ..ThreadState::default()
            };
            let run = walk_in(&func, &[OBJECT], state);
            assert_eq!(run.fact, Ok(()));
            assert_eq!(run.results, [Value::Word(answer)], "hint {hint:#x}");
        }
    }

    #[test]
    fn checked_compiled_word_and_unwind_payload_reach_their_own_returns() {
        use crate::codegen_ssa::scalar::tests::compiled_result;
        use molt_ir::function_table::FunctionRowKind;
        use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
        let mut func = checked();
        let symbol = "walker_compiled_boxed";
        let target = TirFunction::new(
            symbol.into(),
            vec![TirType::DynBox; 2],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let functions = molt_ir::FunctionTable::from_rows([(symbol, FunctionRowKind::Body)]);
        let mut linkage = row(&func);
        linkage.extend(row(&target));
        let word = func.fresh_value();
        func.value_types.insert(word, TirType::DynBox);
        let mut call = op(OpCode::Call, &[0, 0], &[word.0], None);
        call.callee = Some(molt_ir::FunctionId(0));
        let entry = func.block_mut(func.entry_block);
        entry.ops[0].bind_checked_invocation(word);
        entry.ops.insert(0, call);
        entry.terminator = Terminator::Return { values: vec![word] };
        let handler = func.block_mut(BlockId(1));
        handler.terminator = Terminator::Return {
            values: vec![handler.args[0].id],
        };

        for kind in [ExceptionEdgeKind::Unwind, ExceptionEdgeKind::Origin] {
            func.block_mut(func.entry_block).ops[1].set_exception_edge_kind(kind);
            for (raised, expected) in [
                (false, compiled_result(symbol, &[OBJECT, OBJECT])),
                (true, OBJECT),
            ] {
                let state = ThreadState {
                    hint: u8::from(raised),
                    raised,
                    ..ThreadState::default()
                };
                let run = walk_linked(&func, &[OBJECT], state, &linkage, &functions);
                assert_eq!(run.fact, Ok(()));
                assert_eq!(run.results, [Value::Word(expected)]);
            }
        }
    }

    #[test]
    fn an_origin_check_captures_the_traceback_entry_only_when_it_unwinds() {
        use molt_ir::runtime_fn_generated::RuntimeFn;
        use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
        let mut func = checked();
        let linked = |func: &TirFunction| {
            let (verdict, entries) = linked_runtime_entries(1, |b, params| {
                lower_probe(func, &row(func), &Default::default(), b, params)
            });
            verdict.expect("the exception check lowers");
            entries
        };
        let unwind_entries = linked(&func);
        let entry = func.block_mut(func.entry_block);
        entry.ops[0].set_exception_edge_kind(ExceptionEdgeKind::Origin);
        let mut origin_entries = unwind_entries.clone();
        origin_entries.push(RuntimeFn::ExceptionFrameOrigin);
        origin_entries.sort_unstable_by_key(|entry| entry.index());
        assert!(!unwind_entries.contains(&RuntimeFn::ExceptionFrameOrigin));
        assert_eq!(linked(&func), origin_entries);
        // A function with no frame homes hands the capture none.
        let run = walk(&func, &[OBJECT]);
        assert_eq!(run.fact, Ok(()));
        assert_eq!(run.results, [Value::Word(OBJECT)]);
        assert!(run.origins.is_empty());
        let raised = ThreadState {
            hint: 1,
            raised: true,
            ..ThreadState::default()
        };
        let run = walk_in(&func, &[OBJECT], raised);
        assert_eq!(run.results, [Value::Word(BOXED_NONE)]);
        assert_eq!(run.origins, [0]);
        assert_eq!(
            run.runtime_calls,
            [RuntimeFn::ExceptionPending, RuntimeFn::ExceptionFrameOrigin]
        );
    }

    #[test]
    fn an_origin_check_publishes_its_location_into_the_lent_frame_first() {
        use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
        let mut func = checked();
        func.execution_context = molt_ir::ir::ExecutionContextPolicy::Inherited;
        let entry = func.block_mut(func.entry_block);
        entry.ops[0].set_exception_edge_kind(ExceptionEdgeKind::Origin);
        entry.ops[0].set_frame_location(13);
        for (hint, raised, answer, location) in [(0, false, OBJECT, 57), (1, true, BOXED_NONE, 13)]
        {
            let mut record = [
                57u64,
                molt_codegen_abi::FrameHomeKind::Plain.code() as u64,
                OBJECT,
            ];
            let homes = record[1..].as_mut_ptr() as u64;
            let state = ThreadState {
                hint,
                raised,
                frame_top: homes,
                ..ThreadState::default()
            };
            let run = walk_in(&func, &[OBJECT], state);
            assert_eq!(run.fact, Ok(()));
            assert_eq!(run.results, [Value::Word(answer)], "raised {raised}");
            assert_eq!(record[0], location, "raised {raised}");
            let origins: &[u64] = if raised { &[homes] } else { &[] };
            assert_eq!(run.origins, origins);
        }
    }

    #[test]
    fn a_preserved_copy_lowers_through_its_family_table_or_refuses_by_name() {
        use molt_ir::runtime_fn_generated::RuntimeFn;
        let preserved = |kind: molt_ir::OpKind| {
            let mut func = TirFunction::new(
                "walk_preserved".into(),
                vec![TirType::DynBox],
                TirType::DynBox,
                molt_ir::FunctionReturnAbi::Value,
            );
            let list = func.fresh_value();
            func.value_types.insert(list, TirType::DynBox);
            let mut copy = op(OpCode::Copy, &[0], &[list.0], None);
            copy.origin = Some(kind);
            let entry = func.block_mut(func.entry_block);
            entry.ops.push(copy);
            entry.terminator = Terminator::Return { values: vec![list] };
            func
        };
        let run = walk(&preserved(molt_ir::OpKind::ListNew), &[OBJECT]);
        assert_eq!(run.fact, Ok(()));
        assert_eq!(
            run.results,
            [Value::Word(object(RuntimeFn::ListFromValues, &[OBJECT]))]
        );
        assert_eq!(run.runtime_calls, [RuntimeFn::ListFromValues]);
        // Structural phi must have become a block argument at SSA ingest.
        let run = walk(&preserved(molt_ir::OpKind::Phi), &[OBJECT]);
        let diagnostics = run
            .fact
            .expect_err("an unowned preserved kind refuses the walk");
        assert!(
            diagnostics[0].contains("unhandled preserved SimpleIR op `phi`"),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn scoped_frame_record_publishes_the_cold_poll_location_to_its_selected_record() {
        let func = checked();
        for (work, expected) in [(0, 57), (1, 13)] {
            // Each base points just past the location word, as in a physical record.
            let mut outer = [41u64, 0];
            let mut inner = [57u64, 0];
            let state = ThreadState {
                work,
                frame_top: outer[1..].as_mut_ptr() as u64,
                ..ThreadState::default()
            };
            let base = inner[1..].as_mut_ptr() as u64;
            let run = run_function_in(&[base], state, |b, params| {
                let slot = b.entry_slot("selected_frame");
                b.store_slot(slot, params[0]);
                let plan = ProducerCarrierPlan::default();
                let mut values = ValueTable::with_capacity(1);
                let diagnostics = RefCell::new(Vec::new());
                let runtime = crate::codegen_ssa::differential::every_runtime_entry();
                let mut cx = FunctionCx {
                    func: &func,
                    plan: &plan,
                    values: &mut values,
                    diagnostics: &diagnostics,
                    runtime: &runtime,
                    linkage: &Default::default(),
                    functions: &Default::default(),
                    call_sites: &Cell::new(0),
                };
                let answer = cx.async_work_poll(b, false, Some(slot), Some(13));
                let answer = b.word_value(answer);
                b.return_value(Some(answer));
            });
            assert_eq!(run.results, [Value::Word(0)]);
            assert_eq!(outer[0], 41);
            assert_eq!(inner[0], expected);
        }
    }

    #[test]
    fn a_payload_poll_answers_the_pending_exception_or_none() {
        use crate::codegen_ssa::scalar::tests::literal_word;
        use molt_ir::runtime_fn_generated::RuntimeFn;
        let func = TirFunction::new(
            "payload_poll".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        // (work, hint, raised): the answer and the runtime calls.
        for (work, hint, raised, answer, calls) in [
            (0, 0, false, BOXED_NONE, vec![]),
            (
                0,
                1,
                false,
                BOXED_NONE,
                vec![RuntimeFn::ExceptionLastPending],
            ),
            (
                0,
                1,
                true,
                literal_word(RuntimeFn::ExceptionLastPending, &[]),
                vec![RuntimeFn::ExceptionLastPending],
            ),
            (
                1,
                0,
                true,
                literal_word(RuntimeFn::AsyncWorkPollAndExceptionLastPending, &[]),
                vec![RuntimeFn::AsyncWorkPollAndExceptionLastPending],
            ),
        ] {
            let state = ThreadState {
                hint,
                raised,
                work,
                ..ThreadState::default()
            };
            let run = run_function_in(&[], state, |b, _| {
                let plan = ProducerCarrierPlan::default();
                let mut values = ValueTable::with_capacity(1);
                let diagnostics = RefCell::new(Vec::new());
                let runtime = crate::codegen_ssa::differential::every_runtime_entry();
                let mut cx = FunctionCx {
                    func: &func,
                    plan: &plan,
                    values: &mut values,
                    diagnostics: &diagnostics,
                    runtime: &runtime,
                    linkage: &Default::default(),
                    functions: &Default::default(),
                    call_sites: &Cell::new(0),
                };
                let answer = cx.async_work_poll(b, true, None, None);
                let answer = b.word_value(answer);
                b.return_value(Some(answer));
            });
            let case = format!("work {work} hint {hint}");
            assert_eq!(run.results, [Value::Word(answer)], "{case}");
            assert_eq!(run.runtime_calls, calls, "{case}");
        }
    }

    #[test]
    fn an_async_poll_services_pending_work_before_it_reads_the_exception_byte() {
        use molt_ir::runtime_fn_generated::RuntimeFn;
        let mut func = checked();
        func.execution_context = molt_ir::ir::ExecutionContextPolicy::Inherited;
        let entry = func.block_mut(func.entry_block);
        assert!(entry.ops[0].mark_async_work_poll());
        entry.ops[0].set_frame_location(21);
        // (work, hint, raised): the answer, the service calls, the location.
        for (work, hint, raised, answer, serviced, location) in [
            (0, 0, false, OBJECT, false, 57),
            (0, 1, false, OBJECT, false, 57),
            (0, 0xff, false, OBJECT, false, 57),
            (0, 1, true, BOXED_NONE, false, 57),
            (1, 0, false, OBJECT, true, 21),
            (1, 0, true, BOXED_NONE, true, 21),
        ] {
            let mut record = [
                57u64,
                molt_codegen_abi::FrameHomeKind::Plain.code() as u64,
                OBJECT,
            ];
            let state = ThreadState {
                hint,
                raised,
                work,
                frame_top: record[1..].as_mut_ptr() as u64,
                ..ThreadState::default()
            };
            let run = walk_in(&func, &[OBJECT], state);
            let case = format!("work {work} hint {hint} raised {raised}");
            assert_eq!(run.fact, Ok(()), "{case}");
            assert_eq!(run.results, [Value::Word(answer)], "{case}");
            let calls: &[RuntimeFn] = if serviced {
                &[RuntimeFn::AsyncWorkPollAndExceptionPending]
            } else if hint != 0 {
                &[RuntimeFn::ExceptionPending]
            } else {
                &[]
            };
            assert_eq!(run.runtime_calls, calls, "{case}");
            assert_eq!(record[0], location, "{case}");
        }
    }

    /// The model's object for `function` over the words `args`.
    fn object(function: molt_ir::runtime_fn_generated::RuntimeFn, args: &[u64]) -> u64 {
        let bytes: Vec<u8> = args.iter().flat_map(|word| word.to_le_bytes()).collect();
        crate::codegen_ssa::scalar::tests::literal_word(function, &bytes)
    }

    #[test]
    fn next_of_iter_calls_each_entry_on_the_previous_answer() {
        use molt_ir::runtime_fn_generated::RuntimeFn;
        for advance in [OpCode::IterNext, OpCode::ForIter] {
            let mut func = TirFunction::new(
                "walk_iter".into(),
                vec![TirType::DynBox],
                TirType::DynBox,
                molt_ir::FunctionReturnAbi::Value,
            );
            let iterator = func.fresh_value();
            let item = func.fresh_value();
            func.value_types.insert(iterator, TirType::DynBox);
            func.value_types.insert(item, TirType::DynBox);
            let entry = func.block_mut(func.entry_block);
            entry
                .ops
                .push(op(OpCode::GetIter, &[0], &[iterator.0], None));
            entry.ops.push(op(advance, &[iterator.0], &[item.0], None));
            entry.terminator = Terminator::Return { values: vec![item] };
            assert!(crate::tir::pass_manager::run_late_lowering(
                &Default::default(),
                &mut func,
                &crate::tir::target_info::TargetInfo::native_release_fast(),
                None,
            ));
            let run = walk(&func, &[OBJECT]);
            assert_eq!(run.fact, Ok(()));
            let expected = object(
                RuntimeFn::IterNext,
                &[object(RuntimeFn::IterChecked, &[OBJECT])],
            );
            assert_eq!(run.results, [Value::Word(expected)], "{advance:?}");
            assert_eq!(
                run.runtime_calls,
                [RuntimeFn::IterChecked, RuntimeFn::IterNext]
            );
        }
    }

    #[test]
    fn an_unpacking_advance_binds_its_words_then_its_flag() {
        use molt_ir::runtime_fn_generated::RuntimeFn;
        let mut func = TirFunction::new(
            "walk_unpack".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let results: Vec<ValueId> = (0..3).map(|_| func.fresh_value()).collect();
        for &result in &results {
            func.value_types.insert(result, TirType::DynBox);
        }
        let entry = func.block_mut(func.entry_block);
        entry.ops.push(op(
            OpCode::IterNextUnpack2,
            &[0],
            &results.iter().map(|id| id.0).collect::<Vec<_>>(),
            None,
        ));
        // Return the second word: the runtime wrote it through the entry array.
        entry.terminator = Terminator::Return {
            values: vec![results[1]],
        };
        let run = walk(&func, &[OBJECT]);
        assert_eq!(run.fact, Ok(()));
        let mut key = OBJECT.to_le_bytes().to_vec();
        key.push(1);
        assert_eq!(
            run.results,
            [Value::Word(
                crate::codegen_ssa::scalar::tests::literal_word(RuntimeFn::IterNextUnpack2, &key)
            )]
        );
    }

    #[test]
    fn an_unpacked_sequence_binds_each_target_the_runtime_wrote() {
        use molt_ir::runtime_fn_generated::RuntimeFn;
        let mut func = TirFunction::new(
            "walk_unpack_sequence".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let targets: Vec<ValueId> = (0..3).map(|_| func.fresh_value()).collect();
        for &target in &targets {
            func.value_types.insert(target, TirType::DynBox);
        }
        let entry = func.block_mut(func.entry_block);
        entry.ops.push(op(
            OpCode::UnpackSequence,
            &[0],
            &targets.iter().map(|id| id.0).collect::<Vec<_>>(),
            None,
        ));
        entry.terminator = Terminator::Return {
            values: vec![targets[2]],
        };
        let run = walk(&func, &[OBJECT]);
        assert_eq!(run.fact, Ok(()));
        let mut key = OBJECT.to_le_bytes().to_vec();
        key.push(2);
        assert_eq!(
            run.results,
            [Value::Word(
                crate::codegen_ssa::scalar::tests::literal_word(RuntimeFn::UnpackSequence, &key)
            )]
        );
        assert_eq!(run.runtime_calls, [RuntimeFn::UnpackSequence]);
    }

    #[test]
    fn a_bound_object_is_allocated_from_its_class() {
        use molt_ir::runtime_fn_generated::RuntimeFn;
        // A class object with no lifecycle plan, so the shared allocation
        // reads its header and plan word and takes its miss, the runtime
        // constructor. The image lives for the test.
        let image: &'static mut [u64] = Box::leak(vec![0_u64; 3 + 20].into_boxed_slice());
        image[0] = u64::from(molt_codegen_abi::TYPE_ID_TYPE);
        let class = molt_codegen_abi::box_ptr_bits(std::ptr::from_ref(&image[3]) as u64) as u64;
        let mut func = TirFunction::new(
            "walk_object_new".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let object_id = func.fresh_value();
        func.value_types.insert(object_id, TirType::DynBox);
        let definition =
            molt_ir::tir::op_routing::ClassDefinition::intern("Point", func.names_mut());
        let entry = func.block_mut(func.entry_block);
        let mut new = op(OpCode::ObjectNewBound, &[0], &[object_id.0], None);
        new.set_routing(molt_ir::tir::op_routing::OpRouting {
            class_definition: Some(definition),
            ..Default::default()
        });
        entry.ops.push(new);
        entry.terminator = Terminator::Return {
            values: vec![object_id],
        };
        let run = walk(&func, &[class]);
        assert_eq!(run.fact, Ok(()));
        assert_eq!(
            run.results,
            [Value::Word(object(RuntimeFn::ObjectNewBound, &[class]))]
        );
    }

    /// `f()` that applies the recursion charges `charges`, then answers
    /// whether the limit admits one more frame.
    fn charged(charges: &[OpCode]) -> TirFunction {
        let mut func = TirFunction::new(
            "walk_recursion".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let admitted = func.fresh_value();
        func.value_types.insert(admitted, TirType::Bool);
        let entry = func.block_mut(func.entry_block);
        for &charge in charges {
            entry.ops.push(op(charge, &[], &[], None));
        }
        entry
            .ops
            .push(op(OpCode::RecursionAdmits, &[], &[admitted.0], None));
        entry.terminator = Terminator::Return {
            values: vec![admitted],
        };
        func
    }

    #[test]
    fn the_recursion_charge_counts_against_the_runtimes_limit() {
        let state = |depth| ThreadState {
            depth,
            limit: 100,
            ..ThreadState::default()
        };
        // Below the limit admits; at it refuses.
        for (depth, admits) in [(0, true), (99, true), (100, false)] {
            let run = walk_in(&charged(&[]), &[], state(depth));
            assert_eq!(run.fact, Ok(()));
            assert_eq!(
                run.results,
                [Value::Word(boxed_bool(admits))],
                "depth {depth}"
            );
        }
        // A counted frame reaches the limit; a released one leaves it.
        let run = walk_in(&charged(&[OpCode::RecursionCount]), &[], state(99));
        assert_eq!(run.results, [Value::Word(boxed_bool(false))]);
        let run = walk_in(&charged(&[OpCode::RecursionRelease]), &[], state(100));
        assert_eq!(run.results, [Value::Word(boxed_bool(true))]);
        assert!(run.runtime_calls.is_empty());
    }

    #[test]
    fn late_positional_calls_borrow_their_operands() {
        use molt_ir::runtime_fn_generated::RuntimeFn;
        const NAME: u64 = molt_codegen_abi::box_ptr_bits(0x3000) as u64;
        for (opcode, runtime, args) in [
            (
                OpCode::ModuleCacheGet,
                RuntimeFn::ModuleCacheGet,
                &[NAME][..],
            ),
            (OpCode::OrdAt, RuntimeFn::OrdAt, &[OBJECT, OBJECT]),
            (
                OpCode::ModuleGetAttr,
                RuntimeFn::ModuleGetAttr,
                &[OBJECT, NAME],
            ),
            (
                OpCode::ModuleGetGlobal,
                RuntimeFn::ModuleGetGlobal,
                &[OBJECT, NAME],
            ),
            (
                OpCode::ModuleGetName,
                RuntimeFn::ModuleGetName,
                &[OBJECT, NAME],
            ),
            (
                OpCode::ModuleImportFrom,
                RuntimeFn::ModuleImportFrom,
                &[OBJECT, NAME],
            ),
        ] {
            let mut func = TirFunction::new(
                "walk_module_lookup".into(),
                vec![TirType::DynBox; args.len()],
                TirType::DynBox,
                molt_ir::FunctionReturnAbi::Value,
            );
            let result = func.fresh_value();
            func.value_types.insert(result, TirType::DynBox);
            let operands: Vec<_> = (0..args.len() as u32).collect();
            let entry = func.block_mut(func.entry_block);
            entry.ops.push(op(opcode, &operands, &[result.0], None));
            entry.terminator = Terminator::Return {
                values: vec![result],
            };
            assert!(crate::tir::pass_manager::run_late_lowering(
                &Default::default(),
                &mut func,
                &crate::tir::target_info::TargetInfo::native_release_fast(),
                None,
            ));
            let run = walk(&func, args);
            assert_eq!(run.fact, Ok(()), "{opcode:?}");
            assert_eq!(run.runtime_calls, [runtime], "{opcode:?}");
            assert_eq!(run.results, [Value::Word(object(runtime, args))]);
            assert!(run.refcounts.is_empty(), "operands are borrowed");
        }
    }

    #[test]
    fn a_closure_slot_store_is_read_back_from_the_owners_payload() {
        // A payload of four words; the owner is its boxed address.
        let mut payload = vec![0u64; 4];
        payload[1] = molt_codegen_abi::box_int_bits(5) as u64;
        let owner = molt_codegen_abi::box_ptr_bits(payload.as_mut_ptr() as u64) as u64;
        let stored = molt_codegen_abi::box_int_bits(9) as u64;
        // f(owner, value): read slot 1, store `value` in slot 2, read it back.
        let mut func = TirFunction::new(
            "walk_closure".into(),
            vec![TirType::DynBox, TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let first = func.fresh_value();
        let second = func.fresh_value();
        for id in [first, second] {
            func.value_types.insert(id, TirType::DynBox);
        }
        let entry = func.block_mut(func.entry_block);
        entry.ops.push(op(
            OpCode::ClosureLoad,
            &[0],
            &[first.0],
            Some(OpPayload::ActivationSlot(8)),
        ));
        entry.ops.push(op(
            OpCode::ClosureStore,
            &[0, 1],
            &[],
            Some(OpPayload::ActivationSlot(16)),
        ));
        entry.ops.push(op(
            OpCode::ClosureLoad,
            &[0],
            &[second.0],
            Some(OpPayload::ActivationSlot(16)),
        ));
        entry.terminator = Terminator::Return {
            values: vec![second],
        };
        let run = walk(&func, &[owner, stored]);
        assert_eq!(run.fact, Ok(()));
        assert_eq!(run.results, [Value::Word(stored)]);
        assert_eq!(payload[2], stored, "the store reached the payload");
        assert_eq!(payload[1], molt_codegen_abi::box_int_bits(5) as u64);
        assert!(run.runtime_calls.is_empty(), "inline words never miss");
    }
}
