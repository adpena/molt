use molt_ir::tir::op_routing::{ContainerType, OpRouting};

use super::run;
use super::transform::make_const_int;
use crate::tir::blocks::{BlockId, LoopBreakKind, LoopRole, Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

fn make_op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    TirOp::new(opcode, operands, results)
}

fn make_op_with_container(
    opcode: OpCode,
    operands: Vec<ValueId>,
    results: Vec<ValueId>,
    container_type: ContainerType,
) -> TirOp {
    TirOp::new(opcode, operands, results).with_routing(OpRouting {
        container_type: Some(container_type),
        ..OpRouting::EMPTY
    })
}

/// Build a function matching `for x in some_list: body_op(x)`.
///
/// TIR layout:
///   bb0 (entry): BuildList(...), GetIter(list), Branch -> bb1
///   bb1 (header): IterNextUnboxed(iter) -> (elem, done), CondBranch(done, bb3, bb2)
///   bb2 (body): some_op(elem), Branch -> bb1
///   bb3 (exit): Return
fn build_list_for_loop(use_build_list: bool) -> TirFunction {
    let mut func = TirFunction::new(
        "test_list_iter".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );

    let list_val = func.fresh_value();
    let iter_val = func.fresh_value();

    let mut entry_ops = Vec::new();

    if use_build_list {
        // Create list via BuildList.
        let elem_a = func.fresh_value();
        let elem_b = func.fresh_value();
        entry_ops.push(make_const_int(elem_a, 1));
        entry_ops.push(make_const_int(elem_b, 2));
        entry_ops.push(make_op(
            OpCode::BuildList,
            vec![elem_a, elem_b],
            vec![list_val],
        ));
    } else {
        // A named zero-argument call is canonical. Its container annotation
        // remains the fact under test; admission needs no fabricated operand.
        entry_ops.push(
            TirOp::new(OpCode::CallBuiltin, vec![], vec![list_val])
                .with_name(func.intern_name("get_data"))
                .with_routing(OpRouting {
                    container_type: Some(ContainerType::List),
                    ..OpRouting::EMPTY
                }),
        );
    }

    entry_ops.push(make_op(OpCode::GetIter, vec![list_val], vec![iter_val]));

    let header_id = func.fresh_block();
    let body_id = func.fresh_block();
    let exit_id = func.fresh_block();

    // Patch entry block.
    {
        let entry = func.block_mut(func.entry_block);
        entry.ops = entry_ops;
        entry.terminator = Terminator::Branch {
            target: header_id,
            args: vec![],
        };
    }

    // Header block: IterNextUnboxed.
    let elem_val = func.fresh_value();
    let done_val = func.fresh_value();

    let header_block = TirBlock {
        id: header_id,
        args: vec![],
        ops: vec![make_op(
            OpCode::IterNextUnboxed,
            vec![iter_val],
            vec![elem_val, done_val],
        )],
        terminator: Terminator::CondBranch {
            cond: done_val,
            then_block: exit_id,
            then_args: vec![],
            else_block: body_id,
            else_args: vec![],
        },
    };
    func.insert_block(header_block);
    func.loop_roles.insert(header_id, LoopRole::LoopHeader);

    // Body block: use elem, branch back.
    let body_result = func.fresh_value();
    let body_block = TirBlock {
        id: body_id,
        args: vec![],
        ops: vec![make_op(
            OpCode::Add,
            vec![elem_val, elem_val],
            vec![body_result],
        )],
        terminator: Terminator::Branch {
            target: header_id,
            args: vec![],
        },
    };
    func.insert_block(body_block);

    // Exit block.
    let exit_block = TirBlock {
        id: exit_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    };
    func.insert_block(exit_block);
    func.loop_roles.insert(exit_id, LoopRole::LoopEnd);

    func
}

