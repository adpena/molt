use std::fs;

/// Install an executable fixture through a short child process. A copy made
/// here would hold a write descriptor in this process; a sibling test thread
/// that forks before it closes hands that descriptor to its child, and exec of
/// the copy fails with ETXTBSY until that child execs (Linux
/// deny_write_access). A hard link has no descriptor but bumps the shared
/// inode's ctime, which the launcher's build records bind.
fn install_executable(source: impl AsRef<std::path::Path>, destination: &std::path::Path) {
    #[cfg(unix)]
    {
        let status = std::process::Command::new("cp")
            .arg(source.as_ref())
            .arg(destination)
            .status()
            .expect("run cp");
        assert!(status.success(), "cp executable fixture: {status}");
    }
    #[cfg(not(unix))]
    fs::copy(source, destination).expect("copy executable fixture");
}

#[allow(dead_code)]
mod cargo_test_artifacts {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../test_support/cargo_test_artifacts.rs"
    ));
}

#[test]
fn native_entrypoint_resolves_bundle_and_preserves_argv_and_exit() {
    let artifacts = cargo_test_artifacts::CargoTestArtifacts::new("molt-launcher-entrypoint")
        .expect("create launcher fixture under Cargo custody");
    let temporary = artifacts.path();
    let bundle = temporary.join("bundle with spaces");
    let bin = bundle.join("bin");
    let unrelated = temporary.join("unrelated cwd");
    fs::create_dir_all(&bin).expect("bin");
    fs::create_dir_all(bundle.join("source")).expect("bundle source");
    // The signed manifest marks the bundle layout; the launcher reads only its presence.
    fs::write(
        bundle.join("source").join("release-compiler-source.json"),
        b"{}",
    )
    .expect("bundle manifest");
    fs::create_dir_all(&unrelated).expect("unrelated cwd");
    let executable = bin.join(if cfg!(windows) { "molt.exe" } else { "molt" });
    install_executable(env!("CARGO_BIN_EXE_molt"), &executable);
    let python = env!("CARGO_BIN_EXE_molt-launcher-python-probe");
    let canonical_root = dunce::canonicalize(&bundle).expect("canonical bundle root");
    let private_python = bundle.join("libexec").join(if cfg!(windows) {
        "python.exe"
    } else {
        "python"
    });
    fs::create_dir_all(private_python.parent().expect("private interpreter parent"))
        .expect("private interpreter directory");
    fs::write(&private_python, b"not an interpreter").expect("broken interpreter binding");
    let verify = |path: &std::path::Path,
                  project_override: Option<&str>,
                  override_python,
                  search_path: Option<&std::ffi::OsStr>| {
        let mut command = artifacts.command(path).expect("launcher command");
        command
            .args([
                "literal [x] & y.py",
                "--output",
                "binary with spaces",
                "λ source",
            ])
            .current_dir(&unrelated)
            .env("MOLT_LAUNCHER_EXPECTED_ROOT", &canonical_root);
        #[cfg(windows)]
        command
            .env("PYTHON_MANAGER_AUTOMATIC_INSTALL", "true")
            .env("PYLAUNCHER_ALLOW_INSTALL", "0")
            .env("PYLAUNCHER_ALWAYS_INSTALL", "false");
        if override_python {
            command.env("PYTHON", python);
        } else {
            command.env_remove("PYTHON");
        }
        if let Some(search_path) = search_path {
            command.env("PATH", search_path);
        }
        if let Some(project) = project_override {
            command
                .env("MOLT_PROJECT_ROOT", project)
                .env("MOLT_LAUNCHER_EXPECTED_PROJECT", project);
        } else {
            command
                .env_remove("MOLT_PROJECT_ROOT")
                .env_remove("MOLT_LAUNCHER_EXPECTED_PROJECT");
        }
        let output = command.output().expect("launch");
        assert_eq!(output.status.code(), Some(23), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout)
                .expect("stdout")
                .replace("\r\n", "\n"),
            "transport-ok\n"
        );
    };
    // An explicit interpreter overrides even a broken package-manager binding.
    verify(&executable, None, true, None);
    verify(&executable, Some("explicit project"), true, None);
    let mut broken_command = artifacts.command(&executable).expect("launcher command");
    let broken = broken_command
        .current_dir(&unrelated)
        .env_remove("PYTHON")
        .output()
        .expect("launch with broken interpreter binding");
    assert_eq!(broken.status.code(), Some(1), "{broken:?}");
    assert!(
        String::from_utf8_lossy(&broken.stderr).contains("bound Python interpreter"),
        "{broken:?}"
    );
    // cp keeps an existing file's mode; the broken binding is not executable.
    fs::remove_file(&private_python).expect("unbind the broken interpreter");
    install_executable(python, &private_python);
    verify(&executable, None, false, None);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let links = temporary.join("links");
        fs::create_dir(&links).expect("links");
        let link = links.join("molt");
        symlink(&executable, &link).expect("launcher symlink");
        verify(&link, None, false, None);

        fs::remove_file(&private_python).expect("retire private interpreter fixture");
        let denied = temporary.join("denied");
        let allowed = temporary.join("allowed");
        fs::create_dir(&denied).expect("earlier PATH entry");
        fs::create_dir(&allowed).expect("later PATH entry");
        let first = denied.join("python3");
        fs::write(&first, b"unusable interpreter").expect("denied file");
        // SAFETY: geteuid has no arguments or memory preconditions.
        let mode = if unsafe { libc::geteuid() } == 0 {
            0o600
        } else {
            0o611
        };
        fs::set_permissions(&first, fs::Permissions::from_mode(mode)).expect("deny owner execute");
        symlink(python, allowed.join("python3")).expect("allowed interpreter");
        let search_path = std::env::join_paths([denied, allowed]).expect("fixture PATH");
        verify(&link, None, false, Some(&search_path));
    }
}

