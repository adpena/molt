//! Exercise the backend command before native code generation.
#![allow(clippy::disallowed_methods)]
#![cfg(all(feature = "native-backend", any(unix, windows)))]

#[path = "support/backend_child.rs"]
mod backend_child;
#[cfg(unix)]
#[path = "support/calling_program.rs"]
mod calling_program;

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Output, Stdio};

fn request(cwd: &Path, program: &str) -> Value {
    // A self-contained search root for negative command tests. These
    // modules form a real startup cycle without reading the host's Lib.
    let sdk = cwd.join("sdk");
    fs::create_dir_all(&sdk).unwrap();
    fs::write(sdk.join("builtins.py"), "import sys\n").unwrap();
    fs::write(sdk.join("sys.py"), "import builtins\n").unwrap();
    fs::write(sdk.join("_io.py"), "import sys\n").unwrap();
    fs::write(cwd.join("app.py"), program).unwrap();
    let object = cwd.join("hello.o");
    json!({
        "target_minor": 15, "version_micro": 2, "version_release": "final", "version_serial": 0,
        "store": cwd, "output": {"object": object},
        "filesystem": {
            "cwd": cwd, "selectors": [{"kind":"file","value":"app.py"}],
            "roots": [{"kind":"program","path":cwd},{"kind":"stdlib","path":sdk}], "search": [0,1],
            "aliases": [], "external_packages": [], "explicit_roots": [], "core_roots": [],
            "providers": [], "machinery_roots": [], "machinery_implementation": [],
            "native_source_packages": [], "native_support": [], "assessments": [],
            "canonical_imports": true, "diagnostic_authority": vec![0_u8; 32]
        }
    })
}

fn with_lib(mut request: Value) -> Value {
    let release = "3.15.2";
    let lib = Path::new(request["store"].as_str().unwrap()).join("Lib");
    fs::create_dir_all(&lib).unwrap();
    let fs = &mut request["filesystem"];
    fs["roots"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"upstream","path":lib}));
    fs["upstream_stdlib"] = json!({"release":release,"root":2});
    request
}

fn invoke(cmd: &mut std::process::Command, request: &Value) -> Output {
    let mut child = cmd
        .arg("--image")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &request).unwrap();
    child.wait_with_output().unwrap()
}

fn refuse(request: &Value) -> Output {
    let output = invoke(
        backend_child::backend_command(backend_child::backend_executable())
            .env_remove("MOLT_RUNTIME_CALLABLE_SYMBOLS")
            .env_remove("MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256"),
        request,
    );
    assert!(!output.status.success());
    // `rows` holds its path one level deeper than `object`.
    let mut path = &request["output"];
    while let Some(row) = path.as_object() {
        path = row.values().next().unwrap();
    }
    assert!(!Path::new(path.as_str().unwrap()).exists());
    output
}

fn report(request: &Value) -> Value {
    let output = refuse(request);
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "missing report: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[test]
fn startup_needs_pinned_lib_and_runtime_admission() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let req = request(&cwd, "print('hello')\n");
    assert!(String::from_utf8_lossy(&refuse(&req).stderr).contains("pinned upstream CPython Lib"));
    let mut ready = with_lib(req);
    for output in [
        json!({"object":cwd.join("hello.o")}),
        json!({"rows": {"source": cwd.join("hello.rows")}}),
    ] {
        ready["output"] = output;
        let reply = report(&ready);
        assert_eq!(reply["refusals"][0]["kind"], "runtime_entries", "{reply}");
        assert!(reply["registry_rows"].as_u64().unwrap() > 0);
    }
}

/// The exit status and the reply of one `--build`.
fn build(arguments: &[&str], request: &str) -> (Option<i32>, Value) {
    let mut child = backend_child::backend_command(backend_child::backend_executable())
        .arg("--build")
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A child that refuses its arguments does not read the request.
    let _ = child.stdin.take().unwrap().write_all(request.as_bytes());
    let output = child.wait_with_output().unwrap();
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    (output.status.code(), reply)
}

/// A caller of `--build` reads the status before the reply. Status 1 is a
/// refusal of the program, so no fault can have it.
#[test]
fn each_build_fault_has_a_reply_and_its_own_status() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path();
    let request = |toolchain: &Path| {
        json!({"toolchain": toolchain, "cwd": cwd, "store": cwd, "output": {"rows": {"source": cwd.join("rows")}}})
            .to_string()
    };
    for (arguments, request, stage) in [
        (&[][..], "{".to_owned(), "request"),
        (&[], r#"{"nosuch": 1}"#.to_owned(), "request"),
        (&["--nosuch"], String::new(), "request"),
        (&[], request(&cwd.join("none.json")), "toolchain"),
    ] {
        let (status, reply) = build(arguments, &request);
        assert_eq!(status, Some(2), "{reply}");
        assert_eq!(
            (&reply["status"], &reply["stage"]),
            (&json!("failed"), &json!(stage))
        );
    }
    let (status, reply) = build(&[], &request(Path::new("toolchain.json")));
    assert_eq!((status, &reply["status"]), (Some(2), &json!("failed")));
    let relative = json!({
        "kind": "relative_path", "detail": "toolchain.json",
        "text": "the build request has a relative path: toolchain.json",
    });
    assert_eq!(reply["faults"], json!([relative]));
}

