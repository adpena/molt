use super::*;
use crate::tir::analysis::AnalysisManager;
use crate::tir::blocks::{Terminator, TirBlock};
use crate::tir::op_kinds_generated::ProofKind;
use crate::tir::passes::frame_home_placement::{self, Bindings};
use molt_ir::ExecutionContextPolicy;

const HANDLER_LABEL: i64 = 9;

fn op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    TirOp::new(opcode, operands, results)
}

fn copy(kind: OpKind, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    let mut op = op(OpCode::Copy, operands, results);
    op.origin = Some(kind);
    op
}

fn home_store(value: ValueId, slot: i64) -> TirOp {
    let mut op = copy(OpKind::FrameHomeStore, vec![value], vec![]);
    op.payload = molt_ir::tir::ops::OpPayload::FrameHome(slot);
    op
}

fn check() -> TirOp {
    op(OpCode::CheckException, vec![], vec![]).with_exception_label(HANDLER_LABEL)
}

fn poll() -> TirOp {
    let mut op = check();
    op.mark_async_work_poll();
    op
}

fn const_int(value: i64, result: ValueId) -> TirOp {
    TirOp::const_int(value, result)
}

fn field_store(object: ValueId, value: ValueId, offset: i64) -> TirOp {
    let mut op = op(OpCode::StoreAttr, vec![object, value], vec![]);
    op.origin = Some(OpKind::Store);
    op.payload = molt_ir::tir::ops::OpPayload::FieldOffset(offset);
    op.mark_proof(ProofKind::Nothrow);
    op.mark_proof(ProofKind::CallbackFree);
    op
}

fn quiet_allocation(
    names: &mut molt_ir::tir::names::TirNameInterner,
    class: ValueId,
    result: ValueId,
) -> TirOp {
    let mut op = op(OpCode::ObjectAllocPlanned, vec![class], vec![result]);
    op.payload = molt_ir::tir::ops::OpPayload::AllocationSize(24);
    op.set_routing(molt_ir::tir::op_routing::OpRouting {
        class_definition: Some(molt_ir::tir::op_routing::ClassDefinition::intern(
            "class:m:Point",
            names,
        )),
        ..Default::default()
    });
    op.mark_proof(ProofKind::ReleaseUnobservable);
    op
}

fn block(id: u32, args: Vec<TirValue>, ops: Vec<TirOp>, terminator: Terminator) -> TirBlock {
    TirBlock {
        id: BlockId(id),
        args,
        ops,
        terminator,
    }
}

/// `while True: p = Point(); p.x = 7; <poll>` with `p` in home slot 1:
///
/// ```text
/// bb0: trace_enter_slot; check; %5 = class; br bb1(%1 = 0)
/// bb1(%2): %3 = true; cond_br %3, bb2, bb4
/// bb2: %10 = alloc %5; check; store %10.x = %11; home[1] = %10; poll; br bb1
/// ```
fn point_loop(extra: Vec<TirOp>) -> TirFunction {
    let mut func = TirFunction::new(
        "f".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    func.execution_context = ExecutionContextPolicy::Local;
    func.next_value = 100;
    func.next_block = 10;
    func.value_types.insert(ValueId(2), TirType::I64);
    func.value_types.insert(ValueId(10), TirType::DynBox);
    func.value_types.insert(ValueId(11), TirType::I64);
    let entry = func.block_mut(BlockId(0));
    entry.ops = vec![
        copy(OpKind::TraceEnterSlot, vec![], vec![]),
        check(),
        const_int(0, ValueId(1)),
        op(OpCode::ConstNone, vec![], vec![ValueId(5)]),
    ];
    entry.terminator = Terminator::Branch {
        target: BlockId(1),
        args: vec![ValueId(1)],
    };
    let condition = TirOp::const_bool(true, ValueId(3));
    func.insert_block(block(
        1,
        vec![TirValue {
            id: ValueId(2),
            ty: TirType::I64,
        }],
        vec![condition],
        Terminator::CondBranch {
            cond: ValueId(3),
            then_block: BlockId(2),
            then_args: vec![],
            else_block: BlockId(4),
            else_args: vec![],
        },
    ));
    let mut body = vec![
        // A planned allocation is fixed-size: it raises nothing, so no
        // check follows it.
        quiet_allocation(func.names_mut(), ValueId(5), ValueId(10)),
        const_int(7, ValueId(11)),
        field_store(ValueId(10), ValueId(11), 0),
        home_store(ValueId(10), 1),
    ];
    body.extend(extra);
    body.push(poll());
    func.insert_block(block(
        2,
        vec![],
        body,
        Terminator::Branch {
            target: BlockId(1),
            args: vec![ValueId(2)],
        },
    ));
    for id in [4, 9] {
        func.insert_block(block(
            id,
            vec![],
            vec![copy(OpKind::TraceExit, vec![], vec![])],
            Terminator::Return { values: vec![] },
        ));
    }
    func.label_id_map.insert(9, HANDLER_LABEL);
    func
}

/// Owned placement, then this pass, as the drop phase runs them.
fn place_and_virtualize(func: &mut TirFunction) -> PassStats {
    frame_home_placement::run(
        &Default::default(),
        func,
        &mut AnalysisManager::new(),
        true,
        Bindings::Owned,
    );
    run(&Default::default(), func)
}

fn allocations(func: &TirFunction, bid: BlockId) -> usize {
    func.block(bid)
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::ObjectAllocPlanned)
        .count()
}

