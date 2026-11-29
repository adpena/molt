use super::*;
use crate::ir::ParameterCustody::{Borrowed, Transferred};
use crate::tir::function::TirFunction;
use crate::tir::types::TirType;
use crate::tir::values::ValueId;
use molt_ir::FunctionReturnAbi;
use molt_ir::call_binding::KeywordNames;

/// `def two_args(x, memo)` as row 0, the defining chunk (its `func_new`
/// publishes the signature) as row 1, and a caller as row 2 holding one
/// proven `call_keywords` of `two_args`: `two_args(%p, memo=%k)` written as
/// keywords `names` over the caller's argument words.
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
        func_new.set_python_signature(Some(&PythonSignature {
            positional: vec!["x".into(), "memo".into()],
            positional_only: 0,
            keyword_only: Vec::new(),
            positional_defaults: 0,
            keyword_only_defaults: Vec::new(),
            var_positional: false,
            var_keyword: false,
        }));
    }
    let entry = chunk.entry_block;
    chunk.blocks.get_mut(&entry).unwrap().ops.push(func_new);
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
    call.set_keyword_names(Some(&KeywordNames(
        names.iter().map(|name| (*name).to_owned()).collect(),
    )));
    let mut custody = vec![Transferred; 1 + supplied];
    custody[0] = Borrowed;
    call.set_argument_custody(&custody);
    let entry = caller.entry_block;
    caller.blocks.get_mut(&entry).unwrap().ops.push(call);
    TirModule::with_own_table("m", vec![callee, chunk, caller])
}

fn the_call(module: &TirModule) -> &TirOp {
    let caller = &module.functions[2];
    &caller.blocks[&caller.entry_block].ops[0]
}

#[test]
fn a_proven_keyword_call_becomes_the_proven_positional_call() {
    // two_args(memo=%1, x=%2): x is supplied second, bound first.
    let mut module = module(&["memo", "x"], 0, true);
    let report = run(&mut module);
    assert_eq!((report.bound, report.refused.len()), (1, 0));
    assert_eq!(report.changed, vec![2]);
    let call = the_call(&module);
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
    let report = run(&mut module);
    assert_eq!(report.bound, 0);
    assert_eq!(report.refused.len(), 1);
    assert!(report.refused[0].contains("supplied twice"), "{report:?}");
    let call = the_call(&module);
    assert_eq!(call.origin, Some(OpKind::CallKeywords));
    assert!(!call.proven_target());
    assert!(call.keyword_names().is_some());
    assert_eq!(call.operands, vec![ValueId(0), ValueId(1), ValueId(2)]);
}

#[test]
fn a_callee_whose_signature_this_document_lacks_stays_generic() {
    let mut module = module(&["memo"], 1, false);
    let report = run(&mut module);
    assert_eq!(report.bound, 0);
    assert!(
        report.refused[0].contains("outside this document"),
        "{report:?}"
    );
    assert!(!the_call(&module).proven_target());
}
