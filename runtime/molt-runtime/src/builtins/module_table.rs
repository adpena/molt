//! One interpreter-owned ordinary Python module dictionary, exposed unchanged
//! as sys.modules, plus typed initialization metadata for the compiled catalog.
//! The canonical contract is import_bedrock_pr2_sys_modules_view_cutover.md.
//!
//! Normal native/WASM/C-API imports consult the same callback-safe dictionary.
//! Arbitrary values are returned; None halts import; deletion cannot resurrect
//! a shadow cache. READY rows retain no object owner. Ordinary initializer slots
//! and explicit loader/runpy contexts retain their own temporary namespaces.
//! Interpreter sys and builtins roles have independent semantic lifetimes;
//! public dictionary mutations never retarget them. Namespace shutdown detaches
//! all module edges before finalizers, in ordinary/sys/builtins cohorts.
//!
//! ModuleRegistry is the sole immutable compiled-name/initializer catalog,
//! written by molt.cli.module_registry and read here. Dynamic module names live
//! in the same ordinary dictionary without requiring a compiled registry row.
//! Native relocations and the WASM ModuleId dispatcher enter this same state
//! machine. No target-specific module storage or protocol is introduced.
use crate::RuntimeName;
use crate::builtins::exceptions::ExceptionValue;
use crate::runtime_flags::{self, RuntimeFlag};
use crate::{BuiltinExc, NameId};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use molt_obj_model::MoltObject;
use molt_runtime_core::{CompletionStep, RUNTIME_ROOTS_FINGERPRINT, RuntimeRoot};

use crate::PyToken;
#[cfg(test)]
use crate::alloc_string;
use crate::{
    dec_ref_bits, exception_pending, inc_ref_bits, obj_from_bits, raise_exception, runtime_state,
};

use molt_codegen_abi::module_registry::{
    AdmittedRegistryRow, GlobalNames, NO_MODULE_ID, RegistryFlag, RegistryImage,
    RegistryInitializerWord, RegistryKind, RegistryLayout, RegistryLayoutError,
    RegistrySourceDigests, RegistryWireHeader, RegistryWireNameLength, RegistryWireSourceDigest,
    RegistryWireSourceDigests, SourceDigestsError, phf_hashes, split_name,
};

#[cfg(test)]
use molt_codegen_abi::module_registry::{
    MODULE_REGISTRY_MAGIC, MODULE_REGISTRY_SCHEMA_VERSION, NO_RUNTIME_ROOT, RegistryWireRow,
};

// The application supplies this physical definition at static link time;
// this is not a separately namespaced host import.
#[cfg(target_arch = "wasm32")]
unsafe extern "C" {
    #[link_name = molt_codegen_abi::attached_symbol!("molt_isolate_import")]
    fn molt_isolate_import(context: u64, module_id: u64) -> u64;
}

use molt_codegen_abi::{ModuleLifecycleState, ModuleReadyWord, NamespaceRegistryRow};

#[repr(transparent)]
struct ModuleLifecycleWord(AtomicU8);

impl ModuleLifecycleWord {
    fn new() -> Self {
        Self(AtomicU8::new(ModuleLifecycleState::Uninit.code()))
    }

    fn load(&self, order: Ordering) -> ModuleLifecycleState {
        Self::decode(self.0.load(order))
    }

    fn store(&self, state: ModuleLifecycleState, order: Ordering) {
        self.0.store(state.code(), order);
    }

    #[cfg(test)]
    fn swap(&self, state: ModuleLifecycleState, order: Ordering) -> ModuleLifecycleState {
        Self::decode(self.0.swap(state.code(), order))
    }

    fn compare_exchange(
        &self,
        current: ModuleLifecycleState,
        next: ModuleLifecycleState,
        success: Ordering,
        failure: Ordering,
    ) -> bool {
        self.0
            .compare_exchange(current.code(), next.code(), success, failure)
            .is_ok()
    }

    fn decode(code: u8) -> ModuleLifecycleState {
        ModuleLifecycleState::from_abi(code).expect("module state storage only admits typed writes")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ModuleNamespaceRole {
    ProgramEntry,
    Sys,
    Builtins,
}

impl ModuleNamespaceRole {
    pub(crate) const fn name(self) -> NameId {
        match self {
            Self::ProgramEntry => NameId::DunderMain,
            Self::Sys => NameId::Sys,
            Self::Builtins => NameId::Builtins,
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        let id = NameId::from_bytes(name.as_bytes())?;
        [Self::ProgramEntry, Self::Sys, Self::Builtins]
            .into_iter()
            .find(|role| role.name() == id)
    }
}

// ─── Registry (per-process, installed by the app bootstrap) ────────────────

/// Borrowed metadata from the installed immutable registry; no module owner.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CompiledModuleSpec {
    pub(crate) provider_name: &'static str,
    pub(crate) is_stdlib_provider: bool,
    pub(crate) has_body: bool,
    pub(crate) origin: &'static str,
    pub(crate) is_package: bool,
    pub(crate) has_location: bool,
    /// Molt's provider of a module that CPython implements in C.
    pub(crate) is_builtin: bool,
    pub(crate) namespace_portions: Option<NamespacePortions>,
}

pub(crate) type GlobalLayoutNames = GlobalNames<'static>;

/// Ordered UTF-8 directories borrowed from a validated namespace registry row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NamespacePortions(&'static [u8]);

impl NamespacePortions {
    pub(crate) fn iter(self) -> impl Iterator<Item = &'static str> {
        let mut remaining = self.0;
        std::iter::from_fn(move || {
            if remaining.is_empty() {
                return None;
            }
            let (portion, tail) =
                split_name(remaining).expect("namespace portions validated at registry install");
            let portion = std::str::from_utf8(portion)
                .expect("namespace portions validated at registry install");
            remaining = tail;
            Some(portion)
        })
    }
}

/// What a module is in the directory that holds it. A finder looks for the
/// kinds in this order, as the pinned `FileFinder` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PlacementKind {
    Package,
    Module,
    /// A directory of a namespace package.
    Portion,
}

/// The place of a compiled module: `name` in `directory`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Placement {
    pub(crate) directory: &'static str,
    pub(crate) name: &'static str,
    pub(crate) kind: PlacementKind,
}

impl Placement {
    /// The directory and the last part of a path that the build wrote. The
    /// path tells which separators it uses, so each host reads both forms.
    fn split(path: &str) -> Option<(&str, &str)> {
        let windows = !path.starts_with('/');
        let at = path.rfind(|part| part == '/' || (windows && part == '\\'))?;
        // A root keeps its separator: `/` and `C:\`.
        let root = at == 0 || path[..at].ends_with(':');
        Some((&path[..at + usize::from(root)], &path[at + 1..]))
    }

    /// The place of a file, when the file has the name of its module.
    fn of_file(origin: &'static str, module: &str) -> Option<Self> {
        let tail = module.rsplit('.').next()?;
        let (directory, file) = Self::split(origin)?;
        let stem = file.strip_suffix(".py")?;
        let (directory, name, kind) = if stem == NameId::DunderInit.as_str() {
            let (parent, package) = Self::split(directory)?;
            (parent, package, PlacementKind::Package)
        } else {
            (directory, stem, PlacementKind::Module)
        };
        (name == tail).then_some(Self {
            directory,
            name,
            kind,
        })
    }

    fn of_portion(portion: &'static str, module: &str) -> Option<Self> {
        let tail = module.rsplit('.').next()?;
        let (directory, name) = Self::split(portion)?;
        (name == tail).then_some(Self {
            directory,
            name,
            kind: PlacementKind::Portion,
        })
    }
}

/// One entry of the directory index: a row, and which portion of it.
#[derive(Clone, Copy)]
struct PlacedRow {
    id: u32,
    portion: u32,
}

pub(crate) struct ModuleRegistry {
    count: u32,
    /// The placed rows, sorted by directory, name and kind. The first question
    /// about a directory fills it. The rows are its only source.
    placed: OnceLock<Box<[PlacedRow]>>,
    image: RegistryImage<'static>,
    unbound_slots: OnceLock<Box<[molt_codegen_abi::NamespaceValueWord]>>,
    phf_seed: u64,
    phf_buckets: u32,
    digest: [u8; 16],
    /// SHA-256 of each program source file that the build read, from the data
    /// object beside the registry image.
    source_digests: RegistrySourceDigests<'static>,
    /// The application's ready block: `count` words in program data (IC2).
    /// Null only for a registry with no rows.
    ready: *const ModuleReadyWord,
    /// The row of each `RuntimeRoot` this build admitted (D6), else
    /// `NO_MODULE_ID`. Filled once at install from the `runtime_root` column.
    root_rows: [u32; RuntimeRoot::COUNT],
    program_entry: molt_codegen_abi::NamespaceRegistryRow,
}

impl std::fmt::Debug for ModuleRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleRegistry")
            .field("count", &self.count)
            .field("digest", &self.digest)
            .field(
                "unbound_width",
                &self.unbound_slots.get().map(|slots| slots.len()),
            )
            .finish_non_exhaustive()
    }
}

// The blob is immutable static data in the executable image.
unsafe impl Send for ModuleRegistry {}
unsafe impl Sync for ModuleRegistry {}

impl ModuleRegistry {
    pub(crate) fn count(&self) -> u32 {
        self.count
    }

    pub(crate) fn digest(&self) -> &[u8; 16] {
        &self.digest
    }

