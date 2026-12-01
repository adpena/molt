use super::*;

#[test]
fn module_slots_survive_ssa_sccp_gvn_and_have_bounded_raw_carriers() {
    let mut function = FunctionIR {
        name: "import_owner".into(),
        return_abi: molt_ir::FunctionReturnAbi::Value,
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::ModuleSlot,
                s_value: Some("pkg.sub".into()),
                out: Some("v0".into()),
                ..OpIR::new(molt_ir::OpKind::ModuleSlot)
            },
            OpIR {
                kind: molt_ir::OpKind::Box,
                args: Some(vec!["v0".into()]),
                out: Some("v1".into()),
                ..OpIR::new(molt_ir::OpKind::Box)
            },
            OpIR {
                kind: molt_ir::OpKind::ModuleSlot,
                s_value: Some("pkg.other".into()),
                out: Some("v2".into()),
                ..OpIR::new(molt_ir::OpKind::ModuleSlot)
            },
            OpIR {
                kind: molt_ir::OpKind::Box,
                args: Some(vec!["v2".into()]),
                out: Some("v3".into()),
                ..OpIR::new(molt_ir::OpKind::Box)
            },
            OpIR {
                kind: molt_ir::OpKind::TupleNew,
                args: Some(vec!["v1".into(), "v3".into()]),
                out: Some("v4".into()),
                ..OpIR::new(molt_ir::OpKind::TupleNew)
            },
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["v4".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
        ],
        ..FunctionIR::default()
    };
    for _ in 0..2 {
        let mut tir = lower_to_tir(&function);
        crate::tir::passes::sccp::run(&mut tir);
        crate::tir::passes::gvn::run(&mut tir, &mut crate::tir::analysis::AnalysisManager::new());
        let slots: Vec<_> = tir
            .blocks
            .values()
            .flat_map(|block| &block.ops)
            .filter(|op| op.opcode == OpCode::ModuleSlot)
            .collect();
        assert_eq!(slots.len(), 2, "distinct module names must not merge");
        let ranges = crate::representation_facts::value_range_for(&tir);
        for slot in slots {
            let result = slot.results[0];
            assert_eq!(
                ranges.range_at(tir.entry_block, result),
                crate::tir::numeric_facts::IntRange::new(0, i64::from(u32::MAX))
            );
            assert!(ranges.fits_inline_int47(result));
            assert!(
                crate::representation_facts::raw_i64_safe_values_for(&tir, &ranges)
                    .contains(&result)
            );
            assert_eq!(
                ranges.const_int_of(result),
                None,
                "symbolic binding must not fold to an ID"
            );
        }
        function.ops = lower_to_simple_ir(&tir);
        let slots: Vec<_> = function
            .ops
            .iter()
            .filter(|op| op.kind == molt_ir::OpKind::ModuleSlot)
            .collect();
        assert_eq!(
            slots
                .iter()
                .map(|op| op.s_value.as_deref().unwrap())
                .collect::<HashSet<_>>(),
            HashSet::from_iter(["pkg.sub", "pkg.other"])
        );
        assert!(slots.iter().all(|op| op.value.is_none()));
        assert!(
            function
                .ops
                .iter()
                .any(|op| op.kind == molt_ir::OpKind::Box)
        );
    }
}

#[test]
fn owned_literal_payload_survives_repeated_ssa_sccp_roundtrips() {
    let byte_cases = [
        (molt_ir::OpKind::ConstStr, vec![]),
        (molt_ir::OpKind::ConstStr, vec![0, b'a', 0]),
        (molt_ir::OpKind::ConstStr, vec![0xed, 0xa0, 0x80]),
        (molt_ir::OpKind::ConstStr, vec![0xed, 0xbf, 0xbf, b'f']),
        (molt_ir::OpKind::ConstBytes, vec![]),
        (molt_ir::OpKind::ConstBytes, vec![0, 0xff, 0x80]),
        (
            molt_ir::OpKind::ConstBigint,
            vec![0xff, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
        ),
    ];
    let mut cases: Vec<OpIR> = byte_cases
        .into_iter()
        .map(|(kind, bytes)| OpIR {
            kind,
            bytes: Some(bytes),
            out: Some("v0".into()),
            ..OpIR::new(kind)
        })
        .collect();
    cases.extend(
        [
            (molt_ir::OpKind::ConstStr, ""),
            (molt_ir::OpKind::ConstStr, "a\0é"),
        ]
        .into_iter()
        .map(|(kind, text)| OpIR {
            kind,
            s_value: Some(text.into()),
            out: Some("v0".into()),
            ..OpIR::new(kind)
        }),
    );
    for literal in cases {
        let mut function = FunctionIR {
            name: "owned_literal_roundtrip".into(),
            return_abi: molt_ir::FunctionReturnAbi::Value,
            ops: vec![
                literal.clone(),
                OpIR {
                    kind: molt_ir::OpKind::Ret,
                    args: Some(vec!["v0".into()]),
                    ..OpIR::new(molt_ir::OpKind::Ret)
                },
            ],
            ..FunctionIR::default()
        };
        for _ in 0..2 {
            let mut tir = lower_to_tir(&function);
            crate::tir::passes::sccp::run(&mut tir);
            function.ops = lower_to_simple_ir(&tir);
            let actual = function
                .ops
                .iter()
                .find(|op| op.kind == literal.kind)
                .unwrap();
            assert_eq!(actual.s_value, literal.s_value);
            assert_eq!(actual.bytes, literal.bytes);
        }
    }
}

#[test]
fn boxed_projection_preserves_independent_box_and_unbox_drop_obligations() {
    let mut func = TirFunction::new(
        "full_width_projection".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let raw = func.fresh_value();
    let boxed = func.fresh_value();
    let unboxed = func.fresh_value();
    func.value_types.insert(raw, TirType::I64);
    func.value_types
        .insert(boxed, TirType::Box(Box::new(TirType::I64)));
    func.value_types.insert(unboxed, TirType::I64);
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops = vec![
        TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ConstInt,
            operands: vec![],
            results: vec![raw],
            attrs: AttrDict::from_iter([("value".into(), AttrValue::Int(i64::MAX))]),
            source_span: None,
        },
        TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::BoxVal,
            operands: vec![raw],
            results: vec![boxed],
            attrs: AttrDict::default(),
            source_span: None,
        },
        TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::UnboxVal,
            operands: vec![boxed],
            results: vec![unboxed],
            attrs: AttrDict::default(),
            source_span: None,
        },
    ];
    entry.terminator = Terminator::Return { values: vec![] };
    let ranges = crate::representation_facts::value_range_for(&func);
    let raw_carriers = crate::representation_facts::non_heap_values_for(&func, &ranges);
    assert!(raw_carriers.contains(&raw));
    // An UnboxVal annotation does not mint exact raw-carrier provenance.
    // The independent result remains drop-eligible across boxed projection.
    assert!(!raw_carriers.contains(&boxed));
    assert!(!raw_carriers.contains(&unboxed));
    crate::tir::passes::drop_insertion::run(
        &mut func,
        &mut crate::tir::analysis::AnalysisManager::new(),
    );
    for owner in [boxed, unboxed] {
        assert!(
            func.blocks
                .values()
                .flat_map(|block| &block.ops)
                .any(|op| op.opcode == OpCode::DecRef && op.operands == [owner]),
            "independent owner {owner:?} must have a terminal release"
        );
    }
    let ops = lower_to_simple_ir(&func);
    assert!(
        ops.iter()
            .any(|op| op.kind == molt_ir::OpKind::DropInserted)
    );
    let aliases: Vec<_> = ops
        .iter()
        .filter(|op| matches!(op.kind, molt_ir::OpKind::Box | molt_ir::OpKind::Unbox))
        .collect();
    assert_eq!(aliases.len(), 2);
    for alias in aliases {
        assert!(
            ops.iter().any(|op| op.kind == molt_ir::OpKind::DecRef
                && op
                    .args
                    .as_ref()
                    .is_some_and(|args| args.first() == alias.out.as_ref())),
            "boxed owner must retain its matching release after projection: {ops:?}"
        );
    }
}

