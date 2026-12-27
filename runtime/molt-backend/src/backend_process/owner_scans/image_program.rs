//! The image builder: a sealed image in, one admitted program out.
//!
//! The solve closes the set of modules. This file gives each of them its row
//! of the module registry and its initializer, adds the application entries,
//! numbers the code slots and admits the result as one program.
//!
//! Each global and each builtin is read by its name through the namespace of
//! its module. No module has a slot layout here, so no body reads a cell.
//! The image decides which modules exist and nothing else: no answer of
//! [`Image::read`] reaches a body yet.
//!
//! `--image` runs the sequence for one program: admit, bind, seal, lower,
//! program, publish. Each stage takes the values of the stage before it, and
//! they end with it. The judge is a reader in another process. A request that
//! names a file for it gets the addressed rows of the same program there.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use molt_backend::module_registry::ApplicationRegistryPacker;
use molt_backend::source_bodies::{
    ImportHook, ModuleImportPolicy, ModuleInitializerInput, ModuleInvocation, NamedEntry,
    emit_tuple_constants, lower_module_initializer, reserve_code_symbols,
};
use molt_codegen_abi::module_registry::{
    MODULE_REGISTRY_SCHEMA_VERSION, RegistryFlag, RegistryKind,
};
use molt_codegen_abi::{INTRINSIC_MANIFEST_FINGERPRINT, RUNTIME_ROOTS_FINGERPRINT, RuntimeRoot};
use molt_discovery::TargetMinor;
use molt_discovery::catalog_generated::BUILTINS_MODULE_NAME;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::flow::solve::image::{Image, ImportCause, ImportSites, ProvidersOnly};
use molt_discovery::flow::solve::{Access, Load, NativeMember, SolveOptions, Solver, Sources, Use};
use molt_ir::FunctionIR;
use molt_ir::addressed_program::{AddressedProgram, encode_complete_lease};
use molt_ir::code_slots::{CodeSlotBindings, ProgramSlotKind};
use molt_ir::content_digest::CompilationCacheKey;
use molt_ir::ir::registry_catalog::{
    ModuleRegistryCatalog, ModuleRegistryCatalogRow, RegistryCatalogPacker,
};
use molt_ir::ir::{BackendIrDocument, OpIR, SimpleIR};
use molt_ir::python_builtin_callables_generated::PYTHON_BUILTIN_CALLABLES;
use serde::{Deserialize, Serialize};

use super::program::{ImageProvider, ImageSearch};
use super::source_bodies::lowering_sites;
use super::{OwnerSession, application_entries, wire};
use crate::backend_process::syntax_facts::source_key;
use crate::backend_process::{
    BackendResources, BackendTarget, BackendTargetEmitRequest, NativeTargetOptions,
    emit_backend_target, read_bounded_request_bytes, stdin_request_limit_bytes,
};
use molt_backend::RuntimeCallableSymbols;
use tempfile::NamedTempFile;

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

/// Why an image gives no program. One build reports each cause that it has.
#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "detail")]
enum Refusal {
    /// The solve gave no image.
    Unsealed(String),
    /// A source or a provider changed after its capture, so the image is not
    /// of the files that are there now.
    Changed(String),
    /// The search has no answer for a module of the image, or its answer is
    /// for another source.
    Provider(String),
    /// An import needs a concrete target, anchor or export the solve cannot name.
    UnlistableImport(Unlistable),
    /// The entry is no module of the image, or it has no body.
    Entry(String),
    /// The program imports its first file by the name of the search. CPython
    /// runs that body again as a second module; no row here is that module.
    EntryImported(String),
    /// A file name or a portion is not text.
    Path(String),
    /// Two code objects of a source need one symbol.
    Symbols(String),
    /// The front end lowers no initializer for the source: each site, with
    /// its reason.
    Lowering {
        module: String,
        sites: Vec<wire::LoweringSite>,
    },
    /// An initializer used a fact that the program does not have.
    Initializer { module: String, message: String },
    /// The rows do not pack into one registry.
    Registry(String),
    /// The application entries, or the admission of the whole program.
    Program(String),
    /// The linked runtime supplied no admitted set of callable entries.
    RuntimeEntries(String),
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
                members.push(NativeMember {
                    owner: BUILTINS_MODULE_NAME,
                    name: row.python_name,
                    computed: false,
                    definer: row.python_module,
                });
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
}