#[test]
fn devirt_list_from_build_list() {
    let mut func = build_list_for_loop(true);
    let stats = run(&mut func);

    // Should have transformed.
    assert!(
        stats.ops_added > 0 || stats.values_changed > 0,
        "pass should have transformed the list loop"
    );

    // Header should no longer contain IterNextUnboxed.
    let header_id = BlockId(1);
    let header = func.block(header_id);
    assert!(
        !header
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::IterNextUnboxed),
        "IterNextUnboxed should be replaced"
    );

    // Header should contain Lt comparison.
    assert!(
        header.ops.iter().any(|op| op.opcode == OpCode::Lt),
        "header should have Lt comparison"
    );

    // Header should have a block argument (index variable).
    assert_eq!(header.args.len(), 1, "header should have index var arg");
    assert_eq!(header.args[0].ty, TirType::I64);
    assert_eq!(
        func.value_types.get(&header.args[0].id),
        Some(&TirType::I64),
        "index block arg must be mirrored into function value types"
    );
    let cmp_result = header
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::Lt)
        .and_then(|op| op.results.first())
        .copied()
        .expect("list devirt comparison result");
    assert_eq!(
        func.value_types.get(&cmp_result),
        Some(&TirType::Bool),
        "list-loop comparison result must carry a bool type fact"
    );

    // Entry block should not have GetIter.
    let entry = &func.block(BlockId(0));
    assert!(
        !entry.ops.iter().any(|op| op.opcode == OpCode::GetIter),
        "GetIter should be replaced with len"
    );

    // Entry block should use the existing backend-supported length primitive.
    assert!(
        entry
            .ops
            .iter()
            .any(|op| { op.opcode == OpCode::Copy && op.length_argument().is_some() }),
        "entry should have the len primitive"
    );

    // Body block should have Index op at position 0.
    let body_id = BlockId(2);
    let body = func.block(body_id);
    assert_eq!(
        body.ops[0].opcode,
        OpCode::Index,
        "body should start with Index op"
    );

    // Body should have Add for the index increment.
    let add_count = body
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::Add)
        .count();
    assert_eq!(
        add_count, 2,
        "body should have original Add + increment Add"
    );
    let increment_result = body
        .ops
        .iter()
        .rev()
        .find(|op| op.opcode == OpCode::Add)
        .and_then(|op| op.results.first())
        .copied()
        .expect("list index increment result");
    assert_eq!(
        func.value_types.get(&increment_result),
        Some(&TirType::I64),
        "list index increment result must carry an i64 type fact"
    );

    // The body's branch back to header should carry the next index value.
    if let Terminator::Branch { target, args } = &body.terminator {
        assert_eq!(*target, header_id);
        assert_eq!(args.len(), 1, "back-edge should carry incremented value");
    } else {
        panic!("body should branch to header");
    }

    // Verify function passes TIR verification.
    crate::tir::verify::verify_function(&func).expect("verification should pass");
}

#[test]
fn no_devirt_from_container_type_only() {
    let mut func = build_list_for_loop(false);
    let stats = run(&mut func);

    assert_eq!(
        stats.values_changed, 0,
        "transport-only container_type=list must not prove list iteration"
    );
    assert!(
        func.block(BlockId(1))
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::IterNextUnboxed),
        "transport-only list metadata must leave iterator protocol intact"
    );

    crate::tir::verify::verify_function(&func).expect("verification should pass");
}

#[test]
fn devirt_list_from_function_value_type() {
    let mut func = build_list_for_loop(false);
    func.value_types
        .insert(ValueId(0), TirType::List(Box::new(TirType::DynBox)));
    let stats = run(&mut func);

    assert!(
        stats.values_changed > 0,
        "function-owned TirType::List fact should transform list loop"
    );

    let header = &func.block(BlockId(1));
    let cmp_op = header
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::Lt)
        .expect("typed-list devirt should synthesize Lt compare");
    let cmp_result = cmp_op
        .results
        .first()
        .copied()
        .expect("list compare result");
    assert_eq!(
        func.value_types.get(&cmp_result),
        Some(&TirType::Bool),
        "list compare result must carry a bool type fact"
    );
    let entry = func.block(func.entry_block);
    assert!(
        entry
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::Copy && op.length_argument().is_some()),
        "typed-list devirt should synthesize the len primitive"
    );
    let body = &func.block(BlockId(2));
    let index_op = body
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::Index)
        .expect("typed-list devirt should synthesize Index");
    assert_eq!(
        index_op.routing().container_type,
        Some(ContainerType::List),
        "synthesized Index should carry semantic list metadata derived from the typed proof"
    );
    let increment_op = body
        .ops
        .iter()
        .rev()
        .find(|op| op.opcode == OpCode::Add)
        .expect("typed-list devirt should synthesize index increment");
    let increment_result = increment_op
        .results
        .first()
        .copied()
        .expect("list increment result");
    assert_eq!(
        func.value_types.get(&increment_result),
        Some(&TirType::I64),
        "list increment result must carry an i64 type fact"
    );

    crate::tir::verify::verify_function(&func).expect("verification should pass");
}

