use super::*;
use std::sync::Arc;

#[test]
fn shared_stdlib_cache_requires_matching_key() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "molt-stdlib-cache-key-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before unix epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
    let stdlib_path = tmp_dir.join("stdlib.a");
    let mut object = object::write::Object::new(
        object::BinaryFormat::Elf,
        object::Architecture::X86_64,
        object::Endianness::Little,
    );
    object.add_section(Vec::new(), b".text".to_vec(), object::SectionKind::Text);
    let bytes = object.write().expect("write object fixture");
    crate::backend_process::write_native_archive_bytes(&stdlib_path, &bytes)
        .expect("write stdlib archive");

    write_shared_stdlib_cache_sidecars(
        &stdlib_path,
        7,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        "partition-a",
        None,
        None,
    )
    .expect("write sidecars");
    assert!(shared_stdlib_cache_matches(
        &stdlib_path,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        Some("partition-a"),
    ));
    assert!(shared_stdlib_cache_matches(
        &stdlib_path,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        None,
    ));
    assert!(!shared_stdlib_cache_matches(
        &stdlib_path,
        Some("def456"),
        Some("{\"cache_key\":\"abc123\"}"),
        Some("partition-a"),
    ));
    assert!(!shared_stdlib_cache_matches(
        &stdlib_path,
        Some("abc123"),
        Some("{\"cache_key\":\"def456\"}"),
        Some("partition-a"),
    ));
    assert!(!shared_stdlib_cache_matches(
        &stdlib_path,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        Some("partition-b"),
    ));
    assert!(!shared_stdlib_cache_matches(
        &stdlib_path,
        Some("abc123"),
        None,
        Some("partition-a"),
    ));
    assert!(!shared_stdlib_cache_matches(&stdlib_path, None, None, None));

    std::fs::remove_file(stdlib_cache_partition_manifest_sidecar_path(&stdlib_path))
        .expect("remove partition manifest");
    assert!(!shared_stdlib_cache_matches(
        &stdlib_path,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        None,
    ));
    assert!(!shared_stdlib_cache_matches(
        &stdlib_path,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        Some("partition-a"),
    ));

    write_shared_stdlib_cache_sidecars(
        &stdlib_path,
        7,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        "partition-a",
        None,
        None,
    )
    .expect("rewrite sidecars");
    std::fs::write(&stdlib_path, b"changed-object").expect("mutate object");
    assert!(!shared_stdlib_cache_matches(
        &stdlib_path,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        Some("partition-a"),
    ));

    // Even current sidecars cannot relabel an old merged object as an archive.
    std::fs::write(&stdlib_path, &bytes).expect("replace archive with old-style object");
    write_shared_stdlib_cache_sidecars(
        &stdlib_path,
        7,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        "partition-a",
        None,
        None,
    )
    .expect("write matching object sidecars");
    assert!(!shared_stdlib_cache_matches(
        &stdlib_path,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        Some("partition-a")
    ));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn shared_stdlib_publish_lock_serializes_concurrent_threads() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "molt-stdlib-publish-lock-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before unix epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
    let stdlib_path = tmp_dir.join("stdlib.a");
    let first_inside = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let violation = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (first_entered_tx, first_entered_rx) = std::sync::mpsc::channel();
    let (second_entered_tx, second_entered_rx) = std::sync::mpsc::channel();

    let first_path = stdlib_path.clone();
    let first_inside_for_first = Arc::clone(&first_inside);
    let first_thread = std::thread::spawn(move || {
        with_shared_stdlib_cache_publish_lock(&first_path, || {
            first_inside_for_first.store(true, std::sync::atomic::Ordering::SeqCst);
            first_entered_tx.send(()).expect("signal first entered");
            std::thread::sleep(std::time::Duration::from_millis(150));
            first_inside_for_first.store(false, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
        .expect("first lock body");
    });

    first_entered_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("first thread entered lock");

    let second_path = stdlib_path.clone();
    let first_inside_for_second = Arc::clone(&first_inside);
    let violation_for_second = Arc::clone(&violation);
    let second_thread = std::thread::spawn(move || {
        with_shared_stdlib_cache_publish_lock(&second_path, || {
            if first_inside_for_second.load(std::sync::atomic::Ordering::SeqCst) {
                violation_for_second.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            second_entered_tx.send(()).expect("signal second entered");
            Ok(())
        })
        .expect("second lock body");
    });

    assert!(
        second_entered_rx
            .recv_timeout(std::time::Duration::from_millis(40))
            .is_err(),
        "second publisher entered while the first publisher held the lock"
    );
    first_thread.join().expect("join first publisher");
    second_entered_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("second publisher eventually entered");
    second_thread.join().expect("join second publisher");
    assert!(
        !violation.load(std::sync::atomic::Ordering::SeqCst),
        "shared stdlib publish lock allowed overlapping writers"
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn shared_stdlib_partition_manifest_tracks_names_and_bodies() {
    let func_a = FunctionIR {
        module: Some("sys".to_string()),
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "molt_init_sys".to_string(),
        params: vec![],
        ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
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
    let func_b = FunctionIR {
        module: Some("sys".to_string()),
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "sys__version".to_string(),
        params: vec![],
        ops: vec![OpIR {
            s_value: Some("3.12".to_string()),
            ..OpIR::new(molt_ir::OpKind::ConstStr)
        }],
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
    let mut changed = func_b.clone();
    changed.ops[0].s_value = Some("3.13".to_string());

    let mut ordered_functions = vec![func_a.clone(), func_b.clone()];
    let mut reordered_functions = vec![func_b, func_a.clone()];
    let mut changed_functions = vec![func_a, changed];
    let mut context_changed_functions = ordered_functions.clone();
    context_changed_functions[0].execution_context =
        molt_backend::ir::ExecutionContextPolicy::Local;
    let ordered_context = molt_backend::SimpleBackend::prepare_module_context(
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &mut ordered_functions,
    );
    let reordered_context = molt_backend::SimpleBackend::prepare_module_context(
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &mut reordered_functions,
    );
    let changed_context = molt_backend::SimpleBackend::prepare_module_context(
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &mut changed_functions,
    );
    let context_changed_context = molt_backend::SimpleBackend::prepare_module_context(
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &mut context_changed_functions,
    );
    let ordered =
        shared_stdlib_partition_manifest(&ordered_functions, None, &ordered_context, None)
            .expect("partition manifest");
    let reordered =
        shared_stdlib_partition_manifest(&reordered_functions, None, &reordered_context, None)
            .expect("partition manifest");
    let body_changed =
        shared_stdlib_partition_manifest(&changed_functions, None, &changed_context, None)
            .expect("partition manifest");
    let execution_context_changed = shared_stdlib_partition_manifest(
        &context_changed_functions,
        None,
        &context_changed_context,
        None,
    )
    .expect("execution-context-mutated partition manifest");
    let mut altered_context_json =
        serde_json::to_value(&ordered_context).expect("serialize module context");
    altered_context_json["function_linkage_abis"]["molt_init_sys"]["return_type"] =
        serde_json::json!("F64");
    let altered_context: molt_backend::NativeBackendModuleContext =
        serde_json::from_value(altered_context_json).expect("deserialize altered linkage context");
    let linkage_changed =
        shared_stdlib_partition_manifest(&ordered_functions, None, &altered_context, None)
            .expect("linkage-mutated partition manifest");

    assert_eq!(ordered, reordered);
    assert_ne!(ordered, body_changed);
    assert_ne!(
        ordered, execution_context_changed,
        "cache admission manifest must bind the complete FunctionIR contract"
    );
    assert_ne!(
        ordered, linkage_changed,
        "cache admission manifest must bind exact linkage carriers even when FunctionIR is unchanged"
    );
    assert!(ordered.contains("\"molt_init_sys\""));
    assert!(ordered.contains("\"sys__version\""));
    assert!(ordered.contains("\"schema\":\"stdlib-partition-v3\""));
}

#[test]
fn shared_stdlib_partition_rejects_unclosed_copy_reference() {
    let userdict_copy = FunctionIR {
        module: Some("collections".to_string()),
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "collections__UserDict_copy".to_string(),
        params: vec!["self".to_string()],
        ops: vec![OpIR {
            s_value: Some("copy__copy".to_string()),
            args: Some(vec!["self".to_string()]),
            out: Some("v0".to_string()),
            ..OpIR::new(molt_ir::OpKind::Call)
        }],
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
    let copy_init = FunctionIR {
        module: Some("copy".to_string()),
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "molt_init_copy".to_string(),
        params: vec![],
        ops: vec![OpIR {
            s_value: Some("copy__molt_module_chunk_1".to_string()),
            out: Some("v0".to_string()),
            ..OpIR::new(molt_ir::OpKind::Call)
        }],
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
    let copy_chunk = FunctionIR {
        module: Some("copy".to_string()),
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "copy__molt_module_chunk_1".to_string(),
        params: vec![],
        ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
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
    let copy_copy = FunctionIR {
        module: Some("copy".to_string()),
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "copy__copy".to_string(),
        params: vec!["obj".to_string()],
        ops: vec![OpIR {
            args: Some(vec!["obj".to_string()]),
            ..OpIR::new(molt_ir::OpKind::Ret)
        }],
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
    let valid_partition = vec![
        userdict_copy.clone(),
        copy_init,
        copy_chunk,
        copy_copy.clone(),
    ];
    let valid_function_names: std::collections::BTreeSet<String> = valid_partition
        .iter()
        .map(|func| func.name.clone())
        .collect();
    validate_shared_stdlib_partition(&valid_partition, &valid_function_names)
        .expect("closed partition");

    let invalid_partition = partition_document(
        &["collections__UserDict_copy"],
        &[userdict_copy, copy_copy.clone()],
    );
    let invalid_function_names: std::collections::BTreeSet<String> =
        ["collections__UserDict_copy", "copy__copy"]
            .into_iter()
            .map(str::to_string)
            .collect();
    let issue = shared_stdlib_partition_closure_issue(&invalid_partition, &invalid_function_names)
        .expect("missing copy reference");
    assert!(issue.contains("collections__UserDict_copy -> copy__copy"));
    assert!(validate_shared_stdlib_partition(&invalid_partition, &invalid_function_names).is_err());
}

#[test]
fn shared_stdlib_cache_sidecar_write_failures_propagate() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "molt-stdlib-cache-key-error-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before unix epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
    let blocking = tmp_dir.join("not-a-dir");
    std::fs::write(&blocking, b"x").expect("write blocking file");
    let stdlib_path = blocking.join("stdlib.a");

    let err = write_shared_stdlib_cache_sidecars(
        &stdlib_path,
        7,
        Some("abc123"),
        Some("{\"cache_key\":\"abc123\"}"),
        "partition-a",
        None,
        None,
    )
    .expect_err("sidecar writes should fail when parent is not a directory");
    assert!(!err.to_string().is_empty());

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

fn stdlib_code_slot_fixture(owner: &str) -> Vec<OpIR> {
    vec![
        OpIR {
            s_value: Some("<module>".into()),
            out: Some("code_name".into()),
            ..OpIR::new(molt_ir::OpKind::ConstStr)
        },
        OpIR {
            value: Some(0),
            out: Some("zero".into()),
            ..OpIR::new(molt_ir::OpKind::Const)
        },
        OpIR {
            out: Some("linetable".into()),
            ..OpIR::new(molt_ir::OpKind::ConstNone)
        },
        OpIR {
            args: Some(vec![]),
            out: Some("names".into()),
            ..OpIR::new(molt_ir::OpKind::TupleNew)
        },
        OpIR {
            args: Some(vec![]),
            out: Some("globals".into()),
            ..OpIR::new(molt_ir::OpKind::DictNew)
        },
        OpIR {
            args: Some(
                [
                    "code_name",
                    "code_name",
                    "zero",
                    "linetable",
                    "names",
                    "names",
                    "zero",
                    "zero",
                    "zero",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            ),
            out: Some("code".into()),
            ..OpIR::new(molt_ir::OpKind::CodeNew)
        },
        OpIR {
            args: Some(vec!["code".into(), "globals".into()]),
            s_value: Some(owner.into()),
            ..OpIR::new(molt_ir::OpKind::CodeSlotSet)
        },
    ]
}

#[test]
fn dead_function_elimination_prunes_stdlib_before_partition() {
    let mut ir = SimpleIR {
        functions: vec![
            FunctionIR {
                module: None,
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "molt_main".to_string(),
                params: vec![],
                ops: vec![OpIR {
                    s_value: Some("molt_init_sys".to_string()),
                    ..OpIR::new(molt_ir::OpKind::CallInternal)
                }],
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
            },
            FunctionIR {
                module: Some("app".to_string()),
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "molt_init_app".to_string(),
                params: vec![],
                ops: vec![],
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
            },
            FunctionIR {
                module: Some("app".to_string()),
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "app__module".to_string(),
                params: vec![],
                ops: vec![],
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
            },
            FunctionIR {
                module: Some("sys".to_string()),
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "molt_init_sys".to_string(),
                params: vec![],
                ops: stdlib_code_slot_fixture("molt_init_sys"),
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
            },
            FunctionIR {
                module: Some("json".to_string()),
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "molt_init_json".to_string(),
                params: vec![],
                ops: stdlib_code_slot_fixture("molt_init_json"),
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
            },
        ],
        profile: None,
    };

    ir.resolve_function_references().unwrap();
    molt_backend::eliminate_dead_functions(&Default::default(), &mut ir);
    let retained: std::collections::BTreeSet<_> =
        ir.functions.iter().map(|func| func.name.as_str()).collect();

    assert!(retained.contains("molt_main"));
    assert!(retained.contains("molt_init_sys"));
    assert!(!retained.contains("molt_init_json"));
}

#[test]
fn prune_and_partition_native_stdlib_keeps_only_reachable_stdlib() {
    let mut ir = SimpleIR {
        functions: vec![
            FunctionIR {
                module: None,
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "molt_main".to_string(),
                params: vec![],
                ops: vec![OpIR {
                    s_value: Some("molt_init_sys".to_string()),
                    ..OpIR::new(molt_ir::OpKind::CallInternal)
                }],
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
            },
            FunctionIR {
                module: Some("app".to_string()),
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "molt_init_app".to_string(),
                params: vec![],
                ops: vec![],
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
            },
            FunctionIR {
                module: Some("app".to_string()),
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "app__module".to_string(),
                params: vec![],
                ops: vec![],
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
            },
            FunctionIR {
                module: Some("sys".to_string()),
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "molt_init_sys".to_string(),
                params: vec![],
                ops: [
                    vec![OpIR {
                        s_value: Some("sys_helper".to_string()),
                        ..OpIR::new(molt_ir::OpKind::CallInternal)
                    }],
                    stdlib_code_slot_fixture("molt_init_sys"),
                ]
                .concat(),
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
            },
            FunctionIR {
                name: "sys_helper".to_string(),
                module: Some("sys".to_string()),
                ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
                ..Default::default()
            },
            FunctionIR {
                module: Some("json".to_string()),
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "molt_init_json".to_string(),
                params: vec![],
                ops: stdlib_code_slot_fixture("molt_init_json"),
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
            },
        ],
        profile: None,
    };

    let stdlib_modules =
        molt_ir::stdlib_modules::StdlibModules::from_wire_names(vec!["sys".into()]);
    let cache_dir =
        std::env::temp_dir().join(format!("molt-partition-contracts-{}", std::process::id(),));
    let mut cache =
        molt_backend::tir::cache::CompilationCache::open(&Default::default(), cache_dir.clone());
    let mut without_cache = ir.clone();
    let partition = prune_and_partition_native_stdlib(
        &mut ir,
        "app",
        Some(&stdlib_modules),
        &molt_ir::FunctionSet::default(),
        Some(&mut cache),
    );
    // The user document holds its bodies, then an extern row per stdlib
    // function they reference (HF-847 slice 1, C2).
    let user_names: Vec<_> = partition
        .user_remaining
        .iter()
        .filter(|func| !func.is_extern)
        .map(|func| func.name.as_str())
        .collect();
    let stdlib_names: Vec<_> = partition
        .stdlib_funcs
        .iter()
        .map(|func| func.name.as_str())
        .collect();

    assert_eq!(user_names, vec!["molt_main"]);
    assert_eq!(stdlib_names, vec!["molt_init_sys", "sys_helper"]);
    assert_eq!(
        partition.stdlib_funcs[0].ops[0].callee,
        Some(molt_ir::FunctionId(1))
    );
    let retained = partition
        .stdlib_contracts
        .as_deref()
        .expect("carrier cache hashed the body");
    let projected = shared_stdlib_partition_manifest(
        &partition.stdlib_funcs,
        Some(retained),
        &partition.module_context,
        None,
    )
    .expect("retained contracts");
    let rehashed = shared_stdlib_partition_manifest(
        &partition.stdlib_funcs,
        None,
        &partition.module_context,
        None,
    )
    .expect("canonical contracts of the remapped stdlib");
    assert_eq!(projected, rehashed);
    let app_table = molt_ir::FunctionTable::of(&partition.user_remaining);
    let retained_app = partition
        .user_facts
        .as_ref()
        .expect("application source facts");
    assert_eq!(retained_app.len(), partition.user_remaining.len());
    assert_eq!(
        retained_app[0].contract,
        Some(
            molt_ir::ir::ResolvedFunctionIrContract::of(&partition.user_remaining[0], &app_table)
                .unwrap()
        ),
    );
    assert!(
        retained_app[1].contract.is_none(),
        "projected extern has no body"
    );

    let uncached = prune_and_partition_native_stdlib(
        &mut without_cache,
        "app",
        Some(&stdlib_modules),
        &molt_ir::FunctionSet::default(),
        None,
    );
    assert!(uncached.stdlib_contracts.is_none());
    assert_eq!(
        shared_stdlib_partition_manifest(
            &uncached.stdlib_funcs,
            uncached.stdlib_contracts.as_deref(),
            &uncached.module_context,
            None,
        )
        .unwrap(),
        projected,
    );
    drop(cache);
    std::fs::remove_dir_all(cache_dir).expect("remove contract test cache");
}

#[test]
fn prune_and_partition_native_stdlib_keeps_non_entry_user_module_in_user_partition() {
    let mut ir = SimpleIR {
        functions: vec![
            FunctionIR {
                module: None,
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "molt_main".to_string(),
                params: vec![],
                ops: vec![OpIR {
                    s_value: Some("demo__module".to_string()),
                    ..OpIR::new(molt_ir::OpKind::Call)
                }],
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
            },
            FunctionIR {
                module: Some("demo".to_string()),
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "demo__module".to_string(),
                params: vec![],
                ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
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
            },
            FunctionIR {
                module: None,
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "molt_isolate_import".to_string(),
                params: vec!["p0".to_string()],
                ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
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
            },
        ],
        profile: None,
    };

    let stdlib_modules = molt_ir::stdlib_modules::StdlibModules::default();
    let partition = prune_and_partition_native_stdlib(
        &mut ir,
        "__main__",
        Some(&stdlib_modules),
        &molt_ir::FunctionSet::default(),
        None,
    );
    // The user document holds its bodies, then an extern row per stdlib
    // function they reference (HF-847 slice 1, C2).
    let user_names: Vec<_> = partition
        .user_remaining
        .iter()
        .filter(|func| !func.is_extern)
        .map(|func| func.name.as_str())
        .collect();
    let stdlib_names: Vec<_> = partition
        .stdlib_funcs
        .iter()
        .map(|func| func.name.as_str())
        .collect();

    assert_eq!(
        user_names,
        vec!["molt_main", "demo__module", "molt_isolate_import"]
    );
    assert!(stdlib_names.is_empty());
}

#[test]
fn shared_stdlib_resolver_keeps_only_reachable_descriptor_publishers() {
    let mut ir: SimpleIR = serde_json::from_value(serde_json::json!({
        "functions": [
            {"return_abi": "void", "name": "molt_main", "params": [], "ops": [{"kind": "ret_void"}]},
            {"return_abi": "void", "name": "registry_init", "module": "used", "params": ["kernel"], "ops": [
                {"kind": "const_str", "out": "descriptor", "s_value":
                    "{\"python_bodies\":{\"helper\":{\"symbol\":\"live_body\"}}}"},
                {"kind": "call", "s_value": "molt_gpu_kernel_descriptor_set", "args": ["kernel", "descriptor"]},
                {"kind": "ret_void"}
            ]},
            {"return_abi": "void", "name": "dead_publisher", "module": "unused", "params": ["kernel"], "ops": [
                {"kind": "const_str", "out": "descriptor", "s_value":
                    "{\"python_bodies\":{\"helper\":{\"symbol\":\"dead_body\"}}}"},
                {"kind": "call", "s_value": "molt_gpu_kernel_descriptor_set", "args": ["kernel", "descriptor"]},
                {"kind": "ret_void"}
            ]},
            {"return_abi": "void", "name": "live_body", "module": "used", "params": [], "ops": [{"kind": "ret_void"}]},
            {"return_abi": "void", "name": "dead_body", "module": "unused", "params": [], "ops": [{"kind": "ret_void"}]}
        ]
    }))
    .expect("valid application IR");
    let partition = prune_and_partition_native_stdlib(
        &mut ir,
        "app",
        Some(&molt_ir::stdlib_modules::StdlibModules::from_wire_names(
            vec!["used".into(), "unused".into()],
        )),
        &[molt_ir::FunctionId(1)].into_iter().collect(),
        None,
    );
    assert_eq!(
        partition.app_callable_manifest.compiled_bodies,
        std::collections::BTreeSet::from(["live_body".into()])
    );
    let stdlib_symbols: std::collections::BTreeSet<_> = partition
        .stdlib_funcs
        .iter()
        .map(|function| function.name.as_str())
        .collect();
    assert_eq!(
        stdlib_symbols,
        std::collections::BTreeSet::from(["registry_init", "live_body"])
    );
}

#[test]
fn compile_stdlib_cache_archive_emits_parseable_empty_member() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "molt-empty-stdlib-cache-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before unix epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
    let stdlib = tmp_dir.join("empty-stdlib.a");

    let planned = plan_stdlib_cache_archive(
        &Default::default(),
        &Default::default(),
        Vec::new(),
        None,
        None,
        molt_backend::NativeBackendModuleContext::default(),
        None,
    )
    .expect("plan empty stdlib cache");
    assert_eq!(planned.archive_key(), None, "no reuse without a manifest");
    planned
        .assemble(
            &Default::default(),
            &Default::default(),
            "MOLT_BACKEND(test)",
            None,
            |objects, provenance| {
                assert_eq!(
                    provenance.content_key, None,
                    "uncached assembly must not claim a retained content generation"
                );
                assert_eq!(provenance.workers.len(), objects.len());
                crate::backend_process::write_native_archive_objects(&stdlib, objects)
                    .map(|_unpersisted_content| ())
            },
        )
        .expect("empty stdlib cache must emit an object");

    let bytes = std::fs::read(&stdlib).expect("read emitted empty stdlib object");
    assert!(
        !bytes.is_empty(),
        "empty stdlib cache path must publish a real object file"
    );
    assert_native_archive_members(&bytes, 1);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
#[cfg(molt_backend_daemon)]
fn daemon_empty_stdlib_partition_emits_cache_artifact_and_sidecars() {
    const MANIFEST: &str = r#"{"schema":"stdlib-manifest-v2-archive","artifact_kind":"archive","cache_key":"daemon-empty-key","cache_variant":"profile=test;codegen_env=test","compiler_fingerprint":"test","target_triple":null}"#;
    let _env_guard = TestEnvGuard::clear(&DAEMON_REQUEST_ENV_KEYS);
    let tmp_dir = std::env::temp_dir().join(format!(
        "molt-daemon-empty-stdlib-cache-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before unix epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
    let output = tmp_dir.join("out.a");
    let stdlib = tmp_dir.join("stdlib.a");
    let runtime_symbols = tmp_dir.join("runtime_callable_symbols.txt");
    std::fs::write(&runtime_symbols, "molt_main\n").expect("write runtime symbols");

    unsafe {
        std::env::set_var("MOLT_ENTRY_MODULE", "demo");
        std::env::set_var("MOLT_STDLIB_OBJ", &stdlib);
        std::env::set_var("MOLT_STDLIB_CACHE_KEY", "daemon-empty-key");
        std::env::set_var("MOLT_STDLIB_CACHE_MANIFEST", MANIFEST);
        std::env::set_var("MOLT_STDLIB_MODULES", "[\"sys\"]");
        std::env::set_var("MOLT_RUNTIME_CALLABLE_SYMBOLS", &runtime_symbols);
        std::env::set_var(
            "MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256",
            "43680cea8aab2362ef31a1c5bda58907d8dfcf0c1b1d79a15b41942f7230dd71",
        );
    }

    let job = DaemonJobRequest {
        id: "job0".to_string(),
        target: DaemonJobTarget::Native(NativeTargetOptions {
            target_triple: None,
            output_kind: NativeArtifactKind::Archive,
        }),
        output: output.to_string_lossy().into_owned(),
        cache_key: "".to_string(),
        function_cache_key: None,
        skip_module_output_if_synced: false,
        skip_function_output_if_synced: false,
        ir_source: DaemonIrSource::Lease(write_daemon_ir_fixture(
            &tmp_dir.join("input.msgpack"),
            &SimpleIR {
                functions: vec![
                    FunctionIR {
                        module: None,
                        return_abi: molt_ir::FunctionReturnAbi::Void,
                        name: "molt_main".to_string(),
                        params: vec![],
                        ops: vec![OpIR {
                            s_value: Some("demo__module".to_string()),
                            ..OpIR::new(molt_ir::OpKind::Call)
                        }],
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
                    },
                    FunctionIR {
                        module: Some("demo".to_string()),
                        return_abi: molt_ir::FunctionReturnAbi::Void,
                        name: "demo__module".to_string(),
                        params: vec![],
                        ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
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
                    },
                    FunctionIR {
                        module: None,
                        return_abi: molt_ir::FunctionReturnAbi::Void,
                        name: "molt_isolate_bootstrap".to_string(),
                        params: vec![],
                        ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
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
                    },
                    FunctionIR {
                        module: None,
                        return_abi: molt_ir::FunctionReturnAbi::Void,
                        name: "molt_isolate_import".to_string(),
                        params: vec!["p0".to_string()],
                        ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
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
                    },
                ],
                profile: None,
            },
        )),
        config_namespace: None,
    };

    let cache = DaemonCache::new(None);
    let environment =
        std::sync::Arc::new(molt_ir::backend_environment::BackendEnvironment::capture().unwrap());
    let result = compile_single_job(&environment, job, &cache);

    assert!(result.ok, "daemon compile failed: {:?}", result.message);
    assert_native_archive_members(
        &std::fs::read(&output).expect("read application archive"),
        1,
    );
    let stdlib_bytes = std::fs::read(&stdlib).expect("read daemon empty stdlib archive");
    assert!(
        !stdlib_bytes.is_empty(),
        "daemon empty stdlib cache must publish a real archive"
    );
    assert_native_archive_members(&stdlib_bytes, 1);
    assert_eq!(
        std::fs::read_to_string(stdlib_cache_count_sidecar_path(&stdlib))
            .expect("read stdlib count sidecar"),
        "0"
    );
    assert_eq!(
        read_stdlib_cache_key(&stdlib).as_deref(),
        Some("daemon-empty-key")
    );
    assert_eq!(
        read_stdlib_cache_manifest(&stdlib).as_deref(),
        Some(MANIFEST)
    );
    let partition_manifest =
        std::fs::read_to_string(stdlib_cache_partition_manifest_sidecar_path(&stdlib))
            .expect("read stdlib partition manifest");
    assert!(partition_manifest.contains("\"functions\":[]"));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn daemon_native_without_stdlib_obj_keeps_full_ir() {
    let _env_guard = TestEnvGuard::clear(&["MOLT_STDLIB_OBJ", "MOLT_ENTRY_MODULE"]);
    let mut ir = SimpleIR {
        functions: vec![
            FunctionIR {
                module: None,
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "molt_main".to_string(),
                params: vec![],
                ops: vec![OpIR {
                    s_value: Some("demo__module".to_string()),
                    ..OpIR::new(molt_ir::OpKind::Call)
                }],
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
            },
            FunctionIR {
                module: Some("demo".to_string()),
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "demo__module".to_string(),
                params: vec![],
                ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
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
            },
            FunctionIR {
                module: None,
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "molt_isolate_bootstrap".to_string(),
                params: vec![],
                ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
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
            },
            FunctionIR {
                module: None,
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "molt_isolate_import".to_string(),
                params: vec!["p0".to_string()],
                ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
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
            },
        ],
        profile: None,
    };

    // Mirror the daemon native path: without a stdlib cache target,
    // it must compile the full IR, not the drained remainder.
    let maybe_stdlib =
        crate::backend_process::shared_stdlib_archive_path_from_env(&Default::default())
            .expect("shared stdlib request admission");
    if maybe_stdlib.is_none() {
        ir.resolve_function_references().unwrap();
        molt_backend::eliminate_dead_functions(&Default::default(), &mut ir);
    }

    let names: Vec<_> = ir.functions.iter().map(|func| func.name.as_str()).collect();

    assert_eq!(
        names,
        vec![
            "molt_main",
            "demo__module",
            "molt_isolate_bootstrap",
            "molt_isolate_import"
        ]
    );
}

#[test]
fn shared_stdlib_async_edge_agrees_with_dfe_and_object_dependencies() {
    check_provider_reference_boundary(vec![OpIR {
        s_value: Some("application_body".into()),
        ..OpIR::new(molt_ir::OpKind::CallAsync)
    }]);
}

#[test]
fn shared_stdlib_gpu_edge_agrees_with_dfe_and_object_dependencies() {
    let descriptor = OpIR {
        s_value: Some(r#"{"python_bodies":{"buffer_get":{"symbol":"application_body"}}}"#.into()),
        out: Some("descriptor".into()),
        ..OpIR::new(molt_ir::OpKind::ConstStr)
    };
    check_provider_reference_boundary(vec![
        descriptor.clone(),
        OpIR {
            s_value: Some("molt_gpu_kernel_descriptor_set".into()),
            args: Some(vec!["kernel".into(), "descriptor".into()]),
            ..OpIR::new(molt_ir::OpKind::Call)
        },
    ]);
    // Identical guest data without the compiler's publisher creates no edge.
    let literal_only = FunctionIR {
        name: "provider".into(),
        ops: vec![descriptor],
        ..FunctionIR::default()
    };
    let all_names =
        std::collections::BTreeSet::from(["provider".to_owned(), "application_body".to_owned()]);
    validate_shared_stdlib_partition(std::slice::from_ref(&literal_only), &all_names)
        .expect("guest strings do not create executable dependencies");
    assert!(
        !molt_backend::NativeBackendModuleContext::object_dependencies(&[literal_only])
            .contains("application_body")
    );
}

/// The partition document holding `bodies` (by name) of the decoded program
/// `all`: references outside it are extern rows, as the partition boundary
/// builds them (HF-847 slice 1, C2).
fn partition_document(bodies: &[&str], all: &[FunctionIR]) -> Vec<FunctionIR> {
    let mut source = all.to_vec();
    molt_ir::function_table::resolve_function_references(&mut source).unwrap();
    let selected = bodies
        .iter()
        .map(|name| {
            let index = source.iter().position(|f| f.name == *name).unwrap();
            (
                molt_ir::FunctionId::from_index(index),
                source[index].clone(),
            )
        })
        .collect();
    molt_ir::function_table::project_document(selected, |old| source[old.index()].clone())
}

fn check_provider_reference_boundary(ops: Vec<OpIR>) {
    let provider = FunctionIR {
        name: "provider".into(),
        params: vec!["kernel".into()],
        ops,
        ..FunctionIR::default()
    };
    let target = FunctionIR {
        name: "application_body".into(),
        ops: vec![OpIR::new(molt_ir::OpKind::RetVoid)],
        ..FunctionIR::default()
    };
    let functions = vec![provider.clone(), target];
    let all_names = functions
        .iter()
        .map(|function| function.name.clone())
        .collect();
    let mut functions = functions;
    molt_ir::function_table::resolve_function_references(&mut functions).unwrap();
    let reached = molt_tir::passes::reachable_functions(
        &Default::default(),
        &functions,
        &molt_ir::FunctionSet::default(),
    );
    assert!(
        reached.contains(molt_ir::FunctionId(1)),
        "the descriptor retains application_body"
    );
    let provider_only = partition_document(&["provider"], &functions);
    let dependencies =
        molt_backend::NativeBackendModuleContext::object_dependencies(&provider_only);
    assert!(dependencies.contains("application_body"));
    let issue = shared_stdlib_partition_closure_issue(&provider_only, &all_names)
        .expect("a provider cannot depend on an application-defined body");
    assert!(issue.contains("provider -> application_body"));
    validate_shared_stdlib_partition(&functions, &all_names)
        .expect("moving the target into the provider closes the dependency");
    // Names not defined by this program retain the existing external/import
    // contract; this boundary must not invent a definition for them.
    validate_shared_stdlib_partition(
        &provider_only,
        &std::collections::BTreeSet::from(["provider".to_owned()]),
    )
    .expect("external symbols are admitted by the target linkage authority");
}
