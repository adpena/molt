//! Test-only execution of boxed late TIR against an isolated Molt runtime.
//! Registers borrow handles. The invocation owns each credit exactly once,
//! including credits returned by calls whose result has no further uses.

use crate::builtins::functions::attached_word_targets;
use crate::test_support::RuntimeTestTransaction;
use crate::{PyToken, dec_ref_bits, exception_pending};
use molt_ir::deterministic_hash::HashMap;
use molt_ir::runtime_fn_generated::{RuntimeBoxedReturn, RuntimeFn};
use molt_ir::tir::call_targets::direct_boxed_runtime;
use molt_ir::tir::ops::{OpPayload, Unpack};
use molt_obj_model::MoltObject;
use molt_passes::tir::{
    Completion, ConstVal, Effect, ExecutionHost, OpCode, TirFunction, TirOp, TirType,
    execute_terminal,
};

enum Returned {
    Object(u64),
    Void,
}

impl From<u64> for Returned {
    fn from(bits: u64) -> Self {
        Self::Object(bits)
    }
}

impl From<()> for Returned {
    fn from(_: ()) -> Self {
        Self::Void
    }
}

// Test code links the physical ABI of the selected runtime just like a
// compiled caller. Each signature, cfg and symbol comes from the same row.
// The word slice pattern checks arity before entering the runtime.
macro_rules! bind_targets {
    ($( $(#[$attr:meta])* $entry:ident($($arg:ident),*) -> $ret:ty = $symbol:literal, )*) => {
        unsafe fn invoke_attached_words(
            py: &PyToken<'_>,
            function: RuntimeFn,
            args: &[u64],
        ) -> Option<Returned> {
            let context = py.attached_context();
            match (function, args) {
                $( $(#[$attr])*
                    (RuntimeFn::$entry, [$($arg),*]) => {
                        unsafe extern "C" {
                            #[link_name = $symbol]
                            fn target(context: u64, $($arg: u64),*) -> $ret;
                        }
                        let result = unsafe { target(context, $(*$arg),*) };
                        Some(Returned::from(result))
                    },
                )*
                _ => None,
            }
        }
    };
}

attached_word_targets!(bind_targets);

#[derive(Clone, Copy)]
struct Object(u64, usize);

struct Credits {
    generation: usize,
    count: usize,
}

type LiteralCells = HashMap<Vec<u8>, Box<std::sync::atomic::AtomicU64>>;

struct Invocation<'py, 'scope> {
    py: &'py PyToken<'scope>,
    slots: &'py molt_ir::code_slots::CodeSlotBindings,
    owned: Vec<Object>,
    credits: HashMap<u64, Credits>,
    frames: Vec<bool>,
    cells: HashMap<u64, LiteralCells>,
    operands: Vec<u64>,
}

impl Drop for Invocation<'_, '_> {
    fn drop(&mut self) {
        while !self.frames.is_empty() {
            self.return_activation();
        }
        // Before terminal drops are placed, or on a refusal, retire credits
        // still held by the invocation in reverse acquisition order.
        while let Some(word) = self.owned.pop() {
            if self.withdraw(word).is_ok() {
                dec_ref_bits(self.py, word.0);
            }
        }
    }
}

impl Invocation<'_, '_> {
    fn publish_location(index: i64) -> Result<(), String> {
        use crate::builtins::frames;
        frames::frame_stack_top_entry()
            .ok_or("no active frame")?
            .bindings
            .set_location(frames::locations::LocationId::from_word(index as u64));
        Ok(())
    }

    fn finish_call(&mut self, op: &TirOp, bits: u64) -> Result<Effect<Object, ()>, String> {
        if op.results.is_empty() {
            dec_ref_bits(self.py, bits);
            Ok(Effect::Done)
        } else {
            Ok(Effect::One(self.adopt(bits)))
        }
    }

    fn adopt(&mut self, bits: u64) -> Object {
        if !MoltObject::from_bits(bits).is_ptr() {
            return Object(bits, 0);
        }
        let credit = self.credits.entry(bits).or_insert(Credits {
            generation: self.owned.len() + 1,
            count: 0,
        });
        credit.count += 1;
        let word = Object(bits, credit.generation);
        self.owned.push(word);
        word
    }

    // Never read the heap to check a retired register. A new allocation
    // at the same address receives a different invocation-local generation.
    fn validate(&self, word: Object) -> Result<(), String> {
        if word.1 == 0
            || self
                .credits
                .get(&word.0)
                .is_some_and(|c| c.generation == word.1)
        {
            Ok(())
        } else {
            Err("use after final release of a runtime object".into())
        }
    }

    fn withdraw(&mut self, word: Object) -> Result<(), String> {
        self.validate(word)?;
        if word.1 != 0 {
            let credit = self.credits.get_mut(&word.0).expect("validated credit");
            credit.count -= 1;
            if credit.count == 0 {
                self.credits.remove(&word.0);
            }
        }
        Ok(())
    }

    fn retain(&mut self, word: Object) -> Object {
        crate::inc_ref_bits(self.py, word.0);
        self.adopt(word.0)
    }
}

impl ExecutionHost for Invocation<'_, '_> {
    type Word = Object;
    type Exception = ();

    fn copy_value(&mut self, op: &TirOp, value: &Object) -> Result<Object, String> {
        use molt_ir::tir::op_kinds_generated::RefcountBalanceRole;
        self.validate(*value)?;
        match op.reference_effect() {
            RefcountBalanceRole::Increment => Ok(self.retain(*value)),
            RefcountBalanceRole::NotRefcountBalance => Ok(*value),
            RefcountBalanceRole::Decrement => Err("a release cannot alias its input".into()),
        }
    }

    fn unwind(&self) -> Result<(Object, ()), String> {
        exception_pending(self.py)
            .then(|| (Object(MoltObject::none().bits(), 0), ()))
            .ok_or_else(|| "unwind without an active exception".to_string())
    }

    fn enter_activation(&mut self) {
        self.frames.push(false);
    }

    fn return_activation(&mut self) {
        if self.frames.pop().expect("balanced activations") {
            crate::builtins::frames::compiled_entry::exit(self.py);
        }
    }

    fn materialize(
        &mut self,
        op: &TirOp,
        seed: molt_ir::tir::op_kinds_generated::SccpConstantSeedRule,
    ) -> Result<Object, String> {
        if let Some((kind, bytes)) = molt_ir::literal_payload::literal_cell_operand(op) {
            let cells = self.cells.entry(kind as u64).or_default();
            let cell = if let Some(cell) = cells.get(bytes) {
                cell
            } else {
                cells.entry(bytes.to_owned()).or_default()
            };
            // SAFETY: each cell is aligned and stable until the invocation
            // ends. The literal bytes are borrowed only for this call.
            let word = unsafe {
                crate::object::builders::molt_literal_cell_fill_attached_body(
                    self.py,
                    cell.as_ptr(),
                    bytes.as_ptr(),
                    kind as u64,
                    bytes.len() as u64,
                )
            };
            if exception_pending(self.py) {
                return Err(format!("pending exception filling {kind:?}"));
            }
            // Immortal after publication. The runtime, not an SSA owner,
            // retires the object when the isolated runtime shuts down.
            return Ok(Object(word, 0));
        }
        let value =
            molt_passes::tir::literal(op, seed).ok_or("unsupported literal representation")?;
        let bits = match value {
            ConstVal::Int(n) => crate::builtins::numbers::int_bits_from_i128(self.py, n.into()),
            ConstVal::Float(n) => MoltObject::from_float(n).bits(),
            ConstVal::Bool(bit) => MoltObject::from_bool(bit).bits(),
            ConstVal::None => MoltObject::none().bits(),
            ConstVal::Str(_) | ConstVal::Tuple(_) | ConstVal::Range { .. } => {
                return Err("compound constant requires a constructor".into());
            }
        };
        if exception_pending(self.py) {
            return Err("pending exception after materializing a literal".into());
        }
        Ok(self.adopt(bits))
    }

    fn predicate(&self, value: &Object) -> Option<bool> {
        MoltObject::from_bits(value.0).as_bool()
    }

    fn switch_key(&self, value: &Object) -> Option<i64> {
        MoltObject::from_bits(value.0).as_int()
    }

    fn apply(
        &mut self,
        body: &TirFunction,
        op: &TirOp,
        args: &[Object],
    ) -> Result<Effect<Object, ()>, String> {
        use crate::builtins::{exceptions, frames};
        use molt_ir::tir::op_kinds_generated::RefcountBalanceRole;
        use molt_ir::{OpKind, frame_entry::FrameEntryKind};
        for &arg in args {
            self.validate(arg)?;
        }
        let change = op.reference_effect();
        if change.is_refcount_balance() {
            let [word] = args else {
                return Err("reference operation requires one input".into());
            };
            let result = if change == RefcountBalanceRole::Increment {
                self.retain(*word)
            } else {
                self.withdraw(*word)?;
                dec_ref_bits(self.py, word.0);
                Object(MoltObject::none().bits(), 0)
            };
            return Ok(if op.results.is_empty() {
                Effect::Done
            } else {
                Effect::One(result)
            });
        }
        if let Some(edge) = op.exception_edge_body() {
            let pending = if op.is_async_work_poll() {
                exceptions::molt_async_work_poll_and_exception_pending_attached_body(self.py)
            } else {
                exceptions::molt_exception_pending_attached_body(self.py)
            };
            if pending != 0 {
                if let molt_ir::tir::ops::ExceptionEdgeBody::Origin { location, capture } = edge {
                    if let Some(index) = location {
                        Self::publish_location(index)?;
                    }
                    let homes = frames::compiled_entry::homes();
                    match capture {
                        RuntimeFn::ExceptionFrameOrigin => {
                            exceptions::molt_exception_frame_origin_attached_body(self.py, homes);
                        }
                        other => return Err(format!("unavailable frame capture {other:?}")),
                    }
                }
                return Ok(Effect::Taken(Object(pending, 0)));
            }
            return Ok(if op.results.is_empty() {
                Effect::Done
            } else {
                Effect::One(Object(pending, 0))
            });
        }
        match op.frame_dispatch_kind() {
            // As in lowering, the return owns the exit, even when a
            // function has several return sites or borrows its caller.
            Some(OpKind::TraceExit | OpKind::Line) => return Ok(Effect::Done),
            Some(OpKind::TraceEnterSlot) => {
                let active = self.frames.last_mut().ok_or("missing activation")?;
                if *active {
                    return Err("frame already linked in this activation".into());
                }
                if op.frame_entry_value().map(FrameEntryKind::from_entry_value)
                    == Some(FrameEntryKind::Stateful)
                {
                    return Err("stateful entry needs a suspended frame".into());
                }
                let slot = self
                    .slots
                    .resolve(op.name(body.names()).ok_or("missing frame owner")?)?;
                frames::compiled_entry::enter(self.py, slot);
                *active = true;
                if exception_pending(self.py) {
                    return Err("failed to link compiled frame".into());
                }
                return Ok(Effect::Done);
            }
            Some(OpKind::FrameSetLocation) => {
                let index = op
                    .published_location()
                    .ok_or("missing published location")?;
                Self::publish_location(index)?;
                return Ok(Effect::Done);
            }
            _ => {}
        }
        use crate::call::bind;
        if op.opcode == OpCode::Copy && op.origin == Some(OpKind::BuiltinFunc) {
            let (function, _, _) = op.builtin_callable()?;
            let [name] = args else {
                return Err(format!("unnamed {function:?} needs a callable trampoline"));
            };
            let bits = crate::builtins::functions::resolve_named_builtin(self.py, name.0)
                .ok_or_else(|| format!("raw {function:?} needs a callable trampoline"))?;
            return self.finish_call(op, bits);
        }
        if let Some(form) = op.call_argument_form() {
            let builder = match form.runtime_constructor() {
                RuntimeFn::CallargsNew => bind::molt_callargs_new_attached_body(self.py, 0, 0),
                RuntimeFn::CallargsNewExpanded => {
                    bind::molt_callargs_new_expanded_attached_body(self.py, 0, 0)
                }
                entry => return Err(format!("unknown builder entry {entry:?}")),
            };
            return self.finish_call(op, builder);
        }
        if let Some((kind, entry)) = op.builder_call() {
            let [callable, builder] = args else {
                return Err("builder call needs callable and builder".into());
            };
            let index = op.source_op_index().ok_or("missing builder call site")?;
            let site = molt_codegen_abi::stable_ic_site_id(&body.name, index, kind.as_str());
            let site = MoltObject::from_int(site).bits();
            let invoke = match entry {
                RuntimeFn::CallBindIc => bind::molt_call_bind_ic_attached_body,
                RuntimeFn::CallIndirectIc => bind::molt_call_indirect_ic_attached_body,
                RuntimeFn::CallBindIcOwned => bind::molt_call_bind_ic_owned_attached_body,
                _ => return Err(format!("unknown builder consumer {entry:?}")),
            };
            // The completed builder is transferred on both continuations.
            if entry == RuntimeFn::CallBindIcOwned && callable.0 == builder.0 {
                return Err("the argument builder cannot be its own callable".into());
            }
            self.withdraw(*builder)?;
            if entry == RuntimeFn::CallBindIcOwned {
                self.withdraw(*callable)?;
            }
            let bits = invoke(self.py, site, callable.0, builder.0);
            return self.finish_call(op, bits);
        }
        if let Some(call) = molt_ir::tir::ops::builtin_call_view(op, body.names(), args)
            && let Some(display) = call.display_entry()
        {
            for word in call.arguments {
                // SAFETY: the generated signature admits one borrowed object.
                let Some(Returned::Void) =
                    (unsafe { invoke_attached_words(self.py, display, &[word.0]) })
                else {
                    return Err(format!("invalid display ABI for {display:?}"));
                };
                if exception_pending(self.py) {
                    break;
                }
            }
            return Ok(if op.results.is_empty() {
                Effect::Done
            } else {
                Effect::One(Object(MoltObject::none().bits(), 0))
            });
        }
        if let Some(shape) = Unpack::of(op) {
            let [sequence] = args else {
                return Err("unpack requires one borrowed source".into());
            };
            let mut outputs = vec![MoltObject::none().bits(); op.results.len()];
            let address = crate::provenance::abi::expose_address(outputs.as_mut_ptr());
            // SAFETY: the verifier and the shared shape bind the count to
            // this writable range. The runtime rolls back partial writes.
            let status = unsafe {
                match shape {
                    Unpack::Exact => crate::object::ops::molt_unpack_sequence_attached_body(
                        self.py,
                        sequence.0,
                        outputs.len() as u64,
                        address,
                    ),
                    Unpack::Star { before, after } => {
                        crate::object::ops::molt_unpack_star_attached_body(
                            self.py,
                            sequence.0,
                            before as u64,
                            after as u64,
                            address,
                        )
                    }
                }
            };
            dec_ref_bits(self.py, status);
            if exception_pending(self.py) {
                return Err("pending exception during unpack".into());
            }
            return Ok(Effect::Many(
                outputs.into_iter().map(|bits| self.adopt(bits)).collect(),
            ));
        }
        self.operands.clear();
        let slot_call = op.code_slot_call(body.names());
        if let Some((_, prefix)) = slot_call {
            use molt_ir::code_slots::CodeSlotWord;
            self.operands.push(match prefix {
                CodeSlotWord::Count(count) => count,
                CodeSlotWord::Slot(owner) => self.slots.resolve(owner)?,
            });
        }
        self.operands.extend(args.iter().map(|word| word.0));
        if op.is_positional_source_call() {
            let Some((&callable, positional)) = self.operands.split_first() else {
                return Err("source call lacks its callable".into());
            };
            let bits = if op.argument_custody().is_some() {
                let key = op.runtime_candidate_key();
                let address = crate::provenance::abi::expose_address(positional.as_ptr());
                for &word in &self.operands {
                    crate::inc_ref_bits(self.py, word);
                }
                crate::object::ops_builtins::molt_call_func_owned_attached_body(
                    self.py,
                    callable,
                    address,
                    positional.len() as u64,
                    key,
                )
            } else {
                // SAFETY: the invocation owns all operands for this call.
                unsafe { bind::call_bind_borrowed(self.py, callable, None, positional, &[], &[]) }
            };
            return self.finish_call(op, bits);
        }
        if let Some(constructor) = op.fixed_sequence_constructor() {
            use crate::object::builders::{
                molt_list_from_values_attached_body, molt_tuple_from_values_attached_body,
            };
            let address = crate::provenance::abi::expose_address(self.operands.as_ptr());
            let count = self.operands.len() as u64;
            // SAFETY: this range stays live and borrowed for the synchronous
            // constructor call. The invocation owns all operand credits.
            let bits = unsafe {
                match constructor {
                    RuntimeFn::ListFromValues => {
                        molt_list_from_values_attached_body(self.py, address, count)
                    }
                    RuntimeFn::TupleFromValues => {
                        molt_tuple_from_values_attached_body(self.py, address, count)
                    }
                    other => return Err(format!("unbound sequence constructor {other:?}")),
                }
            };
            return self.finish_call(op, bits);
        }
        let (function, custody) = if let Some((function, _)) = slot_call {
            (function, RuntimeBoxedReturn::OwnedValue)
        } else {
            let abi = if op.opcode == OpCode::CallRuntime {
                op.runtime.and_then(RuntimeFn::boxed_abi)
            } else if let Some(function) = direct_boxed_runtime(op).or_else(|| op.numeric_runtime())
            {
                function.boxed_abi()
            } else if let Some(call) = molt_ir::runtime_calls::RuntimeCall::from_opcode(op.opcode) {
                Some(call.boxed_abi())
            } else if op.opcode == OpCode::Copy
                && let Some(kind) = op.origin
            {
                op.preserved_boxed_abi(kind)
                    .map_err(|function| format!("non-positional runtime {function:?}"))?
            } else {
                None
            }
            .filter(|abi| abi.arity() == args.len() && abi.result != RuntimeBoxedReturn::PollValue)
            .ok_or_else(|| {
                format!(
                    "no boxed positional ABI for {:?} {:?}",
                    op.opcode, op.runtime
                )
            })?;
            (abi.function, abi.result)
        };
        // SAFETY: the invocation holds the attached token and all credits.
        // Only typed slot coordinates precede the borrowed object words.
        // The generated call selects both target and signature.
        let returned = unsafe { invoke_attached_words(self.py, function, &self.operands) }
            .ok_or_else(|| format!("unavailable attached target {function:?}"))?;
        let result = match (custody, returned) {
            (RuntimeBoxedReturn::OwnedValue, Returned::Object(bits)) => Some(self.adopt(bits)),
            (RuntimeBoxedReturn::BorrowedValue, Returned::Object(bits)) => {
                crate::inc_ref_bits(self.py, bits);
                Some(self.adopt(bits))
            }
            (RuntimeBoxedReturn::Void, Returned::Void) => None,
            _ => return Err(format!("incorrect return ABI for {function:?}")),
        };
        let Some(result) = result else {
            return Ok(Effect::Done);
        };
        Ok(if op.results.is_empty() {
            Effect::Done
        } else {
            Effect::One(result)
        })
    }
}

// HF-204 (95ef454b96). The existing firing fixture cannot tell whether a
// retained length observes a mutation through a second SSA handle.
#[test]
fn length_after_alias_append_observes_the_writer() {
    let mut body = TirFunction::new(
        molt_ir::PROGRAM_ENTRY_SYMBOL.into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let [
        list,
        item,
        pair,
        unpacked,
        value,
        alias,
        before,
        ignored,
        after,
        observed,
    ] = std::array::from_fn(|_| {
        let id = body.fresh_value();
        body.value_types.insert(id, TirType::DynBox);
        id
    });
    let entry = body.block_mut(body.entry_block);
    entry.ops = vec![
        TirOp::new(OpCode::BuildList, vec![], vec![list]),
        TirOp::new(OpCode::ConstInt, vec![], vec![item]).with_payload(OpPayload::Int(7)),
        TirOp::new(OpCode::BuildTuple, vec![list, item], vec![pair]),
        TirOp::new(OpCode::UnpackSequence, vec![pair], vec![unpacked, value]),
        TirOp::new(OpCode::Copy, vec![unpacked], vec![alias]),
        TirOp::new(OpCode::CallRuntime, vec![list], vec![before]).with_runtime(RuntimeFn::Len),
        TirOp::new(OpCode::CallRuntime, vec![alias, value], vec![ignored])
            .with_runtime(RuntimeFn::ListAppend),
        TirOp::new(OpCode::CallRuntime, vec![list], vec![after]).with_runtime(RuntimeFn::Len),
        TirOp::new(OpCode::BuildTuple, vec![before, after], vec![observed]),
    ];
    entry.terminator = molt_passes::tir::Terminator::Return {
        values: vec![observed],
    };
    let headers = [
        molt_ir::FunctionIR {
            name: "external".into(),
            is_extern: true,
            ..Default::default()
        },
        molt_ir::FunctionIR {
            name: body.name.clone(),
            params: body.param_names.clone(),
            return_abi: body.return_abi,
            ..Default::default()
        },
    ];
    let table = molt_ir::FunctionTable::of(&headers);
    let wire = molt_ir::tir::serialize::serialize_tir_function(&body, &table).unwrap();
    RuntimeTestTransaction::with_explicit_capabilities("", |py| {
        let mut host = Invocation {
            py,
            slots: &Default::default(),
            owned: Vec::new(),
            credits: HashMap::default(),
            frames: Vec::new(),
            cells: Default::default(),
            operands: Vec::new(),
        };
        let outcome = execute_terminal(&headers, vec![None, Some(wire)], &mut host, 64, |_| {})
            .expect("execute the length writer");
        let Completion::Return(words) = outcome else {
            panic!("unexpected exception")
        };
        let [pair] = words.as_slice() else {
            panic!("one Python return object required");
        };
        let lengths = [0, 1].map(|index| {
            let item = crate::object::ops::molt_tuple_getitem_borrowed_attached_body(
                py,
                pair.0,
                MoltObject::from_int(index).bits(),
            );
            MoltObject::from_bits(item).as_int()
        });
        assert_eq!(lengths, [Some(0), Some(1)]);
    });
}

// HF-204 (95ef454b96). A correct pre-pass pair of lengths cannot rule out
// an iterator bound cached across a writer. Only the guest's complete trace
// through the transforming pass distinguishes those cases. The differential
// driver supplies its actual build input and pinned interpreter observations.
// Run as the sole test so unrelated tests cannot write to the capture files.
#[cfg(unix)]
#[test]
#[ignore = "tests/molt_diff supplies the backend input and owns both output streams"]
fn guest_output_survives_optimization() -> Result<(), String> {
    use molt_passes::tir::{TargetInfo, replay_document};
    use std::fs::File;
    use std::io::{self, Seek, Write};
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileExt;

    // The memory guard already provides two seekable anonymous files.
    // Positional reads leave their write offsets alone. Neither libtest
    // banners nor compiler diagnostics are part of the observed guest.
    fn mark(stream: &mut (impl Write + AsFd)) -> io::Result<(File, u64)> {
        stream.flush()?;
        let mut file = File::from(stream.as_fd().try_clone_to_owned()?);
        let start = file.stream_position()?;
        Ok((file, start))
    }

    fn compare(
        (mut file, start): (File, u64),
        expected: &[u8],
        stream: &str,
    ) -> Result<Option<String>, String> {
        let end = file.stream_position().map_err(|error| error.to_string())?;
        let len = end.checked_sub(start).ok_or("guest rewound output")?;
        let mut buf = [0; 8192];
        let mut pos = 0;
        while pos < len.min(expected.len() as u64) {
            let count = (len - pos)
                .min(buf.len() as u64)
                .min(expected.len() as u64 - pos) as usize;
            file.read_exact_at(&mut buf[..count], start + pos)
                .map_err(|error| error.to_string())?;
            if let Some(i) = buf[..count]
                .iter()
                .zip(&expected[pos as usize..])
                .position(|(a, b)| a != b)
            {
                return Ok(Some(format!(
                    "{stream} differs at byte {}: expected {}, got {}",
                    pos as usize + i,
                    expected[pos as usize + i],
                    buf[i]
                )));
            }
            pos += count as u64;
        }
        if len != expected.len() as u64 {
            return Ok(Some(format!(
                "{stream} differs at byte {pos}: expected {} bytes, got {len}",
                expected.len()
            )));
        }
        Ok(None)
    }

    let (path, stdout, stderr, exit): (String, String, String, i32) =
        serde_json::from_reader(io::stdin().lock()).map_err(|error| error.to_string())?;
    let input = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let document = molt_ir::BackendIrDocument::from_json_str(&input)?;
    drop(input);
    let mut reached = std::collections::HashSet::new();
    let mut observations = 0usize;
    let mut difference = None;
    let verdict = replay_document(
        document,
        &TargetInfo::native_release_fast(),
        |stage, program, slots| {
            let out = mark(&mut io::stdout()).map_err(|e| e.to_string())?;
            let err = mark(&mut io::stderr()).map_err(|e| e.to_string())?;
            let mut result = Err("runtime transaction did not execute".to_string());
            RuntimeTestTransaction::with_explicit_capabilities("", |py| {
                result = (|| {
                    let mut host = Invocation {
                        py,
                        slots,
                        owned: Vec::new(),
                        credits: HashMap::default(),
                        frames: Vec::new(),
                        cells: Default::default(),
                        operands: Vec::new(),
                    };
                    program.execute(&mut host, &[], 1_000_000, |op| {
                        reached.insert(op);
                    })?;
                    drop(host);
                    let status = crate::builtins::exceptions::molt_main_exit_status();
                    Ok(status as u8 as i32)
                })();
            });
            let actual_exit = result?;
            // Include writes from finalizers and the runtime's atexit phase.
            io::stdout().flush().map_err(|e| e.to_string())?;
            io::stderr().flush().map_err(|e| e.to_string())?;
            if let Some(reason) = compare(out, stdout.as_bytes(), "stdout")?
                .or(compare(err, stderr.as_bytes(), "stderr")?)
                .or_else(|| {
                    (exit != actual_exit)
                        .then(|| format!("expected exit {exit}, got {actual_exit}"))
                })
            {
                difference = Some(format!("{stage:?}"));
                return Err(reason);
            }
            observations += 1;
            Ok(())
        },
    );
    let mut opcodes: Vec<_> = reached.iter().map(|op| format!("{op:?}")).collect();
    opcodes.sort_unstable();
    let report = serde_json::json!({
        "observations": observations, "opcodes": opcodes,
        "difference": difference, "error": verdict.as_ref().err(),
    });
    eprintln!("\nTIR {report}");
    verdict
}
