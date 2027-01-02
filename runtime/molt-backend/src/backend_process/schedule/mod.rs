//! One build: a typed request in, a program or every refusal out.
//!
//! The order of work is one line of calls: the toolchain receipt, the project's
//! config, the source roots, the image, the link. This module is the only caller of each stage,
//! and no stage starts another. A cold build is one short process.
//!
//! A source of the request that no code here reads is a refusal that names it.
//! The build never continues as a different program.

mod config;
mod link;
mod refusal_text;
mod sources;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output as ToolOutput, Stdio};
use std::sync::Arc;
use std::time::Instant;

use molt_build_record::report;
use molt_build_record::request::{keyed_environment, record_path};
use molt_build_record::schema_generated::StatToken;
use molt_build_record::writer::{
    Answer, Found, Place, Product, Reads, RecordName, Unanswered, Unrecorded, answer, generation,
    path_text,
};
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::content_digest::CompilationCacheKey;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_source_capture::SourceCapture;
use molt_source_capture::host::{self, Host, HostFault, Kind};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;

use super::cause_text::{as_text, with_text};
use super::input::ContentIdentity;
use super::owner_scans::{
    CModules, ImageDestination, ImageReport, ImageRequest, ImageRuntime, Library, LibraryRequest,
    Rows, StageEnd, Stop, compile_request, ended, panic_message, write_library,
};
use super::protocol::schema_generated as wire;
use super::{BackendResources, read_bounded_request_bytes, stdin_request_limit_bytes};

/// What the caller wants built. It names no search root and no module that
/// the program did not name. Each path is absolute: a relative one is refused,
/// because the caller and the compiler can have different directories.
///
/// Serialized, it is a part of the key of the build. So a new field is in the
/// key, and only one that changes no file of the build may stay out.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BuildRequest {
    /// The receipt that `molt internal-build-toolchain` wrote.
    toolchain: PathBuf,
    cwd: PathBuf,
    /// Without one, the project's config names it.
    entry: Option<Entry>,
    #[serde(default)]
    project_root: Project,
    #[serde(default)]
    module_roots: Vec<PathBuf>,
    #[serde(default)]
    lib_paths: Vec<PathBuf>,
    #[serde(default)]
    external_packages: Vec<String>,
    /// The Python that the caller asked for, if it did.
    python_version: Option<String>,
    /// The caller took the receipt of this profile. Another one is refused.
    build_profile: Option<BuildProfile>,
    /// Without one, the project's config or else the receipt names it.
    stdlib_profile: Option<StdlibProfile>,
    /// The text that the caller's user gave: names, or the path of a manifest
    /// from `cwd`. Without one, the project's config or else the receipt has them.
    capabilities: Option<String>,
    /// The directory in which a build keeps what a later one can reuse.
    store: PathBuf,
    output: RequestedOutput,
    /// The record that the launcher did not find for this request. The launcher
    /// answers the next equal request from it, with no compiler and no linker.
    #[serde(skip_serializing)]
    record: Option<RecordName>,
    /// The caller asked for the structured report (`--json`). The reply and the
    /// record have the same text.
    #[serde(default, skip_serializing)]
    report: bool,
    /// Leave out the packages of the project's `.venv` and `.molt-venv`.
    #[serde(default)]
    skip_environment: bool,
    /// Also write a line to stderr when each stage ends.
    #[serde(default, skip_serializing)]
    progress: bool,
}

impl BuildRequest {
    fn faults(&self) -> Vec<BuildFault> {
        let RequestedOutput { executable, rows } = &self.output;
        let place = rows.as_ref().map(Rows::path);
        let (executable, directory, bin) = match executable {
            Some(Executable::At(path)) => (Some(path), None, None),
            Some(Executable::Unnamed { directory, bin }) => (None, directory.as_ref(), Some(bin)),
            None => (None, None, None),
        };
        let script = match &self.entry {
            Some(Entry::Script(script)) => Some(script),
            Some(Entry::Module(_)) | None => None,
        };
        let project = match &self.project_root {
            Project::At(root) => Some(root),
            Project::OfEntry | Project::None => None,
        };
        let record = self.record.as_ref().map(|record| &record.record_path);
        let mut faults: Vec<_> = [&self.toolchain, &self.cwd, &self.store]
            .into_iter()
            .chain(&self.module_roots)
            .chain(&self.lib_paths)
            .chain([script, project, record].into_iter().flatten())
            .chain([executable, directory, bin, place].into_iter().flatten())
            .filter(|path| !path.is_absolute())
            .map(|path| BuildFault::RelativePath(path.clone()))
            .collect();
        match (&self.output.executable, rows) {
            (None, None) => faults.push(BuildFault::NoOutput),
            (None, Some(Rows::Final(_))) => faults.push(BuildFault::FinalRowsAlone),
            _ => {}
        }
        faults
    }

    /// The record of this build in its store, and the key: each input that is
    /// known before the build reads a source. The receipt names the compiler,
    /// the SDK, the runtimes, the link, the profile and the target. The linker
    /// and the runtime step read the environment.
    fn own_record(
        &self,
        toolchain: &Toolchain,
        settings: &Arc<BackendEnvironment>,
    ) -> io::Result<RecordName> {
        let receipt = toolchain.capture.as_ref().expect("a receipt was read");
        // The settings can say "this processor". This says which one it is.
        let machine =
            molt_backend::SimpleBackend::object_codegen_identity(Arc::clone(settings), None);
        let mut key = CompilationCacheKey::new(b"molt-build-v1");
        key.field(b"request", &serde_json::to_vec(self)?);
        key.field(b"receipt", receipt.sha256());
        key.field(b"machine", &serde_json::to_vec(&machine)?);
        for entry in keyed_environment(&std::env::vars_os().collect::<Vec<_>>()) {
            key.field(b"name", &entry.name);
            key.field(b"value", &entry.value);
        }
        let key = key.finish_bytes();
        Ok(RecordName {
            record_path: record_path(&self.store, &key),
            key,
        })
    }
}

/// Where a rename to `output` puts its file: a link in the directories is
/// followed, and one at the end is replaced.
fn place(output: &Path, inputs: &mut Inputs) -> Option<PathBuf> {
    let (parent, name) = (output.parent()?, output.file_name()?);
    match host::physical(parent).required(parent) {
        Ok(directory) => Some(directory.join(name)),
        Err(fault) => {
            inputs.faults.push(BuildFault::Output(fault));
            None
        }
    }
}

/// The project that has the config, the `src` directory and the environment.
#[derive(Default, Serialize)]
enum Project {
    /// The caller did not choose, so the entry's place does.
    #[default]
    OfEntry,
    /// `null`: the program's directory and the SDK are the search, as in CPython.
    None,
    At(PathBuf),
}