/// The file, the place and the cause of each source reach the caller, and one
/// such source hides no other cause. A lost file of the pinned library is no
/// refusal of the program.
#[test]
fn a_source_that_gives_no_code_is_named_with_its_place() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let mut req = with_lib(request(&cwd, "import broken\nimport worse\n"));
    fs::write(cwd.join("broken.py"), "x = 1\nif x\n").unwrap();
    fs::write(cwd.join("worse.py"), "def f(:\n").unwrap();
    let reply = report(&req);
    let rows: Vec<_> = (reply["refusals"].as_array().unwrap().iter())
        .map(|row| {
            let detail = &row["detail"];
            let line = detail["codegen_refusal"]["lineno"].clone();
            (row["kind"].clone(), detail["path"].clone(), line)
        })
        .collect();
    for (name, line) in [("broken.py", 2), ("worse.py", 1)] {
        let row = (json!("source"), json!(cwd.join(name)), json!(line));
        assert!(rows.contains(&row), "{row:?} in {rows:?}");
    }
    fs::write(cwd.join("app.py"), "def f(:\n").unwrap();
    assert_eq!(report(&req)["refusals"][0]["kind"], "undiagnosed");
    fs::write(cwd.join("app.py"), "import colorsys\n").unwrap();
    req["output"] = json!({"rows": {"source": cwd.join("hello.rows")}});
    let lost = refuse(&req);
    let message = String::from_utf8_lossy(&lost.stderr);
    assert!(message.contains("no source of colorsys"), "{message}");
}

/// The manifest of an installed Molt pins each of its files, and the pinned Lib
/// has each frozen module. A file or a directory that breaks this is a fault of
/// the installation, and not of the program.
#[test]
fn a_changed_file_of_molt_itself_is_a_fault() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let mut req = with_lib(request(&cwd, ""));
    req["output"] = json!({"rows": {"source": cwd.join("hello.rows")}});
    let sdk = cwd.join("sdk");
    let member = |name: &str| {
        let digest: [u8; 32] = Sha256::digest(fs::read(sdk.join(name)).unwrap()).into();
        json!({"relative_path": name, "sha256": digest.to_vec()})
    };
    fs::write(sdk.join("gone.py"), "").unwrap();
    let members = ["_io.py", "builtins.py", "gone.py", "sys.py"].map(member);
    req["filesystem"]["stdlib_members"] = json!(members);
    fs::remove_file(sdk.join("gone.py")).unwrap();
    fs::create_dir(sdk.join("unlisted")).unwrap();
    let fault = |req: &Value, program: &str| {
        fs::write(cwd.join("app.py"), program).unwrap();
        String::from_utf8_lossy(&refuse(req).stderr).into_owned()
    };
    for (program, expected) in [
        ("import gone\n", "the toolchain has no source of gone"),
        (
            "import unlisted\n",
            "the toolchain gave no source of unlisted",
        ),
        (
            "import _frozen_importlib\n",
            "the toolchain has no source of _frozen_importlib",
        ),
    ] {
        let message = fault(&req, program);
        assert!(message.contains(expected), "{program}: {message}");
    }
    for row in req["filesystem"]["stdlib_members"].as_array_mut().unwrap() {
        row["sha256"] = json!(vec![0_u8; 32]);
    }
    let message = fault(&req, "print('hello')\n");
    assert!(
        message.contains("the toolchain gave no source of"),
        "{message}"
    );
}

/// What a row changes: a file below the directory, the receipt, or the request.
#[cfg(unix)]
type Change<'a> = &'a dyn Fn(&Path, &mut Value, &mut Value);

/// A request and its files. An equal request can build again.
#[cfg(unix)]
struct Scene {
    _held: Workspace,
    request: String,
}

#[cfg(unix)]
impl Scene {
    fn build(&self) -> (Option<i32>, Value) {
        build(&[], &self.request)
    }
}

/// One `--build` of a [`scene`].
#[cfg(unix)]
fn run(entry: Value, program: &str, lose: Change<'_>) -> (Option<i32>, Value) {
    scene(entry, program, lose).build()
}

/// A build of `program`, or of the module `entry`, with a toolchain of its own
/// that has no runtime.
#[cfg(unix)]
fn scene(entry: Value, program: &str, lose: Change<'_>) -> Scene {
    use sha2::{Digest, Sha256};
    let compiler = backend_child::backend_executable().canonicalize().unwrap();
    let content = fs::read(&compiler).unwrap();
    let sha256: String = (Sha256::digest(&content).iter())
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let held = Workspace(tempfile::tempdir().unwrap());
    let root = held.0.path().canonicalize().unwrap();
    let [cwd, lib, molt] = ["program", "Lib", "toolchain/molt"].map(|name| root.join(name));
    let sdk = molt.join("stdlib");
    for directory in [&cwd, &lib, &sdk] {
        fs::create_dir_all(directory).unwrap();
    }
    for (name, text) in [
        ("__init__.py", ""),
        ("_io.py", "import sys\n"),
        ("builtins.py", "import sys\n"),
        ("sys.py", "import builtins\n"),
    ] {
        fs::write(sdk.join(name), text).unwrap();
    }
    fs::write(molt.join("__init__.py"), "").unwrap();
    fs::write(cwd.join("app.py"), program).unwrap();
    fs::write(cwd.join("helper.py"), "x = 1\n").unwrap();
    fs::write(cwd.join("broken.py"), "if x\n").unwrap();
    let member = |name: &str, content: &[u8]| {
        let digest: [u8; 32] = Sha256::digest(content).into();
        json!({"relative_path": name, "sha256": digest.to_vec()})
    };
    let mut members: Vec<_> = ["__init__.py", "_io.py", "builtins.py", "sys.py"]
        .map(|name| member(name, &fs::read(sdk.join(name)).unwrap()))
        .into();
    // The installed Molt lost this file.
    members.push(member("gone.py", b""));
    let mut receipt = json!({
        "stdlib_profile": "auto", "library_store": null, "least_profiles": {},
        "compiler_generation": null, "record": null,
        "runtime": {"provide": {"ready": {}, "command": []}},
        "sdk": {"stdlib": sdk, "alias": "molt.stdlib", "members": members},
        "pythons": [{
            "minor": 15, "micro": 2, "release": "final", "serial": 0,
            "sys_platform": "linux", "upstream": lib,
            "search": {
                "stdlib_modules": ["_io", "builtins", "sys"],
                "extension_modules": [], "extension_suffixes": [],
                "toolchain_package": "molt", "guest_sources": [],
                "regression_package": "test", "regression_data": "test.tokenizedata",
                "use_checkout_tests": false,
            },
        }],
        "identity": {
            "selected_profiles": {
                "backend": "native", "target": "host", "guest_profile": "dev",
                "compiler_profile": "dev", "runtime_profile": "dev",
            },
            "compiler": {"path": compiler, "identity": {
                "entrypoint": compiler, "content_filename": compiler.file_name().unwrap().to_str(),
                "size": content.len(), "sha256": sha256,
            }},
        },
    });
    let toolchain = root.join("toolchain.json");
    let entry = match entry {
        Value::Null => json!({"script": cwd.join("app.py")}),
        module => json!({"module": module}),
    };
    let mut request = json!({
        "toolchain": toolchain, "cwd": cwd, "store": root.join("store"), "entry": entry,
        "project_root": null, "output": {"rows": {"source": root.join("rows")}},
    });
    lose(&root, &mut receipt, &mut request);
    fs::write(&toolchain, receipt.to_string()).unwrap();
    Scene {
        _held: held,
        request: request.to_string(),
    }
}

