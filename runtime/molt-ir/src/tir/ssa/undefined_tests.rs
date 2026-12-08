use super::tests::{op, op_args, op_args_out, op_val, op_val_out};
use super::*;

#[test]
fn exception_self_edges_transport_updated_values_at_the_transfer() {
    for kind in [
        crate::OpKind::CheckException,
        crate::OpKind::AsyncWorkPoll,
        crate::OpKind::TryStart,
    ] {
        let ops = vec![
            op_val_out(crate::OpKind::Const, 10, "x"),
            op_val(crate::OpKind::Label, 7),
            op_args_out(crate::OpKind::Add, &["x", "x"], "x"),
            op_val(kind, 7),
            // This definition is on the normal continuation only. The
            // exception backedge must carry the Add result, never this value.
            op_val_out(crate::OpKind::Const, 99, "x"),
            op_args(crate::OpKind::Ret, &["x"]),
        ];
        let cfg = CFG::build(&ops);
        let output = convert_to_ssa(&cfg, &ops);
        let loop_block = output
            .blocks
            .iter()
            .find(|block| block.ops.iter().any(|op| op.opcode == OpCode::Add))
            .expect("loop block");
        assert_eq!(loop_block.args.len(), 1, "{kind}: loop-carried x");
        let phi = loop_block.args[0].id;
        let add = loop_block
            .ops
            .iter()
            .find(|op| op.opcode == OpCode::Add)
            .unwrap();
        assert_eq!(add.operands, vec![phi, phi], "{kind}");
        let transfer = loop_block.ops.last().unwrap();
        assert_eq!(transfer.operands, add.results, "{kind}: updated backedge x");
        let entry = &output.blocks[cfg.entry];
        let initial = entry
            .ops
            .iter()
            .find(|op| op.opcode == OpCode::ConstInt)
            .unwrap()
            .results[0];
        assert!(
            matches!(&entry.terminator, Terminator::Branch { target, args }
            if *target == loop_block.id && args == &vec![initial]),
            "{kind}: initial x"
        );
        assert_ne!(
            phi, initial,
            "{kind}: first iteration cannot replace the loop phi"
        );
        assert_no_placeholder(&output);
    }
}

#[test]
fn exception_self_edge_to_entry_preserves_parameter_order_and_updated_values() {
    for kind in [
        crate::OpKind::CheckException,
        crate::OpKind::AsyncWorkPoll,
        crate::OpKind::TryStart,
        crate::OpKind::BrIf,
    ] {
        let ops = vec![
            op_val(crate::OpKind::Label, 7),
            op_args_out(crate::OpKind::Sub, &["z", "a"], "z"),
            OpIR {
                args: (kind == crate::OpKind::BrIf).then(|| vec!["a".into()]),
                ..op_val(kind, 7)
            },
            op_args(crate::OpKind::Ret, &["z"]),
        ];
        let cfg = CFG::build(&ops);
        let output = convert_to_ssa_with_params(&cfg, &ops, &["z".into(), "a".into()]);
        let entry = &output.blocks[cfg.entry];
        assert_eq!(entry.args.len(), 2, "{kind}");
        let Terminator::Branch { target, args } = &entry.terminator else {
            panic!("{kind}: invocation must enter the re-entrant source block");
        };
        let body = &output.blocks[target.0 as usize];
        assert_ne!(body.id, entry.id);
        // The internal join order is canonical, while the invocation order is
        // the authored signature (z, a). Map the edge, never infer the order.
        let incoming: HashMap<_, _> = body
            .args
            .iter()
            .zip(args)
            .map(|(arg, &value)| (arg.id, value))
            .collect();
        let sub = body.ops.iter().find(|op| op.opcode == OpCode::Sub).unwrap();
        assert_eq!(
            sub.operands
                .iter()
                // An unchanged regular-edge input can use its dominating
                // invocation definition directly; it need not acquire a phi.
                .map(|id| incoming.get(id).copied().unwrap_or(*id))
                .collect::<Vec<_>>(),
            vec![entry.args[0].id, entry.args[1].id],
            "{kind}"
        );
        let expected: Vec<_> = body
            .args
            .iter()
            .map(|arg| {
                if incoming[&arg.id] == entry.args[0].id {
                    sub.results[0]
                } else {
                    arg.id
                }
            })
            .collect();
        if kind == crate::OpKind::BrIf {
            assert!(
                matches!(&body.terminator, Terminator::CondBranch { then_block, then_args, .. }
                if *then_block == body.id && *then_args == expected),
                "{kind}"
            );
        } else {
            let transfer = body.ops.last().unwrap();
            assert_eq!(transfer.operands, expected, "{kind}");
        }
        assert_no_placeholder(&output);
    }
}

