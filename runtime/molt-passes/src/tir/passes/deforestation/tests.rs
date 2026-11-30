use super::tuple_scalarize::run_tuple_scalarize;
use crate::tir::blocks::{Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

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

fn make_call_builtin(name: &str, operand: ValueId, result: ValueId) -> TirOp {
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::CallBuiltin,
        operands: vec![operand],
        results: vec![result],
        attrs: {
            let mut m = AttrDict::default();
            m.insert("name".into(), AttrValue::Str(name.into()));
            m
        },
        source_span: None,
    }
}

/// Build a minimal element-consumer graph, NOT `sum(x for x in data)`:
///
///   bb0 (entry): data = param[0]
///     iter = GetIter(data)
///     → Branch bb1
///   bb1 (loop header):
///     elem = ForIter(iter)
///     → CondBranch(elem_valid, bb2, bb3)
///   bb2 (loop body): [pure ops on elem]
///     → Branch bb1
///   bb3 (exit):
///     result = CallBuiltin("sum", elem)
///     → Return(result)
fn build_iter_sum_function() -> TirFunction {
    let mut func = TirFunction::new(
        "test_sum".into(),
        vec![TirType::DynBox],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    // Values: 0=data(param), 1=iter, 2=elem, 3=elem_valid, 4=result
    let iter_val = func.fresh_value(); // 1
    let elem_val = func.fresh_value(); // 2
    let elem_valid = func.fresh_value(); // 3
    let result_val = func.fresh_value(); // 4

    let bb1 = func.fresh_block(); // loop header
    let bb2 = func.fresh_block(); // loop body
    let bb3 = func.fresh_block(); // exit

    // bb0 (entry): GetIter → Branch bb1
    {
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry
            .ops
            .push(make_op(OpCode::GetIter, vec![ValueId(0)], vec![iter_val]));
        entry.terminator = Terminator::Branch {
            target: bb1,
            args: vec![],
        };
    }

    // bb1 (loop header): ForIter → CondBranch
    func.blocks.insert(
        bb1,
        TirBlock {
            id: bb1,
            args: vec![],
            ops: vec![TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::ForIter,
                operands: vec![iter_val],
                results: vec![elem_val],
                attrs: AttrDict::default(),
                source_span: None,
            }],
            terminator: Terminator::CondBranch {
                cond: elem_valid,
                then_block: bb2,
                then_args: vec![],
                else_block: bb3,
                else_args: vec![],
            },
        },
    );

    // bb2 (loop body): pure — just branches back
    func.blocks.insert(
        bb2,
        TirBlock {
            id: bb2,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: bb1,
                args: vec![],
            },
        },
    );

    // bb3 (exit): CallBuiltin("sum", elem) → Return
    func.blocks.insert(
        bb3,
        TirBlock {
            id: bb3,
            args: vec![],
            ops: vec![make_call_builtin("sum", elem_val, result_val)],
            terminator: Terminator::Return {
                values: vec![result_val],
            },
        },
    );

    func
}

// -----------------------------------------------------------------------
// Test 1: sum(x for x in data) → fused accumulator loop
// -----------------------------------------------------------------------
#[test]
fn tuple_scalarization_preserves_calls_on_individual_iterator_elements() {
    // ForIter produces one element, not the iterator itself. None of these
    // calls may be rewritten into whole-iterator reductions or tag-only IR.
    for name in [
        "len", "sum", "any", "all", "min", "max", "sorted", "reversed", "list", "set", "tuple",
    ] {
        let mut func = build_iter_sum_function();
        for block in func.blocks.values_mut() {
            for op in &mut block.ops {
                if op.opcode == OpCode::CallBuiltin {
                    op.attrs.insert("name".into(), AttrValue::Str(name.into()));
                }
            }
        }
        let before: Vec<_> = func
            .blocks
            .values()
            .flat_map(|block| block.ops.iter())
            .filter(|op| op.opcode == OpCode::CallBuiltin)
            .map(|op| (op.operands.clone(), op.results.clone(), op.attrs.clone()))
            .collect();
        let stats = run_tuple_scalarize(&mut func);
        assert_eq!(stats.values_changed, 0, "{name}");
        let after: Vec<_> = func
            .blocks
            .values()
            .flat_map(|block| block.ops.iter())
            .filter(|op| op.opcode == OpCode::CallBuiltin)
            .map(|op| (op.operands.clone(), op.results.clone(), op.attrs.clone()))
            .collect();
        assert_eq!(after, before, "{name}");
        assert!(
            func.blocks
                .values()
                .flat_map(|block| block.ops.iter())
                .all(|op| !op.attrs.contains_key("fused"))
        );
    }
}
fn make_unpack_sequence(source: ValueId, results: Vec<ValueId>, count: i64) -> TirOp {
    let mut attrs = AttrDict::default();
    attrs.insert("value".into(), AttrValue::Int(count));
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::UnpackSequence,
        operands: vec![source],
        results,
        attrs,
        source_span: None,
    }
}

