use molt_ir::OpKind;
use molt_ir::python_builtin_callables_generated::positional_builtin_entry;
use molt_ir::tir::function::TirFunction;
use molt_ir::tir::ops::OpCode;
use molt_ir::tir::ssa::BuiltinValue;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Uses {
    None,
    BoundCalls,
    NeedsObject,
}

/// Bind borrowing positional calls through exact SSA results of proved loads.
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
    let mut changed = false;
    for block in function.blocks_mut() {
        for op in &mut block.ops {
            if op.opcode == OpCode::Call
                && op.origin == Some(OpKind::CallFunc)
                && op.argument_custody().is_none()
                && op.simple_ir_var().is_none()
                && op.results.len() == 1
                && let Some((callee, arguments)) = op.operands.split_first()
                && let Some((identity, uses)) = &mut identities[callee.0 as usize]
                && let Some(runtime) = positional_builtin_entry(*identity, arguments.len())
            {
                if *uses == Uses::None {
                    *uses = Uses::BoundCalls;
                }
                op.opcode = OpCode::CallRuntime;
                op.origin = None;
                op.runtime = Some(runtime);
                op.operands.remove(0);
                changed = true;
            }
            // The same value can be both the callee and an argument.
            for operand in &op.operands {
                if let Some((_, uses)) = &mut identities[operand.0 as usize] {
                    *uses = Uses::NeedsObject;
                }
            }
        }
        block.terminator.for_each_value(|operand| {
            if let Some((_, uses)) = &mut identities[operand.0 as usize] {
                *uses = Uses::NeedsObject;
            }
        });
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
