//! The library: each module of the pinned Lib and of the SDK, compiled once.
//!
//! No row of the registry is fixed, so each import runs the import system and
//! no body names a body of another module. Thus one module is one object, and a
//! program links the objects of the modules that its registry names. A body can
//! read the registry slot of another module, as the syntax of a type alias does.
//! The program defines the symbol of each slot, so that name is an import. The facts
//! file says what a program must know of a module that it does not lower. The
//! file of final TIR has the bodies of the archive for the reference judge, so
//! the program that it judges is the one that a user builds. Only a build that
//! gives a program to the judge asks for that file. The facts always have its
//! digest, so each build of a program reports the same final TIR.
//!
//! The module phase compiles a body with the facts that its own module proves:
//! any program can link it, so no fact rests on what a program does not do.
//!
//! A module that CPython implements in C is a member as well. The step that
//! writes the receipt compiles the pinned text. The library takes that object and
//! compiles the function that calls its `PyInit`. Only that function names the
//! object, and only a registry row names the function, so a program that does not
//! import the module links neither.
//!
//! The files are in one directory of the compile cache, which has the name
//! of its inputs: the digest of the compiler, then that of the request. The facts
//! hold the same digest, so a reader never takes another library for the one that
//! it asked for. A build that finds none makes it: the first build of a Python
//! does, and so does one after the retention of the cache removed a directory that
//! no build used for a day.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use molt_backend::module_registry::ApplicationRegistryPacker;
use molt_build_record::schema_generated::StatToken;
use molt_build_record::writer::generation;
use molt_discovery::TargetMinor;
use molt_discovery::flow::solve::{Load, Use};
use molt_host_process::{current_process_peak_rss_bytes, current_process_rss_bytes};
use molt_ir::addressed_program::{AppCallableRequirements, CompilerBodies};
use molt_ir::backend_environment::BackendEnvironment;
use molt_ir::content_digest::{CompilationCacheKey, bytes_to_lower_hex};
use molt_ir::ir::FunctionIR;
use molt_ir::ir::registry_catalog::RegistryCatalogPacker;
use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::final_program::{
    FinalBody, FinalLibrary, FinalOutput, FinalProgram, FinalRow, ProgramFacts, write_final_program,
};
use molt_passes::memory_budget::backend_memory_headroom_bytes;
use molt_source_capture::host::{self, HostFault, Kind};
use object::{Object as _, ObjectSymbol as _};
use serde::{Deserialize, Serialize};

use super::codegen::{self, CodegenCause};
use super::{
    Admission, BodyStep, BoundModule, ImageProvider, ImageSearch, LostSites, OwnerSession,
    ProviderGap, ProviderRefusal, Row, Target, Uncompiled, Unit, application_entries, c_row,
    catalogue, is_builtin, isolated, live_requirements, lower, source_row, symbols, wire,
};
use crate::backend_process::BackendResources;
use crate::backend_process::input::ContentIdentity;
use crate::backend_process::native_batch::{MappedObject, write_native_archive_objects};
use crate::backend_process::shared_stdlib_cache::refresh_cache_entry_recency;

/// The one file of a directory that a later library replaces.
const FACTS: &str = "facts";

/// The archive has the name of its content, and no one writes to it in place. So a
/// link by this path reads what the facts say. A library made again never changes the archive of
/// a build that read the earlier facts. An archive stays as long as its directory.
fn archive_name(content: &ContentIdentity) -> String {
    format!("{}.a", content.sha256)
}

/// As [`archive_name`].
fn final_name(digest: &[u8; 32]) -> String {
    format!("{}.final", bytes_to_lower_hex(digest))
}

/// One process at a time makes a library, because it takes the whole machine. The
/// one file serves every library of the cache, so no library leaves a lock.
const MAKER: &str = "maker.lock";

/// The stack of a thread that compiles modules, as a compiler pool has it.
const DRIVER_STACK_BYTES: usize = molt_backend::tir::pipeline_cache::COMPILE_THREAD_STACK_BYTES;

/// One module of the library, with every input that selects its body.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Module {
    name: String,
    sha256: [u8; 32],
    /// What its code reports. It is the same on each host, so no match needs it.
    filename: String,
    is_package: bool,
    builtin: bool,
    /// The member of the archive, or why it has none.
    body: Result<Body, Uncompiled>,
}

/// The modules of one release that CPython implements in C and that this target
/// compiles from the pinned text.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::backend_process) struct CModules {
    /// The digest of the pins of that text.
    pins: [u8; 32],
    /// Each module, with what its C imports by name.
    modules: BTreeMap<String, Vec<String>>,
    archive: CArchive,
}

/// The archive that has one object for each module.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CArchive {
    path: PathBuf,
    sha256: String,
}

impl CModules {
    pub(in crate::backend_process) fn providers(
        &self,
    ) -> impl Iterator<Item = wire::ProgramFixedProvider> {
        self.modules
            .iter()
            .map(|(name, imports)| wire::ProgramFixedProvider {
                name: name.clone(),
                kind: wire::ProgramProviderKind::PinnedC,
                sha256: Some(self.pins.to_vec()),
                python_exports: Vec::new(),
                runtime_imports: imports.clone(),
            })
    }

