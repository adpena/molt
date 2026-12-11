use super::*;
use crate::ir::ParameterCustody::{Borrowed, Transferred};
use crate::tir::function::TirFunction;
use crate::tir::types::TirType;
use molt_ir::FunctionReturnAbi;
use molt_ir::call_binding::KeywordNames;
use molt_ir::function_table::{FunctionRowKind, FunctionTable};
use molt_ir::ir::{ExecutionContextPolicy, ExternFunctionSignature};

/// `def two_args(x, memo)`.
fn two_args() -> PythonSignature {
    PythonSignature {
        positional: vec!["x".into(), "memo".into()],
        positional_only: 0,
        keyword_only: Vec::new(),
        positional_defaults: 0,
        keyword_only_defaults: Vec::new(),
        var_positional: false,
        var_keyword: false,
    }
}

/// A caller holding one proven `call_keywords` of row 0 over its argument
/// words: `names` keyword values after `positional` positional ones.
fn caller(names: &[&str], positional: usize, carried: Option<&PythonSignature>) -> TirFunction {
    let supplied = positional + names.len();
    let mut caller = TirFunction::new(
        "caller".into(),
        vec![TirType::DynBox; 1 + supplied],
        TirType::DynBox,
        FunctionReturnAbi::Value,
    );
    let result = caller.fresh_value();
    let operands: Vec<ValueId> = (0..=supplied as u32).map(ValueId).collect();
    let mut call = TirOp::new(OpCode::Call, operands, vec![result]);
    call.origin = Some(OpKind::CallKeywords);
    call.callee = Some(FunctionId(0));
    call.set_proven_target(true);
    let carried = carried.map(|signature| signature.map_names(|name| caller.intern_name(name)));
    call.set_python_signature(carried.as_ref());
    call.set_keyword_names(Some(KeywordNames(
        names.iter().map(|name| caller.intern_name(name)).collect(),
    )));
    let mut custody = vec![Transferred; 1 + supplied];
    custody[0] = Borrowed;
    call.set_argument_custody(&custody);
    let entry = caller.entry_block;
    caller.block_mut(entry).ops.push(call);
    caller
}

/// Row 0 `two_args`, row 1 the defining chunk (its `func_new` publishes the
/// signature when `publish`), row 2 the caller.
fn module(names: &[&str], positional: usize, publish: bool) -> TirModule {
    let callee = TirFunction::new(
        "two_args".into(),
        vec![TirType::DynBox, TirType::DynBox],
        TirType::DynBox,
        FunctionReturnAbi::Value,
    );
    let mut chunk = TirFunction::new(
        "chunk".into(),
        vec![],
        TirType::None,
        FunctionReturnAbi::Void,
    );
    let maker = chunk.fresh_value();
    let mut func_new = TirOp::new(OpCode::Copy, vec![], vec![maker]);
    func_new.origin = Some(OpKind::FuncNew);
    func_new.callee = Some(FunctionId(0));
    if publish {
        let shape = two_args().map_names(|name| chunk.intern_name(name));
        func_new.set_python_signature(Some(&shape));
    }
    let entry = chunk.entry_block;
    chunk.block_mut(entry).ops.push(func_new);
    TirModule::with_own_table("m", vec![callee, chunk, caller(names, positional, None)])
}

fn the_call(module: &TirModule, function: usize) -> &TirOp {
    let caller = &module.functions[function];
    &caller.block(caller.entry_block).ops[0]
}

#[test]
fn a_proven_keyword_call_becomes_the_proven_positional_call() {
    // two_args(memo=%1, x=%2): x is supplied second, bound first.
    let mut module = module(&["memo", "x"], 0, true);
    let report = run(&mut module, None);
    assert_eq!(
        (report.keyword_calls, report.bound, report.refused.len()),
        (1, 1, 0)
    );
    assert_eq!(report.changed, vec![2]);
    let call = the_call(&module, 2);
    assert_eq!(call.origin, Some(OpKind::CallGuarded));
    assert!(call.proven_target());
    assert_eq!(call.keyword_names(), None);
    assert_eq!(call.operands, vec![ValueId(0), ValueId(2), ValueId(1)]);
    assert_eq!(
        call.argument_custody(),
        Some([Borrowed, Transferred, Transferred].as_slice())
    );
}