#[test]
fn discarded_boxing_effect_survives_simple_ir_roundtrip() {
    let mut func = TirFunction::new(
        "discarded_boxing".into(),
        vec![TirType::I64],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::BoxVal,
        operands: vec![crate::tir::values::ValueId(0)],
        results: vec![],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return { values: vec![] };
    let ops = lower_to_simple_ir(&func);
    let boxed = ops
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::Box)
        .unwrap();
    assert!(boxed.out.is_none());
    assert_eq!(boxed.args.as_ref().unwrap().len(), 1);
    assert!(
        !ops.iter()
            .any(|op| op.kind == molt_ir::OpKind::BindingAlias)
    );
}

#[test]
fn linearize_simple_function_compiles() {
    let func = add_function();
    let ops = lower_to_simple_ir(&func);
    // Must produce at least one op.
    assert!(!ops.is_empty(), "expected non-empty ops for add function");
}

#[test]
fn linearize_emits_return() {
    let func = add_function();
    let ops = lower_to_simple_ir(&func);
    let has_ret = ops.iter().any(|op| op.kind.is_return_terminator());
    assert!(has_ret, "expected a return op, got: {:?}", ops);
}

#[test]
fn callable_provenance_and_execution_context_survive_tir_roundtrip() {
    let func = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "caller".into(),
        params: vec![],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::ModuleGetAttr,
                args: Some(vec!["module".into(), "name".into()]),
                out: Some("callable".into()),
                ..OpIR::new(molt_ir::OpKind::ModuleGetAttr)
            }
            .with_cold(|cold| {
                cold.runtime_symbol = Some("molt_getframe".into());
            }),
            OpIR {
                kind: molt_ir::OpKind::CallInternal,
                s_value: Some("module_chunk".into()),
                passes_execution_context: true,
                ..OpIR::new(molt_ir::OpKind::CallInternal)
            },
            OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
            },
        ],
        ..FunctionIR::default()
    };

    let round_tripped = lower_to_simple_ir(&lower_to_tir(&func));
    let callable = round_tripped
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::ModuleGetAttr)
        .expect("module callable read must round-trip");
    assert_eq!(
        callable.cold().runtime_symbol.as_deref(),
        Some("molt_getframe")
    );
    let call = round_tripped
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::CallInternal)
        .expect("direct local call must round-trip");
    assert!(call.passes_execution_context);
}

/// `builtin_func` keeps its paired `builtin_name` and name operand across
/// repeated TIR roundtrips, so every backend admits the same encoding.
#[test]
fn named_builtin_encoding_survives_repeated_tir_roundtrips() {
    for (symbol, builtin_name, arity) in [
        ("molt_len", "len", 1),
        ("molt_zip", "zip", 1),
        ("molt_iter_sentinel", "molt_iter_sentinel", 2),
    ] {
        let mut function = FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "builtin_encoding".into(),
            params: vec!["name".into()],
            ops: vec![
                OpIR {
                    kind: molt_ir::OpKind::BuiltinFunc,
                    s_value: Some(symbol.into()),
                    value: Some(arity),
                    args: Some(vec!["name".into()]),
                    out: Some("callable".into()),
                    ..OpIR::new(molt_ir::OpKind::BuiltinFunc)
                }
                .with_cold(|cold| {
                    cold.builtin_name = Some(builtin_name.into());
                }),
                OpIR {
                    kind: molt_ir::OpKind::Ret,
                    args: Some(vec!["callable".into()]),
                    ..OpIR::new(molt_ir::OpKind::Ret)
                },
            ],
            ..FunctionIR::default()
        };
        for _ in 0..2 {
            function.ops = lower_to_simple_ir(&lower_to_tir(&function));
            let builtin = function
                .ops
                .iter()
                .find(|op| op.kind == molt_ir::OpKind::BuiltinFunc)
                .unwrap();
            assert_eq!(builtin.s_value.as_deref(), Some(symbol));
            assert_eq!(builtin.cold().builtin_name.as_deref(), Some(builtin_name));
            assert_eq!(builtin.value, Some(arity));
            assert_eq!(builtin.args.as_ref().map(Vec::len), Some(1));
            crate::validate_simple_ir(&crate::ir::SimpleIR {
                functions: vec![function.clone()],
                profile: None,
            })
            .expect("shared builtin encoding must remain valid after every TIR roundtrip");
        }
    }
}

