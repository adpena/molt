use molt_backend::tir::lower_from_simple::lower_to_tir_for_target;
use molt_backend::tir::lower_to_simple::lower_to_simple_ir;
use molt_backend::tir::passes::run_pipeline;
use molt_backend::tir::target_info::TargetInfo;
use molt_backend::tir::type_refine::refine_types;
use molt_backend::tir::verify::verify_function;
use molt_backend::{CompileOutput, FunctionIR, OpIR, SimpleBackend, SimpleIR};
use object::{Object, ObjectSymbol};

#[path = "support/calling_program.rs"]
mod calling_program;

fn op(kind: molt_ir::OpKind) -> OpIR {
    OpIR::new(kind)
}

/// Compile a standalone codegen object for inspection.
///
/// These tests compile a single function to an object purely to inspect the
/// emitted symbols; the object is never linked into a final binary. Such
/// objects must NOT emit the per-app `molt_app_resolve_callable` resolver —
/// emitting it would demand the linked runtime staticlib's intrinsic-symbol
/// set (`MOLT_RUNTIME_CALLABLE_SYMBOLS`), which a unit-level codegen test
/// neither has nor needs. Production uses the identical opt-out for every
/// non-primary object (stdlib-cache / batch objects; see
/// `runtime/molt-backend/src/main.rs`). The `cfg(test)` carve-out in
/// `RuntimeCallableSymbols::required_symbols` only covers *in-crate* unit tests;
/// integration tests link `molt-backend` as a non-test library, so they take
/// the canonical `emit_app_callable_resolver = false` path instead.
///
/// Codegen still admits each runtime call against the linked runtime's
/// callable set (9e982dca42), so the request selects every runtime entry, as
/// the CLI does for a linked runtime.
fn compile_standalone(ir: SimpleIR) -> CompileOutput {
    let mut backend = SimpleBackend::with_compiler_resources(
        None,
        linked_runtime_environment(),
        Default::default(),
        Default::default(),
    );
    backend.emit_app_callable_resolver = false;
    backend.compile(ir)
}

/// A request environment whose admitted callable set is the whole runtime;
/// the request keeps the admitted set, so the file is gone before codegen.
fn linked_runtime_environment() -> std::sync::Arc<molt_ir::backend_environment::BackendEnvironment>
{
    use molt_ir::backend_environment::BackendEnvironment;
    use molt_ir::runtime_fn_generated::RuntimeFn;
    let path = std::env::temp_dir().join(format!(
        "molt-loop-join-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let symbols: Vec<&str> = RuntimeFn::ALL.iter().map(|f| f.symbol()).collect();
    let digest = calling_program::write_symbols(&path, &symbols);
    let request = serde_json::json!({
        "MOLT_RUNTIME_CALLABLE_SYMBOLS": path,
        "MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256": digest,
    });
    let environment = std::sync::Arc::new(
        BackendEnvironment::default()
            .from_request(request.as_object().expect("request object"))
            .expect("admitted request environment"),
    );
    molt_ir::runtime_callable_symbols::RuntimeCallableSymbols::capture(&environment);
    std::fs::remove_file(&path).expect("remove selected runtime exports");
    environment
}

/// Assert that `func_name` was lowered to a real, defined symbol in the
/// emitted object — the structural successor to the old
/// `output.trap_stub_names.is_empty()` check.
///
/// The native backend no longer has a trap-stub fallback (removed in
/// `e067fbf5f` "native: fail closed on codegen failures"). It now *fails
/// closed*: if a function cannot be compiled, `SimpleBackend::compile` panics
/// ("Cranelift compilation failed for `…`" or "native backend left … exported
/// function declaration(s) undefined") rather than emitting an object with a
/// runtime-aborting trap-stub body. The original tests asserted "this program
/// produced no trap-stub fallbacks"; the equivalent invariant today is that
/// `compile` returns at all *and* the function under test is present as a
/// defined (non-undefined) Export symbol — a trap-stubbed function never
/// reaches this state because codegen aborts first.
fn assert_function_compiled(bytes: &[u8], func_name: &str) {
    let file = object::File::parse(bytes).expect("backend must emit a parseable object file");
    let defined = file.symbols().any(|symbol| {
        symbol_matches(symbol.name().ok(), func_name)
            && symbol.is_definition()
            && !symbol.is_undefined()
    });
    assert!(
        defined,
        "function `{func_name}` must be emitted as a defined symbol (no trap-stub fallback); \
         present symbols: {:?}",
        file.symbols()
            .filter_map(|s| s.name().ok().map(str::to_string))
            .collect::<Vec<_>>()
    );
}

/// Compare an object-file symbol name against an unmangled function name.
///
/// Mach-O (macOS) prefixes C-ABI symbols with a leading underscore in the
/// object's symbol table (`_foo`), while ELF (Linux) does not (`foo`). The
/// `object` crate surfaces the raw table name, so accept either form to keep
/// the assertion target-portable. A compiled function's physical symbol
/// carries the attached execution-context ABI suffix.
fn symbol_matches(symbol_name: Option<&str>, func_name: &str) -> bool {
    let physical = format!(
        "{func_name}{}",
        molt_codegen_abi::ATTACHED_EXECUTION_CONTEXT_ABI_SUFFIX
    );
    match symbol_name {
        Some(name) => name == physical || name.strip_prefix('_') == Some(physical.as_str()),
        None => false,
    }
}

fn roundtrip_compile(func: FunctionIR) -> CompileOutput {
    let target = TargetInfo::native_release_fast();
    let mut typed = lower_to_tir_for_target(&Default::default(), &func, &target);
    refine_types(&mut typed);
    let _stats = run_pipeline(&Default::default(), &mut typed, &target);
    refine_types(&mut typed);
    verify_function(&typed).expect("typed TIR must verify");
    eprintln!("TYPED_TIR_DEBUG: {typed:#?}");
    let round_tripped = lower_to_simple_ir(&Default::default(), &typed);
    eprintln!("ROUNDTRIPPED_SIMPLE_DEBUG: {round_tripped:#?}");
    let ir = SimpleIR {
        functions: vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: func.name,
            params: func.params,
            ops: round_tripped,
            param_types: func.param_types,
            source_file: func.source_file,
            is_extern: func.is_extern,
            codegen_partition: func.codegen_partition,
            frame_locals_exposed: func.frame_locals_exposed,
            entries_resolved: func.entries_resolved,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: func.parameter_custody.clone(),
            execution_context: func.execution_context,
        }],
        profile: None,
    };
    compile_standalone(ir)
}

