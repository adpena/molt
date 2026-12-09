//! Copy Propagation Pass for TIR.
//!
//! Eliminates redundant `Copy` operations by replacing uses of the copy
//! result with the original source value.  This is a critical deforestation
//! enabler: frontend desugaring, TIR lifting, and other passes produce
//! chains of `a = Copy(b); c = Copy(a)` that waste register pressure and
//! create unnecessary SSA values.
//!
//! After copy propagation, `c` directly references `b`, and the intermediate
//! `a` becomes dead and is retired by this pass.
//!
//! Safety conditions:
//! 1. The Copy must have exactly one operand and one result.
//! 2. The shared value-identity authority must prove an unchanged operand;
//!    only an explicit provenance-attribute set may accompany it.
//! 3. Block arguments are never replaced (they represent phi merges).

use molt_ir::deterministic_hash::HashSet;

use super::PassStats;
use super::value_identity::{build_forwarding_map, resolve_copy};
use crate::tir::function::TirFunction;
use crate::tir::ops::{AttrValue, TirOp};
use crate::tir::values::ValueId;

/// A value-identity proof plus a closed metadata transport contract. Authored
/// provenance does not make an operation impure, but unknown attributes do not
/// become permission to erase it. Mutable-slot transport, owned bindings,
/// runtime/context metadata and asynchronous observations stay intact.
fn removable_copy_source(op: &TirOp) -> Option<ValueId> {
    let source = super::value_identity::copy_value_source(op)?;
    if op.operands.len() != 1
        || op.operand_custody(0) != crate::ir::ParameterCustody::Borrowed
        || !op.origin.is_none_or(|kind| {
            matches!(
                kind,
                molt_ir::OpKind::Copy
                    | molt_ir::OpKind::CopyVar
                    | molt_ir::OpKind::LoadVar
                    | molt_ir::OpKind::IdentityAlias
            )
        })
    {
        return None;
    }
    if op.simple_ir_var().is_some()
        || op.simple_ir_result_names().len() > 1
        || op.name_id().is_some()
        || op.has_definition_facts()
        || op.exact_result_proof().is_some()
        || !op.flags().is_empty()
        || op.has_routing()
        || op.exception_frame_metadata() != Default::default()
    {
        return None;
    }
    for (key, value) in &op.attrs {
        let provenance = matches!(
            (key.as_str(), value),
            (crate::tir::ops::SOURCE_FILE_ATTR, AttrValue::Str(_),)
                | (
                    crate::tir::ops::SOURCE_LINE_ATTR
                        | crate::tir::ops::SOURCE_COL_ATTR
                        | crate::tir::ops::SOURCE_END_COL_ATTR
                        | crate::tir::ops::SOURCE_OP_INDEX_ATTR,
                    AttrValue::Int(_),
                )
        );
        if !provenance {
            return None;
        }
    }
    Some(source)
}

