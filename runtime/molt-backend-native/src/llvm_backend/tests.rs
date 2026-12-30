use super::*;
use crate::llvm_backend::execution_abi::ExecutionModuleExt;
use crate::test_support::cargo_test_artifacts;
use inkwell::context::Context;
use inkwell::values::AnyValue;
use molt_ir::runtime_fn_generated::RuntimeFn;
use object::{Object, ObjectSection, ObjectSymbol};

#[test]
fn llvm_object_admission_binds_the_lowered_body_pipeline_and_target() {
    use molt_ir::backend_environment::BackendEnvironment;
    use std::sync::Arc;

    let artifacts = cargo_test_artifacts::CargoTestArtifacts::new("llvm-object-admission").unwrap();
    let root = TirCacheLocation::Root(artifacts.path().to_path_buf());
    let request = |settings: serde_json::Value| {
        Arc::new(
            BackendEnvironment::default()
                .from_request(settings.as_object().unwrap())
                .unwrap(),
        )
    };
    let environment = request(serde_json::json!({}));
    let ctx = Context::create();
    let lower = |environment, target, optimization, value| {
        let llvm =
            LlvmBackend::new_for_target(environment, &ctx, "cached_module", target, optimization);
        let word = ctx.i32_type();
        let body = llvm
            .module
            .add_function("compiled_body", word.fn_type(&[], false), None);
        llvm.builder
            .position_at_end(ctx.append_basic_block(body, "entry"));
        llvm.builder
            .build_return(Some(&word.const_int(value, false)))
            .unwrap();
        llvm.module.verify().unwrap();
        llvm
    };

    for target in [CodegenTarget::Host, CodegenTarget::Wasm32Wasip1] {
        let llvm = lower(Arc::clone(&environment), target, MoltOptLevel::O3, 42);
        let mut entry = llvm.object_artifact(&root, &Default::default()).unwrap();
        assert!(entry.restore().is_none());
        llvm.optimize().unwrap();
        let bytes = llvm.emit_object().unwrap();
        entry.publish(&bytes);

        let ready = lower(Arc::clone(&environment), target, MoltOptLevel::O3, 42);
        assert_eq!(
            ready
                .object_artifact(&root, &Default::default())
                .unwrap()
                .restore()
                .as_deref(),
            Some(bytes.as_slice()),
        );
        for (opt, value) in [(MoltOptLevel::O3, 43), (MoltOptLevel::O0, 42)] {
            let changed = lower(Arc::clone(&environment), target, opt, value);
            assert!(
                changed
                    .object_artifact(&root, &Default::default())
                    .unwrap()
                    .restore()
                    .is_none()
            );
        }
        let explicit_tir = TirCacheLocation::Directory(artifacts.path().join("tir-only"));
        assert!(
            ready
                .object_artifact(&explicit_tir, &Default::default())
                .is_none()
        );
        let diagnostics = request(serde_json::json!({"MOLT_LLVM_DUMP_IR": "1"}));
        let inspected = lower(diagnostics, target, MoltOptLevel::O3, 42);
        assert!(
            inspected
                .object_artifact(&root, &Default::default())
                .is_none()
        );
    }
}

