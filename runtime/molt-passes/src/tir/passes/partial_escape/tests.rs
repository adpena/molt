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
    op.attrs.insert("value".into(), AttrValue::Int(slot));
    op
}

fn check() -> TirOp {
    let mut op = op(OpCode::CheckException, vec![], vec![]);
    op.attrs
        .insert("value".into(), AttrValue::Int(HANDLER_LABEL));
    op
}

fn poll() -> TirOp {
    let mut op = check();
    op.mark_async_work_poll();
    op
}

fn const_int(value: i64, result: ValueId) -> TirOp {
    let mut op = op(OpCode::ConstInt, vec![], vec![result]);
    op.attrs.insert("value".into(), AttrValue::Int(value));
    op
}

fn field_store(object: ValueId, value: ValueId, offset: i64) -> TirOp {
    let mut op = op(OpCode::StoreAttr, vec![object, value], vec![]);
    op.origin = Some(OpKind::Store);
    op.attrs.insert("value".into(), AttrValue::Int(offset));
    op.mark_proof(ProofKind::Nothrow);
    op.mark_proof(ProofKind::CallbackFree);
    op
}

fn quiet_allocation(class: ValueId, result: ValueId) -> TirOp {
    let mut op = op(OpCode::ObjectAllocPlanned, vec![class], vec![result]);
    op.attrs.insert("value".into(), AttrValue::Int(24));
    op.attrs.insert(
        "class_definition".into(),
        AttrValue::Str("class:m:Point".into()),
    );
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
    let entry = func.blocks.get_mut(&BlockId(0)).unwrap();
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
    let mut condition = op(OpCode::ConstBool, vec![], vec![ValueId(3)]);
    condition
        .attrs
        .insert("value".into(), AttrValue::Bool(true));
    func.blocks.insert(
        BlockId(1),
        block(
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
        ),
    );
    let mut body = vec![
        quiet_allocation(ValueId(5), ValueId(10)),
        check(),
        const_int(7, ValueId(11)),
        field_store(ValueId(10), ValueId(11), 0),
        home_store(ValueId(10), 1),
    ];
    body.extend(extra);
    body.push(poll());
    func.blocks.insert(
        BlockId(2),
        block(
            2,
            vec![],
            body,
            Terminator::Branch {
                target: BlockId(1),
                args: vec![ValueId(2)],
            },
        ),
    );
    for id in [4, 9] {
        func.blocks.insert(
            BlockId(id),
            block(
                id,
                vec![],
                vec![copy(OpKind::TraceExit, vec![], vec![])],
                Terminator::Return { values: vec![] },
            ),
        );
    }
    func.label_id_map.insert(9, HANDLER_LABEL);
    func
}

/// Owned placement, then this pass, as the drop phase runs them.
fn place_and_virtualize(func: &mut TirFunction) -> PassStats {
    frame_home_placement::prove_home_writes_nothrow(func);
    frame_home_placement::run(func, &mut AnalysisManager::new(), true, Bindings::Owned);
    run(func)
}

fn allocations(func: &TirFunction, bid: BlockId) -> usize {
    func.blocks[&bid]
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
        !func.blocks[&BlockId(2)]
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::StoreAttr)
    );
    // Every allocation left sits right before the home write it feeds, with
    // its field stored first.
    let unwinding = unwinding_blocks(&func);
    let (mut normal, mut unwound) = (0, 0);
    for block in func.blocks.values() {
        for (index, op) in block.ops.iter().enumerate() {
            if op.opcode != OpCode::ObjectAllocPlanned {
                continue;
            }
            let object = op.results[0];
            let mut next = index + 1;
            if unwinding.contains(&block.id) {
                // An exception is already unwinding here: no check of its own.
                unwound += 1;
            } else {
                // Its failure raises to the handler, as the original
                // allocation's did, not through placement's failure block.
                normal += 1;
                assert_eq!(block.ops[next].opcode, OpCode::CheckException);
                assert_eq!(
                    block.ops[next].attrs.get("value"),
                    Some(&AttrValue::Int(HANDLER_LABEL))
                );
                next += 1;
            }
            let store = &block.ops[next];
            assert_eq!(store.plain_typed_slot_store(), Some((object, 0)));
            assert!(
                store.has_proof(ProofKind::Nothrow) && store.has_proof(ProofKind::CallbackFree)
            );
            let write = &block.ops[next + 1];
            assert!(frame_home_placement::is_home_store(write));
            assert_eq!(write.operands, vec![object]);
        }
    }
    assert!(normal > 0, "the poll's cold path materializes the object");
    assert!(unwound > 0, "the failure path shows the previous binding");
    // The header carries the field and raw flags, not the object.
    let header = &func.blocks[&BlockId(1)];
    assert!(
        header.args.iter().all(|arg| arg.ty != TirType::DynBox),
        "{:?}",
        header.args
    );
    // The exit's write materializes only when the last iteration's poll did
    // not publish the object already.
    let exit_writes: Vec<&TirBlock> = func
        .blocks
        .values()
        .filter(|block| {
            matches!(&block.terminator, Terminator::CondBranch { cond, .. }
                if header.args.iter().any(|arg| arg.id == *cond && arg.ty == TirType::Bool))
        })
        .collect();
    assert!(!exit_writes.is_empty());
}

#[test]
fn an_object_passed_to_a_call_stays_on_the_heap() {
    let mut call = op(OpCode::Call, vec![ValueId(10)], vec![ValueId(12)]);
    call.attrs
        .insert("s_value".into(), AttrValue::Str("work".into()));
    let mut func = point_loop(vec![call]);
    let stats = place_and_virtualize(&mut func);
    assert_eq!(stats.ops_removed, 0);
    assert_eq!(allocations(&func, BlockId(2)), 1);
}

