//! The two ops on the interpreting builder and as Cranelift machine code:
//! the call reaches the extension symbol with the borrowed operand words
//! and binds its owned result; the address is the symbol's own code
//! address; a malformed or non-Molt-value op is refused before any code.

use std::cell::{Cell, RefCell};

use super::super::differential::{Run, both, every_runtime_entry, kernel, machine};
use super::super::scalar::tests::{Value, native_result};
use super::super::value_table::ValueTable;
use super::*;
use crate::representation_plan::ProducerCarrierPlan;
use crate::tir::function::TirFunction;
use crate::tir::ops::OpCode;
use crate::tir::types::TirType;
use crate::tir::values::ValueId;
use molt_ir::native_callable_abi::NativeCallableAbi;
use molt_ir::tir::names::TirNameInterner;
use molt_ir::tir::op_routing::OpRouting;

const OBJECT: u64 = (0x7ff8 << 48) | (4 << 48) | 0x2000;

fn inline(value: i64) -> u64 {
    (0x7ff8 << 48) | (1 << 48) | ((value as u64) & ((1 << 47) - 1))
}

fn native_op(
    opcode: OpCode,
    operands: u32,
    symbol: &str,
    abi: NativeCallableAbi,
) -> (TirOp, TirNameInterner) {
    let mut names = TirNameInterner::default();
    let op = TirOp::new(
        opcode,
        (0..operands).map(ValueId).collect(),
        vec![ValueId(operands)],
    )
    .with_routing(OpRouting {
        native_callable_symbol: Some(names.intern(symbol)),
        native_callable_abi: Some(abi),
        ..OpRouting::EMPTY
    });
    (op, names)
}

/// Lower `op` over boxed inputs %0.., and return its result value (none
/// when it was refused) with the diagnostics.
fn lower(
    (op, names): (TirOp, TirNameInterner),
    inputs: &[u64],
    machine_only: bool,
) -> Run<Vec<String>> {
    let lowering = kernel!(names: TirNameInterner = names, op: TirOp = op; |b, inputs| -> Vec<String> {
        let func = TirFunction::new(
            "native".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Value,
        ).with_name_table(names.clone());
        let plan = ProducerCarrierPlan::default();
        let mut values = ValueTable::with_capacity(8);
        for (index, &input) in inputs.iter().enumerate() {
            values.set_value(ValueId(index as u32), input);
            values.set_repr(ValueId(index as u32), HeldCarrier::Boxed);
        }
        let diagnostics = RefCell::new(Vec::new());
        let runtime = every_runtime_entry();
        let sites = Cell::new(0);
        let mut cx = FunctionCx::<B> {
            func: &func,
            plan: &plan,
            values: &mut values,
            diagnostics: &diagnostics,
            runtime: &runtime,
            linkage: &Default::default(),
            functions: &Default::default(),
            call_sites: &sites,
        };
        match op.opcode {
            OpCode::CallNative => cx.call_native_op(b, op),
            OpCode::NativeSymbolAddr => cx.native_symbol_addr_op(b, op),
            other => panic!("{other:?} is no native op"),
        }
        let result = values.value(op.results[0]);
        (diagnostics.into_inner(), result.into_iter().collect())
    });
    let inputs: Vec<Value> = inputs.iter().copied().map(Value::Word).collect();
    if machine_only {
        machine(&lowering, &inputs, false)
    } else {
        both(&lowering, &inputs)
    }
}

#[test]
fn a_native_call_passes_borrowed_words_and_binds_the_owned_result() {
    for inputs in [vec![], vec![OBJECT], vec![OBJECT, inline(-3), inline(7)]] {
        let symbol = format!("walker_native_object_call{}", inputs.len());
        let op = native_op(
            OpCode::CallNative,
            inputs.len() as u32,
            &symbol,
            NativeCallableAbi::ObjectCallV1,
        );
        let run = lower(op, &inputs, false);
        assert_eq!(run.fact, Vec::<String>::new());
        assert_eq!(
            run.results,
            [Value::Word(native_result(&symbol, &inputs))],
            "{} arguments",
            inputs.len()
        );
        // Borrowed operands: no reference count moves for the call.
        assert_eq!(run.refcounts, [], "{} arguments", inputs.len());
        assert_eq!(
            run.runtime_calls,
            [],
            "an extension call is no runtime call"
        );
    }
}

#[test]
fn a_native_symbol_address_is_the_symbols_own_code() {
    let op = native_op(
        OpCode::NativeSymbolAddr,
        0,
        "walker_native_pyinit",
        NativeCallableAbi::PyinitModuleV1,
    );
    let run = lower(op, &[], true);
    assert_eq!(run.fact, Vec::<String>::new());
    let code = super::super::runtime_stubs::lookup("walker_native_pyinit")
        .expect("the test links the extension symbol");
    assert_eq!(run.results, [Value::Word(code as u64)]);
}

#[test]
fn a_malformed_or_non_molt_value_native_op_is_refused() {
    let mut no_symbol = native_op(OpCode::CallNative, 1, "x", NativeCallableAbi::ObjectCallV1);
    let mut without_symbol = no_symbol.0.routing().clone();
    without_symbol.native_callable_symbol = None;
    no_symbol.0.set_routing(without_symbol);
    // One payload argument, but a pointer/length/pointer machine call.
    let forward = native_op(OpCode::CallNative, 1, "x", NativeCallableAbi::ForwardF32V1);
    let wrong_arity = native_op(
        OpCode::CallNative,
        2,
        "x",
        NativeCallableAbi::ObjectCallargsV1,
    );
    for (op, refusal) in [
        (no_symbol, "lacks its native symbol or ABI"),
        (forward, "passes and returns Molt values only"),
        (wrong_arity, "does not fit ABI"),
    ] {
        let inputs = vec![OBJECT; op.0.operands.len()];
        let run = lower(op, &inputs, false);
        assert!(
            run.fact.len() == 1 && run.fact[0].contains(refusal),
            "{refusal}: {:?}",
            run.fact
        );
        assert_eq!(run.results, [], "{refusal}: a refused op binds nothing");
    }
}