    /// What selects a library. The place of the archive does not.
    pub(in crate::backend_process) fn content(&self) -> impl Serialize {
        (&self.pins, &self.modules, &self.archive.sha256)
    }

    /// The object that defines each symbol of `inits`, from the archive that the
    /// receipt names.
    fn objects(&self, inits: &[String]) -> io::Result<Vec<Vec<u8>>> {
        let CArchive { path, sha256 } = &self.archive;
        let bytes = host::read(path).required(path)?;
        let failed = |cause: &str| io::Error::other(format!("{}: {cause}", path.display()));
        if ContentIdentity::of_bytes(&bytes).sha256 != *sha256 {
            return Err(failed("the C archive changed after the toolchain step"));
        }
        let archive = object::read::archive::ArchiveFile::parse(&*bytes);
        let archive = archive.map_err(io::Error::other)?;
        let mut objects = vec![None; inits.len()];
        for member in archive.members() {
            let data = member.and_then(|member| member.data(&*bytes));
            let data = data.map_err(io::Error::other)?;
            let file = object::File::parse(data).map_err(io::Error::other)?;
            for symbol in file.symbols().filter(|symbol| symbol.is_global()) {
                let name = symbol.name().map_err(io::Error::other)?;
                let name = match file.format() {
                    object::BinaryFormat::MachO => name.strip_prefix('_').unwrap_or(name),
                    _ => name,
                };
                if symbol.is_definition()
                    && let Some(index) = inits.iter().position(|init| init == name)
                {
                    objects[index] = Some(data.to_vec());
                }
            }
        }
        inits
            .iter()
            .zip(objects)
            .map(|(init, object)| {
                object.ok_or_else(|| failed(&format!("no object defines {init}")))
            })
            .collect()
    }
}

/// What a program must know of a body that it links.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Body {
    pub(super) globals: Vec<String>,
    /// The declaration of the body that the registry names.
    pub(super) initializer: FunctionIR,
    /// The symbols that own a code slot. The program gives them their numbers.
    pub(super) code_slots: Vec<String>,
    /// The other modules whose slot the code reads. The registry of the program
    /// must have a row for each.
    pub(super) module_slots: BTreeSet<String>,
    pub(super) callables: AppCallableRequirements,
    /// The report of each program that links the body has these sites.
    pub(super) lost: LostSites,
}

/// The facts file, and the archive and the final TIR beside it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::backend_process) struct Library {
    /// Every input of it: the compiler, the target, the settings and the SDK.
    key: [u8; 32],
    #[serde(skip)]
    pub(in crate::backend_process) archive: PathBuf,
    pub(in crate::backend_process) content: ContentIdentity,
    /// The archive at its place, when its writer knew its hash. Another file there
    /// is hashed again.
    written: Option<StatToken>,
    /// Where the file of the final TIR of each body of the archive is, if a
    /// build asked for it.
    #[serde(skip)]
    final_path: String,
    /// The digest of that file, which the maker knows without writing it.
    final_digest: [u8; 32],
    /// In the order of their names.
    modules: Vec<Module>,
    /// The function of each C module, or why the library has no object of it.
    c_modules: BTreeMap<String, Result<Body, Uncompiled>>,
    /// Why a name of the library has no source to compile.
    unread: Vec<Uncompiled>,
    /// Facts that a file gave are of a library that was there.
    #[serde(skip)]
    outcome: LibraryOutcome,
}

/// If a build took the library from the store, or did the work itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum LibraryOutcome {
    #[default]
    Found,
    Made,
}

/// What one image took from a library.
#[derive(Serialize)]
pub(in crate::backend_process) struct LibraryUse {
    outcome: LibraryOutcome,
    /// The modules with a body, and those that the image took.
    modules: usize,
    linked: usize,
    /// The C modules among the linked ones.
    c_modules: Vec<String>,
    /// Each module without a body. A program that has it reports the cause.
    absent: Vec<Absent>,
}

/// The file of a module that the library lacks, if it was compiled, and why.
#[derive(Serialize)]
pub(in crate::backend_process) struct Absent {
    path: Option<String>,
    cause: Uncompiled,
}

impl Library {
    /// The library of `facts`, if it is that of `key` and its archive has the
    /// bytes that its writer hashed. None: nothing is there, or what is there is no
    /// such library. An error says nothing of a library.
    fn read(facts: &Path, key: &[u8; 32]) -> io::Result<Option<Self>> {
        let Some(content) = host::read(facts).found()? else {
            return Ok(None);
        };
        let Ok(mut library) = rmp_serde::from_slice::<Self>(&content) else {
            return Ok(None);
        };
        library.archive = facts.with_file_name(archive_name(&library.content));
        if library.key != *key || !library.has_its_archive()? {
            return Ok(None);
        }
        library.final_path = facts
            .with_file_name(final_name(&library.final_digest))
            .into_os_string()
            .into_string()
            .map_err(|_| io::Error::other("the library directory is not text"))?;
        if let Some(directory) = facts.parent() {
            refresh_cache_entry_recency(directory);
        }
        Ok(Some(library))
    }

