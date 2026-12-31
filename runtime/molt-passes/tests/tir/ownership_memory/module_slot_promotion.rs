use molt_ir::FunctionId;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_passes::tir::blocks::{BlockId, Terminator, TirBlock};
use molt_passes::tir::function::{ModuleReach, TirFunction, TirModule};
use molt_passes::tir::ops::{OpCode, TirOp};
use molt_passes::tir::passes::alias_analysis::AliasAnalysisResult;
use molt_passes::tir::passes::module_slot_promotion::run_module_slot_promotion;
use molt_passes::tir::types::TirType;
use molt_passes::tir::values::ValueId;

fn op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    TirOp::new(opcode, operands, results)
}

fn const_str(func: &mut TirFunction, s: &str) -> (TirOp, ValueId) {
    let r = func.fresh_value();
    let o = TirOp::const_str(s, r);
    (o, r)
}

fn const_int(func: &mut TirFunction, v: i64) -> (TirOp, ValueId) {
    let r = func.fresh_value();
    let o = TirOp::const_int(v, r);
    func.value_types.insert(r, TirType::I64);
    (o, r)
}

/// The bench_sum chunk shape: preheader sets total/i/N as module attrs,
/// a jump-shaped while loop reads/writes them per iteration with a
/// CheckException (handler label 7 → block 4), exit reads total.
fn module_loop_func() -> TirFunction {
    let mut f = TirFunction::new(
        "chunk".into(),
        vec![TirType::DynBox],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let m = ValueId(0);
    let header = f.fresh_block();
    let body = f.fresh_block();
    let exit = f.fresh_block();
    let handler = f.fresh_block();

    // Preheader (entry): total = 0; i = 0; N = 100.
    let (ct0, ct0v) = const_str(&mut f, "total");
    let (zero_op, zero) = const_int(&mut f, 0);
    let (ci0, ci0v) = const_str(&mut f, "i");
    let (cn0, cn0v) = const_str(&mut f, "N");
    let (n_op, nval) = const_int(&mut f, 100);
    {
        let e = f.entry_block;
        let entry = f.block_mut(e);
        entry.ops = vec![
            ct0,
            zero_op,
            op(OpCode::ModuleSetAttr, vec![m, ct0v, zero], vec![]),
            ci0,
            op(OpCode::ModuleSetAttr, vec![m, ci0v, zero], vec![]),
            cn0,
            n_op,
            op(OpCode::ModuleSetAttr, vec![m, cn0v, nval], vec![]),
        ];
        entry.terminator = Terminator::Branch {
            target: header,
            args: vec![],
        };
    }

    // Header: vi = get i; vn = get N; cond = Lt(vi, vn); CondBranch.
    let (ci1, ci1v) = const_str(&mut f, "i");
    let vi = f.fresh_value();
    let (cn1, cn1v) = const_str(&mut f, "N");
    let vn = f.fresh_value();
    let cond = f.fresh_value();
    f.insert_block(TirBlock {
        id: header,
        args: vec![],
        ops: vec![
            ci1,
            op(OpCode::ModuleGetAttr, vec![m, ci1v], vec![vi]),
            cn1,
            op(OpCode::ModuleGetAttr, vec![m, cn1v], vec![vn]),
            op(OpCode::Lt, vec![vi, vn], vec![cond]),
        ],
        terminator: Terminator::CondBranch {
            cond,
            then_block: body,
            then_args: vec![],
            else_block: exit,
            else_args: vec![],
        },
    });

    // Body: vt = get total; sum = Add(vt, vi); CheckException(label 7);
    // set total = sum; ni = Add(vi, 1); set i = ni; Branch header.
    let (ct1, ct1v) = const_str(&mut f, "total");
    let vt = f.fresh_value();
    let sum = f.fresh_value();
    let (ct2, ct2v) = const_str(&mut f, "total");
    let (one_op, one) = const_int(&mut f, 1);
    let ni = f.fresh_value();
    let (ci2, ci2v) = const_str(&mut f, "i");
    let mut check = op(OpCode::CheckException, vec![], vec![]);
    check.set_exception_label(Some(7));
    // Lifted checks name their edge kind; promotion deletes the name constants
    // in front of this one, which were its only untyped source.
    check.set_exception_edge_kind(molt_passes::tir::op_kinds_generated::ExceptionEdgeKind::Origin);
    f.insert_block(TirBlock {
        id: body,
        args: vec![],
        ops: vec![
            ct1,
            op(OpCode::ModuleGetAttr, vec![m, ct1v], vec![vt]),
            op(OpCode::Add, vec![vt, vi], vec![sum]),
            check,
            ct2,
            op(OpCode::ModuleSetAttr, vec![m, ct2v, sum], vec![]),
            one_op,
            op(OpCode::Add, vec![vi, one], vec![ni]),
            ci2,
            op(OpCode::ModuleSetAttr, vec![m, ci2v, ni], vec![]),
        ],
        terminator: Terminator::Branch {
            target: header,
            args: vec![],
        },
    });

    // Exit: r = get total; return r.
    let (ct3, ct3v) = const_str(&mut f, "total");
    let r = f.fresh_value();
    f.insert_block(TirBlock {
        id: exit,
        args: vec![],
        ops: vec![ct3, op(OpCode::ModuleGetAttr, vec![m, ct3v], vec![r])],
        terminator: Terminator::Return { values: vec![r] },
    });

    // Handler (label 7): bare return (the function exception exit).
    f.insert_block(TirBlock {
        id: handler,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    });
    f.label_id_map.insert(handler.0, 7);
    f
}

fn count_module_ops_in(func: &TirFunction, blocks: &[BlockId]) -> usize {
    blocks
        .iter()
        .map(|b| {
            func.block(*b)
                .ops
                .iter()
                .filter(|o| matches!(o.opcode, OpCode::ModuleGetAttr | OpCode::ModuleSetAttr))
                .count()
        })
        .sum()
}

#[test]
fn promotes_bench_sum_shaped_loop() {
    let f = module_loop_func();
    let header = BlockId(1);
    let body = BlockId(2);
    let mut module = TirModule::with_own_table("m", vec![f]);
    let mut open = module.clone();
    open.reach = ModuleReach::Open;
    let (_, changed) = run_module_slot_promotion(&Default::default(), &mut open);
    assert!(changed.is_empty(), "an unseen thread can read the slots");
    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);

    assert_eq!(changed, vec![FunctionId(0)], "function promoted");
    assert_eq!(stats.slots_promoted, 3, "total, i, N promoted");
    assert_eq!(stats.ops_eliminated, 5, "3 gets + 2 sets eliminated");
    let f = &module.functions[0];
    assert_eq!(
        count_module_ops_in(f, &[header, body]),
        0,
        "no module-attr traffic left inside the loop"
    );
    assert_eq!(f.block(header).args.len(), 3, "carried phis added");
    // The merged function is structurally valid SSA.
    molt_passes::tir::verify::verify_function(f)
        .unwrap_or_else(|e| panic!("promoted fn invalid: {e:?}"));
    // A compensation block exists: some block (â‰  original handler) carries
    // ModuleSetAttr ops AND branches to the handler block (BlockId(4)).
    let handler = BlockId(4);
    let comp_exists = f.blocks().any(|b| {
        b.id != handler
            && b.ops.iter().any(|o| o.opcode == OpCode::ModuleSetAttr)
            && matches!(
                &b.terminator,
                Terminator::Branch { target, .. } if *target == handler
            )
    });
    assert!(comp_exists, "CheckException compensation block present");
    // The exit path stores the dirty slots back (an edge block with sets
    // branching to the original exit block).
    let exit = BlockId(3);
    let exit_store_exists = f.blocks().any(|b| {
        b.id != exit
            && b.ops.iter().any(|o| o.opcode == OpCode::ModuleSetAttr)
            && matches!(
                &b.terminator,
                Terminator::Branch { target, .. } if *target == exit
            )
    });
    assert!(exit_store_exists, "exit-edge store-back block present");
}