#[test]
fn nested_loop_carried_values_with_inner_if_phi_compile() {
    let mut ops: Vec<OpIR> = Vec::new();

    let mut zero = op(molt_ir::OpKind::Const);
    zero.value = Some(0);
    zero.out = Some("zero".to_string());
    ops.push(zero);

    let mut one = op(molt_ir::OpKind::Const);
    one.value = Some(1);
    one.out = Some("one".to_string());
    ops.push(one);

    let mut two = op(molt_ir::OpKind::Const);
    two.value = Some(2);
    two.out = Some("two".to_string());
    ops.push(two);

    let mut outer_stop = op(molt_ir::OpKind::Const);
    outer_stop.value = Some(3);
    outer_stop.out = Some("outer_stop".to_string());
    ops.push(outer_stop);

    let mut inner_stop = op(molt_ir::OpKind::Const);
    inner_stop.value = Some(4);
    inner_stop.out = Some("inner_stop".to_string());
    ops.push(inner_stop);

    let mut acc_init = op(molt_ir::OpKind::Const);
    acc_init.value = Some(0);
    acc_init.out = Some("acc_init".to_string());
    ops.push(acc_init);

    let mut store_acc = op(molt_ir::OpKind::StoreVar);
    store_acc.var = Some("acc".to_string());
    store_acc.args = Some(vec!["acc_init".to_string()]);
    ops.push(store_acc);

    ops.push(op(molt_ir::OpKind::LoopStart));
    let mut outer_idx = op(molt_ir::OpKind::LoopIndexStart);
    outer_idx.args = Some(vec!["zero".to_string()]);
    outer_idx.out = Some("i".to_string());
    ops.push(outer_idx);

    let mut outer_lt = op(molt_ir::OpKind::Lt);
    outer_lt.args = Some(vec!["i".to_string(), "outer_stop".to_string()]);
    outer_lt.out = Some("outer_cond".to_string());
    ops.push(outer_lt);

    let mut outer_break = op(molt_ir::OpKind::LoopBreakIfFalse);
    outer_break.args = Some(vec!["outer_cond".to_string()]);
    ops.push(outer_break);

    ops.push(op(molt_ir::OpKind::LoopStart));
    let mut inner_idx = op(molt_ir::OpKind::LoopIndexStart);
    inner_idx.args = Some(vec!["zero".to_string()]);
    inner_idx.out = Some("j".to_string());
    ops.push(inner_idx);

    let mut inner_lt = op(molt_ir::OpKind::Lt);
    inner_lt.args = Some(vec!["j".to_string(), "inner_stop".to_string()]);
    inner_lt.out = Some("inner_cond".to_string());
    ops.push(inner_lt);

    let mut inner_break = op(molt_ir::OpKind::LoopBreakIfFalse);
    inner_break.args = Some(vec!["inner_cond".to_string()]);
    ops.push(inner_break);

    let mut cmp = op(molt_ir::OpKind::Lt);
    cmp.args = Some(vec!["j".to_string(), "two".to_string()]);
    cmp.out = Some("pick_then".to_string());
    ops.push(cmp);

    let mut if_op = op(molt_ir::OpKind::If);
    if_op.args = Some(vec!["pick_then".to_string()]);
    ops.push(if_op);

    let mut then_val = op(molt_ir::OpKind::Add);
    then_val.args = Some(vec!["i".to_string(), "j".to_string()]);
    then_val.out = Some("then_val".to_string());
    ops.push(then_val);

    ops.push(op(molt_ir::OpKind::Else));

    let mut else_val = op(molt_ir::OpKind::Add);
    else_val.args = Some(vec!["j".to_string(), "one".to_string()]);
    else_val.out = Some("else_val".to_string());
    ops.push(else_val);

    ops.push(op(molt_ir::OpKind::EndIf));

    let mut phi = op(molt_ir::OpKind::Phi);
    phi.out = Some("picked".to_string());
    phi.args = Some(vec!["then_val".to_string(), "else_val".to_string()]);
    ops.push(phi);

    let mut load_acc = op(molt_ir::OpKind::LoadVar);
    load_acc.var = Some("acc".to_string());
    load_acc.out = Some("acc_cur".to_string());
    ops.push(load_acc);

    let mut add_acc = op(molt_ir::OpKind::Add);
    add_acc.args = Some(vec!["acc_cur".to_string(), "picked".to_string()]);
    add_acc.out = Some("acc_next".to_string());
    ops.push(add_acc);

    let mut store_acc_next = op(molt_ir::OpKind::StoreVar);
    store_acc_next.var = Some("acc".to_string());
    store_acc_next.args = Some(vec!["acc_next".to_string()]);
    ops.push(store_acc_next);

    let mut inc_j = op(molt_ir::OpKind::Add);
    inc_j.args = Some(vec!["j".to_string(), "one".to_string()]);
    inc_j.out = Some("j_inc".to_string());
    ops.push(inc_j);

    let mut next_j = op(molt_ir::OpKind::LoopIndexNext);
    next_j.args = Some(vec!["j_inc".to_string()]);
    next_j.out = Some("j".to_string());
    ops.push(next_j);

    ops.push(op(molt_ir::OpKind::LoopContinue));
    ops.push(op(molt_ir::OpKind::LoopEnd));

    let mut inc_i = op(molt_ir::OpKind::Add);
    inc_i.args = Some(vec!["i".to_string(), "one".to_string()]);
    inc_i.out = Some("i_inc".to_string());
    ops.push(inc_i);

    let mut next_i = op(molt_ir::OpKind::LoopIndexNext);
    next_i.args = Some(vec!["i_inc".to_string()]);
    next_i.out = Some("i".to_string());
    ops.push(next_i);

    ops.push(op(molt_ir::OpKind::LoopContinue));
    ops.push(op(molt_ir::OpKind::LoopEnd));

    let mut ret_acc = op(molt_ir::OpKind::Ret);
    ret_acc.args = Some(vec!["acc".to_string()]);
    ops.push(ret_acc);

    let ir = SimpleIR {
        functions: vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "nested_loop_if_phi_regression".to_string(),
            params: Vec::new(),
            ops,
            param_types: None,
            source_file: None,
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: Default::default(),
        }],
        profile: None,
    };

    let output = compile_standalone(ir);
    assert!(!output.bytes.is_empty());
    assert_function_compiled(&output.bytes, "nested_loop_if_phi_regression");
}