#[test]
fn refcount_cfg_is_deterministic_and_inlined_at_every_optimization_level() {
    use crate::tir::blocks::{Terminator, TirBlock};
    use crate::tir::function::TirFunction;
    use crate::tir::ops::{OpCode, TirOp};
    use crate::tir::types::TirType;

    let mut first_ir = None;
    for level in [
        MoltOptLevel::O0,
        MoltOptLevel::O1,
        MoltOptLevel::O2,
        MoltOptLevel::O3,
    ] {
        let mut first_object = None;
        for attempt in 0..8 {
            let ctx = Context::create();
            let mut backend = LlvmBackend::new_for_target(
                Default::default(),
                &ctx,
                "rc_determinism",
                CodegenTarget::Host,
                level,
            );
            let mut func = TirFunction::new(
                "rc_determinism".into(),
                vec![TirType::Bool, TirType::DynBox],
                TirType::None,
                molt_ir::FunctionReturnAbi::Void,
            );
            let condition = func.block(func.entry_block).args[0].id;
            let owner = func.block(func.entry_block).args[1].id;
            let left = func.fresh_block();
            let right = func.fresh_block();
            let join = func.fresh_block();
            let rc = |opcode| TirOp::new(opcode, vec![owner], vec![]);
            let entry = func.block_mut(func.entry_block);
            entry.ops.push(rc(OpCode::IncRef));
            entry.terminator = Terminator::CondBranch {
                cond: condition,
                then_block: left,
                then_args: vec![],
                else_block: right,
                else_args: vec![],
            };
            for (id, operations) in [
                (left, vec![rc(OpCode::IncRef), rc(OpCode::DecRef)]),
                (right, vec![rc(OpCode::DecRef), rc(OpCode::IncRef)]),
                (join, vec![rc(OpCode::DecRef)]),
            ] {
                func.insert_block(TirBlock {
                    id,
                    args: vec![],
                    ops: operations,
                    terminator: if id == join {
                        Terminator::Return { values: vec![] }
                    } else {
                        Terminator::Branch {
                            target: join,
                            args: vec![],
                        }
                    },
                });
            }
            // New hash seeds and reversed insertion order cannot change an
            // immutable constituent's bytes. No optimizer rewrites this graph.
            let mut rows: Vec<_> = func.blocks().cloned().collect();
            rows.sort_by_key(|block| block.id.0);
            if attempt % 2 == 0 {
                rows.reverse();
            }
            func.replace_blocks(rows);
            backend.function_repr_facts.insert(
                func.name.clone(),
                crate::representation_plan::ProducerCarrierPlan::build(&func),
            );
            super::lowering::lower_tir_to_llvm(&func, &backend);
            backend.module.verify().unwrap();
            let ir = backend.dump_ir();
            if let Some(expected) = &first_ir {
                assert_eq!(expected, &ir, "unordered TIR storage changed LLVM IR");
            } else {
                first_ir = Some(ir);
            }
            backend.optimize().unwrap();
            let bytes = backend.emit_object().unwrap();
            let object = object::File::parse(bytes.as_slice()).unwrap();
            assert!(
                !object.symbols().any(|symbol| symbol
                    .name()
                    .is_ok_and(|name| name.contains("__molt_inline_"))),
                "alwaysinline must remove RC wrapper symbols at level {level:?}"
            );
            let undefined = crate::test_support::native_object_symbols(&bytes).undefined;
            assert!(
                undefined.contains(RuntimeFn::IncRefObj.linker_symbol())
                    && undefined.contains(RuntimeFn::DecRefObj.linker_symbol()),
                "dynamic cold transitions must survive: {undefined:?}"
            );
            if let Some(expected) = &first_object {
                assert_eq!(
                    expected, &bytes,
                    "identical RC input changed object bytes at level {level:?}"
                );
            } else {
                first_object = Some(bytes);
            }
        }
    }
}

