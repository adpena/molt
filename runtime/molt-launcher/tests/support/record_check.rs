//! `molt-launcher-record-check <record> <key-hex> [cwd]`: print the launcher's
//! verdict on one build record as one JSON line. Tests drive the one check
//! (`molt_launcher::record::check`) through it, so every refusal fixture of the
//! Python writer is judged by the reader the launcher runs.

#[cfg(unix)]
fn main() {
    use molt_launcher::record::{Verdict, check};
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    let bytes = |path: &Path| path.as_os_str().as_bytes().to_vec();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--compile-cache") {
        // The launcher's record root for this process's environment and cwd,
        // with an optional compiler checkout: tests compare it with Python's.
        use molt_launcher::root::{RootInputs, compile_cache};
        let environment: Vec<_> = std::env::vars_os().collect();
        let cwd = std::env::current_dir().expect("cwd");
        let checkout = args.get(1).map(PathBuf::from);
        let inputs = RootInputs {
            environment: &environment,
            cwd: &cwd,
            compiler_checkout: checkout.as_deref(),
        };
        let reply = match compile_cache(&inputs).and_then(|selected| {
            selected.verify_current()?;
            Ok(bytes(selected.path()))
        }) {
            Ok(path) => serde_json::json!({ "compile_cache": path, "refusal": null }),
            Err(error) => serde_json::json!({ "compile_cache": null, "refusal": error }),
        };
        println!("{reply}");
        return;
    }
    let [record, key, rest @ ..] = args.as_slice() else {
        eprintln!("usage: molt-launcher-record-check <record> <key-hex> [cwd]");
        std::process::exit(2);
    };
    let key = key.as_bytes();
    let decoded: Option<Vec<u8>> = key
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect();
    let Some(key) = decoded
        .filter(|_| key.len() == 64)
        .and_then(|bytes| bytes.try_into().ok())
    else {
        eprintln!("the key must be 64 hex digits");
        std::process::exit(2);
    };
    let cwd = rest
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().expect("cwd"));
    let verdict = match check(&PathBuf::from(record), &key, &cwd) {
        Verdict::Hit(hit) => serde_json::json!({
            "hit": true,
            "consumer": bytes(&hit.consumer),
            "quiet": hit.quiet,
            "use_stamp": hit.use_stamp.as_deref().map(bytes),
        }),
        Verdict::Miss(miss) => serde_json::json!({
            "hit": false,
            "miss": format!("{:?}", miss.kind),
            "path": miss.path.as_deref().map(bytes),
        }),
    };
    println!("{verdict}");
}

#[cfg(not(unix))]
fn main() {
    eprintln!("the build-record check is POSIX in this slice");
    std::process::exit(2);
}