#[test]
fn loop_body_if_join_then_continue_compiles() {
    let mut ops: Vec<OpIR> = Vec::new();

    let mut zero = op(molt_ir::OpKind::Const);
    zero.value = Some(0);
    zero.out = Some("zero".to_string());
    ops.push(zero);

    let mut one = op(molt_ir::OpKind::Const);
    one.value = Some(1);
    one.out = Some("one".to_string());
    ops.push(one);

    let mut stop = op(molt_ir::OpKind::Const);
    stop.value = Some(5);
    stop.out = Some("stop".to_string());
    ops.push(stop);

    ops.push(op(molt_ir::OpKind::LoopStart));
    let mut idx = op(molt_ir::OpKind::LoopIndexStart);
    idx.args = Some(vec!["zero".to_string()]);
    idx.out = Some("idx".to_string());
    ops.push(idx);

    let mut cond = op(molt_ir::OpKind::Lt);
    cond.args = Some(vec!["idx".to_string(), "stop".to_string()]);
    cond.out = Some("keep_going".to_string());
    ops.push(cond);

    let mut break_if = op(molt_ir::OpKind::LoopBreakIfFalse);
    break_if.args = Some(vec!["keep_going".to_string()]);
    ops.push(break_if);

    let mut branch_cond = op(molt_ir::OpKind::Lt);
    branch_cond.args = Some(vec!["idx".to_string(), "one".to_string()]);
    branch_cond.out = Some("branch_cond".to_string());
    ops.push(branch_cond);

    let mut if_op = op(molt_ir::OpKind::If);
    if_op.args = Some(vec!["branch_cond".to_string()]);
    ops.push(if_op);

    let mut then_val = op(molt_ir::OpKind::Add);
    then_val.args = Some(vec!["idx".to_string(), "one".to_string()]);
    then_val.out = Some("then_next".to_string());
    ops.push(then_val);

    ops.push(op(molt_ir::OpKind::Else));

    let mut else_val = op(molt_ir::OpKind::Add);
    else_val.args = Some(vec!["idx".to_string(), "stop".to_string()]);
    else_val.out = Some("else_next".to_string());
    ops.push(else_val);

    ops.push(op(molt_ir::OpKind::EndIf));

    let mut phi = op(molt_ir::OpKind::Phi);
    phi.out = Some("joined_next".to_string());
    phi.args = Some(vec!["then_next".to_string(), "else_next".to_string()]);
    ops.push(phi);

    let mut next_idx = op(molt_ir::OpKind::LoopIndexNext);
    next_idx.args = Some(vec!["joined_next".to_string()]);
    next_idx.out = Some("idx".to_string());
    ops.push(next_idx);

    ops.push(op(molt_ir::OpKind::LoopContinue));
    ops.push(op(molt_ir::OpKind::LoopEnd));
    ops.push(op(molt_ir::OpKind::RetVoid));

    let ir = SimpleIR {
        functions: vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "loop_body_if_join_continue".to_string(),
            params: Vec::new(),
            ops,
            param_types: None,
            source_file: None,
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: Default::default(),
        }],
        profile: None,
    };

    let output = compile_standalone(ir);
    assert!(!output.bytes.is_empty());
    assert_function_compiled(&output.bytes, "loop_body_if_join_continue");
}

