//! The compile daemon serves connections concurrently and retires on request:
//! it unlinks its socket, finishes the connections it accepted, and exits.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

#[path = "support/backend_child.rs"]
mod backend_child;
#[path = "support/calling_program.rs"]
mod calling_program;

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

const PROTOCOL_VERSION: u32 = include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../src/molt/backend_daemon_protocol_version.txt"
));
// Bounds a hung daemon, not a slow one: these tests check concurrency and
// retirement, and a request that takes 1 s alone took over 30 s in a landing
// gate that shares the machine with other builds (measured 2026-11-11). A
// request that spawns production workers pays their first-launch cost;
// on 2026-11-20 two such requests passed 120 s in
// a loaded landing gate while every compile in them took under 2 ms.
const PATIENCE: Duration = Duration::from_secs(300);
/// Bound socket readiness after the executable can run on this host.
const START_PATIENCE: Duration = Duration::from_secs(300);

fn reap(child: &mut Child) {
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn await_exit(child: &mut Child, patience: Duration) -> io::Result<std::process::ExitStatus> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if started.elapsed() >= patience {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "pid {} still alive after {:.1?}",
                    child.id(),
                    started.elapsed()
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
fn admit_cold_backend() {
    // macOS can hold the first exec of a newly linked image before main for
    // longer than the whole warm socket deadline. Exercise its existing
    // features command once, independently of daemon readiness. Bound this
    // one cold image using the CI cold-process budget (ci_resource_policy.toml).
    const COLD_IMAGE_PATIENCE: Duration = Duration::from_secs(1200);
    static ADMISSION: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    let result = ADMISSION.get_or_init(|| {
        let mut probe = backend_child::backend_command(backend_child::backend_executable())
            .arg("--features")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|err| format!("spawn --features: {err}"))?;
        if let Err(err) = await_exit(&mut probe, COLD_IMAGE_PATIENCE) {
            reap(&mut probe);
            return Err(err.to_string());
        }
        // The features command prints one bounded line. Stderr goes directly
        // to the test owner, including image-loader and process-start errors.
        let output = probe.wait_with_output().map_err(|err| err.to_string())?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !output.status.success()
            || !stdout
                .split([',', ' ', '\n'])
                .any(|s| s == "native-backend")
        {
            return Err(format!(
                "--features exited {} with stdout {stdout:?}",
                output.status
            ));
        }
        Ok(())
    });
    if let Err(err) = result {
        panic!("cold backend executable admission failed: {err}");
    }
}

struct Daemon {
    child: Child,
    socket: PathBuf,
    dir: PathBuf,
}

impl Daemon {
    fn start(name: &str) -> Self {
        #[cfg(target_os = "macos")]
        admit_cold_backend();
        // A Unix socket path holds at most 104 bytes on macOS, and a guarded
        // run's TMPDIR can be longer: like src/molt/backend_daemon_paths.py,
        // fall back to /tmp when the path would not fit.
        let leaf = format!("moltd-{name}-{}", std::process::id());
        let mut dir = std::env::temp_dir().join(&leaf);
        if dir.join("d.sock").as_os_str().len() >= 104 {
            dir = PathBuf::from("/tmp").join(&leaf);
        }
        std::fs::create_dir(&dir).expect("create private daemon test directory");
        let socket = dir.join("d.sock");
        let child = backend_child::backend_command(backend_child::backend_executable())
            .arg("--daemon")
            .arg("--socket")
            .arg(&socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap_or_else(|err| {
                let _ = std::fs::remove_dir(&dir);
                panic!("start daemon for {socket:?}: {err}");
            });
        // Own the child before the first readiness check. Unwinding a timed-out
        // start must reap it and unlink its socket just like an active daemon.
        let mut daemon = Self { child, socket, dir };
        let started = Instant::now();
        while let Err(err) = UnixStream::connect(&daemon.socket) {
            let pid = daemon.child.id();
            let socket = &daemon.socket;
            if let Some(status) = daemon.child.try_wait().expect("poll daemon") {
                panic!("daemon pid {pid} exited {status} before listening on {socket:?}: {err}");
            }
            let retry = matches!(
                err.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::Interrupted
            );
            assert!(
                retry && started.elapsed() < START_PATIENCE,
                "daemon pid {pid} failed to listen on {socket:?} after {:.1?}: {err}",
                started.elapsed()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        daemon
    }

    fn connect(&self) -> Client {
        let stream = UnixStream::connect(&self.socket).expect("connect");
        stream
            .set_read_timeout(Some(PATIENCE))
            .expect("read timeout");
        Client {
            reader: BufReader::new(stream.try_clone().expect("clone stream")),
            stream,
        }
    }

    fn wait_for_exit(&mut self) -> std::process::ExitStatus {
        await_exit(&mut self.child, PATIENCE).expect("retired daemon should exit")
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        reap(&mut self.child);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Client {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Client {
    fn request(&mut self, request: serde_json::Value) -> serde_json::Value {
        let mut line = serde_json::to_vec(&request).expect("encode request");
        line.push(b'\n');
        self.stream.write_all(&line).expect("send request");
        let mut response = String::new();
        self.reader.read_line(&mut response).expect("read response");
        serde_json::from_str(&response).expect("decode response")
    }

    fn ping(&mut self) -> serde_json::Value {
        self.request(serde_json::json!({"version": PROTOCOL_VERSION, "ping": true}))
    }
}

#[test]
fn an_open_connection_does_not_block_other_clients() {
    let daemon = Daemon::start("concurrent");
    // One build holds a connection open without finishing its request.
    let _waiting_build = daemon.connect();
    // A client of another compiler generation can still see the daemon,
    // learning its protocol version from health, but cannot compile on it.
    let other = daemon.connect().request(serde_json::json!({
        "version": PROTOCOL_VERSION - 1, "ping": true,
    }));
    assert_eq!(other["pong"], true, "{other}");
    assert_eq!(
        other["health"]["protocol_version"], PROTOCOL_VERSION,
        "{other}"
    );
    let rejected = daemon.connect().request(serde_json::json!({
        "version": PROTOCOL_VERSION - 1, "jobs": [],
    }));
    assert_eq!(rejected["ok"], false, "{rejected}");
    assert!(
        rejected["error"]
            .as_str()
            .unwrap()
            .contains("unsupported protocol version")
    );
    let response = daemon.connect().ping();
    assert_eq!(response["pong"], true, "{response}");
    assert_eq!(response["health"]["active_jobs"], 0, "{response}");
}

#[test]
fn retirement_unlinks_the_socket_finishes_open_connections_and_exits() {
    let mut daemon = Daemon::start("retire");
    let mut open_build = daemon.connect();

    let response = daemon
        .connect()
        .request(serde_json::json!({"version": PROTOCOL_VERSION, "retire": true}));
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(response["health"]["retiring"], true, "{response}");

    // A new build finds no socket and starts a fresh daemon.
    assert!(!daemon.socket.exists(), "retirement kept its socket");
    assert!(UnixStream::connect(&daemon.socket).is_err());

    // A connection the daemon already accepted is still served.
    let response = open_build.ping();
    assert_eq!(response["pong"], true, "{response}");
    assert_eq!(response["health"]["retiring"], true, "{response}");
    drop(open_build);

    let status = daemon.wait_for_exit();
    assert!(status.success(), "retired daemon exited with {status}");
}

/// A native compile request with its own settings.
fn native_compile_request(
    output: &std::path::Path,
    key: &str,
    mut env: serde_json::Value,
) -> serde_json::Value {
    let symbols = output.with_extension("symbols");
    env["MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256"] =
        calling_program::write_symbols(&symbols, &[]).into();
    env["MOLT_RUNTIME_CALLABLE_SYMBOLS"] = serde_json::json!(symbols);
    let lease = output.with_extension("msgpack");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lease)
        .expect("create compile IR lease");
    let document = <molt_ir::ir::BackendIrDocument as serde::Deserialize>::deserialize(&serde_json::json!({
        "functions": [
            {"return_abi": "void", "name": "molt_main", "params": [], "ops": [
                {"kind": "call", "s_value": "helper"}, {"kind": "ret_void"}
            ]},
            {"return_abi": "void", "name": "helper", "params": [], "ops": [{"kind": "ret_void"}]}
        ],
        "profile": null
    }))
    .expect("valid compile IR");
    std::io::Write::write_all(
        &mut file,
        &molt_ir::addressed_program::encode_complete_lease(&document).expect("encode lease"),
    )
    .expect("write compile IR lease");

    serde_json::json!({
        "version": PROTOCOL_VERSION,
        "config_digest": "daemon-server-test",
        "env": env,
        "jobs": [{"skip_module_output_if_synced": false, "skip_function_output_if_synced": false,
            "id": key,
            "native_output_kind": "archive",
            "output": output.to_string_lossy(),
            "cache_key": key,
            "function_cache_key": format!("{key}-functions"),
            "source": {"kind": "lease", "ir_path": lease.to_string_lossy()}}]
    })
}

#[test]
fn concurrent_compiles_run_under_their_own_request_settings() {
    // The daemon reads settings only from request scopes, so a compile phase
    // that missed its scope (a worker thread, a pool, a child) would panic
    // and fail its job.
    let daemon = Daemon::start("compile");
    let builds: Vec<_> = [
        ("module-a", serde_json::json!({"RAYON_NUM_THREADS": "2"})),
        (
            "module-b",
            serde_json::json!({"MOLT_DISABLE_SPLIT_FIELD_DEFOREST": ""}),
        ),
    ]
    .into_iter()
    .map(|(key, env)| {
        let output = daemon.dir.join(format!("{key}.a"));
        let mut client = daemon.connect();
        std::thread::spawn(move || {
            let response = client.request(native_compile_request(&output, key, env));
            (response, output)
        })
    })
    .collect();
    for build in builds {
        let (response, output) = build.join().expect("build thread");
        assert_eq!(response["ok"], true, "{response}");
        assert_eq!(response["jobs"][0]["ok"], true, "{response}");
        assert!(output.exists(), "missing {}", output.display());
    }
}

#[test]
fn daemon_origin_tracks_production_workers_and_original_cache_entry() {
    use sha2::{Digest, Sha256};
    let identity = |bytes: &[u8]| {
        let sha256: String = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        serde_json::json!({"sha256": sha256, "size": bytes.len()})
    };
    let daemon = Daemon::start("origins");
    // An object is compiled in the daemon. An archive with no object cache
    // is compiled by workers, one for each batch: the two functions have no
    // source file, so they are one unit, and at this operation budget only a
    // batch limit of one function splits them.
    for (key, kind, batch_size, worker_count) in [
        ("direct-object", "object", "100", 0),
        ("one-worker-archive", "archive", "100", 1),
        ("two-worker-archive", "archive", "1", 2),
    ] {
        let output = daemon.dir.join(format!("{key}.artifact"));
        let mut request = native_compile_request(
            &output,
            key,
            serde_json::json!({
                "MOLT_BACKEND_BATCH_SIZE": batch_size,
                "MOLT_BACKEND_BATCH_OP_BUDGET": "8000"
            }),
        );
        request["jobs"][0]["native_output_kind"] = kind.into();
        let consumed = std::fs::read(output.with_extension("msgpack")).unwrap();
        let response = daemon.connect().request(request.clone());
        assert_eq!(response["jobs"][0]["ok"], true, "{response}");
        assert_eq!(response["jobs"][0]["cached"], false, "{response}");
        let origin = response["jobs"][0]["origin"].clone();
        assert_eq!(origin["schema"], "molt.backend-emission-origin.v2");
        assert_eq!(origin["producer"]["process_id"], daemon.child.id());
        assert_eq!(origin["input"]["schema"], "molt.addressed-program-input.v1");
        assert_eq!(origin["input"]["lease"], identity(&consumed));
        #[derive(serde::Deserialize)]
        struct ObservedLease<'a> {
            #[serde(borrow)]
            function_digests: &'a [u8],
        }
        let lease: ObservedLease<'_> = rmp_serde::from_slice(&consumed).unwrap();
        assert_eq!(lease.function_digests.len(), 64, "two ordered functions");
        let expected: String = lease
            .function_digests
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(origin["input"]["function_digests"], expected);
        let emitted = std::fs::read(&output).unwrap();
        assert_eq!(origin["output"], identity(&emitted));
        if worker_count > 0 {
            assert_eq!(origin["codegen"]["kind"], "native-workers");
            let workers = origin["codegen"]["workers"].as_array().unwrap();
            assert_eq!(workers.len(), worker_count, "one worker for each batch");
            let archive = object::read::archive::ArchiveFile::parse(emitted.as_slice()).unwrap();
            let members: Vec<_> = archive.members().map(Result::unwrap).collect();
            assert_eq!(members.len(), workers.len());
            for (index, (member, worker)) in members.iter().zip(workers).enumerate() {
                assert_eq!(worker["schema"], "molt.native-worker-origin.v2");
                let pid = worker["process_id"].as_u64().unwrap();
                assert!(
                    pid > 0
                        && pid != u64::from(daemon.child.id())
                        && pid != u64::from(std::process::id())
                );
                assert_eq!(member.name(), format!("molt_{index:08}.o").as_bytes());
                assert_eq!(
                    worker["output"],
                    identity(member.data(emitted.as_slice()).unwrap())
                );
            }
        } else {
            assert_eq!(
                origin["codegen"],
                serde_json::json!({"kind":"in-process", "process_id":daemon.child.id()})
            );
        }
        // These cache probes carry no IR. The original compiler processes have
        // exited for batched jobs; a serving daemon must not replace their origin.
        request["jobs"][0]["source"] =
            serde_json::json!({"kind": "probe", "function_digests": expected});
        for tier in ["module", "function"] {
            let replay = daemon.dir.join(format!("{key}-{tier}.artifact"));
            request["jobs"][0]["output"] = replay.to_string_lossy().as_ref().into();
            if tier == "function" {
                request["jobs"][0]["cache_key"] = "".into();
            }
            let hit = daemon.connect().request(request.clone());
            assert_eq!(hit["jobs"][0]["ok"], true, "{hit}");
            assert_eq!(hit["jobs"][0]["cached"], true, "{hit}");
            assert_eq!(hit["jobs"][0]["cache_tier"], tier);
            assert_eq!(hit["jobs"][0]["origin"], origin);
            assert_eq!(std::fs::read(&replay).unwrap(), emitted);
            std::fs::remove_file(&replay).unwrap();
            let flag = format!("skip_{tier}_output_if_synced");
            request["jobs"][0][&flag] = true.into();
            let synced = daemon.connect().request(request.clone());
            assert_eq!(synced["jobs"][0]["ok"], true, "{synced}");
            assert_eq!(synced["jobs"][0]["output_written"], false);
            assert_eq!(synced["jobs"][0]["origin"], origin);
            assert!(!replay.exists());
            request["jobs"][0][&flag] = false.into();
        }
    }
}

#[test]
fn held_link_generation_compiles_without_reopening_program_lease() {
    let daemon = Daemon::start("prepare");
    let mut client = daemon.connect();
    let output = daemon.dir.join("prepared.a");
    let mut job_request = native_compile_request(&output, "prepared", serde_json::json!({}));
    let lease = job_request["jobs"][0]["source"]["ir_path"]
        .as_str()
        .expect("IR lease in request")
        .to_owned();
    let prepared = client.request(serde_json::json!({
        "version": PROTOCOL_VERSION,
        "link_prepare": {
            "ir_path": lease,
            "compiled_symbol_prefixes": ["py.", "pyinit.", "pywrap."],
            "entry_module": "main",
            "stdlib_modules": [],
            "stdlib_roots": [],
        },
    }));
    assert_eq!(prepared["ok"], true, "{prepared}");
    let report = &prepared["link_prepare"];
    let generation = report["generation"]
        .as_u64()
        .expect("complete prepared generation");
    assert_eq!(report["missing_functions"], serde_json::json!([]));
    assert_eq!(report["runtime_symbols"], serde_json::json!([]));
    assert_eq!(report["compiled_call_issue"], serde_json::Value::Null);

    job_request["jobs"][0]["source"] =
        serde_json::json!({"kind": "prepared", "generation": generation});
    std::fs::remove_file(&lease).expect("commit cannot reopen the lease");

    let foreign = daemon.connect().request(job_request.clone());
    assert_eq!(
        foreign["jobs"][0]["message"], "unknown prepared link generation",
        "{foreign}"
    );
    let mut other_target = job_request.clone();
    other_target["jobs"][0]["target_triple"] = "x86_64-unknown-linux-gnu".into();
    let changed = client.request(other_target);
    assert_eq!(
        changed["jobs"][0]["message"], "target changed after link preparation",
        "{changed}"
    );

    let submitted = client.request(job_request.clone());
    assert_eq!(submitted["jobs"][0]["ok"], true, "{submitted}");
    assert!(output.is_file(), "held program was not compiled");
    let repeated = client.request(job_request);
    assert_eq!(
        repeated["jobs"][0]["message"], "unknown prepared link generation",
        "{repeated}"
    );
}

#[test]
fn stdio_held_link_generation_compiles_without_reopening_program_lease() {
    let dir = std::env::temp_dir().join(format!("molt-held-stdio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create hosted test directory");
    let output = dir.join("stdio.a");
    let mut job_request = native_compile_request(&output, "stdio", serde_json::json!({}));
    let lease = job_request["jobs"][0]["source"]["ir_path"]
        .as_str()
        .expect("IR lease in request")
        .to_owned();
    let mut child = backend_child::backend_command(backend_child::backend_executable())
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start existing stdio receiver");
    let mut input = child.stdin.take().expect("stdin pipe");
    let mut reader = BufReader::new(child.stdout.take().expect("stdout pipe"));
    let mut request = |payload: serde_json::Value| -> serde_json::Value {
        serde_json::to_writer(&mut input, &payload).expect("write request");
        input.write_all(b"\n").expect("close request frame");
        input.flush().expect("flush request");
        let mut response = String::new();
        reader.read_line(&mut response).expect("read response");
        serde_json::from_str(&response).expect("decode response")
    };
    let prepared = request(serde_json::json!({
        "version": PROTOCOL_VERSION,
        "link_prepare": {
            "ir_path": lease,
            "compiled_symbol_prefixes": ["py.", "pyinit.", "pywrap."],
            "entry_module": "main",
            "stdlib_modules": [],
            "stdlib_roots": [],
        },
    }));
    assert_eq!(prepared["ok"], true, "{prepared}");
    let generation = prepared["link_prepare"]["generation"]
        .as_u64()
        .expect("complete prepared generation");
    job_request["jobs"][0]["source"] =
        serde_json::json!({"kind": "prepared", "generation": generation});
    std::fs::remove_file(&lease).expect("commit cannot reopen the lease");

    let submitted = request(job_request.clone());
    assert_eq!(submitted["jobs"][0]["ok"], true, "{submitted}");
    assert!(output.is_file(), "held program was not compiled");
    let repeated = request(job_request);
    assert_eq!(
        repeated["jobs"][0]["message"], "unknown prepared link generation",
        "{repeated}"
    );
    drop(input);
    assert!(child.wait().expect("reap compiler").success());
    std::fs::remove_dir_all(dir).expect("clean hosted test directory");
}
