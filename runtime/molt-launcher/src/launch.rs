//! How `molt` reaches Python (design 5.1): a release bundle runs its embedded
//! bootstrap; an environment runs the interpreter beside the launcher. A
//! `build` checks its record before the final CLI starts. A release bundle
//! admits its manifest, inputs and dependency environment before this check.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::time::{Duration, SystemTime};

#[cfg(unix)]
use serde_bytes::{ByteArray, ByteBuf};

#[cfg(unix)]
use crate::key::{LauncherIdentity, host_identity, request_key};
#[cfg(unix)]
use crate::record::{Hit, Verdict, check, check_with_publication, stat_token};
#[cfg(unix)]
use crate::root::{RootInputs, compile_cache};
use crate::schema_generated::LaunchMode;
#[cfg(unix)]
use crate::schema_generated::{Handoff, SCHEMA_DIGEST};
#[cfg(unix)]
use crate::selection_generated::USE_RESOLUTION_NS;

#[cfg(unix)]
mod bundle;
#[cfg(unix)]
pub(crate) mod control_socket;

/// The variable that carries the handoff to the final compiler process.
pub use molt_build_record::PUBLICATION_VARIABLE;
pub use molt_build_record::request::HANDOFF_VARIABLE;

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
fn default_search_path() -> Option<OsString> {
    // SAFETY: _CS_PATH accepts a null pointer to query the needed size.
    let size = unsafe { libc::confstr(libc::_CS_PATH, std::ptr::null_mut(), 0) };
    if size == 0 {
        return None;
    }
    let mut bytes = vec![0; size];
    // SAFETY: the pointer names a writable buffer of exactly size bytes.
    let written = unsafe { libc::confstr(libc::_CS_PATH, bytes.as_mut_ptr().cast(), size) };
    if written == 0 || written > size {
        return None;
    }
    bytes.truncate(written - 1);
    Some(OsString::from_vec(bytes))
}

#[cfg(unix)]
fn search_path(name: &str) -> Option<PathBuf> {
    use std::ffi::CString;

    let path = env::var_os("PATH").or_else(default_search_path)?;
    env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|metadata| metadata.is_file())
                && CString::new(candidate.as_os_str().as_bytes()).is_ok_and(|candidate| {
                    // SAFETY: candidate is a live, nul-terminated C path.
                    unsafe {
                        libc::faccessat(
                            libc::AT_FDCWD,
                            candidate.as_ptr(),
                            libc::X_OK,
                            libc::AT_EACCESS,
                        ) == 0
                    }
                })
        })
}