/// A source call's typed operand custody survives the lift and the lowering
/// position by position: a `call_guarded` adopts its callable and arguments
/// except a borrowed one, a loaded method call adopts its loaded pair and its
/// argument, and an unmarked call borrows every operand.
#[test]
fn positional_runtime_candidate_keeps_dynamic_callee_and_custody() {
    use molt_ir::ParameterCustody::Transferred;
    use molt_ir::runtime_fn_generated::RuntimeFn;
    let fixture = |candidate| FunctionIR {
        name: "call_after_capture".into(),
        params: vec!["callable".into(), "arg".into()],
        return_abi: molt_ir::FunctionReturnAbi::Value,
        ops: vec![
            OpIR {
                args: Some(vec!["callable".into(), "arg".into()]),
                out: Some("answer".into()),
                ..OpIR::new(molt_ir::OpKind::CallFunc)
            }
            .with_cold(|cold| {
                cold.runtime_candidate = Some(candidate);
                cold.argument_custody = Some(vec![Transferred; 2]);
            }),
            OpIR {
                args: Some(vec!["answer".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
        ],
        ..FunctionIR::default()
    };
    for (candidate, admitted) in [
        (RuntimeFn::Buffer2dRows, true),
        (RuntimeFn::Buffer2dGet, false),
        (RuntimeFn::FunctionDirectCallEligible, false),
    ] {
        let mut func = fixture(candidate);
        for _ in 0..2 {
            let tir = lower_to_tir(&func);
            let call = tir.blocks[&tir.entry_block]
                .ops
                .iter()
                .find(|op| op.origin == Some(molt_ir::OpKind::CallFunc))
                .unwrap();
            assert_eq!(call.runtime, None);
            assert_eq!(call.callee, None);
            assert_eq!(call.operands.len(), 2);
            assert_eq!(call.argument_custody(), Some(vec![Transferred; 2]));
            assert_eq!(
                molt_ir::tir::call_targets::runtime_candidate(call),
                admitted.then_some(candidate)
            );
            func.ops = lower_to_simple_ir(&tir);
        }
    }
}

#[test]
fn source_call_argument_custody_survives_tir_roundtrip() {
    use molt_ir::ParameterCustody::{Borrowed, Transferred};
    let guarded = |out: &str, custody: Option<Vec<molt_ir::ParameterCustody>>| {
        OpIR {
            kind: molt_ir::OpKind::CallGuarded,
            args: Some(vec![
                "callable".into(),
                "receiver".into(),
                "argument".into(),
            ]),
            s_value: Some("target".into()),
            out: Some(out.into()),
            ..OpIR::new(molt_ir::OpKind::CallGuarded)
        }
        .with_cold(|cold| {
            cold.argument_custody = custody;
        })
    };
    let load = |callable: &str, self_or_null: &str| OpIR {
        kind: molt_ir::OpKind::LoadMethod,
        args: Some(vec!["receiver".into()]),
        s_value: Some("method".into()),
        var: Some(callable.into()),
        out: Some(self_or_null.into()),
        ..OpIR::new(molt_ir::OpKind::LoadMethod)
    };
    let loaded_call = |callable: &str, self_or_null: &str, out: &str, custody: Option<Vec<_>>| {
        OpIR {
            kind: molt_ir::OpKind::CallLoadedMethod,
            args: Some(vec![
                callable.into(),
                self_or_null.into(),
                "argument".into(),
            ]),
            out: Some(out.into()),
            ..OpIR::new(molt_ir::OpKind::CallLoadedMethod)
        }
        .with_cold(|cold| {
            cold.argument_custody = custody;
        })
    };
    let func = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "caller".into(),
        params: vec!["callable".into(), "receiver".into(), "argument".into()],
        ops: vec![
            guarded(
                "guarded_mixed",
                Some(vec![Transferred, Borrowed, Transferred]),
            ),
            guarded("guarded_borrowing", None),
            load("adopted_callable", "adopted_self"),
            loaded_call(
                "adopted_callable",
                "adopted_self",
                "adopting",
                Some(vec![Transferred, Transferred, Transferred]),
            ),
            load("borrowed_callable", "borrowed_self"),
            loaded_call("borrowed_callable", "borrowed_self", "borrowing", None),
            OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
            },
        ],
        ..FunctionIR::default()
    };
    let expected = [
        Some(vec![Transferred, Borrowed, Transferred]),
        None,
        Some(vec![Transferred, Transferred, Transferred]),
        None,
    ];

    let tir = lower_to_tir(&func);
    let lifted = tir.blocks[&tir.entry_block]
        .ops
        .iter()
        .filter(|op| {
            op.opcode == OpCode::CallLoadedMethod || op.origin == Some(molt_ir::OpKind::CallGuarded)
        })
        .map(TirOp::argument_custody)
        .collect::<Vec<_>>();
    assert_eq!(lifted, expected);

    let lowered = lower_to_simple_ir(&tir)
        .into_iter()
        .filter(|op| {
            matches!(
                op.kind,
                molt_ir::OpKind::CallGuarded | molt_ir::OpKind::CallLoadedMethod
            )
        })
        .map(|op| op.cold().argument_custody.clone())
        .collect::<Vec<_>>();
    assert_eq!(lowered, expected);
}

#[test]
fn every_runtime_requirement_carrier_survives_tir_roundtrip() {
    let carrier_kinds = crate::tir::op_kinds_generated::SIMPLEIR_RUNTIME_REQUIREMENT_CARRIER_KINDS;
    let params = vec![
        "callee".into(),
        "object".into(),
        "name".into(),
        "default".into(),
        "module".into(),
    ];
    let mut ops = Vec::new();
    let all_requirements = crate::tir::op_kinds_generated::SimpleIrRuntimeRequirements::ALL.bits();
    for (index, kind) in carrier_kinds.iter().enumerate() {
        let args = match *kind {
            molt_ir::OpKind::BuiltinFunc => vec!["name".into()],
            molt_ir::OpKind::CallFunc | molt_ir::OpKind::CallClassCandidate => {
                vec!["callee".into(), "object".into()]
            }
            molt_ir::OpKind::GetAttrGenericObj => vec!["object".into()],
            molt_ir::OpKind::GetAttrNameDefault => {
                vec!["object".into(), "name".into(), "default".into()]
            }
            _ => vec!["module".into(), "name".into()],
        };
        ops.push(
            OpIR {
                kind: (*kind),
                args: Some(args),
                out: Some(format!("result_{index}")),
                s_value: match *kind {
                    molt_ir::OpKind::GetAttrGenericObj => Some("_getframe".into()),
                    molt_ir::OpKind::CallClassCandidate => Some("py.m.C.__init__".into()),
                    _ => None,
                },
                value: (*kind == molt_ir::OpKind::BuiltinFunc).then_some(1),
                runtime_requirement_bits: all_requirements,
                ..OpIR::new(*kind)
            }
            .with_cold(|cold| {
                cold.class_definition =
                    (*kind == molt_ir::OpKind::CallClassCandidate).then(|| "class:m:C".into());
            }),
        );
    }
    ops.push(OpIR {
        kind: molt_ir::OpKind::RetVoid,
        ..OpIR::new(molt_ir::OpKind::RetVoid)
    });
    let func = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "runtime_requirement_carriers".into(),
        params,
        ops,
        ..FunctionIR::default()
    };

    let round_tripped = lower_to_simple_ir(&lower_to_tir(&func));
    for &kind in carrier_kinds {
        let op = round_tripped
            .iter()
            .find(|op| op.kind == kind)
            .unwrap_or_else(|| panic!("carrier {kind} must survive the TIR round-trip"));
        assert_eq!(op.runtime_requirement_bits, all_requirements, "{kind}");
    }
}