#[test]
fn a_call_the_binder_refuses_keeps_its_keyword_form_without_a_proof() {
    // two_args(%1, x=%2): x supplied twice; the runtime raises TypeError.
    let mut module = module(&["x"], 1, true);
    let report = run(&mut module, None);
    assert_eq!(report.bound, 0);
    assert_eq!(report.refused.len(), 1);
    assert!(report.refused[0].contains("supplied twice"), "{report:?}");
    let call = the_call(&module, 2);
    assert_eq!(call.origin, Some(OpKind::CallKeywords));
    assert!(!call.proven_target());
    assert!(call.keyword_names().is_some());
    assert_eq!(call.operands, vec![ValueId(0), ValueId(1), ValueId(2)]);
}

#[test]
fn a_callee_whose_signature_reaches_no_call_stays_generic() {
    let mut module = module(&["memo"], 1, false);
    let report = run(&mut module, None);
    assert_eq!(report.bound, 0);
    assert!(report.refused[0].contains("no signature"), "{report:?}");
    assert!(!the_call(&module, 2).proven_target());
}

#[test]
fn the_proof_carries_the_signature_of_a_callee_in_another_document() {
    // Row 0 is an extern declaration: no body, no func_new here; the proven
    // call carries the callee's signature and the linkage row its arity.
    let table = FunctionTable::from_rows([
        ("two_args", FunctionRowKind::Extern),
        ("caller", FunctionRowKind::Body),
    ]);
    let mut module = TirModule::from_document(
        "m",
        table,
        vec![(FunctionId(1), caller(&["memo"], 1, Some(&two_args())))],
    );
    let linkage = vec![
        ExternFunctionSignature {
            arity: 2,
            has_closure: false,
            returns_value: true,
            execution_context: ExecutionContextPolicy::Local,
        },
        ExternFunctionSignature {
            arity: 2,
            has_closure: false,
            returns_value: true,
            execution_context: ExecutionContextPolicy::Local,
        },
    ];
    let report = run(&mut module, Some(&linkage));
    assert_eq!((report.bound, report.refused.len()), (1, 0), "{report:?}");
    let call = the_call(&module, 0);
    assert_eq!(call.origin, Some(OpKind::CallGuarded));
    assert_eq!(
        call.python_signature(),
        None,
        "a bound call drops the carried shape"
    );
    // Without its linkage row the entry is unknown and the call stays generic.
    let mut module = TirModule::from_document(
        "m",
        FunctionTable::from_rows([
            ("two_args", FunctionRowKind::Extern),
            ("caller", FunctionRowKind::Body),
        ]),
        vec![(FunctionId(1), caller(&["memo"], 1, Some(&two_args())))],
    );
    let report = run(&mut module, None);
    assert_eq!(report.bound, 0);
    assert!(report.refused[0].contains("linkage"), "{report:?}");
}

#[test]
fn unproven_and_builder_keyword_calls_are_counted() {
    let mut module = module(&["memo"], 1, true);
    let caller = &mut module.functions[2];
    let entry = caller.entry_block;
    caller.block_mut(entry).ops[0].set_proven_target(false);
    let builder = caller.fresh_value();
    let pushed = caller.fresh_value();
    let mut push = TirOp::new(
        OpCode::Copy,
        vec![builder, ValueId(1), ValueId(2)],
        vec![pushed],
    );
    push.origin = Some(OpKind::CallargsPushKw);
    caller.block_mut(entry).ops.push(push);
    let report = run(&mut module, None);
    assert_eq!(
        (
            report.keyword_calls,
            report.unproven,
            report.bound,
            report.builder_keyword_calls
        ),
        (1, 1, 0, 1)
    );
}

/// `def collect(x, *args, **kw)` as an extern row 0 with a 3-parameter entry,
/// and a caller row 1 whose proven keyword call carries that shape and is
/// followed by its exception check when `observed`.
fn collecting_module(names: &[&str], positional: usize, observed: bool) -> TirModule {
    let signature = PythonSignature {
        positional: vec!["x".into()],
        positional_only: 0,
        keyword_only: Vec::new(),
        positional_defaults: 0,
        keyword_only_defaults: Vec::new(),
        var_positional: true,
        var_keyword: true,
    };
    let mut body = caller(names, positional, Some(&signature));
    if observed {
        let mut check = TirOp::new(OpCode::CheckException, vec![], vec![]);
        check.set_exception_label(Some(7));
        // A call's check is also its async poll (the frontend's shape).
        check.mark_async_work_poll();
        let entry = body.entry_block;
        body.block_mut(entry).ops.push(check);
    }
    TirModule::from_document(
        "m",
        FunctionTable::from_rows([
            ("collect", FunctionRowKind::Extern),
            ("caller", FunctionRowKind::Body),
        ]),
        vec![(FunctionId(1), body)],
    )
}