#[test]
fn an_object_whose_writes_are_all_cold_is_allocated_only_where_written() {
    let mut func = point_loop(vec![]);
    let stats = place_and_virtualize(&mut func);
    assert!(stats.ops_removed > 0, "{stats:?}");
    // The loop's normal path allocates and stores nothing.
    assert_eq!(allocations(&func, BlockId(2)), 0);
    assert!(
        !func
            .block(BlockId(2))
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::StoreAttr)
    );
    // Every allocation left sits right before the home write it feeds, with
    // its field stored first and no check: a fixed allocation raises nothing.
    let mut materialized = 0;
    for block in func.blocks() {
        for (index, op) in block.ops.iter().enumerate() {
            if op.opcode != OpCode::ObjectAllocPlanned {
                continue;
            }
            materialized += 1;
            let object = op.results[0];
            let store = &block.ops[index + 1];
            assert_eq!(store.plain_typed_slot_store(), Some((object, 0)));
            assert!(
                store.has_proof(ProofKind::Nothrow) && store.has_proof(ProofKind::CallbackFree)
            );
            let write = &block.ops[index + 2];
            assert!(frame_home_placement::is_home_store(write));
            assert_eq!(write.operands, vec![object]);
        }
    }
    assert!(
        materialized > 0,
        "the poll's cold path materializes the object"
    );
    // Only writes read the object, so the header carries the field and raw
    // flags (the materialized flag among them), not the object.
    let header = &func.block(BlockId(1));
    assert!(
        header.args.iter().all(|arg| arg.ty != TirType::DynBox),
        "{:?}",
        header.args
    );
    // The exit's write materializes only when the last iteration's poll did
    // not publish the object already.
    let exit_writes: Vec<&TirBlock> = func
        .blocks()
        .filter(|block| {
            matches!(&block.terminator, Terminator::CondBranch { cond, .. }
                if header.args.iter().any(|arg| arg.id == *cond && arg.ty == TirType::Bool))
        })
        .collect();
    assert!(!exit_writes.is_empty());
}

/// A call reads the object: it is built right before the call, once per
/// iteration, as the eager allocation was.
#[test]
fn an_object_passed_to_a_call_is_built_for_the_call() {
    let call = op(OpCode::Call, vec![ValueId(10)], vec![ValueId(12)]);
    let mut func = point_loop(vec![call]);
    place_and_virtualize(&mut func);
    assert_eq!(allocations(&func, BlockId(2)), 1);
    let body = &func.block(BlockId(2)).ops;
    let call = body
        .iter()
        .position(|op| op.opcode == OpCode::Call)
        .expect("the call");
    let object = body[call].operands[0];
    let built = body
        .iter()
        .position(|op| op.opcode == OpCode::ObjectAllocPlanned)
        .expect("the allocation");
    assert!(built < call, "{body:?}");
    assert_eq!(
        body[built].results[0], object,
        "the call reads the built object"
    );
}

#[test]
fn an_unquiet_class_stays_on_the_heap() {
    let mut func = point_loop(vec![]);
    func.block_mut(BlockId(2)).ops[0].clear_proof(ProofKind::ReleaseUnobservable);
    let (stats, declined) = run_recording(&mut func);
    assert_eq!(stats.ops_removed, 0);
    assert_eq!(allocations(&func, BlockId(2)), 1);
    // The refusal names the lost fact, so a report can say why.
    assert_eq!(
        declined,
        [DeclinedSite {
            site: (BlockId(2), 0),
            refusal: EscapeRefusal::NotQuiet,
        }]
    );
    assert!(
        declined[0]
            .refusal
            .to_string()
            .contains("ReleaseUnobservable")
    );
}