#[test]
fn reentry_local_is_seeded_by_invocation_without_expanding_the_signature() {
    for kind in [
        crate::OpKind::CheckException,
        crate::OpKind::AsyncWorkPoll,
        crate::OpKind::TryStart,
        crate::OpKind::Jump,
    ] {
        let ops = vec![
            op_val(crate::OpKind::Label, 7),
            op_args_out(crate::OpKind::Add, &["x", "x"], "x"),
            op_val(kind, 7),
            op_args(crate::OpKind::Ret, &["x"]),
        ];
        let cfg = CFG::build(&ops);
        let output = convert_to_ssa(&cfg, &ops);
        let entry = &output.blocks[cfg.entry];
        assert!(
            entry.args.is_empty(),
            "{kind}: x is not a callable parameter"
        );
        let seed = entry
            .ops
            .iter()
            .find(|op| op.opcode == OpCode::ConstNone)
            .expect("undefined invocation seed")
            .results[0];
        let Terminator::Branch { target, args } = &entry.terminator else {
            panic!("invocation branch")
        };
        assert_eq!(*args, vec![seed], "{kind}");
        let body = &output.blocks[target.0 as usize];
        assert_eq!(body.args.len(), 1);
        let add = body.ops.iter().find(|op| op.opcode == OpCode::Add).unwrap();
        assert_eq!(add.operands, vec![body.args[0].id; 2], "{kind}");
        if kind == crate::OpKind::Jump {
            assert!(
                matches!(&body.terminator, Terminator::Branch { target, args }
                if *target == body.id && *args == add.results),
                "{kind}"
            );
        } else {
            assert_eq!(body.ops.last().unwrap().operands, add.results, "{kind}");
        }
        assert_no_placeholder(&output);
    }
}

fn assert_no_placeholder(output: &SsaOutput) {
    // SSA reserves zero solely for construction and does not publish its type.
    assert!(!output.types.contains_key(&ValueId(0)));
    for block in &output.blocks {
        assert!(block.args.iter().all(|arg| arg.id != ValueId(0)));
        for op in &block.ops {
            assert!(!op.operands.contains(&ValueId(0)));
            assert!(!op.results.contains(&ValueId(0)));
        }
        block
            .terminator
            .for_each_value(|value| assert_ne!(value, ValueId(0)));
    }
}

#[test]
fn checked_entry_does_not_materialize_unused_none() {
    let ops = vec![
        OpIR {
            s_value: Some("checked_entry".into()),
            ..op(crate::OpKind::TraceEnterSlot)
        },
        op_val(crate::OpKind::CheckException, 1),
        op_val_out(crate::OpKind::Const, 3, "result"),
        op_args(crate::OpKind::Ret, &["result"]),
        op_val(crate::OpKind::Label, 1),
        op(crate::OpKind::RetVoid),
    ];
    let cfg = CFG::build(&ops);
    let output = convert_to_ssa(&cfg, &ops);
    let entry = &output.blocks[cfg.entry];
    assert_eq!(entry.ops[0].origin, Some(crate::OpKind::TraceEnterSlot));
    assert_eq!(entry.ops[1].opcode, OpCode::CheckException);
    assert!(
        output
            .blocks
            .iter()
            .flat_map(|block| &block.ops)
            .all(|op| op.opcode != OpCode::ConstNone)
    );
    assert_no_placeholder(&output);
}