impl<'de> Deserialize<'de> for Project {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        let root = Option::<PathBuf>::deserialize(decoder)?;
        Ok(root.map_or(Self::None, Self::At))
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Entry {
    Script(PathBuf),
    Module(String),
}

impl Entry {
    /// The file name of a program that nobody named. A `__main__` is its
    /// package's.
    fn program_name(&self) -> Option<String> {
        let (parent, name) = match self {
            Self::Script(script) => {
                let parent = script.parent().and_then(Path::file_name);
                (
                    parent.and_then(|name| name.to_str()),
                    script.file_stem()?.to_str()?,
                )
            }
            Self::Module(module) => match module.rsplit_once('.') {
                Some((package, name)) => (package.rsplit('.').next(), name),
                None => (None, module.as_str()),
            },
        };
        let base = parent.filter(|_| name == "__main__").unwrap_or(name);
        Some(format!("{base}_molt"))
    }
}

/// What one image gives. A request names one of the two, or both.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RequestedOutput {
    executable: Option<Executable>,
    rows: Option<Rows>,
}

/// Where the program goes.
#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Executable {
    /// The file. A directory gets the default name.
    At(PathBuf),
    /// The project's config names the file, or else the program has its default name.
    Unnamed {
        /// The directory that the caller's user named. It wins over the config's.
        directory: Option<PathBuf>,
        /// Where a program goes that nobody gave a place.
        bin: PathBuf,
    },
}

/// Each file that a build made.
#[derive(Deserialize, Serialize)]
struct Products {
    #[serde(skip_serializing_if = "Option::is_none")]
    executable: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rows: Option<PathBuf>,
}

/// How a program is made. The receipt step selects the code generator, the
/// runtime and the link from it, so a receipt has one.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum BuildProfile {
    Dev,
    Release,
}

/// The code generator of a receipt.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum CodeGenerator {
    /// Cranelift.
    Native,
    Llvm,
}

impl CodeGenerator {
    /// The setting that the emitter reads.
    fn setting(self) -> (BackendEnv, String) {
        let name = match self {
            Self::Native => "cranelift",
            Self::Llvm => "llvm",
        };
        (BackendEnv::MOLT_BACKEND, name.to_owned())
    }
}

/// What a program may do, as the step of the runtime takes it. The step looks at
/// no file: this build read the one that the program has.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum CapabilityInput {
    Names(Vec<String>),
    /// A table of the project's config.
    Policy(toml::Table),
    /// The content of a manifest, which is TOML or JSON.
    File {
        text: String,
        json: bool,
    },
}

/// Whose an input is, and so whose error it is if the input is wrong.
#[derive(Clone)]
enum InputOwner {
    Request,
    /// A file of the program.
    File(PathBuf),
}

struct Capabilities {
    input: CapabilityInput,
    owner: InputOwner,
}

/// What a build knows of the capabilities of its program.
#[derive(Default)]
enum CapabilityRequest {
    /// Nobody asks. The program has those of the toolchain step.
    #[default]
    Unasked,
    Given(Capabilities),
    /// Somebody asks, and a cause of this build says why it has none.
    Lost,
}

impl CapabilityRequest {
    /// `other` counts only if nobody asks here.
    fn or(self, other: Self) -> Self {
        match self {
            Self::Unasked => other,
            held => held,
        }
    }

    /// For the stages after the causes of the sources. A lost one has a cause, which
    /// ends the build before them, so none of them can take it for "nobody asks".
    fn asked(&self) -> io::Result<Option<&Capabilities>> {
        match self {
            Self::Unasked => Ok(None),
            Self::Given(capabilities) => Ok(Some(capabilities)),
            Self::Lost => Err(io::Error::other(
                "the capabilities are lost and no cause names them",
            )),
        }
    }

    /// A text names a manifest if a file is there, or if it can only be a path: no
    /// name of a capability has a separator. `owner` has the text.
    fn named(text: &str, base: &Path, owner: InputOwner, inputs: &mut Inputs) -> Self {
        let path = base.join(text);
        let is_path = text.contains(std::path::is_separator);
        let kind = match inputs.reads.look(&path) {
            Host::Absent => None,
            Host::Present(place) => Some(place.kind),
            Host::Fault(fault) => {
                inputs.faults.push(BuildFault::Host(fault));
                return Self::Lost;
            }
        };
        let content = match kind {
            // A directory can have the name of a capability.
            None | Some(Kind::Directory) if !is_path => {
                let names = text.split(|c: char| c == ',' || c.is_whitespace());
                let names = names.filter(|name| !name.is_empty()).map(str::to_owned);
                return Self::Given(Capabilities {
                    input: CapabilityInput::Names(names.collect()),
                    owner,
                });
            }
            None => {
                inputs.faults.push(BuildFault::MissingRoot(path));
                return Self::Lost;
            }
            // A file that goes away after the look is a fault, and no name.
            Some(_) => match inputs.reads.read(&path).required(&path) {
                Ok(content) => content,
                Err(fault) => {
                    inputs.faults.push(BuildFault::Host(fault));
                    return Self::Lost;
                }
            },
        };
        let json = path
            .extension()
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case("json"));
        match String::from_utf8(content) {
            Ok(text) => Self::Given(Capabilities {
                input: CapabilityInput::File { text, json },
                owner: InputOwner::File(path),
            }),
            Err(error) => {
                let refusal = CapabilityRefusal {
                    file: path,
                    cause: error.to_string(),
                };
                (inputs.refusals).push(BuildRefusal::Capabilities(refusal));
                Self::Lost
            }
        }
    }
}

/// In the order of the ladder: a larger profile has each entry of a smaller one.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum StdlibProfile {
    Auto,
    Micro,
    Edge,
    Standard,
    Server,
    Full,
}

/// Each entry that depends on the profile, with the smallest profile that has
/// it. The manifest and the feature chain give it to the receipt.
pub(super) type LeastProfiles = BTreeMap<RuntimeFn, StdlibProfile>;

/// The smallest profile with every entry that some profile has. The image
/// refuses an entry that no profile has, with the cause.
pub(super) fn least_profile(rows: &LeastProfiles, reached: &BTreeSet<RuntimeFn>) -> StdlibProfile {
    let least = reached.iter().filter_map(|entry| rows.get(entry));
    least.copied().max().unwrap_or(StdlibProfile::Micro)
}

/// The compiler, SDK, runtime and linker of one target. Every fact here is
/// independent of the program, so one receipt serves many builds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Toolchain {
    stdlib_profile: StdlibProfile,
    /// The default first, then from the newest.
    pythons: Vec<TargetPython>,
    sdk: Sdk,
    /// The directory of the cache that has the compiled library of each Python.
    /// None: a program compiles each module that it has.
    library_store: Option<PathBuf>,
    identity: CompilerIdentity,
    #[serde(deserialize_with = "least_profiles")]
    least_profiles: LeastProfiles,
    runtime: RuntimeStep,
    /// The compiler file when the step hashed it.
    compiler_generation: Option<StatToken>,
    /// The record of the step that wrote this receipt. None: the step cannot
    /// have one.
    record: Option<RecordName>,
    /// Where this receipt is.
    #[serde(skip)]
    receipt: PathBuf,
    /// The read of it.
    #[serde(skip)]
    capture: Option<SourceCapture>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RuntimeStep {
    Product(Box<RuntimeProduct>),
    Provide(Provide),
}

/// The program chooses the profile of its runtime.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provide {
    /// Each runtime that existed when the step wrote the receipt, with the
    /// capabilities of that step.
    ready: BTreeMap<StdlibProfile, RuntimeProduct>,
    /// The command that provides another one. It writes a receipt with a
    /// product, and the launcher answers an equal one from its record.
    command: Vec<String>,
}

