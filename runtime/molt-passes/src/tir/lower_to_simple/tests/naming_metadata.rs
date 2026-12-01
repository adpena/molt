use super::*;

#[test]
fn value_var_naming() {
    assert_eq!(value_var(ValueId(0)), "_v0");
    assert_eq!(value_var(ValueId(42)), "_v42");
}

#[test]
fn simple_value_names_use_entry_param_names() {
    let mut func = TirFunction::new(
        "params".into(),
        vec![TirType::I64, TirType::Bool],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    func.param_names = vec!["lhs".into(), "flag".into()];
    for opcode in [OpCode::ScfFor, OpCode::ScfWhile] {
        func.blocks
            .get_mut(&func.entry_block)
            .unwrap()
            .ops
            .push(TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Scf,
                opcode,
                operands: vec![],
                results: vec![],
                attrs: AttrDict::default(),
                source_span: None,
            });
    }

    let names = SimpleValueNames::for_function(&func);

    assert_eq!(names.value_name(ValueId(0)), "lhs");
    assert_eq!(names.value_name(ValueId(1)), "flag");
    assert_eq!(names.value_name(ValueId(99)), "_v99");
}

#[test]
fn simple_value_names_record_block_arg_slots_without_shadowing_values() {
    let mut func = TirFunction::new(
        "join".into(),
        vec![TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let join = func.fresh_block();
    let arg_id = func.fresh_value();
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![TirValue {
                id: arg_id,
                ty: TirType::I64,
            }],
            ops: Vec::new(),
            terminator: Terminator::Unreachable,
        },
    );

    let names = SimpleValueNames::for_function(&func);

    assert_eq!(names.block_arg_slot(join, 0), "_bb1_arg0");
    assert_eq!(names.block_arg_slots(join, 1), vec!["_bb1_arg0"]);
    assert_eq!(
        names.value_name(arg_id),
        SimpleValueNames::canonical_value_name(arg_id),
        "block argument storage slots are separate from SSA value names",
    );
}

#[test]
fn block_argument_roundtrip_uses_valid_local_slot_transport() {
    let mut func = TirFunction::new(
        "join".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let incoming = func.fresh_value();
    let join = func.fresh_block();
    let joined = func.fresh_value();

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    let mut value = AttrDict::default();
    value.insert("value".into(), AttrValue::Int(42));
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstInt,
        operands: vec![],
        results: vec![incoming],
        attrs: value,
        source_span: None,
    });
    entry.terminator = Terminator::Branch {
        target: join,
        args: vec![incoming],
    };
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![TirValue {
                id: joined,
                ty: TirType::I64,
            }],
            ops: vec![],
            terminator: Terminator::Return {
                values: vec![joined],
            },
        },
    );

    let ops = lower_to_simple_ir(&func);
    assert!(
        ops.iter().any(|op| {
            op.kind == molt_ir::OpKind::StoreVar && op.var.as_deref() == Some("_bb1_arg0")
        }),
        "TIR block arguments must lower through their canonical local slot: {ops:?}"
    );
    let ir = crate::SimpleIR {
        functions: vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: func.name,
            params: vec![],
            ops,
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
        }],
        profile: None,
    };
    crate::validate_simple_ir(&ir)
        .expect("canonical TIR block-argument transport must satisfy SimpleIR validation");
}

/// Regression: the TIR inliner mints fresh `ValueId`s, so a value's CANONICAL
/// name (`_v{id}`) can land on a string a DIFFERENT value already claimed via
/// an explicit `_simple_out` override (carried verbatim from the pre-lift
/// stream). Two distinct values must NOT resolve to the same SimpleIR name —
/// otherwise a backend cannot distinguish their values (observed: a module-scope
/// guarded property merge read the cold slow path on its hot fast edge). The
/// override is authoritative; the colliding canonical value gets a fresh,
/// unique name.
#[test]
fn canonical_name_collision_with_override_is_resolved() {
    // Value A = ValueId(2), no override -> wants canonical "_v2".
    // Value B = ValueId(5), op carries `_simple_out: "_v2"` (a stale stream
    // name from before the re-lift renumbered ids). B keeps "_v2".
    let mut func = TirFunction::new(
        "collide".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let a = ValueId(2);
    let b = ValueId(5);

    let mut b_attrs = AttrDict::from_iter([("value".into(), AttrValue::Int(11))]);
    b_attrs.insert("_simple_out".into(), AttrValue::Str("_v2".into()));

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    // A is a const result (canonical-named).
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstInt,
        operands: vec![],
        results: vec![a],
        attrs: AttrDict::from_iter([("value".into(), molt_ir::tir::ops::AttrValue::Int(9))]),
        source_span: None,
    });
    // B carries the explicit override "_v2".
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstInt,
        operands: vec![],
        results: vec![b],
        attrs: b_attrs,
        source_span: None,
    });
    entry.terminator = Terminator::Return { values: vec![b] };

    let names = SimpleValueNames::for_function(&func);

    assert_eq!(
        names.value_name(b),
        "_v2",
        "the explicit `_simple_out` override is authoritative"
    );
    assert_ne!(
        names.value_name(a),
        names.value_name(b),
        "two distinct values must never resolve to the same SimpleIR name"
    );
    assert_ne!(
        names.value_name(a),
        "_v2",
        "the canonical-name value whose name collided with an override must \
             be renamed to a fresh, collision-free name"
    );
}