    pub(in crate::backend_process) fn final_tir(&self) -> FinalLibrary {
        FinalLibrary {
            path: self.final_path.clone(),
            digest: self.final_digest,
        }
    }

    /// The judge checks the content of the file, by its digest.
    fn serves(&self, final_tir: bool) -> Result<bool, HostFault> {
        let file = || host::kind(Path::new(&self.final_path)).found();
        Ok(!final_tir || file()? == Some(Kind::File))
    }

    /// If the archive has the bytes that these facts describe.
    pub(in crate::backend_process) fn has_its_archive(&self) -> io::Result<bool> {
        if self.written.is_some() && generation(&self.archive) == self.written {
            return Ok(true);
        }
        Ok(match host::open(&self.archive).found()? {
            Some(archive) => ContentIdentity::of_reader(archive)? == self.content,
            None => false,
        })
    }

    pub(super) fn c_module(&self, name: &str) -> Option<Result<&Body, &Uncompiled>> {
        self.c_modules.get(name).map(Result::as_ref)
    }

    pub(super) fn used(&self, linked: usize, c_modules: Vec<String>) -> LibraryUse {
        let absent = self.modules.iter().filter_map(|module| {
            let cause = module.body.as_ref().err()?;
            Some((Some(&module.filename), cause))
        });
        let c_absent = self
            .c_modules
            .values()
            .filter_map(|body| body.as_ref().err());
        let absent = absent.chain(
            self.unread
                .iter()
                .chain(c_absent)
                .map(|cause| (None, cause)),
        );
        let c_bodies = self.c_modules.values().filter(|body| body.is_ok()).count();
        LibraryUse {
            outcome: self.outcome,
            modules: self.modules.iter().filter(|row| row.body.is_ok()).count() + c_bodies,
            linked,
            c_modules,
            absent: absent
                .map(|(path, cause)| Absent {
                    path: path.cloned(),
                    cause: cause.clone(),
                })
                .collect(),
        }
    }

    /// What `unit` would give, if the library compiled the same source.
    pub(super) fn module(&self, unit: &Unit<'_>) -> Option<Result<&Body, &Uncompiled>> {
        let index = self
            .modules
            .binary_search_by(|module| module.name.as_str().cmp(unit.name))
            .ok()?;
        let module = &self.modules[index];
        (unit.start.is_none()
            && unit.stdlib
            && module.sha256 == *unit.sha256
            && module.is_package == unit.is_package
            && module.builtin == unit.builtin)
            .then_some(module.body.as_ref())
    }
}

/// What a build asks for. Its caller made `revision` from the fields of the
/// receipt.
pub(in crate::backend_process) struct LibraryRequest<'a> {
    pub(in crate::backend_process) revision: wire::ProgramRevisionRequest,
    /// Every input of the request but the settings and the SDK.
    pub(in crate::backend_process) origin: [u8; 32],
    /// The digest of this binary.
    pub(in crate::backend_process) compiler: &'a str,
    pub(in crate::backend_process) sdk: &'a Path,
    /// The directory of the cache that has a directory for each library.
    pub(in crate::backend_process) store: &'a Path,
    pub(in crate::backend_process) version_micro: u8,
    pub(in crate::backend_process) version_release: &'a str,
    pub(in crate::backend_process) version_serial: u8,
    pub(in crate::backend_process) c_modules: Option<&'a CModules>,
    /// The caller gives its program to the judge, which reads the final TIR.
    pub(in crate::backend_process) final_tir: bool,
}

/// The modules of the SDK checkout or install, and the digest of their files.
fn sdk_modules(root: &Path) -> io::Result<(BTreeSet<String>, [u8; 32])> {
    let mut names = BTreeSet::new();
    let mut digest = CompilationCacheKey::new(b"molt-library-sdk-v1");
    let mut directories = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in host::entries(&directory).required(&directory)? {
            let path = directory.join(entry.name);
            let kind = match entry.kind {
                Some(kind) => kind,
                None => host::kind(&path).required(&path)?,
            };
            if kind == Kind::Directory {
                directories.push(path);
            } else if path.extension().is_some_and(|suffix| suffix == "py") {
                files.push(path);
            }
        }
    }
    files.sort_unstable();
    for file in files {
        let relative = file.strip_prefix(root).expect("a file of the walk");
        digest.field(b"path", relative.as_os_str().as_encoded_bytes());
        digest.field(b"content", &host::read(&file).required(&file)?);
        let relative = relative.with_extension("");
        let mut parts: Vec<_> = relative.iter().filter_map(|part| part.to_str()).collect();
        if parts.last() == Some(&"__init__") {
            parts.pop();
        }
        if !parts.is_empty() {
            names.insert(parts.join("."));
        }
    }
    Ok((names, digest.finish_bytes()))
}

/// Where the library of a request is, and what names it.
struct Address {
    key: [u8; 32],
    entry: PathBuf,
    modules: BTreeSet<String>,
}