/// The runtime of one build.
pub(super) enum Provided<'a> {
    /// The receipt of the build has it.
    Ready(&'a RuntimeProduct),
    /// The command gave it, in a receipt of its own.
    Step {
        product: Box<RuntimeProduct>,
        capture: SourceCapture,
        record: Option<RecordName>,
    },
}

impl Provided<'_> {
    fn product(&self) -> &RuntimeProduct {
        match self {
            Self::Ready(product) => product,
            Self::Step { product, .. } => product,
        }
    }

    /// Code generation admits this file against its digest.
    pub(super) fn bind(&self, resources: &mut BackendResources) {
        let Callables { path, sha256 } = &self.product().callables;
        let environment = (resources.environment).with_runtime(path.clone(), sha256.clone());
        resources.environment = Arc::new(environment);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RuntimeProduct {
    callables: Callables,
    link: Link,
    identity: ProductIdentity,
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
    /// The pinned Lib of this release. None: it is not installed.
    upstream: Option<String>,
    search: wire::ProgramSdkSearch,
    /// None: this target compiles no C of the release, so an import of such a
    /// module raises in the program.
    c_modules: Option<CModules>,
}

/// What the receipt step asks of `--library`: the fields of its receipt that
/// select a library.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LibraryStep {
    identity: CompilerIdentity,
    compiler_generation: Option<StatToken>,
    python: TargetPython,
    sdk: Sdk,
    library_store: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sdk {
    stdlib: String,
    /// The package name by which a program can name the SDK's own modules.
    alias: String,
    members: Option<Vec<wire::ProgramSdkMember>>,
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
    /// The list of the files that the linker read. None: it can give none.
    reads: Option<link::ReadList>,
    /// The programs of the link, which are in no list.
    tools: Vec<PathBuf>,
    /// The link without the object of a build: the arguments, with the content
    /// of the stub, the sidecars and the runtime in the place of their paths,
    /// and the content of each tool.
    sha256: String,
    /// The capabilities of the stub deny the read of files, so a traceback
    /// shows no line of the program's source.
    hides_source_lines: bool,
}

/// What the receipt step observed of a file, by the names that the readers of
/// a build result use. The step hashed it once, and a build only copies it.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Observed<I> {
    path: String,
    identity: I,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FileContent {
    filename: String,
    size: u64,
    sha256: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RuntimeIdentity {
    path: String,
    identity: FileContent,
    runtime_features: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ExecutableContent {
    entrypoint: String,
    content_filename: String,
    size: u64,
    sha256: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SelectedProfiles {
    backend: CodeGenerator,
    target: String,
    guest_profile: BuildProfile,
    compiler_profile: String,
    runtime_profile: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CompilerIdentity {
    selected_profiles: SelectedProfiles,
    compiler: Observed<ExecutableContent>,
}

impl CompilerIdentity {
    /// Refuse the identity of another compiler, or of an earlier one at the
    /// same path. `hashed` is the file when the caller hashed it, so only a
    /// file that changed is hashed again.
    fn admit(&self, hashed: Option<&StatToken>) -> io::Result<()> {
        let running = std::env::current_exe()?;
        let running = host::physical(&running).required(&running)?;
        let named = Path::new(&self.compiler.path);
        let named = host::physical(named).required(named)?;
        let unchanged = hashed.is_some() && generation(&running).as_ref() == hashed;
        if named == running
            && (unchanged
                || ContentIdentity::of_file(&running)?.sha256 == self.compiler.identity.sha256)
        {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "the toolchain receipt is for another compiler than {}: {} with the SHA-256 {}",
            running.display(),
            self.compiler.path,
            self.compiler.identity.sha256
        )))
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProductIdentity {
    target_triple: String,
    runtime: RuntimeIdentity,
    linker: Observed<ExecutableContent>,
}

/// The tools that made one program.
#[derive(Serialize)]
struct ToolchainIdentity {
    #[serde(flatten)]
    compiler: CompilerIdentity,
    #[serde(flatten)]
    product: ProductIdentity,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum BuildReply {
    Built(Box<Built>),
    Refused {
        #[serde(serialize_with = "with_text")]
        refusals: Vec<BuildRefusal>,
        image: Option<Box<ImageReport>>,
    },
    Failed {
        stage: Stage,
        /// Each cause below, or the one of the stage.
        error: String,
        #[serde(serialize_with = "with_text")]
        faults: Vec<BuildFault>,
        /// What is also wrong with the content of the program.
        #[serde(serialize_with = "with_text")]
        refusals: Vec<BuildRefusal>,
        image: Option<Box<ImageReport>>,
    },
    /// The reply of the build that made the files, which no input changed since.
    #[serde(untagged)]
    Unchanged(serde_json::Map<String, serde_json::Value>),
}

#[derive(Serialize)]
struct Built {
    output: Products,
    image: Box<ImageReport>,
    toolchain: Box<ToolchainIdentity>,
    /// The link that made the executable, if the request asked for one.
    #[serde(skip_serializing_if = "Option::is_none")]
    link_fingerprint_sha256: Option<String>,
    /// The line that the caller prints, if the request asked for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<String>,
    /// If the request named one.
    #[serde(skip_serializing_if = "Option::is_none")]
    record: Option<RecordResult>,
    /// Why this build did its work.
    reuse: Reuse,
    /// If the next equal request to this compiler does none.
    kept: RecordResult,
}

/// If an earlier build did the work of this one.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Reuse {
    Hit,
    Miss(Unanswered),
}

/// If a record can answer the next equal request.
#[derive(Clone, Serialize)]
#[serde(rename_all = "snake_case")]
enum RecordResult {
    Written,
    NotWritten(Unrecorded),
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    /// The process read no request.
    Request,
    Toolchain,
    Sources,
    Image,
    Link,
    /// The files of the program are complete and published. The build cannot say so
    /// in a report.
    Reply,
}

/// What a build left out and did not refuse. A later refusal can come from it,
/// so each reply has the notes.
#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
enum BuildNote {
    /// The environment has no packages for the Python of the target.
    NoPackages {
        #[serde(serialize_with = "path_text")]
        environment: PathBuf,
        /// The minor version.
        python: u8,
    },
}

impl std::fmt::Display for BuildNote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPackages {
                environment,
                python,
            } => write!(
                f,
                "{} has no packages for Python 3.{python}",
                environment.display()
            ),
        }
    }
}

/// What in the content of a program gives no build. Each variant is of a file
/// that this build read, and none holds an error of the host.
#[derive(Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
enum BuildRefusal {
    Unwired(Source),
    /// A file of an environment that is not UTF-8, or the archive that a
    /// `.pth` file names.
    PathEntry(#[serde(serialize_with = "path_text")] PathBuf),
    /// The step of the runtime does not take those of this file. It says why.
    Capabilities(CapabilityRefusal),
    Config(config::ConfigRefusal),
    /// The image's own report holds the causes.
    Image,
}

/// Why no build of the request can start: the request itself, the toolchain or
/// the host. No content of a program is the cause. There is no conversion from
/// one of these to a [`BuildRefusal`].
#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
enum BuildFault {
    /// The host does not let the build read a path.
    Host(#[serde(serialize_with = "as_text")] HostFault),
    /// The host takes no output at the place.
    Output(#[serde(serialize_with = "as_text")] HostFault),
    /// The request or the config names a path, and nothing is there.
    MissingRoot(#[serde(serialize_with = "path_text")] PathBuf),
    /// Each path of a request is absolute.
    RelativePath(PathBuf),
    /// The stages after this one name each path as text, and this is none.
    NotText(#[serde(serialize_with = "path_text")] PathBuf),
    /// The request names no file to make.
    NoOutput,
    /// The final rows are the TIR of a program, and the request names no program.
    FinalRowsAlone,
    /// The program and the rows would have one place.
    SameOutput(PathBuf),
    /// The receipt has the runtime of one profile, and the build asks for
    /// another.
    Profile {
        requested: StdlibProfile,
        receipt: StdlibProfile,
    },
    /// The request or the config asks for a build profile that is not the
    /// receipt's. The caller has to take the receipt of that one.
    BuildProfile {
        requested: BuildProfile,
        receipt: BuildProfile,
    },
    /// The receipt has a runtime and the capabilities of its step. Only one with
    /// the step's command takes those of a request or a config.
    FixedCapabilities,
    /// Neither the request nor the project's config names an entry.
    NoEntry,
    /// The request names a directory as the script.
    EntryDirectory(#[serde(serialize_with = "path_text")] PathBuf),
    /// The toolchain has no Python of the version that the request or the config
    /// asks for.
    Python {
        asked: String,
        /// Each one that the toolchain has.
        have: Vec<String>,
    },
    /// The step of the runtime does not take the capabilities of the request. It
    /// says why.
    Capabilities(String),
    /// The pinned library of this Python release is not installed. The command
    /// `molt setup --install-stdlib-sources RELEASE` installs it.
    PythonSources(String),
}

/// The status by which the step of the runtime says that the capabilities are the
/// cause: `REFUSED_CAPABILITIES` in `src/molt/cli/build_toolchain.py`.
const REFUSED_CAPABILITIES: i32 = 3;

/// A file of the program has capabilities that the runtime does not take.
#[derive(Serialize)]
pub(super) struct CapabilityRefusal {
    #[serde(serialize_with = "path_text")]
    file: PathBuf,
    cause: String,
}

/// An input that a build can name and this scheduler does not read yet.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    /// An environment that also sees the packages of its base interpreter.
    SystemSitePackages,
    /// The project's config names a directory as the script. CPython runs the
    /// `__main__.py` of one.
    EntryDirectory,
}

/// What a build took from the request's files, and each cause that stops it.
/// A reader here records the read and names what is wrong with it, so a stage
/// goes on to its next input.
#[derive(Default)]
struct Inputs {
    reads: Reads,
    refusals: Vec<BuildRefusal>,
    faults: Vec<BuildFault>,
    notes: Vec<BuildNote>,
}

impl Inputs {
    /// None: nothing is there, or a fault is now one of this build.
    fn answer<T>(&mut self, answer: Host<T>) -> Option<T> {
        match answer {
            Host::Present(value) => Some(value),
            Host::Absent => None,
            Host::Fault(fault) => {
                self.faults.push(BuildFault::Host(fault));
                None
            }
        }
    }

    fn look(&mut self, path: &Path) -> Option<Place> {
        let found = self.reads.look(path);
        self.answer(found)
    }

    /// The physical path, if it is a directory.
    fn directory(&mut self, path: &Path) -> Option<PathBuf> {
        let Place { physical, kind } = self.look(path)?;
        (kind == Kind::Directory).then_some(physical)
    }

    fn read(&mut self, path: &Path) -> Option<Vec<u8>> {
        let content = self.reads.read(path);
        self.answer(content)
    }

    /// The names in a directory that is there.
    fn names(&mut self, directory: &Path) -> Vec<std::ffi::OsString> {
        match self.reads.names(directory).required(directory) {
            Ok(names) => names,
            Err(fault) => {
                self.faults.push(BuildFault::Host(fault));
                Vec::new()
            }
        }
    }

    /// An input that the request or its project names.
    fn existing(&mut self, path: &Path) -> Option<Place> {
        match self.reads.look(path) {
            Host::Absent => {
                self.faults.push(BuildFault::MissingRoot(path.to_owned()));
                None
            }
            found => self.answer(found),
        }
    }

    fn text(&mut self, path: &Path) -> Option<String> {
        let text = path.to_str().map(str::to_owned);
        if text.is_none() {
            self.faults.push(BuildFault::NotText(path.to_owned()));
        }
        text
    }
}

/// What the caller reads, and what the record of the build keeps.
#[derive(Serialize)]
struct Line<'a> {
    #[serde(flatten)]
    reply: &'a BuildReply,
    notes: &'a [BuildNote],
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
            faults: Vec::new(),
            refusals: Vec::new(),
            image: None,
        }
    }

    /// No runtime, so no image.
    fn unprovided(error: StepError) -> Self {
        match error {
            StepError::Refused(refusal) => Self::refused(vec![BuildRefusal::Capabilities(refusal)]),
            StepError::Request(cause) => {
                let fault = BuildFault::Capabilities(cause);
                Self::stopped(Stage::Toolchain, vec![fault], Vec::new())
            }
            StepError::Fault(error) => Self::failed(Stage::Toolchain, error),
        }
    }

    /// A build that has a fault says nothing final of the program. It reports
    /// the other causes too.
    fn stopped(stage: Stage, faults: Vec<BuildFault>, refusals: Vec<BuildRefusal>) -> Self {
        let causes = faults.iter().map(ToString::to_string);
        let causes: Vec<_> = (causes.chain(refusals.iter().map(ToString::to_string))).collect();
        Self::Failed {
            stage,
            error: causes.join("\n"),
            faults,
            refusals,
            image: None,
        }
    }

    fn ended(&self) -> Ended {
        match self {
            Self::Built { .. } | Self::Unchanged(_) => Ended::Made,
            Self::Refused { .. } => Ended::Refused,
            Self::Failed { .. } => Ended::Fault,
        }
    }

    /// Write the reply. A reply that no one can read is a fault too.
    fn send(&self, notes: &[BuildNote]) -> Ended {
        let mut out = io::stdout().lock();
        let written = serde_json::to_writer(&mut out, &Line { reply: self, notes })
            .map_err(io::Error::from)
            .and_then(|()| writeln!(out))
            .and_then(|()| out.flush());
        if let Err(error) = written {
            eprintln!("cannot write the build reply: {error}");
            return Ended::Fault;
        }
        self.ended()
    }
}

/// How a process of this module ended.
#[derive(Clone, Copy)]
pub(crate) enum Ended {
    Made,
    /// The content of the program stops the build.
    Refused,
    /// The request, the toolchain, the host or the compiler does.
    Fault,
}

impl Ended {
    /// The one place that has the exit statuses.
    pub(crate) fn status(self) -> i32 {
        match self {
            Self::Made => 0,
            Self::Refused => 1,
            Self::Fault => 2,
        }
    }
}

/// What `work` gives, or the message of its panic.
fn caught<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .map_err(|panic| format!("the compiler failed: {}", panic_message(&*panic)))
}

/// Serve `--build`: one request on stdin, one reply line on stdout.
pub(crate) fn run_build(mut resources: BackendResources) -> Ended {
    let mut stage = Stage::Request;
    let mut notes = Vec::new();
    let reply = caught(|| {
        let raw = read_bounded_request_bytes(
            &mut io::stdin().lock(),
            stdin_request_limit_bytes(),
            "build",
        );
        let request = raw.and_then(|raw| Ok(serde_json::from_slice::<BuildRequest>(&raw)?));
        let request = request.map_err(|error| BuildReply::failed(Stage::Request, error))?;
        build(&request, &mut resources, &mut stage, &mut notes)
    });
    let reply = reply.unwrap_or_else(|message| Err(BuildReply::failed(stage, message)));
    reply.unwrap_or_else(|reply| reply).send(&notes)
}

/// Serve `--library`: make the library of one Python, unless the cache has it. A
/// build makes one that it needs. The receipt step asks for that of the default
/// Python, so the time of no program contains it. No program is an input, so a
/// library is made or it is a fault.
pub(crate) fn run_library(resources: BackendResources) -> Ended {
    let made = caught(|| library_step(resources).map_err(|error| error.to_string()));
    match made.and_then(|made| made) {
        Ok(()) => Ended::Made,
        Err(error) => {
            eprintln!("{error}");
            Ended::Fault
        }
    }
}

fn library_step(mut resources: BackendResources) -> io::Result<()> {
    let raw = read_bounded_request_bytes(
        &mut io::stdin().lock(),
        stdin_request_limit_bytes(),
        "library",
    )?;
    let LibraryStep {
        identity,
        compiler_generation,
        python,
        sdk,
        library_store,
    } = serde_json::from_slice(&raw)?;
    identity.admit(compiler_generation.as_ref())?;
    let generator = identity.selected_profiles.backend.setting();
    resources.environment = Arc::new(resources.environment.with([generator]));
    let store = &library_store;
    make_library(&identity, &python, &sdk, store, false, &mut resources).map(drop)
}

/// The compiler and the target of a library. No path of this host is an input,
/// so each checkout of one compiler has one library. The compiler has the digest
/// of each pinned source, and the library takes the content of the SDK.
fn library_origin(
    identity: &CompilerIdentity,
    python: &TargetPython,
    sdk: &Sdk,
) -> io::Result<[u8; 32]> {
    let inputs = json!({
        "backend": identity.selected_profiles.backend,
        "target": identity.selected_profiles.target,
        "release": [python.minor, python.micro, python.serial],
        "level": python.release,
        "sys_platform": python.sys_platform,
        "search": python.search,
        "c_modules": python.c_modules.as_ref().map(CModules::content),
        "alias": sdk.alias,
    });
    let mut origin = CompilationCacheKey::new(b"molt-library-origin-v1");
    origin.field(b"compiler", identity.compiler.identity.sha256.as_bytes());
    origin.field(b"inputs", &serde_json::to_vec(&inputs)?);
    Ok(origin.finish_bytes())
}

/// Make the library of `python`, unless `store` has it. The environment of
/// `resources` has the settings of its code. Only the judge needs `final_tir`.
fn make_library(
    identity: &CompilerIdentity,
    python: &TargetPython,
    sdk: &Sdk,
    store: &Path,
    final_tir: bool,
    resources: &mut BackendResources,
) -> io::Result<Library> {
    let filesystem =
        sources::Roots::library(sdk).filesystem(python, python.c_modules.as_ref(), sdk)?;
    let request = LibraryRequest {
        revision: wire::ProgramRevisionRequest {
            operation: 1,
            revision: 1,
            previous: None,
            target_minor: python.minor,
            target_sys_platform: Some(python.sys_platform.clone()),
            initializers: None,
            callables: None,
            application_entries: None,
            filesystem: Some(filesystem),
        },
        origin: library_origin(identity, python, sdk)?,
        compiler: &identity.compiler.identity.sha256,
        sdk: Path::new(&sdk.stdlib),
        store,
        version_micro: python.micro,
        version_release: &python.release,
        version_serial: python.serial,
        c_modules: python.c_modules.as_ref(),
        final_tir,
    };
    write_library(request, resources)
}

impl Toolchain {
    /// The library of `python`. `unbound` has the settings of its code.
    fn library(
        &self,
        python: &TargetPython,
        final_tir: bool,
        unbound: Arc<BackendEnvironment>,
        resources: &mut BackendResources,
    ) -> io::Result<Option<Library>> {
        let Some(store) = &self.library_store else {
            return Ok(None);
        };
        let bound = std::mem::replace(&mut resources.environment, unbound);
        let Self { identity, sdk, .. } = self;
        let made = make_library(identity, python, sdk, store, final_tir, resources);
        resources.environment = bound;
        made.map(Some)
    }
}

/// The reply of a build that did not start.
pub(crate) fn fail_build(error: &io::Error) -> Ended {
    BuildReply::failed(Stage::Request, error).send(&[])
}

fn build(
    request: &BuildRequest,
    resources: &mut BackendResources,
    stage: &mut Stage,
    notes: &mut Vec<BuildNote>,
) -> Result<BuildReply, BuildReply> {
    *stage = Stage::Toolchain;
    let faults = request.faults();
    if !request.toolchain.is_absolute() {
        return Err(BuildReply::stopped(Stage::Request, faults, Vec::new()));
    }
    let mut progress = request.progress.then(Instant::now);
    let mut inputs = Inputs {
        faults,
        ..Inputs::default()
    };
    let toolchain = Toolchain::read(&request.toolchain)
        .map_err(|error| BuildReply::failed(Stage::Toolchain, error))?;
    // The code of a library has the settings of its own step, which has no
    // runtime. So these are the settings before this build binds one.
    let generator = toolchain.identity.selected_profiles.backend.setting();
    let unbound = Arc::new(resources.environment.with([generator]));
    let own = request
        .own_record(&toolchain, &unbound)
        .map_err(|error| BuildReply::failed(Stage::Toolchain, error))?;
    let unanswered = match answer(&own, &request.cwd) {
        Ok(reply) => {
            for warning in &reply.warnings {
                eprintln!("{warning}");
            }
            ended(&mut progress, StageEnd::Toolchain, None);
            return unchanged(request, &toolchain, &own, &reply, notes)
                .map_err(|error| BuildReply::failed(Stage::Toolchain, error));
        }
        Err(cause) => cause,
    };
    ended(&mut progress, StageEnd::Toolchain, None);
    *stage = Stage::Sources;
    let settings = config::Settings::read(request, &toolchain.pythons, &mut inputs);
    let roots = sources::roots(request, &settings, &mut inputs);
    notes.append(&mut inputs.notes);
    for note in &*notes {
        eprintln!("{note}");
    }
    inputs.faults.extend(toolchain.conflicts(&settings));
    let (rows, program) = outputs(request, &settings, &mut inputs);
    let Inputs {
        mut reads,
        refusals,
        faults,
        ..
    } = inputs;
    if !faults.is_empty() {
        return Err(BuildReply::stopped(Stage::Sources, faults, refusals));
    }
    if !refusals.is_empty() {
        return Err(BuildReply::refused(refusals));
    }
    let (Some(python), Some(roots)) = (settings.python, roots) else {
        let error = "an input is absent and no cause names it";
        return Err(BuildReply::failed(Stage::Sources, error));
    };
    let capabilities = (settings.capabilities.asked())
        .map_err(|error| BuildReply::failed(Stage::Sources, error))?;
    ended(&mut progress, StageEnd::Sources, None);
    *stage = Stage::Toolchain;
    let provided = toolchain
        .bind(&settings, capabilities, resources)
        .map_err(BuildReply::unprovided)?;
    // The source form holds each body before TIR, and the library has none of
    // those. The final form is of the program that a build without rows makes.
    let library = match request.output.rows {
        Some(Rows::Source(_)) => Ok(None),
        Some(Rows::Final(_)) => toolchain.library(python, true, unbound, resources),
        None => toolchain.library(python, false, unbound, resources),
    };
    let library = library.map_err(|error| BuildReply::failed(Stage::Toolchain, error))?;
    ended(&mut progress, StageEnd::Toolchain, None);
    let output = ImageDestination {
        object: program.as_ref().map(Staged::object),
        rows: (request.output.rows.as_ref().zip(rows.as_ref()))
            .map(|(form, staged)| form.at(staged.file.clone())),
    };
    // Only the library has the objects of the C modules.
    let c_modules = python.c_modules.as_ref().filter(|_| library.is_some());
    let image = image_request(request, &roots, python, c_modules, &toolchain.sdk, output)
        .map_err(|error| BuildReply::failed(Stage::Sources, error))?;
    // The compiled bodies go where the request says, not where its caller's
    // environment does. The next program takes those of the library.
    let store = (BackendEnv::MOLT_CACHE, image.store.clone());
    resources.environment = Arc::new(resources.environment.with([store]));
    let choose = |reached: &BTreeSet<RuntimeFn>| {
        let profile = least_profile(&toolchain.least_profiles, reached);
        let RuntimeStep::Provide(step) = &toolchain.runtime else {
            return Err(io::Error::other("the toolchain receipt has one runtime").into());
        };
        toolchain.provide(step, profile, capabilities)
    };
    let runtime = ImageRuntime {
        least_profiles: &toolchain.least_profiles,
        choose: match provided {
            Some(_) => None,
            None => Some(&choose),
        },
    };
    *stage = Stage::Image;
    let (mut image, chosen) =
        compile_image(image, resources, runtime, library.as_ref(), &mut reads)?;
    let provided = provided.or(chosen).expect("an image has its runtime");
    let product = provided.product();
    let link = &product.link;
    let source_digests = image.source_digests.image(link.hides_source_lines);
    let output = Products {
        executable: program.as_ref().map(|program| program.output.clone()),
        rows: rows.as_ref().map(|rows| rows.output.clone()),
    };
    *stage = Stage::Link;
    let published = program
        .as_ref()
        .map_or(Ok(()), |program| {
            link.run(program, &source_digests, library.as_ref(), &mut reads)
        })
        .and_then(|()| Staged::publish(rows, program));
    ended(&mut image.progress, StageEnd::Link, None);
    match published {
        Ok(products) => {
            *stage = Stage::Reply;
            let toolchain_identity = Box::new(ToolchainIdentity {
                compiler: toolchain.identity.clone(),
                product: product.identity.clone(),
            });
            // The record keeps the report also for a later request that asks.
            let (executable, rows) = (output.executable.as_deref(), output.rows.as_deref());
            let warnings = image.warnings.iter().map(ToString::to_string);
            let warnings = notes.iter().map(ToString::to_string).chain(warnings);
            let warnings: Vec<_> = warnings.collect();
            let report = match report::built(executable, rows, &warnings, &toolchain_identity) {
                Ok(report) => report,
                Err(error) => {
                    return Err(BuildReply::Failed {
                        stage: Stage::Reply,
                        error: error.to_string(),
                        faults: Vec::new(),
                        refusals: Vec::new(),
                        image: Some(image),
                    });
                }
            };
            reads.file(toolchain.capture.as_ref().expect("a receipt was read"));
            // No row of a program tells if the runtime that the step gave is
            // still the one of its sources. The step's own record does.
            if let Provided::Step {
                capture, record, ..
            } = &provided
            {
                reads.file(capture);
                reads.step(record.clone());
            }
            let mut reply = BuildReply::Built(Box::new(Built {
                output,
                link_fingerprint_sha256: image.object.as_ref().map(|object| {
                    link.fingerprint(&object.sha256, &source_digests, library.as_ref())
                }),
                image,
                toolchain: toolchain_identity,
                report: Some(report),
                record: None,
                reuse: Reuse::Miss(unanswered),
                kept: RecordResult::Written,
            }));
            let line = Line {
                reply: &reply,
                notes,
            };
            let text = serde_json::to_string(&line)
                .map_err(|error| BuildReply::failed(Stage::Reply, error))?;
            // The program is complete, so its build did not fail.
            let written = write_record(&own, &request.cwd, reads, &products, Some(text), &warnings);
            if let BuildReply::Built(built) = &mut reply {
                let Built {
                    report,
                    record,
                    kept,
                    ..
                } = &mut **built;
                *kept = RecordResult::of(written);
                *record = request.record.as_ref().map(|record| match kept {
                    RecordResult::Written => {
                        let report = report.clone().filter(|_| request.report);
                        for_launcher(
                            record, request, &toolchain, &own, &products, report, &warnings,
                        )
                    }
                    RecordResult::NotWritten(_) => kept.clone(),
                });
                *report = report.take().filter(|_| request.report);
            }
            Ok(reply)
        }
        Err(error) => Err(BuildReply::Failed {
            stage: Stage::Link,
            error: error.to_string(),
            faults: Vec::new(),
            refusals: Vec::new(),
            image: Some(image),
        }),
    }
}

/// The report, and the runtime if the program chose it.
fn compile_image<'a>(
    request: ImageRequest,
    resources: &mut BackendResources,
    runtime: ImageRuntime<'a>,
    library: Option<&Library>,
    reads: &mut Reads,
) -> Result<(Box<ImageReport>, Option<Provided<'a>>), BuildReply> {
    let attempt = compile_request(request, resources, None, runtime, library, Some(reads))
        .map_err(|error| BuildReply::failed(Stage::Image, error))?;
    let image = Box::new(attempt.report);
    for warning in &image.warnings {
        eprintln!("{warning}");
    }
    match attempt.outcome {
        Ok(chosen) => Ok((image, chosen)),
        Err(Stop::Runtime(error)) => Err(BuildReply::unprovided(error)),
        Err(Stop::Image(_)) if image.refused() => Err(BuildReply::Refused {
            refusals: vec![BuildRefusal::Image],
            image: Some(image),
        }),
        Err(Stop::Image(error)) => Err(BuildReply::Failed {
            stage: Stage::Image,
            error: error.to_string(),
            faults: Vec::new(),
            refusals: Vec::new(),
            image: Some(image),
        }),
    }
}

impl RecordResult {
    fn of(written: Result<(), Unrecorded>) -> Self {
        match written {
            Ok(()) => Self::Written,
            Err(cause) => {
                eprintln!("Build record not written: {cause}");
                Self::NotWritten(cause)
            }
        }
    }
}

/// Write the record that the launcher asked for. The launcher does not know if
/// the receipt is current, so its record also has the rows of the receipt's step.
fn for_launcher(
    record: &RecordName,
    request: &BuildRequest,
    toolchain: &Toolchain,
    own: &RecordName,
    products: &[Product],
    report: Option<String>,
    warnings: &[String],
) -> RecordResult {
    let mut reads = Reads::default();
    reads.step(toolchain.record.clone());
    reads.step(Some(own.clone()));
    RecordResult::of(write_record(
        record,
        &request.cwd,
        reads,
        products,
        report,
        warnings,
    ))
}

/// The reply of a build whose files an earlier one made, from what that one
/// replied.
fn unchanged(
    request: &BuildRequest,
    toolchain: &Toolchain,
    own: &RecordName,
    Answer { reply, warnings }: &Answer,
    notes: &mut Vec<BuildNote>,
) -> io::Result<BuildReply> {
    let mut reply: serde_json::Map<String, serde_json::Value> = serde_json::from_str(reply)?;
    // The line of this process gets them again.
    if let Some(kept) = reply.remove("notes") {
        *notes = serde_json::from_value(kept)?;
    }
    let made: Products = serde_json::from_value(reply["output"].clone())?;
    let report = reply.remove("report").filter(|_| request.report);
    let text = report.as_ref().and_then(|report| report.as_str());
    if let Some(record) = &request.record {
        let made = [made.executable, made.rows].into_iter().flatten();
        let products: Vec<_> = made
            .map(|path| {
                let token = generation(&path);
                Product::new(path, token)
            })
            .collect();
        let text = text.map(str::to_owned);
        let result = for_launcher(record, request, toolchain, own, &products, text, warnings);
        reply.insert("record".to_owned(), serde_json::to_value(result)?);
    }
    reply.extend(report.map(|report| ("report".to_owned(), report)));
    reply.insert("reuse".to_owned(), serde_json::to_value(Reuse::Hit)?);
    Ok(BuildReply::Unchanged(reply))
}

/// A record that no build completed is not visible.
fn write_record(
    record: &RecordName,
    cwd: &Path,
    reads: Reads,
    products: &[Product],
    report: Option<String>,
    warnings: &[String],
) -> Result<(), Unrecorded> {
    let bytes = reads.encode(&record.key, cwd, products, report, warnings)?;
    let publish = || {
        let shard = record.record_path.parent();
        let shard = shard.ok_or(io::ErrorKind::InvalidInput)?;
        std::fs::create_dir_all(shard)?;
        let mut file = tempfile::NamedTempFile::new_in(shard)?;
        file.write_all(&bytes)?;
        file.persist(&record.record_path)
            .map_err(|error| error.error)
    };
    publish()
        .map(drop)
        .map_err(|error: io::Error| Unrecorded::Write(error.to_string()))
}

impl Toolchain {
    /// A receipt serves one build profile. One with a runtime also serves only
    /// the stdlib profile and the capabilities of its step.
    fn conflicts(&self, settings: &config::Settings<'_>) -> impl Iterator<Item = BuildFault> {
        let receipt = self.identity.selected_profiles.guest_profile;
        let build = settings
            .build_profile
            .filter(|requested| *requested != receipt)
            .map(|requested| BuildFault::BuildProfile { requested, receipt });
        let receipt = self.stdlib_profile;
        let is_fixed = matches!(self.runtime, RuntimeStep::Product(_));
        let stdlib = settings
            .stdlib_profile
            .filter(|requested| is_fixed && *requested != receipt)
            .map(|requested| BuildFault::Profile { requested, receipt });
        let capabilities = match settings.capabilities {
            CapabilityRequest::Given(_) if is_fixed => Some(BuildFault::FixedCapabilities),
            CapabilityRequest::Given(_) | CapabilityRequest::Unasked => None,
            // The cause of the loss is a fault or a refusal of this build.
            CapabilityRequest::Lost => None,
        };
        build.into_iter().chain(stdlib).chain(capabilities)
    }

    /// Bind the runtime that the build has before its image: that of the profile
    /// that `settings` name, or else of the receipt. None: the program chooses
    /// the runtime of `auto`.
    fn bind(
        &self,
        settings: &config::Settings<'_>,
        capabilities: Option<&Capabilities>,
        resources: &mut BackendResources,
    ) -> Result<Option<Provided<'_>>, StepError> {
        // The receipt selects the code generator, and no caller's environment.
        let generator = self.identity.selected_profiles.backend.setting();
        resources.environment = Arc::new(resources.environment.with([generator]));
        let profile = settings.stdlib_profile.unwrap_or(self.stdlib_profile);
        let provided = match &self.runtime {
            RuntimeStep::Product(product) => Provided::Ready(product),
            RuntimeStep::Provide(_) if profile == StdlibProfile::Auto => return Ok(None),
            RuntimeStep::Provide(step) => self.provide(step, profile, capabilities)?,
        };
        provided.bind(resources);
        Ok(Some(provided))
    }

    fn read(receipt: &Path) -> io::Result<Self> {
        let receipt = host::physical(receipt).required(receipt)?;
        let (capture, content) = SourceCapture::read(&receipt)?;
        let mut toolchain: Self = serde_json::from_slice(&content)?;
        let hashed = toolchain.compiler_generation.as_ref();
        toolchain.identity.admit(hashed)?;
        toolchain.receipt = receipt;
        toolchain.capture = Some(capture);
        Ok(toolchain)
    }

    /// The runtime of `profile`, with `capabilities` or else those of this
    /// receipt. The receipt of the command has one place beside this one, so an
    /// equal step finds its record. The capabilities go to the step on its input,
    /// because a host limits the length of an argument. Their digest is an argument,
    /// so the key of the step's record has them.
    fn provide<'a>(
        &self,
        Provide { ready, command }: &'a Provide,
        profile: StdlibProfile,
        capabilities: Option<&Capabilities>,
    ) -> Result<Provided<'a>, StepError> {
        if capabilities.is_none()
            && let Some(product) = ready.get(&profile)
        {
            return Ok(Provided::Ready(product));
        }
        let name = serde_json::to_value(profile).map_err(io::Error::from)?;
        let name = name.as_str().expect("a profile is a name");
        let mut receipt = self.receipt.clone().into_os_string();
        receipt.push(format!(".{name}"));
        let sent = capabilities
            .map(|capabilities| {
                let content = serde_json::to_vec(&capabilities.input)?;
                let digest = ContentIdentity::of_bytes(&content).sha256;
                // A file has no end that a slow reader can wait for.
                let mut input = tempfile::tempfile()?;
                input.write_all(&content)?;
                input.rewind()?;
                Ok::<_, io::Error>((digest, input))
            })
            .transpose()?;
        if let Some((digest, _)) = &sent {
            receipt.push(format!(".{digest}"));
        }
        receipt.push(".json");
        let (program, arguments) = command
            .split_first()
            .ok_or_else(|| io::Error::other("the toolchain receipt has no runtime command"))?;
        let mut step = Command::new(program);
        step.env_remove(molt_build_record::PUBLICATION_VARIABLE)
            .args(arguments)
            .args(["--stdlib-profile", name, "--output"])
            .arg(&receipt);
        let input = match sent {
            Some((digest, input)) => {
                step.arg("--capability-input").arg(digest);
                input.into()
            }
            None => Stdio::null(),
        };
        let result = step.stdin(input).output()?;
        if let Some(Capabilities { owner, .. }) = capabilities
            && result.status.code() == Some(REFUSED_CAPABILITIES)
        {
            let cause = String::from_utf8_lossy(&result.stderr)
                .trim_end()
                .to_owned();
            return Err(match owner.clone() {
                InputOwner::File(file) => StepError::Refused(CapabilityRefusal { file, cause }),
                InputOwner::Request => StepError::Request(cause),
            });
        }
        finished("the runtime step", &result)?;
        let provided = Self::read(receipt.as_ref())?;
        let (RuntimeStep::Product(product), Some(capture)) = (provided.runtime, provided.capture)
        else {
            return Err(io::Error::other("the receipt of the runtime step has no runtime").into());
        };
        Ok(Provided::Step {
            product,
            capture,
            record: provided.record,
        })
    }
}

