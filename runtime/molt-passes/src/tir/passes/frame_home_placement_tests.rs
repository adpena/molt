use super::*;
use crate::tir::analysis::AnalysisManager;
use crate::tir::op_kinds_generated::ProofKind;

const HANDLER_LABEL: i64 = 9;

fn op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    TirOp::new(opcode, operands, results)
}

fn copy(kind: OpKind, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    let mut op = op(OpCode::Copy, operands, results);
    op.origin = Some(kind);
    op
}

fn store(value: ValueId, view: Option<ValueId>, slot: i64) -> TirOp {
    let mut op = copy(
        OpKind::FrameHomeStore,
        vec![value],
        view.into_iter().collect(),
    );
    op.attrs.insert("value".into(), AttrValue::Int(slot));
    op
}

fn home_load(slot: i64, result: ValueId) -> TirOp {
    let mut op = copy(OpKind::FrameHomeLoad, vec![], vec![result]);
    op.attrs.insert("value".into(), AttrValue::Int(slot));
    op
}

fn optimize_forwarding_entry(ops: Vec<TirOp>) -> TirFunction {
    let mut func = loop_function(ValueId(0), vec![], ValueId(2));
    func.attrs
        .insert("frame_locals_exposed".into(), AttrValue::Bool(true));
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.truncate(2);
    entry.ops[0]
        .attrs
        .insert("s_value".into(), AttrValue::Str("f".into()));
    entry.ops[1].set_exception_edge_kind(crate::tir::op_kinds_generated::ExceptionEdgeKind::Origin);
    entry.ops[0].attrs.insert(
        "value".into(),
        AttrValue::Int(
            molt_ir::frame_entry::FrameShape {
                homes: 1,
                descending: true,
            }
            .entry_value(),
        ),
    );
    entry.ops.extend(ops);
    entry.terminator = Terminator::Return { values: vec![] };
    let pipeline = crate::tir::pass_manager::build_default_pipeline_for(
        crate::tir::target_info::TargetInfo::native_release_fast(),
        crate::tir::pass_manager::PipelineEntry::Reoptimize,
    );
    pipeline.run(&mut func);
    func
}

#[test]
fn frame_home_forwarding_uses_the_published_view_before_a_writer() {
    let mut observe = call(ValueId(12));
    observe.operands.push(ValueId(11));
    let mut after = call(ValueId(16));
    after.operands.extend([ValueId(13), ValueId(15)]);
    let func = optimize_forwarding_entry(vec![
        store(ValueId(0), Some(ValueId(10)), 0),
        home_load(0, ValueId(11)),
        observe,
        home_load(0, ValueId(13)),
        store(ValueId(0), Some(ValueId(14)), 0),
        home_load(0, ValueId(15)),
        after,
    ]);
    let entry = &func.blocks[&func.entry_block];
    let observe = entry
        .ops
        .iter()
        .find(|op| op.results == [ValueId(12)])
        .unwrap();
    assert_eq!(
        observe.operands,
        [ValueId(10)],
        "the first read reuses the borrowed publication"
    );
    for result in [ValueId(13), ValueId(15)] {
        assert!(
            entry
                .ops
                .iter()
                .any(|op| { op.origin == Some(OpKind::FrameHomeLoad) && op.results == [result] })
        );
    }
}

#[test]
fn frame_home_forwarding_preserves_reentrant_release_on_overwrite() {
    for (first, expected) in [(ValueId(1), ValueId(11)), (ValueId(0), ValueId(12))] {
        let mut observe = call(ValueId(13));
        observe.operands.push(ValueId(12));
        let func = optimize_forwarding_entry(vec![
            const_int(41, ValueId(1)),
            store(first, Some(ValueId(10)), 0),
            store(ValueId(0), Some(ValueId(11)), 0),
            home_load(0, ValueId(12)),
            observe,
        ]);
        let call = func.blocks[&func.entry_block]
            .ops
            .iter()
            .find(|op| op.results == [ValueId(13)])
            .unwrap();
        assert_eq!(call.operands, [expected], "initial binding {first}");
    }
}

#[test]
fn frame_home_forwarding_follows_the_frame_entry_success_edge() {
    let shape = molt_ir::frame_entry::FrameShape {
        homes: 1,
        descending: true,
    };
    let ir: crate::ir::FunctionIR = serde_json::from_value(serde_json::json!({
        "name": "py.helper.inc",
        "return_abi": "value",
        "params": ["value"],
        "param_types": ["i64"],
        "parameter_custody": ["transferred"],
        "execution_context": "local",
        "frame_locals_exposed": true,
        "ops": [
            {"kind": "trace_enter_slot", "value": shape.entry_value(), "s_value": "py.helper.inc"},
            {"kind": "check_exception", "value": 2, "exception_edge": "origin"},
            {"kind": "frame_home_store", "value": 0, "args": ["value"], "out": "home"},
            {"kind": "line", "value": 2},
            {"kind": "frame_set_location", "value": 2},
            {"kind": "frame_home_load", "value": 0, "out": "reloaded"},
            {"kind": "check_exception", "value": 1, "exception_edge": "origin"},
            {"kind": "binding_alias", "args": ["reloaded"], "out": "captured"},
            {"kind": "const", "value": 1, "out": "one"},
            {"kind": "add", "args": ["captured", "one"], "out": "result"},
            {"kind": "check_exception", "value": 1, "exception_edge": "origin"},
            {"kind": "trace_exit"},
            {"kind": "ret", "args": ["result"]},
            {"kind": "label", "value": 1, "exception_source": "unwind"},
            {"kind": "trace_exit"},
            {"kind": "ret_void", "unwind": true},
            {"kind": "label", "value": 2, "exception_source": "unwind"},
            {"kind": "trace_exit", "exception_source": "unwind"},
            {"kind": "ret_void", "exception_source": "unwind", "unwind": true}
        ]
    }))
    .expect("well-formed wire input");
    let target = crate::tir::target_info::TargetInfo::llvm_release_fast();
    let mut func = crate::tir::lower_from_simple::lower_to_tir_for_target(&ir, &target);
    let is_reload = |op: &TirOp| op.origin == Some(OpKind::FrameHomeLoad);
    assert!(
        func.blocks
            .iter()
            .any(|(id, block)| { *id != func.entry_block && block.ops.iter().any(is_reload) })
    );
    let stats = crate::tir::pass_manager::build_default_pipeline(target).run(&mut func);
    assert!(
        stats
            .iter()
            .any(|pass| pass.name == "frame_home_forwarding" && pass.values_changed == 1)
    );
    assert!(
        func.blocks
            .values()
            .all(|block| !block.ops.iter().any(is_reload))
    );
}