    fn name_bytes(&self, id: u32) -> &'static [u8] {
        self.image.name_bytes(id).expect("validated registry row")
    }

    /// The row the perfect hash assigns to `name`, before the name check.
    fn phf_candidate(&self, name: &[u8]) -> u32 {
        let (g, h1, h2) = phf_hashes(name, self.phf_seed, self.count);
        let bucket = (g % u64::from(self.phf_buckets)) as usize;
        let displacement = self.image.displacement(bucket);
        let d1 = u64::from(displacement.first);
        let d2 = u64::from(displacement.second);
        let slot = ((h2 + h1 * d1 + d2) % u64::from(self.count)) as usize;
        self.image.slot(slot)
    }

    /// Row `id`'s ready word (IC2): a borrowed pointer to its dictionary
    /// entry while the row is done, else zero.
    fn ready_word(&self, id: u32) -> &'static ModuleReadyWord {
        debug_assert!(id < self.count);
        unsafe { &*self.ready.add(id as usize) }
    }

    pub(crate) fn is_fixed(&self, id: u32) -> bool {
        self.row(id).module_flags.contains(RegistryFlag::Fixed)
    }

    /// The row of `root`, when this build admitted its module.
    pub(crate) fn root_row(&self, root: RuntimeRoot) -> Option<u32> {
        let id = self.root_rows[root as usize];
        (id != NO_MODULE_ID).then_some(id)
    }

    pub(crate) fn name_of(&self, id: u32) -> &'static str {
        self.image.name(id).expect("validated registry row")
    }

    /// Whether `id` is the program entry. CPython runs exactly one module as
    /// `__main__` (a script or `-m`) and identifies it by that name; the compiler
    /// registers the entry under it. Unlike an import, a failing entry is never
    /// retracted from `sys.modules`: `PyRun` keeps `sys.modules["__main__"]`.
    pub(crate) fn is_program_entry(&self, id: u32) -> bool {
        self.program_entry.index() == Some(id as usize)
    }

    pub(crate) fn origin_of(&self, id: u32) -> &'static str {
        let bytes = self.image.origin_bytes(id).expect("validated registry row");
        std::str::from_utf8(bytes).expect("module registry origins validated at install")
    }

    fn portions_of(&self, id: u32) -> NamespacePortions {
        NamespacePortions(
            self.image
                .portions_bytes(id)
                .expect("validated registry row"),
        )
    }

    /// The global slot layout of row `id`.
    pub(crate) fn globals_of(&self, id: u32) -> GlobalLayoutNames {
        self.image.global_names(id).expect("validated registry row")
    }

    /// Foreign globals must miss every slot. A corpus process can select
    /// another registry with a wider layout between executions.
    pub(crate) fn unbound_slots(&self) -> &[molt_codegen_abi::NamespaceValueWord] {
        self.unbound_slots.get_or_init(|| {
            vec![molt_codegen_abi::NamespaceValueWord::UNBOUND; self.image.unbound_words()]
                .into_boxed_slice()
        })
    }

    pub(crate) fn row(&self, id: u32) -> AdmittedRegistryRow {
        self.image.row(id).expect("validated registry row")
    }

    /// String → ModuleId, the runtime's one string-to-id map (IC5): the
    /// blob's minimal perfect hash, then one name comparison.
    pub(crate) fn id_of(&self, name: &str) -> Option<u32> {
        if self.count == 0 {
            return None;
        }
        let id = self.phf_candidate(name.as_bytes());
        (self.name_bytes(id) == name.as_bytes()).then_some(id)
    }

    /// The module whose body the build compiled from the file `path`. `name`
    /// comes first: two rows can share a file (`__main__` and its module).
    /// A finder keeps the spelling of its entry, so the plain spelling decides
    /// and no file is needed. Any other path names the same file when the file
    /// identity is the same, which a program without `fs.read` cannot ask.
    pub(crate) fn source_at(
        &self,
        py: &PyToken<'_>,
        path: &str,
        name: &str,
    ) -> Result<Option<&'static str>, u64> {
        use crate::builtins::io::{path_metadata, paths_same_file};
        let operation = crate::OperationId::ImportlibReadFile;
        let compiled = self
            .id_of(name)
            .map(|id| self.execution_target_id(id))
            .into_iter()
            .chain(0..self.count)
            .filter(|&id| {
                self.row(id)
                    .module_flags
                    .contains(RegistryFlag::HasLocation)
                    && !self.is_builtin(id)
            });
        let spelled = |path: &str| compiled.clone().find(|&id| self.origin_of(id) == path);
        if let Some(id) =
            spelled(path).or_else(|| spelled(&crate::builtins::platform::plain_path(path)))
        {
            return Ok(Some(self.name_of(id)));
        }
        let file = std::path::Path::new(path);
        if !crate::has_capability(py, crate::CapabilityId::FsRead)
            || path_metadata(py, file, true, operation)?.is_err()
        {
            return Ok(None);
        }
        for id in compiled {
            let origin = std::path::Path::new(self.origin_of(id));
            // An origin that is absent at run time is not this file.
            if paths_same_file(py, origin, file, operation)?.unwrap_or(false) {
                return Ok(Some(self.name_of(id)));
            }
        }
        Ok(None)
    }

    fn portion_of(&self, id: u32, portion: u32) -> &'static str {
        self.portions_of(id)
            .iter()
            .nth(portion as usize)
            .expect("an indexed portion")
    }

    fn placement(&self, placed: PlacedRow) -> Placement {
        let name = self.name_of(placed.id);
        if self.row(placed.id).kind == RegistryKind::NamespaceParent {
            Placement::of_portion(self.portion_of(placed.id, placed.portion), name)
        } else {
            Placement::of_file(self.origin_of(placed.id), name)
        }
        .expect("an indexed row has a place")
    }

    /// Whether row `id` reports a file of its own that an import can run.
    fn runs_a_file(&self, id: u32) -> bool {
        let row = self.row(id);
        row.kind != RegistryKind::Alias
            && row.module_flags.contains(RegistryFlag::HasBody)
            && row.module_flags.contains(RegistryFlag::HasLocation)
            && !self.is_builtin(id)
    }

    fn placed(&self) -> &[PlacedRow] {
        self.placed.get_or_init(|| {
            let mut placed = Vec::new();
            for id in 0..self.count {
                let name = self.name_of(id);
                if self.row(id).kind == RegistryKind::NamespaceParent {
                    for (portion, path) in self.portions_of(id).iter().enumerate() {
                        if Placement::of_portion(path, name).is_some() {
                            placed.push(PlacedRow {
                                id,
                                portion: portion as u32,
                            });
                        }
                    }
                } else if self.runs_a_file(id)
                    && Placement::of_file(self.origin_of(id), name).is_some()
                {
                    placed.push(PlacedRow { id, portion: 0 });
                }
            }
            placed.sort_by_cached_key(|&row| (self.placement(row), row.id));
            placed.into_boxed_slice()
        })
    }

    /// The compiled modules that `directory` holds directly, sorted by name.
    /// The spelling is the one that the build wrote.
    pub(crate) fn in_directory(
        &self,
        directory: &str,
    ) -> impl Iterator<Item = (Placement, CompiledModuleSpec)> {
        let placed = self.placed();
        let start = placed.partition_point(|&row| self.placement(row).directory < directory);
        placed[start..]
            .iter()
            .map(|&row| (self.placement(row), self.spec_at(row.id)))
            .take_while(move |(placement, _)| placement.directory == directory)
    }

    /// The compiled modules with the name `name` in `directory`, by kind.
    pub(crate) fn at_place(
        &self,
        directory: &str,
        name: &str,
    ) -> impl Iterator<Item = (Placement, CompiledModuleSpec)> {
        let placed = self.placed();
        let start = placed.partition_point(|&row| {
            let placement = self.placement(row);
            (placement.directory, placement.name) < (directory, name)
        });
        placed[start..]
            .iter()
            .map(|&row| (self.placement(row), self.spec_at(row.id)))
            .take_while(move |(placement, _)| {
                (placement.directory, placement.name) == (directory, name)
            })
    }

    /// The package whose `__init__.py` is in `directory`.
    pub(crate) fn package_at(&self, directory: &str) -> Option<CompiledModuleSpec> {
        let (parent, name) = Placement::split(directory)?;
        self.at_place(parent, name)
            .find(|(placement, _)| placement.kind == PlacementKind::Package)
            .map(|(_, spec)| spec)
    }

    /// Whether the build knows row `name` by its name alone: it has no file, or
    /// its file has another name. No directory holds such a submodule.
    pub(crate) fn has_no_place(&self, name: &str) -> bool {
        self.id_of(name).is_some_and(|id| {
            let row = self.row(id);
            row.kind != RegistryKind::NamespaceParent
                && Placement::of_file(self.origin_of(id), name).is_none()
                && (name.contains('.') || !row.module_flags.contains(RegistryFlag::HasLocation))
        })
    }

    /// The directory of the stdlib, as its modules report it.
    pub(crate) fn stdlib_directory(&self) -> Option<&'static str> {
        let sys = self.root_row(RuntimeRoot::Sys)?;
        Some(Placement::split(self.origin_of(sys))?.0)
    }

    /// Whether `path` is below the logical root of the toolchain. No disk has
    /// that directory.
    pub(crate) fn is_logical(&self, path: &str) -> bool {
        self.stdlib_directory()
            .and_then(Placement::split)
            .is_some_and(|(root, _)| {
                path.strip_prefix(root)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
    }

    /// The directories from which the build took the top-level modules of the
    /// program, the one of the script first and then in the order of the rows.
    /// The entry adds only that first directory: `-m a` runs `a/__main__.py`,
    /// and the directory `a` is not on the path.
    pub(crate) fn program_directories(&self) -> Vec<&'static str> {
        let place = |id: u32| {
            let name = self.name_of(id);
            if self.row(id).kind == RegistryKind::NamespaceParent {
                self.portions_of(id)
                    .iter()
                    .filter_map(|portion| Placement::of_portion(portion, name))
                    .map(|placement| placement.directory)
                    .collect()
            } else {
                Placement::of_file(self.origin_of(id), name)
                    .map(|placement| placement.directory)
                    .into_iter()
                    .collect::<Vec<_>>()
            }
        };
        let mut directories = Vec::new();
        if let Some(entry) = self.program_entry.index() {
            let entry = entry as u32;
            // `-m a.b` starts from the directory of `a`, a script from its own.
            match self.row(entry).alias_target {
                Some(module) => {
                    let top = self.name_of(module).split('.').next();
                    directories.extend(top.and_then(|top| self.id_of(top)).map(place));
                }
                None => directories.push(
                    Placement::split(self.origin_of(entry))
                        .map(|(directory, _)| directory)
                        .into_iter()
                        .collect(),
                ),
            }
        }
        directories.extend(
            (0..self.count)
                .filter(|&id| {
                    let row = self.row(id);
                    !row.module_flags.contains(RegistryFlag::StdlibProvider)
                        && !self.is_program_entry(id)
                        && !self.name_of(id).contains('.')
                        && (row.kind == RegistryKind::NamespaceParent || self.runs_a_file(id))
                })
                .map(place),
        );
        let mut seen = std::collections::HashSet::new();
        directories
            .into_iter()
            .flatten()
            .filter(|directory| {
                !directory.is_empty() && !self.is_logical(directory) && seen.insert(*directory)
            })
            .collect()
    }

    fn execution_target_id(&self, mut id: u32) -> u32 {
        loop {
            let row = self.row(id);
            if row.kind != RegistryKind::Alias {
                return id;
            }
            id = row
                .alias_target
                .expect("alias target validated at registry install");
        }
    }

    /// Immutable description of an executable catalog row, without touching
    /// module state or invoking an initializer. Alias metadata belongs to the
    /// terminal provider. Reserved/no-body rows cannot supply an executable
    /// compiled loader. Namespace rows describe packages without a body.
    pub(crate) fn compiled_spec(&self, name: &str) -> Option<CompiledModuleSpec> {
        self.provider_spec(name)
            .filter(|spec| spec.has_body || spec.namespace_portions.is_some())
    }

    fn is_builtin(&self, id: u32) -> bool {
        let row = self.row(id);
        row.kind == RegistryKind::RuntimeBuiltin
            && row.module_flags.contains(RegistryFlag::StdlibProvider)
    }

    /// Canonical source/provider facts also describe non-executable rows.
    /// Body admission is a separate fact; aliases inherit their terminal owner.
    pub(crate) fn provider_spec(&self, name: &str) -> Option<CompiledModuleSpec> {
        Some(self.spec_at(self.execution_target_id(self.id_of(name)?)))
    }

    fn spec_at(&self, id: u32) -> CompiledModuleSpec {
        let row = self.row(id);
        CompiledModuleSpec {
            provider_name: self.name_of(id),
            is_stdlib_provider: row.module_flags.contains(RegistryFlag::StdlibProvider),
            has_body: row.module_flags.contains(RegistryFlag::HasBody),
            origin: self.origin_of(id),
            is_package: row.module_flags.contains(RegistryFlag::Package),
            has_location: row.module_flags.contains(RegistryFlag::HasLocation),
            is_builtin: self.is_builtin(id),
            namespace_portions: (row.kind == RegistryKind::NamespaceParent)
                .then(|| self.portions_of(id)),
        }
    }

    /// Take the digests of this registry's program source files.
    ///
    /// # Safety
    /// `object` is null or points at a complete, immutable digest object that
    /// lives for the process.
    unsafe fn admit_source_digests(
        &mut self,
        object: *const u8,
    ) -> Result<(), RegistryInstallError> {
        if object.is_null() {
            return Err(RegistryInstallError::NullSourceDigests);
        }
        let header = unsafe { &*object.cast::<[u8; RegistryWireSourceDigests::BYTES]>() };
        let size = RegistrySourceDigests::image_size(header, &self.digest)?;
        let object = unsafe { std::slice::from_raw_parts(object, size) };
        self.source_digests = RegistrySourceDigests::parse(object, &self.digest, self.count)?;
        Ok(())
    }

    /// What the build recorded of the bytes that it compiled from `path`, when a
    /// module of the program reports that path. The path matches by spelling:
    /// a compiled frame names the origin of its row.
    pub(crate) fn source_digest(&self, path: &str) -> Option<RegistryWireSourceDigest> {
        self.source_digests
            .iter()
            .find(|pair| self.origin_of(pair.row) == path)
    }

    fn parse(blob: *const u8, ready: *const ModuleReadyWord) -> Result<Self, RegistryInstallError> {
        if blob.is_null() {
            return Err(RegistryInstallError::NullBlob);
        }
        let base = blob;
        // The existing linker entry owns a complete immutable image. Only
        // the fixed header is read before calculating the checked byte span.
        let header = unsafe { std::slice::from_raw_parts(base, RegistryWireHeader::BYTES) };
        let layout = RegistryLayout::read(header)?;
        let count = layout.count;
        let roots_fingerprint = layout.roots_fingerprint;
        let manifest_fingerprint = layout.manifest_fingerprint;
        if roots_fingerprint != RUNTIME_ROOTS_FINGERPRINT
            || manifest_fingerprint != crate::intrinsics::INTRINSIC_MANIFEST_FINGERPRINT
        {
            return Err(RegistryInstallError::Fingerprints {
                roots: roots_fingerprint,
                manifest: manifest_fingerprint,
            });
        }
        if count != 0 && ready.is_null() {
            return Err(RegistryInstallError::NullReady);
        }
        if !ready.addr().is_multiple_of(ModuleReadyWord::ALIGNMENT) {
            return Err(RegistryInstallError::ReadyAlignment);
        }
        let total_len = layout.image_size();
        if total_len > isize::MAX as usize || base.addr().checked_add(total_len).is_none() {
            return Err(RegistryInstallError::AddressOverflow);
        }
        let image = RegistryImage::parse(unsafe { std::slice::from_raw_parts(base, total_len) })?;
        let phf_buckets = layout.phf_buckets;
        let mut registry = Self {
            count,
            placed: OnceLock::new(),
            unbound_slots: OnceLock::new(),
            image,
            phf_seed: layout.phf_seed,
            phf_buckets,
            digest: layout.digest,
            ready,
            root_rows: [NO_MODULE_ID; RuntimeRoot::COUNT],
            source_digests: RegistrySourceDigests::default(),
            program_entry: molt_codegen_abi::NamespaceRegistryRow::EMPTY,
        };
        // Validate every row once so all later reads are infallible.
        for id in 0..count {
            let name = registry.name_of(id);
            let origin_bytes = registry.image.origin_bytes(id)?;
            std::str::from_utf8(origin_bytes).map_err(|_| RegistryInstallError::OriginUtf8(id))?;
            let row = registry.image.row(id)?;
            let portion_bytes = registry.image.portions_bytes(id)?;
            let mut portions = portion_bytes;
            while !portions.is_empty() {
                if portions.len() < RegistryWireNameLength::BYTES {
                    return Err(RegistryInstallError::PortionLength(id));
                }
                let Some((portion, tail)) = split_name(portions) else {
                    return Err(RegistryInstallError::PortionTruncated(id));
                };
                if portion.is_empty() || std::str::from_utf8(portion).is_err() {
                    return Err(RegistryInstallError::PortionInvalid(id));
                }
                portions = tail;
            }
            if let Some(root) = row.runtime_root {
                let Some(root) = RuntimeRoot::from_index(root).filter(|root| root.name() == name)
                else {
                    return Err(RegistryInstallError::RootIdentity { id, root });
                };
                registry.root_rows[root as usize] = id;
            }
            if row.kind == RegistryKind::NamespaceParent {
                if portion_bytes.is_empty()
                    || !origin_bytes.is_empty()
                    || !row.initializer.is_empty()
                    || row.alias_target.is_some()
                    || row.module_flags.without(RegistryFlag::Fixed).code()
                        != RegistryFlag::Package.mask()
                {
                    return Err(RegistryInstallError::NamespaceShape(id));
                }
            } else if !portion_bytes.is_empty() {
                return Err(RegistryInstallError::NonNamespacePortions(id));
            }
            if let Some(parent) = row.parent
                && parent >= count
            {
                return Err(RegistryInstallError::ParentRange(id));
            }
            if row.kind == RegistryKind::Alias {
                let Some(target) = row.alias_target else {
                    return Err(RegistryInstallError::AliasMissing(id));
                };
                if target >= count {
                    return Err(RegistryInstallError::AliasRange(id));
                }
                if !row.initializer.is_empty() {
                    return Err(RegistryInstallError::AliasInitializer(id));
                }
            } else if let Some(target) = row.alias_target
                && (target >= count
                    || row.kind != RegistryKind::Source
                    || name != NameId::DunderMain.as_str())
            {
                return Err(RegistryInstallError::RunsModule(id));
            }
        }
        // Alias rows are generated, but the runtime still validates the full
        // chain before accepting an artifact.  A cycle would otherwise recurse
        // indefinitely in both normal imports and fresh-execution dispatch.
        for id in 0..count {
            let mut current = id;
            for depth in 0..=count {
                let row = registry.row(current);
                if row.kind != RegistryKind::Alias {
                    break;
                }
                if depth == count {
                    return Err(RegistryInstallError::AliasCycle(id));
                }
                current = row.alias_target.expect("alias target validated above");
            }
        }
        // The perfect hash must place every row at itself, so `id_of` needs
        // only one name comparison and never reads outside the tables.
        for bucket in 0..phf_buckets as usize {
            let displacement = registry.image.displacement(bucket);
            if count != 0 && (displacement.first >= count || displacement.second >= count) {
                return Err(RegistryInstallError::HashDisplacement(bucket));
            }
        }
        for slot in 0..count as usize {
            if registry.image.slot(slot) >= count {
                return Err(RegistryInstallError::HashSlot(slot));
            }
        }
        for id in 0..count {
            if registry.phf_candidate(registry.name_bytes(id)) != id {
                return Err(RegistryInstallError::HashRow(id));
            }
        }
        if let Some(id) = registry.id_of(ModuleNamespaceRole::ProgramEntry.name().as_str()) {
            registry.program_entry = molt_codegen_abi::NamespaceRegistryRow::new(id as usize)
                .expect("registry has admitted its entry row");
        }
        Ok(registry)
    }
}

#[derive(Debug)]
enum RegistryInstallError {
    Layout(RegistryLayoutError),
    NullSourceDigests,
    SourceDigests(SourceDigestsError),
    Fingerprints { roots: u64, manifest: u64 },
    NullBlob,
    NullReady,
    ReadyAlignment,
    AddressOverflow,
    OriginUtf8(u32),
    PortionLength(u32),
    PortionTruncated(u32),
    PortionInvalid(u32),
    RootIdentity { id: u32, root: u8 },
    NamespaceShape(u32),
    NonNamespacePortions(u32),
    ParentRange(u32),
    AliasMissing(u32),
    AliasRange(u32),
    AliasInitializer(u32),
    RunsModule(u32),
    AliasCycle(u32),
    HashDisplacement(usize),
    HashSlot(usize),
    HashRow(u32),
}

impl From<RegistryLayoutError> for RegistryInstallError {
    fn from(error: RegistryLayoutError) -> Self {
        Self::Layout(error)
    }
}

impl From<SourceDigestsError> for RegistryInstallError {
    fn from(error: SourceDigestsError) -> Self {
        Self::SourceDigests(error)
    }
}

impl std::fmt::Display for RegistryInstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Layout(error) => error.fmt(f),
            Self::NullSourceDigests => f.write_str("module source digest pointer is null"),
            Self::SourceDigests(error) => error.fmt(f),
            Self::Fingerprints { roots, manifest } => write!(
                f,
                "module registry intrinsic fingerprints (roots 0x{roots:016x}, \
                 manifest 0x{manifest:016x}) do not match the runtime's \
                 (0x{:016x}, 0x{:016x}); the binary and runtime come from different \
                 molt builds",
                RUNTIME_ROOTS_FINGERPRINT,
                crate::intrinsics::INTRINSIC_MANIFEST_FINGERPRINT,
            ),
            Self::NullBlob => f.write_str("module registry blob pointer is null"),
            Self::NullReady => f.write_str("module registry ready block pointer is null"),
            Self::ReadyAlignment => write!(
                f,
                "module registry ready block is not {}-aligned",
                ModuleReadyWord::ALIGNMENT,
            ),
            Self::AddressOverflow => f.write_str("module registry address range overflow"),
            Self::OriginUtf8(id) => write!(f, "module registry row {id} origin is not UTF-8"),
            Self::PortionLength(id) => {
                write!(f, "module registry row {id} truncated portion length")
            }
            Self::PortionTruncated(id) => write!(f, "module registry row {id} truncated portion"),
            Self::PortionInvalid(id) => {
                write!(f, "module registry row {id} portion is empty or not UTF-8")
            }
            Self::RootIdentity { id, root } => write!(
                f,
                "module registry row {id} runtime root {root} does not name it"
            ),
            Self::NamespaceShape(id) => write!(
                f,
                "module registry namespace row {id} requires portions and no origin, location or body"
            ),
            Self::NonNamespacePortions(id) => {
                write!(f, "module registry non-namespace row {id} carries portions")
            }
            Self::ParentRange(id) => write!(f, "module registry row {id} parent out of range"),
            Self::AliasMissing(id) => write!(f, "module registry alias row {id} has no target"),
            Self::AliasRange(id) => write!(f, "module registry alias row {id} target out of range"),
            Self::AliasInitializer(id) => {
                write!(f, "module registry alias row {id} carries an init pointer")
            }
            Self::RunsModule(id) => write!(
                f,
                "module registry row {id} names a module to run and is not the program entry, or the module is out of range"
            ),
            Self::AliasCycle(id) => write!(
                f,
                "module registry alias chain from row {id} does not terminate"
            ),
            Self::HashDisplacement(bucket) => write!(
                f,
                "module registry perfect hash bucket {bucket} displacement out of range"
            ),
            Self::HashSlot(slot) => {
                write!(f, "module registry perfect hash slot {slot} out of range")
            }
            Self::HashRow(id) => write!(
                f,
                "module registry perfect hash does not resolve row {id} to itself"
            ),
        }
    }
}

static INSTALLED_REGISTRY: OnceLock<ModuleRegistry> = OnceLock::new();

/// Install the application's registry blob and its ready block.  Called by
/// the C main stub before `molt_runtime_init`; digest/schema/fingerprint/shape
/// violations fail the process immediately (a mixed-artifact binary must never
/// reach an import).
///
/// Requires: `blob` is the current generated registry image; `ready` points at its `count`
/// zeroed, 8-aligned words in program data that live for the process
/// (`molt_module_ready`, emitted beside the blob); `sources` points at the
/// digest object that the build wrote for the same registry.
#[unsafe(no_mangle)]
pub extern "C" fn molt_module_registry_install(
    blob: *const u8,
    ready: *mut u64,
    sources: *const u8,
) -> u64 {
    let parsed = ModuleRegistry::parse(blob, ready.cast::<ModuleReadyWord>().cast_const())
        .and_then(|mut registry| {
            // SAFETY: the caller's contract above.
            unsafe { registry.admit_source_digests(sources) }?;
            Ok(registry)
        });
    match parsed {
        Ok(registry) => {
            let digest = *registry.digest();
            let installed = INSTALLED_REGISTRY.get_or_init(|| registry);
            if installed.digest() != &digest {
                eprintln!(
                    "molt: fatal: module registry re-install with a different digest \
                     (two application images in one process?)"
                );
                std::process::exit(70);
            }
            0
        }
        Err(err) => {
            eprintln!("molt: fatal: {err}");
            std::process::exit(70);
        }
    }
}

// Linked registry APIs publish static references. Keep their backing pages
// immutable for the corpus process lifetime. Only the selected image is
// visible to each runtime transaction, including its finalizers and workers.
#[cfg(all(test, unix))]
mod documents {
    use super::*;

    struct Storage {
        blob: Box<[u8]>,
        ready: Box<[AtomicU64]>,
        registry: OnceLock<ModuleRegistry>,
    }

    static IMAGES: OnceLock<Box<[OnceLock<Storage>]>> = OnceLock::new();
    static ACTIVE: AtomicUsize = AtomicUsize::new(usize::MAX);

