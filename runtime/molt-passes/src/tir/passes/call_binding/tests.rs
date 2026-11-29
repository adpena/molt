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
    call.set_python_signature(carried);
    call.set_keyword_names(Some(&KeywordNames(
        names.iter().map(|name| (*name).to_owned()).collect(),
    )));
    let mut custody = vec![Transferred; 1 + supplied];
    custody[0] = Borrowed;
    call.set_argument_custody(&custody);
    let entry = caller.entry_block;
    caller.blocks.get_mut(&entry).unwrap().ops.push(call);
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
        func_new.set_python_signature(Some(&two_args()));
    }
    let entry = chunk.entry_block;
    chunk.blocks.get_mut(&entry).unwrap().ops.push(func_new);
    TirModule::with_own_table("m", vec![callee, chunk, caller(names, positional, None)])
}

fn the_call(module: &TirModule, function: usize) -> &TirOp {
    let caller = &module.functions[function];
    &caller.blocks[&caller.entry_block].ops[0]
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
        Some(vec![Borrowed, Transferred, Transferred])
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
    caller.blocks.get_mut(&entry).unwrap().ops[0].set_proven_target(false);
    let builder = caller.fresh_value();
    let pushed = caller.fresh_value();
    let mut push = TirOp::new(
        OpCode::Copy,
        vec![builder, ValueId(1), ValueId(2)],
        vec![pushed],
    );
    push.origin = Some(OpKind::CallargsPushKw);
    caller.blocks.get_mut(&entry).unwrap().ops.push(push);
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