impl LibraryRequest<'_> {
    fn address(&self, environment: &Arc<BackendEnvironment>) -> io::Result<Address> {
        let (modules, sdk) = sdk_modules(self.sdk)?;
        let mut key = CompilationCacheKey::new(b"molt-library-v3");
        key.field(b"origin", &self.origin);
        key.field(b"settings", environment.codegen_identity().as_bytes());
        // The settings can say "this processor". This says which one it is.
        let machine =
            molt_backend::SimpleBackend::object_codegen_identity(Arc::clone(environment), None);
        key.field(b"machine", &serde_json::to_vec(&machine)?);
        key.field(b"sdk", &sdk);
        let key = key.finish_bytes();
        let name = format!("{}-{}", self.compiler, bytes_to_lower_hex(&key));
        Ok(Address {
            key,
            entry: self.store.join(name),
            modules,
        })
    }
}

/// What the compiler gives of a library.
struct Members {
    modules: Vec<Module>,
    c_modules: BTreeMap<String, Result<Body, Uncompiled>>,
    unread: Vec<Uncompiled>,
    objects: Vec<MappedObject>,
    finals: Vec<FinalMember>,
}

/// The library of this request, which this process makes unless it is there.
pub(in crate::backend_process) fn write_library(
    request: LibraryRequest<'_>,
    resources: &mut BackendResources,
) -> io::Result<Library> {
    let address = request.address(&resources.environment)?;
    address.library(request.store, request.final_tir, |names, work| {
        compile_library(&request, names, work, resources)
    })
}

impl Address {
    /// The library that is there, or that of `make`, which gets the names of the
    /// modules and a directory for its files.
    fn library(
        self,
        store: &Path,
        keep_final_tir: bool,
        make: impl FnOnce(BTreeSet<String>, &Path) -> io::Result<Members>,
    ) -> io::Result<Library> {
        let Self {
            key,
            entry,
            modules: names,
        } = self;
        let facts = entry.join(FACTS);
        if let Some(library) = Library::read(&facts, &key)?
            && library.serves(keep_final_tir)?
        {
            return Ok(library);
        }

        std::fs::create_dir_all(store)?;
        let maker = File::create(store.join(MAKER))?;
        maker.lock()?;
        // Another process can have made it while this one waited.
        let mut made = Library::read(&facts, &key)?;
        if let Some(library) = &made
            && library.serves(keep_final_tir)?
            && let Some(library) = made.take()
        {
            return Ok(library);
        }
        let staged = tempfile::Builder::new()
            .prefix(".library-")
            .tempdir_in(store)?;
        let work = tempfile::tempdir_in(staged.path())?;
        let Members {
            modules,
            c_modules,
            unread,
            objects,
            finals,
        } = make(names, work.path())?;
        let final_tir = staged.path().join("final");
        let final_digest = join_final_tir(&finals, keep_final_tir.then_some(&final_tir))?;
        if let Some(mut library) = made {
            // Only the file is new. It is of the same bodies, or the judge would read
            // another library.
            if library.final_digest != final_digest {
                let error = format!("the final TIR of {} is not reproducible", entry.display());
                return Err(io::Error::other(error));
            }
            std::fs::rename(&final_tir, &library.final_path)?;
            library.outcome = LibraryOutcome::Made;
            return Ok(library);
        }
        let joined = staged.path().join("archive");
        let content = write_native_archive_objects(&joined, &objects)?;
        drop((objects, finals));
        work.close()?;
        std::fs::create_dir_all(&entry)?;
        let archive = entry.join(archive_name(&content));
        std::fs::rename(&joined, &archive)?;
        if keep_final_tir {
            std::fs::rename(&final_tir, entry.join(final_name(&final_digest)))?;
        }
        // A rename can change the generation, so this is that of the file at its place.
        let written = generation(&archive);
        let library = Library {
            key,
            archive: PathBuf::new(),
            content,
            written,
            final_path: String::new(),
            final_digest,
            modules,
            c_modules,
            unread,
            outcome: LibraryOutcome::Made,
        };
        let bytes = rmp_serde::to_vec_named(&library).map_err(io::Error::other)?;
        // No reader takes the other files before the facts name them.
        let named = staged.path().join(FACTS);
        std::fs::write(&named, &bytes)?;
        std::fs::rename(&named, &facts)?;
        let read = Library::read(&facts, &key)?.ok_or_else(|| {
            let facts = facts.display();
            io::Error::other(format!("{facts} is not the library that was just written"))
        })?;
        Ok(Library {
            outcome: library.outcome,
            ..read
        })
    }
}

