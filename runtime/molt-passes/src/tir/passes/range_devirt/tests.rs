use crate::tir::blocks::{BlockId, LoopBreakKind, LoopRole, Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::numeric_facts::INLINE_INT47_HI;
use crate::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

use super::run;

fn make_op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode,
        operands,
        results,
        attrs: AttrDict::default(),
        source_span: None,
    }
}

fn make_call_builtin(name: &str, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    let mut attrs = AttrDict::default();
    attrs.insert("name".to_string(), AttrValue::Str(name.to_string()));

    TirOp {
        origin: Some(molt_ir::OpKind::RangeNew),
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::CallBuiltin,
        operands,
        results,
        attrs,
        source_span: None,
    }
}

fn make_const(result: ValueId, value: i64) -> TirOp {
    let mut op = make_op(OpCode::ConstInt, vec![], vec![result]);
    op.attrs.insert("value".into(), AttrValue::Int(value));
    op
}

fn build_range_for_loop(range_args: &[i64]) -> TirFunction {
    let mut func = TirFunction::new(
        "test_range".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );

    let mut range_arg_vals = Vec::new();
    let mut entry_ops = Vec::new();

    let normalized = match range_args {
        [stop] => vec![0, *stop, 1],
        [start, stop] => vec![*start, *stop, 1],
        args => args.to_vec(),
    };
    for &arg in &normalized {
        let val = func.fresh_value();
        entry_ops.push(make_const(val, arg));
        range_arg_vals.push(val);
    }

    let range_obj = func.fresh_value();
    entry_ops.push(make_call_builtin(
        "range",
        range_arg_vals.clone(),
        vec![range_obj],
    ));

    let iter_val = func.fresh_value();
    entry_ops.push(make_op(OpCode::GetIter, vec![range_obj], vec![iter_val]));

    let header_id = func.fresh_block();
    let body_id = func.fresh_block();
    let exit_id = func.fresh_block();

    {
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops = entry_ops;
        entry.terminator = Terminator::Branch {
            target: header_id,
            args: vec![],
        };
    }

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
    func.blocks.insert(header_id, header_block);
    func.loop_roles.insert(header_id, LoopRole::LoopHeader);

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
    func.blocks.insert(body_id, body_block);

    let exit_block = TirBlock {
        id: exit_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    };
    func.blocks.insert(exit_id, exit_block);
    func.loop_roles.insert(exit_id, LoopRole::LoopEnd);

    func
}

#[test]
fn devirt_range_single_arg() {
    let mut func = build_range_for_loop(&[10]);
    let stats = run(&mut func);

    assert!(
        stats.ops_removed > 0 || stats.ops_added > 0 || stats.values_changed > 0,
        "pass should have transformed the range loop"
    );

    let header_id = BlockId(1);
    let header = &func.blocks[&header_id];
    assert!(
        !header
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::IterNextUnboxed),
        "IterNextUnboxed should be replaced"
    );

    assert!(
        header.ops.iter().any(|op| op.opcode == OpCode::Lt),
        "header should have Lt comparison"
    );

    assert_eq!(header.args.len(), 1, "header should have induction var arg");
    assert_eq!(header.args[0].ty, TirType::I64);
    assert_eq!(
        func.value_types.get(&header.args[0].id),
        Some(&TirType::I64),
        "induction block arg must be mirrored into function value types"
    );
    let cmp_op = header
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::Lt)
        .expect("range devirt comparison op");
    let cmp_result = cmp_op
        .results
        .first()
        .copied()
        .expect("range devirt comparison result");
    assert_eq!(
        func.value_types.get(&cmp_result),
        Some(&TirType::Bool),
        "range comparison result must carry a bool type fact"
    );

    let entry = &func.blocks[&BlockId(0)];
    assert!(
        !entry.ops.iter().any(|op| op.opcode == OpCode::CallBuiltin),
        "CallBuiltin('range') should be removed"
    );
    assert!(
        !entry.ops.iter().any(|op| op.opcode == OpCode::GetIter),
        "GetIter should be removed"
    );

    let body_id = BlockId(2);
    let body = &func.blocks[&body_id];
    let add_count = body
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::Add)
        .count();
    assert_eq!(
        add_count, 2,
        "body should have original Add + increment Add"
    );
    let increment_op = body
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::Add && op.operands[0] == header.args[0].id)
        .expect("range increment op");
    let increment_result = increment_op
        .results
        .first()
        .copied()
        .expect("range increment result");
    assert_eq!(
        func.value_types.get(&increment_result),
        Some(&TirType::I64),
        "range increment result must carry an i64 type fact"
    );

    if let Terminator::Branch { target, args } = &body.terminator {
        assert_eq!(*target, header_id);
        assert_eq!(args.len(), 1, "back-edge should carry incremented value");
    } else {
        panic!("body should branch to header");
    }

    crate::tir::verify::verify_function(&func).expect("verification should pass");
}

