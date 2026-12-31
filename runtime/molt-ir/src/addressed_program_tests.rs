use super::*;
use crate::ir::{ExecutionContextPolicy, FunctionReturnAbi, OpIR};

fn function(name: &str, ops: Vec<OpIR>) -> FunctionIR {
    FunctionIR {
        module: None,
        name: name.to_string(),
        return_abi: FunctionReturnAbi::Void,
        params: Vec::new(),
        ops,
        param_types: None,
        source_file: None,
        is_extern: false,
        execution_context: ExecutionContextPolicy::None,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
    }
}

fn op(kind: crate::OpKind) -> OpIR {
    OpIR {
        kind,
        ..crate::OpIR::new(kind)
    }
}

fn document(functions: Vec<FunctionIR>) -> BackendIrDocument {
    BackendIrDocument {
        ir: SimpleIR {
            functions,
            profile: None,
        },
        module_registry: None,
        code_slots: CodeSlotBindings::default(),
    }
}

/// The image route: admit the bodies alone, then bind them as one program.
fn resolve_compiler_document(document: BackendIrDocument) -> Result<BackendIrDocument, String> {
    CompilerBodies::admit(document.ir.functions)?
        .bind(document.module_registry, document.code_slots)
}

fn three_functions() -> BackendIrDocument {
    document(vec![
        function("molt_main", vec![op(crate::OpKind::RetVoid)]),
        function("helper_a", vec![op(crate::OpKind::RetVoid)]),
        function(
            "helper_b",
            vec![op(crate::OpKind::Nop), op(crate::OpKind::RetVoid)],
        ),
    ])
}

/// Canonical whole-function equality: the versioned contract bytes.
fn contracts(functions: &[FunctionIR]) -> Vec<Vec<u8>> {
    functions
        .iter()
        .map(|function| {
            let mut bytes = Vec::new();
            crate::ir::write_function_ir_contract(
                function,
                &crate::FunctionTable::default(),
                &mut bytes,
            )
            .unwrap();
            bytes
        })
        .collect()
}

fn decode(bytes: &[u8]) -> Result<AddressedProgram, String> {
    AddressedProgram::from_msgpack_reader(&mut &bytes[..])
}

fn names(document: &BackendIrDocument) -> Vec<&str> {
    document
        .ir
        .functions
        .iter()
        .map(|function| function.name.as_str())
        .collect()
}

#[test]
fn malformed_body_is_rejected_before_reading_the_rest_of_the_lease() {
    use std::io::{self, Read};

    struct UnreadTail;
    impl Read for UnreadTail {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other(
                "attempted to read beyond the invalid body",
            ))
        }
    }

    // Map with a body list first. Its sole bin contains MessagePack's
    // reserved 0xc1 marker. No digest list is needed to reject that body.
    let prefix = b"\x82\xaffunction_bodies\x91\xc4\x01\xc1";
    let result = AddressedProgram::from_msgpack_reader(&mut (&prefix[..]).chain(UnreadTail));
    assert!(matches!(result, Err(error) if error.contains("function body")));
}

#[test]
fn correctly_addressed_body_refuses_invalid_operation_and_function_fields() {
    let prefix = b"\x84\xa4name\xa1f\xaareturn_abi\xa4void\xa6params\x90\xa3ops\x91";
    let valid = [prefix.as_slice(), b"\x81\xa4kind\xa8ret_void"].concat();
    let null_operation = [prefix.as_slice(), b"\xc0"].concat();
    let duplicate_operations =
        [&[0x85], &valid[1..], b"\xa3ops\x91\x81\xa4kind\xa8ret_void"].concat();
    let unknown_function_field = [&[0x85], &valid[1..], b"\xa6rogue!\xc0"].concat();
    let lease = |body: &[u8]| {
        let digest = FunctionDigest::of_body(body);
        rmp_serde::to_vec_named(&LeaseWireRef {
            code_slots: &CodeSlotBindings::default(),
            function_bodies: vec![WireBytesRef(body)],
            function_digests: WireBytesRef(digest.as_bytes()),
            module_registry: &None,
            profile: &None,
        })
        .unwrap()
    };
    assert!(decode(&lease(&valid)).is_ok());
    for malformed in [
        &null_operation,
        &duplicate_operations,
        &unknown_function_field,
    ] {
        let error = decode(&lease(malformed)).err().unwrap();
        assert!(error.contains("function body"), "{error}");
    }
}

