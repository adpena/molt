//! The image builder: a sealed image in, one admitted program out.
//!
//! The solve closes the set of modules. This file gives each of them its row
//! of the module registry and its initializer, adds the application entries,
//! numbers the code slots and admits the result as one program.
//!
//! The module symbol table supplies guarded global slots. The runtime
//! still owns binding, invalidation and builtin lookup. No value from
//! [`Image::read`] establishes a static cell or a fixed import here.
//!
//! Each request admits, binds and seals one program, and the plan supplies
//! every module to lowering and assembly. The stores of code generation keep
//! bodies. The build record answers a program that did not change.
//! The judge always receives the complete addressed rows. Both destinations
//! use the same final provider fence and exclusive publication.

mod codegen;
mod library;
mod refusal_text;
mod texts;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use molt_backend::NativeApplicationError;
use molt_backend::module_registry::{ApplicationRegistryPacker, RegistryPackError};
use molt_backend::source_bodies::{
    DeclinedClassFact, ImportHook, MissingClassFact, ModuleEntry, ModuleImportPolicy,
    ModuleInitializerInput, lower_module_initializer, module_global_layout, reserve_code_symbols,
};
use molt_build_record::writer::{Reads, path_text};
use molt_codegen_abi::module_registry::{
    self, MODULE_REGISTRY_SCHEMA_VERSION, RegistryFlag, RegistryKind, RegistryWireSourceDigest,
    RegistryWireSourceDigests,
};
use molt_codegen_abi::{
    INTRINSIC_MANIFEST_FINGERPRINT, RUNTIME_ROOTS_FINGERPRINT, RuntimeCallable, RuntimeRoot,
};
use molt_discovery::catalog_generated::BUILTINS_MODULE_NAME;
use molt_discovery::closed_world::program::{ExitStatement, ProgramSource, SourceWarningKind};
use molt_discovery::closed_world::program_texts::TextCaller;
use molt_discovery::filesystem::ModuleName;
use molt_discovery::filesystem::RootOwner;
use molt_discovery::flow::room::Exhausted;
use molt_discovery::flow::solve::image::{
    Image, ImageRefusal, ImportCause, ImportSites, ProvidersOnly, RootRefusal,
};
use molt_discovery::flow::solve::{
    Access, Bottom, ImportEntries, Load, NativeMember, Pulse, ResultKind, SolveOptions, Solver,
    SourceId, Sources, Use,
};
use molt_discovery::pinned_class::PinnedClass;
use molt_discovery::{NodeId, TargetMinor};
use molt_ir::FunctionSet;
use molt_ir::addressed_program::{
    AppCallableManifest, AppCallableRequirements, CompilerBodies, FunctionCallableFacts,
    admit_app_callable_requirements, visit_gpu_descriptor_body_symbols, write_complete_lease,
};
use molt_ir::backend_environment::BackendEnvironment;
use molt_ir::content_digest::CompilationCacheKey;
use molt_ir::ir::BackendIrDocument;
use molt_ir::ir::registry_catalog::{
    ModuleRegistryCatalog, ModuleRegistryCatalogRow, RegistryCatalogPacker,
};
use molt_ir::python_builtin_callables_generated::PYTHON_BUILTIN_CALLABLES;
use molt_ir::runtime_callable_symbols::RuntimeFnSet;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::lowering_model::refusals::RefusalKind;
use molt_source_capture::host;
use serde::{Deserialize, Serialize};

use self::codegen::CodegenCause;
use super::super::memory_guard::solve_memory_budget;
use super::program::{
    Admission, EntryGap, EntryGapCause, ImageProvider, ImageSearch, ProviderGap, ProviderRefusal,
};
use super::source_bodies::lowering_sites;
use super::{
    OwnerSession,
    application_entries::{self, EntryPackage},
    wire,
};
use crate::backend_process::cause_text::with_text;
use crate::backend_process::schedule::{LeastProfiles, Provided, StdlibProfile, StepError};
use crate::backend_process::syntax_facts::source_key;
use crate::backend_process::{
    BackendResources, BackendTarget, BackendTargetEmitRequest, NativeTargetOptions,
    emit_backend_target, read_bounded_request_bytes, stdin_request_limit_bytes,
};
use crate::backend_process::{
    ImageInput,
    client::{ClientRequests, Staged, stage_in},
};
use molt_backend::RuntimeCallableSymbols;
use molt_ir::backend_product::LoadedBackendProduct;
use tempfile::NamedTempFile;

use library::Body;
pub(in crate::backend_process) use library::{
    CModules, Library, LibraryRequest, LibraryUse, write_library,
};
use molt_ir::tir::final_program::FinalOutput;

/// The name of the row that the application enters.
const MAIN: &str = "__main__";

/// How the program starts its first module.
#[derive(Clone, Copy)]
enum Start {
    /// A file: its body runs as `__main__` with no spec.
    Script,
    /// A module that the import system finds by name and runs as `__main__`.
    Module,
}

struct Target<'a> {
    /// The absolute directory in which the build keeps what it makes.
    store: &'a str,
    minor: TargetMinor,
    sys_platform: Option<&'a str>,
    version_micro: u8,
    version_release: &'a str,
    version_serial: u8,
}

/// Why the solve gave no image.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case", tag = "cause", content = "detail")]
enum Unsealed {
    /// The search has no answer for a module.
    Source { module: String, gap: ProviderGap },
    /// The program or the runtime needs this module, and it has no body.
    MissingRoot { module: String, state: RootRefusal },
    /// The runtime needs this module, and the SDK has no source of it.
    MissingStartup(String),
    /// A reached operation has no result, and no proof that it raises.
    NoResult {
        operation: ResultKind,
        module: String,
        source: wire::SourceKey,
    },
    /// The solve needs more memory than this build may use.
    Memory(Exhausted),
    /// The compiler broke its own rule for a solve.
    Fault(String),
}

impl Unsealed {
    fn new(refusal: ImageRefusal, sources: &mut ExecutionSources<'_>, starts: &[String]) -> Self {
        let fault = |rule: &str| Self::Fault(rule.to_owned());
        match refusal {
            ImageRefusal::SourceFailure { module, reason } => match sources.gap.take() {
                Some(gap) => Self::Source {
                    module: module.into(),
                    gap,
                },
                None => Self::Fault(format!("{module}: {reason}")),
            },
            // The program names only its entry and the package of that entry.
            ImageRefusal::MissingRoot(module, RootRefusal::Absent)
                if *module != *MAIN && !starts.iter().any(|start| **start == *module) =>
            {
                Self::MissingStartup(module.into())
            }
            ImageRefusal::MissingRoot(module, state) => Self::MissingRoot {
                module: module.into(),
                state,
            },
            ImageRefusal::Bottom(Bottom { source, node, kind }) => {
                let Some((module, source)) = sources.search.origin(source) else {
                    return fault("an operation has no source");
                };
                Self::NoResult {
                    operation: kind,
                    module: module.to_owned(),
                    source: source_key(source.tree().source_key(node)),
                }
            }
            ImageRefusal::ConflictingProvider(module) => {
                Self::Fault(format!("{module} has two sources"))
            }
            ImageRefusal::ConflictingMember { owner, name } => {
                Self::Fault(format!("{owner}.{name} has two native members"))
            }
            ImageRefusal::Exhausted(why) => Self::Memory(why),
            ImageRefusal::Unfinished => fault("the solve did not finish"),
            ImageRefusal::Extended => fault("the solve started before its last request"),
        }
    }
}

/// Why an image gives no program. One build reports each cause that it has.
#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "detail")]
enum Refusal {
    /// The solve gave no image.
    Unsealed(Unsealed),
    /// A source or a provider changed after its capture, so the image is not
    /// of the files that are there now.
    Changed(String),
    /// The search and the solve, two stages of the compiler, do not have one
    /// source of this module.
    Disagreement(String),
    /// The runtime starts with this module, and the SDK has no source of it.
    Startup(String),
    /// The module is a compiled extension that no manifest qualifies.
    CompiledExtension(String),
    /// Third-party code that is not the program's to compile.
    UnadmittedPackage(Unadmitted),
    /// The entry is no module of the image, or it has no body.
    Entry(String),
    /// `-m` names a module that no source of this search starts.
    EntryModule(EntryGap),
    /// The first file is no program: its syntax, or a construct with no code.
    EntrySource(Box<wire::ProgramRefusedSource>),
    /// As `EntrySource`, but only the compiler's own parser says so. Its text
    /// is not that of CPython.
    Undiagnosed(Box<wire::ProgramRefusedSource>),
    /// An imported module does not parse, or has a construct with no code. The
    /// registry has no row that can raise its error.
    Source(Box<wire::ProgramRefusedSource>),
    /// The program imports its first file by the name of the search. CPython
    /// runs that body again as a second module; no row here is that module.
    EntryImported(String),
    /// A link gives a file or a portion a real path that is not text.
    Path(#[serde(serialize_with = "path_text")] PathBuf),
    /// The names of the program do not fit one registry image.
    RegistryLimit(RegistryLimit),
    /// The compiler wrote rows that contradict each other.
    Registry(String),
    /// The application entries, or the admission of the whole program.
    Program(String),
    /// The linked runtime supplied no admitted set of callable entries.
    RuntimeEntries(String),
    /// The code generator gave no object of the whole program.
    Codegen(Vec<CodegenCause>),
    /// The program reaches entries that its runtime does not have.
    RuntimeMissing(Vec<MissingEntry>),
    /// One module has no body. On the wire this is the cause itself.
    #[serde(untagged)]
    Module(Uncompiled),
}

/// Why one source has no body. No fact of a program is in it, so the library
/// keeps the value, and each program that imports the module reports it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "detail")]
enum Uncompiled {
    /// The compiler does not read a source of its own library.
    PinnedSource(Box<wire::ProgramRefusedSource>),
    /// Two code objects of a source need one symbol.
    Symbols(String),
    /// The front end lowers no initializer for the source: each site, with
    /// its reason.
    Lowering {
        module: String,
        sites: Vec<wire::LoweringSite>,
    },
    /// The compiler unwound, on one source if it names one. No part of the
    /// image can be used.
    InternalFault {
        module: Option<String>,
        message: String,
    },
    /// An image cannot hold a module of the library. A fault of the search makes
    /// no library, so none is here.
    Unanswered {
        module: String,
        gap: ProviderRefusal,
    },
    /// The compiler wrote no body from what the front end lowered.
    Initializer {
        module: String,
        step: BodyStep,
        message: String,
    },
    /// The code generator gave no object of the body.
    Codegen {
        module: String,
        causes: Vec<CodegenCause>,
    },
}

/// The step of the compiler that wrote no body.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BodyStep {
    /// The lowered functions, as the document of one module.
    Document,
    /// The code objects that own a slot, and their numbers.
    CodeSlots,
    /// The registry row of the module.
    Registry,
    /// The declaration that a program links.
    Declaration,
}

impl BodyStep {
    fn failed(self, module: &str, message: impl std::fmt::Display) -> Uncompiled {
        Uncompiled::Initializer {
            module: module.to_owned(),
            step: self,
            message: message.to_string(),
        }
    }
}

impl From<Uncompiled> for Refusal {
    fn from(cause: Uncompiled) -> Self {
        Self::Module(cause)
    }
}

impl Uncompiled {
    fn unwound(module: Option<&str>, panic: &(dyn std::any::Any + Send)) -> Self {
        Self::InternalFault {
            module: module.map(str::to_owned),
            message: panic_message(panic).to_owned(),
        }
    }

    /// As [`Refusal::is_fault`].
    fn is_fault(&self) -> bool {
        match self {
            Self::InternalFault { .. }
            | Self::Initializer { .. }
            | Self::Codegen { .. }
            | Self::Symbols(_)
            | Self::PinnedSource(_) => true,
            Self::Unanswered { .. } | Self::Lowering { .. } => false,
        }
    }
}

/// The program compiles third-party code only for a direct import of its entry,
/// or when the request admits the package.
#[derive(Serialize)]
struct Unadmitted {
    /// The first module that asked. None: the runtime or unseen code did.
    importer: Option<String>,
    imported: String,
    /// The value of the request's field of this name that admits the import.
    external_packages: String,
}

