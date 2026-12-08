use super::physical_runtime_symbol;
use crate::test_support::native_object_symbols;
use crate::{FunctionIR, OpIR, SimpleBackend, SimpleIR};
use molt_ir::OpKind;

const BOXED_ATTR_SYMBOL: &str = "molt_get_attr_name";
const BOXED_ATTR_IC_SYMBOL: &str = "molt_get_attr_object_ic";
const RETIRED_RAW_PTR_SYMBOL: &str = "molt_get_attr_ptr";
const RETIRED_OFFSET_PROBE_SYMBOL: &str = "molt_ic_probe_fast";
const RETIRED_OFFSET_SLOW_SYMBOL: &str = "molt_getattr_ic_slow";

fn attr_program(kind: OpKind) -> SimpleIR {
    SimpleIR {
        functions: vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: format!("native_{kind}_authority"),
            params: vec!["receiver".to_string()],
            ops: vec![
                OpIR {
                    args: Some(vec!["receiver".to_string()]),
                    out: Some("result".to_string()),
                    s_value: Some("attribute".to_string()),
                    source_op_idx: Some(17),
                    ..OpIR::new(kind)
                },
                OpIR {
                    args: Some(vec!["result".to_string()]),
                    ..OpIR::new(OpKind::Ret)
                },
            ],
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
    }
}

#[test]
fn native_attribute_lanes_keep_one_owned_boxed_result_protocol() {
    let direct =
        SimpleBackend::new(None, Default::default()).compile(attr_program(OpKind::GetAttr));
    let direct_imports = native_object_symbols(&direct.bytes).undefined;
    assert!(direct_imports.contains(physical_runtime_symbol(BOXED_ATTR_SYMBOL)));
    assert!(!direct_imports.contains(physical_runtime_symbol(BOXED_ATTR_IC_SYMBOL)));

    for kind in [OpKind::GetAttrGenericPtr, OpKind::GetAttrGenericObj] {
        let output = SimpleBackend::new(None, Default::default()).compile(attr_program(kind));
        let imports = native_object_symbols(&output.bytes).undefined;
        assert!(
            imports.contains(physical_runtime_symbol(BOXED_ATTR_IC_SYMBOL)),
            "{kind} must call the canonical boxed attribute entrypoint"
        );
        assert!(
            !imports.contains(physical_runtime_symbol(BOXED_ATTR_SYMBOL)),
            "{kind} must not retain a parallel non-site lookup"
        );
        assert!(
            !imports.contains(RETIRED_OFFSET_PROBE_SYMBOL),
            "{kind} must not reintroduce the result-unsafe offset probe"
        );
        assert!(
            !imports.contains(RETIRED_OFFSET_SLOW_SYMBOL),
            "{kind} must not reintroduce the split offset-cache slow path"
        );
        assert!(
            !imports.contains(RETIRED_RAW_PTR_SYMBOL),
            "{kind} must keep the receiver boxed across the runtime ABI"
        );
    }

    assert!(!direct_imports.contains(RETIRED_RAW_PTR_SYMBOL));
    assert!(!direct_imports.contains(RETIRED_OFFSET_PROBE_SYMBOL));
    assert!(!direct_imports.contains(RETIRED_OFFSET_SLOW_SYMBOL));
}

#[test]
fn structural_nop_keeps_emitted_attribute_site_and_object() {
    let mut source = attr_program(OpKind::GetAttrGenericObj);
    source.functions[0].ops[0].source_op_idx = None;
    let mut edited = source.clone();
    edited.functions[0].ops.insert(0, OpIR::new(OpKind::Nop));

    let cranelift = SimpleBackend::new(None, Default::default()).compile(source.clone());
    assert_eq!(
        cranelift.bytes,
        SimpleBackend::new(None, Default::default())
            .compile(edited.clone())
            .bytes
    );

    #[cfg(feature = "llvm")]
    {
        let llvm = SimpleBackend::new(None, Default::default()).compile_llvm(source);
        assert_eq!(
            llvm.bytes,
            SimpleBackend::new(None, Default::default())
                .compile_llvm(edited)
                .bytes
        );
    }
}
