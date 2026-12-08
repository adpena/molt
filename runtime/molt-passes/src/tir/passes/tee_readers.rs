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
//!
//! A reader of a tee whose iterable is a `range_new` result yields only that
//! range's items: the runtime builds the readers' shared iterator from the
//! range itself, so no other code holds it, and a range's items are exact
//! ints. Such a `next` also carries the exact result proof `int`
//! ([`TirOp::mark_exact_result_proof`]), so the exact solver types its
//! result and integer arithmetic on it takes the checked raw lane.

use molt_ir::deterministic_hash::HashMap;
use molt_ir::runtime_fn_generated::RuntimeFn;

use crate::tir::function::{TirFunction, TirModule};
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::passes::value_identity::{
    build_forwarding_map, copy_value_source, forwarded_python_value_source, resolve_copy,
};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

/// Set on a `molt_next_builtin` call whose iterator is a proven tee reader.
pub const INLINE_TEE_STEP: &str = "inline_tee_step";

/// Mark every `next` of a proven tee reader in `func`; answer how many.
pub fn mark_function(func: &mut TirFunction) -> usize {
    // A reader keeps its identity through copies, frame homes and bindings.
    let copies = build_forwarding_map(func, |op| {
        copy_value_source(op).or_else(|| forwarded_python_value_source(op))
    });
    // Each reader, and whether its tee iterates a `range_new` result.
    let readers: HashMap<ValueId, bool> = {
        let producers: HashMap<ValueId, &TirOp> = func
            .blocks()
            .flat_map(|block| &block.ops)
            .flat_map(|op| op.results.iter().map(move |&result| (result, op)))
            .collect();
        let producer = |value: ValueId| producers.get(&resolve_copy(&copies, value)).copied();
        func.blocks()
            .flat_map(|block| &block.ops)
            .filter(|op| op.opcode == OpCode::UnpackSequence && op.operands.len() == 1)
            .filter_map(|op| {
                let tee = producer(op.operands[0])
                    .filter(|call| call.runtime == Some(RuntimeFn::ItertoolsTee))?;
                let over_range = tee
                    .operands
                    .first()
                    .copied()
                    .and_then(producer)
                    .is_some_and(|source| {
                        source
                            .builtin_call(func.names())
                            .is_some_and(|call| call.wire_kind == molt_ir::OpKind::RangeNew)
                    });
                Some(op.results.iter().map(move |&reader| (reader, over_range)))
            })
            .flatten()
            .collect()
    };
    if readers.is_empty() {
        return 0;
    }
    let mut marked = 0;
    for op in func.blocks_mut().flat_map(|block| &mut block.ops) {
        if op.runtime != Some(RuntimeFn::NextBuiltin) || op.operands.len() != 2 {
            continue;
        }
        let Some(&over_range) = readers.get(&resolve_copy(&copies, op.operands[0])) else {
            continue;
        };
        let mut changed = false;
        if op.attrs.get(INLINE_TEE_STEP) != Some(&AttrValue::Bool(true)) {
            op.attrs
                .insert(INLINE_TEE_STEP.into(), AttrValue::Bool(true));
            changed = true;
        }
        if over_range && op.exact_result_proof() != Some(TirType::I64) {
            changed |= op.mark_exact_result_proof(&TirType::I64);
        }
        marked += usize::from(changed);
    }
    marked
}

