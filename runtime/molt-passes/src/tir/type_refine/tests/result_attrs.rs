use super::*;

#[test]
fn attribute_overrides_cannot_bypass_snapshot_shape_admission() {
    use crate::tir::op_kinds_generated::opcode_accepts_shape;

    for (opcode, key, value) in [
        (OpCode::ObjectNewBound, Some("_type_hint"), "Point"),
        (OpCode::Call, Some("return_type"), "int"),
        (OpCode::CallMethod, Some("return_type"), "float"),
        (OpCode::CallLoadedMethod, Some("return_type"), "int"),
        (OpCode::LoadMethod, None, "upper"),
        (OpCode::LoadSuperMethod, None, "compute"),
        (OpCode::CallBuiltin, None, "len"),
        (OpCode::Copy, None, "len"),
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
                } else if let Some(key) = key {
                    op.attrs.insert(key.into(), AttrValue::Str(value.into()));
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

// ---- Test: parse_return_type_str routes through TirType::from_type_hint ----
/// Pin the contract that `parse_return_type_str` uses the
/// centralized `TirType::from_type_hint` helper, so any future
/// hint added there (e.g. richer `Func:<sig>` parsing) is
/// automatically picked up by the type-refine seeding path.
/// Builtin scalars + None / NoneType keep their existing
/// behavior; containers + BigInt + user classes are newly
/// refined (previously returned None and stayed DynBox).
#[test]
fn parse_return_type_str_uses_centralized_helper() {
    // Existing builtin-scalar contracts (preserved).
    assert_eq!(parse_return_type_str("int"), Some(TirType::I64));
    assert_eq!(parse_return_type_str("float"), Some(TirType::F64));
    assert_eq!(parse_return_type_str("bool"), Some(TirType::Bool));
    assert_eq!(parse_return_type_str("str"), Some(TirType::Str));
    assert_eq!(parse_return_type_str("bytes"), Some(TirType::Bytes));
    assert_eq!(parse_return_type_str("None"), Some(TirType::None));
    assert_eq!(parse_return_type_str("NoneType"), Some(TirType::None));

    // Newly refined container/special types.
    assert_eq!(
        parse_return_type_str("list"),
        Some(TirType::List(Box::new(TirType::DynBox))),
        "method returning `list` must seed type-refine with \
         List(DynBox), not DynBox — otherwise lane inference \
         never sees the container type"
    );
    assert_eq!(
        parse_return_type_str("dict"),
        Some(TirType::Dict(
            Box::new(TirType::DynBox),
            Box::new(TirType::DynBox)
        ))
    );
    assert_eq!(
        parse_return_type_str("set"),
        Some(TirType::Set(Box::new(TirType::DynBox)))
    );
    assert_eq!(
        parse_return_type_str("tuple"),
        Some(TirType::Tuple(Vec::new()))
    );
    assert_eq!(parse_return_type_str("BigInt"), Some(TirType::BigInt));

    // A return annotation naming a class admits subclasses: no exact class
    // (HF-847 slice 1, D6, C1).
    assert_eq!(parse_return_type_str("Point"), None);
    assert_eq!(parse_return_type_str("MyDataClass"), None);

    // Structured compound containers refine through the same helper.
    assert_eq!(
        parse_return_type_str("list[int]"),
        Some(TirType::List(Box::new(TirType::I64)))
    );
    assert_eq!(
        parse_return_type_str("dict[str, list[float]]"),
        Some(TirType::Dict(
            Box::new(TirType::Str),
            Box::new(TirType::List(Box::new(TirType::F64)))
        ))
    );

    // Dynamic / malformed / unknown hints fall through to None so the
    // caller's operand-based inference takes over (rather than
    // forcing DynBox).
    assert_eq!(parse_return_type_str("Any"), None);
    assert_eq!(parse_return_type_str("Unknown"), None);
    assert_eq!(parse_return_type_str(""), None);
    assert_eq!(parse_return_type_str("Func:foo"), None);
    assert_eq!(parse_return_type_str("BoundMethod:list:append"), None);
    assert_eq!(parse_return_type_str("list[]"), None);
    assert_eq!(parse_return_type_str("list[Any]"), None);
}

#[test]
fn object_new_bound_class_statement_is_its_exact_result_type() {
    let result = ValueId(0);
    let mut attrs = AttrDict::default();
    // A spelled hint is inert; the stable class statement types the result.
    attrs.insert("_type_hint".into(), AttrValue::Str("Other".into()));
    let mut names = molt_ir::tir::names::TirNameInterner::default();
    let mut allocation = make_op(OpCode::ObjectNewBound, vec![], vec![result], attrs).with_routing(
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
fn legacy_type_hint_does_not_refine_call_return_type() {
    let result = ValueId(0);
    let mut attrs = AttrDict::default();
    attrs.insert("_type_hint".into(), AttrValue::Str("int".into()));
    let mut func = single_block_func(
        vec![make_op(OpCode::CallMethod, vec![], vec![result], attrs)],
        1,
    );
    func.block_mut(BlockId(0)).terminator = Terminator::Return {
        values: vec![result],
    };

    refine_types(&mut func);
    let type_map = extract_type_map(&func);

    assert_eq!(
        type_map.get(&result),
        Some(&TirType::DynBox),
        "legacy SimpleIR `_type_hint` must remain semantic transport metadata, not call-return proof",
    );
}

#[test]
fn structural_return_type_refines_call_return_type() {
    let result = ValueId(0);
    let mut attrs = AttrDict::default();
    attrs.insert("return_type".into(), AttrValue::Str("int".into()));
    attrs.insert("_type_hint".into(), AttrValue::Str("str".into()));
    let mut func = single_block_func(
        vec![make_op(OpCode::CallMethod, vec![], vec![result], attrs)],
        1,
    );
    func.block_mut(BlockId(0)).terminator = Terminator::Return {
        values: vec![result],
    };

    refine_types(&mut func);
    let type_map = extract_type_map(&func);

    assert_eq!(
        type_map.get(&result),
        Some(&TirType::I64),
        "explicit structural return_type remains the call-return refinement contract",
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