#[test]
fn every_runtime_symbol_carrier_survives_tir_roundtrip() {
    let carrier_kinds = crate::tir::op_kinds_generated::SIMPLEIR_RUNTIME_SYMBOL_CARRIER_KINDS;
    let mut ops = carrier_kinds
        .iter()
        .enumerate()
        .map(|(index, kind)| {
            OpIR {
                kind: (*kind),
                args: Some(vec!["module".into(), "name".into()]),
                out: Some(format!("result_{index}")),
                ..OpIR::new(*kind)
            }
            .with_cold(|cold| {
                cold.runtime_symbol = Some("molt_getframe".into());
            })
        })
        .collect::<Vec<_>>();
    ops.push(OpIR {
        kind: molt_ir::OpKind::RetVoid,
        ..OpIR::new(molt_ir::OpKind::RetVoid)
    });
    let func = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "runtime_symbol_carriers".into(),
        params: vec!["module".into(), "name".into()],
        ops,
        ..FunctionIR::default()
    };

    let round_tripped = lower_to_simple_ir(&lower_to_tir(&func));
    for &kind in carrier_kinds {
        let op = round_tripped
            .iter()
            .find(|op| op.kind == kind)
            .unwrap_or_else(|| panic!("symbol carrier {kind} must survive TIR"));
        assert_eq!(
            op.cold().runtime_symbol.as_deref(),
            Some("molt_getframe"),
            "{kind}"
        );
    }
}

#[test]
fn lower_to_simple_emits_separate_drop_fact_markers() {
    let mut func = TirFunction::new(
        "drop_fact_markers".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    func.attrs.insert(
        crate::tir::passes::drop_insertion::DROP_INSERTED_ATTR.to_string(),
        AttrValue::Bool(true),
    );
    func.attrs.insert(
        crate::tir::passes::drop_insertion::EXCEPTION_REGION_DROPS_INSERTED_ATTR.to_string(),
        AttrValue::Bool(true),
    );
    func.blocks.get_mut(&func.entry_block).unwrap().terminator =
        Terminator::Return { values: vec![] };

    let ops = lower_to_simple_ir(&func);

    assert_eq!(
        ops.iter().take(2).map(|op| op.kind).collect::<Vec<_>>(),
        vec![
            molt_ir::OpKind::DropInserted,
            molt_ir::OpKind::ExceptionRegionDropsInserted,
        ],
        "full drop ownership and exception-only drop facts must remain distinct on SimpleIR transport"
    );
}

#[test]
fn state_yield_resume_continuation_is_linearized_immediately_after_suspend() {
    let mut func = TirFunction::new(
        "state_yield_resume_continuation_is_linearized_immediately_after_suspend".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let yield_block = func.fresh_block();
    let unrelated_unreachable = func.fresh_block();
    let resume_block = func.fresh_block();
    let yielded_pair = func.fresh_value();
    let done_value = func.fresh_value();
    // Saved states and control labels have independent identities.
    func.label_id_map.insert(resume_block.0, 91);

    func.blocks.get_mut(&entry).unwrap().terminator = Terminator::StateDispatch {
        cases: vec![(5, resume_block, vec![])],
        default: yield_block,
        default_args: vec![],
    };

    let mut yield_attrs = AttrDict::default();
    yield_attrs.insert("value".into(), AttrValue::Int(5));
    func.blocks.insert(
        yield_block,
        TirBlock {
            id: yield_block,
            args: vec![],
            ops: vec![
                TirOp {
                    origin: None,
                    runtime: None,
                    callee: None,
                    dialect: Dialect::Molt,
                    opcode: OpCode::ConstNone,
                    operands: vec![],
                    results: vec![yielded_pair],
                    attrs: AttrDict::default(),
                    source_span: None,
                },
                TirOp {
                    origin: None,
                    runtime: None,
                    callee: None,
                    dialect: Dialect::Molt,
                    opcode: OpCode::StateYield,
                    operands: vec![yielded_pair],
                    results: vec![],
                    attrs: yield_attrs,
                    source_span: None,
                },
            ],
            terminator: Terminator::Unreachable,
        },
    );
    func.blocks.insert(
        unrelated_unreachable,
        TirBlock {
            id: unrelated_unreachable,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        resume_block,
        TirBlock {
            id: resume_block,
            args: vec![],
            ops: vec![TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::ConstNone,
                operands: vec![],
                results: vec![done_value],
                attrs: AttrDict::default(),
                source_span: None,
            }],
            terminator: Terminator::Return {
                values: vec![done_value],
            },
        },
    );

    let ops = lower_to_simple_ir(&func);
    let state_yield_idx = ops
        .iter()
        .position(|op| op.kind == molt_ir::OpKind::StateYield)
        .expect("state_yield op");
    let next = ops
        .get(state_yield_idx + 1)
        .expect("resume continuation after state_yield");
    assert_eq!(next.kind, molt_ir::OpKind::StateLabel, "{ops:?}");
    assert_eq!(ops[state_yield_idx].value, Some(5), "{ops:?}");
    let state_targets = ops
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::StateSwitch)
        .and_then(|op| op.cold().state_targets.as_ref())
        .expect("state dispatch must transport its saved-state/control-label map");
    assert_eq!(state_targets.as_slice(), &[(5, 91)], "{ops:?}");
    assert_eq!(next.value, Some(state_targets[0].1), "{ops:?}");
    molt_ir::ir_schema::validate_state_dispatch(&ops)
        .expect("production state/label transport covers its suspension");
    let mut omitted = ops.clone();
    omitted
        .iter_mut()
        .find(|op| op.kind == molt_ir::OpKind::StateSwitch)
        .unwrap()
        .cold_mut()
        .state_targets = Some(vec![]);
    let error = molt_ir::ir_schema::validate_state_dispatch(&omitted).unwrap_err();
    assert!(
        error.contains("state_yield saves state 5 absent"),
        "{error}"
    );
    assert!(
        std::panic::catch_unwind(|| crate::tir::cfg::CFG::build(&omitted)).is_err(),
        "CFG lifting cannot erase a real resume continuation through an incomplete explicit map"
    );
    assert!(
        ops[state_yield_idx + 1..]
            .iter()
            .take_while(
                |op| !(op.kind == molt_ir::OpKind::Ret || op.kind == molt_ir::OpKind::RetVoid)
            )
            .all(|op| op.kind != molt_ir::OpKind::Unreachable),
        "pure state_yield suspend must not emit an unreachable before its resume continuation: {ops:?}"
    );
}

#[test]
fn result_carrying_store_var_lowers_to_defined_alias_value() {
    let mut func = TirFunction::new(
        "store_var_result_alias".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Value,
    );
    let source = func.fresh_value();
    let stored = func.fresh_value();
    let entry = func.entry_block;
    {
        let block = func.blocks.get_mut(&entry).unwrap();
        block.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ConstNone,
            operands: vec![],
            results: vec![source],
            attrs: AttrDict::default(),
            source_span: None,
        });
        let mut attrs = AttrDict::default();

        attrs.insert("_var".into(), AttrValue::Str("slot".into()));
        block.ops.push(TirOp {
            origin: Some(molt_ir::OpKind::StoreVar),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands: vec![source],
            results: vec![stored],
            attrs,
            source_span: None,
        });
        block.terminator = Terminator::Return {
            values: vec![stored],
        };
    }

    let ops = lower_to_simple_ir(&func);

    let source_name = value_var(source);
    let stored_name = value_var(stored);
    let store = ops
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::StoreVar && op.var.as_deref() == Some("slot"))
        .expect("result-carrying store_var must preserve the local lifetime boundary");
    assert_eq!(
        store.args.as_deref(),
        Some(std::slice::from_ref(&source_name)),
        "store_var boundary must store the original source bits"
    );
    let alias = ops
        .iter()
        .find(|op| {
            op.kind == molt_ir::OpKind::CopyVar && op.out.as_deref() == Some(stored_name.as_str())
        })
        .expect("result-carrying store_var must define its SSA alias result");
    assert_eq!(
        alias.var.as_deref(),
        Some(source_name.as_str()),
        "store_var alias result must preserve the canonical copy_var source"
    );
    assert_eq!(
        alias.args, None,
        "store_var alias copy_var must not duplicate its source through args"
    );

    let relifted = lower_to_tir(&FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "store_var_result_alias".into(),
        ops,
        params: vec![],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
    });
    assert!(
        relifted.blocks.values().any(|block| {
            block.ops.iter().any(|op| {
                op.opcode == OpCode::Copy
                    && matches!(
                        op.origin,
                        Some(kind) if kind == molt_ir::OpKind::StoreVar
                    )
                    && matches!(op.attrs.get("_var"), Some(AttrValue::Str(var)) if var == "slot")
            })
        }),
        "store_var lifetime marker must survive a SimpleIR relift"
    );
    let relifted_alias = relifted
        .blocks
        .values()
        .flat_map(|block| block.ops.iter())
        .find(|op| {
            op.opcode == OpCode::Copy
                && op
                    .attrs
                    .get("_simple_out")
                    .is_some_and(|out| matches!(out, AttrValue::Str(out) if out == &stored_name))
        })
        .expect("store_var alias copy_var must survive a SimpleIR relift");
    assert_eq!(
        relifted_alias.operands.len(),
        1,
        "store_var alias relift must have exactly one source operand"
    );
}