/// Each module of `names` and of the pinned Lib, and each C module.
fn compile_library(
    request: &LibraryRequest<'_>,
    mut names: BTreeSet<String>,
    work: &Path,
    resources: &mut BackendResources,
) -> io::Result<Members> {
    // A body names each entry of the whole contract. The program that links
    // the body checks its needs against the runtime that it has.
    let entries: Vec<_> = RuntimeFn::ALL.iter().map(|entry| entry.symbol()).collect();
    let entries = entries.join("\n");
    let path = work.join("entries");
    std::fs::write(&path, &entries)?;
    let path = path
        .to_str()
        .ok_or_else(|| io::Error::other("the library directory is not text"))?;
    let digest = ContentIdentity::of_bytes(entries.as_bytes()).sha256;
    resources.environment = Arc::new(resources.environment.with_runtime(path.to_owned(), digest));
    let resources = &*resources;

    let minor = TargetMinor::from_minor(request.revision.target_minor)
        .ok_or_else(|| io::Error::other("unsupported library target"))?;
    let target = Target {
        store: "",
        minor,
        sys_platform: request.revision.target_sys_platform.as_deref(),
        version_micro: request.version_micro,
        version_release: request.version_release,
        version_serial: request.version_serial,
    };
    let filesystem = request.revision.filesystem.as_ref();
    let c_modules = filesystem
        .and_then(|filesystem| filesystem.sdk_search.as_ref())
        .map_or(&[][..], |search| &search.extension_modules);
    let mut session = OwnerSession::default();
    let admitted = session.with_image_sources(&request.revision, |search, _| {
        names.extend(search.pinned_names());
        let mut unread = Vec::new();
        let mut ids = Vec::with_capacity(names.len());
        for name in &names {
            match search.select(name, Use::Root) {
                Ok(Load::Source(source)) => ids.push((name.as_str(), source.source)),
                // The file is there, and the compiler does not read it.
                Ok(Load::Invalid) => match search.provider(name) {
                    Some(ImageProvider::Invalid {
                        source: Ok(source), ..
                    }) => unread.push(Uncompiled::PinnedSource(source)),
                    Some(ImageProvider::Extension) => unread.push(Uncompiled::Unanswered {
                        module: name.clone(),
                        gap: ProviderRefusal::NoSource,
                    }),
                    _ => return Err(format!("the search lost the file of {name}")),
                },
                // This target has no such module, or it has no code.
                Ok(Load::Absent | Load::Excluded | Load::Namespace) => {}
                Ok(Load::Failed(cause)) => return Err(format!("{name}: {cause}")),
                Err(ProviderGap::Refused(gap)) => unread.push(Uncompiled::Unanswered {
                    module: name.clone(),
                    gap,
                }),
                Err(ProviderGap::Fault(fault)) => return Err(fault.text(name)),
            }
        }
        let search: &dyn ImageSearch = search;
        let units: Vec<_> = ids
            .iter()
            .filter_map(|(name, source)| match search.provider(name)? {
                ImageProvider::Source {
                    id,
                    filename,
                    is_package,
                    stdlib,
                    pinned_classes,
                    sha256,
                    file,
                    ..
                } => Some(Unit {
                    name,
                    found: name,
                    id,
                    source,
                    sha256,
                    file,
                    stdlib,
                    builtin: is_builtin(name, stdlib, c_modules),
                    filename: filename.to_str()?,
                    is_package,
                    pinned_classes,
                    start: None,
                }),
                _ => None,
            })
            .collect();
        let members = members(&units, &target, work, request.final_tir, resources);
        let members = members.map_err(|error| error.to_string())?;
        search.unchanged(None)?;
        Ok((members, unread))
    });
    let (members, unread) = match admitted.map_err(io::Error::other)? {
        Admission::Held(held) => held,
        Admission::NoEntry(gap) => return Err(io::Error::other(gap.to_string())),
        Admission::Unprovided { module, gap } => {
            return Err(io::Error::other(gap.text(&module)));
        }
        Admission::Rejected(source, _) => {
            return Err(io::Error::other(
                Uncompiled::PinnedSource(source).to_string(),
            ));
        }
        Admission::NeedsAssessment(_) | Admission::Providers(_) => {
            return Err(io::Error::other("a library requires a source entry"));
        }
    };
    let mut modules = Vec::with_capacity(members.len());
    let mut objects = Vec::with_capacity(members.len());
    let mut finals = Vec::with_capacity(members.len());
    for (module, compiled) in members {
        modules.push(module);
        if let Some((object, final_tir)) = compiled {
            objects.push(object);
            finals.push(final_tir);
        }
    }
    let mut c_modules = BTreeMap::new();
    if let Some(provided) = request.c_modules {
        let keep = request.final_tir;
        for (name, body, compiled) in c_members(provided, work, keep, resources)? {
            c_modules.insert(name, body);
            if let Some((function, c_object, final_tir)) = compiled {
                objects.extend([function, c_object]);
                finals.push(final_tir);
            }
        }
    }

    Ok(Members {
        modules,
        c_modules,
        unread,
        objects,
        finals,
    })
}

/// The digest of the final TIR of every member, and with `output` one file of it.
/// A body has the names of what it calls, so no body is decoded or encoded again.
///
/// Requires: with `output`, each member is a [`FinalMember::File`].
fn join_final_tir(members: &[FinalMember], output: Option<&PathBuf>) -> io::Result<[u8; 32]> {
    let declarations: Vec<_> = members
        .iter()
        .flat_map(|member| match member {
            FinalMember::File(program) => &program.declarations,
            FinalMember::Digests { declarations, .. } => declarations,
        })
        .cloned()
        .collect();
    let facts = ProgramFacts {
        target_plan: members.first().map_or("", |member| match member {
            FinalMember::File(program) => &program.target_plan,
            FinalMember::Digests { target_plan, .. } => target_plan,
        }),
        module_registry: None,
        code_slots: None,
        library: None,
    };
    let rows = members.iter().flat_map(|member| {
        let (program, digests) = match member {
            FinalMember::File(program) => (Some(program), &[][..]),
            FinalMember::Digests { rows, .. } => (None, &rows[..]),
        };
        let program = program.into_iter().flat_map(|program| program.rows());
        // The digest of a program has that of each body, and no byte of one.
        let digests = digests.iter().map(|&(entry, sha256)| FinalRow {
            entry,
            body: FinalBody::Wire(&[], sha256),
        });
        program.map(|(_, row)| row).chain(digests)
    });
    let mut file = output.map(File::create).transpose()?;
    let sink = file.as_mut().map(|file| file as &mut dyn std::io::Write);
    write_final_program(facts, &declarations, rows, sink).map_err(io::Error::other)
}

