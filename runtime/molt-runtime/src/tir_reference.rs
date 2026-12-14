//! Test-only execution of boxed late TIR against an isolated Molt runtime.
//! Registers borrow handles. The invocation owns each credit exactly once,
//! including credits returned by calls whose result has no further uses.

use crate::builtins::functions::{attached_boxed_targets, runtime_callable_targets};
use crate::test_support::RuntimeTestTransaction;
use crate::{PyToken, alloc_list, dec_ref_bits, exception_pending};
use molt_ir::runtime_fn_generated::{RuntimeBoxedReturn, RuntimeFn};
use molt_ir::tir::call_targets::direct_boxed_runtime;
use molt_obj_model::MoltObject;
use molt_passes::tir::passes::value_identity::copy_value_source;
use molt_passes::tir::{
    Completion, Effect, ExecutionHost, OpCode, TirFunction, TirModule, TirOp, TirType, ValueId,
    execute_with,
};

// Rust checks each concrete function signature against its ABI row.
// No function address, unchecked cast, string lookup or raw-call arm.
macro_rules! bind_targets {
    ($( $(#[$attr:meta])* $entry:ident => $target:ident($($arg:ident),*), )*) => {
        unsafe fn invoke_attached_boxed(
            py: &PyToken<'_>,
            function: RuntimeFn,
            args: &[u64],
        ) -> Option<u64> {
            let context = py.attached_context();
            match (function, args) {
                $( $(#[$attr])*
                    (RuntimeFn::$entry, [$($arg),*]) =>
                        Some(unsafe { runtime_callable_targets::$target(context, $(*$arg),*) }),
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
        if copy_value_source(op).is_some() {
            return Ok(Effect::One(args[0]));
        }
        let runtime = if op.opcode == OpCode::CallRuntime {
            op.runtime
        } else {
            direct_boxed_runtime(op)
        };
        let abi = runtime
            .and_then(RuntimeFn::boxed_abi)
            .filter(|abi| abi.arity() == args.len() && abi.result == RuntimeBoxedReturn::OwnedValue)
            .ok_or_else(|| format!("no owned positional ABI for {runtime:?}"))?;
        self.operands.clear();
        self.operands.extend(args.iter().map(|word| word.0));
        // SAFETY: the invocation holds the attached token and all credits.
        // Only object inputs and previously admitted object results enter
        // registers. The generated call selects both target and signature.
        let bits = unsafe { invoke_attached_boxed(self.py, abi.function, &self.operands) }
            .ok_or_else(|| format!("unavailable attached target {:?}", abi.function))?;
        if exception_pending(self.py) {
            return Err(format!("pending runtime exception in {:?}", abi.function));
        }
        let result = self.adopt(bits);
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
        "length_after_writer".into(),
        vec![TirType::DynBox; 2],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let list = ValueId(0);
    let item = ValueId(1);
    let [alias, before, ignored, after] = std::array::from_fn(|_| {
        let id = body.fresh_value();
        body.value_types.insert(id, TirType::DynBox);
        id
    });
    let entry = body.block_mut(body.entry_block);
    entry.ops = vec![
        TirOp::new(OpCode::Copy, vec![list], vec![alias]),
        TirOp::new(OpCode::CallRuntime, vec![list], vec![before]).with_runtime(RuntimeFn::Len),
        TirOp::new(OpCode::CallRuntime, vec![alias, item], vec![ignored])
            .with_runtime(RuntimeFn::ListAppend),
        TirOp::new(OpCode::CallRuntime, vec![list], vec![after]).with_runtime(RuntimeFn::Len),
    ];
    entry.terminator = molt_passes::tir::Terminator::Return {
        values: vec![before, after],
    };
    let module = TirModule::with_own_table("alias", vec![body]);
    RuntimeTestTransaction::with_explicit_capabilities("", |py| {
        let mut host = Invocation {
            py,
            owned: Vec::new(),
            operands: Vec::new(),
        };
        let ptr = alloc_list(py, &[]);
        assert!(!ptr.is_null());
        let items = host.adopt(MoltObject::from_ptr(ptr).bits());
        let item = Object(MoltObject::from_int(7).bits());
        let outcome = execute_with(
            &module,
            module.ids[0],
            &mut host,
            &[items, item],
            64,
            |_| {},
        )
        .expect("execute the length writer");
        let Completion::Return(words) = outcome else {
            panic!("unexpected exception")
        };
        let lengths: Vec<_> = words.iter().map(|word| host.switch_key(word)).collect();
        assert_eq!(lengths, [Some(0), Some(1)]);
    });
}