#[test]
fn authored_names_are_provenance_not_shared_value_or_storage_transports() {
    let mut func = TirFunction::new(
        "identity_names".into(),
        vec![TirType::DynBox],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    func.param_names = vec!["value".into()];
    let parameter = func.blocks[&func.entry_block].args[0].id;
    let first = func.fresh_value();
    let second = func.fresh_value();
    let third = func.fresh_value();
    let slot_value = func.fresh_value();
    let join = func.fresh_block();
    let joined = func.fresh_value();
    let mut single_attrs = AttrDict::default();
    single_attrs.insert("_simple_out".into(), AttrValue::Str("value".into()));
    let mut multi_attrs = AttrDict::default();
    multi_attrs.insert("_simple_result_0".into(), AttrValue::Str("value".into()));
    multi_attrs.insert(
        "_simple_result_1".into(),
        AttrValue::Str("_bb1_arg0".into()),
    );
    let mut store_attrs = AttrDict::default();

    store_attrs.insert("_var".into(), AttrValue::Str("value".into()));
    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![
        TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ConstNone,
            operands: vec![],
            results: vec![first],
            attrs: single_attrs,
            source_span: None,
        },
        TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::CheckedAdd,
            operands: vec![first, first],
            results: vec![second, third],
            attrs: multi_attrs,
            source_span: None,
        },
        TirOp {
            origin: Some(molt_ir::OpKind::StoreVar),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands: vec![first],
            results: vec![slot_value],
            attrs: store_attrs,
            source_span: None,
        },
    ];
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![TirValue {
                id: joined,
                ty: TirType::DynBox,
            }],
            ops: vec![],
            terminator: Terminator::Return {
                values: vec![joined],
            },
        },
    );
    let names = SimpleValueNames::for_function(&func);
    let values = [parameter, first, second, third, slot_value, joined];
    let transports: molt_ir::deterministic_hash::HashSet<_> =
        values.iter().map(|id| names.value_name(*id)).collect();
    assert_eq!(
        transports.len(),
        values.len(),
        "every distinct ValueId has its own transport"
    );
    assert_eq!(
        names.value_name(parameter),
        "value",
        "the ABI parameter spelling stays fixed"
    );
    assert_eq!(names.source_value_name(first), Some("value"));
    assert_eq!(names.source_value_name(second), Some("value"));
    assert_eq!(
        names.source_value_name(slot_value),
        None,
        "synthetic names are not authored identities"
    );
    assert!(names.ambiguous_source_names().any(|name| name == "value"));
    assert!(!transports.contains(&names.local_slot("value")));
    assert!(!transports.contains(&names.block_arg_slot(join, 0)));
    assert_ne!(names.local_slot("value"), names.block_arg_slot(join, 0));

    // Definition movement does not change allocation priority or consumer
    // identity: names are allocated from ValueIds, not current textual order.
    func.blocks
        .get_mut(&func.entry_block)
        .unwrap()
        .ops
        .swap(0, 1);
    assert_eq!(SimpleValueNames::for_function(&func), names);
}

#[test]
fn fused_item_shadowing_preserves_the_opaque_parameter_at_lowering_consumer() {
    let func = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "guarded_iter_item_shadow".into(),
        params: vec!["iter".into(), "value".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::Const,
                value: Some(1),
                out: Some("idx1".into()),
                ..OpIR::new(molt_ir::OpKind::Const)
            },
            OpIR {
                kind: molt_ir::OpKind::Const,
                value: Some(0),
                out: Some("idx0".into()),
                ..OpIR::new(molt_ir::OpKind::Const)
            },
            OpIR {
                kind: molt_ir::OpKind::IterNext,
                args: Some(vec!["iter".into()]),
                out: Some("pair".into()),
                ..OpIR::new(molt_ir::OpKind::IterNext)
            },
            OpIR {
                kind: molt_ir::OpKind::Index,
                args: Some(vec!["pair".into(), "idx1".into()]),
                out: Some("done".into()),
                ..OpIR::new(molt_ir::OpKind::Index)
            },
            OpIR {
                kind: molt_ir::OpKind::BrIf,
                args: Some(vec!["done".into()]),
                value: Some(90),
                ..OpIR::new(molt_ir::OpKind::BrIf)
            },
            OpIR {
                kind: molt_ir::OpKind::ModuleCacheSet,
                args: Some(vec!["value".into(), "iter".into()]),
                ..OpIR::new(molt_ir::OpKind::ModuleCacheSet)
            },
            OpIR {
                kind: molt_ir::OpKind::Index,
                args: Some(vec!["pair".into(), "idx0".into()]),
                out: Some("value".into()),
                ..OpIR::new(molt_ir::OpKind::Index)
            },
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["value".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
            OpIR {
                kind: molt_ir::OpKind::Label,
                value: Some(90),
                ..OpIR::new(molt_ir::OpKind::Label)
            },
            OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
            },
        ],
        ..FunctionIR::default()
    };
    let tir = lower_to_tir(&func);
    let lowered = lower_to_simple_ir(&tir);
    let fused = lowered
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::IterNextUnboxed)
        .expect("the not-done guarded item path stays fusible");
    let effect = lowered
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::ModuleCacheSet)
        .unwrap();
    assert_eq!(effect.args.as_ref().unwrap()[0], "value");
    assert_ne!(
        fused.var.as_deref(),
        Some("value"),
        "the moved item must not replace the ABI parameter"
    );
    assert!(lowered.iter().any(|op| {
        op.kind == molt_ir::OpKind::Ret
            && op
                .args
                .as_ref()
                .is_some_and(|args| args.first() == fused.var.as_ref())
    }));

    let relifted = lower_to_tir(&FunctionIR {
        ops: lowered,
        ..func
    });
    let parameter = relifted.blocks[&relifted.entry_block].args[1].id;
    let effect = relifted
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .find(|op| op.opcode == OpCode::ModuleCacheSet)
        .unwrap();
    assert_eq!(
        effect.operands[0], parameter,
        "the real lowering roundtrip preserves the old binding"
    );
}

