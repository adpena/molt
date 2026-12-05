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

use crate::tir::passes::check_exception_elim::classify::RaiseFacts;
use crate::tir::passes::exception_observation::{
    PostOperationObservation, post_operation_observation,
};

/// How many operations after the call, up to and including its exception
/// observation, each call arm copies. The expansion puts the bound call and
/// the original call on disjoint paths into one join. An observation left in
/// the join would serve two calls across a merge, which the observation
/// walker refuses (`exception_observation::post_operation_observation`), so
/// async-work coverage would no longer hold. Each arm instead keeps its own
/// copy of the observation, as block cloning copies a call with its check.
pub(super) fn observation_prefix(
    func: &TirFunction,
    block: BlockId,
    index: usize,
) -> Result<usize, ObservationShape> {
    let predecessors = crate::tir::dominators::build_pred_map(func);
    let raise = RaiseFacts::of(func);
    let Some(observation) = post_operation_observation(func, block, index, &predecessors, &raise)
    else {
        return Ok(0);
    };
    let PostOperationObservation::Check(observed_block, observed_index) = observation else {
        return Err(ObservationShape::DeferredFinally);
    };
    if observed_block != block {
        return Err(ObservationShape::LaterBlock);
    }
    let ops = &func.blocks[&block].ops;
    let result = ops[index].results[0];
    // A copied operation may neither define a value (two definitions) nor
    // read the call's result (each arm holds its own result until the join).
    if ops[index + 1..=observed_index]
        .iter()
        .any(|op| !op.results.is_empty() || op.operands.contains(&result))
    {
        return Err(ObservationShape::DefinesOrReadsResult);
    }
    Ok(observed_index - index)
}

/// Why a captured call's observation cannot be copied into both arms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ObservationShape {
    /// The observation is a deferred `finally` observer, not a check.
    DeferredFinally,
    /// The observation lies past the call's block.
    LaterBlock,
    /// An operation before the observation defines a value or reads the
    /// call's result.
    DefinesOrReadsResult,
}

impl ObservationShape {
    pub(super) fn describe(self) -> &'static str {
        match self {
            Self::DeferredFinally => "its exception observation is a deferred finally observer",
            Self::LaterBlock => "its exception observation lies past the call's block",
            Self::DefinesOrReadsResult => {
                "an operation before its exception observation defines a value or reads the result"
            }
        }
    }
}

/// `observed`: the length `observation_prefix` admitted.
pub(super) fn expand(
    func: &mut TirFunction,
    block: BlockId,
    index: usize,
    target: FunctionId,
    sources: &[ParameterSource],
    parameter_custody: &[ParameterCustody],
    observed: usize,
) {
    let ops = &mut func.blocks.get_mut(&block).expect("selected block").ops;
    let mut rest = ops.split_off(index + 1);
    let observation: Vec<TirOp> = rest.drain(..observed).collect();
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
    direct.ops.extend(observation.iter().cloned());
    direct.terminator = branch(join, vec![direct_value]);
    let mut slow_ops = vec![slow_call];
    slow_ops.extend(observation);
    func.blocks.insert(
        slow,
        TirBlock {
            id: slow,
            args: vec![],
            ops: slow_ops,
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