fn const_int(value: i64, result: ValueId) -> TirOp {
    let mut op = op(OpCode::ConstInt, vec![], vec![result]);
    op.attrs.insert("value".into(), AttrValue::Int(value));
    op
}

fn const_bool(value: bool, result: ValueId) -> TirOp {
    let mut op = op(OpCode::ConstBool, vec![], vec![result]);
    op.attrs.insert("value".into(), AttrValue::Bool(value));
    op
}

fn poll() -> TirOp {
    let mut op = check();
    op.mark_async_work_poll();
    assert!(op.is_async_work_poll());
    op
}

fn check() -> TirOp {
    let mut op = op(OpCode::CheckException, vec![], vec![]);
    op.attrs
        .insert("value".into(), AttrValue::Int(HANDLER_LABEL));
    op
}

fn call(result: ValueId) -> TirOp {
    let mut op = op(OpCode::Call, vec![], vec![result]);
    op.attrs
        .insert("s_value".into(), AttrValue::Str("work".into()));
    op
}

fn block(
    id: u32,
    args: Vec<(ValueId, TirType)>,
    ops: Vec<TirOp>,
    terminator: Terminator,
) -> TirBlock {
    TirBlock {
        id: BlockId(id),
        args: args
            .into_iter()
            .map(|(id, ty)| crate::tir::values::TirValue { id, ty })
            .collect(),
        ops,
        terminator,
    }
}

fn exit_block(id: u32) -> TirBlock {
    block(
        id,
        vec![],
        vec![copy(OpKind::TraceExit, vec![], vec![])],
        Terminator::Return { values: vec![] },
    )
}

/// A synchronous frame with one parameter `p` (value 0) and a function-level
/// handler block 9 that exits the frame:
///
/// ```text
/// bb0:  trace_enter_slot; check_exception; %1 = 0; home[0] = %1 (first)
///       br bb1(%1)
/// bb1(%2): %3 = true; cond_br %3, bb2, bb4
/// bb2:  body; br bb1(%n)
/// bb4:  trace_exit; return
/// ```
fn loop_function(first: ValueId, body: Vec<TirOp>, next: ValueId) -> TirFunction {
    let mut func = TirFunction::new(
        "f".into(),
        vec![TirType::DynBox],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    func.execution_context = ExecutionContextPolicy::Local;
    func.next_value = 100;
    func.next_block = 10;
    let header_value = ValueId(2);
    func.value_types.insert(header_value, TirType::I64);
    let entry = func.blocks.get_mut(&BlockId(0)).unwrap();
    entry.ops = vec![
        copy(OpKind::TraceEnterSlot, vec![], vec![]),
        check(),
        const_int(0, ValueId(1)),
        store(first, None, 0),
    ];
    entry.terminator = Terminator::Branch {
        target: BlockId(1),
        args: vec![ValueId(1)],
    };
    func.blocks.insert(
        BlockId(1),
        block(
            1,
            vec![(header_value, TirType::I64)],
            vec![const_bool(true, ValueId(3))],
            Terminator::CondBranch {
                cond: ValueId(3),
                then_block: BlockId(2),
                then_args: vec![],
                else_block: BlockId(4),
                else_args: vec![],
            },
        ),
    );
    func.blocks.insert(
        BlockId(2),
        block(
            2,
            vec![],
            body,
            Terminator::Branch {
                target: BlockId(1),
                args: vec![next],
            },
        ),
    );
    func.blocks.insert(BlockId(4), exit_block(4));
    func.blocks.insert(BlockId(9), exit_block(9));
    func.label_id_map.insert(9, HANDLER_LABEL);
    func
}

/// The terminal phase's placement.
fn place(func: &mut TirFunction) -> PassStats {
    run(func, &mut AnalysisManager::new(), true, Bindings::Unowned)
}

fn home_writes_in(func: &TirFunction, bid: BlockId) -> Vec<(i64, ValueId)> {
    func.blocks[&bid]
        .ops
        .iter()
        .filter(|op| is_home_store(op))
        .map(|op| {
            let Some(AttrValue::Int(slot)) = op.attrs.get("value") else {
                panic!("a home store names its slot");
            };
            (*slot, op.operands[0])
        })
        .collect()
}

fn poll_blocks(func: &TirFunction) -> Vec<BlockId> {
    let mut found: Vec<BlockId> = func
        .blocks
        .values()
        .filter(|block| block.ops.iter().any(TirOp::is_async_work_poll))
        .map(|block| block.id)
        .collect();
    found.sort_unstable();
    found
}

#[test]
fn call_return_poll_checks_exceptions_even_without_async_work() {
    let mut func = loop_function(ValueId(1), vec![call(ValueId(5)), poll()], ValueId(1));
    let mut location = op(OpCode::FrameSetLocation, vec![], vec![]);
    location.attrs.insert("value".into(), AttrValue::Int(8));
    func.blocks
        .get_mut(&BlockId(2))
        .unwrap()
        .ops
        .insert(1, location);
    place(&mut func);
    let body = &func.blocks[&BlockId(2)];
    assert!(body.ops.iter().any(TirOp::is_async_work_poll));
    assert!(
        !body
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::AsyncWorkPending)
    );
}