#[test]
fn local_rebind_and_delete_cannot_overwrite_a_live_abi_parameter() {
    let mut func = TirFunction::new(
        "local_storage_identity".into(),
        vec![TirType::DynBox, TirType::DynBox],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    func.param_names = vec!["value".into(), "replacement".into()];
    let old = func.blocks[&func.entry_block].args[0].id;
    let replacement = func.blocks[&func.entry_block].args[1].id;
    let stored = func.fresh_value();
    let missing = func.fresh_value();
    let mut store_attrs = AttrDict::default();

    store_attrs.insert("_var".into(), AttrValue::Str("value".into()));
    let mut delete_attrs = AttrDict::default();
    delete_attrs.insert("_var".into(), AttrValue::Str("value".into()));
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops = vec![
        TirOp {
            origin: Some(molt_ir::OpKind::StoreVar),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands: vec![replacement],
            results: vec![stored],
            attrs: store_attrs,
            source_span: None,
        },
        TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ConstNone,
            operands: vec![],
            results: vec![missing],
            attrs: AttrDict::default(),
            source_span: None,
        },
        TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::DeleteVar,
            operands: vec![missing, stored],
            results: vec![],
            attrs: delete_attrs,
            source_span: None,
        },
        TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ModuleCacheSet,
            operands: vec![old, replacement],
            results: vec![],
            attrs: AttrDict::default(),
            source_span: None,
        },
    ];
    entry.terminator = Terminator::Return { values: vec![old] };
    let lowered = lower_to_simple_ir(&func);
    let store = lowered
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::StoreVar)
        .unwrap();
    let delete = lowered
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::DeleteVar)
        .unwrap();
    assert_ne!(store.var.as_deref(), Some("value"));
    assert_eq!(delete.var, store.var);
    let effect = lowered
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::ModuleCacheSet)
        .unwrap();
    assert_eq!(effect.args.as_ref().unwrap()[0], "value");
    assert_eq!(
        func.blocks[&func.entry_block].ops[0].attrs.get("_var"),
        Some(&AttrValue::Str("value".into())),
        "authored binding metadata is not rewritten in TIR"
    );
}

#[test]
fn result_carrying_local_store_lifts_and_lowers_one_stable_snapshot() {
    let source = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "store_snapshot_identity".into(),
        params: vec!["value".into(), "replacement".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::StoreVar,
                var: Some("value".into()),
                out: Some("snapshot".into()),
                args: Some(vec!["value".into()]),
                ..OpIR::new(molt_ir::OpKind::StoreVar)
            },
            OpIR {
                kind: molt_ir::OpKind::StoreVar,
                var: Some("value".into()),
                args: Some(vec!["replacement".into()]),
                ..OpIR::new(molt_ir::OpKind::StoreVar)
            },
            OpIR {
                kind: molt_ir::OpKind::ModuleCacheSet,
                args: Some(vec!["snapshot".into(), "value".into()]),
                ..OpIR::new(molt_ir::OpKind::ModuleCacheSet)
            },
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["snapshot".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
        ],
        ..FunctionIR::default()
    };
    let tir = lower_to_tir(&source);
    let stores: Vec<_> = tir
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .filter(|op| op.origin == Some(molt_ir::OpKind::StoreVar))
        .collect();
    assert_eq!(stores.len(), 2);
    assert!(
        stores.iter().all(|op| op.results.len() == 1),
        "destination and optional snapshot share the assignment's one SSA result"
    );
    let first_result = stores[0].results[0];
    let second_result = stores[1].results[0];
    let effect = tir
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .find(|op| op.opcode == OpCode::ModuleCacheSet)
        .unwrap();
    assert_eq!(effect.operands, vec![first_result, second_result]);

    let lowered = lower_to_simple_ir(&tir);
    let names = SimpleValueNames::for_function(&tir);
    let stores: Vec<_> = lowered
        .iter()
        .filter(|op| op.kind == molt_ir::OpKind::StoreVar)
        .collect();
    assert_eq!(stores.len(), 2);
    assert_eq!(stores[0].var, stores[1].var);
    assert_ne!(stores[0].var.as_deref(), Some("value"));
    let effect = lowered
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::ModuleCacheSet)
        .unwrap();
    assert_eq!(
        effect.args,
        Some(vec![
            names.value_name(first_result),
            names.value_name(second_result)
        ])
    );
    assert!(lowered.iter().any(|op| op.kind == molt_ir::OpKind::CopyVar
        && op.out.as_deref() == Some("snapshot")
        && op.var.as_deref() == Some("value")));
    let relifted = lower_to_tir(&FunctionIR {
        ops: lowered,
        ..source
    });
    crate::tir::verify::verify_function(&relifted)
        .expect("local assignment snapshots must remain valid SSA after the consumer roundtrip");
}

#[test]
fn passthrough_var_read_uses_its_resolved_ssa_operand_after_renaming() {
    let source = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "var_read_identity".into(),
        params: vec!["value".into(), "arg".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::ConstBool,
                value: Some(1),
                out: Some("value".into()),
                ..OpIR::new(molt_ir::OpKind::ConstBool)
            },
            OpIR {
                kind: molt_ir::OpKind::Cast,
                var: Some("value".into()),
                args: Some(vec!["arg".into()]),
                ..OpIR::new(molt_ir::OpKind::Cast)
            },
            OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
            },
        ],
        ..FunctionIR::default()
    };
    let tir = lower_to_tir(&source);
    let names = SimpleValueNames::for_function(&tir);
    let produced = tir
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .find(|op| op.opcode == OpCode::ConstBool)
        .unwrap()
        .results[0];
    let probe = tir
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .find(|op| op.origin == Some(molt_ir::OpKind::Cast))
        .unwrap();
    assert_eq!(
        probe.attrs.get("_simple_var_operand"),
        Some(&AttrValue::Int(1))
    );
    assert_eq!(probe.operands[1], produced);
    let lowered = lower_to_simple_ir(&tir);
    let probe = lowered
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::Cast)
        .unwrap();
    assert_eq!(probe.args, Some(vec!["arg".into()]));
    assert_eq!(probe.var, Some(names.value_name(produced)));
    assert_ne!(probe.var.as_deref(), Some("value"));
    let relifted = lower_to_tir(&FunctionIR {
        ops: lowered,
        ..source
    });
    let produced = relifted
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .find(|op| op.opcode == OpCode::ConstBool)
        .unwrap()
        .results[0];
    let probe = relifted
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .find(|op| op.origin == Some(molt_ir::OpKind::Cast))
        .unwrap();
    assert_eq!(probe.operands.len(), 2);
    assert_eq!(probe.operands[1], produced);
}

