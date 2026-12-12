//! Exercise hermetic cache fixtures against an adversarial process environment.

use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[allow(dead_code)]
mod cargo_test_artifacts {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../test_support/cargo_test_artifacts.rs"
    ));
}

const ISOLATED: &str = "MOLT_CACHE_ISOLATION_TEST_CHILD";

#[test]
fn hostile_environment_reaches_process_admission() {
    use molt_ir::backend_environment::{BackendEnv, BackendEnvironment, BackendEnvironmentRefusal};
    if std::env::var_os(ISOLATED).is_none() {
        return;
    }
    for key in [
        BackendEnv::MOLT_STDLIB_OBJ,
        BackendEnv::MOLT_BACKEND_BATCH_SIZE,
    ] {
        let value = std::env::var_os(key.name()).expect("missing hostile fixture setting");
        assert!(value.to_str().is_none(), "expected non-Unicode {key:?}");
    }
    // Process capture may visit the settings in either order.
    assert!(matches!(
        BackendEnvironment::capture(),
        Err(BackendEnvironmentRefusal::NonUnicode(
            BackendEnv::MOLT_STDLIB_OBJ | BackendEnv::MOLT_BACKEND_BATCH_SIZE
        ))
    ));
}

#[test]
fn cache_families_do_not_consume_unrelated_process_settings() {
    // Select complete owning modules, including future cases. The owner lives
    // outside those filters, so this child cannot recursively run this test.
    const FAMILIES: &[&str] = &[
        "backend_process::daemon::",
        #[cfg(feature = "native-backend")]
        "backend_process::shared_stdlib_cache::",
        "tests::daemon_cache::",
        "tests::daemon_environment_isolation::hostile_environment_reaches_process_admission",
    ];
    #[cfg(unix)]
    let invalid = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![0xff])
    };
    #[cfg(windows)]
    let invalid = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[0xd800])
    };
    let artifacts = cargo_test_artifacts::CargoTestArtifacts::new("cache-environment-isolation")
        .expect("own child evidence");
    let stdout = artifacts.path().join("stdout.log");
    let stderr = artifacts.path().join("stderr.log");
    let mut command = artifacts
        .command(std::env::current_exe().expect("current test image"))
        .expect("child command");
    command
        .args(FAMILIES)
        .args(["--test-threads=1", "--color=never"]);
    // The child starts with stable hostile values. Parent test threads never
    // mutate process settings; ambient-admission controls retain their oracle.
    for key in molt_backend::backend_environment::daemon_request_env_keys() {
        command.env_remove(key.name());
    }
    command
        .env(ISOLATED, "1")
        .env("MOLT_STDLIB_OBJ", &invalid)
        .env("MOLT_BACKEND_BATCH_SIZE", &invalid)
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&stdout).expect("retain stdout"))
        .stderr(std::fs::File::create(&stderr).expect("retain stderr"));
    let mut child = command.spawn().expect("start isolated cache families");
    // libtest prints each test as it runs. Bound a stuck child without
    // giving every test in the suite one shared wall-clock allowance.
    let idle_budget = Duration::from_secs(30);
    let mut last_progress = Instant::now();
    let mut observed_stdout_len = 0;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll isolated cache families") {
            break status;
        }
        let now = Instant::now();
        let stdout_len = std::fs::metadata(&stdout)
            .expect("observe child progress")
            .len();
        if stdout_len > observed_stdout_len {
            observed_stdout_len = stdout_len;
            last_progress = now;
        }
        if now.duration_since(last_progress) >= idle_budget {
            child.kill().expect("stop timed out owned child");
            child.wait().expect("reap timed out owned child");
            panic!(
                "cache families made no progress for {idle_budget:?}; evidence: {}",
                artifacts.path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        status.success(),
        "isolated cache families failed ({status}); evidence: {}",
        artifacts.path().display()
    );
    let mut exercised = [false; FAMILIES.len()];
    for line in BufReader::new(std::fs::File::open(stdout).expect("read child results")).lines() {
        let line = line.expect("read child row");
        if let Some(name) = line
            .strip_prefix("test ")
            .and_then(|row| row.strip_suffix(" ... ok"))
        {
            for (index, family) in FAMILIES.iter().enumerate() {
                exercised[index] |= name.starts_with(*family);
            }
        }
    }
    assert!(
        exercised.into_iter().all(|value| value),
        "a cache family ran no tests"
    );
}