#[test]
fn annotation_only_module_arithmetic_refuses_promotion() {
    let mut f = module_loop_func();
    let annotated_zero = crate::fixture_support::append_parameter(&mut f, TirType::I64);
    let annotated_n = crate::fixture_support::append_parameter(&mut f, TirType::I64);
    {
        let entry = f.block_mut(f.entry_block);
        entry.ops[2].operands[2] = annotated_zero;
        entry.ops[4].operands[2] = annotated_zero;
        entry.ops[7].operands[2] = annotated_n;
    }
    let before = format!("{f:?}");
    let mut module = TirModule::with_own_table("m", vec![f]);

    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);

    assert!(
        changed.is_empty(),
        "annotations do not disprove Add callbacks"
    );
    assert_eq!(stats.slots_promoted, 0);
    assert_eq!(format!("{:?}", module.functions[0]), before);
}

#[test]
fn unknown_loop_writer_refuses_transaction_without_mutation() {
    let mut f = module_loop_func();
    let unknown = crate::fixture_support::append_parameter(&mut f, TirType::DynBox);
    f.block_mut(BlockId(2)).ops[5].operands[2] = unknown;
    let before = format!("{f:?}");
    let mut module = TirModule::with_own_table("m", vec![f]);

    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);

    assert!(
        changed.is_empty(),
        "an unknown mutable-slot writer must refuse"
    );
    assert_eq!(stats.slots_promoted, 0);
    assert_eq!(format!("{:?}", module.functions[0]), before);
}