/// A runtime with every entry, which no row links.
#[cfg(unix)]
fn with_runtime(root: &Path, receipt: &mut Value) {
    use molt_ir::runtime_fn_generated::RuntimeFn;
    let path = root.join("callables");
    let names = || RuntimeFn::ALL.iter().map(|entry| entry.symbol());
    let other = |name: &&str| *name != RuntimeFn::RaiseRecursionError.symbol();
    let names_written: Vec<_> = names().filter(other).collect();
    let sha256 = calling_program::write_symbols(&path, &names_written);
    let least: serde_json::Map<_, _> = names()
        .map(|name| (name.to_owned(), json!("micro")))
        .collect();
    receipt["least_profiles"] = json!(least);
    let file = |content: Value| json!({"path": root.join("none"), "identity": content});
    let mut runtime = file(json!({"filename": "none", "size": 0, "sha256": ""}));
    runtime["runtime_features"] = json!([]);
    receipt["stdlib_profile"] = json!("micro");
    receipt["runtime"] = json!({"product": {
        "callables": {"path": path, "sha256": sha256},
        "link": {
            "command": [], "object": "", "executable": "", "reads": null, "tools": [],
            "sha256": "", "hides_source_lines": false,
        },
        "identity": {
            "target_triple": "", "runtime": runtime,
            "linker": file(json!({
                "entrypoint": "", "content_filename": "", "size": 0, "sha256": "",
            })),
        },
    }});
}

/// The files of one row. The host removes no closed directory, so each one is
/// opened again before the files go away.
#[cfg(unix)]
struct Workspace(tempfile::TempDir);

#[cfg(unix)]
impl Drop for Workspace {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        fn open(directory: &Path) {
            let _ = fs::set_permissions(directory, fs::Permissions::from_mode(0o700));
            for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    open(&entry.path());
                }
            }
        }
        open(self.0.path());
    }
}

/// Take each right of the host on a path away.
#[cfg(unix)]
fn close(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    let answer = if path.is_dir() {
        fs::read_dir(path).map(drop)
    } else {
        fs::read(path).map(drop)
    };
    assert!(answer.is_err(), "this user reads each file");
}

/// The owner of a search root decides the status. What the toolchain lost and
/// each file that the build cannot read is a fault, for an import as for an
/// entry. Only the content of a program is refused.
#[cfg(unix)]
#[test]
fn a_build_refuses_only_the_content_of_the_program() {
    let keep = |_: &Path, _: &mut Value, _: &mut Value| {};
    let remove = |name: &'static str| {
        move |root: &Path, _: &mut Value, _: &mut Value| {
            fs::remove_dir_all(root.join(name)).unwrap();
        }
    };
    let closed = |name: &'static str| {
        move |root: &Path, _: &mut Value, _: &mut Value| close(&root.join(name))
    };
    let unread = |owner: &str| json!({"gap": "unread", "detail": {"owner": owner}});
    let missing = json!({"gap": "missing"});
    let script = Value::Null;
    for (row, entry, program, lose, module, gap) in [
        (
            "a lost pinned Lib",
            &script,
            "import colorsys\n",
            &remove("Lib") as Change<'_>,
            Some("colorsys"),
            unread("toolchain"),
        ),
        (
            "a lost library of Molt",
            &script,
            "",
            &remove("toolchain/molt/stdlib"),
            None,
            unread("toolchain"),
        ),
        (
            "an unreadable file of Molt",
            &script,
            "import molt\n",
            &closed("toolchain/molt/__init__.py"),
            Some("molt"),
            unread("toolchain"),
        ),
        (
            "a lost file under the alias",
            &script,
            "import molt.stdlib.gone\n",
            &keep,
            Some("molt.stdlib.gone"),
            missing.clone(),
        ),
        (
            "an unreadable import",
            &script,
            "import helper\n",
            &closed("program/helper.py"),
            Some("helper"),
            unread("program"),
        ),
        (
            "an unreadable entry",
            &json!("helper"),
            "",
            &closed("program/helper.py"),
            Some("helper"),
            unread("program"),
        ),
    ] {
        let (status, reply) = run(entry.clone(), program, lose);
        assert_eq!(status, Some(2), "{row}: {reply}");
        assert_eq!(reply["stage"], "image", "{row}: {reply}");
        let refusals = reply["image"]["refusals"].as_array().unwrap();
        assert_eq!(refusals.len(), 1, "{row}: {reply}");
        assert_eq!(refusals[0]["kind"], "unsealed", "{row}: {reply}");
        let cause = &refusals[0]["detail"];
        assert_eq!(cause["cause"], "source", "{row}: {reply}");
        let found = &cause["detail"];
        if let Some(module) = module {
            assert_eq!(found["module"], module, "{row}: {reply}");
        }
        if gap == missing {
            let path = found["gap"]["detail"].as_str().unwrap();
            assert!(
                path.ends_with("toolchain/molt/stdlib/gone.py"),
                "{row}: {path}"
            );
        }
        assert_eq!(found["gap"]["gap"], gap["gap"], "{row}: {reply}");
        assert_eq!(
            found["gap"]["detail"]["owner"], gap["detail"]["owner"],
            "{row}: {reply}"
        );
    }
    // The place of the rows takes no file. That is a fault before the image.
    let taken = |root: &Path, _: &mut Value, _: &mut Value| {
        fs::create_dir(root.join("rows")).unwrap();
    };
    let (status, reply) = run(script.clone(), "", &taken);
    assert_eq!(status, Some(2), "{reply}");
    assert_eq!(reply["stage"], "sources", "{reply}");
    let error = reply["error"].as_str().unwrap();
    assert!(error.starts_with("no output can be made at "), "{reply}");
    let (status, reply) = run(script, "import broken\n", &keep);
    assert_eq!(status, Some(1), "{reply}");
    assert_eq!(reply["image"]["refusals"][0]["kind"], "source", "{reply}");
}

