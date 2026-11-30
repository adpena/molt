use super::*;

#[test]
fn text_protocol_results_do_not_mint_exact_string_or_alias_operand_facts() {
    // CPython accepts overriding str subclasses from __str__, __repr__, and
    // __format__. A generic conversion cannot prove an exact result or alias.
    for (kind, arity) in [
        (molt_ir::OpKind::StrFromObj, 1),
        (molt_ir::OpKind::ReprFromObj, 1),
        (molt_ir::OpKind::AsciiFromObj, 1),
        (molt_ir::OpKind::StringFormat, 2),
    ] {
        let mut func = single_block_func(
            vec![
                make_op(OpCode::ConstStr, vec![], vec![ValueId(0)], {
                    let mut attrs = AttrDict::default();
                    attrs.insert("s_value".into(), AttrValue::Str(String::new()));
                    attrs
                }),
                make_op(OpCode::Copy, vec![], vec![ValueId(1)], int_attr(0))
                    .with_origin(molt_ir::OpKind::FrameHomeLoad),
                make_op(
                    OpCode::Copy,
                    if arity == 2 {
                        vec![ValueId(1), ValueId(0)]
                    } else {
                        vec![ValueId(1)]
                    },
                    vec![ValueId(2)],
                    AttrDict::default(),
                )
                .with_origin(kind),
                make_op(
                    OpCode::Copy,
                    vec![ValueId(2)],
                    vec![ValueId(3)],
                    AttrDict::default(),
                )
                .with_origin(molt_ir::OpKind::CopyVar),
            ],
            4,
        );
        refine_types(&mut func);
        let types = extract_type_map(&func);
        let exact = extract_exact_scalar_map(&func);
        assert_eq!(types[&ValueId(0)], TirType::Str);
        for value in [ValueId(1), ValueId(2), ValueId(3)] {
            assert_eq!(types[&value], TirType::DynBox, "{kind:?}: {value:?}");
            assert!(!exact.contains_key(&value), "{kind:?}: {value:?}");
        }
    }
}

fn scalar_home_store(operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    let attrs = int_attr(0);

    make_op(OpCode::Copy, operands, results, attrs).with_origin(molt_ir::OpKind::FrameHomeStore)
}

#[test]
fn home_publication_preserves_exact_scalars_without_alias_or_effect_permission() {
    use crate::tir::op_kinds_generated::{
        copy_kind_is_binding_view_table, copy_kind_mints_owned_alias_ref_table,
        kind_consumed_operand_table, opcode_effects_table,
    };
    use crate::tir::passes::value_identity::{
        ScalarFacts, copy_value_source, forwarded_python_value_source, no_heap_alias_source,
    };

    for publication in [
        molt_ir::OpKind::FrameHomeStore,
        molt_ir::OpKind::BindingAlias,
    ] {
        let publish = |operands, results| {
            make_op(OpCode::Copy, operands, results, int_attr(0)).with_origin(publication)
        };
        for (opcode, attrs, expected) in [
            (OpCode::ConstInt, int_attr(17), TirType::I64),
            (OpCode::ConstFloat, float_attr(1.25), TirType::F64),
            (
                OpCode::ConstBool,
                {
                    let mut attrs = AttrDict::default();
                    attrs.insert("value".into(), AttrValue::Bool(true));
                    attrs
                },
                TirType::Bool,
            ),
        ] {
            let store = publish(vec![ValueId(0)], vec![ValueId(1)]);
            assert_eq!(forwarded_python_value_source(&store), Some(ValueId(0)));
            for (operands, results) in [(0, 1), (2, 1), (1, 0), (1, 2)] {
                let malformed = publish(vec![ValueId(0); operands], vec![ValueId(1); results]);
                assert_eq!(forwarded_python_value_source(&malformed), None);
            }
            assert_eq!(copy_value_source(&store), None);
            assert_eq!(no_heap_alias_source(&store), None);
            assert!(!opcode_effects_table(store.opcode).effect_free);
            assert_eq!(
                copy_kind_is_binding_view_table(publication),
                publication == molt_ir::OpKind::FrameHomeStore
            );
            assert_eq!(
                copy_kind_mints_owned_alias_ref_table(publication),
                publication == molt_ir::OpKind::BindingAlias
            );
            assert_eq!(
                kind_consumed_operand_table(publication, 1),
                (publication == molt_ir::OpKind::FrameHomeStore).then_some(0)
            );
            let mut func = single_block_func(
                vec![
                    make_op(opcode, vec![], vec![ValueId(0)], attrs),
                    store,
                    make_op(
                        OpCode::Copy,
                        vec![ValueId(1)],
                        vec![ValueId(2)],
                        AttrDict::default(),
                    ),
                    publish(vec![ValueId(2)], vec![ValueId(3)]),
                ],
                4,
            );
            let original_ops = func.blocks[&func.entry_block].ops.clone();
            for refined in [false, true] {
                if refined {
                    refine_types(&mut func);
                }
                let exact = extract_exact_scalar_map(&func);
                for value in [ValueId(1), ValueId(2), ValueId(3)] {
                    assert_eq!(exact.get(&value), Some(&expected));
                    assert_eq!(
                        ScalarFacts::new(&func).forwarding().get(&value),
                        Some(&ValueId(0))
                    );
                }
                // Fact extraction/refinement must retain both effectful publications.
                let current_ops = &func.blocks[&func.entry_block].ops;
                assert_eq!(current_ops.len(), original_ops.len());
                for (current, original) in current_ops.iter().zip(&original_ops) {
                    assert_eq!(current.opcode, original.opcode);
                    assert_eq!(current.operands, original.operands);
                    assert_eq!(current.results, original.results);
                    assert_eq!(current.attrs, original.attrs);
                }
            }
        }
    }
}

#[test]
fn home_scalar_forwarding_does_not_mint_facts_from_hints_containers_or_loads() {
    use crate::tir::passes::value_identity::{ScalarFacts, forwarded_python_value_source};
    let load_attrs = int_attr(0);

    let load = make_op(OpCode::Copy, vec![], vec![ValueId(4)], load_attrs)
        .with_origin(molt_ir::OpKind::FrameHomeLoad);
    assert_eq!(forwarded_python_value_source(&load), None);
    let mut func = single_block_func(
        vec![
            scalar_home_store(vec![ValueId(0)], vec![ValueId(1)]),
            make_op(
                OpCode::BuildList,
                vec![],
                vec![ValueId(2)],
                AttrDict::default(),
            ),
            scalar_home_store(vec![ValueId(2)], vec![ValueId(3)]),
            load,
            // Pure copies keep their existing container identity contract.
            make_op(
                OpCode::Copy,
                vec![ValueId(2)],
                vec![ValueId(5)],
                AttrDict::default(),
            ),
        ],
        6,
    );
    func.param_types = vec![TirType::I64];
    func.value_types.insert(ValueId(0), TirType::I64);
    for refined in [false, true] {
        if refined {
            refine_types(&mut func);
        }
        let exact = extract_exact_scalar_map(&func);
        let facts = ScalarFacts::new(&func);
        let forwarded = facts.forwarding();
        for value in [ValueId(0), ValueId(1), ValueId(2), ValueId(3), ValueId(4)] {
            assert!(!exact.contains_key(&value));
            assert!(!forwarded.contains_key(&value));
        }
        assert_eq!(forwarded.get(&ValueId(5)), Some(&ValueId(2)));
    }
}