/// `p = Point(); p.x = 7` then home writes on the given blocks of
///
/// ```text
/// bb0: %5 = class; %10 = alloc %5; check; store %10.x = %11; cond_br %3, bb1, bb2
/// bb1: <writes 1>; br bb3
/// bb2: <writes 2>; br bb3
/// bb3: <writes 3>; return
/// ```
fn diamond(writes: [Vec<TirOp>; 3]) -> TirFunction {
    let mut func = TirFunction::new(
        "f".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    func.execution_context = ExecutionContextPolicy::Local;
    func.next_value = 100;
    func.next_block = 10;
    func.value_types.insert(ValueId(10), TirType::DynBox);
    func.value_types.insert(ValueId(11), TirType::I64);
    let condition = TirOp::const_bool(true, ValueId(3));
    let allocation = quiet_allocation(func.names_mut(), ValueId(5), ValueId(10));
    let entry = func.block_mut(BlockId(0));
    entry.ops = vec![
        copy(OpKind::TraceEnterSlot, vec![], vec![]),
        condition,
        op(OpCode::ConstNone, vec![], vec![ValueId(5)]),
        allocation,
        const_int(7, ValueId(11)),
        field_store(ValueId(10), ValueId(11), 0),
    ];
    entry.terminator = Terminator::CondBranch {
        cond: ValueId(3),
        then_block: BlockId(1),
        then_args: vec![],
        else_block: BlockId(2),
        else_args: vec![],
    };
    let [first, second, last] = writes;
    for (id, ops) in [(1, first), (2, second)] {
        func.insert_block(block(
            id,
            vec![],
            ops,
            Terminator::Branch {
                target: BlockId(3),
                args: vec![],
            },
        ));
    }
    let mut tail = last;
    tail.push(copy(OpKind::TraceExit, vec![], vec![]));
    func.insert_block(block(
        3,
        vec![],
        tail,
        Terminator::Return { values: vec![] },
    ));
    func.insert_block(block(
        9,
        vec![],
        vec![copy(OpKind::TraceExit, vec![], vec![])],
        Terminator::Return { values: vec![] },
    ));
    func.label_id_map.insert(9, HANDLER_LABEL);
    func
}

fn home_writes(func: &TirFunction) -> Vec<(BlockId, ValueId)> {
    func.blocks()
        .flat_map(|block| {
            block
                .ops
                .iter()
                .filter(|op| frame_home_placement::is_home_store(op))
                .map(move |op| (block.id, op.operands[0]))
        })
        .collect()
}

fn all_allocations(func: &TirFunction) -> Vec<(BlockId, ValueId)> {
    func.blocks()
        .flat_map(|block| {
            block
                .ops
                .iter()
                .filter(|op| op.opcode == OpCode::ObjectAllocPlanned)
                .map(move |op| (block.id, op.results[0]))
        })
        .collect()
}

#[test]
fn a_write_after_a_publication_reuses_the_published_object() {
    // bb1 publishes the object; bb3 writes it again on that path.
    let mut func = diamond([vec![home_store(ValueId(10), 1)], vec![], vec![]]);
    func.block_mut(BlockId(1))
        .ops
        .push(home_store(ValueId(10), 1));
    let stats = run(&Default::default(), &mut func);
    assert!(stats.ops_removed > 0, "{stats:?}");
    let allocations = all_allocations(&func);
    assert_eq!(allocations.len(), 1, "one object per path");
    let (bid, object) = allocations[0];
    assert_eq!(bid, BlockId(1));
    // The slot already holds the object: the second write goes.
    assert_eq!(home_writes(&func), vec![(BlockId(1), object)]);
}

#[test]
fn a_reused_object_written_to_two_slots_stays_on_the_heap() {
    // `q = p` after `p` was published: the slot of `q` does not hold it.
    let mut func = diamond([
        vec![home_store(ValueId(10), 1), home_store(ValueId(10), 2)],
        vec![],
        vec![],
    ]);
    let stats = run(&Default::default(), &mut func);
    assert_eq!(stats.ops_removed, 0, "{stats:?}");
    assert_eq!(all_allocations(&func), vec![(BlockId(0), ValueId(10))]);
}

#[test]
fn a_write_after_its_slot_held_another_value_writes_the_object_again() {
    let mut other = home_store(ValueId(5), 1);
    other.operands = vec![ValueId(5)];
    let mut func = diamond([
        vec![home_store(ValueId(10), 1), other],
        vec![],
        vec![home_store(ValueId(10), 1)],
    ]);
    let stats = run(&Default::default(), &mut func);
    assert!(stats.ops_removed > 0, "{stats:?}");
    // bb1 builds the object; bb3 builds it only on bb2's path and writes
    // bb1's object again, since its slot was rewritten.
    let built = all_allocations(&func);
    assert_eq!(built.len(), 2, "{built:?}");
    let first = built
        .iter()
        .find(|(bid, _)| *bid == BlockId(1))
        .expect("bb1 builds the object")
        .1;
    let merge = &func.block(BlockId(3));
    let [carried] = merge.args.as_slice() else {
        panic!("bb3 carries the object: {:?}", merge.args);
    };
    let Terminator::Branch { args, .. } = &func.block(BlockId(1)).terminator else {
        panic!("bb1 branches to the merge");
    };
    assert_eq!(args, &vec![first]);
    let rewrites: Vec<ValueId> = home_writes(&func)
        .into_iter()
        .filter(|(bid, _)| *bid != BlockId(1))
        .map(|(_, value)| value)
        .collect();
    assert!(
        rewrites.contains(&carried.id),
        "the stale slot gets the carried object again: {rewrites:?}"
    );
}

/// The merge block's guard chain: `%n = is %carried, None; cond_br %n,
/// ^make, ^join(%carried)`. Returns (make block, join block).
fn is_none_split(func: &TirFunction, bid: BlockId, carried: ValueId) -> (BlockId, BlockId) {
    let block = func.block(bid);
    let test = block.ops.last().expect("the guard's test");
    assert_eq!(test.opcode, OpCode::Is, "{:?}", block.ops);
    assert_eq!(test.operands[0], carried);
    let none = test.operands[1];
    let entry = &func.block(func.entry_block).ops;
    assert!(
        entry
            .iter()
            .any(|op| op.opcode == OpCode::ConstNone && op.results == vec![none]),
        "the guard compares with None"
    );
    let Terminator::CondBranch {
        cond,
        then_block,
        else_block,
        else_args,
        ..
    } = &block.terminator
    else {
        panic!("{bid:?} splits at the site");
    };
    assert_eq!(*cond, test.results[0]);
    assert_eq!(else_args, &vec![carried], "a built object joins as it is");
    (*then_block, *else_block)
}

#[test]
fn a_write_after_a_mixed_merge_materializes_only_when_still_virtual() {
    // bb1 publishes the object, bb2 does not; bb3 writes it. Only writes
    // read the object, so the merge carries the materialized flag.
    let mut func = diamond([
        vec![home_store(ValueId(10), 1)],
        vec![],
        vec![home_store(ValueId(10), 1)],
    ]);
    let stats = run(&Default::default(), &mut func);
    assert!(stats.ops_removed > 0, "{stats:?}");
    let merge = &func.block(BlockId(3));
    let [carried] = merge.args.as_slice() else {
        panic!("bb3 carries one flag: {:?}", merge.args);
    };
    assert_eq!(carried.ty, TirType::Bool);
    let flag_of = |pred: u32| {
        let Terminator::Branch { args, .. } = &func.block(BlockId(pred)).terminator else {
            panic!("bb{pred} branches to the merge");
        };
        let [flag] = args.as_slice() else {
            panic!("bb{pred} passes one flag: {args:?}");
        };
        func.block(func.entry_block)
            .ops
            .iter()
            .find(|op| op.opcode == OpCode::ConstBool && op.results == vec![*flag])
            .and_then(|op| op.payload.bool_value())
    };
    assert_eq!(flag_of(1), Some(true), "bb1 built the object");
    assert_eq!(flag_of(2), Some(false), "bb2 did not");
    // bb3 tests the flag: a set flag skips to the join (the slot holds the
    // object); a clear one allocates and writes.
    let Terminator::CondBranch {
        cond,
        then_block,
        then_args,
        else_block,
        ..
    } = &merge.terminator
    else {
        panic!("bb3 splits at the write");
    };
    assert_eq!(*cond, carried.id);
    assert!(then_args.is_empty());
    let make = func.block(*else_block);
    assert_eq!(make.ops[0].opcode, OpCode::ObjectAllocPlanned);
    let object = make.ops[0].results[0];
    let write = make.ops.last().expect("the write");
    assert!(frame_home_placement::is_home_store(write));
    assert_eq!(write.operands, vec![object]);
    let Terminator::Branch { target, args } = &make.terminator else {
        panic!("the make block joins");
    };
    assert_eq!((target, args.is_empty()), (then_block, true));
    assert_eq!(all_allocations(&func).len(), 2);
    assert_eq!(home_writes(&func).len(), 2);
}

/// An escape after a merge of built and virtual paths reads the merged
/// object, building it only where it is still virtual.
#[test]
fn an_escape_after_a_mixed_merge_reads_the_merged_object() {
    let call = op(OpCode::Call, vec![ValueId(10)], vec![ValueId(12)]);
    let mut func = diamond([vec![home_store(ValueId(10), 1)], vec![], vec![call]]);
    let stats = run(&Default::default(), &mut func);
    assert!(stats.ops_removed > 0, "{stats:?}");
    let [carried] = func.block(BlockId(3)).args.as_slice() else {
        panic!("bb3 carries the object");
    };
    let (make, join) = is_none_split(&func, BlockId(3), carried.id);
    let make = func.block(make);
    assert_eq!(make.ops[0].opcode, OpCode::ObjectAllocPlanned);
    assert!(
        !make.ops.iter().any(frame_home_placement::is_home_store),
        "an escape writes no home"
    );
    let join = func.block(join);
    let [joined] = join.args.as_slice() else {
        panic!("the join takes the object");
    };
    let call = join
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::Call)
        .expect("the call follows the join");
    assert_eq!(call.operands, vec![joined.id]);
}

