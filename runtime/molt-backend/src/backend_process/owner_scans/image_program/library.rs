//! The library: each module of the pinned Lib and of the SDK, compiled once.
//!
//! No row of the registry is fixed, so each import runs the import system and
//! no body names a body of another module. Thus one module is one object, and a
//! program links the objects of the modules that its registry names. The facts
//! file says what a program must know of a module that it does not lower. The
//! file of final TIR has the bodies of the archive for the reference judge, so
//! the program that it judges is the one that a user builds.
//!
//! The compiler binary owns the three files. The receipt step replaces them when an
//! input of their identity changes, and no program build writes them.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use molt_backend::module_registry::ApplicationRegistryPacker;
use molt_discovery::TargetMinor;
use molt_discovery::flow::solve::{Load, Use};
use molt_ir::addressed_program::AppCallableRequirements;
use molt_ir::backend_environment::BackendEnvironment;
use molt_ir::content_digest::{CompilationCacheKey, bytes_to_lower_hex};
use molt_ir::ir::FunctionIR;
use molt_ir::ir::registry_catalog::RegistryCatalogPacker;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::final_program::{
    FinalBody, FinalLibrary, FinalOutput, FinalProgram, ProgramFacts, write_final_program,
};
use serde::{Deserialize, Serialize};

use super::{
    BoundModule, ImageProvider, ImageSearch, OwnerSession, ProviderGap, Refusal, Target, Unit,
    catalogue, is_builtin, live_requirements, lower, panic_message, source_row, wire,
};
use crate::backend_process::BackendResources;
use crate::backend_process::input::ContentIdentity;
use crate::backend_process::native_batch::{MappedObject, write_native_archive_objects};

/// The stack of a thread that compiles modules, as a compiler pool has it.
const DRIVER_STACK_BYTES: usize = molt_backend::tir::pipeline_cache::COMPILE_THREAD_STACK_BYTES;

/// One module of the archive, with every input that selects its body.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Module {
    pub(super) name: String,
    sha256: [u8; 32],
    pub(super) filename: String,
    pub(super) is_package: bool,
    pub(super) builtin: bool,
    pub(super) globals: Vec<String>,
    /// The declaration of the body that the registry names.
    pub(super) initializer: FunctionIR,
    /// The symbols that own a code slot. The program gives them their numbers.
    pub(super) code_slots: Vec<String>,
    pub(super) callables: AppCallableRequirements,
}

/// The facts file, and the archive that it names.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::backend_process) struct Library {
    /// Of the request that made it, the code generation settings and the SDK.
    identity: [u8; 32],
    /// The settings alone. A program that has others compiles its own bodies.
    settings: [u8; 32],
    pub(in crate::backend_process) archive: PathBuf,
    pub(in crate::backend_process) content: ContentIdentity,
    /// The final TIR of each body of the archive.
    pub(in crate::backend_process) final_tir: FinalLibrary,
    /// In the order of their names.
    modules: Vec<Module>,
}

impl Library {
    pub(in crate::backend_process) fn read(facts: &Path) -> io::Result<Self> {
        let library: Self =
            rmp_serde::from_slice(&std::fs::read(facts)?).map_err(io::Error::other)?;
        let size = library.archive.metadata()?.len();
        if size != library.content.size {
            return Err(io::Error::other(format!(
                "{} is not the archive of {}",
                library.archive.display(),
                facts.display()
            )));
        }
        Ok(library)
    }

    pub(in crate::backend_process) fn has_settings(
        &self,
        environment: &BackendEnvironment,
    ) -> bool {
        self.settings == *environment.codegen_identity().as_bytes()
    }

    /// The module that has the same body as `unit` would give.
    pub(super) fn module(&self, unit: &Unit<'_>) -> Option<&Module> {
        let index = self
            .modules
            .binary_search_by(|module| module.name.as_str().cmp(unit.name))
            .ok()?;
        let module = &self.modules[index];
        (unit.start.is_none()
            && unit.stdlib
            && module.sha256 == *unit.sha256
            && module.filename == unit.filename
            && module.is_package == unit.is_package
            && module.builtin == unit.builtin)
            .then_some(module)
    }
}

/// What the receipt step asks for. The caller made `revision` from the same
/// receipt fields that a build uses.
pub(in crate::backend_process) struct LibraryRequest<'a> {
    pub(in crate::backend_process) revision: wire::ProgramRevisionRequest,
    /// Every input of the request, by content.
    pub(in crate::backend_process) inputs: &'a [u8],
    pub(in crate::backend_process) sdk: &'a Path,
    pub(in crate::backend_process) facts: &'a Path,
    pub(in crate::backend_process) version_micro: u8,
    pub(in crate::backend_process) version_release: &'a str,
    pub(in crate::backend_process) version_serial: u8,
}