/// The final TIR of a member.
enum FinalMember {
    /// The system holds the bodies as pages of this file, and this process holds
    /// none.
    File(Box<FinalProgram>),
    /// No judge asked for the bodies, so the file of the member is gone.
    Digests {
        target_plan: String,
        declarations: Vec<FunctionIR>,
        rows: Vec<(Option<CompiledExecutionEntry>, [u8; 32])>,
    },
}

/// The object and the final TIR of a member that has a body.
type Files = Option<(MappedObject, FinalMember)>;

/// The modules that compile together. The largest one starts first and alone, and
/// the memory that it took is the measure of each later one. So the sum of those
/// that run stays in `room`, and one module always runs.
struct Drivers {
    state: Mutex<DriverState>,
    ended: Condvar,
    /// The memory of the process before the first module.
    before: u64,
    room: u64,
}

struct DriverState {
    /// The rows that no driver has, the one with the most syntax nodes last.
    unstarted: Vec<usize>,
    running: u64,
    most: u64,
    /// The largest share of one module. None: no module has ended.
    share: Option<u64>,
}

impl Drivers {
    fn state(&self) -> MutexGuard<'_, DriverState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(&self) -> Option<usize> {
        let mut state = self.state();
        loop {
            let fits = state
                .share
                .is_some_and(|share| (state.running + 1).saturating_mul(share) <= self.room);
            if state.unstarted.is_empty() || state.running == 0 || fits {
                break;
            }
            state = self
                .ended
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        let row = state.unstarted.pop()?;
        state.running += 1;
        state.most = state.most.max(state.running);
        Some(row)
    }

    /// `peak` is the most memory that the process had.
    fn end(&self, peak: u64) {
        let mut state = self.state();
        state.running -= 1;
        let share = peak.saturating_sub(self.before) / state.most;
        state.share = state.share.max(Some(share));
        self.ended.notify_all();
    }
}

/// Compile each module on its own. A driver thread waits in the compiler pool
/// for the bodies of its module, so no pool thread starts a second module while
/// it holds one.
fn members(
    units: &[Unit<'_>],
    target: &Target<'_>,
    directory: &Path,
    keep_final_tir: bool,
    resources: &BackendResources,
) -> io::Result<Vec<(Module, Files)>> {
    let threads =
        molt_backend::tir::pipeline_cache::tir_optimization_resource_plan(&resources.environment)
            .threads;
    let mut unstarted: Vec<_> = (0..units.len()).collect();
    unstarted.sort_by_key(|&index| units[index].source.tree().len());
    let drivers = Drivers {
        state: Mutex::new(DriverState {
            unstarted,
            running: 0,
            most: 0,
            share: None,
        }),
        ended: Condvar::new(),
        before: current_process_rss_bytes().unwrap_or(0),
        room: backend_memory_headroom_bytes(&resources.environment),
    };
    let members = Mutex::new(Vec::with_capacity(units.len()));
    let drive = || {
        while let Some(index) = drivers.start() {
            let unit = &units[index];
            let object = directory.join(format!("{index}.o"));
            let member = member(unit.name, &object, keep_final_tir, |sink| {
                let bound = lower(unit, target)?;
                let row = source_row(unit, bound.globals.clone(), Some(bound.symbol.clone()));
                compile(unit.name, bound, row, resources, sink)
            });
            let member = member.map(|(body, compiled)| {
                let module = Module {
                    name: unit.name.to_owned(),
                    sha256: *unit.sha256,
                    filename: unit.filename.to_owned(),
                    is_package: unit.is_package,
                    builtin: unit.builtin,
                    body,
                };
                (module, compiled)
            });
            drivers.end(current_process_peak_rss_bytes().unwrap_or(0));
            let mut members = members.lock().unwrap_or_else(PoisonError::into_inner);
            members.push((index, member));
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            std::thread::Builder::new()
                .name("molt-library".to_owned())
                .stack_size(DRIVER_STACK_BYTES)
                .spawn_scoped(scope, drive)
                .expect("a library driver thread");
        }
    });
    let mut members = members.into_inner().unwrap_or_else(PoisonError::into_inner);
    members.sort_unstable_by_key(|(index, _)| *index);
    members.into_iter().map(|(_, member)| member).collect()
}

/// A C module: the function that calls its `PyInit`, and the object that has it.
type CMember = (
    String,
    Result<Body, Uncompiled>,
    Option<(MappedObject, MappedObject, FinalMember)>,
);