#[test]
fn native_entrypoint_runs_its_environment_interpreter_on_the_cli_module() {
    let artifacts = cargo_test_artifacts::CargoTestArtifacts::new("molt-launcher-environment")
        .expect("create launcher fixture under Cargo custody");
    let temporary = artifacts.path();
    let environment = temporary.join("venv with spaces");
    let scripts = environment.join(if cfg!(windows) { "Scripts" } else { "bin" });
    let unrelated = temporary.join("unrelated cwd");
    fs::create_dir_all(&scripts).expect("scripts");
    fs::create_dir_all(&unrelated).expect("unrelated cwd");
    fs::write(environment.join("pyvenv.cfg"), b"home = /nowhere\n").expect("pyvenv.cfg");
    let executable = scripts.join(if cfg!(windows) { "molt.exe" } else { "molt" });
    install_executable(env!("CARGO_BIN_EXE_molt"), &executable);
    let interpreter = scripts.join(if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    });
    install_executable(
        env!("CARGO_BIN_EXE_molt-launcher-python-probe"),
        &interpreter,
    );
    let output = artifacts
        .command(&executable)
        .expect("launcher command")
        .args([
            "literal [x] & y.py",
            "--output",
            "binary with spaces",
            "λ source",
        ])
        .current_dir(&unrelated)
        // A console script never consulted PYTHON; neither does environment mode.
        .env("PYTHON", temporary.join("not an interpreter"))
        .output()
        .expect("launch");
    assert_eq!(output.status.code(), Some(24), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout)
            .expect("stdout")
            .replace("\r\n", "\n"),
        "environment-ok\n"
    );
}

#[test]
fn native_entrypoint_refuses_an_unrecognized_layout() {
    let artifacts = cargo_test_artifacts::CargoTestArtifacts::new("molt-launcher-unrecognized")
        .expect("create launcher fixture under Cargo custody");
    let directory = artifacts.path().join("loose");
    fs::create_dir_all(&directory).expect("directory");
    let executable = directory.join(if cfg!(windows) { "molt.exe" } else { "molt" });
    install_executable(env!("CARGO_BIN_EXE_molt"), &executable);
    let output = artifacts
        .command(&executable)
        .expect("launcher command")
        .env_remove("PYTHON")
        .output()
        .expect("launch");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unrecognized install layout"),
        "{output:?}"
    );
}