impl Sources for ExecutionSources<'_> {
    fn access(&self, usage: Use) -> Access {
        self.search.access(usage)
    }

    fn load(&mut self, name: &str, usage: Use) -> Load {
        self.search
            .load(if name == MAIN { self.entry } else { name }, usage)
    }
}

/// One row of the registry before the rows have their places.
struct Row {
    name: String,
    init_symbol: Option<String>,
    flags: u8,
    kind: RegistryKind,
    origin: String,
    portions: Vec<String>,
}

/// The symbol of a module's initializer and the prefix of the symbols of
/// its code objects. A module name is a dotted run of identifiers, and an
/// identifier can hold a character that no symbol can.
fn symbols(module: &str) -> (String, String) {
    let spelling: String = module
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    (format!("pyinit.{spelling}"), format!("py.{spelling}."))
}

fn text(path: &Path) -> Result<String, Refusal> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Refusal::Path(path.display().to_string()))
}

/// One module of the image, as its row names it.
struct Unit<'a> {
    /// The name of the row. The first module of a program is `__main__`.
    name: &'a str,
    /// The name under which the search found the source.
    found: &'a str,
    source: &'a ProgramSource,
    filename: &'a str,
    is_package: bool,
    /// How the program starts this module, when it is the first one.
    start: Option<Start>,
}

/// Bind: lower the initializer of one module with each global by name.
fn lower(unit: &Unit<'_>, target: &Target<'_>) -> Result<(String, Vec<FunctionIR>), Refusal> {
    let Unit {
        name,
        found,
        source,
        filename,
        is_package,
        start,
    } = *unit;
    let (symbol, prefix) = symbols(name);
    let reserved =
        reserve_code_symbols(source, &prefix).ok_or_else(|| Refusal::Symbols(name.to_owned()))?;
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
    let package_directory = if is_package {
        Path::new(filename).parent().and_then(Path::to_str)
    } else {
        None
    };
    let invocation = match start {
        Some(Start::Script) => ModuleInvocation::Script,
        Some(Start::Module) => ModuleInvocation::Named {
            spec_name: found,
            package_directory,
            entry: NamedEntry::Main,
        },
        None => ModuleInvocation::Named {
            spec_name: found,
            package_directory,
            entry: NamedEntry::Imported,
        },
    };
    // No fact of the image reaches the body: no slot layout, a writer of
    // the frame locals is possible, and no delete of an own name is proved.
    let frame_locals_may_be_written = true;
    let initializer = lower_module_initializer(
        source,
        ModuleInitializerInput {
            target_sys_platform: target.sys_platform,
            module: name,
            symbol: &symbol,
            filename,
            invocation,
            code_symbols: &code_symbols,
            imports,
            global_layout: &[],
            frame_locals_may_be_written,
            own_namespace_deletes: &[],
        },
    )
    .map_err(|refusal| Refusal::Lowering {
        module: name.to_owned(),
        sites: lowering_sites(source, &refusal),
    })?;
    let (document, _) = initializer
        .into_document(imports, &[], frame_locals_may_be_written)
        .map_err(|refusal| Refusal::Initializer {
            module: name.to_owned(),
            message: format!("{refusal:?}"),
        })?;
    Ok((symbol, document.ir.functions))
}