#[test]
fn passthrough_unresolved_var_preserves_metadata_and_all_positional_arguments() {
    for raw in ["none", "True", "False", "", "external_symbol"] {
        for args in [
            None,
            Some(vec![]),
            Some(vec!["arg".to_string()]),
            Some(vec!["arg".to_string(); 2]),
            Some(vec!["none".to_string()]),
            Some(vec!["arg".to_string(), "none".to_string()]),
        ] {
            let source = FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "var_metadata_identity".into(),
                params: vec!["arg".into()],
                ops: vec![
                    OpIR {
                        kind: molt_ir::OpKind::Cast,
                        var: Some(raw.into()),
                        args: args.clone(),
                        source_op_idx: Some(701),
                        ..OpIR::new(molt_ir::OpKind::Cast)
                    },
                    OpIR {
                        kind: molt_ir::OpKind::RetVoid,
                        ..OpIR::new(molt_ir::OpKind::RetVoid)
                    },
                ],
                ..FunctionIR::default()
            };
            let mut tir = lower_to_tir(&source);
            for roundtrip in 0..3 {
                let case = format!("var={raw:?} args={args:?} pass={roundtrip}");
                let probe = tir
                    .blocks
                    .values()
                    .flat_map(|block| &block.ops)
                    .find(|op| op.origin == Some(molt_ir::OpKind::Cast))
                    .unwrap();
                assert!(
                    !probe.attrs.contains_key("_simple_var_operand"),
                    "unresolved metadata became an SSA read: {case}"
                );
                assert_eq!(probe.source_op_index(), Some(701), "{case}");
                let expected_args = args.as_deref().unwrap_or_default();
                assert_eq!(probe.operands.len(), expected_args.len(), "{case}");
                for (&operand, expected) in probe.operands.iter().zip(expected_args) {
                    if expected == "none" {
                        assert_authored_none_definition(&tir, operand, 701, &case);
                    } else {
                        assert_eq!(operand, tir.blocks[&tir.entry_block].args[0].id, "{case}");
                    }
                }
                let names = SimpleValueNames::for_function(&tir);
                let expected_names: Vec<_> = probe
                    .operands
                    .iter()
                    .map(|&operand| names.value_name(operand))
                    .collect();
                let lowered = lower_to_simple_ir(&tir);
                let probe = lowered
                    .iter()
                    .find(|op| op.kind == molt_ir::OpKind::Cast)
                    .unwrap();
                assert_eq!(probe.var.as_deref(), Some(raw), "{case}");
                assert_eq!(
                    probe.args.as_deref().unwrap_or_default(),
                    expected_names.as_slice(),
                    "unresolved var cannot steal a positional argument: {case}"
                );
                tir = lower_to_tir(&FunctionIR {
                    ops: lowered,
                    ..source.clone()
                });
            }
        }
    }
}

fn assert_authored_none_definition(
    tir: &TirFunction,
    operand: ValueId,
    source_op_index: usize,
    case: &str,
) {
    let definition = tir
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .find(|op| op.results.contains(&operand))
        .unwrap_or_else(|| panic!("None operand has no defining operation: {case}"));
    assert_eq!(definition.opcode, OpCode::ConstNone, "{case}");
    // SSA also emits a shared undef ConstNone. Follow the consumed definition
    // and its durable authored site, not constant order or a numeric ValueId.
    assert_eq!(
        definition.source_op_index(),
        Some(source_op_index),
        "{case}"
    );
}

#[test]
fn mapped_binding_reads_materialize_none_in_var_and_argument_forms() {
    for kind in [molt_ir::OpKind::CopyVar, molt_ir::OpKind::LoadVar] {
        let mut cases = vec![(None, Some("none")), (Some(vec![]), Some("none"))];
        for metadata in [
            None,
            Some("none"),
            Some("True"),
            Some("False"),
            Some(""),
            Some("transport_only"),
            Some("transport_collision"),
            Some("result"),
        ] {
            cases.push((Some(vec!["none".to_string()]), metadata));
        }
        for (args, var) in cases {
            let source = FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "reserved_binding_source".into(),
                params: vec!["transport_collision".into()],
                ops: vec![
                    OpIR {
                        kind: molt_ir::OpKind::ConstNone,
                        out: Some("unrelated_none".into()),
                        source_op_idx: Some(601),
                        ..OpIR::new(molt_ir::OpKind::ConstNone)
                    },
                    OpIR {
                        kind,
                        var: var.map(str::to_string),
                        args: args.clone(),
                        out: Some("result".into()),
                        source_op_idx: Some(701),
                        ..OpIR::new(kind)
                    },
                    OpIR {
                        kind: molt_ir::OpKind::Ret,
                        args: Some(vec!["result".into()]),
                        ..OpIR::new(molt_ir::OpKind::Ret)
                    },
                ],
                ..FunctionIR::default()
            };
            let mut tir = lower_to_tir(&source);
            for roundtrip in 0..3 {
                let case = format!("{kind} var={var:?} args={args:?} pass={roundtrip}");
                let copy = tir
                    .blocks
                    .values()
                    .flat_map(|block| &block.ops)
                    .find(|op| op.opcode == OpCode::Copy)
                    .unwrap();
                assert_eq!(copy.source_op_index(), Some(701), "{case}");
                let [operand] = copy.operands.as_slice() else {
                    panic!("semantic copy must consume exactly one operand: {case}");
                };
                assert_authored_none_definition(&tir, *operand, 701, &case);
                let returned = tir
                    .blocks
                    .values()
                    .find_map(|block| match &block.terminator {
                        Terminator::Return { values } => Some(values),
                        _ => None,
                    })
                    .expect("copy result must reach a return");
                assert_eq!(returned, &copy.results, "{case}");
                let lowered = lower_to_simple_ir(&tir);
                tir = lower_to_tir(&FunctionIR {
                    ops: lowered,
                    ..source.clone()
                });
            }
        }
    }
}

#[test]
fn empty_returns_do_not_allocate_transport_values() {
    let mut func = TirFunction::new(
        "empty_return_transport".into(),
        vec![TirType::DynBox],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    func.param_names = vec!["_ret_value_0".into()];
    let mut names = SimpleValueNames::for_function(&func);
    assert_ne!(names.fresh_temporary("_ret_value_0"), "_ret_value_0");
    assert_ne!(
        names.fresh_temporary("_ret_value_0"),
        names.fresh_temporary("_ret_value_0")
    );
    crate::tir::simple_value_names::set_value_names(names);
    let mut out = Vec::new();
    super::super::structured::emit_return_ops(&[], &mut out);
    crate::tir::simple_value_names::reset_value_names();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].kind, molt_ir::OpKind::RetVoid);
    assert!(out[0].out.is_none());
    assert!(out[0].args.is_none());
}