#[test]
fn home_scalar_forwarding_rejects_malformed_cardinality() {
    use crate::tir::passes::value_identity::forwarded_python_value_source;
    for (operands, results) in [(0, 1), (2, 1), (1, 0), (1, 2)] {
        let result_ids: Vec<_> = (1..=results).map(ValueId).collect();
        let store = scalar_home_store(vec![ValueId(0); operands], result_ids.clone());
        assert_eq!(forwarded_python_value_source(&store), None);
        let func = single_block_func(
            vec![
                make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(7)),
                store,
            ],
            3,
        );
        let exact = extract_exact_scalar_map(&func);
        for result in result_ids {
            assert!(!exact.contains_key(&result));
        }
    }
}

#[test]
fn operator_scalar_facts_reach_comparisons_without_promoting_parameter_hints() {
    for (left, right, opcode, expected) in [
        (
            OpCode::ConstBool,
            OpCode::ConstBool,
            OpCode::Add,
            TirType::I64,
        ),
        (
            OpCode::ConstBigInt,
            OpCode::ConstInt,
            OpCode::InplaceAdd,
            TirType::I64,
        ),
        (
            OpCode::ConstBool,
            OpCode::ConstFloat,
            OpCode::InplaceMul,
            TirType::F64,
        ),
        (
            OpCode::ConstBytes,
            OpCode::ConstBytes,
            OpCode::Add,
            TirType::Bytes,
        ),
        (
            OpCode::ConstBytes,
            OpCode::ConstBool,
            OpCode::Mul,
            TirType::Bytes,
        ),
        (
            OpCode::ConstBigInt,
            OpCode::ConstStr,
            OpCode::InplaceMul,
            TirType::Str,
        ),
    ] {
        let mut func = single_block_func(
            vec![
                make_op(left, vec![], vec![ValueId(1)], AttrDict::default()),
                make_op(right, vec![], vec![ValueId(2)], AttrDict::default()),
                make_op(
                    opcode,
                    vec![ValueId(1), ValueId(2)],
                    vec![ValueId(3)],
                    AttrDict::default(),
                ),
                make_op(
                    OpCode::Eq,
                    vec![ValueId(3), ValueId(3)],
                    vec![ValueId(4)],
                    AttrDict::default(),
                ),
                make_op(
                    OpCode::Add,
                    vec![ValueId(0), ValueId(0)],
                    vec![ValueId(5)],
                    AttrDict::default(),
                ),
                make_op(
                    OpCode::Eq,
                    vec![ValueId(5), ValueId(5)],
                    vec![ValueId(6)],
                    AttrDict::default(),
                ),
            ],
            7,
        );
        func.param_types = vec![TirType::I64];
        func.value_types.insert(ValueId(0), TirType::I64);
        for refined in [false, true] {
            if refined {
                refine_types(&mut func);
            }
            let exact = extract_exact_scalar_map(&func);
            assert_eq!(exact.get(&ValueId(3)), Some(&expected), "{opcode:?}");
            assert_eq!(exact.get(&ValueId(4)), Some(&TirType::Bool));
            assert!(!exact.contains_key(&ValueId(0)));
            assert!(!exact.contains_key(&ValueId(5)));
            assert!(!exact.contains_key(&ValueId(6)));
            let reprs = crate::representation_facts::repr_by_value_for(&func, None);
            assert_eq!(reprs[&ValueId(4)], crate::repr::Repr::Bool);
            assert_eq!(reprs[&ValueId(6)], crate::repr::Repr::DynBox);
        }
    }
}

#[test]
fn intrinsic_result_slots_preserve_exact_status_without_payload_or_purity_inference() {
    for opcode in [
        OpCode::CheckedAdd,
        OpCode::CheckedMul,
        OpCode::IterNextUnboxed,
    ] {
        let operands = if opcode == OpCode::IterNextUnboxed {
            vec![ValueId(0)]
        } else {
            vec![ValueId(0), ValueId(1)]
        };
        let mut func = single_block_func(
            vec![
                make_op(
                    opcode,
                    operands,
                    vec![ValueId(2), ValueId(3)],
                    AttrDict::default(),
                ),
                make_op(
                    OpCode::Copy,
                    vec![ValueId(3)],
                    vec![ValueId(4)],
                    AttrDict::default(),
                ),
                make_op(
                    OpCode::And,
                    vec![ValueId(3), ValueId(4)],
                    vec![ValueId(5)],
                    AttrDict::default(),
                ),
                make_op(
                    OpCode::Or,
                    vec![ValueId(3), ValueId(4)],
                    vec![ValueId(6)],
                    AttrDict::default(),
                ),
                make_op(
                    OpCode::ExceptionPending,
                    vec![],
                    vec![ValueId(7)],
                    AttrDict::default(),
                ),
            ],
            8,
        );
        // Neither an unknown input nor persisting inferred result types changes
        // which result slots are intrinsically exact. Keep the pre/post-refine
        // consumers in this shared family instead of a separate iterator rule.
        func.value_types.insert(ValueId(0), TirType::DynBox);
        for refined in [false, true] {
            if refined {
                refine_types(&mut func);
            }
            let exact = extract_exact_scalar_map(&func);
            let proven = extract_proven_map(&func);
            for id in 3..=7 {
                assert_eq!(
                    exact.get(&ValueId(id)),
                    Some(&TirType::Bool),
                    "{opcode:?}, slot {id}, refined={refined}"
                );
            }
            assert_eq!(proven.get(&ValueId(3)), Some(&TirType::Bool));
            assert_eq!(proven.get(&ValueId(7)), Some(&TirType::Bool));
            assert!(!exact.contains_key(&ValueId(2)));
            assert!(!proven.contains_key(&ValueId(2)));
            if opcode == OpCode::IterNextUnboxed {
                let effects = crate::tir::op_kinds_generated::opcode_effects_table(opcode);
                assert!(!effects.nothrow && !effects.consistent && !effects.effect_free);
            } else {
                for (operand, expected) in
                    [(TirType::I64, TirType::I64), (TirType::F64, TirType::F64)]
                {
                    assert_eq!(
                        infer_result_types_with_attrs(
                            opcode,
                            None,
                            &[operand.clone(), operand],
                            None,
                            2
                        ),
                        vec![Some(expected), Some(TirType::Bool)]
                    );
                }
            }
        }
        let effects =
            crate::tir::op_kinds_generated::opcode_effects_table(OpCode::ExceptionPending);
        assert!(!effects.consistent && !effects.effect_free);
    }
}

#[test]
fn intrinsic_result_slots_reject_malformed_result_shapes_and_unknown_indices() {
    use crate::tir::op_kinds_generated::opcode_operand_independent_result_tir_type;
    for opcode in [
        OpCode::CheckedAdd,
        OpCode::CheckedMul,
        OpCode::IterNextUnboxed,
    ] {
        assert_eq!(opcode_operand_independent_result_tir_type(opcode, 2), None);
        for count in [1, 3] {
            let results: Vec<_> = (0..count).map(|index| ValueId(index as u32 + 2)).collect();
            let func = single_block_func(
                vec![make_op(
                    opcode,
                    vec![ValueId(0), ValueId(1)],
                    results.clone(),
                    AttrDict::default(),
                )],
                6,
            );
            let exact = extract_exact_scalar_map(&func);
            let proven = extract_proven_map(&func);
            for result in results {
                assert!(!exact.contains_key(&result));
                assert!(!proven.contains_key(&result));
            }
            assert_eq!(
                infer_result_types_with_attrs(opcode, None, &[], None, count),
                vec![None; count]
            );
        }
    }
    assert_eq!(
        infer_result_types_with_attrs(
            OpCode::IterNextUnboxed,
            None,
            &[TirType::Iterator(Box::new(TirType::Str))],
            None,
            2
        ),
        vec![Some(TirType::Str), Some(TirType::Bool)],
    );
}