#[test]
fn preheader_async_work_poll_refuses_transaction_without_mutation() {
    let mut f = module_loop_func();
    let mut poll = op(OpCode::CheckException, vec![], vec![]);
    poll.set_exception_label(Some(7));
    assert!(poll.mark_async_work_poll());
    f.block_mut(f.entry_block).ops.push(poll);
    molt_passes::tir::verify::verify_function(&f)
        .expect("valid preheader callback-control fixture");
    let before = format!("{f:?}");
    let mut module = TirModule::with_own_table("m", vec![f]);

    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);

    assert!(
        changed.is_empty(),
        "a preheader poll can mutate module slots"
    );
    assert_eq!(stats.slots_promoted, 0);
    assert_eq!(format!("{:?}", module.functions[0]), before);
}

#[test]
fn unresolved_dirty_check_refuses_transaction_without_mutation() {
    let mut f = module_loop_func();
    f.label_id_map.clear();
    let before = format!("{f:?}");
    let mut module = TirModule::with_own_table("m", vec![f]);

    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);

    assert!(
        changed.is_empty(),
        "dirty state needs a resolvable compensation"
    );
    assert_eq!(stats.slots_promoted, 0);
    assert_eq!(format!("{:?}", module.functions[0]), before);
}

#[test]
fn threading_reachability_disables_promotion_module_wide() {
    for runtime in [None, Some(RuntimeFn::ThreadSpawnShared)] {
        let mut spawner = TirFunction::new(
            "spawner".into(),
            vec![TirType::DynBox; runtime.map_or(0, RuntimeFn::params)],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let result = spawner.fresh_value();
        spawner.value_types.insert(result, TirType::DynBox);
        let entry_block = spawner.entry_block;
        let observer = match runtime {
            Some(runtime) => {
                let args = spawner
                    .block(entry_block)
                    .args
                    .iter()
                    .map(|arg| arg.id)
                    .collect();
                op(OpCode::Call, args, vec![result]).with_runtime(Some(runtime))
            }
            None => op(OpCode::ModuleSlot, vec![], vec![result])
                .with_name(spawner.intern_name("threading")),
        };
        let entry = spawner.block_mut(entry_block);
        entry.ops = vec![observer];
        entry.terminator = Terminator::Return { values: vec![] };
        let mut module = TirModule::with_own_table("m", vec![module_loop_func(), spawner]);
        let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);
        assert!(changed.is_empty(), "threading gate on {runtime:?}");
        assert_eq!(stats.slots_promoted, 0);
    }
}

#[test]
fn thread_intrinsic_name_string_alone_does_not_refuse() {
    // The always-linked stdlib wrapper bodies carry `molt_thread_*` NAME
    // STRINGS (annotations, require_intrinsic args). A mere string must NOT
    // refuse promotion â€” only an Import of threading/_thread or a direct
    // molt_thread_* CALL does. (The over-broad string heuristic refused
    // every program: the needs_inlining trap, round two.)
    let f = module_loop_func();
    let mut g = TirFunction::new(
        "wrapper".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let (marker, _) = const_str(&mut g, "molt_thread_spawn");
    {
        let e = g.entry_block;
        let entry = g.block_mut(e);
        entry.ops = vec![marker];
        entry.terminator = Terminator::Return { values: vec![] };
    }
    let mut module = TirModule::with_own_table("m", vec![f, g]);
    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);
    assert_eq!(changed, vec![FunctionId(0)], "string alone is benign");
    assert_eq!(stats.slots_promoted, 3);
}

