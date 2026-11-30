//! Tests for the exception-region ownership analysis and its path-state engine.

use std::collections::BTreeSet;

use super::path_state::{
    AnonymousHandlerDestinations, ExceptionPathState, ExceptionRegionCustody, ExceptionRegionPhase,
    RegionLevel, compute_state_resume_stacks,
};
use super::*;
use crate::tir::analysis::AnalysisId;
use crate::tir::blocks::{BlockId, Terminator, TirBlock};
use crate::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

fn op(opcode: OpCode) -> TirOp {
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode,
        operands: vec![],
        results: vec![],
        attrs: AttrDict::default(),
        source_span: None,
    }
}

fn original(kind: molt_ir::OpKind, results: Vec<ValueId>) -> TirOp {
    let mut op = op(OpCode::Copy);
    op.results = results;
    op.origin = Some(kind);
    op
}

fn try_start(label: i64) -> TirOp {
    let mut op = op(OpCode::TryStart);
    op.attrs.insert("value".into(), AttrValue::Int(label));
    op
}

fn try_end(label: i64) -> TirOp {
    let mut op = op(OpCode::TryEnd);
    op.attrs.insert("value".into(), AttrValue::Int(label));
    op
}

fn check_exception(label: i64) -> TirOp {
    let mut op = op(OpCode::CheckException);
    op.attrs.insert("value".into(), AttrValue::Int(label));
    op.set_exception_edge_kind(crate::tir::op_kinds_generated::ExceptionEdgeKind::Origin);
    op
}

/// `Raise` captures its own Origin; its transport check forwards (Unwind).
fn raise_transport_check(label: i64) -> TirOp {
    let mut op = check_exception(label);
    op.set_exception_edge_kind(crate::tir::op_kinds_generated::ExceptionEdgeKind::Unwind);
    op
}