#[test]
fn intrinsic_overflow_status_survives_loop_fanin_but_dynamic_edges_poison_exactness() {
    for dynamic_backedge in [false, true] {
        let mut func = single_block_func(
            vec![make_op(
                OpCode::CheckedAdd,
                vec![ValueId(0), ValueId(1)],
                vec![ValueId(2), ValueId(3)],
                AttrDict::default(),
            )],
            7,
        );
        let header = BlockId(1);
        let exit = BlockId(2);
        func.next_block = 3;
        func.blocks.get_mut(&BlockId(0)).unwrap().terminator = Terminator::Branch {
            target: header,
            args: vec![ValueId(3)],
        };
        func.blocks.insert(
            header,
            TirBlock {
                id: header,
                args: vec![TirValue {
                    id: ValueId(4),
                    ty: TirType::Bool,
                }],
                ops: vec![make_op(
                    OpCode::Or,
                    vec![ValueId(4), ValueId(3)],
                    vec![ValueId(5)],
                    AttrDict::default(),
                )],
                terminator: Terminator::CondBranch {
                    cond: ValueId(3),
                    then_block: header,
                    then_args: vec![if dynamic_backedge {
                        ValueId(0)
                    } else {
                        ValueId(5)
                    }],
                    else_block: exit,
                    else_args: vec![ValueId(5)],
                },
            },
        );
        func.blocks.insert(
            exit,
            TirBlock {
                id: exit,
                args: vec![TirValue {
                    id: ValueId(6),
                    ty: TirType::Bool,
                }],
                ops: vec![],
                terminator: Terminator::Return {
                    values: vec![ValueId(6)],
                },
            },
        );
        let exact = extract_exact_scalar_map(&func);
        assert_eq!(exact.get(&ValueId(3)), Some(&TirType::Bool));
        for id in 4..=6 {
            assert_eq!(
                exact.get(&ValueId(id)),
                (!dynamic_backedge).then_some(&TirType::Bool)
            );
        }
    }
}

/// How the loop header of `exact_labelled_loop_facts_only_widen_for_admitted_exception_edges`
/// is reached besides its ordinary edges.
#[derive(Clone, Copy, PartialEq)]
enum HeaderEntry {
    /// An ordinary label: a check elsewhere targets the exit.
    Label,
    /// A `try` region registers the header as its handler. Control never
    /// leaves through a registration, so it binds nothing.
    Registration,
    /// A check transfers to the header with an opaque payload.
    Binding,
}