#[test]
fn copy_var_reemission_uses_ssa_source_not_preserved_local_metadata() {
    let mut func = TirFunction::new(
        "copy_var_source_local_name".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Value,
    );
    let source = func.fresh_value();
    let copied = func.fresh_value();
    let entry = func.entry_block;
    {
        let block = func.blocks.get_mut(&entry).unwrap();
        block.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ConstNone,
            operands: vec![],
            results: vec![source],
            attrs: AttrDict::default(),
            source_span: None,
        });
        let mut attrs = AttrDict::default();
        attrs.insert("_var".into(), AttrValue::Str("x".into()));
        block.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands: vec![source],
            results: vec![copied],
            attrs,
            source_span: None,
        });
        block.terminator = Terminator::Return {
            values: vec![copied],
        };
    }

    let ops = lower_to_simple_ir(&func);
    let copied_name = value_var(copied);
    let copy = ops
        .iter()
        .find(|op| {
            op.kind == molt_ir::OpKind::CopyVar && op.out.as_deref() == Some(copied_name.as_str())
        })
        .expect("copy_var must be re-emitted for the copied value");

    assert_eq!(copy.var, Some(value_var(source)));
    assert_eq!(
        copy.args, None,
        "the resolved SSA source must use the canonical single-operand copy encoding"
    );
}

#[test]
fn copy_source_substitution_never_revives_transport_metadata() {
    for kind in [
        None,
        Some(molt_ir::OpKind::Copy),
        Some(molt_ir::OpKind::CopyVar),
        Some(molt_ir::OpKind::LoadVar),
    ] {
        for metadata in [
            None,
            Some("stale_local".to_string()),
            Some(value_var(ValueId(1))),
        ] {
            let mut attrs = AttrDict::default();
            if let Some(metadata) = metadata {
                attrs.insert("_var".into(), AttrValue::Str(metadata));
            }
            let mut op = TirOp {
                origin: kind,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::Copy,
                operands: vec![ValueId(1)],
                results: vec![ValueId(2)],
                attrs,
                source_span: None,
            };
            for source in [ValueId(1), ValueId(3)] {
                op.operands[0] = source;
                let lowered = super::super::op_lowering::lower_op_many(&op);
                assert_eq!(lowered.len(), 1, "{op:?}");
                assert_eq!(lowered[0].kind, molt_ir::OpKind::CopyVar);
                assert_eq!(lowered[0].var, Some(value_var(source)), "{op:?}");
                assert_eq!(lowered[0].out, Some(value_var(ValueId(2))));
                assert_eq!(lowered[0].args, None);
            }
        }
    }
}