/// Each row takes one answer of the host away, or asks for what is not there. No
/// content of a program is the cause, so the status is 2 and the reply says what
/// is. The stages before the image name it in `faults`, and the image in its rows.
#[cfg(unix)]
#[test]
fn what_the_host_or_the_request_lacks_is_a_fault() {
    use std::os::unix::fs::symlink;
    let none = Value::Null;
    let toolchain = |root: &Path, receipt: &mut Value, name: &str, text: &str| {
        use sha2::{Digest, Sha256};
        fs::write(root.join("toolchain/molt/stdlib").join(name), text).unwrap();
        let digest: [u8; 32] = Sha256::digest(text).into();
        let row = json!({"relative_path": name, "sha256": digest.to_vec()});
        let members = receipt["sdk"]["members"].as_array_mut().unwrap();
        members.push(row);
        members.sort_by_key(|row| row["relative_path"].as_str().unwrap().to_owned());
    };
    let rows: &[(&str, Value, &str, Change<'_>, &str, &str)] = &[
        (
            "an unreadable pyproject.toml",
            none.clone(),
            "",
            &|root, _, request| {
                let file = root.join("program/pyproject.toml");
                fs::write(&file, "").unwrap();
                close(&file);
                request["project_root"] = json!(root.join("program"));
            },
            "sources:host",
            "pyproject.toml",
        ),
        (
            "an unreadable pyvenv.cfg",
            none.clone(),
            "",
            &|root, _, request| {
                let file = root.join("program/.venv/pyvenv.cfg");
                fs::create_dir(file.parent().unwrap()).unwrap();
                fs::write(&file, "").unwrap();
                close(&file);
                request["project_root"] = json!(root.join("program"));
            },
            "sources:host",
            "pyvenv.cfg",
        ),
        (
            "a module root behind an unreadable parent",
            none.clone(),
            "",
            &|root, _, request| {
                fs::create_dir_all(root.join("shut/more")).unwrap();
                close(&root.join("shut"));
                request["module_roots"] = json!([root.join("shut/more")]);
            },
            "sources:host",
            "shut/more",
        ),
        (
            "an unreadable module root",
            none.clone(),
            "import elsewhere\n",
            &|root, _, request| {
                fs::create_dir(root.join("shut")).unwrap();
                close(&root.join("shut"));
                request["module_roots"] = json!([root.join("shut")]);
            },
            "image:unsealed",
            "shut",
        ),
        (
            "an absent module root",
            none.clone(),
            "",
            &|root, _, request| request["module_roots"] = json!([root.join("nothing")]),
            "sources:missing_root",
            "nothing",
        ),
        (
            "a pinned Lib that is not installed",
            none.clone(),
            "",
            &|_, receipt, _| receipt["pythons"][0]["upstream"] = Value::Null,
            "sources:python_sources",
            "3.15.2",
        ),
        (
            "a capabilities file behind an unreadable parent",
            none.clone(),
            "",
            &|root, _, request| {
                fs::create_dir(root.join("shut")).unwrap();
                fs::write(root.join("shut/fs.toml"), "").unwrap();
                close(&root.join("shut"));
                request["capabilities"] = json!(root.join("shut/fs.toml"));
            },
            "sources:host",
            "shut/fs.toml",
        ),
        (
            "a directory as the capabilities file",
            none.clone(),
            "",
            &|root, _, request| request["capabilities"] = json!(root.join("program")),
            "sources:host",
            "regular file",
        ),
        (
            "a capabilities file that names itself",
            none.clone(),
            "",
            &|root, _, request| {
                symlink("fs.toml", root.join("fs.toml")).unwrap();
                request["capabilities"] = json!(root.join("fs.toml"));
            },
            "sources:host",
            "fs.toml",
        ),
        (
            "an absent capabilities file",
            none.clone(),
            "",
            &|root, _, request| request["capabilities"] = json!(root.join("fs.toml")),
            "sources:missing_root",
            "fs.toml",
        ),
        (
            "a directory as the script",
            none.clone(),
            "",
            &|root, _, request| request["entry"] = json!({"script": root.join("program")}),
            "sources:entry_directory",
            "program",
        ),
        #[cfg(target_os = "linux")]
        (
            "a script whose real name is no text",
            none.clone(),
            "",
            &|root, receipt, _| {
                use std::os::unix::ffi::OsStrExt;
                with_runtime(root, receipt);
                let program = root.join("program");
                let name = std::ffi::OsStr::from_bytes(b"real\xff.py");
                fs::rename(program.join("app.py"), program.join(name)).unwrap();
                symlink(name, program.join("app.py")).unwrap();
            },
            "image:unsealed",
            "is not text",
        ),
        (
            "a store of the library that the host refuses",
            none.clone(),
            "",
            &|root, receipt, request| {
                fs::create_dir(root.join("shut")).unwrap();
                close(&root.join("shut"));
                receipt["library_store"] = json!(root.join("shut/library"));
                request["output"] = json!({"executable": root.join("made")});
            },
            "toolchain:",
            "",
        ),
        (
            "a module in an unreadable directory",
            json!("shut.tool"),
            "",
            &|root, _, _| {
                fs::create_dir(root.join("program/shut")).unwrap();
                close(&root.join("program/shut"));
            },
            "image:unsealed",
            "program/shut",
        ),
        (
            "a module that is a link to itself",
            json!("loop"),
            "",
            &|root, _, _| symlink("loop.py", root.join("program/loop.py")).unwrap(),
            "image:unsealed",
            "loop.py",
        ),
        (
            "an entry that Molt lost",
            json!("molt.stdlib.gone"),
            "",
            &|_, _, _| {},
            "image:unsealed",
            "toolchain/molt/stdlib/gone.py",
        ),
        (
            "a package of the pinned Lib that lost its __main__",
            json!("json"),
            "",
            &|root, _, _| {
                fs::create_dir(root.join("Lib/json")).unwrap();
                fs::write(root.join("Lib/json/__init__.py"), "").unwrap();
            },
            "image:unsealed",
            "json.__main__",
        ),
        (
            "an entry of Molt that the parser refuses",
            json!("molt.stdlib.bad"),
            "",
            &|root, receipt, _| toolchain(root, receipt, "bad.py", "if x\n"),
            "image:pinned_source",
            "bad.py",
        ),
    ];
    for (row, entry, program, change, cause, text) in rows {
        let (status, reply) = run(entry.clone(), program, change);
        assert_eq!(status, Some(2), "{row}: {reply}");
        assert_eq!(reply["status"], "failed", "{row}: {reply}");
        let (stage, kind) = cause.split_once(':').unwrap();
        assert_eq!(reply["stage"], stage, "{row}: {reply}");
        let causes = match stage {
            "image" => &reply["image"]["refusals"],
            _ => &reply["faults"],
        };
        let kinds: Vec<_> = (causes.as_array().into_iter().flatten())
            .map(|cause| cause["kind"].as_str().unwrap())
            .collect();
        let expected: &[&str] = if kind.is_empty() { &[] } else { &[kind] };
        assert_eq!(kinds, expected, "{row}: {reply}");
        let told = match kind {
            "" => &reply["error"],
            _ => &causes[0]["text"],
        };
        assert!(told.as_str().unwrap().contains(text), "{row}: {reply}");
    }
}

/// CPython has the program's directory first on `sys.path`, so a file there is
/// the whole of `json`, and no `json.__main__` or `json.tool` of the library is
/// below it. A module that is nowhere is the program's own error.
#[cfg(unix)]
#[test]
fn a_module_of_the_program_hides_that_of_the_library() {
    for (entry, status, kind) in [
        ("json", 0, None),
        ("json.tool", 1, Some("entry_module")),
        ("nosuch", 1, Some("entry_module")),
    ] {
        let (found, reply) = run(json!(entry), "", &|root, receipt, _| {
            with_runtime(root, receipt);
            fs::write(root.join("program/json.py"), "x = 1\n").unwrap();
            fs::create_dir(root.join("Lib/json")).unwrap();
            for name in ["__init__.py", "__main__.py", "tool.py"] {
                fs::write(root.join("Lib/json").join(name), "").unwrap();
            }
        });
        assert_eq!(found, Some(status), "{entry}: {reply}");
        assert_eq!(
            reply["image"]["refusals"][0]["kind"].as_str(),
            kind,
            "{entry}: {reply}"
        );
    }
}

/// One path has one answer in the record of a build, also if two stages ask for
/// it. Else no record is written, and each build does all its work again.
#[cfg(unix)]
#[test]
fn an_equal_build_does_no_work() {
    let script: Change<'_> = &|root, receipt, _| with_runtime(root, receipt);
    let project: Change<'_> = &|root, receipt, request| {
        with_runtime(root, receipt);
        let program = root.join("program");
        fs::write(program.join("pyproject.toml"), "").unwrap();
        fs::create_dir(program.join("src")).unwrap();
        fs::write(program.join("src/part.py"), "import helper\n").unwrap();
        request["project_root"] = json!(program);
    };
    for (entry, change) in [(Value::Null, script), (json!("part"), project)] {
        let scene = scene(entry.clone(), "import helper\n", change);
        let (status, first) = scene.build();
        assert_eq!(status, Some(0), "{entry}: {first}");
        assert_eq!(first["kept"], "written", "{entry}: {first}");
        let (status, second) = scene.build();
        assert_eq!(status, Some(0), "{entry}: {second}");
        assert_eq!(second["reuse"], "hit", "{entry}: {second}");
    }
}