fn linkage(arity: usize) -> Vec<ExternFunctionSignature> {
    vec![
        ExternFunctionSignature {
            arity,
            has_closure: false,
            returns_value: true,
            execution_context: ExecutionContextPolicy::Local,
        };
        2
    ]
}

#[test]
fn surplus_arguments_and_unmatched_keywords_are_collected_before_the_call() {
    // collect(%1, %2, z=%3, y=%4): x=%1, args=(%2,), kw={"z": %3, "y": %4}.
    let mut module = collecting_module(&["z", "y"], 2, true);
    let report = run(&mut module, Some(&linkage(3)));
    assert_eq!((report.bound, report.refused.len()), (1, 0), "{report:?}");
    let caller = &module.functions[0];
    let ops = &caller.block(caller.entry_block).ops;
    let opcodes: Vec<OpCode> = ops.iter().map(|op| op.opcode).collect();
    assert_eq!(
        opcodes,
        vec![
            OpCode::BuildTuple,
            OpCode::ConstStr,
            OpCode::ConstStr,
            OpCode::BuildDict,
            OpCode::CheckException,
            OpCode::Call,
            OpCode::CheckException,
        ]
    );
    assert_eq!(ops[0].operands, vec![ValueId(2)]);
    assert_eq!(ops[1].payload.literal_text_value(), Some("z"));
    assert_eq!(ops[2].payload.literal_text_value(), Some("y"));
    assert_eq!(
        ops[3].operands,
        vec![ops[1].results[0], ValueId(3), ops[2].results[0], ValueId(4)]
    );
    assert_eq!(ops[4].exception_label(), Some(7));
    assert!(
        !ops[4].is_async_work_poll(),
        "the collected arguments' check adds no poll point"
    );
    assert!(ops[6].is_async_work_poll());
    let call = &ops[5];
    assert_eq!(call.origin, Some(OpKind::CallGuarded));
    assert!(call.proven_target());
    assert_eq!(
        call.operands,
        vec![ValueId(0), ValueId(1), ops[0].results[0], ops[3].results[0]]
    );
    assert_eq!(
        call.argument_custody(),
        Some([Borrowed, Transferred, Transferred, Transferred].as_slice())
    );
}

#[test]
fn a_collecting_call_without_its_exception_check_stays_generic() {
    let mut module = collecting_module(&["z"], 1, false);
    let report = run(&mut module, Some(&linkage(3)));
    assert_eq!(report.bound, 0);
    assert!(
        report.refused[0].contains("no exception check"),
        "{report:?}"
    );
    let caller = &module.functions[0];
    let ops = &caller.block(caller.entry_block).ops;
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].origin, Some(OpKind::CallKeywords));
    assert!(!ops[0].proven_target());
}