#[test]
fn digest_domain_matches_the_cli_producer() {
    // Independent oracle: hashlib.sha256(b"molt.function-body.msgpack.v1\0" +
    // body).hexdigest() in CPython, for the empty body and the empty map.
    // tests/cli/test_function_records.py pins the same two literals.
    assert_eq!(
        FunctionDigest::of_body(b"").to_string(),
        "46cfe5b141fcf8a66c1b639d1f1efba63937ab8eee486e4ea0e917a05d1d0703"
    );
    assert_eq!(
        FunctionDigest::of_body(b"\x80").to_string(),
        "1b33b063cec4aa779ba4e30be9dec72b994a45727639f5f1bb35caa322a19f96"
    );
}

#[test]
fn hex_digest_lists_round_trip_and_refuse_malformed_text() {
    let digests = [FunctionDigest::of_body(b"a"), FunctionDigest::of_body(b"b")];
    let text: String = digests.iter().map(ToString::to_string).collect();
    assert_eq!(
        FunctionDigest::parse_concatenated_hex(&text).unwrap(),
        digests
    );
    assert_eq!(FunctionDigest::parse_concatenated_hex("").unwrap(), []);
    assert!(FunctionDigest::parse_concatenated_hex(&text[1..]).is_err());
    assert!(FunctionDigest::parse_concatenated_hex(&text.to_uppercase()).is_err());
    assert!(FunctionDigest::parse_concatenated_hex(&"g".repeat(64)).is_err());
    assert!(FunctionDigest::split_concatenated(&[0; 33]).is_err());
}

#[test]
fn a_complete_lease_reproduces_the_program_in_order() {
    let source = three_functions();
    let mut lease = Vec::new();
    write_complete_lease(&source, &mut lease).unwrap();
    // The buffer can accept all bytes and fail only on the final flush.
    let mut short = vec![0; lease.len() - 1];
    assert!(write_complete_lease(&source, &mut short.as_mut_slice()).is_err());
    assert_eq!(short, lease[..short.len()]);
    let program = decode(&lease).unwrap();
    assert_eq!(
        program.digests(),
        lease_function_digests(&source).unwrap().as_slice()
    );
    let document = program.into_complete_document().unwrap();
    assert_eq!(names(&document), ["molt_main", "helper_a", "helper_b"]);
    assert_eq!(
        contracts(&document.ir.functions),
        contracts(&source.ir.functions)
    );
}

#[test]
fn a_resolved_call_has_one_wire_identity_across_program_orders() {
    let mut first = three_functions();
    let mut call = op(crate::OpKind::Call);
    call.callee = Some(crate::FunctionId(1));
    first.ir.functions[0].ops.insert(0, call);
    let mut reordered = first.clone();
    reordered.ir.functions.swap(1, 2);
    reordered.ir.functions[0].ops[0].callee = Some(crate::FunctionId(2));

    let caller_digest = lease_function_digests(&first).unwrap()[0];
    assert_eq!(
        lease_function_digests(&reordered).unwrap()[0],
        caller_digest
    );
    let initial_lease = encode_complete_lease(&first).unwrap();
    let initial =
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut &initial_lease[..]).unwrap();
    let (_, caller) = initial
        .shipped_wire()
        .find(|(digest, _)| *digest == caller_digest)
        .unwrap();
    let wire_body = caller.decode().unwrap();
    assert_eq!(wire_body.ops[0].s_value.as_deref(), Some("helper_a"));
    assert_eq!(wire_body.ops[0].callee, None);

    let partial = encode_lease(&reordered, |position| position != 0).unwrap();
    let program = decode(&partial).unwrap();
    assert_eq!(program.digests()[0], caller_digest);
    assert!(!program.ships(&caller_digest));
    let resolved = program
        .resolve(|_, digest| (*digest == caller_digest).then(|| caller.clone()))
        .unwrap()
        .into_document(|bodies| {
            bodies
                .into_iter()
                .map(|body| body.materialize().map(|(function, _)| function))
                .collect()
        })
        .unwrap();
    assert_eq!(
        resolved.ir.functions[0].ops[0].callee,
        Some(crate::FunctionId(2))
    );

    let nonportable = rmp_serde::to_vec_named(&first.ir.functions[0]).unwrap();
    let invalid = rmp_serde::to_vec_named(&LeaseWireRef {
        code_slots: &CodeSlotBindings::default(),
        function_bodies: vec![WireBytesRef(&nonportable)],
        function_digests: WireBytesRef(FunctionDigest::of_body(&nonportable).as_bytes()),
        module_registry: &None,
        profile: &None,
    })
    .unwrap();
    for rejected in [
        decode(&invalid),
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut &invalid[..]),
    ] {
        let message = rejected.err().unwrap();
        assert!(message.contains("molt_main"), "{message}");
        assert!(message.contains("a document-local callee"), "{message}");
    }
}