#[cfg(windows)]
fn search_path(name: &str) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "SearchPathW"]
        fn search_path_w(
            path: *const u16,
            filename: *const u16,
            extension: *const u16,
            length: u32,
            buffer: *mut u16,
            file_part: *mut *mut u16,
        ) -> u32;
    }
    let filename: Vec<u16> = std::ffi::OsStr::new(name)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let extension: Vec<u16> = ".exe".encode_utf16().chain(Some(0)).collect();
    let mut buffer = vec![0u16; 260];
    loop {
        // SAFETY: both inputs are terminated, and the buffer has the
        // advertised capacity. A larger required size is retried before use.
        let length = unsafe {
            search_path_w(
                std::ptr::null(),
                filename.as_ptr(),
                extension.as_ptr(),
                buffer.len() as u32,
                buffer.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        } as usize;
        if length == 0 {
            return None;
        }
        if length < buffer.len() {
            return Some(PathBuf::from(OsString::from_wide(&buffer[..length])));
        }
        buffer.resize(length + 1, 0);
    }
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
    // Preserve the normal launch contract on systems with python.exe but no
    // Python launcher. Resolve the choice before starting either process.
    #[cfg(windows)]
    {
        [("py", true), ("python", false)]
            .into_iter()
            .find_map(|(name, py_launcher)| {
                search_path(name).map(|path| Interpreter {
                    program: path.into_os_string(),
                    py_launcher,
                })
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Python 3.12+ not found"))
    }
}

#[cfg(unix)]
/// The editable install's project, from its PEP 610 `direct_url.json`: the
/// checkout the running compiler comes from (`default_paths._compiler_checkout`).
fn compiler_checkout(python: &Path) -> Option<PathBuf> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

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
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(entry.path().join("direct_url.json"))
                .ok()?;
            let metadata = file.metadata().ok()?;
            const LIMIT: u64 = 64 * 1024;
            if !metadata.is_file() || metadata.len() > LIMIT {
                return None;
            }
            let mut bytes = Vec::new();
            file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
            if bytes.len() as u64 > LIMIT {
                return None;
            }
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
pub(crate) fn touch_use_stamp(stamp: &Path) {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let Ok(metadata) = fs::metadata(stamp) else {
        return;
    };
    if !metadata.is_file() {
        return;
    }
    let stale = metadata
        .modified()
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age >= Duration::from_nanos(USE_RESOLUTION_NS));
    if stale
        && let Ok(file) = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(stamp)
        && let Ok(current) = file.metadata()
        && current.is_file()
        && current.dev() == metadata.dev()
        && current.ino() == metadata.ino()
    {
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

/// Admit the same record for any command that can consume its products.
/// `args` are the arguments the request key covers.
#[cfg(unix)]
fn admit_record(
    args: &[OsString],
    mode: LaunchMode,
    interpreter: &Interpreter,
    compiler: Option<&Path>,
    environment: &[(OsString, OsString)],
    bundle_generation: Option<&str>,
    cwd_override: Option<&Path>,
) -> Result<Hit, RecordMiss> {
    if !interpreter.program.as_bytes().contains(&b'/') {
        return Err(RecordMiss::Uncovered(
            "the interpreter override is a command name; use its path to enable build records",
        ));
    }
    let process_cwd;
    let cwd = match cwd_override {
        Some(cwd) => cwd,
        None => {
            process_cwd = env::current_dir().map_err(|_| {
                RecordMiss::Uncovered("the working directory could not be resolved")
            })?;
            &process_cwd
        }
    };
    let launcher = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|_| RecordMiss::Uncovered("the launcher could not be resolved"))?;
    let launcher_token = stat_token(&launcher).ok_or(RecordMiss::Uncovered(
        "the launcher generation could not be read",
    ))?;
    let launcher = LauncherIdentity {
        path: launcher,
        token: launcher_token,
        bundle_generation: bundle_generation.map(str::to_owned),
    };
    let key = request_key(
        args,
        cwd,
        environment,
        mode,
        &launcher,
        &interpreter.program,
        host_identity(),
    )
    .ok_or(RecordMiss::Uncovered(
        "the invocation key could not be encoded",
    ))?;
    let inputs = RootInputs {
        environment,
        cwd,
        compiler_checkout: compiler,
    };
    let cache = compile_cache(&inputs).map_err(RecordMiss::Uncovered)?;
    let record = molt_build_record::request::record_path(cache.path(), &key);
    let read = if environment
        .iter()
        .any(|(name, value)| name == PUBLICATION_VARIABLE && !value.is_empty())
    {
        check_with_publication
    } else {
        check
    };
    let miss = match read(&record, &key, cwd) {
        Verdict::Hit(hit) => {
            cache.verify_current().map_err(RecordMiss::Uncovered)?;
            return Ok(hit);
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

/// A command whose record the launcher checks here: a build, or the step that
/// writes a toolchain receipt.
fn has_record(args: &[OsString]) -> bool {
    args.first()
        .is_some_and(|verb| verb == "build" || verb == "internal-build-toolchain")
}

/// The record decision of one command: render a hit or pass the miss to Python.
#[cfg(unix)]
fn check_record(
    args: &[OsString],
    mode: LaunchMode,
    interpreter: &Interpreter,
    compiler: Option<&Path>,
    environment: &[(OsString, OsString)],
    bundle_generation: Option<&str>,
    cwd_override: Option<&Path>,
) -> Result<i32, RecordMiss> {
    if !has_record(args) {
        return Err(RecordMiss::Unrequested);
    }
    let read = if args[0] == "build" {
        crate::build_arguments::read(args).ok_or(RecordMiss::Uncovered(
            "the launcher does not read this form of the build arguments \
             (an abbreviated option, clustered short options, a value that starts with `-` \
             or a value outside an option's choices)",
        ))?
    } else {
        // Every argument of the toolchain step selects its receipts, and a
        // step that writes them prints nothing.
        crate::build_arguments::BuildArguments {
            keyed: args.to_vec(),
            quiet: true,
        }
    };
    let hit = admit_record(
        &read.keyed,
        mode,
        interpreter,
        compiler,
        environment,
        bundle_generation,
        cwd_override,
    )?;
    if args[0] == "build"
        && let Some(publication) = &hit.publication
        && let Some((_, destination)) = environment
            .iter()
            .find(|(name, _)| name == PUBLICATION_VARIABLE)
    {
        use std::fs::OpenOptions;
        use std::os::unix::fs::OpenOptionsExt;
        let destination = Path::new(destination);
        if destination.is_absolute()
            && let Ok(mut file) = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(destination)
        {
            // The parent compiler closes its child before reading this private proof.
            let _ = serde_json::to_writer(&mut file, publication);
        }
    }
    // A build prints its warnings in every presentation, so a hit does too.
    for warning in &hit.warnings {
        let _ = writeln!(io::stderr().lock(), "{warning}");
    }
    if let Some(result) = &hit.result_json {
        if writeln!(io::stdout().lock(), "{result}").is_err() {
            return Ok(1);
        }
    } else if !read.quiet {
        let message = [
            b"Successfully built ".as_slice(),
            hit.consumer.as_os_str().as_bytes(),
            b" (inputs unchanged)\n".as_slice(),
        ]
        .concat();
        let _ = io::stderr().lock().write_all(&message);
    }
    if let Some(stamp) = &hit.use_stamp {
        touch_use_stamp(stamp);
    }
    Ok(0)
}

/// Windows keys and records nothing yet: no stat token or realpath port.
#[cfg(windows)]
fn check_record(
    args: &[OsString],
    _mode: LaunchMode,
    _interpreter: &Interpreter,
    _compiler: Option<&Path>,
    _environment: &[(OsString, OsString)],
    _bundle_generation: Option<&str>,
    _cwd_override: Option<&Path>,
) -> Result<i32, RecordMiss> {
    if has_record(args) {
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
            let compiler = (has_record(&args)
                || (cfg!(target_os = "macos") && args.first().is_some_and(|verb| verb == "run")))
            .then(|| compiler_checkout(&python))
            .flatten();
            #[cfg(windows)]
            let compiler: Option<PathBuf> = None;
            let environment: Vec<_> = env::vars_os().collect();
            let record = check_record(
                &args,
                LaunchMode::Environment,
                &interpreter,
                compiler.as_deref(),
                &environment,
                None,
                None,
            );
            #[cfg(target_os = "macos")]
            let record = if args.first().is_some_and(|verb| verb == "run") {
                let started = std::time::Instant::now();
                match admit_record(
                    &args,
                    LaunchMode::Environment,
                    &interpreter,
                    compiler.as_deref(),
                    &environment,
                    None,
                    None,
                ) {
                    Ok(hit) => super::native_run::ready(hit, &args, &environment, started).map_err(
                        |error| {
                            if args.iter().any(|arg| arg == "--verbose") {
                                eprintln!("Native run record not used: {error}");
                            }
                            RecordMiss::Unrequested
                        },
                    ),
                    Err(miss) => Err(miss),
                }
            } else {
                record
            };
            let handoff = match record {
                Ok(code) => return Ok(code),
                Err(miss) => miss.into_handoff(&args),
            };
            // `-P` keeps the working directory off `sys.path`, so a project's
            // `json.py` cannot shadow compiler imports.
            let mut command = Command::new(&python);
            command.arg("-P").arg("-m").arg("molt.cli").args(&args);
            #[cfg(target_os = "macos")]
            if args.first().is_some_and(|verb| verb == "run") {
                return super::native_run::cold(command, handoff.as_deref(), &args, &environment);
            }
            exec(command, handoff).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("environment interpreter {}: {error}", python.display()),
                )
            })
        }
        Layout::Bundle { root } => {
            let interpreter = bundle_interpreter(&root)?;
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
            command.args(["-I", "-B", "-c"]);
            #[cfg(unix)]
            if has_record(&args) {
                return bundle::run_build(command, &root, &args);
            }
            #[cfg(windows)]
            let handoff = check_record(
                &args,
                LaunchMode::Bundle,
                &interpreter,
                None,
                &[],
                None,
                None,
            )
            .err()
            .and_then(|miss| miss.into_handoff(&args));
            #[cfg(unix)]
            let handoff = None;
            command.arg(BOOTSTRAP).arg(&root).args(&args);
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