/// The loop body rebinds the local to an int each iteration. Its normal path
/// writes no home: the poll's cold block writes it before servicing work, and
/// the loop exit writes the binding the header holds.
#[test]
fn a_loop_writes_its_home_only_at_the_poll_service_and_the_exit() {
    let five = ValueId(5);
    let mut func = loop_function(
        ValueId(1),
        vec![const_int(5, five), store(five, Some(ValueId(6)), 0), poll()],
        ValueId(6),
    );
    let stats = place(&mut func);
    assert!(stats.facts_changed > 0, "{stats:?}");

    // The body keeps a pending-work test, not the store or the poll.
    let body = &func.blocks[&BlockId(2)];
    assert!(home_writes_in(&func, BlockId(2)).is_empty());
    assert!(
        body.ops
            .iter()
            .any(|op| op.opcode == OpCode::AsyncWorkPending)
    );
    assert!(!body.ops.iter().any(TirOp::is_async_work_poll));
    let Terminator::CondBranch {
        then_block: cold,
        else_block: rest,
        ..
    } = body.terminator
    else {
        panic!("the poll split the body: {:?}", body.terminator);
    };
    assert_eq!(home_writes_in(&func, cold), vec![(0, five)]);
    assert_eq!(poll_blocks(&func), vec![cold]);
    assert!(matches!(
        func.blocks[&rest].terminator,
        Terminator::Branch {
            target: BlockId(1),
            ..
        }
    ));
    // The view the store returned now names the value itself.
    assert!(
        func.blocks[&BlockId(2)]
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::Copy
                && op.origin.is_none()
                && op.operands == vec![five]
                && op.results == vec![ValueId(6)])
    );
    // The exit writes the header's binding.
    assert_eq!(home_writes_in(&func, BlockId(4)), vec![(0, ValueId(2))]);
    // The store before the loop stays; every home write raises nothing.
    assert_eq!(home_writes_in(&func, BlockId(0)), vec![(0, ValueId(1))]);
    for block in func.blocks.values() {
        for op in block.ops.iter().filter(|op| is_home_store(op)) {
            assert!(
                super::super::effects::op_effects_with_types(op, &HashMap::default()).nothrow,
                "{op:?}"
            );
        }
    }
}

/// A rerun of the terminal phase finds the marker and moves nothing.
#[test]
fn placement_runs_once() {
    let five = ValueId(5);
    let mut func = loop_function(
        ValueId(1),
        vec![const_int(5, five), store(five, None, 0), poll()],
        five,
    );
    place(&mut func);
    let blocks = func.blocks.len();
    let stats = place(&mut func);
    assert_eq!(stats.facts_changed, 0);
    assert_eq!(stats.ops_added, 0);
    assert_eq!(func.blocks.len(), blocks);
}

/// The loop of [`loop_function`] whose body first takes a conditional arm:
///
/// ```text
/// bb2:  cond_br %3, bb5, bb6
/// bb5:  arm; br bb6
/// bb6:  body; br bb1(%n)      ; the latch
/// ```
fn loop_function_with_arm(
    first: ValueId,
    arm: Vec<TirOp>,
    body: Vec<TirOp>,
    next: ValueId,
) -> TirFunction {
    let mut func = loop_function(first, vec![], next);
    let latch = func.blocks.remove(&BlockId(2)).unwrap().terminator;
    func.blocks.insert(
        BlockId(2),
        block(
            2,
            vec![],
            vec![],
            Terminator::CondBranch {
                cond: ValueId(3),
                then_block: BlockId(5),
                then_args: vec![],
                else_block: BlockId(6),
                else_args: vec![],
            },
        ),
    );
    func.blocks.insert(
        BlockId(5),
        block(
            5,
            vec![],
            arm,
            Terminator::Branch {
                target: BlockId(6),
                args: vec![],
            },
        ),
    );
    func.blocks
        .insert(BlockId(6), block(6, vec![], body, latch));
    func
}

/// A call can run Python that reads the frame: on its arm the home is written
/// before it, from the binding the header holds.
#[test]
fn a_call_on_an_arm_reads_the_home() {
    let five = ValueId(5);
    let mut func = loop_function_with_arm(
        ValueId(1),
        vec![call(ValueId(7)), check()],
        vec![const_int(5, five), store(five, None, 0), poll()],
        five,
    );
    place(&mut func);
    let arm = &func.blocks[&BlockId(5)];
    let at_call = arm
        .ops
        .iter()
        .position(|op| op.opcode == OpCode::Call)
        .unwrap();
    assert_eq!(at_call, 1);
    assert!(is_home_store(&arm.ops[0]));
    assert_eq!(arm.ops[0].operands, vec![ValueId(2)]);
    assert!(home_writes_in(&func, BlockId(6)).is_empty());
}

