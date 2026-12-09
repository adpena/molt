use super::*;

#[test]
fn constants_are_proven() {
    let ops = vec![
        TirOp::const_int(42, ValueId(0)),
        TirOp::const_float(2.5, ValueId(1)),
        make_op(
            OpCode::ConstStr,
            vec![],
            vec![ValueId(2)],
            str_attr("hello"),
        ),
    ];
    let mut func = single_block_func(ops, 3);
    refine_types(&mut func);
    let proven = extract_proven_map(&func);

    assert_eq!(proven.get(&ValueId(0)), Some(&TirType::I64));
    assert_eq!(proven.get(&ValueId(1)), Some(&TirType::F64));
    assert_eq!(proven.get(&ValueId(2)), Some(&TirType::Str));
}

// ---- Test: Arithmetic on proven values is proven ----
#[test]
fn arithmetic_on_proven_is_proven() {
    let ops = vec![
        TirOp::const_int(1, ValueId(0)),
        TirOp::const_int(2, ValueId(1)),
        make_op(
            OpCode::Add,
            vec![ValueId(0), ValueId(1)],
            vec![ValueId(2)],
            AttrDict::default(),
        ),
    ];
    let mut func = single_block_func(ops, 3);
    refine_types(&mut func);
    let proven = extract_proven_map(&func);

    assert_eq!(proven.get(&ValueId(2)), Some(&TirType::I64));
}
