use super::*;
use crate::backend_process::input::content::{AddressedInputIdentity, ContentIdentity};
use crate::backend_process::prepared_link::{PreparedLinkSession, PreparedProgram};
use crate::backend_process::protocol::DaemonJobTarget;
use crate::backend_process::protocol::schema_generated::LinkPrepareRequest;
use crate::backend_process::{NativeArtifactKind, NativeTargetOptions};
use molt_ir::addressed_program::{AddressedProgram, encode_complete_lease, encode_lease};
use molt_ir::{BackendIrDocument, FunctionReturnAbi, OpIR, OpKind};

fn function(name: &str, module: &str, operations: Vec<OpIR>) -> FunctionIR {
    FunctionIR {
        name: name.to_owned(),
        module: Some(module.to_owned()),
        return_abi: FunctionReturnAbi::Void,
        ops: operations
            .into_iter()
            .chain([OpIR::new(OpKind::RetVoid)])
            .collect(),
        ..Default::default()
    }
}

fn call(kind: OpKind, symbol: &str) -> OpIR {
    OpIR {
        s_value: Some(symbol.to_owned()),
        ..OpIR::new(kind)
    }
}

fn program(with_provider: bool) -> BackendIrDocument {
    let mut functions = vec![
        function(
            "entry",
            "app",
            vec![
                call(OpKind::CallInternal, "reader"),
                call(OpKind::CallInternal, "independent"),
            ],
        ),
        function("reader", "lib", vec![call(OpKind::Call, "optional")]),
        function("independent", "lib", Vec::new()),
    ];
    // The application either defines the provider or only declares it; a
    // reference always names a row.
    functions.push(if with_provider {
        function("optional", "app", Vec::new())
    } else {
        FunctionIR {
            name: "optional".to_owned(),
            return_abi: FunctionReturnAbi::Void,
            is_extern: true,
            ..Default::default()
        }
    });
    BackendIrDocument {
        ir: SimpleIR {
            functions,
            profile: None,
        },
        module_registry: None,
        code_slots: Default::default(),
    }
}

fn native_request(
    resources: &crate::backend_process::BackendResources,
) -> NativeStdlibCachePrepare<'_> {
    NativeStdlibCachePrepare {
        environment: &resources.environment,
        resources,
        code_slots: Default::default(),
        native_output_kind: NativeArtifactKind::Object,
        target_triple: None,
        stdlib_archive_path: None,
        expected_cache_key: None,
        expected_cache_manifest: None,
        have_entry_module: true,
        entry_module: "app",
        explicit_stdlib_modules: None,
        log_prefix: "test",
        module_registry: None,
    }
}

#[test]
fn current_provider_invalidates_closed_source_authority_without_opening_other_bodies() {
    let earlier = program(false);
    let wire = encode_complete_lease(&earlier).unwrap();
    let admitted =
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut wire.as_slice()).unwrap();
    let stored: BTreeMap<_, _> = admitted
        .shipped_wire()
        .map(|(digest, wire)| (digest, wire.clone()))
        .collect();
    let before = admitted.resolve(|_, _| unreachable!()).unwrap();
    let resources = crate::backend_process::BackendResources::default();
    let request = native_request(&resources);
    let baseline = Selection::build(&before, &request);
    assert!(baseline.library_is_closed);
    assert_eq!(baseline.library.len(), 2);

    let later = program(true);
    let wire = encode_lease(&later, |position| position == 3).unwrap();
    let admitted =
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut wire.as_slice()).unwrap();
    let resolved = admitted
        .resolve(|_, digest| stored.get(digest).cloned())
        .unwrap();
    let changed = Selection::build(&resolved, &request);
    assert!(!changed.library_is_closed);
    assert!(baseline.inputs[0].digest == changed.inputs[0].digest);
    assert!(baseline.inputs[0] != changed.inputs[0]);
    assert!(baseline.inputs[1] == changed.inputs[1]);
    let independent = changed.library[1];
    assert_eq!(
        resolved.body_origin(independent),
        Some(BodyOrigin::ResidentWire)
    );
    assert_eq!(
        resolved.callees(changed.library[0]).collect::<Vec<_>>(),
        [FunctionId(3)]
    );
}