/// `for i in range(n)`: the local has no binding before the loop, and the
/// exit edge leaves the header, where no SSA value holds the binding. The
/// header carries it in an added parameter with a flag that only the latch
/// sets, so the exit writes the home when the body ran and leaves it unbound
/// when the loop ran no iteration.
#[test]
fn a_binding_first_made_in_the_loop_is_written_at_the_exit_only_after_an_iteration() {
    let five = ValueId(5);
    let mut func = loop_function(
        ValueId(1),
        vec![const_int(5, five), store(five, Some(ValueId(6)), 0), poll()],
        ValueId(6),
    );
    // No binding before the loop.
    func.blocks.get_mut(&BlockId(0)).unwrap().ops.pop();
    func.value_types.insert(five, TirType::I64);
    func.value_types.insert(ValueId(6), TirType::I64);
    let stats = place(&mut func);
    assert!(stats.facts_changed > 0, "{stats:?}");
    assert!(home_writes_in(&func, BlockId(2)).is_empty());

    // The header gains the flag and the carried binding.
    let header = &func.blocks[&BlockId(1)];
    let [_, flag, carried] = header.args.as_slice() else {
        panic!("the header carries a flag and a binding: {:?}", header.args);
    };
    assert_eq!((&flag.ty, &carried.ty), (&TirType::Bool, &TirType::I64));

    // The entry passes false; the latch, after the poll split, passes true and
    // the binding.
    let passed = |bid: BlockId| -> Vec<ValueId> {
        let mut found = Vec::new();
        func.blocks[&bid].terminator.for_each_edge(|to, args| {
            if to == BlockId(1) {
                found = args.to_vec();
            }
        });
        found
    };
    let flag_const = |bid: BlockId, value: ValueId| -> Option<bool> {
        func.blocks[&bid].ops.iter().find_map(|op| {
            (op.results == vec![value] && op.opcode == OpCode::ConstBool)
                .then(|| matches!(op.attrs.get("value"), Some(AttrValue::Bool(true))))
        })
    };
    let entry_args = passed(BlockId(0));
    assert_eq!(entry_args.len(), 3);
    assert_eq!(flag_const(BlockId(0), entry_args[1]), Some(false));
    let Terminator::CondBranch {
        else_block: rest, ..
    } = func.blocks[&BlockId(2)].terminator
    else {
        panic!("the poll split the body");
    };
    let latch_args = passed(rest);
    assert_eq!(flag_const(rest, latch_args[1]), Some(true));
    assert_eq!(latch_args[2], five);

    // The exit edge tests the flag; only its taken arm writes the home.
    let Terminator::CondBranch {
        else_block: split, ..
    } = header.terminator
    else {
        panic!("the header branches");
    };
    let Terminator::CondBranch {
        cond,
        then_block: write,
        else_block: exit,
        ..
    } = func.blocks[&split].terminator
    else {
        panic!("the exit edge tests the flag: {:?}", func.blocks[&split]);
    };
    assert_eq!((cond, exit), (flag.id, BlockId(4)));
    assert!(home_writes_in(&func, split).is_empty());
    assert_eq!(home_writes_in(&func, write), vec![(0, carried.id)]);
    assert!(matches!(
        func.blocks[&write].terminator,
        Terminator::Branch {
            target: BlockId(4),
            ..
        }
    ));
    assert!(home_writes_in(&func, BlockId(4)).is_empty());
}

/// A reader every iteration runs would be written as often as the store it
/// replaces: the slot keeps its stores, and the poll stays.
#[test]
fn a_reader_every_iteration_runs_keeps_the_store() {
    let five = ValueId(5);
    let mut func = loop_function(
        ValueId(1),
        vec![
            call(ValueId(7)),
            const_int(5, five),
            store(five, None, 0),
            poll(),
        ],
        five,
    );
    let stats = place(&mut func);
    assert_eq!(stats.facts_changed, 0);
    assert_eq!(home_writes_in(&func, BlockId(2)), vec![(0, five)]);
    assert_eq!(poll_blocks(&func), vec![BlockId(2)]);
}

/// The body's own read of the home sees the binding.
#[test]
fn a_home_load_reads_the_home() {
    let five = ValueId(5);
    let mut func = loop_function_with_arm(
        ValueId(1),
        vec![home_load(0, ValueId(8)), check()],
        vec![const_int(5, five), store(five, None, 0), poll()],
        five,
    );
    place(&mut func);
    let arm = &func.blocks[&BlockId(5)];
    assert!(is_home_store(&arm.ops[0]));
    assert_eq!(arm.ops[0].operands, vec![ValueId(2)]);
    assert_eq!(arm.ops[1].origin, Some(OpKind::FrameHomeLoad));
}

/// A home that held the parameter may release a finalizer at the loop's
/// first rebinding, so the loop keeps its stores and its poll.
#[test]
fn a_binding_that_may_finalize_keeps_its_store() {
    let five = ValueId(5);
    let mut func = loop_function(
        ValueId(0),
        vec![const_int(5, five), store(five, None, 0), poll()],
        five,
    );
    let stats = place(&mut func);
    assert_eq!(stats.facts_changed, 0);
    assert_eq!(home_writes_in(&func, BlockId(2)), vec![(0, five)]);
    assert_eq!(poll_blocks(&func), vec![BlockId(2)]);
}

/// A home store raises nothing, by its kind: boxing into a home is a
/// fixed-size allocation.
#[test]
fn a_home_store_is_nothrow() {
    let mut func = loop_function(ValueId(0), vec![poll()], ValueId(1));
    place(&mut func);
    let entry = &func.blocks[&BlockId(0)];
    let first = entry.ops.iter().find(|op| is_home_store(op)).unwrap();
    assert!(
        !first.has_proof(ProofKind::Nothrow),
        "no proof: the kind says it"
    );
    let mut effects_types = HashMap::default();
    effects_types.insert(ValueId(0), TirType::DynBox);
    assert!(super::super::effects::op_effects_with_types(first, &effects_types).nothrow);
}