    pub(super) fn current() -> Option<&'static ModuleRegistry> {
        IMAGES
            .get()?
            .get(ACTIVE.load(Ordering::Acquire))?
            .get()?
            .registry
            .get()
    }

    pub(super) fn select(blob: Option<(&[u8], RegistryImage<'_>)>) -> Result<(), String> {
        // The sole test selects between transactions, never during execution.
        super::check_document_retired()?;
        ACTIVE.store(usize::MAX, Ordering::Release);
        let Some((blob, image)) = blob else {
            return Ok(());
        };
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        static INDEX: OnceLock<Mutex<HashMap<&'static [u8], usize>>> = OnceLock::new();
        let mut index = INDEX
            .get_or_init(Default::default)
            .lock()
            .map_err(|_| "registry index unavailable")?;
        if let Some(&id) = index.get(blob) {
            ACTIVE.store(id, Ordering::Release);
            return Ok(());
        }
        static REMAINING: AtomicUsize = AtomicUsize::new(512 * 1024 * 1024);
        let images = IMAGES.get_or_init(|| (0..16384).map(|_| OnceLock::new()).collect());
        let words = ModuleReadyWord::block_words(image.len());
        // Reserve the lazy miss array with its image, once per distinct blob.
        let bytes = blob.len()
            + words * size_of::<AtomicU64>()
            + image.unbound_words() * size_of::<molt_codegen_abi::NamespaceValueWord>();
        let id = NEXT.load(Ordering::Relaxed);
        let slot = images.get(id).ok_or("document registry count limit")?;
        REMAINING
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_sub(bytes)
            })
            .map_err(|_| "document registry byte limit")?;
        NEXT.store(id + 1, Ordering::Relaxed);
        let storage = slot.get_or_init(|| Storage {
            blob: blob.into(),
            ready: (0..words)
                .map(|_| AtomicU64::new(ModuleReadyWord::EMPTY_BITS))
                .collect(),
            registry: OnceLock::new(),
        });
        let registry = ModuleRegistry::parse(storage.blob.as_ptr(), storage.ready.as_ptr().cast())
            .map_err(|error| error.to_string())?;
        storage
            .registry
            .set(registry)
            .map_err(|_| "document already installed")?;
        index.insert(storage.blob.as_ref(), id);
        ACTIVE.store(id, Ordering::Release);
        Ok(())
    }
}

#[cfg(all(test, unix))]
pub(crate) fn install_document(
    document: &molt_ir::BackendIrDocument,
) -> Result<Vec<Option<molt_ir::FunctionId>>, String> {
    let Some(input) = &document.module_registry else {
        documents::select(None)?;
        return Ok(Vec::new());
    };
    input.validate().map_err(|error| format!("{error:?}"))?;
    // Validate a bounded slice first. The linked-image entry assumes its
    // caller provides the entire header-declared span and ready block.
    let image = RegistryImage::parse(&input.blob).map_err(|error| format!("{error:?}"))?;
    if image.len() != input.rows.len() {
        return Err("unequal registry row counts".into());
    }
    let symbols = molt_ir::function_table::function_ids_by_symbol(&document.ir.functions);
    let mut bodies = Vec::with_capacity(image.len());
    for (id, row) in input.rows_with_ids() {
        let index = u32::try_from(id.index()).map_err(|e| e.to_string())?;
        let wire = image.row(index).map_err(|error| format!("{error:?}"))?;
        let name = image.name(index).map_err(|error| format!("{error:?}"))?;
        if name != row.name
            || !wire.initializer.is_empty()
            || row.extension != (wire.kind == RegistryKind::Extension)
            || wire.module_flags.contains(RegistryFlag::HasBody) != row.init_symbol.is_some()
        {
            return Err(format!("inconsistent unlinked module row {id:?}"));
        }
        // An unlinked external provider refuses only if requested.
        bodies.push(
            row.init_symbol
                .as_deref()
                .and_then(|symbol| symbols.get(symbol).copied()),
        );
    }
    documents::select(Some((&input.blob, image)))?;
    Ok(bodies)
}

#[cfg(all(test, unix))]
pub(crate) fn check_document_retired() -> Result<(), String> {
    if let Some(registry) = module_registry()
        && let Some(id) = registry
            .ready_words()
            .iter()
            .position(|word| word.load(Ordering::Acquire).is_some())
    {
        return Err(format!("module ready word {id} survived runtime teardown"));
    }
    Ok(())
}

pub(crate) fn module_registry() -> Option<&'static ModuleRegistry> {
    #[cfg(all(test, unix))]
    if let Some(registry) = documents::current() {
        return Some(registry);
    }
    INSTALLED_REGISTRY.get()
}

impl ModuleRegistry {
    /// The whole ready block, one word per row.
    pub(crate) fn ready_words(&self) -> &'static [ModuleReadyWord] {
        if self.count == 0 {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(self.ready, self.count as usize) }
    }
}

/// String → id against the installed registry (None when no registry is
/// installed — direct-link tests and embedding hosts without compiled apps).
pub(crate) fn module_id_of(name: &str) -> Option<u32> {
    module_registry()?.id_of(name)
}

/// Resolve a generated alias to the row that owns its initializer.  Fresh
/// execution must release and dispatch that terminal row; alias rows own no
/// body and remain ordinary co-publication views.
pub(crate) fn module_execution_target_name(name: &str) -> Option<&'static str> {
    let registry = module_registry()?;
    let id = registry.execution_target_id(registry.id_of(name)?);
    Some(registry.name_of(id))
}

/// Catalog admission for fresh execution. `None` means no registry is
/// installed (direct-link tests/embedding); `Some(false)` is an authoritative
/// no-body row and must not enter the importer or allocate transaction state.
pub(crate) fn module_execution_target_has_body(name: &str) -> Option<bool> {
    let registry = module_registry()?;
    let id = registry.execution_target_id(registry.id_of(name)?);
    Some(
        registry
            .row(id)
            .module_flags
            .contains(RegistryFlag::HasBody),
    )
}

/// The registry alias row `name` names (`math.integer`). CPython's provider
/// publishes such a child in `sys.modules` itself, so the parent need not be
/// a package; `module_ensure` of the row co-publishes it (design §4.3).
pub(crate) fn module_alias_id(name: &str) -> Option<u32> {
    let registry = module_registry()?;
    let id = registry.id_of(name)?;
    (registry.row(id).kind == RegistryKind::Alias).then_some(id)
}

pub(crate) fn module_catalog_is_package(name: &str) -> Option<bool> {
    let registry = module_registry()?;
    let id = registry.id_of(name)?;
    Some(
        registry
            .row(id)
            .module_flags
            .contains(RegistryFlag::Package),
    )
}

pub(crate) fn module_catalog_origin(name: &str) -> Option<&'static str> {
    let registry = module_registry()?;
    let id = registry.id_of(name)?;
    Some(registry.origin_of(id))
}

pub(crate) fn module_catalog_name_by_origin(origin: &str) -> Option<&'static str> {
    let registry = module_registry()?;
    (0..registry.count())
        .find(|&id| registry.origin_of(id) == origin)
        .map(|id| registry.name_of(id))
}

// ─── ModuleTable (one per isolate, design §4.1) ─────────────────────────────

/// One interpreter-owned sys namespace, distinct from mutable import views.
/// Zero is uninitialized; None is terminal retirement. Only the current
/// canonical initializer may establish the first module owner.
pub(crate) struct InterpreterSysNamespace(AtomicU64);

/// The interpreter's builtins dictionary is a semantic role, independent of
/// the mutable modules dictionary. Active frames may bind another namespace.
pub(crate) struct InterpreterBuiltinsNamespace(AtomicU64);

impl InterpreterBuiltinsNamespace {
    pub(crate) fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    fn publish(&self, py: &PyToken<'_>, module: u64) {
        let Some(pointer) = obj_from_bits(module).as_ptr() else {
            return;
        };
        if unsafe { crate::object_type_id(pointer) } != crate::TYPE_ID_MODULE {
            return;
        }
        let dictionary = unsafe { crate::module_dict_bits(pointer) };
        inc_ref_bits(py, dictionary);
        if self
            .0
            .compare_exchange(0, dictionary, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            dec_ref_bits(py, dictionary);
        }
    }

    pub(crate) fn take_for_shutdown(&self, _py: &PyToken<'_>) -> Option<u64> {
        let bits = self.0.swap(none_bits(), Ordering::AcqRel);
        (bits != 0 && !is_none_bits(bits)).then_some(bits)
    }
}

#[cfg(test)]
pub(crate) fn publish_interpreter_builtins_for_test(py: &PyToken<'_>, module: u64) {
    runtime_state(py).interpreter_builtins.publish(py, module);
}

pub(crate) fn interpreter_builtins_dictionary(py: &PyToken<'_>) -> Option<u64> {
    crate::gil_assert();
    let bits = runtime_state(py)
        .interpreter_builtins
        .0
        .load(Ordering::Acquire);
    (bits != 0 && !is_none_bits(bits)).then_some(bits)
}

impl InterpreterSysNamespace {
    pub(crate) fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Borrow under the GIL. Public cache edits cannot release this owner.
    pub(crate) fn module(&self, _py: &PyToken<'_>) -> Option<u64> {
        crate::gil_assert();
        let bits = self.0.load(Ordering::Acquire);
        (bits != 0 && !is_none_bits(bits)).then_some(bits)
    }

    pub(crate) fn allows_bootstrap(&self, _py: &PyToken<'_>) -> bool {
        crate::gil_assert();
        self.0.load(Ordering::Acquire) == 0
    }

    fn publish(&self, py: &PyToken<'_>, bits: u64) -> bool {
        crate::gil_assert();
        if !obj_from_bits(bits)
            .as_ptr()
            .is_some_and(|ptr| unsafe { crate::object_type_id(ptr) == crate::TYPE_ID_MODULE })
        {
            raise_exception::<u64>(
                py,
                BuiltinExc::TypeError,
                "canonical sys initializer must publish a module",
            );
            return false;
        }
        inc_ref_bits(py, bits);
        if self
            .0
            .compare_exchange(0, bits, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            dec_ref_bits(py, bits);
        }
        true
    }

    /// Transfer exactly one owner to ModuleRetirement's sys cohort.
    pub(crate) fn take_for_shutdown(&self, _py: &PyToken<'_>) -> Option<u64> {
        crate::gil_assert();
        let bits = self.0.swap(none_bits(), Ordering::AcqRel);
        (bits != 0 && !is_none_bits(bits)).then_some(bits)
    }
}

/// Synthetic test namespaces enter through the real initializer publication
/// bridge. RuntimeTestTransaction escrows and restores this role, its table row
/// and its public `sys.modules['sys']` entry.
#[cfg(test)]
pub(crate) fn publish_interpreter_sys_for_test(py: &PyToken<'_>, bits: u64) -> u64 {
    tests::install_test_registry();
    let _execution =
        ModuleExecutionGuard::acquire(py, ModuleKey::of("sys")).expect("sys test execution");
    let table = module_table(py).unwrap();
    let index = module_id_of("sys").unwrap() as usize;
    let previous = table.initialization().slots[index].swap(0, Ordering::AcqRel);
    let prior_spec = table.initialization().specs[index].swap(0, Ordering::AcqRel);
    table.initialization().states[index]
        .store(ModuleLifecycleState::Initializing, Ordering::Release);
    let name = crate::dynamic_attr_name_bits(py, b"sys").unwrap();
    let result = crate::builtins::modules::molt_module_cache_set_attached_body(py, name, bits);
    dec_ref_bits(py, name);
    table.initialization().states[index].store(ModuleLifecycleState::Ready, Ordering::Release);
    let completed = table.initialization().slots[index].swap(0, Ordering::AcqRel);
    let completed_spec = table.initialization().specs[index].swap(prior_spec, Ordering::AcqRel);
    if completed_spec != 0 && !is_none_bits(completed_spec) {
        dec_ref_bits(py, completed_spec);
    }
    if completed != 0 {
        dec_ref_bits(py, completed);
    }
    if previous != 0 {
        dec_ref_bits(py, previous);
    }
    result
}

/// One test transaction's custody of the whole `sys` bootstrap: the
/// interpreter roles, the `sys` table row and the public `sys.modules['sys']`
/// entry. The sys initializer publishes the role and the entry together, so
/// detaching only the role would leave a state production never reaches (a
/// public `sys` with no bootstrap), where public-cache precedence returns the
/// entry without running the initializer and every importlib entry point
/// fails to find `sys.modules` (HF-540).
#[cfg(test)]
pub(crate) struct InterpreterSysTestSnapshot {
    namespace: u64,
    builtins: u64,
    table: Option<(ModuleLifecycleState, u64, u64)>,
    /// The owned public `sys` entry, `None` when the canonical dictionary
    /// has none (or does not exist yet).
    public: Option<u64>,
}

#[cfg(test)]
impl InterpreterSysTestSnapshot {
    pub(crate) fn detach(py: &PyToken<'_>) -> Self {
        let state = runtime_state(py);
        let namespace = state.interpreter_sys.0.swap(0, Ordering::AcqRel);
        let builtins = state.interpreter_builtins.0.swap(0, Ordering::AcqRel);
        let table = state.module_table.get().and_then(|table| {
            let index = module_id_of("sys")? as usize;
            Some((
                table.initialization().states[index]
                    .swap(ModuleLifecycleState::Uninit, Ordering::AcqRel),
                table.initialization().slots[index].swap(0, Ordering::AcqRel),
                table.initialization().specs[index].swap(0, Ordering::AcqRel),
            ))
        });
        let public = existing_module_dictionary(py).and_then(|modules| {
            let key = crate::dynamic_attr_name_bits(py, b"sys").expect("sys name");
            let detached = unsafe {
                crate::object::ops::dict_del_deferred(py, crate::ptr_from_bits(modules), key)
            }
            .expect("detach the public sys entry");
            dec_ref_bits(py, key);
            detached.map(|entry| {
                let [key, value] = entry.into_owned_storage();
                dec_ref_bits(py, key);
                value
            })
        });
        Self {
            namespace,
            builtins,
            table,
            public,
        }
    }

    pub(crate) fn restore(self, py: &PyToken<'_>) {
        let state = runtime_state(py);
        let current = state
            .interpreter_sys
            .0
            .swap(self.namespace, Ordering::AcqRel);
        let current_builtins = state
            .interpreter_builtins
            .0
            .swap(self.builtins, Ordering::AcqRel);
        let current_table = state.module_table.get().and_then(|table| {
            let index = module_id_of("sys")? as usize;
            let (status, bits, spec) = self.table.unwrap_or((ModuleLifecycleState::Uninit, 0, 0));
            table.initialization().states[index].store(status, Ordering::Release);
            Some((
                table.initialization().slots[index].swap(bits, Ordering::AcqRel),
                table.initialization().specs[index].swap(spec, Ordering::AcqRel),
            ))
        });
        // The test's own entry is released with the other fresh owners below.
        let key = crate::dynamic_attr_name_bits(py, b"sys").expect("sys name");
        let current_public = existing_module_dictionary(py).and_then(|modules| {
            let modules = crate::ptr_from_bits(modules);
            match self.public {
                Some(bits) => {
                    unsafe { crate::object::ops::dict_set_deferred(py, modules, key, bits) }
                        .map(Some)
                }
                None => unsafe { crate::object::ops::dict_del_deferred(py, modules, key) },
            }
            .expect("restore the public sys entry")
        });
        dec_ref_bits(py, key);
        // Restore the entire interpreter role before retiring any fresh owner:
        // list/module finalizers must see matching sys custody.
        drop(current_public);
        for bits in [
            self.public,
            Some(current),
            Some(current_builtins),
            current_table.map(|entry| entry.0),
            current_table.map(|entry| entry.1),
        ]
        .into_iter()
        .flatten()
        {
            if bits != 0 && !is_none_bits(bits) {
                dec_ref_bits(py, bits);
            }
        }
    }
}

pub(crate) struct ModuleTable {
    /// The one interpreter module dictionary, also exposed as sys.modules.
    /// It exists independently of the optional compiled-module registry.
    dictionary: AtomicU64,
    initialization: OnceLock<ModuleInitialization>,
    execution: OnceLock<Mutex<ModuleExecutionLocks>>,
    imports: super::deferred::ImportPolicy,
}

struct ModuleInitialization {
    /// The source compilation unit's constant tuple. Owned until this
    /// interpreter retires, independent of sys.modules and re-execution.
    constants: Box<[AtomicU64]>,
    states: Box<[ModuleLifecycleWord]>,
    slots: Box<[AtomicU64]>,
    /// Original specs retained only through their active initializer's finally.
    /// Zero awaits compiler admission; None marks admission in progress.
    specs: Box<[AtomicU64]>,
    /// Each row's interned, immortal name object, made on first use: the key
    /// a compiled import probes the dictionary with (D4). Zero until made.
    keys: Box<[AtomicU64]>,
    /// The defining globals of each module of `RuntimeRoot::COMPLETED`, owned
    /// from its first completion until this interpreter retires.
    completed: [AtomicU64; RuntimeRoot::COMPLETED.len()],
    /// The `__warningregistry__` of each of these modules that warned before it
    /// completed, owned until the completion moves it into the globals.
    warned: [AtomicU64; RuntimeRoot::COMPLETED.len()],
}

pub(crate) fn lazy_import_policy<'a>(py: &'a PyToken<'_>) -> &'a super::deferred::ImportPolicy {
    &runtime_state(py)
        .module_table
        .get_or_init(ModuleTable::new)
        .imports
}

impl ModuleTable {
    fn new() -> Self {
        Self {
            dictionary: AtomicU64::new(0),
            initialization: OnceLock::new(),
            execution: OnceLock::new(),
            imports: Default::default(),
        }
    }

    fn initialization(&self) -> &ModuleInitialization {
        self.initialization.get_or_init(|| {
            let n = module_registry().expect("compiled module registry").count() as usize;
            ModuleInitialization {
                constants: (0..n).map(|_| AtomicU64::new(0)).collect(),
                states: (0..n).map(|_| ModuleLifecycleWord::new()).collect(),
                slots: (0..n).map(|_| AtomicU64::new(0)).collect(),
                specs: (0..n).map(|_| AtomicU64::new(0)).collect(),
                keys: (0..n).map(|_| AtomicU64::new(0)).collect(),
                completed: [const { AtomicU64::new(0) }; RuntimeRoot::COMPLETED.len()],
                warned: [const { AtomicU64::new(0) }; RuntimeRoot::COMPLETED.len()],
            }
        })
    }
}

/// A module named by an import: its registry row, or a name outside the
/// registry. Canonicalized once, so every API that reaches a registry name
/// (compiled ensure, importlib, the C API) shares one row identity (IC4).
#[derive(Clone, Copy, Debug)]
pub(crate) enum ModuleKey<'a> {
    Row(u32),
    Name(&'a str),
}

impl<'a> ModuleKey<'a> {
    /// The one string-to-id step of a dynamic import (IC5).
    pub(crate) fn of(name: &'a str) -> Self {
        module_id_of(name).map_or(Self::Name(name), Self::Row)
    }