#[test]
fn checked_entry_keeps_later_missing_uses_in_the_success_continuation() {
    let ops = vec![
        OpIR {
            s_value: Some("checked_entry".into()),
            ..op(crate::OpKind::TraceEnterSlot)
        },
        op_val(crate::OpKind::CheckException, 1),
        op_args_out(crate::OpKind::Add, &["missing", "missing"], "sum"),
        op_args(crate::OpKind::Ret, &["sum"]),
        op_val(crate::OpKind::Label, 1),
        op(crate::OpKind::RetVoid),
        op_val(crate::OpKind::Label, 2),
        op_val_out(crate::OpKind::Const, 4, "missing"),
        op(crate::OpKind::RetVoid),
    ];
    let cfg = CFG::build(&ops);
    let output = convert_to_ssa(&cfg, &ops);
    let entry = &output.blocks[cfg.entry];
    assert_eq!(entry.ops[0].origin, Some(crate::OpKind::TraceEnterSlot));
    assert_eq!(entry.ops[1].opcode, OpCode::CheckException);
    assert!(entry.ops.iter().all(|op| op.opcode != OpCode::ConstNone));
    let continuation = output
        .blocks
        .iter()
        .find(|block| block.ops.iter().any(|op| op.opcode == OpCode::Add))
        .expect("success continuation");
    assert_ne!(continuation.id, entry.id);
    assert_eq!(continuation.ops[0].opcode, OpCode::ConstNone);
    assert_eq!(continuation.ops[1].opcode, OpCode::Add);
    assert_eq!(
        continuation.ops[1].operands,
        vec![continuation.ops[0].results[0]; 2]
    );
    assert_no_placeholder(&output);
}

#[test]
fn later_exception_edge_materializes_its_missing_environment_locally() {
    let ops = vec![
        OpIR {
            s_value: Some("checked_entry".into()),
            ..op(crate::OpKind::TraceEnterSlot)
        },
        op_val(crate::OpKind::CheckException, 1),
        op_val(crate::OpKind::CheckException, 3),
        op(crate::OpKind::RetVoid),
        op_val(crate::OpKind::Label, 1),
        op(crate::OpKind::RetVoid),
        op_val(crate::OpKind::Label, 3),
        op_args(crate::OpKind::Ret, &["missing"]),
        op_val(crate::OpKind::Label, 4),
        op_val_out(crate::OpKind::Const, 4, "missing"),
        op(crate::OpKind::RetVoid),
    ];
    let cfg = CFG::build(&ops);
    let output = convert_to_ssa(&cfg, &ops);
    assert!(
        output.blocks[cfg.entry]
            .ops
            .iter()
            .all(|op| op.opcode != OpCode::ConstNone)
    );
    let block = output
        .blocks
        .iter()
        .find(|block| {
            block
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::CheckException && !op.operands.is_empty())
        })
        .expect("exception edge with a missing handler argument");
    let check_index = block
        .ops
        .iter()
        .position(|op| op.opcode == OpCode::CheckException)
        .unwrap();
    assert!(check_index > 0);
    let definition = &block.ops[check_index - 1];
    assert_eq!(definition.opcode, OpCode::ConstNone);
    assert_eq!(block.ops[check_index].operands, definition.results);
    assert_no_placeholder(&output);
}