#[test]
fn complete_compiler_program_binds_in_place_like_a_lease() {
    let mut source = three_functions();
    let mut call = op(crate::OpKind::Call);
    call.s_value = Some("helper_a".to_owned());
    source.ir.functions[0].ops.insert(0, call);
    for target in [1, 2] {
        let input = source.clone();
        let operations = input.ir.functions[0].ops.as_ptr();
        let leased = decode(&encode_complete_lease(&input).unwrap())
            .unwrap()
            .into_complete_document()
            .unwrap();
        let direct = resolve_compiler_document(input).unwrap();
        let caller = &direct.ir.functions[0];
        assert_eq!(caller.ops.as_ptr(), operations);
        assert_eq!(caller.ops[0].callee, Some(crate::FunctionId(target)));
        assert_eq!(
            encode_complete_lease(&direct).unwrap(),
            encode_complete_lease(&leased).unwrap()
        );
        assert!(
            resolve_compiler_document(direct)
                .unwrap_err()
                .contains("document-local callee")
        );
        source.ir.functions.swap(1, 2);
    }
    source.ir.functions[2] = source.ir.functions[1].clone();
    assert!(
        resolve_compiler_document(source)
            .unwrap_err()
            .contains("multiple owners")
    );
}

#[test]
fn compiler_bodies_keep_their_addresses_and_owned_operations() {
    let source = three_functions();
    let wire = decode(&encode_complete_lease(&source).unwrap()).unwrap();
    let expected = contracts(&source.ir.functions);
    let operations = source.ir.functions[1].ops.as_ptr();

    let program = AddressedProgram::from_compiler_document(source).unwrap();
    assert_eq!(program.digests(), wire.digests());
    assert!(program.shipped_wire().next().is_none());
    let assembled = program.into_complete_document().unwrap();
    assert_eq!(assembled.ir.functions[1].ops.as_ptr(), operations);
    assert_eq!(contracts(&assembled.ir.functions), expected);
}

#[test]
fn mixed_assembly_takes_only_listed_compiler_bodies_and_keeps_final_order() {
    let mut source = three_functions();
    let frame = encode_lease(&source, |position| position == 1).unwrap();
    let expected = contracts(&source.ir.functions);
    let mut mixed = decode(&frame).unwrap();
    let last = source.ir.functions.pop().unwrap();
    let ops = last.ops.as_ptr();
    let first = source.ir.functions.remove(0);

    let bad = AddressedProgram::from_compiler_document(document(vec![
        first.clone(),
        function("unlisted", vec![op(crate::OpKind::RetVoid)]),
    ]))
    .unwrap();
    assert!(mixed.supply_fragments([bad]).is_err());

    let first = AddressedProgram::from_compiler_document(document(vec![first])).unwrap();
    let last = AddressedProgram::from_compiler_document(document(vec![last])).unwrap();
    mixed.supply_fragments([last, first]).unwrap();
    let assembled = mixed.into_complete_document().unwrap();
    assert_eq!(assembled.ir.functions[2].ops.as_ptr(), ops);
    assert_eq!(contracts(&assembled.ir.functions), expected);
}

#[test]
fn compiler_fragments_are_symbolic_until_the_destination_chooses_order() {
    let mut call = op(crate::OpKind::CallInternal);
    call.callee = Some(crate::FunctionId(1));
    let resolved = document(vec![function(
        "caller",
        vec![call, op(crate::OpKind::RetVoid)],
    )]);
    let error = AddressedProgram::from_compiler_document(resolved)
        .err()
        .unwrap();
    assert!(error.contains("a document-local callee"), "{error}");

    let source = three_functions();
    let encoded = encode_complete_lease(&source).unwrap();
    let fragment = decode(&encoded).unwrap();
    let mut mixed = decode(&encode_lease(&source, |_| false).unwrap()).unwrap();
    let error = mixed.supply_fragments([fragment]).unwrap_err();
    assert!(error.contains("compiler-owned symbolic bodies"), "{error}");
}

