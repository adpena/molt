use molt_ir::OpKind;
use molt_ir::python_builtin_callables_generated::positional_builtin_entry;
use molt_ir::tir::function::TirFunction;
use molt_ir::tir::ops::OpCode;
use molt_ir::tir::ssa::BuiltinValue;

/// Bind borrowing positional calls through exact SSA results of proved loads.
/// The load, argument values, result and authored observation edges stay in
/// place. Source calls that transfer inputs need their existing custody path.
pub(crate) fn bind_builtin_load_calls(function: &mut TirFunction, values: &[BuiltinValue]) {
    if values.is_empty() {
        return;
    }
    let mut identities = vec![None; function.next_value as usize];
    for &BuiltinValue { value, identity } in values {
        identities[value.0 as usize] = Some(identity);
    }
    for op in function.blocks_mut().flat_map(|block| &mut block.ops) {
        if op.opcode != OpCode::Call
            || op.origin != Some(OpKind::CallFunc)
            || op.argument_custody().is_some()
            || op.simple_ir_var().is_some()
            || op.results.len() != 1
        {
            continue;
        }
        let Some((callee, arguments)) = op.operands.split_first() else {
            continue;
        };
        let Some(runtime) = identities[callee.0 as usize]
            .and_then(|identity| positional_builtin_entry(identity, arguments.len()))
        else {
            continue;
        };
        op.opcode = OpCode::CallRuntime;
        op.runtime = Some(runtime);
        op.operands.remove(0);
    }
}