    pub(crate) fn row(self) -> Option<u32> {
        match self {
            Self::Row(id) => Some(id),
            Self::Name(_) => None,
        }
    }

    /// The spelling, for messages and dictionary keys outside the registry.
    pub(crate) fn name(self) -> &'a str {
        match self {
            Self::Row(id) => module_registry()
                .expect("a row key implies an installed registry")
                .name_of(id),
            Self::Name(name) => name,
        }
    }

    fn lock_key(self) -> LockKey {
        match self {
            Self::Row(id) => LockKey::Row(id),
            Self::Name(name) => LockKey::Name(Arc::from(name)),
        }
    }
}

/// The execution lock key: a registry name always locks by its id (IC4).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum LockKey {
    Deferred { declaration: u64, thread: u64 },
    Row(u32),
    Name(Arc<str>),
}

/// One transient synchronization authority for every admitted module name.
/// Records retain no Python object, namespace or spec. Clone/admit/retire all
/// occur under this mutex; callbacks and GIL-released waits never hold it.
#[derive(Default)]
struct ModuleExecutionLocks {
    active: HashMap<LockKey, Arc<ModuleExecutionLock>>,
    waiting: HashMap<u64, Arc<ModuleExecutionLock>>,
    retired: bool,
}

struct ModuleExecutionLock {
    key: LockKey,
    owner: AtomicU64,
    depth: AtomicUsize,
    waiters: AtomicUsize,
    wake: Condvar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModuleLockFailure {
    Cycle,
    Exception,
}

impl ModuleLockFailure {
    /// All body/discovery lock admissions propagate the same internal Python
    /// exception. Only _lock_unlock_module-style consumers accept a partial.
    pub(crate) fn into_exception(self, py: &PyToken<'_>, key: ModuleKey<'_>) -> u64 {
        let name = key.name();
        match self {
            Self::Cycle => raise_exception::<_>(
                py,
                BuiltinExc::DeadlockError,
                &format!("deadlock detected by module lock for {name:?}"),
            ),
            Self::Exception => none_bits(),
        }
    }
}

/// Admission itself pins record identity, including before ownership and on
/// rejected/unwound waiters. Every such exit runs the same retirement path.
pub(crate) struct ModuleExecutionGuard {
    table: &'static ModuleTable,
    record: Arc<ModuleExecutionLock>,
    thread: u64,
    acquired: bool,
}

#[cfg(test)]
pub(crate) fn test_module_execution_depth(py: &PyToken<'_>, key: ModuleKey<'_>) -> usize {
    runtime_state(py)
        .module_table
        .get()
        .and_then(|table| table.execution.get())
        .map_or(0, |locks| {
            let locks = locks.lock().unwrap();
            locks
                .active
                .get(&key.lock_key())
                .map_or(0, |record| record.depth.load(Ordering::Relaxed))
        })
}

impl ModuleExecutionGuard {
    pub(crate) fn acquire(py: &PyToken<'_>, key: ModuleKey<'_>) -> Result<Self, ModuleLockFailure> {
        Self::enter(py, key.lock_key())
    }

    /// This thread already held the lock when it acquired this guard.
    pub(crate) fn is_nested(&self) -> bool {
        self.record.depth.load(Ordering::Relaxed) > 1
    }

    /// The caller pins the declaration until the guard drops. Unlike module
    /// imports, a recursive force cannot return a partially initialized object.
    pub(super) fn force(py: &PyToken<'_>, declaration: u64) -> Result<Self, ModuleLockFailure> {
        Self::enter(
            py,
            LockKey::Deferred {
                declaration,
                thread: crate::concurrency::current_thread_id(),
            },
        )
    }