#[test]
fn exact_labelled_loop_facts_only_widen_for_admitted_exception_edges() {
    // Block IDs are storage identities, never a topological execution order.
    for (entry_id, header, exit) in [
        (BlockId(0), BlockId(1), BlockId(2)),
        (BlockId(0), BlockId(2), BlockId(1)),
        (BlockId(1), BlockId(0), BlockId(2)),
        (BlockId(1), BlockId(2), BlockId(0)),
        (BlockId(2), BlockId(0), BlockId(1)),
        (BlockId(2), BlockId(1), BlockId(0)),
    ] {
        for scalar in [TirType::I64, TirType::F64] {
            let constant = if scalar == TirType::F64 {
                OpCode::ConstFloat
            } else {
                OpCode::ConstInt
            };
            let attr = |value| {
                if scalar == TirType::F64 {
                    float_attr(f64::from(value))
                } else {
                    int_attr(i64::from(value))
                }
            };
            for header_entry in [
                HeaderEntry::Label,
                HeaderEntry::Registration,
                HeaderEntry::Binding,
            ] {
                let has_exception_edge = header_entry != HeaderEntry::Label;
                let mut func = single_block_func(
                    vec![
                        make_op(constant, vec![], vec![ValueId(0)], attr(0)),
                        make_op(constant, vec![], vec![ValueId(1)], attr(10)),
                    ],
                    9,
                );
                let mut entry = func.blocks.remove(&func.entry_block).unwrap();
                entry.id = entry_id;
                func.entry_block = entry_id;
                func.blocks.insert(entry_id, entry);
                func.next_block = 3;
                func.label_id_map.insert(header.0, 20);
                func.label_id_map.insert(exit.0, 21);
                // Every production loop may have exception polls elsewhere. An
                // ordinary label is not itself evidence of exceptional entry.
                func.has_exception_handling = true;
                let entry = func.blocks.get_mut(&func.entry_block).unwrap();
                entry.terminator = Terminator::Branch {
                    target: header,
                    args: vec![ValueId(0)],
                };
                if header_entry == HeaderEntry::Registration {
                    entry
                        .ops
                        .push(make_op(OpCode::TryStart, vec![], vec![], int_attr(20)));
                } else if header_entry == HeaderEntry::Binding {
                    entry.ops.push(make_op(
                        OpCode::Call,
                        vec![],
                        vec![ValueId(8)],
                        str_attr("opaque"),
                    ));
                    let mut check = make_op(
                        OpCode::CheckException,
                        vec![ValueId(8)],
                        vec![],
                        int_attr(20),
                    );
                    check.set_exception_edge_kind(
                        crate::tir::op_kinds_generated::ExceptionEdgeKind::Origin,
                    );
                    entry.ops.push(check);
                } else {
                    entry.ops.push(make_op(
                        OpCode::CheckException,
                        vec![],
                        vec![],
                        int_attr(21),
                    ));
                }
                func.blocks.insert(
                    header,
                    TirBlock {
                        id: header,
                        args: vec![TirValue {
                            id: ValueId(2),
                            ty: scalar.clone(),
                        }],
                        ops: vec![
                            make_op(OpCode::CheckException, vec![], vec![], int_attr(21)),
                            make_op(
                                OpCode::Copy,
                                vec![ValueId(2)],
                                vec![ValueId(6)],
                                AttrDict::default(),
                            )
                            .with_origin(molt_ir::OpKind::BindingAlias),
                            make_op(constant, vec![], vec![ValueId(3)], attr(1)),
                            make_op(
                                OpCode::InplaceAdd,
                                vec![ValueId(6), ValueId(3)],
                                vec![ValueId(4)],
                                AttrDict::default(),
                            ),
                            scalar_home_store(vec![ValueId(4)], vec![ValueId(7)]),
                            make_op(
                                OpCode::Lt,
                                vec![ValueId(4), ValueId(1)],
                                vec![ValueId(5)],
                                AttrDict::default(),
                            ),
                        ],
                        terminator: Terminator::CondBranch {
                            cond: ValueId(5),
                            then_block: header,
                            then_args: vec![ValueId(7)],
                            else_block: exit,
                            else_args: vec![],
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
                let exact = extract_exact_scalar_map(&func);
                refine_types(&mut func);
                assert_eq!(
                    func.blocks[&header].args[0].ty,
                    if has_exception_edge {
                        TirType::DynBox
                    } else {
                        scalar.clone()
                    }
                );
                let representations = crate::representation_facts::repr_by_value_for(&func, None);
                if header_entry == HeaderEntry::Registration {
                    // Only the ordinary edges enter: the exact facts hold.
                    assert_eq!(exact.get(&ValueId(2)), Some(&scalar));
                    assert_eq!(exact.get(&ValueId(4)), Some(&scalar));
                    assert_eq!(exact.get(&ValueId(5)), Some(&TirType::Bool));
                } else if has_exception_edge {
                    assert!(!exact.contains_key(&ValueId(2)));
                    assert!(!exact.contains_key(&ValueId(4)));
                    assert!(!exact.contains_key(&ValueId(5)));
                    assert!(!exact.contains_key(&ValueId(6)));
                    assert!(!exact.contains_key(&ValueId(7)));
                    assert_eq!(representations[&ValueId(5)], crate::repr::Repr::DynBox);
                } else {
                    assert_eq!(exact.get(&ValueId(2)), Some(&scalar));
                    assert_eq!(exact.get(&ValueId(4)), Some(&scalar));
                    assert_eq!(exact.get(&ValueId(6)), Some(&scalar));
                    assert_eq!(exact.get(&ValueId(7)), Some(&scalar));
                    assert_eq!(exact.get(&ValueId(5)), Some(&TirType::Bool));
                    assert_eq!(representations[&ValueId(5)], crate::repr::Repr::Bool);
                    if scalar == TirType::F64 {
                        assert_eq!(
                            representations[&ValueId(2)],
                            crate::repr::Repr::FloatUnboxed
                        );
                        assert_eq!(
                            representations[&ValueId(4)],
                            crate::repr::Repr::FloatUnboxed
                        );
                    }
                }
            }
        }
    }
}

// ---- Test 1: Constants resolve to concrete types ----
#[test]
fn constants_resolve_to_concrete_types() {
    let ops = vec![
        make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(42)),
        make_op(OpCode::ConstFloat, vec![], vec![ValueId(1)], float_attr(PI)),
        make_op(
            OpCode::ConstStr,
            vec![],
            vec![ValueId(2)],
            str_attr("hello"),
        ),
        make_op(
            OpCode::ConstBool,
            vec![],
            vec![ValueId(3)],
            AttrDict::from_iter([("value".into(), molt_ir::tir::ops::AttrValue::Bool(true))]),
        ),
        make_op(
            OpCode::ConstNone,
            vec![],
            vec![ValueId(4)],
            AttrDict::default(),
        ),
        make_op(
            OpCode::ConstBytes,
            vec![],
            vec![ValueId(5)],
            AttrDict::from_iter([(
                "bytes".into(),
                molt_ir::tir::ops::AttrValue::Bytes(vec![0, 0xff]),
            )]),
        ),
    ];
    let mut func = single_block_func(ops, 6);
    let refined = refine_types(&mut func);
    // All 6 values should be refined from DynBox to concrete types.
    assert_eq!(refined, 6);
}

// ---- Test 2: Arithmetic propagates types ----
#[test]
fn arithmetic_propagates_i64() {
    let ops = vec![
        make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(1)),
        make_op(OpCode::ConstInt, vec![], vec![ValueId(1)], int_attr(2)),
        make_op(
            OpCode::Add,
            vec![ValueId(0), ValueId(1)],
            vec![ValueId(2)],
            AttrDict::default(),
        ),
    ];
    let mut func = single_block_func(ops, 3);
    let refined = refine_types(&mut func);
    assert_eq!(refined, 3); // two consts + one add result
}

#[test]
fn module_get_attr_result_stays_dynbox() {
    let ops = vec![
        make_op(
            OpCode::ConstStr,
            vec![],
            vec![ValueId(0)],
            str_attr("module_name"),
        ),
        make_op(
            OpCode::ConstStr,
            vec![],
            vec![ValueId(1)],
            str_attr("Point"),
        ),
        make_op(
            OpCode::ModuleGetAttr,
            vec![ValueId(0), ValueId(1)],
            vec![ValueId(2)],
            AttrDict::default(),
        ),
    ];
    let mut func = single_block_func(ops, 3);
    let refined = refine_types(&mut func);
    let type_map = extract_type_map(&func);

    assert_eq!(refined, 2, "only the const_str operands refine to Str");
    assert_eq!(
        type_map.get(&ValueId(2)),
        Some(&TirType::DynBox),
        "module_get_attr result must not inherit the module operand type"
    );
}

#[test]
fn module_lookup_results_stay_dynbox() {
    for opcode in [
        OpCode::ModuleCacheGet,
        OpCode::ModuleGetGlobal,
        OpCode::ModuleGetName,
    ] {
        let operands = if opcode == OpCode::ModuleCacheGet {
            vec![ValueId(0)]
        } else {
            vec![ValueId(0), ValueId(1)]
        };
        let ops = vec![
            make_op(
                OpCode::ConstStr,
                vec![],
                vec![ValueId(0)],
                str_attr("module_name"),
            ),
            make_op(
                OpCode::ConstStr,
                vec![],
                vec![ValueId(1)],
                str_attr("answer"),
            ),
            make_op(opcode, operands, vec![ValueId(2)], AttrDict::default()),
        ];
        let mut func = single_block_func(ops, 3);
        refine_types(&mut func);
        let type_map = extract_type_map(&func);

        assert_eq!(
            type_map.get(&ValueId(2)),
            Some(&TirType::DynBox),
            "{opcode:?} result must not inherit the module/name operand type"
        );
    }
}

// ---- Test 3: Mixed arithmetic promotes to F64 ----
#[test]
fn mixed_arithmetic_promotes_to_f64() {
    let ops = vec![
        make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(1)),
        make_op(
            OpCode::ConstFloat,
            vec![],
            vec![ValueId(1)],
            float_attr(2.0),
        ),
        make_op(
            OpCode::Add,
            vec![ValueId(0), ValueId(1)],
            vec![ValueId(2)],
            AttrDict::default(),
        ),
    ];
    let mut func = single_block_func(ops, 3);
    let refined = refine_types(&mut func);
    assert_eq!(refined, 3);
}

// ---- Test 4: Comparison produces Bool ----
#[test]
fn comparison_produces_bool() {
    let ops = vec![
        make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(1)),
        make_op(OpCode::ConstInt, vec![], vec![ValueId(1)], int_attr(2)),
        make_op(
            OpCode::Eq,
            vec![ValueId(0), ValueId(1)],
            vec![ValueId(2)],
            AttrDict::default(),
        ),
    ];
    let mut func = single_block_func(ops, 3);
    let refined = refine_types(&mut func);
    assert_eq!(refined, 3);
}

#[test]
fn rich_comparison_annotations_do_not_prove_scalar_results_or_effects() {
    for opcode in [
        OpCode::Eq,
        OpCode::Ne,
        OpCode::Lt,
        OpCode::Le,
        OpCode::Gt,
        OpCode::Ge,
    ] {
        let mut func = single_block_func(
            vec![
                make_op(
                    opcode,
                    vec![ValueId(0), ValueId(1)],
                    vec![ValueId(2)],
                    AttrDict::default(),
                ),
                make_op(
                    opcode,
                    vec![ValueId(0), ValueId(1)],
                    vec![ValueId(3)],
                    AttrDict::default(),
                ),
            ],
            4,
        );
        func.param_types = vec![TirType::I64, TirType::I64];
        func.value_types.extend([
            (ValueId(0), TirType::I64),
            (ValueId(1), TirType::I64),
            (ValueId(2), TirType::Bool),
            (ValueId(3), TirType::Bool),
        ]);
        assert!(extract_exact_scalar_map(&func).is_empty());
        refine_types(&mut func);
        assert_eq!(extract_type_map(&func)[&ValueId(2)], TirType::DynBox);
        let representations = crate::representation_facts::repr_by_value_for(&func, None);
        assert_eq!(representations[&ValueId(2)], crate::repr::Repr::DynBox);
        crate::tir::passes::dce::run(&mut func);
        assert_eq!(
            func.blocks[&BlockId(0)]
                .ops
                .iter()
                .filter(|op| op.opcode == opcode)
                .count(),
            2,
            "{opcode:?}: discarded rich comparisons can invoke callbacks"
        );
    }
}

