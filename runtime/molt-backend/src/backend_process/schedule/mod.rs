//! One build: a typed request in, a program or every refusal out.
//!
//! The order of work is one line of calls: the toolchain receipt, the source
//! roots, the image, the link. This module is the only caller of each stage,
//! and no stage starts another. A cold build is one short process.
//!
//! A source of the request that no code here reads is a refusal that names it.
//! The build never continues as a different program.

mod sources;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use molt_ir::runtime_fn_generated::RuntimeFn;
use serde::{Deserialize, Deserializer, Serialize};

use super::owner_scans::{
    ChosenRuntime, ImageDestination, ImageReport, ImageRequest, ImageRuntime, compile_request,
};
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

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum StdlibProfile {
    Auto,
    Micro,
    Edge,
    Standard,
    Server,
    Full,
}

/// The entries that a runtime does not have, each with the smallest profile
/// that has it. The manifest and the feature chain give it to the receipt.
pub(super) type LeastProfiles = BTreeMap<RuntimeFn, StdlibProfile>;

/// The compiler, SDK, runtime and linker of one target. Every fact here is
/// independent of the program, so one receipt serves many builds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Toolchain {
    compiler: PathBuf,
    stdlib_profile: StdlibProfile,
    python: TargetPython,
    sdk: Sdk,
    runtime: RuntimeStep,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RuntimeStep {
    Product(RuntimeProduct),
    /// The resident command that chooses and provides the runtime for the
    /// entries of one program. It writes a receipt with a product.
    Choose(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeProduct {
    callables: Callables,
    link: Link,
    #[serde(deserialize_with = "least_profiles")]
    least_profiles: LeastProfiles,
}

/// Admit the names of the receipt once. Like the callable file, it can name
/// an export that no compiled code calls, and that one has no identity.
fn least_profiles<'de, D: Deserializer<'de>>(decoder: D) -> Result<LeastProfiles, D::Error> {
    let rows = BTreeMap::<String, StdlibProfile>::deserialize(decoder)?;
    Ok(rows
        .into_iter()
        .filter_map(|(symbol, profile)| Some((RuntimeFn::from_symbol(&symbol)?, profile)))
        .collect())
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
    /// A `.pth` file that is not UTF-8, or the archive that one names.
    PathEntry(PathBuf),
    /// The image's own report holds the causes.
    Image,
}

/// An input that a build can name and this scheduler does not read yet.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    ProjectConfig,
    /// An environment that also sees the packages of its base interpreter.
    SystemSitePackages,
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
    let toolchain = Toolchain::admit(request, resources)
        .map_err(|error| BuildReply::failed(Stage::Toolchain, error))?;
    let mut refusals = Vec::new();
    let roots = sources::roots(request, &toolchain.python, &mut refusals)
        .map_err(|error| BuildReply::failed(Stage::Sources, error))?;
    let Some(roots) = roots.filter(|_| refusals.is_empty()) else {
        return Err(BuildReply::refused(refusals));
    };
    let rows = Staged::admit(request.output.rows.as_deref())?;
    let program = Staged::admit(request.output.executable.as_deref())?;
    let output = ImageDestination {
        object: program.as_ref().map(Staged::object),
        rows: rows.as_ref().map(|rows| rows.file.clone()),
    };
    let image = image_request(request, &roots, &toolchain, output)
        .map_err(|error| BuildReply::failed(Stage::Sources, error))?;
    // The files of a chosen runtime's link stay until the link has run.
    let mut chosen = None;
    let (image, link) = match &toolchain.runtime {
        RuntimeStep::Product(product) => {
            let runtime = ImageRuntime::Bound(&product.least_profiles);
            (compile_image(image, resources, runtime)?, &product.link)
        }
        RuntimeStep::Choose(command) => {
            let mut choose = |reached: &BTreeSet<RuntimeFn>| {
                let (runtime, link) = toolchain.choose(command, reached)?;
                chosen = Some(link);
                Ok(runtime)
            };
            let runtime = ImageRuntime::Chosen(&mut choose);
            let image = compile_image(image, resources, runtime)?;
            let (_, link) = chosen.as_ref().expect("an image has its runtime");
            (image, link)
        }
    };
    let published = program
        .as_ref()
        .map_or(Ok(()), |program| link.run(program))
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
    resources: &mut BackendResources,
    runtime: ImageRuntime<'_>,
) -> Result<Box<ImageReport>, BuildReply> {
    let attempt = compile_request(request, resources, None, runtime)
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
        let toolchain = Self::read(&request.toolchain)?;
        if toolchain.stdlib_profile != request.stdlib_profile {
            return Err(io::Error::other(
                "the toolchain receipt has another stdlib profile",
            ));
        }
        // Code generation admits this file against its digest.
        if let RuntimeStep::Product(product) = &toolchain.runtime {
            let Callables { path, sha256 } = &product.callables;
            let environment = resources
                .environment
                .with_runtime(path.clone(), sha256.clone());
            resources.environment = Arc::new(environment);
        }
        Ok(toolchain)
    }

    fn read(receipt: &Path) -> io::Result<Self> {
        let toolchain: Self = serde_json::from_slice(&std::fs::read(receipt)?)?;
        if toolchain.compiler.canonicalize()? != std::env::current_exe()?.canonicalize()? {
            return Err(io::Error::other(format!(
                "the toolchain receipt is for another compiler: {}",
                toolchain.compiler.display()
            )));
        }
        Ok(toolchain)
    }

    /// Send the reached entries to the resident step, and read the runtime
    /// that it chose. The link command names files in the directory.
    fn choose(
        &self,
        command: &[String],
        reached: &BTreeSet<RuntimeFn>,
    ) -> io::Result<(ChosenRuntime, (tempfile::TempDir, Link))> {
        let directory = tempfile::tempdir()?;
        let entries = directory.path().join("entries.json");
        let receipt = directory.path().join("toolchain.json");
        std::fs::write(&entries, serde_json::to_vec(reached)?)?;
        let (program, arguments) = command
            .split_first()
            .ok_or_else(|| io::Error::other("the toolchain receipt has no runtime command"))?;
        let mut step = Command::new(program);
        step.args(arguments)
            .arg("--entries")
            .arg(&entries)
            .arg("--output")
            .arg(&receipt);
        finish("the runtime step", &mut step)?;
        let RuntimeStep::Product(product) = Self::read(&receipt)?.runtime else {
            return Err(io::Error::other("the runtime step chose no runtime"));
        };
        let runtime = ChosenRuntime {
            callable_symbols: product.callables.path,
            sha256: product.callables.sha256,
            least_profiles: product.least_profiles,
        };
        Ok((runtime, (directory, product.link)))
    }
}

/// Run one tool to its end. Its messages are the error when it fails.
fn finish(name: &str, command: &mut Command) -> io::Result<()> {
    let result = command.stdin(Stdio::null()).output()?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "{name} failed ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim_end()
        )));
    }
    Ok(())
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
        finish("the linker", Command::new(linker).args(arguments))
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
