//! One build: a typed request in, a program or every refusal out.
//!
//! The order of work is one line of calls: the toolchain receipt, the source
//! roots, the image, the link. This module is the only caller of each stage,
//! and no stage starts another. A cold build is one short process.
//!
//! A source of the request that no code here reads is a refusal that names it.
//! The build never continues as a different program.

mod sources;

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use molt_ir::backend_environment::BackendEnv;
use serde::{Deserialize, Serialize};

use super::owner_scans::{ImageDestination, ImageReport, ImageRequest, compile_request};
use super::protocol::schema_generated as wire;
use super::{BackendResources, read_bounded_request_bytes, stdin_request_limit_bytes};

/// What the caller wants built. It names no search root and no module that
/// the program did not name.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildRequest {
    /// The receipt that `molt internal-build-toolchain` wrote.
    toolchain: PathBuf,
    cwd: PathBuf,
    entry: Entry,
    /// Without a project, the program's directory and the SDK are the search,
    /// as in CPython.
    project_root: Option<PathBuf>,
    #[serde(default)]
    module_roots: Vec<PathBuf>,
    #[serde(default)]
    lib_paths: Vec<PathBuf>,
    #[serde(default)]
    external_packages: Vec<String>,
    stdlib_profile: StdlibProfile,
    /// The directory in which a build keeps what a later one can reuse.
    store: PathBuf,
    output: Output,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Entry {
    Script(PathBuf),
    Module(String),
}

/// What one image gives. A request names one of the two, or both.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    executable: Option<PathBuf>,
    /// The complete addressed rows, for the reference judge.
    rows: Option<PathBuf>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum StdlibProfile {
    Auto,
    Micro,
    Edge,
    Standard,
    Server,
    Full,
}

/// The compiler, SDK, runtime and linker of one target. Every fact here is
/// independent of the program, so one receipt serves many builds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Toolchain {
    compiler: PathBuf,
    stdlib_profile: StdlibProfile,
    python: TargetPython,
    sdk: Sdk,
    runtime_callables: Callables,
    link: Link,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetPython {
    minor: u8,
    micro: u8,
    release: String,
    serial: u8,
    sys_platform: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sdk {
    stdlib: String,
    /// The package name by which a program can name the SDK's own modules.
    alias: String,
    upstream: String,
    upstream_release: String,
    members: Option<Vec<wire::ProgramSdkMember>>,
    search: wire::ProgramSdkSearch,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Callables {
    path: String,
    sha256: String,
}

/// The complete link command. The arguments that equal `object` and
/// `executable` stand for the files of one build.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    command: Vec<String>,
    object: String,
    executable: String,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum BuildReply {
    Built {
        image: Box<ImageReport>,
    },
    Refused {
        refusals: Vec<BuildRefusal>,
        image: Option<Box<ImageReport>>,
    },
    Failed {
        stage: Stage,
        error: String,
        image: Option<Box<ImageReport>>,
    },
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Toolchain,
    Sources,
    Image,
    Link,
}

/// Why a request gives no program. One build reports each cause that it has.
#[derive(Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
enum BuildRefusal {
    Unwired(Source),
    MissingRoot(PathBuf),
    /// The image's own report holds the causes.
    Image,
}

/// An input that a build can name and this scheduler does not read yet.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    AutoStdlibProfile,
    ProjectConfig,
    ProjectEnvironment,
}

impl BuildReply {
    fn refused(refusals: Vec<BuildRefusal>) -> Self {
        Self::Refused {
            refusals,
            image: None,
        }
    }

    fn failed(stage: Stage, error: impl ToString) -> Self {
        Self::Failed {
            stage,
            error: error.to_string(),
            image: None,
        }
    }

    fn exit_status(&self) -> i32 {
        match self {
            Self::Built { .. } => 0,
            Self::Refused { .. } => 1,
            Self::Failed { .. } => 2,
        }
    }
}

/// Serve `--build`: one request on stdin, one reply line on stdout. The
/// result is the exit status of the process.
pub(crate) fn run_build(mut resources: BackendResources) -> io::Result<i32> {
    let raw = read_bounded_request_bytes(
        &mut io::stdin().lock(),
        stdin_request_limit_bytes(),
        "build",
    )?;
    let request: BuildRequest = serde_json::from_slice(&raw)?;
    drop(raw);
    let reply = build(&request, &mut resources).unwrap_or_else(|reply| reply);
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &reply)?;
    writeln!(out)?;
    out.flush()?;
    Ok(reply.exit_status())
}

fn build(
    request: &BuildRequest,
    resources: &mut BackendResources,
) -> Result<BuildReply, BuildReply> {
    let mut refusals = Vec::new();
    if request.stdlib_profile == StdlibProfile::Auto {
        // The profile depends on the sealed image. The image route must first
        // stop at the seal, so that the runtime can be selected there.
        refusals.push(BuildRefusal::Unwired(Source::AutoStdlibProfile));
    }
    let roots = sources::roots(request, &mut refusals)
        .map_err(|error| BuildReply::failed(Stage::Sources, error))?;
    let Some(roots) = roots.filter(|_| refusals.is_empty()) else {
        return Err(BuildReply::refused(refusals));
    };
    let toolchain = Toolchain::admit(request, resources)
        .map_err(|error| BuildReply::failed(Stage::Toolchain, error))?;
    let rows = Staged::admit(request.output.rows.as_deref())?;
    let program = Staged::admit(request.output.executable.as_deref())?;
    let output = ImageDestination {
        object: program.as_ref().map(Staged::object),
        rows: rows.as_ref().map(|rows| rows.file.clone()),
    };
    let image = image_request(request, &roots, &toolchain, output)
        .map_err(|error| BuildReply::failed(Stage::Sources, error))?;
    let image = compile_image(image, resources)?;
    let published = program
        .as_ref()
        .map_or(Ok(()), |program| toolchain.link.run(program))
        .and_then(|()| Staged::publish(rows, program));
    match published {
        Ok(()) => Ok(BuildReply::Built { image }),
        Err(error) => Err(BuildReply::Failed {
            stage: Stage::Link,
            error: error.to_string(),
            image: Some(image),
        }),
    }
}

