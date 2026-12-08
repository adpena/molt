use super::*;
use molt_ir::OpKind;
use molt_ir::runtime_callable_abi_generated::compiled_execution_symbol;

#[test]
fn llvm_backend_keeps_shared_stdlib_partition_external() {
    let environment = super::full_runtime_fixture();
    use object::{BinaryFormat, Object, ObjectSymbol};

    let caller = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "molt_main".to_string(),
        params: vec![],
        ops: vec![
            OpIR {
                s_value: Some("molt_init_sys".to_string()),
                ..OpIR::new(OpKind::Call)
            },
            OpIR {
                ..OpIR::new(OpKind::RetVoid)
            },
        ],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
        code_temperature: Default::default(),
        execution_kind: Default::default(),
    };
    let provider = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "molt_init_sys".to_string(),
        params: vec![],
        ops: vec![OpIR {
            ..OpIR::new(OpKind::RetVoid)
        }],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
        code_temperature: Default::default(),
        execution_kind: Default::default(),
    };
    let module_context = SimpleBackend::prepare_module_context(
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &mut vec![caller.clone(), provider.clone()],
    );
    let mut declaration = provider;
    declaration
        .externalize_with_signature()
        .expect("externalize shared stdlib provider");
    let ir = SimpleIR {
        functions: vec![caller, declaration],
        profile: None,
    };

    let mut backend = SimpleBackend::with_compiler_resources(
        None,
        std::sync::Arc::clone(&environment),
        Default::default(),
        Default::default(),
    );
    backend.set_module_context(module_context);
    let bytes = backend.compile_llvm(ir).bytes;
    let object = object::File::parse(bytes.as_slice()).expect("parse LLVM output object");
    let physical = compiled_execution_symbol("molt_init_sys");
    let expected = if object.format() == BinaryFormat::MachO {
        format!("_{physical}")
    } else {
        physical
    };
    let symbols: Vec<_> = object
        .symbols()
        .filter(|symbol| symbol.name().expect("read LLVM object symbol name") == expected)
        .map(|symbol| {
            (
                symbol.is_global(),
                symbol.is_weak(),
                symbol.is_definition(),
                symbol.is_undefined(),
            )
        })
        .collect();
    assert!(
        symbols
            .iter()
            .any(|&(global, weak, _, undefined)| global && !weak && undefined),
        "shared stdlib symbol {expected} must be a strong undefined external: {symbols:?}"
    );
    assert!(
        !symbols.iter().any(|&(_, _, defined, _)| defined),
        "LLVM output must not define shared stdlib symbol {expected}: {symbols:?}"
    );
}