#[derive(Debug, PartialEq, Serialize)]
struct MissingEntry {
    entry: RuntimeFn,
    /// The smallest profile that has the entry. No profile of this target
    /// may have it.
    least_profile: Option<StdlibProfile>,
}

/// Where the runtime of a program comes from.
pub(in crate::backend_process) struct Runtime<'a> {
    pub(in crate::backend_process) least_profiles: &'a LeastProfiles,
    /// The entries that the program reaches choose the runtime. Without this,
    /// the environment names it before the solve.
    pub(in crate::backend_process) choose: Option<ChooseRuntime<'a>>,
}

pub(in crate::backend_process) type ChooseRuntime<'a> =
    &'a dyn Fn(&BTreeSet<RuntimeFn>) -> Result<Provided<'a>, StepError>;

/// Why a request gives no image.
pub(in crate::backend_process) enum Stop {
    /// The report has the causes.
    Image(io::Error),
    /// The step gave no runtime for the entries that the program reaches.
    Runtime(StepError),
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Image(error)
    }
}

/// A limit of the registry that the names of a program can pass.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum RegistryLimit {
    /// No seed gives each module name its own slot.
    NameHash,
    /// A table is larger than a 32-bit span.
    Span,
}

impl From<RegistryPackError> for Refusal {
    fn from(error: RegistryPackError) -> Self {
        match error {
            RegistryPackError::NoHashSeed => Self::RegistryLimit(RegistryLimit::NameHash),
            RegistryPackError::SpanOverflow => Self::RegistryLimit(RegistryLimit::Span),
            RegistryPackError::Layout(_)
            | RegistryPackError::Structure(_)
            | RegistryPackError::Schema(_)
            | RegistryPackError::Digest
            | RegistryPackError::RowNameOrder
            | RegistryPackError::Kind { .. }
            | RegistryPackError::Flags { .. }
            | RegistryPackError::Ownership(_)
            | RegistryPackError::AliasCycle(_)
            | RegistryPackError::AliasTarget(_) => Self::Registry(error.to_string()),
        }
    }
}

/// What a panic said.
pub(in crate::backend_process) fn panic_message(panic: &(dyn std::any::Any + Send)) -> &str {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    text.or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("non-string panic payload")
}

impl Refusal {
    /// The compiler or its toolchain failed. No program can cause or repair
    /// this, so a build that has one was not refused.
    fn is_fault(&self) -> bool {
        match self {
            Self::Module(cause) => cause.is_fault(),
            Self::Unsealed(Unsealed::Source { gap, .. }) => matches!(gap, ProviderGap::Fault(_)),
            Self::Registry(_)
            | Self::Program(_)
            | Self::Codegen(_)
            | Self::RuntimeEntries(_)
            | Self::Startup(_)
            | Self::Disagreement(_)
            | Self::Changed(_)
            | Self::Path(_)
            | Self::Unsealed(
                Unsealed::Fault(_) | Unsealed::MissingStartup(_) | Unsealed::Memory(_),
            ) => true,
            Self::Unsealed(Unsealed::MissingRoot { .. } | Unsealed::NoResult { .. })
            | Self::CompiledExtension(_)
            | Self::UnadmittedPackage(_)
            | Self::Entry(_)
            | Self::EntryModule(_)
            | Self::EntrySource(_)
            | Self::Undiagnosed(_)
            | Self::Source(_)
            | Self::EntryImported(_)
            | Self::RegistryLimit(_)
            | Self::RuntimeMissing(_) => false,
        }
    }
}

/// Runtime startup publishes the selected callables on builtins. The
/// defining module may differ from the owner of the public binding.
struct Startup {
    providers: Vec<&'static str>,
    members: Vec<NativeMember<'static>>,
}

impl Startup {
    fn new(minor: TargetMinor) -> Self {
        let mut providers = vec![BUILTINS_MODULE_NAME, RuntimeRoot::Sys.name()];
        let mut members = Vec::new();
        for row in PYTHON_BUILTIN_CALLABLES {
            if row.since_minor <= i64::from(minor.minor()) {
                providers.push(row.python_module);
                members.push(NativeMember::callable(row.python_name));
            }
        }
        providers.sort_unstable();
        providers.dedup();
        Self { providers, members }
    }
}

/// Python initializes a program under its execution name, even when
/// the path search selected it as a different module. Keep the provider
/// key for capture checks and __spec__, never for solving __name__.
struct ExecutionSources<'a> {
    search: &'a mut dyn ImageSearch,
    entry: &'a str,
    /// The first module without an answer. It ends the solve.
    gap: Option<ProviderGap>,
    /// Each module that the search did not admit, and its first request.
    unadmitted: BTreeMap<String, Use>,
    /// The start of this solve, if the request asked for progress.
    progress: Option<Instant>,
}

impl ExecutionSources<'_> {
    /// The entry admitted a module after another module was refused it. The
    /// earlier answer is wrong, so the solve starts again with this search.
    fn superseded(&self) -> bool {
        let mut names = self.unadmitted.keys();
        names.any(|name| !matches!(self.search.provider(name), Some(ImageProvider::Unadmitted)))
    }

    /// One refusal for each package that the request can admit.
    fn refusals(&self) -> Vec<Refusal> {
        let mut packages = BTreeMap::new();
        for (name, usage) in &self.unadmitted {
            let package = name.split('.').next().unwrap_or(name);
            packages.entry(package).or_insert((name, usage));
        }
        packages
            .into_iter()
            .map(|(package, (name, usage))| {
                Refusal::UnadmittedPackage(Unadmitted {
                    importer: match usage {
                        Use::Import(id) => self.search.origin(*id).map(|(name, _)| name.to_owned()),
                        _ => None,
                    },
                    imported: name.clone(),
                    external_packages: package.to_owned(),
                })
            })
            .collect()
    }
}

impl Sources for ExecutionSources<'_> {
    fn access(&self, usage: Use) -> Access {
        self.search.access(usage)
    }

    fn load(&mut self, name: &str, usage: Use) -> Load {
        let name = if name == MAIN { self.entry } else { name };
        let answer = self.search.select(name, usage).unwrap_or_else(|gap| {
            self.gap.get_or_insert(gap);
            Load::Failed("no answer".into())
        });
        if matches!(answer, Load::Excluded)
            && matches!(self.search.provider(name), Some(ImageProvider::Unadmitted))
        {
            self.unadmitted.entry(name.to_owned()).or_insert(usage);
        }
        answer
    }

    fn pulse(&mut self, pulse: &Pulse) {
        if let Some(started) = self.progress {
            let kib = |bytes: usize| bytes / 1024;
            let [copy_edges, load_edges, store_edges, call_edges] = pulse.edges;
            Progress::Solving {
                seconds: started.elapsed().as_secs_f64(),
                settled: pulse.settled,
                steps: pulse.steps,
                words: pulse.words,
                fed: pulse.fed,
                cycle_visits: pulse.cycle_visits,
                cycles: pulse.cycles,
                values: pulse.values,
                objects: pulse.objects,
                cells: pulse.cells,
                held: pulse.held,
                copy_edges,
                load_edges,
                store_edges,
                call_edges,
                queued: pulse.queued,
                missed: pulse.missed,
                twins: pulse.twins,
                finished: pulse.finished,
                unfed: pulse.unfed,
                set_kib: kib(pulse.set_bytes),
                edge_kib: kib(pulse.edge_bytes),
                watcher_kib: kib(pulse.watcher_bytes),
            }
            .write();
        }
    }
}

/// One row of the registry before the rows have their places.
struct Row {
    name: String,
    globals: Vec<String>,
    init_symbol: Option<String>,
    /// The module that `__main__` runs by name (`-m`). Its row gives
    /// `__main__` its spec. A script has none.
    runs: Option<String>,
    flags: u8,
    kind: RegistryKind,
    origin: String,
    portions: Vec<String>,
    /// The source file that this row names. A module of the library reports a
    /// fixed path that is no file, so it has none.
    file: Option<SourceFile>,
}

/// What the program carries of one source file, so that a traceback shows its
/// lines with no grant to read files. A module of the toolchain reports a path
/// of no file, so it has none.
#[derive(Clone, Copy)]
pub(super) struct SourceFile {
    pub(super) sha256: [u8; 32],
    pub(super) text_is_bytes: bool,
}

/// The symbol of a module's initializer and the prefix of the symbols of
/// its code objects. The name stays whole, so two modules never share one.
fn symbols(module: &str) -> (String, String) {
    (format!("pyinit.{module}"), format!("py.{module}."))
}

fn text(path: &Path) -> Result<String, Refusal> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Refusal::Path(path.to_owned()))
}

/// One module of the image, as its row names it.
struct Unit<'a> {
    /// The name of the row. The first module of a program is `__main__`.
    name: &'a str,
    /// The name under which the search found the source.
    found: &'a str,
    id: SourceId,
    source: &'a ProgramSource,
    /// Of the bytes of the source.
    sha256: &'a [u8; 32],
    /// The file that the code of the module reports.
    file: Option<SourceFile>,
    stdlib: bool,
    /// CPython implements the module in C. Its spec and its attributes are
    /// those of a built-in module.
    builtin: bool,
    filename: &'a str,
    is_package: bool,
    /// Class statements that bind a class the runtime already owns. The
    /// capture, the name and the pinned release select them.
    pinned_classes: &'a [(NodeId, PinnedClass)],
    /// How the program starts this module, when it is the first one.
    start: Option<Start>,
}

struct BoundModule {
    symbol: String,
    bodies: CompilerBodies,
    globals: Vec<String>,
    lost: LostSites,
}

/// How many sites of one source stay a generic operation, by the fact that the
/// front end does not have. The code is right, and slower than with the fact.
type LostSites = BTreeMap<MissingClassFact, usize>;

fn lost_sites(declines: &[DeclinedClassFact]) -> LostSites {
    let mut sites = LostSites::new();
    for site in declines {
        *sites.entry(site.missing).or_default() += 1;
    }
    sites
}

/// The lost sites of one module, or of the texts that one module compiles.
#[derive(Serialize)]
struct LostFacts {
    module: String,
    sites: LostSites,
}

/// One spelling order binds the body, its nested code and its registry row.
/// The worker admits the bodies while it holds them.
fn lower(unit: &Unit<'_>, target: &Target<'_>) -> Result<BoundModule, Uncompiled> {
    let Unit {
        name,
        source,
        filename,
        pinned_classes,
        start,
        ..
    } = *unit;
    let (symbol, prefix) = symbols(name);
    let reserved = reserve_code_symbols(source, &prefix)
        .ok_or_else(|| Uncompiled::Symbols(name.to_owned()))?;
    let code_symbols = reserved
        .iter()
        .map(|(site, symbol)| (*site, symbol.as_str()))
        .collect();
    // No row of the registry is fixed, so each import runs the import
    // system and each hook sees its frame.
    let fixed_rows = BTreeMap::new();
    let imports = ModuleImportPolicy {
        fixed_rows: &fixed_rows,
        hook: ImportHook::ObserveFrame,
    };
    // A native provider owns its namespace. A source layout alone proves
    // neither absence of writers nor initialization before a read.
    let globals = if unit.builtin {
        Vec::new()
    } else {
        module_global_layout(source)
    };
    let frame_locals_may_be_written = true;
    let initializer = lower_module_initializer(
        source,
        ModuleInitializerInput {
            target_sys_platform: target.sys_platform,
            module: name,
            symbol: &symbol,
            filename,
            entry: if start.is_some() {
                ModuleEntry::Main
            } else {
                ModuleEntry::Imported
            },
            code_symbols: &code_symbols,
            imports,
            global_layout: &globals,
            frame_locals_may_be_written,
            own_namespace_deletes: &[],
            pinned_classes,
        },
    )
    .map_err(|refusal| Uncompiled::Lowering {
        module: name.to_owned(),
        sites: lowering_sites(source, &refusal),
    })?;
    let failed = |message: String| BodyStep::Document.failed(name, message);
    let lost = lost_sites(&initializer.declines);
    let (document, _) = initializer
        .into_document(imports, &globals, frame_locals_may_be_written)
        .map_err(|refusal| failed(format!("{refusal:?}")))?;
    Ok(BoundModule {
        symbol,
        bodies: CompilerBodies::admit(document.ir.functions).map_err(failed)?,
        globals,
        lost,
    })
}