/// Two programs, one library: the first build makes it, and the second takes it
/// from the store. The reply says which, so a caller needs no clock.
#[cfg(unix)]
#[test]
fn a_reply_says_if_the_build_made_its_library() {
    let scene = scene(Value::Null, "import helper\n", &|root, receipt, request| {
        with_runtime(root, receipt);
        // The library starts at `os`. The pinned Lib admits only the file of
        // CPython, so this one is of the SDK.
        let text = "x = 1\n";
        fs::write(root.join("toolchain/molt/stdlib/os.py"), text).unwrap();
        let sha256: [u8; 32] = <sha2::Sha256 as sha2::Digest>::digest(text).into();
        let member = json!({"relative_path": "os.py", "sha256": sha256.to_vec()});
        receipt["sdk"]["members"]
            .as_array_mut()
            .unwrap()
            .push(member);
        receipt["pythons"][0]["search"]["stdlib_modules"] = json!(["_io", "builtins", "os", "sys"]);
        receipt["library_store"] = json!(root.join("libraries"));
        let link = &mut receipt["runtime"]["product"]["link"];
        link["command"] = json!([
            "/bin/sh",
            "-c",
            "echo > \"$0\"",
            "the program",
            "the object"
        ]);
        link["object"] = json!("the object");
        link["executable"] = json!("the program");
        request["output"] = json!({"executable": root.join("made")});
    });
    let request: Value = serde_json::from_str(&scene.request).unwrap();
    let program = Path::new(request["cwd"].as_str().unwrap()).join("app.py");
    for (text, outcome) in [("import helper\n", "made"), ("x = 2\n", "found")] {
        fs::write(&program, text).unwrap();
        let (status, reply) = scene.build();
        assert_eq!(status, Some(0), "{reply}");
        assert_eq!(reply["image"]["library"]["outcome"], outcome, "{reply}");
    }
}