fn c_members(
    provided: &CModules,
    directory: &Path,
    keep_final_tir: bool,
    resources: &BackendResources,
) -> io::Result<Vec<CMember>> {
    let names = provided.modules.keys();
    let inits: Vec<_> = names.clone().map(|name| format!("PyInit_{name}")).collect();
    let objects = provided.objects(&inits)?;
    let mut members = Vec::with_capacity(objects.len());
    for ((name, init), c_object) in names.zip(&inits).zip(objects) {
        let function = directory.join(format!("{init}.function.o"));
        let (body, compiled) = member(name, &function, keep_final_tir, |sink| {
            let (symbol, _) = symbols(name);
            let function = application_entries::c_module(&symbol, name, init);
            let bodies = CompilerBodies::admit(vec![function])
                .map_err(|error| BodyStep::Document.failed(name, error))?;
            let row = c_row(name, symbol.clone());
            let bound = BoundModule {
                symbol,
                bodies,
                globals: Vec::new(),
                lost: LostSites::new(),
            };
            compile(name, bound, row, resources, sink)
        })?;
        let compiled = match compiled {
            None => None,
            Some((function, final_tir)) => {
                let path = directory.join(format!("{init}.o"));
                std::fs::write(&path, c_object)?;
                Some((function, MappedObject::file(&path)?, final_tir))
            }
        };
        members.push((name.clone(), body, compiled));
    }
    Ok(members)
}

/// What the compiler gives of one body: its facts, its object and the digest of
/// its final TIR.
type Compiled = (Body, Vec<u8>, [u8; 32]);

/// A failure of the host ends the step. A failure of the compiler is a fact of
/// this module.
fn member(
    name: &str,
    object: &Path,
    keep_final_tir: bool,
    compile: impl FnOnce(File) -> Result<Compiled, Uncompiled>,
) -> io::Result<(Result<Body, Uncompiled>, Files)> {
    let path = object.with_extension("final");
    let sink = File::create(&path)?;
    let work = std::panic::AssertUnwindSafe(|| compile(sink));
    Ok(match isolated(name, work) {
        Ok((body, bytes, digest)) => {
            let final_tir = FinalProgram::read(MappedObject::file(&path)?, &digest)
                .map_err(io::Error::other)?;
            // Only the registry names the body of another module.
            let rows: Result<Vec<_>, _> = final_tir
                .rows()
                .map(|(declaration, row)| match row.body {
                    FinalBody::Wire(_, sha256) => Ok((row.entry, sha256)),
                    _ => Err(format!("a body names `{}`", declaration.name)),
                })
                .collect();
            match rows {
                Err(cause) => (Err(BodyStep::Document.failed(name, cause)), None),
                Ok(rows) => {
                    std::fs::write(object, bytes)?;
                    // A host can refuse to remove a mapped file, so the map ends first.
                    let final_tir = if keep_final_tir {
                        FinalMember::File(Box::new(final_tir))
                    } else {
                        let FinalProgram {
                            target_plan,
                            declarations,
                            ..
                        } = { final_tir };
                        std::fs::remove_file(&path)?;
                        FinalMember::Digests {
                            target_plan,
                            declarations,
                            rows,
                        }
                    };
                    (Ok(body), Some((MappedObject::file(object)?, final_tir)))
                }
            }
        }
        Err(cause) => (Err(cause), None),
    })
}

/// `row` proves the slots of the module. The program owns the registry.
fn compile(
    name: &str,
    bound: BoundModule,
    row: Row,
    resources: &BackendResources,
    sink: File,
) -> Result<Compiled, Uncompiled> {
    let BoundModule {
        symbol,
        mut bodies,
        globals,
        lost,
    } = bound;
    let slots = bodies
        .code_slots(std::iter::empty())
        .map_err(|error| BodyStep::CodeSlots.failed(name, error))?;
    let callables = bodies.take_callables();
    let module_slots = bodies.take_module_imports(name);
    let code_slots = slots.iter().map(|(owner, _)| owner.to_owned()).collect();
    let registry = ApplicationRegistryPacker::pack(catalogue(vec![row]))
        .map_err(|error| BodyStep::Registry.failed(name, error))?;
    let mut document = bodies
        .bind(Some(registry), slots)
        .map_err(|error| BodyStep::CodeSlots.failed(name, error))?;
    let (roots, callables) = live_requirements(&document, &callables, &resources.environment);
    molt_backend::passes::eliminate_dead_functions_with_roots(
        &resources.environment,
        &mut document.ir,
        &roots,
    );
    let initializer = document
        .ir
        .functions
        .iter()
        .find(|function| function.name == symbol)
        .ok_or_else(|| BodyStep::Declaration.failed(name, "no initializer"))?
        .extern_declaration()
        .map_err(|error| BodyStep::Declaration.failed(name, error))?;
    let ungenerated = |causes| Uncompiled::Codegen {
        module: name.to_owned(),
        causes,
    };
    let mut backend = resources.object_compiler(&resources.environment, None);
    backend.program_scope = molt_backend::NativeProgramScope::LibraryModule;
    backend.skip_shared_stdlib_partition = true;
    backend.emit_app_callable_resolver = false;
    backend.final_program = FinalOutput {
        sink: Some(sink),
        library: None,
    };
    let output = backend
        .compile_checked(document.ir)
        .map_err(|error| ungenerated(codegen::causes(&error)))?;
    let late_tir = output.late_tir.ok_or_else(|| {
        ungenerated(vec![CodegenCause::FinalProgram(
            "it has no digest".to_owned(),
        )])
    })?;
    let body = Body {
        globals,
        initializer,
        code_slots,
        module_slots,
        callables,
        lost,
    };
    Ok((body, output.bytes, late_tir.digest))
}