    fn enter(py: &PyToken<'_>, key: LockKey) -> Result<Self, ModuleLockFailure> {
        if exception_pending(py) || module_dictionary(py).is_none() {
            return Err(ModuleLockFailure::Exception);
        }
        let table = runtime_state(py).module_table.get().unwrap();
        let thread = crate::concurrency::current_thread_id();
        let record = {
            let mut locks = table
                .execution
                .get_or_init(Default::default)
                .lock()
                .unwrap();
            if locks.retired {
                drop(locks);
                raise_exception::<()>(
                    py,
                    BuiltinExc::ImportError,
                    "module execution locks are retired",
                );
                return Err(ModuleLockFailure::Exception);
            }
            if let Some(record) = locks.active.get(&key) {
                Arc::clone(record)
            } else {
                let record = Arc::new(ModuleExecutionLock {
                    key: key.clone(),
                    owner: AtomicU64::new(0),
                    depth: AtomicUsize::new(0),
                    waiters: AtomicUsize::new(0),
                    wake: Condvar::new(),
                });
                locks.active.insert(key, Arc::clone(&record));
                record
            }
        };
        let mut guard = Self {
            table,
            record,
            thread,
            acquired: false,
        };
        loop {
            {
                let mut locks = table.execution.get().unwrap().lock().unwrap();
                if locks.retired {
                    drop(locks);
                    drop(guard);
                    raise_exception::<()>(
                        py,
                        BuiltinExc::ImportError,
                        "module execution locks are retired",
                    );
                    return Err(ModuleLockFailure::Exception);
                }
                let owner = guard.record.owner.load(Ordering::Acquire);
                if owner == thread && matches!(guard.record.key, LockKey::Deferred { .. }) {
                    return Err(ModuleLockFailure::Cycle);
                }
                if owner == 0 || owner == thread {
                    let Some(depth) = guard.record.depth.load(Ordering::Relaxed).checked_add(1)
                    else {
                        drop(locks);
                        drop(guard);
                        raise_exception::<()>(
                            py,
                            BuiltinExc::OverflowError,
                            "module execution lock recursion exhausted",
                        );
                        return Err(ModuleLockFailure::Exception);
                    };
                    locks.waiting.remove(&thread);
                    guard.acquired = true;
                    guard.record.owner.store(thread, Ordering::Release);
                    guard.record.depth.store(depth, Ordering::Relaxed);
                    return Ok(guard);
                }
                locks.waiting.insert(thread, Arc::clone(&guard.record));
                // The graph has one outgoing edge per waiting thread. Floyd's
                // walk is linear without allocating a visited set under contention.
                let next = |owner| {
                    locks
                        .waiting
                        .get(&owner)
                        .map_or(0, |record| record.owner.load(Ordering::Acquire))
                };
                let (mut slow, mut fast) = (owner, owner);
                loop {
                    if slow == thread || fast == thread {
                        return Err(ModuleLockFailure::Cycle);
                    }
                    slow = next(slow);
                    fast = next(next(fast));
                    if slow == 0 || fast == 0 || slow == fast {
                        // A distinct cycle cannot be caused by this admission.
                        // Its owners retain the same progress obligation.
                        break;
                    }
                }
            }
            // The record Arc and wait edge survive GIL release. Recheck the
            // predicate under the SAME owner mutex before sleeping: a release
            // between the previous observation and here cannot lose its wake.
            let release = crate::concurrency::GilReleaseGuard::suspend();
            let mut locks = table.execution.get().unwrap().lock().unwrap();
            if !locks.retired && {
                let owner = guard.record.owner.load(Ordering::Acquire);
                owner != 0 && owner != thread
            } {
                guard.record.waiters.fetch_add(1, Ordering::Relaxed);
                locks = guard
                    .record
                    .wake
                    .wait_while(locks, |locks| {
                        !locks.retired && {
                            let owner = guard.record.owner.load(Ordering::Acquire);
                            owner != 0 && owner != thread
                        }
                    })
                    .unwrap();
                guard.record.waiters.fetch_sub(1, Ordering::Relaxed);
            }
            drop(locks);
            // Never reacquire the GIL while holding the execution manager.
            drop(release);
        }
    }
}

impl Drop for ModuleExecutionGuard {
    fn drop(&mut self) {
        let mut locks = self.table.execution.get().unwrap().lock().unwrap();
        if locks
            .waiting
            .get(&self.thread)
            .is_some_and(|record| Arc::ptr_eq(record, &self.record))
        {
            locks.waiting.remove(&self.thread);
        }
        if self.acquired {
            debug_assert_eq!(self.record.owner.load(Ordering::Acquire), self.thread);
            let depth = self.record.depth.fetch_sub(1, Ordering::Relaxed);
            debug_assert_ne!(depth, 0);
            if depth == 1 {
                self.record.owner.store(0, Ordering::Release);
                if self.record.waiters.load(Ordering::Relaxed) != 0 {
                    self.record.wake.notify_all();
                }
            }
        }
        // Map + this final admission are the only remaining references. An
        // admitted waiter always has another Arc before this decision.
        if self.record.owner.load(Ordering::Acquire) == 0
            && Arc::strong_count(&self.record) == 2
            && locks
                .active
                .get(&self.record.key)
                .is_some_and(|record| Arc::ptr_eq(record, &self.record))
        {
            locks.active.remove(&self.record.key);
        }
    }
}

fn execution_owner(table: &ModuleTable, key: ModuleKey<'_>) -> u64 {
    table
        .execution
        .get()
        .and_then(|locks| {
            locks
                .lock()
                .unwrap()
                .active
                .get(&key.lock_key())
                .map(|record| record.owner.load(Ordering::Acquire))
        })
        .unwrap_or(0)
}

fn initializer_owner(table: &ModuleTable, id: usize) -> u64 {
    execution_owner(table, ModuleKey::Row(id as u32))
}

/// The C _lock_unlock_module boundary accepts partial initialization on a
/// detected cycle. Python first enters its separate scoped lock admission.
pub(crate) fn wait_for_module_execution(py: &PyToken<'_>, key: ModuleKey<'_>) -> Result<(), u64> {
    match ModuleExecutionGuard::acquire(py, key) {
        Ok(guard) => {
            drop(guard);
            Ok(())
        }
        Err(ModuleLockFailure::Cycle) => Ok(()), // _lock_unlock_module partial acceptance
        Err(ModuleLockFailure::Exception) => Err(none_bits()),
    }
}

/// Borrow the canonical dictionary under the runtime execution lease. Allocation
/// failure never publishes a sentinel as a successful dictionary generation.
pub(crate) fn module_dictionary(py: &PyToken<'_>) -> Option<u64> {
    crate::gil_assert();
    let table = runtime_state(py).module_table.get_or_init(ModuleTable::new);
    let current = table.dictionary.load(Ordering::Acquire);
    if current != 0 {
        if is_none_bits(current) {
            raise_exception::<u64>(
                py,
                BuiltinExc::RuntimeError,
                "interpreter module dictionary is retired",
            );
            return None;
        }
        return Some(current);
    }
    let pointer = crate::alloc_dict_with_pairs(py, &[]);
    if pointer.is_null() {
        return None;
    }
    let bits = MoltObject::from_ptr(pointer).bits();
    match table
        .dictionary
        .compare_exchange(0, bits, Ordering::AcqRel, Ordering::Acquire)
    {
        Ok(_) => Some(bits),
        Err(installed) => {
            dec_ref_bits(py, bits);
            (!is_none_bits(installed)).then_some(installed)
        }
    }
}

/// A non-allocating borrow for shutdown and metadata enumeration. Callers may
/// not retain backing references across Python callbacks.
pub(crate) fn existing_module_dictionary(py: &PyToken<'_>) -> Option<u64> {
    crate::gil_assert();
    let bits = runtime_state(py)
        .module_table
        .get()?
        .dictionary
        .load(Ordering::Acquire);
    (bits != 0 && !is_none_bits(bits)).then_some(bits)
}

/// An owned dictionary lookup. The ordinary callback-safe dictionary protocol
/// remains authoritative even for string subclasses and colliding user keys.
pub(crate) fn module_lookup(py: &PyToken<'_>, name: &str) -> Result<Option<u64>, u64> {
    let Some(dictionary) = existing_module_dictionary(py) else {
        return Ok(None);
    };
    let Some(key) = crate::dynamic_attr_name_bits(py, name.as_bytes()) else {
        return Err(none_bits());
    };
    let found = unsafe { crate::dict_get_in_place(py, crate::ptr_from_bits(dictionary), key) };
    let owned = found.map(|value| value.inspect(|bits| inc_ref_bits(py, *bits)));
    dec_ref_bits(py, key);
    owned.map_err(|()| none_bits())
}

#[cfg(test)]
pub(crate) fn replace_module_owned_for_test(
    py: &PyToken<'_>,
    name: &str,
    value: Option<u64>,
) -> Option<u64> {
    let dictionary = module_dictionary(py).expect("canonical module dictionary");
    let key = crate::dynamic_attr_name_bits(py, name.as_bytes()).unwrap();
    let previous = module_lookup(py, name).expect("module lookup");
    if let Some(value) = value {
        assert!(unsafe {
            crate::dict_set_in_place(py, crate::ptr_from_bits(dictionary), key, value)
        });
        dec_ref_bits(py, value);
    } else {
        unsafe {
            crate::dict_del_in_place(py, crate::ptr_from_bits(dictionary), key)
                .expect("module removal");
        }
    }
    dec_ref_bits(py, key);
    previous
}

/// Retire the dictionary root after the module shutdown fixed point. Its
/// contents were detached before any namespace finalizers were invoked.
fn retire_execution_locks(table: &ModuleTable) {
    if let Some(execution) = table.execution.get() {
        let mut locks = execution.lock().unwrap();
        locks.retired = true;
        for record in locks.active.values() {
            if record.waiters.load(Ordering::Relaxed) != 0 {
                record.wake.notify_all();
            }
        }
        locks.waiting.clear();
        locks.active.clear();
    }
}

pub(crate) fn retire_module_dictionary(py: &PyToken<'_>) {
    if let Some(table) = runtime_state(py).module_table.get() {
        retire_execution_locks(table);
        table.imports.retire(py);
        let bits = table.dictionary.swap(none_bits(), Ordering::AcqRel);
        if bits != 0 && !is_none_bits(bits) {
            dec_ref_bits(py, bits);
        }
        if let Some(initialization) = table.initialization.get() {
            for pool in &initialization.constants {
                let bits = pool.swap(0, Ordering::AcqRel);
                if bits != 0 {
                    dec_ref_bits(py, bits);
                }
            }
        }
    }
}

/// Retain the current public role publication for ordered namespace shutdown.
pub(crate) fn retain_shutdown_namespace(
    py: &PyToken<'_>,
    _state: &crate::state::RuntimeState,
    name: &str,
) -> Option<u64> {
    crate::gil_assert();
    let dictionary = existing_module_dictionary(py)?;
    // Teardown classifies actual stored Unicode-name rows, not Python key
    // equality. A colliding user key must not run code or raise while core
    // namespace cohorts are being captured. Semantic roles are pinned apart.
    let bits =
        unsafe { crate::builtins::containers::dict_entries(crate::ptr_from_bits(dictionary)) }
            .iter()
            .filter(|row| row.hash.is_some())
            .find(|row| {
                crate::string_obj_to_owned(obj_from_bits(row.key)).as_deref() == Some(name)
            })?
            .value;
    inc_ref_bits(py, bits);
    Some(bits)
}

/// Transfer the selected registry owners to the shared shutdown cohort.
/// No callback runs until all selected rows have terminal state and zero slots.
pub(crate) fn take_module_roots_for_shutdown(
    _py: &PyToken<'_>,
    state: &crate::state::RuntimeState,
    keep: impl Fn(&str, u64) -> bool,
) -> Vec<u64> {
    crate::gil_assert();
    let Some(table) = state.module_table.get() else {
        return Vec::new();
    };
    // M10: teardown has already refused to continue while another thread is
    // attached (`runtime_execution_attachment_count`), so no compiled import
    // can hold a word it read. Clear every ready word before any release; an
    // import from a finalizer then takes the cold path and sees retirement.
    if let Some(bits) = existing_module_dictionary(_py) {
        unsafe { crate::builtins::namespace_slots::clear_ready_words(crate::ptr_from_bits(bits)) };
    }
    let mut detached = Vec::new();
    if let (Some(initialization), Some(registry)) = (table.initialization.get(), module_registry())
    {
        for (index, slot) in initialization.slots.iter().enumerate() {
            let bits = slot.load(Ordering::Acquire);
            if keep(registry.name_of(index as u32), bits) {
                continue;
            }
            table.initialization().states[index]
                .store(ModuleLifecycleState::Retired, Ordering::Release);
            let bits = slot.swap(0, Ordering::AcqRel);
            if bits != 0 {
                detached.push(bits);
            }
            let spec = initialization.specs[index].swap(0, Ordering::AcqRel);
            if spec != 0 && !is_none_bits(spec) {
                detached.push(spec);
            }
        }
        for slot in initialization
            .completed
            .iter()
            .chain(&initialization.warned)
        {
            let globals = slot.swap(0, Ordering::AcqRel);
            if globals != 0 {
                detached.push(globals);
            }
        }
    }
    // Remove exact retained keys using stored hashes, without callbacks or
    // allocations in the dictionary. Pin all removed values before key release.
    if let Some(bits) = existing_module_dictionary(_py) {
        let pointer = crate::ptr_from_bits(bits);
        let selected = unsafe { crate::builtins::containers::dict_entries(pointer) }
            .iter()
            .filter(|row| row.hash.is_some())
            .filter_map(|row| {
                let name = crate::string_obj_to_owned(obj_from_bits(row.key));
                (!keep(name.as_deref().unwrap_or(""), row.value))
                    .then_some((row.key, row.hash.unwrap().get()))
            })
            .collect::<Vec<_>>();
        let mut keys = Vec::with_capacity(selected.len());
        for (key, hash) in selected {
            if let Some(removed) = unsafe {
                crate::object::ops::dict_remove_identity_with_hash_deferred(_py, pointer, key, hash)
            } {
                let [key, value] = removed.into_owned_storage();
                keys.push(key);
                detached.push(value);
            }
        }
        for key in keys {
            dec_ref_bits(_py, key);
        }
    }
    detached
}

fn module_table(_py: &PyToken<'_>) -> Option<&'static ModuleTable> {
    module_registry()?;
    Some(
        runtime_state(_py)
            .module_table
            .get_or_init(ModuleTable::new),
    )
}

fn none_bits() -> u64 {
    MoltObject::none().bits()
}

fn is_none_bits(bits: u64) -> bool {
    obj_from_bits(bits).is_none()
}

#[cfg(test)]
fn publication_for_test(py: &PyToken<'_>, name: &str) -> Option<u64> {
    let bits = module_lookup(py, name).expect("canonical module lookup")?;
    dec_ref_bits(py, bits);
    Some(bits)
}

#[cfg(test)]
fn publish_for_test(py: &PyToken<'_>, name: &str, bits: u64) {
    let name_bits = crate::dynamic_attr_name_bits(py, name.as_bytes()).unwrap();
    let _ = crate::builtins::modules::molt_module_cache_set_attached_body(py, name_bits, bits);
    dec_ref_bits(py, name_bits);
}

#[cfg(test)]
fn remove_for_test(py: &PyToken<'_>, name: &str) {
    let name_bits = crate::dynamic_attr_name_bits(py, name.as_bytes()).unwrap();
    let _ = crate::builtins::modules::molt_module_cache_del_attached_body(py, name_bits);
    dec_ref_bits(py, name_bits);
}

/// A first-publication slot owned by the current initializer, never a
/// same-named cached object, private execution, or another thread's transaction.
fn initializing_publication_slot(_py: &PyToken<'_>, name: &str) -> Option<&'static AtomicU64> {
    let id = module_id_of(name)?;
    let table = module_table(_py)?;
    let idx = id as usize;
    (table.initialization().states[idx].load(Ordering::Acquire)
        == ModuleLifecycleState::Initializing
        && initializer_owner(table, idx) == crate::concurrency::current_thread_id()
        && table.initialization().slots[idx].load(Ordering::Acquire) == 0)
        .then_some(&table.initialization().slots[idx])
}

pub(crate) fn module_initialization_awaits_publication(_py: &PyToken<'_>, name: &str) -> bool {
    initializing_publication_slot(_py, name).is_some()
}

/// Retain the exact namespace only while its initializer owns publication.
pub(crate) fn publish_initializing_namespace(_py: &PyToken<'_>, name: &str, bits: u64) {
    if bits == 0 || is_none_bits(bits) {
        return;
    }
    let Some(id) = module_id_of(name) else {
        return;
    };
    let Some(table) = module_table(_py) else {
        return;
    };
    let index = id as usize;
    if table.initialization().states[index].load(Ordering::Acquire)
        != ModuleLifecycleState::Initializing
        || initializer_owner(table, index) != crate::concurrency::current_thread_id()
    {
        return;
    }
    let slot = &table.initialization().slots[index];
    if slot.load(Ordering::Acquire) == bits {
        return;
    }
    match ModuleNamespaceRole::from_name(name) {
        Some(ModuleNamespaceRole::Sys) => {
            if !runtime_state(_py).interpreter_sys.publish(_py, bits) {
                return;
            }
        }
        Some(ModuleNamespaceRole::Builtins) => {
            runtime_state(_py).interpreter_builtins.publish(_py, bits)
        }
        Some(ModuleNamespaceRole::ProgramEntry) | None => {}
    }
    inc_ref_bits(_py, bits);
    let displaced = slot.swap(bits, Ordering::AcqRel);
    if displaced != 0 {
        molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(_py, displaced));
    }
}

/// Reconcile an extension result with transient initialization custody.
/// A foreign initializer retains its owner.
/// Return any displaced transaction owner for release after publication.
pub(crate) fn publish_extension_result(py: &PyToken<'_>, name: &str, bits: u64) -> u64 {
    let Some(id) = module_id_of(name) else {
        return 0;
    };
    let Some(table) = module_table(py) else {
        return 0;
    };
    let idx = id as usize;
    match table.initialization().states[idx].load(Ordering::Acquire) {
        ModuleLifecycleState::Initializing => {
            if initializer_owner(table, idx) != crate::concurrency::current_thread_id() {
                return 0;
            }
            inc_ref_bits(py, bits);
            table.initialization().slots[idx].swap(bits, Ordering::AcqRel)
        }
        _ => module_table_view_replace_deferred(py, id, bits),
    }
}

/// Detach only the current initializer's temporary publication owner.
/// Quiescent rows own no module or public-membership fact: the next ensure's
/// ordinary dictionary observation reconciles absence without a second probe.
/// Foreign initializers retain their transaction custody.
pub(crate) fn detach_cache_publication(
    _py: &PyToken<'_>,
    name: &str,
    expected: Option<u64>,
) -> u64 {
    let Some(registry) = module_registry() else {
        return 0;
    };
    let Some(id) = registry.id_of(name) else {
        return 0;
    };
    let Some(table) = module_table(_py) else {
        return 0;
    };
    let idx = id as usize;
    let state = table.initialization().states[idx].load(Ordering::Acquire);
    if state != ModuleLifecycleState::Initializing
        || initializer_owner(table, idx) != crate::concurrency::current_thread_id()
    {
        return 0;
    }
    match expected {
        Some(bits) => table.initialization().slots[idx]
            .compare_exchange(bits, 0, Ordering::AcqRel, Ordering::Acquire)
            .unwrap_or(0),
        None => table.initialization().slots[idx].swap(0, Ordering::AcqRel),
    }
}

// ─── Reconcile initialization metadata after ordinary dictionary observation ───

/// Test-only eager release of the production deferred metadata transition.
/// Production publication releases the displaced owner after namespace updates.
#[cfg(test)]
fn module_table_view_replace(_py: &PyToken<'_>, id: u32, bits: u64) {
    let previous = module_table_view_replace_deferred(_py, id, bits);
    if previous != 0 {
        dec_ref_bits(_py, previous);
    }
}

fn module_table_view_replace_deferred(_py: &PyToken<'_>, id: u32, _bits: u64) -> u64 {
    let Some(table) = module_table(_py) else {
        return 0;
    };
    let idx = id as usize;
    if table.initialization().states[idx].load(Ordering::Acquire) == ModuleLifecycleState::Retired {
        return 0;
    }
    let previous = table.initialization().slots[idx].swap(0, Ordering::AcqRel);
    table.initialization().states[idx].store(ModuleLifecycleState::Replaced, Ordering::Release);
    previous
}

/// `del sys.modules[name]` over a registry name → `Tombstone`.
/// Called by normal ensure after observing the public cache; also tested directly.
pub(crate) fn module_table_view_tombstone(_py: &PyToken<'_>, id: u32) {
    let Some(table) = module_table(_py) else {
        return;
    };
    let idx = id as usize;
    if table.initialization().states[idx].load(Ordering::Acquire) == ModuleLifecycleState::Retired {
        return;
    }
    table.initialization().states[idx].store(ModuleLifecycleState::Tombstone, Ordering::Release);
    let previous = table.initialization().slots[idx].swap(0, Ordering::AcqRel);
    // The dictionary mutation is already authoritative. Only a displaced
    // initializer owner can remain here; no shadow store is consulted.
    if previous != 0 {
        dec_ref_bits(_py, previous);
    }
}

// ─── ensure: the only state-transition owner (design §4.3) ──────────────────

/// Temporary ordinary initializer namespace/spec escrow. Synchronization
/// remains with its scoped name lease and is never moved into row metadata.
pub(crate) struct ModuleExecutionSnapshot {
    id: u32,
    state: ModuleLifecycleState,
    bits: u64,
    spec: u64,
}

/// Move actual active initializer owners into a nested ordinary-import escrow.
/// This never changes public dictionary membership or invents a name lock.
fn detach_initializer(table: &'static ModuleTable, id: u32) -> ModuleExecutionSnapshot {
    let index = id as usize;
    ModuleExecutionSnapshot {
        id,
        state: table.initialization().states[index].load(Ordering::Acquire),
        bits: table.initialization().slots[index].swap(0, Ordering::AcqRel),
        spec: table.initialization().specs[index].swap(0, Ordering::AcqRel),
    }
}

/// Restore the exact ordinary initializer state displaced by nested import.
pub(crate) fn restore_module_execution(
    _py: &PyToken<'_>,
    snapshot: Option<ModuleExecutionSnapshot>,
) {
    let Some(snapshot) = snapshot else {
        return;
    };
    let Some(table) = module_table(_py) else {
        if snapshot.bits != 0 {
            dec_ref_bits(_py, snapshot.bits);
        }
        if snapshot.spec != 0 && !is_none_bits(snapshot.spec) {
            dec_ref_bits(_py, snapshot.spec);
        }
        return;
    };
    let idx = snapshot.id as usize;
    let fresh = table.initialization().slots[idx].swap(snapshot.bits, Ordering::AcqRel);
    let fresh_spec = table.initialization().specs[idx].swap(snapshot.spec, Ordering::AcqRel);
    table.initialization().states[idx].store(snapshot.state, Ordering::Release);
    if fresh != 0 {
        dec_ref_bits(_py, fresh);
    }
    if fresh_spec != 0 && !is_none_bits(fresh_spec) {
        dec_ref_bits(_py, fresh_spec);
    }
}

static ENSURE_DEPTH: AtomicUsize = AtomicUsize::new(0);
const ENSURE_MAX_DEPTH: usize = 4096;

pub(crate) struct ImportDepthGuard;

pub(crate) fn enter_import_recursion(py: &PyToken<'_>) -> Option<ImportDepthGuard> {
    if ENSURE_DEPTH.fetch_add(1, Ordering::Relaxed) >= ENSURE_MAX_DEPTH {
        ENSURE_DEPTH.fetch_sub(1, Ordering::Relaxed);
        raise_exception::<()>(
            py,
            BuiltinExc::RecursionError,
            "module ensure recursion limit exceeded (registry cycle?)",
        );
        None
    } else {
        Some(ImportDepthGuard)
    }
}

impl Drop for ImportDepthGuard {
    fn drop(&mut self) {
        ENSURE_DEPTH.fetch_sub(1, Ordering::Relaxed);
    }
}

thread_local! {
    // Borrowed cold execution identity, not a namespace owner or import clock.
    static CURRENT_INITIALIZER: Cell<Option<(usize, u32, InitializerKind)>> = const { Cell::new(None) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InitializerKind {
    Import,
    Execution,
}

struct InitializerContext(Option<(usize, u32, InitializerKind)>);

impl InitializerContext {
    fn enter(py: &PyToken<'_>, id: u32, kind: InitializerKind) -> Self {
        let runtime = runtime_state(py) as *const _ as usize;
        Self(CURRENT_INITIALIZER.with(|current| current.replace(Some((runtime, id, kind)))))
    }
}

impl Drop for InitializerContext {
    fn drop(&mut self) {
        CURRENT_INITIALIZER.with(|current| current.set(self.0));
    }
}

/// Cold body context identifies private publication. Ordinary cache lookup
/// never consults it, so imports performed by the body remain public.
pub(crate) fn executing_private_body(py: &PyToken<'_>, name: &str) -> bool {
    CURRENT_INITIALIZER
        .with(Cell::get)
        .is_some_and(|(runtime, id, kind)| {
            kind == InitializerKind::Execution
                && runtime == runtime_state(py) as *const _ as usize
                && module_registry().is_some_and(|registry| registry.name_of(id) == name)
        })
}

/// Explicit loader/runpy entry to the same typed initializer dispatch. It
/// owns no global import row or name lock; ExecutionContext retains its module.
pub(crate) fn execute_private_body(py: &PyToken<'_>, name: &str) -> Result<(), u64> {
    if exception_pending(py) {
        return Err(none_bits());
    }
    let Some(registry) = module_registry() else {
        return Ok(());
    };
    let Some(id) = registry.id_of(name) else {
        return Ok(());
    };
    let row = registry.row(id);
    if row.kind == RegistryKind::Extension {
        return Err(raise_exception::<u64>(
            py,
            BuiltinExc::ImportError,
            &format!("No code object available for {name}"),
        ));
    }
    if module_table(py)
        .and_then(|table| table.initialization.get())
        .is_some_and(|initialization| {
            initialization.states[id as usize].load(Ordering::Acquire)
                == ModuleLifecycleState::Retired
        })
    {
        return Err(raise_exception::<_>(
            py,
            BuiltinExc::ImportError,
            "module namespace has been retired during runtime shutdown",
        ));
    }
    if !row.module_flags.contains(RegistryFlag::HasBody) {
        return Ok(());
    }
    let Some(_depth) = enter_import_recursion(py) else {
        return Err(none_bits());
    };
    let _context = InitializerContext::enter(py, id, InitializerKind::Execution);
    dispatch_module_body(py, registry, id, row.initializer);
    if exception_pending(py) {
        Err(none_bits())
    } else {
        Ok(())
    }
}

/// Fresh registered Python spec loads join the same ordinary row/namespace
/// owner as compiled import. Direct exec_module never creates this scope.
pub(crate) struct RegisteredSpecImport<'a, 'py> {
    py: &'a PyToken<'py>,
    table: &'static ModuleTable,
    id: u32,
    outer: Option<ModuleExecutionSnapshot>,
    _context: InitializerContext,
    _depth: ImportDepthGuard,
    finished: bool,
}

impl<'a, 'py> RegisteredSpecImport<'a, 'py> {
    pub(crate) fn begin(py: &'a PyToken<'py>, name: &str) -> Result<Option<Self>, u64> {
        let Some(id) = module_id_of(name) else {
            return Ok(None);
        };
        let Some(table) = module_table(py) else {
            return Err(none_bits());
        };
        let Some(depth) = enter_import_recursion(py) else {
            return Err(none_bits());
        };
        let index = id as usize;
        let owner = crate::concurrency::current_thread_id();
        let outer = loop {
            let state = table.initialization().states[index].load(Ordering::Acquire);
            if state == ModuleLifecycleState::Retired {
                return Err(raise_exception::<_>(
                    py,
                    BuiltinExc::ImportError,
                    "module namespace has been retired during runtime shutdown",
                ));
            }
            if state == ModuleLifecycleState::Initializing {
                // The caller already holds the all-name execution lease, so
                // a live outer initializer here necessarily belongs to it.
                debug_assert_eq!(initializer_owner(table, index), owner);
                break Some(detach_initializer(table, id));
            }
            if table.initialization().states[index].compare_exchange(
                state,
                ModuleLifecycleState::Initializing,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                break None;
            }
        };
        table.initialization().specs[index].store(none_bits(), Ordering::Release);
        let registry = module_registry().expect("registered spec row");
        trace_initialization(py, registry, id);
        Ok(Some(Self {
            py,
            table,
            id,
            outer,
            _context: InitializerContext::enter(py, id, InitializerKind::Import),
            _depth: depth,
            finished: false,
        }))
    }

    pub(crate) fn admit(&self, name: &str, module: u64, spec: u64) {
        inc_ref_bits(self.py, spec);
        self.table.initialization().specs[self.id as usize].store(spec, Ordering::Release);
        publish_initializing_namespace(self.py, name, module);
    }

    /// The body has completed. A failed step fails the import as the body
    /// would.
    pub(crate) fn complete(&self, module: u64) -> Result<(), u64> {
        let registry = module_registry().expect("registered spec row");
        complete_runtime_module(self.py, &registry.row(self.id), module)
    }

    pub(crate) fn finish(mut self) {
        finish_import_state(self.py, self.table, self.id);
        molt_cpython_abi::api::errors::with_preserved_error(|| {
            restore_module_execution(self.py, self.outer.take())
        });
        self.finished = true;
    }
}

impl Drop for RegisteredSpecImport<'_, '_> {
    fn drop(&mut self) {
        if !self.finished {
            // Admission/True-setter failure has no captured spec; no False
            // setter is invented. Always release the row and any outer escrow.
            finish_import_state(self.py, self.table, self.id);
            molt_cpython_abi::api::errors::with_preserved_error(|| {
                restore_module_execution(self.py, self.outer.take());
            });
        }
    }
}

pub(crate) fn set_spec_initializing(py: &PyToken<'_>, spec: u64, initializing: bool) {
    let Some(key) = crate::NameId::Initializing.owned_bits(py) else {
        return;
    };
    let _ = crate::builtins::attributes::mutate_attr_name(
        py,
        spec,
        key,
        crate::builtins::attr::DescriptorMutation::Set(MoltObject::from_bool(initializing).bits()),
        molt_cpython_abi::hooks::AttributeMutation::Normal,
    );
    dec_ref_bits(py, key);
}

/// The compiled body that publishes its namespace now. Its registry row is the
/// one authority for the metadata of its module.
pub(crate) struct InitializingBody {
    registry: &'static ModuleRegistry,
    id: u32,
    kind: InitializerKind,
}

impl InitializingBody {
    pub(crate) fn current(py: &PyToken<'_>) -> Option<Self> {
        let (runtime, id, kind) = CURRENT_INITIALIZER.with(Cell::get)?;
        (runtime == runtime_state(py) as *const _ as usize).then_some(())?;
        Some(Self {
            registry: module_registry()?,
            id,
            kind,
        })
    }

    /// CPython makes `__main__` with its builtins, before it knows the file.
    /// An imported module gets its builtins last.
    pub(crate) fn is_program_entry(&self) -> bool {
        self.kind == InitializerKind::Import && self.registry.is_program_entry(self.id)
    }

    /// The spec that the finder of compiled modules gives for row `id`.
    fn spec<'a, 'py>(
        &self,
        py: &'a PyToken<'py>,
        id: u32,
    ) -> Result<crate::builtins::exceptions::ExceptionValue<'a, 'py>, u64> {
        let name = self.registry.name_of(id);
        let key = crate::dynamic_attr_name_bits(py, name.as_bytes()).ok_or_else(none_bits)?;
        let spec =
            crate::builtins::types::compiled_module_spec(py, key, name, self.registry.spec_at(id));
        dec_ref_bits(py, key);
        if exception_pending(py) {
            return Err(none_bits());
        }
        Ok(crate::builtins::exceptions::ExceptionValue::adopt(py, spec))
    }

    /// What `_load_unlocked`, `runpy` or `python file.py` stores in a module
    /// before its first statement runs. `namespace` is that module's.
    pub(crate) fn publish_metadata(&self, py: &PyToken<'_>, namespace: u64) -> Result<(), u64> {
        let runs = self.registry.row(self.id).alias_target;
        if self.kind == InitializerKind::Execution {
            return crate::builtins::modules::publish_execution_metadata(py, namespace, || {
                self.spec(py, runs.unwrap_or(self.id))
            });
        }
        let table = module_table(py).ok_or_else(none_bits)?;
        let initialization = table.initialization();
        let index = self.id as usize;
        let module = initialization.slots[index].load(Ordering::Acquire);
        if initialization.states[index].load(Ordering::Acquire)
            != ModuleLifecycleState::Initializing
            || initializer_owner(table, index) != crate::concurrency::current_thread_id()
            || obj_from_bits(module).as_ptr().is_none_or(|module| unsafe {
                crate::object_type_id(module) != crate::TYPE_ID_MODULE
                    || crate::module_dict_bits(module) != namespace
            })
        {
            return Err(raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                "compiled body has no matching initializer namespace",
            ));
        }
        let module = crate::builtins::exceptions::ExceptionValue::pin(py, module);
        if self.is_program_entry() {
            return match runs {
                Some(id) => {
                    let spec = self.spec(py, id)?;
                    crate::builtins::platform::importlib_init_module_attrs_impl(
                        py,
                        spec.bits(),
                        module.bits(),
                        false,
                    )
                }
                None => crate::builtins::modules::publish_script_metadata(
                    py,
                    module.bits(),
                    self.registry.origin_of(self.id),
                ),
            };
        }
        if initialization.specs[index].load(Ordering::Acquire) != 0 {
            return Err(raise_exception::<_>(
                py,
                BuiltinExc::RuntimeError,
                "initializer spec was already admitted",
            ));
        }
        // An admission marker prevents callback reentry from capturing a
        // different spec. The exact namespace still owns bootstrap waiting
        // until metadata admission finishes; the marker retains no object.
        initialization.specs[index].store(none_bits(), Ordering::Release);
        let spec = self.spec(py, self.id)?;
        crate::builtins::platform::importlib_init_module_attrs_impl(
            py,
            spec.bits(),
            module.bits(),
            false,
        )?;
        set_spec_initializing(py, spec.bits(), true);
        if exception_pending(py) {
            return Err(none_bits());
        }
        initialization.specs[index].store(spec.into_bits(), Ordering::Release);
        Ok(())
    }
}

fn finish_initializing_spec(py: &PyToken<'_>, table: &'static ModuleTable, id: u32) {
    let spec = table.initialization().specs[id as usize].load(Ordering::Acquire);
    if spec == 0 || is_none_bits(spec) {
        return;
    }
    finish_spec_initializing(py, spec);
}

/// The original spec, independently of module.__spec__ replacement, owns the
/// finally setter. Pin it across callbacks and select its error through the
/// shared exception cleanup authority.
pub(crate) fn finish_spec_initializing(py: &PyToken<'_>, spec: u64) {
    let spec = crate::builtins::exceptions::ExceptionValue::pin(py, spec);
    let saved = exception_pending(py).then(|| crate::builtins::exceptions::take_raised(py));
    set_spec_initializing(py, spec.bits(), false);
    crate::builtins::exceptions::finish_exception_cleanup(
        py,
        saved,
        crate::builtins::exceptions::ExceptionCleanupPolicy::Chain,
    );
}

/// Read the original spec at each observable publication-name cutpoint. A
/// spec's mutable name never selects its initializer or synchronization owner.
pub(crate) fn spec_name<'a, 'py>(
    py: &'a PyToken<'py>,
    spec: u64,
) -> Result<crate::builtins::exceptions::ExceptionValue<'a, 'py>, u64> {
    let key = crate::NameId::Name.bits(py);
    if key == 0 {
        return Err(none_bits());
    }
    let bits =
        crate::builtins::attributes::get_attr_name(py, spec, key).map_err(|()| none_bits())?;
    Ok(crate::builtins::exceptions::ExceptionValue::adopt(py, bits))
}

/// Compiler cleanup carries the immutable catalog name; only its active
/// ordinary initializer may translate that into the retained spec's live name.
/// Explicit dictionary deletion and extension rollback keep their supplied key.
pub(crate) fn ordinary_failure_name<'a, 'py>(
    py: &'a PyToken<'py>,
    name: &str,
) -> Result<Option<crate::builtins::exceptions::ExceptionValue<'a, 'py>>, u64> {
    let context = CURRENT_INITIALIZER
        .with(Cell::get)
        .filter(|(runtime, id, kind)| {
            *runtime == runtime_state(py) as *const _ as usize
                && *kind == InitializerKind::Import
                && module_registry().is_some_and(|registry| registry.name_of(*id) == name)
        });
    let Some((_, id, _)) = context else {
        return Ok(None);
    };
    let Some(table) = module_table(py) else {
        return Ok(None);
    };
    let spec = table.initialization().specs[id as usize].load(Ordering::Acquire);
    if spec == 0 || is_none_bits(spec) {
        return Ok(None);
    }
    // Keep the original spec alive if its name getter reenters an initializer.
    let spec = crate::builtins::exceptions::ExceptionValue::pin(py, spec);
    spec_name(py, spec.bits()).map(Some)
}

#[derive(Clone, Copy)]
pub(crate) enum PublicationName {
    Key(u64),
    Spec(u64),
}
impl PublicationName {
    fn read<'a, 'py>(
        self,
        py: &'a PyToken<'py>,
    ) -> Result<crate::builtins::exceptions::ExceptionValue<'a, 'py>, u64> {
        match self {
            Self::Key(key) => Ok(crate::builtins::exceptions::ExceptionValue::pin(py, key)),
            Self::Spec(spec) => spec_name(py, spec),
        }
    }
}

/// One pop/reinsert completion, including two distinct live spec.name reads
/// required by _load_unlocked/_exec. Callers pin their original spec and module.
pub(crate) fn complete_publication(
    py: &PyToken<'_>,
    dictionary: u64,
    name: PublicationName,
) -> Result<u64, u64> {
    let _spec = match name {
        PublicationName::Spec(spec) => {
            Some(crate::builtins::exceptions::ExceptionValue::pin(py, spec))
        }
        PublicationName::Key(_) => None,
    };
    let pop_key = name.read(py)?;
    let final_bits = crate::object::ops_dict::molt_dict_pop_attached_body(
        py,
        dictionary,
        pop_key.bits(),
        none_bits(),
        MoltObject::from_int(0).bits(),
    );
    if exception_pending(py) {
        return Err(none_bits());
    }
    let final_value = crate::builtins::exceptions::ExceptionValue::adopt(py, final_bits);
    let set_key = name.read(py)?;
    let retired = unsafe {
        crate::object::ops::dict_set_deferred(
            py,
            crate::ptr_from_bits(dictionary),
            set_key.bits(),
            final_value.bits(),
        )
    }
    .map_err(|()| none_bits())?;
    drop(retired);
    Ok(final_value.into_bits())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModuleImportPolicy {
    Python,
    CImport,
    CGetModule,
}

pub(crate) enum CachedModuleOutcome {
    Return(u64),
    Reload,
    Missing,
}

pub(crate) struct CachedModuleObservation<'name, 'a, 'py> {
    pub(crate) module: ModuleKey<'name>,
    pub(crate) name_bits: Option<u64>,
    pub(crate) value: ExceptionValue<'a, 'py>,
    pub(crate) policy: ModuleImportPolicy,
}

/// Consume one public observation, keeping it owned across every metadata
/// callback and the existing foreign-owner wait. Callers retain their actual
/// dictionary: Python importlib may use a rebound sys.modules attribute.
pub(crate) fn resolve_cached_module(
    py: &PyToken<'_>,
    module: ModuleKey<'_>,
    name_bits: Option<u64>,
    dictionary: u64,
    observed: u64,
    policy: ModuleImportPolicy,
) -> Result<CachedModuleOutcome, u64> {
    resolve_cached_module_with(
        py,
        CachedModuleObservation {
            module,
            name_bits,
            value: ExceptionValue::adopt(py, observed),
            policy,
        },
        drop,
        |guard| {
            drop(guard);
            Ok(CachedModuleOutcome::Reload)
        },
        |key, _with_default| {
            unsafe { crate::dict_get_in_place(py, crate::ptr_from_bits(dictionary), key) }
                .map_err(|()| none_bits())
                .map(|bits| bits.map(|value| ExceptionValue::pin(py, value)))
        },
    )
}

pub(crate) fn resolve_cached_module_with<'a, 'py>(
    py: &'a PyToken<'py>,
    observation: CachedModuleObservation<'_, 'a, 'py>,
    retain_warm_retry: impl FnOnce(ExceptionValue<'a, 'py>),
    locked_miss: impl FnOnce(ModuleExecutionGuard) -> Result<CachedModuleOutcome, u64>,
    reread: impl Fn(u64, bool) -> Result<Option<ExceptionValue<'a, 'py>>, u64>,
) -> Result<CachedModuleOutcome, u64> {
    let CachedModuleObservation {
        module,
        name_bits,
        value: observed,
        policy,
    } = observation;
    let name = module.name();
    // A registry row probes with its interned name object; only a name
    // outside the registry allocates a key (D4).
    let key_bits = || -> Option<ExceptionValue<'_, '_>> {
        match (name_bits, module) {
            (Some(bits), _) => Some(ExceptionValue::pin(py, bits)),
            (None, ModuleKey::Row(id)) => {
                row_key_bits(py, id).map(|bits| ExceptionValue::pin(py, bits))
            }
            (None, ModuleKey::Name(name)) => crate::dynamic_attr_name_bits(py, name.as_bytes())
                .map(|bits| ExceptionValue::adopt(py, bits)),
        }
    };
    let none_blocker = || {
        let Some(key) = key_bits() else {
            return none_bits();
        };
        crate::builtins::exceptions::raise_module_not_found(
            py,
            format!("import of {name} halted; None in sys.modules").as_bytes(),
            key.bits(),
        )
    };
    if is_none_bits(observed.bits()) {
        return if policy == ModuleImportPolicy::CGetModule {
            Ok(CachedModuleOutcome::Return(observed.into_bits()))
        } else {
            Err(none_blocker())
        };
    }
    let row = module
        .row()
        .and_then(|id| module_table(py).map(|table| (id, table)));
    let bootstrap = row.is_some_and(|(id, table)| {
        let index = id as usize;
        let spec = table.initialization().specs[index].load(Ordering::Acquire);
        table.initialization().states[index].load(Ordering::Acquire)
            == ModuleLifecycleState::Initializing
            && table.initialization().slots[index].load(Ordering::Acquire) == observed.bits()
            && (spec == 0 || is_none_bits(spec))
    });
    let busy = bootstrap
        || crate::builtins::platform::public_module_is_initializing(py, observed.bits(), policy)?;
    if busy {
        if policy == ModuleImportPolicy::Python {
            // _find_and_load observes the public row while its first name lock
            // is held. A cycle at this admission propagates _DeadlockError;
            // only the subsequent _lock_unlock_module accepts a partial.
            let execution = ModuleExecutionGuard::acquire(py, module)
                .map_err(|failure| failure.into_exception(py, module))?;
            let key = key_bits().ok_or_else(none_bits)?;
            let current = reread(key.bits(), true)?;
            drop(key);
            // Assignment to Python's module local releases the former public
            // observation under this first lock, before its second wait.
            drop(observed);
            let Some(current) = current else {
                return locked_miss(execution);
            };
            drop(execution);
            if !crate::object::ops_sys::runtime_target_at_least(py, 3, 15) {
                wait_for_module_execution(py, module)?;
            }
            return if is_none_bits(current.bits()) {
                Err(none_blocker())
            } else {
                Ok(CachedModuleOutcome::Return(current.into_bits()))
            };
        }
        wait_for_module_execution(py, module)?;
    }
    // Latest primary 3.13.16 and later revalidate identity after the public
    // probe in import.c and _bootstrap._find_and_load. Older 3.13.12/3.14.3
    // retained false-path observations and are regression references only.
    let current_policy = crate::object::ops_sys::runtime_target_at_least(py, 3, 13);
    if current_policy {
        let key = key_bits().ok_or_else(none_bits)?;
        let current = reread(key.bits(), false)?;
        if current.as_ref().map(ExceptionValue::bits) != Some(observed.bits()) {
            retain_warm_retry(observed);
            return Ok(if policy == ModuleImportPolicy::CGetModule {
                CachedModuleOutcome::Missing
            } else {
                CachedModuleOutcome::Reload
            });
        }
    }
    Ok(CachedModuleOutcome::Return(observed.into_bits()))
}

/// Whether this thread owns execution of this exact published module object.
/// Explicit execution has no global initialization row. Public membership or a
/// same-named standalone module cannot acquire ordinary initializer privileges.
pub(crate) fn module_execution_owns_initializing_namespace(
    _py: &PyToken<'_>,
    name: &str,
    module_bits: u64,
) -> bool {
    if module_bits == 0 || is_none_bits(module_bits) {
        return false;
    }
    initializing_namespace_bits(_py, name) == Some(module_bits)
}

/// Whether the initializer of `role`'s module has still to finish. No program
/// has changed a name that the initializer publishes: the runtime's own value
/// is then the module's value.
pub(crate) fn initializer_unfinished(py: &PyToken<'_>, role: ModuleNamespaceRole) -> bool {
    let row = module_id_of(role.name().as_str());
    let Some((id, table)) = row.zip(module_table(py)) else {
        return false;
    };
    matches!(
        table.initialization().states[id as usize].load(Ordering::Acquire),
        ModuleLifecycleState::Uninit | ModuleLifecycleState::Initializing
    )
}

fn initializing_namespace_bits(_py: &PyToken<'_>, name: &str) -> Option<u64> {
    let id = module_id_of(name)?;
    let table = module_table(_py)?;
    let idx = id as usize;
    if !matches!(
        table.initialization().states[idx].load(Ordering::Acquire),
        ModuleLifecycleState::Initializing
    ) || initializer_owner(table, idx) != crate::concurrency::current_thread_id()
    {
        return None;
    }
    let bits = table.initialization().slots[idx].load(Ordering::Acquire);
    (bits != 0 && !is_none_bits(bits)).then_some(bits)
}

/// The globals (borrowed) of the namespace this thread is initializing under
/// `name`'s row. This grants no privilege to another module with the same
/// spelling or dictionary shape.
pub(crate) fn module_execution_initializing_globals(_py: &PyToken<'_>, name: &str) -> Option<u64> {
    let pointer = obj_from_bits(initializing_namespace_bits(_py, name)?).as_ptr()?;
    (unsafe { crate::object_type_id(pointer) } == crate::TYPE_ID_MODULE)
        .then(|| unsafe { crate::module_dict_bits(pointer) })
}

/// The globals projection of the same execution-owned namespace.
pub(crate) fn module_execution_owns_initializing_globals(
    _py: &PyToken<'_>,
    name: &str,
    globals_bits: u64,
) -> bool {
    module_execution_initializing_globals(_py, name) == Some(globals_bits)
}

fn constant_slot(py: &PyToken<'_>, module: u64) -> Option<&'static AtomicU64> {
    let index = usize::try_from(crate::to_i64(obj_from_bits(module))?).ok()?;
    module_table(py)?.initialization().constants.get(index)
}

pub(crate) fn molt_module_constants_install_attached_body(
    _py: &crate::PyToken<'_>,
    module: u64,
    constants: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(slot) = constant_slot(py, module) else {
            return raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                "invalid source constant owner",
            );
        };
        if !obj_from_bits(constants)
            .as_ptr()
            .is_some_and(|ptr| unsafe { crate::object_type_id(ptr) == crate::TYPE_ID_TUPLE })
        {
            return raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                "invalid source constant table",
            );
        }
        // Publish a fully constructed tuple and keep the original identity
        // when the host re-enters the application in the same interpreter.
        inc_ref_bits(py, constants);
        if slot
            .compare_exchange(0, constants, Ordering::Release, Ordering::Relaxed)
            .is_err()
        {
            dec_ref_bits(py, constants);
        }
        none_bits()
    })
}