#[test]
fn generic_range_lookup_is_not_the_range_new_primitive() {
    for name in ["range", "builtin_range", "molt_range"] {
        let mut func = build_range_for_loop(&[0, 10, 1]);
        let call = func
            .blocks
            .get_mut(&func.entry_block)
            .unwrap()
            .ops
            .iter_mut()
            .find(|op| op.opcode == OpCode::CallBuiltin)
            .unwrap();
        call.origin = None;
        call.attrs
            .insert("name".into(), AttrValue::Str(name.into()));
        run(&mut func);
        assert!(
            func.blocks[&func.entry_block]
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::CallBuiltin)
        );
        assert!(func.blocks.values().any(|block| {
            block
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::IterNextUnboxed)
        }));
    }
}

#[test]
fn devirt_range_two_args() {
    let mut func = build_range_for_loop(&[5, 20]);
    let stats = run(&mut func);

    assert!(
        stats.values_changed > 0,
        "pass should transform range(start, stop)"
    );

    let header = &func.blocks[&BlockId(1)];
    assert!(header.ops.iter().any(|op| op.opcode == OpCode::Lt));

    crate::tir::verify::verify_function(&func).expect("verification should pass");
}

#[test]
fn devirt_range_three_args_positive_step() {
    let mut func = build_range_for_loop(&[0, 100, 3]);
    let stats = run(&mut func);

    assert!(
        stats.values_changed > 0,
        "pass should transform range(start, stop, step)"
    );

    let header = &func.blocks[&BlockId(1)];
    assert!(header.ops.iter().any(|op| op.opcode == OpCode::Lt));

    crate::tir::verify::verify_function(&func).expect("verification should pass");
}

#[test]
fn devirt_range_three_args_negative_step() {
    let mut func = build_range_for_loop(&[10, 0, -1]);
    let stats = run(&mut func);

    assert!(
        stats.values_changed > 0,
        "pass should transform range with negative step"
    );

    let header = &func.blocks[&BlockId(1)];
    assert!(
        header.ops.iter().any(|op| op.opcode == OpCode::Gt),
        "negative step should use Gt comparison"
    );

    crate::tir::verify::verify_function(&func).expect("verification should pass");
}

#[test]
fn no_devirt_non_range_loop() {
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

    {
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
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
    func.blocks.insert(header_id, header);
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
    func.blocks.insert(body_id, body);

    let exit = TirBlock {
        id: exit_id,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    };
    func.blocks.insert(exit_id, exit);

    let stats = run(&mut func);
    assert_eq!(
        stats.ops_removed, 0,
        "non-range loop should not be transformed"
    );
    assert_eq!(stats.values_changed, 0);
}

/// The value defining the step (the third range operand) of a fixture.
fn step_operand(func: &TirFunction) -> ValueId {
    let entry = &func.blocks[&func.entry_block];
    let call = entry
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::CallBuiltin)
        .expect("range call");
    call.operands[2]
}

