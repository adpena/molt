use super::*;
use crate::SimpleIR;
use crate::ir::ModuleRegistryRowIR;

/// One body of module `app`: `len`, `print` and `list` loads, a load whose
/// name variable is defined twice, and a read of another module's slot.
fn body() -> FunctionIR {
    let mut ir = serde_json::from_str::<SimpleIR>(
        r#"{"functions":[{"return_abi": "void", "name":"f","module":"app","params":["m"],"ops":[
            {"kind":"const_str","s_value":"len","out":"a"},
            {"kind":"module_get_global","args":["m","a"],"out":"v1"},
            {"kind":"const_str","s_value":"print","out":"b"},
            {"kind":"module_get_global","args":["m","b"],"out":"v2"},
            {"kind":"const_str","s_value":"list","out":"c"},
            {"kind":"module_get_global","args":["m","c"],"out":"v3"},
            {"kind":"const_str","s_value":"len","out":"d"},
            {"kind":"const_str","s_value":"x","out":"d"},
            {"kind":"module_get_global","args":["m","d"],"out":"v4"},
            {"kind":"module_get_global","args":["m","a"],"out":"v5","global_slot":{"module":"other","index":0}},
            {"kind":"ret_void"}]}]}"#,
    )
    .expect("the fixture parses");
    ir.functions.remove(0)
}

fn registry(builtins: &[PythonIdentity]) -> ModuleRegistryIR {
    let mask = builtins.iter().fold(
        molt_python_identity::IdentityMask::EMPTY,
        |mask, identity| mask.union(identity.mask()),
    );
    ModuleRegistryIR {
        rows: vec![ModuleRegistryRowIR {
            name: "app".into(),
            builtins: mask.0,
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn only_own_module_function_loads_of_a_single_literal_are_candidates() {
    let function = body();
    let loads = BuiltinLoad::of(&function, None);
    let indices: Vec<_> = loads.iter().map(|load| load.index).collect();
    // `list` is a type, `d` is defined twice, and op 9 reads `other`'s slot.
    assert_eq!(indices, [1, 3]);

    let only_len = registry(&[PythonIdentity::BUILTIN_LEN]);
    let bound = BuiltinLoad::bind(&loads, function.module.as_deref(), Some(&only_len));
    assert_eq!(bound.iter().map(|load| load.index).collect::<Vec<_>>(), [1]);
    assert!(BuiltinLoad::bind(&loads, Some("absent"), Some(&only_len)).is_empty());
    assert!(BuiltinLoad::bind(&loads, function.module.as_deref(), None).is_empty());

    let mut op = function.ops[1].clone();
    bound[0].stamp(&mut op);
    assert_eq!(op.cold().builtin_load, Some(PythonIdentity::BUILTIN_LEN));
    let wire = serde_json::to_value(&op).unwrap();
    assert_eq!(wire, serde_json::to_value(&function.ops[1]).unwrap());
    assert_eq!(
        serde_json::from_value::<OpIR>(wire.clone()).unwrap(),
        function.ops[1]
    );
    let mut forged = wire;
    forged["builtin_load"] = serde_json::json!(PythonIdentity::BUILTIN_LEN as u16);
    assert!(serde_json::from_value::<OpIR>(forged).is_err());

    let mut stamped = function.clone();
    stamped.ops[1] = op;
    let table = crate::FunctionTable::default();
    let original = crate::ir::ResolvedFunctionIrContract::of(&function, &table).unwrap();
    let resolved = crate::ir::ResolvedFunctionIrContract::of(&stamped, &table).unwrap();
    assert_eq!(original.portable(), resolved.portable());
    let mut opened = CompilationCacheKey::new(b"builtin-load-test");
    let mut unopened = opened.clone();
    let empty = opened.clone().finish_bytes();
    BuiltinLoadProof::from_ops(&stamped.ops).add_to_key(&mut opened);
    BuiltinLoadProof::resolved(&bound).add_to_key(&mut unopened);
    assert_eq!(opened.clone().finish_bytes(), unopened.finish_bytes());
    assert_ne!(opened.finish_bytes(), empty);

    let mut base = CompilationCacheKey::new(b"prepared-tir-test");
    let mut changed = base.clone();
    original.add_to_key(&mut base);
    resolved.add_to_key(&mut changed);
    assert_ne!(base.finish_bytes(), changed.finish_bytes());
}

#[test]
fn a_withdrawn_builtin_cannot_survive_as_an_input_stamp() {
    use crate::addressed_program::{AddressedProgram, CompilerBodies, encode_complete_lease};
    use crate::ir::BackendIrDocument;

    let mut row = body();
    row.ops.truncate(2);
    row.ops.push(OpIR::new(OpKind::RetVoid));
    let mut admitted = registry(&[PythonIdentity::BUILTIN_LEN]);
    admitted.blob = vec![1];
    let original = BackendIrDocument {
        ir: SimpleIR {
            functions: vec![row],
            profile: None,
        },
        module_registry: Some(admitted),
        code_slots: Default::default(),
    };
    let mut stale = CompilerBodies::admit(original.ir.functions)
        .unwrap()
        .bind(original.module_registry, original.code_slots)
        .unwrap();
    assert_eq!(
        stale.ir.functions[0].ops[1].cold().builtin_load,
        Some(PythonIdentity::BUILTIN_LEN)
    );
    stale.module_registry.as_mut().unwrap().rows[0].builtins = Default::default();
    let lease = encode_complete_lease(&stale).unwrap();
    let rebound = AddressedProgram::from_msgpack_bytes(&lease)
        .unwrap()
        .into_complete_document()
        .unwrap();
    assert_eq!(rebound.ir.functions[0].ops[1].cold().builtin_load, None);
    assert!(
        CompilerBodies::admit(stale.ir.functions.clone())
            .err()
            .unwrap()
            .contains("builtin")
    );
    assert!(
        AddressedProgram::from_compiler_document(stale)
            .err()
            .unwrap()
            .contains("builtin")
    );
}
