//! Test-only compiler stand-in for the launcher's record path: it logs each
//! start, publishes `PROBE_OUTPUT` and writes the record the launcher's
//! handoff names, as the Python writer would after a successful build.

#[cfg(unix)]
fn main() {
    use molt_launcher::record::stat_token;
    use molt_launcher::schema_generated::{BuildRecord, Handoff, NO_PATH, PathNode, SCHEMA_DIGEST};
    use serde_bytes::{ByteArray, ByteBuf};
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    if std::env::args_os()
        .nth(1)
        .is_some_and(|argument| argument == "guest-out")
    {
        println!("guest-out");
        return;
    }

    let log = PathBuf::from(std::env::var_os("PROBE_LOG").expect("PROBE_LOG"));
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .expect("log");
    let Ok(encoded) = std::env::var("MOLT_BUILD_RECORD_HANDOFF") else {
        writeln!(file, "NoHandoff").expect("log line");
        return;
    };
    let bytes: Vec<u8> = (0..encoded.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&encoded[at..at + 2], 16).expect("hex"))
        .collect();
    let handoff: Handoff = rmp_serde::from_slice(&bytes).expect("handoff");
    writeln!(file, "{:?}", handoff.miss).expect("log line");
    let output = PathBuf::from(std::env::var_os("PROBE_OUTPUT").expect("PROBE_OUTPUT"));
    if !output.exists() {
        std::fs::write(&output, b"binary").expect("output");
    }
    let mut paths = Vec::new();
    let mut parent = NO_PATH;
    for name in output.as_os_str().as_bytes().split(|&byte| byte == b'/') {
        paths.push(PathNode {
            parent,
            name: ByteBuf::from(name.to_vec()),
        });
        parent = (paths.len() - 1) as u32;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos() as i64;
    let mut record = BuildRecord {
        schema_digest: ByteArray::new(SCHEMA_DIGEST),
        key: handoff.key,
        paths,
        output: parent,
        output_token: stat_token(&output).expect("output token"),
        consumer: parent,
        result_json: None,
        warnings: Vec::new(),
        late_tir: None,
        products: Vec::new(),
        files: Vec::new(),
        directories: Vec::new(),
        probes: Vec::new(),
        listings: Vec::new(),
        use_stamp: None,
        maintained_at_ns: now,
    };
    let record_path = PathBuf::from(std::ffi::OsStr::from_bytes(&handoff.record_path));
    let shard = record_path.parent().expect("shard");
    std::fs::create_dir_all(shard).expect("shard");
    if let Some(projection) = std::env::var_os("PROBE_RUN_PLAN") {
        use molt_build_record::native_run::{NativeRunPlan, PublishedBuildCertificate};
        use sha2::{Digest, Sha256};

        let mut plan: NativeRunPlan =
            serde_json::from_slice(&std::fs::read(projection).expect("run plan"))
                .expect("decode run plan");
        let mut compiler = record.clone();
        compiler.key = ByteArray::new([0x44; 32]);
        let bytes = rmp_serde::to_vec(&compiler).expect("encode compiler input certificate");
        let compiler_record = shard.join("nested.rec");
        std::fs::write(&compiler_record, &bytes).expect("fixture compiler input certificate");
        plan.build_certificate = Some(PublishedBuildCertificate {
            record_path: compiler_record,
            key: *compiler.key,
            sha256: Sha256::digest(&bytes).into(),
        });
        record.result_json = Some(serde_json::json!({
            "command": "build", "status": "ok", "schema_version": "1.0", "errors": [],
            "data": {"output": output, "consumer_output": output, "artifacts": {}, "cache": {"hit": false}, "native_run": plan},
        }).to_string());
    }
    std::fs::write(&record_path, rmp_serde::to_vec(&record).expect("encode")).expect("record");
}

#[cfg(not(unix))]
fn main() {
    std::process::exit(2);
}