#[test]
fn transfer_family_keeps_point_specific_handler_values_and_join_arguments() {
    for kind in [
        crate::OpKind::CheckException,
        crate::OpKind::AsyncWorkPoll,
        crate::OpKind::TryStart,
    ] {
        let ops = vec![
            op_val_out(crate::OpKind::Const, 1, "x"),
            op_val(kind, 100),
            op_val_out(crate::OpKind::Const, 2, "x"),
            op_val(kind, 100),
            op_val_out(crate::OpKind::Const, 3, "x"),
            op_val(crate::OpKind::Jump, 200),
            op_val(crate::OpKind::Label, 100),
            op_val(crate::OpKind::Jump, 200),
            op_val(crate::OpKind::Label, 200),
            op_args(crate::OpKind::Ret, &["x"]),
        ];
        let cfg = CFG::build(&ops);
        let bid_at = |index| {
            cfg.blocks
                .iter()
                .position(|block| block.start_op <= index && index < block.end_op)
                .unwrap()
        };
        let first = bid_at(1);
        let second = bid_at(3);
        let success = bid_at(4);
        let handler = bid_at(6);
        let join = bid_at(8);
        let mut context = SsaContext::new("transfer_snapshots", &cfg, &ops, &[]);
        context.run(false);
        assert_ne!(first, second, "{kind}: distinct transfer program points");
        assert_ne!(
            second, success,
            "{kind}: definitions follow the later transfer"
        );
        assert_eq!(
            context.aug_dominance.immediate_dominator(handler),
            Some(first),
            "{kind}: later definitions must not dominate the handler"
        );
        assert_eq!(
            context.aug_dominance.immediate_dominator(join),
            Some(first),
            "{kind}: the join can be reached through the early handler"
        );
        let output = context.into_output();
        let handler_block = &output.blocks[handler];
        let join_block = &output.blocks[join];
        assert_eq!(handler_block.args.len(), 1, "{kind}: handler environment");
        assert_eq!(join_block.args.len(), 1, "{kind}: normal/exception merge");
        for (bid, expected_literal) in [(first, 1), (second, 2)] {
            let block = &output.blocks[bid];
            let definition = block
                .ops
                .iter()
                .find(|op| {
                    op.opcode == OpCode::ConstInt
                        && op.attrs.get("value") == Some(&AttrValue::Int(expected_literal))
                })
                .expect("definition preceding this transfer");
            let transfer = block.ops.last().expect("transfer ends block");
            assert!(crate::tir::dominators::is_exception_transfer_edge(
                transfer.opcode
            ));
            assert_eq!(
                transfer.operands, definition.results,
                "{kind}: handler receives the definition at this transfer, not a later one"
            );
        }
        let normal_definition = output.blocks[success]
            .ops
            .iter()
            .find(|op| op.opcode == OpCode::ConstInt)
            .unwrap()
            .results[0];
        assert!(matches!(&output.blocks[success].terminator,
            Terminator::Branch { target, args }
                if *target == join_block.id && args == &[normal_definition]));
        assert!(matches!(&handler_block.terminator,
            Terminator::Branch { target, args }
                if *target == join_block.id && args == &[handler_block.args[0].id]));
        assert!(matches!(&join_block.terminator,
            Terminator::Return { values } if values == &[join_block.args[0].id]));
        assert!(
            output
                .blocks
                .iter()
                .flat_map(|block| &block.ops)
                .all(|op| op.opcode != OpCode::ConstNone)
        );
        assert_no_placeholder(&output);
    }
}

#[test]
fn missing_operands_and_return_share_only_their_local_definition() {
    let ops = vec![
        op_val_out(crate::OpKind::Const, 3, "seed"),
        op_args_out(crate::OpKind::Add, &["missing", "missing"], "sum"),
        op_args(crate::OpKind::Ret, &["missing"]),
        op_val(crate::OpKind::Label, 8),
        op_val_out(crate::OpKind::Const, 4, "missing"),
        op(crate::OpKind::RetVoid),
    ];
    let cfg = CFG::build(&ops);
    let output = convert_to_ssa(&cfg, &ops);
    let entry = &output.blocks[cfg.entry];
    assert_eq!(entry.ops[0].opcode, OpCode::ConstInt);
    assert_eq!(entry.ops[1].opcode, OpCode::ConstNone);
    let undef = entry.ops[1].results[0];
    assert_eq!(entry.ops[2].operands, vec![undef, undef]);
    assert!(matches!(&entry.terminator, Terminator::Return { values } if values == &[undef]));
    assert_no_placeholder(&output);
}

