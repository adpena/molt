//! How `molt` reaches Python (design 5.1): a release bundle runs its embedded
//! bootstrap; an environment runs the interpreter beside the launcher. A
//! `build` checks its record first and starts no Python on a hit (5.6); a miss
//! execs Python with the handoff (5.7).

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::time::{Duration, SystemTime};

#[cfg(unix)]
use serde_bytes::{ByteArray, ByteBuf};

#[cfg(unix)]
use crate::key::{host_identity, request_key};
#[cfg(unix)]
use crate::record::{Verdict, check};
#[cfg(unix)]
use crate::root::{RootInputs, compile_cache, record_path};
use crate::schema_generated::LaunchMode;
#[cfg(unix)]
use crate::schema_generated::{Handoff, SCHEMA_DIGEST};
#[cfg(unix)]
use crate::selection_generated::USE_RESOLUTION_NS;

/// The variable that carries the handoff to the final compiler process.
pub const HANDOFF_VARIABLE: &str = "MOLT_BUILD_RECORD_HANDOFF";

// The release source is the only authored bootstrap. Embedding it avoids a
// second, mutable executable copy under lib/molt in the installed bundle.
const BOOTSTRAP: &str = include_str!("../../../packaging/bootstrap.py");

// The release bundle's signed source manifest: its presence beside `bin/`
// marks a bundle layout (packaging/bootstrap.py reads the same file).
const BUNDLE_MANIFEST: [&str; 2] = ["source", "release-compiler-source.json"];

/// Where the launcher sits.
pub enum Layout {
    /// A release bundle or package-manager install: run the embedded bootstrap.
    Bundle { root: PathBuf },
    /// A Python environment's scripts directory (venv, conda, a system
    /// install): run that environment's own interpreter, never `PYTHON`.
    Environment { python: PathBuf },
}

/// Detect the layout from the executable's canonical path.
pub fn layout() -> io::Result<Layout> {
    // Winget and Homebrew expose a symlink outside the immutable bundle. The
    // executable's canonical path, not argv[0] or the shell cwd, owns layout.
    let executable = dunce::canonicalize(env::current_exe()?)?;
    let scripts = executable
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid Molt launcher path"))?;
    if let Some(root) = scripts.parent()
        && root
            .join(BUNDLE_MANIFEST[0])
            .join(BUNDLE_MANIFEST[1])
            .is_file()
    {
        return Ok(Layout::Bundle {
            root: root.to_path_buf(),
        });
    }
    // An environment installs scripts beside its interpreter (POSIX `bin/`,
    // Windows venv `Scripts\`); a Windows system install keeps `python.exe`
    // one level up from `Scripts\`.
    #[cfg(unix)]
    let candidates = [scripts.join("python3"), scripts.join("python")];
    #[cfg(windows)]
    let candidates = [
        scripts.join("python.exe"),
        scripts.parent().map_or_else(
            || scripts.join("python.exe"),
            |parent| parent.join("python.exe"),
        ),
    ];
    for python in candidates {
        if python.is_file() {
            return Ok(Layout::Environment { python });
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!(
            "unrecognized install layout: {} is neither in a release bundle \
             (no {}/{}) nor beside a Python interpreter; install Molt into a \
             virtual environment",
            executable.display(),
            BUNDLE_MANIFEST[0],
            BUNDLE_MANIFEST[1],
        ),
    ))
}

/// The interpreter a launch execs, as selected (the keyed form).
pub struct Interpreter {
    pub program: OsString,
    /// Windows `py -3`: `py.ini` and `PY_PYTHON` choose the interpreter
    /// unseen, so that route keys and records nothing.
    pub py_launcher: bool,
}

