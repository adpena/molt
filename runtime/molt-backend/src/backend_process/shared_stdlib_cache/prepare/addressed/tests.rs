use super::*;
use crate::backend_process::input::content::{AddressedInputIdentity, ContentIdentity};
use crate::backend_process::prepared_link::{PreparedLinkSession, PreparedProgram};
use crate::backend_process::protocol::DaemonJobTarget;
use crate::backend_process::protocol::schema_generated::LinkPrepareRequest;
use crate::backend_process::{NativeArtifactKind, NativeTargetOptions};
use molt_ir::addressed_program::{AddressedProgram, encode_complete_lease, encode_lease};
use molt_ir::{BackendIrDocument, FunctionReturnAbi, OpIR, OpKind};

#[test]
fn builtin_load_keeps_the_published_value_when_one_use_is_bound() {
    use molt_backend::module_registry::ApplicationRegistryPacker;
    use molt_backend::tir::lower_from_simple::lower_to_tir_for_target;
    use molt_backend::tir::target_info::TargetInfo;
    use molt_codegen_abi::module_registry::{MODULE_REGISTRY_SCHEMA_VERSION, RegistryKind};
    use molt_ir::ir::registry_catalog::{
        ModuleRegistryCatalog, ModuleRegistryCatalogRow, RegistryCatalogPacker,
    };
    use molt_ir::runtime_fn_generated::RuntimeFn;
    use molt_ir::tir::ops::OpCode;
    use molt_python_identity::{IdentityMask, PythonIdentity};

    let source = serde_json::from_str::<SimpleIR>(
        r#"{"functions":[{"name":"mixed","module":"app","return_abi":"value",
            "params":["m","xs","x"],"ops":[
            {"kind":"const_str","s_value":"len","out":"len_name"},
            {"kind":"module_get_global","args":["m","len_name"],"out":"length"},
            {"kind":"const_str","s_value":"map","out":"map_name"},
            {"kind":"module_get_global","args":["m","map_name"],"out":"mapper"},
            {"kind":"call_func","args":["mapper","length","xs"],"out":"mapped"},
            {"kind":"binding_alias","args":["length"],"out":"view"},
            {"kind":"store_var","var":"f","args":["view"]},
            {"kind":"load_var","var":"f","out":"local"},
            {"kind":"call_func","args":["local","x"],"argument_custody":["transferred","transferred"],"out":"size"},
            {"kind":"ret","args":["size"]}]}]}"#,
    )
    .unwrap();
    let document = |source: SimpleIR, mask: IdentityMask| {
        let registry = ApplicationRegistryPacker::pack(ModuleRegistryCatalog {
            schema: MODULE_REGISTRY_SCHEMA_VERSION,
            registry_digest: "0".repeat(64),
            roots_fingerprint: 0,
            manifest_fingerprint: 0,
            catalog_rows: vec![ModuleRegistryCatalogRow {
                name: "app".into(),
                init_symbol: None,
                parent: None,
                alias_target: None,
                kind: RegistryKind::Source as u8,
                flags: 0,
                runtime_root: None,
                origin: String::new(),
                portions: Vec::new(),
                globals: Vec::new(),
                static_cells: None,
                builtins: mask.0,
            }],
        })
        .unwrap();
        BackendIrDocument {
            ir: source,
            module_registry: Some(registry),
            code_slots: Default::default(),
        }
    };
    let resolved = |source: SimpleIR, mask: IdentityMask| {
        AddressedProgram::from_compiler_document(document(source, mask))
            .unwrap()
            .resolve(|_, _| unreachable!())
            .unwrap()
    };
    let id = FunctionId::from_index(0);
    let mut proven = resolved(source.clone(), PythonIdentity::BUILTIN_LEN.mask());
    let mut revoked = resolved(source.clone(), IdentityMask::EMPTY);
    // A one-shot receiver opens the whole lease at once; it lowers the same
    // proven load, not a generic call (the Windows backend has no daemon).
    let lease = encode_complete_lease(&document(
        source.clone(),
        PythonIdentity::BUILTIN_LEN.mask(),
    ))
    .unwrap();
    let opened = AddressedProgram::from_msgpack_reader_with_registry::<ApplicationRegistryPacker>(
        &mut lease.as_slice(),
        false,
    )
    .and_then(AddressedProgram::into_complete_document)
    .unwrap();
    let one_shot = lower_to_tir_for_target(
        &Default::default(),
        &opened.ir.functions[0],
        &TargetInfo::native_release_fast(),
    );
    assert!(
        one_shot
            .blocks()
            .flat_map(|block| &block.ops)
            .any(|op| op.runtime == Some(RuntimeFn::Len))
    );
    let mut direct = source;
    // Keep the same call without the publication or the escaping use.
    let body = &mut direct.functions[0];
    body.ops.drain(2..8);
    body.ops[2].args.as_mut().unwrap()[0] = body.ops[1].out.clone().unwrap();
    let mut direct = resolved(direct, PythonIdentity::BUILTIN_LEN.mask());
    assert_eq!(proven.digest(id), revoked.digest(id));
    assert_ne!(
        application_source_key(&proven, id),
        application_source_key(&revoked, id)
    );

    let lower = |program: &mut ResolvedProgram| {
        let (body, _) = program.take_body(id).unwrap().materialize().unwrap();
        lower_to_tir_for_target(
            &Default::default(),
            &body,
            &TargetInfo::native_release_fast(),
        )
    };
    let direct = lower(&mut direct);
    molt_ir::tir::verify::verify_function(&direct).unwrap();
    let direct_ops: Vec<_> = direct.blocks().flat_map(|block| &block.ops).collect();
    assert!(
        direct_ops
            .iter()
            .any(|op| op.runtime == Some(RuntimeFn::Len))
    );
    assert!(
        direct_ops
            .iter()
            .all(|op| op.opcode != OpCode::ModuleGetGlobal)
    );

    let function = lower(&mut proven);
    molt_ir::tir::verify::verify_function(&function).unwrap();
    let ops: Vec<_> = function.blocks().flat_map(|block| &block.ops).collect();
    let mut loads = ops.iter().filter(|op| op.opcode == OpCode::ModuleGetGlobal);
    let length = loads.next().unwrap().results[0];
    let mapper = loads.next().unwrap().results[0];
    let mapped = ops.iter().find(|op| op.opcode == OpCode::Call).unwrap();
    assert_eq!(&mapped.operands[..2], &[mapper, length]);
    let size = ops
        .iter()
        .find(|op| op.opcode == OpCode::CallRuntime)
        .unwrap();
    assert_eq!(size.runtime, Some(RuntimeFn::Len));
    assert_eq!(
        size.operands,
        [function.block(function.entry_block).args[2].id]
    );
    assert!(
        lower(&mut revoked)
            .blocks()
            .flat_map(|block| &block.ops)
            .all(|op| op.opcode != OpCode::CallRuntime)
    );
}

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