#[test]
fn disconnected_return_materializes_in_its_own_block() {
    let ops = vec![
        op_val_out(crate::OpKind::Const, 3, "missing"),
        op(crate::OpKind::RetVoid),
        op_val(crate::OpKind::Label, 7),
        op_args(crate::OpKind::Ret, &["missing"]),
    ];
    let cfg = CFG::build(&ops);
    let output = convert_to_ssa(&cfg, &ops);
    assert!(
        output.blocks[cfg.entry]
            .ops
            .iter()
            .all(|op| op.opcode != OpCode::ConstNone)
    );
    let disconnected = output
        .blocks
        .iter()
        .find(|block| block.id != BlockId(cfg.entry as u32))
        .expect("disconnected root");
    assert_eq!(disconnected.ops.len(), 1);
    assert_eq!(disconnected.ops[0].opcode, OpCode::ConstNone);
    let undef = disconnected.ops[0].results[0];
    assert!(
        matches!(&disconnected.terminator, Terminator::Return { values } if values == &[undef])
    );
    assert_no_placeholder(&output);
}

#[test]
fn complete_and_dead_phi_edges_do_not_materialize_none() {
    for used in [false, true] {
        let mut ops = vec![
            op_val_out(crate::OpKind::Const, 1, "condition"),
            op_args(crate::OpKind::If, &["condition"]),
            op_val_out(crate::OpKind::Const, 3, "x"),
        ];
        if used {
            ops.extend([
                op(crate::OpKind::Else),
                op_val_out(crate::OpKind::Const, 4, "x"),
            ]);
        }
        ops.push(op(crate::OpKind::EndIf));
        ops.push(if used {
            op_args(crate::OpKind::Ret, &["x"])
        } else {
            op(crate::OpKind::RetVoid)
        });
        let cfg = CFG::build(&ops);
        let output = convert_to_ssa(&cfg, &ops);
        assert!(
            output
                .blocks
                .iter()
                .flat_map(|block| &block.ops)
                .all(|op| op.opcode != OpCode::ConstNone)
        );
        assert_no_placeholder(&output);
    }
}

#[test]
fn undefined_materialization_covers_every_terminator_value_projection() {
    let ops = [];
    let cfg = CFG::build(&ops);
    let mut context = SsaContext::new("terminators", &cfg, &ops, &[]);
    let undef = context.fresh_value();
    let target = BlockId(99);
    let terms = vec![
        Terminator::Branch {
            target,
            args: vec![undef],
        },
        Terminator::CondBranch {
            cond: undef,
            then_block: target,
            then_args: vec![undef],
            else_block: target,
            else_args: vec![undef],
        },
        Terminator::Switch {
            value: undef,
            cases: vec![(1, target, vec![undef])],
            default: target,
            default_args: vec![undef],
        },
        Terminator::StateDispatch {
            cases: vec![(1, target, vec![undef])],
            default: target,
            default_args: vec![undef],
        },
        Terminator::Return {
            values: vec![undef],
        },
        Terminator::Unreachable,
    ];
    let mut blocks: Vec<_> = terms
        .into_iter()
        .enumerate()
        .map(|(id, terminator)| TirBlock {
            id: BlockId(id as u32),
            args: vec![],
            ops: vec![],
            terminator,
        })
        .collect();
    context.materialize_undefined_uses(&mut blocks, undef);
    let mut definitions = HashSet::default();
    for block in &blocks[..5] {
        assert_eq!(block.ops.len(), 1);
        let value = block.ops[0].results[0];
        assert!(
            definitions.insert(value),
            "each disconnected root owns its definition"
        );
        block
            .terminator
            .for_each_value(|operand| assert_eq!(operand, value));
    }
    assert!(blocks[5].ops.is_empty());
    assert!(!context.value_types.contains_key(&undef));
}

