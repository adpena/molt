use crate::tir::op_kinds_generated::ProofKind;
use molt_ir::deterministic_hash::HashMap;

use crate::tir::blocks::{Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::{TirValue, ValueId};

use super::run;

fn konst(result: ValueId, value: i64) -> TirOp {
    let mut op = TirOp::new(OpCode::ConstInt, vec![], vec![result]);
    op.attrs.insert("value".into(), AttrValue::Int(value));
    op
}

struct Fixture {
    func: TirFunction,
    items: Vec<ValueId>,
    acc0: ValueId,
}

/// `acc = 0; for x in (items...): [if x == brk: break]; acc = acc + x;
/// return acc`. The exit returns the header's carried `acc` directly, so a
/// `break` makes the exit a join the unroll must repair.
fn tuple_loop(values: &[i64], break_at: Option<i64>) -> Fixture {
    let mut func = TirFunction::new(
        "tuple_loop".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let mut entry_ops = Vec::new();
    let items: Vec<ValueId> = values
        .iter()
        .map(|&value| {
            let item = func.fresh_value();
            entry_ops.push(konst(item, value));
            item
        })
        .collect();
    let tuple = func.fresh_value();
    entry_ops.push(TirOp::new(OpCode::BuildTuple, items.clone(), vec![tuple]));
    let iterator = func.fresh_value();
    entry_ops.push(TirOp::new(OpCode::GetIter, vec![tuple], vec![iterator]));
    let acc0 = func.fresh_value();
    entry_ops.push(konst(acc0, 0));

    let header = func.fresh_block();
    let body = func.fresh_block();
    let exit = func.fresh_block();
    let acc = func.fresh_value();
    let item = func.fresh_value();
    let done = func.fresh_value();
    let sum = func.fresh_value();

    let entry = func.entry_block;
    let block = func.blocks.get_mut(&entry).unwrap();
    block.ops = entry_ops;
    block.terminator = Terminator::Branch {
        target: header,
        args: vec![acc0],
    };
    func.blocks.insert(
        header,
        TirBlock {
            id: header,
            args: vec![TirValue {
                id: acc,
                ty: TirType::DynBox,
            }],
            ops: vec![TirOp::new(
                OpCode::IterNextUnboxed,
                vec![iterator],
                vec![item, done],
            )],
            terminator: Terminator::CondBranch {
                cond: done,
                then_block: exit,
                then_args: vec![],
                else_block: body,
                else_args: vec![],
            },
        },
    );
    let add_block = match break_at {
        None => body,
        Some(value) => {
            let add_block = func.fresh_block();
            let limit = func.fresh_value();
            let hit = func.fresh_value();
            func.blocks.insert(
                body,
                TirBlock {
                    id: body,
                    args: vec![],
                    ops: vec![
                        konst(limit, value),
                        TirOp::new(OpCode::Eq, vec![item, limit], vec![hit]),
                    ],
                    terminator: Terminator::CondBranch {
                        cond: hit,
                        then_block: exit,
                        then_args: vec![],
                        else_block: add_block,
                        else_args: vec![],
                    },
                },
            );
            add_block
        }
    };
    func.blocks.insert(
        add_block,
        TirBlock {
            id: add_block,
            args: vec![],
            ops: vec![TirOp::new(OpCode::Add, vec![acc, item], vec![sum])],
            terminator: Terminator::Branch {
                target: header,
                args: vec![sum],
            },
        },
    );
    func.blocks.insert(
        exit,
        TirBlock {
            id: exit,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Return { values: vec![acc] },
        },
    );
    Fixture { func, items, acc0 }
}

fn producers(func: &TirFunction) -> HashMap<ValueId, TirOp> {
    func.blocks
        .values()
        .flat_map(|block| &block.ops)
        .flat_map(|op| op.results.iter().map(move |&r| (r, op.clone())))
        .collect()
}

/// The one value each block argument receives, where one edge enters.
fn single_inputs(func: &TirFunction) -> HashMap<ValueId, ValueId> {
    let mut inputs: HashMap<ValueId, Vec<ValueId>> = HashMap::default();
    for block in func.blocks.values() {
        block.terminator.for_each_edge(|target, args| {
            for (param, &arg) in func.blocks[&target].args.iter().zip(args) {
                inputs.entry(param.id).or_default().push(arg);
            }
        });
    }
    inputs
        .into_iter()
        .filter_map(|(param, args)| (args.len() == 1).then(|| (param, args[0])))
        .collect()
}

/// Through copies and single-input block arguments to the first other
/// producer.
fn source(func: &TirFunction, defs: &HashMap<ValueId, TirOp>, mut value: ValueId) -> ValueId {
    let inputs = single_inputs(func);
    loop {
        if let Some(op) = defs.get(&value)
            && op.opcode == OpCode::Copy
            && op.operands.len() == 1
        {
            value = op.operands[0];
        } else if let Some(op) = defs.get(&value)
            && op.opcode == OpCode::UnpackSequence
            && let Some(position) = op.results.iter().position(|&r| r == value)
            && let Some(tuple) = defs.get(&op.operands[0])
            && tuple.opcode == OpCode::BuildTuple
        {
            value = tuple.operands[position];
        } else if let Some(&input) = inputs.get(&value) {
            value = input;
        } else {
            return value;
        }
    }
}

fn count(func: &TirFunction, opcode: OpCode) -> usize {
    func.blocks
        .values()
        .flat_map(|block| &block.ops)
        .filter(|op| op.opcode == opcode)
        .count()
}

/// The chain of adds the returned value accumulates, oldest first, as the
/// items each one adds.
fn accumulated(func: &TirFunction, start: ValueId) -> Vec<ValueId> {
    let defs = producers(func);
    let ret = func
        .blocks
        .values()
        .find_map(|block| match &block.terminator {
            Terminator::Return { values } => Some(values[0]),
            _ => None,
        })
        .expect("a return");
    // The return reads a value no join in this fixture merges.
    let mut chain = Vec::new();
    let mut value = source(func, &defs, ret);
    while value != start {
        let op = defs.get(&value).expect("an add");
        assert_eq!(op.opcode, OpCode::Add);
        chain.push(source(func, &defs, op.operands[1]));
        value = source(func, &defs, op.operands[0]);
    }
    chain.reverse();
    chain
}

#[test]
fn a_tuple_loop_runs_one_copy_per_item_in_order() {
    let Fixture {
        mut func,
        items,
        acc0,
    } = tuple_loop(&[10, 20, 30], None);
    let stats = run(&mut func);
    assert!(stats.ops_added > 0, "the loop unrolls");
    crate::tir::verify::verify_function(&func).expect("unrolled body verifies");
    assert_eq!(count(&func, OpCode::IterNextUnboxed), 0, "no step remains");
    assert_eq!(
        accumulated(&func, acc0),
        items,
        "each copy adds its own item, in tuple order"
    );
    let loops =
        <crate::tir::analysis::LoopForest as crate::tir::analysis::Analysis>::compute(&func);
    assert!(loops.headers.is_empty(), "the tuple loop is gone");
}

#[test]
fn a_break_reaches_the_exit_from_every_copy() {
    let Fixture { mut func, .. } = tuple_loop(&[10, 20, 30], Some(20));
    let stats = run(&mut func);
    assert!(stats.ops_added > 0, "the loop unrolls");
    crate::tir::verify::verify_function(&func).expect("joins repaired");
    assert_eq!(count(&func, OpCode::IterNextUnboxed), 0);
    // Each of the three item copies keeps its own `x == 20` test.
    assert_eq!(count(&func, OpCode::Eq), 3);
    // The exit merges the carried sum from each break and from the end.
    let exit_joins = func
        .blocks
        .values()
        .filter(|block| matches!(block.terminator, Terminator::Return { .. }))
        .map(|block| block.args.len())
        .sum::<usize>();
    assert_eq!(exit_joins, 1, "one join carries the sum into the exit");
}

#[test]
fn a_long_tuple_keeps_its_loop() {
    let Fixture { mut func, .. } = tuple_loop(&[1, 2, 3, 4, 5], None);
    let before = crate::tir::printer::print_function(&func);
    run(&mut func);
    assert_eq!(crate::tir::printer::print_function(&func), before);
}

#[test]
fn a_second_reader_of_the_iterator_keeps_the_loop() {
    let Fixture { mut func, .. } = tuple_loop(&[1, 2], None);
    let entry = func.entry_block;
    let iterator = func.blocks[&entry]
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::GetIter)
        .expect("iterator")
        .results[0];
    let (item, done) = (func.fresh_value(), func.fresh_value());
    let block = func.blocks.get_mut(&entry).unwrap();
    block.ops.push(TirOp::new(
        OpCode::IterNextUnboxed,
        vec![iterator],
        vec![item, done],
    ));
    let before = crate::tir::printer::print_function(&func);
    run(&mut func);
    assert_eq!(
        crate::tir::printer::print_function(&func),
        before,
        "a step before the loop advances the iterator the loop reads"
    );
}

/// A tuple read from memory is not built here: its items are unknown.
#[test]
fn a_tuple_the_function_does_not_build_keeps_its_loop() {
    let Fixture { mut func, .. } = tuple_loop(&[1, 2], None);
    let entry = func.entry_block;
    let block = func.blocks.get_mut(&entry).unwrap();
    for op in &mut block.ops {
        if op.opcode == OpCode::BuildTuple {
            op.opcode = OpCode::Index;
            op.operands.truncate(2);
        }
    }
    let before = crate::tir::printer::print_function(&func);
    run(&mut func);
    assert_eq!(crate::tir::printer::print_function(&func), before);
}

#[test]
fn each_copy_reads_its_item_from_an_unpack_of_the_live_tuple() {
    // A tuple builder absorbs its items' references: a copy must take its
    // item from the tuple while the tuple lives, never from the builder's
    // operand after the tuple may be gone.
    let Fixture { mut func, .. } = tuple_loop(&[10, 20], None);
    run(&mut func);
    crate::tir::verify::verify_function(&func).expect("unrolled body verifies");
    let unpacks: Vec<&TirOp> = func
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .filter(|op| op.opcode == OpCode::UnpackSequence)
        .collect();
    assert_eq!(unpacks.len(), 1);
    assert_eq!(unpacks[0].results.len(), 2);
    assert!(unpacks[0].has_proof(ProofKind::Nothrow));
    let copies_of_items = func
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .filter(|op| op.opcode == OpCode::Copy && op.operands.len() == 1)
        .filter(|op| unpacks[0].results.contains(&op.operands[0]))
        .count();
    assert_eq!(copies_of_items, 2, "each item copy reads an unpack result");
}