#[test]
fn overloaded_operator_annotations_do_not_prove_instance_effects() {
    for (opcode, arity) in [
        (OpCode::Add, 2),
        (OpCode::Sub, 2),
        (OpCode::Mul, 2),
        (OpCode::InplaceAdd, 2),
        (OpCode::InplaceSub, 2),
        (OpCode::InplaceMul, 2),
        (OpCode::Div, 2),
        (OpCode::FloorDiv, 2),
        (OpCode::Mod, 2),
        (OpCode::Pow, 2),
        (OpCode::BitAnd, 2),
        (OpCode::BitOr, 2),
        (OpCode::BitXor, 2),
        (OpCode::Shl, 2),
        (OpCode::Shr, 2),
        (OpCode::Neg, 1),
        (OpCode::Pos, 1),
        (OpCode::BitNot, 1),
    ] {
        let operands = if arity == 1 {
            vec![ValueId(0)]
        } else {
            vec![ValueId(0), ValueId(1)]
        };
        let mut func = single_block_func(
            vec![make_op(
                opcode,
                operands,
                vec![ValueId(2)],
                AttrDict::default(),
            )],
            3,
        );
        func.param_types = vec![TirType::I64, TirType::I64];
        func.value_types.extend([
            (ValueId(0), TirType::I64),
            (ValueId(1), TirType::I64),
            (ValueId(2), TirType::I64),
        ]);
        let exact = extract_exact_scalar_map(&func);
        assert!(
            exact.is_empty(),
            "{opcode:?}: annotations are not exact facts"
        );
        let facts = crate::tir::op_semantics::op_instance_facts_for_op(
            &func.blocks[&BlockId(0)].ops[0],
            &exact,
        )
        .unwrap();
        assert_eq!(
            facts.effects,
            crate::tir::op_kinds_generated::OPCODE_EFFECTS_IMPURE,
            "{opcode:?}: annotation-only operands must retain callback effects"
        );
    }
}

#[test]
fn exact_scalar_provenance_survives_arithmetic_and_comparison_chains() {
    let func = single_block_func(
        vec![
            make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(1)),
            make_op(OpCode::ConstInt, vec![], vec![ValueId(1)], int_attr(2)),
            make_op(
                OpCode::Add,
                vec![ValueId(0), ValueId(1)],
                vec![ValueId(2)],
                AttrDict::default(),
            ),
            make_op(
                OpCode::Lt,
                vec![ValueId(2), ValueId(1)],
                vec![ValueId(3)],
                AttrDict::default(),
            ),
            make_op(
                OpCode::Eq,
                vec![ValueId(3), ValueId(0)],
                vec![ValueId(4)],
                AttrDict::default(),
            ),
        ],
        5,
    );
    let exact = extract_exact_scalar_map(&func);
    assert_eq!(exact[&ValueId(2)], TirType::I64);
    assert_eq!(exact[&ValueId(3)], TirType::Bool);
    assert_eq!(exact[&ValueId(4)], TirType::Bool);
    let mut dead = func.clone();
    crate::tir::passes::dce::run(&mut dead);
    assert!(dead.blocks[&BlockId(0)].ops.is_empty());
}

#[test]
fn power_result_domain_does_not_invent_scalar_comparison_proofs() {
    for (base, exponent) in [
        (
            make_op(
                OpCode::ConstFloat,
                vec![],
                vec![ValueId(0)],
                float_attr(-1.0),
            ),
            make_op(
                OpCode::ConstFloat,
                vec![],
                vec![ValueId(1)],
                float_attr(0.5),
            ),
        ),
        (
            make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(-1)),
            make_op(
                OpCode::ConstFloat,
                vec![],
                vec![ValueId(1)],
                float_attr(0.5),
            ),
        ),
        (
            make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(2)),
            make_op(OpCode::ConstInt, vec![], vec![ValueId(1)], int_attr(-1)),
        ),
    ] {
        let mut func = single_block_func(
            vec![
                base,
                exponent,
                make_op(
                    OpCode::Pow,
                    vec![ValueId(0), ValueId(1)],
                    vec![ValueId(2)],
                    AttrDict::default(),
                ),
                make_op(OpCode::CheckException, vec![], vec![], AttrDict::default()),
                make_op(
                    OpCode::Lt,
                    vec![ValueId(2), ValueId(0)],
                    vec![ValueId(3)],
                    AttrDict::default(),
                ),
                make_op(OpCode::CheckException, vec![], vec![], AttrDict::default()),
            ],
            4,
        );
        let exact = extract_exact_scalar_map(&func);
        assert!(!exact.contains_key(&ValueId(2)));
        assert!(!exact.contains_key(&ValueId(3)));
        refine_types(&mut func);
        let types = extract_type_map(&func);
        assert_eq!(types[&ValueId(2)], TirType::DynBox);
        assert_eq!(types[&ValueId(3)], TirType::DynBox);
        let reprs = crate::representation_facts::repr_by_value_for(&func, None);
        assert_eq!(reprs[&ValueId(2)], crate::repr::Repr::DynBox);
        assert_eq!(reprs[&ValueId(3)], crate::repr::Repr::DynBox);
        crate::tir::passes::check_exception_elim::run(&mut func);
        assert_eq!(
            func.blocks[&BlockId(0)]
                .ops
                .iter()
                .filter(|op| op.opcode == OpCode::CheckException)
                .count(),
            2,
        );
        crate::tir::passes::dce::run(&mut func);
        assert!(
            func.blocks[&BlockId(0)]
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::Lt)
        );
    }
}

#[test]
fn malformed_result_shapes_do_not_mint_exact_scalar_facts() {
    let malformed_constant = single_block_func(
        vec![make_op(
            OpCode::ConstInt,
            vec![],
            vec![ValueId(0), ValueId(1)],
            int_attr(1),
        )],
        2,
    );
    assert!(extract_exact_scalar_map(&malformed_constant).is_empty());
    for results in [vec![], vec![ValueId(2), ValueId(3)]] {
        let mut func = single_block_func(
            vec![
                make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(1)),
                make_op(OpCode::ConstInt, vec![], vec![ValueId(1)], int_attr(2)),
                make_op(
                    OpCode::Eq,
                    vec![ValueId(0), ValueId(1)],
                    results.clone(),
                    AttrDict::default(),
                ),
            ],
            4,
        );
        let exact = extract_exact_scalar_map(&func);
        assert!(results.iter().all(|value| !exact.contains_key(value)));
        let op = &func.blocks[&BlockId(0)].ops[2];
        let comparison = crate::tir::op_semantics::op_instance_facts_for_op(op, &exact).unwrap();
        assert_eq!(comparison.result_type, None);
        assert!(!comparison.effects.effect_free);
        assert!(!comparison.effects.nothrow);
        let reprs = crate::representation_facts::repr_by_value_for(&func, None);
        assert!(
            results
                .iter()
                .all(|value| reprs[value] == crate::repr::Repr::DynBox)
        );
        crate::tir::passes::dce::run(&mut func);
        assert!(
            func.blocks[&BlockId(0)]
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::Eq)
        );
    }
}