pub(crate) fn molt_module_constant_attached_body(
    _py: &crate::PyToken<'_>,
    module: u64,
    index: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let value = constant_slot(py, module)
            .and_then(|slot| obj_from_bits(slot.load(Ordering::Acquire)).as_ptr())
            .and_then(|tuple| {
                let index = usize::try_from(crate::to_i64(obj_from_bits(index))?).ok()?;
                // The owning interpreter outlives every attached reader.
                unsafe { crate::object::seq_access::initialized_tuple_item(py, tuple, index) }
            });
        let Some(bits) = value else {
            return raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                "invalid source constant slot",
            );
        };
        inc_ref_bits(py, bits);
        bits
    })
}

/// ABI entry: `ensure(const ModuleId)` — what compiled literal import sites
/// call.  The argument is a NaN-boxed integer module id (runtime-call
/// arguments are boxed values, the same convention as every other `call`
/// op); the constant is boxed at the emit site.  Returns an owned module
/// reference, or none-bits with the pending exception set.
pub(crate) fn molt_module_ensure_attached_body(_py: &crate::PyToken<'_>, id_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(id) = crate::to_i64(obj_from_bits(id_bits)) else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::SystemError,
                "module ensure expects a boxed integer module id",
            );
        };
        let Ok(id) = u32::try_from(id) else {
            return raise_exception::<_>(_py, BuiltinExc::SystemError, "module id out of range");
        };
        module_ensure(_py, id)
    })
}

pub(crate) fn module_ensure(py: &PyToken<'_>, id: u32) -> u64 {
    module_ensure_with_cache(py, id, None)
}

/// Import a runtime root by its typed identity (bedrock §13 D6, IC6): the
/// runtime never spells a module name to import it. The row is the one the
/// registry marks for `root`; `module_ensure` owns the transition and reads
/// `sys.modules` first, as `PyImport_ImportModule` does, and never consults
/// the finders. Returns an owned module, or none-bits with an exception
/// pending. A root this build did not admit still answers from `sys.modules`
/// when the program placed a module there under the root's name, as
/// `PyImport_ImportModule` reads `sys.modules` before any loader; otherwise it
/// raises `ImportError` naming the declaring entries: the compiler failed to
/// admit what the runtime needs.
pub(crate) fn ensure_root(py: &PyToken<'_>, root: RuntimeRoot) -> u64 {
    if let Some(id) = module_registry().and_then(|registry| registry.root_row(root)) {
        return module_ensure(py, id);
    }
    match module_lookup(py, root.name()) {
        Ok(Some(module)) if !is_none_bits(module) => return module,
        Ok(_) => {}
        Err(error) => return error,
    }
    let completions = RuntimeRoot::COMPLETED
        .iter()
        .filter(|module| {
            let mut steps = module.completion().iter();
            steps.any(|step| step.modules().contains(&root))
        })
        .map(|module| format!("the completion of {}", module.name()));
    let declarers: Vec<String> = root
        .declared_by()
        .iter()
        .map(|entry| (*entry).to_owned())
        .chain(completions)
        .collect();
    raise_exception::<u64>(
        py,
        BuiltinExc::ImportError,
        &format!(
            "runtime root '{}' (declared by {}) has no module in this binary",
            root.name(),
            declarers.join(", "),
        ),
    )
}