/// CPython implements the module in C, or the runtime owns its namespace.
fn is_builtin(name: &str, stdlib: bool, c_modules: &[String]) -> bool {
    name == RuntimeRoot::Sys.name()
        || name == BUILTINS_MODULE_NAME
        || stdlib && c_modules.iter().any(|module| module == name)
}

/// The row of one source. `symbol` is that of its body, if the row has one.
fn source_row(unit: &Unit<'_>, globals: Vec<String>, symbol: Option<String>) -> Row {
    let mut flags = RegistryFlag::HasLocation.mask();
    if symbol.is_some() {
        flags |= RegistryFlag::HasBody.mask();
    }
    if unit.is_package {
        flags |= RegistryFlag::Package.mask();
    }
    if unit.stdlib {
        flags |= RegistryFlag::StdlibProvider.mask();
    }
    Row {
        name: unit.name.to_owned(),
        globals,
        init_symbol: symbol,
        runs: None,
        flags,
        kind: if unit.builtin {
            RegistryKind::RuntimeBuiltin
        } else {
            RegistryKind::Source
        },
        origin: unit.filename.to_owned(),
        portions: Vec::new(),
        file: unit.file,
    }
}

/// The row of a C module, which has no file.
fn c_row(name: &str, symbol: String) -> Row {
    Row {
        name: name.to_owned(),
        globals: Vec::new(),
        init_symbol: Some(symbol),
        runs: None,
        flags: RegistryFlag::HasBody.mask(),
        kind: RegistryKind::Extension,
        origin: format!("<static:{name}>"),
        portions: Vec::new(),
        file: None,
    }
}

/// The C modules that the image asks for, or that the C of another one imports,
/// each with what its own C imports.
fn c_modules<'a>(
    image: &'a Image<ProvidersOnly>,
    search: &'a dyn ImageSearch,
) -> BTreeMap<&'a str, &'a [ModuleName]> {
    let mut found = BTreeMap::new();
    let mut asked: Vec<_> = image.absent_names().collect();
    while let Some(name) = asked.pop() {
        if !found.contains_key(name)
            && let Some(ImageProvider::PinnedC(imports)) = search.provider(name)
        {
            found.insert(name, imports);
            asked.extend(imports.iter().map(ModuleName::as_str));
        }
    }
    found
}

/// The modules that only C imports, and that the image can have. The import of
/// any other one raises when the C runs it.
fn imports_of_c(image: &Image<ProvidersOnly>, search: &mut dyn ImageSearch) -> Vec<String> {
    let names: BTreeSet<_> = image.modules().map(|module| image.name(module)).collect();
    let in_c = c_modules(image, search);
    let imports = in_c.values().copied().flatten().map(ModuleName::as_str);
    let missing: BTreeSet<_> = imports
        .filter(|name| !names.contains(name) && !in_c.contains_key(name))
        .map(str::to_owned)
        .collect();
    let given = |name: &String| {
        let found = search.select(name, Use::Root);
        !matches!(found, Ok(Load::Absent | Load::Excluded))
    };
    missing.into_iter().filter(given).collect()
}

/// Seal: the rows in the order of their names, as the registry image.
fn catalogue(mut rows: Vec<Row>) -> ModuleRegistryCatalog {
    rows.sort_by(|left, right| left.name.cmp(&right.name));
    let mut digest = CompilationCacheKey::new(b"image-module-registry");
    let parents: Vec<Option<u32>> = rows
        .iter()
        .map(|row| {
            let (parent, _) = row.name.rsplit_once('.')?;
            rows.binary_search_by(|other| other.name.as_str().cmp(parent))
                .ok()
                .map(|index| index as u32)
        })
        .collect();
    let targets: Vec<Option<u32>> = rows
        .iter()
        .map(|row| {
            let runs = row.runs.as_deref()?;
            let index = rows
                .binary_search_by(|other| other.name.as_str().cmp(runs))
                .expect("the entry has its own row");
            Some(index as u32)
        })
        .collect();
    let catalog_rows = rows
        .into_iter()
        .zip(parents)
        .zip(targets)
        .map(|((row, parent), alias_target)| {
            let runtime_root = RuntimeRoot::ALL
                .iter()
                .find(|root| root.name() == row.name)
                .map(|root| root.index());
            digest.field(b"name", row.name.as_bytes());
            digest.field(b"kind", &[row.kind.code(), row.flags]);
            digest.field(
                b"init",
                row.init_symbol.as_deref().unwrap_or_default().as_bytes(),
            );
            digest.field(b"runs", row.runs.as_deref().unwrap_or_default().as_bytes());
            digest.field(b"origin", row.origin.as_bytes());
            for portion in &row.portions {
                digest.field(b"portion", portion.as_bytes());
            }
            for global in &row.globals {
                digest.field(b"global", global.as_bytes());
            }
            ModuleRegistryCatalogRow {
                name: row.name,
                init_symbol: row.init_symbol,
                parent,
                alias_target,
                kind: row.kind.code(),
                flags: row.flags,
                runtime_root,
                origin: row.origin,
                portions: row.portions,
                globals: row.globals,
                static_cells: None,
                builtins: [0; 4],
            }
        })
        .collect();
    ModuleRegistryCatalog {
        schema: MODULE_REGISTRY_SCHEMA_VERSION,
        registry_digest: digest.finish_hex(),
        roots_fingerprint: RUNTIME_ROOTS_FINGERPRINT,
        manifest_fingerprint: INTRINSIC_MANIFEST_FINGERPRINT,
        catalog_rows,
    }
}

/// What the lowering leaves of an image: no tree, no source and no answer of
/// the solve.
#[derive(Default)]
struct Lowered<'l> {
    rows: Vec<Row>,
    bodies: CompilerBodies,
    /// The initializer of the first module.
    entry: Option<String>,
    /// The initializer of `sys`, when the image has that module.
    system: Option<String>,
    /// The calls of `eval` and `exec` that find no compiled text.
    text_misses: Vec<texts::Miss>,
    /// The operations of the entry that install the compiled texts.
    text_table: Vec<molt_ir::OpIR>,
    /// The modules whose bodies the program links.
    linked: Vec<&'l Body>,
    /// What the bodies of the image lost, the linked ones included.
    lost_facts: Vec<LostFacts>,
}

impl Lowered<'_> {
    fn lose(&mut self, module: &str, sites: LostSites) {
        if !sites.is_empty() {
            self.lost_facts.push(LostFacts {
                module: module.to_owned(),
                sites,
            });
        }
    }
}

/// The catalogue sorts rows by name. Only sources have an initializer,
/// and their relative order determines function order.
struct Namespace<'a> {
    name: &'a str,
    portions: Vec<String>,
}

struct Plan<'a> {
    sources: Vec<Unit<'a>>,
    namespaces: Vec<Namespace<'a>>,
    /// The library has their bodies.
    c_modules: Vec<&'a str>,
    /// What each `eval` and `exec` call can run.
    texts: Vec<texts::Site>,
    refusals: Vec<Refusal>,
}

/// Why the compiler does not read the file that the search found for `name`.
fn unread(search: &dyn ImageSearch, name: &str) -> Refusal {
    match search.provider(name) {
        Some(ImageProvider::Extension) => Refusal::CompiledExtension(name.to_owned()),
        Some(ImageProvider::Invalid { source, owner }) => match source {
            Ok(source) if owner == RootOwner::Toolchain => Uncompiled::PinnedSource(source).into(),
            Ok(source) => Refusal::Source(source),
            Err(path) => Refusal::Path(path.to_owned()),
        },
        _ => Refusal::Disagreement(name.to_owned()),
    }
}

/// Why the solve gave no image. For a module that the program starts with, the
/// origin of its file says if the program is at fault.
fn unsealed(
    refusal: ImageRefusal,
    sources: &mut ExecutionSources<'_>,
    starts: &[String],
) -> Refusal {
    match refusal {
        ImageRefusal::MissingRoot(name, RootRefusal::Invalid) => unread(&*sources.search, &name),
        refusal => Refusal::Unsealed(Unsealed::new(refusal, sources, starts)),
    }
}

fn plan<'a>(
    image: &'a Image<ProvidersOnly>,
    search: &'a dyn ImageSearch,
    entry: &'a str,
    start: Start,
    c_modules: &[String],
    mut refusals: Vec<Refusal>,
    text_callers: &[TextCaller],
) -> Plan<'a> {
    // The registry has no row that can replay a syntax diagnostic.
    refusals.extend(image.invalid().iter().map(|name| unread(search, name)));
    let mut sources = Vec::with_capacity(image.modules().count());
    let mut namespaces = Vec::new();
    let mut saw_entry = false;
    for module in image.modules() {
        let name = image.name(module);
        let start = (name == MAIN).then_some(start);
        saw_entry |= start.is_some();
        let found = if start.is_some() { entry } else { name };
        if start.is_none() && name == entry {
            // Importing the script by its search name runs that body twice.
            refusals.push(Refusal::EntryImported(name.to_owned()));
            continue;
        }
        match (search.provider(found), image.source(module)) {
            (
                Some(ImageProvider::Source {
                    id,
                    name: provided,
                    filename,
                    is_package,
                    stdlib,
                    pinned_classes,
                    sha256,
                    file,
                }),
                Some(source),
            ) if image.source_id(module) == Some(id) && provided == found => {
                if let Some(filename) = filename.to_str() {
                    sources.push(Unit {
                        name,
                        id,
                        found,
                        source,
                        sha256,
                        file,
                        filename,
                        is_package,
                        stdlib,
                        builtin: is_builtin(name, stdlib, c_modules),
                        pinned_classes,
                        start,
                    });
                } else {
                    refusals.push(Refusal::Path(filename.to_owned()));
                }
            }
            (Some(ImageProvider::Namespace(_)), None) if start.is_some() => {
                refusals.push(Refusal::Entry(entry.to_owned()));
            }
            (Some(ImageProvider::Namespace(portions)), None) => {
                match portions.iter().map(|portion| text(portion)).collect() {
                    Ok(portions) => namespaces.push(Namespace { name, portions }),
                    Err(refusal) => refusals.push(refusal),
                }
            }
            _ => refusals.push(Refusal::Disagreement(found.to_owned())),
        }
    }
    if !saw_entry {
        refusals.push(Refusal::Entry(entry.to_owned()));
    }
    Plan {
        texts: texts::predict(&sources, text_callers),
        sources,
        namespaces,
        c_modules: self::c_modules(image, search).into_keys().collect(),
        refusals,
    }
}

/// No writer or shared publication state crosses a source boundary.
fn isolated<T, E: From<Uncompiled>>(
    module: &str,
    work: impl FnOnce() -> Result<T, E> + std::panic::UnwindSafe,
) -> Result<T, E> {
    std::panic::catch_unwind(work)
        .unwrap_or_else(|panic| Err(Uncompiled::unwound(Some(module), &*panic).into()))
}