#[test]
fn no_devirt_without_a_nonzero_constant_step() {
    // A step computed at run time: its sign is unknown, and it may be zero.
    let mut dynamic = build_range_for_loop(&[0, 10, 1]);
    let step = step_operand(&dynamic);
    let entry = dynamic.entry_block;
    for op in &mut dynamic.blocks.get_mut(&entry).unwrap().ops {
        if op.results == [step] {
            op.opcode = OpCode::Copy;
            op.attrs.clear();
            op.origin = None;
        }
    }
    let stats = run(&mut dynamic);
    assert_eq!(stats.ops_removed, 0, "a dynamic step keeps range_new");

    // A zero step must raise range()'s ValueError, not loop forever.
    let mut zero = build_range_for_loop(&[0, 10, 0]);
    let stats = run(&mut zero);
    assert_eq!(stats.ops_removed, 0, "a zero step keeps range_new");
}

#[test]
fn no_devirt_when_the_iterator_has_another_use() {
    let mut func = build_range_for_loop(&[10]);
    let entry = func.entry_block;
    let iter_val = func.blocks[&entry]
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::GetIter)
        .expect("iterator")
        .results[0];
    let exit = func
        .blocks
        .iter()
        .find(|(_, block)| matches!(block.terminator, Terminator::Return { .. }))
        .map(|(id, _)| *id)
        .expect("exit block");
    func.blocks.get_mut(&exit).unwrap().terminator = Terminator::Return {
        values: vec![iter_val],
    };
    let stats = run(&mut func);
    assert_eq!(
        stats.ops_removed, 0,
        "an escaping iterator keeps the protocol"
    );
}

#[test]
fn devirt_preserves_loop_break_kind() {
    let mut func = build_range_for_loop(&[10]);
    run(&mut func);

    assert_eq!(
        func.loop_break_kinds.get(&BlockId(1)),
        Some(&LoopBreakKind::BreakIfFalse)
    );
}