#[test]
fn mixed_program_refuses_distinct_bodies_claiming_the_same_symbol() {
    let first = function("shared", vec![op(crate::OpKind::RetVoid)]);
    let second = function(
        "shared",
        vec![op(crate::OpKind::Nop), op(crate::OpKind::RetVoid)],
    );
    let wire = encode_lease(&document(vec![first, second.clone()]), |position| {
        position == 0
    })
    .unwrap();
    let mut mixed = decode(&wire).unwrap();
    let fragment = AddressedProgram::from_compiler_document(document(vec![second])).unwrap();
    mixed.supply_fragments([fragment]).unwrap();
    let error = mixed.into_complete_document().err().unwrap();
    assert!(
        error.contains("compiled function symbol `shared` has multiple owners"),
        "{error}"
    );
}

#[test]
fn a_partial_lease_names_exactly_the_positions_it_cannot_fill() {
    let source = three_functions();
    let next = std::cell::Cell::new(0);
    let lease = encode_lease(&source, |position| {
        assert_eq!(position, next.replace(position + 1));
        position == 1
    })
    .unwrap();
    assert_eq!(next.get(), source.ir.functions.len());
    let missing = encode_lease(&source, |_| false).unwrap();
    let missing = decode(&missing).unwrap();
    assert_eq!(missing.digests(), lease_function_digests(&source).unwrap());
    assert!(
        missing
            .digests()
            .iter()
            .all(|digest| !missing.ships(digest))
    );
    let program = decode(&lease).unwrap();
    let digests = program.digests().to_vec();
    assert!(!program.ships(&digests[0]) && program.ships(&digests[1]));
    assert_eq!(
        program.assemble(|_, _| None).unwrap_err(),
        ProgramAssemblyError::MissingFunctions(vec![0, 2])
    );
    assert_eq!(
        decode(&lease)
            .unwrap()
            .into_complete_document()
            .unwrap_err(),
        "IR lease lacks 2 function bodies (first at program position 0)"
    );
}

#[test]
fn resident_bodies_fill_the_rest() {
    let source = three_functions();
    let digests = lease_function_digests(&source).unwrap();
    let complete = encode_complete_lease(&source).unwrap();
    let store: HashMap<FunctionDigest, AdmittedWireBody> =
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut &complete[..])
            .unwrap()
            .shipped_wire()
            .filter(|(digest, _)| *digest != digests[1])
            .map(|(digest, wire)| (digest, wire.clone()))
            .collect();
    let program = decode(&encode_lease(&source, |position| position == 1).unwrap()).unwrap();
    let mut asked = Vec::new();
    let document = program
        .assemble(|position, digest| {
            asked.push(position);
            store.get(digest).cloned()
        })
        .unwrap();
    assert_eq!(asked, [0, 2], "only unshipped positions consult the store");
    assert_eq!(
        contracts(&document.ir.functions),
        contracts(&source.ir.functions)
    );
}

#[test]
fn kept_wire_bytes_are_the_shipped_bytes_and_decode_to_the_admitted_body() {
    let source = three_functions();
    let digests = lease_function_digests(&source).unwrap();
    let lease = encode_lease(&source, |position| position != 0).unwrap();
    // One-shot receivers keep no bytes.
    assert_eq!(decode(&lease).unwrap().shipped_wire().count(), 0);
    let program = AddressedProgram::from_msgpack_reader_keeping_wire(&mut &lease[..]).unwrap();
    let mut kept: Vec<(FunctionDigest, AdmittedWireBody)> = program
        .shipped_wire()
        .map(|(digest, wire)| (digest, wire.clone()))
        .collect();
    kept.sort_by_key(|(digest, _)| *digest.as_bytes());
    let mut expected = vec![digests[1], digests[2]];
    expected.sort_by_key(|digest| *digest.as_bytes());
    assert_eq!(
        kept.iter().map(|(digest, _)| *digest).collect::<Vec<_>>(),
        expected
    );
    for (digest, wire) in &kept {
        let position = digests.iter().position(|d| d == digest).unwrap();
        // Independent oracle: the producer's own named-field encoding.
        let shipped = rmp_serde::to_vec_named(&source.ir.functions[position]).unwrap();
        assert_eq!(wire.bytes.as_ref(), shipped.as_slice());
        assert!(
            wire.retained_bytes() > shipped.len() + 2 * std::mem::size_of::<usize>(),
            "retention charges both the exact wire and its admitted symbolic facts"
        );
        assert_eq!(
            contracts(&[wire.decode().unwrap()]),
            contracts(&source.ir.functions[position..=position])
        );
    }
    // A program assembled from resident bytes equals one from a complete lease.
    let resident: HashMap<FunctionDigest, AdmittedWireBody> = kept.into_iter().collect();
    let first = AddressedProgram::from_msgpack_reader_keeping_wire(
        &mut &encode_lease(&source, |position| position == 0).unwrap()[..],
    )
    .unwrap();
    let from_resident = first
        .assemble(|_, digest| resident.get(digest).cloned())
        .unwrap();
    let complete = decode(&encode_complete_lease(&source).unwrap())
        .unwrap()
        .into_complete_document()
        .unwrap();
    assert_eq!(
        contracts(&from_resident.ir.functions),
        contracts(&complete.ir.functions)
    );
}