#[test]
fn call_in_loop_refuses_promotion() {
    let mut f = module_loop_func();
    // Insert an opaque call into the loop body â€” GenericHeap aliases
    // ModuleDict, so the loop must be refused.
    let body = BlockId(2);
    let call = op(OpCode::Call, vec![], vec![]);
    f.block_mut(body).ops.insert(0, call);
    let mut module = TirModule::with_own_table("m", vec![f]);
    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);
    assert!(changed.is_empty(), "opaque call in loop => refusal");
    assert_eq!(stats.slots_promoted, 0);
}

fn typed_field_initialization_loop() -> TirFunction {
    let mut f = module_loop_func();
    let body = BlockId(2);
    let inst = f.fresh_value();
    let (value_op, val) = const_int(&mut f, 1);
    let mut allocation = op(OpCode::Alloc, vec![], vec![inst]);
    allocation.payload = molt_ir::tir::ops::OpPayload::AllocationSize(8);
    let mut fset = op(OpCode::StoreAttr, vec![inst, val], vec![]);
    fset.origin = Some(molt_ir::OpKind::Store);
    fset.payload = molt_ir::tir::ops::OpPayload::FieldOffset(0);
    // Every iteration owns fresh storage. The shared exact-site analysis proves
    // this ordinary store release-neutral; no spelling or synthetic class
    // annotation is allowed to assert initialization.
    f.block_mut(body)
        .ops
        .splice(0..0, [allocation, value_op, fset]);
    f
}

#[test]
fn typed_field_initialization_in_loop_does_not_refuse_promotion() {
    // Raw allocation plus first field publication has no old owner to release
    // and no Python callback. The allocation and store must use one local
    // region, disjoint from ModuleDict, without declaring either op pure.
    let f = typed_field_initialization_loop();
    molt_passes::tir::verify::verify_function(&f).expect("valid fresh-field loop");
    let alias = AliasAnalysisResult::compute(&f);
    let body = &f.block(BlockId(2));
    let expected = molt_passes::tir::passes::alias_analysis::MemRegion::LocalAllocation {
        root: body.ops[0].results[0],
    };
    assert_eq!(alias.region_of(&body.ops[0]), expected);
    assert_eq!(
        alias.region_of(&body.ops[2]),
        molt_passes::tir::passes::alias_analysis::MemRegion::GenericHeap,
        "a context-free query cannot discharge old-value releases"
    );
    let mut am = molt_passes::tir::analysis::AnalysisManager::new();
    let stores = molt_passes::tir::passes::typed_slot_access::for_function(&f, &mut am);
    assert_eq!(
        stores.region_at(&alias, (BlockId(2), 2), &body.ops[2]),
        molt_passes::tir::passes::alias_analysis::MemRegion::Field {
            allocation: Some(body.ops[0].results[0]),
            offset: 0,
        }
    );
    let mut module = TirModule::with_own_table("m", vec![f]);
    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);
    assert_eq!(
        changed,
        vec![FunctionId(0)],
        "callback-free fresh-field initialization does not alias ModuleDict"
    );
    assert_eq!(stats.slots_promoted, 3);
    molt_passes::tir::verify::verify_function(&module.functions[0])
        .expect("valid promoted field loop");
}

#[test]
fn unrelated_raw_allocation_after_module_seeds_keeps_them_available() {
    let mut f = typed_field_initialization_loop();
    let unrelated = f.fresh_value();
    let mut allocation = op(OpCode::Alloc, vec![], vec![unrelated]);
    allocation.payload = molt_ir::tir::ops::OpPayload::AllocationSize(8);
    f.block_mut(f.entry_block).ops.push(allocation);
    molt_passes::tir::verify::verify_function(&f).expect("valid allocation after module seeds");
    let mut module = TirModule::with_own_table("m", vec![f]);
    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);
    assert_eq!(changed, vec![FunctionId(0)]);
    assert_eq!(stats.slots_promoted, 3);
    molt_passes::tir::verify::verify_function(&module.functions[0])
        .expect("valid seeded promotion");
}