/// `d = None; while c: d = (7, None)`, then bb4 runs `exit` and returns `d`.
fn tuple_loop_then(exit: Vec<TirOp>) -> TirFunction {
    let mut func = TirFunction::new(
        "f".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    func.execution_context = ExecutionContextPolicy::Local;
    func.next_value = 100;
    func.next_block = 10;
    for (value, ty) in [
        (2, TirType::DynBox),
        (5, TirType::None),
        (10, TirType::DynBox),
        (11, TirType::I64),
    ] {
        func.value_types.insert(ValueId(value), ty);
    }
    let entry = func.block_mut(BlockId(0));
    entry.ops = vec![
        op(OpCode::ConstNone, vec![], vec![ValueId(5)]),
        const_int(7, ValueId(11)),
    ];
    entry.terminator = Terminator::Branch {
        target: BlockId(1),
        args: vec![ValueId(5)],
    };
    let condition = TirOp::const_bool(true, ValueId(3));
    func.insert_block(block(
        1,
        vec![TirValue {
            id: ValueId(2),
            ty: TirType::DynBox,
        }],
        vec![condition],
        Terminator::CondBranch {
            cond: ValueId(3),
            then_block: BlockId(2),
            then_args: vec![],
            else_block: BlockId(4),
            else_args: vec![],
        },
    ));
    let mut tuple = copy(
        OpKind::TupleNew,
        vec![ValueId(11), ValueId(5)],
        vec![ValueId(10)],
    );
    tuple.mark_proof(ProofKind::ReleaseUnobservable);
    func.insert_block(block(
        2,
        vec![],
        vec![tuple],
        Terminator::Branch {
            target: BlockId(1),
            args: vec![ValueId(10)],
        },
    ));
    func.insert_block(block(
        4,
        vec![],
        exit,
        Terminator::Return {
            values: vec![ValueId(2)],
        },
    ));
    func
}

/// `d = None; while c: d = (7, None)` then `return d`: the loop builds
/// nothing; the return builds the tuple once from the last fields, or reads
/// `None` when the loop never ran (the header's presence flag).
#[test]
fn an_object_returned_after_its_loop_is_built_once_after_it() {
    let mut func = tuple_loop_then(vec![]);
    let stats = run(&Default::default(), &mut func);
    assert!(stats.ops_removed > 0, "{stats:?}");
    let is_tuple = |op: &TirOp| op.opcode == OpCode::Copy && op.origin == Some(OpKind::TupleNew);
    assert!(
        !func.block(BlockId(2)).ops.iter().any(is_tuple),
        "the loop builds nothing"
    );
    // The header carries both fields and the presence flag.
    let header = &func.block(BlockId(1));
    let flag = header.args.last().expect("the presence flag");
    assert_eq!(flag.ty, TirType::Bool, "{:?}", header.args);
    let Terminator::CondBranch {
        cond,
        then_block,
        else_block,
        else_args,
        ..
    } = &func.block(BlockId(4)).terminator
    else {
        panic!("the exit tests presence");
    };
    assert_eq!(*cond, flag.id);
    let make = func.block(*then_block);
    assert_eq!(make.ops.iter().filter(|op| is_tuple(op)).count(), 1);
    let object = make.ops[0].results[0];
    let join = func.block(*else_block);
    let [joined] = join.args.as_slice() else {
        panic!("the join takes the object or None");
    };
    assert!(
        matches!(&join.terminator, Terminator::Return { values } if *values == vec![joined.id]),
        "the return reads the joined object: {:?}",
        join.terminator
    );
    let none = else_args[0];
    assert!(
        func.block(func.entry_block)
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::ConstNone && op.results == vec![none]),
        "an absent binding returns None"
    );
    let Terminator::Branch { args, .. } = &make.terminator else {
        panic!("the make block joins");
    };
    assert_eq!(args, &vec![object]);
    // The entry edge passes no presence; the back edge passes the object's.
    let Terminator::Branch { args, .. } = &func.block(BlockId(0)).terminator else {
        panic!("the entry branches to the header");
    };
    let entry_flag = *args.last().unwrap();
    assert!(
        func.block(func.entry_block)
            .ops
            .iter()
            .any(|op| { op.results == vec![entry_flag] && op.payload.bool_value() == Some(false) })
    );
}