/// Replace uses of removable copies with their canonical sources, then retire unused copies.
pub fn run(func: &mut TirFunction) -> PassStats {
    let mut stats = PassStats {
        name: "copy_prop",
        ..Default::default()
    };

    let copy_map = build_forwarding_map(func, removable_copy_source);
    if copy_map.is_empty() {
        return stats;
    }

    let mut substitute = |value: &mut ValueId| {
        let root = resolve_copy(&copy_map, *value);
        if root != *value {
            *value = root;
            stats.values_changed += 1;
        }
    };
    for block in func.blocks_mut() {
        for op in &mut block.ops {
            op.operands.iter_mut().for_each(&mut substitute);
        }
        block.terminator.for_each_value_mut(&mut substitute);
    }

    // Retire only copies whose exact SSA result no longer has a use.
    let mut used = HashSet::default();
    for block in func.blocks() {
        for op in &block.ops {
            used.extend(op.operands.iter().copied());
        }
        block.terminator.for_each_value(|value| {
            used.insert(value);
        });
    }
    for block in func.blocks_mut() {
        let before = block.ops.len();
        block
            .ops
            .retain(|op| removable_copy_source(op).is_none() || used.contains(&op.results[0]));
        stats.ops_removed += before - block.ops.len();
    }
    stats
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::blocks::Terminator;
    use crate::tir::function::TirFunction;
    use crate::tir::ops::{AttrDict, AttrValue, OpCode, TirOp};
    use crate::tir::types::TirType;
    use crate::tir::values::ValueId;

    fn make_op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
        TirOp::new(opcode, operands, results)
    }

    // -----------------------------------------------------------------------
    // Test 1: simple copy chain a→b→c collapses to a→c
    // -----------------------------------------------------------------------
    #[test]
    fn simple_copy_chain() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::I64,
            molt_ir::FunctionReturnAbi::Value,
        );
        let a = func.fresh_value();
        let b = func.fresh_value();
        let c = func.fresh_value();

        let entry = func.block_mut(func.entry_block);
        entry.ops.push(
            make_op(OpCode::ConstInt, vec![], vec![a]).with_attrs(AttrDict::from_iter([(
                "value".into(),
                molt_ir::tir::ops::AttrValue::Int(14),
            )])),
        );
        entry.ops.push(make_op(OpCode::Copy, vec![a], vec![b]));
        entry.ops.push(make_op(OpCode::Copy, vec![b], vec![c]));
        entry.terminator = Terminator::Return { values: vec![c] };

        let stats = run(&mut func);
        assert!(stats.values_changed > 0);

        // The return should reference `a` directly, not `c`.
        match &func.block(func.entry_block).terminator {
            Terminator::Return { values } => assert_eq!(values[0], a),
            _ => panic!("expected Return"),
        }
    }

    // -----------------------------------------------------------------------
    // Test 2: copy with attrs (fused, origin) is NOT propagated
    // -----------------------------------------------------------------------
    #[test]
    fn attributed_copy_not_propagated() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::I64,
            molt_ir::FunctionReturnAbi::Value,
        );
        let a = func.fresh_value();
        let b = func.fresh_value();

        let entry = func.block_mut(func.entry_block);
        entry.ops.push(
            make_op(OpCode::ConstInt, vec![], vec![a]).with_attrs(AttrDict::from_iter([(
                "value".into(),
                molt_ir::tir::ops::AttrValue::Int(15),
            )])),
        );
        // Copy with a fused attribute — must NOT be propagated.
        entry
            .ops
            .push(TirOp::new(OpCode::Copy, vec![a], vec![b]).with_attrs({
                let mut m = AttrDict::default();
                m.insert("fused".into(), AttrValue::Str("sum".into()));
                m
            }));
        entry.terminator = Terminator::Return { values: vec![b] };

        let stats = run(&mut func);
        assert_eq!(stats.values_changed, 0);

        // The return should still reference `b`, not `a`.
        match &func.block(func.entry_block).terminator {
            Terminator::Return { values } => assert_eq!(values[0], b),
            _ => panic!("expected Return"),
        }
    }

    // -----------------------------------------------------------------------
    // Test 3: operand replacement in non-Copy ops
    // -----------------------------------------------------------------------
    #[test]
    fn operand_replacement() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![TirType::I64],
            TirType::I64,
            molt_ir::FunctionReturnAbi::Value,
        );
        let param = ValueId(0);
        let copy_val = func.fresh_value();
        let add_result = func.fresh_value();

        let entry = func.block_mut(func.entry_block);
        entry
            .ops
            .push(make_op(OpCode::Copy, vec![param], vec![copy_val]));
        entry.ops.push(make_op(
            OpCode::Add,
            vec![copy_val, copy_val],
            vec![add_result],
        ));
        entry.terminator = Terminator::Return {
            values: vec![add_result],
        };

        let stats = run(&mut func);
        // Both operands of Add should now reference `param`.
        assert!(stats.values_changed >= 2);

        let add_op = func
            .block(func.entry_block)
            .ops
            .iter()
            .find(|op| op.opcode == OpCode::Add)
            .unwrap();
        assert_eq!(add_op.operands[0], param);
        assert_eq!(add_op.operands[1], param);
    }

    // -----------------------------------------------------------------------
    // Test 4: no copies → no changes
    // -----------------------------------------------------------------------
    #[test]
    fn no_copies_no_changes() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::I64,
            molt_ir::FunctionReturnAbi::Value,
        );
        let a = func.fresh_value();

        let entry = func.block_mut(func.entry_block);
        entry.ops.push(
            make_op(OpCode::ConstInt, vec![], vec![a]).with_attrs(AttrDict::from_iter([(
                "value".into(),
                molt_ir::tir::ops::AttrValue::Int(16),
            )])),
        );
        entry.terminator = Terminator::Return { values: vec![a] };

        let stats = run(&mut func);
        assert_eq!(stats.values_changed, 0);
    }
}

#[cfg(test)]
mod final_projection_tests {
    use super::*;
    use crate::tir::blocks::Terminator;
    use crate::tir::ops::{AttrDict, OpCode};
    use crate::tir::types::TirType;

