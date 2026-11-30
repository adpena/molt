use super::*;
use crate::repr::Repr;
use crate::tir::blocks::Terminator;
use crate::tir::function::TirModule;
use crate::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
use crate::tir::types::TirType;

/// A function `name` whose entry block makes a `Call` to each callee (with a
/// captured result `ValueId`), plus `extra_ops` filler `ConstNone` ops, then
/// returns. Returns the function and the result `ValueId` of the FIRST call.
fn func_calling(
    name: &str,
    ret: TirType,
    callees: &[&str],
    extra_ops: usize,
) -> (TirFunction, Option<ValueId>) {
    let mut func = TirFunction::new(name.into(), vec![], ret, molt_ir::FunctionReturnAbi::Value);
    let entry = func.entry_block;
    // Allocate result ids for each call + filler up front (mutable borrow of
    // `func` must not overlap the block borrow).
    let call_results: Vec<ValueId> = (0..callees.len()).map(|_| func.fresh_value()).collect();
    let filler: Vec<ValueId> = (0..extra_ops).map(|_| func.fresh_value()).collect();
    let first_result = call_results.first().copied();
    let block = func.blocks.get_mut(&entry).unwrap();
    for (callee, &res) in callees.iter().zip(&call_results) {
        let mut attrs = AttrDict::default();
        attrs.insert("s_value".into(), AttrValue::Str((*callee).to_string()));
        block.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Call,
            operands: vec![],
            results: vec![res],
            attrs,
            source_span: None,
        });
    }
    for v in filler {
        block.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::ConstNone,
            operands: vec![],
            results: vec![v],
            attrs: AttrDict::default(),
            source_span: None,
        });
    }
    block.terminator = Terminator::Return { values: vec![] };
    (func, first_result)
}

/// A trivial inlinable leaf: a single `ConstNone` op + `Return`. No calls, no
/// handlers, small.
fn leaf_callee(name: &str, ret: TirType) -> TirFunction {
    let mut f = TirFunction::new(name.into(), vec![], ret, molt_ir::FunctionReturnAbi::Value);
    let entry = f.entry_block;
    let v = f.fresh_value();
    let block = f.blocks.get_mut(&entry).unwrap();
    block.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstNone,
        operands: vec![],
        results: vec![v],
        attrs: AttrDict::default(),
        source_span: None,
    });
    block.terminator = Terminator::Return { values: vec![] };
    f
}

/// A callee with a real exception handler region (`TryStart`/`TryEnd`).
fn callee_with_handlers(name: &str) -> TirFunction {
    let mut f = TirFunction::new(
        name.into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let entry = f.entry_block;
    let block = f.blocks.get_mut(&entry).unwrap();
    for oc in [OpCode::TryStart, OpCode::TryEnd] {
        block.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: oc,
            operands: vec![],
            results: vec![],
            attrs: AttrDict::default(),
            source_span: None,
        });
    }
    block.terminator = Terminator::Return { values: vec![] };
    f
}

fn module(funcs: Vec<TirFunction>) -> TirModule {
    TirModule::decode_spelled("m", funcs)
}

/// Build the precise module table for the function named `caller`.
fn module_table_for(m: &TirModule, caller: &str) -> CallFactsTable {
    let cg = crate::tir::call_graph::named::NamedCallGraph::build(m);
    let summaries = ModuleSummaries::compute(m, &cg);
    let tti = TargetInfo::native_release_fast();
    let func = m
        .functions
        .iter()
        .find(|func| func.name == caller)
        .expect("caller present");
    CallFactsTable::build_for_function(func, m, &cg, &summaries, &tti)
}

// -- target classification (the #71 typed fact) ---------------------------