/// `r = range(0, 10, 1); keep = (r,); it = iter(r)` with the iterator carried
/// through the header's arguments and the step in a block after the header,
/// as a fused generator body has it.
fn build_carried_range_loop() -> (TirFunction, ValueId, ValueId) {
    let mut func = TirFunction::new(
        "carried_range".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let (start, stop, step) = (func.fresh_value(), func.fresh_value(), func.fresh_value());
    let range_obj = func.fresh_value();
    let keep = func.fresh_value();
    let iter_val = func.fresh_value();
    let header = func.fresh_block();
    let stepping = func.fresh_block();
    let body = func.fresh_block();
    let exit = func.fresh_block();
    let carried = func.fresh_value();
    let (elem, done) = (func.fresh_value(), func.fresh_value());
    let alias = func.fresh_value();
    let sum = func.fresh_value();

    let entry = func.entry_block;
    let block = func.blocks.get_mut(&entry).unwrap();
    block.ops = vec![
        make_const(start, 0),
        make_const(stop, 10),
        make_const(step, 1),
        make_call_builtin("range", vec![start, stop, step], vec![range_obj]),
        make_op(OpCode::BuildTuple, vec![range_obj], vec![keep]),
        make_op(OpCode::GetIter, vec![range_obj], vec![iter_val]),
    ];
    block.terminator = Terminator::Branch {
        target: header,
        args: vec![iter_val],
    };
    func.blocks.insert(
        header,
        TirBlock {
            id: header,
            args: vec![crate::tir::values::TirValue {
                id: carried,
                ty: TirType::DynBox,
            }],
            ops: vec![],
            terminator: Terminator::Branch {
                target: stepping,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        stepping,
        TirBlock {
            id: stepping,
            args: vec![],
            ops: vec![
                make_op(OpCode::Copy, vec![carried], vec![alias]),
                make_op(OpCode::IterNextUnboxed, vec![alias], vec![elem, done]),
            ],
            terminator: Terminator::CondBranch {
                cond: done,
                then_block: exit,
                then_args: vec![],
                else_block: body,
                else_args: vec![],
            },
        },
    );
    func.blocks.insert(
        body,
        TirBlock {
            id: body,
            args: vec![],
            ops: vec![make_op(OpCode::Add, vec![elem, elem], vec![sum])],
            terminator: Terminator::Branch {
                target: header,
                args: vec![carried],
            },
        },
    );
    func.blocks.insert(
        exit,
        TirBlock {
            id: exit,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, range_obj, iter_val)
}

#[test]
fn devirt_follows_the_iterator_through_header_arguments() {
    let (mut func, range_obj, iter_val) = build_carried_range_loop();
    run(&mut func);
    crate::tir::verify::verify_function(&func).expect("devirtualized loop verifies");
    let ops: Vec<&TirOp> = func.blocks.values().flat_map(|b| &b.ops).collect();
    assert!(
        !ops.iter().any(|op| op.opcode == OpCode::IterNextUnboxed),
        "the step becomes the counter test"
    );
    let header = &func.blocks[&BlockId(1)];
    assert_eq!(header.args.len(), 2, "the header gains the counter");
    let counter = header.args[1].id;
    let test = ops
        .iter()
        .find(|op| op.opcode == OpCode::Lt)
        .expect("the counter test");
    assert_eq!(test.operands[0], counter);
    // The step's test now continues into the body while the counter is short.
    let Terminator::CondBranch {
        then_block,
        else_block,
        ..
    } = &func.blocks[&BlockId(2)].terminator
    else {
        panic!("the test branch");
    };
    assert_eq!((*then_block, *else_block), (BlockId(3), BlockId(4)));
    // A range read elsewhere keeps its object; the carried iterator keeps its
    // producer while the header still threads it.
    assert!(ops.iter().any(|op| op.results == [range_obj]));
    assert!(ops.iter().any(|op| op.results == [iter_val]));
}

#[test]
fn indexed_ranges_need_uniform_bounds_and_keep_the_index_operation() {
    for (first_bound, second_bound, stride, devirtualized) in [
        (10, 10, 1, true),
        (10, 10, 3, true),
        (10, 11, 1, false),
        (INLINE_INT47_HI, INLINE_INT47_HI, 2, false),
    ] {
        let (mut func, range, iterator) = build_carried_range_loop();
        let second_stop = func.fresh_value();
        let second_range = func.fresh_value();
        let index = func.fresh_value();
        let selected = func.fresh_value();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops[1]
            .attrs
            .insert("value".into(), AttrValue::Int(first_bound));
        entry.ops[2]
            .attrs
            .insert("value".into(), AttrValue::Int(stride));
        let mut second = entry.ops[3].clone();
        second.results = vec![second_range];
        second.operands[1] = second_stop;
        entry
            .ops
            .splice(4..4, [make_const(second_stop, second_bound), second]);
        entry.ops[6].operands = vec![range, second_range];
        let tuple = entry.ops[6].results[0];
        entry.ops.splice(
            7..7,
            [
                make_const(index, 1),
                make_op(OpCode::Index, vec![tuple, index], vec![selected]),
            ],
        );
        entry.ops[9].operands = vec![selected];

        let stats = run(&mut func);
        crate::tir::verify::verify_function(&func).expect("the indexed range loop verifies");
        assert_eq!(stats.values_changed != 0, devirtualized);
        let ops = || func.blocks.values().flat_map(|block| block.ops.iter());
        assert_eq!(
            ops().any(|op| op.opcode == OpCode::IterNextUnboxed),
            !devirtualized
        );
        assert!(ops().any(|op| op.opcode == OpCode::Index && op.operands == [tuple, index]));
        assert!(ops().any(|op| op.opcode == OpCode::GetIter && op.results == [iterator]));
    }
}

#[test]
fn no_devirt_when_a_second_step_reads_the_iterator() {
    let (mut func, _, iter_val) = build_carried_range_loop();
    let (item, done) = (func.fresh_value(), func.fresh_value());
    let entry = func.entry_block;
    func.blocks.get_mut(&entry).unwrap().ops.push(make_op(
        OpCode::IterNextUnboxed,
        vec![iter_val],
        vec![item, done],
    ));
    let stats = run(&mut func);
    assert_eq!(stats.values_changed, 0, "a shared iterator keeps its steps");
}