#[test]
fn application_source_key_rebinds_layout_and_invalidates_provider_withdrawal() {
    let resolve = |document: BackendIrDocument| {
        AddressedProgram::from_compiler_document(document)
            .unwrap()
            .resolve(|_, _| unreachable!())
            .unwrap()
    };
    let before = resolve(program(false));
    let present = resolve(program(true));
    let mut shifted = program(true);
    shifted
        .ir
        .functions
        .insert(1, function("unrelated", "app", Vec::new()));
    let shifted = resolve(shifted);
    let reader_before = FunctionId(1);
    let reader_present = FunctionId(1);
    let reader_shifted = FunctionId(2);
    assert_eq!(before.digest(reader_before), present.digest(reader_present));
    assert_ne!(
        application_source_key(&before, reader_before),
        application_source_key(&present, reader_present)
    );
    assert_ne!(
        present.callees(reader_present).next(),
        shifted.callees(reader_shifted).next()
    );
    assert_eq!(
        application_source_key(&present, reader_present),
        application_source_key(&shifted, reader_shifted)
    );
}

#[test]
fn profile_layout_rebinds_deferred_source_edges_before_a_local_miss() {
    let document = program(true);
    let wire = encode_complete_lease(&document).unwrap();
    let admission =
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut wire.as_slice()).unwrap();
    let stored: BTreeMap<_, _> = admission
        .shipped_wire()
        .map(|(digest, body)| (digest, body.clone()))
        .collect();
    let partial = encode_lease(&document, |_| false).unwrap();
    let mut program = AddressedProgram::from_msgpack_reader_keeping_wire(&mut partial.as_slice())
        .unwrap()
        .resolve(|_, digest| stored.get(digest).cloned())
        .unwrap();
    let mut body = program.take_body(FunctionId(1)).unwrap();
    let mut layout = SimpleIR {
        functions: program
            .declarations()
            .iter()
            .map(|row| row.header())
            .collect(),
        profile: Some(molt_backend::PgoProfileIR {
            hot_functions: vec!["optional".into(), "reader".into()],
            ..Default::default()
        }),
    };
    molt_backend::passes::apply_profile_order_with(&mut layout, |order, map| {
        assert_eq!(order, &[0, 3, 1, 2]);
        body.remap_callees(|id| map[id.index()].unwrap());
    });
    let (source, origin) = body.materialize().unwrap();
    assert_eq!(origin, BodyOrigin::ResidentWire);
    assert_eq!(source.name, layout.functions[2].name);
    let rebound = source.ops[0].callee.unwrap();
    assert_eq!(layout.functions[rebound.index()].name, "optional");
}

impl RetainedStdlibPartition {
    pub(crate) fn fixture(authority: [u8; 32]) -> Self {
        let mut original = program(false);
        let wire = encode_complete_lease(&original).unwrap();
        let admitted =
            AddressedProgram::from_msgpack_reader_keeping_wire(&mut wire.as_slice()).unwrap();
        let resolved = admitted.resolve(|_, _| unreachable!()).unwrap();
        let resources = crate::backend_process::BackendResources::default();
        let request = native_request(&resources);
        let selection = Selection::build(&resolved, &request);
        let partition = super::super::partition::prepare_stdlib_partition(
            &mut original.ir,
            &request,
            &std::env::temp_dir().join("molt-addressed-archive-plan-test.a"),
            None,
        )
        .unwrap();
        Self::capture(
            authority,
            None,
            &partition,
            selection.inputs,
            BTreeMap::new(),
        )
    }
}