#[test]
fn static_direct_target_for_defined_callee() {
    let (caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    let m = module(vec![caller, leaf_callee("b", TirType::None)]);
    let table = module_table_for(&m, "a");
    let facts = table.get(res).expect("call site recorded");
    assert_eq!(
        facts.target,
        CallTargetFact::StaticDirect {
            callee: molt_ir::FunctionId(1)
        }
    );
    assert!(facts.target.is_static_direct());
    assert_eq!(facts.target.static_callee(), Some(molt_ir::FunctionId(1)));
}

#[test]
fn opaque_target_for_extern_callee() {
    // `b` is NOT defined in the module → opaque (extern / cross-batch).
    let (caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    let m = module(vec![caller]);
    let table = module_table_for(&m, "a");
    let facts = table.get(res).unwrap();
    assert_eq!(facts.target, CallTargetFact::Opaque);
    assert_eq!(facts.target.static_callee(), None);
}

#[test]
fn opaque_spellings_do_not_gain_module_facts_from_incidental_symbols() {
    for kind in [
        molt_ir::OpKind::CallFunc,
        molt_ir::OpKind::CallFunction,
        molt_ir::OpKind::CallIndirect,
        molt_ir::OpKind::CallBind,
        molt_ir::OpKind::CallGuarded,
        molt_ir::OpKind::InvokeFfi,
    ] {
        for symbol in ["molt_gpu_thread_id", "module_function"] {
            let (mut caller, result) = func_calling("caller", TirType::None, &[symbol], 0);
            caller.blocks.get_mut(&caller.entry_block).unwrap().ops[0].origin = Some(kind);
            let m = module(vec![caller, leaf_callee(symbol, TirType::None)]);
            let table = module_table_for(&m, "caller");
            let facts = table.get(result.unwrap()).unwrap();
            assert_eq!(facts.target, CallTargetFact::Opaque, "{kind}: {symbol}");
            assert_eq!(facts.leaf, FactValue::Unknown, "{kind}: {symbol}");
            assert_eq!(
                facts.inlinable,
                InlineEligibility::Unknown,
                "{kind}: {symbol}"
            );
        }
    }
}

#[test]
fn gpu_named_module_calls_keep_direct_call_facts_without_gpu_provenance() {
    for symbol in [
        "molt_gpu_thread_id",
        "molt_gpu_block_id",
        "molt_gpu_block_dim",
        "molt_gpu_grid_dim",
        "molt_gpu_barrier",
    ] {
        for original in [
            None,
            Some(molt_ir::OpKind::Call),
            Some(molt_ir::OpKind::CallInternal),
        ] {
            let (mut caller, result) = func_calling("caller", TirType::None, &[symbol], 0);
            if let Some(kind) = original {
                caller.blocks.get_mut(&caller.entry_block).unwrap().ops[0].origin = Some(kind);
            }
            let m = module(vec![caller, leaf_callee(symbol, TirType::DynBox)]);
            let table = module_table_for(&m, "caller");
            let facts = table.get(result.unwrap()).unwrap();
            assert_eq!(
                facts.target,
                CallTargetFact::StaticDirect {
                    callee: molt_ir::FunctionId(1)
                },
                "{symbol}: {original:?}"
            );
            assert_eq!(facts.leaf, FactValue::Proven, "{symbol}: {original:?}");
        }
    }
}

#[test]
fn genuine_gpu_calls_remain_opaque_runtime_facts() {
    for (kind, symbol) in [
        (molt_ir::OpKind::GpuThreadId, "molt_gpu_thread_id"),
        (molt_ir::OpKind::GpuBlockId, "molt_gpu_block_id"),
        (molt_ir::OpKind::GpuBlockDim, "molt_gpu_block_dim"),
        (molt_ir::OpKind::GpuGridDim, "molt_gpu_grid_dim"),
        (molt_ir::OpKind::GpuBarrier, "molt_gpu_barrier"),
    ] {
        let (mut caller, result) = func_calling("caller", TirType::None, &[symbol], 0);
        caller.blocks.get_mut(&caller.entry_block).unwrap().ops[0].origin = Some(kind);
        let m = module(vec![caller]);
        let table = module_table_for(&m, "caller");
        let facts = table.get(result.unwrap()).unwrap();
        assert_eq!(facts.target, CallTargetFact::Opaque, "{kind}");
    }
}

// -- leaf ----------------------------------------------------------------

#[test]
fn leaf_callee_proven_leaf() {
    // `a` calls `b`; `b` is a leaf (no calls) → leaf = Proven.
    let (caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    let m = module(vec![caller, leaf_callee("b", TirType::None)]);
    let table = module_table_for(&m, "a");
    assert_eq!(table.get(res).unwrap().leaf, FactValue::Proven);
}

#[test]
fn non_leaf_callee_is_false_leaf() {
    // `a` calls `b`; `b` calls `c` → b is not a leaf → leaf = False (a
    // *decided* negative, not Unknown).
    let (caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    let (b, _) = func_calling("b", TirType::None, &["c"], 0);
    let m = module(vec![caller, b, leaf_callee("c", TirType::None)]);
    let table = module_table_for(&m, "a");
    assert_eq!(table.get(res).unwrap().leaf, FactValue::False);
}

#[test]
fn opaque_target_leaf_is_unknown() {
    // Extern callee → leaf cannot be decided → Unknown (fail-closed), NOT
    // False.
    let (caller, res) = func_calling("a", TirType::None, &["ext"], 0);
    let res = res.unwrap();
    let m = module(vec![caller]);
    let table = module_table_for(&m, "a");
    assert_eq!(table.get(res).unwrap().leaf, FactValue::Unknown);
}

// -- inlinable (single source of truth vs the inliner) -------------------

#[test]
fn inlinable_leaf_is_eligible_and_matches_is_inlineable() {
    let (caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    let b = leaf_callee("b", TirType::None);
    let m = module(vec![caller, b]);
    let cg = crate::tir::call_graph::named::NamedCallGraph::build(&m);
    let summaries = ModuleSummaries::compute(&m, &cg);
    let tti = TargetInfo::native_release_fast();
    let table = CallFactsTable::build_for_function(&m.functions[0], &m, &cg, &summaries, &tti);
    let facts = table.get(res).unwrap();
    assert_eq!(facts.inlinable, InlineEligibility::Eligible);
    // EQUIVALENCE: the side-table eligibility bool == is_inlineable's bool.
    let b_body = m.functions.iter().find(|f| f.name == "b").unwrap();
    assert_eq!(
        facts.inlinable.is_eligible(),
        is_inlineable(molt_ir::FunctionId(1), b_body, &cg, &summaries, &tti)
    );
}

#[test]
fn inlinable_why_not_has_handlers() {
    // `a` calls `b`; `b` has a try/except handler region → WhyNot(HasHandlers).
    let (caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    let m = module(vec![caller, callee_with_handlers("b")]);
    let table = module_table_for(&m, "a");
    let facts = table.get(res).unwrap();
    assert_eq!(
        facts.inlinable,
        InlineEligibility::WhyNot(InlineWhyNot::HasHandlers)
    );
    assert_eq!(facts.inlinable.why_not(), Some(InlineWhyNot::HasHandlers));
    // A handler-bearing callee is NOT no-throw via the callee-handler rule.
    assert_eq!(facts.no_throw, FactValue::Unknown);
}

#[test]
fn inlinable_why_not_recursive() {
    // Direct self-recursion: `a` calls `a`. The recursive set contains `a`,
    // so a call to it is WhyNot(Recursive).
    let (caller, res) = func_calling("a", TirType::None, &["a"], 0);
    let res = res.unwrap();
    let m = module(vec![caller]);
    let table = module_table_for(&m, "a");
    let facts = table.get(res).unwrap();
    // Self-call target IS static-direct (a is defined) and resolves to a's
    // own body, which is in the recursive set.
    assert_eq!(
        facts.inlinable,
        InlineEligibility::WhyNot(InlineWhyNot::Recursive)
    );
}

// -- no_throw ------------------------------------------------------------

#[test]
fn handlerless_leaf_does_not_prove_call_admission_nothrow() {
    // Even a harmless body cannot establish that call admission never raises.
    let (caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    let m = module(vec![caller, leaf_callee("b", TirType::None)]);
    let table = module_table_for(&m, "a");
    assert_eq!(table.get(res).unwrap().no_throw, FactValue::Unknown);
}

#[test]
fn handlerless_raising_and_transitive_calls_never_mint_nothrow_facts() {
    let mut raising = leaf_callee("b", TirType::None);
    let value = raising.blocks[&raising.entry_block].ops[0].results[0];
    raising
        .blocks
        .get_mut(&raising.entry_block)
        .unwrap()
        .ops
        .push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode: OpCode::Raise,
            operands: vec![value],
            results: vec![],
            attrs: AttrDict::default(),
            source_span: None,
        });
    let (transitive, _) = func_calling("b", TirType::None, &["external"], 0);
    for callee in [raising, transitive] {
        assert!(!callee.has_exception_handlers());
        let (caller, result) = func_calling("a", TirType::None, &["b"], 0);
        let result = result.unwrap();
        let local = CallFactsTable::build_local(&caller);
        let table = module_table_for(&module(vec![caller, callee]), "a");
        assert_eq!(local.get(result).unwrap().no_throw, FactValue::Unknown);
        assert_eq!(table.get(result).unwrap().no_throw, FactValue::Unknown);
    }
}

#[test]
fn builtin_names_do_not_prove_argument_admission_or_effects() {
    for name in ["id", "type", "is", "isinstance_fast", "len"] {
        for arity in [0, 1, 3] {
            let mut caller = TirFunction::new(
                "caller".into(),
                vec![],
                TirType::DynBox,
                molt_ir::FunctionReturnAbi::Value,
            );
            let operands: Vec<_> = (0..arity).map(|_| caller.fresh_value()).collect();
            let result = caller.fresh_value();
            let block = caller.blocks.get_mut(&caller.entry_block).unwrap();
            for &operand in &operands {
                block.ops.push(TirOp {
                    origin: None,
                    runtime: None,
                    callee: None,
                    dialect: Dialect::Molt,
                    opcode: OpCode::ConstNone,
                    operands: vec![],
                    results: vec![operand],
                    attrs: AttrDict::default(),
                    source_span: None,
                });
            }
            let mut attrs = AttrDict::default();
            attrs.insert("name".into(), AttrValue::Str(name.into()));
            block.ops.push(TirOp {
                origin: None,
                runtime: None,
                callee: None,
                dialect: Dialect::Molt,
                opcode: OpCode::CallBuiltin,
                operands,
                results: vec![result],
                attrs,
                source_span: None,
            });
            block.terminator = Terminator::Return {
                values: vec![result],
            };
            let local = CallFactsTable::build_local(&caller);
            let table = module_table_for(&module(vec![caller]), "caller");
            assert_eq!(
                local.get(result).unwrap().no_throw,
                FactValue::Unknown,
                "{name}/{arity}"
            );
            assert_eq!(
                table.get(result).unwrap().no_throw,
                FactValue::Unknown,
                "{name}/{arity}"
            );
        }
    }
}

#[test]
fn no_throw_unknown_for_opaque_target() {
    let (caller, res) = func_calling("a", TirType::None, &["ext"], 0);
    let res = res.unwrap();
    let m = module(vec![caller]);
    let table = module_table_for(&m, "a");
    assert_eq!(table.get(res).unwrap().no_throw, FactValue::Unknown);
}

// -- typed_return --------------------------------------------------------

#[test]
fn typed_return_unknown_for_dynbox_result() {
    // The call result's TirType defaults to DynBox (TirFunction::new doesn't
    // type fresh values) → typed_return = None.
    let (caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    let m = module(vec![caller, leaf_callee("b", TirType::None)]);
    let table = module_table_for(&m, "a");
    assert_eq!(table.get(res).unwrap().typed_return, None);
}

#[test]
fn typed_return_some_for_typed_result() {
    // Tag the call result with a concrete I64 type → typed_return = Some.
    let (mut caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    caller.value_types.insert(res, TirType::I64);
    let m = module(vec![caller, leaf_callee("b", TirType::None)]);
    let table = module_table_for(&m, "a");
    // I64 floors to MaybeBigInt in the Phase-0 lattice.
    assert_eq!(
        table.get(res).unwrap().typed_return,
        Some(Repr::MaybeBigInt)
    );
}

// -- intraprocedural floor (Analysis::compute) is fail-closed -------------

#[test]
fn scalar_return_hints_never_authorize_unboxed_call_results() {
    for ty in [TirType::Bool, TirType::F64] {
        let (mut caller, result) = func_calling("a", TirType::None, &["b"], 0);
        let result = result.unwrap();
        caller.value_types.insert(result, ty);
        let local = CallFactsTable::build_local(&caller);
        let m = module(vec![caller, leaf_callee("b", TirType::None)]);
        let interprocedural = module_table_for(&m, "a");
        assert_eq!(local.get(result).unwrap().typed_return, Some(Repr::DynBox));
        assert_eq!(
            interprocedural.get(result).unwrap().typed_return,
            Some(Repr::DynBox)
        );
    }
}

#[test]
fn local_floor_is_fail_closed() {
    // The local floor sees no module: target = Opaque, leaf = Unknown,
    // inlinable = Unknown, no_throw = Unknown (a plain `Call` opcode throws
    // and there is no resolved body) — but typed_return is still local.
    let (mut caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    caller.value_types.insert(res, TirType::Str);
    let table = CallFactsTable::build_local(&caller);
    let facts = table.get(res).unwrap();
    assert_eq!(facts.target, CallTargetFact::Opaque);
    assert_eq!(facts.leaf, FactValue::Unknown);
    assert_eq!(facts.inlinable, InlineEligibility::Unknown);
    assert_eq!(facts.no_throw, FactValue::Unknown);
    // typed_return is purely local → still resolved (Str → DynBox carrier).
    assert_eq!(facts.typed_return, Some(Repr::DynBox));
}

#[test]
fn local_floor_never_out_claims_module_table() {
    // MONOTONICITY: for every recorded call site, the local floor's facts are
    // never *stronger* (more Proven / more StaticDirect) than the precise
    // module table's. This is the soundness contract: a cache miss can only
    // miss an opt, never miscompile.
    let (caller, _) = func_calling("a", TirType::None, &["b", "c"], 1);
    let (b, _) = func_calling("b", TirType::None, &["c"], 0); // non-leaf
    let m = module(vec![caller, b, leaf_callee("c", TirType::None)]);
    let cg = crate::tir::call_graph::named::NamedCallGraph::build(&m);
    let summaries = ModuleSummaries::compute(&m, &cg);
    let tti = TargetInfo::native_release_fast();
    let a_body = m.functions.iter().find(|f| f.name == "a").unwrap();
    let module_table = CallFactsTable::build_for_function(a_body, &m, &cg, &summaries, &tti);
    let local = CallFactsTable::build_local(a_body);
    for (res, mfacts) in module_table.iter() {
        let lfacts = local.get(res).expect("same call sites keyed");
        // The floor's target is always Opaque (weakest).
        assert_eq!(lfacts.target, CallTargetFact::Opaque);
        // The floor never claims Proven where the module table is weaker.
        if lfacts.leaf.is_proven() {
            assert!(mfacts.leaf.is_proven(), "floor out-claimed leaf");
        }
        if lfacts.no_throw.is_proven() {
            assert!(mfacts.no_throw.is_proven(), "floor out-claimed no_throw");
        }
        // The floor never claims Eligible where the module table did not.
        if lfacts.inlinable.is_eligible() {
            assert!(
                mfacts.inlinable.is_eligible(),
                "floor out-claimed inlinable"
            );
        }
    }
}

// -- table mechanics -----------------------------------------------------

#[test]
fn table_records_one_fact_per_call_site() {
    let (caller, _) = func_calling("a", TirType::None, &["b", "c"], 0);
    let m = module(vec![
        caller,
        leaf_callee("b", TirType::None),
        leaf_callee("c", TirType::None),
    ]);
    let table = module_table_for(&m, "a");
    assert_eq!(table.len(), 2, "two call sites → two records");
    assert!(!table.is_empty());
}

#[test]
fn fact_value_from_decided_is_proven_or_false_not_unknown() {
    assert_eq!(FactValue::from_decided(true), FactValue::Proven);
    assert_eq!(FactValue::from_decided(false), FactValue::False);
    assert!(FactValue::Proven.is_proven());
    assert!(!FactValue::Unknown.is_proven());
    assert!(!FactValue::False.is_proven());
}

/// `CallGraph::is_defined` must exist for the typed-target resolution (the
/// classifier reads it instead of the private `classify_call_op`'s `defined`
/// set). This pins that public accessor.
#[test]
fn call_graph_is_defined_accessor() {
    let m = module(vec![leaf_callee("b", TirType::None)]);
    let cg = crate::tir::call_graph::named::NamedCallGraph::build(&m);
    assert!(cg.is_defined("b"));
    assert!(!cg.is_defined("nope"));
}

#[test]
fn call_facts_reports_shared_partition_and_frame_inline_reasons() {
    for (partitioned, context, reason) in [
        (
            true,
            molt_ir::ExecutionContextPolicy::None,
            InlineWhyNot::CodegenPartition,
        ),
        // A frame-entering leaf without its entry marker has no describable
        // frame state.
        (
            false,
            molt_ir::ExecutionContextPolicy::Local,
            InlineWhyNot::FrameState(crate::tir::call_facts::FrameStateRefusal::EntryMarker),
        ),
    ] {
        let (caller, result) = func_calling("a", TirType::None, &["b"], 0);
        let mut callee = leaf_callee("b", TirType::None);
        callee.execution_context = context;
        callee.attrs.insert(
            crate::tir::function::CODEGEN_PARTITION_ATTR.into(),
            AttrValue::Bool(partitioned),
        );
        let m = module(vec![caller, callee]);
        let table = module_table_for(&m, "a");
        assert_eq!(
            table.get(result.unwrap()).unwrap().inlinable,
            InlineEligibility::WhyNot(reason)
        );
    }
}

#[test]
fn namespace_acquisition_callbacks_remain_opaque_and_prevent_leaf_proofs() {
    for opcode in [
        OpCode::ModuleGetGlobal,
        OpCode::ModuleGetAttr,
        OpCode::ModuleGetName,
        OpCode::ModuleImportFrom,
    ] {
        let mut caller = TirFunction::new(
            "caller".into(),
            vec![TirType::DynBox, TirType::Str],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let operands = caller.blocks[&caller.entry_block]
            .args
            .iter()
            .map(|argument| argument.id)
            .collect();
        let result = caller.fresh_value();
        let block = caller.blocks.get_mut(&caller.entry_block).unwrap();
        block.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect: Dialect::Molt,
            opcode,
            operands,
            results: vec![result],
            attrs: AttrDict::default(),
            source_span: None,
        });
        block.terminator = Terminator::Return {
            values: vec![result],
        };
        let local = CallFactsTable::build_local(&caller);
        let m = module(vec![caller]);
        let graph = crate::tir::call_graph::named::NamedCallGraph::build(&m);
        assert!(graph.makes_any_call("caller"), "{opcode:?}");
        assert!(graph.has_opaque_call("caller"), "{opcode:?}");
        assert!(!graph.leaf_functions().contains("caller"), "{opcode:?}");
        let module_table = module_table_for(&m, "caller");
        for facts in [local.get(result), module_table.get(result)] {
            let facts = facts.expect("callback-capable namespace acquisition records call facts");
            assert_eq!(facts.target, CallTargetFact::Opaque, "{opcode:?}");
            assert_eq!(facts.leaf, FactValue::Unknown, "{opcode:?}");
            assert_eq!(facts.no_throw, FactValue::Unknown, "{opcode:?}");
            assert_eq!(facts.inlinable, InlineEligibility::Unknown, "{opcode:?}");
        }
    }
}

// -- escape summaries (design 79, fact 2) ---------------------------------

#[test]
fn a_call_carries_its_callees_no_alloc_summary() {
    let (caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    let m = module(vec![caller, leaf_callee("b", TirType::None)]);
    let facts = module_table_for(&m, "a");
    let facts = facts.get(res).unwrap();
    assert_eq!(facts.no_alloc, FactValue::Proven);
    assert!(facts.args_noescape.is_empty(), "the call passes no operand");
}

#[test]
fn a_call_into_an_allocating_callee_proves_nothing() {
    let (caller, res) = func_calling("a", TirType::None, &["b"], 0);
    let res = res.unwrap();
    let mut b = leaf_callee("b", TirType::None);
    let list = b.fresh_value();
    let entry = b.entry_block;
    b.blocks.get_mut(&entry).unwrap().ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::BuildList,
        operands: vec![],
        results: vec![list],
        attrs: AttrDict::default(),
        source_span: None,
    });
    let m = module(vec![caller, b]);
    let table = module_table_for(&m, "a");
    assert_eq!(table.get(res).unwrap().no_alloc, FactValue::Unknown);
    let local = CallFactsTable::build_local(&m.functions[0]);
    assert_eq!(local.get(res).unwrap().no_alloc, FactValue::Unknown);
}