/// Why the step gave no runtime.
pub(super) enum StepError {
    Refused(CapabilityRefusal),
    /// It does not take the capabilities of the request.
    Request(String),
    Fault(io::Error),
}

impl From<io::Error> for StepError {
    fn from(error: io::Error) -> Self {
        Self::Fault(error)
    }
}

/// The messages of a tool are the error when it fails.
fn finished(name: &str, result: &ToolOutput) -> io::Result<()> {
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "{name} failed ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim_end()
        )));
    }
    Ok(())
}

/// The place of each file that this build makes: first the rows, then the program.
fn outputs(
    request: &BuildRequest,
    settings: &config::Settings<'_>,
    inputs: &mut Inputs,
) -> (Option<Staged>, Option<Staged>) {
    let rows = Staged::admit(
        request.output.rows.as_ref().map(|rows| rows.path().clone()),
        inputs,
    );
    let program = Staged::admit(program_place(request, settings, inputs), inputs);
    if let (Some(rows), Some(program)) = (&rows, &program)
        && let Some(place_of_rows) = place(&rows.output, inputs)
        && place(&program.output, inputs) == Some(place_of_rows)
    {
        let same = rows.output.clone();
        inputs.faults.push(BuildFault::SameOutput(same));
    }
    (rows, program)
}

