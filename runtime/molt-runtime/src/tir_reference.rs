//! Test-only execution of boxed late TIR against an isolated Molt runtime.
//! Registers borrow handles. The invocation owns each credit exactly once,
//! including credits returned by calls whose result has no further uses.

use crate::builtins::functions::attached_boxed_targets;
use crate::test_support::RuntimeTestTransaction;
use crate::{PyToken, alloc_string, dec_ref_bits, exception_pending};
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
        unsafe fn invoke_attached_boxed(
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

attached_boxed_targets!(bind_targets);

#[derive(Clone, Copy)]
struct Object(u64);

struct Invocation<'py, 'scope> {
    py: &'py PyToken<'scope>,
    owned: Vec<u64>,
    operands: Vec<u64>,
}

impl Drop for Invocation<'_, '_> {
    fn drop(&mut self) {
        for bits in self.owned.drain(..).rev() {
            dec_ref_bits(self.py, bits);
        }
    }
}

impl Invocation<'_, '_> {
    fn adopt(&mut self, bits: u64) -> Object {
        self.owned.push(bits);
        Object(bits)
    }
}

impl ExecutionHost for Invocation<'_, '_> {
    type Word = Object;
    type Exception = ();

    fn materialize(&mut self, value: ConstVal) -> Result<Object, String> {
        let bits = match value {
            ConstVal::Int(n) => crate::builtins::numbers::int_bits_from_i128(self.py, n.into()),
            ConstVal::Float(n) => MoltObject::from_float(n).bits(),
            ConstVal::Bool(bit) => MoltObject::from_bool(bit).bits(),
            ConstVal::None => MoltObject::none().bits(),
            ConstVal::Str(text) => {
                let ptr = alloc_string(self.py, text.as_bytes());
                if ptr.is_null() {
                    return Err("failed to materialize text".into());
                }
                MoltObject::from_ptr(ptr).bits()
            }
            ConstVal::Tuple(_) | ConstVal::Range { .. } => {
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
        _body: &TirFunction,
        op: &TirOp,
        args: &[Object],
    ) -> Result<Effect<Object, ()>, String> {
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
        self.operands.extend(args.iter().map(|word| word.0));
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
            if exception_pending(self.py) {
                return Err(format!("pending exception in {constructor:?}"));
            }
            return Ok(Effect::One(self.adopt(bits)));
        }
        let abi = if op.opcode == OpCode::CallRuntime {
            op.runtime.and_then(RuntimeFn::boxed_abi)
        } else if let Some(function) = direct_boxed_runtime(op).or_else(|| op.numeric_runtime()) {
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
        // SAFETY: the invocation holds the attached token and all credits.
        // Only object inputs and previously admitted object results enter
        // registers. The generated call selects both target and signature.
        let returned = unsafe { invoke_attached_boxed(self.py, abi.function, &self.operands) }
            .ok_or_else(|| format!("unavailable attached target {:?}", abi.function))?;
        let result = match (abi.result, returned) {
            (RuntimeBoxedReturn::OwnedValue, Returned::Object(bits)) => Some(self.adopt(bits)),
            (RuntimeBoxedReturn::BorrowedValue, Returned::Object(bits)) => {
                crate::inc_ref_bits(self.py, bits);
                Some(self.adopt(bits))
            }
            (RuntimeBoxedReturn::Void, Returned::Void) => None,
            _ => return Err(format!("incorrect return ABI for {:?}", abi.function)),
        };
        if exception_pending(self.py) {
            return Err(format!("pending runtime exception in {:?}", abi.function));
        }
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
    ];
    entry.terminator = molt_passes::tir::Terminator::Return {
        values: vec![before, after],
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
            owned: Vec::new(),
            operands: Vec::new(),
        };
        let outcome = execute_terminal(&headers, vec![None, Some(wire)], &mut host, 64, |_| {})
            .expect("execute the length writer");
        let Completion::Return(words) = outcome else {
            panic!("unexpected exception")
        };
        let lengths: Vec<_> = words.iter().map(|word| host.switch_key(word)).collect();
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
        |stage, program| {
            let mut result = Err("runtime transaction did not execute".to_string());
            RuntimeTestTransaction::with_explicit_capabilities("", |py| {
                result = (|| {
                    let mut host = Invocation {
                        py,
                        owned: Vec::new(),
                        operands: Vec::new(),
                    };
                    let out = mark(&mut io::stdout()).map_err(|e| e.to_string())?;
                    let err = mark(&mut io::stderr()).map_err(|e| e.to_string())?;
                    let completion = program.execute(&mut host, &[], 1_000_000, |op| {
                        reached.insert(op);
                    })?;
                    drop(host);
                    io::stdout().flush().map_err(|e| e.to_string())?;
                    io::stderr().flush().map_err(|e| e.to_string())?;
                    if let Completion::Raised(()) = completion {
                        return Err("unobserved exception exit".into());
                    }
                    if let Some(reason) = compare(out, stdout.as_bytes(), "stdout")?
                        .or(compare(err, stderr.as_bytes(), "stderr")?)
                        .or_else(|| {
                            (exit != 0).then(|| format!("expected exit {exit}, returned normally"))
                        })
                    {
                        difference = Some(format!("{stage:?}"));
                        return Err(reason);
                    }
                    Ok(())
                })();
            });
            result?;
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
