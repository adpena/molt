// This test reads process settings to gate and isolate its fixtures.
#![allow(clippy::disallowed_methods)]

#[path = "support/backend_child.rs"]
mod backend_child;
#[path = "support/calling_program.rs"]
mod calling_program;

use std::path::{Path, PathBuf};
mod cargo_test_artifacts {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../test_support/cargo_test_artifacts.rs"
    ));
}

/// Write `program` (the diagnostic JSON form) as the complete MessagePack lease
/// the CLI sends, the backend's only program input.
fn write_lease(path: &Path, program: &str) {
    let document =
        serde_json::from_str::<molt_ir::ir::BackendIrDocument>(program).expect("test program");
    let lease = molt_ir::addressed_program::encode_complete_lease(&document).expect("encode lease");
    std::fs::write(path, lease).expect("write test lease");
}

fn assert_linked_program_slots(application: &Path, stdlib: &Path, expected: u64) {
    let artifacts = cargo_test_artifacts::CargoTestArtifacts::new("shared-object-slot-binding")
        .expect("retain linked observer under actual Cargo image custody");
    let app = artifacts.path().join("app.a");
    let shared = artifacts.path().join("stdlib.a");
    std::fs::copy(application, &app).unwrap();
    std::fs::copy(stdlib, &shared).unwrap();
    let source = artifacts.path().join("slot_observer.rs");
    let binding = molt_ir::code_slots::program_slot_symbol(
        molt_ir::code_slots::ProgramSlotKind::Code,
        "molt_init_sys",
    );
    let module_binding = molt_ir::code_slots::program_slot_symbol(
        molt_ir::code_slots::ProgramSlotKind::Module,
        "sys",
    );
    let expected_module = molt_codegen_abi::box_int_bits(expected as i64) as u64;
    std::fs::write(
        &source,
        format!(
            r#"
use std::sync::atomic::{{AtomicU64, Ordering}};
static OBSERVED: AtomicU64 = AtomicU64::new(u64::MAX);
static EXITS: AtomicU64 = AtomicU64::new(0);
static EXPECTED_CONTEXT: AtomicU64 = AtomicU64::new(0);
#[repr(C)]
struct Record {{
    pending: u8, padding: [u8; 7], invocation: u64, work: *const u32,
    frame_top: u64, arena_top: u64, arena_limit: u64, refcount_admission: u64,
    profile_enabled: u64, recursion_depth: u64, recursion_limit: *const u64,
}}
#[repr(C)] struct Context {{ record: *mut Record }}
fn check_context(context: u64) {{
    assert_eq!(context, EXPECTED_CONTEXT.load(Ordering::SeqCst), "compiled entry must forward borrowed context");
}}
const RECORD_BASE: u64 = 0x5eed_0000;
#[unsafe(export_name = "{frame_enter}")] pub extern "C" fn molt_frame_record_enter(context: u64, slot: u64) -> u64 {{
    check_context(context);
    OBSERVED.store(slot, Ordering::SeqCst); RECORD_BASE
}}
#[unsafe(export_name = "{frame_exit}")] pub extern "C" fn molt_frame_record_exit(context: u64, base: u64) -> u64 {{
    check_context(context);
    assert_eq!(base, RECORD_BASE, "the exit names the record its entry linked");
    EXITS.fetch_add(1, Ordering::SeqCst); 0
}}
#[unsafe(export_name = "{pending}")] pub extern "C" fn molt_exception_pending(context: u64) -> u64 {{ check_context(context); 0 }}
#[unsafe(export_name = "{work_poll}")] pub extern "C" fn molt_async_work_poll_and_exception_pending(context: u64) -> u64 {{ check_context(context); 0 }}
// The cold edge of an Origin check; nothing raises here, so it is never taken.
#[unsafe(export_name = "{frame_origin}")] pub extern "C" fn molt_exception_frame_origin(context: u64, _homes: u64) -> u64 {{ check_context(context); unreachable!() }}
#[unsafe(export_name = "{recursion_error}")] pub extern "C" fn recursion_error(context: u64) -> u64 {{
    check_context(context);
    unreachable!("a call below the recursion limit must be admitted")
}}
#[used] #[unsafe(export_name = "{abi}")] pub static ABI: u8 = 0;
unsafe extern "C" {{
    #[link_name = "{init_sys}"] fn molt_init_sys(context: u64) -> u64;
    #[link_name = "{binding}"] static BINDING: u64;
    #[link_name = "{module_binding}"] static MODULE_BINDING: u64;
}}
fn main() {{
    assert_eq!(core::mem::offset_of!(Context, record), {context_record_offset});
    assert_eq!(core::mem::offset_of!(Record, pending), {exception_offset});
    assert_eq!(core::mem::offset_of!(Record, invocation), {invocation_offset});
    assert_eq!(core::mem::offset_of!(Record, work), {work_offset});
    assert_eq!(core::mem::offset_of!(Record, recursion_depth), {depth_offset});
    assert_eq!(core::mem::offset_of!(Record, recursion_limit), {limit_offset});
    let work = 0u32;
    let limit = 100u64;
    let mut record = Record {{
        pending: 0, padding: [0; 7], invocation: 0, work: &work,
        frame_top: 0, arena_top: 0, arena_limit: 0, refcount_admission: 0,
        profile_enabled: 0, recursion_depth: 0, recursion_limit: &limit,
    }};
    let context = Context {{ record: &raw mut record }};
    let address = core::ptr::addr_of!(context) as u64;
    EXPECTED_CONTEXT.store(address, Ordering::SeqCst);
    unsafe {{
        assert_eq!(BINDING, {expected});
        assert_eq!(MODULE_BINDING, {expected});
        assert_eq!(molt_init_sys(address), {expected_module}u64);
    }}
    assert_eq!(OBSERVED.load(Ordering::SeqCst), {expected});
    assert_eq!(EXITS.load(Ordering::SeqCst), 1);
    assert_eq!(record.recursion_depth, 0);
}}
"#,
            abi = molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL,
            depth_offset = molt_codegen_abi::THREAD_RECORD_RECURSION_DEPTH_OFFSET,
            limit_offset = molt_codegen_abi::THREAD_RECORD_RECURSION_LIMIT_PTR_OFFSET,
            recursion_error = molt_ir::runtime_callable_abi_generated::runtime_execution_abi(molt_ir::runtime_fn_generated::RuntimeFn::RaiseRecursionError.symbol()).unwrap().physical_symbol,
            frame_enter = molt_ir::runtime_callable_abi_generated::runtime_execution_abi("molt_frame_record_enter").unwrap().physical_symbol,
            frame_exit = molt_ir::runtime_callable_abi_generated::runtime_execution_abi("molt_frame_record_exit").unwrap().physical_symbol,
            pending = molt_ir::runtime_callable_abi_generated::runtime_execution_abi("molt_exception_pending").unwrap().physical_symbol,
            work_poll = molt_ir::runtime_callable_abi_generated::runtime_execution_abi("molt_async_work_poll_and_exception_pending").unwrap().physical_symbol,
            frame_origin = molt_ir::runtime_callable_abi_generated::runtime_execution_abi("molt_exception_frame_origin").unwrap().physical_symbol,
            init_sys = molt_ir::runtime_callable_abi_generated::compiled_execution_symbol("molt_init_sys"),
            context_record_offset = molt_codegen_abi::ATTACHED_CONTEXT_THREAD_RECORD_OFFSET,
            exception_offset = molt_codegen_abi::THREAD_RECORD_EXCEPTION_PENDING_OFFSET,
            invocation_offset = molt_codegen_abi::THREAD_RECORD_PENDING_INVOCATION_OFFSET,
            work_offset = molt_codegen_abi::THREAD_RECORD_PENDING_WORK_PTR_OFFSET
        ),
    )
    .unwrap();
    let executable = artifacts
        .path()
        .join(format!("slot_observer{}", std::env::consts::EXE_SUFFIX));
    let linked = artifacts
        .command(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .unwrap()
        .args(["--edition=2024"])
        .arg(artifacts.argument("", &source).unwrap())
        .arg("-C")
        .arg(artifacts.argument("link-arg=", &app).unwrap())
        .arg("-C")
        .arg(artifacts.argument("link-arg=", &shared).unwrap())
        .arg("-o")
        .arg(artifacts.argument("", &executable).unwrap())
        .output()
        .expect("link actual shared and application objects");
    assert!(
        linked.status.success(),
        "slot observer link failed: {}",
        String::from_utf8_lossy(&linked.stderr)
    );
    let observed = artifacts
        .command(&executable)
        .unwrap()
        .output()
        .expect("execute linked slot observer");
    assert!(
        observed.status.success(),
        "actual frame or module value used wrong program binding: {}",
        String::from_utf8_lossy(&observed.stderr)
    );
}