#[test]
fn field_initialization_does_not_hide_allocation_or_old_value_callbacks() {
    for boundary in ["object_new_bound", "alloc_class", "guarded_field_set"] {
        let mut f = typed_field_initialization_loop();
        let class = crate::fixture_support::append_parameter(&mut f, TirType::DynBox);
        let definition = match boundary {
            "object_new_bound" => Some("class:test:Fixture"),
            "guarded_field_set" => Some("class:m:Owner"),
            _ => None,
        }
        .map(|symbol| molt_ir::tir::op_routing::ClassDefinition::intern(symbol, f.names_mut()));
        let body = f.block_mut(BlockId(2));
        match boundary {
            "object_new_bound" => {
                body.ops[0].opcode = OpCode::ObjectNewBound;
                body.ops[0].operands = vec![class];
                body.ops[0].set_routing(molt_ir::tir::op_routing::OpRouting {
                    class_definition: definition,
                    ..Default::default()
                });
            }
            "alloc_class" => {
                body.ops[0].opcode = OpCode::Copy;
                body.ops[0].operands = vec![class];
                body.ops[0].origin = Some(molt_ir::OpKind::AllocClass);
            }
            "guarded_field_set" => {
                let store = &mut body.ops[2];
                store.origin = Some(molt_ir::OpKind::GuardedFieldSet);
                store.set_routing(molt_ir::tir::op_routing::OpRouting {
                    class_definition: definition,
                    ..Default::default()
                });
            }
            _ => unreachable!(),
        }
        molt_passes::tir::verify::verify_function(&f).expect("valid callback-control fixture");
        let before = format!("{f:?}");
        let mut module = TirModule::with_own_table("m", vec![f]);
        let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);
        assert!(
            changed.is_empty(),
            "{boundary} must preserve its callback floor"
        );
        assert_eq!(stats.slots_promoted, 0);
        assert_eq!(format!("{:?}", module.functions[0]), before);
    }
}

/// The bench_sum loop with the back-edge poll the pipeline places: the body's
/// last op services signal handlers and pending calls.
fn polled_module_loop_func() -> TirFunction {
    let mut f = module_loop_func();
    let mut poll = op(OpCode::CheckException, vec![], vec![]);
    poll.set_exception_label(Some(7));
    assert!(poll.mark_async_work_poll());
    f.block_mut(BlockId(2)).ops.push(poll);
    molt_passes::tir::verify::verify_function(&f).expect("valid polled loop fixture");
    f
}

fn module_ops(block: &TirBlock) -> Vec<&TirOp> {
    block
        .ops
        .iter()
        .filter(|o| matches!(o.opcode, OpCode::ModuleGetAttr | OpCode::ModuleSetAttr))
        .collect()
}

/// A poll may run a handler that reads or writes any slot. The loop is split:
/// the promoted loop tests for pending work and leaves, with its slots
/// stored, for an unpromoted copy that polls.
#[test]
fn a_loop_poll_versions_the_loop_and_promotes_the_copy_without_polls() {
    let (header, body) = (BlockId(1), BlockId(2));
    let mut module = TirModule::with_own_table("m", vec![polled_module_loop_func()]);
    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);
    assert_eq!(changed, vec![FunctionId(0)]);
    assert_eq!(stats.slots_promoted, 3);
    let f = &module.functions[0];
    molt_passes::tir::verify::verify_function(f)
        .unwrap_or_else(|e| panic!("versioned fn invalid: {e:?}"));

    // The promoted loop: registers only, no poll, one pending-work test.
    assert_eq!(count_module_ops_in(f, &[header, body]), 0);
    assert!(
        [header, body]
            .iter()
            .flat_map(|b| &f.block(*b).ops)
            .all(|o| !o.is_async_work_poll())
    );
    let fast_body = f.block(body);
    let adds: Vec<ValueId> = fast_body
        .ops
        .iter()
        .filter(|o| o.opcode == OpCode::Add)
        .map(|o| o.results[0])
        .collect();
    let [sum, next_i] = adds[..] else {
        panic!("the body keeps its two adds");
    };
    let pending = fast_body.ops.last().expect("the test ends the latch");
    assert_eq!(pending.opcode, OpCode::AsyncWorkPending);
    let Terminator::CondBranch {
        cond,
        then_block: stores,
        then_args,
        else_block: back,
        else_args,
    } = &fast_body.terminator
    else {
        panic!("the latch branches on pending work");
    };
    assert_eq!(pending.results, vec![*cond]);
    assert!(then_args.is_empty() && else_args.is_empty());
    // The back edge is unconditional and carries the three slots.
    let back = f.block(*back);
    assert!(back.ops.is_empty());
    assert!(matches!(
        &back.terminator,
        Terminator::Branch { target, args } if *target == header && args.len() == 3
    ));

    // On pending work the dirty slots are stored with this iteration's
    // values, then control enters the copy's header.
    let stores = f.block(*stores);
    let stored: Vec<ValueId> = module_ops(stores).iter().map(|o| o.operands[2]).collect();
    assert_eq!(stored.len(), 2, "total and i are dirty; N is not");
    assert!(stored.contains(&sum) && stored.contains(&next_i));
    let Terminator::Branch {
        target: slow_header,
        ..
    } = &stores.terminator
    else {
        panic!("the store-back block enters the copy");
    };
    assert_ne!(*slow_header, header);

    // The copy is the loop as written: it reads every slot from the module,
    // polls, and returns to its own header.
    let slow_header_block = f.block(*slow_header);
    assert_eq!(module_ops(slow_header_block).len(), 2, "i and N are read");
    let Terminator::CondBranch {
        then_block: slow_body,
        ..
    } = &slow_header_block.terminator
    else {
        panic!("the copy keeps the loop test");
    };
    let slow_body_block = f.block(*slow_body);
    assert_eq!(module_ops(slow_body_block).len(), 3);
    assert_eq!(
        slow_body_block
            .ops
            .iter()
            .filter(|o| o.is_async_work_poll())
            .count(),
        1
    );
    assert!(matches!(
        &slow_body_block.terminator,
        Terminator::Branch { target, .. } if target == slow_header
    ));
}

