//! The iterator-source walk on deliberately cyclic and very deep operand
//! chains. Whole-pass behavior lives in `../loop_fixtures.json`.

use molt_ir::tir::op_routing::ContainerType;

use super::transform::make_const_int;
use crate::tir::function::TirFunction;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

fn make_op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    TirOp::new(opcode, operands, results)
}

#[test]
fn list_source_walk_handles_cycles_and_right_operand_producers() {
    use super::source::infer_list_container_type;

    let mut func = TirFunction::new(
        "source_cycles".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let list = func.fresh_value();
    let count = func.fresh_value();
    let a = func.fresh_value();
    let b = func.fresh_value();
    let add = func.fresh_value();
    let malformed_mul = func.fresh_value();
    let entry = func.entry_block;
    func.block_mut(entry).ops = vec![
        make_op(OpCode::BuildList, vec![], vec![list]),
        make_const_int(count, 2),
        // Inference must stop the cycle on the left, then discover the list on
        // the right. These deliberately cyclic definitions exercise its guard.
        make_op(OpCode::Mul, vec![b, count], vec![a]),
        make_op(OpCode::Mul, vec![a, list], vec![b]),
        make_op(OpCode::Add, vec![list, list], vec![add]),
        make_op(OpCode::Mul, vec![list, count, count], vec![malformed_mul]),
    ];

    assert_eq!(
        infer_list_container_type(&func, a, &[entry]),
        Some(ContainerType::List)
    );
    assert_eq!(infer_list_container_type(&func, add, &[entry]), None);
    assert_eq!(
        infer_list_container_type(&func, malformed_mul, &[entry]),
        None
    );

    func.block_mut(entry).ops[3].operands[1] = count;
    assert_eq!(infer_list_container_type(&func, a, &[entry]), None);

    // A function-owned type fact takes precedence even for an opaque producer.
    func.value_types
        .insert(add, TirType::List(Box::new(TirType::DynBox)));
    assert_eq!(
        infer_list_container_type(&func, add, &[entry]),
        Some(ContainerType::List)
    );
}

#[test]
fn hundred_thousand_repeat_operands_fit_two_mib_stack() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            use super::source::infer_list_container_type;

            const TERMS: usize = 100_000;
            let mut func = TirFunction::new(
                "long_list_repeat".into(),
                vec![],
                TirType::None,
                molt_ir::FunctionReturnAbi::Void,
            );
            let list = func.fresh_value();
            let count = func.fresh_value();
            let mut ops = Vec::with_capacity(TERMS + 2);
            ops.push(make_op(OpCode::BuildList, vec![], vec![list]));
            ops.push(make_const_int(count, 1));
            let mut value = list;
            for _ in 0..TERMS {
                let result = func.fresh_value();
                ops.push(make_op(OpCode::Mul, vec![value, count], vec![result]));
                value = result;
            }
            let entry = func.entry_block;
            func.block_mut(entry).ops = ops;
            assert_eq!(
                infer_list_container_type(&func, value, &[entry]),
                Some(ContainerType::List)
            );

            // The same depth with no list producer must finish conservatively.
            func.block_mut(entry).ops[0] = make_const_int(list, 0);
            assert_eq!(infer_list_container_type(&func, value, &[entry]), None);
        })
        .expect("spawn 2 MiB iterator-source thread")
        .join()
        .expect("iterator-source walk must not depend on operand-chain depth");
}
