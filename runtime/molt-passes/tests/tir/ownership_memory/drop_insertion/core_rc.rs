use super::*;

#[test]
fn borrowed_parameter_return_publishes_one_owned_result() {
    let mut func = TirFunction::new(
        "return_borrowed_param".into(),
        vec![TirType::DynBox],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let param = func.blocks[&entry].args[0].id;
    func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return {
        values: vec![param],
    };

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    let ops = &func.blocks[&entry].ops;
    assert_eq!(
        ops.iter()
            .filter(|op| op.opcode == OpCode::IncRef && op.operands == vec![param])
            .count(),
        1,
        "a +0 borrowed parameter needs exactly one callee-side return owner"
    );
    assert!(
        !ops.iter()
            .any(|op| op.opcode == OpCode::DecRef && op.operands == vec![param])
    );
}

#[test]
fn transparent_parameter_alias_return_publishes_once_and_deduplicates_root() {
    let mut func = TirFunction::new(
        "return_borrowed_alias".into(),
        vec![TirType::DynBox],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let param = func.blocks[&entry].args[0].id;
    let alias = func.fresh_value();
    func.value_types.insert(alias, TirType::DynBox);
    let attrs = AttrDict::default();

    let block = func.blocks.get_mut(&entry).unwrap();
    block.ops.push(TirOp {
        origin: Some(molt_ir::OpKind::LoadVar),
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Copy,
        operands: vec![param],
        results: vec![alias],
        attrs,
        source_span: None,
    });
    block.terminator = Terminator::Return {
        values: vec![alias, alias],
    };

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    let ops = &func.blocks[&entry].ops;
    assert_eq!(
        ops.iter()
            .filter(|op| op.opcode == OpCode::IncRef && op.operands == vec![alias])
            .count(),
        1,
        "transparent aliases share one borrowed root and one publication edge"
    );
}

#[test]
fn fresh_and_raw_returns_do_not_gain_publication_retains() {
    let mut fresh_func = TirFunction::new(
        "return_fresh".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let fresh_entry = fresh_func.entry_block;
    let fresh = fresh_func.fresh_value();
    fresh_func.value_types.insert(fresh, TirType::DynBox);
    fresh_func
        .blocks
        .get_mut(&fresh_entry)
        .unwrap()
        .ops
        .push(named_call("fixture_external_call", vec![], vec![fresh]));
    fresh_func.blocks.get_mut(&fresh_entry).unwrap().terminator = Terminator::Return {
        values: vec![fresh],
    };
    let mut am = AnalysisManager::new();
    run(&mut fresh_func, &mut am);
    assert!(
        !fresh_func.blocks[&fresh_entry]
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::IncRef && op.operands == vec![fresh])
    );

    let mut raw_func = TirFunction::new(
        "return_raw".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let raw_entry = raw_func.entry_block;
    let raw = raw_func.fresh_value();
    raw_func.value_types.insert(raw, TirType::I64);
    let mut const_attrs = AttrDict::default();
    const_attrs.insert("value".into(), AttrValue::Int(7));
    raw_func
        .blocks
        .get_mut(&raw_entry)
        .unwrap()
        .ops
        .push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ConstInt,
            operands: vec![],
            results: vec![raw],
            attrs: const_attrs,
            source_span: None,
        });
    raw_func.blocks.get_mut(&raw_entry).unwrap().terminator =
        Terminator::Return { values: vec![raw] };
    let mut am = AnalysisManager::new();
    run(&mut raw_func, &mut am);
    assert!(
        !raw_func.blocks[&raw_entry]
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::IncRef)
    );
}

#[test]
fn borrowed_branch_input_is_owned_at_phi_edge_not_republished_at_return() {
    let mut func = TirFunction::new(
        "return_borrowed_phi".into(),
        vec![TirType::DynBox],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let param = func.blocks[&entry].args[0].id;
    let ret_block = func.fresh_block();
    let phi = func.fresh_value();
    func.value_types.insert(phi, TirType::DynBox);
    func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Branch {
        target: ret_block,
        args: vec![param],
    };
    func.blocks.insert(
        ret_block,
        TirBlock {
            id: ret_block,
            args: vec![TirValue {
                id: phi,
                ty: TirType::DynBox,
            }],
            ops: vec![],
            terminator: Terminator::Return { values: vec![phi] },
        },
    );

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    assert_eq!(
        func.blocks[&entry]
            .ops
            .iter()
            .filter(|op| op.opcode == OpCode::IncRef && op.operands == vec![param])
            .count(),
        1,
        "the borrowed incoming edge must establish the owned phi"
    );
    assert!(
        !func.blocks[&ret_block]
            .ops
            .iter()
            .any(|op| op.opcode == OpCode::IncRef && op.operands == vec![phi])
    );
}

/// Regression (RC drop-insertion substrate, design 20): the real `accumulate`
/// loop-slot shape from the frontend SimpleIR, run through the FULL pipeline.
/// The loop loads its carried accumulator via `load_var`→`Copy` every
/// iteration; a per-SSA-value drop pass double-frees the live accumulator
/// (the activation blocker — `invalid object header before dec_ref` /
/// use-after-free at n≥50k). The alias-root-aware drop pass must drop each
/// underlying heap object EXACTLY ONCE per program point. This test asserts
/// the no-double-drop invariant directly on the post-pipeline TIR: within any
/// block, no two `DecRef`s name values that share an alias root.
#[test]
fn loop_slot_accumulator_no_double_drop() {
    use molt_passes::ir::{FunctionIR, OpIR};
    use molt_passes::tir::passes::alias_analysis::build_alias_union_find;
    use molt_passes::tir::passes::run_pipeline;
    use molt_passes::tir::type_refine::refine_types;

    let mk = |kind: molt_ir::OpKind,
              out: Option<&str>,
              var: Option<&str>,
              args: Vec<&str>,
              val: Option<i64>,
              sval: Option<&str>| OpIR {
        kind,
        out: out.map(|s| s.to_string()),
        var: var.map(|s| s.to_string()),
        args: if args.is_empty() {
            None
        } else {
            Some(args.iter().map(|s| s.to_string()).collect())
        },
        value: val,
        s_value: sval.map(|s| s.to_string()),
        ..OpIR::new(kind)
    };
    // Shape from tmp/.../native/final_ir/bigint_accumulator__accumulate.txt:
    // total = 1<<60 ; i=0 ; while i<n: total=total+1; total=total-1; total=total+1; i=i+1 ; return total
    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "diag__accumulate".into(),
        params: vec!["n".into()],
        ops: vec![
            mk(
                molt_ir::OpKind::Const,
                Some("v106"),
                None,
                vec![],
                Some(1),
                None,
            ),
            mk(
                molt_ir::OpKind::Const,
                Some("v107"),
                None,
                vec![],
                Some(60),
                None,
            ),
            mk(
                molt_ir::OpKind::Lshift,
                Some("v108"),
                None,
                vec!["v106", "v107"],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::Const,
                Some("v109"),
                None,
                vec![],
                Some(0),
                None,
            ),
            mk(
                molt_ir::OpKind::Const,
                Some("v114"),
                None,
                vec![],
                Some(1),
                None,
            ),
            mk(
                molt_ir::OpKind::Const,
                Some("v117"),
                None,
                vec![],
                Some(1),
                None,
            ),
            mk(
                molt_ir::OpKind::Const,
                Some("v120"),
                None,
                vec![],
                Some(1),
                None,
            ),
            mk(
                molt_ir::OpKind::Const,
                Some("v123"),
                None,
                vec![],
                Some(1),
                None,
            ),
            mk(
                molt_ir::OpKind::StoreVar,
                None,
                Some("_bb1_arg0"),
                vec!["v108"],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::StoreVar,
                None,
                Some("_bb1_arg1"),
                vec!["v109"],
                None,
                None,
            ),
            mk(molt_ir::OpKind::Jump, None, None, vec![], Some(8), None),
            mk(molt_ir::OpKind::Label, None, None, vec![], Some(8), None),
            mk(molt_ir::OpKind::LoopStart, None, None, vec![], None, None),
            mk(
                molt_ir::OpKind::LoadVar,
                Some("_v19"),
                Some("_bb1_arg0"),
                vec![],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::LoadVar,
                Some("_v20"),
                Some("_bb1_arg1"),
                vec![],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::Lt,
                Some("v112"),
                None,
                vec!["_v20", "n"],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::LoopBreakIfFalse,
                None,
                None,
                vec!["v112"],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::Add,
                Some("v115"),
                None,
                vec!["_v19", "v114"],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::Sub,
                Some("v118"),
                None,
                vec!["v115", "v117"],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::Add,
                Some("v121"),
                None,
                vec!["v118", "v120"],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::Add,
                Some("v124"),
                None,
                vec!["_v20", "v123"],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::StoreVar,
                None,
                Some("_bb1_arg0"),
                vec!["v121"],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::StoreVar,
                None,
                Some("_bb1_arg1"),
                vec!["v124"],
                None,
                None,
            ),
            mk(
                molt_ir::OpKind::LoopContinue,
                None,
                None,
                vec![],
                None,
                None,
            ),
            mk(molt_ir::OpKind::LoopEnd, None, None, vec![], None, None),
            mk(molt_ir::OpKind::Jump, None, None, vec![], Some(12), None),
            mk(molt_ir::OpKind::Label, None, None, vec![], Some(12), None),
            mk(
                molt_ir::OpKind::Ret,
                None,
                Some("_v19"),
                vec!["_v19"],
                None,
                None,
            ),
        ],
        param_types: Some(vec!["Any".into()]),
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

    let mut tir_func = molt_passes::tir::lower_from_simple::lower_to_tir_for_target(
        &func_ir,
        &molt_passes::tir::target_info::TargetInfo::native_release_fast(),
    );
    refine_types(&mut tir_func);
    // Run the full optimization pipeline to reach the realistic lowered loop
    // shape (Copy-aliased loop-slot loads), THEN run drop insertion directly.
    // The pass is a complete primitive but intentionally NOT wired into
    // `build_default_pipeline` yet (Phase-5 native-RC retirement is the
    // remaining activation prerequisite — see the pass_manager activation
    // note), so we invoke it explicitly here to exercise the alias-root
    // placement on the production-shaped IR.
    run_pipeline(
        &mut tir_func,
        &molt_passes::tir::target_info::TargetInfo::native_release_fast(),
    );
    {
        let mut am = AnalysisManager::new();
        run(&mut tir_func, &mut am);
    }

    // Invariant: within any block, no two DecRefs share an alias root — a
    // double-drop of one heap object is the activation-blocker use-after-free.
    let aliases = build_alias_union_find(&tir_func);
    for block in tir_func.blocks.values() {
        let mut dropped_roots: HashSet<ValueId> = HashSet::default();
        for op in &block.ops {
            if op.opcode == OpCode::DecRef {
                let root = aliases.root(op.operands[0]);
                assert!(
                    dropped_roots.insert(root),
                    "double-drop of alias root {root:?} in one block: {:?}",
                    block.ops
                );
            }
        }
    }
    // The loop body must drop SOMETHING (the dead intermediates + the prev
    // accumulator) — a fully-inert pass would mean the leak is unclosed.
    let total_decrefs: usize = tir_func
        .blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .filter(|o| o.opcode == OpCode::DecRef)
        .count();
    assert!(
        total_decrefs >= 2,
        "loop accumulator must insert drops, got {total_decrefs}"
    );
}

/// Branch-arg transfer to a successor must NOT be edge-dropped (design §2.5).
/// Regression for the `while True: break` shape: `v` is computed in `entry`,
/// passed as a branch arg to `join`, and received as `join`'s block param `p`.
/// `v`'s ownership transfers to `p` across the edge — the edge-dying rule must
/// recognize the per-edge transfer (custody reports the moved root unowned)
/// and NOT also drop `v` at `join`'s entry. Doing so double-frees the object the param now
/// owns (the observed `invalid object header before dec_ref` UAF). `p` is then
/// returned (transferred to the caller), so the function inserts ZERO drops.
#[test]
fn branch_arg_transfer_not_edge_dropped() {
    let mut func = TirFunction::new(
        "xfer".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let v = func.fresh_value();
    let p = func.fresh_value();
    func.value_types.insert(v, TirType::Str);
    func.value_types.insert(p, TirType::Str);
    let join = func.fresh_block();
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(const_str(v));
        b.terminator = Terminator::Branch {
            target: join,
            args: vec![v],
        };
    }
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![TirValue {
                id: p,
                ty: TirType::Str,
            }],
            ops: vec![],
            terminator: Terminator::Return { values: vec![p] },
        },
    );
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    // No DecRef of `v` (transferred to `p`), and none of `p` (returned).
    let dropped: Vec<ValueId> = func
        .blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .filter(|o| o.opcode == OpCode::DecRef)
        .map(|o| o.operands[0])
        .collect();
    assert!(
        !dropped.contains(&v),
        "branch-arg `v` transferred to the successor param must NOT be edge-dropped (double-free); dropped={dropped:?}",
    );
    assert_eq!(
        count_decrefs(&func),
        0,
        "transfer-through-edge + return must insert zero drops; dropped={dropped:?}",
    );
}

