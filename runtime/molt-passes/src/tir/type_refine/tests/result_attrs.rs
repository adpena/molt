use super::*;

#[test]
fn result_overrides_cannot_bypass_snapshot_shape_admission() {
    use crate::tir::op_kinds_generated::opcode_accepts_shape;

    for (opcode, value) in [
        (OpCode::ObjectNewBound, "class:m:Point"),
        (OpCode::LoadMethod, "upper"),
        (OpCode::LoadSuperMethod, "compute"),
        (OpCode::CallBuiltin, "len"),
        (OpCode::Copy, "len"),
    ] {
        for operand_count in 0..=3 {
            for result_count in 1..=2 {
                if opcode_accepts_shape(opcode, operand_count, result_count) {
                    continue;
                }
                let operands: Vec<_> = (0..operand_count)
                    .map(|index| ValueId(index as u32))
                    .collect();
                let results: Vec<_> = (0..result_count)
                    .map(|index| ValueId(8 + index as u32))
                    .collect();
                let mut op = TirOp::new(opcode, operands.clone(), results.clone());
                let mut names = molt_ir::tir::names::TirNameInterner::default();
                if opcode == OpCode::Copy {
                    op.origin = Some(molt_ir::OpKind::Len);
                } else if opcode == OpCode::ObjectNewBound {
                    op.set_routing(molt_ir::tir::op_routing::OpRouting {
                        class_definition: Some(molt_ir::tir::op_routing::ClassDefinition::intern(
                            value, &mut names,
                        )),
                        ..Default::default()
                    });
                    op.set_definition_facts(molt_ir::tir::ops::OpDefinitionFacts {
                        stable_instance_class: true,
                        ..Default::default()
                    });
                } else {
                    op.set_name(Some(names.intern(value)));
                }
                let mut func =
                    single_block_func(vec![op], 8 + result_count as u32).with_name_table(names);
                for operand in operands {
                    func.value_types.insert(operand, TirType::DynBox);
                }
                refine_types(&mut func);
                for result in results {
                    assert_eq!(
                        func.value_types[&result],
                        TirType::DynBox,
                        "{opcode:?}: {operand_count} operands, {result_count} results"
                    );
                }
            }
        }
    }
}

#[test]
fn object_new_bound_class_statement_is_its_exact_result_type() {
    let result = ValueId(0);
    let mut names = molt_ir::tir::names::TirNameInterner::default();
    let mut allocation = TirOp::new(OpCode::ObjectNewBound, vec![], vec![result]).with_routing(
        molt_ir::tir::op_routing::OpRouting {
            class_definition: Some(molt_ir::tir::op_routing::ClassDefinition::intern(
                "class:m:Point",
                &mut names,
            )),
            ..Default::default()
        },
    );
    allocation.set_definition_facts(molt_ir::tir::ops::OpDefinitionFacts {
        stable_instance_class: true,
        ..Default::default()
    });
    let mut func = single_block_func(vec![allocation], 1).with_name_table(names);
    func.block_mut(BlockId(0)).terminator = Terminator::Return {
        values: vec![result],
    };

    let mut mutable = func.clone();
    mutable.block_mut(BlockId(0)).ops[0].set_definition_facts(Default::default());
    refine_types(&mut mutable);
    assert!(!matches!(
        extract_type_map(&mutable).get(&result),
        Some(TirType::Class(_))
    ));
    refine_types(&mut func);
    let type_map = extract_type_map(&func);
    assert!(
        crate::tir::lower_to_simple::lower_to_simple_ir(&Default::default(), &func)
            .iter()
            .any(|op| op.stable_instance_class)
    );

    assert_eq!(
        type_map.get(&result),
        Some(&TirType::Class(molt_ir::ClassId::of_definition(
            "class:m:Point"
        ))),
        "object_new_bound's class statement is its exact result type",
    );
}

#[test]
fn builtin_reference_results_are_dynamic_independent_of_name_operands() {
    for name in [None, Some("len"), Some("molt_len")] {
        let name_value = ValueId(0);
        let result = ValueId(1);
        let mut attrs = AttrDict::default();

        attrs.insert("s_value".into(), AttrValue::Str("molt_len".into()));
        attrs.insert("value".into(), AttrValue::Int(1));
        let operands = if name.is_some() {
            vec![name_value]
        } else {
            vec![]
        };
        let mut names = molt_ir::tir::names::TirNameInterner::default();
        let mut function = single_block_func(
            vec![
                make_op(
                    OpCode::ConstStr,
                    vec![],
                    vec![name_value],
                    str_attr(name.unwrap_or("unused")),
                ),
                make_op(OpCode::Copy, operands, vec![result], attrs)
                    .with_origin(molt_ir::OpKind::BuiltinFunc)
                    .with_routing(molt_ir::tir::op_routing::OpRouting {
                        builtin_name: name.map(|name| names.intern(name)),
                        ..Default::default()
                    }),
            ],
            2,
        )
        .with_name_table(names);
        refine_types(&mut function);
        assert_eq!(
            extract_type_map(&function).get(&result),
            Some(&TirType::DynBox),
            "{name:?}"
        );
        assert!(
            !extract_exact_scalar_map(&function).contains_key(&result),
            "{name:?}"
        );
    }
}
