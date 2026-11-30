use super::*;
#[cfg(feature = "llvm")]
use crate::llvm_backend::execution_abi::ExecutionModuleExt;
use molt_ir::OpKind;

#[test]
fn boxed_or_retains_selected_operand_result() {
    let ctx = Context::create();
    let backend = make_backend(&ctx);
    let mut func = TirFunction::new(
        "boxed_or_selected_owner".into(),
        vec![TirType::DynBox, TirType::DynBox],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let result = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Or,
        operands: vec![ValueId(0), ValueId(1)],
        results: vec![result],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![result],
    };

    let llvm_fn = lower_tir_to_llvm(&func, &backend);
    let ir = llvm_fn.print_to_string().to_string();
    assert!(ir.contains_execution("molt_is_truthy"), "{ir}");
    assert!(
        ir.contains_execution("call void @__molt_inline_retain(i64 %bool_or, i64 %rc_admission)"),
        "{ir}"
    );
}

#[test]
fn removed_runtime_delegates_fail_before_phantom_imports() {
    for &(opcode, dialect, operands, symbol, message) in &[
        (
            OpCode::Yield,
            Dialect::Molt,
            1usize,
            "molt_yield",
            "explicit poll/resume blocks",
        ),
        (
            OpCode::YieldFrom,
            Dialect::Molt,
            1,
            "molt_yield_from",
            "explicit poll/resume blocks",
        ),
        (
            OpCode::ScfIf,
            Dialect::Scf,
            1,
            "molt_call_0",
            "CFG before code generation",
        ),
        (
            OpCode::ScfFor,
            Dialect::Scf,
            4,
            "molt_scf_for",
            "CFG before code generation",
        ),
        (
            OpCode::ScfWhile,
            Dialect::Scf,
            2,
            "molt_scf_while",
            "CFG before code generation",
        ),
        (
            OpCode::ScfYield,
            Dialect::Scf,
            1,
            "molt_scf_yield",
            "CFG before code generation",
        ),
    ] {
        let (err, backend) =
            lowering_error_for_single_op("removed_runtime_delegate", dialect, opcode, operands);
        assert_lowering_error_contains(&err, &format!("{opcode:?}"));
        assert_lowering_error_contains(&err, message);
        assert!(
            backend.module.get_compiled_function(symbol).is_none(),
            "{symbol} must not be declared as a phantom runtime import"
        );
    }
}

#[test]
fn iterator_ops_lower_to_real_runtime_exports() {
    for &(opcode, expected, forbidden, call_name) in &[
        (
            OpCode::GetIter,
            "molt_iter_checked",
            "molt_get_iter",
            "iter_checked",
        ),
        (
            OpCode::ForIter,
            "molt_iter_next",
            "molt_for_iter",
            "for_iter_next",
        ),
    ] {
        let ctx = Context::create();
        let mut backend = make_backend(&ctx);
        admit_runtime_entry(&mut backend, expected);
        let mut func = TirFunction::new(
            format!("iterator_{call_name}"),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let operand = func.fresh_value();
        let result = func.fresh_value();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(const_none_def(operand));
        entry.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode,
            operands: vec![operand],
            results: vec![result],
            attrs: AttrDict::default(),
            source_span: None,
        });
        entry.terminator = Terminator::Return {
            values: vec![result],
        };

        let ir = try_lower_tir_to_llvm(&func, &backend)
            .unwrap()
            .print_to_string()
            .to_string();
        assert!(ir.contains_execution(expected), "{ir}");
        assert!(ir.contains_execution(call_name), "{ir}");
        assert!(!ir.contains_execution(forbidden), "{ir}");
    }
}