#[cfg(unix)]
fn search_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    env::split_paths(&env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

fn bundle_interpreter(root: &Path) -> io::Result<Interpreter> {
    if let Some(python) = env::var_os("PYTHON").filter(|value| !value.is_empty()) {
        return Ok(Interpreter {
            program: python,
            py_launcher: false,
        });
    }
    // Package managers bind their exact interpreter without a wrapper.
    // Presence is checked without following the link, so a broken binding
    // fails loudly.
    let private_python = root.join("libexec").join(if cfg!(windows) {
        "python.exe"
    } else {
        "python"
    });
    match private_python.symlink_metadata() {
        Ok(_) => {
            return Ok(Interpreter {
                program: private_python.into_os_string(),
                py_launcher: false,
            });
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    {
        ["python3", "python"]
            .into_iter()
            .find_map(search_path)
            .map(|python| Interpreter {
                program: python.into_os_string(),
                py_launcher: false,
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Python 3.12+ not found"))
    }
    // Windows resolves `py` and `python` at spawn; `py -3` keys nothing.
    #[cfg(windows)]
    {
        Ok(Interpreter {
            program: OsString::from("py"),
            py_launcher: true,
        })
    }
}

#[cfg(unix)]
/// The editable install's project, from its PEP 610 `direct_url.json`: the
/// checkout the running compiler comes from (`default_paths._compiler_checkout`).
fn compiler_checkout(python: &Path) -> Option<PathBuf> {
    let prefix = python.parent()?.parent()?;
    for library in fs::read_dir(prefix.join("lib"))
        .ok()?
        .filter_map(Result::ok)
    {
        let site = library.path().join("site-packages");
        let Ok(entries) = fs::read_dir(&site) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name();
            let name = name.as_bytes();
            if !(name.starts_with(b"molt-") && name.ends_with(b".dist-info")) {
                continue;
            }
            let bytes = fs::read(entry.path().join("direct_url.json")).ok()?;
            let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
            let editable = value.get("dir_info")?.get("editable")?.as_bool()?;
            let url = value.get("url")?.as_str()?.strip_prefix("file://")?;
            return editable.then(|| PathBuf::from(url));
        }
    }
    None
}

#[cfg(unix)]
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(unix)]
/// Renew the environment's use stamp as `_record_checkout_state_use` does:
/// at most once per resolution, never creating it.
fn touch_use_stamp(stamp: &Path) {
    let Ok(metadata) = fs::metadata(stamp) else {
        return;
    };
    let stale = metadata
        .modified()
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age >= Duration::from_nanos(USE_RESOLUTION_NS));
    if stale && let Ok(file) = fs::OpenOptions::new().write(true).open(stamp) {
        let _ = file.set_modified(SystemTime::now());
    }
}

enum RecordMiss {
    Unrequested,
    #[cfg(unix)]
    Handoff(String),
    Uncovered(&'static str),
}

impl RecordMiss {
    fn into_handoff(self, args: &[OsString]) -> Option<String> {
        match self {
            #[cfg(unix)]
            Self::Handoff(encoded) => Some(encoded),
            Self::Uncovered(reason) => {
                if args.iter().any(|argument| argument == "--verbose") {
                    let _ = writeln!(io::stderr().lock(), "Build record not used: {reason}");
                }
                None
            }
            Self::Unrequested => None,
        }
    }
}

/// The record decision for `build`: exit on a hit or pass the miss to Python.
#[cfg(unix)]
fn check_record(
    args: &[OsString],
    mode: LaunchMode,
    interpreter: &Interpreter,
    compiler: Option<&Path>,
) -> Result<i32, RecordMiss> {
    if args.first().is_none_or(|argument| argument != "build") {
        return Err(RecordMiss::Unrequested);
    }
    if !interpreter.program.as_bytes().contains(&b'/') {
        return Err(RecordMiss::Uncovered(
            "the interpreter override is a command name; use its path to enable build records",
        ));
    }
    let cwd = env::current_dir()
        .map_err(|_| RecordMiss::Uncovered("the working directory could not be resolved"))?;
    let environment: Vec<(OsString, OsString)> = env::vars_os().collect();
    let key = request_key(
        args,
        &cwd,
        &environment,
        mode,
        &interpreter.program,
        host_identity(),
    )
    .ok_or(RecordMiss::Uncovered(
        "the invocation key could not be encoded",
    ))?;
    let inputs = RootInputs {
        environment: &environment,
        cwd: &cwd,
        compiler_checkout: compiler,
    };
    let cache = compile_cache(&inputs).ok_or(RecordMiss::Uncovered(
        "the compile-cache path could not be resolved",
    ))?;
    let record = record_path(&cache, &key);
    let miss = match check(&record, &key, &cwd) {
        Verdict::Hit(hit) => {
            if !hit.quiet {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(
                    stderr,
                    "Successfully built {} (inputs unchanged)",
                    hit.consumer.display()
                );
            }
            if let Some(stamp) = &hit.use_stamp {
                touch_use_stamp(stamp);
            }
            return Ok(0);
        }
        Verdict::Miss(miss) => miss,
    };
    let handoff = Handoff {
        schema_digest: ByteArray::new(SCHEMA_DIGEST),
        key: ByteArray::new(key),
        record_path: ByteBuf::from(record.as_os_str().as_bytes().to_vec()),
        miss: miss.kind,
        miss_detail: ByteBuf::from(
            miss.path
                .map(|path| path.as_os_str().as_bytes().to_vec())
                .unwrap_or_default(),
        ),
    };
    let encoded = rmp_serde::to_vec(&handoff)
        .map_err(|_| RecordMiss::Uncovered("the build-record handoff could not be encoded"))?;
    Err(RecordMiss::Handoff(hex(&encoded)))
}

/// Windows keys and records nothing yet: no stat token or realpath port.
#[cfg(windows)]
fn check_record(
    args: &[OsString],
    _mode: LaunchMode,
    _interpreter: &Interpreter,
    _compiler: Option<&Path>,
) -> Result<i32, RecordMiss> {
    if args.first().is_some_and(|argument| argument == "build") {
        Err(RecordMiss::Uncovered(
            "Windows stat and realpath checks are pending (HF-1040)",
        ))
    } else {
        Err(RecordMiss::Unrequested)
    }
}

fn exec(mut command: Command, handoff: Option<String>) -> io::Result<i32> {
    command.env_remove(HANDOFF_VARIABLE);
    if let Some(handoff) = handoff {
        command.env(HANDOFF_VARIABLE, handoff);
    }
    #[cfg(unix)]
    {
        Err(command.exec())
    }
    #[cfg(windows)]
    {
        Ok(command.status()?.code().unwrap_or(1))
    }
}

/// Run one `molt` command.
pub fn run(args: Vec<OsString>) -> io::Result<i32> {
    match layout()? {
        Layout::Environment { python } => {
            let interpreter = Interpreter {
                program: python.clone().into_os_string(),
                py_launcher: false,
            };
            #[cfg(unix)]
            let compiler = args
                .first()
                .filter(|argument| *argument == "build")
                .and_then(|_| compiler_checkout(&python));
            #[cfg(windows)]
            let compiler: Option<PathBuf> = None;
            let handoff = match check_record(
                &args,
                LaunchMode::Environment,
                &interpreter,
                compiler.as_deref(),
            ) {
                Ok(code) => return Ok(code),
                Err(miss) => miss.into_handoff(&args),
            };
            // `-P` keeps the working directory off `sys.path`, so a project's
            // `json.py` cannot shadow compiler imports.
            let mut command = Command::new(&python);
            command.arg("-P").arg("-m").arg("molt.cli").args(&args);
            exec(command, handoff).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("environment interpreter {}: {error}", python.display()),
                )
            })
        }
        Layout::Bundle { root } => {
            let interpreter = bundle_interpreter(&root)?;
            let handoff = match check_record(&args, LaunchMode::Bundle, &interpreter, None) {
                Ok(code) => return Ok(code),
                Err(miss) => miss.into_handoff(&args),
            };
            let mut command = Command::new(&interpreter.program);
            #[cfg(windows)]
            command
                // The Python install manager otherwise installs a runtime on
                // demand. The legacy launcher enables Store installs when these
                // variables are present, even if their value is "0" or "false".
                .env("PYTHON_MANAGER_AUTOMATIC_INSTALL", "false")
                .env_remove("PYLAUNCHER_ALLOW_INSTALL")
                .env_remove("PYLAUNCHER_ALWAYS_INSTALL");
            if interpreter.py_launcher {
                command.arg("-3");
            }
            command
                .arg("-I")
                .arg("-B")
                .arg("-c")
                .arg(BOOTSTRAP)
                .arg(&root)
                .args(&args);
            exec(command, handoff).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "bound Python interpreter {}: {error}",
                        Path::new(&interpreter.program).display()
                    ),
                )
            })
        }
    }
}