/// `ensure_root` as an owned result: `Err` carries the pending-exception
/// sentinel.
pub(crate) fn ensure_root_owned(py: &PyToken<'_>, root: RuntimeRoot) -> Result<u64, u64> {
    let bits = ensure_root(py, root);
    if exception_pending(py) {
        if !is_none_bits(bits) {
            dec_ref_bits(py, bits);
        }
        return Err(none_bits());
    }
    Ok(bits)
}

/// Satellite-crate ABI of `ensure_root`: the raw `RuntimeRoot` index.
#[cfg(any(
    feature = "molt_gpu_primitives",
    feature = "stdlib_http",
    feature = "stdlib_serial"
))]
pub(crate) fn module_ensure_root_index(py: &PyToken<'_>, index: u64) -> u64 {
    match u8::try_from(index).ok().and_then(RuntimeRoot::from_index) {
        Some(root) => ensure_root(py, root),
        None => raise_exception::<u64>(
            py,
            BuiltinExc::SystemError,
            "runtime root index out of range",
        ),
    }
}

/// Row `id`'s interned, immortal name object (D4): made once, then every
/// compiled import of the row probes the dictionary with it and allocates
/// nothing. None with an exception pending when allocation fails.
pub(crate) fn row_key_bits(py: &PyToken<'_>, id: u32) -> Option<u64> {
    let table = module_table(py)?;
    let slot = &table.initialization().keys[id as usize];
    let bits = slot.load(Ordering::Acquire);
    if bits != 0 {
        return Some(bits);
    }
    let name = module_registry()?.name_of(id);
    let pointer = crate::object::builders::alloc_interned_string(py, name.as_bytes());
    if pointer.is_null() {
        return None;
    }
    let bits = MoltObject::from_ptr(pointer).bits();
    slot.store(bits, Ordering::Release);
    Some(bits)
}

/// One owned observation of row `id`'s dictionary entry, by its interned key.
fn row_cache_lookup(
    py: &PyToken<'_>,
    id: u32,
) -> Result<crate::builtins::modules::PublicModuleCache, u64> {
    use crate::builtins::modules::PublicModuleCache;
    let Some(dictionary) = existing_module_dictionary(py) else {
        return Ok(PublicModuleCache::Missing);
    };
    let key = row_key_bits(py, id).ok_or_else(none_bits)?;
    let found = unsafe { crate::dict_get_in_place(py, crate::ptr_from_bits(dictionary), key) }
        .map_err(|()| none_bits())?;
    Ok(match found {
        Some(bits) => {
            inc_ref_bits(py, bits);
            PublicModuleCache::Present(bits)
        }
        None => PublicModuleCache::Missing,
    })
}

/// Set a Fixed row's ready word after ensure returns `bits` (IC2): only when
/// the row is done and `bits` is its dictionary entry now. The dictionary's
/// commits clear the word again on any replacement or removal (D2a). A row
/// with a writer keeps a zero word, so its imports keep the protocol.
fn publish_ready_word(py: &PyToken<'_>, registry: &'static ModuleRegistry, id: u32, bits: u64) {
    let Some(value) = std::num::NonZeroU64::new(bits) else {
        return;
    };
    if is_none_bits(bits) || !registry.is_fixed(id) {
        return;
    }
    // The block is process-global and each isolate owns its own module
    // dictionary, so a thread-isolated runtime (`MOLT_THREAD_ISOLATED`, the
    // singleton-premise authority) never sets a word: every import of such a
    // program takes the cold path into its own isolate's state.
    if runtime_state(py).policy().thread_isolated {
        return;
    }
    if registry.ready_word(id).load(Ordering::Relaxed) == Some(value) {
        return;
    }
    let Some(table) = module_table(py) else {
        return;
    };
    if table.initialization().states[id as usize].load(Ordering::Acquire)
        != ModuleLifecycleState::Ready
    {
        return;
    }
    let Some(dictionary) = existing_module_dictionary(py) else {
        return;
    };
    let dictionary = crate::ptr_from_bits(dictionary);
    // Physical lookup: no allocation and no callback, so nothing runs
    // between finding the row and publishing its word.
    let name = registry.name_of(id);
    let Some(row) =
        (unsafe { crate::object::ops::dict_physical_string_row(py, dictionary, name.as_bytes()) })
    else {
        return;
    };
    if unsafe { crate::builtins::containers::dict_entries(dictionary)[row].value } != bits {
        return;
    }
    unsafe {
        crate::builtins::namespace_slots::publish_ready_word(
            dictionary,
            registry.ready_words(),
            row,
            id,
            value,
        )
    };
}

/// Consume an already observed public-cache owner from the dynamic importer,
/// or acquire that projection once for a direct compiled import.
pub(crate) fn module_ensure_with_cache(
    _py: &PyToken<'_>,
    id: u32,
    observed: Option<crate::builtins::modules::PublicModuleCache>,
) -> u64 {
    let Some(registry) = module_registry() else {
        if let Some(crate::builtins::modules::PublicModuleCache::Present(bits)) = observed {
            dec_ref_bits(_py, bits);
        }
        return raise_exception::<_>(
            _py,
            BuiltinExc::SystemError,
            "module registry is not installed; compiled import sites require the \
             application bootstrap to call molt_module_registry_install",
        );
    };
    if id >= registry.count() {
        if let Some(crate::builtins::modules::PublicModuleCache::Present(bits)) = observed {
            dec_ref_bits(_py, bits);
        }
        return raise_exception::<_>(
            _py,
            BuiltinExc::SystemError,
            "module id outside the registry",
        );
    }
    let Some(_depth) = enter_import_recursion(_py) else {
        if let Some(crate::builtins::modules::PublicModuleCache::Present(bits)) = observed {
            dec_ref_bits(_py, bits);
        }
        return none_bits();
    };
    let result = module_ensure_inner(_py, registry, id, observed);
    if !exception_pending(_py) {
        publish_ready_word(_py, registry, id, result);
    }
    result
}

fn module_ensure_inner(
    _py: &PyToken<'_>,
    registry: &'static ModuleRegistry,
    id: u32,
    mut observed: Option<crate::builtins::modules::PublicModuleCache>,
) -> u64 {
    let row = registry.row(id);
    let Some(table) = module_table(_py) else {
        if let Some(crate::builtins::modules::PublicModuleCache::Present(bits)) = observed {
            dec_ref_bits(_py, bits);
        }
        return raise_exception::<_>(_py, BuiltinExc::SystemError, "module table unavailable");
    };
    let idx = id as usize;
    if table.initialization().states[idx].load(Ordering::Acquire) == ModuleLifecycleState::Retired {
        if let Some(crate::builtins::modules::PublicModuleCache::Present(bits)) = observed {
            dec_ref_bits(_py, bits);
        }
        return raise_exception::<_>(
            _py,
            BuiltinExc::ImportError,
            "module namespace has been retired during runtime shutdown",
        );
    }
    let self_tid = crate::concurrency::current_thread_id();
    let mut parent_ready = false;
    let mut execution = None;
    loop {
        // Normal compiled and dynamic imports observe the same dictionary.
        // Explicit loader/runpy execution uses its temporary namespace instead.
        let public = match observed.take() {
            Some(public) => public,
            None => match row_cache_lookup(_py, id) {
                Ok(public) => public,
                Err(error) => return error,
            },
        };
        match public {
            crate::builtins::modules::PublicModuleCache::Present(bits) => {
                let Some(dictionary) = module_dictionary(_py) else {
                    dec_ref_bits(_py, bits);
                    return none_bits();
                };
                return match resolve_cached_module(
                    _py,
                    ModuleKey::Row(id),
                    None,
                    dictionary,
                    bits,
                    ModuleImportPolicy::CImport,
                ) {
                    Ok(CachedModuleOutcome::Return(bits)) => bits,
                    Ok(CachedModuleOutcome::Reload) => module_ensure(_py, id),
                    Ok(CachedModuleOutcome::Missing) => unreachable!("ordinary import may reload"),
                    Err(error) => error,
                };
            }
            crate::builtins::modules::PublicModuleCache::Missing => {
                let state = table.initialization().states[idx].load(Ordering::Acquire);
                // The program starts its entry once. After its entry of
                // `sys.modules` is gone, the finders decide: only a file with
                // the name `__main__.py` on the path is found.
                if registry.is_program_entry(id) && state != ModuleLifecycleState::Uninit {
                    let name = registry.name_of(id);
                    let Some(key) = crate::dynamic_attr_name_bits(_py, name.as_bytes()) else {
                        return none_bits();
                    };
                    let bits = crate::builtins::modules::molt_module_import_attached_body(_py, key);
                    dec_ref_bits(_py, key);
                    return bits;
                }
                if !parent_ready && state != ModuleLifecycleState::Initializing {
                    if !ensure_parent_ready(_py, &row) {
                        return none_bits();
                    }
                    parent_ready = true;
                    continue;
                }
                if execution.is_none() {
                    match ModuleExecutionGuard::acquire(_py, ModuleKey::Row(id)) {
                        Ok(guard) => {
                            execution = Some(guard);
                            continue;
                        }
                        Err(failure) => {
                            return failure.into_exception(_py, ModuleKey::Row(id));
                        }
                    }
                }
                // Completed initialization metadata cannot revive an absent
                // dictionary entry; re-enter the existing initializer admission.
                if matches!(
                    state,
                    ModuleLifecycleState::Ready | ModuleLifecycleState::Replaced
                ) {
                    module_table_view_tombstone(_py, id);
                    if exception_pending(_py) {
                        return none_bits();
                    }
                    continue;
                }
                false
            }
        };
        if row.kind == RegistryKind::Alias {
            // Aliases own no init and no separate transaction: resolve the
            // target, co-publish under the alias row (design §4.3).
            let target = row.alias_target.expect("alias target validated at install");
            let bits = module_ensure(_py, target);
            if exception_pending(_py) || is_none_bits(bits) {
                return bits;
            }
            publish_alias(_py, registry, id, bits);
            return bits;
        }
        match table.initialization().states[idx].load(Ordering::Acquire) {
            ModuleLifecycleState::Ready | ModuleLifecycleState::Replaced => {
                module_table_view_tombstone(_py, id);
                continue;
            }
            ModuleLifecycleState::Initializing => {
                // Missing publication admits a fresh recursive ordinary
                // import under the already-held reentrant name lease.
                debug_assert_eq!(initializer_owner(table, idx), self_tid);
                let outer = detach_initializer(table, id);
                let result = run_init_transaction(_py, registry, table, id, row.initializer);
                restore_module_execution(_py, Some(outer));
                return result;
            }
            ModuleLifecycleState::Tombstone => {
                if !parent_ready {
                    if !ensure_parent_ready(_py, &row) {
                        return none_bits();
                    }
                    parent_ready = true;
                    // Parent code can publish/replace this child.
                    continue;
                }
                // The existing initializer owns reconstruction: source bodies
                // rerun, while extension_init applies the phase-specific rule.
                if !table.initialization().states[idx].compare_exchange(
                    ModuleLifecycleState::Tombstone,
                    ModuleLifecycleState::Initializing,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    continue;
                }
                return run_init_transaction(_py, registry, table, id, row.initializer);
            }
            ModuleLifecycleState::Uninit => {
                // Parent-first must precede the child's state transition.  If
                // the parent imports this child while building its metadata,
                // the recursive child ensure may win and publish it; our CAS
                // below then loses and re-reads the completed state.  Marking
                // the child Initializing first creates a false slot-less
                // circular import.
                if !parent_ready {
                    if !ensure_parent_ready(_py, &row) {
                        return none_bits();
                    }
                    parent_ready = true;
                    // Refresh public child state before claiming execution.
                    continue;
                }
                if !table.initialization().states[idx].compare_exchange(
                    ModuleLifecycleState::Uninit,
                    ModuleLifecycleState::Initializing,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    continue;
                }
                return run_init_transaction(_py, registry, table, id, row.initializer);
            }
            retired @ ModuleLifecycleState::Retired => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::SystemError,
                    &format!(
                        "module table state {} is not a known ModuleState",
                        retired.code()
                    ),
                );
            }
        }
    }
}

fn ensure_parent_ready(_py: &PyToken<'_>, row: &AdmittedRegistryRow) -> bool {
    let Some(parent) = row.parent else {
        return true;
    };
    // Namespace rows own no initializer. A bootstrap import of a compiled
    // child still creates its namespace parent through the public spec protocol.
    let registry = module_registry().expect("compiled parent registry");
    let parent_bits = if registry.row(parent).kind == RegistryKind::NamespaceParent {
        let Some(name) = crate::dynamic_attr_name_bits(_py, registry.name_of(parent).as_bytes())
        else {
            return false;
        };
        let bits = crate::builtins::modules::molt_module_import_attached_body(_py, name);
        dec_ref_bits(_py, name);
        bits
    } else {
        module_ensure(_py, parent)
    };
    if exception_pending(_py) {
        if !is_none_bits(parent_bits) {
            dec_ref_bits(_py, parent_bits);
        }
        return false;
    }
    dec_ref_bits(_py, parent_bits);
    true
}

/// Trace the start of an import that initializes row `id`. Both owners of a
/// fresh load call it: the registry transaction and the import through the
/// program's finders.
fn trace_initialization(py: &PyToken<'_>, registry: &ModuleRegistry, id: u32) {
    if runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_MODULE_ENSURE) {
        eprintln!(
            "module ensure init: id={id} name={} init_ptr=0x{:x} \
             pending_before={}",
            registry.name_of(id),
            registry.row(id).initializer.bits(),
            exception_pending(py)
        );
    }
}

fn run_init_transaction(
    py: &PyToken<'_>,
    registry: &'static ModuleRegistry,
    table: &'static ModuleTable,
    id: u32,
    initializer: RegistryInitializerWord,
) -> u64 {
    let _context = InitializerContext::enter(py, id, InitializerKind::Import);
    let result = run_init_transaction_body(py, registry, table, id, initializer);
    finish_import_state(py, table, id);
    if exception_pending(py) {
        dec_ref_bits(py, result);
        return none_bits();
    }
    if let Err(error) = bind_parent_attr(py, registry, table, id, result)
        .and_then(|()| lazy_import_policy(py).discard(py, registry.name_of(id)))
    {
        dec_ref_bits(py, result);
        return error;
    }
    result
}

/// One terminal owner release for compiled and spec-driven ordinary loads.
fn finish_import_state(py: &PyToken<'_>, table: &'static ModuleTable, id: u32) {
    finish_initializing_spec(py, table, id);
    let index = id as usize;
    let _ = table.initialization().states[index].compare_exchange(
        ModuleLifecycleState::Initializing,
        if exception_pending(py) {
            ModuleLifecycleState::Uninit
        } else {
            ModuleLifecycleState::Ready
        },
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    let spec = table.initialization().specs[index].swap(0, Ordering::AcqRel);
    if spec != 0 && !is_none_bits(spec) {
        molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, spec));
    }
    let namespace = table.initialization().slots[index].swap(0, Ordering::AcqRel);
    if namespace != 0 {
        molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, namespace));
    }
}

/// Record on `module` that the body of row `id` fills it.
fn set_module_body(module: u64, id: u32, entered: bool) {
    if let (Some(ptr), Some(row)) = (
        module_object(module),
        NamespaceRegistryRow::new(id as usize),
    ) {
        let body = molt_codegen_abi::ModuleBody { row, entered };
        unsafe { crate::object::layout::set_module_body(ptr, body) };
    }
}

fn module_object(module: u64) -> Option<*mut u8> {
    obj_from_bits(module)
        .as_ptr()
        .filter(|&ptr| unsafe { crate::object_type_id(ptr) } == crate::TYPE_ID_MODULE)
}

/// Name the built-in row whose body a new module waits for. False when the
/// build linked no body for `name`.
pub(crate) fn define_builtin_module(name: &str, module: u64) -> bool {
    let Some(registry) = module_registry() else {
        return false;
    };
    let id = registry
        .id_of(name)
        .map(|id| registry.execution_target_id(id))
        .filter(|&id| {
            registry.is_builtin(id)
                && registry
                    .row(id)
                    .module_flags
                    .contains(RegistryFlag::HasBody)
        });
    if let Some(id) = id {
        set_module_body(module, id, false);
    }
    id.is_some()
}

/// The built-in body that `module` waits for, which the caller now runs. None
/// for a module that `create_module` did not make, and for one whose body has
/// started, as `_imp.exec_builtin` reads `md_def` and `md_state`.
pub(crate) fn enter_builtin_body(module: u64) -> Option<&'static str> {
    let registry = module_registry()?;
    let body = unsafe { crate::object::layout::module_body(module_object(module)?) };
    let id = body.row.index()? as u32;
    if body.entered || !registry.is_builtin(id) {
        return None;
    }
    set_module_body(module, id, true);
    Some(registry.name_of(id))
}

/// The canonical extension provider and its relocated extension thunk.
pub(crate) struct CompiledExtension {
    registry: &'static ModuleRegistry,
    requested: NamespaceRegistryRow,
    provider: NamespaceRegistryRow,
}

pub(crate) fn compiled_extension(name: &str) -> Option<CompiledExtension> {
    let registry = module_registry()?;
    let requested = NamespaceRegistryRow::new(registry.id_of(name)? as usize)?;
    CompiledExtension::admit(registry, requested)
}

pub(crate) fn compiled_extension_for_row(
    requested: NamespaceRegistryRow,
) -> Option<CompiledExtension> {
    CompiledExtension::admit(module_registry()?, requested)
}