#[test]
fn a_field_access_after_a_publication_keeps_the_object_on_the_heap() {
    let mut load = op(OpCode::LoadAttr, vec![ValueId(10)], vec![ValueId(12)]);
    load.origin = Some(OpKind::Load);
    load.payload = molt_ir::tir::ops::OpPayload::FieldOffset(0);
    func_with_load_after_write(load);
}

fn func_with_load_after_write(load: TirOp) {
    let mut func = diamond([vec![home_store(ValueId(10), 1)], vec![], vec![load]]);
    func.value_types.insert(ValueId(12), TirType::I64);
    let stats = run(&Default::default(), &mut func);
    assert_eq!(stats.ops_removed, 0, "{stats:?}");
    assert_eq!(all_allocations(&func), vec![(BlockId(0), ValueId(10))]);
}

/// A quiet fresh tuple (V4): `while True: t = (7, None); <poll>`. Its
/// fields are its constructor operands; the loop's normal path builds
/// nothing, and each home write that remains rebuilds the tuple from the
/// current fields right before it.
#[test]
fn a_quiet_tuple_whose_writes_are_all_cold_is_built_only_where_written() {
    let mut func = point_loop(vec![]);
    let mut tuple = copy(
        OpKind::TupleNew,
        vec![ValueId(11), ValueId(5)],
        vec![ValueId(10)],
    );
    tuple.mark_proof(ProofKind::ReleaseUnobservable);
    func.block_mut(BlockId(2)).ops = vec![
        const_int(7, ValueId(11)),
        tuple,
        home_store(ValueId(10), 1),
        poll(),
    ];
    func.value_types.insert(ValueId(5), TirType::None);
    let stats = place_and_virtualize(&mut func);
    assert!(stats.ops_removed > 0, "{stats:?}");
    let is_tuple = |op: &TirOp| op.opcode == OpCode::Copy && op.origin == Some(OpKind::TupleNew);
    assert!(
        !func.block(BlockId(2)).ops.iter().any(is_tuple),
        "the loop's normal path builds no tuple: {:?}",
        func.block(BlockId(2)).ops
    );
    let mut rebuilt = 0;
    for block in func.blocks() {
        for (index, op) in block.ops.iter().enumerate() {
            if !is_tuple(op) {
                continue;
            }
            rebuilt += 1;
            // The current fields: the loop's own values, or the header
            // parameters that carry them to the exit.
            assert_eq!(op.operands.len(), 2, "{op:?}");
            let write = &block.ops[index + 1];
            assert!(frame_home_placement::is_home_store(write));
            assert_eq!(write.operands, op.results);
        }
    }
    assert!(rebuilt > 0, "a cold path rebuilds the tuple for its reader");
}