/// Verify that type refinement types integer constant arithmetic as I64 and
/// that the add survives lowering.
#[test]
fn type_propagation_types_integer_arithmetic_as_i64() {
    use crate::tir::type_refine::{extract_type_map, refine_types};

    // Build: func @add_ints() -> I64
    //   %0 = const_int 10
    //   %1 = const_int 20
    //   %2 = add %0, %1
    //   return %2
    let mut func = TirFunction::new(
        "add_ints".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let v0 = ValueId(func.next_value);
    func.next_value += 1;
    let v1 = ValueId(func.next_value);
    func.next_value += 1;
    let v2 = ValueId(func.next_value);
    func.next_value += 1;

    let mut attrs0 = AttrDict::default();
    attrs0.insert("value".into(), AttrValue::Int(10));
    let mut attrs1 = AttrDict::default();
    attrs1.insert("value".into(), AttrValue::Int(20));

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstInt,
        operands: vec![],
        results: vec![v0],
        attrs: attrs0,
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstInt,
        operands: vec![],
        results: vec![v1],
        attrs: attrs1,
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Add,
        operands: vec![v0, v1],
        results: vec![v2],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return { values: vec![v2] };

    // Run type refinement.
    refine_types(&mut func);
    let type_map = extract_type_map(&func);

    // Verify the type map has I64 for all three values.
    assert_eq!(type_map.get(&v0), Some(&TirType::I64), "v0 should be I64");
    assert_eq!(type_map.get(&v1), Some(&TirType::I64), "v1 should be I64");
    assert_eq!(
        type_map.get(&v2),
        Some(&TirType::I64),
        "v2 should be I64 (add of two I64s)"
    );

    let ops = lower_to_simple_ir(&func);
    assert!(
        ops.iter().any(|o| o.kind == molt_ir::OpKind::Add),
        "expected an 'add' op in output"
    );
}

/// Verify that type refinement types float constant arithmetic as F64 and
/// that the add survives lowering.
#[test]
fn type_propagation_types_float_arithmetic_as_f64() {
    use crate::tir::type_refine::{extract_type_map, refine_types};

    let mut func = TirFunction::new(
        "add_floats".into(),
        vec![],
        TirType::F64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let v0 = ValueId(func.next_value);
    func.next_value += 1;
    let v1 = ValueId(func.next_value);
    func.next_value += 1;
    let v2 = ValueId(func.next_value);
    func.next_value += 1;

    let mut attrs0 = AttrDict::default();
    attrs0.insert("f_value".into(), AttrValue::Float(1.5));
    let mut attrs1 = AttrDict::default();
    attrs1.insert("f_value".into(), AttrValue::Float(2.5));

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstFloat,
        operands: vec![],
        results: vec![v0],
        attrs: attrs0,
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstFloat,
        operands: vec![],
        results: vec![v1],
        attrs: attrs1,
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Add,
        operands: vec![v0, v1],
        results: vec![v2],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return { values: vec![v2] };

    refine_types(&mut func);
    let type_map = extract_type_map(&func);
    assert_eq!(
        type_map.get(&v2),
        Some(&TirType::F64),
        "v2 should be F64 (add of two F64s)"
    );

    let ops = lower_to_simple_ir(&func);
    assert!(ops.iter().any(|o| o.kind == molt_ir::OpKind::Add));
}

/// Verify that typed TIR does not re-emit bool type hints.
#[test]
fn type_propagation_does_not_emit_type_hint_for_bool() {
    use crate::tir::type_refine::refine_types;

    let mut func = TirFunction::new(
        "cmp".into(),
        vec![],
        TirType::Bool,
        molt_ir::FunctionReturnAbi::Value,
    );

    let v0 = ValueId(func.next_value);
    func.next_value += 1;
    let v1 = ValueId(func.next_value);
    func.next_value += 1;
    let v2 = ValueId(func.next_value);
    func.next_value += 1;

    let mut attrs0 = AttrDict::default();
    attrs0.insert("value".into(), AttrValue::Int(1));
    let mut attrs1 = AttrDict::default();
    attrs1.insert("value".into(), AttrValue::Int(2));

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstInt,
        operands: vec![],
        results: vec![v0],
        attrs: attrs0,
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstInt,
        operands: vec![],
        results: vec![v1],
        attrs: attrs1,
        source_span: None,
    });
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Eq,
        operands: vec![v0, v1],
        results: vec![v2],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return { values: vec![v2] };

    refine_types(&mut func);
    let ops = lower_to_simple_ir(&func);

    let eq_ops: Vec<&OpIR> = ops
        .iter()
        .filter(|o| o.kind == molt_ir::OpKind::Eq)
        .collect();
    assert!(!eq_ops.is_empty());
    for eq_op in &eq_ops {
        assert!(
            eq_op.type_hint.is_none(),
            "typed TIR must not emit bool type_hint metadata: {:?}",
            eq_op
        );
    }
}

#[test]
fn type_propagation_does_not_emit_scalar_type_hint_for_call_result() {
    let mut func = TirFunction::new(
        "call_result".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let result = ValueId(func.next_value);
    func.next_value += 1;

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::CallMethod,
        operands: vec![],
        results: vec![result],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![result],
    };

    let ops = lower_to_simple_ir(&func);

    let call_ops: Vec<&OpIR> = ops
        .iter()
        .filter(|op| op.kind == molt_ir::OpKind::CallMethod)
        .collect();
    assert!(!call_ops.is_empty());
    for call_op in &call_ops {
        assert!(
            call_op.type_hint.is_none(),
            "typed TIR must not backfill scalar type_hint metadata for opaque calls: {:?}",
            call_op
        );
    }
}