/// Only a provisional assembly is mutable across this unwind boundary.
/// Its first failure destroys it.
fn attempt_source(
    assembly: &mut Result<Lowered<'_>, Vec<Refusal>>,
    module: &str,
    attempt: impl FnOnce(Option<&mut Lowered<'_>>) -> Result<(), Refusal>,
) {
    let Err(refusal) = isolated(
        module,
        std::panic::AssertUnwindSafe(|| attempt(assembly.as_mut().ok())),
    ) else {
        return;
    };
    match assembly {
        Ok(_) => *assembly = Err(vec![refusal]),
        Err(errors) => errors.push(refusal),
    }
}

fn lower_modules<'l>(
    plan: Plan<'_>,
    target: &Target<'_>,
    attempted: &mut usize,
    resources: &BackendResources,
    library: Option<&'l Library>,
) -> Result<Lowered<'l>, Vec<Refusal>> {
    let mut refusals = plan.refusals;
    let mut provided = Lowered {
        rows: Vec::with_capacity(plan.sources.len() + plan.namespaces.len()),
        ..Lowered::default()
    };
    // The library has the body of each module that no input of this program
    // changed, or the cause that it has none. Every other module is the
    // program's own.
    let mut sources = Vec::with_capacity(plan.sources.len());
    for unit in &plan.sources {
        let module = match library.and_then(|library| library.module(unit)) {
            None => {
                sources.push(unit);
                continue;
            }
            Some(Err(cause)) => {
                refusals.push(cause.clone().into());
                continue;
            }
            Some(Ok(module)) => module,
        };
        let symbol = &module.initializer.name;
        if unit.name == RuntimeRoot::Sys.name() {
            provided.system = Some(symbol.clone());
        }
        let globals = module.globals.clone();
        provided
            .rows
            .push(source_row(unit, globals, Some(symbol.clone())));
        provided.linked.push(module);
        provided.lose(unit.name, module.lost.clone());
    }
    for name in plan.c_modules {
        match library.and_then(|library| library.c_module(name)) {
            Some(Ok(module)) => {
                let row = c_row(name, module.initializer.name.clone());
                provided.rows.push(row);
                provided.linked.push(module);
            }
            Some(Err(cause)) => refusals.push(cause.clone().into()),
            None => refusals.push(Refusal::Disagreement(name.to_owned())),
        }
    }
    let mut assembly = if refusals.is_empty() {
        Ok(provided)
    } else {
        Err(refusals)
    };
    // Limit in-flight source products even when a failure arrives late.
    // Workers borrow held syntax. Only this ordered fold appends bodies,
    // independently of worker completion order.
    let budget =
        molt_backend::tir::pipeline_cache::tir_optimization_resource_plan(&resources.environment);
    let mut remaining = sources.as_slice();
    while !remaining.is_empty() {
        let keep = assembly.is_ok();
        // Once blocked, workers retain only independent errors. Feed them
        // the whole suffix so a large source need not stall the next batch.
        let len = if keep {
            remaining.len().min(budget.threads)
        } else {
            remaining.len()
        };
        let (wave, rest) = remaining.split_at(len);
        remaining = rest;
        let answers = resources.thread_pools.map_admitted(budget, wave, |unit| {
            isolated(unit.name, || lower(unit, target)).map(|body| keep.then_some(body))
        });
        *attempted += answers.len();
        for (unit, answer) in wave.iter().zip(answers) {
            attempt_source(&mut assembly, unit.name, |output| {
                let (
                    Some(output),
                    Some(BoundModule {
                        symbol,
                        bodies,
                        globals,
                        lost,
                    }),
                ) = (output, answer?)
                else {
                    return Ok(());
                };
                output.bodies.append(bodies);
                output.lose(unit.name, lost);
                if unit.name == MAIN {
                    output.entry = Some(symbol.clone());
                } else if unit.name == RuntimeRoot::Sys.name() {
                    output.system = Some(symbol.clone());
                }
                let runs = match unit.start {
                    // The row describes the module that runs. The program
                    // has no second body for it.
                    Some(Start::Module) if unit.found != unit.name => {
                        output.rows.push(Row {
                            name: unit.found.to_owned(),
                            kind: RegistryKind::Source,
                            ..source_row(unit, Vec::new(), None)
                        });
                        Some(unit.found.to_owned())
                    }
                    _ => None,
                };
                output.rows.push(Row {
                    runs,
                    ..source_row(unit, globals, Some(symbol))
                });
                Ok(())
            });
        }
    }
    let mut lowered = assembly?;
    lowered
        .rows
        .extend(plan.namespaces.into_iter().map(|namespace| Row {
            name: namespace.name.to_owned(),
            globals: Vec::new(),
            init_symbol: None,
            runs: None,
            flags: RegistryFlag::Package.mask(),
            kind: RegistryKind::NamespaceParent,
            origin: String::new(),
            portions: namespace.portions,
            file: None,
        }));
    texts::install(&plan.sources, &plan.texts, target.minor, &mut lowered)
        .map_err(|fault| vec![fault])?;
    Ok(lowered)
}

/// The whole program: each module's row and initializer, the application
/// entries, the code slots and the registry, admitted as one. The callable
/// facts are in the order of its bodies.
fn program(
    lowered: Lowered<'_>,
    target: &Target<'_>,
) -> Result<(BackendIrDocument, Vec<FunctionCallableFacts>, SourceDigests), Refusal> {
    let Lowered {
        rows,
        bodies,
        entry: entry_symbol,
        system,
        text_misses: _,
        text_table,
        linked,
        lost_facts: _,
    } = lowered;
    let entry_symbol = entry_symbol.expect("plan admitted the entry and every source lowered");
    let linked_slots = linked.iter().flat_map(|module| &module.code_slots);
    let slots = bodies
        .code_slots(linked_slots.map(String::as_str))
        .map_err(Refusal::Program)?;
    // `-m` names a module. A dotted name has a package, which starts first.
    let package = rows
        .iter()
        .find(|row| row.name == MAIN)
        .and_then(|main| main.runs.as_deref()?.rsplit_once('.'))
        .map(|(package, _)| {
            rows.iter()
                .find(|row| row.name == package)
                .map(|row| match row.kind {
                    RegistryKind::NamespaceParent => EntryPackage::Namespace(package),
                    _ => EntryPackage::Source(package),
                })
                .ok_or_else(|| Refusal::Entry(package.to_owned()))
        })
        .transpose()?;
    // The entry calls the body of `sys`. Only the registry names the others.
    let called = linked
        .iter()
        .map(|body| &body.initializer)
        .filter(|initializer| Some(&initializer.name) == system.as_ref())
        .cloned()
        .collect();
    let mut registry_imports = vec![wire::ProgramApplicationImport {
        module: MAIN.to_owned(),
        symbol: entry_symbol.clone(),
    }];
    registry_imports.extend(system.iter().map(|symbol| wire::ProgramApplicationImport {
        module: RuntimeRoot::Sys.name().to_owned(),
        symbol: symbol.clone(),
    }));
    let entries = wire::ProgramApplicationEntries {
        store: target.store.to_owned(),
        // The program carries the entry bodies. No owner holds a copy.
        hold_for_link: false,
        version_micro: target.version_micro,
        version_release: target.version_release.to_owned(),
        version_serial: target.version_serial,
        code_slots: slots.len() as u64,
        entry_symbol,
        trampoline_target: None,
        sys_initializer: system,
        // The body of the pinned `multiprocessing.spawn` only defines names, so
        // a child that entered it would end and do nothing. No child starts
        // yet: `_posixsubprocess.fork_exec` refuses the call of the pinned
        // library in the parent (HF-1379). A child needs an entry that calls
        // `spawn.freeze_support` and runs the main body as `__mp_main__`
        // (HF-1186).
        spawn_initializer: None,
        registry_imports,
        source_imports: None,
    };
    let entries = application_entries::build(
        &entries,
        target.minor,
        text_table,
        application_entries::EntrySlots::Complete,
        package,
    )
    .map_err(Refusal::Program)?;
    let mut program = CompilerBodies::admit(entries).map_err(Refusal::Program)?;
    program.append(bodies);
    program.append(CompilerBodies::admit(called).map_err(Refusal::Program)?);
    let files: Vec<_> = rows
        .iter()
        .filter_map(|row| Some((row.name.clone(), row.file?)))
        .collect();
    let registry = ApplicationRegistryPacker::pack(catalogue(rows))?;
    let digests = SourceDigests::of(&registry, &files);
    let imports = linked
        .iter()
        .flat_map(|body| body.module_slots.iter().map(move |module| (body, module)));
    for (body, module) in imports {
        if registry.module_id(module).is_none() {
            return Err(Refusal::Program(format!(
                "`{}` reads the slot of `{module}`, which is not in the registry",
                body.initializer.name
            )));
        }
    }
    let callables = program.take_callables();
    let document = program
        .bind(Some(registry), slots)
        .map_err(Refusal::Program)?;
    Ok((document, callables, digests))
}

/// The data object of a program's source digests
/// (`molt_codegen_abi::MODULE_SOURCE_DIGESTS_SYMBOL`). It is an input of the
/// link and no part of the program's object.
#[derive(Clone, Default)]
pub(in crate::backend_process) struct SourceDigests {
    registry: [u8; 16],
    rows: Vec<u8>,
}

impl SourceDigests {
    fn of(registry: &molt_ir::ModuleRegistryIR, files: &[(String, SourceFile)]) -> Self {
        let layout = module_registry::RegistryLayout::read(&registry.blob);
        let mut rows = Vec::with_capacity(files.len() * RegistryWireSourceDigest::BYTES);
        for (name, file) in files {
            let row = registry.module_id(name).expect("the registry has each row");
            let digest = RegistryWireSourceDigest {
                row: row.index() as u32,
                sha256: file.sha256,
                text_is_bytes: file.text_is_bytes.into(),
            };
            rows.extend(digest.encode());
        }
        Self {
            registry: layout.expect("the packer wrote a registry").digest,
            rows,
        }
    }

    /// The object. A program that may not show its source lines has no row.
    pub(in crate::backend_process) fn image(&self, hides_source_lines: bool) -> Vec<u8> {
        let rows = if hides_source_lines {
            &[][..]
        } else {
            &self.rows
        };
        let header = RegistryWireSourceDigests {
            registry: self.registry,
            count: (rows.len() / RegistryWireSourceDigest::BYTES) as u32,
        };
        [&header.encode()[..], rows].concat()
    }
}

/// One program, as the build names it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::backend_process) struct Request {
    pub(in crate::backend_process) target_minor: u8,
    pub(in crate::backend_process) target_sys_platform: Option<String>,
    pub(in crate::backend_process) version_micro: u8,
    pub(in crate::backend_process) version_release: String,
    pub(in crate::backend_process) version_serial: u8,
    /// The absolute directory in which the build keeps what it makes.
    pub(in crate::backend_process) store: String,
    pub(in crate::backend_process) filesystem: wire::ProgramFilesystemInputs,
    pub(in crate::backend_process) output: ImageDestination,
    /// Also list each potential native and open dispatch. The report always
    /// lists the imports whose target, anchor or export has no known name.
    #[serde(default)]
    pub(in crate::backend_process) trace_imports: bool,
    /// Write a line to stderr when each stage ends, as [`Progress`] has it.
    #[serde(default)]
    pub(in crate::backend_process) progress: bool,
}

/// The files that one image gives, and at least one of them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::backend_process) struct ImageDestination {
    pub(in crate::backend_process) object: Option<PathBuf>,
    pub(in crate::backend_process) rows: Option<Rows>,
}

/// The file of the program for the reference judge, in one of two forms.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::backend_process) enum Rows {
    /// The document that code generation reads: a complete lease of bodies
    /// before TIR. Its reader can run the program after each pass.
    Source(PathBuf),
    /// The TIR that the object is made from (`molt_ir::tir::final_program`).
    /// Only a request with an object has it, and `late_tir.digest` is its digest.
    Final(PathBuf),
}

impl Rows {
    pub(in crate::backend_process) fn path(&self) -> &PathBuf {
        let (Self::Source(path) | Self::Final(path)) = self;
        path
    }

    /// The same form in another place.
    pub(in crate::backend_process) fn at(&self, path: PathBuf) -> Self {
        match self {
            Self::Source(_) => Self::Source(path),
            Self::Final(_) => Self::Final(path),
        }
    }
}

/// The last stage that one image entered, in route order.
#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reached {
    #[default]
    Admit,
    ImageBind,
    Seal,
    Published,
}