#[test]
fn refcount_sites_past_the_inline_budget_call_one_outlined_transition() {
    use crate::tir::function::TirFunction;
    use crate::tir::ops::{OpCode, TirOp};
    use crate::tir::types::TirType;

    let ctx = Context::create();
    let mut backend = LlvmBackend::new(Default::default(), &ctx, "rc_budget");
    let mut func = TirFunction::new(
        "rc_budget".into(),
        vec![TirType::DynBox],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    let owner = func.block(func.entry_block).args[0].id;
    let sites = 600;
    let entry = func.block_mut(func.entry_block);
    for _ in 0..sites {
        entry
            .ops
            .push(TirOp::new(OpCode::DecRef, vec![owner], vec![]));
    }
    backend.function_repr_facts.insert(
        func.name.clone(),
        crate::representation_plan::ProducerCarrierPlan::build(&func),
    );
    super::lowering::lower_tir_to_llvm(&func, &backend);
    backend.module.verify().unwrap();
    let body = backend
        .module
        .get_compiled_function("rc_budget")
        .expect("lowered function")
        .print_to_string()
        .to_string();
    let calls = |helper: &str| body.matches(&format!("call void @{helper}")).count();
    let inline = calls(
        &molt_ir::runtime_callable_abi_generated::compiled_execution_symbol(
            "__molt_inline_release",
        ),
    );
    let outlined = calls(
        &molt_ir::runtime_callable_abi_generated::compiled_execution_symbol(
            "__molt_outlined_release",
        ),
    );
    assert_eq!(inline + outlined, sites);
    assert_eq!(
        outlined,
        sites - 512,
        "sites past the budget call the outlined copy"
    );
    backend.optimize().unwrap();
    backend.module.verify().unwrap();
}

/// The budget counts inline sites. The run-once prefix of a module body calls
/// the outlined copy, so it leaves the budget to the loop after it (HF-1480).
#[test]
fn outlined_refcount_sites_leave_the_inline_budget_to_a_later_loop() {
    use crate::tir::blocks::{Terminator, TirBlock};
    use crate::tir::function::TirFunction;
    use crate::tir::ops::{OpCode, TirOp};
    use crate::tir::types::TirType;

    let ctx = Context::create();
    let mut backend = LlvmBackend::new(Default::default(), &ctx, "rc_cold_prefix");
    let mut func = TirFunction::new(
        "rc_cold_prefix".into(),
        vec![TirType::DynBox, TirType::Bool],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    func.code_temperature = molt_ir::ir::CodeTemperature::Cold;
    let [owner, again] = [0, 1].map(|index| func.block(func.entry_block).args[index].id);
    let release = || TirOp::new(OpCode::DecRef, vec![owner], vec![]);
    let [repeated, exit] = [(); 2].map(|()| func.fresh_block());
    let sites = 600;
    let entry = func.block_mut(func.entry_block);
    entry.ops.extend((0..sites).map(|_| release()));
    entry.terminator = Terminator::Branch {
        target: repeated,
        args: vec![],
    };
    for (id, ops, terminator) in [
        (
            repeated,
            vec![release()],
            Terminator::CondBranch {
                cond: again,
                then_block: repeated,
                then_args: vec![],
                else_block: exit,
                else_args: vec![],
            },
        ),
        (exit, vec![], Terminator::Return { values: vec![] }),
    ] {
        func.insert_block(TirBlock {
            id,
            args: vec![],
            ops,
            terminator,
        });
    }
    backend.function_repr_facts.insert(
        func.name.clone(),
        crate::representation_plan::ProducerCarrierPlan::build(&func),
    );
    super::lowering::lower_tir_to_llvm(&func, &backend);
    backend.module.verify().unwrap();
    let body = backend
        .module
        .get_compiled_function("rc_cold_prefix")
        .expect("lowered function")
        .print_to_string()
        .to_string();
    let calls = |helper: &str| {
        let symbol = molt_ir::runtime_callable_abi_generated::compiled_execution_symbol(helper);
        body.matches(&format!("call void @{symbol}")).count()
    };
    assert_eq!(
        (
            calls("__molt_inline_release"),
            calls("__molt_outlined_release")
        ),
        (1, sites),
        "{body}"
    );
}

#[test]
fn test_backend_module_name() {
    let ctx = Context::create();
    let backend = LlvmBackend::new(Default::default(), &ctx, "test_module");
    let ir = backend.dump_ir();
    assert!(
        ir.contains("test_module"),
        "IR should contain the module name, got: {ir}"
    );
}

#[test]
fn direct_object_emitter_imports_exact_generated_object_abi_witness() {
    let ctx = Context::create();
    let backend = LlvmBackend::new_for_target(
        Default::default(),
        &ctx,
        "direct_object_abi",
        CodegenTarget::Host,
        MoltOptLevel::O0,
    );
    let bytes = backend.emit_object().expect("direct LLVM object emission");
    let object = object::File::parse(bytes.as_slice()).expect("parse direct LLVM object");
    let pointer_bytes = if object.is_64() { 8 } else { 4 };
    let anchor = object
        .symbols()
        .find(|symbol| {
            symbol.name().is_ok_and(|name| {
                name == crate::GENERATED_OBJECT_ABI_ANCHOR_SYMBOL
                    || (object.format() == object::BinaryFormat::MachO
                        && name.strip_prefix('_')
                            == Some(crate::GENERATED_OBJECT_ABI_ANCHOR_SYMBOL))
            })
        })
        .expect("LLVM generated-object ABI anchor");
    let section = object
        .section_by_index(anchor.section_index().expect("LLVM anchor section"))
        .expect("read LLVM anchor section");
    assert!(section.align() >= pointer_bytes);
    assert_eq!((anchor.address() - section.address()) % pointer_bytes, 0);
    let undefined = crate::test_support::native_object_symbols(&bytes).undefined;
    assert!(
        undefined.contains(molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL),
        "direct LLVM object must import exact selected ABI witness: {undefined:?}"
    );
    let opposite = if molt_codegen_abi::MOLT_REFCOUNT_ATOMIC {
        molt_codegen_abi::GENERATED_OBJECT_ABI_GIL_SYMBOL
    } else {
        molt_codegen_abi::GENERATED_OBJECT_ABI_FREE_THREADED_SYMBOL
    };
    assert!(!undefined.contains(opposite));
}

#[test]
fn wasm32_target_emits_a_relocatable_wasm_object_with_32_bit_pointers() {
    let ctx = Context::create();
    let backend = LlvmBackend::new_for_target(
        Default::default(),
        &ctx,
        "wasm32_object",
        CodegenTarget::Wasm32Wasip1,
        MoltOptLevel::O0,
    );
    // One position-independent object links statically or as a side module.
    assert_eq!(
        backend.target.reloc_mode(),
        inkwell::targets::RelocMode::PIC
    );
    assert_eq!(backend.pointer_sized_int_type().get_bit_width(), 32);
    let layout = backend.module.get_data_layout();
    let layout = layout.as_str().to_str().expect("UTF-8 data layout");
    assert!(layout.contains("p:32:32"), "wasm32 layout: {layout}");
    let bytes = backend.emit_object().expect("wasm32 object emission");
    assert_eq!(
        &bytes[..8],
        b"\0asm\x01\0\0\0",
        "a version-1 WebAssembly module"
    );
    // wasm-ld admits only relocatable objects, which carry a `linking` section.
    assert!(
        bytes
            .windows(b"linking".len())
            .any(|window| window == b"linking"),
        "a relocatable WebAssembly object"
    );
}

#[test]
#[cfg(feature = "native-backend")]
fn scoped_llvm_level_binds_the_effective_native_and_wasm_codegen_identity() {
    use molt_ir::backend_environment::BackendEnvironment;
    for setting in [None, Some("O0"), Some("O1"), Some("O2"), Some("O3")] {
        let mut payload = serde_json::Map::new();
        if let Some(level) = setting {
            payload.insert("MOLT_LLVM_OPT_LEVEL".into(), serde_json::json!(level));
        }
        let environment = std::sync::Arc::new(
            BackendEnvironment::default()
                .from_request(&payload)
                .unwrap(),
        );
        for target in [None, Some("wasm32-wasip1")] {
            let identity = crate::SimpleBackend::object_codegen_identity(
                std::sync::Arc::clone(&environment),
                target,
            );
            let identity = serde_json::to_value(identity).unwrap();
            assert_eq!(
                identity["llvm_target"]["optimization"],
                setting.unwrap_or("O3")
            );
        }
    }
    for invalid in ["", "O4", "speed"] {
        assert!(serde_json::from_value::<MoltOptLevel>(serde_json::json!(invalid)).is_err());
    }
}

#[test]
fn test_create_target_machine_all_levels() {
    let ctx = Context::create();
    let backend = LlvmBackend::new(Default::default(), &ctx, "tm_test");
    assert_eq!(
        backend.target.reloc_mode(),
        inkwell::targets::RelocMode::PIC,
        "LLVM object emission must stay PIC-compatible for the shared runtime link path"
    );
    for (level, pipeline, machine) in [
        (MoltOptLevel::O0, "default<O0>", OptimizationLevel::None),
        (MoltOptLevel::O1, "default<O1>", OptimizationLevel::Less),
        (MoltOptLevel::O2, "default<O2>", OptimizationLevel::Default),
        (
            MoltOptLevel::O3,
            "default<O3>",
            OptimizationLevel::Aggressive,
        ),
    ] {
        assert_eq!(level.pipeline(), pipeline);
        assert_eq!(level.machine_level(), machine);
        let _backend =
            LlvmBackend::new_for_target(Default::default(), &ctx, "tm_test", backend.target, level);
    }
}

#[test]
fn test_optimize_empty_module_smoke() {
    let ctx = Context::create();
    let backend = LlvmBackend::new_for_target(
        Default::default(),
        &ctx,
        "opt_smoke",
        CodegenTarget::Host,
        MoltOptLevel::O2,
    );
    // Running passes on an empty module must not panic or error.
    backend
        .optimize()
        .expect("empty-module optimization should succeed");
}

#[test]
fn test_optimize_invalid_pipeline_fails_closed_and_restores_linkage() {
    use inkwell::llvm_sys::core::LLVMAddFunction;
    use inkwell::types::AsTypeRef;
    use inkwell::values::FunctionValue;

    let ctx = Context::create();
    let backend = LlvmBackend::new_for_target(
        Default::default(),
        &ctx,
        "opt_fail_closed",
        CodegenTarget::Host,
        MoltOptLevel::O2,
    );
    let i64_ty = ctx.i64_type();
    let func = unsafe {
        FunctionValue::new(LLVMAddFunction(
            backend.module.as_mut_ptr(),
            c"visible_entry\xff".as_ptr(),
            i64_ty.fn_type(&[], false).as_type_ref(),
        ))
    }
    .unwrap();
    let entry = ctx.append_basic_block(func, "entry");
    backend.builder.position_at_end(entry);
    backend
        .builder
        .build_return(Some(&i64_ty.const_zero()))
        .unwrap();

    let err = backend
        .run_optimization_passes("not-a-real-pass")
        .expect_err("invalid LLVM pass pipeline must fail closed");
    assert!(
        err.to_string().contains("not-a-real-pass"),
        "error should identify the rejected pass pipeline: {err}"
    );
    assert_eq!(
        func.get_linkage(),
        inkwell::module::Linkage::External,
        "temporary dllexport linkage must be restored after optimizer failure"
    );
}

#[test]
fn test_dump_ir_contains_module_name() {
    let ctx = Context::create();
    let backend = LlvmBackend::new(Default::default(), &ctx, "ir_dump_test");
    let ir = backend.dump_ir();
    assert!(
        ir.contains("ir_dump_test"),
        "dump_ir() should include the module name in the IR string"
    );
}

#[test]
fn modules_in_one_request_decode_one_admitted_callable_buffer() {
    use molt_ir::backend_environment::BackendEnvironment;
    use std::sync::Arc;
    let artifacts =
        cargo_test_artifacts::CargoTestArtifacts::new("llvm-callable-snapshot").unwrap();
    let path = artifacts.path().join("callables.txt");
    std::fs::write(&path, b"molt_len\nmolt_main\n").unwrap();
    let payload = serde_json::json!({
        "MOLT_RUNTIME_CALLABLE_SYMBOLS": path.to_str().unwrap(),
        "MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256": "48fdbb5063ff53d73dcb52df55844e0069a21e917c09efbd1fc277400623bea5",
    });
    let environment = Arc::new(
        BackendEnvironment::from_request(&Default::default(), payload.as_object().unwrap())
            .unwrap(),
    );
    let context = Context::create();
    let first = LlvmBackend::new(Arc::clone(&environment), &context, "first");
    std::fs::remove_file(&path).unwrap();
    let second = LlvmBackend::new(environment, &context, "second");
    // The second module reads the request's admitted snapshot, not the file.
    assert_eq!(
        first.runtime_callable_symbols,
        second.runtime_callable_symbols
    );
    // The admission decodes to typed entries; `molt_main` is the program's
    // own entry, not a runtime entry, so it has no member.
    assert!(first.runtime_callable_symbols.contains(RuntimeFn::Len));
    assert!(!first.runtime_callable_symbols.contains(RuntimeFn::PrintObj));
    // A fixture's intentional mutation still owns an independent set.
    let mut fixture = second;
    fixture.runtime_callable_symbols.remove(RuntimeFn::Len);
    assert!(first.runtime_callable_symbols.contains(RuntimeFn::Len));
    assert!(!fixture.runtime_callable_symbols.contains(RuntimeFn::Len));
}