/// The symbols that own a slot of the program's code table, in the order of
/// their text. A body names a slot by its symbol and only the whole program
/// gives it a number.
fn code_slots(functions: &[FunctionIR]) -> Result<CodeSlotBindings, Refusal> {
    let mut owners = BTreeMap::new();
    for op in functions.iter().flat_map(|function| &function.ops) {
        if let Some(class) = &op.cold().class_definition {
            owners.insert(class.clone(), 0);
        }
        if op.kind.program_slot_kind() == Some(ProgramSlotKind::Code)
            && let Some(code) = &op.s_value
        {
            owners.insert(code.clone(), 0);
        }
    }
    for (index, slot) in owners.values_mut().enumerate() {
        *slot = index as u64;
    }
    CodeSlotBindings::try_from(owners).map_err(Refusal::Program)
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
    let catalog_rows = rows
        .into_iter()
        .zip(parents)
        .map(|(row, parent)| {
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
            digest.field(b"origin", row.origin.as_bytes());
            for portion in &row.portions {
                digest.field(b"portion", portion.as_bytes());
            }
            ModuleRegistryCatalogRow {
                name: row.name,
                init_symbol: row.init_symbol,
                parent,
                alias_target: None,
                kind: row.kind.code(),
                flags: row.flags,
                runtime_root,
                origin: row.origin,
                portions: row.portions,
                // By name: no module has a slot layout, a cell block or a
                // builtin that its loads are proved to find.
                globals: Vec::new(),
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
struct Lowered {
    rows: Vec<Row>,
    bodies: Vec<FunctionIR>,
    constants: Vec<OpIR>,
    /// The initializer of the first module.
    entry: String,
    /// The initializer of `sys`, when the image has that module.
    system: Option<String>,
}

/// Lower the initializer of each module. `entry` is the name that the search
/// gave the first module.
fn lower_modules(
    image: Image<ProvidersOnly>,
    search: &dyn ImageSearch,
    entry: &str,
    start: Start,
    target: &Target<'_>,
) -> Result<Lowered, Vec<Refusal>> {
    let mut refusals = Vec::new();
    let mut rows = Vec::new();
    let mut bodies = Vec::new();
    let mut constants = Vec::new();
    // The entries use the values below this one.
    let mut next_constant = 10;
    let mut entry_symbol = None;
    // The first module already has its refusal.
    let mut entry_refused = false;
    let mut system = None;
    for invalid in image.invalid() {
        // The image registry has no row that can replay a syntax diagnostic.
        refusals.push(Refusal::Provider(invalid.to_string()));
    }
    for module in image.modules() {
        let source = image.source(module);
        let name = image.name(module);
        let start = (name == MAIN).then_some(start);
        let found = if start.is_some() { entry } else { name };
        // Importing the script under its search name is a second
        // initialization. A reference to __main__ is not.
        if start.is_none() && name == entry {
            refusals.push(Refusal::EntryImported(name.to_owned()));
            continue;
        }
        let row = match (search.provider(found), source) {
            (
                Some(ImageProvider::Source {
                    id,
                    name: provided,
                    filename,
                    is_package,
                    stdlib,
                }),
                Some(source),
            ) if image.source_id(module) == Some(id) && provided == found => text(filename)
                .and_then(|filename| {
                    let unit = Unit {
                        name,
                        found,
                        source,
                        filename: &filename,
                        is_package,
                        start,
                    };
                    let (symbol, functions) = lower(&unit, target)?;
                    emit_tuple_constants(source, name, &mut next_constant, &mut constants);
                    bodies.extend(functions);
                    let mut flags = RegistryFlag::HasBody.mask() | RegistryFlag::HasLocation.mask();
                    if is_package {
                        flags |= RegistryFlag::Package.mask();
                    }
                    if stdlib {
                        flags |= RegistryFlag::StdlibProvider.mask();
                    }
                    Ok(Row {
                        name: name.to_owned(),
                        init_symbol: Some(symbol),
                        flags,
                        kind: RegistryKind::Source,
                        origin: filename,
                        portions: Vec::new(),
                    })
                }),
            (Some(ImageProvider::Namespace(portions)), None) => portions
                .iter()
                .map(|portion| text(portion))
                .collect::<Result<Vec<_>, _>>()
                .map(|portions| Row {
                    name: name.to_owned(),
                    init_symbol: None,
                    flags: RegistryFlag::Package.mask(),
                    kind: RegistryKind::NamespaceParent,
                    origin: String::new(),
                    portions,
                }),
            _ => Err(Refusal::Provider(found.to_owned())),
        };
        match row {
            Ok(row) => {
                if start.is_some() {
                    entry_symbol.clone_from(&row.init_symbol);
                }
                if name == RuntimeRoot::Sys.name() {
                    system.clone_from(&row.init_symbol);
                }
                rows.push(row);
            }
            Err(refusal) => {
                entry_refused |= start.is_some();
                refusals.push(refusal);
            }
        }
    }
    if entry_symbol.is_none() && !entry_refused {
        refusals.push(Refusal::Entry(entry.to_owned()));
    }
    if !refusals.is_empty() {
        return Err(refusals);
    }
    Ok(Lowered {
        rows,
        bodies,
        constants,
        entry: entry_symbol.expect("an entry with a body"),
        system,
    })
}

/// The whole program: each module's row and initializer, the application
/// entries, the code slots and the registry, admitted as one.
fn program(lowered: Lowered, target: &Target<'_>) -> Result<AddressedProgram, Refusal> {
    let Lowered {
        rows,
        mut bodies,
        constants,
        entry: entry_symbol,
        system,
    } = lowered;
    let slots = code_slots(&bodies)?;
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
        // The entry builder adds slots installed by the bodies. The remaining
        // symbols (including class identities) also need space in the table.
        code_slots: slots
            .len()
            .checked_sub(application_entries::bound_slots(&constants, &bodies))
            .ok_or_else(|| Refusal::Program("duplicate code slot definitions".into()))?
            as u64,
        entry_symbol,
        trampoline_target: None,
        sys_initializer: system,
        spawn_initializer: None,
        registry_imports,
        source_imports: None,
    };
    let mut functions = application_entries::build(&entries, target.minor, constants, &bodies)
        .map_err(Refusal::Program)?;
    functions.append(&mut bodies);
    slots
        .validate_functions(&functions)
        .map_err(|diagnostic| Refusal::Program(diagnostic.to_string()))?;
    let registry = ApplicationRegistryPacker::pack(catalogue(rows))
        .map_err(|error| Refusal::Registry(error.to_string()))?;
    AddressedProgram::from_compiler_document(BackendIrDocument {
        ir: SimpleIR {
            functions,
            profile: None,
        },
        module_registry: Some(registry),
        code_slots: slots,
    })
    .map_err(Refusal::Program)
}

/// One program, as the build names it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    target_minor: u8,
    target_sys_platform: Option<String>,
    version_micro: u8,
    version_release: String,
    version_serial: u8,
    /// The absolute directory in which the build keeps what it makes.
    store: String,
    filesystem: wire::ProgramFilesystemInputs,
    output: ImageDestination,
    /// Expand potential native and open dispatches to source locations.
    /// Required import failures are always located.
    #[serde(default)]
    trace_imports: bool,
}

/// A build has exactly one publication. The judge can request a complete
/// lease in place of native emission without a second commit or rollback.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ImageDestination {
    Object(PathBuf),
    Rows(PathBuf),
}

/// What one run did, with the time of each stage in microseconds.
#[derive(Default, Serialize)]
struct Report {
    entry: String,
    modules: usize,
    /// Names that the program asks for and that have no source here.
    absent: usize,
    excluded: usize,
    invalid: usize,
    functions: usize,
    operations: usize,
    code_slots: usize,
    registry_rows: usize,
    open_natives: Vec<Box<str>>,
    /// The search of the roots, before the solve.
    admit_us: u64,
    /// The solve. It asks the search for each module that it reaches.
    bind_us: u64,
    seal_us: u64,
    lower_us: u64,
    /// The entries, the code slots, the registry and the admission.
    program_us: u64,
    /// The rows for a reader in another process, encoded into their file.
    write_us: u64,
    /// The program that resolves its rows and opens them for the back end.
    open_us: u64,
    /// The entries that the runtime library defines, and their count.
    entries_us: u64,
    runtime_entries: usize,
    /// The back end: the admitted document to one object.
    publish_us: u64,
    /// Actual object producer. Rows and failed admission have no producer.
    #[serde(skip_serializing_if = "Option::is_none")]
    codegen: Option<crate::backend_process::origin::CodegenOrigin>,
    /// The memory of this process at the end of each stage.
    memory: Vec<Memory>,
    open_import_sites: usize,
    native_import_sites: usize,
    /// Omit the trace entirely when the caller only requested counts.
    #[serde(skip_serializing_if = "Option::is_none")]
    unlistable: Option<Vec<Unlistable>>,
    refusals: Vec<Refusal>,
}

/// Keep each cause, including embedding roots which have no source operation.
#[derive(Clone, Serialize)]
struct Unlistable {
    cause: &'static str,
    site: Option<ImportSite>,
}

#[derive(Clone, Serialize)]
struct ImportSite {
    module: String,
    operation: u32,
    source: wire::SourceKey,
}

impl Report {
    fn record_imports(&mut self, image: &Image<ProvidersOnly>) -> Vec<Refusal> {
        let mut refusals = Vec::new();
        self.open_import_sites = image.import_count(ImportCause::Open);
        self.native_import_sites = image.import_count(ImportCause::Native);
        let mut trace = (image.import_sites() == ImportSites::All)
            .then(|| Vec::with_capacity(image.unlistable().len()));
        for row in image.unlistable() {
            let observation = Unlistable {
                cause: match row.cause {
                    ImportCause::Open => "open",
                    ImportCause::Native => "native",
                    ImportCause::Export => "export",
                    ImportCause::Target => "target",
                    ImportCause::Anchor => "anchor",
                },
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
            };
            if let Some(rows) = &mut trace {
                if row.cause.requires_name() {
                    refusals.push(Refusal::UnlistableImport(observation.clone()));
                }
                rows.push(observation);
            } else {
                debug_assert!(row.cause.requires_name());
                refusals.push(Refusal::UnlistableImport(observation));
            }
        }
        self.unlistable = trace;
        refusals
    }
}

/// The memory of this process at the end of one stage.
#[derive(Serialize)]
struct Memory {
    stage: &'static str,
    /// What is resident at that moment. It holds freed blocks that the
    /// allocator kept, so it is an upper limit of what stays.
    resident_kib: u64,
    /// The largest resident size up to that moment. It never falls.
    peak_kib: u64,
}

fn memory(stage: &'static str) -> Memory {
    let kib = |bytes: Option<u64>| bytes.unwrap_or_default() / 1024;
    Memory {
        stage,
        resident_kib: kib(molt_host_process::current_process_rss_bytes()),
        peak_kib: kib(molt_host_process::current_process_peak_rss_bytes()),
    }
}

fn micros(duration: Duration) -> u64 {
    duration.as_micros().try_into().unwrap_or(u64::MAX)
}

fn stage(path: &Path) -> io::Result<NamedTempFile> {
    if path.file_name().is_none()
        || !matches!(path.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("image requires a new file: {}", path.display()),
        ));
    }
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    NamedTempFile::new_in(directory)
}

