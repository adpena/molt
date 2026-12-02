//! Bind a captured Python function using its current default objects. Each
//! probe is callback-free. If it cannot supply a parameter, the original call
//! receives its original arguments and reports errors through its original edge.

use molt_ir::call_binding::ParameterSource;
use molt_ir::ir::ParameterCustody;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::blocks::{BlockId, Terminator, TirBlock};
use molt_ir::tir::function::TirFunction;
use molt_ir::tir::ops::{AttrValue, OpCode, TirOp};
use molt_ir::tir::types::TirType;
use molt_ir::tir::values::TirValue;
use molt_ir::{FunctionId, OpKind};

pub(super) fn expand(
    func: &mut TirFunction,
    block: BlockId,
    index: usize,
    target: FunctionId,
    sources: &[ParameterSource],
    parameter_custody: &[ParameterCustody],
) {
    let ops = &mut func.blocks.get_mut(&block).expect("selected block").ops;
    let rest = ops.split_off(index + 1);
    let original = ops.pop().expect("the selected source call");
    let input = original.operands[0];
    let result = original.results[0];
    let slow = func.fresh_block();
    let join = func.fresh_block();
    let mut probe_block = block;
    let mut bound = Vec::with_capacity(sources.len() + 1);
    bound.push(input);
    let make = |opcode, operands, results| {
        let mut op = TirOp::new(opcode, operands, results);
        op.inherit_source_from(&original);
        op
    };
    let continuation = std::mem::replace(
        &mut func.blocks.get_mut(&block).unwrap().terminator,
        Terminator::Unwind,
    );
    func.move_loop_terminator(block, join);
    for source in sources {
        let (runtime, parameter) = match source {
            ParameterSource::Supplied(index) => {
                bound.push(original.operands[index + 1]);
                continue;
            }
            ParameterSource::PositionalDefault(distance) => {
                (RuntimeFn::FunctionPositionalDefaultOrCallable, *distance)
            }
            ParameterSource::KeywordOnlyDefault(index) => {
                (RuntimeFn::FunctionKeywordDefaultOrCallable, *index)
            }
            ParameterSource::VarPositional(_) | ParameterSource::VarKeyword(_) => {
                unreachable!("captured-default admission requires a fixed entry")
            }
        };
        let position = func.fresh_value();
        let value = func.fresh_value();
        let resolved = func.fresh_value();
        let next = func.fresh_block();
        func.value_types.insert(position, TirType::I64);
        func.value_types.insert(value, TirType::DynBox);
        func.value_types.insert(resolved, TirType::Bool);
        let mut position_op = make(OpCode::ConstInt, vec![], vec![position]);
        position_op.attrs.insert(
            "value".into(),
            AttrValue::Int(i64::try_from(parameter).expect("parameter index fits i64")),
        );
        let mut probe = make(OpCode::CallRuntime, vec![input, position], vec![value]);
        probe.runtime = Some(runtime);
        let compare = make(OpCode::IsNot, vec![value, input], vec![resolved]);
        let row = func.blocks.get_mut(&probe_block).unwrap();
        row.ops.extend([position_op, probe, compare]);
        row.terminator = Terminator::CondBranch {
            cond: resolved,
            then_block: next,
            then_args: vec![],
            else_block: slow,
            else_args: vec![],
        };
        func.blocks.insert(
            next,
            TirBlock {
                id: next,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Unwind,
            },
        );
        probe_block = next;
        bound.push(value);
    }
    let branch = |target, args| Terminator::Branch { target, args };
    let direct_value = func.fresh_value();
    let slow_value = func.fresh_value();
    let ty = func
        .value_types
        .get(&result)
        .cloned()
        .unwrap_or(TirType::DynBox);
    func.value_types.insert(direct_value, ty.clone());
    func.value_types.insert(slow_value, ty.clone());
    let mut fast_call = original.clone();
    let callable_custody = original.operand_custody(0);
    let mut custody = vec![callable_custody];
    custody.extend_from_slice(parameter_custody);
    fast_call.origin = Some(OpKind::CallGuarded);
    fast_call.callee = Some(target);
    fast_call.set_proven_target(true);
    fast_call
        .attrs
        .remove(molt_ir::tir::call_targets::RUNTIME_CANDIDATE_ATTR);
    fast_call.set_keyword_names(None);
    fast_call.set_python_signature(None);
    fast_call.operands = bound;
    fast_call.set_argument_custody(&custody);
    fast_call.results = vec![direct_value];
    let mut slow_call = original;
    slow_call.results = vec![slow_value];
    slow_call.set_proven_target(false);
    slow_call.set_python_signature(None);
    let direct = func
        .blocks
        .get_mut(&probe_block)
        .expect("final resolved probe");
    direct.ops.push(fast_call);
    direct.terminator = branch(join, vec![direct_value]);
    func.blocks.insert(
        slow,
        TirBlock {
            id: slow,
            args: vec![],
            ops: vec![slow_call],
            terminator: branch(join, vec![slow_value]),
        },
    );
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![TirValue { id: result, ty }],
            ops: rest,
            terminator: continuation,
        },
    );
}