/// A `line` publication writes the location word: no home is written there.
#[test]
fn a_line_publication_reads_no_home() {
    let five = ValueId(5);
    let mut line = copy(OpKind::Line, vec![], vec![]);
    line.attrs.insert("value".into(), AttrValue::Int(4));
    let mut func = loop_function(
        ValueId(1),
        vec![line, const_int(5, five), store(five, None, 0), poll()],
        five,
    );
    place(&mut func);
    assert!(home_writes_in(&func, BlockId(2)).is_empty());
}

fn publication(id: i64) -> TirOp {
    let mut op = op(OpCode::FrameSetLocation, vec![], vec![]);
    op.attrs.insert("value".into(), AttrValue::Int(id));
    op
}

fn publications_in(func: &TirFunction, bid: BlockId) -> Vec<i64> {
    func.blocks[&bid]
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::FrameSetLocation)
        .filter_map(location_of)
        .collect()
}

/// The location word is a frame-record word too: a publication no reader on
/// the loop's normal path sees moves to the poll's service path and the exit,
/// and a call on an arm gets the publication that reaches it.
#[test]
fn a_loop_publishes_its_location_only_where_a_reader_can_run() {
    let five = ValueId(5);
    let mut func = loop_function_with_arm(
        ValueId(1),
        vec![call(ValueId(7)), check()],
        vec![
            publication(14),
            const_int(5, five),
            store(five, None, 0),
            poll(),
        ],
        five,
    );
    func.blocks
        .get_mut(&BlockId(1))
        .unwrap()
        .ops
        .insert(0, publication(7));
    place(&mut func);
    assert!(publications_in(&func, BlockId(1)).is_empty());
    assert!(publications_in(&func, BlockId(6)).is_empty());
    // The arm's call sees the header's publication.
    assert_eq!(publications_in(&func, BlockId(5)), vec![7]);
    let Terminator::CondBranch {
        then_block: cold, ..
    } = func.blocks[&BlockId(6)].terminator
    else {
        panic!("the poll split the latch");
    };
    assert_eq!(publications_in(&func, cold), vec![14]);
    assert_eq!(publications_in(&func, BlockId(4)), vec![7]);
}

/// A reader on an arm inside the loop (a generic slow path), where only the
/// header's carried binding holds the local, writes it under the header's
/// flag in a block split before the reader. The body's normal path still
/// writes no home, so a cold reader no longer pins a store every iteration.
#[test]
fn a_reader_on_an_arm_writes_a_carried_binding_under_the_flag() {
    let five = ValueId(5);
    let mut func = loop_function_with_arm(
        ValueId(1),
        vec![call(ValueId(7)), check()],
        vec![const_int(5, five), store(five, Some(ValueId(6)), 0), poll()],
        ValueId(6),
    );
    // No binding before the loop: only the carried binding holds it at the arm.
    func.blocks.get_mut(&BlockId(0)).unwrap().ops.pop();
    func.value_types.insert(five, TirType::I64);
    func.value_types.insert(ValueId(6), TirType::I64);
    let stats = place(&mut func);
    assert!(stats.facts_changed > 0, "{stats:?}");
    assert!(home_writes_in(&func, BlockId(6)).is_empty());

    let header = &func.blocks[&BlockId(1)];
    let [_, flag, carried] = header.args.as_slice() else {
        panic!("the header carries a flag and a binding: {:?}", header.args);
    };
    let Terminator::CondBranch {
        cond,
        then_block: write,
        else_block: cont,
        ..
    } = func.blocks[&BlockId(5)].terminator
    else {
        panic!(
            "the arm tests the flag before its reader: {:?}",
            func.blocks[&BlockId(5)]
        );
    };
    assert_eq!(cond, flag.id);
    assert_eq!(home_writes_in(&func, write), vec![(0, carried.id)]);
    assert!(matches!(
        func.blocks[&write].terminator,
        Terminator::Branch { target, .. } if target == cont
    ));
    assert_eq!(func.blocks[&cont].ops[0].opcode, OpCode::Call);
}