/// The step of the runtime starts after the build has read the program.
#[cfg(unix)]
#[test]
fn a_file_that_changes_during_its_build_is_a_fault() {
    let (status, reply) = run(Value::Null, "import helper\n", &|root, receipt, _| {
        with_runtime(root, receipt);
        let provided = root.join("provided.json");
        fs::write(&provided, receipt.to_string()).unwrap();
        let script = r#"echo 'x = 2' > "$0" && cp "$1" "$5""#;
        let helper = root.join("program/helper.py");
        receipt["stdlib_profile"] = json!("auto");
        receipt["runtime"] = json!({"provide": {
            "ready": {}, "command": ["/bin/sh", "-c", script, helper, provided],
        }});
    });
    assert_eq!(status, Some(2), "{reply}");
    assert_eq!(reply["stage"], "image", "{reply}");
    assert_eq!(reply["image"]["refusals"][0]["kind"], "changed", "{reply}");
}

/// The step of the toolchain reads only the status of `--library`.
#[cfg(unix)]
#[test]
fn the_library_process_has_the_statuses_of_a_build() {
    let library = |request: &str| {
        let mut child = backend_child::backend_command(backend_child::backend_executable())
            .arg("--library")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(request.as_bytes());
        let output = child.wait_with_output().unwrap();
        assert!(!output.stderr.is_empty());
        output.status.code()
    };
    assert_eq!(library("{"), Some(2));
    run(Value::Null, "", &|root, receipt, _| {
        fs::create_dir(root.join("shut")).unwrap();
        close(&root.join("shut"));
        let step = json!({
            "identity": receipt["identity"], "compiler_generation": null,
            "python": receipt["pythons"][0], "sdk": receipt["sdk"],
            "library_store": root.join("shut/library"),
        });
        assert_eq!(library(&step.to_string()), Some(2));
    });
}

#[test]
fn image_admits_only_dormant_native_support() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let mut req = with_lib(request(&cwd, "print(42)\n"));
    let support = cwd.join("helper.py");
    let pin = json!({"module":"helper", "path":support, "digest":vec![1_u8;32],
        "artifact":vec![2_u8;32], "exports":["public"]});
    req["filesystem"]["native_source_packages"] = json!(["helper"]);
    req["filesystem"]["native_support"] = json!([pin]);
    req["filesystem"]["providers"] = json!([{"name":"native_ext", "kind":"native_artifact",
        "sha256":vec![2_u8;32], "python_exports":[], "runtime_imports":[]}]);
    let mut conflict = pin.clone();
    conflict["digest"] = json!(vec![3_u8; 32]);
    let mut bad = req.clone();
    bad["filesystem"]["native_support"] = json!([pin, conflict]);
    assert!(String::from_utf8_lossy(&refuse(&bad).stderr).contains("two manifest pins"));
    // The unused source need not exist. Both consumers reach the ordinary
    // runtime-entry gate without providing the native artifact.
    for output in [
        json!({"object":cwd.join("hello.o")}),
        json!({"rows": {"source": cwd.join("hello.rows")}}),
    ] {
        req["output"] = output;
        assert_eq!(report(&req)["refusals"][0]["kind"], "runtime_entries");
    }
    let check = |req: &Value, expected: &str| {
        let output = refuse(req);
        let reply = format!(
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(reply.contains(expected), "{reply}");
    };
    fs::write(cwd.join("app.py"), "import native_ext\n").unwrap();
    check(&req, r#"{"module":"native_ext","gap":{"gap":"no_source"}}"#);
    fs::write(cwd.join("app.py"), "import helper\n").unwrap();
    check(
        &req,
        r#"{"module":"helper","gap":{"gap":"native_support"}}"#,
    );
    fs::create_dir(cwd.join("helper")).unwrap();
    check(
        &req,
        r#"{"module":"helper","gap":{"gap":"native_support"}}"#,
    );
    fs::write(&support, "value = 1\n").unwrap();
    req["filesystem"]["selectors"] = json!([{"kind":"file","value":"helper.py"}]);
    // One cause has one form, for an import and for an entry.
    check(
        &req,
        r#"{"module":"helper","gap":{"gap":"native_support"}}"#,
    );
}

#[test]
fn script_imports_identify_the_running_module_before_lowering() {
    for statement in ["__import__(__name__)", "import __main__", "import app"] {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        let reply = report(&with_lib(request(&cwd, statement)));
        let kind = if statement == "import app" {
            "entry_imported"
        } else {
            assert_eq!(reply["absent"], 0, "{reply}");
            "runtime_entries"
        };
        assert_eq!(reply["refusals"][0]["kind"], kind, "{statement}: {reply}");
    }
}

#[test]
fn a_request_with_an_import_trace_gives_the_refusals_of_one_without() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    fs::write(cwd.join("helper.py"), "x = 1\nyield x\n").unwrap();
    let mut input = with_lib(request(&cwd, "import helper\n"));
    let summary = report(&input);
    input["trace_imports"] = json!(true);
    input["output"] = json!({"rows": {"source": cwd.join("refused.rows")}});
    let reply = report(&input);
    assert_eq!(summary["refusals"], reply["refusals"]);
    let refusals = reply["refusals"].as_array().unwrap();
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert_eq!(refusals[0]["kind"], "lowering");
    assert_eq!(refusals[0]["detail"]["module"], "helper");
    assert_eq!(refusals[0]["detail"]["sites"][0]["site"]["line"], 2);
    assert_eq!(reply["source_attempts"], 5);
    assert_eq!(reply["registry_rows"], 0);
    let mut rows = reply["unlistable"].as_array().unwrap().clone();
    for (cause, key) in [
        ("native", "native_import_sites"),
        ("open", "open_import_sites"),
    ] {
        let count = rows.iter().filter(|row| row["cause"] == cause).count();
        assert_eq!(summary[key], count);
    }
    rows.retain(|row| row["cause"] != "native" && row["cause"] != "open");
    assert_eq!(summary["unlistable"], json!(rows));
}