/// The file of the program. None: the request wants no program, or a refusal
/// says why it has no name.
fn program_place(
    request: &BuildRequest,
    settings: &config::Settings<'_>,
    inputs: &mut Inputs,
) -> Option<PathBuf> {
    let entry = settings.entry.as_ref();
    let name = entry.and_then(|(entry, _)| entry.program_name());
    let named = match request.output.executable.as_ref()? {
        Executable::At(path) => path.clone(),
        Executable::Unnamed { directory, bin } => {
            let directory = directory.as_ref().or(settings.out_dir.as_ref());
            match &settings.output {
                Some(output) => directory.or(settings.project.as_ref())?.join(output),
                None => return Some(directory.unwrap_or(bin).join(name?)),
            }
        }
    };
    let bytes = named.as_os_str().as_encoded_bytes();
    let ends_as_directory = bytes
        .last()
        .is_some_and(|byte| std::path::is_separator(char::from(*byte)));
    if !ends_as_directory {
        // Without a directory there, an equal request names another file. Only
        // that one is an input.
        match host::kind(&named) {
            Host::Present(Kind::Directory) => {
                (inputs.reads).lookup(&named, false, Found::of(Kind::Directory));
            }
            Host::Present(_) | Host::Absent => return Some(named),
            Host::Fault(fault) => {
                inputs.faults.push(BuildFault::Output(fault));
                return None;
            }
        }
    }
    Some(named.join(name?))
}