/// What one run did, with the time of each stage in microseconds.
#[derive(Default, Serialize)]
pub(in crate::backend_process) struct Report {
    entry: String,
    reached: Reached,
    modules: usize,
    /// Names that the program asks for and that have no source here.
    absent: usize,
    excluded: usize,
    invalid: usize,
    functions: usize,
    operations: usize,
    code_slots: usize,
    registry_rows: usize,
    /// Projection of the solved graph, including required import checks.
    plan_us: u64,
    open_natives: Vec<Box<str>>,
    /// The search of the roots, before the solve.
    admit_us: u64,
    /// The solve. It asks the search for each module that it reaches.
    bind_us: u64,
    seal_us: u64,
    /// Sources actually visited, including failed attempts.
    source_attempts: usize,
    lower_us: u64,
    /// The entries, the code slots, the registry and the admission.
    program_us: u64,
    /// The rows for a reader in another process, encoded into their file.
    write_us: u64,
    /// Count the resolved rows made available to the back end.
    open_us: u64,
    /// The entries that the runtime library defines, and their count.
    entries_us: u64,
    runtime_entries: usize,
    /// The back end: the admitted document to one object.
    publish_us: u64,
    /// Actual object producer. Rows and failed admission have no producer.
    #[serde(skip_serializing_if = "Option::is_none")]
    codegen: Option<crate::backend_process::origin::CodegenOrigin>,
    /// What the image took from the library of its receipt, if there is one.
    pub(in crate::backend_process) library: Option<LibraryUse>,
    /// The program that the object holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    late_tir: Option<crate::backend_process::origin::LateTirOrigin>,
    /// The object that the link reads.
    #[serde(skip)]
    pub(in crate::backend_process) object: Option<crate::backend_process::input::ContentIdentity>,
    /// The link reads them beside the object.
    #[serde(skip)]
    pub(in crate::backend_process) source_digests: SourceDigests,
    /// The memory of this process at the end of each stage.
    memory: Vec<Memory>,
    /// The end of the stage before this one, if the request asked for progress.
    #[serde(skip)]
    pub(in crate::backend_process) progress: Option<Instant>,
    open_import_sites: usize,
    native_import_sites: usize,
    /// The imports whose names the build cannot list. They refuse nothing:
    /// the run time resolves them among the modules of the image.
    unlistable: Vec<Unlistable>,
    /// The calls of `eval` and `exec` that refuse when they run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    text_misses: Vec<texts::Miss>,
    /// The sites that stay generic because the front end lacks a class fact.
    lost_facts: Vec<LostFacts>,
    /// What CPython warns about when it compiles the sources of the image.
    pub(in crate::backend_process) warnings: Vec<CompileWarning>,
    #[serde(serialize_with = "with_text")]
    refusals: Vec<Refusal>,
}

/// One warning of the compiler, with the text of the target's CPython.
#[derive(Serialize)]
pub(in crate::backend_process) struct CompileWarning {
    category: WarningCategory,
    message: String,
    path: String,
    line: u32,
    col: u32,
    end_line: u32,
    end_col: u32,
}

#[derive(Clone, Copy, Debug, Serialize)]
enum WarningCategory {
    SyntaxWarning,
}

/// The first line that CPython prints for it.
impl std::fmt::Display for CompileWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (path, line) = (&self.path, self.line);
        write!(f, "{path}:{line}: {:?}: {}", self.category, self.message)
    }
}

/// The warnings of the target's release, module by module.
fn compile_warnings(sources: &[Unit<'_>], minor: u8) -> Vec<CompileWarning> {
    let rows = sources
        .iter()
        .flat_map(|unit| unit.source.warnings().iter().map(move |row| (unit, row)));
    rows.filter_map(|(unit, row)| {
        let (kind, name) = match row.kind {
            SourceWarningKind::FinallyExit(exit) => (
                RefusalKind::FinallyControlFlow,
                match exit {
                    ExitStatement::Return => "return",
                    ExitStatement::Break => "break",
                    ExitStatement::Continue => "continue",
                },
            ),
        };
        kind.minors().contains(minor).then(|| CompileWarning {
            category: WarningCategory::SyntaxWarning,
            message: kind.message(minor).replace("{}", name),
            path: unit.filename.to_owned(),
            line: row.position.line,
            col: row.position.col,
            end_line: row.position.end_line,
            end_col: row.position.end_col,
        })
    })
    .collect()
}

/// Keep each cause, including embedding roots which have no source operation.
#[derive(Serialize)]
struct Unlistable {
    cause: ImportCause,
    site: Option<ImportSite>,
}

#[derive(Serialize)]
struct ImportSite {
    module: String,
    operation: u32,
    source: wire::SourceKey,
}

impl Report {
    /// The program was refused, and no part of the compiler failed.
    pub(in crate::backend_process) fn refused(&self) -> bool {
        !self.refusals.is_empty() && !self.refusals.iter().any(Refusal::is_fault)
    }

    fn ended(&mut self, stage: Stage, detail: Option<Detail>) {
        self.memory.push(ended(&mut self.progress, stage, detail));
    }

    fn reject(&mut self, refusals: Vec<Refusal>) -> io::Error {
        self.refusals = refusals;
        let fault = self.refusals.iter().find(|cause| cause.is_fault());
        io::Error::other(
            fault.map(ToString::to_string).unwrap_or_else(|| {
                format!("{} refusals gave no image program", self.refusals.len())
            }),
        )
    }

    fn record_imports(&mut self, image: &Image<ProvidersOnly>) {
        self.open_import_sites = image.import_count(ImportCause::Open);
        self.native_import_sites = image.import_count(ImportCause::Native);
        self.unlistable = image
            .unlistable()
            .iter()
            .map(|row| Unlistable {
                cause: row.cause,
                site: row.site.map(|site| ImportSite {
                    module: image.name(site.module).to_owned(),
                    operation: site.op,
                    source: source_key(
                        image
                            .source(site.module)
                            .expect("source operation")
                            .tree()
                            .source_key(image.site_node(site)),
                    ),
                }),
            })
            .collect();
    }
}

/// The end of a stage. `before` is the end of the one before it, if the caller
/// asked for progress.
pub(in crate::backend_process) fn ended(
    before: &mut Option<Instant>,
    stage: Stage,
    detail: Option<Detail>,
) -> Memory {
    let kib = |bytes: Option<u64>| bytes.unwrap_or_default() / 1024;
    let memory = Memory {
        stage,
        resident_kib: kib(molt_host_process::current_process_rss_bytes()),
        peak_kib: kib(molt_host_process::current_process_peak_rss_bytes()),
    };
    if let Some(before) = before {
        let now = Instant::now();
        let seconds = now.duration_since(std::mem::replace(before, now));
        Progress::Ended {
            seconds: seconds.as_secs_f64(),
            memory: &memory,
            detail,
        }
        .write();
    }
    memory
}

/// A stage of one build. A stage that does not run has no row and no line. The
/// first two and the last are of `--build` only, and no image has a row of them.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::backend_process) enum Stage {
    /// Reading the receipt, and then providing the runtime that the project's
    /// config names.
    Toolchain,
    Sources,
    Admit,
    Bind,
    Seal,
    Plan,
    /// The runtime's entries, with the step that makes the runtime.
    Entries,
    Lower,
    Program,
    Open,
    Write,
    Publish,
    /// With the outputs in their places.
    Link,
}

/// The memory of this process at the end of one stage.
#[derive(Serialize)]
pub(in crate::backend_process) struct Memory {
    stage: Stage,
    /// What is resident at that moment. It holds freed blocks that the
    /// allocator kept, so it is an upper limit of what stays.
    resident_kib: u64,
    /// The largest resident size up to that moment. It never falls.
    peak_kib: u64,
}

/// One line of JSON on stderr. The reply has the same facts, but a build that
/// never ends gives none.
#[derive(Serialize)]
#[serde(tag = "progress", rename_all = "snake_case")]
enum Progress<'a> {
    Ended {
        /// The time since the line before, so these add up to the whole.
        seconds: f64,
        #[serde(flatten)]
        memory: &'a Memory,
        #[serde(flatten)]
        detail: Option<Detail>,
    },
    /// The counts of a solve that runs. `settled` comes once for each fixed
    /// point, before the check of its results.
    Solving {
        /// The time since this solve started.
        seconds: f64,
        settled: bool,
        steps: usize,
        words: u64,
        fed: u64,
        cycle_visits: usize,
        cycles: usize,
        values: usize,
        objects: usize,
        cells: usize,
        held: usize,
        copy_edges: usize,
        load_edges: usize,
        store_edges: usize,
        call_edges: usize,
        queued: usize,
        missed: usize,
        twins: usize,
        finished: usize,
        unfed: u64,
        set_kib: usize,
        edge_kib: usize,
        watcher_kib: usize,
    },
    /// The search changed under the solve, so this round starts from nothing.
    Restarted { round: usize },
}

/// What a stage tells of itself, beside its time and memory.
#[derive(Serialize)]
#[serde(untagged)]
pub(in crate::backend_process) enum Detail {
    Solved(Solved),
    Sealed(Sealed),
    Emitted(Emitted),
}

/// Where the publish stage spent its time.
#[derive(Serialize)]
pub(in crate::backend_process) struct Emitted {
    functions: usize,
    function_pass_seconds: f64,
    module_pass_seconds: f64,
    final_tir_seconds: f64,
    machine_code_seconds: f64,
}

impl From<molt_backend::EmitPhases> for Emitted {
    fn from(phases: molt_backend::EmitPhases) -> Self {
        Self {
            functions: phases.functions,
            function_pass_seconds: phases.function_passes.as_secs_f64(),
            module_pass_seconds: phases.module_passes.as_secs_f64(),
            final_tir_seconds: phases.final_tir.as_secs_f64(),
            machine_code_seconds: phases.machine_code.as_secs_f64(),
        }
    }
}

/// The search for the statements that ask for absent modules.
#[derive(Serialize)]
pub(in crate::backend_process) struct Sealed {
    absent_names: usize,
    absent_sites: usize,
    /// Reader links followed, each at most once for each name.
    absent_links: usize,
    absent_seconds: f64,
}

/// What one solve counted for its own report.
#[derive(Serialize)]
pub(in crate::backend_process) struct Solved {
    round: usize,
    modules: usize,
    steps: usize,
    /// The part that reads, parses and builds the extents of the sources.
    load_seconds: f64,
    /// The part that checks the results after the fixed point.
    check_seconds: f64,
}

impl Progress<'_> {
    /// A closed stderr does not stop a build.
    fn write(&self) {
        if let Ok(line) = serde_json::to_string(self) {
            let _ = writeln!(io::stderr().lock(), "{line}");
        }
    }
}

fn micros(duration: Duration) -> u64 {
    duration.as_micros().try_into().unwrap_or(u64::MAX)
}

fn stage(path: &Path) -> io::Result<(Staged, NamedTempFile)> {
    if path.file_name().is_none() || host::link_metadata(path).found()?.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("image requires a new file: {}", path.display()),
        ));
    }
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    stage_in(directory)
}

/// The program, and the runtime if the program chose it.
type Prepared<'a> = (
    (BackendIrDocument, AppCallableManifest),
    Option<Provided<'a>>,
);

fn prepare<'a>(
    plan: Plan<'_>,
    target: &Target<'_>,
    report: &mut Report,
    resources: &mut BackendResources,
    runtime: Runtime<'a>,
    library: Option<&Library>,
) -> Result<Prepared<'a>, Stop> {
    // Diagnose a lowering refusal before any associated runtime error.
    let bound = runtime.choose.is_none() && plan.refusals.is_empty();
    let entries = bound.then(|| runtime_entries(resources, report));
    let started = Instant::now();
    let attempts = &mut report.source_attempts;
    let lowered = lower_modules(plan, target, attempts, resources, library);
    report.lower_us = micros(started.elapsed());
    report.ended(Stage::Lower, None);
    let mut lowered = lowered.map_err(|refusals| report.reject(refusals))?;
    report.text_misses = std::mem::take(&mut lowered.text_misses);
    report.lost_facts = std::mem::take(&mut lowered.lost_facts);
    let started = Instant::now();
    report.registry_rows = lowered.rows.len();
    let linked = lowered.linked.clone();
    let c_rows = (lowered.rows.iter()).filter(|row| row.kind == RegistryKind::Extension);
    let c_modules = c_rows.map(|row| row.name.clone()).collect();
    report.library = library.map(|library| library.used(linked.len(), c_modules));
    let program = program(lowered, target);
    report.program_us = micros(started.elapsed());
    report.ended(Stage::Program, None);
    let (document, callables, digests) = program.map_err(|refusal| report.reject(vec![refusal]))?;
    report.source_digests = digests;
    let started = Instant::now();
    report.functions = document.ir.functions.len();
    report.operations = document
        .ir
        .functions
        .iter()
        .map(|function| function.ops.len())
        .sum();
    report.code_slots = document.code_slots.len();
    report.open_us = micros(started.elapsed());
    report.ended(Stage::Open, None);

    let (_, mut requirements) = live_requirements(&document, &callables, &resources.environment);
    for module in linked {
        requirements.append(&module.callables);
    }
    let reached = &requirements.intrinsic_entries | &requirements.builtin_trampolines;
    let chosen =
        (runtime.choose.map(|choose| choose(&reached)).transpose()).map_err(Stop::Runtime)?;
    let entries = match &chosen {
        None => entries.expect("only a clean plan produces a program"),
        Some(provided) => {
            provided.bind(resources);
            runtime_entries(resources, report)
        }
    };
    let entries = entries.map_err(|error| report.reject(vec![Refusal::RuntimeEntries(error)]))?;
    let admitted = entries.runtime_fn_set();
    report.runtime_entries = admitted.len();
    let missing = missing_entries(&reached, &admitted, runtime.least_profiles);
    if !missing.is_empty() {
        return Err(report.reject(vec![Refusal::RuntimeMissing(missing)]).into());
    }
    let callables = admit_app_callable_requirements(requirements, &resources.environment);
    Ok(((document, callables), chosen))
}