#[test]
fn captured_fixed_entry_reads_the_live_default_and_preserves_the_original_refusal() {
    use molt_ir::ir::GlobalSlotRef;
    use molt_ir::runtime_fn_generated::RuntimeFn;
    use molt_ir::tir::blocks::Terminator;
    use molt_ir::tir::ops::SourceSite;

    let mut shape = two_args();
    shape.positional_defaults = 1;
    let mut callee = TirFunction::new(
        "provider.f".into(),
        vec![TirType::DynBox; 2],
        TirType::DynBox,
        FunctionReturnAbi::Value,
    );
    callee.set_parameter_custody(&[Transferred, Transferred]);
    // Row 0 is only an extern declaration in this constituent.
    let mut body = TirFunction::new(
        "consumer.run".into(),
        vec![TirType::DynBox],
        TirType::DynBox,
        FunctionReturnAbi::Value,
    );
    let mut slot = GlobalSlotRef {
        module: body.intern_name("provider"),
        index: 4,
        cell: true,
        init_once: true,
    };
    let captured = body.fresh_value();
    body.value_types.insert(captured, TirType::DynBox);
    let mut read = TirOp::new(OpCode::StaticCellLoad, vec![], vec![captured]);
    read.callee = Some(FunctionId(0));
    let shape = shape.map_names(|name| body.intern_name(name));
    read.set_python_signature(Some(&shape));
    read.set_global_slot(Some(slot));
    let result = body.fresh_value();
    body.value_types.insert(result, TirType::DynBox);
    let site = SourceSite {
        line: 12,
        col: Some(5),
        end_col: Some(12),
    };
    let mut call = TirOp::new(OpCode::Call, vec![captured, ValueId(0)], vec![result]);
    call.origin = Some(OpKind::CallFunc);
    call.set_source_site(site);
    call.set_argument_custody(&[Transferred, Transferred]);
    let entry = body.entry_block;
    let block = body.block_mut(entry);
    block.ops.extend([read, call]);
    block.terminator = Terminator::Return {
        values: vec![result],
    };
    let mut rows = vec![(true, callee), (false, body)];
    let mut open = rows.clone();
    slot.init_once = false;
    open[1].1.block_mut(entry).ops[0].set_global_slot(Some(slot));
    assert!(bind_captured_calls(&Default::default(), &mut open).is_empty());
    // A closure-free `func_new` result is its function by SSA identity; a
    // closure's is not, since its cells are not part of the publication.
    let mut made = rows.clone();
    let maker = &mut made[1].1.block_mut(entry).ops[0];
    maker.opcode = OpCode::Copy;
    maker.origin = Some(OpKind::FuncNew);
    maker.set_global_slot(None);
    let mut closure = made.clone();
    closure[1].1.block_mut(entry).ops[0].origin = Some(OpKind::FuncNewClosure);
    assert!(bind_captured_calls(&Default::default(), &mut closure).is_empty());
    assert_eq!(
        bind_captured_calls(&Default::default(), &mut made)
            .iter()
            .collect::<Vec<_>>(),
        [FunctionId(1)]
    );
    let mut different_custody = rows.clone();
    different_custody[0]
        .1
        .set_parameter_custody(&[Borrowed, Transferred]);
    assert!(bind_captured_calls(&Default::default(), &mut different_custody).is_empty());
    let mut guarded = rows.clone();
    let guarded_call = &mut guarded[1].1.block_mut(entry).ops[1];
    guarded_call.origin = Some(OpKind::CallGuarded);
    guarded_call.callee = Some(FunctionId(1));
    assert!(bind_captured_calls(&Default::default(), &mut guarded).is_empty());
    guarded[1].1.block_mut(entry).ops[1].callee = Some(FunctionId(0));
    assert_eq!(
        bind_captured_calls(&Default::default(), &mut guarded)
            .iter()
            .collect::<Vec<_>>(),
        [FunctionId(1)]
    );
    let guarded_body = &guarded[1].1;
    molt_ir::tir::verify::verify_function(guarded_body).unwrap();
    molt_ir::tir::verify::verify_operation_shapes(guarded_body).unwrap();
    let guarded_calls: Vec<_> = guarded_body
        .blocks()
        .flat_map(|block| &block.ops)
        .filter(|op| op.origin == Some(OpKind::CallGuarded))
        .collect();
    assert_eq!(guarded_calls.len(), 2);
    assert_eq!(
        guarded_calls.iter().filter(|op| op.proven_target()).count(),
        1
    );

    assert_eq!(
        bind_captured_calls(&Default::default(), &mut rows)
            .iter()
            .collect::<Vec<_>>(),
        [FunctionId(1)]
    );
    let body = &rows[1].1;
    molt_ir::tir::verify::verify_function(body).unwrap();
    molt_ir::tir::verify::verify_operation_shapes(body).unwrap();
    let ops = || body.blocks().flat_map(|b| &b.ops);
    let probe = ops()
        .find(|op| op.runtime == Some(RuntimeFn::FunctionPositionalDefaultOrCallable))
        .unwrap();
    assert_eq!(probe.source_site(), Some(site));
    let direct = ops()
        .find(|op| op.origin == Some(OpKind::CallGuarded))
        .unwrap();
    assert!(direct.proven_target());
    assert_eq!(direct.callee, Some(FunctionId(0)));
    assert_eq!(
        direct.operands,
        vec![captured, ValueId(0), probe.results[0]]
    );
    assert_eq!(direct.argument_custody(), Some([Transferred; 3].as_slice()));
    let generic = ops()
        .find(|op| op.origin == Some(OpKind::CallFunc))
        .unwrap();
    assert_eq!(generic.operands, vec![captured, ValueId(0)]);
    assert_eq!(generic.source_site(), Some(site));
    assert!(!generic.proven_target());
}