/// A file of this build before it is visible. It is in a directory beside its
/// output, so publication is one rename in one file system.
struct Staged {
    directory: tempfile::TempDir,
    file: PathBuf,
    output: PathBuf,
}

impl Staged {
    fn beside(output: PathBuf) -> io::Result<Self> {
        if host::kind(&output).found()? == Some(Kind::Directory) {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        let parent = output.parent().ok_or(io::ErrorKind::IsADirectory)?;
        std::fs::create_dir_all(parent)?;
        let directory = tempfile::tempdir_in(parent)?;
        Ok(Self {
            file: directory.path().join("output"),
            directory,
            output,
        })
    }

    /// A place that takes no file is a fault of the host, also when the caller
    /// chose it.
    fn admit(output: Option<PathBuf>, inputs: &mut Inputs) -> Option<Self> {
        let output = output?;
        let parent = output.parent().map(host::kind);
        // A stopped request makes no directory.
        let stopped = !(inputs.refusals.is_empty() && inputs.faults.is_empty());
        if stopped && matches!(parent, Some(Host::Absent)) {
            return None;
        }
        match Self::beside(output.clone()) {
            Ok(staged) => Some(staged),
            Err(error) => {
                let fault = HostFault::new(&output, error);
                inputs.faults.push(BuildFault::Output(fault));
                None
            }
        }
    }

    fn object(&self) -> PathBuf {
        self.directory.path().join("program.o")
    }

    /// Both outputs become visible only after every stage of the build, each in
    /// the place of an earlier one. If the program cannot, the rows of this
    /// build do not stay. The program is the first product.
    fn publish(rows: Option<Self>, program: Option<Self>) -> io::Result<Vec<Product>> {
        let visible = |staged: &Self| {
            let made = generation(&staged.file);
            std::fs::rename(&staged.file, &staged.output)?;
            Ok(Product::new(staged.output.clone(), made))
        };
        let shown = rows.as_ref().map(visible).transpose()?;
        let program = program.as_ref().map(visible).transpose();
        let program = program.inspect_err(|_: &io::Error| {
            if let Some(rows) = &rows {
                let _ = std::fs::remove_file(&rows.output);
            }
        })?;
        Ok(program.into_iter().chain(shown).collect())
    }
}

fn image_request(
    request: &BuildRequest,
    roots: &sources::Roots,
    python: &TargetPython,
    c_modules: Option<&CModules>,
    sdk: &Sdk,
    output: ImageDestination,
) -> io::Result<ImageRequest> {
    let store = &request.store;
    std::fs::create_dir_all(store)?;
    Ok(ImageRequest {
        target_minor: python.minor,
        target_sys_platform: Some(python.sys_platform.clone()),
        version_micro: python.micro,
        version_release: python.release.clone(),
        version_serial: python.serial,
        store: sources::text(&host::physical(store).required(store)?)?,
        filesystem: roots.filesystem(python, c_modules, sdk)?,
        output,
        trace_imports: false,
        progress: request.progress,
    })
}