#[test]
fn truth_and_containment_callbacks_survive_dead_predicate_chains() {
    for opcode in [OpCode::Bool, OpCode::Not, OpCode::In, OpCode::NotIn] {
        let operands = if matches!(opcode, OpCode::Bool | OpCode::Not) {
            vec![ValueId(0)]
        } else {
            vec![ValueId(0), ValueId(1)]
        };
        let mut func = single_block_func(
            vec![
                make_op(
                    OpCode::ConstBool,
                    vec![],
                    vec![ValueId(2)],
                    AttrDict::from_iter([(
                        "value".into(),
                        molt_ir::tir::ops::AttrValue::Bool(true),
                    )]),
                ),
                make_op(opcode, operands, vec![ValueId(3)], AttrDict::default()),
                make_op(OpCode::CheckException, vec![], vec![], AttrDict::default()),
                make_op(
                    OpCode::Eq,
                    vec![ValueId(3), ValueId(2)],
                    vec![ValueId(4)],
                    AttrDict::default(),
                ),
            ],
            5,
        );
        let exact = extract_exact_scalar_map(&func);
        assert_eq!(exact[&ValueId(3)], TirType::Bool);
        assert_eq!(exact[&ValueId(4)], TirType::Bool);
        crate::tir::passes::check_exception_elim::run(&mut func);
        assert!(
            func.blocks[&BlockId(0)]
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::CheckException)
        );
        crate::tir::passes::dce::run(&mut func);
        assert!(
            func.blocks[&BlockId(0)]
                .ops
                .iter()
                .any(|op| op.opcode == opcode)
        );
        assert!(
            !func.blocks[&BlockId(0)]
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::Eq)
        );
    }
    for opcode in [OpCode::Bool, OpCode::Not] {
        let mut func = single_block_func(
            vec![
                make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(1)),
                make_op(
                    opcode,
                    vec![ValueId(0)],
                    vec![ValueId(1)],
                    AttrDict::default(),
                ),
            ],
            2,
        );
        crate::tir::passes::dce::run(&mut func);
        assert!(func.blocks[&BlockId(0)].ops.is_empty());
    }
}

#[test]
fn double_not_elimination_requires_exact_bool_input() {
    for exact_bool in [false, true] {
        let mut ops = vec![];
        if exact_bool {
            ops.push(make_op(
                OpCode::ExceptionPending,
                vec![],
                vec![ValueId(0)],
                AttrDict::default(),
            ));
        }
        ops.extend([
            make_op(
                OpCode::Not,
                vec![ValueId(0)],
                vec![ValueId(1)],
                AttrDict::default(),
            ),
            make_op(
                OpCode::Not,
                vec![ValueId(1)],
                vec![ValueId(2)],
                AttrDict::default(),
            ),
        ]);
        let mut func = single_block_func(ops, 3);
        crate::tir::passes::canonicalize::run(&mut func);
        let result = func.blocks[&BlockId(0)]
            .ops
            .iter()
            .find(|op| op.results == vec![ValueId(2)])
            .unwrap();
        assert_eq!(result.opcode == OpCode::Copy, exact_bool);
    }
}

/// Locks in the contract that `InplaceAdd`/`InplaceSub`/`InplaceMul`
/// participate in numeric arithmetic inference identically to their
/// regular `Add`/`Sub`/`Mul` counterparts. Without this, an
/// accumulator pattern like `total += i` (lowered as `InplaceAdd`)
/// stays at DynBox even when both operands are I64, causing the
/// native backend to coerce to a float lane and silently miscompile
/// the integer accumulator (printed bits look like a denormal float).
#[test]
fn inplace_add_typed_to_i64_for_int_operands() {
    let ops = vec![
        make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(10)),
        make_op(OpCode::ConstInt, vec![], vec![ValueId(1)], int_attr(20)),
        make_op(
            OpCode::InplaceAdd,
            vec![ValueId(0), ValueId(1)],
            vec![ValueId(2)],
            AttrDict::default(),
        ),
        make_op(
            OpCode::InplaceSub,
            vec![ValueId(2), ValueId(1)],
            vec![ValueId(3)],
            AttrDict::default(),
        ),
        make_op(
            OpCode::InplaceMul,
            vec![ValueId(3), ValueId(0)],
            vec![ValueId(4)],
            AttrDict::default(),
        ),
    ];
    let mut func = single_block_func(ops, 5);
    let _refined = refine_types(&mut func);

    // Re-extract the type map post-refinement to inspect op result
    // types (block args were already covered by other tests).
    let env = extract_type_map(&func);
    assert_eq!(
        env.get(&ValueId(2)),
        Some(&TirType::I64),
        "InplaceAdd of (I64, I64) must produce I64"
    );
    assert_eq!(
        env.get(&ValueId(3)),
        Some(&TirType::I64),
        "InplaceSub of (I64, I64) must produce I64"
    );
    assert_eq!(
        env.get(&ValueId(4)),
        Some(&TirType::I64),
        "InplaceMul of (I64, I64) must produce I64"
    );
}

/// Round-8 regression: a FRESH-VALUE scalar-conversion `Copy`
/// (`int_from_obj`/`float_from_obj`) is NOT a transparent type alias of its
/// operand — it mints a NEW raw-register value whose type the conversion
/// determines. `int(t)` with `t: float` lowers to `Copy[int_from_obj](t)`; the
/// old `Copy => operand_types.first()` rule type-aliased it to `t`'s `F64`,
/// flooding the downstream integer accumulator (`total += int(t)`) with a
/// spurious float carrier → native `def_var` repr mismatch / LIR-verifier
/// branch-repr divergence (`os._seconds_float_to_sec_nsec`). A TRANSPARENT
/// alias (`copy_var`/bare `Copy`) MUST still propagate the operand type.
#[test]
fn int_from_obj_copy_of_float_is_i64_not_aliased_to_operand() {
    let ops = vec![
        // t = <float> (a const float stands in for the float parameter).
        make_op(
            OpCode::ConstFloat,
            vec![],
            vec![ValueId(0)],
            AttrDict::from_iter([("f_value".into(), molt_ir::tir::ops::AttrValue::Float(1.25))]),
        ),
        // sec = int(t)  →  Copy[int_from_obj](t). MUST type to I64, not F64.
        make_op(
            OpCode::Copy,
            vec![ValueId(0)],
            vec![ValueId(1)],
            AttrDict::default(),
        )
        .with_origin(molt_ir::OpKind::IntFromObj),
        // total = 0; total += sec  →  the integer accumulator that mis-typed.
        make_op(OpCode::ConstInt, vec![], vec![ValueId(2)], int_attr(0)),
        make_op(
            OpCode::InplaceAdd,
            vec![ValueId(2), ValueId(1)],
            vec![ValueId(3)],
            AttrDict::default(),
        ),
        // A TRANSPARENT alias of the float MUST keep the operand's F64 type.
        make_op(
            OpCode::Copy,
            vec![ValueId(0)],
            vec![ValueId(4)],
            AttrDict::default(),
        )
        .with_origin(molt_ir::OpKind::CopyVar),
    ];
    let mut func = single_block_func(ops, 5);
    refine_types(&mut func);
    let env = extract_type_map(&func);
    assert_eq!(
        env.get(&ValueId(1)),
        Some(&TirType::I64),
        "Copy[int_from_obj](F64) must produce I64 (a fresh int), NOT alias the float operand"
    );
    assert_eq!(
        env.get(&ValueId(3)),
        Some(&TirType::I64),
        "InplaceAdd(I64 accumulator, int(t)) must stay I64 — the accumulator must not float-contaminate"
    );
    assert_eq!(
        env.get(&ValueId(4)),
        Some(&TirType::F64),
        "a TRANSPARENT-alias Copy (copy_var) must still propagate operand 0's F64 type"
    );
}