#[cfg(unix)]
#[test]
fn an_unchanged_build_hits_in_the_launcher_without_starting_python() {
    let artifacts = cargo_test_artifacts::CargoTestArtifacts::new("molt-launcher-record")
        .expect("create launcher fixture under Cargo custody");
    let temporary = artifacts.path();
    let environment = temporary.join("venv");
    let scripts = environment.join("bin");
    let project = temporary.join("project");
    fs::create_dir_all(&scripts).expect("scripts");
    fs::create_dir_all(&project).expect("project");
    fs::write(environment.join("pyvenv.cfg"), b"home = /nowhere\n").expect("pyvenv.cfg");
    let executable = scripts.join("molt");
    install_executable(env!("CARGO_BIN_EXE_molt"), &executable);
    install_executable(
        env!("CARGO_BIN_EXE_molt-launcher-handoff-probe"),
        &scripts.join("python3"),
    );
    let log = temporary.join("starts.log");
    let output = project.join("app");
    let run = |args: &[&str]| {
        let result = artifacts
            .command(&executable)
            .expect("launcher command")
            .args(args)
            .current_dir(&project)
            .env("MOLT_CACHE", temporary.join("cache"))
            .env("PROBE_LOG", &log)
            .env("PROBE_OUTPUT", &output)
            .env("MOLT_BUILD_RECORD_HANDOFF", "inherited values never pass")
            .output()
            .expect("launch");
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        String::from_utf8(result.stderr).expect("stderr")
    };
    let starts = || fs::read_to_string(&log).unwrap_or_default();

    run(&["build", "app.py"]);
    assert_eq!(starts(), "NoRecord\n", "the first build runs the compiler");
    let hit = run(&["build", "app.py"]);
    assert_eq!(
        starts(),
        "NoRecord\n",
        "an unchanged build starts no Python"
    );
    assert!(
        hit.contains(&format!(
            "Successfully built {} (inputs unchanged)",
            output.display()
        )),
        "{hit}"
    );
    let shown = run(&["build", "--progress", "off", "--headless", "app.py"]);
    let quiet = run(&["build", "app.py", "-q"]);
    assert_eq!(
        starts(),
        "NoRecord\n",
        "what changes only printed text is not in the key"
    );
    assert!(shown.contains("(inputs unchanged)"), "{shown}");
    assert_eq!(quiet, "", "a quiet hit prints nothing");
    run(&["build", "app.py", "--progress=bogus"]);
    assert_eq!(
        starts(),
        "NoRecord\nNoHandoff\n",
        "a value the parser refuses gets no record: Python parses the request"
    );
    run(&["build", "app.py", "--verbose"]);
    assert_eq!(
        starts(),
        "NoRecord\nNoHandoff\nNoRecord\n",
        "what selects the output is keyed"
    );
    fs::write(&output, b"tampered").expect("tamper");
    run(&["build", "app.py"]);
    assert_eq!(starts(), "NoRecord\nNoHandoff\nNoRecord\nOutputChanged\n");
    run(&["check", "app.py"]);
    assert_eq!(
        starts().lines().last(),
        Some("NoHandoff"),
        "check starts without a build-record handoff"
    );
}

