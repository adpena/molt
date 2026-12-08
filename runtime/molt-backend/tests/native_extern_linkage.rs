use molt_backend::{FunctionIR, OpIR, SimpleBackend, SimpleIR};
use object::{Object, ObjectSection, ObjectSymbol};

#[path = "support/generated_object_abi.rs"]
mod generated_object_abi;

#[path = "support/calling_program.rs"]
mod calling_program;

/// The CLI selects the linked runtime's entries before codegen. A compiled
/// Python call reaches its recursion refusal, which `calling_program` selects;
/// the request keeps the admitted set, so the file is gone before codegen.
fn selected_runtime_environment() -> std::sync::Arc<molt_ir::backend_environment::BackendEnvironment>
{
    use molt_ir::backend_environment::BackendEnvironment;
    let path = std::env::temp_dir().join(format!(
        "molt-extern-linkage-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let digest = calling_program::write_symbols(&path, &[]);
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

fn op(kind: molt_ir::OpKind) -> OpIR {
    OpIR::new(kind)
}

fn provider_function(name: &str, params: &[&str], returns_value: bool) -> FunctionIR {
    FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: name.to_string(),
        params: params.iter().map(|param| (*param).to_string()).collect(),
        ops: if returns_value {
            let mut missing = op(molt_ir::OpKind::Missing);
            missing.out = Some("value".to_string());
            let mut ret = op(molt_ir::OpKind::Ret);
            ret.args = Some(vec!["value".to_string()]);
            vec![missing, ret]
        } else {
            vec![op(molt_ir::OpKind::RetVoid)]
        },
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
    }
}

fn externalized_function(name: &str, params: &[&str], returns_value: bool) -> FunctionIR {
    let mut function = provider_function(name, params, returns_value);
    molt_backend::externalize_function_with_signature(&mut function);
    function
}

fn mixed_void_and_value_extern_fixture() -> (SimpleIR, molt_backend::NativeBackendModuleContext) {
    let mut call_void = op(molt_ir::OpKind::Call);
    call_void.s_value = Some("stdlib_void_helper".to_string());
    call_void.args = Some(Vec::new());

    let mut call_value = op(molt_ir::OpKind::Call);
    call_value.s_value = Some("stdlib_value_helper".to_string());
    call_value.out = Some("result".to_string());
    call_value.args = Some(Vec::new());

    let mut ret_result = op(molt_ir::OpKind::Ret);
    ret_result.args = Some(vec!["result".to_string()]);

    let main = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "molt_main".to_string(),
        params: Vec::new(),
        ops: vec![call_void, call_value, ret_result],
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
    let void_provider = provider_function("stdlib_void_helper", &[], false);
    let value_provider = provider_function("stdlib_value_helper", &[], true);
    let module_context = SimpleBackend::prepare_module_context(
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &mut vec![main.clone(), void_provider.clone(), value_provider.clone()],
    );
    (
        SimpleIR {
            functions: vec![
                main,
                externalized_function("stdlib_void_helper", &[], false),
                externalized_function("stdlib_value_helper", &[], true),
            ],
            profile: None,
        },
        module_context,
    )
}

fn assert_mixed_extern_linkage(bytes: &[u8], backend: &str) {
    let file = object::File::parse(bytes).expect("parse native object");
    let symbols: Vec<String> = file
        .symbols()
        .filter_map(|symbol| symbol.name().ok().map(str::to_string))
        .collect();
    for name in ["stdlib_void_helper", "stdlib_value_helper"] {
        assert!(
            file.symbols()
                .any(|symbol| object_symbol_matches(&symbol, name) && symbol.is_undefined()),
            "{backend} must emit `{name}` as an undefined declaration with no body; symbols: {symbols:?}"
        );
    }
    assert!(
        file.symbols().any(|symbol| {
            object_symbol_matches(&symbol, "molt_main") && !symbol.is_undefined()
        }),
        "{backend} must define molt_main; symbols: {symbols:?}"
    );
}

fn assert_extern_helper_linkage(bytes: &[u8], backend: &str) {
    let file = object::File::parse(bytes).expect("parse native object");
    assert!(
        file.symbols().any(|symbol| {
            object_symbol_matches(&symbol, "extern_helper") && symbol.is_undefined()
        }),
        "{backend} must retain extern_helper as an undefined declaration"
    );
    assert!(
        file.symbols().any(|symbol| {
            object_symbol_matches(&symbol, "molt_main") && !symbol.is_undefined()
        }),
        "{backend} must define molt_main"
    );
}

fn extern_call_mismatch_ir(
    declaration_params: &[&str],
    declaration_returns_value: bool,
    caller_args: &[&str],
    caller_expects_result: bool,
) -> SimpleIR {
    extern_call_mismatch_fixture(
        declaration_params,
        declaration_returns_value,
        caller_args,
        caller_expects_result,
    )
    .0
}

fn extern_call_mismatch_fixture(
    declaration_params: &[&str],
    declaration_returns_value: bool,
    caller_args: &[&str],
    caller_expects_result: bool,
) -> (SimpleIR, molt_backend::NativeBackendModuleContext) {
    let mut call = op(molt_ir::OpKind::Call);
    call.s_value = Some("extern_helper".to_string());
    call.args = Some(caller_args.iter().map(|arg| (*arg).to_string()).collect());
    call.out = caller_expects_result.then(|| "result".to_string());
    let caller = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "molt_main".to_string(),
        params: caller_args.iter().map(|arg| (*arg).to_string()).collect(),
        ops: vec![call, op(molt_ir::OpKind::RetVoid)],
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
    let provider = provider_function(
        "extern_helper",
        declaration_params,
        declaration_returns_value,
    );
    let module_context = SimpleBackend::prepare_module_context(
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &mut vec![caller.clone(), provider],
    );
    (
        SimpleIR {
            functions: vec![
                caller,
                externalized_function(
                    "extern_helper",
                    declaration_params,
                    declaration_returns_value,
                ),
            ],
            profile: None,
        },
        module_context,
    )
}

#[test]
fn native_object_retains_exact_generated_object_abi_import() {
    let ir = SimpleIR {
        functions: vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "molt_main".to_string(),
            params: Vec::new(),
            ops: vec![op(molt_ir::OpKind::RetVoid)],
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
    let mut backend = SimpleBackend::new(None, Default::default());
    backend.emit_app_callable_resolver = false;
    let output = backend.compile(ir);
    generated_object_abi::assert_exact_import_and_dead_strip_link(&output.bytes, "Cranelift");
    let file = object::File::parse(&*output.bytes).expect("parse native object");
    let anchor = file
        .symbols()
        .find(|symbol| object_symbol_matches(symbol, "__molt_generated_object_abi_anchor"))
        .expect("generated-object ABI anchor");
    let anchor_section = file
        .section_by_index(anchor.section_index().expect("anchor section"))
        .expect("read anchor section");
    let pointer_bytes = if file.is_64() { 8 } else { 4 };
    assert!(anchor_section.align() >= pointer_bytes);
    assert_eq!(
        (anchor.address() - anchor_section.address()) % pointer_bytes,
        0,
        "ABI anchor pointer offset must retain its alignment among other emitted data"
    );
    assert_eq!(
        anchor_section.size(),
        pointer_bytes,
        "link admission costs exactly one pointer-sized data word"
    );
    let witness_relocations = anchor_section
        .relocations()
        .filter(|(_, relocation)| {
            let object::RelocationTarget::Symbol(index) = relocation.target() else {
                return false;
            };
            file.symbol_by_index(index).ok().is_some_and(|symbol| {
                object_symbol_matches(&symbol, molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL)
            })
        })
        .count();
    assert_eq!(
        witness_relocations, 1,
        "link admission costs exactly one retained relocation"
    );

    if file.format() == object::BinaryFormat::Coff {
        let directives = file
            .section_by_name(".drectve")
            .and_then(|section| section.data().ok())
            .expect("COFF object must carry linker retention directives");
        let directives = String::from_utf8_lossy(directives);
        assert!(
            directives.contains(&format!(
                "/INCLUDE:{}",
                molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL
            )),
            "COFF /OPT:REF root must name exact ABI symbol: {directives}"
        );
    }
}

/// A symbol of the object names `logical_name` when it is that name (data and
/// anchors) or the compiled function's physical execution symbol, which
/// carries the attached execution context (its one authority is
/// `compiled_execution_symbol`). Mach-O prefixes an underscore.
fn object_symbol_matches<'data, S: ObjectSymbol<'data>>(symbol: &S, logical_name: &str) -> bool {
    let physical = molt_ir::runtime_callable_abi_generated::compiled_execution_symbol(logical_name);
    symbol.name().ok().is_some_and(|name| {
        [logical_name, physical.as_str()]
            .iter()
            .any(|expected| name == *expected || name.strip_prefix('_') == Some(*expected))
    })
}

#[test]
fn cross_format_objects_retain_generated_object_abi_anchor() {
    for (target, expected_format) in [
        ("x86_64-unknown-linux-gnu", object::BinaryFormat::Elf),
        ("aarch64-unknown-linux-gnu", object::BinaryFormat::Elf),
        ("aarch64-apple-darwin", object::BinaryFormat::MachO),
        ("x86_64-apple-darwin", object::BinaryFormat::MachO),
        ("x86_64-pc-windows-msvc", object::BinaryFormat::Coff),
        ("aarch64-pc-windows-msvc", object::BinaryFormat::Coff),
    ] {
        // Exercise local literal addresses, local function/trampoline addresses
        // and the resolver's two local data addresses, as well as imports. An
        // empty function would miss COFF's distinct Near relocation family.
        let ir = SimpleIR {
            functions: vec![
                FunctionIR {
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    name: "molt_main".into(),
                    ops: vec![
                        OpIR {
                            out: Some("literal".into()),
                            s_value: Some("cross-format literal".into()),
                            ..OpIR::new(molt_ir::OpKind::ConstStr)
                        },
                        OpIR {
                            out: Some("callable".into()),
                            s_value: Some("cross_format_callable".into()),
                            value: Some(0),
                            args: Some(vec![]),
                            ..OpIR::new(molt_ir::OpKind::FuncNew)
                        },
                        OpIR {
                            out: Some("result".into()),
                            args: Some(vec!["literal".into(), "callable".into()]),
                            ..OpIR::new(molt_ir::OpKind::TupleNew)
                        },
                        OpIR {
                            args: Some(vec!["result".into()]),
                            ..OpIR::new(molt_ir::OpKind::Ret)
                        },
                    ],
                    ..FunctionIR::default()
                },
                FunctionIR {
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    name: "cross_format_callable".into(),
                    ops: vec![
                        OpIR {
                            out: Some("answer".into()),
                            value: Some(42),
                            ..OpIR::new(molt_ir::OpKind::Const)
                        },
                        OpIR {
                            args: Some(vec!["answer".into()]),
                            ..OpIR::new(molt_ir::OpKind::Ret)
                        },
                    ],
                    ..FunctionIR::default()
                },
            ],
            profile: None,
        };
        let mut backend = SimpleBackend::new(Some(target), Default::default());
        backend.app_callable_manifest = Some(molt_backend::passes::AppCallableManifest {
            runtime_callables: std::collections::BTreeSet::from([
                molt_ir::runtime_fn_generated::RuntimeFn::SysVersion,
            ]),
            compiled_bodies: Default::default(),
        });
        let output = backend.compile(ir);
        let file = object::File::parse(&*output.bytes).expect("parse cross-format object");
        assert_eq!(file.format(), expected_format);
        for name in [
            "cross_format_callable",
            "molt_app_resolver_names",
            "molt_app_resolver_table",
        ] {
            assert!(
                file.symbols()
                    .any(|symbol| object_symbol_matches(&symbol, name) && !symbol.is_undefined()),
                "{target}: missing emitted {name}"
            );
        }
        if expected_format == object::BinaryFormat::Coff
            && file.architecture() == object::Architecture::Aarch64
        {
            let relocations: Vec<_> = file
                .sections()
                .filter(|section| section.kind() == object::SectionKind::Text)
                .flat_map(|section| {
                    section
                        .relocations()
                        .map(|(_, relocation)| relocation.flags())
                        .collect::<Vec<_>>()
                })
                .collect();
            for typ in [
                object::pe::IMAGE_REL_ARM64_PAGEBASE_REL21,
                object::pe::IMAGE_REL_ARM64_PAGEOFFSET_12A,
            ] {
                assert!(
                    relocations.contains(&object::RelocationFlags::Coff { typ }),
                    "{target}: local addresses must retain native page relocations"
                );
            }
        }
        let anchor = file
            .symbols()
            .find(|symbol| object_symbol_matches(symbol, "__molt_generated_object_abi_anchor"))
            .expect("retained generated-object ABI anchor symbol");
        let section = file
            .section_by_index(anchor.section_index().expect("anchor section"))
            .expect("read anchor section");
        let pointer_bytes = if file.is_64() { 8 } else { 4 };
        assert!(section.align() >= pointer_bytes, "{target}");
        assert_eq!(
            (anchor.address() - section.address()) % pointer_bytes,
            0,
            "{target}: ABI anchor pointer offset must remain aligned"
        );
        match (expected_format, section.flags()) {
            (object::BinaryFormat::Elf, object::SectionFlags::Elf { sh_flags, .. }) => {
                assert!(
                    matches!(file.flags(), object::FileFlags::Elf { os_abi, .. }
                    if os_abi == object::elf::ELFOSABI_GNU),
                    "{target}: SHF_GNU_RETAIN requires its ELF extension namespace"
                );
                assert!(
                    sh_flags.contains(object::elf::SHF_GNU_RETAIN),
                    "ELF anchor must survive --gc-sections"
                );
            }
            (object::BinaryFormat::MachO, object::SectionFlags::MachO { .. }) => assert!(
                match anchor.flags() {
                    object::SymbolFlags::MachO { n_desc, .. } => {
                        n_desc.contains(object::macho::N_NO_DEAD_STRIP)
                    }
                    flags => panic!("unexpected Mach-O anchor symbol flags: {flags:?}"),
                },
                "Mach-O anchor must survive -dead_strip"
            ),
            (object::BinaryFormat::Coff, object::SectionFlags::Coff { .. }) => {
                let directives = file
                    .section_by_name(".drectve")
                    .expect("COFF retention directives")
                    .data()
                    .unwrap();
                assert_eq!(
                    directives,
                    format!(
                        " /INCLUDE:{}",
                        molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL
                    )
                    .as_bytes(),
                    "{target}: /OPT:REF must retain the exact selected ABI symbol"
                );
            }
            (_, flags) => panic!("unexpected {target} anchor flags: {flags:?}"),
        }
    }
}

#[test]
fn extern_calls_compile_without_exporting_undefined_stdlib_symbols() {
    let environment = selected_runtime_environment();
    let mut init_sys = op(molt_ir::OpKind::Call);
    init_sys.s_value = Some("molt_init_sys".to_string());

    let main = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "molt_main".to_string(),
        params: Vec::new(),
        ops: vec![init_sys, op(molt_ir::OpKind::RetVoid)],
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
    // A declaration's linkage is its independently compiled provider's
    // frozen signature, carried by the module context (production builds it
    // in `prepare_module_context`); an extern row has no local linkage.
    let module_context = SimpleBackend::prepare_module_context(
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &mut vec![main.clone(), provider_function("molt_init_sys", &[], false)],
    );
    let ir = SimpleIR {
        functions: vec![main, externalized_function("molt_init_sys", &[], false)],
        profile: None,
    };

    // Standalone codegen object for symbol inspection — never linked into a
    // final binary, so it must not emit the per-app `molt_app_resolve_callable`
    // resolver (which would require the linked runtime staticlib's
    // callable-symbol set). This is the same opt-out production uses for every
    // non-primary object; integration tests cannot rely on the `cfg(test)`
    // carve-out in `RuntimeCallableSymbols::required_symbols` because they link
    // `molt-backend` as a non-test library.
    let mut backend = SimpleBackend::with_compiler_resources(
        None,
        std::sync::Arc::clone(&environment),
        Default::default(),
        Default::default(),
    );
    backend.emit_app_callable_resolver = false;
    backend.set_module_context(module_context);
    let output = backend.compile(ir);

    assert!(!output.bytes.is_empty());
    let file = object::File::parse(&*output.bytes).expect("parse object");
    assert!(
        !file
            .symbols()
            .any(|symbol| object_symbol_matches(&symbol, "molt_init_sys") && !symbol.is_undefined()),
        "molt_init_sys must not be defined/exported by the object"
    );
}

#[test]
fn cranelift_declares_mixed_void_and_value_externs_without_bodies() {
    let environment = selected_runtime_environment();
    let (ir, module_context) = mixed_void_and_value_extern_fixture();
    let mut backend = SimpleBackend::with_compiler_resources(
        None,
        std::sync::Arc::clone(&environment),
        Default::default(),
        Default::default(),
    );
    backend.emit_app_callable_resolver = false;
    backend.set_module_context(module_context);
    let output = backend.compile(ir);
    assert!(!output.bytes.is_empty());
    assert_mixed_extern_linkage(&output.bytes, "Cranelift");
}

#[test]
#[should_panic(
    expected = "native extern call ABI mismatch: caller `molt_main` supplies 0 parameter(s) to declaration `extern_helper`, which requires 1"
)]
fn cranelift_rejects_exact_extern_arity_mismatch() {
    let mut backend = SimpleBackend::new(None, Default::default());
    backend.emit_app_callable_resolver = false;
    let _ = backend.compile(extern_call_mismatch_ir(&["arg"], true, &[], true));
}

#[test]
fn cranelift_void_extern_call_may_bind_boxed_none() {
    let environment = selected_runtime_environment();
    let (ir, module_context) = extern_call_mismatch_fixture(&[], false, &[], true);
    let mut backend = SimpleBackend::with_compiler_resources(
        None,
        std::sync::Arc::clone(&environment),
        Default::default(),
        Default::default(),
    );
    backend.emit_app_callable_resolver = false;
    backend.set_module_context(module_context);
    let output = backend.compile(ir);
    assert!(!output.bytes.is_empty());
    assert_extern_helper_linkage(&output.bytes, "Cranelift void-to-None");
}

#[test]
fn native_module_context_rejects_corrupt_logical_and_machine_linkage_contracts() {
    let (ir, module_context) = mixed_void_and_value_extern_fixture();
    let encoded = serde_json::to_value(module_context).expect("serialize native module context");

    let mut return_mismatch = encoded.clone();
    return_mismatch["function_linkage_abis"]["stdlib_value_helper"]["source_signature"]["returns_value"] =
        serde_json::json!(false);
    let context: molt_backend::NativeBackendModuleContext =
        serde_json::from_value(return_mismatch).expect("decode return-mismatched context");
    let error = context
        .validate_function_linkage_abis(&ir.functions)
        .expect_err("return mismatch must fail closed");
    assert!(error.contains("return carrier disagrees"), "{error}");

    let mut closure_mismatch = encoded.clone();
    closure_mismatch["function_linkage_abis"]["stdlib_void_helper"]["source_signature"]["has_closure"] =
        serde_json::json!(true);
    let context: molt_backend::NativeBackendModuleContext =
        serde_json::from_value(closure_mismatch).expect("decode closure-mismatched context");
    let error = context
        .validate_function_linkage_abis(&ir.functions)
        .expect_err("closure mismatch must fail closed");
    assert!(error.contains("signature"), "{error}");

    let mut execution_context_mismatch = encoded;
    execution_context_mismatch["function_linkage_abis"]["stdlib_void_helper"]["source_signature"]
        ["execution_context"] = serde_json::json!("local");
    let context: molt_backend::NativeBackendModuleContext =
        serde_json::from_value(execution_context_mismatch)
            .expect("decode execution-context-mismatched context");
    let error = context
        .validate_function_linkage_abis(&ir.functions)
        .expect_err("execution-context mismatch must fail closed");
    assert!(error.contains("signature"), "{error}");
}

#[cfg(feature = "llvm")]
#[test]
fn llvm_declares_mixed_void_and_value_externs_without_bodies() {
    let (ir, module_context) = mixed_void_and_value_extern_fixture();
    let mut backend = SimpleBackend::new(None, Default::default());
    backend.emit_app_callable_resolver = false;
    backend.set_module_context(module_context);
    let output = backend.compile_llvm(ir);
    assert!(!output.bytes.is_empty());
    assert_mixed_extern_linkage(&output.bytes, "LLVM");
}

#[cfg(feature = "llvm")]
#[test]
#[should_panic(
    expected = "native extern call ABI mismatch: caller `molt_main` supplies 0 parameter(s) to declaration `extern_helper`, which requires 1"
)]
fn llvm_rejects_exact_extern_arity_mismatch() {
    let mut backend = SimpleBackend::new(None, Default::default());
    backend.emit_app_callable_resolver = false;
    let _ = backend.compile_llvm(extern_call_mismatch_ir(&["arg"], true, &[], true));
}

#[cfg(feature = "llvm")]
#[test]
fn llvm_void_extern_call_may_bind_boxed_none() {
    let (ir, module_context) = extern_call_mismatch_fixture(&[], false, &[], true);
    let mut backend = SimpleBackend::new(None, Default::default());
    backend.emit_app_callable_resolver = false;
    backend.set_module_context(module_context);
    let output = backend.compile_llvm(ir);
    assert!(!output.bytes.is_empty());
    assert_extern_helper_linkage(&output.bytes, "LLVM void-to-None");
}