#[test]
fn tir_roundtrip_loop_body_if_return_then_continue_compiles() {
    let mut ops: Vec<OpIR> = Vec::new();

    let mut zero = op(molt_ir::OpKind::Const);
    zero.value = Some(0);
    zero.out = Some("zero".to_string());
    ops.push(zero);

    let mut one = op(molt_ir::OpKind::Const);
    one.value = Some(1);
    one.out = Some("one".to_string());
    ops.push(one);

    let mut stop = op(molt_ir::OpKind::Const);
    stop.value = Some(3);
    stop.out = Some("stop".to_string());
    ops.push(stop);

    let mut true_val = op(molt_ir::OpKind::ConstBool);
    true_val.value = Some(1);
    true_val.out = Some("true_val".to_string());
    ops.push(true_val);

    let mut false_val = op(molt_ir::OpKind::ConstBool);
    false_val.value = Some(0);
    false_val.out = Some("false_val".to_string());
    ops.push(false_val);

    ops.push(op(molt_ir::OpKind::LoopStart));

    let mut idx = op(molt_ir::OpKind::LoopIndexStart);
    idx.args = Some(vec!["zero".to_string()]);
    idx.out = Some("idx".to_string());
    ops.push(idx);

    let mut cond = op(molt_ir::OpKind::Lt);
    cond.args = Some(vec!["idx".to_string(), "stop".to_string()]);
    cond.out = Some("keep_going".to_string());
    ops.push(cond);

    let mut break_if = op(molt_ir::OpKind::LoopBreakIfFalse);
    break_if.args = Some(vec!["keep_going".to_string()]);
    ops.push(break_if);

    let mut hit = op(molt_ir::OpKind::Eq);
    hit.args = Some(vec!["idx".to_string(), "one".to_string()]);
    hit.out = Some("hit".to_string());
    ops.push(hit);

    let mut if_op = op(molt_ir::OpKind::If);
    if_op.args = Some(vec!["hit".to_string()]);
    ops.push(if_op);

    let mut ret_true = op(molt_ir::OpKind::Ret);
    ret_true.args = Some(vec!["true_val".to_string()]);
    ops.push(ret_true);

    ops.push(op(molt_ir::OpKind::EndIf));

    let mut next_idx = op(molt_ir::OpKind::Add);
    next_idx.args = Some(vec!["idx".to_string(), "one".to_string()]);
    next_idx.out = Some("idx_next".to_string());
    ops.push(next_idx);

    let mut loop_index_next = op(molt_ir::OpKind::LoopIndexNext);
    loop_index_next.args = Some(vec!["idx_next".to_string()]);
    loop_index_next.out = Some("idx".to_string());
    ops.push(loop_index_next);

    ops.push(op(molt_ir::OpKind::LoopContinue));
    ops.push(op(molt_ir::OpKind::LoopEnd));

    let mut ret_false = op(molt_ir::OpKind::Ret);
    ret_false.args = Some(vec!["false_val".to_string()]);
    ops.push(ret_false);

    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "loop_if_return_continue_roundtrip".to_string(),
        params: Vec::new(),
        ops,
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
    };

    let output = roundtrip_compile(func);
    assert!(!output.bytes.is_empty());
    assert_function_compiled(&output.bytes, "loop_if_return_continue_roundtrip");
}