#[test]
fn an_unquiet_class_stays_on_the_heap() {
    let mut func = point_loop(vec![]);
    func.blocks.get_mut(&BlockId(2)).unwrap().ops[0]
        .attrs
        .remove(ProofKind::ReleaseUnobservable.attr());
    let stats = run(&mut func);
    assert_eq!(stats.ops_removed, 0);
    assert_eq!(allocations(&func, BlockId(2)), 1);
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
    let mut condition = op(OpCode::ConstBool, vec![], vec![ValueId(3)]);
    condition
        .attrs
        .insert("value".into(), AttrValue::Bool(true));
    let entry = func.blocks.get_mut(&BlockId(0)).unwrap();
    entry.ops = vec![
        copy(OpKind::TraceEnterSlot, vec![], vec![]),
        condition,
        op(OpCode::ConstNone, vec![], vec![ValueId(5)]),
        quiet_allocation(ValueId(5), ValueId(10)),
        check(),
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
        func.blocks.insert(
            BlockId(id),
            block(
                id,
                vec![],
                ops,
                Terminator::Branch {
                    target: BlockId(3),
                    args: vec![],
                },
            ),
        );
    }
    let mut tail = last;
    tail.push(copy(OpKind::TraceExit, vec![], vec![]));
    func.blocks.insert(
        BlockId(3),
        block(3, vec![], tail, Terminator::Return { values: vec![] }),
    );
    func.blocks.insert(
        BlockId(9),
        block(
            9,
            vec![],
            vec![copy(OpKind::TraceExit, vec![], vec![])],
            Terminator::Return { values: vec![] },
        ),
    );
    func.label_id_map.insert(9, HANDLER_LABEL);
    func
}

fn home_writes(func: &TirFunction) -> Vec<(BlockId, ValueId)> {
    func.blocks
        .values()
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
    func.blocks
        .values()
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
    func.blocks
        .get_mut(&BlockId(1))
        .unwrap()
        .ops
        .push(home_store(ValueId(10), 1));
    let stats = run(&mut func);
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
    let stats = run(&mut func);
    assert_eq!(stats.ops_removed, 0, "{stats:?}");
    assert_eq!(all_allocations(&func), vec![(BlockId(0), ValueId(10))]);
}

#[test]
fn a_write_after_its_slot_held_another_value_keeps_the_object_on_the_heap() {
    let mut other = home_store(ValueId(5), 1);
    other.operands = vec![ValueId(5)];
    let mut func = diamond([
        vec![home_store(ValueId(10), 1), other],
        vec![],
        vec![home_store(ValueId(10), 1)],
    ]);
    let stats = run(&mut func);
    assert_eq!(stats.ops_removed, 0, "{stats:?}");
    assert_eq!(all_allocations(&func), vec![(BlockId(0), ValueId(10))]);
}

#[test]
fn a_write_after_a_mixed_merge_materializes_only_when_unpublished() {
    // bb1 publishes the object, bb2 does not; bb3 writes it.
    let mut func = diamond([
        vec![home_store(ValueId(10), 1)],
        vec![],
        vec![home_store(ValueId(10), 1)],
    ]);
    let stats = run(&mut func);
    assert!(stats.ops_removed > 0, "{stats:?}");
    // The merge carries a raw flag: set from bb1, clear from bb2.
    let merge = &func.blocks[&BlockId(3)];
    let [carried] = merge.args.as_slice() else {
        panic!("bb3 carries one publication: {:?}", merge.args);
    };
    assert_eq!(carried.ty, TirType::Bool);
    let entry = &func.blocks[&func.entry_block].ops;
    let flag_value = |index: usize| {
        assert_eq!(entry[index].opcode, OpCode::ConstBool);
        (
            entry[index].results[0],
            entry[index].attrs.get("value").cloned(),
        )
    };
    let (clear, clear_value) = flag_value(0);
    let (set, set_value) = flag_value(1);
    assert_eq!(clear_value, Some(AttrValue::Bool(false)));
    assert_eq!(set_value, Some(AttrValue::Bool(true)));
    for (pred, flag) in [(BlockId(1), set), (BlockId(2), clear)] {
        let Terminator::Branch { args, .. } = &func.blocks[&pred].terminator else {
            panic!("{pred:?} branches to the merge");
        };
        assert_eq!(args, &vec![flag]);
    }
    assert_eq!(
        all_allocations(&func)
            .iter()
            .filter(|(bid, _)| *bid == BlockId(1))
            .count(),
        1
    );
    // bb3 tests the flag: allocate and write when clear, else skip both.
    let Terminator::CondBranch {
        cond,
        then_block,
        else_block,
        ..
    } = &merge.terminator
    else {
        panic!("bb3 splits at the write");
    };
    assert_eq!(*cond, carried.id);
    let make = &func.blocks[else_block];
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

#[test]
fn a_field_access_after_a_publication_keeps_the_object_on_the_heap() {
    let mut load = op(OpCode::LoadAttr, vec![ValueId(10)], vec![ValueId(12)]);
    load.origin = Some(OpKind::Load);
    load.attrs.insert("value".into(), AttrValue::Int(0));
    func_with_load_after_write(load);
}

fn func_with_load_after_write(load: TirOp) {
    let mut func = diamond([vec![home_store(ValueId(10), 1)], vec![], vec![load]]);
    func.value_types.insert(ValueId(12), TirType::I64);
    let stats = run(&mut func);
    assert_eq!(stats.ops_removed, 0, "{stats:?}");
    assert_eq!(all_allocations(&func), vec![(BlockId(0), ValueId(10))]);
}