#[test]
fn named_store_substitution_changes_source_but_not_destination() {
    for results in [vec![], vec![ValueId(2)]] {
        let mut op = TirOp {
            origin: Some(molt_ir::OpKind::StoreVar),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands: vec![ValueId(1)],
            results,
            attrs: AttrDict::from_iter([("_var".into(), AttrValue::Str("destination".into()))]),
            source_span: None,
        };
        for source in [ValueId(1), ValueId(3)] {
            op.operands[0] = source;
            let lowered = super::super::op_lowering::lower_op_many(&op);
            assert_eq!(lowered.len(), 1 + op.results.len());
            assert_eq!(lowered[0].kind, molt_ir::OpKind::StoreVar);
            assert_eq!(lowered[0].args, Some(vec![value_var(source)]));
            assert_eq!(lowered[0].var.as_deref(), Some("destination"));
            assert_eq!(lowered[0].out, None);
            if let Some(result) = op.results.first() {
                assert_eq!(lowered[1].kind, molt_ir::OpKind::CopyVar);
                assert_eq!(lowered[1].var, Some(value_var(source)));
                assert_eq!(lowered[1].out, Some(value_var(*result)));
                assert_eq!(lowered[1].args, None);
            }
        }
    }
}

#[test]
#[should_panic(expected = "named-local mutation requires an explicit _var destination")]
fn named_store_cannot_invent_a_destination_from_its_result() {
    super::super::op_lowering::lower_op_many(&TirOp {
        origin: Some(molt_ir::OpKind::StoreVar),
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Copy,
        operands: vec![ValueId(1)],
        results: vec![ValueId(2)],
        attrs: AttrDict::from_iter([]),
        source_span: None,
    });
}

#[test]
#[should_panic(expected = "named-local mutation requires an explicit _var destination")]
fn named_delete_cannot_invent_a_destination_from_its_result() {
    super::super::op_lowering::lower_op_many(&TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::DeleteVar,
        operands: vec![],
        results: vec![ValueId(2)],
        attrs: AttrDict::default(),
        source_span: None,
    });
}

#[test]
fn lower_shift_ops_use_runtime_simple_ir_names() {
    let mut func = TirFunction::new(
        "shift_names".into(),
        vec![TirType::I64, TirType::I64],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let shl = ValueId(func.next_value);
    func.next_value += 1;
    let shr = ValueId(func.next_value);
    func.next_value += 1;
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Shl,
        operands: vec![ValueId(0), ValueId(1)],
        results: vec![shl],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Shr,
        operands: vec![shl, ValueId(1)],
        results: vec![shr],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return { values: vec![shr] };

    let ops = lower_to_simple_ir(&func);
    assert!(ops.iter().any(|op| op.kind == molt_ir::OpKind::Lshift));
    assert!(ops.iter().any(|op| op.kind == molt_ir::OpKind::Rshift));
    assert!(!ops.iter().any(|op| op.kind == molt_ir::OpKind::Shl));
    assert!(!ops.iter().any(|op| op.kind == molt_ir::OpKind::Shr));
}

#[test]
fn lower_import_with_operand_roundtrips_as_module_import() {
    let mut func = TirFunction::new(
        "import_roundtrip".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let name = ValueId(func.next_value);
    func.next_value += 1;
    let imported = ValueId(func.next_value);
    func.next_value += 1;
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
            attrs.insert("s_value".into(), AttrValue::Str("builtins".into()));
            attrs
        },
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ModuleImportClosed,
        operands: vec![name],
        results: vec![imported],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![imported],
    };

    let ops = lower_to_simple_ir(&func);
    let import_op = ops
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::ModuleImportClosed)
        .expect("expected module_import_closed op");
    assert_eq!(import_op.args.as_ref().map(Vec::len), Some(1));
}

fn assert_module_mutation_roundtrips(opcode: OpCode, simple_kind: molt_ir::OpKind, arity: usize) {
    let mut func = TirFunction::new(
        format!("{simple_kind}_roundtrip"),
        std::iter::repeat_n(TirType::DynBox, arity).collect(),
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode,
        operands: (0..arity as u32).map(ValueId).collect(),
        results: vec![],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return { values: vec![] };

    let ops = lower_to_simple_ir(&func);
    let module_op = ops
        .iter()
        .find(|op| op.kind == simple_kind)
        .unwrap_or_else(|| panic!("expected {simple_kind} op, got {ops:?}"));

    assert_eq!(module_op.args.as_ref().map(Vec::len), Some(arity));
    assert_eq!(
        module_op.out.as_deref(),
        Some("none"),
        "{simple_kind} must preserve no-result mutation shape"
    );
}

#[test]
fn lower_module_cache_set_roundtrips() {
    assert_module_mutation_roundtrips(OpCode::ModuleCacheSet, molt_ir::OpKind::ModuleCacheSet, 2);
}

#[test]
fn lower_module_cache_del_roundtrips() {
    assert_module_mutation_roundtrips(OpCode::ModuleCacheDel, molt_ir::OpKind::ModuleCacheDel, 1);
}

#[test]
fn lower_module_set_attr_roundtrips() {
    assert_module_mutation_roundtrips(OpCode::ModuleSetAttr, molt_ir::OpKind::ModuleSetAttr, 3);
}

#[test]
fn lower_module_del_global_roundtrips() {
    assert_module_mutation_roundtrips(OpCode::ModuleDelGlobal, molt_ir::OpKind::ModuleDelGlobal, 2);
}

#[test]
fn lower_module_del_global_if_present_roundtrips() {
    assert_module_mutation_roundtrips(
        OpCode::ModuleDelGlobalIfPresent,
        molt_ir::OpKind::ModuleDelGlobalIfPresent,
        2,
    );
}

#[test]
fn value_return_abi_survives_empty_and_unreachable_returns_without_payload_synthesis() {
    for terminator in [
        Terminator::Return { values: vec![] },
        Terminator::Unreachable,
    ] {
        // Python None is a value type, not the native void calling convention.
        let mut func = TirFunction::new(
            "value_return".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Value,
        );
        func.blocks.get_mut(&func.entry_block).unwrap().terminator = terminator;
        let ops = lower_to_simple_ir(&func);
        assert!(
            !ops.iter()
                .any(|op| op.kind == molt_ir::OpKind::ConstNone || op.kind == molt_ir::OpKind::Ret)
        );
        let source = FunctionIR {
            name: func.name.clone(),
            return_abi: func.return_abi,
            ops,
            ..FunctionIR::default()
        };
        assert!(source.function_signature().unwrap().returns_value);
        assert!(
            source
                .extern_declaration()
                .unwrap()
                .extern_signature()
                .unwrap()
                .returns_value
        );
        let restored = lower_to_tir(&source);
        assert_eq!(restored.return_abi, molt_ir::FunctionReturnAbi::Value);
    }
}

#[test]
fn ret_op_has_args_set() {
    let func = add_function();
    let ops = lower_to_simple_ir(&func);
    let ret_op = ops
        .iter()
        .find(|o| o.kind == molt_ir::OpKind::Ret)
        .expect("expected a ret op");
    assert!(
        ret_op.args.as_ref().is_some_and(|args| !args.is_empty()),
        "ret op must have canonical value args; got: {:?}",
        ret_op
    );
}

/// Integration test: full TIR round-trip preserves canonical return args.
/// This simulates the frontend's `def add(a,b): return a+b` IR.
#[test]
fn tir_round_trip_preserves_ret_args() {
    use crate::ir::{FunctionIR, OpIR};
    use crate::tir::lower_from_simple::lower_to_tir;
    use crate::tir::type_refine;

    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "add".into(),
        params: vec!["a".into(), "b".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::Add,
                args: Some(vec!["a".into(), "b".into()]),
                out: Some("v0".into()),
                ..OpIR::new(molt_ir::OpKind::Add)
            },
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["v0".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
        ],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
    };

    let mut tir_func = lower_to_tir(&func_ir);
    type_refine::refine_types(&mut tir_func);
    let round_tripped = lower_to_simple_ir(&tir_func);

    let ret_op = round_tripped
        .iter()
        .find(|o| o.kind == molt_ir::OpKind::Ret)
        .expect("TIR round-trip must preserve the ret op");
    assert!(
        ret_op.args.as_ref().is_some_and(|args| args == &["v0"]),
        "TIR round-trip must preserve canonical ret args; got: {:?}",
        ret_op,
    );
}