#[cfg(test)]
impl Library {
    /// The library of no module, with the archive that is there.
    pub(in crate::backend_process) fn of_archive(archive: &Path, key: [u8; 32]) -> Self {
        Self {
            key,
            archive: archive.to_owned(),
            content: ContentIdentity::of_bytes(&std::fs::read(archive).unwrap()),
            written: generation(archive),
            final_path: String::new(),
            final_digest: [0; 32],
            modules: Vec::new(),
            c_modules: BTreeMap::new(),
            unread: Vec::new(),
            outcome: LibraryOutcome::Found,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_library_of_another_request_or_with_a_changed_archive_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let facts = directory.path().join(FACTS);
        let content = ContentIdentity::of_bytes(b"members");
        let archive = directory.path().join(archive_name(&content));
        std::fs::write(&archive, b"members").unwrap();
        let library = Library::of_archive(&archive, [1; 32]);
        std::fs::write(&facts, rmp_serde::to_vec_named(&library).unwrap()).unwrap();
        let is_there = |key| Library::read(&facts, &[key; 32]).unwrap().is_some();
        assert!(is_there(1));
        assert!(!is_there(2));
        // A copy has another generation and the same bytes.
        std::fs::remove_file(&archive).unwrap();
        std::fs::write(&archive, b"members").unwrap();
        assert!(is_there(1));
        std::fs::remove_file(&archive).unwrap();
        assert!(!is_there(1));
        std::fs::write(&archive, b"mambers").unwrap();
        assert!(!is_there(1));
        // What the host does not read is not a library that is not there.
        std::fs::remove_file(&archive).unwrap();
        std::fs::create_dir(&archive).unwrap();
        assert!(Library::read(&facts, &[1; 32]).is_err());
        std::fs::remove_file(&facts).unwrap();
        std::fs::create_dir(&facts).unwrap();
        assert!(Library::read(&facts, &[1; 32]).is_err());
    }

    /// What the host does not read can be a good library, so its next maker stops
    /// there and does not replace it.
    #[test]
    fn a_maker_stops_at_a_library_that_it_cannot_read() {
        let directory = tempfile::tempdir().unwrap();
        let [sdk, store] = ["sdk", "store"].map(|name| directory.path().join(name));
        std::fs::create_dir(&sdk).unwrap();
        let request = LibraryRequest {
            revision: wire::ProgramRevisionRequest {
                operation: 1,
                revision: 1,
                previous: None,
                target_minor: 15,
                target_sys_platform: None,
                initializers: None,
                callables: None,
                application_entries: None,
                filesystem: None,
            },
            origin: [0; 32],
            compiler: "compiler",
            sdk: &sdk,
            store: &store,
            version_micro: 0,
            version_release: "final",
            version_serial: 0,
            c_modules: None,
            final_tir: false,
        };
        let mut resources = BackendResources::default();
        let Address { key, entry, .. } = request.address(&resources.environment).unwrap();
        let facts = entry.join(FACTS);
        std::fs::create_dir_all(&facts).unwrap();
        let cause = Library::read(&facts, &key).err().unwrap().to_string();
        let error = write_library(request, &mut resources).err().unwrap();
        assert_eq!(error.to_string(), cause);
        assert!(facts.is_dir());
    }

    /// HF-1636. The reply of a build says if it did the work of its library. The
    /// runner reads these words.
    #[test]
    fn the_second_build_finds_the_library_of_the_first() {
        let store = tempfile::tempdir().unwrap();
        let object = object::write::Object::new(
            object::BinaryFormat::Elf,
            object::Architecture::X86_64,
            object::Endianness::Little,
        )
        .write()
        .unwrap();
        let mut runs = 0;
        let mut build = |keep_final_tir| {
            let address = Address {
                key: [1; 32],
                entry: store.path().join("entry"),
                modules: BTreeSet::new(),
            };
            let library = address.library(store.path(), keep_final_tir, |_, work| {
                runs += 1;
                let path = work.join("member.o");
                std::fs::write(&path, &object)?;
                Ok(Members {
                    modules: Vec::new(),
                    c_modules: BTreeMap::new(),
                    unread: Vec::new(),
                    objects: vec![MappedObject::file(&path)?],
                    finals: Vec::new(),
                })
            });
            let used = library.unwrap().used(0, Vec::new());
            (serde_json::to_value(used).unwrap()["outcome"].clone(), runs)
        };
        assert_eq!(build(false), ("made".into(), 1));
        assert_eq!(build(false), ("found".into(), 1));
        // The judge needs the final TIR, which the first two builds did not ask for.
        assert_eq!(build(true), ("made".into(), 2));
        assert_eq!(build(true), ("found".into(), 2));
    }
}