#[test]
fn nested_loop_if_phi_survives_tir_pipeline_without_fallback() {
    let mut ops: Vec<OpIR> = Vec::new();

    let mut zero = op(molt_ir::OpKind::Const);
    zero.value = Some(0);
    zero.out = Some("zero".to_string());
    ops.push(zero);

    let mut one = op(molt_ir::OpKind::Const);
    one.value = Some(1);
    one.out = Some("one".to_string());
    ops.push(one);

    let mut two = op(molt_ir::OpKind::Const);
    two.value = Some(2);
    two.out = Some("two".to_string());
    ops.push(two);

    let mut outer_stop = op(molt_ir::OpKind::Const);
    outer_stop.value = Some(3);
    outer_stop.out = Some("outer_stop".to_string());
    ops.push(outer_stop);

    let mut inner_stop = op(molt_ir::OpKind::Const);
    inner_stop.value = Some(4);
    inner_stop.out = Some("inner_stop".to_string());
    ops.push(inner_stop);

    let mut acc_init = op(molt_ir::OpKind::Const);
    acc_init.value = Some(0);
    acc_init.out = Some("acc_init".to_string());
    ops.push(acc_init);

    let mut store_acc = op(molt_ir::OpKind::StoreVar);
    store_acc.var = Some("acc".to_string());
    store_acc.args = Some(vec!["acc_init".to_string()]);
    ops.push(store_acc);

    ops.push(op(molt_ir::OpKind::LoopStart));
    let mut outer_idx = op(molt_ir::OpKind::LoopIndexStart);
    outer_idx.args = Some(vec!["zero".to_string()]);
    outer_idx.out = Some("i".to_string());
    ops.push(outer_idx);

    let mut outer_lt = op(molt_ir::OpKind::Lt);
    outer_lt.args = Some(vec!["i".to_string(), "outer_stop".to_string()]);
    outer_lt.out = Some("outer_cond".to_string());
    ops.push(outer_lt);

    let mut outer_break = op(molt_ir::OpKind::LoopBreakIfFalse);
    outer_break.args = Some(vec!["outer_cond".to_string()]);
    ops.push(outer_break);

    ops.push(op(molt_ir::OpKind::LoopStart));
    let mut inner_idx = op(molt_ir::OpKind::LoopIndexStart);
    inner_idx.args = Some(vec!["zero".to_string()]);
    inner_idx.out = Some("j".to_string());
    ops.push(inner_idx);

    let mut inner_lt = op(molt_ir::OpKind::Lt);
    inner_lt.args = Some(vec!["j".to_string(), "inner_stop".to_string()]);
    inner_lt.out = Some("inner_cond".to_string());
    ops.push(inner_lt);

    let mut inner_break = op(molt_ir::OpKind::LoopBreakIfFalse);
    inner_break.args = Some(vec!["inner_cond".to_string()]);
    ops.push(inner_break);

    let mut cmp = op(molt_ir::OpKind::Lt);
    cmp.args = Some(vec!["j".to_string(), "two".to_string()]);
    cmp.out = Some("pick_then".to_string());
    ops.push(cmp);

    let mut if_op = op(molt_ir::OpKind::If);
    if_op.args = Some(vec!["pick_then".to_string()]);
    ops.push(if_op);

    let mut then_val = op(molt_ir::OpKind::Add);
    then_val.args = Some(vec!["i".to_string(), "j".to_string()]);
    then_val.out = Some("then_val".to_string());
    ops.push(then_val);

    ops.push(op(molt_ir::OpKind::Else));

    let mut else_val = op(molt_ir::OpKind::Add);
    else_val.args = Some(vec!["j".to_string(), "one".to_string()]);
    else_val.out = Some("else_val".to_string());
    ops.push(else_val);

    ops.push(op(molt_ir::OpKind::EndIf));

    let mut phi = op(molt_ir::OpKind::Phi);
    phi.out = Some("picked".to_string());
    phi.args = Some(vec!["then_val".to_string(), "else_val".to_string()]);
    ops.push(phi);

    let mut load_acc = op(molt_ir::OpKind::LoadVar);
    load_acc.var = Some("acc".to_string());
    load_acc.out = Some("acc_cur".to_string());
    ops.push(load_acc);

    let mut add_acc = op(molt_ir::OpKind::Add);
    add_acc.args = Some(vec!["acc_cur".to_string(), "picked".to_string()]);
    add_acc.out = Some("acc_next".to_string());
    ops.push(add_acc);

    let mut store_acc_next = op(molt_ir::OpKind::StoreVar);
    store_acc_next.var = Some("acc".to_string());
    store_acc_next.args = Some(vec!["acc_next".to_string()]);
    ops.push(store_acc_next);

    let mut inc_j = op(molt_ir::OpKind::Add);
    inc_j.args = Some(vec!["j".to_string(), "one".to_string()]);
    inc_j.out = Some("j_inc".to_string());
    ops.push(inc_j);

    let mut next_j = op(molt_ir::OpKind::LoopIndexNext);
    next_j.args = Some(vec!["j_inc".to_string()]);
    next_j.out = Some("j".to_string());
    ops.push(next_j);

    ops.push(op(molt_ir::OpKind::LoopContinue));
    ops.push(op(molt_ir::OpKind::LoopEnd));

    let mut inc_i = op(molt_ir::OpKind::Add);
    inc_i.args = Some(vec!["i".to_string(), "one".to_string()]);
    inc_i.out = Some("i_inc".to_string());
    ops.push(inc_i);

    let mut next_i = op(molt_ir::OpKind::LoopIndexNext);
    next_i.args = Some(vec!["i_inc".to_string()]);
    next_i.out = Some("i".to_string());
    ops.push(next_i);

    ops.push(op(molt_ir::OpKind::LoopContinue));
    ops.push(op(molt_ir::OpKind::LoopEnd));

    let mut ret_acc = op(molt_ir::OpKind::Ret);
    ret_acc.args = Some(vec!["acc".to_string()]);
    ops.push(ret_acc);

    let func_ir = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "nested_loop_if_phi_direct_tir".to_string(),
        params: Vec::new(),
        ops,
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
    };

    let target = TargetInfo::native_release_fast();
    let mut tir = lower_to_tir_for_target(&Default::default(), &func_ir, &target);
    refine_types(&mut tir);
    let _stats = run_pipeline(&Default::default(), &mut tir, &target);
    refine_types(&mut tir);
    assert!(
        verify_function(&tir).is_ok(),
        "TIR pipeline must verify without backend fallback"
    );
    let roundtripped = lower_to_simple_ir(&Default::default(), &tir);
    assert!(
        !roundtripped.is_empty(),
        "roundtrip should produce lowered ops without fallback"
    );
}