/// The `copy_kind_raw_carrier_type` source of truth: raw-carrier scalar
/// conversions map to their precise scalar; every other `Copy` kind (including
/// heap-producing fresh values and transparent aliases) returns `None` so the
/// caller keeps operand-0 propagation. Pins the narrow scope that keeps the
/// heap-value type lattice byte-identical to the pre-fix behavior.
#[test]
fn raw_carrier_type_is_scoped_to_scalar_conversions() {
    use crate::tir::passes::alias_analysis::copy_kind_raw_carrier_type;
    assert_eq!(
        copy_kind_raw_carrier_type(Some(molt_ir::OpKind::IntFromObj)),
        Some(TirType::I64)
    );
    assert_eq!(
        copy_kind_raw_carrier_type(Some(molt_ir::OpKind::IntFromStrOfObj)),
        Some(TirType::I64)
    );
    assert_eq!(
        copy_kind_raw_carrier_type(Some(molt_ir::OpKind::FloatFromObj)),
        Some(TirType::F64)
    );
    assert_eq!(
        copy_kind_raw_carrier_type(Some(molt_ir::OpKind::Contains)),
        Some(TirType::Bool)
    );
    // Heap-producing fresh values → None (operand-0 propagation / DynBox floor).
    assert_eq!(
        copy_kind_raw_carrier_type(Some(molt_ir::OpKind::StrFromObj)),
        None
    );
    assert_eq!(
        copy_kind_raw_carrier_type(Some(molt_ir::OpKind::ListNew)),
        None
    );
    assert_eq!(
        copy_kind_raw_carrier_type(Some(molt_ir::OpKind::TupleNew)),
        None
    );
    assert_eq!(
        copy_kind_raw_carrier_type(Some(molt_ir::OpKind::Enumerate)),
        None
    );
    // Transparent aliases / bare Copy / unknown → None.
    assert_eq!(
        copy_kind_raw_carrier_type(Some(molt_ir::OpKind::CopyVar)),
        None
    );
    assert_eq!(copy_kind_raw_carrier_type(None), None);
}

#[test]
fn exact_scalar_copies_use_shared_value_identity_not_annotation_hints() {
    for kind in [
        molt_ir::OpKind::Copy,
        molt_ir::OpKind::CopyVar,
        molt_ir::OpKind::StoreVar,
        molt_ir::OpKind::LoadVar,
        molt_ir::OpKind::IdentityAlias,
    ] {
        let attrs = AttrDict::default();

        let func = single_block_func(
            vec![
                make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(1)),
                make_op(
                    OpCode::Copy,
                    vec![ValueId(0), ValueId(0)],
                    vec![ValueId(1)],
                    attrs.clone(),
                )
                .with_origin(kind),
                make_op(
                    OpCode::Copy,
                    vec![ValueId(0), ValueId(2)],
                    vec![ValueId(3)],
                    attrs,
                )
                .with_origin(kind),
            ],
            4,
        );
        let exact = extract_exact_scalar_map(&func);
        assert_eq!(exact.get(&ValueId(1)), Some(&TirType::I64), "{kind}");
        assert!(
            !exact.contains_key(&ValueId(3)),
            "mixed source {kind} must not transfer exactness"
        );
    }
    let attrs = AttrDict::default();
    let func = single_block_func(
        vec![
            make_op(OpCode::ConstInt, vec![], vec![ValueId(0)], int_attr(1)),
            make_op(OpCode::Copy, vec![ValueId(0)], vec![ValueId(1)], attrs)
                .with_origin(molt_ir::OpKind::FunctionClosureBits),
        ],
        2,
    );
    assert!(!extract_exact_scalar_map(&func).contains_key(&ValueId(1)));
}

#[test]
fn dynamic_operand_selects_do_not_inherit_stale_bool_representations() {
    for opcode in [OpCode::And, OpCode::Or] {
        let mut func = single_block_func(
            vec![
                make_op(
                    OpCode::ConstBool,
                    vec![],
                    vec![ValueId(1)],
                    AttrDict::from_iter([(
                        "value".into(),
                        molt_ir::tir::ops::AttrValue::Bool(true),
                    )]),
                ),
                make_op(
                    opcode,
                    vec![ValueId(0), ValueId(1)],
                    vec![ValueId(2)],
                    AttrDict::default(),
                ),
                make_op(OpCode::CheckException, vec![], vec![], AttrDict::default()),
                make_op(
                    opcode,
                    vec![ValueId(1), ValueId(1)],
                    vec![ValueId(3)],
                    AttrDict::default(),
                ),
            ],
            4,
        );
        func.param_types = vec![TirType::Bool];
        func.value_types.extend([
            (ValueId(0), TirType::Bool),
            (ValueId(2), TirType::Bool),
            (ValueId(3), TirType::Bool),
        ]);
        let exact = extract_exact_scalar_map(&func);
        assert!(!exact.contains_key(&ValueId(2)));
        assert_eq!(exact.get(&ValueId(3)), Some(&TirType::Bool));
        let before_refine = crate::representation_facts::repr_by_value_for(&func, None);
        assert_eq!(before_refine[&ValueId(2)], crate::repr::Repr::DynBox);
        assert_eq!(before_refine[&ValueId(3)], crate::repr::Repr::Bool);
        assert_eq!(extract_type_map(&func)[&ValueId(2)], TirType::DynBox);
        refine_types(&mut func);
        assert_eq!(func.value_types[&ValueId(2)], TirType::DynBox);
        let reprs = crate::representation_facts::repr_by_value_for(&func, None);
        assert_eq!(reprs[&ValueId(2)], crate::repr::Repr::DynBox);
        assert_eq!(reprs[&ValueId(3)], crate::repr::Repr::Bool);
        crate::tir::passes::check_exception_elim::run(&mut func);
        assert!(
            func.blocks[&BlockId(0)]
                .ops
                .iter()
                .any(|op| op.opcode == OpCode::CheckException)
        );
        crate::tir::passes::dce::run(&mut func);
        assert!(
            func.blocks[&BlockId(0)]
                .ops
                .iter()
                .any(|op| op.results.contains(&ValueId(2)))
        );
    }
}