/// An object that names an absent entry does not link, and a name that the
/// program resolves later fails in the guest. Neither is a program.
fn missing_entries(
    reached: &BTreeSet<RuntimeFn>,
    admitted: &RuntimeFnSet,
    least_profiles: &LeastProfiles,
) -> Vec<MissingEntry> {
    let absent = reached.iter().filter(|&&entry| !admitted.contains(entry));
    absent
        .map(|&entry| MissingEntry {
            entry,
            least_profile: least_profiles.get(&entry).copied(),
        })
        .collect()
}

fn runtime_entries(
    resources: &BackendResources,
    report: &mut Report,
) -> Result<Arc<RuntimeCallableSymbols>, String> {
    let started = Instant::now();
    let entries = RuntimeCallableSymbols::try_capture(&resources.environment)
        .map_err(|error| error.to_string())
        .and_then(|symbols| {
            if symbols.admitted().is_none_or(|set| set.is_empty()) {
                return Err("missing or empty admitted runtime callable symbols".to_owned());
            }
            Ok(symbols)
        });
    report.entries_us = micros(started.elapsed());
    report.ended(Stage::Entries, None);
    entries
}

/// The initializers that the registry names, and what the bodies that they
/// reach ask of the runtime. Code generation starts from the same roots, so a
/// body that it drops asks for nothing. `builtins` publishes only what the
/// runtime has, so that is no request.
fn live_requirements(
    document: &BackendIrDocument,
    callables: &[FunctionCallableFacts],
    environment: &BackendEnvironment,
) -> (FunctionSet, AppCallableRequirements) {
    let functions = &document.ir.functions;
    let ids = molt_ir::function_table::function_ids_by_symbol(functions);
    // No row of an image names a body for a host.
    let roots = molt_ir::ir::application_roots(document.module_registry.as_ref(), [], |symbol| {
        ids.get(symbol).copied()
    });
    let mut requirements = AppCallableRequirements::default();
    let live = molt_backend::passes::reachable_functions(environment, functions, &roots);
    for id in live.iter() {
        callables[id.index()].contribute(&mut requirements, |name| ids.contains_key(name));
        visit_gpu_descriptor_body_symbols(&functions[id.index()], |symbol| {
            requirements.compiled_body_symbols.insert(symbol.to_owned());
        });
    }
    (roots, requirements)
}

fn publish(
    (document, callables): (BackendIrDocument, AppCallableManifest),
    unchanged: impl FnOnce() -> Result<(), String>,
    output: &ImageDestination,
    report: &mut Report,
    resources: &BackendResources,
    retained: Option<&LoadedBackendProduct>,
    library: Option<&Library>,
) -> io::Result<()> {
    let mut staged = Vec::with_capacity(2);
    let mut final_program = FinalOutput {
        sink: None,
        library: library.map(|library| library.final_tir()),
    };
    match &output.rows {
        Some(Rows::Source(path)) => {
            let started = Instant::now();
            let (guard, mut file) = stage(path)?;
            write_complete_lease(&document, &mut file)?;
            staged.push((file.into_temp_path(), path, guard));
            report.write_us = micros(started.elapsed());
            report.ended(Stage::Write, None);
        }
        Some(Rows::Final(path)) => {
            let (guard, file) = stage(path)?;
            let (file, place) = file.into_parts();
            staged.push((place, path, guard));
            final_program.sink = Some(file);
        }
        None => {}
    }
    let mut emitted = None;
    let started = Instant::now();
    if let Some(path) = &output.object {
        let (guard, file) = stage(path)?;
        let file = file.into_temp_path();
        let artifact = emit_backend_target(
            BackendTargetEmitRequest {
                document,
                callables: Some(callables),
                output_path: Some(
                    file.to_str()
                        .ok_or_else(|| io::Error::other("invalid staging path"))?,
                ),
                target: BackendTarget::Native(NativeTargetOptions {
                    target_triple: None,
                    output_kind: crate::backend_process::NativeArtifactKind::Object,
                }),
                final_program,
            },
            resources,
        );
        let artifact = artifact.map_err(|error| {
            let refused = error.get_ref();
            match refused.and_then(|error| error.downcast_ref::<NativeApplicationError>()) {
                Some(refused) => report.reject(vec![Refusal::Codegen(codegen::causes(refused))]),
                None => error,
            }
        })?;
        report.codegen = Some(artifact.codegen);
        report.late_tir = Some(crate::backend_process::origin::LateTirOrigin(
            artifact.late_tir,
        ));
        emitted = artifact.phases.map(|phases| Detail::Emitted(phases.into()));
        report.object = Some(artifact.output);
        staged.push((file, path, guard));
    }
    if let Err(cause) = unchanged() {
        report.refusals.push(Refusal::Changed(cause));
        return Err(io::Error::other("1 refusal gave no object"));
    }
    if let Some(product) = retained {
        product.verify_current().map_err(io::Error::other)?;
    }
    for (file, path, _guard) in staged {
        file.persist_noclobber(path).map_err(|error| error.error)?;
    }
    report.reached = Reached::Published;
    report.publish_us = micros(started.elapsed());
    report.ended(Stage::Publish, emitted);
    Ok(())
}

pub(in crate::backend_process) struct Attempt<'a> {
    pub(in crate::backend_process) report: Report,
    /// The runtime, if the program chose it.
    pub(in crate::backend_process) outcome: Result<Option<Provided<'a>>, Stop>,
}

/// Each image owns its source revision and all intermediate state. Nothing
/// from this request can answer a provider lookup in the next one. `reads`
/// takes what the search found, if this request gives an output. The caller
/// links the archive of `library` with the object.
pub(in crate::backend_process) fn compile_request<'a>(
    request: Request,
    resources: &mut BackendResources,
    retained: Option<&LoadedBackendProduct>,
    runtime: Runtime<'a>,
    library: Option<&Library>,
    reads: Option<&mut Reads>,
) -> io::Result<Attempt<'a>> {
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message.to_owned());
    let minor = TargetMinor::from_minor(request.target_minor)
        .ok_or_else(|| invalid("unsupported image target"))?;
    let start = match request.filesystem.selectors.as_slice() {
        [selector] if selector.kind == wire::ProgramEntrySelectorKind::File => Start::Script,
        [selector] if selector.kind == wire::ProgramEntrySelectorKind::Module => Start::Module,
        _ => return Err(invalid("an image has one entry selector")),
    };
    if request.output.object.is_none() && request.output.rows.is_none() {
        return Err(invalid("an image request names no output"));
    }
    if request.output.object.is_none() && matches!(request.output.rows, Some(Rows::Final(_))) {
        return Err(invalid("the final rows of an image need its object"));
    }
    if !Path::new(&request.store).is_absolute() {
        return Err(invalid("an image store is an absolute directory"));
    }
    if request.filesystem.upstream_stdlib.is_none() {
        return Err(invalid(
            "image startup requires the pinned upstream CPython Lib",
        ));
    }
    if request.filesystem.spawn_root.is_some() || !request.filesystem.machinery_roots.is_empty() {
        return Err(invalid(
            "image does not support spawn or import machinery roots",
        ));
    }
    let target = Target {
        store: &request.store,
        minor,
        sys_platform: request.target_sys_platform.as_deref(),
        version_micro: request.version_micro,
        version_release: &request.version_release,
        version_serial: request.version_serial,
    };
    let revision = wire::ProgramRevisionRequest {
        operation: 1,
        revision: 1,
        previous: None,
        target_minor: request.target_minor,
        target_sys_platform: request.target_sys_platform.clone(),
        initializers: None,
        callables: None,
        application_entries: None,
        filesystem: Some(request.filesystem),
    };
    let memory = solve_memory_budget(&resources.environment);
    let mut report = Report::default();
    let mut session = OwnerSession::default();
    let started = Instant::now();
    report.progress = request.progress.then_some(started);
    // A fault of any stage, code generation included, ends this image only.
    // Its report says how far the image came. The session dies with it.
    let work = std::panic::AssertUnwindSafe(|| {
        session.with_image_sources(&revision, |search, entries| {
            report.admit_us = micros(started.elapsed());
            report.ended(Stage::Admit, None);
            let entry = entries.first().ok_or("the search admitted no entry")?;
            report.entry.clone_from(entry);
            let package = matches!(
                search.provider(entry),
                Some(ImageProvider::Source {
                    is_package: true,
                    ..
                })
            );
            if matches!(start, Start::Module) && package {
                let gap = EntryGap {
                    entry: entry.clone(),
                    module: entry.clone(),
                    cause: EntryGapCause::Package,
                };
                return Ok(Err(report.reject(vec![Refusal::EntryModule(gap)]).into()));
            }
            let startup = Startup::new(minor);
            let filesystem = revision.filesystem.as_ref().expect("filesystem request");
            let roots: Vec<_> = filesystem
                .explicit_roots
                .iter()
                .chain(&filesystem.core_roots)
                .map(String::as_str)
                .collect();
            report.reached = Reached::ImageBind;
            let package = match start {
                Start::Module => entry
                    .rsplit_once('.')
                    .map(|(package, _)| package.to_owned()),
                Start::Script => None,
            };
            let starts: Vec<_> = package.into_iter().chain([MAIN.to_owned()]).collect();
            let sites = if request.trace_imports {
                ImportSites::All
            } else {
                ImportSites::Required
            };
            // Each new solve follows a new admission or a new root, so the last
            // one comes.
            let mut round = 1;
            // What the C of the image imports. The solver sees no C.
            let mut c_imports = BTreeSet::new();
            let (image, unadmitted, text_callers) = loop {
                let started = Instant::now();
                let mut sources = ExecutionSources {
                    search: &mut *search,
                    entry,
                    gap: None,
                    unadmitted: BTreeMap::new(),
                    progress: report.progress.map(|_| started),
                };
                let mut solver =
                    Solver::new(&mut sources, &startup.members, SolveOptions::default());
                solver.memory_budget(memory);
                if let Some(platform) = target.sys_platform {
                    solver.target_platform(platform);
                }
                solver.support(&startup.providers);
                solver.import_system(ImportEntries {
                    search: RuntimeCallable::molt_importlib_import_transaction,
                    namespace: RuntimeCallable::molt_importlib_path_finder_get_spec,
                });
                solver.support(&roots);
                solver.support(&Vec::from_iter(c_imports.iter().map(String::as_str)));
                solver.solve(&starts);
                let text_callers = solver.text_callers();
                report.bind_us += micros(started.elapsed());
                let solved = Solved {
                    round,
                    modules: solver.report().modules.len(),
                    steps: solver.report().steps,
                    load_seconds: solver.report().load.as_secs_f64(),
                    check_seconds: solver.report().check.as_secs_f64(),
                };
                report.ended(Stage::Bind, Some(Detail::Solved(solved)));
                let started = Instant::now();
                let image = solver
                    .seal_providers(sites)
                    .map_err(|refusal| unsealed(refusal, &mut sources, &starts));
                report.seal_us += micros(started.elapsed());
                let sealed = image.as_ref().ok().map(|image| {
                    let walk = image.absence_walk();
                    Detail::Sealed(Sealed {
                        absent_names: walk.names,
                        absent_sites: image.absent().len(),
                        absent_links: walk.links,
                        absent_seconds: walk.elapsed.as_secs_f64(),
                    })
                });
                report.ended(Stage::Seal, sealed);
                let superseded = sources.superseded();
                let unadmitted = sources.refusals();
                let known = c_imports.len();
                if let Ok(image) = &image {
                    c_imports.extend(imports_of_c(image, &mut *search));
                }
                if !superseded && c_imports.len() == known {
                    break (image, unadmitted, text_callers);
                }
                round += 1;
                if report.progress.is_some() {
                    Progress::Restarted { round }.write();
                }
            };
            let image = image.and_then(|image| {
                search.unchanged(None).map_err(Refusal::Changed)?;
                Ok(image)
            });
            let started = Instant::now();
            let image = match image {
                Ok(image) => image,
                Err(refusal) => {
                    let refusals = unadmitted.into_iter().chain([refusal]).collect();
                    return Ok(Err(report.reject(refusals).into()));
                }
            };
            report.reached = Reached::Seal;
            report.modules = image.modules().count();
            report.absent = image.absent_names().count();
            report.excluded = image.excluded().len();
            report.invalid = image.invalid().len();
            report.open_natives = image.open_natives().to_vec();
            report.record_imports(&image);
            let mut refusals = unadmitted;
            // A namespace suffices as a package prefix, but cannot
            // initialize a mandatory runtime provider.
            for name in startup.providers.iter().chain(&roots) {
                match search.provider(name) {
                    Some(ImageProvider::Source { .. }) => {}
                    // The image lists it as invalid, with its cause.
                    Some(ImageProvider::Invalid { .. } | ImageProvider::Extension) => {}
                    _ => refusals.push(Refusal::Startup((*name).to_owned())),
                }
            }
            let c_modules = filesystem
                .sdk_search
                .as_ref()
                .map_or(&[][..], |search| &search.extension_modules);
            let inputs = plan(
                &image,
                &*search,
                entry,
                start,
                c_modules,
                refusals,
                &text_callers,
            );
            report.warnings = compile_warnings(&inputs.sources, request.target_minor);
            report.plan_us = micros(started.elapsed());
            report.ended(Stage::Plan, None);
            let program = prepare(inputs, &target, &mut report, resources, runtime, library);
            drop(image);
            Ok(program.and_then(|(program, chosen)| {
                let output = &request.output;
                publish(
                    program,
                    || search.unchanged(reads),
                    output,
                    &mut report,
                    resources,
                    retained,
                    library,
                )?;
                Ok(chosen)
            }))
        })
    });
    let outcome = match std::panic::catch_unwind(work) {
        Ok(outcome) => outcome.map_err(io::Error::other)?,
        Err(panic) => {
            let fault = vec![Uncompiled::unwound(None, &*panic).into()];
            let outcome = Err(report.reject(fault).into());
            return Ok(Attempt { report, outcome });
        }
    };
    let outcome = match outcome {
        Admission::Held(outcome) => outcome,
        Admission::NoEntry(gap) => Err(report.reject(vec![Refusal::EntryModule(gap)]).into()),
        Admission::Unprovided { module, gap } => {
            let cause = Unsealed::Source { module, gap };
            Err(report.reject(vec![Refusal::Unsealed(cause)]).into())
        }
        Admission::Rejected(source, RootOwner::Toolchain) => {
            let cause = Uncompiled::PinnedSource(source).into();
            Err(report.reject(vec![cause]).into())
        }
        Admission::Rejected(source, RootOwner::Program) => {
            use wire::SyntaxRefusalKind::{ModuleScopeNonlocal, Parse, SymbolTable};
            let own = source.codegen_refusal.as_ref().is_some_and(|refusal| {
                matches!(refusal.kind, Parse | SymbolTable | ModuleScopeNonlocal)
            });
            let cause = if own {
                Refusal::Undiagnosed(source)
            } else {
                Refusal::EntrySource(source)
            };
            Err(report.reject(vec![cause]).into())
        }
        Admission::NeedsAssessment(_) | Admission::Providers(_) => {
            return Err(invalid("an image requires a source entry"));
        }
    };
    Ok(Attempt { report, outcome })
}