#[test]
fn a_polled_loop_whose_value_is_read_after_it_refuses_without_mutation() {
    let exit = BlockId(3);
    let escape = |mut f: TirFunction| {
        let cond = f.block(BlockId(1)).ops[4].results[0];
        f.block_mut(exit).terminator = Terminator::Return { values: vec![cond] };
        f
    };
    // Without a poll the same escape promotes: one loop needs no merge.
    let mut plain = TirModule::with_own_table("m", vec![escape(module_loop_func())]);
    assert_eq!(
        run_module_slot_promotion(&Default::default(), &mut plain).1,
        vec![FunctionId(0)]
    );

    let f = escape(polled_module_loop_func());
    let before = format!("{f:?}");
    let mut module = TirModule::with_own_table("m", vec![f]);
    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);
    assert!(changed.is_empty(), "two loop copies would need a merge");
    assert_eq!(stats.slots_promoted, 0);
    assert_eq!(format!("{:?}", module.functions[0]), before);
}

#[test]
fn a_polled_loop_with_a_conditional_back_edge_refuses_without_mutation() {
    let (header, body, exit) = (BlockId(1), BlockId(2), BlockId(3));
    let mut f = polled_module_loop_func();
    let cond = f.block(header).ops[4].results[0];
    f.block_mut(body).terminator = Terminator::CondBranch {
        cond,
        then_block: header,
        then_args: vec![],
        else_block: exit,
        else_args: vec![],
    };
    let before = format!("{f:?}");
    let mut module = TirModule::with_own_table("m", vec![f]);
    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);
    assert!(changed.is_empty());
    assert_eq!(stats.slots_promoted, 0);
    assert_eq!(format!("{:?}", module.functions[0]), before);
}

/// GVN shares the name constant of an in-loop access with the access after the
/// loop (`while i < N: ...` then `print(i)`). The constant moves above the
/// loop, so both copies and the exit read one definition.
#[test]
fn a_name_constant_read_after_a_polled_loop_is_hoisted_not_refused() {
    let (header, exit) = (BlockId(1), BlockId(3));
    let mut f = polled_module_loop_func();
    let shared_name = f.block(header).ops[0].results[0];
    assert_eq!(f.block(header).ops[0].opcode, OpCode::ConstStr);
    {
        // The exit reads `i` through the header's name constant.
        let exit_block = f.block_mut(exit);
        exit_block.ops.remove(0);
        exit_block.ops[0].operands[1] = shared_name;
    }
    molt_passes::tir::verify::verify_function(&f).expect("valid shared-name fixture");
    let mut module = TirModule::with_own_table("m", vec![f]);
    let (stats, changed) = run_module_slot_promotion(&Default::default(), &mut module);
    assert_eq!(changed, vec![FunctionId(0)]);
    assert_eq!(stats.slots_promoted, 3);
    let f = &module.functions[0];
    molt_passes::tir::verify::verify_function(f)
        .unwrap_or_else(|e| panic!("versioned fn invalid: {e:?}"));
    let defined_in = |bid: BlockId| {
        f.block(bid)
            .ops
            .iter()
            .any(|o| o.results.contains(&shared_name))
    };
    assert!(
        defined_in(f.entry_block),
        "the name is built above the loop"
    );
    assert!(!defined_in(header));
    assert_eq!(count_module_ops_in(f, &[header, BlockId(2)]), 0);
}