/// The library calls a runtime entry the application may define itself. An
/// application body of that name binds the call; otherwise the runtime does.
const OPTIONAL: &str = "molt_print_newline";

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
        function("reader", "lib", vec![call(OpKind::Call, OPTIONAL)]),
        function("independent", "lib", Vec::new()),
    ];
    if with_provider {
        functions.push(function(OPTIONAL, "app", Vec::new()));
    }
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
        callables: None,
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
            hot_functions: vec![OPTIONAL.into(), "reader".into()],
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
    assert_eq!(layout.functions[rebound.index()].name, OPTIONAL);
}

#[test]
fn resident_host_entry_seeds_link_and_stdlib_reachability_after_reorder() {
    use molt_ir::runtime_fn_generated::RuntimeFn;

    let runtime = RuntimeFn::JsonParseScalarObj;
    let mut document = program(false);
    document.ir.functions.extend([
        function(
            molt_ir::HOST_INIT_SYMBOL,
            "app",
            vec![call(OpKind::CallInternal, "host_helper")],
        ),
        function(
            "host_helper",
            "lib",
            vec![OpIR {
                out: Some("literal".into()),
                s_value: Some(runtime.symbol().into()),
                ..OpIR::new(OpKind::ConstStr)
            }],
        ),
        function("dead", "lib", Vec::new()),
    ]);
    let full = encode_complete_lease(&document).unwrap();
    let admitted =
        AddressedProgram::from_msgpack_reader_keeping_wire(&mut full.as_slice()).unwrap();
    let stored: BTreeMap<_, _> = admitted
        .shipped_wire()
        .map(|(digest, body)| (digest, body.clone()))
        .collect();
    document.ir.functions.swap(3, 5);
    let partial = encode_lease(&document, |_| false).unwrap();
    let resolved = AddressedProgram::from_msgpack_reader_keeping_wire(&mut partial.as_slice())
        .unwrap()
        .resolve(|_, digest| stored.get(digest).cloned())
        .unwrap();

    let resources = crate::backend_process::BackendResources::default();
    let selection = Selection::build(&resolved, &native_request(&resources));
    assert_eq!(
        resolved.body_origin(FunctionId(5)),
        Some(BodyOrigin::ResidentWire)
    );
    assert!(selection.reached.contains(FunctionId(4)));
    assert!(selection.reached.contains(FunctionId(5)));
    assert!(!selection.reached.contains(FunctionId(3)));
    let link = molt_backend::passes::project_addressed_link_requirements(&resolved, &[], None);
    assert!(link.runtime_entries.contains(&runtime));
}

