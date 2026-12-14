use super::super::value_identity::{
    build_forwarding_map, forwarded_python_value_source, resolve_copy,
};
use super::{TirOp, ValueId, binding_observation, call_observation};
use molt_ir::OpKind;
use molt_ir::python_builtin_callables_generated::{
    ClassOperand, ClassOverload, GeneratedBuiltinDefaultValue as DefaultValue, PositionalLayout,
    builtin_class_signature, positional_builtin_entry,
};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::decline::{BindDecline, BindRefusal, Decline, DeclineSite};
use molt_ir::tir::function::TirFunction;
use molt_ir::tir::ops::OpCode;
use molt_ir::tir::ssa::BuiltinValue;

/// How one proven call site binds.
#[derive(Clone, Copy)]
enum Target {
    /// A function's boxed runtime entry and its positional layout.
    Function(RuntimeFn, PositionalLayout),
    /// A builtin class's operation for the call's exact arity.
    Class(&'static ClassOverload),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Uses {
    None,
    BoundCalls,
    NeedsObject,
}

/// Collect only the surplus arguments and materialize the ABI's omitted
/// keyword-only slots. Allocating defaults need their own exception edges.
fn physical_arguments(
    ops: &[TirOp],
    index: usize,
    layout: PositionalLayout,
    mut fresh: impl FnMut() -> ValueId,
) -> Option<(Vec<TirOp>, Vec<ValueId>)> {
    let call = &ops[index];
    let (fixed, surplus) = call.operands[1..].split_at(layout.fixed);
    let mut arguments = fixed.to_vec();
    let mut before = Vec::new();
    if layout.packed {
        let check = call_observation(ops, index)?;
        let tuple = fresh();
        let mut build = TirOp::new(OpCode::BuildTuple, surplus.to_vec(), vec![tuple]);
        build.inherit_source_from(call);
        before.push(build);
        before.push(binding_observation(check));
        arguments.push(tuple);
    }
    for &default in layout.defaults {
        let id = fresh();
        let mut value = match default {
            DefaultValue::Missing => {
                TirOp::new(OpCode::Copy, vec![], vec![id]).with_origin(OpKind::Missing)
            }
            DefaultValue::None => TirOp::new(OpCode::ConstNone, vec![], vec![id]),
            DefaultValue::Bool(flag) => TirOp::const_bool(flag, id),
            DefaultValue::Str(_) | DefaultValue::Int(_) | DefaultValue::EmptyTuple => return None,
        };
        value.inherit_source_from(call);
        before.push(value);
        arguments.push(id);
    }
    Some((before, arguments))
}

/// The canonical operands of a class overload. An argument the overload
/// converts through `operator.index` and no `const_int` produces is
/// converted here, in operand order, after every argument was evaluated,
/// each conversion followed by a copy of the call's exception check: the
/// operation's operands are exact ints by construction, the contract its
/// consumers (`range_devirt`) read. Constants materialize before the call.
fn class_operands(
    ops: &[TirOp],
    index: usize,
    overload: &ClassOverload,
    exact: &[bool],
    mut fresh: impl FnMut() -> ValueId,
) -> Option<(Vec<TirOp>, Vec<ValueId>)> {
    let call = &ops[index];
    let arguments = &call.operands[1..];
    let mut before = Vec::new();
    let mut operands = Vec::with_capacity(overload.operands.len());
    for operand in overload.operands {
        let (value, check) = match *operand {
            ClassOperand::Argument {
                position,
                index: convert,
            } => {
                let argument = *arguments.get(position)?;
                if !convert || exact[argument.0 as usize] {
                    operands.push(argument);
                    continue;
                }
                let converted = fresh();
                let op = TirOp::new(OpCode::Copy, vec![argument], vec![converted])
                    .with_origin(OpKind::OperatorIndex);
                (op, Some(call_observation(ops, index)?))
            }
            ClassOperand::Int(value) => (TirOp::const_int(value, fresh()), None),
            ClassOperand::None => (TirOp::new(OpCode::ConstNone, vec![], vec![fresh()]), None),
        };
        let mut value = value;
        value.inherit_source_from(call);
        operands.push(value.results[0]);
        before.push(value);
        if let Some(check) = check {
            before.push(binding_observation(check));
        }
    }
    Some((before, operands))
}

/// Bind positional calls through proved loads and their SSA aliases.
/// A load can disappear only when every use became a direct call. Keep the
/// published object for argument transfers, escapes and control-flow edges.
pub(crate) fn bind_builtin_load_calls(function: &mut TirFunction, values: &[BuiltinValue]) {
    if values.is_empty() {
        return;
    }
    let mut identities = vec![None; function.next_value as usize];
    for &BuiltinValue { value, identity } in values {
        identities[value.0 as usize] = Some((identity, Uses::None));
    }
    // Home publications and captures forward the object, but may have
    // effects and independent custody. Resolve only the call target. The
    // original operands below still retain the producer for every alias.
    let forwarding = build_forwarding_map(function, forwarded_python_value_source);
    // A `const_int` result is an exact int: `operator.index` returns it.
    let mut exact = vec![false; function.next_value as usize];
    for op in function.blocks().flat_map(|block| &block.ops) {
        if op.opcode == OpCode::ConstInt {
            for result in &op.results {
                exact[result.0 as usize] = true;
            }
        }
    }
    let mut changed = false;
    let mut declines = Vec::new();
    let mut next = function.next_value;
    for block in function.blocks_mut() {
        let mut insertions = Vec::new();
        for index in 0..block.ops.len() {
            let op = &block.ops[index];
            // `Err(None)`: no proven builtin is called here. `Err(Some(..))`:
            // one is, and the binder declines it for that reason.
            let candidate = || {
                if op.opcode != OpCode::Call || op.origin != Some(OpKind::CallFunc) {
                    return Err(None);
                }
                let (callee, arguments) = op.operands.split_first().ok_or(None)?;
                let source = |value| resolve_copy(&forwarding, value).0 as usize;
                let root = source(*callee);
                let (identity, _) = identities[root].ok_or(None)?;
                let refuse = |reason| Some((identity, reason));
                if op.simple_ir_var().is_some() {
                    return Err(refuse(BindRefusal::NamedResult));
                }
                if op.results.len() != 1 {
                    return Err(refuse(BindRefusal::ResultCount));
                }
                let target = match positional_builtin_entry(identity, arguments.len()) {
                    Some((runtime, layout)) => Target::Function(runtime, layout),
                    // Another arity stays the class call, which raises
                    // CPython's arity error at run time.
                    None => Target::Class(
                        builtin_class_signature(identity)
                            .and_then(|signature| signature.overload(arguments.len()))
                            .ok_or_else(|| {
                                refuse(BindRefusal::Arity {
                                    arguments: u8::try_from(arguments.len()).unwrap_or(u8::MAX),
                                })
                            })?,
                    ),
                };
                // Published builtin objects are permanent. A borrowing entry
                // can retire one other value at its last use. Multiple mortal
                // transfers require the original ordered call-stack teardown.
                if op.argument_custody().is_some()
                    && arguments
                        .iter()
                        .filter(|value| identities[source(**value)].is_none())
                        .nth(1)
                        .is_some()
                {
                    return Err(refuse(BindRefusal::MortalTransfers));
                }
                Ok((root, identity, target))
            };
            let mut cursor = next;
            let mut fresh = || {
                let id = ValueId(cursor);
                cursor += 1;
                id
            };
            let decided = candidate().and_then(|(root, identity, target)| match target {
                Target::Function(_, layout) if !layout.packed && layout.defaults.is_empty() => {
                    Ok((root, target, None))
                }
                Target::Function(_, layout) => {
                    let collected = physical_arguments(&block.ops, index, layout, &mut fresh)
                        .ok_or(Some((identity, BindRefusal::LayoutArguments)))?;
                    Ok((root, target, Some(collected)))
                }
                Target::Class(overload) => {
                    let collected = class_operands(&block.ops, index, overload, &exact, &mut fresh)
                        .ok_or(Some((identity, BindRefusal::ClassOperands)))?;
                    Ok((root, target, Some(collected)))
                }
            });
            let rewrite = match decided {
                Ok(rewrite) => Some(rewrite),
                Err(refusal) => {
                    if let Some((callee, reason)) = refusal {
                        declines.push(BindDecline {
                            site: DeclineSite::of(op),
                            callee,
                            reason,
                        });
                    }
                    None
                }
            };
            // The same value can be both callee and tuple member. Mark
            // every retained operand before replacing the argument vector.
            for operand in &op.operands[usize::from(rewrite.is_some())..] {
                if let Some((_, uses)) = &mut identities[operand.0 as usize] {
                    *uses = Uses::NeedsObject;
                }
            }
            if let Some((root, target, collection)) = rewrite {
                if let Some((_, uses @ Uses::None)) = &mut identities[root] {
                    *uses = Uses::BoundCalls;
                }
                let op = &mut block.ops[index];
                if let Some((before, operands)) = collection {
                    next = cursor;
                    insertions.push((index, before));
                    op.operands = operands;
                } else {
                    op.operands.remove(0);
                }
                op.clear_argument_custody();
                op.set_runtime_candidate(None);
                match target {
                    Target::Function(runtime, _) => {
                        op.opcode = OpCode::CallRuntime;
                        op.origin = None;
                        op.runtime = Some(runtime);
                    }
                    // The operation's own form (`builtin_call_view`): its
                    // consumers recognize the kind, not a runtime entry.
                    Target::Class(overload) => {
                        op.opcode = OpCode::CallBuiltin;
                        op.origin = Some(overload.operation);
                        op.runtime = None;
                        op.set_name(None);
                    }
                }
                changed = true;
            }
        }
        for (index, before) in insertions.into_iter().rev() {
            block.ops.splice(index..index, before);
        }
        block.terminator.for_each_value(|operand| {
            if let Some((_, uses)) = &mut identities[operand.0 as usize] {
                *uses = Uses::NeedsObject;
            }
        });
    }
    function.next_value = next;
    for decline in declines {
        function.declines.record(Decline::Bind(decline));
    }
    if changed {
        for block in function.blocks_mut() {
            block.ops.retain(|op| {
                let [id] = op.results.as_slice() else {
                    return true;
                };
                op.opcode != OpCode::ModuleGetGlobal
                    || !matches!(identities[id.0 as usize], Some((_, Uses::BoundCalls)))
            });
        }
    }
}