#[test]
fn module_entry_cannot_skip_parent_initialization() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let mut req = with_lib(request(&cwd, "print('child')\n"));
    fs::create_dir(cwd.join("pkg")).unwrap();
    fs::write(cwd.join("pkg/__init__.py"), "print('parent')\n").unwrap();
    fs::write(cwd.join("pkg/child.py"), "print('child')\n").unwrap();
    let mut run = |module: &str| {
        req["filesystem"]["selectors"] = json!([{"kind":"module","value":module}]);
        let reply = report(&req);
        assert_eq!(reply["refusals"][0]["kind"], "runtime_entries", "{reply}");
        ["modules", "registry_rows", "source_attempts"].map(|count| reply[count].as_u64().unwrap())
    };
    // The same source in a package brings the package, which has a body to run.
    let top = run("app");
    assert_eq!(run("pkg.child"), top.map(|count| count + 1));
}

/// `-m` runs the module as `__main__`, and a second row describes the module
/// that the import system found. A script has no such row. The unit tests of
/// the image builder check that the first row names the second.
#[test]
fn a_module_selector_adds_one_row() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let mut req = with_lib(request(&cwd, "print('ran')\n"));
    let script = report(&req);
    req["filesystem"]["selectors"] = json!([{"kind":"module","value":"app"}]);
    let module = report(&req);
    // The registry was packed before this refusal, so each row has its target.
    for reply in [&script, &module] {
        assert_eq!(reply["refusals"][0]["kind"], "runtime_entries", "{reply}");
    }
    assert_eq!(module["modules"], script["modules"]);
    assert_eq!(
        module["registry_rows"].as_u64().unwrap(),
        script["registry_rows"].as_u64().unwrap() + 1
    );
}

#[test]
fn external_source_needs_an_import_of_the_entry_or_its_package() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let outside = external.path().canonicalize().unwrap();
    fs::write(cwd.join("local.py"), "import third_party\n").unwrap();
    fs::write(outside.join("third_party.py"), "value = 7\n").unwrap();
    for (program, direct) in [
        ("import local, third_party\n", true),
        ("import third_party, local\n", true),
        ("import local\n", false),
    ] {
        let mut req = with_lib(request(&cwd, program));
        let fs = &mut req["filesystem"];
        fs["roots"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":"external","path":outside}));
        fs["search"] = json!([0, 3, 1]);
        if !direct {
            let denied = report(&req);
            assert_eq!(
                denied["refusals"][0],
                json!({"kind": "unadmitted_package", "detail": {
                    "importer": "local", "imported": "third_party",
                    "external_packages": "third_party",
                }, "text": "local imports third_party, third-party code that nothing admits: \
                    name third_party in MOLT_EXTERNAL_STATIC_PACKAGES"})
            );
            req["filesystem"]["external_packages"] = json!(["third_party"]);
        }
        let admitted = report(&req);
        assert_eq!(
            admitted["refusals"][0]["kind"], "runtime_entries",
            "{}",
            admitted["refusals"]
        );
    }
}