#[test]
fn native_batch_worker_spawn_path_compiles_materialized_batches() {
    let tmp = cargo_test_artifacts::CargoTestArtifacts::new("native-batch-worker-application")
        .expect("retain native worker proof inputs and outputs under Cargo custody");
    let ir_path = tmp.path().join("two_live_functions.msgpack");
    let output_path = tmp.path().join("out.a");
    write_lease(
        &ir_path,
        r#"{
  "functions": [
    {"return_abi": "value",
      "name": "molt_main",
      "params": [],
      "ops": [
        {"kind": "call_internal", "s_value": "helper", "out": "x"},
        {"kind": "ret", "args": ["x"]}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    },
    {"return_abi": "value",
      "name": "helper",
      "codegen_partition": true,
      "params": [],
      "ops": [
        {"kind": "const", "value": 2, "out": "y"},
        {"kind": "ret", "args": ["y"]}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    }
  ],
  "profile": null
}
"#,
    );

    let runtime_symbols = tmp.path().join("runtime_callable_symbols.txt");
    let runtime_digest = calling_program::write_symbols(&runtime_symbols, &[]);
    let output = backend_child::backend_command(backend_child::backend_executable())
        .args(["--native-output-kind", "archive"])
        .arg("--ir-file")
        .arg(&ir_path)
        .arg("--output")
        .arg(&output_path)
        .env("MOLT_RUNTIME_CALLABLE_SYMBOLS", &runtime_symbols)
        .env("MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256", &runtime_digest)
        .env("MOLT_BACKEND_BATCH_SIZE", "1")
        .env("MOLT_BACKEND_BATCH_OP_BUDGET", "8000")
        .output()
        .expect("spawn production molt-backend binary");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "native batch worker binary path failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        stderr
    );
    assert!(
        stderr.contains("compiling materialized batch 1/2")
            && stderr.contains("compiling materialized batch 2/2")
            && stderr.contains("2 functions, 2 batches"),
        "expected production worker path to materialize and compile two batches; stderr:\n{stderr}"
    );
    use object::{Object, ObjectSymbol, read::archive::ArchiveFile};
    let bytes = std::fs::read(&output_path).expect("read native application archive");
    let archive = ArchiveFile::parse(bytes.as_slice()).expect("native application archive");
    assert_eq!(archive.members().count(), 2);
    let mut helper_definition = None;
    let mut helper_import = None;
    let helper = molt_ir::runtime_callable_abi_generated::compiled_execution_symbol("helper");
    for member in archive.members() {
        let member = member.unwrap();
        let data = member.data(bytes.as_slice()).unwrap();
        let object = object::File::parse(data).expect("native application object");
        for symbol in object.symbols() {
            if symbol
                .name()
                .ok()
                .is_some_and(|name| name.strip_prefix('_').unwrap_or(name) == helper)
            {
                if symbol.is_definition() {
                    helper_definition = Some(member.name().to_vec());
                }
                if symbol.is_undefined() {
                    helper_import = Some(member.name().to_vec());
                }
            }
        }
        assert!(
            !object.symbols().any(|symbol| symbol.is_undefined()
                && matches!(
                    symbol.name(),
                    Ok("molt_runtime_exit" | "_molt_runtime_exit")
                )),
            "the application must return to the launcher that owns process exit"
        );
    }

    assert_ne!(
        helper_definition.expect("provider exports helper"),
        helper_import.expect("caller imports helper")
    );
    // Explicit invalid custody must fail before publication instead of silently
    // allocating in the process's unrelated platform temp directory.
    let nondirectory = tmp.path().join("scratch-file");
    std::fs::write(&nondirectory, b"not a directory").expect("write invalid scratch root");
    for (index, invalid_root) in [
        PathBuf::from("relative-scratch"),
        tmp.path().join("missing-scratch"),
        nondirectory,
    ]
    .iter()
    .enumerate()
    {
        let denied_output = tmp.path().join(format!("denied-{index}.a"));
        let denied = backend_child::backend_command(backend_child::backend_executable())
            .args(["--native-output-kind", "archive"])
            .arg("--ir-file")
            .arg(&ir_path)
            .arg("--output")
            .arg(&denied_output)
            .env("MOLT_RUNTIME_CALLABLE_SYMBOLS", &runtime_symbols)
            .env("MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256", &runtime_digest)
            .env("MOLT_BACKEND_BATCH_SIZE", "1")
            .env("MOLT_BACKEND_BATCH_OP_BUDGET", "8000")
            .env("MOLT_GUARD_SCRATCH_ROOT", invalid_root)
            .output()
            .expect("spawn backend with invalid scratch selector");
        assert!(
            !denied.status.success(),
            "invalid scratch silently accepted: {invalid_root:?}"
        );
        assert!(
            !denied_output.exists(),
            "denied compilation published an archive"
        );
    }
}

