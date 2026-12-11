use super::*;
use crate::SimpleIR;
use crate::ir::ModuleRegistryRowIR;

/// One body of module `app`: `len`, `print` and `list` loads, a load whose
/// name variable is defined twice, and a read of another module's slot.
fn body() -> FunctionIR {
    let mut ir = SimpleIR::from_json_str(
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
    let loads = BuiltinLoad::of(&function);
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
    assert_eq!(op.kind, OpKind::BuiltinFunc);
    assert_eq!(op.args.as_deref(), Some(&["a".to_string()][..]));
    assert_eq!(op.s_value.as_deref(), Some(RuntimeFn::Len.symbol()));
    assert_eq!(op.cold().builtin_name.as_deref(), Some("len"));
    crate::ir_schema::validate_required_fields(&op).expect("the stamped load is a builtin_func");
}