    fn function_with_copy(origin: Option<molt_ir::OpKind>, attrs: AttrDict) -> TirFunction {
        let mut function = TirFunction::new(
            "copy_projection".into(),
            vec![TirType::DynBox],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let result = function.fresh_value();
        let entry = function.block_mut(function.entry_block);
        entry.ops.push(
            TirOp::new(OpCode::Copy, vec![ValueId(0)], vec![result])
                .with_origin(origin)
                .with_attrs(attrs)
                .with_span((10, 20)),
        );
        entry.terminator = Terminator::Return {
            values: vec![result],
        };
        function
    }

    #[test]
    fn provenance_copy_folds_to_exact_ssa_source() {
        for kind in [
            molt_ir::OpKind::Copy,
            molt_ir::OpKind::CopyVar,
            molt_ir::OpKind::LoadVar,
            molt_ir::OpKind::IdentityAlias,
        ] {
            let mut function = function_with_copy(
                Some(kind),
                AttrDict::from_iter([
                    ("_source_line".into(), AttrValue::Int(7)),
                    ("_source_op_idx".into(), AttrValue::Int(41)),
                ]),
            );
            let name = function.intern_name("authored");
            function.block_mut(function.entry_block).ops[0].set_simple_ir_out(Some(name));
            run(&mut function);
            let entry = function.block(function.entry_block);
            assert!(entry.ops.is_empty(), "{kind}");
            assert!(
                matches!(&entry.terminator, Terminator::Return { values } if values == &[ValueId(0)])
            );
        }
    }

    #[test]
    fn mutable_owned_observable_and_unknown_copies_are_not_erased() {
        let mut local = function_with_copy(None, AttrDict::default());
        let name = local.intern_name("mutable_slot");
        local.block_mut(local.entry_block).ops[0]
            .set_simple_ir_var(Some(molt_ir::tir::ops::SimpleIrVar::new(name, None)));
        let before = local.clone();
        assert_eq!(run(&mut local).total_changes(), 0);
        assert_eq!(local, before);
        for origin in [molt_ir::OpKind::StoreVar, molt_ir::OpKind::BindingAlias] {
            let mut function = function_with_copy(Some(origin), AttrDict::default());
            let name = function.intern_name("visible");
            function.block_mut(function.entry_block).ops[0].set_simple_ir_out(Some(name));
            let before = function.clone();
            assert_eq!(run(&mut function).total_changes(), 0, "{origin:?}");
            assert_eq!(function, before, "{origin:?}");
        }
        let mut unknown = function_with_copy(
            None,
            AttrDict::from_iter([("fused".into(), AttrValue::Str("observable".into()))]),
        );
        let before = unknown.clone();
        assert_eq!(run(&mut unknown).total_changes(), 0);
        assert_eq!(unknown, before);
        for flag in [
            molt_ir::tir::op_flags::TirOpFlag::BoundLocal,
            molt_ir::tir::op_flags::TirOpFlag::PassesExecutionContext,
        ] {
            let mut function = function_with_copy(None, AttrDict::default());
            function.block_mut(function.entry_block).ops[0].set_flag(flag, true);
            let before = function.clone();
            assert_eq!(run(&mut function).total_changes(), 0, "{flag:?}");
            assert_eq!(function, before, "{flag:?}");
        }
        let mut function = function_with_copy(None, AttrDict::default());
        function.block_mut(function.entry_block).ops[0].set_exception_frame_metadata(
            molt_ir::tir::ops::ExceptionFrameMetadata {
                async_work_poll: true,
                ..Default::default()
            },
        );
        let before = function.clone();
        assert_eq!(run(&mut function).total_changes(), 0);
        assert_eq!(function, before);
        let mut function = function_with_copy(None, AttrDict::default());
        let name = function.intern_name("must_run");
        function.block_mut(function.entry_block).ops[0].set_routing(
            molt_ir::tir::op_routing::OpRouting {
                runtime_symbol: Some(name),
                ..Default::default()
            },
        );
        let before = function.clone();
        assert_eq!(run(&mut function).total_changes(), 0);
        assert_eq!(function, before);
        let mut function = function_with_copy(None, AttrDict::default());
        function.block_mut(function.entry_block).ops[0]
            .set_argument_custody(&[crate::ir::ParameterCustody::Transferred]);
        let before = function.clone();
        assert_eq!(run(&mut function).total_changes(), 0);
        assert_eq!(function, before);
    }
}