#[cfg(unix)]
#[test]
fn records_bind_the_selected_bundle_and_preserve_non_utf8_invocations() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let artifacts = cargo_test_artifacts::CargoTestArtifacts::new("molt-launcher-bundle-identity")
        .expect("launcher fixture");
    let temporary = artifacts.path();
    let mut executables = Vec::new();
    for name in ["bundle-a", "bundle-b"] {
        let bundle = temporary.join(name);
        fs::create_dir_all(bundle.join("bin")).expect("bin");
        fs::create_dir_all(bundle.join("source")).expect("source");
        fs::write(bundle.join("source/release-compiler-source.json"), b"{}").expect("manifest");
        let executable = bundle.join("bin/molt");
        install_executable(env!("CARGO_BIN_EXE_molt"), &executable);
        executables.push(executable);
    }
    // APFS requires UTF-8 filenames. Linux filesystems also exercise raw cwd
    // bytes; every POSIX host still exercises raw argv and environment bytes.
    #[cfg(target_os = "linux")]
    let (project, other_project) = (
        temporary.join(OsString::from_vec(b"project-\xff".to_vec())),
        temporary.join(OsString::from_vec(b"project-\xfe".to_vec())),
    );
    #[cfg(not(target_os = "linux"))]
    let (project, other_project) = (temporary.join("project"), temporary.join("other-project"));
    fs::create_dir_all(&project).expect("project");
    fs::create_dir_all(&other_project).expect("other project");
    let log = temporary.join("starts.log");
    let refusal = temporary.join("reject admission");
    let run = |executable: &std::path::Path,
               cwd: &std::path::Path,
               argument: u8,
               environment: u8,
               status: i32| {
        let result = artifacts
            .command(executable)
            .expect("launcher command")
            .arg("build")
            .arg(OsString::from_vec(vec![b'a', argument]))
            .current_dir(cwd)
            .env("PYTHON", env!("CARGO_BIN_EXE_molt-launcher-python-probe"))
            .env(
                "PROBE_FINAL_INTERPRETER",
                env!("CARGO_BIN_EXE_molt-launcher-handoff-probe"),
            )
            .env("PROBE_ADMISSION_REFUSAL", &refusal)
            .env("MOLT_CACHE", temporary.join("cache"))
            .env(
                OsString::from_vec(b"RAW_\xff".to_vec()),
                OsString::from_vec(vec![environment]),
            )
            .env("PROBE_LOG", &log)
            .env("PROBE_OUTPUT", temporary.join("app"))
            .output()
            .expect("launch");
        assert_eq!(result.status.code(), Some(status), "{result:?}");
    };
    run(&executables[0], &project, 0xff, 0xff, 0);
    run(&executables[0], &project, 0xff, 0xff, 0);
    assert_eq!(fs::read_to_string(&log).expect("log"), "NoRecord\n");
    fs::write(&refusal, []).expect("refuse after closing a valid receipt");
    run(&executables[0], &project, 0xff, 0xff, 31);
    assert_eq!(fs::read_to_string(&log).expect("log"), "NoRecord\n");
    fs::remove_file(&refusal).expect("allow bootstrap again");
    run(&executables[1], &project, 0xff, 0xff, 0);
    assert_eq!(
        fs::read_to_string(&log).expect("log"),
        "NoRecord\nNoRecord\n",
        "the old bundle and its source still exist, but a different selected bundle must compile"
    );
    run(&executables[1], &project, 0xff, 0xff, 0);
    run(&executables[1], &project, 0xfe, 0xff, 0);
    run(&executables[1], &project, 0xfe, 0xfe, 0);
    run(&executables[1], &other_project, 0xfe, 0xfe, 0);
    assert_eq!(
        fs::read_to_string(&log).expect("log").lines().count(),
        5,
        "raw argument, environment and cwd bytes each select a distinct build"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn an_admitted_native_run_launches_at_the_normal_entrypoint_without_the_interpreter() {
    let artifacts = cargo_test_artifacts::CargoTestArtifacts::new("molt-launcher-native-run")
        .expect("launcher fixture");
    let root = artifacts.path();
    let scripts = root.join("environment/bin");
    let project = root.join("project");
    fs::create_dir_all(&scripts).expect("scripts");
    fs::create_dir_all(&project).expect("project");
    let launcher = scripts.join("molt");
    install_executable(env!("CARGO_BIN_EXE_molt"), &launcher);
    install_executable(
        env!("CARGO_BIN_EXE_molt-launcher-handoff-probe"),
        &scripts.join("python3"),
    );
    let guest = project.join("app");
    install_executable(env!("CARGO_BIN_EXE_molt-launcher-handoff-probe"), &guest);
    let control = root.join("control");
    let launch_plan = root.join("launch-facts.json");
    let plan = serde_json::json!({
        "version": "v1", "cwd": project, "guest_arguments_from": 3,
        "python_paths": [project], "compiler_root": root,
        "guard_state_root": control, "scratch_root": root.join("gs/v2"),
        "scratch_reserve_bytes": 0, "artifact_paths": [project],
        "runtime_policy": {"grants": "", "tier": "default", "digest": format!("sha256:{}", "0".repeat(64))},
        "checkout_use": {"locks": [], "resources": []},
        "repo_scope": {"roots": [root], "entrypoints": [], "tool_products": []},
        "presentation": {"json": false, "timing": false, "verbose": false},
    });
    fs::write(&launch_plan, serde_json::to_vec(&plan).unwrap()).expect("plan");
    let interpreter_starts = root.join("interpreter.log");
    let run = || {
        let result = artifacts
            .command(&launcher)
            .expect("launcher command")
            .args(["run", "app.py", "--", "guest-out"])
            .current_dir(&project)
            .env("MOLT_CACHE", root.join("cache"))
            .env_remove("MOLT_CLI_REPO_SENTINEL_ACTIVE")
            .env_remove("MOLT_REPO_SENTINEL_ACTIVE")
            .env_remove("MOLT_MEMORY_GUARD_ACTIVE")
            .env_remove("MOLT_GUARD_SCRATCH_ROOT")
            // The outer Cargo gate keeps its profile while the fixture uses ordinary mode.
            .env_remove("MOLT_GUARD_PROFILE_LOG")
            .env_remove("MOLT_GUARD_PROFILE")
            .env("PROBE_LOG", &interpreter_starts)
            .env("PROBE_OUTPUT", &guest)
            .env("PROBE_RUN_PLAN", &launch_plan)
            .output()
            .expect("ordinary native run");
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        result
    };
    assert_eq!(run().stdout, b"");
    assert_eq!(fs::read(&interpreter_starts).unwrap(), b"NoRecord\n");
    let admitted = run();
    assert_eq!(admitted.stdout, b"guest-out\n", "{admitted:?}");
    assert_eq!(fs::read(&interpreter_starts).unwrap(), b"NoRecord\n");
    assert_eq!(fs::read_dir(control.join("active")).unwrap().count(), 0);
    fs::write(&guest, b"replaced native product").expect("replace guest");
    assert_eq!(run().stdout, b"");
    assert_eq!(
        fs::read(interpreter_starts).unwrap(),
        b"NoRecord\nOutputChanged\n"
    );
}

#[cfg(unix)]
#[test]
fn bundle_admission_finishes_with_inherited_socket_and_stdio() {
    use std::process::Stdio;
    use std::thread;
    use std::time::{Duration, Instant};

    let artifacts = cargo_test_artifacts::CargoTestArtifacts::new("molt-launcher-bundle-frame")
        .expect("launcher fixture");
    let root = artifacts.path();
    fs::create_dir_all(root.join("bin")).expect("bin");
    fs::create_dir_all(root.join("source")).expect("source");
    fs::write(root.join("source/release-compiler-source.json"), b"{}").expect("manifest");
    let launcher = root.join("bin/molt");
    install_executable(env!("CARGO_BIN_EXE_molt"), &launcher);
    let log = root.join("starts.log");

    // Keep the request environment identical in the unchanged-build case.
    let ready = root.join("frame.ready");
    let run = |frame, code| {
        let mut child = artifacts
            .command(&launcher)
            .expect("launcher command")
            .args(["build", "app.py"])
            .env("PYTHON", env!("CARGO_BIN_EXE_molt-launcher-python-probe"))
            .env(
                "PROBE_FINAL_INTERPRETER",
                env!("CARGO_BIN_EXE_molt-launcher-handoff-probe"),
            )
            .env("PROBE_ADMISSION_REFUSAL", root.join("allow"))
            .env("PROBE_ADMISSION_FRAME", frame)
            .env("PROBE_ADMISSION_READY", &ready)
            .env("PROBE_LOG", &log)
            .env("PROBE_OUTPUT", root.join("app"))
            .env("MOLT_CACHE", root.join("cache"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("launch bundle");
        let release = child.stdin.take().expect("test hold channel");
        // The probe's startup competes with other build jobs. Measure the
        // launcher response only after the probe wrote the frame and left its
        // inherited socket and stdio with the holder.
        let startup_deadline = Instant::now() + Duration::from_secs(90);
        let mut response_deadline = None;
        let exited_before_release = loop {
            let now = Instant::now();
            if response_deadline.is_none() && ready.try_exists().expect("frame readiness") {
                response_deadline = Some(now + Duration::from_secs(10));
            }
            if child.try_wait().expect("check launcher status").is_some()
                && response_deadline.is_some()
            {
                break true;
            }
            if now >= response_deadline.unwrap_or(startup_deadline) {
                break false;
            }
            thread::sleep(Duration::from_millis(10));
        };
        // The inherited stdio streams are still held until release, regardless
        // of whether the launcher correctly returned while its socket was held.
        drop(release);
        let result = child.wait_with_output().expect("collect bundle output");
        assert!(
            response_deadline.is_some(),
            "bootstrap did not publish its admission frame ({frame}): {result:?}"
        );
        fs::remove_file(&ready).expect("consume this attempt's readiness");
        assert!(
            exited_before_release,
            "launcher waited for unrelated inherited descriptors ({frame})"
        );
        assert_eq!(result.status.code(), Some(code), "{result:?}");
        String::from_utf8(result.stderr).expect("launcher diagnostics")
    };

    run("complete", 0);
    assert!(run("complete", 0).contains("(inputs unchanged)"));
    for frame in ["short-header", "short-body"] {
        let stderr = run(frame, 1);
        assert!(
            stderr.contains("incomplete bundle bootstrap admission"),
            "{stderr}"
        );
    }
    assert_eq!(fs::read_to_string(&log).expect("CLI starts"), "NoRecord\n");
}