/// A method load is a first-class two-result operation: the lift keeps its
/// `name`, gives it two SSA results in the `var` (callable) then `out`
/// (self-or-null) roles, and the lowering re-emits the same roles and the
/// call that consumes them.
#[test]
fn tir_round_trip_preserves_method_loads_as_first_class_ops() {
    let load =
        |kind: molt_ir::OpKind, args: &[&str], name: &str, callable: &str, self_or_null: &str| {
            OpIR {
                kind,
                args: Some(args.iter().map(|arg| arg.to_string()).collect()),
                s_value: Some(name.into()),
                var: Some(callable.into()),
                out: Some(self_or_null.into()),
                ..OpIR::new(kind)
            }
        };
    let call = |callable: &str, self_or_null: &str, out: &str| OpIR {
        kind: molt_ir::OpKind::CallLoadedMethod,
        args: Some(vec![callable.into(), self_or_null.into(), "arg".into()]),
        out: Some(out.into()),
        ..OpIR::new(molt_ir::OpKind::CallLoadedMethod)
    };
    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "method_load_roundtrip".into(),
        params: vec![
            "recv".into(),
            "arg".into(),
            "class".into(),
            "self_obj".into(),
        ],
        ops: vec![
            load(
                molt_ir::OpKind::LoadMethod,
                &["recv"],
                "f",
                "f_callable",
                "f_self",
            ),
            call("f_callable", "f_self", "r"),
            load(
                molt_ir::OpKind::LoadSuperMethod,
                &["class", "self_obj"],
                "g",
                "g_callable",
                "g_self",
            ),
            call("g_callable", "g_self", "s"),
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

    let tir_func = lower_to_tir(&func_ir);
    let tir_ops: Vec<&TirOp> = tir_func
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .collect();
    for (opcode, name, operands) in [
        (OpCode::LoadMethod, "f", 1),
        (OpCode::LoadSuperMethod, "g", 2),
    ] {
        let load = tir_ops
            .iter()
            .copied()
            .find(|op| op.opcode == opcode)
            .unwrap_or_else(|| panic!("{opcode:?} must lift to a first-class opcode"));
        assert!(!load.origin.is_some(), "{opcode:?}");
        assert_eq!(load.attrs.get("name"), Some(&AttrValue::Str(name.into())));
        assert_eq!(load.operands.len(), operands);
        assert_eq!(
            load.results.len(),
            2,
            "{opcode:?} defines callable and self"
        );
        let call = tir_ops
            .iter()
            .copied()
            .find(|op| {
                op.opcode == OpCode::CallLoadedMethod && op.operands[..2] == load.results[..]
            })
            .unwrap_or_else(|| panic!("the call must consume {opcode:?}'s results in order"));
        assert_eq!(call.operands.len(), 3);
    }

    let round_tripped = lower_to_simple_ir(&tir_func);
    for (kind, name, args) in [
        (molt_ir::OpKind::LoadMethod, "f", vec!["recv"]),
        (
            molt_ir::OpKind::LoadSuperMethod,
            "g",
            vec!["class", "self_obj"],
        ),
    ] {
        let load = round_tripped
            .iter()
            .find(|op| op.kind == kind)
            .unwrap_or_else(|| panic!("round-trip should re-emit {kind}"));
        assert_eq!(load.s_value.as_deref(), Some(name));
        assert_eq!(load.args.as_deref().expect("load args"), args.as_slice());
        let (callable, self_or_null) = (
            load.var.clone().expect("callable in var"),
            load.out.clone().expect("self_or_null in out"),
        );
        assert!(round_tripped.iter().any(|op| {
            op.kind == molt_ir::OpKind::CallLoadedMethod
                && op
                    .args
                    .as_deref()
                    .is_some_and(|args| args[..2] == [callable.clone(), self_or_null.clone()])
        }));
    }
}

/// Verify that no type map (empty) means no type hint is set.
#[test]
fn empty_type_map_sets_no_type_hint() {
    let func = add_function();
    let ops = lower_to_simple_ir(&func);
    let add_ops: Vec<&OpIR> = ops
        .iter()
        .filter(|o| o.kind == molt_ir::OpKind::Add)
        .collect();
    assert!(!add_ops.is_empty());
    for add_op in &add_ops {
        assert!(
            add_op.type_hint.is_none(),
            "empty type map should not set type_hint"
        );
    }
}

#[test]
fn tir_round_trip_preserves_guarded_field_set_offset() {
    use crate::ir::{FunctionIR, OpIR};
    use crate::tir::lower_from_simple::lower_to_tir;

    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "guarded_store".into(),
        params: vec!["obj".into(), "expected".into(), "value".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::GuardedFieldSet,
                args: Some(vec!["obj".into(), "expected".into(), "value".into()]),
                s_value: Some("x".into()),
                value: Some(24),
                ..OpIR::new(molt_ir::OpKind::GuardedFieldSet)
            }
            .with_cold(|cold| {
                cold.class_definition = Some("class:m:Point".into());
            }),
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

    let tir_func = lower_to_tir(&func_ir);
    let round_tripped = lower_to_simple_ir(&tir_func);
    let store_op = round_tripped
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::GuardedFieldSet)
        .expect("expected guarded_field_set after TIR round-trip");

    assert_eq!(store_op.s_value.as_deref(), Some("x"));
    assert_eq!(store_op.value, Some(24));
    assert_eq!(
        store_op.cold().class_definition.as_deref(),
        Some("class:m:Point")
    );
    assert_eq!(store_op.args.as_ref().map(Vec::len), Some(3));
}

#[test]
fn tir_round_trip_preserves_guarded_field_get_offset() {
    use crate::ir::{FunctionIR, OpIR};
    use crate::tir::lower_from_simple::lower_to_tir;

    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "guarded_load".into(),
        params: vec!["obj".into(), "expected".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::GuardedFieldGet,
                args: Some(vec!["obj".into(), "expected".into()]),
                s_value: Some("x".into()),
                value: Some(24),
                out: Some("loaded".into()),
                ..OpIR::new(molt_ir::OpKind::GuardedFieldGet)
            }
            .with_cold(|cold| {
                cold.class_definition = Some("class:m:Point".into());
            }),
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

    let tir_func = lower_to_tir(&func_ir);
    let round_tripped = lower_to_simple_ir(&tir_func);
    let load_op = round_tripped
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::GuardedFieldGet)
        .expect("expected guarded_field_get after TIR round-trip");

    assert_eq!(load_op.s_value.as_deref(), Some("x"));
    assert_eq!(load_op.value, Some(24));
    assert_eq!(
        load_op.cold().class_definition.as_deref(),
        Some("class:m:Point")
    );
    assert_eq!(load_op.args.as_ref().map(Vec::len), Some(2));
    assert!(
        load_op.out.is_some(),
        "guarded_field_get must preserve an output"
    );
}