#[test]
#[should_panic(expected = "LLVM function type mismatch for `same_name`")]
fn llvm_symbol_signature_mismatch_rejects_tir_forward_declaration() {
    let ctx = Context::create();
    let backend = make_backend(&ctx);
    backend.module.add_compiled_function(
        "same_name",
        ctx.i64_type().fn_type(&[ctx.i64_type().into()], false),
        Some(inkwell::module::Linkage::External),
    );
    let func = TirFunction::new(
        "same_name".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let _ = declare_tir_function(&func, &backend);
}

#[test]
fn user_definitions_and_extern_declarations_never_claim_termination() {
    let ctx = Context::create();
    let mut backend = make_backend(&ctx);
    let local = TirFunction::new(
        "may_loop_forever".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let local_fn = declare_tir_function(&local, &backend);
    let external = TirFunction::new(
        "external_may_loop_forever".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    backend
        .function_linkage_abis
        .insert(external.name.clone(), test_native_linkage_abi(vec![], None));
    let external_fn = declare_extern_function(&external.name, external.param_types.len(), &backend);

    for function in [local_fn, external_fn] {
        assert!(has_fn_attr(function, "nounwind"));
        assert!(
            lacks_fn_attr(function, "willreturn"),
            "arbitrary Python/Molt functions and providers may not terminate"
        );
    }
}

#[test]
fn provider_and_consumer_share_frozen_typed_and_void_linkage_abis() {
    for exact_return in [false, true] {
        let mut typed_provider = crate::ir::FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "typed_provider".to_string(),
            params: vec![
                "value".to_string(),
                "flag".to_string(),
                "integer".to_string(),
            ],
            ops: vec![crate::ir::OpIR {
                args: Some(vec!["value".to_string()]),
                ..crate::ir::OpIR::new(OpKind::Ret)
            }],
            param_types: Some(vec![
                "float".to_string(),
                "bool".to_string(),
                "int".to_string(),
            ]),
            source_file: None,
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            parameter_custody: Vec::new(),
            execution_context: Default::default(),
            code_temperature: Default::default(),
            execution_kind: Default::default(),
        };
        if exact_return {
            typed_provider.ops = vec![
                crate::ir::OpIR {
                    out: Some("exact_value".to_string()),
                    ..crate::ir::OpIR::new(OpKind::ConstFloat)
                }
                .with_cold(|cold| cold.f_value = Some(1.25)),
                crate::ir::OpIR {
                    args: Some(vec!["exact_value".to_string()]),
                    ..crate::ir::OpIR::new(OpKind::Ret)
                },
            ];
        }
        let void_provider = crate::ir::FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "void_provider".to_string(),
            params: vec![],
            ops: vec![crate::ir::OpIR {
                ..crate::ir::OpIR::new(OpKind::RetVoid)
            }],
            param_types: None,
            source_file: None,
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            parameter_custody: Vec::new(),
            execution_context: Default::default(),
            code_temperature: Default::default(),
            execution_kind: Default::default(),
        };
        let context = crate::SimpleBackend::prepare_module_context(&mut vec![
            typed_provider.clone(),
            void_provider.clone(),
        ]);
        let typed_abi = context
            .function_linkage_abi("typed_provider")
            .expect("typed provider linkage ABI")
            .clone();
        assert_eq!(
            typed_abi.param_types,
            vec![TirType::DynBox; 3],
            "annotations cannot select a raw float, bool or int parameter carrier"
        );
        assert_eq!(
            typed_abi.return_type,
            Some(if exact_return {
                TirType::F64
            } else {
                TirType::DynBox
            }),
            "only exact scalar provenance, not a parameter annotation, establishes the return ABI"
        );
        let void_abi = context
            .function_linkage_abi("void_provider")
            .expect("void provider linkage ABI")
            .clone();
        assert_eq!(void_abi.return_type, None);

        let provider_ctx = Context::create();
        let mut provider_backend = make_backend(&provider_ctx);
        provider_backend
            .function_linkage_abis
            .insert("typed_provider".to_string(), typed_abi.clone());
        provider_backend
            .function_linkage_abis
            .insert("void_provider".to_string(), void_abi.clone());
        let typed_provider_tir = crate::tir::lower_from_simple::lower_to_tir(&typed_provider);
        let void_provider_tir = crate::tir::lower_from_simple::lower_to_tir(&void_provider);
        let typed_definition = declare_tir_function(&typed_provider_tir, &provider_backend);
        let void_definition = declare_tir_function(&void_provider_tir, &provider_backend);
        lower_tir_to_llvm(&typed_provider_tir, &provider_backend);
        lower_tir_to_llvm(&void_provider_tir, &provider_backend);
        provider_backend
            .module
            .verify()
            .expect("typed and void provider bodies must verify against their frozen linkage rows");

        let consumer_ctx = Context::create();
        let mut consumer_backend = make_backend(&consumer_ctx);
        consumer_backend
            .function_linkage_abis
            .insert("typed_provider".to_string(), typed_abi);
        consumer_backend
            .function_linkage_abis
            .insert("void_provider".to_string(), void_abi);
        let typed_declaration = declare_extern_function(
            &typed_provider_tir.name,
            typed_provider_tir.param_types.len(),
            &consumer_backend,
        );
        let void_declaration = declare_extern_function(
            &void_provider_tir.name,
            void_provider_tir.param_types.len(),
            &consumer_backend,
        );

        assert_eq!(
            typed_definition.get_type().print_to_string(),
            typed_declaration.get_type().print_to_string()
        );
        assert_eq!(
            void_definition.get_type().print_to_string(),
            void_declaration.get_type().print_to_string()
        );
        assert_eq!(void_definition.get_type().get_return_type(), None);
    }
}

#[test]
#[should_panic(expected = "LLVM function type mismatch for `gen_fn`")]
fn llvm_symbol_signature_mismatch_rejects_function_symbol_reuse() {
    let ctx = Context::create();
    let mut backend = make_backend(&ctx);
    backend.module.add_compiled_function(
        "gen_fn",
        ctx.i64_type().fn_type(&[ctx.i64_type().into()], false),
        Some(inkwell::module::Linkage::External),
    );
    backend.function_linkage_abis.insert(
        "gen_fn".to_string(),
        test_native_linkage_abi(vec![], Some(TirType::DynBox)),
    );
    let _ = crate::llvm_backend::lowering::linked_compiled_function(&backend, "gen_fn");
}