#[test]
fn a_body_that_fails_its_contract_never_becomes_wire_to_keep() {
    let bad = document(vec![function(
        "bad",
        vec![OpIR {
            kind: crate::OpKind::Ret,
            args: Some(vec!["v0".to_string()]),
            ..crate::OpIR::new(crate::OpKind::Ret)
        }],
    )]);
    let lease = encode_complete_lease(&bad).unwrap();
    let error = AddressedProgram::from_msgpack_reader_keeping_wire(&mut &lease[..])
        .err()
        .unwrap();
    assert!(error.contains("invalid SimpleIR contract"), "{error}");
}

#[test]
fn a_module_bound_alone_imports_the_slots_of_other_modules() {
    let slot = |module: &str, out: &str| OpIR {
        s_value: Some(module.to_owned()),
        out: Some(out.to_owned()),
        ..op(crate::OpKind::ModuleSlot)
    };
    let ops = vec![
        slot("own", "a"),
        slot("typing", "b"),
        op(crate::OpKind::RetVoid),
    ];
    let mut bodies = CompilerBodies::admit(vec![function("only", ops)]).unwrap();
    let imports = bodies.take_module_imports("own");
    assert_eq!(imports.into_iter().collect::<Vec<_>>(), ["typing"]);
    // Its own slot stays a claim on the registry that binds it.
    let error = bodies.bind(None, CodeSlotBindings::default()).unwrap_err();
    assert!(error.contains("op#0"), "{error}");
}

#[test]
fn a_body_fills_only_the_slot_its_own_bytes_name() {
    let source = three_functions();
    let mut forged = three_functions();
    forged.ir.functions[1].ops.insert(0, op(crate::OpKind::Nop));
    // The forged lease lists the honest digests but ships a different body.
    let honest = encode_lease(&source, |_| false).unwrap();
    let forged_body = rmp_serde::to_vec_named(&forged.ir.functions[1]).unwrap();
    let digests: Vec<u8> = lease_function_digests(&source)
        .unwrap()
        .iter()
        .flat_map(|digest| *digest.as_bytes())
        .collect();
    let lease = rmp_serde::to_vec_named(&LeaseWireRef {
        code_slots: &CodeSlotBindings::default(),
        function_bodies: vec![WireBytesRef(&forged_body)],
        function_digests: WireBytesRef(&digests),
        module_registry: &None,
        profile: &None,
    })
    .unwrap();
    assert!(decode(&honest).is_ok());
    let error = decode(&lease).err().unwrap();
    assert!(
        error.contains("is not in the program's digest list"),
        "{error}"
    );
}

#[test]
fn repeated_digests_and_bodies_are_refused() {
    let source = document(vec![function("only", vec![op(crate::OpKind::RetVoid)])]);
    let body = rmp_serde::to_vec_named(&source.ir.functions[0]).unwrap();
    let digest = *FunctionDigest::of_body(&body).as_bytes();
    let encode = |digests: &[u8], bodies: Vec<WireBytesRef<'_>>| {
        rmp_serde::to_vec_named(&LeaseWireRef {
            code_slots: &CodeSlotBindings::default(),
            function_bodies: bodies,
            function_digests: WireBytesRef(digests),
            module_registry: &None,
            profile: &None,
        })
        .unwrap()
    };
    let twice_listed = encode(&[digest, digest].concat(), Vec::new());
    assert!(
        decode(&twice_listed)
            .err()
            .unwrap()
            .contains("appears twice")
    );
    let twice_shipped = encode(&digest, vec![WireBytesRef(&body), WireBytesRef(&body)]);
    assert!(
        decode(&twice_shipped)
            .err()
            .unwrap()
            .contains("shipped twice")
    );
}