#[test]
fn gpu_intrinsic_shapes_are_producer_facts_not_return_hints() {
    for (kind, symbol, expected) in [
        (
            molt_ir::OpKind::GpuThreadId,
            "molt_gpu_thread_id",
            TirType::I64,
        ),
        (
            molt_ir::OpKind::GpuBlockId,
            "molt_gpu_block_id",
            TirType::I64,
        ),
        (
            molt_ir::OpKind::GpuBlockDim,
            "molt_gpu_block_dim",
            TirType::I64,
        ),
        (
            molt_ir::OpKind::GpuGridDim,
            "molt_gpu_grid_dim",
            TirType::I64,
        ),
        (
            molt_ir::OpKind::GpuBarrier,
            "molt_gpu_barrier",
            TirType::None,
        ),
    ] {
        let mut attrs = AttrDict::default();
        attrs.insert("s_value".into(), AttrValue::Str(symbol.into()));

        let mut func = single_block_func(
            vec![make_op(OpCode::Call, vec![], vec![ValueId(0)], attrs).with_origin(kind)],
            1,
        );
        // A contradictory hint cannot replace the fixed intrinsic's ABI fact.
        func.value_types.insert(ValueId(0), TirType::F64);
        let exact = extract_exact_scalar_map(&func);
        assert_eq!(exact.get(&ValueId(0)), Some(&expected), "{kind}");
        let ranges = crate::representation_facts::value_range_for(&func);
        let reprs = crate::representation_facts::repr_by_value_for(&func, Some(&ranges));
        assert_eq!(
            reprs[&ValueId(0)].is_raw_i64_safe(),
            expected == TirType::I64,
            "{kind}"
        );
        let liveness = crate::tir::passes::liveness::compute_liveness(&func);
        assert!(liveness.is_raw_scalar(ValueId(0)), "{kind}");
    }
}

#[test]
fn ordinary_opaque_and_internal_calls_cannot_borrow_gpu_scalar_or_nonheap_facts() {
    for symbol in [
        "molt_gpu_thread_id",
        "molt_gpu_block_id",
        "molt_gpu_block_dim",
        "molt_gpu_grid_dim",
        "molt_gpu_barrier",
    ] {
        for original_kind in [
            None,
            Some(molt_ir::OpKind::Call),
            Some(molt_ir::OpKind::CallInternal),
            Some(molt_ir::OpKind::CallFunc),
            Some(molt_ir::OpKind::CallFunction),
            Some(molt_ir::OpKind::CallIndirect),
            Some(molt_ir::OpKind::CallBind),
            Some(molt_ir::OpKind::CallGuarded),
            Some(molt_ir::OpKind::InvokeFfi),
        ] {
            let mut attrs = AttrDict::default();
            attrs.insert("s_value".into(), AttrValue::Str(symbol.into()));
            let mut func = single_block_func(
                vec![TirOp {
                    origin: original_kind,
                    ..make_op(OpCode::Call, vec![], vec![ValueId(0)], attrs)
                }],
                1,
            );
            func.value_types.insert(ValueId(0), TirType::I64);
            assert!(
                !extract_exact_scalar_map(&func).contains_key(&ValueId(0)),
                "{symbol}: {original_kind:?}"
            );
            let ranges = crate::representation_facts::value_range_for(&func);
            let reprs = crate::representation_facts::repr_by_value_for(&func, Some(&ranges));
            assert_eq!(
                reprs[&ValueId(0)],
                crate::repr::Repr::MaybeBigInt,
                "{symbol}: {original_kind:?}"
            );
            let liveness = crate::tir::passes::liveness::compute_liveness(&func);
            assert!(
                !liveness.is_raw_scalar(ValueId(0)),
                "{symbol}: {original_kind:?}"
            );
        }
    }
}

#[test]
fn malformed_operand_shapes_never_seed_scalar_results_or_representations() {
    use crate::tir::op_kinds_generated::{
        ALL_OPCODES, opcode_accepts_operand_count, opcode_fixed_result_count_table,
    };
    for &opcode in ALL_OPCODES {
        let Some(results) = opcode_fixed_result_count_table(opcode) else {
            continue;
        };
        if results == 0 {
            continue;
        }
        for operands in 0..=4 {
            if opcode_accepts_operand_count(opcode, operands) {
                continue;
            }
            let mut ops: Vec<_> = (0..operands)
                .map(|index| {
                    make_op(
                        OpCode::ConstInt,
                        vec![],
                        vec![ValueId(index as u32)],
                        int_attr(1),
                    )
                })
                .collect();
            let result_ids: Vec<_> = (0..results)
                .map(|index| ValueId(16 + index as u32))
                .collect();
            ops.push(make_op(
                opcode,
                (0..operands).map(|index| ValueId(index as u32)).collect(),
                result_ids.clone(),
                AttrDict::default(),
            ));
            let func = single_block_func(ops, 16 + results as u32);
            let exact = extract_exact_scalar_map(&func);
            let proven = extract_proven_map(&func);
            let reprs = crate::representation_facts::repr_by_value_for(&func, None);
            for result in result_ids {
                assert!(
                    !exact.contains_key(&result),
                    "{opcode:?}: {operands} operands"
                );
                assert!(
                    !proven.contains_key(&result),
                    "{opcode:?}: malformed proven result"
                );
                assert_eq!(reprs[&result], crate::repr::Repr::DynBox);
            }
            let errors =
                crate::tir::verify::verify_function(&func).expect_err("shape verifier must reject");
            assert!(
                errors
                    .iter()
                    .any(|error| error.message.contains("invalid operand count"))
            );
        }
    }
}

#[test]
fn container_constructor_types_survive_retained_binding_snapshots() {
    for (kind, expected) in [
        (
            molt_ir::OpKind::ListIntNew,
            TirType::List(Box::new(TirType::DynBox)),
        ),
        (
            molt_ir::OpKind::ListFillNew,
            TirType::List(Box::new(TirType::DynBox)),
        ),
        (
            molt_ir::OpKind::ListFromRange,
            TirType::List(Box::new(TirType::DynBox)),
        ),
        (
            molt_ir::OpKind::ListCopy,
            TirType::List(Box::new(TirType::DynBox)),
        ),
        (
            molt_ir::OpKind::DictNew,
            TirType::Dict(Box::new(TirType::DynBox), Box::new(TirType::DynBox)),
        ),
        (
            molt_ir::OpKind::DictFromObj,
            TirType::Dict(Box::new(TirType::DynBox), Box::new(TirType::DynBox)),
        ),
        (
            molt_ir::OpKind::SetNew,
            TirType::Set(Box::new(TirType::DynBox)),
        ),
        (
            molt_ir::OpKind::FrozensetNew,
            TirType::Set(Box::new(TirType::DynBox)),
        ),
        (molt_ir::OpKind::TupleNew, TirType::Tuple(vec![])),
        (molt_ir::OpKind::TupleFromList, TirType::Tuple(vec![])),
    ] {
        let constructor = AttrDict::default();

        let capture = AttrDict::default();

        let mut func = single_block_func(
            vec![
                make_op(
                    OpCode::ConstFloat,
                    vec![],
                    vec![ValueId(0)],
                    float_attr(1.25),
                ),
                make_op(
                    OpCode::Copy,
                    vec![ValueId(0)],
                    vec![ValueId(1)],
                    constructor,
                )
                .with_origin(kind),
                make_op(OpCode::Copy, vec![ValueId(1)], vec![ValueId(2)], capture)
                    .with_origin(molt_ir::OpKind::BindingAlias),
            ],
            3,
        );
        refine_types(&mut func);
        let types = extract_type_map(&func);
        assert_eq!(types.get(&ValueId(0)), Some(&TirType::F64), "{kind}");
        assert_eq!(types.get(&ValueId(1)), Some(&expected), "{kind}");
        assert_eq!(types.get(&ValueId(2)), Some(&expected), "{kind}");
    }
    assert!(
        crate::tir::op_semantics::container_constructor_result_type(
            molt_ir::OpKind::ListIndexRange
        )
        .is_none()
    );
}