/// The identity a build keys its native objects on, as the backend reports it.
fn object_key_basis(stderr: &str) -> Option<&str> {
    // The basis line follows any refusal line that shares its prefix.
    stderr
        .lines()
        .filter_map(|line| line.strip_prefix("MOLT_BACKEND: native objects keyed by "))
        .next_back()
}

#[test]
fn native_batch_worker_spawn_path_batches_shared_stdlib_cache_object() {
    let tmp = cargo_test_artifacts::CargoTestArtifacts::new("native-batch-worker-stdlib")
        .expect("retain native worker proof inputs and outputs under Cargo custody");
    let ir_path = tmp.path().join("stdlib_split.msgpack");
    let output_path = tmp.path().join("out.a");
    let initial_key = "a".repeat(64);
    let other_key = "b".repeat(64);
    let emitter_key = "c".repeat(64);
    let changed_key = "d".repeat(64);
    let cache_root = tmp.path().join("cache");
    let archive_for = |key: &str| cache_root.join("shared-stdlib").join(key).join("stdlib.a");
    // Every build links the shared-stdlib store entry of its key in place.
    let stdlib_path = archive_for(&initial_key);
    let runtime_symbols_path = tmp.path().join("runtime_callable_symbols.txt");
    use molt_ir::runtime_fn_generated::RuntimeFn;
    let runtime_digest = calling_program::write_symbols(
        &runtime_symbols_path,
        &[
            "molt_main",
            "molt_host_init",
            "molt_init_demo",
            "molt_init_sys",
            "sys__helper",
            RuntimeFn::FrameRecordEnter.symbol(),
            RuntimeFn::FrameRecordExit.symbol(),
            RuntimeFn::ExceptionFrameOrigin.symbol(),
        ],
    );
    let program = r#"{
  "code_slots": {"molt_init_sys": 0},
  "module_registry": {
    "schema": 2, "registry_digest": "fixture", "blob": [0],
    "relocs": [], "init_symbols": [],
    "rows": [{"name": "sys", "init_symbol": null}]
  },
  "functions": [
    {"return_abi": "void",
      "name": "molt_main",
      "params": [],
      "ops": [
        {"kind": "call", "s_value": "molt_init_demo"},
        {"kind": "ret_void"}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    },
    {"return_abi": "void",
      "name": "molt_host_init",
      "params": [],
      "ops": [
        {"kind": "call", "s_value": "molt_init_demo"},
        {"kind": "ret_void"}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    },
    {"return_abi": "void",
      "name": "molt_init_demo", "module": "demo",
      "params": [],
      "ops": [
        {"kind": "call", "s_value": "demo__molt_module_chunk_1"},
        {"kind": "call", "s_value": "molt_init_sys"},
        {"kind": "ret_void"}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    },
    {"return_abi": "void",
      "name": "demo__molt_module_chunk_1", "module": "demo",
      "params": [],
      "ops": [
        {"kind": "ret_void"}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    },
    {"return_abi": "void",
      "name": "molt_isolate_bootstrap",
      "params": [],
      "ops": [
        {"kind": "ret_void"}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    },
    {"return_abi": "void",
      "name": "molt_isolate_import",
      "params": ["p0"],
      "ops": [
        {"kind": "ret_void"}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    },
    {"return_abi": "value",
      "name": "molt_init_sys", "module": "sys",
      "params": [],
      "execution_context": "local",
      "ops": [
        {"kind": "trace_enter_slot", "s_value": "molt_init_sys"},
        {"kind": "call_internal", "s_value": "sys__helper", "passes_execution_context": true},
        {"kind": "module_slot", "s_value": "sys", "out": "module_id"},
        {"kind": "box", "args": ["module_id"], "out": "module_value"},
        {"kind": "trace_exit"},
        {"kind": "ret", "args": ["module_value"]}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    },
    {"return_abi": "void",
      "name": "sys__helper", "module": "sys",
      "params": [],
      "execution_context": "inherited",
      "ops": [
        {"kind": "ret_void"}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    }
  ],
  "profile": null
}
"#;
    write_lease(&ir_path, program);

    let manifest = |cache_key: &str, opt_level: &str, provenance: &str| {
        serde_json::json!({
        "schema": "stdlib-manifest-v2-archive", "artifact_kind": "archive", "cache_key": cache_key,
        "cache_variant": format!("profile=test;codegen_env=test-{opt_level}"),
        "compiler_fingerprint": provenance, "target_triple": null,
    }).to_string()
    };
    let manifest_for = |cache_key: &str, opt_level: &str| manifest(cache_key, opt_level, "test");
    let product_command = |backend: &Path,
                           destination: &Path,
                           cache_key: &str,
                           opt_level: &str,
                           rc_coalesce_disabled: bool,
                           provenance: &str| {
        let mut command = backend_child::backend_command(backend);
        if rc_coalesce_disabled {
            // A presence-gated emitter control: its presence alone changes codegen.
            command.env("MOLT_DISABLE_SPLIT_FIELD_DEFOREST", "");
        }
        command
            .args(["--native-output-kind", "archive"])
            .arg("--ir-file")
            .arg(&ir_path)
            .arg("--output")
            .arg(destination)
            .env("MOLT_ENTRY_MODULE", "demo")
            .env("MOLT_STDLIB_OBJ", archive_for(cache_key))
            .env("MOLT_STDLIB_CACHE_KEY", cache_key)
            .env("MOLT_BACKEND_OPT_LEVEL", opt_level)
            .env(
                "MOLT_STDLIB_CACHE_MANIFEST",
                manifest(cache_key, opt_level, provenance),
            )
            .env("MOLT_BACKEND_COMPILER_FINGERPRINT", provenance)
            .env("MOLT_STDLIB_MODULES", "[\"sys\"]")
            .env("MOLT_RUNTIME_CALLABLE_SYMBOLS", &runtime_symbols_path)
            .env("MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256", &runtime_digest)
            .env("MOLT_BACKEND_BATCH_SIZE", "1")
            .env("MOLT_BACKEND_BATCH_OP_BUDGET", "8000");
        command
    };
    // Concurrent feature cells can republish Cargo's public executable path.
    // Every invocation here compares cache keys for one backend generation.
    // A hard link would bump the shared inode's ctime, which the executable
    // stamp binds, and change the identity of concurrent tests' backend.
    let cargo_backend = backend_child::backend_executable();
    let backend = tmp
        .path()
        .join(cargo_backend.file_name().expect("backend executable name"));
    std::fs::copy(cargo_backend, &backend).expect("pin this test's backend generation");
    let run_backend = |destination: &Path, cache_key: &str, opt_level: &str, disabled: bool| {
        product_command(
            &backend,
            destination,
            cache_key,
            opt_level,
            disabled,
            "test",
        )
        .output()
        .expect("spawn production molt-backend binary")
    };
    let output = run_backend(&output_path, initial_key.as_str(), "speed", false);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "native stdlib batch worker binary path failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        stderr
    );
    assert!(
        stderr.contains("materializing 2 stdlib functions")
            && stderr.contains("stdlib object reuse: 0 hits, 2 misses")
            && stderr.contains("stdlib batch 1/2")
            && stderr.contains("stdlib batch 2/2")
            && stderr.contains("compiling stdlib object miss 1/2")
            && stderr.contains("compiling stdlib object miss 2/2"),
        "expected production worker path to materialize and compile two stdlib cache batches; stderr:\n{stderr}"
    );
    assert!(
        output_path
            .metadata()
            .expect("native batch output object")
            .len()
            > 0,
        "native batch worker path must write a non-empty application object"
    );
    assert!(
        stdlib_path
            .metadata()
            .expect("shared stdlib cache object")
            .len()
            > 0,
        "native batch worker path must publish a non-empty shared stdlib object"
    );
    assert_eq!(
        std::fs::read_to_string(stdlib_path.with_extension("count"))
            .expect("shared stdlib count sidecar")
            .trim(),
        "2"
    );
    assert_eq!(
        std::fs::read_to_string(stdlib_path.with_extension("key"))
            .expect("shared stdlib key sidecar")
            .trim(),
        initial_key.as_str()
    );
    assert_eq!(
        std::fs::read_to_string(stdlib_path.with_extension("manifest.json"))
            .expect("shared stdlib manifest sidecar")
            .trim(),
        manifest_for(initial_key.as_str(), "speed")
    );
    let partition_manifest = std::fs::read_to_string(stdlib_path.with_extension("partition.json"))
        .expect("shared stdlib partition manifest sidecar");
    assert!(
        partition_manifest.contains("\"function_count\":2")
            && partition_manifest.contains("\"molt_init_sys\"")
            && partition_manifest.contains("\"sys__helper\""),
        "shared stdlib partition manifest must describe both batched stdlib functions: {partition_manifest}"
    );
    let cached_digest = std::fs::read_to_string(stdlib_path.with_extension("sha256"))
        .expect("shared stdlib object digest sidecar");
    assert!(
        !cached_digest.trim().is_empty(),
        "shared stdlib object digest sidecar must be populated"
    );

    let required_bytes = std::fs::read(&stdlib_path).expect("required archive bytes");

    let warm_output_path = tmp.path().join("out-warm.a");
    let warm_output = run_backend(&warm_output_path, initial_key.as_str(), "speed", false);
    let warm_stderr = String::from_utf8_lossy(&warm_output.stderr);
    assert_eq!(
        std::fs::read(&stdlib_path).expect("warm build leaves the entry unchanged"),
        required_bytes
    );
    assert!(
        warm_output.status.success(),
        "warm shared-stdlib reuse failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
        warm_output.status,
        String::from_utf8_lossy(&warm_output.stdout),
        warm_stderr
    );
    assert!(
        warm_stderr.contains("incremental -- compiling")
            && warm_stderr.contains("1 stdlib extern from")
            && warm_stderr.contains(
                "application archive plan reuse (6 objects, no terminal TIR preparation)"
            )
            && !warm_stderr.contains("compiling materialized batch")
            && !warm_stderr.contains("compiling 0 functions"),
        "warm forced-batch run must retain its application objects; stderr:\n{warm_stderr}"
    );
    assert!(
        warm_output_path
            .metadata()
            .expect("warm native batch output object")
            .len()
            > 0,
        "warm native batch worker path must write a non-empty application object"
    );

    // Force a program-key miss with a different program key. The partition is
    // unchanged, so its content-addressed archive transfers whole: no worker,
    // no constituent restore and no assembly, with byte-identical output.
    let original_archive = std::fs::read(&stdlib_path).expect("read original stdlib archive");
    let content_store = cache_root.join("native-stdlib-archives-v1");
    let content_entries = || {
        std::fs::read_dir(&content_store)
            .map(|entries| entries.count())
            .unwrap_or(0)
    };
    assert_eq!(content_entries(), 1, "the cold build publishes its content");
    let other_output_path = tmp.path().join("other-program.a");
    let content_output = run_backend(&other_output_path, other_key.as_str(), "speed", false);
    let content_stderr = String::from_utf8_lossy(&content_output.stderr);
    assert!(
        content_output.status.success(),
        "content reuse failed: {content_stderr}"
    );
    assert!(
        content_stderr.contains("stdlib archive reuse: content")
            && !content_stderr.contains("stdlib object reuse:")
            && !content_stderr.contains("stdlib batch"),
        "an unchanged partition must transfer its archive whole: {content_stderr}"
    );
    assert_eq!(
        std::fs::read(archive_for(&other_key)).unwrap(),
        original_archive
    );
    let transferred = archive_for(&other_key);
    assert_eq!(
        std::fs::read_to_string(transferred.with_extension("key")).unwrap(),
        other_key,
        "a transferred generation records its own program key"
    );
    assert_eq!(
        std::fs::read_to_string(transferred.with_extension("sha256")).unwrap(),
        std::fs::read_to_string(stdlib_path.with_extension("sha256")).unwrap()
    );
    assert_eq!(content_entries(), 1);
    assert_ne!(archive_for(&initial_key), archive_for(&other_key));
    assert!(cache_root.join("native-stdlib-objects-v1").is_dir());

    assert!(
        content_stderr
            .contains("application archive plan reuse (6 objects, no terminal TIR preparation)"),
        "a changed stdlib key must reuse the unchanged application plan: {content_stderr}"
    );
    let app_bytes = std::fs::read(&output_path).unwrap();
    assert_eq!(std::fs::read(&warm_output_path).unwrap(), app_bytes);
    assert_eq!(std::fs::read(&other_output_path).unwrap(), app_bytes);

    // Independent private projections share only the cold object store.
    // Neither a whole-archive hit nor a retained plan can mask duplicate work.
    let start = std::sync::Barrier::new(2);
    let build = |name: &str| {
        start.wait();
        let root = tmp.path().join(name);
        let app = root.join("app.a");
        let stdlib = root
            .join("shared-stdlib")
            .join(&initial_key)
            .join("stdlib.a");
        std::fs::create_dir(&root).unwrap();
        let mut cmd = product_command(&backend, &app, &initial_key, "speed", false, "test");
        cmd.env("MOLT_CACHE", tmp.path().join("shared-objects"))
            .env("MOLT_RUN_WORKSPACE", &root)
            .env("MOLT_STDLIB_OBJ", &stdlib);
        let output = cmd.output().unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        assert_eq!(std::fs::read(app).unwrap(), app_bytes);
        assert_eq!(std::fs::read(stdlib).unwrap(), required_bytes);
        (
            log.matches("compiling stdlib object miss").count(),
            log.matches("compiling materialized batch").count(),
        )
    };
    std::thread::scope(|scope| {
        let other = scope.spawn(|| build("second"));
        let (std_a, app_a) = build("first");
        let (std_b, app_b) = other.join().unwrap();
        assert_eq!((std_a + std_b, app_a + app_b), (2, 6));
    });

    #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
    {
        let relocated = tmp.path().join("republished");
        std::fs::copy(&backend, &relocated).unwrap();
        let refreshed_path = tmp.path().join("refreshed.a");
        let refreshed_key = "8".repeat(64);
        let refreshed = product_command(
            &relocated,
            &refreshed_path,
            &refreshed_key,
            "speed",
            false,
            "fixture-only-refresh",
        )
        .output()
        .unwrap();
        let stderr = String::from_utf8_lossy(&refreshed.stderr);
        assert!(refreshed.status.success(), "{stderr}");
        assert!(stderr.contains("stdlib archive reuse: content"), "{stderr}");
        assert!(
            stderr.contains(
                "application archive plan reuse (6 objects, no terminal TIR preparation)"
            ),
            "{stderr}"
        );
        assert_eq!(std::fs::read(refreshed_path).unwrap(), app_bytes);
        assert_eq!(
            std::fs::read_to_string(archive_for(&refreshed_key).with_extension("manifest.json"))
                .unwrap()
                .trim(),
            manifest(&refreshed_key, "speed", "fixture-only-refresh")
        );
        assert_eq!(content_entries(), 1);
    }

    // Retention can retire an object independently of the plan. Find one
    // application object by its actual archive bytes, then simulate eviction.
    let app = object::read::archive::ArchiveFile::parse(app_bytes.as_slice()).unwrap();
    let first_member = app.members().next().unwrap().unwrap();
    let object = first_member.data(app_bytes.as_slice()).unwrap();
    let object_paths: Vec<_> = std::fs::read_dir(cache_root.join("native-stdlib-objects-v1"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("object.entry"))
        .filter(|path| std::fs::read(path).is_ok_and(|bytes| bytes.ends_with(object)))
        .collect();
    assert_eq!(
        object_paths.len(),
        1,
        "the emitted application object has one entry"
    );
    std::fs::remove_file(&object_paths[0]).unwrap();
    let recovered_path = tmp.path().join("recovered-app.a");
    let recovered = run_backend(&recovered_path, other_key.as_str(), "speed", false);
    let recovered_stderr = String::from_utf8_lossy(&recovered.stderr);
    assert!(recovered.status.success(), "{recovered_stderr}");
    // Every object key binds the executing backend's identity; a different
    // identity misses every object, which is not the eviction under test.
    assert_eq!(
        object_key_basis(&recovered_stderr),
        object_key_basis(&stderr),
        "the recovered build keys its objects on another backend identity: {recovered_stderr}"
    );
    assert!(
        recovered_stderr.contains("application object reuse: 5 hits, 1 misses")
            && !recovered_stderr.contains("application archive plan reuse"),
        "a missing object makes the plan a miss: {recovered_stderr}"
    );
    assert_eq!(std::fs::read(&recovered_path).unwrap(), app_bytes);

    // A corrupt content generation is a miss, never a transfer: constituent
    // admission then avoids BOTH production workers and reproduces the archive.
    let content_entry = std::fs::read_dir(&content_store)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("stdlib.a");
    let mut corrupt = original_archive.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    std::fs::write(&content_entry, corrupt).unwrap();
    let constituent_key = "f".repeat(64);
    let constituent_output_path = tmp.path().join("constituent-program.a");
    let constituent_output = run_backend(
        &constituent_output_path,
        constituent_key.as_str(),
        "speed",
        false,
    );
    let constituent_stderr = String::from_utf8_lossy(&constituent_output.stderr);
    assert!(
        constituent_output.status.success(),
        "constituent reuse failed: {constituent_stderr}"
    );
    assert!(
        constituent_stderr.contains("stdlib object reuse: 2 hits, 0 misses")
            && !constituent_stderr.contains("stdlib archive reuse: content"),
        "a corrupt content generation must restore both exact objects: {constituent_stderr}"
    );
    assert!(
        !constituent_stderr.contains("compiling stdlib object miss"),
        "cache hits must not invoke stdlib workers: {constituent_stderr}"
    );
    assert_eq!(
        std::fs::read(archive_for(&constituent_key)).unwrap(),
        original_archive
    );
    assert_eq!(
        std::fs::read(&content_entry).unwrap(),
        original_archive,
        "assembly republishes the content generation it could not admit"
    );
    assert_eq!(std::fs::read(&stdlib_path).unwrap(), original_archive);
    assert!(
        !archive_for(&other_key)
            .parent()
            .unwrap()
            .join("native-stdlib-objects-v1")
            .exists()
    );

    // Adding an application body and module shifts both dense assignments.
    // Unchanged stdlib objects must reuse their exact bytes and observe the
    // new frame ID and boxed module ID through the final program's bindings.
    let mut shifted: serde_json::Value = serde_json::from_str(program).unwrap();
    shifted["code_slots"] = serde_json::json!({"app_extra": 0, "molt_init_sys": 1});
    shifted["module_registry"]["rows"] = serde_json::json!([
        {"name": "added", "init_symbol": null},
        {"name": "sys", "init_symbol": null}
    ]);
    shifted["functions"][0]["ops"]
        .as_array_mut()
        .unwrap()
        .insert(
            0,
            serde_json::json!({"kind": "call", "s_value": "app_extra"}),
        );
    shifted["functions"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "name": "app_extra", "return_abi": "void", "params": [],
            "ops": [{"kind": "ret_void"}]
        }));
    write_lease(&ir_path, &shifted.to_string());
    // Without its content generation the shifted program restores both
    // constituents, which proves their identity directly.
    std::fs::remove_dir_all(&content_store).unwrap();
    let shifted_output_path = tmp.path().join("shifted-program.a");
    let shifted_key = "e".repeat(64);
    let shifted_output = run_backend(&shifted_output_path, &shifted_key, "speed", false);
    let shifted_stderr = String::from_utf8_lossy(&shifted_output.stderr);
    assert!(
        shifted_output.status.success(),
        "shifted program failed: {shifted_stderr}"
    );
    assert!(
        shifted_stderr.contains("stdlib object reuse: 2 hits, 0 misses"),
        "program bindings must not fragment shared object identity: {shifted_stderr}"
    );
    assert!(!shifted_stderr.contains("compiling stdlib object miss"));
    let shifted_stdlib_path = archive_for(&shifted_key);
    assert_eq!(
        std::fs::read(&shifted_stdlib_path).unwrap(),
        original_archive
    );
    assert_linked_program_slots(&output_path, &stdlib_path, 0);
    assert_linked_program_slots(&shifted_output_path, &shifted_stdlib_path, 1);
    write_lease(&ir_path, program);

    // This switch was absent from the old CLI digest. Keep the same manifest
    // variant to prove that the actual inherited worker input invalidates reuse.
    let emitter_output = run_backend(
        &tmp.path().join("changed-emitter.a"),
        emitter_key.as_str(),
        "speed",
        true,
    );
    let emitter_stderr = String::from_utf8_lossy(&emitter_output.stderr);
    assert!(
        emitter_output.status.success(),
        "changed emitter failed: {emitter_stderr}"
    );
    assert!(
        emitter_stderr.contains("stdlib object reuse: 0 hits, 2 misses"),
        "actual emitter switch must invalidate both constituent keys: {emitter_stderr}"
    );

    // Effective codegen settings and their canonical manifest change together.
    // Identical IR cannot admit the prior speed-optimized object generation.
    let changed_output = run_backend(
        &tmp.path().join("changed-codegen.a"),
        changed_key.as_str(),
        "none",
        false,
    );
    let changed_stderr = String::from_utf8_lossy(&changed_output.stderr);
    assert!(
        changed_output.status.success(),
        "changed codegen failed: {changed_stderr}"
    );
    assert!(
        changed_stderr.contains("stdlib object reuse: 0 hits, 2 misses"),
        "codegen authority changes must recompile both objects: {changed_stderr}"
    );
}

#[test]
fn native_batch_worker_spawn_failure_preserves_replay_artifacts() {
    let tmp = cargo_test_artifacts::CargoTestArtifacts::new("native-batch-worker-replay")
        .expect("retain native worker proof inputs and outputs under Cargo custody");
    let ir_path = tmp.path().join("failing_batch.msgpack");
    let output_path = tmp.path().join("out.a");
    let debug_artifact_dir = tmp.path().join("debug-artifacts");
    // The job itself must decode on replay. Its task declares zero payload
    // bytes and supplies one word, so compilation fails inside the worker.
    write_lease(
        &ir_path,
        r#"{
  "functions": [
    {"return_abi": "void",
      "name": "molt_main",
      "params": [],
      "ops": [
        {"kind": "call", "s_value": "helper"},
        {"kind": "ret_void"}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    },
    {"return_abi": "void",
      "name": "helper",
      "params": [],
      "ops": [
        {"kind": "const_none", "out": "function"},
        {"kind": "alloc_task", "s_value": "molt_async_sleep_poll", "task_kind": "future", "value": 0, "args": ["function", "function"], "out": "task"},
        {"kind": "ret_void"}
      ],
      "param_types": null,
      "source_file": null,
      "is_extern": false
    }
  ],
  "profile": null
}
"#,
    );
    // The build admits a callable input from a path it later removes. The
    // digest comes from `shasum -a 256`, not from the loader under test.
    let runtime_symbols = b"molt_main\nmolt_async_sleep_poll\nmolt_raise_recursion_error\n";
    let runtime_symbols_sha256 = "66604801301c787ada33df950ebfa407e6cdd8ef4564a750819530f1e41fb9cd";
    let runtime_symbols_path = tmp.path().join("runtime_callable_symbols.txt");
    std::fs::write(&runtime_symbols_path, runtime_symbols)
        .expect("write runtime callable symbol set");

    let output = backend_child::backend_command(backend_child::backend_executable())
        .args(["--native-output-kind", "archive"])
        .arg("--ir-file")
        .arg(&ir_path)
        .arg("--output")
        .arg(&output_path)
        .env("MOLT_RUNTIME_CALLABLE_SYMBOLS", &runtime_symbols_path)
        .env(
            "MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256",
            runtime_symbols_sha256,
        )
        .env("MOLT_BACKEND_BATCH_SIZE", "1")
        .env("MOLT_BACKEND_BATCH_OP_BUDGET", "8000")
        .env("MOLT_DEBUG_ARTIFACT_DIR", &debug_artifact_dir)
        .output()
        .expect("spawn production molt-backend binary");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "native batch worker failure fixture must fail before artifact-preservation can be proven\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        stderr
    );
    let marker = "preserved replayable native application batch worker artifacts at '";
    let artifact_start = stderr
        .find(marker)
        .map(|idx| idx + marker.len())
        .unwrap_or_else(|| {
            panic!(
                "expected preserved replay artifact directory in worker failure stderr:\n{stderr}"
            )
        });
    let artifact_end = stderr[artifact_start..]
        .find('\'')
        .map(|idx| artifact_start + idx)
        .expect("artifact path terminator");
    let artifact_dir = PathBuf::from(&stderr[artifact_start..artifact_end]);
    assert!(
        artifact_dir.starts_with(&debug_artifact_dir),
        "worker failure artifacts must live under the configured debug artifact root: {}",
        artifact_dir.display()
    );
    let manifest_path = artifact_dir.join("manifest.json");
    assert!(manifest_path.exists(), "failure manifest must be preserved");
    let copied_job_path = artifact_dir.join("batch_1.msgpack");
    assert!(
        copied_job_path.exists(),
        "failing batch job must be copied for replay"
    );
    #[derive(serde::Deserialize)]
    struct ReplayContext {
        module_context: serde_json::Value,
        module_context_path: Option<String>,
    }
    let copied_job = std::fs::read(&copied_job_path).expect("read copied batch job");
    let replay_context: ReplayContext =
        rmp_serde::from_slice(&copied_job).expect("parse copied batch context");
    assert!(
        replay_context.module_context.is_object(),
        "replay must retain the exact projected context inline"
    );
    assert!(replay_context.module_context_path.is_none());
    let suffixed_job = artifact_dir.join("suffixed.msgpack");
    let mut suffixed_bytes = copied_job;
    suffixed_bytes.push(0);
    std::fs::write(&suffixed_job, suffixed_bytes).expect("write suffixed worker job");
    let rejected_object = artifact_dir.join("suffixed.o");
    let rejected = backend_child::backend_command(backend_child::backend_executable())
        .arg("--native-batch-job-file")
        .arg(&suffixed_job)
        .arg("--output")
        .arg(&rejected_object)
        .output()
        .expect("run the worker on a job with a suffix");
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("trailing bytes"));
    assert!(!rejected_object.exists());
    let manifest = std::fs::read_to_string(&manifest_path).expect("read failure manifest");
    let manifest_json: serde_json::Value =
        serde_json::from_str(&manifest).expect("parse failure manifest");
    let manifest_copied_job_path = manifest_json
        .get("copied_job_path")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .expect("failure manifest copied_job_path");
    let replay_argv = manifest_json
        .pointer("/replay/argv")
        .and_then(serde_json::Value::as_array)
        .expect("failure manifest replay argv");
    let replay_args: Vec<_> = replay_argv
        .iter()
        .map(|value| value.as_str().expect("replay argv entries are strings"))
        .collect();
    let replay_flag_index = replay_args
        .iter()
        .position(|arg| *arg == "--native-batch-job-file")
        .expect("replay command references native batch job file");
    let replay_job_path = replay_args
        .get(replay_flag_index + 1)
        .map(PathBuf::from)
        .expect("replay command has native batch job file argument");
    assert!(
        manifest_copied_job_path == copied_job_path
            && replay_job_path == copied_job_path
            && replay_args.iter().any(|arg| arg.ends_with("replay.o")),
        "failure manifest must describe a replayable worker command: {manifest}"
    );
    // The replay admits the preserved copy of the exact bytes, not the
    // build's input path, which is gone.
    let preserved_symbols = artifact_dir.join("runtime_callable_symbols.txt");
    assert_eq!(
        manifest_json.pointer("/runtime_callable_input"),
        Some(&serde_json::json!({
            "path": preserved_symbols.display().to_string(),
            "sha256": runtime_symbols_sha256,
        })),
        "failure manifest must record the admitted callable input: {manifest}"
    );
    assert_eq!(
        std::fs::read(&preserved_symbols).expect("read preserved callable input"),
        runtime_symbols
    );
    assert_eq!(
        manifest_json.pointer("/replay/environment/MOLT_RUNTIME_CALLABLE_SYMBOLS"),
        Some(&serde_json::json!(preserved_symbols.display().to_string()))
    );
    std::fs::remove_file(&runtime_symbols_path).expect("remove the build's callable input");
    let mut replay = backend_child::backend_command(backend_child::backend_executable());
    replay
        .args(&replay_args[1..])
        .env_remove("MOLT_RUNTIME_CALLABLE_SYMBOLS")
        .env_remove("MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256");
    for (key, value) in manifest_json
        .pointer("/replay/environment")
        .and_then(serde_json::Value::as_object)
        .expect("replay environment")
    {
        match value {
            serde_json::Value::String(value) => {
                replay.env(key, value);
            }
            serde_json::Value::Null => {
                replay.env_remove(key);
            }
            _ => panic!("invalid replay environment value for {key}"),
        }
    }
    let replay = replay.output().expect("run the preserved batch job");
    let replay_stderr = String::from_utf8_lossy(&replay.stderr);
    let layout_error = "future closure size too small";
    assert!(
        !replay.status.success()
            && stderr.contains(layout_error)
            && replay_stderr.contains(layout_error),
        "the recorded job must reproduce the task layout failure: {replay_stderr}"
    );
}