/// A strip-mined counted loop (`poll_strip_mining`): the body has no poll;
/// the exit test runs against a chunk limit, and a boundary block re-tests the
/// real bound, polls once and re-enters the header with its own binding. The
/// body still writes no home: the poll's service writes the header's binding,
/// which reaches the boundary through the header.
///
/// ```text
/// bb0: home[0] = %1; br bb1(%1, %1)
/// bb1(%2 i, %20 limit): %3 = %2 < %20; cond_br %3, bb2, bb5
/// bb2: %5 = %2 + 1; home[0] = %5 -> %6; br bb1(%6, %20)
/// bb5: %7 = %2 < %21; cond_br %7, bb6, bb4      (%21: the real bound)
/// bb6: poll; br bb7(%21)
/// bb7(%22 next): br bb1(%2, %22)
/// ```
/// `for_style`: the body binds the counter before it steps it (a `for` loop
/// binds `i`, then passes `i + 1`), so the binding is no header parameter and
/// the header must carry it.
fn strip_mined_loop(for_style: bool) -> TirFunction {
    let mut func = loop_function(ValueId(1), vec![], ValueId(1));
    let (i, limit, cond, one, sum, view) = (
        ValueId(2),
        ValueId(20),
        ValueId(3),
        ValueId(4),
        ValueId(5),
        ValueId(6),
    );
    let (bound, real, next) = (ValueId(21), ValueId(7), ValueId(22));
    for (value, ty) in [
        (limit, TirType::I64),
        (cond, TirType::Bool),
        (one, TirType::I64),
        (sum, TirType::I64),
        (view, TirType::I64),
        (bound, TirType::I64),
        (real, TirType::Bool),
        (next, TirType::I64),
    ] {
        func.value_types.insert(value, ty);
    }
    let entry = func.blocks.get_mut(&BlockId(0)).unwrap();
    entry.ops.push(const_int(1000, bound));
    entry.terminator = Terminator::Branch {
        target: BlockId(1),
        args: vec![ValueId(1), ValueId(1)],
    };
    func.blocks.insert(
        BlockId(1),
        block(
            1,
            vec![(i, TirType::I64), (limit, TirType::I64)],
            vec![op(OpCode::Lt, vec![i, limit], vec![cond])],
            Terminator::CondBranch {
                cond,
                then_block: BlockId(2),
                then_args: vec![],
                else_block: BlockId(5),
                else_args: vec![],
            },
        ),
    );
    func.blocks.insert(
        BlockId(2),
        block(
            2,
            vec![],
            if for_style {
                vec![store(i, Some(view), 0), const_int(1, one), {
                    let mut add = op(OpCode::Add, vec![view, one], vec![sum]);
                    add.mark_proof(ProofKind::InlineInt);
                    add
                }]
            } else {
                vec![
                    const_int(1, one),
                    {
                        let mut add = op(OpCode::Add, vec![i, one], vec![sum]);
                        add.mark_proof(ProofKind::InlineInt);
                        add
                    },
                    store(sum, Some(view), 0),
                ]
            },
            Terminator::Branch {
                target: BlockId(1),
                args: vec![if for_style { sum } else { view }, limit],
            },
        ),
    );
    func.blocks.insert(
        BlockId(5),
        block(
            5,
            vec![],
            vec![op(OpCode::Lt, vec![i, bound], vec![real])],
            Terminator::CondBranch {
                cond: real,
                then_block: BlockId(6),
                then_args: vec![],
                else_block: BlockId(4),
                else_args: vec![],
            },
        ),
    );
    func.blocks.insert(
        BlockId(6),
        block(
            6,
            vec![],
            vec![poll()],
            Terminator::Branch {
                target: BlockId(7),
                args: vec![bound],
            },
        ),
    );
    func.blocks.insert(
        BlockId(7),
        block(
            7,
            vec![(next, TirType::I64)],
            vec![],
            Terminator::Branch {
                target: BlockId(1),
                args: vec![i, next],
            },
        ),
    );
    func
}

#[test]
fn a_strip_mined_loop_writes_its_home_at_the_boundary_poll() {
    for for_style in [false, true] {
        let mut func = strip_mined_loop(for_style);
        let i = ValueId(2);
        place(&mut func);
        assert!(
            home_writes_in(&func, BlockId(2)).is_empty(),
            "the poll-free body writes no home: {:?}",
            func.blocks[&BlockId(2)].ops
        );
        // The poll's service (the boundary's split) writes the header's
        // binding: the parameter itself, or the parameter the header gains to
        // carry it.
        let writes: Vec<_> = func
            .blocks
            .keys()
            .copied()
            .filter(|bid| *bid != BlockId(0) && *bid != BlockId(2))
            .filter(|bid| {
                home_writes_in(&func, *bid)
                    .iter()
                    .any(|(slot, _)| *slot == 0)
            })
            .collect();
        assert!(
            !writes.is_empty(),
            "for_style={for_style}: the boundary's poll writes the binding"
        );
        if !for_style {
            assert!(
                writes
                    .iter()
                    .any(|bid| home_writes_in(&func, *bid).contains(&(0, i)))
            );
        }
    }
}

/// The binding query: the loop's header joins `%1` from the entry and the
/// body's `%5` through its parameter `%2`, so home 0 holds `%2` there; the
/// body rebinds it; home 1 is bound in the body and emptied by a `del` before
/// the latch, so the header finds it empty on every path.
#[test]
fn the_binding_query_names_the_value_or_parameter_each_home_holds() {
    let mut clear = copy(OpKind::FrameHomeClear, vec![], vec![]);
    clear.attrs.insert("value".into(), AttrValue::Int(1));
    let func = loop_function(
        ValueId(1),
        vec![
            const_int(1, ValueId(4)),
            op(OpCode::Add, vec![ValueId(2), ValueId(4)], vec![ValueId(5)]),
            store(ValueId(5), None, 0),
            call(ValueId(6)),
            store(ValueId(5), None, 1),
            call(ValueId(7)),
            clear,
        ],
        ValueId(5),
    );
    let bindings =
        HomeBindings::analyze(&func, JoinPolicy::Materialize).expect("the solve settles");
    let homes =
        |block: u32, index: usize| bindings.before(BlockId(block), index).map(<[_]>::to_vec);
    use HomeBinding::{Bound, Unbound};
    // The entry before its store: every home is empty.
    assert_eq!(homes(0, 3), Some(vec![Unbound, Unbound]));
    assert_eq!(homes(1, 0), Some(vec![Bound(ValueId(2)), Unbound]));
    assert_eq!(homes(2, 3), Some(vec![Bound(ValueId(5)), Unbound]));
    assert_eq!(
        homes(2, 6),
        Some(vec![Bound(ValueId(5)), Bound(ValueId(5))])
    );
    assert_eq!(homes(2, 7), Some(vec![Bound(ValueId(5)), Unbound]));
    // The exit sees the header's binding.
    assert_eq!(homes(4, 0), Some(vec![Bound(ValueId(2)), Unbound]));
}