/// A row of the resolver can be the only use of a body. The selection and the
/// library partition must both keep it.
#[test]
fn a_body_that_only_the_resolver_names_stays_in_the_library() {
    let resources = crate::backend_process::BackendResources::default();
    for named in [false, true] {
        let mut document = program(false);
        document
            .ir
            .functions
            .push(function("host_only", "lib", Vec::new()));
        let wire = encode_complete_lease(&document).unwrap();
        let resolved = AddressedProgram::from_msgpack_reader_keeping_wire(&mut wire.as_slice())
            .unwrap()
            .resolve(|_, _| unreachable!())
            .unwrap();
        let request = NativeStdlibCachePrepare {
            callables: named.then(|| molt_backend::passes::AppCallableManifest {
                runtime_callables: Default::default(),
                compiled_bodies: ["host_only".to_string()].into(),
            }),
            ..native_request(&resources)
        };
        let selection = Selection::build(&resolved, &request);
        assert_eq!(selection.reached.contains(FunctionId(3)), named);
        let partition = super::super::partition::prepare_stdlib_partition(
            &mut document.ir,
            &request,
            &std::env::temp_dir().join("molt-resolver-root-test.a"),
            None,
        )
        .unwrap();
        let library = partition.stdlib_funcs.iter();
        assert_eq!(
            library.filter(|row| row.name == "host_only").count(),
            usize::from(named)
        );
    }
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

#[test]
fn archive_keeps_an_indivisible_source_closed_across_a_sibling_edit() {
    let resources = crate::backend_process::BackendResources::default();
    let resident = DaemonCache::new(Some(1 << 20));
    let partition = RetainedStdlibPartition::fixture([3; 32]);
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("program.a");
    let service = BackendEnvironment::from_process_settings([(
        "MOLT_CACHE".into(),
        dir.path().as_os_str().to_owned(),
    )])
    .unwrap();
    let manifest = serde_json::json!({
        "schema": "stdlib-manifest-v2-archive",
        "artifact_kind": "archive",
        "cache_key": "program",
        "target_triple": null,
        "compiler_fingerprint": "test-compiler",
    })
    .to_string();
    let prepare = |mut wire: &[u8], limit: usize, cache: &DaemonCache| {
        let environment = Arc::new(
            service
                .from_request(
                    serde_json::json!({"MOLT_MAX_FUNCTION_OPS":limit.to_string()})
                        .as_object()
                        .unwrap(),
                )
                .unwrap(),
        );
        let mut request = native_request(&resources);
        request.environment = &environment;
        request.native_output_kind = NativeArtifactKind::Archive;
        request.stdlib_archive_path = archive.to_str();
        let objects = NativeObjectCache::for_archive(
            &environment,
            &resources,
            &archive,
            Some("program"),
            Some(&manifest),
            None,
        )
        .unwrap()
        .unwrap();
        let program = AddressedProgram::from_msgpack_reader_keeping_wire(&mut wire).unwrap();
        let (pinned, _) = cache.admit_program(&program, |_| false).unwrap();
        let mut bodies = pinned.into_iter();
        let resolved = program.resolve(|_, _| bodies.next()).unwrap();
        let selection = Selection::build(&resolved, &request);
        let (ir, options) =
            prepare_application(resolved, request, selection, &partition, objects, cache).unwrap();
        let index = ir
            .functions
            .iter()
            .position(|row| row.name == "entry")
            .unwrap();
        let facts = &options.source_facts.as_ref().unwrap()[index];
        assert!(facts.split_refused_for(limit, None));
        assert!(!facts.split_refused_for(limit, Some(CompiledExecutionEntry::MoltIsolateImport)));
        (ir.functions[index].ops.len(), facts.contract.unwrap())
    };

    // Two calls and the return form one statement with no legal split.
    let mut document = program(false);
    let cold = prepare(&encode_complete_lease(&document).unwrap(), 2, &resident);
    // With no compiled entry, reachability starts at row zero. Keep the
    // old root reachable through the new caller when its dense ID shifts.
    document.ir.functions.insert(
        0,
        function("sibling", "app", vec![call(OpKind::CallInternal, "entry")]),
    );
    let delta = encode_lease(&document, |position| position == 0).unwrap();
    let edited = prepare(&delta, 2, &resident);
    let fresh = prepare(
        &encode_complete_lease(&document).unwrap(),
        2,
        &DaemonCache::new(Some(1 << 20)),
    );
    assert_eq!(cold.0, 3);
    assert_eq!(fresh.0, 3);
    assert_eq!(edited.0, 0, "the retained row should still be a header");
    assert_eq!(edited.1, fresh.1);
    assert_eq!(
        prepare(&delta, 1, &resident).0,
        3,
        "changed split policy must reopen"
    );
}