#[test]
fn tir_round_trip_preserves_call_async_metadata() {
    use crate::ir::{FunctionIR, OpIR};
    use crate::tir::lower_from_simple::lower_to_tir;

    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "async_call".into(),
        params: vec!["delay".into(), "result".into()],
        ops: vec![OpIR {
            kind: molt_ir::OpKind::CallAsync,
            args: Some(vec!["delay".into(), "result".into()]),
            s_value: Some("molt_async_sleep".into()),
            out: Some("future".into()),
            ..OpIR::new(molt_ir::OpKind::CallAsync)
        }],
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

    let tir_func = lower_to_tir(&func_ir);
    let round_tripped = lower_to_simple_ir(&tir_func);
    let call_op = round_tripped
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::CallAsync)
        .expect("expected call_async after TIR round-trip");

    assert_eq!(call_op.s_value.as_deref(), Some("molt_async_sleep"));
    let args = call_op.args.as_ref().expect("call_async args");
    assert_eq!(args, &vec!["delay".to_string(), "result".to_string()]);
    assert!(
        call_op.out.is_some(),
        "call_async must preserve its future output"
    );
}

#[test]
fn tir_round_trip_preserves_fused_iter_next_output_names() {
    use crate::ir::{FunctionIR, OpIR};
    use crate::tir::lower_from_simple::lower_to_tir;

    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "iter_next_names".into(),
        params: vec!["items".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::Iter,
                args: Some(vec!["items".into()]),
                out: Some("iter_obj".into()),
                ..OpIR::new(molt_ir::OpKind::Iter)
            },
            OpIR {
                kind: molt_ir::OpKind::IterNext,
                args: Some(vec!["iter_obj".into()]),
                out: Some("pair".into()),
                ..OpIR::new(molt_ir::OpKind::IterNext)
            },
            OpIR {
                kind: molt_ir::OpKind::Const,
                value: Some(1),
                out: Some("done_index".into()),
                ..OpIR::new(molt_ir::OpKind::Const)
            },
            OpIR {
                kind: molt_ir::OpKind::Index,
                args: Some(vec!["pair".into(), "done_index".into()]),
                out: Some("done_flag".into()),
                ..OpIR::new(molt_ir::OpKind::Index)
            },
            OpIR {
                kind: molt_ir::OpKind::BrIf,
                args: Some(vec!["done_flag".into()]),
                value: Some(80),
                ..OpIR::new(molt_ir::OpKind::BrIf)
            },
            OpIR {
                kind: molt_ir::OpKind::Const,
                value: Some(0),
                out: Some("value_index".into()),
                ..OpIR::new(molt_ir::OpKind::Const)
            },
            OpIR {
                kind: molt_ir::OpKind::Index,
                args: Some(vec!["pair".into(), "value_index".into()]),
                out: Some("next_value".into()),
                ..OpIR::new(molt_ir::OpKind::Index)
            },
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["next_value".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
            OpIR {
                kind: molt_ir::OpKind::Label,
                value: Some(80),
                ..OpIR::new(molt_ir::OpKind::Label)
            },
            OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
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

    let tir_func = lower_to_tir(&func_ir);
    let round_tripped = lower_to_simple_ir(&tir_func);
    let fused = round_tripped
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::IterNextUnboxed)
        .expect("expected iter_next pattern to fuse");

    assert_eq!(fused.var.as_deref(), Some("next_value"));
    assert_eq!(fused.out.as_deref(), Some("done_flag"));

    let relowered = lower_to_tir(&FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "roundtrip_iter_next_relower".into(),
        params: func_ir.params,
        ops: round_tripped,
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
    let relowered_op = relowered
        .blocks
        .values()
        .flat_map(|block| block.ops.iter())
        .find(|op| op.opcode == OpCode::IterNextUnboxed)
        .expect("round-tripped iter_next_unboxed must relower canonically");
    assert_eq!(relowered_op.operands.len(), 1);
    assert_eq!(relowered_op.results.len(), 2);
}

#[test]
fn tir_round_trip_preserves_method_guarded_field_set_sequence() {
    use crate::ir::{FunctionIR, OpIR};
    use crate::tir::passes::run_pipeline;
    use crate::tir::type_refine::refine_types;

    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "method_trace__C_f".into(),
        params: vec!["self".into()],
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::ExceptionStackEnter,
                out: Some("v88".into()),
                ..OpIR::new(molt_ir::OpKind::ExceptionStackEnter)
            },
            OpIR {
                kind: molt_ir::OpKind::ExceptionStackDepth,
                out: Some("v89".into()),
                ..OpIR::new(molt_ir::OpKind::ExceptionStackDepth)
            },
            OpIR {
                kind: molt_ir::OpKind::StoreVar,
                var: Some("self".into()),
                args: Some(vec!["self".into()]),
                ..OpIR::new(molt_ir::OpKind::StoreVar)
            },
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(3),
                col_offset: Some(8),
                end_col_offset: Some(18),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            OpIR {
                kind: molt_ir::OpKind::CheckException,
                value: Some(1),
                ..OpIR::new(molt_ir::OpKind::CheckException)
            },
            OpIR {
                kind: molt_ir::OpKind::Const,
                value: Some(1),
                out: Some("v90".into()),
                ..OpIR::new(molt_ir::OpKind::Const)
            },
            OpIR {
                kind: molt_ir::OpKind::Const,
                value: Some(3),
                out: Some("v95".into()),
                ..OpIR::new(molt_ir::OpKind::Const)
            },
            // HF-220: the guard names its class statement; no class lookup
            // feeds it.
            OpIR {
                kind: molt_ir::OpKind::GuardedFieldSet,
                args: Some(vec!["self".into(), "v95".into(), "v90".into()]),
                s_value: Some("x".into()),
                value: Some(0),
                out: Some("none".into()),
                ..OpIR::new(molt_ir::OpKind::GuardedFieldSet)
            }
            .with_cold(|cold| {
                cold.class_definition = Some("class:method_trace:C".into());
            }),
            OpIR {
                kind: molt_ir::OpKind::CheckException,
                value: Some(1),
                ..OpIR::new(molt_ir::OpKind::CheckException)
            },
            OpIR {
                kind: molt_ir::OpKind::Const,
                value: Some(0),
                out: Some("v96".into()),
                ..OpIR::new(molt_ir::OpKind::Const)
            },
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["v96".into()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
            OpIR {
                kind: molt_ir::OpKind::Label,
                value: Some(1),
                ..OpIR::new(molt_ir::OpKind::Label)
            },
            OpIR {
                kind: molt_ir::OpKind::ExceptionStackSetDepth,
                args: Some(vec!["v89".into()]),
                out: Some("none".into()),
                ..OpIR::new(molt_ir::OpKind::ExceptionStackSetDepth)
            },
            OpIR {
                kind: molt_ir::OpKind::ExceptionStackExit,
                args: Some(vec!["v88".into()]),
                out: Some("none".into()),
                ..OpIR::new(molt_ir::OpKind::ExceptionStackExit)
            },
            OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
            },
        ],
        param_types: Some(vec!["i64".into()]),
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

    let target = crate::tir::target_info::TargetInfo::native_release_fast();
    let mut tir_func = crate::tir::lower_from_simple::lower_to_tir_for_target(&func_ir, &target);
    refine_types(&mut tir_func);
    run_pipeline(&mut tir_func, &target);
    refine_types(&mut tir_func);
    let round_tripped = lower_to_simple_ir(&tir_func);

    let field_set_idx = round_tripped
        .iter()
        .position(|op| op.kind == molt_ir::OpKind::GuardedFieldSet)
        .expect("guarded_field_set must survive TIR roundtrip");

    let producer_by_out: molt_ir::deterministic_hash::HashMap<String, &OpIR> = round_tripped
        .iter()
        .filter_map(|op| op.out.as_ref().map(|out| (out.clone(), op)))
        .collect();

    let field_set = &round_tripped[field_set_idx];
    let field_set_args = field_set
        .args
        .as_ref()
        .expect("guarded_field_set must keep operands");
    assert_eq!(field_set_args.len(), 3);
    let self_value_op = producer_by_out
        .get(&field_set_args[0])
        .expect("guarded_field_set receiver must come from an op");
    assert_eq!(self_value_op.kind, molt_ir::OpKind::CopyVar);
    assert_eq!(self_value_op.var.as_deref(), Some("self"));
    let expected_version_op = producer_by_out
        .get(&field_set_args[1])
        .expect("guarded_field_set version operand must come from an op");
    assert_eq!(expected_version_op.kind, molt_ir::OpKind::Const);
    assert_eq!(expected_version_op.value, Some(3));
    let stored_value_op = producer_by_out
        .get(&field_set_args[2])
        .expect("guarded_field_set value operand must come from an op");
    assert_eq!(stored_value_op.kind, molt_ir::OpKind::Const);
    assert_eq!(stored_value_op.value, Some(1));
    assert_eq!(field_set.s_value.as_deref(), Some("x"));
    assert_eq!(field_set.value, Some(0));
    assert_eq!(
        field_set.cold().class_definition.as_deref(),
        Some("class:method_trace:C")
    );

    let set_depth_idx = round_tripped
        .iter()
        .position(|op| op.kind == molt_ir::OpKind::ExceptionStackSetDepth)
        .expect("handler cleanup must preserve exception_stack_set_depth");
    let exit_idx = round_tripped
        .iter()
        .position(|op| op.kind == molt_ir::OpKind::ExceptionStackExit)
        .expect("handler cleanup must preserve exception_stack_exit");
    let set_depth_arg = round_tripped[set_depth_idx]
        .args
        .as_ref()
        .and_then(|args| args.first())
        .expect("exception_stack_set_depth must keep its operand");
    let exit_arg = round_tripped[exit_idx]
        .args
        .as_ref()
        .and_then(|args| args.first())
        .expect("exception_stack_exit must keep its operand");
    let set_depth_arg_op = producer_by_out
        .get(set_depth_arg)
        .expect("exception_stack_set_depth must retain its saved depth producer");
    let exit_arg_op = producer_by_out
        .get(exit_arg)
        .expect("exception_stack_exit must retain its entry token producer");
    // These entry values dominate the handler. Canonical SSA keeps their
    // identities directly instead of requiring store/load transport. Check
    // the saved state actually restored, including the cleanup order.
    assert_eq!(set_depth_arg_op.kind, molt_ir::OpKind::ExceptionStackDepth);
    assert_eq!(exit_arg_op.kind, molt_ir::OpKind::ExceptionStackEnter);
    let enter_idx = round_tripped
        .iter()
        .position(|op| op.kind == molt_ir::OpKind::ExceptionStackEnter)
        .unwrap();
    let depth_idx = round_tripped
        .iter()
        .position(|op| op.kind == molt_ir::OpKind::ExceptionStackDepth)
        .unwrap();
    assert_eq!(exit_arg, round_tripped[enter_idx].out.as_ref().unwrap());
    assert_eq!(
        set_depth_arg,
        round_tripped[depth_idx].out.as_ref().unwrap()
    );
    assert!(enter_idx < depth_idx);
    assert!(depth_idx < field_set_idx);
    assert!(field_set_idx < set_depth_idx);
    assert!(set_depth_idx < exit_idx);
}

#[test]
fn guarded_load_uses_field_custody_and_preserves_its_offset() {
    use crate::ir::{FunctionIR, OpIR};
    use crate::tir::lower_from_simple::lower_to_tir;

    let source = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "guarded_load_owner".into(),
        params: vec!["obj".into()],
        ops: vec![OpIR {
            kind: molt_ir::OpKind::GuardedLoad,
            args: Some(vec!["obj".into()]),
            value: Some(24),
            out: Some("field".into()),
            ..OpIR::new(molt_ir::OpKind::GuardedLoad)
        }],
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
    let tir = lower_to_tir(&source);
    assert!(
        tir.blocks
            .values()
            .flat_map(|block| &block.ops)
            .any(|op| op.opcode == OpCode::LoadAttr)
    );
    let lowered = lower_to_simple_ir(&tir);
    let load = lowered
        .iter()
        .find(|op| op.kind == molt_ir::OpKind::GuardedLoad)
        .unwrap();
    assert_eq!(load.value, Some(24));
}
