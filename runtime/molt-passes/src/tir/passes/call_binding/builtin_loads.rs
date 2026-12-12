use super::super::value_identity::{
    build_forwarding_map, forwarded_python_value_source, resolve_copy,
};
use super::{TirOp, ValueId, binding_observation, call_observation};
use molt_ir::OpKind;
use molt_ir::python_builtin_callables_generated::{
    GeneratedBuiltinDefaultValue as DefaultValue, PositionalLayout, positional_builtin_entry,
};
use molt_ir::tir::function::TirFunction;
use molt_ir::tir::ops::OpCode;
use molt_ir::tir::ssa::BuiltinValue;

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
    let mut changed = false;
    let mut next = function.next_value;
    for block in function.blocks_mut() {
        let mut insertions = Vec::new();
        for index in 0..block.ops.len() {
            let op = &block.ops[index];
            let candidate = || {
                if op.opcode != OpCode::Call
                    || op.origin != Some(OpKind::CallFunc)
                    || op.simple_ir_var().is_some()
                    || op.results.len() != 1
                {
                    return None;
                }
                let (callee, arguments) = op.operands.split_first()?;
                let source = |value| resolve_copy(&forwarding, value).0 as usize;
                let root = source(*callee);
                let (identity, _) = identities[root]?;
                let (runtime, layout) = positional_builtin_entry(identity, arguments.len())?;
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
                    return None;
                }
                Some((root, runtime, layout))
            };
            let mut cursor = next;
            let mut fresh = || {
                let id = ValueId(cursor);
                cursor += 1;
                id
            };
            let rewrite = candidate().and_then(|(root, runtime, layout)| {
                if !layout.packed && layout.defaults.is_empty() {
                    return Some((root, runtime, None));
                }
                let collected = physical_arguments(&block.ops, index, layout, &mut fresh)?;
                Some((root, runtime, Some(collected)))
            });
            // The same value can be both callee and tuple member. Mark
            // every retained operand before replacing the argument vector.
            for operand in &op.operands[usize::from(rewrite.is_some())..] {
                if let Some((_, uses)) = &mut identities[operand.0 as usize] {
                    *uses = Uses::NeedsObject;
                }
            }
            if let Some((root, runtime, collection)) = rewrite {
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
                op.opcode = OpCode::CallRuntime;
                op.origin = None;
                op.runtime = Some(runtime);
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