/// A discarded iterator item is released once, right after the step. The
/// runtime writes the owned item, or the immortal None on every path that
/// yields none (molt_iter_next_unboxed, molt_iter_next_unpack2), so the
/// release is exact on both paths; skipping it leaked one reference per item
/// (the W3 switch cleanup matrix's iterator-discard cases).
#[test]
fn a_discarded_iterator_item_is_released_after_its_step() {
    for (opcode, values) in [
        (OpCode::IterNextUnboxed, 1usize),
        (OpCode::IterNextUnpack2, 2),
    ] {
        let mut func = TirFunction::new(
            format!("discard_{opcode:?}"),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let iter = func.fresh_value();
        let items: Vec<_> = (0..values).map(|_| func.fresh_value()).collect();
        let done = func.fresh_value();
        func.value_types.insert(iter, TirType::DynBox);
        for &item in &items {
            func.value_types.insert(item, TirType::DynBox);
        }
        func.value_types.insert(done, TirType::Bool);
        let exit = func.fresh_block();
        let entry = func.entry_block;
        let mut results = items.clone();
        results.push(done);
        {
            let b = func.blocks.get_mut(&entry).unwrap();
            b.ops.push(const_str(iter));
            b.ops.push(op(opcode, vec![iter], results));
            b.terminator = Terminator::Branch {
                target: exit,
                args: vec![],
            };
        }
        func.blocks.insert(
            exit,
            TirBlock {
                id: exit,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            },
        );
        run(&mut func, &mut AnalysisManager::new());
        let ops = &func.blocks[&entry].ops;
        let step = ops.iter().position(|o| o.opcode == opcode).unwrap();
        for &item in &items {
            let releases: Vec<_> = ops
                .iter()
                .enumerate()
                .filter(|(_, o)| o.opcode == OpCode::DecRef && o.operands == vec![item])
                .map(|(index, _)| index)
                .collect();
            assert_eq!(releases.len(), 1, "{opcode:?}: {:?}", ops);
            assert!(releases[0] > step, "{opcode:?}: released before its step");
        }
    }
}

/// `IterNextUnboxed` writes its value result only on the not-done edge. A
/// Python-bound local fed from that value may be released through the loop
/// phi that carries the previous valid element, but the raw value result
/// itself must not be scheduled for Return-boundary cleanup on the exhausted
/// edge. Regression for the dict-values/tinygrad UAF:
/// `DecRef(iter_value)` ran after `done == true`, where the value slot still
/// held the previous element's stale pointer.
#[test]
fn iter_next_unboxed_value_not_return_boundary_dropped_on_exhaustion_edge() {
    let mut func = TirFunction::new(
        "iter_next_unboxed_conditional_value_exit".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let iter = func.fresh_value();
    let initial_local = func.fresh_value();
    let local_phi = func.fresh_value();
    let iter_value = func.fresh_value();
    let done = func.fresh_value();
    let stored_local = func.fresh_value();
    for value in [iter, initial_local, local_phi, iter_value, stored_local] {
        func.value_types.insert(value, TirType::DynBox);
    }
    func.value_types.insert(done, TirType::Bool);

    let header = func.fresh_block();
    let body = func.fresh_block();
    let exit = func.fresh_block();
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(const_str(iter));
        b.ops.push(finalizer_object(initial_local));
        b.terminator = Terminator::Branch {
            target: header,
            args: vec![initial_local],
        };
    }
    func.blocks.insert(
        header,
        TirBlock {
            id: header,
            args: vec![TirValue {
                id: local_phi,
                ty: TirType::DynBox,
            }],
            ops: vec![op(
                OpCode::IterNextUnboxed,
                vec![iter],
                vec![iter_value, done],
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
    func.blocks.insert(
        body,
        TirBlock {
            id: body,
            args: vec![],
            ops: vec![original_copy_with_operands(
                molt_ir::OpKind::StoreVar,
                vec![iter_value],
                vec![stored_local],
            )],
            terminator: Terminator::Branch {
                target: header,
                args: vec![stored_local],
            },
        },
    );
    func.blocks.insert(
        exit,
        TirBlock {
            id: exit,
            args: vec![],
            ops: vec![op(OpCode::DelBoundary, vec![local_phi], vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.loop_roles.insert(header, LoopRole::LoopHeader);

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);

    let exit_drops: Vec<ValueId> = func.blocks[&exit]
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::DecRef)
        .map(|op| op.operands[0])
        .collect();
    assert_eq!(
        exit_drops
            .iter()
            .filter(|&&value| value == local_phi)
            .count(),
        1,
        "the valid carried local owner must be released at the loop exit exactly once; exit_drops={exit_drops:?}"
    );
    assert!(
        !exit_drops.contains(&iter_value),
        "the conditionally valid iter value must not be dropped on the \
             exhausted edge; exit_drops={exit_drops:?}",
    );
}

/// Two mutually exclusive loops can share one post-branch join even though
/// each loop owns a distinct branch-local iterator.  Each iterator is live on
/// its continue edge and dies only on its own exhausted edge.  A join-entry
/// drop is impossible because neither iterator dominates the sibling branch;
/// the release must therefore live on the exact exhausted edge.
#[test]
fn mutually_exclusive_loop_iterators_drop_on_their_own_exit_edges() {
    let mut func = TirFunction::new(
        "mutually_exclusive_loop_iterators".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let choose_left = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let choose_left_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    func.value_types.insert(choose_left, TirType::Bool);

    let left_preheader = func.fresh_block();
    let left_header = func.fresh_block();
    let left_body = func.fresh_block();
    let right_preheader = func.fresh_block();
    let right_header = func.fresh_block();
    let right_body = func.fresh_block();
    let join = func.fresh_block();

    let left_iter = func.fresh_value();
    let left_value = func.fresh_value();
    let left_done = func.fresh_value();
    let right_iter = func.fresh_value();
    let right_value = func.fresh_value();
    let right_done = func.fresh_value();
    for value in [left_iter, left_value, right_iter, right_value] {
        func.value_types.insert(value, TirType::DynBox);
    }
    for value in [left_done, right_done] {
        func.value_types.insert(value, TirType::Bool);
    }

    let entry = func.entry_block;
    {
        let block = func.blocks.get_mut(&entry).unwrap();
        block
            .ops
            .push(op(OpCode::Copy, vec![choose_left_input], vec![choose_left]));
        block.terminator = Terminator::CondBranch {
            cond: choose_left,
            then_block: left_preheader,
            then_args: vec![],
            else_block: right_preheader,
            else_args: vec![],
        };
    }
    func.blocks.insert(
        left_preheader,
        TirBlock {
            id: left_preheader,
            args: vec![],
            ops: vec![named_call("fixture_new_iterator", vec![], vec![left_iter])],
            terminator: Terminator::Branch {
                target: left_header,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        left_header,
        TirBlock {
            id: left_header,
            args: vec![],
            ops: vec![op(
                OpCode::IterNextUnboxed,
                vec![left_iter],
                vec![left_value, left_done],
            )],
            terminator: Terminator::CondBranch {
                cond: left_done,
                then_block: join,
                then_args: vec![],
                else_block: left_body,
                else_args: vec![],
            },
        },
    );
    func.blocks.insert(
        left_body,
        TirBlock {
            id: left_body,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: left_header,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        right_preheader,
        TirBlock {
            id: right_preheader,
            args: vec![],
            ops: vec![named_call("fixture_new_iterator", vec![], vec![right_iter])],
            terminator: Terminator::Branch {
                target: right_header,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        right_header,
        TirBlock {
            id: right_header,
            args: vec![],
            ops: vec![op(
                OpCode::IterNextUnboxed,
                vec![right_iter],
                vec![right_value, right_done],
            )],
            terminator: Terminator::CondBranch {
                cond: right_done,
                then_block: join,
                then_args: vec![],
                else_block: right_body,
                else_args: vec![],
            },
        },
    );
    func.blocks.insert(
        right_body,
        TirBlock {
            id: right_body,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: right_header,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.loop_roles.insert(left_header, LoopRole::LoopHeader);
    func.loop_roles.insert(right_header, LoopRole::LoopHeader);

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);

    let exit_target = |header: BlockId| match &func.blocks[&header].terminator {
        Terminator::CondBranch {
            then_block,
            else_block,
            ..
        } => (*then_block, *else_block),
        other => panic!("loop header must remain conditional, got {other:?}"),
    };
    let (left_exit, left_continue) = exit_target(left_header);
    let (right_exit, right_continue) = exit_target(right_header);
    assert_eq!(left_continue, left_body);
    assert_eq!(right_continue, right_body);
    assert_ne!(left_exit, join, "left exhausted edge must be split");
    assert_ne!(right_exit, join, "right exhausted edge must be split");

    for (split, iterator) in [(left_exit, left_iter), (right_exit, right_iter)] {
        let block = &func.blocks[&split];
        assert_eq!(
            block
                .ops
                .iter()
                .filter(|op| op.opcode == OpCode::DecRef && op.operands == [iterator])
                .count(),
            1,
            "the branch-local iterator must be released exactly once on its exhausted edge"
        );
        assert!(matches!(
            &block.terminator,
            Terminator::Branch { target, args } if *target == join && args.is_empty()
        ));
    }
    assert!(
        func.blocks[&join]
            .ops
            .iter()
            .all(|op| op.opcode != OpCode::DecRef),
        "the shared join cannot release branch-local values that do not dominate it"
    );
    molt_passes::tir::verify::verify_function(&func)
        .expect("path-specific release splits must preserve valid SSA");
}

/// Straight-line temp: v1 = Call(a); v2 = Call(v1); Return(v2).
/// v1 dies after op 2 → exactly one DecRef(v1). v2 is returned (transferred)
/// → not dropped.
#[test]
fn straight_line_temp_dropped_once() {
    let mut func = TirFunction::new(
        "sl".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let a = func.fresh_value();
    let v1 = func.fresh_value();
    let v2 = func.fresh_value();
    for v in [a, v1, v2] {
        func.value_types.insert(v, TirType::Str);
    }
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(owned_string(a));
        b.ops
            .push(named_call("fixture_external_call", vec![a], vec![v1]));
        b.ops
            .push(named_call("fixture_external_call", vec![v1], vec![v2]));
        b.terminator = Terminator::Return { values: vec![v2] };
    }
    let mut am = AnalysisManager::new();
    let stats = run(&mut func, &mut am);
    assert!(stats.ops_added >= 1);
    // a dies after op 1; v1 dies after op 2; v2 is returned. So DecRef(a) and
    // DecRef(v1), not DecRef(v2).
    let decrefs: Vec<ValueId> = func.blocks[&entry]
        .ops
        .iter()
        .filter(|o| o.opcode == OpCode::DecRef)
        .map(|o| o.operands[0])
        .collect();
    assert!(decrefs.contains(&a), "a must be dropped at last use");
    assert!(decrefs.contains(&v1), "v1 must be dropped at last use");
    assert!(!decrefs.contains(&v2), "returned value must not be dropped");
    assert!(func.attrs.contains_key(DROP_INSERTED_ATTR));
}

/// `list_pop` removes an element from the list and returns a fresh owned
/// reference to that removed element. If the Python result is discarded, the
/// returned owner must be released immediately at the pop statement; otherwise
/// finalizer-bearing elements survive until unrelated container teardown
/// (`finalizer_container_clear.py`: `bag2.pop()` must run A(11).__del__ before
/// the following print).
#[test]
fn unused_list_pop_result_is_dropped_at_pop_boundary() {
    let mut func = TirFunction::new(
        "list_pop_dead_result".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let list = func.fresh_value();
    let idx = func.fresh_value();
    let popped = func.fresh_value();
    let ret = func.fresh_value();
    for v in [list, idx, popped, ret] {
        func.value_types.insert(v, TirType::DynBox);
    }
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(const_str(list));
        b.ops.push(op(OpCode::ConstNone, vec![], vec![idx]));
        let attrs = AttrDict::default();

        b.ops.push(TirOp {
            origin: Some(molt_ir::OpKind::ListPop),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands: vec![list, idx],
            results: vec![popped],
            attrs,
            source_span: None,
        });
        b.ops.push(op(OpCode::ConstNone, vec![], vec![ret]));
        b.terminator = Terminator::Return { values: vec![ret] };
    }
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    let ops = &func.blocks[&entry].ops;
    let pop_idx = ops
        .iter()
        .position(|o| {
            o.opcode == OpCode::Copy
                && matches!(
                    o.origin,
                    Some(k) if k == molt_ir::OpKind::ListPop
                )
        })
        .expect("list_pop op present");
    let dec_popped_idx = ops
        .iter()
        .position(|o| o.opcode == OpCode::DecRef && o.operands == vec![popped])
        .expect("unused list_pop result must be dropped");
    assert!(
        dec_popped_idx > pop_idx,
        "list_pop result must be released after the runtime removes/returns it; ops={ops:?}"
    );
}

/// A CallArgs builder consumed by `call_bind` / `call_indirect` must NOT get
/// a trailing DecRef: the runtime entry (`molt_call_bind_ic`, via
/// `PtrDropGuard`) frees the builder internally, so an inserted DecRef would
/// double-free the `TYPE_ID_CALLARGS` object (design-20 finding #3C: the
/// method-call `'invalid object header before dec_ref'` abort). The callee
/// (operand 0) and the call RESULT are still dropped normally.
#[test]
fn call_bind_callargs_operand_not_dropped() {
    let mut func = TirFunction::new(
        "cb".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let callee = func.fresh_value(); // the bound method (a fresh owned ref)
    let builder = func.fresh_value(); // the CallArgs builder
    let result = func.fresh_value(); // the call result
    for v in [callee, builder, result] {
        func.value_types.insert(v, TirType::DynBox);
    }
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        // callee = <fresh owned value> (model as a Call so it is owned).
        b.ops
            .push(named_call("fixture_external_call", vec![], vec![callee]));
        // builder = callargs_new (opaque Copy carrying origin).
        let ca = AttrDict::default();

        b.ops.push(TirOp {
            origin: Some(molt_ir::OpKind::CallargsNew),
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Copy,
            operands: vec![],
            results: vec![builder],
            attrs: ca,
            source_span: None,
        });
        // result = call_bind(callee, builder) — Call carrying origin.
        b.ops.push(call_bind(callee, builder, vec![result]));
        b.terminator = Terminator::Return {
            values: vec![result],
        };
    }
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    let decrefs: Vec<ValueId> = func.blocks[&entry]
        .ops
        .iter()
        .filter(|o| o.opcode == OpCode::DecRef)
        .map(|o| o.operands[0])
        .collect();
    assert!(
        !decrefs.contains(&builder),
        "the CallArgs builder is consumed by call_bind; it must NOT be DecRef'd (double-free)"
    );
    assert!(
        decrefs.contains(&callee),
        "the callee (borrowed-then-dead) must be dropped at its last use (the call)"
    );
    // The result is returned → not dropped here.
    assert!(!decrefs.contains(&result));
}

/// Attribute and item reads borrow the receiver only for the read. Their
/// independently owned result must not delay the receiver's finalizer, including
/// when a transparent alias supplied the receiver or a phi carries the result.
#[test]
fn owned_getter_result_does_not_extend_receiver_lifetime() {
    for getter in [OpCode::LoadAttr, OpCode::Index] {
        for alias_receiver in [false, true] {
            for carry_result in [false, true] {
                let mut func = TirFunction::new(
                    "owned_getter".into(),
                    vec![],
                    TirType::None,
                    molt_ir::FunctionReturnAbi::Void,
                );
                let source = func.fresh_value();
                let alias = func.fresh_value();
                let result = func.fresh_value();
                let carried = func.fresh_value();
                let key = func.fresh_value();
                for value in [source, alias, result, carried] {
                    func.value_types.insert(value, TirType::DynBox);
                }
                func.value_types.insert(key, TirType::I64);
                let consumer = func.fresh_block();
                let mut ops = vec![named_call("fixture_external_call", vec![], vec![source])];
                let receiver = if alias_receiver {
                    ops.push(original_copy_with_operands(
                        molt_ir::OpKind::LoadVar,
                        vec![source],
                        vec![alias],
                    ));
                    alias
                } else {
                    source
                };
                let mut operands = vec![receiver];
                if getter == OpCode::Index {
                    ops.push(TirOp {
                        attrs: AttrDict::from_iter([(
                            "value".into(),
                            molt_ir::tir::ops::AttrValue::Int(37),
                        )]),
                        ..op(OpCode::ConstInt, vec![], vec![key])
                    });
                    operands.push(key);
                }
                ops.push(op(getter, operands, vec![result]));
                let block = func.blocks.get_mut(&func.entry_block).unwrap();
                block.ops = ops;
                if carry_result {
                    block.terminator = Terminator::Branch {
                        target: consumer,
                        args: vec![result],
                    };
                    func.blocks.insert(
                        consumer,
                        TirBlock {
                            id: consumer,
                            args: vec![TirValue {
                                id: carried,
                                ty: TirType::DynBox,
                            }],
                            ops: vec![op(OpCode::WarnStderr, vec![carried], vec![])],
                            terminator: Terminator::Return { values: vec![] },
                        },
                    );
                } else {
                    block.ops.push(op(OpCode::WarnStderr, vec![result], vec![]));
                    block.terminator = Terminator::Return { values: vec![] };
                }
                insert(&mut func);
                assert_eq!(
                    trace(&func, 0, &[]),
                    vec![Event::Freed(0), Event::Marker, Event::Freed(1)],
                    "getter={getter:?} alias={alias_receiver} carry={carry_result}"
                );
            }
        }
    }
}

/// Raw i64 values get ZERO drops (perf contract / design R3).
#[test]
fn raw_i64_gets_no_drops() {
    let mut func = TirFunction::new(
        "raw".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let c0 = func.fresh_value();
    let c1 = func.fresh_value();
    let s = func.fresh_value();
    for v in [c0, c1, s] {
        func.value_types.insert(v, TirType::I64);
    }
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        let mut a0 = AttrDict::default();
        a0.insert("value".into(), AttrValue::Int(3));
        b.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ConstInt,
            operands: vec![],
            results: vec![c0],
            attrs: a0,
            source_span: None,
        });
        let mut a1 = AttrDict::default();
        a1.insert("value".into(), AttrValue::Int(4));
        b.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ConstInt,
            operands: vec![],
            results: vec![c1],
            attrs: a1,
            source_span: None,
        });
        b.ops.push(op(OpCode::Add, vec![c0, c1], vec![s]));
        b.terminator = Terminator::Return { values: vec![s] };
    }
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    assert_eq!(count_decrefs(&func), 0, "raw i64 lane must get zero drops");
}

/// Unsupported boxed stack input must not manufacture a no-release fact.
#[test]
fn unsupported_stack_alloc_keeps_owned_drop_obligation() {
    let mut func = TirFunction::new(
        "st".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let s = func.fresh_value();
    let used = func.fresh_value();
    func.value_types.insert(s, TirType::DynBox);
    func.value_types.insert(used, TirType::DynBox);
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(op(OpCode::StackAlloc, vec![], vec![s]));
        b.ops.push(op(OpCode::LoadAttr, vec![s], vec![used]));
        b.terminator = Terminator::Return { values: vec![used] };
    }
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    let decrefs: Vec<ValueId> = func.blocks[&entry]
        .ops
        .iter()
        .filter(|o| o.opcode == OpCode::DecRef)
        .map(|o| o.operands[0])
        .collect();
    assert!(
        decrefs.contains(&s),
        "allocation placement does not remove owned release"
    );
}

#[test]
fn class_allocation_keeps_final_drop() {
    let mut func = TirFunction::new(
        "class_allocation".into(),
        vec![TirType::DynBox],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let instance = func.fresh_value();
    let loaded = func.fresh_value();
    func.value_types.insert(instance, TirType::DynBox);
    func.value_types.insert(loaded, TirType::DynBox);
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    let mut allocation = op(OpCode::ObjectNewBound, vec![ValueId(0)], vec![instance]);
    allocation.attrs.insert("value".into(), AttrValue::Int(16));
    entry.ops.push(allocation);
    entry
        .ops
        .push(op(OpCode::LoadAttr, vec![instance], vec![loaded]));
    entry.terminator = Terminator::Return {
        values: vec![loaded],
    };
    run(&mut func, &mut AnalysisManager::new());
    assert!(
        func.blocks
            .values()
            .flat_map(|block| &block.ops)
            .any(|op| op.opcode == OpCode::DecRef && op.operands == [instance]),
        "a class allocation must release its owned result"
    );
}

/// Invocation-local temporaries obey the same ownership rules in poll bodies.
#[test]
fn state_machine_function_releases_invocation_local_temporary() {
    let mut func = TirFunction::new(
        "poll".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let v = func.fresh_value();
    func.value_types.insert(v, TirType::Str);
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        // A state-machine dispatch op marks this as a lowered `_poll` body.
        b.ops.push(op(OpCode::StateSwitch, vec![], vec![]));
        // This heap temporary is created in, and confined to, this invocation.
        b.ops.push(owned_string(v));
        b.ops
            .push(named_call("fixture_external_call", vec![v], vec![]));
        b.terminator = Terminator::Return { values: vec![] };
    }
    assert!(
        func.has_state_machine(),
        "fixture must look like a lowered state machine",
    );
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    assert_eq!(
        count_decrefs(&func),
        1,
        "state-machine invocation must release its owned temporary: {func:#?}",
    );
    assert_eq!(count_increfs(&func), 0);
}

#[test]
fn generator_construction_does_not_disable_later_owned_temporary_drops() {
    let mut func = TirFunction::new(
        "ordinary_generator_constructor".into(),
        vec![TirType::DynBox],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let object = ValueId(0);
    let task = func.fresh_value();
    let attr = func.fresh_value();
    let call_result = func.fresh_value();
    let none = func.fresh_value();
    let compared = func.fresh_value();
    for value in [task, attr, call_result, none] {
        func.value_types.insert(value, TirType::DynBox);
    }
    func.value_types.insert(compared, TirType::Bool);
    let entry = func.entry_block;
    {
        let block = func.blocks.get_mut(&entry).unwrap();
        block.ops.push(op(OpCode::AllocTask, vec![], vec![task]));
        block
            .ops
            .push(op(OpCode::LoadAttr, vec![object], vec![attr]));
        block.ops.push(named_call(
            "fixture_external_call",
            vec![attr],
            vec![call_result],
        ));
        block.ops.push(op(OpCode::ConstNone, vec![], vec![none]));
        block
            .ops
            .push(op(OpCode::Is, vec![call_result, none], vec![compared]));
        block.terminator = Terminator::Return { values: vec![] };
    }

    assert!(
        !func.has_state_machine(),
        "constructing a generator must not classify its ordinary caller as a re-entrant body",
    );
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    let dropped: Vec<ValueId> = func.blocks[&entry]
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::DecRef)
        .map(|op| op.operands[0])
        .collect();
    assert!(dropped.contains(&task), "constructed task temporary leaked");
    assert!(dropped.contains(&attr), "bound attribute temporary leaked");
    assert!(
        dropped.contains(&call_result),
        "call/comparison temporary leaked"
    );
}

/// Loop-carried phi `s` used on BOTH the loop body (new value computed, old
/// `s` dead on the back-edge path) AND the exit path (a non-alias consumer),
/// in the real-phi (LLVM) shape. The header phi must be dropped on the path
/// where it dies — the back-edge body block — exactly once. Regression for the
/// LLVM string-concat leak: the drop pass inserted NO `DecRef(s_phi)` for this
/// shape (the accumulator's old value leaked every iteration: `dealloc=5/n`).
///
/// Shape (mirrors `string_concat__concat` after lowering):
///   entry: s0 = ConstStr; br header(s0)
///   header(s_phi): cond_br c, body, exit
///   body: s_new = Add(s_phi, "x"); br header(s_new)   // old s_phi dies here
///   exit: r = Len(s_phi); return r                    // s_phi consumed, dies
#[test]
fn loop_carried_phi_dropped_on_backedge() {
    let mut func = TirFunction::new(
        "acc".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let s0 = func.fresh_value();
    let s_phi = func.fresh_value();
    let s_alias = func.fresh_value();
    let lit = func.fresh_value();
    let cond = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let cond_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    let s_new = func.fresh_value();
    let r = func.fresh_value();
    func.value_types.insert(s0, TirType::Str);
    func.value_types.insert(s_phi, TirType::Str);
    func.value_types.insert(s_alias, TirType::Str);
    func.value_types.insert(lit, TirType::Str);
    func.value_types.insert(cond, TirType::Bool);
    func.value_types.insert(s_new, TirType::Str);
    func.value_types.insert(r, TirType::I64);

    // Mirror the lowered `string_concat__concat` CFG precisely: the cond lives
    // in a SEPARATE block (`cond_blk`, real bb3) reached from the header, and a
    // transparent `Copy` of the phi (`s_alias`, real `%11 = copy %9`) is the
    // value actually consumed on BOTH the loop body and the exit paths. The
    // exit goes through an intermediate `pre_exit` block (real bb6). This is
    // the shape the simpler direct-header-cond fixture did NOT reproduce.
    let header = func.fresh_block();
    let cond_blk = func.fresh_block();
    let body = func.fresh_block();
    let pre_exit = func.fresh_block();
    let exit = func.fresh_block();
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(const_str(s0));
        b.terminator = Terminator::Branch {
            target: header,
            args: vec![s0],
        };
    }
    func.blocks.insert(
        header,
        TirBlock {
            id: header,
            args: vec![TirValue {
                id: s_phi,
                ty: TirType::Str,
            }],
            ops: vec![],
            terminator: Terminator::Branch {
                target: cond_blk,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        cond_blk,
        TirBlock {
            id: cond_blk,
            args: vec![],
            // `s_alias = Copy(s_phi)` — a transparent alias (root = s_phi) used by
            // both successors; plus the loop condition.
            ops: vec![
                op(OpCode::Copy, vec![s_phi], vec![s_alias]),
                op(OpCode::Copy, vec![cond_input], vec![cond]),
            ],
            terminator: Terminator::CondBranch {
                cond,
                then_block: body,
                then_args: vec![],
                else_block: pre_exit,
                else_args: vec![],
            },
        },
    );
    func.blocks.insert(
        body,
        TirBlock {
            id: body,
            args: vec![],
            ops: vec![
                const_str(lit),
                op(OpCode::Add, vec![s_alias, lit], vec![s_new]),
            ],
            terminator: Terminator::Branch {
                target: header,
                args: vec![s_new],
            },
        },
    );
    func.blocks.insert(
        pre_exit,
        TirBlock {
            id: pre_exit,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: exit,
                args: vec![],
            },
        },
    );
    // A fresh (non-alias) consumer of the aliased phi → it dies after it.
    // `Call` borrows its operand and returns a fresh owned value (the real IR
    // uses a `len`-carrying op here; the only property that matters for
    // liveness is that the result is NOT a transparent alias).
    func.blocks.insert(
        exit,
        TirBlock {
            id: exit,
            args: vec![],
            ops: vec![named_call("fixture_external_call", vec![s_alias], vec![r])],
            terminator: Terminator::Return { values: vec![r] },
        },
    );
    func.loop_roles.insert(header, LoopRole::LoopHeader);

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);

    // The header phi `s_phi` (and the literal `lit`) are owned heap values that
    // die — `s_phi` on the back-edge body path and on the exit path, `lit`
    // after the Add. The pass MUST drop the accumulator; a fully-inert result
    // is the leak. Assert `s_phi` is dropped somewhere.
    let dropped: HashSet<ValueId> = func
        .blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .filter(|o| o.opcode == OpCode::DecRef)
        .map(|o| o.operands[0])
        .collect();
    assert!(
        dropped.contains(&s_phi),
        "loop-carried phi accumulator must be dropped (else it leaks every \
             iteration); drops={dropped:?}",
    );
    // And no double-drop of any root within a single block.
    let aliases = molt_passes::tir::passes::alias_analysis::build_alias_union_find(&func);
    for block in func.blocks.values() {
        let mut roots: HashSet<ValueId> = HashSet::default();
        for o in &block.ops {
            if o.opcode == OpCode::DecRef {
                assert!(
                    roots.insert(aliases.root(o.operands[0])),
                    "double-drop in one block: {:?}",
                    block.ops,
                );
            }
        }
    }
}

/// A reassignment loop whose header phi nothing reads: the preheader and the
/// back edge each move a fresh list into it, and the exit returns a raw value.
fn dead_loop_phi_function() -> (TirFunction, BlockId, ValueId) {
    let mut func = TirFunction::new(
        "reassign".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let item0 = func.fresh_value();
    let d0 = func.fresh_value();
    let d_phi = func.fresh_value();
    let cond = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let cond_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    let item = func.fresh_value();
    let d_new = func.fresh_value();
    let used = func.fresh_value();
    let r = func.fresh_value();
    for value in [item0, d0, d_phi, item, d_new, used] {
        func.value_types.insert(value, TirType::DynBox);
    }
    func.value_types.insert(cond, TirType::Bool);
    func.value_types.insert(r, TirType::I64);

    let header = func.fresh_block();
    let cond_block = func.fresh_block();
    let body = func.fresh_block();
    let exit = func.fresh_block();
    let entry = func.entry_block;
    {
        let block = func.blocks.get_mut(&entry).unwrap();
        block.ops.push(const_str(item0));
        block.ops.push(op(OpCode::BuildList, vec![item0], vec![d0]));
        block.terminator = Terminator::Branch {
            target: header,
            args: vec![d0],
        };
    }
    func.blocks.insert(
        header,
        TirBlock {
            id: header,
            args: vec![TirValue {
                id: d_phi,
                ty: TirType::DynBox,
            }],
            ops: vec![],
            terminator: Terminator::Branch {
                target: cond_block,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        cond_block,
        TirBlock {
            id: cond_block,
            args: vec![],
            ops: vec![op(OpCode::Copy, vec![cond_input], vec![cond])],
            terminator: Terminator::CondBranch {
                cond,
                then_block: body,
                then_args: vec![],
                else_block: exit,
                else_args: vec![],
            },
        },
    );
    func.blocks.insert(
        body,
        TirBlock {
            id: body,
            args: vec![],
            ops: vec![
                const_str(item),
                op(OpCode::BuildList, vec![item], vec![d_new]),
                named_call("fixture_external_call", vec![d_new], vec![used]),
            ],
            terminator: Terminator::Branch {
                target: header,
                args: vec![d_new],
            },
        },
    );
    func.blocks.insert(
        exit,
        TirBlock {
            id: exit,
            args: vec![],
            ops: vec![TirOp {
                attrs: AttrDict::from_iter([(
                    "value".into(),
                    molt_ir::tir::ops::AttrValue::Int(38),
                )]),
                ..op(OpCode::ConstInt, vec![], vec![r])
            }],
            terminator: Terminator::Return { values: vec![r] },
        },
    );
    func.loop_roles.insert(header, LoopRole::LoopHeader);
    (func, header, d_phi)
}

/// Dead transport is removed before ownership planning. Each incoming list
/// keeps its source owner until its real last use, so both entry and backedge
/// lists are released even when the loop exits without another iteration.
#[test]
fn dead_loop_phi_sources_are_released_without_transport() {
    let (mut func, header, d_phi) = dead_loop_phi_function();
    let owners: Vec<_> = func
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .filter(|op| op.opcode == OpCode::BuildList)
        .map(|op| op.results[0])
        .collect();
    assert_eq!(owners.len(), 2);
    insert(&mut func);
    assert!(
        func.blocks[&header].args.is_empty(),
        "unused phi must be pruned"
    );
    for owner in owners {
        assert_eq!(
            func.blocks
                .values()
                .flat_map(|block| &block.ops)
                .filter(|op| op.opcode == OpCode::DecRef && op.operands == [owner])
                .count(),
            1,
            "each incoming list has exactly one release site"
        );
    }
    assert!(
        func.blocks
            .values()
            .flat_map(|block| &block.ops)
            .all(|op| !op.operands.contains(&d_phi))
    );
    let paths: [&[bool]; 3] = [&[], &[true], &[true, true]];
    for path in paths {
        trace(&func, 0, path);
    }
}

#[test]
fn dead_loop_phi_source_releases_survive_refcount_elim_post() {
    let (mut func, header, _) = dead_loop_phi_function();
    run(&mut func, &mut AnalysisManager::new());
    assert!(func.blocks[&header].args.is_empty());
    let paths: [&[bool]; 3] = [&[], &[true], &[true, true]];
    let before: Vec<_> = paths.iter().map(|path| trace(&func, 0, path)).collect();
    let releases = count_decrefs(&func);
    assert!(
        releases > 0,
        "source owners must be released before RC elimination"
    );
    let mut am = AnalysisManager::new();
    molt_passes::tir::passes::refcount_elim::run_post_drop(&mut func, &mut am);
    assert_eq!(
        count_decrefs(&func),
        releases,
        "source releases must survive"
    );
    for (path, expected) in paths.iter().zip(before) {
        assert_eq!(
            trace(&func, 0, path),
            expected,
            "post-drop elimination must preserve exact release order"
        );
    }
}

/// `IterNextUnboxed` writes its value result only on the not-done edge. A
/// following `store_var` makes that result look like a Python local-store
/// root, but the done edge reaches loop exit with the value slot
/// uninitialized. The local lifetime rail must therefore not schedule an
/// unconditional return-boundary `DecRef(value)` in the exit block.
#[test]
fn iter_next_unboxed_del_boundary_not_dropped_on_done_return_boundary() {
    let mut func = TirFunction::new(
        "iter_next_conditional_local_boundary".into(),
        vec![TirType::DynBox],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let iter = func.blocks[&func.entry_block].args[0].id;
    let header = func.fresh_block();
    let body = func.fresh_block();
    let exit = func.fresh_block();
    let seed = func.fresh_value();
    let current = func.fresh_value();
    let value = func.fresh_value();
    let done = func.fresh_value();
    let stored = func.fresh_value();
    for v in [seed, current, value, stored] {
        func.value_types.insert(v, TirType::DynBox);
    }
    func.value_types.insert(done, TirType::Bool);

    {
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(const_str(seed));
        entry.terminator = Terminator::Branch {
            target: header,
            args: vec![seed],
        };
    }
    func.blocks.insert(
        header,
        TirBlock {
            id: header,
            args: vec![TirValue {
                id: current,
                ty: TirType::DynBox,
            }],
            ops: vec![op(OpCode::IterNextUnboxed, vec![iter], vec![value, done])],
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
            ops: vec![original_copy_with_operands(
                molt_ir::OpKind::StoreVar,
                vec![value],
                vec![stored],
            )],
            terminator: Terminator::Branch {
                target: header,
                args: vec![value],
            },
        },
    );
    func.blocks.insert(
        exit,
        TirBlock {
            id: exit,
            args: vec![],
            ops: vec![marker(), op(OpCode::DelBoundary, vec![value], vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.loop_roles.insert(header, LoopRole::LoopHeader);

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);

    let exit_decrefs: Vec<ValueId> = func.blocks[&exit]
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::DecRef)
        .map(|op| op.operands[0])
        .collect();
    assert!(
        !exit_decrefs.contains(&value),
        "done-edge return must not drop the conditionally-valid iterator value; exit drops={exit_decrefs:?}"
    );
    assert!(
        func.blocks[&exit]
            .ops
            .iter()
            .all(|op| op.opcode != OpCode::DelBoundary),
        "drop insertion must consume DelBoundary markers even when the safe action is deletion"
    );
}

/// Parameters are borrowed — never dropped.
#[test]
fn params_not_dropped() {
    let mut func = TirFunction::new(
        "p".into(),
        vec![TirType::Str],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let p0 = ValueId(0);
    let r = func.fresh_value();
    func.value_types.insert(r, TirType::Str);
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops
            .push(named_call("fixture_external_call", vec![p0], vec![r]));
        b.terminator = Terminator::Return { values: vec![r] };
    }
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    let decrefs: Vec<ValueId> = func.blocks[&entry]
        .ops
        .iter()
        .filter(|o| o.opcode == OpCode::DecRef)
        .map(|o| o.operands[0])
        .collect();
    assert!(!decrefs.contains(&p0), "parameter must not be dropped");
}

/// Borrow inference: a value whose only use is a call argument and is dead
/// after the call is dropped AFTER the call (last-use), never before.
#[test]
fn borrow_into_call_dropped_after() {
    let mut func = TirFunction::new(
        "bc".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let x = func.fresh_value();
    let res = func.fresh_value();
    let out = func.fresh_value();
    for v in [x, res, out] {
        func.value_types.insert(v, TirType::Str);
    }
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(owned_string(x));
        b.ops
            .push(named_call("fixture_external_call", vec![x], vec![res]));
        b.ops
            .push(named_call("fixture_external_call", vec![res], vec![out]));
        b.terminator = Terminator::Return { values: vec![out] };
    }
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    // x's last use is op 1 (the call). DecRef(x) must come AFTER op 1, before
    // the next op. Find the index of DecRef(x) and assert it follows the call.
    let ops = &func.blocks[&entry].ops;
    let call_x_idx = ops
        .iter()
        .position(|o| o.opcode == OpCode::Call && o.operands == vec![x])
        .unwrap();
    let decref_x_idx = ops
        .iter()
        .position(|o| o.opcode == OpCode::DecRef && o.operands == vec![x]);
    assert!(decref_x_idx.is_some(), "x dropped at last use");
    assert!(decref_x_idx.unwrap() > call_x_idx, "drop AFTER the call");
}

/// Terminal ownership must never invent persistent storage for high-level yields.
#[test]
fn high_level_suspension_requires_explicit_frame_lowering() {
    for opcode in [OpCode::Yield, OpCode::YieldFrom] {
        let mut func = TirFunction::new(
            "unlowered_yield".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let frame = func.blocks[&func.entry_block].args[0].id;
        func.blocks
            .get_mut(&func.entry_block)
            .unwrap()
            .ops
            .push(op(opcode, vec![frame], vec![]));
        let error = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(&mut func, &mut AnalysisManager::new());
        }))
        .expect_err("an unlowered suspension must fail at the ownership boundary");
        let message = error
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| error.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            message.contains("high-level suspension must be lowered"),
            "{message}"
        );
    }
}

/// Loop accumulator: a heap accumulator threaded through a header block arg
/// and updated on the back-edge gets a drop for the dead previous value, and
/// the loop-exit value is dropped (dead after the loop).
#[test]
fn loop_accumulator_dropped() {
    let mut func = TirFunction::new(
        "loop".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let header = func.fresh_block();
    let body = func.fresh_block();
    let exit = func.fresh_block();
    let acc0 = func.fresh_value();
    let acc_phi = func.fresh_value();
    let cond = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let cond_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    let acc_next = func.fresh_value();
    for v in [acc0, acc_phi, acc_next] {
        func.value_types.insert(v, TirType::Str);
    }
    func.value_types.insert(cond, TirType::Bool);
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(const_str(acc0));
        b.terminator = Terminator::Branch {
            target: header,
            args: vec![acc0],
        };
    }
    func.blocks.insert(
        header,
        TirBlock {
            id: header,
            args: vec![TirValue {
                id: acc_phi,
                ty: TirType::Str,
            }],
            ops: vec![op(OpCode::Copy, vec![cond_input], vec![cond])],
            terminator: Terminator::CondBranch {
                cond,
                then_block: body,
                then_args: vec![],
                else_block: exit,
                else_args: vec![],
            },
        },
    );
    func.blocks.insert(
        body,
        TirBlock {
            id: body,
            args: vec![],
            // acc_next = Call(acc_phi): consumes the phi, produces a new owned acc.
            ops: vec![named_call(
                "fixture_external_call",
                vec![acc_phi],
                vec![acc_next],
            )],
            terminator: Terminator::Branch {
                target: header,
                args: vec![acc_next],
            },
        },
    );
    func.blocks.insert(
        exit,
        TirBlock {
            id: exit,
            args: vec![],
            ops: vec![],
            // The final acc_phi is dead (not returned).
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.loop_roles.insert(header, LoopRole::LoopHeader);
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    // The loop-exit value (acc_phi, live-out of header into exit but dead in
    // exit) must be dropped at the exit block entry (edge-dying rule).
    let exit_decrefs: Vec<ValueId> = func.blocks[&exit]
        .ops
        .iter()
        .filter(|o| o.opcode == OpCode::DecRef)
        .map(|o| o.operands[0])
        .collect();
    assert!(
        exit_decrefs.contains(&acc_phi),
        "loop-exit dead accumulator must be dropped at exit entry; got {exit_decrefs:?}"
    );
}

#[test]
fn explicit_del_boundary_root_not_edge_dropped_at_loop_exit() {
    let mut func = TirFunction::new(
        "explicit_boundary_loop".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let header = func.fresh_block();
    let body = func.fresh_block();
    let exit = func.fresh_block();
    let stale_release_root = func.fresh_value();
    let current_seed = func.fresh_value();
    let current_phi = func.fresh_value();
    let cond = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let cond_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    let next_value = func.fresh_value();
    let next_slot = func.fresh_value();
    for v in [
        stale_release_root,
        current_seed,
        current_phi,
        next_value,
        next_slot,
    ] {
        func.value_types.insert(v, TirType::Str);
    }
    func.value_types.insert(cond, TirType::Bool);
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(owned_string(stale_release_root));
        b.ops.push(owned_string(current_seed));
        b.terminator = Terminator::Branch {
            target: header,
            args: vec![current_seed],
        };
    }
    func.blocks.insert(
        header,
        TirBlock {
            id: header,
            args: vec![TirValue {
                id: current_phi,
                ty: TirType::Str,
            }],
            ops: vec![op(OpCode::Copy, vec![cond_input], vec![cond])],
            terminator: Terminator::CondBranch {
                cond,
                then_block: body,
                then_args: vec![],
                else_block: exit,
                else_args: vec![],
            },
        },
    );
    let mut body_boundary = op(OpCode::DelBoundary, vec![stale_release_root], vec![]);
    body_boundary
        .attrs
        .insert("s_value".into(), AttrValue::Str("value".into()));
    func.blocks.insert(
        body,
        TirBlock {
            id: body,
            args: vec![],
            ops: vec![
                body_boundary,
                owned_string(next_value),
                original_copy_with_operands(
                    molt_ir::OpKind::StoreVar,
                    vec![next_value],
                    vec![next_slot],
                ),
            ],
            terminator: Terminator::Branch {
                target: header,
                args: vec![next_slot],
            },
        },
    );
    let mut exit_boundary = op(OpCode::DelBoundary, vec![current_phi], vec![]);
    exit_boundary
        .attrs
        .insert("s_value".into(), AttrValue::Str("value".into()));
    func.blocks.insert(
        exit,
        TirBlock {
            id: exit,
            args: vec![],
            ops: vec![exit_boundary],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.loop_roles.insert(header, LoopRole::LoopHeader);

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);

    let body_drops: Vec<ValueId> = func.blocks[&body]
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::DecRef)
        .map(|op| op.operands[0])
        .collect();
    assert!(
        body_drops.contains(&stale_release_root),
        "the explicit body boundary must remain the release authority; drops={body_drops:?}"
    );
    let exit_entry_drops: Vec<ValueId> = func.blocks[&exit]
        .ops
        .iter()
        .take_while(|op| op.opcode == OpCode::DecRef)
        .map(|op| op.operands[0])
        .collect();
    assert!(
        !exit_entry_drops.contains(&stale_release_root),
        "a path-conditioned explicit release root must not also be edge-dropped at the loop exit; drops={exit_entry_drops:?}"
    );
}

#[test]
fn explicit_del_boundary_splits_shared_return_keep_path_release() {
    let mut func = TirFunction::new(
        "explicit_boundary_diamond".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let del_path = func.fresh_block();
    let keep_path = func.fresh_block();
    let exit = func.fresh_block();
    let owner = func.fresh_value();
    let stored = func.fresh_value();
    let cond = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let cond_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    for v in [owner, stored] {
        func.value_types.insert(v, TirType::DynBox);
    }
    func.value_types.insert(cond, TirType::Bool);
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(finalizer_call(owner));
        b.ops.push(original_copy_with_operands(
            molt_ir::OpKind::StoreVar,
            vec![owner],
            vec![stored],
        ));
        b.ops.push(op(OpCode::Copy, vec![cond_input], vec![cond]));
        b.terminator = Terminator::CondBranch {
            cond,
            then_block: del_path,
            then_args: vec![],
            else_block: keep_path,
            else_args: vec![],
        };
    }
    func.blocks.insert(
        del_path,
        TirBlock {
            id: del_path,
            args: vec![],
            ops: vec![op(OpCode::DelBoundary, vec![stored], vec![])],
            terminator: Terminator::Branch {
                target: exit,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        keep_path,
        TirBlock {
            id: keep_path,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: exit,
                args: vec![],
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

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);

    let del_drops: Vec<ValueId> = func.blocks[&del_path]
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::DecRef)
        .map(|op| op.operands[0])
        .collect();
    assert_eq!(
        del_drops,
        vec![owner],
        "the explicit del path must keep exactly its boundary release"
    );
    let exit_drops: Vec<ValueId> = func.blocks[&exit]
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::DecRef)
        .map(|op| op.operands[0])
        .collect();
    assert!(
        !exit_drops.contains(&owner),
        "the shared return block cannot drop a root already released on another incoming path"
    );
    let keep_split_releases = func.blocks.iter().any(|(&bid, block)| {
        bid != entry
            && bid != del_path
            && bid != keep_path
            && bid != exit
            && block
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::DecRef && op.operands == vec![owner])
            && matches!(
                &block.terminator,
                Terminator::Branch { target, args }
                    if *target == exit && args.is_empty()
            )
    });
    assert!(
        keep_split_releases,
        "the keep path must get an edge-local release for the owner skipped by the del path"
    );
}

#[test]
fn explicit_del_boundary_join_before_return_splits_keep_edge() {
    let mut func = TirFunction::new(
        "explicit_boundary_join_before_return".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let del_path = func.fresh_block();
    let keep_path = func.fresh_block();
    let join = func.fresh_block();
    let exit = func.fresh_block();
    let owner = func.fresh_value();
    let stored = func.fresh_value();
    let cond = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let cond_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    for v in [owner, stored] {
        func.value_types.insert(v, TirType::DynBox);
    }
    func.value_types.insert(cond, TirType::Bool);

    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(finalizer_call(owner));
        b.ops.push(original_copy_with_operands(
            molt_ir::OpKind::StoreVar,
            vec![owner],
            vec![stored],
        ));
        b.ops.push(op(OpCode::Copy, vec![cond_input], vec![cond]));
        b.terminator = Terminator::CondBranch {
            cond,
            then_block: del_path,
            then_args: vec![],
            else_block: keep_path,
            else_args: vec![],
        };
    }
    func.blocks.insert(
        del_path,
        TirBlock {
            id: del_path,
            args: vec![],
            ops: vec![op(OpCode::DelBoundary, vec![stored], vec![])],
            terminator: Terminator::Branch {
                target: join,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        keep_path,
        TirBlock {
            id: keep_path,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: join,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: exit,
                args: vec![],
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

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);

    let del_drops: Vec<ValueId> = func.blocks[&del_path]
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::DecRef)
        .map(|op| op.operands[0])
        .collect();
    assert_eq!(
        del_drops,
        vec![owner],
        "the explicit del path must keep exactly its boundary release"
    );
    for (block_id, label) in [(join, "join"), (exit, "return")] {
        let drops: Vec<ValueId> = func.blocks[&block_id]
            .ops
            .iter()
            .filter(|op| op.opcode == OpCode::DecRef)
            .map(|op| op.operands[0])
            .collect();
        assert!(
            !drops.contains(&owner),
            "the {label} block cannot drop a root already released on one incoming history: {drops:?}"
        );
    }
    let keep_split_releases = func.blocks.iter().any(|(&bid, block)| {
        bid != entry
            && bid != del_path
            && bid != keep_path
            && bid != join
            && bid != exit
            && block
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::DecRef && op.operands == vec![owner])
            && matches!(
                &block.terminator,
                Terminator::Branch { target, args }
                    if *target == join && args.is_empty()
            )
    });
    assert!(
        keep_split_releases,
        "the keep path must release the owner before histories merge at the join"
    );
}

/// Mixed-ownership phi, INCOMING side (§5 retain). A loop accumulator phi is
/// seeded on the loop-ENTRY edge with a transparent alias of a BORROWED
/// parameter (`x = base`), and updated on the back-edge with a fresh owned
/// value. Because the loop body drops the phi each iteration, the borrowed
/// entry value must be RETAINED on the entry edge (before the preheader's
/// terminator) so the phi uniformly owns a `+1`. The back-edge's fresh owned
/// value must NOT be retained (that would leak the accumulator each iteration).
#[test]
fn mixed_phi_borrowed_param_retained_on_entry_edge() {
    // param `base` (id 0), preheader binds the accumulator phi to Copy(base).
    let mut func = TirFunction::new(
        "apply".into(),
        vec![TirType::Str],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let base = ValueId(0);
    let pre = func.fresh_block(); // preheader
    let header = func.fresh_block();
    let body = func.fresh_block();
    let exit = func.fresh_block();
    let x0 = func.fresh_value(); // Copy(base) — borrowed alias seeding the phi
    let acc_phi = func.fresh_value();
    let load_x = func.fresh_value(); // Copy(acc_phi) in body
    let cond = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let cond_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    let acc_next = func.fresh_value(); // fresh owned (Call result)
    for v in [x0, acc_phi, load_x, acc_next] {
        func.value_types.insert(v, TirType::Str);
    }
    func.value_types.insert(cond, TirType::Bool);
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.terminator = Terminator::Branch {
            target: pre,
            args: vec![],
        };
    }
    // preheader: x0 = copy_var(base) → transparent alias of the param.
    func.blocks.insert(
        pre,
        TirBlock {
            id: pre,
            args: vec![],
            ops: vec![{
                let mut o = op(OpCode::Copy, vec![base], vec![x0]);
                o.origin = Some(molt_ir::OpKind::CopyVar);
                o
            }],
            terminator: Terminator::Branch {
                target: header,
                args: vec![x0],
            },
        },
    );
    func.blocks.insert(
        header,
        TirBlock {
            id: header,
            args: vec![TirValue {
                id: acc_phi,
                ty: TirType::Str,
            }],
            ops: vec![op(OpCode::Copy, vec![cond_input], vec![cond])],
            terminator: Terminator::CondBranch {
                cond,
                then_block: body,
                then_args: vec![],
                else_block: exit,
                else_args: vec![],
            },
        },
    );
    func.blocks.insert(
        body,
        TirBlock {
            id: body,
            args: vec![],
            ops: vec![
                {
                    let mut o = op(OpCode::Copy, vec![acc_phi], vec![load_x]);
                    o.origin = Some(molt_ir::OpKind::LoadVar);
                    o
                },
                // acc_next = Call(load_x, base): fresh owned, reads base each iter.
                named_call("fixture_external_call", vec![load_x, base], vec![acc_next]),
            ],
            terminator: Terminator::Branch {
                target: header,
                args: vec![acc_next],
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
    func.loop_roles.insert(header, LoopRole::LoopHeader);
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    // The preheader must IncRef the borrowed `x0` (alias of the param) before
    // its terminator — the entry-edge retain.
    let pre_increfs: Vec<ValueId> = func.blocks[&pre]
        .ops
        .iter()
        .filter(|o| o.opcode == OpCode::IncRef)
        .flat_map(|o| o.operands.clone())
        .collect();
    assert!(
        pre_increfs.contains(&x0),
        "borrowed param alias seeding the loop phi must be retained on the entry edge; got {pre_increfs:?}"
    );
    // The back-edge (body) must NOT retain the fresh owned `acc_next` — that
    // would leak one accumulator per iteration.
    let body_increfs: Vec<ValueId> = func.blocks[&body]
        .ops
        .iter()
        .filter(|o| o.opcode == OpCode::IncRef)
        .flat_map(|o| o.operands.clone())
        .collect();
    assert!(
        !body_increfs.contains(&acc_next),
        "fresh owned back-edge value must NOT be retained (would leak); got {body_increfs:?}"
    );
    // The param itself is never dropped (borrowed ABI).
    let any_decref_base = func
        .blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .any(|o| o.opcode == OpCode::DecRef && o.operands == vec![base]);
    assert!(!any_decref_base, "parameter must never be directly dropped");
}

/// Mixed-ownership phi, OUTGOING side (§3 incoming-arg exclusion). An owned
/// value is FORWARDED as a branch arg into a join block's phi through a
/// multi-block chain (the shape the inliner produces). The value's ownership
/// transfers INTO the phi, so it must NOT be edge-dropped at the join entry —
/// the phi is released by its own last-use drop. A spurious join-entry drop
/// plus the phi's drop is a double-free.
#[test]
fn forwarded_owned_value_not_edge_dropped_at_join() {
    let mut func = TirFunction::new(
        "fwd".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let mid = func.fresh_block();
    let join = func.fresh_block();
    let owned = func.fresh_value(); // fresh owned (ConstStr)
    let fwd = func.fresh_value(); // Copy(owned) — alias forwarded to the phi
    let phi = func.fresh_value();
    let used = func.fresh_value();
    for v in [owned, fwd, phi, used] {
        func.value_types.insert(v, TirType::Str);
    }
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.terminator = Terminator::Branch {
            target: mid,
            args: vec![],
        };
    }
    func.blocks.insert(
        mid,
        TirBlock {
            id: mid,
            args: vec![],
            ops: vec![const_str(owned), {
                let mut o = op(OpCode::Copy, vec![owned], vec![fwd]);
                o.origin = Some(molt_ir::OpKind::CopyVar);
                o
            }],
            // Forward `fwd` (owned, via alias) into the join's phi.
            terminator: Terminator::Branch {
                target: join,
                args: vec![fwd],
            },
        },
    );
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![TirValue {
                id: phi,
                ty: TirType::Str,
            }],
            ops: vec![named_call("fixture_external_call", vec![phi], vec![used])],
            terminator: Terminator::Return { values: vec![used] },
        },
    );
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    // The forwarded owned value (`fwd`, alias root `owned`) must NOT be dropped
    // at the join entry — it transferred into the phi. The phi's own last-use
    // drop (after the Call) releases the object exactly once.
    let join_entry_decrefs: Vec<ValueId> = func.blocks[&join]
        .ops
        .iter()
        .take_while(|o| o.opcode == OpCode::DecRef)
        .flat_map(|o| o.operands.clone())
        .collect();
    assert!(
        !join_entry_decrefs.contains(&fwd) && !join_entry_decrefs.contains(&owned),
        "forwarded owned value must not be edge-dropped at the join; got {join_entry_decrefs:?}"
    );
    // Exactly one DecRef releases the group (the phi at its last use in join).
    let total_group_decrefs = func
        .blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .filter(|o| {
            o.opcode == OpCode::DecRef
                && o.operands
                    .first()
                    .is_some_and(|&v| v == fwd || v == owned || v == phi)
        })
        .count();
    assert_eq!(
        total_group_decrefs, 1,
        "the owned forwarded group must be released exactly once, not double-freed"
    );
}

#[test]
fn phi_edge_clean_transfer_ignores_release_on_other_branch() {
    let mut func = TirFunction::new(
        "branch_or_phi".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let then_block = func.fresh_block();
    let else_block = func.fresh_block();
    let join = func.fresh_block();
    let source = func.fresh_value(); // fresh owned result used by both arms
    let then_alias = func.fresh_value(); // transparent alias forwarded to the phi
    let fallback = func.fresh_value();
    let selected = func.fresh_value(); // `source or fallback` result on else arm
    let phi = func.fresh_value();
    for v in [source, then_alias, fallback, selected, phi] {
        func.value_types.insert(v, TirType::Str);
    }
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops
            .push(named_call("fixture_external_call", vec![], vec![source]));
        b.terminator = Terminator::CondBranch {
            cond: source,
            then_block,
            then_args: vec![],
            else_block,
            else_args: vec![],
        };
    }
    func.blocks.insert(
        then_block,
        TirBlock {
            id: then_block,
            args: vec![],
            ops: vec![{
                let mut o = op(OpCode::Copy, vec![source], vec![then_alias]);
                o.origin = Some(molt_ir::OpKind::CopyVar);
                o
            }],
            terminator: Terminator::Branch {
                target: join,
                args: vec![then_alias],
            },
        },
    );
    func.blocks.insert(
        else_block,
        TirBlock {
            id: else_block,
            args: vec![],
            ops: vec![
                const_str(fallback),
                op(OpCode::Or, vec![source, fallback], vec![selected]),
            ],
            terminator: Terminator::Branch {
                target: join,
                args: vec![selected],
            },
        },
    );
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![TirValue {
                id: phi,
                ty: TirType::Str,
            }],
            ops: vec![named_call("fixture_external_call", vec![phi], vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);

    let then_increfs: Vec<ValueId> = func.blocks[&then_block]
        .ops
        .iter()
        .filter(|o| o.opcode == OpCode::IncRef)
        .flat_map(|o| o.operands.clone())
        .collect();
    assert!(
        then_increfs.is_empty(),
        "release planning is path-sensitive: an else-arm release must not \
             force a retain on the clean-transfer then edge, got {then_increfs:?}"
    );
}

/// Mixed-ownership phi, CRITICAL-EDGE SPLIT (§5 ambiguous-arc retain; round-4
/// Finding 2). When a predecessor reaches an OWNED phi via MORE THAN ONE arc
/// with DIFFERENT args, a before-terminator IncRef would wrongly fire on the
/// other arc, so the pass SPLITS the critical edge: it inserts a fresh block
/// holding the edge-exact `IncRef` + an unconditional `Branch` to the target,
/// and retargets exactly that arc to the new block. This is the only path that
/// allocates a block (it is why the pass is `Mutates::Cfg`), and it shipped
/// with ZERO coverage before this test.
///
/// Shape: `entry` ends in a `Switch` whose case-0 and DEFAULT arcs BOTH target
/// `join` but forward DIFFERENT args into `join`'s single owned phi — case-0
/// forwards a transparent alias of the borrowed param `base` (BORROWED → must
/// retain), default forwards a freshly minted owned `ConstStr` (clean transfer
/// → no retain). `join` consumes the phi (a `Call`) and returns nothing, so the
/// phi is dropped and the borrowed case-0 edge needs its `+1`. Because case-0
/// and default both go to `join`, the retain cannot be placed before `entry`'s
/// terminator (it would also fire on the default arc); it must be split onto
/// the case-0 arc.
#[test]
fn mixed_phi_critical_edge_split_inserts_fresh_incref_block() {
    // param `base` (id 0): borrowed heap Str.
    let mut func = TirFunction::new(
        "split".into(),
        vec![TirType::Str],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let base = ValueId(0);
    let join = func.fresh_block();
    let case0_alias = func.fresh_value(); // Copy(base) — borrowed alias (case 0 arg)
    let sel = func.fresh_value(); // Switch selector (raw)
    let fresh_owned = func.fresh_value(); // ConstStr — fresh owned (default arg)
    let phi = func.fresh_value(); // join's owned obj-lane phi
    let used = func.fresh_value(); // Call(phi) result
    for v in [case0_alias, fresh_owned, phi, used] {
        func.value_types.insert(v, TirType::Str);
    }
    func.value_types.insert(sel, TirType::I64);
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        // case0_alias = copy_var(base): a transparent (borrowed) alias of the
        // param; fresh_owned = ConstStr: a freshly minted owned value; sel: the
        // raw Switch selector.
        b.ops.push({
            let mut o = op(OpCode::Copy, vec![base], vec![case0_alias]);
            o.origin = Some(molt_ir::OpKind::CopyVar);
            o
        });
        b.ops.push(const_str(fresh_owned));
        b.ops.push(TirOp {
            attrs: AttrDict::from_iter([("value".into(), molt_ir::tir::ops::AttrValue::Int(39))]),
            ..op(OpCode::ConstInt, vec![], vec![sel])
        });
        // Switch: case 0 → join(case0_alias); default → join(fresh_owned).
        // TWO arcs to `join` with DIFFERENT args ⇒ a critical edge.
        b.terminator = Terminator::Switch {
            value: sel,
            cases: vec![(0, join, vec![case0_alias])],
            default: join,
            default_args: vec![fresh_owned],
        };
    }
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![TirValue {
                id: phi,
                ty: TirType::Str,
            }],
            // Consume the phi (drops it at its last use) and return nothing so the
            // phi dies in `join` — the case-0 borrowed edge therefore needs a +1.
            ops: vec![named_call("fixture_external_call", vec![phi], vec![used])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    let n_blocks_before = func.blocks.len();
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);

    // A fresh block must have been inserted by the critical-edge split.
    assert!(
        func.blocks.len() > n_blocks_before,
        "the critical-edge split must allocate a fresh block; before={n_blocks_before} after={}",
        func.blocks.len()
    );

    // `entry`'s case-0 arc must now target a NEW block (not `join`): the retarget.
    // The default arc must still go to `join` (unsplit, clean transfer).
    let (case0_target, default_target) = match &func.blocks[&entry].terminator {
        Terminator::Switch { cases, default, .. } => (cases[0].1, *default),
        other => panic!("entry terminator must remain a Switch, got {other:?}"),
    };
    assert_ne!(
        case0_target, join,
        "the borrowed case-0 arc must be retargeted away from `join` to the split block"
    );
    assert_eq!(
        default_target, join,
        "the clean-transfer default arc must stay pointed at `join` (not split)"
    );

    // The split block must (a) hold an IncRef of the borrowed alias `case0_alias`
    // and (b) branch unconditionally to `join` forwarding that same arg.
    let split = &func.blocks[&case0_target];
    let split_increfs: Vec<ValueId> = split
        .ops
        .iter()
        .filter(|o| o.opcode == OpCode::IncRef)
        .flat_map(|o| o.operands.clone())
        .collect();
    assert!(
        split_increfs.contains(&case0_alias),
        "the split block must retain (IncRef) the borrowed case-0 value; got {split_increfs:?}"
    );
    match &split.terminator {
        Terminator::Branch { target, args } => {
            assert_eq!(
                *target, join,
                "split block must branch to the original target"
            );
            assert_eq!(
                args,
                &vec![case0_alias],
                "split block must forward the case-0 arg it took over"
            );
        }
        other => panic!("split block must end in an unconditional Branch, got {other:?}"),
    }

    // The default (clean-transfer, freshly owned) value must NOT be retained
    // anywhere — retaining it would leak.
    let any_incref_fresh = func
        .blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .any(|o| o.opcode == OpCode::IncRef && o.operands.first() == Some(&fresh_owned));
    assert!(
        !any_incref_fresh,
        "the clean-transfer default value must not be retained (would leak)"
    );

    // The split result must be a valid CFG: re-run the analysis self-check over
    // the post-split function (mirrors MOLT_VERIFY_ANALYSIS=1) — a malformed
    // split (dangling edge / unreachable target) would diverge the recomputed
    // dominators from a fresh build.
    let mut verify_am = AnalysisManager::new();
    let preds = molt_passes::tir::dominators::build_pred_map_with(
        &func,
        molt_passes::tir::dominators::CfgEdgePolicy::Full,
    );
    let reachable = molt_passes::tir::dominators::reachable_blocks_with(
        &func,
        molt_passes::tir::dominators::CfgEdgePolicy::Full,
    );
    assert!(
        reachable.contains(&case0_target),
        "the split block must be reachable from entry"
    );
    assert!(
        preds.get(&join).is_some_and(|p| p.contains(&case0_target)),
        "the split block must be a predecessor of the original target"
    );
    // Liveness recomputes cleanly over the mutated CFG (would panic on a
    // use-before-def introduced by a bad split).
    let _ = verify_am.get::<TirLiveness>(&func).clone();
}

/// A root forwarded into the same join phi by every predecessor transfers one
/// owner into the phi; path-specific edge dying must not release it beside the
/// transfer.  The phi's own last use remains the sole release authority.
///
/// Shape (a diamond where the SAME owned root reaches a join on BOTH edges):
/// `entry` mints one owned value `r`, then branches to `p1` / `p2`. `p1`
/// forwards `r` straight into the join's phi (a transfer). `p2` forwards `r`
/// into the join's phi too (through a transparent alias `r_alias`, the
/// load-var shape) — so `r`'s root is forwarded by MORE THAN ONE predecessor
/// and moves into the phi on both incoming arcs. The join consumes the phi (a
/// `Call`) and returns nothing. There is exactly ONE underlying owned object;
/// the assertion is that the pass emits AT MOST ONE `DecRef` naming any member
/// of `r`'s group across the whole function.
#[test]
fn forwarded_into_phi_on_every_edge_releases_exactly_once() {
    let mut func = TirFunction::new(
        "diamond".into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let p1 = func.fresh_block();
    let p2 = func.fresh_block();
    let join = func.fresh_block();
    let r = func.fresh_value(); // fresh owned (ConstStr) defined in entry
    let cond = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let cond_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    let r_alias = func.fresh_value(); // Copy(r) in p2 — transparent alias of r
    let phi = func.fresh_value(); // join's owned obj-lane phi
    let used = func.fresh_value(); // Call(phi) result
    for v in [r, r_alias, phi, used] {
        func.value_types.insert(v, TirType::Str);
    }
    func.value_types.insert(cond, TirType::Bool);
    let entry = func.entry_block;
    {
        let b = func.blocks.get_mut(&entry).unwrap();
        b.ops.push(const_str(r));
        b.ops.push(op(OpCode::Copy, vec![cond_input], vec![cond]));
        b.terminator = Terminator::CondBranch {
            cond,
            then_block: p1,
            then_args: vec![],
            else_block: p2,
            else_args: vec![],
        };
    }
    // p1: forward `r` straight into the join phi.
    func.blocks.insert(
        p1,
        TirBlock {
            id: p1,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: join,
                args: vec![r],
            },
        },
    );
    // p2: r_alias = load_var(r) [transparent alias]; forward the alias into the
    // SAME phi position → `r`'s root is forwarded by a 2nd predecessor.
    func.blocks.insert(
        p2,
        TirBlock {
            id: p2,
            args: vec![],
            ops: vec![{
                let mut o = op(OpCode::Copy, vec![r], vec![r_alias]);
                o.origin = Some(molt_ir::OpKind::LoadVar);
                o
            }],
            terminator: Terminator::Branch {
                target: join,
                args: vec![r_alias],
            },
        },
    );
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![TirValue {
                id: phi,
                ty: TirType::Str,
            }],
            ops: vec![named_call("fixture_external_call", vec![phi], vec![used])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);
    // The single owned object (`r`'s alias group: r, r_alias, phi) is released
    // exactly once by the phi after its last use.
    let group_decrefs = func
        .blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .filter(|o| {
            o.opcode == OpCode::DecRef
                && o.operands
                    .first()
                    .is_some_and(|&v| v == r || v == r_alias || v == phi)
        })
        .count();
    assert_eq!(
        group_decrefs, 1,
        "the transferred phi group must have one release authority; got {group_decrefs}"
    );
}

/// A join-wide incoming-root set must not suppress a release on a sibling arc.
/// `r` transfers into `join` through `p1`, remains live through `p2` only for
/// `keep`, and dies specifically on `p2 -> join` where a distinct owner `q`
/// feeds the phi.  This is the asymmetric authority shape that requires an
/// edge split: a join-entry release would double-release `r` on the `p1` path,
/// while omitting the `p2` release leaks it on that path.
#[test]
fn forwarded_into_phi_on_one_edge_drops_on_the_asymmetric_sibling_arc() {
    let mut func = TirFunction::new(
        "asymmetric_phi_transfer".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let p1 = func.fresh_block();
    let p2 = func.fresh_block();
    let keep = func.fresh_block();
    let join = func.fresh_block();
    let r = func.fresh_value();
    let q = func.fresh_value();
    let choose_p1 = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let choose_p1_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    let choose_join = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let choose_join_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    let phi = func.fresh_value();
    let join_used = func.fresh_value();
    let keep_used = func.fresh_value();
    for value in [r, q, phi, join_used, keep_used] {
        func.value_types.insert(value, TirType::Str);
    }
    for value in [choose_p1, choose_join] {
        func.value_types.insert(value, TirType::Bool);
    }

    let entry = func.entry_block;
    {
        let block = func.blocks.get_mut(&entry).unwrap();
        block.ops.push(owned_string(r));
        block
            .ops
            .push(op(OpCode::Copy, vec![choose_p1_input], vec![choose_p1]));
        block.terminator = Terminator::CondBranch {
            cond: choose_p1,
            then_block: p1,
            then_args: vec![],
            else_block: p2,
            else_args: vec![],
        };
    }
    func.blocks.insert(
        p1,
        TirBlock {
            id: p1,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: join,
                args: vec![r],
            },
        },
    );
    func.blocks.insert(
        p2,
        TirBlock {
            id: p2,
            args: vec![],
            ops: vec![
                owned_string(q),
                op(OpCode::Copy, vec![choose_join_input], vec![choose_join]),
            ],
            terminator: Terminator::CondBranch {
                cond: choose_join,
                then_block: join,
                then_args: vec![q],
                else_block: keep,
                else_args: vec![],
            },
        },
    );
    func.blocks.insert(
        keep,
        TirBlock {
            id: keep,
            args: vec![],
            ops: vec![named_call(
                "fixture_external_call",
                vec![r],
                vec![keep_used],
            )],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![TirValue {
                id: phi,
                ty: TirType::Str,
            }],
            ops: vec![named_call(
                "fixture_external_call",
                vec![phi],
                vec![join_used],
            )],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    let mut am = AnalysisManager::new();
    run(&mut func, &mut am);

    let p2_join_arc = match &func.blocks[&p2].terminator {
        Terminator::CondBranch {
            then_block,
            else_block,
            ..
        } => {
            assert_eq!(*else_block, keep, "the r-live arc must remain unsplit");
            *then_block
        }
        other => panic!("p2 must remain conditional, got {other:?}"),
    };
    assert_ne!(p2_join_arc, join, "the asymmetric dying arc must be split");
    let split = &func.blocks[&p2_join_arc];
    assert_eq!(
        split
            .ops
            .iter()
            .filter(|op| op.opcode == OpCode::DecRef && op.operands == [r])
            .count(),
        1,
        "r must be released exactly once on p2 -> join"
    );
    assert!(matches!(
        &split.terminator,
        Terminator::Branch { target, args } if *target == join && args == &[q]
    ));
    assert!(
        func.blocks[&join]
            .ops
            .iter()
            .all(|op| op.opcode != OpCode::DecRef || op.operands != [r]),
        "the join cannot own a path-independent release of r"
    );
    molt_passes::tir::verify::verify_function(&func)
        .expect("asymmetric ownership edge splitting must preserve valid SSA");
}

/// A getter result forwarded to a block argument owns its own reference.
#[test]
fn owned_getter_result_through_single_arc_block_argument() {
    let mut func = TirFunction::new(
        "borrow_through_argument".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let consumer = func.fresh_block();
    let source = func.fresh_value();
    let borrowed = func.fresh_value();
    let carried = func.fresh_value();
    for value in [source, borrowed, carried] {
        func.value_types.insert(value, TirType::DynBox);
    }
    let entry = func.entry_block;
    {
        let block = func.blocks.get_mut(&entry).unwrap();
        block.ops = vec![
            named_call("fixture_external_call", vec![], vec![source]),
            op(OpCode::LoadAttr, vec![source], vec![borrowed]),
        ];
        block.terminator = Terminator::Branch {
            target: consumer,
            args: vec![borrowed],
        };
    }
    func.blocks.insert(
        consumer,
        TirBlock {
            id: consumer,
            args: vec![TirValue {
                id: carried,
                ty: TirType::DynBox,
            }],
            ops: vec![named_call("fixture_external_call", vec![carried], vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    insert(&mut func);
    trace(&func, 0, &[]);
}

/// A getter result and an independently produced handler argument merge at
/// a block reached by normal and exceptional transfers. Each reference retires
/// exactly once on its own path.
#[test]
fn owned_getter_result_joins_independent_exception_payload() {
    let mut func = TirFunction::new(
        "keepalive_handler_join".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let forward = func.fresh_block();
    let observed = func.fresh_block();
    let handler = func.fresh_block();
    func.label_id_map.insert(handler.0, 61);
    let source = func.fresh_value();
    let borrowed = func.fresh_value();
    let cond = func.fresh_value();
    // Keep both CFG paths executable; this fixture condition is not a literal.
    let cond_input = crate::fixture_support::append_parameter(&mut func, TirType::Bool);
    let fresh = func.fresh_value();
    let bound = func.fresh_value();
    for value in [source, borrowed, fresh, bound] {
        func.value_types.insert(value, TirType::DynBox);
    }
    func.value_types.insert(cond, TirType::Bool);
    let entry = func.entry_block;
    {
        let block = func.blocks.get_mut(&entry).unwrap();
        block.ops = vec![
            named_call("fixture_external_call", vec![], vec![source]),
            op(OpCode::LoadAttr, vec![source], vec![borrowed]),
            op(OpCode::Copy, vec![cond_input], vec![cond]),
        ];
        block.terminator = Terminator::CondBranch {
            cond,
            then_block: forward,
            then_args: vec![],
            else_block: observed,
            else_args: vec![],
        };
    }
    func.blocks.insert(
        forward,
        TirBlock {
            id: forward,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: handler,
                args: vec![borrowed],
            },
        },
    );
    let mut check = op(OpCode::CheckException, vec![fresh], vec![]);
    check.attrs.insert("value".into(), AttrValue::Int(61));
    func.blocks.insert(
        observed,
        TirBlock {
            id: observed,
            args: vec![],
            ops: vec![
                named_call("fixture_external_call", vec![], vec![fresh]),
                check,
            ],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![TirValue {
                id: bound,
                ty: TirType::DynBox,
            }],
            ops: vec![],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    insert(&mut func);
    let paths: [&[bool]; 3] = [&[true], &[false], &[false, true]];
    for path in paths {
        trace(&func, 0, path);
    }
}

#[test]
fn builtin_reference_result_releases_or_transfers_its_independent_owner() {
    for name in [None, Some("len"), Some("molt_len")] {
        for returned in [false, true] {
            let mut function = TirFunction::new(
                "builtin_reference_owner".into(),
                vec![TirType::Str],
                if returned {
                    TirType::DynBox
                } else {
                    TirType::None
                },
                if returned {
                    molt_ir::FunctionReturnAbi::Value
                } else {
                    molt_ir::FunctionReturnAbi::Void
                },
            );
            let entry = function.entry_block;
            let name_value = function.blocks[&entry].args[0].id;
            let result = function.fresh_value();
            function.value_types.insert(result, TirType::DynBox);
            let mut lookup = original_copy(molt_ir::OpKind::BuiltinFunc, vec![result]);
            lookup
                .attrs
                .insert("s_value".into(), AttrValue::Str("molt_len".into()));
            lookup.attrs.insert("value".into(), AttrValue::Int(1));
            if let Some(name) = name {
                lookup.operands.push(name_value);
                lookup
                    .attrs
                    .insert("builtin_name".into(), AttrValue::Str(name.into()));
            }
            function.blocks.get_mut(&entry).unwrap().ops.push(lookup);
            function.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return {
                values: if returned { vec![result] } else { vec![] },
            };
            run(&mut function, &mut AnalysisManager::new());
            let ops = &function.blocks[&entry].ops;
            assert_eq!(
                ops.iter()
                    .filter(|op| op.opcode == OpCode::DecRef && op.operands == vec![result])
                    .count(),
                usize::from(!returned),
                "{name:?}, returned={returned}"
            );
            assert!(
                !ops.iter()
                    .any(|op| op.opcode == OpCode::IncRef && op.operands == vec![result]),
                "an acquired owner must not be published twice"
            );
            assert!(
                !ops.iter()
                    .any(|op| op.opcode == OpCode::DecRef && op.operands == vec![name_value]),
                "the borrowed name is not the lookup result's owner"
            );
        }
    }
}

#[test]
fn runtime_copy_results_release_or_transfer_only_their_own_reference() {
    // Published acquisitions, constructors, custom-symbol calls, and a boxed
    // immediate-returning mutation all obey the same custody protocol.
    for (kind, arity) in [
        (molt_ir::OpKind::DictGet, 3),
        // The walker retains the runtime's borrowed answer before releasing
        // its inputs, so a bound result is an owner (op_kinds.toml
        // classifier_owned_value, 1b3d0aa771).
        (molt_ir::OpKind::DictSet, 3),
        (molt_ir::OpKind::DictUpdateMissing, 3),
        (molt_ir::OpKind::ListCopy, 1),
        (molt_ir::OpKind::ListIntNew, 2),
        (molt_ir::OpKind::ModuleNew, 1),
        (molt_ir::OpKind::ExceptionCurrent, 0),
        (molt_ir::OpKind::GenSend, 2),
        (molt_ir::OpKind::CallAsync, 1),
        (molt_ir::OpKind::ListAppend, 2),
    ] {
        for returned in [false, true] {
            let mut function = TirFunction::new(
                format!("{kind}_owner"),
                vec![TirType::DynBox],
                if returned {
                    TirType::DynBox
                } else {
                    TirType::None
                },
                if returned {
                    molt_ir::FunctionReturnAbi::Value
                } else {
                    molt_ir::FunctionReturnAbi::Void
                },
            );
            let entry = function.entry_block;
            let operand = function.blocks[&entry].args[0].id;
            let result = function.fresh_value();
            function.value_types.insert(result, TirType::DynBox);
            let mut operation = original_copy(kind, vec![result]);
            operation.operands = vec![operand; arity];
            if kind == molt_ir::OpKind::CallAsync {
                operation
                    .attrs
                    .insert("s_value".into(), AttrValue::Str("poll_body".into()));
            }
            function.blocks.get_mut(&entry).unwrap().ops.push(operation);
            function.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return {
                values: if returned { vec![result] } else { vec![] },
            };
            run(&mut function, &mut AnalysisManager::new());
            let ops = &function.blocks[&entry].ops;
            assert_eq!(
                ops.iter()
                    .filter(|op| op.opcode == OpCode::DecRef && op.operands == vec![result])
                    .count(),
                usize::from(!returned),
                "{kind}, returned={returned}",
            );
            assert!(
                !ops.iter()
                    .any(|op| op.opcode == OpCode::IncRef && op.operands == vec![result]),
                "{kind} already owns its result"
            );
            assert!(
                !ops.iter()
                    .any(|op| op.opcode == OpCode::DecRef && op.operands == vec![operand]),
                "{kind} borrows its operand"
            );
        }
    }
}

#[test]
fn runtime_nonowning_copy_results_do_not_release_borrowed_storage() {
    let (kind, arity) = (molt_ir::OpKind::FunctionClosureBits, 1);
    {
        let mut function = TirFunction::new(
            format!("{kind}_borrow"),
            vec![TirType::DynBox],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let entry = function.entry_block;
        let operand = function.blocks[&entry].args[0].id;
        let result = function.fresh_value();
        function.value_types.insert(result, TirType::DynBox);
        let mut operation = original_copy(kind, vec![result]);
        operation.operands = vec![operand; arity];
        function.blocks.get_mut(&entry).unwrap().ops.push(operation);
        function.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };
        run(&mut function, &mut AnalysisManager::new());
        assert!(
            !function.blocks[&entry]
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::DecRef),
            "{kind} has no result owner to release"
        );
    }
}