/// The module phase re-lifts every function from post-pipeline SimpleIR
/// on each build, and the TIR content cache re-lifts on cache hits. An op
/// that doesn't round-trip falls to the `OpCode::Copy` fallback and
/// silently vanishes (the iterator-consumer bug class — see the
/// `exception_pending` precedent in ssa.rs). This pins the full
/// lift → type-refine → re-emit cycle for the 2-result `CheckedAdd`.
#[test]
fn checked_add_two_result_round_trip_survives_relift() {
    use crate::ir::{FunctionIR, OpIR};
    use crate::tir::lower_from_simple::lower_to_tir;
    use crate::tir::type_refine;

    // SimpleIR transport shape (the IterNextUnboxed convention):
    // var = wrapping sum (results[0]), out = overflow flag (results[1]).
    // Both results stay live: the flag feeds a br_if, the sum a ret.
    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "checked_add_roundtrip".into(),
        params: vec!["a".into(), "b".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::CheckedAdd,
                args: Some(vec!["a".into(), "b".into()]),
                var: Some("sum0".into()),
                out: Some("of0".into()),
                ..OpIR::new(molt_ir::OpKind::CheckedAdd)
            },
            OpIR {
                kind: molt_ir::OpKind::BrIf,
                args: Some(vec!["of0".into()]),
                value: Some(7),
                ..OpIR::new(molt_ir::OpKind::BrIf)
            },
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["sum0".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
            OpIR {
                kind: molt_ir::OpKind::Label,
                value: Some(7),
                ..OpIR::new(molt_ir::OpKind::Label)
            },
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["a".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
        ],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
    };

    // Lift (the module-phase path): the opcode must survive — NOT fall
    // to the Copy fallback (which would delete the overflow check).
    let mut tir_func = lower_to_tir(&func_ir);
    let ca_op = tir_func
        .blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .find(|op| op.opcode == OpCode::CheckedAdd)
        .expect("checked_add must lift to OpCode::CheckedAdd, not Copy")
        .clone();
    assert_eq!(ca_op.operands.len(), 2, "both operands must survive");
    assert_eq!(ca_op.results.len(), 2, "both results must survive");

    // The untyped parameters can dispatch Python arithmetic; only the flag
    // has an intrinsic type after every re-lift.
    type_refine::refine_types(&mut tir_func);
    assert_eq!(
        tir_func.value_types.get(&ca_op.results[0]),
        Some(&TirType::DynBox),
        "untyped operands can produce any Python sum"
    );
    assert_eq!(
        tir_func.value_types.get(&ca_op.results[1]),
        Some(&TirType::Bool),
        "overflow flag must refine to Bool"
    );

    // Re-emit: same kind, same var/out convention, distinct outputs.
    let round_tripped = lower_to_simple_ir(&tir_func);
    let ca = round_tripped
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::CheckedAdd)
        .expect("re-emit must preserve checked_add");
    assert_eq!(ca.args.as_ref().map(Vec::len), Some(2));
    let sum_var = ca.var.as_deref().expect("sum must round-trip in var");
    let flag_var = ca.out.as_deref().expect("flag must round-trip in out");
    assert_ne!(sum_var, flag_var, "the two outputs must stay distinct");
}

#[test]
fn checked_mul_two_result_round_trip_survives_relift() {
    use crate::ir::{FunctionIR, OpIR};
    use crate::tir::lower_from_simple::lower_to_tir;
    use crate::tir::type_refine;

    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "checked_mul_roundtrip".into(),
        params: vec!["a".into(), "b".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::CheckedMul,
                args: Some(vec!["a".into(), "b".into()]),
                var: Some("product0".into()),
                out: Some("of0".into()),
                ..OpIR::new(molt_ir::OpKind::CheckedMul)
            },
            OpIR {
                kind: molt_ir::OpKind::BrIf,
                args: Some(vec!["of0".into()]),
                value: Some(7),
                ..OpIR::new(molt_ir::OpKind::BrIf)
            },
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["product0".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
            OpIR {
                kind: molt_ir::OpKind::Label,
                value: Some(7),
                ..OpIR::new(molt_ir::OpKind::Label)
            },
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["a".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
        ],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
    };

    let mut tir_func = lower_to_tir(&func_ir);
    let cm_op = tir_func
        .blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .find(|op| op.opcode == OpCode::CheckedMul)
        .expect("checked_mul must lift to OpCode::CheckedMul, not Copy")
        .clone();
    assert_eq!(cm_op.operands.len(), 2, "both operands must survive");
    assert_eq!(cm_op.results.len(), 2, "both results must survive");

    type_refine::refine_types(&mut tir_func);
    assert_eq!(
        tir_func.value_types.get(&cm_op.results[0]),
        Some(&TirType::DynBox),
        "untyped operands can produce any Python product"
    );
    assert_eq!(
        tir_func.value_types.get(&cm_op.results[1]),
        Some(&TirType::Bool),
        "overflow flag must refine to Bool"
    );

    let round_tripped = lower_to_simple_ir(&tir_func);
    let cm = round_tripped
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::CheckedMul)
        .expect("re-emit must preserve checked_mul");
    assert_eq!(cm.args.as_ref().map(Vec::len), Some(2));
    let product_var = cm.var.as_deref().expect("product must round-trip in var");
    let flag_var = cm.out.as_deref().expect("flag must round-trip in out");
    assert_ne!(product_var, flag_var, "the two outputs must stay distinct");
}