/// Build a minimal function representing `a, b = b, a + b`:
///
///   bb0 (entry):
///     %0 = param (b)
///     %1 = param (a_plus_b)
///     %2 = BuildTuple(%0, %1)
///     (%3, %4) = unpack_sequence(%2, 2)
///     → Return(%3, %4)
fn build_fib_swap_function() -> TirFunction {
    let mut func = TirFunction::new(
        "fib_swap".into(),
        vec![TirType::I64, TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    // params: ValueId(0)=b, ValueId(1)=a_plus_b
    let tuple_val = func.fresh_value(); // 2
    let new_a = func.fresh_value(); // 3
    let new_b = func.fresh_value(); // 4

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();

    // BuildTuple(%0, %1) -> %2
    entry.ops.push(make_op(
        OpCode::BuildTuple,
        vec![ValueId(0), ValueId(1)],
        vec![tuple_val],
    ));

    // (%3, %4) = unpack_sequence(%2)
    entry
        .ops
        .push(make_unpack_sequence(tuple_val, vec![new_a, new_b], 2));

    entry.terminator = Terminator::Return {
        values: vec![new_a, new_b],
    };

    func
}

// -----------------------------------------------------------------------
// Test: Basic fib swap scalarization
// -----------------------------------------------------------------------
#[test]
fn tuple_scalarize_fib_swap() {
    let mut func = build_fib_swap_function();
    let stats = run_tuple_scalarize(&mut func);

    assert_eq!(stats.values_changed, 1, "should scalarize one tuple");
    assert_eq!(stats.ops_removed, 2, "should remove BuildTuple + unpack");
    assert_eq!(stats.ops_added, 2, "should add 2 Copy ops");

    // The entry block should now have exactly 2 Copy ops (no BuildTuple, no unpack).
    let entry = &func.blocks[&func.entry_block];
    assert_eq!(entry.ops.len(), 2);

    // First Copy: %3 = Copy(%0)  (new_a = b)
    assert_eq!(entry.ops[0].opcode, OpCode::Copy);
    assert_eq!(entry.ops[0].operands, vec![ValueId(0)]);
    assert_eq!(entry.ops[0].results, vec![ValueId(3)]);
    // The annotated parameters prove no raw carrier, so each unpacked
    // result keeps its own reference: an owned alias of its element.
    assert_eq!(entry.ops[0].origin, Some(molt_ir::OpKind::BindingAlias));

    // Second Copy: %4 = Copy(%1)  (new_b = a_plus_b)
    assert_eq!(entry.ops[1].opcode, OpCode::Copy);
    assert_eq!(entry.ops[1].operands, vec![ValueId(1)]);
    assert_eq!(entry.ops[1].results, vec![ValueId(4)]);
    assert_eq!(entry.ops[1].origin, Some(molt_ir::OpKind::BindingAlias));
}

// -----------------------------------------------------------------------
// Test: an escaping tuple stays, and its unpack still reads its items
// -----------------------------------------------------------------------
#[test]
fn tuple_scalarize_escaping_tuple_is_kept_and_its_unpack_reads_its_items() {
    let mut func = TirFunction::new(
        "escape".into(),
        vec![TirType::I64, TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let tuple_val = func.fresh_value(); // 2
    let new_a = func.fresh_value(); // 3
    let new_b = func.fresh_value(); // 4
    let call_result = func.fresh_value(); // 5

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(make_op(
        OpCode::BuildTuple,
        vec![ValueId(0), ValueId(1)],
        vec![tuple_val],
    ));
    entry
        .ops
        .push(make_unpack_sequence(tuple_val, vec![new_a, new_b], 2));
    // A second use: the tuple escapes to a call.
    entry
        .ops
        .push(make_op(OpCode::Call, vec![tuple_val], vec![call_result]));
    entry.terminator = Terminator::Return {
        values: vec![new_a],
    };

    let stats = run_tuple_scalarize(&mut func);

    // A tuple is immutable: the unpack reads its items, and the tuple stays
    // for the call.
    assert_eq!(stats.values_changed, 1);
    assert_eq!(stats.ops_removed, 1);
    let entry = &func.blocks[&func.entry_block];
    assert!(
        entry
            .ops
            .iter()
            .all(|op| op.opcode != OpCode::UnpackSequence)
    );
    let copies: Vec<_> = entry
        .ops
        .iter()
        .filter(|op| op.opcode == OpCode::Copy)
        .map(|op| (op.operands.clone(), op.results.clone()))
        .collect();
    assert_eq!(
        copies,
        vec![
            (vec![ValueId(0)], vec![new_a]),
            (vec![ValueId(1)], vec![new_b])
        ]
    );
    assert_eq!(
        entry
            .ops
            .iter()
            .filter(|op| op.opcode == OpCode::BuildTuple)
            .count(),
        1
    );
}

// -----------------------------------------------------------------------
// Test: Element count mismatch -> NOT scalarized
// -----------------------------------------------------------------------
#[test]
fn tuple_scalarize_count_mismatch_not_eliminated() {
    let mut func = TirFunction::new(
        "mismatch".into(),
        vec![TirType::I64, TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let tuple_val = func.fresh_value(); // 2
    let out_a = func.fresh_value(); // 3
    let out_b = func.fresh_value(); // 4
    let out_c = func.fresh_value(); // 5

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();

    // BuildTuple with 2 elements
    entry.ops.push(make_op(
        OpCode::BuildTuple,
        vec![ValueId(0), ValueId(1)],
        vec![tuple_val],
    ));

    // Unpack expecting 3 elements (mismatch!)
    entry.ops.push(make_unpack_sequence(
        tuple_val,
        vec![out_a, out_b, out_c],
        3,
    ));

    entry.terminator = Terminator::Return {
        values: vec![out_a],
    };

    let stats = run_tuple_scalarize(&mut func);

    // Should NOT scalarize due to element count mismatch.
    assert_eq!(stats.values_changed, 0);
}

// -----------------------------------------------------------------------
// Test: No BuildTuple in function -> no changes
// -----------------------------------------------------------------------
#[test]
fn tuple_scalarize_no_tuples_no_changes() {
    let mut func = TirFunction::new(
        "noop".into(),
        vec![TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let c = func.fresh_value();
    {
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(TirOp {
            attrs: AttrDict::from_iter([("value".into(), molt_ir::tir::ops::AttrValue::Int(24))]),
            ..make_op(OpCode::ConstInt, vec![], vec![c])
        });
        entry.terminator = Terminator::Return { values: vec![c] };
    }

    let stats = run_tuple_scalarize(&mut func);
    assert_eq!(stats.values_changed, 0);
    assert_eq!(stats.ops_removed, 0);
    assert_eq!(stats.ops_added, 0);
}

// -----------------------------------------------------------------------
// Test: 3-element tuple scalarization
// -----------------------------------------------------------------------
#[test]
fn tuple_scalarize_three_elements() {
    let mut func = TirFunction::new(
        "triple".into(),
        vec![TirType::I64, TirType::I64, TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let tuple_val = func.fresh_value(); // 3
    let out_a = func.fresh_value(); // 4
    let out_b = func.fresh_value(); // 5
    let out_c = func.fresh_value(); // 6

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();

    // BuildTuple(%0, %1, %2) -> %3
    entry.ops.push(make_op(
        OpCode::BuildTuple,
        vec![ValueId(0), ValueId(1), ValueId(2)],
        vec![tuple_val],
    ));

    // (%4, %5, %6) = unpack_sequence(%3, 3)
    entry.ops.push(make_unpack_sequence(
        tuple_val,
        vec![out_a, out_b, out_c],
        3,
    ));

    entry.terminator = Terminator::Return {
        values: vec![out_a, out_b, out_c],
    };

    let stats = run_tuple_scalarize(&mut func);

    assert_eq!(stats.values_changed, 1);
    assert_eq!(stats.ops_removed, 2);
    assert_eq!(stats.ops_added, 3, "should add 3 Copy ops for 3 elements");

    let entry = &func.blocks[&func.entry_block];
    assert_eq!(entry.ops.len(), 3);

    // Verify each Copy connects the right element to the right target.
    for i in 0..3 {
        assert_eq!(entry.ops[i].opcode, OpCode::Copy);
        assert_eq!(entry.ops[i].operands, vec![ValueId(i as u32)]);
        assert_eq!(entry.ops[i].results, vec![ValueId(4 + i as u32)]);
    }
}

// -----------------------------------------------------------------------
// Test: Multiple scalarizations in the same block
// -----------------------------------------------------------------------
#[test]
fn tuple_scalarize_multiple_in_same_block() {
    let mut func = TirFunction::new(
        "multi".into(),
        vec![TirType::I64, TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    // First tuple: swap a,b
    let tuple1 = func.fresh_value(); // 2
    let out1_a = func.fresh_value(); // 3
    let out1_b = func.fresh_value(); // 4

    // Second tuple: swap again
    let tuple2 = func.fresh_value(); // 5
    let out2_a = func.fresh_value(); // 6
    let out2_b = func.fresh_value(); // 7

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();

    // First swap
    entry.ops.push(make_op(
        OpCode::BuildTuple,
        vec![ValueId(0), ValueId(1)],
        vec![tuple1],
    ));
    entry
        .ops
        .push(make_unpack_sequence(tuple1, vec![out1_a, out1_b], 2));

    // Second swap (using outputs of first)
    entry.ops.push(make_op(
        OpCode::BuildTuple,
        vec![out1_a, out1_b],
        vec![tuple2],
    ));
    entry
        .ops
        .push(make_unpack_sequence(tuple2, vec![out2_a, out2_b], 2));

    entry.terminator = Terminator::Return {
        values: vec![out2_a, out2_b],
    };

    let stats = run_tuple_scalarize(&mut func);

    assert_eq!(stats.values_changed, 2, "should scalarize 2 tuples");
    assert_eq!(
        stats.ops_removed, 4,
        "should remove 2 BuildTuple + 2 unpack"
    );
    assert_eq!(stats.ops_added, 4, "should add 4 Copy ops total");

    let entry = &func.blocks[&func.entry_block];
    assert_eq!(entry.ops.len(), 4);
    assert!(entry.ops.iter().all(|op| op.opcode == OpCode::Copy));
}

#[test]
fn tuple_scalarize_interleaved_pairs_are_reconstructed_from_original_indices() {
    let mut func = TirFunction::new(
        "interleaved".into(),
        vec![TirType::I64, TirType::I64, TirType::I64, TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let tuple1 = func.fresh_value();
    let tuple2 = func.fresh_value();
    let out1_a = func.fresh_value();
    let out1_b = func.fresh_value();
    let out2_a = func.fresh_value();
    let out2_b = func.fresh_value();

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    // The pairs cross: Build A, Build B, Unpack A, Unpack B. Applying either
    // candidate by stale absolute indices corrupts the other candidate.
    entry.ops.push(make_op(
        OpCode::BuildTuple,
        vec![ValueId(0), ValueId(1)],
        vec![tuple1],
    ));
    entry.ops.push(make_op(
        OpCode::BuildTuple,
        vec![ValueId(2), ValueId(3)],
        vec![tuple2],
    ));
    entry
        .ops
        .push(make_unpack_sequence(tuple1, vec![out1_a, out1_b], 2));
    entry
        .ops
        .push(make_unpack_sequence(tuple2, vec![out2_a, out2_b], 2));
    entry.terminator = Terminator::Return {
        values: vec![out1_a, out1_b, out2_a, out2_b],
    };

    let stats = run_tuple_scalarize(&mut func);

    assert_eq!(stats.values_changed, 2);
    assert_eq!(stats.ops_removed, 4);
    assert_eq!(stats.ops_added, 4);
    let entry = &func.blocks[&func.entry_block];
    let edges: Vec<(ValueId, ValueId)> = entry
        .ops
        .iter()
        .map(|op| {
            assert_eq!(op.opcode, OpCode::Copy);
            (op.operands[0], op.results[0])
        })
        .collect();
    assert_eq!(
        edges,
        vec![
            (ValueId(0), out1_a),
            (ValueId(1), out1_b),
            (ValueId(2), out2_a),
            (ValueId(3), out2_b),
        ]
    );
}

#[test]
fn tuple_scalarize_empty_pair_reconstructs_without_capacity_underflow() {
    let mut func = TirFunction::new(
        "empty_unpack".into(),
        vec![],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let tuple = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry
        .ops
        .push(make_op(OpCode::BuildTuple, vec![], vec![tuple]));
    entry.ops.push(make_unpack_sequence(tuple, vec![], 0));
    entry.terminator = Terminator::Return { values: vec![] };

    let stats = run_tuple_scalarize(&mut func);

    assert_eq!(stats.values_changed, 1);
    assert_eq!(stats.ops_removed, 2);
    assert_eq!(stats.ops_added, 0);
    assert!(func.blocks[&func.entry_block].ops.is_empty());
}

// -----------------------------------------------------------------------
// Test: Tuple used in terminator -> NOT scalarized
// -----------------------------------------------------------------------
#[test]
fn tuple_scalarize_tuple_in_terminator_not_eliminated() {
    let mut func = TirFunction::new(
        "term_use".into(),
        vec![TirType::I64, TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let tuple_val = func.fresh_value(); // 2

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();

    // BuildTuple
    entry.ops.push(make_op(
        OpCode::BuildTuple,
        vec![ValueId(0), ValueId(1)],
        vec![tuple_val],
    ));

    // Return the tuple directly (use in terminator = use count > 0)
    // No unpack_sequence at all.
    entry.terminator = Terminator::Return {
        values: vec![tuple_val],
    };

    let stats = run_tuple_scalarize(&mut func);

    // No unpack_sequence found, so nothing to scalarize.
    assert_eq!(stats.values_changed, 0);
}

// -----------------------------------------------------------------------
// Test: Single-element tuple scalarization
// -----------------------------------------------------------------------
#[test]
fn tuple_scalarize_single_element() {
    let mut func = TirFunction::new(
        "single".into(),
        vec![TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );

    let tuple_val = func.fresh_value(); // 1
    let out_a = func.fresh_value(); // 2

    let entry = func.blocks.get_mut(&func.entry_block).unwrap();

    entry.ops.push(make_op(
        OpCode::BuildTuple,
        vec![ValueId(0)],
        vec![tuple_val],
    ));

    entry
        .ops
        .push(make_unpack_sequence(tuple_val, vec![out_a], 1));

    entry.terminator = Terminator::Return {
        values: vec![out_a],
    };

    let stats = run_tuple_scalarize(&mut func);

    assert_eq!(stats.values_changed, 1);
    assert_eq!(stats.ops_removed, 2);
    assert_eq!(stats.ops_added, 1);

    let entry = &func.blocks[&func.entry_block];
    assert_eq!(entry.ops.len(), 1);
    assert_eq!(entry.ops[0].opcode, OpCode::Copy);
    assert_eq!(entry.ops[0].operands, vec![ValueId(0)]);
    assert_eq!(entry.ops[0].results, vec![ValueId(2)]);
}

fn split_property_fixture() -> (TirFunction, ValueId) {
    let mut function = TirFunction::new(
        "split_properties".into(),
        vec![TirType::DynBox; 4],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let constant = function.fresh_value();
    let field = function.fresh_value();
    let length = function.fresh_value();
    let ordinal = function.fresh_value();
    let equal = function.fresh_value();
    let handler = function.fresh_block();
    function.label_id_map.insert(handler.0, 9);
    let preserved = |name: molt_ir::OpKind, operands: Vec<ValueId>, results: Vec<ValueId>| {
        let mut operation = make_op(
            crate::tir::op_kinds_generated::kind_to_opcode_table(name).unwrap_or(OpCode::Copy),
            operands,
            results,
        );
        operation.origin = Some(name);
        operation
    };
    let mut split = preserved(
        molt_ir::OpKind::StringSplitField,
        vec![ValueId(0), ValueId(1), ValueId(2)],
        vec![field],
    );
    split.source_span = Some((31, 44));
    split.set_source_op_index(71);
    split
        .attrs
        .insert("_simple_out".into(), AttrValue::Str("field".into()));
    split
        .attrs
        .insert("_source_file".into(), AttrValue::Str("parser.py".into()));
    split
        .attrs
        .insert("passes_execution_context".into(), AttrValue::Bool(true));
    split
        .attrs
        .insert("runtime_requirement_bits".into(), AttrValue::Int(3));
    let mut literal = make_op(OpCode::ConstStr, vec![], vec![constant]);
    literal
        .attrs
        .insert("s_value".into(), AttrValue::Str("needle".into()));
    let mut check = make_op(OpCode::CheckException, vec![], vec![]);
    check.attrs.insert("value".into(), AttrValue::Int(9));
    let mut len = preserved(molt_ir::OpKind::Len, vec![field], vec![length]);
    len.set_source_op_index(72);
    let entry = function.blocks.get_mut(&function.entry_block).unwrap();
    entry.ops = vec![
        literal,
        split,
        check,
        len,
        preserved(
            molt_ir::OpKind::OrdAt,
            vec![field, ValueId(3)],
            vec![ordinal],
        ),
        preserved(molt_ir::OpKind::Eq, vec![constant, field], vec![equal]),
    ];
    entry.terminator = Terminator::Return {
        values: vec![length],
    };
    function.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Return {
                values: vec![ValueId(3)],
            },
        },
    );
    (function, field)
}

#[test]
fn split_properties_rewrite_exact_ssa_uses_and_keep_observation_and_metadata() {
    let (mut function, field) = split_property_fixture();
    for opcode in [OpCode::ScfFor, OpCode::ScfWhile] {
        let mut marker = make_op(opcode, vec![], vec![]);
        marker.dialect = Dialect::Scf;
        function
            .blocks
            .get_mut(&function.entry_block)
            .unwrap()
            .ops
            .push(marker);
    }
    let old_next = function.fresh_value();
    let stats = super::run_split_field_reads(&mut function);
    assert_eq!(stats.values_changed, 1);
    let entry = &function.blocks[&function.entry_block];
    let kinds: Vec<_> = entry.ops.iter().filter_map(|op| op.origin).collect();
    assert_eq!(
        kinds,
        [
            molt_ir::OpKind::StringSplitFieldStart,
            molt_ir::OpKind::StringSplitFieldEnd,
            molt_ir::OpKind::StringSplitFieldIsAscii,
            molt_ir::OpKind::StringSplitFieldLenFromBounds,
            molt_ir::OpKind::StringSplitFieldOrdAtBounds,
            molt_ir::OpKind::StringSplitFieldEq
        ]
    );
    let properties = &entry.ops[1..4];
    for property in properties {
        assert_eq!(property.source_span, Some((31, 44)));
        assert_eq!(property.source_op_index(), Some(71));
        assert_eq!(
            property.attrs.get("_source_file"),
            Some(&AttrValue::Str("parser.py".into()))
        );
        assert_eq!(
            property.attrs.get("passes_execution_context"),
            Some(&AttrValue::Bool(true))
        );
        assert_eq!(
            property.attrs.get("runtime_requirement_bits"),
            Some(&AttrValue::Int(3))
        );
        assert!(!property.attrs.contains_key("_simple_out"));
        assert!(
            property.results[0].0 > old_next.0,
            "fresh identities must not reuse eliminated SSA results"
        );
    }
    assert_eq!(entry.ops[4].opcode, OpCode::CheckException);
    assert_eq!(entry.ops[4].attrs.get("value"), Some(&AttrValue::Int(9)));
    assert_eq!(entry.ops[5].source_op_index(), Some(72));
    assert_eq!(
        entry.ops[5].operands,
        vec![
            ValueId(0),
            properties[0].results[0],
            properties[1].results[0],
            properties[2].results[0]
        ]
    );
    for block in function.blocks.values() {
        assert!(
            block
                .ops
                .iter()
                .all(|op| !op.operands.contains(&field) && !op.results.contains(&field))
        );
        block
            .terminator
            .for_each_value(|value| assert_ne!(value, field));
    }
}

#[test]
fn split_properties_refuse_escape_payload_release_and_custody_changes() {
    for case in [
        "return",
        "payload",
        "release",
        "poll",
        "producer_custody",
        "consumer_custody",
        "unknown_eq",
        "structured_use",
        "runtime_override",
    ] {
        let (mut function, field) = split_property_fixture();
        let observed = function.fresh_value();
        let entry = function.blocks.get_mut(&function.entry_block).unwrap();
        match case {
            "return" => {
                entry.terminator = Terminator::Return {
                    values: vec![field],
                }
            }
            "payload" => entry.ops[2].operands.push(field),
            "release" => entry.ops.push(make_op(OpCode::DecRef, vec![field], vec![])),
            "poll" => {
                entry.ops[2].mark_async_work_poll();
            }
            "producer_custody" => entry.ops[1].set_argument_custody(&[
                crate::ir::ParameterCustody::Transferred,
                crate::ir::ParameterCustody::Borrowed,
                crate::ir::ParameterCustody::Borrowed,
            ]),
            "consumer_custody" => {
                entry.ops[3].set_argument_custody(&[crate::ir::ParameterCustody::Transferred])
            }
            "unknown_eq" => entry.ops[5].operands[0] = ValueId(1),
            "structured_use" => {
                let mut user = make_op(OpCode::ScfWhile, vec![field], vec![]);
                user.dialect = Dialect::Scf;
                entry.ops.push(user);
            }
            "runtime_override" => {
                entry.ops[3]
                    .attrs
                    .insert("runtime_symbol".into(), AttrValue::Str("custom_len".into()));
            }
            _ => unreachable!(),
        }
        if case == "payload" {
            let handler = function
                .blocks
                .values_mut()
                .find(|block| block.id != function.entry_block)
                .unwrap();
            handler.args.push(crate::tir::values::TirValue {
                id: observed,
                ty: TirType::DynBox,
            });
            handler.terminator = Terminator::Return {
                values: vec![observed],
            };
        }
        let before = serde_json::to_vec(&function).unwrap();
        assert_eq!(
            super::run_split_field_reads(&mut function).total_changes(),
            0,
            "{case}"
        );
        assert_eq!(serde_json::to_vec(&function).unwrap(), before, "{case}");
    }
}

#[test]
fn terminal_split_policy_is_shared_only_by_its_actual_native_and_llvm_consumers() {
    let (function, _) = split_property_fixture();
    for (target, changes) in [
        (crate::tir::TargetInfo::native_release_fast(), true),
        (crate::tir::TargetInfo::llvm_release_fast(), true),
    ] {
        let mut candidate = function.clone();
        let before = serde_json::to_vec(&candidate).unwrap();
        assert_eq!(
            crate::tir::drop_phase::prepare_final_backend_lowering(&mut candidate, &target),
            changes
        );
        if !changes {
            assert_eq!(serde_json::to_vec(&candidate).unwrap(), before);
        }
    }
}

#[test]
fn direct_raise_projection_requires_identical_edge_payload_and_keeps_observers() {
    for case in [
        "equivalent",
        "different_payload",
        "different_target",
        "poll",
        "release",
    ] {
        let mut function = TirFunction::new(
            "raise_edge".into(),
            vec![TirType::DynBox; 2],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let handler = function.fresh_block();
        let other = function.fresh_block();
        function.label_id_map.insert(handler.0, 9);
        function.label_id_map.insert(other.0, 10);
        for id in [handler, other] {
            let argument = function.fresh_value();
            function.blocks.insert(
                id,
                TirBlock {
                    id,
                    args: vec![crate::tir::values::TirValue {
                        id: argument,
                        ty: TirType::DynBox,
                    }],
                    ops: vec![],
                    terminator: Terminator::Return { values: vec![] },
                },
            );
        }
        let mut check = make_op(OpCode::CheckException, vec![ValueId(1)], vec![]);
        check.attrs.insert(
            "value".into(),
            AttrValue::Int(if case == "different_target" { 10 } else { 9 }),
        );
        if case == "poll" {
            check.mark_async_work_poll();
        }
        if case == "different_payload" {
            check.operands[0] = ValueId(0);
        }
        let entry = function.blocks.get_mut(&function.entry_block).unwrap();
        entry.ops = vec![make_op(OpCode::Raise, vec![ValueId(0)], vec![])];
        if case == "release" {
            entry
                .ops
                .push(make_op(OpCode::DecRef, vec![ValueId(1)], vec![]));
        }
        entry.ops.push(check);
        entry.terminator = Terminator::Branch {
            target: handler,
            args: vec![ValueId(1)],
        };
        crate::tir::drop_phase::prepare_final_backend_lowering(
            &mut function,
            &crate::tir::TargetInfo::native_release_fast(),
        );
        let operations = &function.blocks[&function.entry_block].ops;
        assert_eq!(
            operations
                .iter()
                .any(|op| op.opcode == OpCode::CheckException),
            case != "equivalent",
            "{case}"
        );
        assert_eq!(
            operations.iter().any(|op| op.opcode == OpCode::DecRef),
            case == "release"
        );
    }
}