#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
#[test]
fn stored_bodies_give_the_object_of_a_fresh_build() {
    use molt_ir::runtime_fn_generated::RuntimeFn;
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let req = with_lib(request(&cwd, "import helper\nprint(helper.x)\n"));
    let helper = cwd.join("helper.py");
    fs::write(&helper, "x=42\n").unwrap();
    let symbols = cwd.join("symbols");
    let digest = calling_program::write_symbols(
        &symbols,
        &RuntimeFn::ALL
            .iter()
            .filter(|&&f| f != RuntimeFn::RaiseRecursionError)
            .map(|f| f.symbol())
            .collect::<Vec<_>>(),
    );
    enum Mode {
        Managed,
        NoCapacity,
        Fresh,
    }
    let run = |request: &Value, name: &str, mode: Mode, ok: bool| {
        let mut request = request.clone();
        let path = cwd.join(name);
        request["output"]["object"] = json!(path);
        let mut cmd = backend_child::backend_command(backend_child::backend_executable());
        // Compare the ordered parallel fold against the serial owner.
        cmd.env(
            "RAYON_NUM_THREADS",
            if matches!(mode, Mode::Managed) {
                "2"
            } else {
                "1"
            },
        );
        if !matches!(mode, Mode::Fresh) {
            cmd.env("MOLT_CACHE", cwd.join("cache"));
        }
        if matches!(mode, Mode::NoCapacity) {
            cmd.env("MOLT_BACKEND_TIR_CACHE_MAX_ENTRIES", "0");
        }
        let result = invoke(
            cmd.env("MOLT_RUNTIME_CALLABLE_SYMBOLS", &symbols)
                .env("MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256", &digest),
            &request,
        );
        assert_eq!(
            result.status.success(),
            ok,
            "{} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(path.exists(), ok);
        let row: Value = serde_json::from_slice(&result.stdout).unwrap();
        (row, fs::read(path).ok())
    };
    let (_, uncached) = run(&req, "full.o", Mode::NoCapacity, true);
    let (cold, bytes) = run(&req, "cold.o", Mode::Managed, true);
    assert_eq!(uncached, bytes);
    let (warm, stored) = run(&req, "warm.o", Mode::Managed, true);
    assert_eq!(bytes, stored);
    for field in [
        "late_tir",
        "source_attempts",
        "functions",
        "registry_rows",
        "code_slots",
        "operations",
    ] {
        assert_eq!(cold[field], warm[field], "{field}");
    }
    for row in [&cold, &warm] {
        assert_eq!(row["codegen"]["kind"], "in-process");
    }
    assert_eq!(cold["source_attempts"], 5);
    let mut invalid = req.clone();
    invalid["store"] = json!("relative");
    let message = refuse(&invalid).stderr;
    let message = String::from_utf8_lossy(&message);
    assert!(
        message.contains("store is an absolute directory"),
        "{message}"
    );
    fs::write(&helper, "x=47\n").unwrap();
    let (_, edited) = run(&req, "edited.o", Mode::Managed, true);
    assert_ne!(bytes, edited);
    let (_, forced) = run(&req, "forced.o", Mode::Fresh, true);
    assert_eq!(edited, forced);
    // A program that does not lower never configures a backend.
    fs::write(cwd.join("app.py"), "yield 3\n").unwrap();
    let mut cmd = backend_child::backend_command(backend_child::backend_executable());
    let result = invoke(
        cmd.env("MOLT_CACHE", cwd.join("cache"))
            .env("MOLT_RUNTIME_CALLABLE_SYMBOLS", &symbols)
            .env("MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256", &digest)
            .env("MOLT_BACKEND_OPT_LEVEL", "invalid"),
        &req,
    );
    assert!(!result.status.success());
    assert!(!cwd.join("hello.o").exists());
    let row: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(row["refusals"][0]["kind"], "lowering");
    fs::write(cwd.join("app.py"), "import helper\nprint(helper.x)\n").unwrap();
    let manifest = fs::read(&symbols).unwrap();
    fs::write(&symbols, "changed").unwrap();
    assert_eq!(
        run(&req, "stale.o", Mode::Managed, false).0["refusals"][0]["kind"],
        "runtime_entries"
    );

    // Use the same fixture, byte oracles and warm store across process lifetimes.
    let mut cmd = backend_child::backend_command(backend_child::backend_executable());
    cmd.args(["--image", "--stdio"])
        .env("MOLT_CACHE", cwd.join("cache"))
        .env("MOLT_RUNTIME_CALLABLE_SYMBOLS", &symbols)
        .env("MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256", &digest);
    check_image_session(
        &mut cmd,
        &req,
        &cwd,
        &symbols,
        &manifest,
        &bytes.unwrap(),
        &edited.unwrap(),
    );
}

#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
fn check_image_session(
    cmd: &mut std::process::Command,
    request: &Value,
    cwd: &Path,
    symbols: &Path,
    manifest: &[u8],
    original: &[u8],
    edited: &[u8],
) {
    use std::io::{BufRead, BufReader, Write};
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut send = |frame: &Value| {
        writeln!(stdin, "{frame}").unwrap();
        let mut answer = String::new();
        stdout.read_line(&mut answer).unwrap();
        serde_json::from_str::<Value>(&answer).unwrap()
    };
    let object = cwd.join("hello.o");
    assert_eq!(
        send(request)["report"]["refusals"][0]["kind"],
        "runtime_entries"
    );
    assert!(!object.exists());
    fs::write(symbols, manifest).unwrap();
    fs::write(cwd.join("helper.py"), "import app\n").unwrap();
    let blocked = send(request);
    assert_eq!(blocked["status"], "failed");
    let report = &blocked["report"];
    assert_eq!(report["refusals"][0]["kind"], "entry_imported");
    assert_eq!(report["source_attempts"], 5);
    for field in [
        "entries_us",
        "program_us",
        "runtime_entries",
        "registry_rows",
    ] {
        assert_eq!(report[field], 0, "{field}: {report}");
    }
    assert!(!object.exists());
    fs::write(cwd.join("helper.py"), "x=47\n").unwrap();
    let built = send(request);
    assert_eq!(built["status"], "published", "{built}");
    assert_eq!(fs::read(&object).unwrap(), edited);
    fs::write(cwd.join("helper.py"), "x=42\n").unwrap();
    assert_eq!(
        send(request)["status"],
        "failed",
        "must not overwrite a previous output"
    );
    assert_eq!(fs::read(&object).unwrap(), edited);
    fs::remove_file(&object).unwrap();
    fs::remove_file(symbols).unwrap();
    assert_eq!(
        send(request)["report"]["refusals"][0]["kind"],
        "runtime_entries"
    );
    assert!(!object.exists());
    fs::write(symbols, manifest).unwrap();
    assert_eq!(send(&json!({}))["status"], "failed");
    assert_eq!(send(request)["status"], "published");
    assert_eq!(fs::read(&object).unwrap(), original);
    fs::remove_file(&object).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());

    // Even a syntactically complete request needs its delimiter.
    let mut child = cmd.spawn().unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), request).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty() && !object.exists());
}