/// The modules of the SDK checkout or install, and the digest of their files.
fn sdk_modules(root: &Path) -> io::Result<(BTreeSet<String>, [u8; 32])> {
    let mut names = BTreeSet::new();
    let mut digest = CompilationCacheKey::new(b"molt-library-sdk-v1");
    let mut directories = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(&directory)? {
            let path = entry?.path();
            if path.is_dir() {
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
        digest.field(b"content", &std::fs::read(&file)?);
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

/// Write the archive and its facts, unless the facts already have this
/// identity. The result has the modules without a member, and why.
pub(in crate::backend_process) fn write_library(
    request: LibraryRequest<'_>,
    resources: &mut BackendResources,
) -> io::Result<(Library, Vec<(String, String)>)> {
    let (mut names, sdk) = sdk_modules(request.sdk)?;
    let settings = *resources.environment.codegen_identity().as_bytes();
    let mut identity = CompilationCacheKey::new(b"molt-library-v1");
    identity.field(b"request", request.inputs);
    identity.field(b"settings", &settings);
    identity.field(b"sdk", &sdk);
    let identity = identity.finish_bytes();
    // Facts that no reader can take are those of an earlier compiler.
    let earlier = Library::read(request.facts).ok();
    let earlier = match earlier {
        // A program build does not read the final TIR, so only this step can
        // find that the file is gone.
        Some(library)
            if library.identity == identity && Path::new(&library.final_tir.path).is_file() =>
        {
            return Ok((library, Vec::new()));
        }
        other => other.map(|library| [library.archive, library.final_tir.path.into()]),
    };

    let directory = request.facts.parent().unwrap_or(Path::new("."));
    let work = tempfile::tempdir_in(directory)?;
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
        let mut absent = Vec::new();
        let mut ids = Vec::with_capacity(names.len());
        for name in &names {
            match search.select(name, Use::Root) {
                Ok(Load::Source(source)) => ids.push((name.as_str(), source.source)),
                Ok(_) => {}
                Err(
                    gap @ (ProviderGap::MissingPinnedSource { .. }
                    | ProviderGap::UnreadPinnedSource { .. }),
                ) => return Err(format!("{name}: {gap:?}")),
                Err(gap) => absent.push((name.clone(), format!("{gap:?}"))),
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
                    ..
                } => Some(Unit {
                    name: *name,
                    found: *name,
                    id,
                    source: &**source,
                    sha256,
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
        let members = members(&units, &target, work.path(), resources);
        search.unchanged(None)?;
        Ok((members, absent))
    });
    let (members, mut absent) = match admitted.map_err(io::Error::other)? {
        super::Admission::Held(held) => held,
        _ => return Err(io::Error::other("the library search has no entry")),
    };
    let mut modules = Vec::with_capacity(members.len());
    let mut objects = Vec::with_capacity(members.len());
    let mut finals = Vec::with_capacity(members.len());
    for (name, member) in members {
        match member {
            Ok((module, object, final_tir)) => {
                modules.push(module);
                objects.push(object);
                finals.push(final_tir);
            }
            Err(cause) => absent.push((name, cause)),
        }
    }

    // The archive has the name of its identity, so a build that read earlier
    // facts links its own archive or none.
    let beside = |suffix: &str| {
        let mut path = request.facts.as_os_str().to_owned();
        path.push(format!(
            ".{}.{suffix}",
            &bytes_to_lower_hex(&identity)[..16]
        ));
        PathBuf::from(path)
    };
    let archive = beside("a");
    let content = write_native_archive_objects(&archive, &objects)?;
    let final_tir = join_final_tir(&finals, work.path(), &beside("final"))?;
    let library = Library {
        identity,
        settings,
        archive,
        content,
        final_tir,
        modules,
    };
    let facts = rmp_serde::to_vec_named(&library).map_err(io::Error::other)?;
    molt_artifact_publish::write_bytes_atomically(request.facts, &facts)?;
    let current = [
        library.archive.as_path(),
        Path::new(&library.final_tir.path),
    ];
    for earlier in earlier.into_iter().flatten() {
        if !current.contains(&earlier.as_path()) {
            std::fs::remove_file(earlier)?;
        }
    }
    Ok((library, absent))
}

/// One file of the final TIR of every member. A body has the names of what it
/// calls, so no body is decoded or encoded again.
fn join_final_tir(
    members: &[MemberTir],
    directory: &Path,
    output: &Path,
) -> io::Result<FinalLibrary> {
    let members: Vec<_> = members
        .iter()
        .map(|MemberTir { path, digest }| {
            FinalProgram::read(std::fs::read(path)?, digest).map_err(io::Error::other)
        })
        .collect::<io::Result<_>>()?;
    let mut declarations = Vec::new();
    for member in &members {
        for (declaration, row) in member.rows() {
            // Only the registry names the body of another module.
            if matches!(row.body, FinalBody::Extern) {
                let error = format!("a library body names `{}`", declaration.name);
                return Err(io::Error::other(error));
            }
            declarations.push(declaration.clone());
        }
    }
    let facts = ProgramFacts {
        target_plan: members.first().map_or("", |member| &member.target_plan),
        module_registry: None,
        code_slots: None,
        library: None,
    };
    let rows = members
        .iter()
        .flat_map(|member| member.rows().map(|(_, row)| row));
    let staged = directory.join("final");
    let mut file = std::fs::File::create(&staged)?;
    let digest = write_final_program(facts, &declarations, rows, Some(&mut file))
        .map_err(io::Error::other)?;
    drop(file);
    std::fs::rename(&staged, output)?;
    let path = output
        .to_str()
        .ok_or_else(|| io::Error::other("the library directory is not text"))?;
    Ok(FinalLibrary {
        path: path.to_owned(),
        digest,
    })
}

/// The file of final TIR of one member, and its digest.
struct MemberTir {
    path: PathBuf,
    digest: [u8; 32],
}

type Member = Result<(Module, MappedObject, MemberTir), String>;

/// Compile each module on its own. A driver thread waits in the compiler pool
/// for the bodies of its module, so no pool thread starts a second module while
/// it holds one.
fn members(
    units: &[Unit<'_>],
    target: &Target<'_>,
    directory: &Path,
    resources: &BackendResources,
) -> Vec<(String, Member)> {
    let threads =
        molt_backend::tir::pipeline_cache::tir_optimization_resource_plan(&resources.environment)
            .threads;
    let next = AtomicUsize::new(0);
    let members = Mutex::new(Vec::with_capacity(units.len()));
    let drive = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(unit) = units.get(index) else {
                return;
            };
            let object = directory.join(format!("{index}.o"));
            let work = std::panic::AssertUnwindSafe(|| member(unit, target, &object, resources));
            // A program that has this module compiles it and gives the cause.
            let member = std::panic::catch_unwind(work)
                .unwrap_or_else(|panic| Err(panic_message(&*panic).to_owned()));
            let mut members = members.lock().unwrap_or_else(PoisonError::into_inner);
            members.push((unit.name.to_owned(), member));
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
    members.sort_by(|(left, _), (right, _)| left.cmp(right));
    members
}

fn member(
    unit: &Unit<'_>,
    target: &Target<'_>,
    object: &Path,
    resources: &BackendResources,
) -> Member {
    let refused = |refusal: Refusal| {
        serde_json::to_string(&refusal).unwrap_or_else(|error| error.to_string())
    };
    let BoundModule {
        symbol,
        mut bodies,
        globals,
    } = lower(unit, target).map_err(refused)?;
    let slots = bodies.code_slots(std::iter::empty())?;
    let callables = bodies.take_callables();
    let code_slots = slots.iter().map(|(owner, _)| owner.to_owned()).collect();
    let row = source_row(unit, globals.clone(), Some(symbol.clone()));
    let registry =
        ApplicationRegistryPacker::pack(catalogue(vec![row])).map_err(|error| error.to_string())?;
    // The row proves the slots of this module. The program owns the registry.
    let mut document = bodies.bind(Some(registry), slots)?;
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
        .ok_or("the module has no initializer")?
        .extern_declaration()?;
    let mut backend = resources.object_compiler(&resources.environment, None);
    backend.program_scope = molt_backend::NativeProgramScope::ObjectConstituent;
    backend.skip_shared_stdlib_partition = true;
    backend.emit_app_callable_resolver = false;
    let path = object.with_extension("final");
    backend.final_program = FinalOutput {
        sink: Some(std::fs::File::create(&path).map_err(|error| error.to_string())?),
        library: None,
    };
    let output = backend
        .compile_checked(document.ir)
        .map_err(|error| error.to_string())?;
    let late_tir = output.late_tir.ok_or("the module has no final TIR")?;
    let final_tir = MemberTir {
        path,
        digest: late_tir.digest,
    };
    std::fs::write(object, &output.bytes).map_err(|error| error.to_string())?;
    let object = MappedObject::file(object).map_err(|error| error.to_string())?;
    let module = Module {
        name: unit.name.to_owned(),
        sha256: *unit.sha256,
        filename: unit.filename.to_owned(),
        is_package: unit.is_package,
        builtin: unit.builtin,
        globals,
        initializer,
        code_slots,
        callables,
    };
    Ok((module, object, final_tir))
}