/// Two versions of one loop (as `checked_int_loops` makes them) leave
/// through one exit block. `i`'s home is rebound in each body, so the exit's
/// edges hold it in two values, `%10` from the first header and `%20` from
/// the second, and no parameter of the exit passes it. The binding query
/// names the exit's phi ([`HomeBinding::Joined`]) and each edge's value; a
/// reference held the same way never joins.
fn versioned_loops(second_body_value: TirOp, second_type: TirType) -> TirFunction {
    let mut func = TirFunction::new(
        "f".into(),
        vec![TirType::DynBox],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    func.execution_context = ExecutionContextPolicy::Local;
    func.next_value = 100;
    func.next_block = 10;
    for (value, ty) in [
        (ValueId(1), TirType::I64),
        (ValueId(3), TirType::Bool),
        (ValueId(10), TirType::I64),
        (ValueId(11), TirType::Bool),
        (ValueId(14), TirType::Bool),
        (ValueId(21), TirType::Bool),
        (ValueId(24), TirType::Bool),
        (ValueId(12), TirType::I64),
        (ValueId(13), TirType::I64),
        (ValueId(20), second_type.clone()),
        (ValueId(23), second_type.clone()),
    ] {
        func.value_types.insert(value, ty);
    }
    let entry = func.blocks.get_mut(&BlockId(0)).unwrap();
    entry.ops = vec![
        copy(OpKind::TraceEnterSlot, vec![], vec![]),
        check(),
        const_int(0, ValueId(1)),
        const_int(1, ValueId(12)),
        store(ValueId(1), None, 0),
        const_bool(true, ValueId(3)),
    ];
    entry.terminator = Terminator::CondBranch {
        cond: ValueId(3),
        then_block: BlockId(1),
        then_args: vec![ValueId(1)],
        else_block: BlockId(5),
        else_args: vec![ValueId(1)],
    };
    let header = |id: u32, param: ValueId, test: ValueId, body: u32| {
        block(
            id,
            vec![(param, TirType::I64)],
            vec![const_bool(true, test)],
            Terminator::CondBranch {
                cond: test,
                then_block: BlockId(body),
                then_args: vec![],
                else_block: BlockId(7),
                else_args: vec![],
            },
        )
    };
    func.blocks
        .insert(BlockId(1), header(1, ValueId(10), ValueId(11), 2));
    func.blocks.insert(
        BlockId(2),
        block(
            2,
            vec![],
            vec![
                op(
                    OpCode::CheckedAdd,
                    vec![ValueId(10), ValueId(12)],
                    vec![ValueId(13), ValueId(14)],
                ),
                store(ValueId(13), None, 0),
            ],
            Terminator::Branch {
                target: BlockId(1),
                args: vec![ValueId(13)],
            },
        ),
    );
    let mut second = block(
        5,
        vec![],
        vec![const_bool(true, ValueId(21))],
        Terminator::Unreachable,
    );
    second.args = vec![crate::tir::values::TirValue {
        id: ValueId(20),
        ty: second_type,
    }];
    second.terminator = Terminator::CondBranch {
        cond: ValueId(21),
        then_block: BlockId(6),
        then_args: vec![],
        else_block: BlockId(7),
        else_args: vec![],
    };
    func.blocks.insert(BlockId(5), second);
    func.blocks.insert(
        BlockId(6),
        block(
            6,
            vec![],
            vec![second_body_value, store(ValueId(23), None, 0)],
            Terminator::Branch {
                target: BlockId(5),
                args: vec![ValueId(23)],
            },
        ),
    );
    func.blocks.insert(BlockId(7), exit_block(7));
    func.blocks.insert(BlockId(9), exit_block(9));
    func.label_id_map.insert(9, HANDLER_LABEL);
    func
}

#[test]
fn a_versioned_loop_exit_joins_the_two_values_of_its_counter() {
    let func = versioned_loops(
        op(
            OpCode::CheckedAdd,
            vec![ValueId(20), ValueId(12)],
            vec![ValueId(23), ValueId(24)],
        ),
        TirType::I64,
    );
    let bindings =
        HomeBindings::analyze(&func, JoinPolicy::Materialize).expect("the solve settles");
    assert_eq!(
        bindings.before(BlockId(7), 0).map(<[_]>::to_vec),
        Some(vec![HomeBinding::Joined(BlockId(7))])
    );
    let mut edges = bindings
        .joins
        .get(&(BlockId(7), 0))
        .expect("the exit joins home 0")
        .edges
        .clone();
    edges.sort_by_key(|edge| edge.pred);
    assert_eq!(
        edges,
        vec![
            JoinEdge {
                pred: BlockId(1),
                index: 1,
                binding: HomeBinding::Bound(ValueId(10)),
            },
            JoinEdge {
                pred: BlockId(5),
                index: 1,
                binding: HomeBinding::Bound(ValueId(20)),
            },
        ]
    );
    // Placement keeps the word unknown there: it writes no joined binding.
    let mut placed = func.clone();
    place(&mut placed);
    assert!(
        placed.blocks[&BlockId(7)].args.is_empty(),
        "placement adds no parameter for a join"
    );
}

#[test]
fn a_reference_held_in_two_values_never_joins() {
    let func = versioned_loops(call(ValueId(23)), TirType::DynBox);
    let bindings =
        HomeBindings::analyze(&func, JoinPolicy::Materialize).expect("the solve settles");
    assert_eq!(
        bindings.before(BlockId(7), 0).map(<[_]>::to_vec),
        Some(vec![HomeBinding::Unknown])
    );
    assert!(!bindings.joins.contains_key(&(BlockId(7), 0)));
}

/// The third path joins two incoming integer values, then meets a separately
/// stored word at the next block. The latter phi needs one scalar type on
/// every path, even when its predecessor already holds a phi.
#[test]
fn nested_frame_home_joins_require_one_scalar_type_on_every_edge() {
    for (last_type, last_value, should_join) in [
        (TirType::Bool, const_bool(true, ValueId(42)), false),
        (TirType::I64, const_int(42, ValueId(42)), true),
    ] {
        let mut func = TirFunction::new(
            "nested".into(),
            vec![TirType::Bool],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        func.execution_context = ExecutionContextPolicy::Local;
        func.next_value = 50;
        func.next_block = 10;
        let branch = |target| Terminator::Branch {
            target: BlockId(target),
            args: vec![],
        };
        let choose = |a, b| Terminator::CondBranch {
            cond: ValueId(0),
            then_block: BlockId(a),
            then_args: vec![],
            else_block: BlockId(b),
            else_args: vec![],
        };
        let entry = func.blocks.get_mut(&BlockId(0)).unwrap();
        entry.ops.push(copy(OpKind::TraceEnterSlot, vec![], vec![]));
        entry.terminator = choose(1, 4);
        func.blocks
            .insert(BlockId(1), block(1, vec![], vec![], choose(2, 3)));
        for (id, value) in [(2, ValueId(40)), (3, ValueId(41))] {
            func.value_types.insert(value, TirType::I64);
            func.blocks.insert(
                BlockId(id),
                block(
                    id,
                    vec![],
                    vec![const_int(i64::from(id), value), store(value, None, 0)],
                    branch(5),
                ),
            );
        }
        func.value_types.insert(ValueId(42), last_type);
        func.blocks.insert(
            BlockId(4),
            block(
                4,
                vec![],
                vec![last_value, store(ValueId(42), None, 0)],
                branch(6),
            ),
        );
        func.blocks
            .insert(BlockId(5), block(5, vec![], vec![], branch(6)));
        func.blocks.insert(BlockId(6), exit_block(6));
        let bindings =
            HomeBindings::analyze(&func, JoinPolicy::Materialize).expect("the solve settles");
        assert_eq!(
            bindings.before(BlockId(5), 0),
            Some([HomeBinding::Joined(BlockId(5))].as_slice())
        );
        let expected = if should_join {
            HomeBinding::Joined(BlockId(6))
        } else {
            HomeBinding::Unknown
        };
        assert_eq!(bindings.before(BlockId(6), 0), Some([expected].as_slice()));
    }
}

/// A planned allocation of a quiet class (design 79, fact 1).
fn quiet_allocation(class: ValueId, result: ValueId) -> TirOp {
    let mut op = op(OpCode::ObjectAllocPlanned, vec![class], vec![result]);
    op.attrs.insert("value".into(), AttrValue::Int(24));
    op.set_routing(molt_ir::tir::op_routing::OpRouting {
        class_definition: Some(molt_ir::tir::op_routing::ClassDefinition::from(
            "class:m:Point",
        )),
        ..Default::default()
    });
    op.mark_proof(ProofKind::ReleaseUnobservable);
    op
}

/// Owned placement (design 79, part 3): a quiet instance's home store leaves
/// the loop's normal path. The allocation is fixed-size and raises nothing,
/// so it is no reader and has no check; the home is written only on the
/// poll's cold path and the loop's exit.
#[test]
fn a_quiet_owned_binding_is_written_on_poll_and_exit_paths_only() {
    let object = ValueId(10);
    let mut func = loop_function(
        ValueId(1),
        vec![
            quiet_allocation(ValueId(5), object),
            store(object, None, 1),
            poll(),
        ],
        ValueId(2),
    );
    func.blocks
        .get_mut(&BlockId(0))
        .unwrap()
        .ops
        .insert(2, op(OpCode::ConstNone, vec![], vec![ValueId(5)]));
    func.value_types.insert(object, TirType::DynBox);
    let stats = run(
        &mut func,
        &mut AnalysisManager::new(),
        true,
        Bindings::Owned,
    );
    assert!(
        stats.ops_removed > 0 || stats.values_changed > 0,
        "{stats:?}"
    );
    let body = &func.blocks[&BlockId(2)];
    assert!(
        !body
            .ops
            .iter()
            .any(|op| is_home_store(op) && op.operands == [object]),
        "the normal path writes no home: {:?}",
        body.ops
    );
    // The allocation sends nothing to the handler: only the poll's cold
    // path and the exit write the slot.
    let writes = func
        .blocks
        .values()
        .filter(|block| {
            block
                .ops
                .iter()
                .any(|op| is_home_store(op) && home_slot(op) == Some(1))
        })
        .count();
    assert!(
        writes >= 2,
        "the poll's cold path and the exit write the home"
    );
    assert!(
        !body
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::CheckException && !op.is_async_work_poll()),
        "the allocation has no check"
    );
}

/// A loop holding an owned value whose release may run code keeps every
/// owned home store: drop insertion's later release could observe a stale
/// home.
#[test]
fn a_loop_with_an_unquiet_owned_value_keeps_its_owned_stores() {
    let object = ValueId(10);
    let mut allocation = quiet_allocation(ValueId(5), object);
    allocation
        .attrs
        .remove(ProofKind::ReleaseUnobservable.attr());
    let mut func = loop_function(
        ValueId(1),
        vec![allocation, check(), store(object, None, 1), poll()],
        ValueId(2),
    );
    func.blocks
        .get_mut(&BlockId(0))
        .unwrap()
        .ops
        .insert(2, op(OpCode::ConstNone, vec![], vec![ValueId(5)]));
    func.value_types.insert(object, TirType::DynBox);
    run(
        &mut func,
        &mut AnalysisManager::new(),
        true,
        Bindings::Owned,
    );
    assert!(
        func.blocks[&BlockId(2)]
            .ops
            .iter()
            .any(|op| is_home_store(op) && op.operands == [object])
    );
}