#[test]
fn repeated_definition_and_alias_pushes_restore_the_dominating_value_for_siblings() {
    for repetitions in [1, 64] {
        let mut ops = vec![
            op_val_out(crate::OpKind::Const, 17, "x"),
            op_args(crate::OpKind::If, &["condition"]),
        ];
        let mut last_store = 0;
        for index in 0..repetitions {
            ops.push(op_val_out(crate::OpKind::Const, 100 + index, "fresh"));
            last_store = ops.len();
            ops.push(OpIR {
                var: Some("x".into()),
                // Both a duplicate name and a distinct binding snapshot must
                // pop exactly as often as the shared definition visitor pushes.
                out: Some(if index % 2 == 0 { "x" } else { "snapshot" }.into()),
                ..op_args(crate::OpKind::StoreVar, &["fresh"])
            });
        }
        let left_definition = ops.len();
        ops.push(op_val_out(crate::OpKind::Const, 53, "left_only"));
        ops.push(op(crate::OpKind::Else));
        let sibling_read = ops.len();
        ops.push(op_args_out(
            crate::OpKind::IdentityAlias,
            &["x"],
            "observed",
        ));
        ops.push(op(crate::OpKind::EndIf));
        let join_read = ops.len();
        ops.push(op_args_out(
            crate::OpKind::TupleNew,
            &["x", "left_only"],
            "pair",
        ));
        ops.push(op_args(crate::OpKind::Ret, &["pair"]));
        let cfg = CFG::build(&ops);
        let output = convert_to_ssa_with_params(&cfg, &ops, &["condition".into()]);
        let at = |source| {
            output
                .blocks
                .iter()
                .flat_map(|block| &block.ops)
                .find(|op| op.source_op_index() == Some(source))
                .unwrap()
        };
        let original = at(0).results[0];
        let changed = at(last_store).results[0];
        let left = at(left_definition).results[0];
        assert_eq!(at(sibling_read).operands, vec![original]);
        let join = output
            .blocks
            .iter()
            .find(|block| {
                block
                    .ops
                    .iter()
                    .any(|op| op.source_op_index() == Some(join_read))
            })
            .unwrap();
        let pair = at(join_read);
        let x_position = join
            .args
            .iter()
            .position(|arg| arg.id == pair.operands[0])
            .unwrap();
        let left_position = join
            .args
            .iter()
            .position(|arg| arg.id == pair.operands[1])
            .unwrap();
        let mut incoming = Vec::new();
        for block in &output.blocks {
            block.terminator.for_each_edge(|target, args| {
                if target == join.id {
                    incoming.push((args[x_position], args[left_position]));
                }
            });
        }
        assert_eq!(incoming.len(), 2);
        assert!(
            incoming.contains(&(changed, left)),
            "the then edge retains its final bindings"
        );
        let missing = incoming.iter().find(|(x, _)| *x == original).unwrap().1;
        assert!(
            output
                .blocks
                .iter()
                .flat_map(|block| &block.ops)
                .any(|op| { op.opcode == OpCode::ConstNone && op.results == [missing] }),
            "the else edge has no reaching definition of left_only"
        );
        assert_no_placeholder(&output);
    }
}

