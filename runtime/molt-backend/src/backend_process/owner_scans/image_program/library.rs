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
//! The files are in one directory of the compile cache, which has the name
//! of its inputs: the digest of the compiler, then that of the request. The facts
//! hold the same digest, so a reader never takes another library for the one that
//! it asked for. A build that finds none makes it: the first build of a Python
//! does, and so does one after the retention of the cache removed a directory that
//! no build used for a day.

use std::collections::BTreeSet;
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
use molt_ir::addressed_program::AppCallableRequirements;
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
use serde::{Deserialize, Serialize};

use super::codegen::{self, CodegenCause};
use super::{
    BodyStep, BoundModule, ImageProvider, ImageSearch, LostSites, OwnerSession, ProviderGap,
    ProviderRefusal, Target, Uncompiled, Unit, catalogue, is_builtin, isolated, live_requirements,
    lower, source_row, wire,
};
use crate::backend_process::BackendResources;
use crate::backend_process::input::ContentIdentity;
use crate::backend_process::native_batch::{MappedObject, write_native_archive_objects};
use crate::backend_process::shared_stdlib_cache::refresh_cache_entry_recency;

/// The files of one directory.
const FACTS: &str = "facts";
const ARCHIVE: &str = "library.a";
const FINAL_TIR: &str = "library.final";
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
    /// The archive when its writer hashed it. A later one is hashed again.
    written: Option<StatToken>,
    /// Where the file of the final TIR of each body of the archive is, if a
    /// build asked for it.
    #[serde(skip)]
    final_path: String,
    /// The digest of that file, which the maker knows without writing it.
    final_digest: [u8; 32],
    /// In the order of their names.
    modules: Vec<Module>,
    /// Why a name of the library has no source to compile.
    unread: Vec<Uncompiled>,
}

/// What one image took from a library.
#[derive(Serialize)]
pub(in crate::backend_process) struct LibraryUse {
    /// The modules with a body, and those that the image took.
    modules: usize,
    linked: usize,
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
        library.archive = facts.with_file_name(ARCHIVE);
        if library.key != *key || !library.has_its_archive()? {
            return Ok(None);
        }
        library.final_path = facts
            .with_file_name(FINAL_TIR)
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

