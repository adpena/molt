#[cfg(feature = "cbor")]
mod cbor_tests {
    use molt_backend::{FunctionIR, OpIR, SimpleIR};

    #[test]
    fn cbor_round_trip_minimal_ir() {
        let c0 = OpIR {
            value: Some(42),
            out: Some("v0".to_string()),
            ..OpIR::new(molt_ir::OpKind::Const)
        };

        let ret = OpIR {
            args: Some(vec!["v0".to_string()]),
            ..OpIR::new(molt_ir::OpKind::Ret)
        };

        let ir = SimpleIR {
            functions: vec![FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "test_fn".to_string(),
                params: vec!["x".to_string()],
                ops: vec![c0, ret],
                param_types: Some(vec!["int".to_string()]),
                source_file: None,
                is_extern: false,
                codegen_partition: false,
                frame_locals_exposed: false,
                entries_resolved: false,
                parameter_custody: Vec::new(),
                execution_context: Default::default(),
                code_temperature: Default::default(),
                execution_kind: Default::default(),
                module: None,
            }],
            profile: None,
        };

        // Serialize to CBOR bytes
        let mut cbor_bytes = Vec::new();
        ciborium::ser::into_writer(&ir, &mut cbor_bytes).expect("CBOR serialize failed");
        assert!(!cbor_bytes.is_empty());

        // Deserialize back
        let ir2: SimpleIR =
            ciborium::de::from_reader(&cbor_bytes[..]).expect("CBOR deserialize failed");

        // Verify structural equality
        assert_eq!(ir2.functions.len(), 1);
        let f = &ir2.functions[0];
        assert_eq!(f.name, "test_fn");
        assert_eq!(f.params, vec!["x"]);
        assert_eq!(f.ops.len(), 2);
        assert_eq!(f.ops[0].kind, molt_ir::OpKind::Const);
        assert_eq!(f.ops[0].value, Some(42));
        assert_eq!(f.ops[0].out.as_deref(), Some("v0"));
        assert_eq!(f.ops[1].kind, molt_ir::OpKind::Ret);
        assert_eq!(f.ops[1].args.as_deref(), Some(&["v0".to_string()][..]));
        assert_eq!(f.param_types.as_deref(), Some(&["int".to_string()][..]));
        assert!(ir2.profile.is_none());
    }
}

#[test]
#[cfg(feature = "cbor")]
fn test_cbor_nan_infinity_round_trip() {
    use molt_backend::{FunctionIR, OpIR, SimpleIR};

    let ir = SimpleIR {
        functions: vec![FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "test_nan".to_string(),
            params: vec![],
            ops: vec![
                OpIR {
                    out: Some("v0".to_string()),
                    ..OpIR::new(molt_ir::OpKind::ConstFloat)
                }
                .with_cold(|cold| cold.f_value = Some(f64::NAN)),
                OpIR {
                    out: Some("v1".to_string()),
                    ..OpIR::new(molt_ir::OpKind::ConstFloat)
                }
                .with_cold(|cold| cold.f_value = Some(f64::INFINITY)),
                OpIR {
                    out: Some("v2".to_string()),
                    ..OpIR::new(molt_ir::OpKind::ConstFloat)
                }
                .with_cold(|cold| cold.f_value = Some(f64::NEG_INFINITY)),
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
            module: None,
        }],
        profile: None,
    };

    let mut buf = Vec::new();
    ciborium::ser::into_writer(&ir, &mut buf).unwrap();
    let decoded: SimpleIR = ciborium::de::from_reader(&buf[..]).unwrap();

    assert_eq!(decoded.functions.len(), 1);
    let ops = &decoded.functions[0].ops;
    assert_eq!(ops.len(), 3);
    // NaN != NaN, so check with is_nan()
    assert!(ops[0].cold().f_value.unwrap().is_nan());
    assert_eq!(ops[1].cold().f_value.unwrap(), f64::INFINITY);
    assert_eq!(ops[2].cold().f_value.unwrap(), f64::NEG_INFINITY);
}
