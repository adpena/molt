//! Drive the real SCCP rewrite from independent signed-integer spec vectors.
//! This example is a test adapter, not a second implementation of arithmetic.

use molt_ir::FunctionReturnAbi;
use molt_passes::tir::ops::{AttrDict, AttrValue};
use molt_passes::tir::passes::sccp;
use molt_passes::tir::{Dialect, OpCode, Terminator, TirFunction, TirOp, TirType, ValueId};
use std::io;

fn op(opcode: OpCode, result: u32, operands: Vec<ValueId>, attrs: AttrDict) -> TirOp {
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode,
        operands,
        results: vec![ValueId(result)],
        attrs,
        source_span: None,
    }
}

fn constant(result: u32, value: i64) -> TirOp {
    op(
        OpCode::ConstInt,
        result,
        vec![],
        AttrDict::from_iter([("value".into(), AttrValue::Int(value))]),
    )
}

fn run_case(a: i64, b: i64) -> [Option<i64>; 2] {
    let mut func = TirFunction::new("divmod".into(), vec![], TirType::None, FunctionReturnAbi::Void);
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops = vec![
        constant(0, a),
        constant(1, b),
        op(
            OpCode::FloorDiv,
            2,
            vec![ValueId(0), ValueId(1)],
            AttrDict::default(),
        ),
        op(
            OpCode::Mod,
            3,
            vec![ValueId(0), ValueId(1)],
            AttrDict::default(),
        ),
    ];
    entry.terminator = Terminator::Return { values: vec![] };
    func.next_value = 4;
    sccp::run(&mut func);

    let ops = &func.blocks[&func.entry_block].ops;
    [(2, OpCode::FloorDiv), (3, OpCode::Mod)].map(|(result, original)| {
        let after = ops
            .iter()
            .find(|op| op.results == [ValueId(result)])
            .unwrap();
        match (after.opcode, after.attrs.get("value")) {
            (OpCode::ConstInt, Some(AttrValue::Int(value))) => Some(*value),
            (opcode, None) if opcode == original => {
                assert_eq!(after.operands, [ValueId(0), ValueId(1)]);
                None
            }
            _ => panic!("unexpected SCCP result for {a}, {b}: {after:?}"),
        }
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let inputs: Vec<(i64, i64)> = serde_json::from_reader(io::stdin().lock())?;
    let results: Vec<_> = inputs.into_iter().map(|(a, b)| run_case(a, b)).collect();
    serde_json::to_writer(io::stdout().lock(), &results)?;
    Ok(())
}
