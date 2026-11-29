//! Proven `itertools.tee` readers (call_anatomy.md 4.5a, "Tee readers").
//!
//! A proven `itertools.tee(iterable)` site is a direct call of the runtime
//! entry whose typed id is `molt_itertools_tee` (`TirOp::runtime`, decoded at
//! ingest; the closed-world bindings complete its default `n`). It returns a
//! tuple of tee readers whatever its iterable: the runtime builds each reader
//! from the iterable's iterator, never from a `__copy__`. Each result of
//! unpacking that tuple is a tee reader.
//!
//! A `next(reader)` on such a value (the runtime `molt_next_builtin` call)
//! carries [`INLINE_TEE_STEP`]; the shared walker then emits
//! `molt_codegen_abi::tee_step::generate_tee_next`, whose miss is the same
//! runtime call. The proof is the value's producer: no name decides it.

use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_ir::runtime_fn_generated::RuntimeFn;

use crate::tir::function::{TirFunction, TirModule};
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::passes::value_identity::{
    build_forwarding_map, copy_value_source, forwarded_python_value_source, resolve_copy,
};
use crate::tir::values::ValueId;

/// Set on a `molt_next_builtin` call whose iterator is a proven tee reader.
pub const INLINE_TEE_STEP: &str = "inline_tee_step";

/// Mark every `next` of a proven tee reader in `func`; answer how many.
pub fn mark_function(func: &mut TirFunction) -> usize {
    // A reader keeps its identity through copies, frame homes and bindings.
    let copies = build_forwarding_map(func, |op| {
        copy_value_source(op).or_else(|| forwarded_python_value_source(op))
    });
    let readers: HashSet<ValueId> = {
        let producers: HashMap<ValueId, &TirOp> = func
            .blocks
            .values()
            .flat_map(|block| &block.ops)
            .flat_map(|op| op.results.iter().map(move |&result| (result, op)))
            .collect();
        func.blocks
            .values()
            .flat_map(|block| &block.ops)
            .filter(|op| {
                op.opcode == OpCode::UnpackSequence
                    && op.operands.len() == 1
                    && producers
                        .get(&resolve_copy(&copies, op.operands[0]))
                        .is_some_and(|call| call.runtime == Some(RuntimeFn::ItertoolsTee))
            })
            .flat_map(|op| op.results.iter().copied())
            .collect()
    };
    if readers.is_empty() {
        return 0;
    }
    let mut marked = 0;
    for op in func.blocks.values_mut().flat_map(|block| &mut block.ops) {
        if op.runtime == Some(RuntimeFn::NextBuiltin)
            && op.operands.len() == 2
            && readers.contains(&resolve_copy(&copies, op.operands[0]))
            && op.attrs.get(INLINE_TEE_STEP) != Some(&AttrValue::Bool(true))
        {
            op.attrs
                .insert(INLINE_TEE_STEP.into(), AttrValue::Bool(true));
            marked += 1;
        }
    }
    marked
}

/// [`mark_function`] over every body of `module`.
pub fn mark(module: &mut TirModule) -> usize {
    module.functions.iter_mut().map(mark_function).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::lower_from_simple::lower_to_tir;
    use molt_ir::FunctionIR;
    use serde_json::json;

    fn function(ops: serde_json::Value) -> TirFunction {
        lower_to_tir(&FunctionIR {
            name: "f".into(),
            params: vec!["it".into()],
            ops: serde_json::from_value(ops).unwrap(),
            return_abi: molt_ir::FunctionReturnAbi::Value,
            ..Default::default()
        })
    }

    fn marked(func: &TirFunction) -> usize {
        func.blocks
            .values()
            .flat_map(|block| &block.ops)
            .filter(|op| op.attrs.get(INLINE_TEE_STEP) == Some(&AttrValue::Bool(true)))
            .count()
    }

    #[test]
    fn next_of_an_unpacked_tee_reader_steps_inline() {
        let mut func = function(json!([
            {"kind":"const", "value":2, "out":"n"},
            {"kind":"call", "s_value":RuntimeFn::ItertoolsTee.symbol(), "args":["it","n"], "out":"pair"},
            {"kind":"unpack_sequence", "args":["pair","a","b"], "value":2},
            {"kind":"missing", "out":"m"},
            {"kind":"call", "s_value":RuntimeFn::NextBuiltin.symbol(), "args":["a","m"], "out":"x"},
            {"kind":"call", "s_value":RuntimeFn::NextBuiltin.symbol(), "args":["b","m"], "out":"y"},
            {"kind":"ret", "args":["x"]}
        ]));
        assert_eq!(mark_function(&mut func), 2);
        assert_eq!(marked(&func), 2);
    }

    #[test]
    fn next_of_any_other_iterator_keeps_the_runtime_call() {
        let mut func = function(json!([
            {"kind":"iter", "args":["it"], "out":"i"},
            {"kind":"missing", "out":"m"},
            {"kind":"call", "s_value":RuntimeFn::NextBuiltin.symbol(), "args":["i","m"], "out":"x"},
            {"kind":"ret", "args":["x"]}
        ]));
        assert_eq!(mark_function(&mut func), 0);
    }
}
