use crate::tir::function::TirFunction;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;
use molt_ir::native_callable_abi::{
    NATIVE_CALLABLE_ABI_FORWARD_F32_V1, NATIVE_CALLABLE_ABI_OBJECT_CALL_V1,
    NATIVE_CALLABLE_ABI_PYINIT_MODULE_V1,
};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_routing::{NativeCallableBinding, OpRouting};

/// `return invoke_ffi[@symbol, abi](params...)`, as `backend_ir.py` emits a
/// source extension's direct-symbol call.
fn native_call(abi: &str, symbol: &str, params: usize) -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "f".into(),
        vec![TirType::DynBox; params],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let result = func.fresh_value();
    func.value_types.insert(result, TirType::DynBox);
    let mut op = TirOp::new(
        OpCode::Call,
        (0..params as u32).map(ValueId).collect(),
        vec![result],
    );
    op.origin = Some(molt_ir::OpKind::InvokeFfi);
    op.set_routing(OpRouting {
        native_callable_export: Some(func.intern_name("ext.f")),
        native_callable_binding: Some(NativeCallableBinding::DirectSymbol),
        native_callable_abi: molt_ir::native_callable_abi::parse_native_callable_abi(abi),
        native_callable_symbol: Some(func.intern_name(symbol)),
        ..OpRouting::EMPTY
    });
    let entry = func.entry_block;
    let block = func.block_mut(entry);
    block.ops.push(op);
    block.terminator = crate::tir::blocks::Terminator::Return {
        values: vec![result],
    };
    (func, result)
}

fn entry_ops(func: &TirFunction) -> &[TirOp] {
    &func.block(func.entry_block).ops
}

fn native_symbol<'a>(func: &'a TirFunction, op: &TirOp) -> Option<(&'a str, &'static str)> {
    op.routing()
        .native_symbol_target()
        .map(|(symbol, abi)| (func.names().resolve(symbol), abi.token()))
}

fn assert_no_invoke_ffi_metadata(op: &TirOp) {
    assert_eq!(op.origin, None);
    assert!(
        op.routing().native_callable_export.is_none(),
        "{:?}",
        op.opcode
    );
    assert!(
        op.routing().native_callable_binding.is_none(),
        "{:?}",
        op.opcode
    );
}

#[test]
fn object_call_becomes_a_direct_native_call_of_its_symbol() {
    let (mut func, result) = native_call(NATIVE_CALLABLE_ABI_OBJECT_CALL_V1, "ext_f", 2);
    assert!(super::run(&mut func).total_changes() > 0);
    crate::tir::verify::verify_function(&func).expect("expanded function verifies");
    let [call] = entry_ops(&func) else {
        panic!("one op: {:?}", entry_ops(&func));
    };
    assert_eq!(call.opcode, OpCode::CallNative);
    assert_eq!(call.operands, vec![ValueId(0), ValueId(1)]);
    assert_eq!(call.results, vec![result]);
    assert_eq!(
        native_symbol(&func, call),
        Some(("ext_f", NATIVE_CALLABLE_ABI_OBJECT_CALL_V1))
    );
    assert_no_invoke_ffi_metadata(call);
}

#[test]
fn address_abis_pass_the_symbol_address_to_their_runtime_transaction() {
    for (abi, runtime, arguments) in [
        (
            NATIVE_CALLABLE_ABI_PYINIT_MODULE_V1,
            RuntimeFn::CpythonAbiRunStaticExtensionInit,
            3,
        ),
        (
            NATIVE_CALLABLE_ABI_FORWARD_F32_V1,
            RuntimeFn::NativeForwardF32,
            1,
        ),
    ] {
        let (mut func, result) = native_call(abi, "PyInit_ext", arguments);
        assert!(super::run(&mut func).total_changes() > 0);
        crate::tir::verify::verify_function(&func).expect("expanded function verifies");
        let [address, call] = entry_ops(&func) else {
            panic!("{abi}: two ops: {:?}", entry_ops(&func));
        };
        assert_eq!(address.opcode, OpCode::NativeSymbolAddr, "{abi}");
        assert!(address.operands.is_empty());
        assert_eq!(native_symbol(&func, address), Some(("PyInit_ext", abi)));
        assert_eq!(func.value_types[&address.results[0]], TirType::I64);
        let raw = crate::tir::passes::liveness::compute_raw_scalars(&func);
        assert!(raw.contains(&address.results[0]), "{abi}: released");
        assert_eq!(call.opcode, OpCode::CallRuntime, "{abi}");
        assert_eq!(call.runtime, Some(runtime), "{abi}");
        assert!(call.routing().native_symbol_target().is_none());
        let operands = std::iter::once(address.results[0])
            .chain((0..arguments as u32).map(ValueId))
            .collect::<Vec<_>>();
        assert_eq!(call.operands, operands);
        assert_eq!(call.results, vec![result]);
        assert_no_invoke_ffi_metadata(call);
    }
}

#[test]
fn a_function_without_native_calls_is_unchanged() {
    let (mut func, _) = native_call(NATIVE_CALLABLE_ABI_OBJECT_CALL_V1, "ext_f", 1);
    let call = &mut func.block_mut(func.entry_block).ops[0];
    call.set_routing(OpRouting {
        native_callable_binding: Some(NativeCallableBinding::ModuleAttr),
        ..call.routing().clone()
    });
    assert_eq!(super::run(&mut func).total_changes(), 0);
    let [call] = entry_ops(&func) else {
        panic!("one op: {:?}", entry_ops(&func));
    };
    assert_eq!(call.opcode, OpCode::Call);
    assert_eq!(call.origin, Some(molt_ir::OpKind::InvokeFfi));
}

#[test]
fn fresh_call_results_follow_block_identity_across_edits_and_restores() {
    use molt_ir::tir::Terminator;
    use molt_ir::tir::serialize::{deserialize_tir_function, serialize_tir_function};
    let (mut f, _) = native_call(NATIVE_CALLABLE_ABI_FORWARD_F32_V1, "ext_f", 1);
    let entry = f.entry_block;
    let mut tail = f.block(entry).clone();
    tail.id = f.fresh_block();
    tail.args.clear();
    let result = f.fresh_value();
    f.value_types.insert(result, TirType::DynBox);
    tail.ops[0].results[0] = result;
    tail.terminator = Terminator::Return {
        values: vec![result],
    };
    f.block_mut(entry).terminator = Terminator::Branch {
        target: tail.id,
        args: vec![],
    };
    f.insert_block(tail);
    let original = f.remove_block(entry).unwrap();
    f.insert_block(original);
    assert_ne!(f.block_ids().next(), Some(entry));
    let wire = |body: &TirFunction| serialize_tir_function(body, &Default::default()).unwrap();
    let mut restored = deserialize_tir_function(&wire(&f), &|_| None).unwrap();
    for body in [&mut f, &mut restored] {
        assert!(super::run(body).total_changes() > 0);
        crate::tir::verify::verify_function(body).unwrap();
    }
    assert_eq!(wire(&f), wire(&restored));
}