#[test]
fn no_devirt_from_get_iter_container_type_only() {
    // Transport-only container_type on the GetIter op itself is not proof.
    let mut func = TirFunction::new(
        "test".into(),
        vec![TirType::DynBox],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );

    let param = ValueId(0);
    let iter_val = func.fresh_value();

    let header_id = func.fresh_block();
    let body_id = func.fresh_block();
    let exit_id = func.fresh_block();

    // Entry: GetIter with container_type="list" on param (not BuildList).
    {
        let entry = func.block_mut(func.entry_block);
        entry.ops = vec![make_op_with_container(
            OpCode::GetIter,
            vec![param],
            vec![iter_val],
            ContainerType::List,
        )];
        entry.terminator = Terminator::Branch {
            target: header_id,
            args: vec![],
        };
    }

    let elem_val = func.fresh_value();
    let done_val = func.fresh_value();
    let header = TirBlock {
        id: header_id,
        args: vec![],
        ops: vec![make_op(
            OpCode::IterNextUnboxed,
            vec![iter_val],
            vec![elem_val, done_val],
        )],
        terminator: Terminator::CondBranch {
            cond: done_val,
            then_block: exit_id,
            then_args: vec![],
            else_block: body_id,
            else_args: vec![],
        },
    };
    func.insert_block(header);
    func.loop_roles.insert(header_id, LoopRole::LoopHeader);

    let body = TirBlock {
        id: body_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Branch {
            target: header_id,
            args: vec![],
        },
    };
    func.insert_block(body);

    let exit = TirBlock {
        id: exit_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    };
    func.insert_block(exit);
    func.loop_roles.insert(exit_id, LoopRole::LoopEnd);

    let stats = run(&mut func);
    assert_eq!(
        stats.values_changed, 0,
        "GetIter container_type=list must not prove list iteration"
    );
    assert!(
        func.block(header_id)
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::IterNextUnboxed),
        "transport-only GetIter metadata must leave iterator protocol intact"
    );
}

#[test]
fn devirt_list_from_typed_param() {
    let mut func = TirFunction::new(
        "test".into(),
        vec![TirType::List(Box::new(TirType::DynBox))],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );

    let param = ValueId(0);
    let iter_val = func.fresh_value();

    let header_id = func.fresh_block();
    let body_id = func.fresh_block();
    let exit_id = func.fresh_block();

    {
        let entry = func.block_mut(func.entry_block);
        entry.ops = vec![make_op(OpCode::GetIter, vec![param], vec![iter_val])];
        entry.terminator = Terminator::Branch {
            target: header_id,
            args: vec![],
        };
    }

    let elem_val = func.fresh_value();
    let done_val = func.fresh_value();
    let header = TirBlock {
        id: header_id,
        args: vec![],
        ops: vec![make_op(
            OpCode::IterNextUnboxed,
            vec![iter_val],
            vec![elem_val, done_val],
        )],
        terminator: Terminator::CondBranch {
            cond: done_val,
            then_block: exit_id,
            then_args: vec![],
            else_block: body_id,
            else_args: vec![],
        },
    };
    func.insert_block(header);
    func.loop_roles.insert(header_id, LoopRole::LoopHeader);

    let body = TirBlock {
        id: body_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Branch {
            target: header_id,
            args: vec![],
        },
    };
    func.insert_block(body);

    let exit = TirBlock {
        id: exit_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    };
    func.insert_block(exit);
    func.loop_roles.insert(exit_id, LoopRole::LoopEnd);

    let stats = run(&mut func);
    assert!(
        stats.values_changed > 0,
        "typed list parameter should devirtualize without container_type metadata"
    );

    crate::tir::verify::verify_function(&func).expect("verification should pass");
}

#[test]
fn no_devirt_non_list_loop() {
    // A loop with GetIter on a non-list source should not be transformed.
    let mut func = TirFunction::new(
        "test".into(),
        vec![TirType::DynBox],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );

    let param = ValueId(0);
    let iter_val = func.fresh_value();

    let header_id = func.fresh_block();
    let body_id = func.fresh_block();
    let exit_id = func.fresh_block();

    // Entry: GetIter on parameter (not list, no container_type).
    {
        let entry = func.block_mut(func.entry_block);
        entry.ops = vec![make_op(OpCode::GetIter, vec![param], vec![iter_val])];
        entry.terminator = Terminator::Branch {
            target: header_id,
            args: vec![],
        };
    }

    let elem_val = func.fresh_value();
    let done_val = func.fresh_value();
    let header = TirBlock {
        id: header_id,
        args: vec![],
        ops: vec![make_op(
            OpCode::IterNextUnboxed,
            vec![iter_val],
            vec![elem_val, done_val],
        )],
        terminator: Terminator::CondBranch {
            cond: done_val,
            then_block: exit_id,
            then_args: vec![],
            else_block: body_id,
            else_args: vec![],
        },
    };
    func.insert_block(header);
    func.loop_roles.insert(header_id, LoopRole::LoopHeader);

    let body = TirBlock {
        id: body_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Branch {
            target: header_id,
            args: vec![],
        },
    };
    func.insert_block(body);

    let exit = TirBlock {
        id: exit_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    };
    func.insert_block(exit);

    let stats = run(&mut func);
    assert_eq!(
        stats.ops_removed, 0,
        "non-list loop should not be transformed"
    );
    assert_eq!(stats.values_changed, 0);
}