#[test]
fn disconnected_exception_transfers_use_their_own_cfg_target_environment() {
    for kind in [
        crate::OpKind::CheckException,
        crate::OpKind::AsyncWorkPoll,
        crate::OpKind::TryStart,
    ] {
        let ops = vec![
            op(crate::OpKind::RetVoid),
            op_val_out(crate::OpKind::Const, 13, "x"),
            op_val(kind, 7),
            op_val_out(crate::OpKind::Const, 29, "y"),
            op_val(kind, 8),
            op(crate::OpKind::RetVoid),
            op_val(crate::OpKind::Label, 7),
            op_args(crate::OpKind::Ret, &["x"]),
            op_val(crate::OpKind::StateLabel, 8),
            op_args(crate::OpKind::Ret, &["y"]),
        ];
        let cfg = CFG::build(&ops);
        let output = convert_to_ssa(&cfg, &ops);
        assert!(matches!(
            output.blocks[0].terminator,
            Terminator::Return { .. }
        ));
        for (literal, label) in [(13, 7), (29, 8)] {
            let block = output
                .blocks
                .iter()
                .find(|block| {
                    block.ops.iter().any(|op| {
                        op.opcode == OpCode::ConstInt
                            && op.attrs.get("value") == Some(&AttrValue::Int(literal))
                    })
                })
                .expect("disconnected transfer source");
            let definition = block
                .ops
                .iter()
                .find(|op| {
                    op.opcode == OpCode::ConstInt
                        && op.attrs.get("value") == Some(&AttrValue::Int(literal))
                })
                .unwrap();
            let transfer = block.ops.last().unwrap();
            assert!(crate::tir::dominators::is_exception_transfer_edge(
                transfer.opcode
            ));
            assert_eq!(transfer.attrs.get("value"), Some(&AttrValue::Int(label)));
            assert_eq!(
                transfer.operands, definition.results,
                "{kind}: label {label}"
            );
        }
        assert_no_placeholder(&output);
    }
}

#[test]
fn low_level_ssa_uses_cfg_duplicate_label_resolution_for_handler_arguments() {
    let ops = vec![
        op_val_out(crate::OpKind::Const, 11, "x"),
        op_val_out(crate::OpKind::Const, 22, "y"),
        op_val(crate::OpKind::CheckException, 7),
        op(crate::OpKind::RetVoid),
        op_val(crate::OpKind::Label, 7),
        op_args(crate::OpKind::Ret, &["x"]),
        op_val(crate::OpKind::StateLabel, 7),
        op_args(crate::OpKind::Ret, &["y"]),
    ];
    // Normal control-flow admission rejects duplicate labels. This direct API
    // check prevents SSA from disagreeing with the CFG it was explicitly given.
    let cfg = CFG::build(&ops);
    let output = convert_to_ssa(&cfg, &ops);
    let entry = &output.blocks[cfg.entry];
    let y = entry
        .ops
        .iter()
        .find(|op| {
            op.opcode == OpCode::ConstInt && op.attrs.get("value") == Some(&AttrValue::Int(22))
        })
        .unwrap()
        .results[0];
    let transfer = entry.ops.last().unwrap();
    assert_eq!(transfer.opcode, OpCode::CheckException);
    assert!(
        transfer.operands.is_empty(),
        "dominating y needs no handler copy"
    );
    let handler = cfg.exception_target(cfg.entry).unwrap();
    assert!(
        matches!(&output.blocks[handler].terminator,
        Terminator::Return { values } if values == &[y]),
        "the CFG-selected duplicate label must still return y, never x"
    );
    assert_no_placeholder(&output);
}

#[test]
fn dominating_handler_bindings_keep_the_final_value_before_the_transfer() {
    for kind in [
        crate::OpKind::CheckException,
        crate::OpKind::AsyncWorkPoll,
        crate::OpKind::TryStart,
    ] {
        for redefine in [false, true] {
            let mut ops = vec![op_val_out(crate::OpKind::Const, 11, "x")];
            if redefine {
                ops.push(op_val_out(crate::OpKind::Const, 22, "x"));
            }
            ops.extend([
                op_val(kind, 70),
                op(crate::OpKind::RetVoid),
                op_val(crate::OpKind::Label, 70),
                op_args(crate::OpKind::Print, &["x"]),
                op_val(kind, 80),
                op(crate::OpKind::RetVoid),
                op_val(crate::OpKind::Label, 80),
                op_args(crate::OpKind::Ret, &["x"]),
            ]);
            let cfg = CFG::build(&ops);
            let output = convert_to_ssa(&cfg, &ops);
            let entry = &output.blocks[cfg.entry];
            let expected = entry
                .ops
                .iter()
                .rev()
                .find(|op| op.opcode == OpCode::ConstInt)
                .unwrap()
                .results[0];
            assert_eq!(entry.ops.last().unwrap().operands, Vec::<ValueId>::new());
            assert!(
                output.blocks.iter().all(|block| block.args.is_empty()),
                "{kind}: the handler chain must retain its dominating binding"
            );
            let print = output
                .blocks
                .iter()
                .flat_map(|block| &block.ops)
                .find(|op| {
                    op.source_op_index()
                        .is_some_and(|index| ops[index].kind == crate::OpKind::Print)
                })
                .unwrap();
            assert_eq!(print.operands, vec![expected]);
            assert!(output.blocks.iter().any(|block| matches!(&block.terminator,
                Terminator::Return { values } if values == &[expected])));
            assert_no_placeholder(&output);
        }
    }
}

