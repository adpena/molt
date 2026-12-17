use super::*;
use molt_ir::backend_environment::{self as backend_env, BackendEnv};
use std::sync::Arc;

#[test]
#[cfg(feature = "native-backend")]
fn daemon_request_with_env_preserves_user_entry_archive() {
    let _env_guard = TestEnvGuard::clear(&DAEMON_REQUEST_ENV_KEYS);
    let tmp_dir = std::env::temp_dir().join(format!(
        "molt-daemon-request-env-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before unix epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
    let output = tmp_dir.join("out.a");
    let stdlib_key = "a".repeat(64);
    // The build links the shared-stdlib store entry in place.
    let stdlib = tmp_dir
        .join("cache/shared-stdlib")
        .join(&stdlib_key)
        .join("stdlib.a");
    let manifest = serde_json::json!({
        "schema": "stdlib-manifest-v2-archive", "artifact_kind": "archive",
        "cache_key": stdlib_key, "cache_variant": "test",
        "compiler_fingerprint": "test", "target_triple": null,
    })
    .to_string();
    let runtime_symbols = tmp_dir.join("runtime_callable_symbols.txt");
    let runtime_digest =
        calling_program::write_symbols(&runtime_symbols, &["molt_init_sys", "molt_main"]);
    let mut request_json = serde_json::json!({
        "version": BACKEND_DAEMON_PROTOCOL_VERSION,
        "config_digest": "daemon-test",
        "env": {
            "MOLT_ENTRY_MODULE": "demo",
            "MOLT_STDLIB_OBJ": stdlib.to_string_lossy(),
            "MOLT_STDLIB_CACHE_KEY": stdlib_key,
            "MOLT_STDLIB_CACHE_MANIFEST": manifest,
            "MOLT_STDLIB_MODULES": "[\"sys\"]",
            "MOLT_RUNTIME_CALLABLE_SYMBOLS": runtime_symbols.to_string_lossy(),
            "MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256": runtime_digest,
        },
        "jobs": [{"skip_module_output_if_synced": false, "skip_function_output_if_synced": false,
            "id": "job0",
            "native_output_kind": "archive",
            "output": output.to_string_lossy(),
            "cache_key": "module",
            "function_cache_key": "function",
            "source": {"kind": "lease", "ir_path": write_daemon_ir_fixture(&tmp_dir.join("input.msgpack"), &serde_json::json!({
                "functions": [
                    {"return_abi": "void", "name": "molt_main", "params": [], "ops": [{"kind": "call", "s_value": "demo__module"}]},
                    {"return_abi": "void", "name": "demo__module", "module": "demo", "params": [], "ops": [{"kind": "call_internal", "s_value": "molt_init_sys"}, {"kind": "ret_void"}]},
                    {"return_abi": "void", "name": "molt_isolate_bootstrap", "params": [], "ops": [{"kind": "ret_void"}]},
                    {"return_abi": "void", "name": "molt_isolate_import", "params": ["p0"], "ops": [{"kind": "ret_void"}]},
                    {"return_abi": "void", "name": "molt_init_sys", "module": "sys", "params": [], "ops": [{"kind": "ret_void"}]}
                ],
                "profile": null
            }))}}]
    });

    let request = DaemonRequest::from_json_bytes(
        &backend_env::BackendEnvironment::capture().unwrap(),
        serde_json::to_string(&request_json)
            .expect("serialize request")
            .as_bytes(),
    )
    .expect("parse daemon request");
    let environment = Arc::clone(&request.environment);
    assert_eq!(environment.get(BackendEnv::MOLT_ENTRY_MODULE), Some("demo"));
    assert_eq!(
        environment.get(BackendEnv::MOLT_STDLIB_OBJ),
        Some(stdlib.to_string_lossy().as_ref())
    );
    assert_eq!(
        environment.get(BackendEnv::MOLT_STDLIB_MODULES),
        Some("[\"sys\"]")
    );
    // Parsing installs nothing: the process environment stays untouched.
    assert!(std::env::var_os("MOLT_ENTRY_MODULE").is_none());
    let job = request.jobs.expect("jobs").into_iter().next().expect("job");
    let mut partition_ir = SimpleIR {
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
                ops: vec![
                    OpIR {
                        s_value: Some("molt_init_sys".to_string()),
                        ..OpIR::new(molt_ir::OpKind::CallInternal)
                    },
                    OpIR::new(molt_ir::OpKind::RetVoid),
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
            FunctionIR {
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
            },
        ],
        profile: None,
    };
    let stdlib_modules =
        molt_ir::stdlib_modules::StdlibModules::from_wire_names(vec!["sys".into()]);
    let partition = prune_and_partition_native_stdlib(
        &mut partition_ir,
        "demo",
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
        vec![
            "molt_main",
            "demo__module",
            "molt_isolate_bootstrap",
            "molt_isolate_import"
        ]
    );
    assert_eq!(stdlib_names, vec!["molt_init_sys"]);
    let cache = DaemonCache::new(None);
    let result = { compile_single_job(&environment, job, &cache) };

    assert!(result.ok, "daemon compile failed: {:?}", result.message);
    let bytes = std::fs::read(&output).expect("read application archive");
    assert_native_archive_members(&bytes, 1);
    let stdlib_bytes = std::fs::read(&stdlib).expect("read shared stdlib archive");
    assert_native_archive_members(&stdlib_bytes, 1);
    assert!(!result.cached);
    let extensions = ["key", "manifest.json", "partition.json", "sha256"];
    let sidecars: Vec<_> = extensions
        .iter()
        .map(|ext| std::fs::read(stdlib.with_extension(ext)).expect("read sidecar"))
        .collect();

    // A warm build in the same daemon reuses the published entry in place.
    let warm_output = tmp_dir.join("warm-app.a");
    request_json["jobs"][0]["output"] = warm_output.to_string_lossy().as_ref().into();
    let run_request = |value: &serde_json::Value, cache: &DaemonCache| {
        let parsed = DaemonRequest::from_json_bytes(
            &backend_env::BackendEnvironment::capture().unwrap(),
            &serde_json::to_vec(value).unwrap(),
        )
        .expect("parse repeated daemon request");
        compile_single_job(
            &parsed.environment,
            parsed.jobs.unwrap().into_iter().next().unwrap(),
            cache,
        )
    };
    let warm = run_request(&request_json, &cache);
    assert!(warm.ok, "warm compile failed: {:?}", warm.message);
    assert!(!warm.cached);
    let warm_app_bytes = std::fs::read(&warm_output).unwrap();
    assert_native_archive_members(&warm_app_bytes, 1);

    // Probe-only reuse serves the application from daemon memory while the
    // entry it links is present, and leaves the entry unchanged.
    request_json["jobs"][0]["source"] =
        serde_json::json!({"kind": "probe", "function_digests": ""});
    let destination = tmp_dir.join("probed.a");
    request_json["jobs"][0]["output"] = destination.to_string_lossy().as_ref().into();
    let hit = run_request(&request_json, &cache);
    assert!(
        hit.ok && hit.cached && !hit.missing_functions.is_some(),
        "probe: {:?}",
        hit.message
    );
    assert_eq!(std::fs::read(&destination).unwrap(), warm_app_bytes);
    assert_eq!(std::fs::read(&stdlib).unwrap(), stdlib_bytes);
    for (ext, expected) in extensions.iter().zip(&sidecars) {
        assert_eq!(
            &std::fs::read(stdlib.with_extension(ext)).unwrap(),
            expected
        );
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

/// Parses `request` the way the daemon does.
fn parse_request(request: serde_json::Value) -> Result<DaemonRequest, String> {
    DaemonRequest::from_json_bytes(
        &backend_env::BackendEnvironment::capture().unwrap(),
        &serde_json::to_vec(&request).expect("serialize request"),
    )
}

#[test]
fn daemon_request_scope_hides_stale_process_settings() {
    let _env_guard = TestEnvGuard::clear(&DAEMON_REQUEST_ENV_KEYS);
    unsafe {
        std::env::set_var("MOLT_STDLIB_MODULES", "[\"stale\"]");
        std::env::set_var("MOLT_ENTRY_MODULE", "stale_entry");
    }

    let parsed = parse_request(serde_json::json!({
        "version": BACKEND_DAEMON_PROTOCOL_VERSION,
        "config_digest": "daemon-clear-test",
        "env": {"MOLT_ENTRY_MODULE": "demo"},
        "jobs": [],
    }))
    .expect("parse daemon request");

    assert_eq!(parsed.version, Some(BACKEND_DAEMON_PROTOCOL_VERSION));
    {
        let environment = parsed.environment;
        assert_eq!(
            environment.var(BackendEnv::MOLT_ENTRY_MODULE).as_deref(),
            Ok("demo")
        );
        assert!(environment.var(BackendEnv::MOLT_STDLIB_MODULES).is_err());
    }
    // The request never wrote the shared process environment.
    assert_eq!(
        std::env::var("MOLT_ENTRY_MODULE").as_deref(),
        Ok("stale_entry")
    );
}

#[test]
fn daemon_requests_do_not_leak_settings_into_each_other() {
    let _env_guard = TestEnvGuard::clear(&DAEMON_REQUEST_ENV_KEYS);
    let keys = [
        BackendEnv::MOLT_BACKEND_MEMORY_AVAILABLE_GB,
        BackendEnv::MOLT_CLI_MEMORY_AVAILABLE_GB,
        BackendEnv::MOLT_MEMORY_AVAILABLE_GB,
        BackendEnv::MOLT_BACKEND_MAX_PROCESS_RSS_GB,
        BackendEnv::MOLT_BACKEND_MEMORY_RESERVE_GB,
        BackendEnv::MOLT_CLI_MEMORY_RESERVE_GB,
        BackendEnv::MOLT_MEMORY_RESERVE_GB,
        BackendEnv::RAYON_NUM_THREADS,
        BackendEnv::MOLT_TIR_TRACE_FUNC,
    ];
    unsafe {
        for key in keys {
            std::env::set_var(key.name(), "stale");
        }
    }

    let first = parse_request(serde_json::json!({
        "version": BACKEND_DAEMON_PROTOCOL_VERSION,
        "config_digest": "daemon-resource-env-set",
        "env": {
            "MOLT_BACKEND_MEMORY_AVAILABLE_GB": "9",
            "MOLT_BACKEND_MEMORY_RESERVE_GB": "1",
            "RAYON_NUM_THREADS": "3",
            "MOLT_TIR_TRACE_FUNC": "target_func",
        },
        "jobs": [],
    }))
    .expect("parse first daemon request");
    let second = parse_request(serde_json::json!({
        "version": BACKEND_DAEMON_PROTOCOL_VERSION,
        "config_digest": "daemon-resource-env-clear",
        "env": {},
        "jobs": [],
    }))
    .expect("parse second daemon request");

    // Both requests hold their scopes at once, as concurrent builds do.
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let observe = |environment: Arc<backend_env::BackendEnvironment>| {
        let barrier = Arc::clone(&barrier);
        std::thread::spawn(move || {
            barrier.wait();
            keys.map(|key| environment.var(key).ok())
        })
    };
    let (first, second) = (observe(first.environment), observe(second.environment));
    let first = first.join().expect("first request");
    let second = second.join().expect("second request");
    assert_eq!(first[0].as_deref(), Some("9"));
    assert_eq!(first[4].as_deref(), Some("1"));
    assert_eq!(first[7].as_deref(), Some("3"));
    assert_eq!(first[8].as_deref(), Some("target_func"));
    assert_eq!(
        first[1], None,
        "absent settings read as unset, not the stale process value"
    );
    assert!(
        second.iter().all(Option::is_none),
        "{second:?} leaked into a request without them"
    );
}

#[test]
fn daemon_request_env_rejects_malformed_or_unknown_settings() {
    for (env, expected) in [
        (
            serde_json::json!({"MOLT_STDLIB_MODULES": "not-json"}),
            "MOLT_STDLIB_MODULES must be a JSON array of strings",
        ),
        (
            serde_json::json!({"MOLT_NOT_A_BACKEND_SETTING": "1"}),
            "unknown backend environment variable MOLT_NOT_A_BACKEND_SETTING",
        ),
        (
            serde_json::json!({"MOLT_ENTRY_MODULE": 1}),
            "MOLT_ENTRY_MODULE must be a string",
        ),
        (
            serde_json::json!(["MOLT_ENTRY_MODULE"]),
            "request.env must be an object",
        ),
    ] {
        let err = parse_request(serde_json::json!({
            "version": BACKEND_DAEMON_PROTOCOL_VERSION,
            "config_digest": "daemon-bad-env-test",
            "env": env,
            "jobs": [],
        }))
        .expect_err("malformed request settings must fail closed");
        assert!(err.contains(expected), "unexpected error message: {err}");
    }
}

#[test]
#[cfg(feature = "native-backend")]
fn concurrent_builds_of_one_shared_stdlib_entry_compile_it_once() {
    let _env_guard = TestEnvGuard::clear(&DAEMON_REQUEST_ENV_KEYS);
    const BUILDS: usize = 4;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time before unix epoch")
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!(
        "molt-stdlib-producer-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
    // A key no other test uses, so the materialization count is this test's.
    let stdlib_key = format!("{nanos:064x}");
    let cache_entry = tmp_dir
        .join("cache/shared-stdlib")
        .join(&stdlib_key)
        .join("stdlib.a");
    let manifest = serde_json::json!({
        "schema": "stdlib-manifest-v2-archive", "artifact_kind": "archive",
        "cache_key": stdlib_key, "cache_variant": "test",
        "compiler_fingerprint": "test", "target_triple": null,
    })
    .to_string();
    let runtime_symbols = tmp_dir.join("runtime_callable_symbols.txt");
    let runtime_digest =
        calling_program::write_symbols(&runtime_symbols, &["molt_init_sys", "molt_main"]);
    let request = |index: usize| {
        serde_json::json!({
            "version": BACKEND_DAEMON_PROTOCOL_VERSION,
            "config_digest": "stdlib-producer",
            "env": {
                "MOLT_ENTRY_MODULE": "demo",
                // Every build links the one store entry in place.
                "MOLT_STDLIB_OBJ": cache_entry.to_string_lossy(),
                "MOLT_STDLIB_CACHE_KEY": stdlib_key,
                "MOLT_STDLIB_CACHE_MANIFEST": manifest,
                "MOLT_STDLIB_MODULES": "[\"sys\"]",
                "MOLT_RUNTIME_CALLABLE_SYMBOLS": runtime_symbols.to_string_lossy(),
                "MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256": runtime_digest,
            },
            "jobs": [{"skip_module_output_if_synced": false, "skip_function_output_if_synced": false,
                "id": format!("job{index}"),
                "native_output_kind": "archive",
                "output": tmp_dir.join(format!("app-{index}.a")).to_string_lossy(),
                // Distinct application keys: each build compiles its own
                // application and prepares the shared stdlib entry.
                "cache_key": format!("module-{index}"),
                "function_cache_key": format!("function-{index}"),
                "source": {"kind": "lease", "ir_path": write_daemon_ir_fixture(&tmp_dir.join(format!("input-{index}.msgpack")), &serde_json::json!({
                    "functions": [
                        {"return_abi": "void", "name": "molt_main", "params": [], "ops": [{"kind": "call", "s_value": "demo__module"}]},
                        {"return_abi": "void", "name": "demo__module", "module": "demo", "params": [], "ops": [{"kind": "call_internal", "s_value": "molt_init_sys"}, {"kind": "ret_void"}]},
                        {"return_abi": "void", "name": "molt_isolate_bootstrap", "params": [], "ops": [{"kind": "ret_void"}]},
                        {"return_abi": "void", "name": "molt_isolate_import", "params": ["p0"], "ops": [{"kind": "ret_void"}]},
                        {"return_abi": "void", "name": "molt_init_sys", "module": "sys", "params": [], "ops": [{"kind": "ret_void"}]}
                    ],
                    "profile": null
                }))}}]
        })
    };
    let cache = Arc::new(DaemonCache::new(None));
    let start = Arc::new(std::sync::Barrier::new(BUILDS));
    let builds: Vec<_> = (0..BUILDS)
        .map(|index| {
            let parsed = DaemonRequest::from_json_bytes(
                &backend_env::BackendEnvironment::capture().unwrap(),
                &serde_json::to_vec(&request(index)).expect("serialize request"),
            )
            .expect("parse request");
            let (cache, start) = (Arc::clone(&cache), Arc::clone(&start));
            std::thread::spawn(move || {
                let environment = parsed.environment;
                let job = parsed.jobs.expect("jobs").pop().expect("job");
                start.wait();
                compile_single_job(&environment, job, &cache)
            })
        })
        .collect();
    for build in builds {
        let response = build.join().expect("build thread");
        assert!(response.ok, "build failed: {:?}", response.message);
    }
    let materialized = crate::backend_process::STDLIB_MATERIALIZED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&stdlib_key)
        .copied();
    assert_eq!(
        materialized,
        Some(1),
        "concurrent builds compiled one shared stdlib entry {materialized:?} times"
    );
    assert!(cache_entry.is_file(), "the store entry holds the archive");
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