/// A tuple that reaches a call is built for the call.
#[test]
fn a_tuple_passed_to_a_call_is_built_for_the_call() {
    let mut func = point_loop(vec![]);
    let mut tuple = copy(
        OpKind::TupleNew,
        vec![ValueId(11), ValueId(5)],
        vec![ValueId(10)],
    );
    tuple.mark_proof(ProofKind::ReleaseUnobservable);
    let call = op(OpCode::Call, vec![ValueId(10)], vec![ValueId(12)]);
    func.block_mut(BlockId(2)).ops = vec![
        const_int(7, ValueId(11)),
        tuple,
        home_store(ValueId(10), 1),
        call,
        poll(),
    ];
    place_and_virtualize(&mut func);
    let body = &func.block(BlockId(2)).ops;
    let is_tuple = |op: &TirOp| op.opcode == OpCode::Copy && op.origin == Some(OpKind::TupleNew);
    assert_eq!(body.iter().filter(|op| is_tuple(op)).count(), 1, "{body:?}");
    let call = body.iter().find(|op| op.opcode == OpCode::Call).unwrap();
    let built = body.iter().find(|op| is_tuple(op)).unwrap();
    assert_eq!(call.operands, built.results);
}

#[test]
fn a_single_predecessor_alias_reuses_the_materialized_object() {
    let mut func = TirFunction::new(
        "f".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let item = func.fresh_value();
    let tuple = func.fresh_value();
    let call_result = func.fresh_value();
    let forwarded = func.fresh_value();
    let entry = func.entry_block;
    let exit = func.fresh_block();
    func.value_types.insert(item, TirType::I64);
    for value in [tuple, call_result, forwarded] {
        func.value_types.insert(value, TirType::DynBox);
    }

    let mut build = op(OpCode::BuildTuple, vec![item], vec![tuple]);
    build.mark_proof(ProofKind::ReleaseUnobservable);
    let call =
        op(OpCode::Call, vec![tuple], vec![call_result]).with_origin(molt_ir::OpKind::CallFunc);
    func.insert_block(block(
        entry.0,
        vec![],
        vec![const_int(7, item), build, call],
        Terminator::Branch {
            target: exit,
            args: vec![tuple],
        },
    ));
    func.insert_block(block(
        exit.0,
        vec![TirValue {
            id: forwarded,
            ty: TirType::DynBox,
        }],
        vec![],
        Terminator::Return {
            values: vec![forwarded],
        },
    ));
    crate::tir::verify::verify_function(&func).unwrap();

    let stats = run(&Default::default(), &mut func);
    assert!(stats.ops_removed > 0, "{stats:?}");
    crate::tir::verify::verify_function(&func).unwrap();
    let [built]: [_; 1] = func
        .blocks()
        .flat_map(|block| &block.ops)
        .filter(|op| op.opcode == OpCode::BuildTuple)
        .map(|op| op.results[0])
        .collect::<Vec<_>>()
        .try_into()
        .expect("one allocation for both escapes");
    let call = func
        .block(entry)
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::Call)
        .unwrap();
    assert_eq!(call.operands, [built]);
    assert!(
        matches!(&func.block(exit).terminator, Terminator::Return { values } if *values == [built])
    );
}