#[test]
fn definition_after_transfer_cannot_supply_the_earlier_handler() {
    for kind in [
        crate::OpKind::CheckException,
        crate::OpKind::AsyncWorkPoll,
        crate::OpKind::TryStart,
    ] {
        let ops = vec![
            op_val(kind, 70),
            op_val_out(crate::OpKind::Const, 42, "later"),
            op_args(crate::OpKind::Ret, &["later"]),
            op_val(crate::OpKind::Label, 70),
            op_args(crate::OpKind::Ret, &["later"]),
        ];
        let cfg = CFG::build(&ops);
        let output = convert_to_ssa(&cfg, &ops);
        let entry = &output.blocks[cfg.entry];
        let missing = entry
            .ops
            .iter()
            .find(|op| op.opcode == OpCode::ConstNone)
            .expect("the early edge needs a local undefined value")
            .results[0];
        assert_eq!(entry.ops.last().unwrap().operands, vec![missing]);
        let handler = cfg.exception_target(cfg.entry).unwrap();
        assert_eq!(output.blocks[handler].args.len(), 1);
        assert_no_placeholder(&output);
    }
}

#[test]
fn resume_keeps_entry_parameter_direct_but_not_first_entry_only_definition() {
    let ops = vec![
        OpIR {
            ..op(crate::OpKind::StateSwitch)
        }
        .with_cold(|cold| {
            cold.state_targets = Some(vec![(1, 70)]);
        }),
        op_val_out(crate::OpKind::Const, 42, "first_entry"),
        op(crate::OpKind::RetVoid),
        op_val(crate::OpKind::StateLabel, 70),
        op_args(crate::OpKind::Print, &["frame", "first_entry"]),
        op_args(crate::OpKind::Ret, &["frame"]),
    ];
    let cfg = CFG::build(&ops);
    let output = convert_to_ssa_with_params(&cfg, &ops, &["frame".into()]);
    let entry = &output.blocks[cfg.entry];
    assert_eq!(entry.args.len(), 1);
    let frame = entry.args[0].id;
    let Terminator::StateDispatch { cases, .. } = &entry.terminator else {
        panic!("canonical saved-state dispatch");
    };
    assert_eq!(cases.len(), 1);
    let (_, target, incoming) = &cases[0];
    let resume = &output.blocks[target.0 as usize];
    assert_eq!(
        resume.args.len(),
        1,
        "only first-entry-only value needs transport"
    );
    let missing = entry
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::ConstNone)
        .expect("dispatch bypasses first-entry definition")
        .results[0];
    assert_eq!(incoming.as_slice(), &[missing]);
    let print = resume
        .ops
        .iter()
        .find(|op| {
            op.source_op_index()
                .is_some_and(|index| ops[index].kind == crate::OpKind::Print)
        })
        .unwrap();
    assert_eq!(print.operands, vec![frame, resume.args[0].id]);
    assert!(matches!(&resume.terminator, Terminator::Return { values } if values == &[frame]));
    assert_no_placeholder(&output);
}