/// The lowered modules to one object, or the refusals in the report.
fn publish(
    lowered: Result<Lowered, Vec<Refusal>>,
    search: &dyn ImageSearch,
    output: &ImageDestination,
    target: &Target<'_>,
    report: &mut Report,
    resources: &BackendResources,
) -> io::Result<()> {
    let started = Instant::now();
    let program = lowered.and_then(|lowered| {
        report.registry_rows = lowered.rows.len();
        program(lowered, target).map_err(|refusal| vec![refusal])
    });
    report.program_us = micros(started.elapsed());
    report.memory.push(memory("program"));
    match program {
        Ok(program) => {
            let started = Instant::now();
            let symbols =
                RuntimeCallableSymbols::try_capture(&resources.environment).map_err(|error| {
                    report
                        .refusals
                        .push(Refusal::RuntimeEntries(error.to_string()));
                    io::Error::other("runtime callable admission failed")
                })?;
            let Some(entries) = symbols.admitted().filter(|set| !set.is_empty()) else {
                report.refusals.push(Refusal::RuntimeEntries(
                    "missing or empty admitted runtime callable symbols".into(),
                ));
                return Err(io::Error::other("runtime callable admission failed"));
            };
            report.runtime_entries = entries.len();
            report.entries_us = micros(started.elapsed());
            let started = Instant::now();
            let document = match program.into_complete_document() {
                Ok(document) => document,
                Err(cause) => {
                    report.refusals.push(Refusal::Program(cause));
                    return Err(io::Error::other("1 refusal gave no object"));
                }
            };
            report.functions = document.ir.functions.len();
            report.operations = (document.ir.functions.iter())
                .map(|function| function.ops.len())
                .sum();
            report.code_slots = document.code_slots.len();
            report.open_us = micros(started.elapsed());
            report.memory.push(memory("open"));
            let started = Instant::now();
            let path = match output {
                ImageDestination::Object(path) | ImageDestination::Rows(path) => path,
            };
            let mut staged = stage(path)?;
            let staged = match output {
                ImageDestination::Rows(_) => {
                    staged
                        .write_all(&encode_complete_lease(&document).map_err(io::Error::other)?)?;
                    staged.flush()?;
                    report.write_us = micros(started.elapsed());
                    report.memory.push(memory("write"));
                    staged.into_temp_path()
                }
                ImageDestination::Object(_) => {
                    let staged = staged.into_temp_path();
                    let artifact = emit_backend_target(
                        BackendTargetEmitRequest {
                            document,
                            output_path: Some(
                                staged
                                    .to_str()
                                    .ok_or_else(|| io::Error::other("invalid staging path"))?,
                            ),
                            target: BackendTarget::Native(NativeTargetOptions {
                                target_triple: None,
                                output_kind: crate::backend_process::NativeArtifactKind::Object,
                            }),
                        },
                        resources,
                    )?;
                    report.codegen = Some(artifact.codegen);
                    staged
                }
            };
            if let Err(cause) = search.unchanged() {
                report.refusals.push(Refusal::Changed(cause));
                return Err(io::Error::other("1 refusal gave no object"));
            }
            staged
                .persist_noclobber(path)
                .map_err(|error| error.error)?;
            report.publish_us = micros(started.elapsed());
            report.memory.push(memory("publish"));
            Ok(())
        }
        Err(refusals) => {
            let failure = format!("{} refusals gave no image program", refusals.len());
            report.refusals = refusals;
            Err(io::Error::other(failure))
        }
    }
}