    pub(super) fn used(&self, linked: usize) -> LibraryUse {
        let absent = self.modules.iter().filter_map(|module| {
            let cause = module.body.as_ref().err()?;
            Some((Some(&module.filename), cause))
        });
        let absent = absent.chain(self.unread.iter().map(|cause| (None, cause)));
        LibraryUse {
            modules: self.modules.iter().filter(|row| row.body.is_ok()).count(),
            linked,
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

/// The library of this request, which this process makes unless it is there.
pub(in crate::backend_process) fn write_library(
    request: LibraryRequest<'_>,
    resources: &mut BackendResources,
) -> io::Result<Library> {
    let Address {
        key,
        entry,
        modules: mut names,
    } = request.address(&resources.environment)?;
    let facts = entry.join(FACTS);
    // A maker can replace the library during this read, so an error here decides
    // nothing. The read below has the lock.
    if let Ok(Some(library)) = Library::read(&facts, &key)
        && library.serves(request.final_tir)?
    {
        return Ok(library);
    }

    std::fs::create_dir_all(request.store)?;
    let maker = File::create(request.store.join(MAKER))?;
    maker.lock()?;
    // Another process can have made it while this one waited.
    let mut made = Library::read(&facts, &key)?;
    if let Some(library) = &made
        && library.serves(request.final_tir)?
        && let Some(library) = made.take()
    {
        return Ok(library);
    }
    let staged = tempfile::Builder::new()
        .prefix(".library-")
        .tempdir_in(request.store)?;
    let work = tempfile::tempdir_in(staged.path())?;
    // A body names each entry of the whole contract. The program that links
    // the body checks its needs against the runtime that it has.
    let entries: Vec<_> = RuntimeFn::ALL.iter().map(|entry| entry.symbol()).collect();
    let entries = entries.join("\n");
    let path = work.path().join("entries");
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
        let members = members(&units, &target, work.path(), request.final_tir, resources);
        let members = members.map_err(|error| error.to_string())?;
        search.unchanged(None)?;
        Ok((members, unread))
    });
    let (members, unread) = match admitted.map_err(io::Error::other)? {
        super::Admission::Held(held) => held,
        _ => return Err(io::Error::other("the library search has no entry")),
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

    let final_tir = staged.path().join(FINAL_TIR);
    let final_digest = join_final_tir(&finals, request.final_tir.then_some(&final_tir))?;
    if let Some(library) = made {
        // Another process can link that archive now, so only the file is new. It
        // is of the same bodies, or the judge would read another library.
        if library.final_digest != final_digest {
            let error = format!("the final TIR of {} is not reproducible", entry.display());
            return Err(io::Error::other(error));
        }
        std::fs::rename(&final_tir, &library.final_path)?;
        return Ok(library);
    }
    let archive = staged.path().join(ARCHIVE);
    let content = write_native_archive_objects(&archive, &objects)?;
    let written = generation(&archive);
    drop((objects, finals));
    work.close()?;
    let library = Library {
        key,
        archive: PathBuf::new(),
        content,
        written,
        final_path: String::new(),
        final_digest,
        modules,
        unread,
    };
    let bytes = rmp_serde::to_vec_named(&library).map_err(io::Error::other)?;
    std::fs::write(staged.path().join(FACTS), &bytes)?;
    // Only a maker writes here, and this process is the one maker. So what is
    // there is what this process read above, and it is not this library.
    if host::link_metadata(&entry).found()?.is_some() {
        std::fs::remove_dir_all(&entry)?;
    }
    molt_artifact_publish::publish_directory_exclusive(staged.path(), &entry)?;
    Library::read(&facts, &key)?
        .ok_or_else(|| io::Error::other(format!("{} is not what was written", facts.display())))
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

/// A module, and its object and final TIR if it has a body.
type Member = (Module, Option<(MappedObject, FinalMember)>);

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
) -> io::Result<Vec<Member>> {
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
            let member = member(
                &units[index],
                target,
                &directory.join(format!("{index}.o")),
                keep_final_tir,
                resources,
            );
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

/// A failure of the host ends the step. A failure of the compiler is a fact of
/// this module.
fn member(
    unit: &Unit<'_>,
    target: &Target<'_>,
    object: &Path,
    keep_final_tir: bool,
    resources: &BackendResources,
) -> io::Result<Member> {
    let path = object.with_extension("final");
    let sink = std::fs::File::create(&path)?;
    let work = std::panic::AssertUnwindSafe(|| compile(unit, target, resources, sink));
    let (body, compiled) = match isolated(unit.name, work) {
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
                Err(cause) => (Err(BodyStep::Document.failed(unit.name, cause)), None),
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
    };
    let module = Module {
        name: unit.name.to_owned(),
        sha256: *unit.sha256,
        filename: unit.filename.to_owned(),
        is_package: unit.is_package,
        builtin: unit.builtin,
        body,
    };
    Ok((module, compiled))
}

fn compile(
    unit: &Unit<'_>,
    target: &Target<'_>,
    resources: &BackendResources,
    sink: std::fs::File,
) -> Result<(Body, Vec<u8>, [u8; 32]), Uncompiled> {
    let BoundModule {
        symbol,
        mut bodies,
        globals,
        lost,
    } = lower(unit, target)?;
    let slots = bodies
        .code_slots(std::iter::empty())
        .map_err(|error| BodyStep::CodeSlots.failed(unit.name, error))?;
    let callables = bodies.take_callables();
    let module_slots = bodies.take_module_imports(unit.name);
    let code_slots = slots.iter().map(|(owner, _)| owner.to_owned()).collect();
    let row = source_row(unit, globals.clone(), Some(symbol.clone()));
    let registry = ApplicationRegistryPacker::pack(catalogue(vec![row]))
        .map_err(|error| BodyStep::Registry.failed(unit.name, error))?;
    // The row proves the slots of this module. The program owns the registry.
    let mut document = bodies
        .bind(Some(registry), slots)
        .map_err(|error| BodyStep::CodeSlots.failed(unit.name, error))?;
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
        .ok_or_else(|| BodyStep::Declaration.failed(unit.name, "no initializer"))?
        .extern_declaration()
        .map_err(|error| BodyStep::Declaration.failed(unit.name, error))?;
    let ungenerated = |causes| Uncompiled::Codegen {
        module: unit.name.to_owned(),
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
            unread: Vec::new(),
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
        let archive = directory.path().join(ARCHIVE);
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
}
