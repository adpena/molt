use std::fs;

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
    fs::copy(env!("CARGO_BIN_EXE_molt"), &executable).expect("launcher");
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
    let verify = |path: &std::path::Path, project_override: Option<&str>, override_python| {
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
    verify(&executable, None, true);
    verify(&executable, Some("explicit project"), true);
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
    fs::copy(python, &private_python).expect("install private interpreter binding");
    verify(&executable, None, false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let links = temporary.join("links");
        fs::create_dir(&links).expect("links");
        let link = links.join("molt");
        symlink(&executable, &link).expect("launcher symlink");
        verify(&link, None, false);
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
    fs::copy(env!("CARGO_BIN_EXE_molt"), &executable).expect("launcher");
    let interpreter = scripts.join(if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    });
    fs::copy(
        env!("CARGO_BIN_EXE_molt-launcher-python-probe"),
        &interpreter,
    )
    .expect("environment interpreter");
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
    fs::copy(env!("CARGO_BIN_EXE_molt"), &executable).expect("launcher");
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
    fs::copy(env!("CARGO_BIN_EXE_molt"), &executable).expect("launcher");
    fs::copy(
        env!("CARGO_BIN_EXE_molt-launcher-handoff-probe"),
        scripts.join("python3"),
    )
    .expect("compiler stand-in");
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
    run(&["build", "app.py", "--verbose"]);
    assert_eq!(starts(), "NoRecord\nNoRecord\n", "argv is keyed");
    fs::write(&output, b"tampered").expect("tamper");
    run(&["build", "app.py"]);
    assert_eq!(starts(), "NoRecord\nNoRecord\nOutputChanged\n");
    run(&["run", "app.py"]);
    assert_eq!(
        starts().lines().last(),
        Some("NoHandoff"),
        "only build checks a record, and an inherited handoff never passes"
    );
}
