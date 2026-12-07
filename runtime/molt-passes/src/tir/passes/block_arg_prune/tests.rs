use crate::tir::blocks::{Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::ops::{AttrDict, AttrValue, OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::{TirValue, ValueId};

use super::run;

fn arg(id: ValueId, ty: TirType) -> TirValue {
    TirValue { id, ty }
}

fn copy(operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    TirOp::new(OpCode::Copy, operands, results)
}

fn check_exception(label: i64, operands: Vec<ValueId>) -> TirOp {
    let mut attrs = AttrDict::default();
    attrs.insert("value".into(), AttrValue::Int(label));
    TirOp::new(OpCode::CheckException, operands, vec![]).with_attrs(attrs)
}

fn try_start(label: i64, operands: Vec<ValueId>) -> TirOp {
    let mut attrs = AttrDict::default();
    attrs.insert("value".into(), AttrValue::Int(label));
    TirOp::new(OpCode::TryStart, operands, vec![]).with_attrs(attrs)
}

fn add_type(func: &mut TirFunction, id: ValueId, ty: TirType) {
    func.value_types.insert(id, ty);
}

#[test]
fn prunes_unused_branch_block_arg_and_incoming_payload() {
    let mut func = TirFunction::new(
        "branch_prune".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let join = func.fresh_block();
    let used = func.fresh_value();
    let dead = func.fresh_value();
    let out = func.fresh_value();
    for value in [used, dead, out] {
        add_type(&mut func, value, TirType::I64);
    }

    func.block_mut(entry).terminator = Terminator::Branch {
        target: join,
        args: vec![used, dead],
    };
    func.insert_block(TirBlock {
        id: join,
        args: vec![arg(used, TirType::I64), arg(dead, TirType::I64)],
        ops: vec![copy(vec![used], vec![out])],
        terminator: Terminator::Return { values: vec![out] },
    });

    let stats = run(&mut func);
    assert_eq!(stats.values_changed, 2);
    assert_eq!(func.block(join).args.len(), 1);
    assert_eq!(func.block(join).args[0].id, used);
    assert!(!func.value_types.contains_key(&dead));
    let Terminator::Branch { args, .. } = &func.block(entry).terminator else {
        panic!("expected entry branch");
    };
    assert_eq!(args, &vec![used]);
}

#[test]
fn prunes_cond_branch_payloads_on_each_matching_edge() {
    let mut func = TirFunction::new(
        "cond_prune".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let then_block = func.fresh_block();
    let else_block = func.fresh_block();
    let cond = func.fresh_value();
    let then_used = func.fresh_value();
    let then_dead = func.fresh_value();
    let else_dead = func.fresh_value();
    let out = func.fresh_value();
    for value in [cond, then_used, then_dead, else_dead, out] {
        add_type(&mut func, value, TirType::I64);
    }
    func.block_mut(entry).terminator = Terminator::CondBranch {
        cond,
        then_block,
        then_args: vec![then_used, then_dead],
        else_block,
        else_args: vec![else_dead],
    };
    func.insert_block(TirBlock {
        id: then_block,
        args: vec![arg(then_used, TirType::I64), arg(then_dead, TirType::I64)],
        ops: vec![copy(vec![then_used], vec![out])],
        terminator: Terminator::Return { values: vec![out] },
    });
    func.insert_block(TirBlock {
        id: else_block,
        args: vec![arg(else_dead, TirType::I64)],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    });

    let stats = run(&mut func);
    assert_eq!(stats.values_changed, 4);
    let Terminator::CondBranch {
        then_args,
        else_args,
        ..
    } = &func.block(entry).terminator
    else {
        panic!("expected cond branch");
    };
    assert_eq!(then_args, &vec![then_used]);
    assert!(else_args.is_empty());
    assert_eq!(func.block(then_block).args.len(), 1);
    assert!(func.block(else_block).args.is_empty());
}

#[test]
fn prunes_switch_payloads_on_cases_and_default() {
    let mut func = TirFunction::new(
        "switch_prune".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let case_block = func.fresh_block();
    let default_block = func.fresh_block();
    let selector = func.fresh_value();
    let case_used = func.fresh_value();
    let case_dead = func.fresh_value();
    let default_dead = func.fresh_value();
    let out = func.fresh_value();
    for value in [selector, case_used, case_dead, default_dead, out] {
        add_type(&mut func, value, TirType::I64);
    }
    func.block_mut(entry).terminator = Terminator::Switch {
        value: selector,
        cases: vec![(0, case_block, vec![case_used, case_dead])],
        default: default_block,
        default_args: vec![default_dead],
    };
    func.insert_block(TirBlock {
        id: case_block,
        args: vec![arg(case_used, TirType::I64), arg(case_dead, TirType::I64)],
        ops: vec![copy(vec![case_used], vec![out])],
        terminator: Terminator::Return { values: vec![out] },
    });
    func.insert_block(TirBlock {
        id: default_block,
        args: vec![arg(default_dead, TirType::I64)],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    });

    let stats = run(&mut func);
    assert_eq!(stats.values_changed, 4);
    assert_eq!(func.block(case_block).args.len(), 1);
    assert_eq!(func.block(case_block).args[0].id, case_used);
    assert!(func.block(default_block).args.is_empty());
    let Terminator::Switch {
        value,
        cases,
        default_args,
        ..
    } = &func.block(entry).terminator
    else {
        panic!("expected switch");
    };
    assert_eq!(*value, selector);
    assert_eq!(cases[0].2, vec![case_used]);
    assert!(default_args.is_empty());
}

#[test]
fn prunes_unused_check_exception_handler_payloads() {
    let mut func = TirFunction::new(
        "exception_prune".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let handler = func.fresh_block();
    let used = func.fresh_value();
    let dead = func.fresh_value();
    let out = func.fresh_value();
    for value in [used, dead, out] {
        add_type(&mut func, value, TirType::DynBox);
    }
    func.label_id_map.insert(handler.0, 99);
    func.block_mut(entry).ops = vec![check_exception(99, vec![used, dead])];
    func.block_mut(entry).terminator = Terminator::Return { values: vec![] };
    func.insert_block(TirBlock {
        id: handler,
        args: vec![arg(used, TirType::DynBox), arg(dead, TirType::DynBox)],
        ops: vec![copy(vec![used], vec![out])],
        terminator: Terminator::Return { values: vec![out] },
    });

    let stats = run(&mut func);
    assert_eq!(stats.values_changed, 2);
    assert_eq!(func.block(handler).args.len(), 1);
    assert_eq!(func.block(entry).ops[0].operands, vec![used]);
}

#[test]
fn prunes_unused_try_start_handler_payloads() {
    let mut func = TirFunction::new(
        "try_start_prune".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let handler = func.fresh_block();
    let used = func.fresh_value();
    let dead = func.fresh_value();
    let out = func.fresh_value();
    for value in [used, dead, out] {
        add_type(&mut func, value, TirType::DynBox);
    }
    func.label_id_map.insert(handler.0, 77);
    func.block_mut(entry).ops = vec![try_start(77, vec![used, dead])];
    func.block_mut(entry).terminator = Terminator::Return { values: vec![] };
    func.insert_block(TirBlock {
        id: handler,
        args: vec![arg(used, TirType::DynBox), arg(dead, TirType::DynBox)],
        ops: vec![copy(vec![used], vec![out])],
        terminator: Terminator::Return { values: vec![out] },
    });

    let stats = run(&mut func);
    assert_eq!(stats.values_changed, 2);
    assert_eq!(func.block(handler).args.len(), 1);
    assert_eq!(func.block(handler).args[0].id, used);
    assert_eq!(func.block(entry).ops[0].operands, vec![used]);
}

#[test]
fn prunes_state_dispatch_payloads() {
    let mut func = TirFunction::new(
        "state_prune".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let resume = func.fresh_block();
    let default = func.fresh_block();
    let used = func.fresh_value();
    let dead = func.fresh_value();
    for value in [used, dead] {
        add_type(&mut func, value, TirType::DynBox);
    }
    func.block_mut(entry).terminator = Terminator::StateDispatch {
        cases: vec![(1, resume, vec![used, dead])],
        default,
        default_args: vec![dead],
    };
    func.insert_block(TirBlock {
        id: resume,
        args: vec![arg(used, TirType::DynBox), arg(dead, TirType::DynBox)],
        ops: vec![],
        terminator: Terminator::Return { values: vec![used] },
    });
    func.insert_block(TirBlock {
        id: default,
        args: vec![arg(dead, TirType::DynBox)],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    });

    let stats = run(&mut func);
    assert_eq!(stats.values_changed, 4);
    let Terminator::StateDispatch {
        cases,
        default_args,
        ..
    } = &func.block(entry).terminator
    else {
        panic!("expected state dispatch");
    };
    assert_eq!(cases[0].2, vec![used]);
    assert!(default_args.is_empty());
    assert_eq!(func.block(resume).args.len(), 1);
    assert!(func.block(default).args.is_empty());
}

#[test]
fn never_prunes_entry_parameters() {
    let mut func = TirFunction::new(
        "entry_params".into(),
        vec![TirType::I64, TirType::I64],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    func.block_mut(func.entry_block).terminator = Terminator::Return { values: vec![] };

    let stats = run(&mut func);
    assert_eq!(stats.values_changed, 0);
    assert_eq!(func.block(func.entry_block).args.len(), 2);
}

#[test]
fn fixed_point_prunes_forwarded_dead_arg_chain() {
    let mut func = TirFunction::new(
        "chain_prune".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let entry = func.entry_block;
    let middle = func.fresh_block();
    let exit = func.fresh_block();
    let forwarded = func.fresh_value();
    add_type(&mut func, forwarded, TirType::DynBox);
    func.block_mut(entry).terminator = Terminator::Branch {
        target: middle,
        args: vec![forwarded],
    };
    func.insert_block(TirBlock {
        id: middle,
        args: vec![arg(forwarded, TirType::DynBox)],
        ops: vec![],
        terminator: Terminator::Branch {
            target: exit,
            args: vec![forwarded],
        },
    });
    func.insert_block(TirBlock {
        id: exit,
        args: vec![arg(forwarded, TirType::DynBox)],
        ops: vec![],
        terminator: Terminator::Return { values: vec![] },
    });

    let stats = run(&mut func);
    assert_eq!(stats.values_changed, 4);
    assert!(func.block(middle).args.is_empty());
    assert!(func.block(exit).args.is_empty());
    let Terminator::Branch { args, .. } = &func.block(entry).terminator else {
        panic!("expected branch");
    };
    assert!(args.is_empty());
    let Terminator::Branch { args, .. } = &func.block(middle).terminator else {
        panic!("expected branch");
    };
    assert!(args.is_empty());
}

#[test]
fn keeps_arg_used_only_in_dominated_descendant() {
    let mut func = TirFunction::new(
        "descendant_use".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Value,
    );
    let entry = func.entry_block;
    let carrier = func.fresh_block();
    let use_block = func.fresh_block();
    let src = func.fresh_value();
    let phi = func.fresh_value();
    let out = func.fresh_value();
    for value in [src, phi, out] {
        add_type(&mut func, value, TirType::DynBox);
    }

    func.block_mut(entry).ops = vec![copy(vec![], vec![src])];
    func.block_mut(entry).terminator = Terminator::Branch {
        target: carrier,
        args: vec![src],
    };
    func.insert_block(TirBlock {
        id: carrier,
        args: vec![arg(phi, TirType::DynBox)],
        ops: vec![],
        terminator: Terminator::Branch {
            target: use_block,
            args: vec![],
        },
    });
    func.insert_block(TirBlock {
        id: use_block,
        args: vec![],
        ops: vec![copy(vec![phi], vec![out])],
        terminator: Terminator::Return { values: vec![out] },
    });

    let stats = run(&mut func);
    assert_eq!(stats.values_changed, 0);
    assert_eq!(func.block(carrier).args.len(), 1);
    let Terminator::Branch { args, .. } = &func.block(entry).terminator else {
        panic!("expected entry branch");
    };
    assert_eq!(args, &vec![src]);
}