#[test]
fn linearize_emits_add_op() {
    let func = add_function();
    let ops = lower_to_simple_ir(&func);
    let has_add = ops.iter().any(|o| o.kind == molt_ir::OpKind::Add);
    assert!(has_add, "expected an 'add' op, got: {:?}", ops);
}

#[test]
fn linearize_multi_block_emits_labels() {
    // Build: func @branch(bool) -> i64 with two successor blocks.
    let mut func = TirFunction::new(
        "branch".into(),
        vec![TirType::Bool],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let bb1 = func.fresh_block();
    let bb2 = func.fresh_block();
    let v1 = func.fresh_value();
    let v2 = func.fresh_value();

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.terminator = Terminator::CondBranch {
        cond: ValueId(0),
        then_block: bb1,
        then_args: vec![],
        else_block: bb2,
        else_args: vec![],
    };

    let mut attrs1 = AttrDict::default();
    attrs1.insert("value".into(), AttrValue::Int(1));
    func.blocks.insert(
        bb1,
        TirBlock {
            id: bb1,
            args: vec![],
            ops: vec![TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::ConstInt,
                operands: vec![],
                results: vec![v1],
                attrs: attrs1,
                source_span: None,
            }],
            terminator: Terminator::Return { values: vec![v1] },
        },
    );

    let mut attrs2 = AttrDict::default();
    attrs2.insert("value".into(), AttrValue::Int(0));
    func.blocks.insert(
        bb2,
        TirBlock {
            id: bb2,
            args: vec![],
            ops: vec![TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::ConstInt,
                operands: vec![],
                results: vec![v2],
                attrs: attrs2,
                source_span: None,
            }],
            terminator: Terminator::Return { values: vec![v2] },
        },
    );

    let ops = lower_to_simple_ir(&func);
    let kinds: Vec<molt_ir::OpKind> = ops.iter().map(|o| o.kind).collect();
    // Simple CondBranch with both successors returning is now emitted
    // as structured if/else/end_if instead of labels + jumps.
    assert!(
        kinds.contains(&molt_ir::OpKind::If),
        "expected structured 'if' op for simple CondBranch, got: {:?}",
        kinds
    );
    assert!(
        kinds.contains(&molt_ir::OpKind::Else),
        "expected structured 'else' op for simple CondBranch, got: {:?}",
        kinds
    );
    assert!(
        kinds.contains(&molt_ir::OpKind::EndIf),
        "expected structured 'end_if' op for simple CondBranch, got: {:?}",
        kinds
    );
    // Both branches should have const + ret.
    let ret_count = kinds.iter().filter(|k| **k == molt_ir::OpKind::Ret).count();
    assert!(
        ret_count >= 2,
        "expected >=2 ret ops (one per branch), got {}: {:?}",
        ret_count,
        kinds
    );
}

#[test]
fn loaded_method_receiver_prefix_preserves_ownership_through_roundtrip() {
    use crate::tir::op_kinds_generated::{OperandOwnership, opcode_operand_ownership_table};
    let mut function = FunctionIR {
        name: "method_keyword_call".into(),
        return_abi: molt_ir::FunctionReturnAbi::Value,
        params: vec!["receiver".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::LoadMethod,
                args: Some(vec!["receiver".into()]),
                s_value: Some("m".into()),
                var: Some("callable".into()),
                out: Some("nullable".into()),
                ..OpIR::new(molt_ir::OpKind::LoadMethod)
            },
            OpIR {
                kind: molt_ir::OpKind::CallargsNew,
                out: Some("builder".into()),
                ..OpIR::new(molt_ir::OpKind::CallargsNew)
            },
            OpIR {
                kind: molt_ir::OpKind::CallargsPushMethodReceiver,
                args: Some(vec!["builder".into(), "nullable".into()]),
                ..OpIR::new(molt_ir::OpKind::CallargsPushMethodReceiver)
            },
            OpIR {
                kind: molt_ir::OpKind::CallBind,
                args: Some(vec!["callable".into(), "builder".into()]),
                out: Some("result".into()),
                ..OpIR::new(molt_ir::OpKind::CallBind)
            }
            .with_cold(|cold| {
                cold.argument_custody = Some(vec![molt_ir::ParameterCustody::Transferred; 2]);
            }),
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["result".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
        ],
        ..FunctionIR::default()
    };
    for _ in 0..2 {
        let tir = lower_to_tir(&function);
        assert!(crate::tir::verify::verify_function(&tir).is_ok());
        let prefix = tir
            .blocks
            .values()
            .flat_map(|block| &block.ops)
            .find(|op| op.opcode == OpCode::CallargsPushMethodReceiver)
            .unwrap();
        assert!(prefix.results.is_empty());
        assert_eq!(
            opcode_operand_ownership_table(prefix.opcode, 0),
            OperandOwnership::Borrowed
        );
        assert_eq!(
            opcode_operand_ownership_table(prefix.opcode, 1),
            OperandOwnership::Consumed
        );
        function.ops = lower_to_simple_ir(&tir);
        let prefix = function
            .ops
            .iter()
            .find(|op| op.kind == molt_ir::OpKind::CallargsPushMethodReceiver)
            .unwrap();
        assert_eq!(prefix.args.as_ref().unwrap().len(), 2);
        assert!(prefix.out.is_none() && prefix.cold().argument_custody.is_none());
    }
}