/// Admit, bind, seal and lower one program and publish its object.
pub(crate) fn run_image(resources: &BackendResources) -> io::Result<()> {
    let raw = read_bounded_request_bytes(io::stdin().lock(), stdin_request_limit_bytes(), "image")?;
    let request: Request = serde_json::from_slice(&raw)?;
    drop(raw);
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message.to_owned());
    let minor = TargetMinor::from_minor(request.target_minor)
        .ok_or_else(|| invalid("unsupported image target"))?;
    let start = match request.filesystem.selectors.as_slice() {
        [selector] if selector.kind == wire::ProgramEntrySelectorKind::File => Start::Script,
        [selector] if selector.kind == wire::ProgramEntrySelectorKind::Module => Start::Module,
        _ => return Err(invalid("an image has one entry selector")),
    };
    if request.filesystem.upstream_stdlib.is_none() {
        return Err(invalid(
            "image startup requires the pinned upstream CPython Lib",
        ));
    }
    if request.filesystem.spawn_root.is_some()
        || !request.filesystem.machinery_roots.is_empty()
        || !request.filesystem.native_support.is_empty()
    {
        return Err(invalid(
            "image does not support spawn, import machinery or native support roots",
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
    let mut report = Report::default();
    let mut session = OwnerSession::default();
    let started = Instant::now();
    let outcome = session
        .with_image_sources(&revision, |search, entries| {
            report.admit_us = micros(started.elapsed());
            report.memory.push(memory("admit"));
            let entry = entries.first().ok_or("the search admitted no entry")?;
            if matches!(start, Start::Module) && entry.contains('.') {
                return Err(format!(
                    "cannot run -m {entry}: image entry does not initialize parent packages"
                ));
            }
            report.entry.clone_from(entry);
            let started = Instant::now();
            let startup = Startup::new(minor);
            let mut sources = ExecutionSources { search, entry };
            let mut solver = Solver::new(&mut sources, &startup.members, SolveOptions::default());
            solver.support(&startup.providers);
            let filesystem = revision.filesystem.as_ref().expect("filesystem request");
            let roots: Vec<_> = filesystem
                .explicit_roots
                .iter()
                .chain(&filesystem.core_roots)
                .map(String::as_str)
                .collect();
            solver.support(&roots);
            solver.solve(&[MAIN.to_owned()]);
            report.bind_us = micros(started.elapsed());
            report.memory.push(memory("bind"));
            let started = Instant::now();
            let sites = if request.trace_imports {
                ImportSites::All
            } else {
                ImportSites::Required
            };
            let image = solver
                .seal_providers(sites)
                .map_err(|refusal| Refusal::Unsealed(format!("{refusal:?}")))
                .and_then(|image| {
                    search.unchanged().map_err(Refusal::Changed)?;
                    Ok(image)
                });
            report.seal_us = micros(started.elapsed());
            report.memory.push(memory("seal"));
            let started = Instant::now();
            let lowered = image.map_err(|refusal| vec![refusal]).and_then(|image| {
                report.modules = image.modules().count();
                report.absent = image.absent().len();
                report.excluded = image.excluded().len();
                report.invalid = image.invalid().len();
                report.open_natives = image.open_natives().to_vec();
                let mut refusals = report.record_imports(&image);
                // A namespace suffices as a package prefix, but cannot
                // initialize a mandatory runtime provider.
                for name in startup.providers.iter().chain(&roots) {
                    if !matches!(search.provider(name), Some(ImageProvider::Source { .. })) {
                        refusals.push(Refusal::Provider((*name).to_owned()));
                    }
                }
                if !refusals.is_empty() {
                    return Err(refusals);
                }
                lower_modules(image, search, entry, start, &target)
            });
            report.lower_us = micros(started.elapsed());
            report.memory.push(memory("lower"));
            Ok(publish(
                lowered,
                &*search,
                &request.output,
                &target,
                &mut report,
                resources,
            ))
        })
        .map_err(io::Error::other)?;
    drop(session);
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &report)?;
    writeln!(out)?;
    outcome
}
