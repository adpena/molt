use super::super::value_identity::{
    build_forwarding_map, forwarded_python_value_source, resolve_copy,
};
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
    for block in function.blocks_mut() {
        for op in &mut block.ops {
            if op.opcode == OpCode::Call
                && op.origin == Some(OpKind::CallFunc)
                && op.simple_ir_var().is_none()
                && op.results.len() == 1
                && let Some((callee, arguments)) = op.operands.split_first()
                && let Some((identity, uses)) =
                    &mut identities[resolve_copy(&forwarding, *callee).0 as usize]
                // The canonical callable is permanent. A borrowing ABI can
                // retire one remaining argument at its last use. Multiple
                // transferred values need the call's ordered stack teardown.
                && (op.argument_custody().is_none() || arguments.len() <= 1)
                && let Some(runtime) = positional_builtin_entry(*identity, arguments.len())
            {
                if *uses == Uses::None {
                    *uses = Uses::BoundCalls;
                }
                op.clear_argument_custody();
                op.set_runtime_candidate(None);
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