/// A caller of `provider.f(x, memo=<default>)` through an init-once captured
/// cell, with the call's marked async-work observation either in the call's
/// block or past an unconditional edge.
fn observed_captured_call(observation_in_next_block: bool) -> Vec<(bool, TirFunction)> {
    use molt_ir::ir::GlobalSlotRef;
    use molt_ir::tir::blocks::{Terminator, TirBlock};

    let mut shape = two_args();
    shape.positional_defaults = 1;
    let mut callee = TirFunction::new(
        "provider.f".into(),
        vec![TirType::DynBox; 2],
        TirType::DynBox,
        FunctionReturnAbi::Value,
    );
    callee.set_parameter_custody(&[Transferred, Transferred]);
    let mut body = TirFunction::new(
        "consumer.run".into(),
        vec![TirType::DynBox],
        TirType::DynBox,
        FunctionReturnAbi::Value,
    );
    let captured = body.fresh_value();
    body.value_types.insert(captured, TirType::DynBox);
    let mut read = TirOp::new(OpCode::StaticCellLoad, vec![], vec![captured]);
    read.callee = Some(FunctionId(0));
    let shape = shape.map_names(|name| body.intern_name(name));
    read.set_python_signature(Some(&shape));
    read.set_global_slot(Some(GlobalSlotRef {
        module: body.intern_name("provider"),
        index: 4,
        cell: true,
        init_once: true,
    }));
    let result = body.fresh_value();
    body.value_types.insert(result, TirType::DynBox);
    let mut call = TirOp::new(OpCode::Call, vec![captured, ValueId(0)], vec![result]);
    call.origin = Some(OpKind::CallFunc);
    call.set_argument_custody(&[Transferred, Transferred]);
    let mut check = TirOp::new(OpCode::CheckException, vec![], vec![]);
    check.set_exception_label(Some(7));
    check.mark_async_work_poll();
    let entry = body.entry_block;
    let ret = Terminator::Return {
        values: vec![result],
    };
    if observation_in_next_block {
        let next = body.fresh_block();
        body.insert_block(TirBlock {
            id: next,
            args: vec![],
            ops: vec![check],
            terminator: ret,
        });
        let block = body.block_mut(entry);
        block.ops.extend([read, call]);
        block.terminator = Terminator::Branch {
            target: next,
            args: vec![],
        };
    } else {
        let block = body.block_mut(entry);
        block.ops.extend([read, call, check]);
        block.terminator = ret;
    }
    vec![(true, callee), (false, body)]
}

/// HF-1044: the default-binding expansion puts the bound and the original
/// call on disjoint arms into one join. Each arm keeps its own marked
/// observation; none is left in the join, where it would serve two calls.
#[test]
fn each_captured_call_arm_keeps_its_own_async_work_observation() {
    let mut rows = observed_captured_call(false);
    assert_eq!(
        bind_captured_calls(&Default::default(), &mut rows)
            .iter()
            .collect::<Vec<_>>(),
        [FunctionId(1)]
    );
    let body = &rows[1].1;
    let mut arms = 0;
    for block in body.blocks() {
        let calls: Vec<_> = block
            .ops
            .iter()
            .enumerate()
            .filter(|(_, op)| op.opcode == OpCode::Call)
            .collect();
        let polls = block
            .ops
            .iter()
            .filter(|op| op.opcode == OpCode::CheckException && op.is_async_work_poll())
            .count();
        match calls.as_slice() {
            [(index, _)] => {
                arms += 1;
                let next = &block.ops[index + 1];
                assert_eq!(next.opcode, OpCode::CheckException);
                assert!(next.is_async_work_poll());
            }
            [] => assert_eq!(polls, 0, "the join holds no shared observation"),
            _ => panic!("one call per arm"),
        }
    }
    assert_eq!(arms, 2);
}

/// An observation past the call's block cannot be copied into both arms
/// without moving the edge between them: the call stays generic.
#[test]
fn a_captured_call_whose_observation_lies_past_its_block_stays_generic() {
    let mut rows = observed_captured_call(true);
    let before = rows[1].1.clone();
    assert!(bind_captured_calls(&Default::default(), &mut rows).is_empty());
    assert_eq!(rows[1].1.block_count(), before.block_count());
}
