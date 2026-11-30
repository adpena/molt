//! `molt-launcher-record-check <record> <key-hex> [cwd]`: print the launcher's
//! verdict on one build record as one JSON line. Tests drive the one check
//! (`molt_launcher::record::check`) through it, so every refusal fixture of the
//! Python writer is judged by the reader the launcher runs.

#[cfg(unix)]
fn main() {
    use molt_launcher::record::{Verdict, check};
    use std::path::PathBuf;

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--compile-cache") {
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
        let selected = compile_cache(&inputs).map(|path| path.display().to_string());
        println!("{}", serde_json::json!({ "compile_cache": selected }));
        return;
    }
    let [record, key, rest @ ..] = args.as_slice() else {
        eprintln!("usage: molt-launcher-record-check <record> <key-hex> [cwd]");
        std::process::exit(2);
    };
    let decoded: Vec<u8> = (0..key.len())
        .step_by(2)
        .filter_map(|at| {
            key.get(at..at + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        })
        .collect();
    let Ok(key) = <[u8; 32]>::try_from(decoded) else {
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
            "consumer": hit.consumer,
            "quiet": hit.quiet,
            "use_stamp": hit.use_stamp,
        }),
        Verdict::Miss(miss) => serde_json::json!({
            "hit": false,
            "miss": format!("{:?}", miss.kind),
            "path": miss.path,
        }),
    };
    println!("{verdict}");
}

#[cfg(not(unix))]
fn main() {
    eprintln!("the build-record check is POSIX in this slice");
    std::process::exit(2);
}