fn compile_image(
    request: ImageRequest,
    resources: &BackendResources,
) -> Result<Box<ImageReport>, BuildReply> {
    let attempt = compile_request(request, resources, None)
        .map_err(|error| BuildReply::failed(Stage::Image, error))?;
    let image = Box::new(attempt.report);
    match attempt.outcome.and_then(|published| published.0) {
        Ok(()) => Ok(image),
        Err(_) if image.refused() => Err(BuildReply::Refused {
            refusals: vec![BuildRefusal::Image],
            image: Some(image),
        }),
        Err(error) => Err(BuildReply::Failed {
            stage: Stage::Image,
            error: error.to_string(),
            image: Some(image),
        }),
    }
}

impl Toolchain {
    fn admit(request: &BuildRequest, resources: &mut BackendResources) -> io::Result<Self> {
        let toolchain: Self = serde_json::from_slice(&std::fs::read(&request.toolchain)?)?;
        if toolchain.compiler.canonicalize()? != std::env::current_exe()?.canonicalize()? {
            return Err(io::Error::other(format!(
                "the toolchain receipt is for another compiler: {}",
                toolchain.compiler.display()
            )));
        }
        if toolchain.stdlib_profile != request.stdlib_profile {
            return Err(io::Error::other(
                "the toolchain receipt has another stdlib profile",
            ));
        }
        // Code generation admits this file against its digest.
        let environment = Arc::get_mut(&mut resources.environment)
            .ok_or_else(|| io::Error::other("the build environment is in use"))?;
        let Callables { path, sha256 } = &toolchain.runtime_callables;
        environment.bind(BackendEnv::MOLT_RUNTIME_CALLABLE_SYMBOLS, path.clone());
        environment.bind(
            BackendEnv::MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256,
            sha256.clone(),
        );
        Ok(toolchain)
    }
}

/// A file of this build before it is visible. It is in a directory beside its
/// output, so publication is one rename in one file system.
struct Staged<'a> {
    directory: tempfile::TempDir,
    file: PathBuf,
    output: &'a Path,
}

impl<'a> Staged<'a> {
    fn beside(output: &'a Path) -> io::Result<Self> {
        let parent = output.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let directory = tempfile::tempdir_in(parent)?;
        Ok(Self {
            file: directory.path().join("output"),
            directory,
            output,
        })
    }

    fn admit(output: Option<&'a Path>) -> Result<Option<Self>, BuildReply> {
        output
            .map(Self::beside)
            .transpose()
            .map_err(|error| BuildReply::failed(Stage::Image, error))
    }

    fn object(&self) -> PathBuf {
        self.directory.path().join("program.o")
    }

    /// Both outputs become visible only after every stage of the build. If the
    /// program cannot, the rows of this build do not stay.
    fn publish(rows: Option<Self>, program: Option<Self>) -> io::Result<()> {
        let visible = |staged: &Self| {
            tempfile::TempPath::try_from_path(&staged.file)?
                .persist_noclobber(staged.output)
                .map_err(|error| error.error)
        };
        rows.as_ref().map_or(Ok(()), visible)?;
        program.as_ref().map_or(Ok(()), visible).inspect_err(|_| {
            if let Some(rows) = &rows {
                let _ = std::fs::remove_file(rows.output);
            }
        })
    }
}

impl Link {
    fn run(&self, program: &Staged<'_>) -> io::Result<()> {
        let object = program.object();
        let mut arguments = self.command.iter().map(|argument| {
            if *argument == self.object {
                object.as_os_str()
            } else if *argument == self.executable {
                program.file.as_os_str()
            } else {
                argument.as_ref()
            }
        });
        let linker = arguments
            .next()
            .ok_or_else(|| io::Error::other("the toolchain receipt has no link command"))?;
        let result = Command::new(linker)
            .args(arguments)
            .stdin(Stdio::null())
            .output()?;
        if !result.status.success() {
            return Err(io::Error::other(format!(
                "the linker failed ({}): {}",
                result.status,
                String::from_utf8_lossy(&result.stderr).trim_end()
            )));
        }
        Ok(())
    }
}

fn image_request(
    request: &BuildRequest,
    roots: &sources::Roots,
    toolchain: &Toolchain,
    output: ImageDestination,
) -> io::Result<ImageRequest> {
    let store = request.cwd.join(&request.store);
    std::fs::create_dir_all(&store)?;
    let python = &toolchain.python;
    Ok(ImageRequest {
        target_minor: python.minor,
        target_sys_platform: Some(python.sys_platform.clone()),
        version_micro: python.micro,
        version_release: python.release.clone(),
        version_serial: python.serial,
        store: sources::text(&store.canonicalize()?)?,
        filesystem: roots.filesystem(&toolchain.sdk)?,
        output,
        trace_imports: false,
    })
}