fn compile_image(
    raw: Vec<u8>,
    resources: &mut BackendResources,
    retained: Option<&LoadedBackendProduct>,
) -> io::Result<(Report, io::Result<()>)> {
    let request = serde_json::from_slice(&raw)?;
    drop(raw);
    let no_other_profile = LeastProfiles::default();
    let runtime = Runtime {
        least_profiles: &no_other_profile,
        choose: None,
    };
    let attempt = compile_request(request, resources, retained, runtime, None, None)?;
    let outcome = attempt.outcome.map(drop).map_err(|stop| match stop {
        Stop::Image(error) => error,
        Stop::Runtime(_) => unreachable!("no step gives the runtime of this request"),
    });
    Ok((attempt.report, outcome))
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ImageReply {
    Published {
        report: Report,
    },
    Failed {
        report: Option<Report>,
        error: String,
    },
}

impl From<io::Result<(Report, io::Result<()>)>> for ImageReply {
    fn from(attempt: io::Result<(Report, io::Result<()>)>) -> Self {
        let (report, outcome) = match attempt {
            Ok(attempt) => attempt,
            Err(error) => {
                return Self::Failed {
                    report: None,
                    error: error.to_string(),
                };
            }
        };
        match outcome {
            Ok(()) => Self::Published { report },
            Err(error) => Self::Failed {
                report: Some(report),
                error: error.to_string(),
            },
        }
    }
}

/// The build owner can retain one verified compiler, never an admitted
/// application. Stream errors end the session. Ordinary refusals end one frame.
pub(crate) fn run_image(mut resources: BackendResources, input: ImageInput) -> io::Result<()> {
    let limit = stdin_request_limit_bytes();
    if input == ImageInput::Once {
        let raw = read_bounded_request_bytes(io::stdin().lock(), limit, "image")?;
        let (report, outcome) = compile_image(raw, &mut resources, None)?;
        let mut out = io::stdout().lock();
        serde_json::to_writer(&mut out, &report)?;
        writeln!(out)?;
        return outcome;
    }

    let requests = ClientRequests::of_stdin(limit)?;
    while let Some(raw) = requests.next()? {
        if !raw.ends_with(b"\n") {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unterminated image request",
            ));
        }
        let product = resources
            .product
            .loaded()
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("cannot establish image compiler identity"))?;

        let reply = ImageReply::from(compile_image(raw, &mut resources, Some(&product)));
        product.verify_current().map_err(io::Error::other)?;
        std::sync::Arc::get_mut(&mut resources.environment)
            .ok_or_else(|| io::Error::other("image environment still in use"))?
            .begin_invocation();
        requests.answered();
        let mut out = io::stdout().lock();
        serde_json::to_writer(&mut out, &reply)?;
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}