#[test]
fn devirt_preserves_loop_break_kind() {
    let mut func = build_list_for_loop(true);
    run(&mut func);

    // After devirt, the loop should have BreakIfFalse.
    assert_eq!(
        func.loop_break_kinds.get(&BlockId(1)),
        Some(&LoopBreakKind::BreakIfFalse)
    );
}

#[test]
fn no_devirt_dict_with_container_type() {
    // A loop with GetIter on a dict should not be transformed.
    let mut func = TirFunction::new(
        "test".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );

    let dict_val = func.fresh_value();
    let iter_val = func.fresh_value();

    let header_id = func.fresh_block();
    let body_id = func.fresh_block();
    let exit_id = func.fresh_block();

    {
        let entry = func.block_mut(func.entry_block);
        entry.ops = vec![
            make_op(OpCode::BuildDict, vec![], vec![dict_val]),
            make_op_with_container(
                OpCode::GetIter,
                vec![dict_val],
                vec![iter_val],
                ContainerType::Dict,
            ),
        ];
        entry.terminator = Terminator::Branch {
            target: header_id,
            args: vec![],
        };
    }

    let elem_val = func.fresh_value();
    let done_val = func.fresh_value();
    let header = TirBlock {
        id: header_id,
        args: vec![],
        ops: vec![make_op(
            OpCode::IterNextUnboxed,
            vec![iter_val],
            vec![elem_val, done_val],
        )],
        terminator: Terminator::CondBranch {
            cond: done_val,
            then_block: exit_id,
            then_args: vec![],
            else_block: body_id,
            else_args: vec![],
        },
    };
    func.insert_block(header);
    func.loop_roles.insert(header_id, LoopRole::LoopHeader);

    let body = TirBlock {
        id: body_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Branch {
            target: header_id,
            args: vec![],
        },
    };
    func.insert_block(body);

    let exit = TirBlock {
        id: exit_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    };
    func.insert_block(exit);

    let stats = run(&mut func);
    assert_eq!(
        stats.values_changed, 0,
        "dict loop should not be transformed"
    );
}

#[test]
fn devirt_list_repeat_mul_build_list() {
    // `for x in [True] * n` should be devirtualized.
    // Source: Mul(BuildList([True]), n) — recognized as a list via
    // list-source inference tracing through Mul to BuildList.
    let mut func = TirFunction::new(
        "test_mul_list".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );

    let true_val = func.fresh_value();
    let list_1 = func.fresh_value();
    let n = func.fresh_value();
    let is_prime = func.fresh_value();
    let iter_val = func.fresh_value();

    let header_id = func.fresh_block();
    let body_id = func.fresh_block();
    let exit_id = func.fresh_block();

    {
        let entry = func.block_mut(func.entry_block);
        entry.ops = vec![
            make_const_int(true_val, 1),
            make_op(OpCode::BuildList, vec![true_val], vec![list_1]),
            make_const_int(n, 100),
            make_op(OpCode::Mul, vec![list_1, n], vec![is_prime]),
            make_op(OpCode::GetIter, vec![is_prime], vec![iter_val]),
        ];
        entry.terminator = Terminator::Branch {
            target: header_id,
            args: vec![],
        };
    }

    let elem_val = func.fresh_value();
    let done_val = func.fresh_value();
    let header = TirBlock {
        id: header_id,
        args: vec![],
        ops: vec![make_op(
            OpCode::IterNextUnboxed,
            vec![iter_val],
            vec![elem_val, done_val],
        )],
        terminator: Terminator::CondBranch {
            cond: done_val,
            then_block: exit_id,
            then_args: vec![],
            else_block: body_id,
            else_args: vec![],
        },
    };
    func.insert_block(header);
    func.loop_roles.insert(header_id, LoopRole::LoopHeader);

    let body = TirBlock {
        id: body_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Branch {
            target: header_id,
            args: vec![],
        },
    };
    func.insert_block(body);

    let exit = TirBlock {
        id: exit_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    };
    func.insert_block(exit);
    func.loop_roles.insert(exit_id, LoopRole::LoopEnd);

    let stats = run(&mut func);
    assert!(
        stats.values_changed > 0,
        "Mul(BuildList, count) should be recognized as a list for iter_devirt"
    );

    // The body should now contain an Index op with container_type="list".
    let body_block = func.block(body_id);
    let index_op = body_block.ops.iter().find(|op| op.opcode == OpCode::Index);
    assert!(index_op.is_some(), "Body must contain synthesized Index op");
    let idx_op = index_op.unwrap();
    assert_eq!(
        idx_op.routing().container_type,
        Some(ContainerType::List),
        "Synthesized Index must carry container_type=list"
    );

    crate::tir::verify::verify_function(&func).expect("verification should pass");
}