/// A guarded escape need not be its block's last use: `keep(d); return d`
/// after the loop tests presence once, at the call, and the return reads
/// the same joined object.
#[test]
fn a_guarded_escape_and_a_later_use_in_its_block_read_one_object() {
    let call = op(OpCode::Call, vec![ValueId(2)], vec![ValueId(30)]);
    let mut func = tuple_loop_then(vec![call]);
    func.value_types.insert(ValueId(30), TirType::DynBox);
    let stats = run(&Default::default(), &mut func);
    assert!(stats.ops_removed > 0, "{stats:?}");
    let Terminator::CondBranch { else_block, .. } = &func.block(BlockId(4)).terminator else {
        panic!("the exit tests presence at the call");
    };
    let join = func.block(*else_block);
    let [joined] = join.args.as_slice() else {
        panic!("the join takes the object or None");
    };
    let call = join
        .ops
        .iter()
        .find(|op| op.opcode == OpCode::Call)
        .expect("the call follows the join");
    assert_eq!(call.operands, vec![joined.id]);
    assert!(
        matches!(&join.terminator, Terminator::Return { values } if *values == vec![joined.id]),
        "the return reads the object the call read: {:?}",
        join.terminator
    );
    let is_tuple = |op: &TirOp| op.opcode == OpCode::Copy && op.origin == Some(OpKind::TupleNew);
    let built: usize = func
        .blocks()
        .map(|block| block.ops.iter().filter(|op| is_tuple(op)).count())
        .sum();
    assert_eq!(built, 1, "one object for both uses");
}

/// `t = (7, None); del t`: a lifetime boundary of a quiet object releases
/// nothing observable (fact 1), so the tuple and its boundary both go.
#[test]
fn a_lifetime_boundary_is_no_escape() {
    let mut func = TirFunction::new(
        "f".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Value,
    );
    func.execution_context = ExecutionContextPolicy::Local;
    func.next_value = 100;
    func.next_block = 10;
    func.value_types.insert(ValueId(5), TirType::None);
    func.value_types.insert(ValueId(10), TirType::DynBox);
    func.value_types.insert(ValueId(11), TirType::I64);
    let mut tuple = copy(
        OpKind::TupleNew,
        vec![ValueId(11), ValueId(5)],
        vec![ValueId(10)],
    );
    tuple.mark_proof(ProofKind::ReleaseUnobservable);
    let entry = func.block_mut(BlockId(0));
    entry.ops = vec![
        op(OpCode::ConstNone, vec![], vec![ValueId(5)]),
        const_int(7, ValueId(11)),
        tuple,
        op(OpCode::CustodyEnd, vec![ValueId(10)], vec![]),
    ];
    entry.terminator = Terminator::Return {
        values: vec![ValueId(5)],
    };
    let stats = run(&Default::default(), &mut func);
    assert!(stats.ops_removed >= 2, "{stats:?}");
    let ops = &func.block(BlockId(0)).ops;
    assert!(
        !ops.iter().any(|op| op.opcode == OpCode::CustodyEnd
            || (op.opcode == OpCode::Copy && op.origin == Some(OpKind::TupleNew))),
        "{ops:?}"
    );
}

