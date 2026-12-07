use super::*;
use crate::tir::blocks::{BlockId, LoopRole, Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::ops::{AttrDict, AttrValue, OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::{TirValue, ValueId};
use std::f64::consts::PI;

/// Helper: build a simple function with one block containing the given ops.
fn single_block_func(ops: Vec<TirOp>, next_value: u32) -> TirFunction {
    let entry_id = BlockId(0);
    let block = TirBlock {
        id: entry_id,
        args: vec![],
        ops,
        terminator: Terminator::Return { values: vec![] },
    };
    let mut blocks = HashMap::default();
    blocks.insert(entry_id, block);
    {
        let mut function = TirFunction::new(
            "test".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        function.param_names = vec![];
        function.replace_blocks(blocks.into_values());
        function.entry_block = entry_id;
        function.next_value = next_value;
        function.next_block = 1;
        function.value_types = HashMap::default();
        function
    }
}

fn make_op(
    opcode: OpCode,
    operands: Vec<ValueId>,
    results: Vec<ValueId>,
    attrs: AttrDict,
) -> TirOp {
    TirOp::new(opcode, operands, results).with_attrs(attrs)
}

fn int_attr(val: i64) -> AttrDict {
    let mut m = AttrDict::default();
    m.insert("value".into(), AttrValue::Int(val));
    m
}

fn float_attr(val: f64) -> AttrDict {
    let mut m = AttrDict::default();
    m.insert("f_value".into(), AttrValue::Float(val));
    m
}

fn str_attr(val: &str) -> AttrDict {
    let mut m = AttrDict::default();
    m.insert("s_value".into(), AttrValue::Str(val.into()));
    m
}

mod proven;
mod result_attrs;
mod result_builtins_iterators;
mod result_containers;
mod result_integer_bits;
mod result_scalars;
mod solver_cfg;
mod solver_loops;