impl CompiledExtension {
    fn admit(registry: &'static ModuleRegistry, requested: NamespaceRegistryRow) -> Option<Self> {
        let id = requested.index()? as u32;
        if id >= registry.count() {
            return None;
        }
        let provider_id = registry.execution_target_id(id);
        let row = registry.row(provider_id);
        if row.kind != RegistryKind::Extension || !row.module_flags.contains(RegistryFlag::HasBody)
        {
            return None;
        }
        Some(Self {
            registry,
            requested,
            provider: NamespaceRegistryRow::new(provider_id as usize)?,
        })
    }

    fn provider_id(&self) -> u32 {
        self.provider.index().expect("admitted extension provider") as u32
    }

    pub(crate) fn is_alias(&self) -> bool {
        self.requested != self.provider
    }

    pub(crate) fn create(&self, py: &PyToken<'_>, spec: u64) -> u64 {
        if is_none_bits(spec) {
            return raise_exception::<u64>(
                py,
                BuiltinExc::TypeError,
                "static extension create_module requires its spec",
            );
        }
        let provider = self.provider_id();
        if self.is_alias() {
            // A registered alias shares the canonical extension object. It
            // never runs a second PyInit using the alias's spec.
            return module_ensure(py, provider);
        }
        dispatch_extension(py, self.registry, provider, spec, none_bits())
    }

    pub(crate) fn exec(&self, py: &PyToken<'_>, module: u64) -> u64 {
        let provider = self.provider_id();
        if self.is_alias() {
            let provider = self.registry.name_of(provider);
            let Ok(Some(existing)) = module_lookup(py, provider) else {
                if exception_pending(py) {
                    return none_bits();
                }
                return raise_exception::<u64>(
                    py,
                    BuiltinExc::ImportError,
                    "static extension alias requires its initialized provider",
                );
            };
            let same = existing == module;
            dec_ref_bits(py, existing);
            if !same {
                return raise_exception::<u64>(
                    py,
                    BuiltinExc::ImportError,
                    "static extension alias cannot execute a different module",
                );
            }
            return none_bits();
        }
        if is_none_bits(module) {
            return raise_exception::<u64>(
                py,
                BuiltinExc::TypeError,
                "static extension exec_module requires a module",
            );
        }
        let result = dispatch_extension(py, self.registry, provider, none_bits(), module);
        molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, result));
        none_bits()
    }
}

fn dispatch_extension(
    py: &PyToken<'_>,
    registry: &ModuleRegistry,
    provider: u32,
    spec: u64,
    module: u64,
) -> u64 {
    #[cfg(test)]
    if crate::tir_reference::executing_document() {
        let _baseline = crate::call::ExceptionBaselineGuard::enter_at_current_depth(py);
        let _scope = crate::concurrency::execution::CompiledScopeGuard::enter(py);
        return crate::tir_reference::module_body(py, provider, &[spec, module]);
    }
    let row = registry.row(provider);
    let Some(target) = crate::provenance::abi::function_ptr(row.initializer.bits())
        .filter(|target| !target.is_null())
    else {
        return raise_exception::<u64>(
            py,
            BuiltinExc::ImportError,
            &format!(
                "module '{}' has no valid extension initializer",
                registry.name_of(provider)
            ),
        );
    };
    // The extension row's linkage carries this ABI on both native and Wasm.
    // Wasm stores the relocated table index in the low word of init_ptr.
    let init: unsafe extern "C" fn(u64, u64, u64) -> u64 = unsafe { std::mem::transmute(target) };
    let _baseline = crate::call::ExceptionBaselineGuard::enter_at_current_depth(py);
    let _scope = crate::concurrency::execution::CompiledScopeGuard::enter(py);
    unsafe { init(py.attached_context(), spec, module) }
}

/// Sole native/WASM body invocation; callers own distinct publication roles.
fn dispatch_module_body(
    _py: &PyToken<'_>,
    _registry: &ModuleRegistry,
    id: u32,
    _initializer: RegistryInitializerWord,
) {
    // Module bodies do not have the ordinary function-entry prologue. Their
    // explicit raises may clear only their own handlers, preserving the caller
    // that catches a failed recursive import and may then use bare raise.
    let _baseline = crate::call::ExceptionBaselineGuard::enter_at_current_depth(_py);
    let name = _registry.name_of(id);
    // Named loaders execute the same admitted provider body, including
    // SourceFileLoader aliases/alternate filesystem paths. The role is a
    // catalog fact; the fixed program-entry row is a distinct direct-source
    // capability rather than an advertised named stdlib provider.
    if _registry
        .row(id)
        .module_flags
        .contains(RegistryFlag::StdlibProvider)
        && let Some(absence) = crate::builtins::platform::known_import_absence(_py, name)
    {
        crate::builtins::platform::raise_known_import_absence(_py, absence);
        return;
    }

    #[cfg(test)]
    if crate::tir_reference::executing_document() {
        let _scope = crate::concurrency::execution::CompiledScopeGuard::enter(_py);
        let result = crate::tir_reference::module_body(_py, id, &[]);
        dec_ref_bits(_py, result);
        return;
    }

    // MODULE_INIT_TABLE dispatch: MODULE_CACHE_SET publishes the dictionary
    // entry and retains a temporary initializer owner before the body runs.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(init_target) = crate::provenance::abi::function_ptr(_initializer.bits()) else {
            return raise_exception::<()>(
                _py,
                BuiltinExc::ImportError,
                &format!("module '{name}' initializer exceeds the active address space"),
            );
        };
        if init_target.is_null() {
            return raise_exception::<()>(
                _py,
                BuiltinExc::ImportError,
                &format!("module '{name}' has a null initializer"),
            );
        }
        let init: unsafe extern "C" fn(u64) -> u64 = unsafe { std::mem::transmute(init_target) };
        let _scope = crate::concurrency::execution::CompiledScopeGuard::enter(_py);
        let _ = unsafe { init(_py.attached_context()) };
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = unsafe { molt_isolate_import(_py.attached_context(), u64::from(id)) };
    }
}

/// The Uninit→Ready init transaction body.  Caller has already won the CAS
/// into `Initializing` while holding the canonical name execution lease.
fn run_init_transaction_body(
    _py: &PyToken<'_>,
    registry: &'static ModuleRegistry,
    table: &'static ModuleTable,
    id: u32,
    initializer: RegistryInitializerWord,
) -> u64 {
    let idx = id as usize;
    let name = registry.name_of(id);
    trace_initialization(_py, registry, id);
    let unwind = |_py: &PyToken<'_>| {
        let previous = table.initialization().slots[idx].swap(0, Ordering::AcqRel);
        if previous != 0 {
            // The program entry stays published after it fails, as in CPython;
            // shutdown's module retirement clears its namespace. Retracting it
            // here left its globals outside retirement, so their native owners
            // survived into class retirement (HF-12).
            if registry.is_program_entry(id) {
                dec_ref_bits(_py, previous);
                return;
            }
            if let Some(key) = crate::dynamic_attr_name_bits(_py, name.as_bytes()) {
                // This is the ordinary import-body failure boundary, matching
                // _load_unlocked's name deletion even after nested publication.
                // Extension construction rollback has separate exact custody.
                crate::builtins::modules::module_cache_remove(key, None);
                dec_ref_bits(_py, key);
            }
            dec_ref_bits(_py, previous);
        }
    };

    // An exception already in flight must propagate, never leak into a module
    // body: init bodies are check_exception-routed and entering them with a
    // pending flag corrupts publication instead of executing the body (the
    // legacy dispatch chain cleared the flag per arm; ensure propagates —
    // callers own the check between statements).
    if exception_pending(_py) {
        unwind(_py);
        return none_bits();
    }

    let row = registry.row(id);
    if !row.module_flags.contains(RegistryFlag::HasBody) {
        // Fail closed, exact CPython message so the importlib fallback ladder
        // (spec/runtime-roots imports) keeps its dynamic-path semantics; the
        // admission channel is the runtime import dispatch set (invariant I11).
        unwind(_py);
        let Some(key) = crate::dynamic_attr_name_bits(_py, name.as_bytes()) else {
            return none_bits();
        };
        let error = crate::builtins::exceptions::raise_module_not_found(
            _py,
            format!("No module named '{name}'").as_bytes(),
            key,
        );
        dec_ref_bits(_py, key);
        return error;
    }

    if row.kind == RegistryKind::Extension {
        let result = dispatch_extension(_py, registry, id, none_bits(), none_bits());
        dec_ref_bits(_py, result);
    } else {
        dispatch_module_body(_py, registry, id, initializer);
    }
    if !exception_pending(_py) {
        let module = table.initialization().slots[idx].load(Ordering::Acquire);
        set_module_body(module, id, true);
        // A failed step leaves its exception pending: the module fails as its
        // body would.
        let _ = complete_runtime_module(_py, &row, module);
    }

    if exception_pending(_py) {
        unwind(_py);
        return none_bits();
    }

    let bits = table.initialization().slots[idx].load(Ordering::Acquire);
    if bits == 0 {
        unwind(_py);
        return raise_exception::<_>(
            _py,
            BuiltinExc::ImportError,
            &format!("module '{name}' init completed without publishing a module object"),
        );
    }
    // Keep the initializer alive through final dictionary callbacks.
    let initializer = crate::builtins::exceptions::ExceptionValue::pin(_py, bits);
    let completed = (|| {
        let dictionary = module_dictionary(_py).ok_or_else(none_bits)?;
        let key = crate::dynamic_attr_name_bits(_py, name.as_bytes()).ok_or_else(none_bits)?;
        let key = crate::builtins::exceptions::ExceptionValue::adopt(_py, key);
        let spec = table.initialization().specs[idx].load(Ordering::Acquire);
        let name = if spec == 0 || is_none_bits(spec) {
            PublicationName::Key(key.bits())
        } else {
            PublicationName::Spec(spec)
        };
        complete_publication(_py, dictionary, name)
    })();
    let published = table.initialization().slots[idx].swap(0, Ordering::AcqRel);
    if published != 0 {
        dec_ref_bits(_py, published);
    }
    drop(initializer);
    match completed {
        Ok(bits) | Err(bits) => bits,
    }
}

/// Run the steps the ABI declares for `row` once its body has completed
/// (`runtime_module_completion`). CPython does this work in C at startup.
/// Both owners of a fresh load call it: the registry transaction and the
/// import through the program's finders. `Err` carries the pending exception.
fn complete_runtime_module(
    py: &PyToken<'_>,
    row: &AdmittedRegistryRow,
    module: u64,
) -> Result<(), u64> {
    use crate::builtins::exceptions::ExceptionValue;
    let Some(root) = row.runtime_root.and_then(RuntimeRoot::from_index) else {
        return Ok(());
    };
    for step in root.completion() {
        match *step {
            CompletionStep::Load(target) => {
                drop(ExceptionValue::adopt(py, ensure_root_owned(py, target)?));
            }
            CompletionStep::Call {
                function,
                arguments,
            } => {
                let arguments = arguments
                    .iter()
                    .map(|&argument| {
                        ensure_root_owned(py, argument).map(|bits| ExceptionValue::adopt(py, bits))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let bits: Vec<_> = arguments.iter().map(|argument| argument.bits()).collect();
                let function = crate::lookup_attribute(py, module, function.bits(py))
                    .into_result()
                    .map_err(|()| none_bits())?;
                let Some(function) = function else {
                    return Err(raise_exception::<_>(
                        py,
                        BuiltinExc::AttributeError,
                        &format!("module '{}' has no completion function", root.name()),
                    ));
                };
                let function = ExceptionValue::adopt(py, function);
                let result = unsafe {
                    crate::call::bind::call_bind_borrowed(
                        py,
                        function.bits(),
                        None,
                        &bits,
                        &[],
                        &[],
                    )
                };
                drop(ExceptionValue::adopt(py, result));
            }
            CompletionStep::Store { name, into } => {
                let target = ExceptionValue::adopt(py, ensure_root_owned(py, into)?);
                let _ = crate::builtins::modules::module_set_attr(
                    py,
                    target.bits(),
                    name.bits(py),
                    module,
                );
            }
        }
        if exception_pending(py) {
            return Err(none_bits());
        }
    }
    if let Some((slot, warned)) = completed_slots(py, root)
        && slot.load(Ordering::Acquire) == 0
        && let Some(module) = obj_from_bits(module).as_ptr()
        && unsafe { crate::object_type_id(module) } == crate::TYPE_ID_MODULE
    {
        let globals = unsafe { crate::module_dict_bits(module) };
        inc_ref_bits(py, globals);
        slot.store(globals, Ordering::Release);
        let registry = ExceptionValue::adopt(py, warned.swap(0, Ordering::AcqRel));
        if let (true, Some(globals)) = (registry.bits() != 0, obj_from_bits(globals).as_ptr()) {
            let key = NameId::DunderWarningregistry.bits(py);
            if key == 0 || !unsafe { crate::dict_set_in_place(py, globals, key, registry.bits()) } {
                return Err(none_bits());
            }
        }
    }
    Ok(())
}

/// The slots of a module of `RuntimeRoot::COMPLETED`: its globals, and its
/// warning registry before it has them.
fn completed_slots<'a>(
    py: &'a PyToken<'_>,
    root: RuntimeRoot,
) -> Option<(&'a AtomicU64, &'a AtomicU64)> {
    let index = RuntimeRoot::COMPLETED
        .iter()
        .position(|completed| *completed == root)?;
    let initialization = module_table(py)?.initialization();
    Some((
        &initialization.completed[index],
        &initialization.warned[index],
    ))
}

/// The warning registry (borrowed) of a pinned module that has not completed,
/// made on the first use. None: no table, or an exception is pending.
pub(crate) fn early_warning_registry(py: &PyToken<'_>, root: RuntimeRoot) -> Option<u64> {
    let (_, warned) = completed_slots(py, root)?;
    let bits = crate::init_atomic_bits(py, warned, || {
        let ptr = crate::alloc_dict_with_pairs(py, &[]);
        if ptr.is_null() {
            0
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    });
    (bits != 0).then_some(bits)
}

/// The defining globals (borrowed) of a pinned module that has completed.
/// The runtime reads them where CPython's `_bootstrap` reads its own global
/// `_bootstrap_external`: a later replacement in `sys.modules` is not seen.
pub(crate) fn completed_globals(py: &PyToken<'_>, root: RuntimeRoot) -> Option<u64> {
    completed_slots(py, root)
        .map(|(slot, _)| slot.load(Ordering::Acquire))
        .filter(|globals| *globals != 0)
}

/// One global (owned) of a completed module, or CPython's NameError.
pub(crate) fn completed_global(py: &PyToken<'_>, globals: u64, name: NameId) -> Option<u64> {
    let key = name.owned_bits(py)?;
    let ptr = obj_from_bits(globals).as_ptr()?;
    let result = unsafe { crate::dict_get_in_place(py, ptr, key) };
    dec_ref_bits(py, key);
    if exception_pending(py) {
        return None;
    }
    let Some(result) = result.ok()? else {
        let _ = crate::builtins::exceptions::raise_name_error::<u64>(py, name.as_str());
        return None;
    };
    inc_ref_bits(py, result);
    Some(result)
}

/// Fresh-load completion owns the one observable parent-attribute publication.
fn bind_parent_attr(
    _py: &PyToken<'_>,
    registry: &'static ModuleRegistry,
    _table: &'static ModuleTable,
    id: u32,
    bits: u64,
) -> Result<(), u64> {
    let row = registry.row(id);
    let Some(parent) = row.parent else {
        return Ok(());
    };
    let Some(parent_bits) = module_lookup(_py, registry.name_of(parent))? else {
        return Ok(());
    };
    let _parent_owner = obj_from_bits(parent_bits)
        .as_ptr()
        .map(|__ptr| crate::PtrDropGuard::new(_py, __ptr));
    let name = registry.name_of(id);
    let leaf = name.rsplit('.').next().unwrap_or(name);
    crate::builtins::modules::publish_import_child(
        _py,
        parent_bits,
        registry.name_of(parent),
        leaf,
        bits,
    )
}

/// Alias co-publication inside the target's resolution (design §4.3): the
/// alias name is published in the one dictionary, with no completed slot owner.
fn publish_alias(_py: &PyToken<'_>, registry: &'static ModuleRegistry, id: u32, bits: u64) {
    let Some(table) = module_table(_py) else {
        return;
    };
    let idx = id as usize;
    if matches!(
        table.initialization().states[idx].load(Ordering::Acquire),
        ModuleLifecycleState::Ready | ModuleLifecycleState::Retired
    ) {
        return;
    }
    let name = registry.name_of(id);
    let Some(dictionary) = module_dictionary(_py) else {
        return;
    };
    let Some(key) = crate::dynamic_attr_name_bits(_py, name.as_bytes()) else {
        return;
    };
    let retired = unsafe {
        crate::object::ops::dict_set_deferred(_py, crate::ptr_from_bits(dictionary), key, bits)
    };
    dec_ref_bits(_py, key);
    if let Ok(retired) = retired {
        table.initialization().states[idx].store(ModuleLifecycleState::Ready, Ordering::Release);
        drop(retired);
    }
}

// ─── Dynamic dispatch entry (name resolution is cold; both targets execute
//     through the ModuleId table) ───────────────────────────────────────────

/// Isolate callers share the same typed resolution and cache projection as
/// public dynamic imports. This ABI retains its non-raising miss sentinel.
pub(crate) fn isolate_import_dispatch(py: &PyToken<'_>, name: &str) -> u64 {
    let Some(key) = crate::dynamic_attr_name_bits(py, name.as_bytes()) else {
        return none_bits();
    };
    let result = crate::builtins::modules::module_import_attempt(key);
    dec_ref_bits(py, key);
    match result {
        Ok(crate::builtins::modules::ModuleImportOutcome::Imported(bits)) => bits,
        Ok(crate::builtins::modules::ModuleImportOutcome::Missing { .. }) => none_bits(),
        Err(error) => error,
    }
}

// ─── Gate G4: the ensure state machine, driven transition by transition ─────

#[cfg(test)]
#[path = "module_table/catalog_tests.rs"]
mod catalog_tests;

#[cfg(test)]
#[path = "module_table/tests.rs"]
pub(crate) mod tests;

include!("../attached_exports_generated/builtins/module_table.rs");