#[test]
fn the_lease_map_is_closed_and_complete() {
    let lease = encode_complete_lease(&three_functions()).unwrap();
    let mut trailing = lease.clone();
    trailing.push(0xc0);
    assert_eq!(
        decode(&trailing).err().unwrap(),
        "trailing bytes after the IR value"
    );
    // A retired protocol 2 `functions` array is an unknown field, not a program.
    let retired = rmp_serde::to_vec_named(&serde_json::json!({
        "functions": [],
        "function_bodies": [],
        "function_digests": serde_json::Value::Array(Vec::new()),
    }))
    .unwrap();
    assert!(decode(&retired).is_err());
    let mut truncated = lease;
    truncated.pop();
    assert!(decode(&truncated).is_err());
}

#[test]
fn bodies_pass_their_own_contract_on_admission_and_programs_on_assembly() {
    // Each body alone is valid; only the program breaks a cross-function fact.
    let mut caller = function("caller", vec![op(crate::OpKind::RetVoid)]);
    caller.execution_context = ExecutionContextPolicy::Inherited;
    caller.ops.insert(
        0,
        OpIR {
            kind: crate::OpKind::CallInternal,
            s_value: Some("callee".to_string()),
            out: Some("v0".to_string()),
            args: Some(Vec::new()),
            passes_execution_context: true,
            ..crate::OpIR::new(crate::OpKind::CallInternal)
        },
    );
    let source = document(vec![
        caller,
        function("callee", vec![op(crate::OpKind::RetVoid)]),
    ]);
    let program = decode(&encode_complete_lease(&source).unwrap()).unwrap();
    let direct = resolve_compiler_document(source).unwrap_err();
    match program.assemble(|_, _| None) {
        Err(ProgramAssemblyError::Invalid(reason)) => {
            assert!(
                reason == direct && reason.contains("targets non-inherited function `callee`"),
                "{reason}"
            )
        }
        other => panic!("expected a program contract error, got {:?}", other.err()),
    }
    // A body that breaks its own contract never reaches assembly.
    let void_with_value = document(vec![function(
        "bad",
        vec![OpIR {
            kind: crate::OpKind::Ret,
            args: Some(vec!["v0".to_string()]),
            ..crate::OpIR::new(crate::OpKind::Ret)
        }],
    )]);
    assert!(
        resolve_compiler_document(void_with_value.clone())
            .unwrap_err()
            .contains("invalid SimpleIR contract")
    );
    let error = decode(&encode_complete_lease(&void_with_value).unwrap())
        .err()
        .unwrap();
    assert!(error.contains("invalid SimpleIR contract"), "{error}");
}

#[test]
fn compiler_fragment_moves_only_the_requested_functions() {
    let program = three_functions();
    let expected = contracts(&program.ir.functions);
    let lease = encode_lease(&program, |position| position == 1).unwrap();
    let mut destination = decode(&lease).unwrap();
    let mut source = AddressedProgram::from_compiler_document(program).unwrap();
    let digests = source.digests().to_vec();
    let unknown = FunctionDigest::of_body(b"this body was never admitted");
    assert!(
        source
            .take_compiler_fragment(&[digests[0], unknown].into())
            .is_err()
    );
    assert_eq!(source.digests(), digests);
    assert!(source.ships(&digests[0]));

    let fragment = source
        .take_compiler_fragment(&[digests[2], digests[0]].into())
        .unwrap();
    assert_eq!(fragment.digests(), [digests[0], digests[2]]);
    assert_eq!(source.digests(), [digests[1]]);
    assert!(!source.ships(&digests[0]));
    assert!(source.ships(&digests[1]));
    destination.supply_fragments([fragment]).unwrap();
    let assembled = destination.into_complete_document().unwrap();
    assert_eq!(contracts(&assembled.ir.functions), expected);
}