#[test]
fn exceptional_check_rejects_mixed_origin_and_unwind_predecessors() {
    let mut func = TirFunction::new(
        "mixed_event_source".into(),
        vec![TirType::DynBox, TirType::Bool],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let origin = func.fresh_block();
    let unwind = func.fresh_block();
    let join = func.fresh_block();
    let exit = func.fresh_block();
    let entry_args = &func.blocks[&func.entry_block].args;
    let error = entry_args[0].id;
    let cond = entry_args[1].id;
    func.label_id_map.insert(exit.0, 9);
    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::CondBranch {
        cond,
        then_block: origin,
        then_args: vec![],
        else_block: unwind,
        else_args: vec![],
    };
    let mut fresh_error = op(OpCode::Call);
    fresh_error.results.push(func.fresh_value());
    fresh_error
        .attrs
        .insert("callee".into(), AttrValue::Str("source_operation".into()));
    let mut forwarded = op(OpCode::Raise);
    forwarded.operands.push(error);
    for (block, producer) in [(origin, fresh_error), (unwind, forwarded)] {
        func.blocks.insert(
            block,
            TirBlock {
                id: block,
                args: vec![],
                ops: vec![producer],
                terminator: Terminator::Branch {
                    target: join,
                    args: vec![],
                },
            },
        );
    }
    func.blocks.insert(
        join,
        TirBlock {
            id: join,
            args: vec![],
            ops: vec![check_exception(9)],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        exit,
        TirBlock {
            id: exit,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    let diagnostics = verify_exception_regions(&func).unwrap_err();
    assert!(
        diagnostics.iter().any(
            |diagnostic| diagnostic.kind == ExceptionRegionDiagnosticKind::AmbiguousEventSource
        )
    );
}

#[test]
fn immediate_exception_test_clears_only_its_false_edge() {
    for (intervening_call, checked_true, expect_conflict) in [
        (false, false, false),
        (false, true, true),
        (true, false, true),
    ] {
        let mut func = TirFunction::new(
            "pending_branch".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let yes = func.fresh_block();
        let no = func.fresh_block();
        let exit = func.fresh_block();
        func.label_id_map.insert(exit.0, 9);
        let pending = func.fresh_value();
        let source = || {
            let mut call = op(OpCode::Call);
            call.attrs
                .insert("callee".into(), AttrValue::Str("source_operation".into()));
            call
        };
        let block = func.blocks.get_mut(&func.entry_block).unwrap();
        block.ops.push(source());
        block
            .ops
            .push(TirOp::new(OpCode::ExceptionPending, vec![], vec![pending]));
        if intervening_call {
            block.ops.push(source());
        }
        block.terminator = Terminator::CondBranch {
            cond: pending,
            then_block: yes,
            then_args: vec![],
            else_block: no,
            else_args: vec![],
        };
        for id in [yes, no, exit] {
            func.blocks.insert(
                id,
                TirBlock {
                    id,
                    args: vec![],
                    ops: if id == if checked_true { yes } else { no } {
                        vec![raise_transport_check(9)]
                    } else {
                        vec![]
                    },
                    terminator: Terminator::Return { values: vec![] },
                },
            );
        }
        let diagnostics = verify_exception_regions(&func).err().unwrap_or_default();
        assert_eq!(
            diagnostics
                .iter()
                .any(|d| d.kind == ExceptionRegionDiagnosticKind::AmbiguousEventSource),
            expect_conflict,
            "{diagnostics:?}"
        );
    }
}

fn const_int(result: ValueId, value: i64) -> TirOp {
    let mut op = op(OpCode::ConstInt);
    op.results = vec![result];
    op.attrs.insert("value".into(), AttrValue::Int(value));
    op
}

fn state_yield(state: i64) -> TirOp {
    let mut op = op(OpCode::StateYield);
    op.attrs.insert("value".into(), AttrValue::Int(state));
    op
}

fn state_transition(awaitable: ValueId, pending_state: ValueId) -> TirOp {
    let mut op = op(OpCode::StateTransition);
    op.operands = vec![awaitable, pending_state];
    op
}

fn split_cleanup_function() -> TirFunction {
    let mut func = TirFunction::new(
        "split_cleanup".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let clean = func.fresh_block();
    let handler = func.fresh_block();
    let handler_pop = func.fresh_block();
    func.label_id_map.insert(handler.0, 4);
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![try_start(4)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::Branch {
        target: clean,
        args: vec![],
    };
    func.blocks.insert(
        clean,
        TirBlock {
            id: clean,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
            terminator: Terminator::Branch {
                target: handler_pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_pop,
        TirBlock {
            id: handler_pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func
}

fn ambiguous_depth_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "ambiguous_depth".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let before_try = func.fresh_block();
    let handler = func.fresh_block();
    func.label_id_map.insert(handler.0, 7);
    let cond = func.fresh_value();
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::CondBranch {
        cond,
        then_block: before_try,
        then_args: vec![],
        else_block: handler,
        else_args: vec![],
    };
    func.blocks.insert(
        before_try,
        TirBlock {
            id: before_try,
            args: vec![],
            ops: vec![try_start(7)],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![
                original(molt_ir::OpKind::ExceptionLastPending, vec![exc]),
                original(molt_ir::OpKind::ExceptionPop, vec![]),
            ],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

fn mixed_exception_exit_observer_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "mixed_exception_exit_observer".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let before_try = func.fresh_block();
    let exit_cleanup = func.fresh_block();
    func.label_id_map.insert(exit_cleanup.0, 3);
    let cond = func.fresh_value();
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::CondBranch {
        cond,
        then_block: before_try,
        then_args: vec![],
        else_block: exit_cleanup,
        else_args: vec![],
    };
    func.blocks.insert(
        before_try,
        TirBlock {
            id: before_try,
            args: vec![],
            ops: vec![try_start(3), check_exception(3)],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        exit_cleanup,
        TirBlock {
            id: exit_cleanup,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLast, vec![exc])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

fn mixed_pending_exit_observer_without_pop_function(
    source_kind: molt_ir::OpKind,
    name: &str,
) -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        name.into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let before_try = func.fresh_block();
    let exit_cleanup = func.fresh_block();
    func.label_id_map.insert(exit_cleanup.0, 3);
    let cond = func.fresh_value();
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::CondBranch {
        cond,
        then_block: before_try,
        then_args: vec![],
        else_block: exit_cleanup,
        else_args: vec![],
    };
    func.blocks.insert(
        before_try,
        TirBlock {
            id: before_try,
            args: vec![],
            ops: vec![try_start(3), check_exception(3)],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        exit_cleanup,
        TirBlock {
            id: exit_cleanup,
            args: vec![],
            ops: vec![original(source_kind, vec![exc])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

fn mixed_exception_pending_exit_observer_without_pop_function() -> (TirFunction, ValueId) {
    mixed_pending_exit_observer_without_pop_function(
        molt_ir::OpKind::ExceptionLastPending,
        "mixed_exception_pending_exit_observer_without_pop",
    )
}

fn mixed_finally_pending_exit_observer_without_pop_function() -> (TirFunction, ValueId) {
    mixed_pending_exit_observer_without_pop_function(
        molt_ir::OpKind::ExceptionFinallyPendingObserver,
        "mixed_finally_pending_exit_observer_without_pop",
    )
}

fn same_owner_with_different_outer_prefix_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "same_owner_with_different_outer_prefix".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let direct_inner = func.fresh_block();
    let outer_then_inner = func.fresh_block();
    let handler_merge = func.fresh_block();
    let handler_pop = func.fresh_block();
    func.label_id_map.insert(handler_merge.0, 20);
    let cond = func.fresh_value();
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::CondBranch {
        cond,
        then_block: direct_inner,
        then_args: vec![],
        else_block: outer_then_inner,
        else_args: vec![],
    };
    func.blocks.insert(
        direct_inner,
        TirBlock {
            id: direct_inner,
            args: vec![],
            ops: vec![try_start(20), try_end(20)],
            terminator: Terminator::Branch {
                target: handler_merge,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        outer_then_inner,
        TirBlock {
            id: outer_then_inner,
            args: vec![],
            ops: vec![try_start(10), try_start(20), try_end(20)],
            terminator: Terminator::Branch {
                target: handler_merge,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_merge,
        TirBlock {
            id: handler_merge,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
            terminator: Terminator::Branch {
                target: handler_pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_pop,
        TirBlock {
            id: handler_pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

fn exception_edge_unwinds_to_target_handler_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "exception_edge_unwinds_to_target_handler".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let handler = func.fresh_block();
    let handler_pop = func.fresh_block();
    func.label_id_map.insert(handler.0, 10);
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops =
        vec![try_start(10), try_start(20), check_exception(10)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator =
        Terminator::Return { values: vec![] };
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
            terminator: Terminator::Branch {
                target: handler_pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_pop,
        TirBlock {
            id: handler_pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

fn forced_raise_check_exception_handler_branch_function() -> (TirFunction, ValueId, BlockId) {
    let mut func = TirFunction::new(
        "forced_raise_check_exception_handler_branch".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let handler = func.fresh_block();
    let handler_pop = func.fresh_block();
    func.label_id_map.insert(handler.0, 57);
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops =
        vec![try_start(57), op(OpCode::Raise), raise_transport_check(57)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::Branch {
        target: handler,
        args: vec![],
    };
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
            terminator: Terminator::Branch {
                target: handler_pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_pop,
        TirBlock {
            id: handler_pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc, handler_pop)
}

fn explicit_raise_branch_to_labeled_handler_function() -> (TirFunction, ValueId, BlockId) {
    let mut func = TirFunction::new(
        "explicit_raise_branch_to_labeled_handler".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let handler = func.fresh_block();
    let handler_pop = func.fresh_block();
    func.label_id_map.insert(handler.0, 61);
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops =
        vec![try_start(61), check_exception(61), op(OpCode::Raise)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::Branch {
        target: handler,
        args: vec![],
    };
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
            terminator: Terminator::Branch {
                target: handler_pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_pop,
        TirBlock {
            id: handler_pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc, handler_pop)
}

fn inactive_check_exception_target_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "inactive_check_exception_target".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let handler = func.fresh_block();
    let handler_pop = func.fresh_block();
    func.label_id_map.insert(handler.0, 73);
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![check_exception(73)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator =
        Terminator::Return { values: vec![] };
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
            terminator: Terminator::Branch {
                target: handler_pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_pop,
        TirBlock {
            id: handler_pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

fn body_close_to_normal_exit_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "body_close_to_normal_exit".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let normal_exit = func.fresh_block();
    let handler = func.fresh_block();
    let handler_pop = func.fresh_block();
    func.label_id_map.insert(handler.0, 17);
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![try_start(17), try_end(17)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::Branch {
        target: normal_exit,
        args: vec![],
    };
    func.blocks.insert(
        normal_exit,
        TirBlock {
            id: normal_exit,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
            terminator: Terminator::Branch {
                target: handler_pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_pop,
        TirBlock {
            id: handler_pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

fn split_exit_pops_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "split_exit_pops".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let handler = func.fresh_block();
    let pop_a = func.fresh_block();
    let pop_b = func.fresh_block();
    func.label_id_map.insert(handler.0, 11);
    let cond = func.fresh_value();
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![try_start(11)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator =
        Terminator::Return { values: vec![] };
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
            terminator: Terminator::CondBranch {
                cond,
                then_block: pop_a,
                then_args: vec![],
                else_block: pop_b,
                else_args: vec![],
            },
        },
    );
    for block in [pop_a, pop_b] {
        func.blocks.insert(
            block,
            TirBlock {
                id: block,
                args: vec![],
                ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
                terminator: Terminator::Return { values: vec![] },
            },
        );
    }
    (func, exc)
}

fn finally_cleanup_join_function() -> (TirFunction, ValueId, BlockId) {
    finally_cleanup_join_function_with_source(molt_ir::OpKind::ExceptionFinallyPendingObserver)
}

fn finally_cleanup_join_function_with_source(
    source_kind: molt_ir::OpKind,
) -> (TirFunction, ValueId, BlockId) {
    let mut func = TirFunction::new(
        "finally_cleanup_join".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let normal = func.fresh_block();
    let cleanup = func.fresh_block();
    let pop = func.fresh_block();
    func.label_id_map.insert(cleanup.0, 20);
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![try_start(20)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::Branch {
        target: normal,
        args: vec![],
    };
    func.blocks.insert(
        normal,
        TirBlock {
            id: normal,
            args: vec![],
            ops: vec![try_end(20)],
            terminator: Terminator::Branch {
                target: cleanup,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        cleanup,
        TirBlock {
            id: cleanup,
            args: vec![],
            ops: vec![original(source_kind, vec![exc])],
            terminator: Terminator::Branch {
                target: pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        pop,
        TirBlock {
            id: pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc, pop)
}

fn depth_zero_observer_after_pop_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "depth_zero_observer_after_pop".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let handler = func.fresh_block();
    func.label_id_map.insert(handler.0, 12);
    let exc = func.fresh_value();
    let late_observer = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![try_start(12)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator =
        Terminator::Return { values: vec![] };
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![
                original(molt_ir::OpKind::ExceptionLastPending, vec![exc]),
                original(molt_ir::OpKind::ExceptionPop, vec![]),
                original(molt_ir::OpKind::ExceptionLast, vec![late_observer]),
            ],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

fn loop_reentry_after_try_end_and_exception_pop_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "loop_reentry_after_try_end_and_exception_pop".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let loop_block = func.fresh_block();
    let normal = func.fresh_block();
    let cleanup = func.fresh_block();
    let handler = func.fresh_block();
    let handler_pop = func.fresh_block();
    func.label_id_map.insert(handler.0, 50);
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![op(OpCode::TryStart)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::Branch {
        target: loop_block,
        args: vec![],
    };
    func.blocks.insert(
        loop_block,
        TirBlock {
            id: loop_block,
            args: vec![],
            ops: vec![try_start(50)],
            terminator: Terminator::Branch {
                target: normal,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        normal,
        TirBlock {
            id: normal,
            args: vec![],
            ops: vec![try_end(50)],
            terminator: Terminator::Branch {
                target: cleanup,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        cleanup,
        TirBlock {
            id: cleanup,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Branch {
                target: loop_block,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![
                try_end(50),
                original(molt_ir::OpKind::ExceptionLastPending, vec![exc]),
            ],
            terminator: Terminator::Branch {
                target: handler_pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_pop,
        TirBlock {
            id: handler_pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

fn state_resume_inside_try_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "state_resume_inside_try".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let initial = func.fresh_block();
    let resume = func.fresh_block();
    let handler = func.fresh_block();
    let match_block = func.fresh_block();
    let handler_pop = func.fresh_block();
    func.label_id_map.insert(handler.0, 94);
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::StateDispatch {
        cases: vec![(197, resume, vec![])],
        default: initial,
        default_args: vec![],
    };
    func.blocks.insert(
        initial,
        TirBlock {
            id: initial,
            args: vec![],
            ops: vec![try_start(94), state_yield(197)],
            terminator: Terminator::Unreachable,
        },
    );
    func.blocks.insert(
        resume,
        TirBlock {
            id: resume,
            args: vec![],
            ops: vec![check_exception(94)],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![try_end(94)],
            terminator: Terminator::Branch {
                target: match_block,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        match_block,
        TirBlock {
            id: match_block,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
            terminator: Terminator::Branch {
                target: handler_pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_pop,
        TirBlock {
            id: handler_pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

fn repoll_state_resume_inside_try_function() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "repoll_state_resume_inside_try".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let initial = func.fresh_block();
    let resume = func.fresh_block();
    let handler = func.fresh_block();
    let handler_pop = func.fresh_block();
    func.label_id_map.insert(handler.0, 46);
    let awaitable = func.fresh_value();
    let pending = func.fresh_value();
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::StateDispatch {
        cases: vec![(47, resume, vec![])],
        default: initial,
        default_args: vec![],
    };
    func.blocks.insert(
        initial,
        TirBlock {
            id: initial,
            args: vec![],
            ops: vec![
                try_start(46),
                const_int(pending, 47),
                state_transition(awaitable, pending),
            ],
            terminator: Terminator::Branch {
                target: resume,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        resume,
        TirBlock {
            id: resume,
            args: vec![],
            ops: vec![check_exception(46)],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![
                try_end(46),
                original(molt_ir::OpKind::ExceptionLast, vec![exc]),
            ],
            terminator: Terminator::Branch {
                target: handler_pop,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        handler_pop,
        TirBlock {
            id: handler_pop,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    (func, exc)
}

#[test]
fn exception_region_pairs_match_ref_with_reachable_handler_pop() {
    let func = split_cleanup_function();
    let exc = ValueId(0);
    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: BlockId(3),
            op_index: 0,
        }]
    );
    assert!(
        !facts.release_to_matches.contains_key(&ExceptionOpPosition {
            block: BlockId(1),
            op_index: 0,
        })
    );
    assert_eq!(
        facts.release_to_matches[&ExceptionOpPosition {
            block: BlockId(3),
            op_index: 0,
        }],
        vec![exc],
    );
    assert_eq!(
        facts.release_to_match_facts[&ExceptionOpPosition {
            block: BlockId(3),
            op_index: 0,
        }],
        vec![ExceptionMatchReleaseFact {
            value: exc,
            owner: ExceptionRegionToken::Labeled(4),
            entry_predecessors: vec![BlockId(2)],
        }],
    );
}

#[test]
fn exception_region_reports_match_without_reachable_pop() {
    let mut func = TirFunction::new(
        "missing_pop".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let handler = func.fresh_block();
    func.label_id_map.insert(handler.0, 9);
    let exc = func.fresh_value();
    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![try_start(9)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator =
        Terminator::Return { values: vec![] };
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    let facts = compute_exception_region_facts(&func);

    assert_eq!(
        facts.diagnostics[0].kind,
        ExceptionRegionDiagnosticKind::MatchWithoutReachablePop,
    );
    assert!(facts.match_refs[&exc].releases.is_empty());
    assert!(verify_exception_regions(&func).is_err());
}

#[test]
fn exception_region_ignores_depth_zero_exception_observer() {
    let mut func = TirFunction::new(
        "depth_zero_exception_observer".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let exc = func.fresh_value();
    func.blocks.get_mut(&func.entry_block).unwrap().ops =
        vec![original(molt_ir::OpKind::ExceptionLast, vec![exc])];

    let facts = compute_exception_region_facts(&func);

    assert!(facts.match_refs.is_empty());
    assert!(facts.diagnostics.is_empty());
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_ignores_owned_exception_last_exit_observer_without_pop() {
    let mut func = TirFunction::new(
        "owned_exception_last_exit_observer".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let cleanup = func.fresh_block();
    func.label_id_map.insert(cleanup.0, 3);
    let exc = func.fresh_value();

    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![try_start(3)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator =
        Terminator::Return { values: vec![] };
    func.blocks.insert(
        cleanup,
        TirBlock {
            id: cleanup,
            args: vec![],
            ops: vec![original(molt_ir::OpKind::ExceptionLast, vec![exc])],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert!(!facts.match_refs.contains_key(&exc));
    assert!(facts.release_to_matches.is_empty());
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_reports_ambiguous_producer_depth_without_selecting_release() {
    let (func, exc) = ambiguous_depth_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.match_refs[&exc].releases.is_empty());
    assert!(facts.release_to_matches.is_empty());
    assert_eq!(
        facts
            .diagnostics
            .iter()
            .filter(|diag| diag.kind == ExceptionRegionDiagnosticKind::AmbiguousProducerDepth)
            .count(),
        1,
    );
    assert!(
        facts
            .diagnostics
            .iter()
            .all(|diag| diag.kind != ExceptionRegionDiagnosticKind::MatchWithoutReachablePop),
        "{:?}",
        facts.diagnostics
    );
    assert!(verify_exception_regions(&func).is_err());
}

#[test]
fn exception_region_ignores_mixed_exception_last_exit_observer() {
    let (func, exc) = mixed_exception_exit_observer_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert!(!facts.match_refs.contains_key(&exc));
    assert!(facts.release_to_matches.is_empty());
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_reports_overloaded_pending_observer_without_owner_pop() {
    let (func, exc) = mixed_exception_pending_exit_observer_without_pop_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.match_refs[&exc].releases.is_empty());
    assert!(facts.release_to_matches.is_empty());
    assert_eq!(
        facts
            .diagnostics
            .iter()
            .filter(|diag| diag.kind == ExceptionRegionDiagnosticKind::AmbiguousProducerDepth)
            .count(),
        1,
    );
    assert!(verify_exception_regions(&func).is_err());
}

#[test]
fn exception_region_ignores_mixed_finally_pending_exit_observer_without_owner_pop() {
    let (func, exc) = mixed_finally_pending_exit_observer_without_pop_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert!(!facts.match_refs.contains_key(&exc));
    assert!(facts.release_to_matches.is_empty());
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_uses_top_region_owner_not_outer_stack_depth() {
    let (func, exc) = same_owner_with_different_outer_prefix_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: BlockId(4),
            op_index: 0,
        }]
    );
    assert_eq!(
        facts.release_to_matches[&ExceptionOpPosition {
            block: BlockId(4),
            op_index: 0,
        }],
        vec![exc],
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_exception_edge_unwinds_to_target_handler_owner() {
    let (func, exc) = exception_edge_unwinds_to_target_handler_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: BlockId(2),
            op_index: 0,
        }]
    );
    assert_eq!(
        facts.release_to_matches[&ExceptionOpPosition {
            block: BlockId(2),
            op_index: 0,
        }],
        vec![exc],
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_forced_raise_check_exception_has_no_fallthrough_owner() {
    let (func, exc, pop) = forced_raise_check_exception_handler_branch_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: pop,
            op_index: 0,
        }]
    );
    assert_eq!(
        facts.release_to_match_facts[&ExceptionOpPosition {
            block: pop,
            op_index: 0,
        }],
        vec![ExceptionMatchReleaseFact {
            value: exc,
            owner: ExceptionRegionToken::Labeled(57),
            entry_predecessors: vec![BlockId(1)],
        }],
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_pending_raise_branch_enters_labeled_handler_owner() {
    let (func, exc, pop) = explicit_raise_branch_to_labeled_handler_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: pop,
            op_index: 0,
        }]
    );
    assert_eq!(
        facts.release_to_match_facts[&ExceptionOpPosition {
            block: pop,
            op_index: 0,
        }],
        vec![ExceptionMatchReleaseFact {
            value: exc,
            owner: ExceptionRegionToken::Labeled(61),
            entry_predecessors: vec![BlockId(1)],
        }],
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_inactive_check_exception_target_does_not_fabricate_owner() {
    let (func, exc) = inactive_check_exception_target_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert!(!facts.match_refs.contains_key(&exc));
    assert!(facts.release_to_matches.is_empty());
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_try_end_does_not_reenter_handler_at_depth_zero() {
    let (func, exc) = body_close_to_normal_exit_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: BlockId(3),
            op_index: 0,
        }]
    );
    assert_eq!(
        facts.release_to_matches[&ExceptionOpPosition {
            block: BlockId(3),
            op_index: 0,
        }],
        vec![exc],
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_allows_path_alternative_exit_pops() {
    let (func, exc) = split_exit_pops_function();

    let facts = compute_exception_region_facts(&func);

    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![
            ExceptionOpPosition {
                block: BlockId(2),
                op_index: 0,
            },
            ExceptionOpPosition {
                block: BlockId(3),
                op_index: 0,
            },
        ]
    );
    assert_eq!(
        facts.release_to_matches[&ExceptionOpPosition {
            block: BlockId(2),
            op_index: 0,
        }],
        vec![exc],
    );
    assert_eq!(
        facts.release_to_matches[&ExceptionOpPosition {
            block: BlockId(3),
            op_index: 0,
        }],
        vec![exc],
    );
    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_ignores_finally_pending_observer_cleanup_join() {
    let (func, exc, _pop) = finally_cleanup_join_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert!(!facts.match_refs.contains_key(&exc));
    assert!(facts.release_to_matches.is_empty());
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_allows_exception_last_finally_cleanup_join() {
    let (func, exc, pop) =
        finally_cleanup_join_function_with_source(molt_ir::OpKind::ExceptionLast);

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: pop,
            op_index: 0,
        }]
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_allows_depth_zero_observer_after_handler_pop() {
    let (func, exc) = depth_zero_observer_after_pop_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: BlockId(1),
            op_index: 1,
        }]
    );
    assert_eq!(
        facts.release_to_matches[&ExceptionOpPosition {
            block: BlockId(1),
            op_index: 1,
        }],
        vec![exc],
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_loop_reentry_keeps_try_end_and_pop_as_single_close() {
    let (func, exc) = loop_reentry_after_try_end_and_exception_pop_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: BlockId(5),
            op_index: 0,
        }]
    );
    assert_eq!(
        facts.release_to_matches[&ExceptionOpPosition {
            block: BlockId(5),
            op_index: 0,
        }],
        vec![exc],
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_state_resume_preserves_suspended_try_depth() {
    let (func, exc) = state_resume_inside_try_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: BlockId(5),
            op_index: 0,
        }]
    );
    assert_eq!(
        facts.release_to_matches[&ExceptionOpPosition {
            block: BlockId(5),
            op_index: 0,
        }],
        vec![exc],
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_repoll_state_resume_uses_pending_state_depth() {
    let (func, exc) = repoll_state_resume_inside_try_function();

    let facts = compute_exception_region_facts(&func);

    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: BlockId(4),
            op_index: 0,
        }]
    );
    assert_eq!(
        facts.release_to_matches[&ExceptionOpPosition {
            block: BlockId(4),
            op_index: 0,
        }],
        vec![exc],
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn explicit_activation_save_preserves_suspended_handler_custody() {
    let (mut func, exc) = state_resume_inside_try_function();
    for block in func.blocks.values_mut() {
        if let Some(save) = block
            .ops
            .iter_mut()
            .find(|op| op.opcode == OpCode::StateYield)
        {
            save.opcode = OpCode::StateSet;
            save.operands.clear();
            block.terminator = Terminator::Return { values: vec![] };
        }
    }
    let facts = compute_exception_region_facts(&func);
    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&exc].releases,
        vec![ExceptionOpPosition {
            block: BlockId(5),
            op_index: 0
        }]
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_region_state_resume_stacks_are_bounded_by_lexical_try_token() {
    let mut func = TirFunction::new(
        "state_resume_stack_cycle".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let initial = func.fresh_block();
    let structured_markers = [OpCode::ScfFor, OpCode::ScfWhile].map(|opcode| {
        let mut marker = op(opcode);
        marker.dialect = Dialect::Scf;
        marker
    });
    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::StateDispatch {
        cases: vec![(7, initial, vec![])],
        default: initial,
        default_args: vec![],
    };
    func.blocks.insert(
        initial,
        TirBlock {
            id: initial,
            args: vec![],
            ops: structured_markers
                .into_iter()
                .chain([try_start(99), state_yield(7)])
                .collect(),
            terminator: Terminator::Branch {
                target: func.entry_block,
                args: vec![],
            },
        },
    );

    let inputs = ExceptionPathInputs::new(&func);
    let stacks =
        compute_state_resume_stacks(&inputs, &AnonymousHandlerDestinations::new()).unwrap();

    assert_eq!(
        stacks.get(&7).cloned().unwrap_or_default(),
        BTreeSet::from([ExceptionPathState {
            regions: vec![ExceptionRegionCustody {
                token: ExceptionRegionToken::Labeled(99),
                phase: ExceptionRegionPhase::Active,
                level: RegionLevel::Pushed,
            }],
            pending_must_transfer: false,
            pending_source: super::path_state::PendingSource::Clear,
        }]),
        "state-dispatch cycles must not manufacture duplicate lexical exception frames"
    );
    assert!(verify_exception_regions(&func).is_ok());
}

#[test]
fn exception_regions_analysis_manager_caches_and_invalidates() {
    let func = split_cleanup_function();
    let mut am = crate::tir::analysis::AnalysisManager::new();

    assert!(!am.is_cached(AnalysisId::ExceptionRegions));
    assert_eq!(am.get::<ExceptionRegions>(&func).match_refs.len(), 1,);
    assert!(am.is_cached(AnalysisId::ExceptionRegions));
    am.invalidate_ops();
    assert!(!am.is_cached(AnalysisId::ExceptionRegions));
    assert_eq!(
        am.get::<ExceptionRegions>(&func).release_to_matches.len(),
        1,
    );
    am.invalidate_cfg();
    assert!(!am.is_cached(AnalysisId::ExceptionRegions));
}

#[test]
fn lexical_handler_query_is_total_and_fail_closed() {
    let position = ExceptionOpPosition {
        block: BlockId(7),
        op_index: 3,
    };
    let mut facts = ExceptionRegionFacts::default();
    assert_eq!(
        facts.lexical_handler_before(position),
        Ok(ExceptionBoundaryHandler::Unreachable)
    );

    facts
        .lexical_handlers_before
        .insert(position, BTreeSet::from([None]));
    assert_eq!(
        facts.lexical_handler_before(position),
        Ok(ExceptionBoundaryHandler::DepthZero)
    );

    facts.lexical_handlers_before.insert(
        position,
        BTreeSet::from([Some(ExceptionRegionToken::Labeled(41))]),
    );
    assert_eq!(
        facts.lexical_handler_before(position),
        Ok(ExceptionBoundaryHandler::Labeled(41))
    );

    let owner = ExceptionOpPosition {
        block: BlockId(2),
        op_index: 1,
    };
    facts.lexical_handlers_before.insert(
        position,
        BTreeSet::from([Some(ExceptionRegionToken::Anonymous(owner))]),
    );
    assert_eq!(
        facts.lexical_handler_before(position),
        Err(ExceptionBoundaryHandlerError::AnonymousDestination {
            position,
            owner,
            destinations: BTreeSet::new(),
        })
    );
    facts
        .anonymous_handler_destinations
        .insert(owner, BTreeSet::from([73]));
    assert_eq!(
        facts.lexical_handler_before(position),
        Ok(ExceptionBoundaryHandler::Anonymous {
            owner,
            destination: 73,
        })
    );

    let states = BTreeSet::from([None, Some(ExceptionRegionToken::Labeled(41))]);
    facts
        .lexical_handlers_before
        .insert(position, states.clone());
    assert_eq!(
        facts.lexical_handler_before(position),
        Err(ExceptionBoundaryHandlerError::Ambiguous { position, states })
    );
}

#[test]
fn anonymous_try_region_resolves_destination_and_closes_at_unlabeled_end() {
    let mut func = TirFunction::new(
        "anonymous_region".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let entry = func.entry_block;
    let handler = func.fresh_block();
    func.label_id_map.insert(handler.0, 73);
    func.blocks.get_mut(&entry).unwrap().ops = vec![
        op(OpCode::TryStart),
        check_exception(73),
        op(OpCode::TryEnd),
    ];
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![op(OpCode::TryEnd)],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    let facts = compute_exception_region_facts(&func);
    let owner = ExceptionOpPosition {
        block: entry,
        op_index: 0,
    };
    assert_eq!(
        facts.lexical_handler_before(ExceptionOpPosition {
            block: entry,
            op_index: 1,
        }),
        Ok(ExceptionBoundaryHandler::Anonymous {
            owner,
            destination: 73,
        })
    );
    assert_eq!(
        facts.lexical_handler_before(ExceptionOpPosition {
            block: entry,
            op_index: 3,
        }),
        Ok(ExceptionBoundaryHandler::DepthZero)
    );
}

#[test]
fn anonymous_try_exception_edge_enters_owner_and_releases_match_ref() {
    let mut func = TirFunction::new(
        "anonymous_handler_owner".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let entry = func.entry_block;
    let handler = func.fresh_block();
    let matched = func.fresh_value();
    func.label_id_map.insert(handler.0, 79);
    func.blocks.get_mut(&entry).unwrap().ops = vec![op(OpCode::TryStart), check_exception(79)];
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![
                op(OpCode::TryEnd),
                original(molt_ir::OpKind::ExceptionLastPending, vec![matched]),
                original(molt_ir::OpKind::ExceptionPop, vec![]),
            ],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    let facts = compute_exception_region_facts(&func);
    let owner = ExceptionRegionToken::Anonymous(ExceptionOpPosition {
        block: entry,
        op_index: 0,
    });
    let fact = facts.match_refs.get(&matched).expect("anonymous match ref");
    assert_eq!(fact.release_facts.len(), 1);
    assert_eq!(fact.release_facts[0].owner, owner);
    assert_eq!(
        fact.release_facts[0].release,
        ExceptionOpPosition {
            block: handler,
            op_index: 2,
        }
    );
    assert!(facts.diagnostics.is_empty());
}

fn assert_nested_region_pop_order(inner_phase: ExceptionRegionPhase, suspended: bool) {
    let mut func = TirFunction::new(
        "nested_region_pop_order".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let initial = func.fresh_block();
    let outer_handler = func.fresh_block();
    let inner_handler = func.fresh_block();
    let before_cleanup = func.fresh_block();
    let cleanup = func.fresh_block();
    func.label_id_map.insert(outer_handler.0, 10);
    if inner_phase == ExceptionRegionPhase::Handler {
        func.label_id_map.insert(inner_handler.0, 20);
    }
    let observed = func.fresh_value();
    let restored_outer = func.fresh_value();
    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::StateDispatch {
        cases: if suspended {
            vec![(7, cleanup, vec![])]
        } else {
            vec![]
        },
        default: initial,
        default_args: vec![],
    };
    func.blocks.insert(
        initial,
        TirBlock {
            id: initial,
            args: vec![],
            ops: vec![try_start(10), check_exception(10)],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    let mut nested_ops = vec![try_end(10), try_start(20)];
    match inner_phase {
        ExceptionRegionPhase::Active => {}
        ExceptionRegionPhase::NormalClosure => nested_ops.push(try_end(20)),
        ExceptionRegionPhase::Handler => {
            nested_ops.extend([op(OpCode::Raise), raise_transport_check(20)]);
        }
    }
    func.blocks.insert(
        outer_handler,
        TirBlock {
            id: outer_handler,
            args: vec![],
            ops: nested_ops,
            terminator: Terminator::Branch {
                target: before_cleanup,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        inner_handler,
        TirBlock {
            id: inner_handler,
            args: vec![],
            ops: vec![try_end(20)],
            terminator: Terminator::Branch {
                target: before_cleanup,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        before_cleanup,
        TirBlock {
            id: before_cleanup,
            args: vec![],
            ops: if suspended {
                vec![state_yield(7)]
            } else {
                vec![]
            },
            terminator: if suspended {
                Terminator::Unreachable
            } else {
                Terminator::Branch {
                    target: cleanup,
                    args: vec![],
                }
            },
        },
    );
    func.blocks.insert(
        cleanup,
        TirBlock {
            id: cleanup,
            args: vec![],
            ops: vec![
                original(molt_ir::OpKind::ExceptionLastPending, vec![observed]),
                original(molt_ir::OpKind::ExceptionPop, vec![]),
                original(molt_ir::OpKind::ExceptionActive, vec![restored_outer]),
                original(molt_ir::OpKind::ExceptionPop, vec![]),
            ],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    let inner_pop = ExceptionOpPosition {
        block: cleanup,
        op_index: 1,
    };
    let outer_pop = ExceptionOpPosition {
        block: cleanup,
        op_index: 3,
    };
    let facts = compute_exception_region_facts(&func);
    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        exception_pop_owner_states(&func, inner_pop).unwrap().all,
        BTreeSet::from([Some(ExceptionRegionToken::Labeled(20))])
    );
    assert_eq!(
        exception_pop_owner_states(&func, outer_pop).unwrap().all,
        BTreeSet::from([Some(ExceptionRegionToken::Labeled(10))])
    );
    let (observed_owner, observed_release) = if inner_phase == ExceptionRegionPhase::Handler {
        (20, inner_pop)
    } else {
        (10, outer_pop)
    };
    assert_eq!(facts.match_refs[&observed].releases, vec![observed_release]);
    assert_eq!(
        facts.match_refs[&observed].release_facts[0].owner,
        ExceptionRegionToken::Labeled(observed_owner)
    );
    assert_eq!(facts.match_refs[&restored_outer].releases, vec![outer_pop]);
    assert_eq!(
        facts.match_refs[&restored_outer].release_facts[0].owner,
        ExceptionRegionToken::Labeled(10)
    );
    assert_eq!(
        facts.lexical_handler_before(inner_pop),
        Ok(if inner_phase == ExceptionRegionPhase::Active {
            ExceptionBoundaryHandler::Labeled(20)
        } else {
            ExceptionBoundaryHandler::DepthZero
        })
    );
    assert_eq!(
        facts.lexical_handler_before(outer_pop),
        Ok(ExceptionBoundaryHandler::DepthZero)
    );
    assert_eq!(
        facts.lexical_handler_before(ExceptionOpPosition {
            block: cleanup,
            op_index: 4,
        }),
        Ok(ExceptionBoundaryHandler::DepthZero)
    );
    if suspended {
        let inputs = ExceptionPathInputs::new(&func);
        let stacks =
            compute_state_resume_stacks(&inputs, &AnonymousHandlerDestinations::new()).unwrap();
        assert_eq!(
            stacks[&7],
            BTreeSet::from([ExceptionPathState {
                regions: vec![
                    ExceptionRegionCustody {
                        token: ExceptionRegionToken::Labeled(10),
                        phase: ExceptionRegionPhase::Handler,
                        level: RegionLevel::Pushed,
                    },
                    ExceptionRegionCustody {
                        token: ExceptionRegionToken::Labeled(20),
                        phase: inner_phase,
                        level: RegionLevel::Pushed,
                    },
                ],
                pending_must_transfer: false,
                pending_source: super::path_state::PendingSource::Clear,
            }])
        );
    }
}

#[test]
fn handler_nested_active_region_pops_before_outer_match_ref() {
    assert_nested_region_pop_order(ExceptionRegionPhase::Active, false);
}

#[test]
fn handler_nested_normal_closure_pops_before_outer_match_ref() {
    assert_nested_region_pop_order(ExceptionRegionPhase::NormalClosure, false);
}

#[test]
fn nested_handlers_release_inner_then_restore_outer_owner() {
    assert_nested_region_pop_order(ExceptionRegionPhase::Handler, false);
}

#[test]
fn state_resume_preserves_chronological_region_custody_and_match_ref_releases() {
    for phase in [
        ExceptionRegionPhase::Active,
        ExceptionRegionPhase::NormalClosure,
        ExceptionRegionPhase::Handler,
    ] {
        assert_nested_region_pop_order(phase, true);
    }
}

#[test]
fn nested_finally_join_uses_inner_custody_on_normal_and_exceptional_paths() {
    let mut func = TirFunction::new(
        "nested_finally_join".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let outer_handler = func.fresh_block();
    let inner_handler = func.fresh_block();
    let cleanup = func.fresh_block();
    let observed = func.fresh_value();
    let restored_outer = func.fresh_value();
    func.label_id_map.insert(outer_handler.0, 10);
    func.label_id_map.insert(inner_handler.0, 20);
    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![try_start(10)];
    func.blocks.insert(
        outer_handler,
        TirBlock {
            id: outer_handler,
            args: vec![],
            ops: vec![try_end(10), try_start(20), try_end(20)],
            terminator: Terminator::Branch {
                target: cleanup,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        inner_handler,
        TirBlock {
            id: inner_handler,
            args: vec![],
            ops: vec![try_end(20)],
            terminator: Terminator::Branch {
                target: cleanup,
                args: vec![],
            },
        },
    );
    func.blocks.insert(
        cleanup,
        TirBlock {
            id: cleanup,
            args: vec![],
            ops: vec![
                original(molt_ir::OpKind::ExceptionLastPending, vec![observed]),
                original(molt_ir::OpKind::ExceptionPop, vec![]),
                original(molt_ir::OpKind::ExceptionCurrent, vec![restored_outer]),
                original(molt_ir::OpKind::ExceptionPop, vec![]),
            ],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    let facts = compute_exception_region_facts(&func);
    let inner_pop = ExceptionOpPosition {
        block: cleanup,
        op_index: 1,
    };
    let outer_pop = ExceptionOpPosition {
        block: cleanup,
        op_index: 3,
    };
    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(facts.match_refs[&observed].releases, vec![inner_pop]);
    assert_eq!(
        facts.match_refs[&observed].release_facts[0].owner,
        ExceptionRegionToken::Labeled(20)
    );
    assert_eq!(facts.match_refs[&restored_outer].releases, vec![outer_pop]);
    assert_eq!(
        exception_pop_owner_states(&func, inner_pop).unwrap().all,
        BTreeSet::from([Some(ExceptionRegionToken::Labeled(20))])
    );
    assert_eq!(
        exception_pop_owner_states(&func, outer_pop).unwrap().all,
        BTreeSet::from([Some(ExceptionRegionToken::Labeled(10))])
    );
}

#[test]
fn exceptional_transfer_discards_younger_handler_and_normal_custody() {
    let mut func = TirFunction::new(
        "unwind_younger_custody".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let outer_handler = func.fresh_block();
    let inner_handler = func.fresh_block();
    let observed = func.fresh_value();
    func.label_id_map.insert(outer_handler.0, 100);
    func.label_id_map.insert(inner_handler.0, 10);
    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![try_start(100), try_start(10)];
    func.blocks.insert(
        inner_handler,
        TirBlock {
            id: inner_handler,
            args: vec![],
            ops: vec![
                try_end(10),
                try_start(20),
                try_end(20),
                op(OpCode::Raise),
                check_exception(100),
            ],
            terminator: Terminator::Unreachable,
        },
    );
    func.blocks.insert(
        outer_handler,
        TirBlock {
            id: outer_handler,
            args: vec![],
            ops: vec![
                try_end(100),
                original(molt_ir::OpKind::ExceptionLastPending, vec![observed]),
                original(molt_ir::OpKind::ExceptionPop, vec![]),
            ],
            terminator: Terminator::Return { values: vec![] },
        },
    );

    let facts = compute_exception_region_facts(&func);
    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    assert_eq!(
        facts.match_refs[&observed].releases,
        vec![ExceptionOpPosition {
            block: outer_handler,
            op_index: 2
        }]
    );
    assert_eq!(
        exception_pop_owner_states(
            &func,
            ExceptionOpPosition {
                block: outer_handler,
                op_index: 3,
            }
        )
        .unwrap()
        .all,
        BTreeSet::from([None])
    );
}

#[test]
fn try_end_after_nonlocal_pop_does_not_recreate_region_custody() {
    let mut func = TirFunction::new(
        "already_popped_region".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![
        try_start(10),
        original(molt_ir::OpKind::ExceptionPop, vec![]),
        try_end(10),
    ];
    assert_eq!(
        exception_pop_owner_states(
            &func,
            ExceptionOpPosition {
                block: func.entry_block,
                op_index: 3,
            }
        )
        .unwrap()
        .all,
        BTreeSet::from([None])
    );
}

#[test]
fn repoll_loop_custody_survives_target_optimization() {
    // A resume edge enters the middle of the structured loop. Its pending-state
    // constant must remain available on that edge, not move to a pre-loop site
    // that resume bypasses. Exercise the real target pipeline, not facts alone.
    let ir: crate::ir::FunctionIR =
        serde_json::from_value(serde_json::json!({"return_abi": "value",
            "name": "repoll_loop_custody",
            "params": ["self", "keep_running", "awaitable"],
            "param_types": ["i64", "bool", "Any"],
            "ops": [
                {"kind": "state_switch", "value": 160},
                {"kind": "exception_push"},
                {"kind": "try_start", "value": 307},
                {"kind": "loop_start"},
                {"kind": "loop_break_if_false", "args": ["keep_running"]},
                {"kind": "exception_push"},
                {"kind": "try_start", "value": 310},
                {"kind": "state_label", "value": 313},
                {"kind": "call", "s_value": "work", "args": [], "out": "work_result"},
                {"kind": "check_exception","exception_edge":"origin", "value": 310},
                {"kind": "const", "value": 313, "out": "pending"},
                {"kind": "state_transition", "value": 314, "await_slot": 0,
                 "args": ["awaitable", "pending"], "out": "ready"},
                {"kind": "check_exception","exception_edge":"origin", "value": 310},
                {"kind": "try_end", "value": 310},
                {"kind": "jump", "value": 311},
                {"kind": "label", "value": 310},
                {"kind": "try_end", "value": 310},
                {"kind": "exception_clear"},
                {"kind": "label", "value": 311},
                {"kind": "exception_pop"},
                {"kind": "loop_continue"},
                {"kind": "loop_end"},
                {"kind": "try_end", "value": 307},
                {"kind": "jump", "value": 308},
                {"kind": "label", "value": 307},
                {"kind": "try_end", "value": 307},
                {"kind": "exception_clear"},
                {"kind": "label", "value": 308},
                {"kind": "exception_pop"},
                {"kind": "ret_void"}
            ]
        }))
        .unwrap();
    for target in [
        crate::tir::target_info::TargetInfo::native_release_fast(),
        crate::tir::target_info::TargetInfo::llvm_release_fast(),
    ] {
        let mut func = crate::tir::lower_from_simple::lower_to_tir_for_target(&ir, &target);
        crate::tir::type_refine::refine_types(&mut func);
        crate::tir::passes::run_pipeline(&mut func, &target);
        let facts = compute_exception_region_facts(&func);
        assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
        let resume = func
            .blocks
            .values()
            .find(|block| {
                block
                    .ops
                    .iter()
                    .any(|op| op.opcode == OpCode::StateTransition)
            })
            .expect("suspension remains observable");
        let position = resume
            .ops
            .iter()
            .position(|op| op.opcode == OpCode::StateTransition)
            .unwrap();
        assert_eq!(
            facts.lexical_handler_before(ExceptionOpPosition {
                block: resume.id,
                op_index: position,
            }),
            Ok(ExceptionBoundaryHandler::Labeled(310))
        );
    }
}

#[test]
fn nested_try_repoll_loop_keeps_saved_inner_handler_at_resume_calls() {
    // Structural projection of retained asyncio__staggered_race_poll:
    // outer307 -> loop -> inner310 -> repoll313 -> end/pop310 -> loop.
    // Both normal and exceptional inner exits must restore outer307, while
    // state dispatch resumes inside inner310 rather than at depth zero.
    let mut func = TirFunction::new(
        "nested_try_repoll_loop".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let initial = func.fresh_block();
    let header = func.fresh_block();
    let inner_entry = func.fresh_block();
    let resume = func.fresh_block();
    let inner_handler = func.fresh_block();
    let inner_cleanup = func.fresh_block();
    let outer_normal = func.fresh_block();
    let outer_handler = func.fresh_block();
    let outer_cleanup = func.fresh_block();
    let condition = func.fresh_value();
    let awaitable = func.fresh_value();
    let pending = func.fresh_value();
    func.label_id_map.insert(resume.0, 313);
    func.label_id_map.insert(inner_handler.0, 310);
    func.label_id_map.insert(outer_handler.0, 307);
    func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::StateDispatch {
        cases: vec![(313, resume, vec![])],
        default: initial,
        default_args: vec![],
    };
    for (id, ops, terminator) in [
        (
            initial,
            vec![try_start(307)],
            Terminator::Branch {
                target: header,
                args: vec![],
            },
        ),
        (
            header,
            vec![original(molt_ir::OpKind::Call, vec![])],
            Terminator::CondBranch {
                cond: condition,
                then_block: inner_entry,
                then_args: vec![],
                else_block: outer_normal,
                else_args: vec![],
            },
        ),
        (
            inner_entry,
            vec![try_start(310)],
            Terminator::Branch {
                target: resume,
                args: vec![],
            },
        ),
        (
            resume,
            vec![
                original(molt_ir::OpKind::Call, vec![]),
                const_int(pending, 313),
                state_transition(awaitable, pending),
                check_exception(310),
                try_end(310),
            ],
            Terminator::Branch {
                target: inner_cleanup,
                args: vec![],
            },
        ),
        (
            inner_handler,
            vec![
                try_end(310),
                original(molt_ir::OpKind::ExceptionClear, vec![]),
            ],
            Terminator::Branch {
                target: inner_cleanup,
                args: vec![],
            },
        ),
        (
            inner_cleanup,
            vec![
                original(molt_ir::OpKind::ExceptionPop, vec![]),
                original(molt_ir::OpKind::Call, vec![]),
            ],
            Terminator::Branch {
                target: header,
                args: vec![],
            },
        ),
        (
            outer_normal,
            vec![try_end(307)],
            Terminator::Branch {
                target: outer_cleanup,
                args: vec![],
            },
        ),
        (
            outer_handler,
            vec![try_end(307)],
            Terminator::Branch {
                target: outer_cleanup,
                args: vec![],
            },
        ),
        (
            outer_cleanup,
            vec![
                original(molt_ir::OpKind::ExceptionPop, vec![]),
                original(molt_ir::OpKind::Call, vec![]),
            ],
            Terminator::Return { values: vec![] },
        ),
    ] {
        func.blocks.insert(
            id,
            TirBlock {
                id,
                args: vec![],
                ops,
                terminator,
            },
        );
    }
    let facts = compute_exception_region_facts(&func);
    assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
    for (block, op_index, expected) in [
        (resume, 1, ExceptionBoundaryHandler::Labeled(310)),
        (header, 1, ExceptionBoundaryHandler::Labeled(307)),
        (inner_cleanup, 2, ExceptionBoundaryHandler::Labeled(307)),
        (outer_cleanup, 2, ExceptionBoundaryHandler::DepthZero),
    ] {
        assert_eq!(
            facts.lexical_handler_before(ExceptionOpPosition { block, op_index }),
            Ok(expected)
        );
    }
}

#[test]
fn unwitnessed_resume_cases_do_not_enter_any_exception_custody_walker() {
    // Case presence is not a save witness: cover no save, a self-supported
    // repoll island, and two islands which only save one another's state.
    for island_count in 0..=2 {
        let mut func = TirFunction::new(
            "unwitnessed_resume".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let handler = func.fresh_block();
        let observer = func.fresh_block();
        let dispatch = func.fresh_block();
        let live_pop = func.fresh_block();
        let orphan = func.fresh_block();
        let sibling = func.fresh_block();
        let exc = func.fresh_value();
        let awaitable = func.fresh_value();
        func.label_id_map.insert(handler.0, 94);
        func.blocks.get_mut(&func.entry_block).unwrap().ops =
            vec![try_start(94), check_exception(94), try_end(94)];
        func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::Branch {
            target: observer,
            args: vec![],
        };
        for (id, ops, terminator) in [
            (
                handler,
                vec![try_end(94)],
                Terminator::Branch {
                    target: observer,
                    args: vec![],
                },
            ),
            (
                observer,
                vec![original(molt_ir::OpKind::ExceptionLastPending, vec![exc])],
                Terminator::Branch {
                    target: dispatch,
                    args: vec![],
                },
            ),
            (
                dispatch,
                vec![],
                Terminator::StateDispatch {
                    cases: vec![(7, orphan, vec![]), (8, sibling, vec![])],
                    default: live_pop,
                    default_args: vec![],
                },
            ),
            (
                live_pop,
                vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
                Terminator::Return { values: vec![] },
            ),
        ] {
            func.blocks.insert(
                id,
                TirBlock {
                    id,
                    args: vec![],
                    ops,
                    terminator,
                },
            );
        }
        for (index, id) in [orphan, sibling].into_iter().enumerate() {
            let mut ops = Vec::new();
            if index < island_count {
                let pending = func.fresh_value();
                let saved_state = if island_count == 1 || index == 1 {
                    7
                } else {
                    8
                };
                ops.push(const_int(pending, saved_state));
                ops.push(state_transition(awaitable, pending));
            }
            ops.push(original(molt_ir::OpKind::ExceptionPop, vec![]));
            func.blocks.insert(
                id,
                TirBlock {
                    id,
                    args: vec![],
                    ops,
                    terminator: Terminator::Branch {
                        target: observer,
                        args: vec![],
                    },
                },
            );
        }
        let inputs = ExceptionPathInputs::new(&func);
        let (stacks, _, anonymous) = exception_region_path_authority(&inputs).unwrap();
        assert!(
            stacks.is_empty(),
            "orphan saves cannot bootstrap their own reachability"
        );
        let producer = ExceptionOpPosition {
            block: observer,
            op_index: 0,
        };
        let producer_states: Vec<_> = path_states_before(&inputs, &stacks, &anonymous, producer)
            .into_iter()
            .collect();
        assert_eq!(
            producer_states.len(),
            2,
            "only handler and normal closure are live"
        );
        assert!(
            producer_states
                .iter()
                .all(ExceptionPathState::has_observer_custody)
        );
        let release = ExceptionOpPosition {
            block: live_pop,
            op_index: 0,
        };
        assert_eq!(
            reachable_region_pops(
                &inputs,
                &stacks,
                &anonymous,
                producer,
                ExceptionRegionToken::Labeled(94),
                &producer_states
            )
            .keys()
            .copied()
            .collect::<Vec<_>>(),
            vec![release],
            "release search must not enter an unwitnessed case from a live producer"
        );
        let facts = compute_exception_region_facts(&func);
        assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
        assert_eq!(facts.match_refs[&exc].releases, vec![release]);
        for block in [orphan, sibling] {
            let position = ExceptionOpPosition { block, op_index: 0 };
            assert!(path_states_before(&inputs, &stacks, &anonymous, position).is_empty());
            assert_eq!(
                facts.lexical_handler_before(position),
                Ok(ExceptionBoundaryHandler::Unreachable)
            );
            let pop = ExceptionOpPosition {
                block,
                op_index: func.blocks[&block].ops.len() - 1,
            };
            assert_eq!(
                exception_pop_owner_states(&func, pop).unwrap(),
                ExceptionPopOwnerStates::default()
            );
        }
        assert!(verify_exception_regions(&func).is_ok());
    }
}

#[test]
fn reachable_chained_saves_preserve_owned_and_depth_zero_custody() {
    for owned in [false, true] {
        let mut func = TirFunction::new(
            "chained_resume".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let initial = func.fresh_block();
        let first = func.fresh_block();
        let second = func.fresh_block();
        let awaitable = func.fresh_value();
        let pending = func.fresh_value();
        func.blocks.get_mut(&func.entry_block).unwrap().terminator = Terminator::StateDispatch {
            cases: vec![(7, first, vec![]), (8, second, vec![])],
            default: initial,
            default_args: vec![],
        };
        let mut initial_ops = Vec::new();
        if owned {
            initial_ops.push(try_start(94));
        }
        initial_ops.push(state_yield(7));
        for (id, ops) in [
            (initial, initial_ops),
            (
                first,
                vec![const_int(pending, 8), state_transition(awaitable, pending)],
            ),
            (
                second,
                vec![original(molt_ir::OpKind::ExceptionPop, vec![])],
            ),
        ] {
            func.blocks.insert(
                id,
                TirBlock {
                    id,
                    args: vec![],
                    ops,
                    terminator: Terminator::Return { values: vec![] },
                },
            );
        }
        let inputs = ExceptionPathInputs::new(&func);
        let (stacks, _, _) = exception_region_path_authority(&inputs).unwrap();
        assert_eq!(stacks.keys().copied().collect::<Vec<_>>(), vec![7, 8]);
        assert_eq!(stacks[&7], stacks[&8]);
        let facts = compute_exception_region_facts(&func);
        assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
        for block in [first, second] {
            assert_eq!(
                facts.lexical_handler_before(ExceptionOpPosition { block, op_index: 0 }),
                Ok(if owned {
                    ExceptionBoundaryHandler::Labeled(94)
                } else {
                    ExceptionBoundaryHandler::DepthZero
                })
            );
        }
        assert_eq!(
            exception_pop_owner_states(
                &func,
                ExceptionOpPosition {
                    block: second,
                    op_index: 0
                }
            )
            .unwrap()
            .all,
            BTreeSet::from([owned.then_some(ExceptionRegionToken::Labeled(94))])
        );
        assert!(verify_exception_regions(&func).is_ok());
    }
}

#[test]
fn reachable_unresolved_saves_fail_closed_for_every_generated_suspend_kind() {
    use crate::tir::op_kinds_generated::{ALL_OPCODES, opcode_canonical_kind_table};

    for &opcode in ALL_OPCODES {
        let Some(kind) = opcode_canonical_kind_table(opcode) else {
            continue;
        };
        if !kind.is_suspend() {
            continue;
        }
        for reachable in [false, true] {
            let mut func = TirFunction::new(
                "unresolved_resume".into(),
                vec![],
                TirType::None,
                molt_ir::FunctionReturnAbi::Void,
            );
            let initial = func.fresh_block();
            let resume = func.fresh_block();
            func.blocks.get_mut(&func.entry_block).unwrap().terminator =
                Terminator::StateDispatch {
                    cases: vec![(7, resume, vec![])],
                    default: initial,
                    default_args: vec![],
                };
            func.blocks.insert(
                initial,
                TirBlock {
                    id: initial,
                    args: vec![],
                    ops: if reachable {
                        vec![state_yield(7)]
                    } else {
                        vec![]
                    },
                    terminator: Terminator::Return { values: vec![] },
                },
            );
            // No saved attribute for pure yield; a nonconstant pending operand
            // for repoll. A ready-state attribute must not hide the latter.
            let mut unresolved = op(opcode);
            if kind.is_repoll() {
                let unknown = func.fresh_value();
                unresolved.operands = vec![unknown, unknown, unknown];
                unresolved.attrs.insert("value".into(), AttrValue::Int(7));
            }
            func.blocks.insert(
                resume,
                TirBlock {
                    id: resume,
                    args: vec![],
                    ops: vec![unresolved, original(molt_ir::OpKind::ExceptionPop, vec![])],
                    terminator: Terminator::Return { values: vec![] },
                },
            );
            let position = ExceptionOpPosition {
                block: resume,
                op_index: 0,
            };
            let facts = compute_exception_region_facts(&func);
            if reachable {
                let diagnostics = verify_exception_regions(&func).unwrap_err();
                assert_eq!(diagnostics.len(), 1, "{opcode:?}");
                assert_eq!(
                    diagnostics[0].kind,
                    ExceptionRegionDiagnosticKind::UnresolvedResumeState
                );
                assert_eq!(diagnostics[0].position, position);
                assert_eq!(diagnostics[0].value, None);
                assert_eq!(facts.diagnostics, diagnostics);
                assert!(facts.match_refs.is_empty() && facts.release_to_match_facts.is_empty());
                assert_eq!(
                    exception_pop_owner_states(&func, position),
                    Err(diagnostics.clone())
                );
                assert_eq!(
                    facts.lexical_handler_before(position),
                    Err(ExceptionBoundaryHandlerError::UnresolvedResumeState {
                        diagnostic: diagnostics[0].clone()
                    })
                );
                assert!(
                    matches!(
                        facts.lexical_handler_before(ExceptionOpPosition {
                            block: initial,
                            op_index: 0,
                        }),
                        Err(ExceptionBoundaryHandlerError::UnresolvedResumeState { .. })
                    ),
                    "incomplete analysis must not publish plausible partial custody"
                );
            } else {
                assert!(verify_exception_regions(&func).is_ok());
                assert_eq!(
                    facts.lexical_handler_before(position),
                    Ok(ExceptionBoundaryHandler::Unreachable)
                );
                assert_eq!(
                    exception_pop_owner_states(&func, position).unwrap(),
                    ExceptionPopOwnerStates::default()
                );
            }
        }
    }
}

#[test]
fn dead_return_cleanup_repoll_does_not_gain_dispatch_custody_after_target_optimization() {
    // Source-faithful projection of the retained failed-exit-poll finally:
    // return pops region94 and jumps out, followed by dead normal cleanup whose
    // only pending113 save is inside its own island. The live observer joins
    // normal closure and handler custody, never a fabricated depth-zero resume.
    let ir: crate::ir::FunctionIR =
        serde_json::from_value(serde_json::json!({"return_abi": "value",
            "name": "dead_return_cleanup_repoll",
            "params": ["self", "return_now", "awaitable"],
            "param_types": ["i64", "bool", "Any"],
            "ops": [
                {"kind": "state_switch", "value": 160},
                {"kind": "exception_push"},
                {"kind": "try_start", "value": 94},
                {"kind": "br_if", "args": ["return_now"], "value": 92},
                {"kind": "call", "s_value": "work", "args": [], "out": "work_result"},
                {"kind": "check_exception","exception_edge":"origin", "value": 94},
                {"kind": "try_end", "value": 94},
                {"kind": "jump", "value": 95},
                {"kind": "label", "value": 92},
                {"kind": "exception_pop"},
                {"kind": "jump", "value": 93},
                {"kind": "state_label", "value": 113},
                {"kind": "const", "value": 113, "out": "pending"},
                {"kind": "state_transition", "value": 114, "await_slot": 0,
                 "args": ["awaitable", "pending"], "out": "ready"},
                {"kind": "check_exception","exception_edge":"origin", "value": 94},
                {"kind": "try_end", "value": 94},
                {"kind": "jump", "value": 95},
                {"kind": "label", "value": 94},
                {"kind": "try_end", "value": 94},
                {"kind": "label", "value": 95},
                {"kind": "exception_last_pending", "out": "observed"},
                // The frontend takes the pending exception into a value and
                // clears it before authored finally code, so a fresh Origin
                // never joins the forwarded Unwind.
                {"kind": "exception_clear"},
                {"kind": "call", "s_value": "consume", "args": ["observed"], "out": "consumed"},
                {"kind": "exception_pop"},
                {"kind": "ret_void"},
                {"kind": "label", "value": 93},
                {"kind": "ret_void"}
            ]
        }))
        .unwrap();
    for target in [
        crate::tir::target_info::TargetInfo::native_release_fast(),
        crate::tir::target_info::TargetInfo::llvm_release_fast(),
    ] {
        let mut func = crate::tir::lower_from_simple::lower_to_tir_for_target(&ir, &target);
        crate::tir::type_refine::refine_types(&mut func);
        crate::tir::passes::run_pipeline(&mut func, &target);
        let facts = compute_exception_region_facts(&func);
        assert!(facts.diagnostics.is_empty(), "{:?}", facts.diagnostics);
        let inputs = ExceptionPathInputs::new(&func);
        let (stacks, _, _) = exception_region_path_authority(&inputs).unwrap();
        assert!(
            !stacks.contains_key(&113),
            "dead repoll must not save its own reachability"
        );
        let mut observer_count = 0;
        for (position, op) in iter_ops(&func) {
            if original_kind(op) == Some(molt_ir::OpKind::ExceptionLastPending) {
                observer_count += 1;
                assert!(!facts.match_refs[&op.results[0]].releases.is_empty());
            }
            if op.opcode == OpCode::StateTransition {
                assert_eq!(
                    facts.lexical_handler_before(position),
                    Ok(ExceptionBoundaryHandler::Unreachable)
                );
            }
        }
        assert_eq!(
            observer_count, 1,
            "the actual exception observer must survive optimization"
        );
    }
}

/// A coroutine handler whose block the frame split prefixes with slot
/// releases (`const_none; closure_store`) before its `try_end`.
fn prefixed_lazy_handler_function(declared: bool) -> TirFunction {
    let mut func = TirFunction::new(
        "prefixed_lazy_handler".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let handler = func.fresh_block();
    func.label_id_map.insert(handler.0, 21);
    let mut start = try_start(21);
    if declared {
        start.attrs.insert(
            molt_ir::ir_schema::LAZY_HANDLER_LEVEL_ATTR.into(),
            AttrValue::Bool(true),
        );
    }
    func.blocks.get_mut(&func.entry_block).unwrap().ops = vec![start, check_exception(21)];
    func.blocks.get_mut(&func.entry_block).unwrap().terminator =
        Terminator::Return { values: vec![] };
    let none = func.fresh_value();
    let mut release = op(OpCode::ClosureStore);
    release.operands = vec![none];
    let mut constant = op(OpCode::ConstNone);
    constant.results = vec![none];
    func.blocks.insert(
        handler,
        TirBlock {
            id: handler,
            args: vec![],
            ops: vec![
                constant,
                release,
                try_end(21),
                original(molt_ir::OpKind::ExceptionPush, vec![]),
                original(molt_ir::OpKind::ExceptionPop, vec![]),
            ],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    func
}

#[test]
fn a_lazy_region_is_the_one_its_try_start_declares() {
    // The declaration answers, whatever precedes the handler's region end.
    assert_eq!(
        lazy_region_labels(&prefixed_lazy_handler_function(true)),
        BTreeSet::from([21])
    );
    // A handler that opens a level after its region end does not make an
    // undeclared region lazy.
    assert!(lazy_region_labels(&prefixed_lazy_handler_function(false)).is_empty());
}
