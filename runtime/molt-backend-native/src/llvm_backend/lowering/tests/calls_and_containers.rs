use super::*;
#[cfg(feature = "llvm")]
use crate::llvm_backend::execution_abi::ExecutionModuleExt;
use inkwell::values::PhiValue;
use molt_ir::OpKind;

#[test]
fn direct_runtime_calls_use_classified_boxed_abi() {
    for (symbol, arity) in [
        ("molt_cell_new", 1),
        ("molt_cell_get", 1),
        ("molt_cell_set", 2),
        ("molt_abs_builtin", 1),
        ("molt_math_sin", 1),
        ("molt_cell_eq", 2),
        ("molt_chan_new", 1),
        ("molt_spawn", 1),
        ("molt_get_awaitable", 1),
        ("molt_exception_match_handler", 2),
        ("molt_iterator_throw", 2),
        ("molt_importlib_import_transaction", 5),
        ("molt_importlib_import_module", 2),
        ("molt_types_bootstrap", 0),
    ] {
        let ctx = Context::create();
        let mut backend = make_backend(&ctx);
        admit_runtime_entry(&mut backend, symbol);
        let mut func = TirFunction::new(
            "runtime_call".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let raw = func.fresh_value();
        let result = func.fresh_value();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(const_int_def(raw, 7));
        entry.ops.push(TirOp {
            origin: Some(OpKind::Call),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Call,
            operands: vec![raw; arity],
            results: vec![result],
            attrs: [("s_value".into(), AttrValue::Str(symbol.into()))]
                .into_iter()
                .collect(),
            source_span: None,
        });
        entry.terminator = Terminator::Return {
            values: vec![result],
        };
        let lowered = lower_tir_to_llvm(&func, &backend);
        backend
            .module
            .verify()
            .expect("classified runtime call ABI");
        let ir = lowered.print_to_string().to_string();
        assert!(
            ir.contains_execution(&format!("call i64 @{symbol}(")),
            "{ir}"
        );
        assert!(
            !ir.contains_execution(&format!("@{symbol}(i64 7")),
            "raw integer must be boxed: {ir}"
        );
        assert!(!ir.contains_execution("@molt_call_bind"), "{ir}");
        assert!(
            !ir.contains_execution("@molt_func_new_builtin_named"),
            "{ir}"
        );
        assert_eq!(
            backend
                .module
                .get_compiled_function(symbol)
                .unwrap()
                .count_params(),
            arity as u32 + 1,
            "direct symbol must retain its complete positional ABI"
        );
    }
}

#[test]
fn direct_raw_runtime_calls_bind_words_without_owners() {
    // The CLI's generated host init calls molt_runtime_init directly; its
    // manifest return is raw bits, so the word is bound as-is and never
    // released, with no boxed-call or call_bind indirection.
    let ctx = Context::create();
    let mut backend = make_backend(&ctx);
    backend
        .runtime_callable_symbols
        .insert(RuntimeFn::RuntimeInit);
    let mut func = TirFunction::new(
        "host_init".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let result = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: Some(OpKind::Call),
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Call,
        operands: vec![],
        results: vec![result],
        attrs: [("s_value".into(), AttrValue::Str("molt_runtime_init".into()))]
            .into_iter()
            .collect(),
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![result],
    };
    let lowered = lower_tir_to_llvm(&func, &backend);
    backend.module.verify().expect("raw runtime call ABI");
    let ir = lowered.print_to_string().to_string();
    assert!(
        ir.contains_execution("call i64 @molt_runtime_init()"),
        "{ir}"
    );
    assert!(
        !ir.contains_execution("molt_dec_ref"),
        "raw bits own nothing: {ir}"
    );
    assert!(!ir.contains_execution("@molt_call_bind"), "{ir}");
    assert_eq!(
        backend
            .module
            .get_function(molt_ir::runtime_fn_generated::RuntimeFn::RuntimeInit.linker_symbol())
            .unwrap()
            .count_params(),
        0
    );
}

#[test]
fn direct_boxed_runtime_calls_preserve_void_result_contracts() {
    for (symbol, arity) in [("molt_print_newline", 0)] {
        for with_result in [false, true] {
            let ctx = Context::create();
            let mut backend = make_backend(&ctx);
            admit_runtime_entry(&mut backend, symbol);
            let mut func = TirFunction::new(
                "void_runtime_call".into(),
                vec![],
                TirType::DynBox,
                molt_ir::FunctionReturnAbi::Value,
            );
            let arg = func.fresh_value();
            let result = func.fresh_value();
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry.ops.push(const_none_def(arg));
            entry.ops.push(TirOp {
                origin: Some(OpKind::Call),
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::Call,
                operands: vec![arg; arity],
                results: if with_result { vec![result] } else { vec![] },
                attrs: [("s_value".into(), AttrValue::Str(symbol.into()))]
                    .into_iter()
                    .collect(),
                source_span: None,
            });
            entry.terminator = Terminator::Return { values: vec![arg] };
            if with_result {
                let error = try_lower_tir_to_llvm(&func, &backend).expect_err("void call result");
                assert_lowering_error_contains(&error, "has result values");
            } else {
                let lowered = lower_tir_to_llvm(&func, &backend);
                let ir = lowered.print_to_string().to_string();
                assert!(
                    ir.contains_execution(&format!("call void @{symbol}(")),
                    "{ir}"
                );
                backend.module.verify().expect("void boxed call ABI");
            }
        }
    }
}

#[test]
fn boxed_runtime_calls_require_selected_runtime_before_materialization() {
    // The runtime callable stays live after its spelling-only Copy lane retires.
    for (opcode, origin, symbol) in [
        (OpCode::Call, OpKind::Call, "molt_cell_new"),
        (OpCode::Copy, OpKind::AsciiFromObj, "molt_ascii_from_obj"),
        (OpCode::Call, OpKind::Call, "molt_spawn"),
    ] {
        for bound in [false, true] {
            let ctx = Context::create();
            let mut backend = make_backend(&ctx);
            let symbol = symbol.to_string();
            retire_runtime_entry(&mut backend, &symbol);
            let mut func = TirFunction::new(
                "unavailable_runtime".into(),
                vec![],
                TirType::DynBox,
                molt_ir::FunctionReturnAbi::Value,
            );
            let arg = func.fresh_value();
            let none = func.fresh_value();
            let result = func.fresh_value();
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry.ops.push(const_int_def(arg, i64::MAX));
            entry.ops.push(const_none_def(none));
            entry.ops.push(TirOp {
                origin: Some(origin),
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode,
                operands: vec![arg],
                results: if bound { vec![result] } else { vec![] },
                attrs: AttrDict::from_iter([("s_value".into(), AttrValue::Str(symbol.clone()))]),
                source_span: None,
            });
            entry.terminator = Terminator::Return { values: vec![none] };
            let error = try_lower_tir_to_llvm(&func, &backend)
                .expect_err("runtime availability must precede materialization");
            assert_lowering_error_contains(
                &error,
                &format!("boxed runtime symbol `{symbol}` is unavailable in the selected runtime"),
            );
            assert!(backend.module.get_compiled_function(&symbol).is_none());
            let ir = backend.module.print_to_string().to_string();
            assert!(
                !ir.contains_execution("call i64 @molt_int_from_i64("),
                "{ir}"
            );
            assert!(
                !ir.contains_execution("call void @__molt_inline_release("),
                "{ir}"
            );
        }
    }
}

#[test]
fn direct_runtime_calls_reject_unclassified_arity_and_internal_target() {
    for (symbol, kind, arity) in [
        ("molt_cell_new", OpKind::Call, 2),
        ("molt_unknown_cell", OpKind::Call, 1),
        ("molt_cell_get", OpKind::CallInternal, 1),
        ("molt_int_from_i64", OpKind::Call, 1),
        ("molt_int_as_i64", OpKind::Call, 1),
        ("molt_is_truthy", OpKind::Call, 1),
        ("molt_obj_get_state", OpKind::Call, 1),
    ] {
        let ctx = Context::create();
        let backend = make_backend(&ctx);
        let mut func = TirFunction::new(
            "invalid_runtime_call".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let arg = func.fresh_value();
        let result = func.fresh_value();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(const_none_def(arg));
        entry.ops.push(TirOp {
            origin: Some(kind),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Call,
            operands: vec![arg; arity],
            results: vec![result],
            attrs: [("s_value".into(), AttrValue::Str(symbol.into()))]
                .into_iter()
                .collect(),
            source_span: None,
        });
        entry.terminator = Terminator::Return {
            values: vec![result],
        };
        let error = try_lower_tir_to_llvm(&func, &backend).expect_err("unknown ABI must fail");
        assert_lowering_error_contains(&error, "no exact native linkage ABI");
    }
}

#[test]
fn boxed_runtime_calls_retire_unbound_owned_results() {
    for (opcode, kind, symbol) in [
        (OpCode::Call, OpKind::Call, "molt_cell_new"),
        (OpCode::Copy, OpKind::AsciiFromObj, "molt_ascii_from_obj"),
    ] {
        let ctx = Context::create();
        let mut backend = make_backend(&ctx);
        admit_runtime_entry(&mut backend, symbol);
        let mut func = TirFunction::new(
            "discard_runtime_result".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let arg = func.fresh_value();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(const_none_def(arg));
        entry.ops.push(TirOp {
            origin: Some(kind),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode,
            operands: vec![arg],
            results: vec![],
            attrs: [("s_value".into(), AttrValue::Str(symbol.into()))]
                .into_iter()
                .collect(),
            source_span: None,
        });
        entry.terminator = Terminator::Return { values: vec![arg] };
        let lowered = lower_tir_to_llvm(&func, &backend);
        let ir = lowered.print_to_string().to_string();
        assert!(
            ir.contains_execution(&format!("call i64 @{symbol}(")),
            "{ir}"
        );
        assert!(
            ir.contains_execution(&format!(
                "call void @__molt_inline_release(i64 %{symbol}, i64 %rc_admission)"
            )),
            "{ir}"
        );
        backend
            .module
            .verify()
            .expect("discarded boxed result ownership");
    }
}

#[test]
fn boxed_runtime_calls_retire_temporary_integer_owners_separately_from_results() {
    for (opcode, origin, symbol, returns_value) in [
        (OpCode::Call, OpKind::Call, "molt_cell_new", true),
        (
            OpCode::Copy,
            OpKind::AsciiFromObj,
            "molt_ascii_from_obj",
            true,
        ),
        // The machine ABI returns an owned boxed None, not void.
        (OpCode::Call, OpKind::Call, "molt_spawn", true),
    ] {
        for (value, inline_proven) in [(7, false), (7, true), (i64::MAX, false), (i64::MIN, false)]
        {
            for bound in [false, true] {
                if bound && !returns_value {
                    continue;
                }
                let ctx = Context::create();
                let mut backend = make_backend(&ctx);
                let symbol = symbol.to_string();
                admit_runtime_entry(&mut backend, &symbol);
                let mut func = TirFunction::new(
                    "boxed_argument_owner".into(),
                    vec![],
                    TirType::DynBox,
                    molt_ir::FunctionReturnAbi::Value,
                );
                let arg = func.fresh_value();
                let none = func.fresh_value();
                let result = func.fresh_value();
                if inline_proven {
                    let mut facts = crate::representation_plan::ProducerCarrierPlan::default();
                    facts
                        .repr_by_value
                        .insert(arg, molt_ir::repr::Repr::RawI64Safe);
                    backend.function_repr_facts.insert(func.name.clone(), facts);
                }
                let entry = func.blocks.get_mut(&func.entry_block).unwrap();
                entry.ops.push(const_int_def(arg, value));
                entry.ops.push(const_none_def(none));
                entry.ops.push(TirOp {
                    origin: Some(origin),
                    runtime: None,
                    callee: None,
                    dialect: Dialect::Molt,
                    opcode,
                    operands: vec![arg],
                    results: if bound { vec![result] } else { vec![] },
                    attrs: AttrDict::from_iter([(
                        "s_value".into(),
                        AttrValue::Str(symbol.clone()),
                    )]),
                    source_span: None,
                });
                entry.terminator = Terminator::Return {
                    values: vec![if bound { result } else { none }],
                };
                let ir = try_lower_tir_to_llvm(&func, &backend)
                    .unwrap_or_else(|error| panic!("{origin}: {:?}", error.diagnostics()))
                    .print_to_string()
                    .to_string();
                backend
                    .module
                    .verify()
                    .expect("boxed argument owner lifetime");
                assert_eq!(
                    ir.contains_execution(&format!("call i64 @molt_int_from_i64(i64 {value})")),
                    !inline_proven,
                    "{ir}"
                );
                let release = "call void @__molt_inline_release(i64 %boxed_call_owner_bits, i64 %rc_admission)";
                assert_eq!(
                    ir.matches_execution(release).count(),
                    usize::from(!inline_proven),
                    "{ir}"
                );
                assert_eq!(
                    ir.matches_execution("call void @__molt_inline_release(")
                        .count(),
                    usize::from(!inline_proven) + usize::from(returns_value && !bound),
                    "{ir}"
                );
                let call = format!(
                    "call {} @{symbol}(",
                    if returns_value { "i64" } else { "void" }
                );
                if !inline_proven {
                    assert!(
                        ir.find_execution(&call).unwrap() < ir.find_execution(release).unwrap(),
                        "{ir}"
                    );
                }
            }
        }
    }
}

#[test]
fn callable_dispatch_retires_only_discarded_owned_results() {
    for (opcode, origin, argc, result_name) in [
        (
            OpCode::Call,
            Some(OpKind::CallFunc),
            1,
            "call_func_or_bind_phi",
        ),
        (
            OpCode::Call,
            Some(OpKind::CallFunction),
            1,
            "call_func_or_bind_phi",
        ),
        (OpCode::Call, Some(OpKind::CallBind), 2, "molt_call_bind_ic"),
        (
            OpCode::Call,
            Some(OpKind::CallIndirect),
            2,
            "molt_call_indirect_ic",
        ),
        (OpCode::Call, Some(OpKind::CallGuarded), 1, "call_func"),
        (OpCode::Call, Some(OpKind::Call), 1, "call_result"),
        (
            OpCode::CallMethod,
            Some(OpKind::CallMethod),
            1,
            "call_method_bind",
        ),
        (
            OpCode::CallLoadedMethod,
            Some(OpKind::CallLoadedMethod),
            2,
            "method_site_call",
        ),
        (OpCode::CallBuiltin, None, 2, "call_builtin"),
        (OpCode::CallBuiltin, None, 1, "name_result"),
        (OpCode::CallBuiltin, Some(OpKind::RangeNew), 3, "range_new"),
    ] {
        for bound in [false, true] {
            let ctx = Context::create();
            let backend = make_backend(&ctx);
            let mut func = TirFunction::new(
                "call_result_owner".into(),
                vec![],
                TirType::DynBox,
                molt_ir::FunctionReturnAbi::Value,
            );
            let input = func.fresh_value();
            let result = func.fresh_value();
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry.ops.push(const_none_def(input));
            let mut attrs = AttrDict::from_iter([("method".into(), AttrValue::Str("m".into()))]);
            // Generic CallBuiltin has no preserved source-kind metadata;
            // only specialized primitives such as range_new retain it.
            if result_name == "name_result" {
                attrs.insert("name".into(), AttrValue::Str("len".into()));
            }
            let kind = origin.unwrap_or(OpKind::CallBuiltin);
            let operands = if opcode == OpCode::CallLoadedMethod {
                // CPython's CALL takes the pair its method load produced;
                // the method-site pass stamps both with one site.
                let pair = vec![func.fresh_value(), func.fresh_value()];
                func.blocks
                    .get_mut(&func.entry_block)
                    .unwrap()
                    .ops
                    .push(TirOp {
                        origin: None,
                        runtime: None,
                        callee: None,
                        dialect: Dialect::Molt,
                        opcode: OpCode::LoadMethod,
                        operands: vec![input],
                        results: pair.clone(),
                        attrs: AttrDict::from_iter([
                            ("name".into(), AttrValue::Str("m".into())),
                            ("method_site".into(), AttrValue::Int(0)),
                        ]),
                        source_span: None,
                    });
                pair
            } else {
                vec![input; argc]
            };
            let mut call = TirOp {
                origin,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode,
                operands,
                results: if bound { vec![result] } else { vec![] },
                attrs,
                source_span: None,
            };
            if opcode == OpCode::CallLoadedMethod {
                call.set_argument_custody(&[molt_ir::ParameterCustody::Transferred; 2]);
                call.set_method_site(Some(0));
            }
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry.ops.push(call);
            entry.terminator = Terminator::Return {
                values: vec![if bound { result } else { input }],
            };
            let ir = try_lower_tir_to_llvm(&func, &backend)
                .unwrap_or_else(|error| panic!("{kind}: {:?}", error.diagnostics()))
                .print_to_string()
                .to_string();
            backend
                .module
                .verify()
                .unwrap_or_else(|error| panic!("{kind}: {error}"));
            let release =
                format!("call void @__molt_inline_release(i64 %{result_name}, i64 %rc_admission)");
            assert_eq!(
                ir.matches_execution(&release).count(),
                usize::from(!bound),
                "{kind}, bound={bound}: {ir}"
            );
        }
    }
}

#[test]
fn compiled_call_results_use_semantic_ownership_without_boxing_discarded_scalars() {
    for kind in [OpKind::Call, OpKind::CallInternal] {
        for return_type in [
            None,
            Some(TirType::DynBox),
            Some(TirType::Str),
            Some(TirType::BigInt),
            Some(TirType::I64),
            Some(TirType::F64),
            Some(TirType::Bool),
            Some(TirType::None),
        ] {
            for bound in [false, true] {
                let ctx = Context::create();
                let mut backend = make_backend(&ctx);
                backend.function_linkage_abis.insert(
                    "compiled_result_target".into(),
                    test_native_linkage_abi(vec![], return_type.clone()),
                );
                let mut func = TirFunction::new(
                    "compiled_result_owner".into(),
                    vec![],
                    TirType::DynBox,
                    molt_ir::FunctionReturnAbi::Value,
                );
                let input = func.fresh_value();
                let result = func.fresh_value();
                let entry = func.blocks.get_mut(&func.entry_block).unwrap();
                entry.ops.push(const_none_def(input));
                entry.ops.push(TirOp {
                    origin: Some(kind),
                    runtime: None,
                    callee: None,
                    dialect: Dialect::Molt,
                    opcode: OpCode::Call,
                    operands: vec![],
                    results: if bound { vec![result] } else { vec![] },
                    attrs: AttrDict::from_iter([(
                        "s_value".into(),
                        AttrValue::Str("compiled_result_target".into()),
                    )]),
                    source_span: None,
                });
                entry.terminator = Terminator::Return {
                    values: vec![if bound { result } else { input }],
                };
                let ir = try_lower_tir_to_llvm(&func, &backend)
                    .unwrap_or_else(|error| {
                        panic!("{kind}, {return_type:?}: {:?}", error.diagnostics())
                    })
                    .print_to_string()
                    .to_string();
                backend
                    .module
                    .verify()
                    .unwrap_or_else(|error| panic!("{kind}, {return_type:?}: {error}"));
                let owned = return_type.as_ref().is_some_and(|ty| !ty.is_unboxed());
                assert_eq!(
                    ir.matches_execution(
                        "call void @__molt_inline_release(i64 %direct_call, i64 %rc_admission)"
                    )
                    .count(),
                    usize::from(owned && !bound),
                    "{kind}, {return_type:?}, bound={bound}: {ir}",
                );
                if !bound {
                    assert!(
                        !ir.contains_execution("@molt_int_from_i64("),
                        "discarded scalar must not allocate: {ir}"
                    );
                }
            }
        }
    }
}

#[test]
fn hash_constructors_share_typed_and_preserved_failure_cfg() {
    for (opcode, preserved, new_symbol, mutate_symbol, width) in [
        (OpCode::BuildDict, None, "molt_dict_new", "molt_dict_set", 2),
        (OpCode::BuildSet, None, "molt_set_new", "molt_set_add", 1),
        (
            OpCode::Copy,
            Some(OpKind::DictNew),
            "molt_dict_new",
            "molt_dict_set",
            2,
        ),
        (
            OpCode::Copy,
            Some(OpKind::SetNew),
            "molt_set_new",
            "molt_set_add",
            1,
        ),
        (
            OpCode::Copy,
            Some(OpKind::FrozensetNew),
            "molt_frozenset_new",
            "molt_frozenset_add",
            1,
        ),
    ] {
        let ctx = Context::create();
        let backend = make_backend(&ctx);
        let mut func = TirFunction::new(
            "hash_literal_transaction".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let raw = func.fresh_value();
        let result = func.fresh_value();
        let attrs = AttrDict::default();
        let origin = preserved;
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(const_int_def(raw, i64::MAX));
        entry.ops.push(TirOp {
            origin,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode,
            operands: vec![raw; width * 2],
            results: vec![result],
            attrs,
            source_span: None,
        });
        entry.terminator = Terminator::Return {
            values: vec![result],
        };
        let llvm_fn = lower_tir_to_llvm(&func, &backend);
        backend.module.verify().expect("owned hash aggregate CFG");
        let ir = llvm_fn.print_to_string().to_string();
        if width == 2 {
            assert_eq!(
                ir.matches_execution("call i64 @molt_dict_literal(").count(),
                1,
                "{ir}"
            );
            assert!(
                !ir.contains_execution("@molt_dict_new(")
                    && !ir.contains_execution("@molt_dict_set("),
                "{ir}"
            );
            assert_eq!(
                ir.matches_execution("call i64 @molt_int_from_i64(").count(),
                1,
                "{ir}"
            );
            assert!(
                ir.find_execution("call i64 @molt_int_from_i64(").unwrap()
                    < ir.find_execution("call i64 @molt_dict_literal(").unwrap(),
                "{ir}"
            );
            assert_eq!(
                ir.matches_execution("call void @__molt_inline_release(i64 %dictionary_owner_bits")
                    .count(),
                1,
                "the repeated operand owns one temporary on success and failure: {ir}"
            );
            continue;
        }
        assert!(
            ir.contains_execution(&format!("@{new_symbol}(i64 2)")),
            "{ir}"
        );
        assert!(
            ir.contains_execution(&format!("call i64 @{mutate_symbol}")),
            "{ir}"
        );
        assert!(
            ir.find_execution("aggregate_created").unwrap()
                < ir.find_execution("call i64 @molt_int_from_i64").unwrap(),
            "allocation failure must branch before any operand boxing/hashing: {ir}"
        );
        assert!(ir.contains_execution("aggregate_abort"), "{ir}");
        assert_eq!(
            ir.matches_execution("call i64 @molt_int_from_i64(").count(),
            1,
            "the value repeated in every entry is boxed once: {ir}"
        );
        assert_eq!(
            ir.matches_execution("call void @__molt_inline_release(i64 %aggregate_owner_bits")
                .count(),
            1,
            "its one box is released once on both paths: {ir}"
        );
        assert_eq!(
            ir.matches_execution(
                "call void @__molt_inline_release(i64 %aggregate, i64 %rc_admission)"
            )
            .count(),
            1,
            "only the failure path releases the partial aggregate: {ir}"
        );
        assert!(ir.contains_execution("aggregate_result = phi i64"), "{ir}");
        assert!(
            !ir.contains_execution("aggregate_result = phi i64 [ %aggregate_insert"),
            "mutator return must never replace the constructor owner: {ir}"
        );
        let mutations: Vec<_> = ir
            .match_indices_execution(&format!("call i64 @{mutate_symbol}"))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(mutations.len(), 2, "{ir}");
        let mutation = mutations[0];
        assert!(
            !ir.contains_execution("%aggregate_box_failed"),
            "a full-range int box is a fixed allocation and never fails: {ir}"
        );
        assert!(
            !ir[..mutation].contains_execution("@molt_exception_pending()"),
            "allocation reports failure through its word: {ir}"
        );
        assert!(
            ir[mutation..].contains_execution("@molt_exception_pending()"),
            "mutation failure must precede commit: {ir}"
        );
        assert!(
            ir[mutations[0]..mutations[1]].contains_execution("@molt_exception_pending()"),
            "first insertion failure must branch before later operand hashing/mutation: {ir}"
        );
        assert!(
            !ir.contains_execution("_builder_"),
            "hash constructors have no scratch builder ABI: {ir}"
        );
        assert_eq!(
            ir.contains_execution("call void @__molt_inline_release(i64 %aggregate_insert"),
            width == 1,
            "generated mutator ownership must dispose owned set/frozenset returns without releasing borrowed dict returns: {ir}"
        );
    }
}

#[test]
fn dictionary_full_pairs_materialize_once_before_the_constructor() {
    let ctx = Context::create();
    let backend = make_backend(&ctx);
    let mut func = TirFunction::new(
        "dictionary_full_pairs".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let first = func.fresh_value();
    let second = func.fresh_value();
    let result = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(const_int_def(first, i64::MAX));
    entry.ops.push(const_int_def(second, i64::MIN));
    // {first: first, second: first}: the second entry's key is new, its value
    // repeats the first entry's.
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::BuildDict,
        operands: vec![first, first, second, first],
        results: vec![result],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![result],
    };
    let llvm_fn = lower_tir_to_llvm(&func, &backend);
    backend
        .module
        .verify()
        .expect("full-pairs dictionary construction must verify");
    let ir = llvm_fn.print_to_string().to_string();
    let at = |needle: &str| -> Vec<usize> {
        ir.match_indices_execution(needle)
            .map(|(index, _)| index)
            .collect()
    };
    let boxes = at("call i64 @molt_int_from_i64(");
    let constructors = at("call i64 @molt_dict_literal(");
    assert_eq!(boxes.len(), 2, "each distinct value is boxed once: {ir}");
    assert_eq!(constructors.len(), 1, "{ir}");
    assert!(
        boxes[0] < boxes[1] && boxes[1] < constructors[0],
        "both complete pairs precede the single constructor: {ir}"
    );
    assert!(
        !ir.contains_execution("@molt_dict_set(") && !ir.contains_execution("@molt_dict_new("),
        "{ir}"
    );
    assert_eq!(
        ir.matches_execution("store i64 %boxed_int,").count(),
        3,
        "the first identity supplies the first key and both values: {ir}"
    );
    assert_eq!(
        ir.matches_execution("call void @__molt_inline_release(i64 %dictionary_owner_bits")
            .count(),
        2,
        "each distinct temporary retires once: {ir}"
    );
}

#[test]
fn direct_compiled_calls_box_scalar_arguments_as_borrowed_temporaries() {
    for (param, boxed) in [(TirType::DynBox, true), (TirType::I64, false)] {
        let ctx = Context::create();
        let mut backend = make_backend(&ctx);
        backend.function_linkage_abis.insert(
            "borrowing_target".into(),
            test_native_linkage_abi(vec![param], Some(TirType::DynBox)),
        );
        let mut func = TirFunction::new(
            "direct_argument_owner".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let raw = func.fresh_value();
        let result = func.fresh_value();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(const_int_def(raw, i64::MAX));
        entry.ops.push(TirOp {
            origin: Some(OpKind::Call),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Call,
            operands: vec![raw],
            results: vec![result],
            attrs: AttrDict::from_iter([(
                "s_value".into(),
                AttrValue::Str("borrowing_target".into()),
            )]),
            source_span: None,
        });
        entry.terminator = Terminator::Return {
            values: vec![result],
        };
        let llvm_fn = lower_tir_to_llvm(&func, &backend);
        backend
            .module
            .verify()
            .expect("direct compiled call arguments must verify");
        let ir = llvm_fn.print_to_string().to_string();
        if boxed {
            let call = "call i64 @borrowing_target(i64 %boxed_int)";
            let release =
                "call void @__molt_inline_release(i64 %direct_call_owner_bits, i64 %rc_admission)";
            assert!(
                ir.contains_execution(call),
                "a boxed parameter receives a box: {ir}"
            );
            assert!(
                ir.find_execution(call).unwrap() < ir.find_execution(release).unwrap(),
                "the callee borrows its argument, so the box outlives the call: {ir}"
            );
            assert_eq!(
                ir.matches_execution("call void @__molt_inline_release(")
                    .count(),
                1,
                "{ir}"
            );
            assert!(
                ir.contains_execution("ret i64 %direct_call")
                    && !ir.contains_execution("%direct_call_result = phi"),
                "a fixed box never fails, so the callee always runs: {ir}"
            );
        } else {
            assert!(
                ir.contains_execution("call i64 @borrowing_target(i64 9223372036854775807)"),
                "a raw parameter receives the raw word: {ir}"
            );
            assert!(
                !ir.contains_execution("@molt_int_from_i64(")
                    && !ir.contains_execution("@__molt_inline_release("),
                "{ir}"
            );
        }
    }
}

#[test]
fn handwritten_container_owned_results_release_when_discarded() {
    for (opcode, preserved, operand_count, producer) in [
        (OpCode::BuildList, None, 1, "molt_list_from_values"),
        (OpCode::BuildTuple, None, 1, "molt_tuple_from_values"),
        (OpCode::BuildSet, None, 1, "molt_set_new"),
        (OpCode::BuildDict, None, 2, "molt_dict_literal"),
        (
            OpCode::Copy,
            Some(OpKind::FrozensetNew),
            1,
            "molt_frozenset_new",
        ),
        (OpCode::BuildSlice, None, 3, "molt_slice_new"),
        (OpCode::GetIter, None, 1, "molt_iter_checked"),
        (OpCode::IterNext, None, 1, "molt_iter_next"),
        (OpCode::ForIter, None, 1, "molt_iter_next"),
    ] {
        let ctx = Context::create();
        let mut backend = make_backend(&ctx);
        admit_runtime_entry(&mut backend, producer);
        let mut func = TirFunction::new(
            "discard_container_result".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let fallback = func.fresh_value();
        let operands: Vec<_> = (0..operand_count).map(|_| func.fresh_value()).collect();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(const_none_def(fallback));
        for &operand in &operands {
            entry.ops.push(const_none_def(operand));
        }
        let attrs = AttrDict::default();
        let origin = preserved;
        entry.ops.push(TirOp {
            origin,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode,
            operands,
            results: vec![],
            attrs,
            source_span: None,
        });
        entry.terminator = Terminator::Return {
            values: vec![fallback],
        };

        let llvm_fn = lower_tir_to_llvm(&func, &backend);
        backend
            .module
            .verify()
            .unwrap_or_else(|error| panic!("{opcode:?} {preserved:?}: {error}"));
        let ir = llvm_fn.print_to_string().to_string();
        let mut produced = Vec::new();
        let mut releases = Vec::new();
        for block in llvm_fn.get_basic_blocks() {
            let mut current = block.get_first_instruction();
            while let Some(instruction) = current {
                current = instruction.get_next_instruction();
                let Ok(call) = inkwell::values::CallSiteValue::try_from(instruction) else {
                    continue;
                };
                let Some(callee) = call.get_called_fn_value() else {
                    continue;
                };
                if callee.get_name().to_bytes() == test_execution_symbol(producer).as_bytes() {
                    produced.push(call.try_as_basic_value().unwrap_basic().into_int_value());
                } else if callee.get_name().to_bytes()
                    == test_execution_symbol("__molt_inline_release").as_bytes()
                {
                    let owner = instruction
                        .get_operand(1)
                        .unwrap()
                        .value()
                        .unwrap()
                        .into_int_value();
                    releases.push((block, owner));
                }
            }
        }
        assert_eq!(produced.len(), 1, "{opcode:?} {preserved:?}: {ir}");
        // The completion block retires the committed owner. A set's earlier
        // abort edge separately retires its partial aggregate and each mutator
        // retires its own result; none may substitute for completion cleanup.
        let completion_releases: Vec<_> = releases
            .iter()
            .filter(|(block, _)| {
                block.get_terminator().is_some_and(|terminator| {
                    terminator.get_opcode() == inkwell::values::InstructionOpcode::Return
                })
            })
            .map(|(_, owner)| *owner)
            .collect();
        assert_eq!(
            completion_releases.len(),
            1,
            "{opcode:?} {preserved:?}: {ir}"
        );
        let retired = completion_releases[0];
        assert_eq!(
            releases
                .iter()
                .filter(|(_, owner)| *owner == retired)
                .count(),
            1,
            "the completion owner is retired exactly once: {opcode:?} {preserved:?}: {ir}"
        );
        if retired != produced[0] {
            let phi = PhiValue::try_from(retired.as_instruction().unwrap())
                .expect("the retired owner must be the producer or its success/None join");
            let incoming: Vec<_> = phi
                .get_incomings()
                .map(|(value, _)| value.into_int_value())
                .collect();
            let none = ctx
                .i64_type()
                .const_int(nanbox::QNAN | nanbox::TAG_NONE, false);
            assert_eq!(incoming.len(), 2, "{opcode:?} {preserved:?}: {ir}");
            assert!(
                incoming.contains(&produced[0]),
                "the actual producer owns the successful result: {ir}"
            );
            assert!(
                incoming.contains(&none),
                "failure retires only immortal None: {ir}"
            );
        }
    }

    let ctx = Context::create();
    let backend = make_backend(&ctx);
    let mut func = TirFunction::new(
        "discard_unboxed_iter_results".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let fallback = func.fresh_value();
    let iterator = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(const_none_def(fallback));
    entry.ops.push(const_none_def(iterator));
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::IterNextUnboxed,
        operands: vec![iterator],
        results: vec![],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![fallback],
    };
    let llvm_fn = lower_tir_to_llvm(&func, &backend);
    backend
        .module
        .verify()
        .expect("discarded unboxed iterator results");
    let ir = llvm_fn.print_to_string().to_string();
    for result in ["iter_next_unboxed_word_load", "iter_next_unboxed"] {
        assert!(
            ir.contains_execution(&format!("call void @__molt_inline_release(i64 %{result}")),
            "discarded unboxed iterator result {result} must be retired: {ir}"
        );
    }
}

#[test]
fn proven_pair_step_is_one_call_with_two_word_loads() {
    let ctx = Context::create();
    let backend = make_backend(&ctx);
    let mut func = TirFunction::new(
        "pair_step".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let iterator = func.fresh_value();
    let [first, second, done] = [func.fresh_value(), func.fresh_value(), func.fresh_value()];
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(const_none_def(iterator));
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::IterNextUnpack2,
        operands: vec![iterator],
        results: vec![first, second, done],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![second],
    };
    let llvm_fn = lower_tir_to_llvm(&func, &backend);
    backend.module.verify().expect("pair step");
    let ir = llvm_fn.print_to_string().to_string();
    assert_eq!(
        ir.matches("call i64 @molt_iter_next_unpack2").count(),
        1,
        "{ir}"
    );
    assert!(
        ir.matches("= load i64, ptr %iter_next_unpack2_word")
            .count()
            >= 2,
        "{ir}"
    );
    assert!(
        ir.contains("%iter_next_unpack2_words = alloca i64, i64 2"),
        "{ir}"
    );
    assert!(
        !ir.contains("@molt_unpack_sequence"),
        "the fused step makes no item: {ir}"
    );
}

#[test]
fn iterator_calls_box_and_retire_raw_inputs() {
    for (opcode, symbol) in [
        (OpCode::GetIter, "molt_iter_checked"),
        (OpCode::IterNext, "molt_iter_next"),
        (OpCode::ForIter, "molt_iter_next"),
    ] {
        let ctx = Context::create();
        let mut backend = make_backend(&ctx);
        admit_runtime_entry(&mut backend, symbol);
        let mut func = TirFunction::new(
            "raw_iterator_input".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let raw = func.fresh_value();
        let fallback = func.fresh_value();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(const_int_def(raw, i64::MAX));
        entry.ops.push(const_none_def(fallback));
        entry.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode,
            operands: vec![raw],
            results: vec![],
            attrs: AttrDict::default(),
            source_span: None,
        });
        entry.terminator = Terminator::Return {
            values: vec![fallback],
        };

        let llvm_fn = lower_tir_to_llvm(&func, &backend);
        backend
            .module
            .verify()
            .unwrap_or_else(|error| panic!("{opcode:?}: {error}"));
        let ir = llvm_fn.print_to_string().to_string();
        let call = format!("call i64 @{symbol}(i64 %boxed_int)");
        let input_release =
            "call void @__molt_inline_release(i64 %boxed_call_owner_bits, i64 %rc_admission)";
        assert!(
            ir.contains_execution("call i64 @molt_int_from_i64(i64 9223372036854775807)"),
            "{ir}"
        );
        assert!(
            ir.contains_execution(&call),
            "raw iterator input must reach {symbol} boxed: {ir}"
        );
        assert!(
            ir.contains_execution(input_release),
            "temporary iterator owner must be retired: {ir}"
        );
        assert!(
            ir.find_execution(&call).unwrap() < ir.find_execution(input_release).unwrap(),
            "iterator input must remain owned through the runtime borrow: {ir}"
        );
        // The box is a fixed allocation, so the call is the only path and its
        // own result is the discarded owner.
        let result = execution_result_of(&ir, &call);
        assert!(
            ir.contains_execution(&format!(
                "call void @__molt_inline_release(i64 {result}, i64 %rc_admission)"
            )),
            "discarded iterator result must be retired: {ir}"
        );
        assert!(
            !ir.contains_execution("%boxed_call_result = phi"),
            "a fixed box has no failure path to merge: {ir}"
        );
    }

    let ctx = Context::create();
    let backend = make_backend(&ctx);
    let mut func = TirFunction::new(
        "raw_unboxed_iterator_input".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let raw = func.fresh_value();
    let fallback = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(const_int_def(raw, i64::MAX));
    entry.ops.push(const_none_def(fallback));
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::IterNextUnboxed,
        operands: vec![raw],
        results: vec![],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![fallback],
    };

    let llvm_fn = lower_tir_to_llvm(&func, &backend);
    backend
        .module
        .verify()
        .expect("raw unboxed iterator input ownership");
    let ir = llvm_fn.print_to_string().to_string();
    let call = "call i64 @molt_iter_next_unboxed(i64 %boxed_int, i64 %iter_next_unboxed_words_ptr)";
    let input_release =
        "call void @__molt_inline_release(i64 %iter_next_unboxed_owner_bits, i64 %rc_admission)";
    assert!(
        ir.contains_execution(call),
        "mixed iterator input must be boxed: {ir}"
    );
    assert!(
        ir.contains_execution(input_release),
        "mixed iterator input owner must be retired: {ir}"
    );
    assert!(
        ir.find_execution(call).unwrap() < ir.find_execution(input_release).unwrap(),
        "{ir}"
    );
    for result in ["iter_next_unboxed_word_load", "iter_next_unboxed"] {
        assert!(
            ir.contains_execution(&format!(
                "call void @__molt_inline_release(i64 %{result}, i64 %rc_admission)"
            )),
            "discarded mixed iterator result {result} must be retired: {ir}"
        );
    }
}

#[test]
fn lower_call_guarded_uses_runtime_callable_dispatch_even_with_known_target() {
    let ctx = Context::create();
    let mut backend = make_backend(&ctx);
    let _target = backend.module.add_compiled_function(
        "guarded_target",
        ctx.i64_type().fn_type(&[ctx.i64_type().into()], false),
        Some(inkwell::module::Linkage::External),
    );
    backend.function_linkage_abis.insert(
        "guarded_target".to_string(),
        test_native_linkage_abi(vec![TirType::DynBox], Some(TirType::DynBox)),
    );

    let mut func = TirFunction::new(
        "guarded_call_abi".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let callable = func.fresh_value();
    let arg0 = func.fresh_value();
    let result = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry
        .ops
        .extend([const_none_def(callable), const_none_def(arg0)]);
    entry.ops.push(TirOp {
        origin: Some(OpKind::CallGuarded),
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Call,
        operands: vec![callable, arg0],
        results: vec![result],
        attrs: {
            let mut attrs = AttrDict::default();

            attrs.insert("s_value".into(), AttrValue::Str("guarded_target".into()));
            attrs
        },
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![result],
    };

    let llvm_fn = lower_tir_to_llvm(&func, &backend);
    let ir = llvm_fn.print_to_string().to_string();

    assert!(ir.contains_execution("molt_call_func_fast1"), "{ir}");
    assert!(!ir.contains_execution("call i64 @guarded_target"), "{ir}");
}

#[test]
fn a_closed_import_reads_its_ready_word_and_ensures_only_when_it_is_zero() {
    // Bedrock §13 D2: the warm path is an acquire load of the row's word in
    // the program's ready block; the cold arm calls molt_module_ensure.
    let ctx = Context::create();
    let backend = make_backend(&ctx);
    let mut func = TirFunction::new(
        "closed_import".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let id = func.fresh_value();
    let imported = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(const_int_def(id, 3));
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ModuleImportClosed,
        operands: vec![id],
        results: vec![imported],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![imported],
    };

    let llvm_fn = lower_tir_to_llvm(&func, &backend);
    let caller = llvm_fn.print_to_string().to_string();
    assert!(caller.contains("__molt_module_import_closed"), "{caller}");
    assert!(
        !caller.contains_execution("molt_module_import("),
        "{caller}"
    );
    let module = backend.module.print_to_string().to_string();
    assert!(module.contains("load atomic i64"), "{module}");
    assert!(module.contains(" acquire"), "{module}");
    assert!(module.contains(molt_ir::MODULE_READY_SYMBOL), "{module}");
    assert!(module.contains_execution("molt_module_ensure"), "{module}");
}

#[test]
fn lower_direct_container_builders_box_raw_i64_elements() {
    let ctx = Context::create();
    let backend = make_backend(&ctx);
    let mut func = TirFunction::new(
        "container_builder_boxing".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let raw = func.fresh_value();
    let key = func.fresh_value();
    let list = func.fresh_value();
    let tuple = func.fresh_value();
    let set = func.fresh_value();
    let dict = func.fresh_value();
    let ret = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(const_int_def(raw, 2));
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstStr,
        operands: vec![],
        results: vec![key],
        attrs: {
            let mut attrs = AttrDict::default();
            attrs.insert("s_value".into(), AttrValue::Str("k".into()));
            attrs
        },
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::BuildList,
        operands: vec![raw],
        results: vec![list],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::BuildTuple,
        operands: vec![raw],
        results: vec![tuple],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::BuildSet,
        operands: vec![raw],
        results: vec![set],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::BuildDict,
        operands: vec![key, raw],
        results: vec![dict],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.ops.push(const_none_def(ret));
    entry.terminator = Terminator::Return { values: vec![ret] };

    let llvm_fn = lower_tir_to_llvm(&func, &backend);
    let ir = llvm_fn.print_to_string().to_string();
    let boxed_two = "9221401712017801218";
    assert!(
        ir.matches_execution(boxed_two).count() >= 4,
        "each direct container builder must append boxed int bits; IR:\n{ir}"
    );
    assert!(
        !ir.contains_execution("molt_list_builder_append(i64 %list, i64 2)"),
        "{ir}"
    );
    assert!(
        !ir.contains_execution("molt_set_add(i64 %aggregate, i64 2)"),
        "{ir}"
    );
    assert!(
        !ir.contains_execution("molt_dict_set(i64 %aggregate, i64 %str_bits, i64 2)"),
        "{ir}"
    );
}

#[test]
fn lower_preserved_container_builders_use_declared_append_abis() {
    let ctx = Context::create();
    let backend = make_backend(&ctx);
    let mut func = TirFunction::new(
        "preserved_container_builder_append_abi".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let raw = func.fresh_value();
    let key = func.fresh_value();
    let list = func.fresh_value();
    let tuple = func.fresh_value();
    let set = func.fresh_value();
    let dict = func.fresh_value();
    let ret = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(const_int_def(raw, 2));
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstStr,
        operands: vec![],
        results: vec![key],
        attrs: {
            let mut attrs = AttrDict::default();
            attrs.insert("s_value".into(), AttrValue::Str("k".into()));
            attrs
        },
        source_span: None,
    });
    for (kind, operands, result) in [
        (OpKind::ListNew, vec![raw], list),
        (OpKind::TupleNew, vec![raw], tuple),
        (OpKind::SetNew, vec![raw], set),
        (OpKind::DictNew, vec![key, raw], dict),
    ] {
        entry.ops.push(TirOp {
            origin: Some(kind),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands,
            results: vec![result],
            attrs: { AttrDict::default() },
            source_span: None,
        });
    }
    entry.ops.push(const_none_def(ret));
    entry.terminator = Terminator::Return { values: vec![ret] };

    let llvm_fn = lower_tir_to_llvm(&func, &backend);
    backend.module.verify().expect("module should verify");
    let ir = llvm_fn.print_to_string().to_string();
    assert!(
        ir.contains_execution("call i64 @molt_list_from_values("),
        "{ir}"
    );
    assert!(
        ir.contains_execution("call i64 @molt_tuple_from_values("),
        "{ir}"
    );
    assert!(!ir.contains_execution("molt_list_builder"), "{ir}");
    assert!(ir.contains_execution("call i64 @molt_dict_literal"), "{ir}");
    assert!(!ir.contains_execution("call i64 @molt_dict_set"), "{ir}");
    assert!(ir.contains_execution("call i64 @molt_set_add"), "{ir}");
    assert!(
        ir.contains_execution("aggregate_abort")
            && ir.contains_execution("call void @__molt_inline_release"),
        "{ir}"
    );
    assert!(ir.contains_execution("@molt_exception_pending()"), "{ir}");
}

#[test]
fn fixed_sequences_borrow_one_entry_word_range_for_typed_and_preserved_ops() {
    for (opcode, preserved, constructor) in [
        (OpCode::BuildTuple, None, "molt_tuple_from_values"),
        (
            OpCode::Copy,
            Some(OpKind::TupleNew),
            "molt_tuple_from_values",
        ),
        (OpCode::BuildList, None, "molt_list_from_values"),
        (OpCode::Copy, Some(OpKind::ListNew), "molt_list_from_values"),
    ] {
        let ctx = Context::create();
        let backend = make_backend(&ctx);
        let mut func = TirFunction::new(
            "fixed_sequence_word_range".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let raw = func.fresh_value();
        let text = func.fresh_value();
        let result = func.fresh_value();
        let body = func.fresh_block();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(const_int_def(raw, i64::MAX));
        entry.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ConstStr,
            operands: vec![],
            results: vec![text],
            attrs: AttrDict::from_iter([("s_value".into(), AttrValue::Str("borrowed".into()))]),
            source_span: None,
        });
        entry.terminator = Terminator::Branch {
            target: body,
            args: vec![],
        };
        let attrs = AttrDict::default();
        let origin = preserved;
        // Construct outside the entry block: a range allocated where the sequence
        // is built would grow the stack on every loop iteration.
        func.blocks.insert(
            body,
            TirBlock {
                id: body,
                args: vec![],
                ops: vec![TirOp {
                    origin,
                    runtime: None,
                    callee: None,
                    dialect: Dialect::Molt,
                    opcode,
                    operands: vec![raw, text],
                    results: vec![result],
                    attrs,
                    source_span: None,
                }],
                terminator: Terminator::Return {
                    values: vec![result],
                },
            },
        );
        let llvm_fn = lower_tir_to_llvm(&func, &backend);
        backend
            .module
            .verify()
            .expect("fixed sequence construction must verify");
        let ir = llvm_fn.print_to_string().to_string();
        let entry = llvm_fn.get_first_basic_block().unwrap();
        let mut entry_ir = String::new();
        let mut instruction = entry.get_first_instruction();
        while let Some(current) = instruction {
            entry_ir.push_str(&current.print_to_string().to_string());
            instruction = current.get_next_instruction();
        }
        assert!(
            entry_ir.contains_execution("alloca i64, i64 2"),
            "the word range is one static entry-block slot: {ir}"
        );
        assert_eq!(ir.matches_execution("alloca i64, i64 2").count(), 1, "{ir}");
        assert!(
            !ir.contains_execution("molt_list_builder")
                && !ir.contains_execution("molt_tuple_builder"),
            "fixed-arity sequences need no builder custody: {ir}"
        );
        assert_eq!(
            ir.matches_execution(&format!(
                "call i64 @{constructor}(i64 %sequence_values_ptr, i64 2)"
            ))
            .count(),
            1,
            "{ir}"
        );
        assert_eq!(
            ir.matches_execution("call void @__molt_inline_release")
                .count(),
            1,
            "only the fresh raw-I64 box is released, never the borrowed text: {ir}"
        );
        // A full-range int box is a fixed allocation (verified-subset contract,
        // "Allocation failure"): it ends the process on failure, so nothing
        // branches on it and the construction always runs.
        assert!(
            !ir.contains_execution("label %sequence_abort"),
            "a fixed box has no failure block: {ir}"
        );
        let construct = ir.find_execution(&format!("@{constructor}(i64")).unwrap();
        let release = ir
            .find_execution("call void @__molt_inline_release")
            .unwrap();
        assert!(
            construct < release,
            "the sequence retains every word before the temporary box is released: {ir}"
        );
        assert!(
            !ir.contains_execution("%sequence_result = phi"),
            "construction is the only path: {ir}"
        );
        assert_eq!(ir.matches_execution("ret i64").count(), 1, "{ir}");
    }
}

/// A method load and its call: `m` loaded from a None receiver, then a call
/// with `argc` positional arguments.
fn loaded_method_call_function(argc: usize) -> TirFunction {
    let mut func = TirFunction::new(
        "loaded_method_call".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let receiver = func.fresh_value();
    let pair = vec![func.fresh_value(), func.fresh_value()];
    let arguments: Vec<_> = (0..argc).map(|_| func.fresh_value()).collect();
    let result = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(const_none_def(receiver));
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::LoadMethod,
        operands: vec![receiver],
        results: pair.clone(),
        attrs: AttrDict::from_iter([
            ("name".into(), AttrValue::Str("m".into())),
            ("method_site".into(), AttrValue::Int(0)),
        ]),
        source_span: None,
    });
    for &argument in &arguments {
        entry.ops.push(const_none_def(argument));
    }
    let operands: Vec<_> = pair.into_iter().chain(arguments).collect();
    let mut call = TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::CallLoadedMethod,
        operands,
        results: vec![result],
        attrs: AttrDict::default(),
        source_span: None,
    };
    call.set_argument_custody(&vec![molt_ir::ParameterCustody::Transferred; argc + 2]);
    call.set_method_site(Some(0));
    entry.ops.push(call);
    entry.terminator = Terminator::Return {
        values: vec![result],
    };
    func
}

/// A method site's load is the shared load body, whose miss is
/// `molt_method_site_load`; its call is the call body for its arity, whose
/// miss is the fixed-arity runtime call, and above four arguments the runtime
/// call itself with the arguments spilled.
#[test]
fn lower_loaded_method_call_selects_its_arity_entry_and_spills_above_four() {
    for (argc, symbol) in [
        (0, "molt_call_loaded_method0"),
        (1, "molt_call_loaded_method1"),
        (4, "molt_call_loaded_method4"),
        (5, "molt_call_loaded_method_spilled"),
        (7, "molt_call_loaded_method_spilled"),
    ] {
        let ctx = Context::create();
        let backend = make_backend(&ctx);
        let ir = lower_tir_to_llvm(&loaded_method_call_function(argc), &backend)
            .print_to_string()
            .to_string();
        backend
            .module
            .verify()
            .unwrap_or_else(|error| panic!("{argc}: {error}"));
        // The site bodies are module helpers the function calls.
        let module_ir = backend.module.print_to_string().to_string();
        assert!(
            ir.contains_execution("@__molt_method_site_load(")
                && module_ir.contains_execution("@molt_method_site_load("),
            "{argc}: {module_ir}"
        );
        assert!(
            module_ir.contains_execution(&format!("@{symbol}(")),
            "{argc}: {module_ir}"
        );
        assert_eq!(
            ir.contains_execution(&format!("@__molt_method_site_call_{argc}(")),
            argc <= 4,
            "{argc}: {ir}"
        );
        if argc > 4 {
            assert!(
                ir.contains_execution("call_loaded_method_args"),
                "{argc}: {ir}"
            );
        }
    }
}

#[test]
fn method_load_runtime_imports_keep_the_no_willreturn_declaration() {
    let ctx = Context::create();
    let backend = make_backend(&ctx);
    lower_tir_to_llvm(&loaded_method_call_function(1), &backend);
    // The site bodies are module helpers that call the runtime.
    let ir = backend.module.print_to_string().to_string();
    for symbol in ["molt_method_site_load", "molt_call_loaded_method1"] {
        assert!(ir.contains_execution(symbol), "{ir}");
        let runtime_fn = backend
            .module
            .get_compiled_function(symbol)
            .unwrap_or_else(|| panic!("central {symbol} runtime import should exist"));
        assert!(has_fn_attr(runtime_fn, "nounwind"));
        assert!(
            lacks_fn_attr(runtime_fn, "willreturn"),
            "{symbol} runs arbitrary user code"
        );
    }
}

#[test]
fn method_receiver_prefix_guards_the_null_and_ends_only_the_original_credit() {
    let ctx = Context::create();
    let backend = make_backend(&ctx);
    let mut func = TirFunction::new(
        "method_receiver_prefix".into(),
        vec![TirType::DynBox, TirType::DynBox],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let nothing = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    let receiver = entry.args[1].id;
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::CallargsPushMethodReceiver,
        operands: vec![entry.args[0].id, receiver],
        results: vec![],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.ops.push(const_none_def(nothing));
    entry.terminator = Terminator::Return {
        values: vec![nothing],
    };
    let lowered = lower_tir_to_llvm(&func, &backend);
    lowered
        .get_nth_param(2)
        .unwrap()
        .into_int_value()
        .set_name("prefix_receiver");
    backend
        .module
        .verify()
        .expect("nullable receiver CFG and ABI");
    let ir = lowered.print_to_string().to_string();
    assert!(
        ir.contains_execution(&format!(
            "icmp ne i64 %prefix_receiver, {}",
            molt_codegen_abi::loaded_method_null_bits()
        )),
        "{ir}"
    );
    assert!(ir.contains_execution("br i1 %method_receiver_present, label %method_receiver_push, label %method_receiver_done"), "{ir}");
    let push_block = ir
        .split("method_receiver_push:")
        .nth(1)
        .unwrap()
        .split("method_receiver_done:")
        .next()
        .unwrap();
    let push = push_block
        .find_execution("call i64 @molt_callargs_push_pos(")
        .unwrap();
    let releases: Vec<_> = push_block
        .match_indices_execution("call void @__molt_inline_release(")
        .collect();
    assert_eq!(
        releases.len(),
        2,
        "owned push result and original receiver: {ir}"
    );
    assert!(
        releases.iter().all(|(position, _)| *position > push),
        "retaining push precedes both releases: {ir}"
    );
    assert!(
        push_block.contains_execution(
            "call void @__molt_inline_release(i64 %prefix_receiver, i64 %rc_admission)"
        ),
        "{ir}"
    );
    assert!(
        !ir.contains_execution("molt_inc_ref_obj"),
        "the builder retains without an extra caller credit: {ir}"
    );
}

#[test]
fn lower_class_def_boxes_raw_i64_attribute_values() {
    let ctx = Context::create();
    let backend = make_backend(&ctx);
    let mut func = TirFunction::new(
        "class_def_boxed_attrs".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let name = func.fresh_value();
    let base = func.fresh_value();
    let attr_key = func.fresh_value();
    let attr_value = func.fresh_value();
    let class_obj = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstStr,
        operands: vec![],
        results: vec![name],
        attrs: {
            let mut attrs = AttrDict::default();
            attrs.insert("s_value".into(), AttrValue::Str("C".into()));
            attrs
        },
        source_span: None,
    });
    entry.ops.push(const_none_def(base));
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstStr,
        operands: vec![],
        results: vec![attr_key],
        attrs: {
            let mut attrs = AttrDict::default();
            attrs.insert("s_value".into(), AttrValue::Str("y".into()));
            attrs
        },
        source_span: None,
    });
    entry.ops.push(const_int_def(attr_value, 2));
    let mut attrs = AttrDict::default();
    let origin = Some(OpKind::ClassDef);
    attrs.insert("s_value".into(), AttrValue::Str("1,1,0,0,0".into()));
    entry.ops.push(TirOp {
        origin,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Copy,
        operands: vec![name, base, attr_key, attr_value],
        results: vec![class_obj],
        attrs,
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![class_obj],
    };

    let llvm_fn = lower_tir_to_llvm(&func, &backend);
    backend
        .module
        .verify()
        .expect("class definition transaction");
    let ir = llvm_fn.print_to_string().to_string();
    assert!(ir.contains_execution("molt_guarded_class_def"), "{ir}");
    assert!(
        ir.contains_execution("9221401712017801218"),
        "class_def attr values must be boxed before array storage; IR:\n{ir}"
    );
    assert!(
        !ir.contains_execution("store i64 2, "),
        "a raw payload never enters a range: {ir}"
    );
    let define = ir
        .find_execution("call i64 @molt_guarded_class_def(")
        .unwrap();
    let releases: Vec<_> = ir
        .match_indices_execution("call void @__molt_inline_release(")
        .collect();
    assert_eq!(
        releases.len(),
        1,
        "only the minted attribute box is released: {ir}"
    );
    assert!(
        define < releases[0].0,
        "the class retains the attribute value before its temporary box is released: {ir}"
    );
}