#[test]
fn prepared_generation_keeps_one_charged_plan_through_wire_cache_pressure() {
    let original = program(false);
    let original_wire = encode_complete_lease(&original).unwrap();
    let addressed =
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut original_wire.as_slice()).unwrap();
    let order = addressed.digests().to_vec();
    let program = addressed.resolve(|_, _| unreachable!()).unwrap();
    let resources = crate::backend_process::BackendResources::default();
    let request = native_request(&resources);
    let selection = Selection::build(&program, &request);
    let mut eager = original.ir;
    let partition = super::super::partition::prepare_stdlib_partition(
        &mut eager,
        &request,
        &std::env::temp_dir().join("molt-addressed-archive-plan-test.a"),
        None,
    )
    .unwrap();
    let authority = [1; 32];
    let plan = Arc::new(RetainedStdlibPartition::capture(
        authority,
        None,
        &partition,
        selection.inputs,
        BTreeMap::new(),
    ));
    let weak = Arc::downgrade(&plan);

    let pressure_document = BackendIrDocument {
        ir: SimpleIR {
            functions: vec![function(
                "pressure",
                "app",
                (0..256)
                    .map(|value| OpIR {
                        value: Some(value),
                        out: Some(format!("value_{value}")),
                        ..OpIR::new(OpKind::ConstInt)
                    })
                    .collect(),
            )],
            profile: None,
        },
        module_registry: None,
        code_slots: Default::default(),
    };
    let pressure_wire = encode_complete_lease(&pressure_document).unwrap();
    let probe_wire = encode_lease(&pressure_document, |_| false).unwrap();
    let pressure =
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut pressure_wire.as_slice()).unwrap();
    let pressure_bytes = pressure.shipped_wire().next().unwrap().1.retained_bytes();
    let budget = plan.retained_bytes().max(pressure_bytes) + 256;
    let cache = DaemonCache::new(Some(budget));
    drop(cache.install_stdlib(plan).unwrap());
    assert!(cache.lease_stdlib(authority).is_some());
    let mut session = PreparedLinkSession::default();
    session.pin_stdlib(&order, None, &cache);
    let mut abandoned = PreparedLinkSession::default();
    abandoned.pin_stdlib(&order, None, &cache);
    let probe =
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut probe_wire.as_slice()).unwrap();
    assert!(matches!(cache.admit_program(&probe, |_| false), Err(positions) if positions == [0]));
    cache.admit_program(&pressure, |_| false).unwrap();
    assert_eq!(cache.missing_functions(pressure.digests()), [0]);
    let admitted = pressure
        .resolve(|_, _| unreachable!("full retry has no resident dependency"))
        .unwrap();
    let written = admitted
        .into_document(|bodies| {
            bodies
                .into_iter()
                .map(|body| body.materialize().map(|(function, _)| function))
                .collect()
        })
        .unwrap();
    assert_eq!(written.ir.functions[0].name, "pressure");
    drop(abandoned);
    session.pin_stdlib(&order, None, &cache);
    let report = session
        .prepare(
            &Default::default(),
            &LinkPrepareRequest {
                ir_path: "lease".into(),
                target_triple: None,
                compiled_symbol_prefixes: Vec::new(),
                entry_module: "app".into(),
                stdlib_modules: vec!["lib".into()],
                stdlib_roots: Vec::new(),
            },
            PreparedProgram::Addressed(Box::new(program)),
            AddressedInputIdentity::new(
                ContentIdentity::of_bytes(&original_wire),
                order.iter().map(ToString::to_string).collect(),
            ),
        )
        .unwrap();
    assert!(weak.upgrade().is_some());
    let target = DaemonJobTarget::Native(NativeTargetOptions {
        target_triple: None,
        output_kind: NativeArtifactKind::Object,
    });
    let held = session.take(report.generation.unwrap(), &target).unwrap();
    assert_eq!(
        held.retained_stdlib.as_ref().unwrap().plan().authority(),
        &authority
    );
    drop(held);
    let pressure =
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut pressure_wire.as_slice()).unwrap();
    cache.admit_program(&pressure, |_| false).unwrap();
    assert!(cache.missing_functions(pressure.digests()).is_empty());
    assert!(cache.lease_stdlib(authority).is_none());
    assert!(weak.upgrade().is_none());
}