/// [`mark_function`] over every body of `module`.
pub fn mark(module: &mut TirModule) -> (usize, molt_ir::FunctionSet) {
    let mut marked = 0;
    let mut written = molt_ir::FunctionSet::default();
    for (&id, func) in module.ids.iter().zip(&mut module.functions) {
        let count = mark_function(func);
        marked += count;
        if count > 0 {
            written.insert(id);
        }
    }
    (marked, written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::lower_from_simple::lower_to_tir;
    use molt_ir::FunctionIR;
    use serde_json::json;

    fn function(ops: serde_json::Value) -> TirFunction {
        lower_to_tir(
            &Default::default(),
            &FunctionIR {
                name: "f".into(),
                params: vec!["it".into()],
                ops: serde_json::from_value(ops).unwrap(),
                return_abi: molt_ir::FunctionReturnAbi::Value,
                ..Default::default()
            },
        )
    }

    fn marked(func: &TirFunction) -> usize {
        func.blocks()
            .flat_map(|block| &block.ops)
            .filter(|op| op.attrs.get(INLINE_TEE_STEP) == Some(&AttrValue::Bool(true)))
            .count()
    }

    #[test]
    fn next_of_an_unpacked_tee_reader_steps_inline() {
        let func = function(json!([
            {"kind":"const", "value":2, "out":"n"},
            {"kind":"call", "s_value":RuntimeFn::ItertoolsTee.symbol(), "args":["it","n"], "out":"pair"},
            {"kind":"unpack_sequence", "args":["pair","a","b"], "value":2},
            {"kind":"missing", "out":"m"},
            {"kind":"call", "s_value":RuntimeFn::NextBuiltin.symbol(), "args":["a","m"], "out":"x"},
            {"kind":"call", "s_value":RuntimeFn::NextBuiltin.symbol(), "args":["b","m"], "out":"y"},
            {"kind":"ret", "args":["x"]}
        ]));
        let mut untouched = function(json!([{"kind":"ret", "args":["it"]}]));
        untouched.name = "untouched".into();
        let mut module = TirModule::with_own_table("tee provenance", vec![untouched, func]);
        let (steps, written) = mark(&mut module);
        assert_eq!(steps, 2);
        assert_eq!(written.iter().collect::<Vec<_>>(), [module.ids[1]]);
        assert_eq!(marked(&module.functions[1]), 2);
        let (steps, written) = mark(&mut module);
        assert_eq!(steps, 0);
        assert!(written.is_empty());
    }

    /// A reader over a `range_new` result yields exact ints; a reader over
    /// any other iterable steps inline with no result proof.
    #[test]
    fn next_of_a_reader_over_a_range_proves_an_exact_int() {
        let ops = |source: serde_json::Value| {
            json!([
                {"kind":"const", "value":0, "out":"zero"},
                {"kind":"const", "value":1, "out":"one"},
                {"kind":"const", "value":2, "out":"n"},
                source,
                {"kind":"call", "s_value":RuntimeFn::ItertoolsTee.symbol(), "args":["src","n"], "out":"pair"},
                {"kind":"unpack_sequence", "args":["pair","a","b"], "value":2},
                {"kind":"missing", "out":"m"},
                {"kind":"call", "s_value":RuntimeFn::NextBuiltin.symbol(), "args":["a","m"], "out":"x"},
                {"kind":"call", "s_value":RuntimeFn::NextBuiltin.symbol(), "args":["b","m"], "out":"y"},
                {"kind":"ret", "args":["x"]}
            ])
        };
        let proofs = |func: &TirFunction| {
            func.blocks()
                .flat_map(|block| &block.ops)
                .filter(|op| op.runtime == Some(RuntimeFn::NextBuiltin))
                .map(|op| op.exact_result_proof())
                .collect::<Vec<_>>()
        };
        let mut over_range = function(ops(
            json!({"kind":"range_new", "args":["zero","it","one"], "out":"src"}),
        ));
        assert_eq!(mark_function(&mut over_range), 2);
        assert_eq!(marked(&over_range), 2);
        assert_eq!(
            proofs(&over_range),
            [Some(TirType::I64), Some(TirType::I64)]
        );
        // A second run changes nothing.
        assert_eq!(mark_function(&mut over_range), 0);

        let mut over_iterator = function(ops(json!({"kind":"iter", "args":["it"], "out":"src"})));
        assert_eq!(mark_function(&mut over_iterator), 2);
        assert_eq!(proofs(&over_iterator), [None, None]);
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