/// Nested tuples that every path builds stay where they are. Moving each
/// one to its reader, block after block, took one whole-body plan and one
/// whole-body rewrite per tuple: 35 s for a 20,014-operation body.
#[test]
fn tuples_that_every_path_builds_stay_put() {
    const ROWS: u32 = 40;
    let mut func = TirFunction::new(
        "f".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    func.execution_context = ExecutionContextPolicy::Local;
    func.next_value = 1000;
    func.next_block = 1000;
    let tuple = |operands: Vec<ValueId>, result: ValueId| {
        let mut tuple = copy(OpKind::TupleNew, operands, vec![result]);
        tuple.mark_proof(ProofKind::ReleaseUnobservable);
        tuple
    };
    for row in 0..ROWS {
        let ops = vec![
            const_int(i64::from(row), ValueId(500 + row)),
            tuple(vec![ValueId(500 + row)], ValueId(100 + row)),
            check(),
        ];
        let terminator = Terminator::Branch {
            target: BlockId(row + 1),
            args: vec![],
        };
        if row == 0 {
            let entry = func.block_mut(BlockId(0));
            entry.ops = ops;
            entry.terminator = terminator;
        } else {
            func.insert_block(block(row, vec![], ops, terminator));
        }
    }
    let rows = (0..ROWS).map(|row| ValueId(100 + row)).collect();
    let publish = op(OpCode::Call, vec![ValueId(200)], vec![ValueId(201)]);
    func.insert_block(block(
        ROWS,
        vec![],
        vec![tuple(rows, ValueId(200)), publish],
        Terminator::Return { values: vec![] },
    ));
    let before = func.clone();
    let (stats, declined) = run_recording(&mut func);
    assert_eq!(stats.total_changes(), 0);
    assert_eq!(func, before);
    assert_eq!(declined.len(), ROWS as usize + 1);
    assert!(
        declined
            .iter()
            .all(|site| site.refusal == EscapeRefusal::NothingToDefer),
        "{declined:?}"
    );
}

mod judged;

#[test]
fn materializations_are_numbered_in_site_order_across_cache_restoration() {
    use molt_ir::tir::serialize::{deserialize_tir_function, serialize_tir_function};
    let mut f = diamond([vec![], vec![], vec![]]);
    let owner = f.intern_name("f");
    f.block_mut(BlockId(0)).ops[0].set_name(Some(owner));
    let entry = f.block_mut(BlockId(0));
    entry
        .ops
        .retain(|op| !matches!(op.opcode, OpCode::ObjectAllocPlanned | OpCode::StoreAttr));
    for (id, object) in [(1, ValueId(10)), (2, ValueId(12))] {
        f.value_types.insert(object, TirType::DynBox);
        let allocation = quiet_allocation(f.names_mut(), ValueId(5), object);
        let path = f.block_mut(BlockId(id));
        path.ops = vec![allocation, field_store(object, ValueId(11), 0)];
        path.terminator = Terminator::CondBranch {
            cond: ValueId(3),
            then_block: BlockId(id + 3),
            then_args: vec![],
            else_block: BlockId(3),
            else_args: vec![],
        };
        f.insert_block(block(
            id + 3,
            vec![],
            vec![home_store(object, 1)],
            Terminator::Branch {
                target: BlockId(3),
                args: vec![],
            },
        ));
    }
    let earlier = f.remove_block(BlockId(1)).unwrap();
    f.insert_block(earlier);
    let wire = |body: &TirFunction| serialize_tir_function(body, &Default::default()).unwrap();
    crate::tir::verify::verify_function(&f).unwrap();
    let mut restored = deserialize_tir_function(&wire(&f), &|_| None).unwrap();
    let mut removed = None;
    for body in [&mut f, &mut restored] {
        let (stats, refused) = run_recording(body);
        assert!(refused.is_empty(), "{refused:?}");
        assert!(stats.ops_removed >= 2, "{stats:?}");
        assert_eq!(all_allocations(body).len(), 2);
        if let Some(previous) = removed.replace(stats.ops_removed) {
            assert_eq!(previous, stats.ops_removed);
        }
        crate::tir::verify::verify_function(body).unwrap();
    }
    let (a, b) = (wire(&f), wire(&restored));
    assert!(a == b, "renumbered materializations after cache restore");
}