#[cfg(all(test, panic = "unwind"))]
#[test]
fn source_fault_discards_assembly_and_keeps_later_diagnostics() {
    let mut assembly = Ok(Lowered::default());
    attempt_source(&mut assembly, "broken", |output| {
        output.unwrap().entry = Some("partial".into());
        panic!("source fault")
    });
    attempt_source(&mut assembly, "later", |output| {
        assert!(output.is_none());
        Err(Uncompiled::Symbols("later".into()).into())
    });
    let Err(errors) = assembly else {
        panic!("published partial assembly")
    };
    assert!(matches!(errors.as_slice(),
        [
            Refusal::Module(Uncompiled::InternalFault { module, message }),
            Refusal::Module(Uncompiled::Symbols(other)),
        ]
        if module.as_deref() == Some("broken") && message == "source fault" && other == "later"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend_process::schedule::least_profile;
    use molt_discovery::flow::solve::Loaded;
    use molt_discovery::pinned_class::MemberSource;
    use molt_discovery::{Node, Tree};
    use molt_ir::{FunctionIR, OpIR, OpKind, SimpleIR};
    use std::sync::Arc;

    /// A search with one file, `app`, and the two files that no parser reads:
    /// one of the program and one of the library. The C of `c_one` imports `c_two`,
    /// `app`, and `left_out`, which the target leaves out.
    struct App {
        source: Arc<ProgramSource>,
        c_imports: Vec<ModuleName>,
        pinned_classes: Vec<(NodeId, PinnedClass)>,
    }

    impl Sources for App {
        fn load(&mut self, name: &str, _: Use) -> Load {
            match name {
                "app" => {}
                "left_out" => return Load::Excluded,
                _ => return Load::Absent,
            }
            Load::Source(Loaded {
                runtime_imports: &[],
                source: Arc::clone(&self.source),
                is_package: false,
                id: SourceId(0),
            })
        }
    }

    impl ImageSearch for App {
        fn select(&mut self, name: &str, usage: Use) -> Result<Load, ProviderGap> {
            Ok(self.load(name, usage))
        }

        fn origin(&self, id: SourceId) -> Option<(&str, &ProgramSource)> {
            (id == SourceId(0)).then_some(("app", &*self.source))
        }

        fn provider(&self, name: &str) -> Option<ImageProvider<'_>> {
            let owner = match name {
                "c_one" => return Some(ImageProvider::PinnedC(&self.c_imports)),
                "c_two" => return Some(ImageProvider::PinnedC(&[])),
                "pinned" => Some(RootOwner::Toolchain),
                "own" => Some(RootOwner::Program),
                _ => None,
            };
            if let Some(owner) = owner {
                let source = wire::ProgramRefusedSource {
                    module: name.to_owned(),
                    path: format!("{name}.py"),
                    raw_digest: String::new(),
                    diagnostic: None,
                    codegen_refusal: None,
                };
                return Some(ImageProvider::Invalid {
                    source: Ok(Box::new(source)),
                    owner,
                });
            }
            (name == "app").then_some(ImageProvider::Source {
                id: SourceId(0),
                name: "app",
                filename: Path::new("app.py"),
                is_package: false,
                stdlib: false,
                pinned_classes: &self.pinned_classes,
                sha256: &[0; 32],
                file: None,
            })
        }

        fn pinned_names(&self) -> Vec<String> {
            Vec::new()
        }

        fn unchanged(&self, _: Option<&mut Reads>) -> Result<(), String> {
            Ok(())
        }
    }

    /// The limit is of the build, and no content of a program sets it. A whole
    /// build cannot show this: the variable of the limit also bounds the process.
    #[test]
    fn a_solve_without_memory_is_a_fault() {
        let exhausted = Exhausted {
            table: molt_discovery::flow::room::Table::Cells,
            table_bytes: 1,
            request_bytes: None,
            held_bytes: 1,
            budget_bytes: Some(1),
        };
        assert!(Refusal::Unsealed(Unsealed::Memory(exhausted)).is_fault());
    }

    /// Solve, plan and lower, as a build does.
    fn lowered(app: &mut App, start: Start) -> Lowered<'static> {
        attempted(app, start).unwrap_or_else(|_| panic!("the program has a lowering"))
    }

    fn sealed(app: &mut App) -> Image<ProvidersOnly> {
        let mut sources = ExecutionSources {
            search: app,
            entry: "app",
            gap: None,
            unadmitted: BTreeMap::new(),
            progress: None,
        };
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&[MAIN.to_owned()]);
        solver
            .seal_providers(ImportSites::Required)
            .expect("the program has an image")
    }

    fn attempted(app: &mut App, start: Start) -> Result<Lowered<'static>, Vec<Refusal>> {
        let image = sealed(app);
        let plan = plan(&image, &*app, "app", start, &[], Vec::new(), &[]);
        let target = Target {
            store: "",
            minor: TargetMinor::Py315,
            sys_platform: None,
            version_micro: 2,
            version_release: "final",
            version_serial: 0,
        };
        lower_modules(plan, &target, &mut 0, &BackendResources::default(), None)
    }

    fn app(text: &str) -> App {
        App {
            source: Arc::new(ProgramSource::parse(text, TargetMinor::Py315).unwrap()),
            c_imports: ["app", "c_two", "left_out"]
                .map(|name| ModuleName::new(name).unwrap())
                .into(),
            pinned_classes: Vec::new(),
        }
    }

    /// A startup module can come from either one.
    #[test]
    fn only_an_unread_file_of_the_library_is_a_fault() {
        let fault = |name| unread(&app(""), name).is_fault();
        assert_eq!([fault("own"), fault("pinned")], [false, true]);
        // The same file, as a module that the program starts with.
        let mut app = app("");
        let mut sources = ExecutionSources {
            search: &mut app,
            entry: "app",
            gap: None,
            unadmitted: BTreeMap::new(),
            progress: None,
        };
        let mut start = |name: &str| {
            let refusal = ImageRefusal::MissingRoot(name.into(), RootRefusal::Invalid);
            unsealed(refusal, &mut sources, &[name.to_owned()]).is_fault()
        };
        assert_eq!([start("own"), start("pinned")], [false, true]);
    }

    /// The search has a source of `app`, and the solve says that it has none.
    #[test]
    fn two_stages_that_disagree_are_a_fault() {
        let refusal = unread(&app(""), "app");
        assert!(matches!(&refusal, Refusal::Disagreement(name) if name == "app"));
        assert!(refusal.is_fault());
    }

    /// Only C asks for `c_two`, so the solve has no import of it.
    #[test]
    fn a_c_module_of_another_c_module_has_a_row_or_a_cause() {
        let Err(refusals) = attempted(&mut app("import c_one\n"), Start::Script) else {
            panic!("the objects are only in a library");
        };
        assert!(matches!(
            refusals.as_slice(),
            [Refusal::Disagreement(one), Refusal::Disagreement(two)] if one == "c_one" && two == "c_two"
        ));
    }

    /// The C that imports an excluded module raises at run time, so that import
    /// is no root of the image.
    #[test]
    fn an_excluded_import_of_a_c_module_roots_nothing() {
        let mut app = app("import c_one\n");
        let image = sealed(&mut app);
        assert_eq!(imports_of_c(&image, &mut app), ["app"]);
    }

    /// The run time resolves a computed name, so the image exists and its report
    /// has the place of the import. In a build the search of the run time comes
    /// from the pinned Lib. This search has no import system, so it needs none.
    #[test]
    fn a_computed_import_is_listed_at_its_place() {
        struct Computed;
        impl Sources for Computed {
            fn load(&mut self, name: &str, _: Use) -> Load {
                let (id, text) = match name {
                    MAIN => (0, "x = 1\n__import__(__file__)\n"),
                    "builtins" => (1, ""),
                    _ => return Load::Absent,
                };
                Load::Source(Loaded {
                    runtime_imports: &[],
                    source: Arc::new(ProgramSource::parse(text, TargetMinor::Py315).unwrap()),
                    is_package: false,
                    id: SourceId(id),
                })
            }
        }
        for sites in [ImportSites::Required, ImportSites::All] {
            let mut sources = Computed;
            let importer = [NativeMember::callable("__import__")];
            let mut solver = Solver::new(&mut sources, &importer, SolveOptions::default());
            solver.solve(&[MAIN.to_owned()]);
            let mut report = Report::default();
            report.record_imports(&solver.seal_providers(sites).expect("an image"));
            let place = |row: &Unlistable| {
                let site = row.site.as_ref()?;
                Some((site.module.clone(), site.source.line))
            };
            let mut targets = report.unlistable.iter();
            assert!(targets.any(|row| {
                row.cause == ImportCause::Target && place(row) == Some((MAIN.to_owned(), 2))
            }));
        }
    }

    /// The stderr of CPython 3.15.2 for the same file is the expected text. Its
    /// even lines repeat the source.
    #[test]
    fn a_build_warns_about_each_exit_from_a_finally_suite_as_cpython_does() {
        let text = include_str!("../../../tests/fixtures/finally_exits.source");
        let oracle = include_str!("../../../tests/fixtures/finally_exits.cpython-3.15.2");
        let oracle: Vec<_> = oracle.lines().step_by(2).collect();
        assert!(!oracle.is_empty());
        for (target, expected) in [
            (TargetMinor::Py312, &[][..]),
            (TargetMinor::Py313, &[]),
            (TargetMinor::Py314, &oracle),
            (TargetMinor::Py315, &oracle),
        ] {
            let source = ProgramSource::parse(text, target).unwrap();
            let unit = Unit {
                name: MAIN,
                found: MAIN,
                id: SourceId(0),
                source: &source,
                sha256: &[0; 32],
                file: None,
                stdlib: false,
                builtin: false,
                filename: "finally_exits.source",
                is_package: false,
                pinned_classes: &[],
                start: Some(Start::Script),
            };
            let printed: Vec<_> = compile_warnings(&[unit], target.minor())
                .iter()
                .map(ToString::to_string)
                .collect();
            assert_eq!(printed, expected);
        }
    }

    /// The entries with this least profile, and the next profile. A profile
    /// without a row here does not compile.
    fn profile_row(profile: StdlibProfile) -> (&'static [RuntimeFn], Option<StdlibProfile>) {
        use RuntimeFn::*;
        match profile {
            StdlibProfile::Auto => (&[], Some(StdlibProfile::Micro)),
            StdlibProfile::Micro => (&[AsyncioEventNew], Some(StdlibProfile::Edge)),
            StdlibProfile::Edge => (&[ReCompile, ReEscape], Some(StdlibProfile::Standard)),
            StdlibProfile::Standard => (&[UnicodedataCategory], Some(StdlibProfile::Server)),
            StdlibProfile::Server => (
                &[HashNew, Socketpair, ZlibCompress],
                Some(StdlibProfile::Full),
            ),
            StdlibProfile::Full => (&[Sqlite3Connect, UnicodedataLookup, UnicodedataName], None),
        }
    }

    /// The entries that a program asks of its runtime. Its first body calls
    /// one that names `entries`, half as functions and half as text for the
    /// resolver. No body calls the last one, which names `unreached`.
    fn asked(entries: &[RuntimeFn], unreached: &[RuntimeFn]) -> BTreeSet<RuntimeFn> {
        let names = |entries: &[RuntimeFn]| -> Vec<OpIR> {
            let row = |(index, entry): (usize, &RuntimeFn)| {
                let kinds = [OpKind::BuiltinFunc, OpKind::ConstStr];
                let mut op = OpIR::new(kinds[index % 2]);
                op.s_value = Some(entry.symbol().to_owned());
                op.out = Some(format!("v{index}"));
                op
            };
            entries.iter().enumerate().map(row).collect()
        };
        let mut call = OpIR::new(OpKind::Call);
        call.s_value = Some("called".to_owned());
        call.out = Some("v".to_owned());
        let bodies = [
            ("molt_main", vec![call]),
            ("called", names(entries)),
            ("unreached", names(unreached)),
        ];
        let functions = bodies.map(|(name, ops)| FunctionIR {
            name: name.to_owned(),
            ops,
            ..Default::default()
        });
        let mut ir = SimpleIR {
            functions: functions.into(),
            profile: None,
        };
        ir.resolve_function_references().unwrap();
        let facts: Vec<_> = ir.functions.iter().map(FunctionCallableFacts::of).collect();
        let document = BackendIrDocument {
            ir,
            module_registry: None,
            code_slots: Default::default(),
        };
        let (_, requirements) = live_requirements(&document, &facts, &Default::default());
        &requirements.intrinsic_entries | &requirements.builtin_trampolines
    }

    /// `auto` takes the smallest profile that has each entry of the program. A
    /// smaller one refuses it, and names each entry that it lacks with the
    /// profile that has it. No profile helps with an entry of another system.
    #[test]
    fn a_profile_refuses_each_entry_of_a_larger_one_by_name() {
        let core = RuntimeFn::CapabilitiesHas;
        let foreign = RuntimeFn::LocaleGetdefaultlocale;
        let mut ladder = Vec::new();
        let mut next = Some(StdlibProfile::Auto);
        while let Some(profile) = next {
            let (entries, larger) = profile_row(profile);
            ladder.push((profile, entries));
            next = larger;
        }
        let ladder = &ladder[1..];
        let rows: LeastProfiles = (ladder.iter())
            .flat_map(|(profile, entries)| entries.iter().map(|&entry| (entry, *profile)))
            .collect();
        let every: Vec<_> = rows.keys().copied().collect();
        assert_eq!(
            least_profile(&rows, &asked(&[core, foreign], &every)),
            StdlibProfile::Micro
        );
        for (needed, entries) in ladder {
            let reached = asked(&[&[core], *entries].concat(), &every);
            assert_eq!(reached.len(), entries.len() + 1);
            assert_eq!(least_profile(&rows, &reached), *needed);
            for (selected, _) in ladder {
                let runtime: RuntimeFnSet = (rows.iter())
                    .filter(|(_, least)| *least <= selected)
                    .map(|(&entry, _)| entry)
                    .chain([core])
                    .collect();
                let lacks = |entry, least_profile| MissingEntry {
                    entry,
                    least_profile,
                };
                let missing = missing_entries(&reached, &runtime, &rows);
                let expected: BTreeSet<_> = (entries.iter().copied())
                    .filter(|_| selected < needed)
                    .collect();
                let expected: Vec<_> = (expected.into_iter())
                    .map(|entry| lacks(entry, Some(*needed)))
                    .collect();
                assert_eq!(missing, expected);
                assert_eq!(
                    missing_entries(&asked(&[foreign, core], &every), &runtime, &rows),
                    [lacks(foreign, None)]
                );
            }
        }
    }

    /// Only a file with the pinned digest can bind a runtime class, so the
    /// search of this test gives the binding. The runtime class supplies
    /// `native`.
    #[test]
    fn an_image_leaves_the_native_member_of_a_pinned_class_to_the_runtime() {
        let mut app =
            app("class Finder:\n    def native(self): return 1\n    def pinned(self): return 2\n");
        let bodies = |app: &mut App| {
            lowered(app, Start::Script)
                .bodies
                .functions()
                .iter()
                .map(|function| function.name.clone())
                .filter(|name| name.contains("native") || name.contains("pinned"))
                .collect::<Vec<_>>()
        };
        assert_eq!(bodies(&mut app).len(), 2);
        let tree = app.source.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!()
        };
        let Node::ClassDef { body: members, .. } = tree.node(body[0]) else {
            unreachable!()
        };
        let class = PinnedClass {
            class: molt_codegen_abi::RuntimeCallable::molt_importlib_path_finder_type,
            members: vec![
                (members[0], MemberSource::Native),
                (members[1], MemberSource::Pinned),
            ],
        };
        app.pinned_classes = vec![(body[0], class)];
        let bound = bodies(&mut app);
        assert!(
            matches!(bound.as_slice(), [name] if name.contains("pinned")),
            "{bound:?}"
        );
    }

    /// The runtime takes the spec of `__main__` from the row that its
    /// `alias_target` names.
    #[test]
    fn the_main_row_of_a_module_entry_names_the_row_of_its_spec() {
        for (start, expected) in [(Start::Script, None), (Start::Module, Some("app"))] {
            let program = lowered(
                &mut app("z = 1\n__doc__ = 'test'\ndef a(): return z\n"),
                start,
            );
            let rows = catalogue(program.rows).catalog_rows;
            assert!(
                rows.iter()
                    .filter(|row| row.name != MAIN)
                    .all(|row| row.globals.is_empty())
            );
            let reads: Vec<_> = program
                .bodies
                .functions()
                .iter()
                .flat_map(|body| &body.ops)
                .filter(|op| op.kind == molt_ir::OpKind::ModuleGetGlobal)
                .filter_map(|op| op.cold().global_slot.as_ref())
                .map(|slot| (slot.module.as_str(), slot.index, slot.cell, slot.init_once))
                .collect();
            assert_eq!(reads, [(MAIN, 1, false, false)]);
            let main = rows.iter().find(|row| row.name == MAIN).expect("main row");
            assert_eq!(main.globals, ["a", "z"]);
            let target = main
                .alias_target
                .map(|index| rows[index as usize].name.as_str());
            assert_eq!(target, expected);
        }
    }
}