#[test]
fn list_source_walk_handles_cycles_and_right_operand_producers() {
    use super::source::infer_list_container_type;

    let mut func = TirFunction::new(
        "source_cycles".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let list = func.fresh_value();
    let count = func.fresh_value();
    let a = func.fresh_value();
    let b = func.fresh_value();
    let add = func.fresh_value();
    let malformed_mul = func.fresh_value();
    let entry = func.entry_block;
    func.block_mut(entry).ops = vec![
        make_op(OpCode::BuildList, vec![], vec![list]),
        make_const_int(count, 2),
        // Inference must stop the cycle on the left, then discover the list on
        // the right. These deliberately cyclic definitions exercise its guard.
        make_op(OpCode::Mul, vec![b, count], vec![a]),
        make_op(OpCode::Mul, vec![a, list], vec![b]),
        make_op(OpCode::Add, vec![list, list], vec![add]),
        make_op(OpCode::Mul, vec![list, count, count], vec![malformed_mul]),
    ];

    assert_eq!(
        infer_list_container_type(&func, a, &[entry]),
        Some(ContainerType::List)
    );
    assert_eq!(infer_list_container_type(&func, add, &[entry]), None);
    assert_eq!(
        infer_list_container_type(&func, malformed_mul, &[entry]),
        None
    );

    func.block_mut(entry).ops[3].operands[1] = count;
    assert_eq!(infer_list_container_type(&func, a, &[entry]), None);

    // A function-owned type fact takes precedence even for an opaque producer.
    func.value_types
        .insert(add, TirType::List(Box::new(TirType::DynBox)));
    assert_eq!(
        infer_list_container_type(&func, add, &[entry]),
        Some(ContainerType::List)
    );
}

#[test]
fn hundred_thousand_repeat_operands_fit_two_mib_stack() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            use super::source::infer_list_container_type;

            const TERMS: usize = 100_000;
            let mut func = TirFunction::new(
                "long_list_repeat".into(),
                vec![],
                TirType::None,
                molt_ir::FunctionReturnAbi::Void,
            );
            let list = func.fresh_value();
            let count = func.fresh_value();
            let mut ops = Vec::with_capacity(TERMS + 2);
            ops.push(make_op(OpCode::BuildList, vec![], vec![list]));
            ops.push(make_const_int(count, 1));
            let mut value = list;
            for _ in 0..TERMS {
                let result = func.fresh_value();
                ops.push(make_op(OpCode::Mul, vec![value, count], vec![result]));
                value = result;
            }
            let entry = func.entry_block;
            func.block_mut(entry).ops = ops;
            assert_eq!(
                infer_list_container_type(&func, value, &[entry]),
                Some(ContainerType::List)
            );

            // The same depth with no list producer must finish conservatively.
            func.block_mut(entry).ops[0] = make_const_int(list, 0);
            assert_eq!(infer_list_container_type(&func, value, &[entry]), None);
        })
        .expect("spawn 2 MiB iterator-source thread")
        .join()
        .expect("iterator-source walk must not depend on operand-chain depth");
}

#[test]
fn dump_fixture_texts() {
    let text = |f: &TirFunction| {
        crate::tir::serialize::print_function_text(f, &Default::default())
            .unwrap()
            .replace('\n', " ")
    };
    let mut writer = build_list_for_loop(true);
    let list = writer
        .block(writer.entry_block)
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::BuildList)
        .map(|op| op.results[0])
        .unwrap();
    let elem = writer.block(BlockId(1)).ops[0].results[0];
    let appended = writer.fresh_value();
    writer.block_mut(BlockId(2)).ops[0] =
        TirOp::new(OpCode::Copy, vec![list, elem], vec![appended])
            .with_origin(molt_ir::OpKind::ListAppend);
    for (name, mut f) in [
        ("iter_list_loop", build_list_for_loop(true)),
        ("iter_typed_loop", build_list_for_loop(false)),
        ("iter_length_writer", writer),
    ] {
        println!("FIXTURE> {name} {}", text(&f));
        let fired = run(&mut f).total_changes() > 0;
        println!("AFTER> {name} {fired} {}", text(&f));
    }
}
