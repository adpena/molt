use super::*;
use crate::tir::analysis::AnalysisManager;
use crate::tir::blocks::{Terminator, TirBlock};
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
    op.mark_nothrow_proof();
    op.mark_callback_free_proof();
    op
}

fn quiet_allocation(class: ValueId, result: ValueId) -> TirOp {
    let mut op = op(OpCode::ObjectAllocPlanned, vec![class], vec![result]);
    op.attrs.insert("value".into(), AttrValue::Int(24));
    op.attrs.insert(
        "class_definition".into(),
        AttrValue::Str("class:m:Point".into()),
    );
    op.mark_release_unobservable();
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
            assert!(store.has_nothrow_proof() && store.has_callback_free_proof());
            let write = &block.ops[next + 1];
            assert!(frame_home_placement::is_home_store(write));
            assert_eq!(write.operands, vec![object]);
        }
    }
    assert!(normal > 0, "the poll's cold path materializes the object");
    assert!(unwound > 0, "the failure path shows the previous binding");
    // The header carries the field, not the object.
    let header = &func.blocks[&BlockId(1)];
    assert!(
        header.args.iter().all(|arg| arg.ty != TirType::DynBox),
        "{:?}",
        header.args
    );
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
        .remove(crate::tir::ops::RELEASE_UNOBSERVABLE_ATTR);
    let stats = run(&mut func);
    assert_eq!(stats.ops_removed, 0);
    assert_eq!(allocations(&func, BlockId(2)), 1);
}
