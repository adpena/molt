//! Resident execution discovery stages, using the hosted filesystem resolver.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::marker::PhantomData;
mod diagnostic;
mod fragments;
pub(super) mod image;
mod request;
pub(in crate::backend_process::owner_scans) use fragments::{EntryRevision, FragmentInput};
mod namespace;
mod native_support;
mod qualified;
mod text_bodies;
use molt_discovery::closed_world::transfer::{SourceOrigin, UnitEntry};
use molt_discovery::namespace_graph::ImportRedirects;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::{
    CatalogAction, CodegenRefusal, LoweringPlan, LoweringStage, MappingWrite, ModuleId,
    ProgramCatalog, ProgramLeafKind, ProgramProviderReads, ProgramSource, ProviderSequence,
    SettledProgram, SolveEvent, SourceAdmission, SourceIdentity, TextId, import_ancestors,
};
use molt_discovery::filesystem::{
    FileEntry, FilesystemProvider, FilesystemResolver, LookupError, ModuleEntry, ModuleName,
    PlannedSearch, ProviderCheck, ProviderLookups, ProviderPathKind, RootOwner, SearchExtent,
    SearchPlan, SearchRoot,
};
use molt_ir::content_digest::{CompilationCacheKey, bytes_to_lower_hex};
use molt_ir::deterministic_hash::HashSet;
use molt_passes::tir::pass_delta::{CompilerEvent, CompilerStage, Unit, WorkResult};
use molt_python_codec::source_encoding::SourceDecodeError;
use molt_source_capture::SourceCapture;
use molt_source_capture::host::{self, Host, HostFault, Kind};

use crate::backend_process::stdlib_members_generated::{Member, inventory};
use crate::backend_process::syntax_facts::CapturedSource;
use diagnostic::refused_row;
pub(super) use diagnostic::{SourceDiagnostic, SyntaxDiagnostic, SyntaxErrorArgs, SyntaxErrorKind};
use diagnostic::{encoding_refusal, parser_refusal};
use text_bodies::ProgramTextSources;

use super::{
    Input, OwnerSession, ProgramBinding, ProgramSourceRefusal, SourceAnalysis, SourceInputError,
    SourceRevisions, SourceView, builtin_bindings, reached_bodies, source_key, wire,
};

/// The provider reads and byte observations that gave the settled program
/// its imports. Keep this staged until the build-input owner admits them.
pub(super) struct DiscoveredSources {
    support_captures: Option<Arc<[SourceCapture]>>,
    // A graph admitted by the wire owner is valid only under its complete
    // selection policy and target. Direct discovery has no wire generation.
    request: Option<(Box<wire::ProgramFilesystemInputs>, Option<String>)>,
    program: Arc<SettledProgram>,
    // Share immutable observations with the admitted source generations.
    // A declined or concurrent request cannot consume another edit's rows.
    sequence: ProviderSequence,
    redirects: ImportRedirects,
    mapping_writes: BTreeSet<MappingWrite>,
    /// The string-set premises the program voids (`ReachedWrites::voided`).
    voided_premises: BTreeSet<molt_discovery::string_set::SetPremises>,
    lowering: Option<Arc<LoweringPlan>>,
    sources: BTreeMap<String, AdmittedSource>,
    texts: ProgramTextSources,
    refused: BTreeMap<String, RefusedProvider>,
    namespaces: BTreeMap<String, (ModuleId, Vec<PathBuf>)>,
    native_artifacts: BTreeMap<String, (ModuleId, NativeBody)>,
    support_roots: BTreeMap<SupportRole, BTreeSet<ModuleId>>,
    resolved: BTreeMap<Box<str>, ProviderSelection>,
    sdk_root: Option<PathBuf>,
    stdlib_source_root: Option<PathBuf>,
    cwd: PathBuf,
    target: TargetMinor,
    diagnostic_authority: [u8; 32],
    search: SearchPlan,
    entry_names: Vec<String>,
    entry_modules: Vec<(ModuleName, ModuleEntry)>,
    entry_files: Vec<(PathBuf, FileEntry)>,
    context: String,
    next_slot: usize,
    #[cfg(test)]
    settling_passes: usize,
    #[cfg(test)]
    lowering_plans: usize,
}

impl DiscoveredSources {
    pub(super) fn source_for_lowering(
        &self,
        module: &str,
        input: &wire::SyntaxFactsSource,
        target: TargetMinor,
    ) -> Result<super::super::LoweringSource, String> {
        let selected = self
            .sources
            .get(module)
            .ok_or_else(|| format!("body request names an unadmitted module: {module}"))?;
        if target != self.target
            || selected.input.key != input.key
            || input.text.is_some()
            || !self
                .lowering
                .as_ref()
                .is_some_and(|plan| plan.dependencies.contains_key(&selected.input.id))
            || input
                .path
                .as_deref()
                .is_some_and(|path| selected.capture.path() != Path::new(path))
            || input.package.as_deref() != selected.package()
            || input.support_roots != selected.view.support_roots
        {
            return Err(format!(
                "body request does not match held source for {module}"
            ));
        }
        Ok(super::super::LoweringSource {
            products: Arc::clone(&selected.input.products),
            source: selected.input.source.clone(),
            namespace: selected.input.namespace.clone(),
            parsed: false,
            pinned_classes: Arc::clone(&selected.pinned_classes),
        })
    }

    pub(super) fn source_constants(&self, next: &mut usize) -> Vec<molt_ir::OpIR> {
        let plan = self.lowering.as_ref().expect("held lowering plan");
        let mut ops = Vec::new();
        for source in self.sources.values() {
            if plan.dependencies.contains_key(&source.input.id) {
                molt_backend::source_bodies::emit_tuple_constants(
                    &source.input.source,
                    source.input.name(),
                    next,
                    &mut ops,
                );
            }
        }
        ops
    }

    /// Project the held graph for the caller: one wire slot per module, in
    /// name order, with locations against the request's root table.
    fn selection(
        &self,
        roots: &RootTable,
        selectors: &[wire::ProgramEntrySelector],
        lookups: ProviderLookups,
    ) -> Result<wire::ProgramFilesystemResult, String> {
        let plan = self
            .lowering
            .as_deref()
            .ok_or("filesystem revision did not settle a lowering plan")?;
        let mut rows = BTreeMap::new();
        for source in self
            .sources
            .values()
            .filter(|source| plan.dependencies.contains_key(&source.input.id))
        {
            let mut row = roots.source_location(source.capture.path(), source.input.package)?;
            row.raw_sha256 = Some(source.capture.sha256().to_vec());
            row.syntax_sha256 = Some(hex_digest(&source.input.key)?.to_vec());
            row.premise = Some(namespace::wire_premise(
                &source.input.premise,
                self.program.demand().receivers.get(&source.input.id),
            ));
            rows.insert(source.input.name(), row);
        }
        for (name, (_, portions)) in &self.namespaces {
            rows.insert(name.as_str(), roots.namespace_location(portions)?);
        }
        for (name, (_, body)) in &self.native_artifacts {
            rows.insert(name.as_str(), body.location());
        }
        for (name, provider) in &self.refused {
            let (diagnostic, codegen_refusal) = match provider.diagnostic.as_ref() {
                SourceDiagnostic::Syntax(error) => (Some(error.into()), None),
                SourceDiagnostic::Codegen(error) => (None, Some(error.into())),
                SourceDiagnostic::Parser(error) => (None, Some(error.clone())),
            };
            rows.insert(
                name.as_str(),
                wire::ProgramFilesystemModule {
                    diagnostic,
                    codegen_refusal,
                    kind: wire::ProgramModuleKind::Source,
                    location: Some(roots.locate(provider.capture.path())?),
                    raw_sha256: Some(provider.capture.sha256().to_vec()),
                    syntax_sha256: None,
                    portions: Vec::new(),
                    premise: None,
                    provider: Some(wire::ProgramProviderKind::RefusedSource),
                },
            );
        }
        let slot = |name: &str| -> Result<u32, String> {
            rows.keys()
                .position(|row| *row == name)
                .and_then(|index| u32::try_from(index).ok())
                .ok_or_else(|| format!("entry {name} has no module row"))
        };
        if selectors.len() != self.entry_names.len() {
            return Err("filesystem entries do not match their selectors".into());
        }
        let entries = selectors
            .iter()
            .zip(&self.entry_names)
            .map(|(selector, name)| {
                // CPython puts the script's directory first on sys.path for a
                // file, and the working directory for a module.
                let first = match selector.kind {
                    wire::ProgramEntrySelectorKind::File => self
                        .sources
                        .get(name)
                        .and_then(|source| source.capture.path().parent())
                        .map(Path::to_path_buf),
                    wire::ProgramEntrySelectorKind::Module => {
                        let cwd = host::physical(&self.cwd).required(&self.cwd);
                        Some(cwd.map_err(|fault| fault.to_string())?)
                    }
                    wire::ProgramEntrySelectorKind::Provider => {
                        return Err("a provider lookup cannot publish an entry".into());
                    }
                };
                Ok(wire::ProgramEntryResolution {
                    module: Some(slot(name)?),
                    path_root: first.and_then(|directory| roots.index_of(&directory)),
                    refusal: None,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(wire::ProgramFilesystemResult {
            lookups: lookups
                .into_paths()
                .map(|(path, check, kind)| {
                    Ok(wire::ProgramProviderLookup {
                        exact: check == ProviderCheck::Entry,
                        path: path
                            .into_os_string()
                            .into_string()
                            .map_err(|_| "non-UTF-8 provider path")?,
                        kind: match kind {
                            ProviderPathKind::Unlisted => wire::ProgramLookupKind::Unlisted,
                            ProviderPathKind::Absent => wire::ProgramLookupKind::Absent,
                            ProviderPathKind::Directory => wire::ProgramLookupKind::Directory,
                            ProviderPathKind::File => wire::ProgramLookupKind::File,
                        },
                    })
                })
                .collect::<Result<_, String>>()?,
            rejected_entry: None,
            undiagnosed: Vec::new(),
            module_names: rows.keys().map(|name| (*name).to_owned()).collect(),
            modules: rows.into_values().collect(),
            import_redirects: namespace::wire_redirects(&self.redirects),
            entries,
            refusals: Vec::new(),
        })
    }

    /// Fence this generation's sources and providers before publication, for
    /// cold and edited builds alike. A previous build record only proves a
    /// reusable input and cannot validate a changed source as current.
    pub(super) fn validate(&self) -> Result<(), String> {
        self.validate_with(None)
    }

    fn validated_lookups(&self) -> Result<ProviderLookups, String> {
        let lookups = ProviderLookups::default();
        self.validate_with(Some(&lookups))?;
        Ok(lookups)
    }

    fn validate_with(&self, lookups: Option<&ProviderLookups>) -> Result<(), String> {
        Observed {
            support_captures: self.support_captures.as_deref().unwrap_or_default(),
            cwd: &self.cwd,
            target: self.target,
            search: &self.search,
            stdlib_source_root: self.stdlib_source_root.as_deref(),
            sdk_root: self.sdk_root.as_deref(),
            entry_modules: &self.entry_modules,
            entry_files: &self.entry_files,
            sources: &self.sources,
            refused: &self.refused,
            namespaces: &self.namespaces,
            resolved: &self.resolved,
        }
        .validate_with(lookups)
    }
}

/// Shared publication fence. No copied source table or second provider authority.
struct Observed<'a, I> {
    support_captures: &'a [SourceCapture],
    cwd: &'a Path,
    target: TargetMinor,
    search: &'a SearchPlan,
    stdlib_source_root: Option<&'a Path>,
    sdk_root: Option<&'a Path>,
    entry_modules: &'a [(ModuleName, ModuleEntry)],
    entry_files: &'a [(PathBuf, FileEntry)],
    sources: &'a BTreeMap<String, AdmittedSource<I>>,
    refused: &'a BTreeMap<String, RefusedProvider>,
    namespaces: &'a BTreeMap<String, (ModuleId, Vec<PathBuf>)>,
    resolved: &'a BTreeMap<Box<str>, ProviderSelection>,
}

impl<I: SourceDemand> Observed<'_, I> {
    fn validate_with(&self, lookups: Option<&ProviderLookups>) -> Result<(), String> {
        self.validate_providers(lookups)?;
        if let Some(root) = self.sdk_root {
            for (_, portions) in self.namespaces.values() {
                for path in portions.iter().filter(|path| path.starts_with(root)) {
                    validate_sdk_directory(root, path)?;
                }
            }
        }
        for source in self
            .sources
            .values()
            .map(|source| source.capture.as_ref())
            .chain(
                self.refused
                    .values()
                    .map(|provider| provider.capture.as_ref()),
            )
            .chain(self.support_captures)
        {
            if !source.is_current() {
                return Err(format!(
                    "source changed during build: {}",
                    source.path().display()
                ));
            }
        }
        Ok(())
    }

    fn validate_providers(&self, lookups: Option<&ProviderLookups>) -> Result<(), String> {
        let mut fresh =
            FilesystemResolver::new(self.cwd, self.target).map_err(|error| error.to_string())?;
        let search = fresh.search_plan(self.search).observing(lookups);
        validate_module_entries(&search, self.entry_modules)?;
        for (selector, admitted) in self.entry_files {
            validate_file_entry(
                self.search,
                self.cwd,
                self.stdlib_source_root,
                selector,
                admitted,
                lookups,
            )?;
        }
        for (name, before) in self.resolved {
            if matches!(
                before,
                ProviderSelection::Catalog(
                    SourceAdmission::RuntimeOnly
                        | SourceAdmission::PolicyExcluded
                        | SourceAdmission::Leaf(_, ProgramLeafKind::NativeArtifact)
                )
            ) {
                continue; // Their authority is already admitted as a build input.
            }
            let now = search.resolve(name).map_err(|error| error.to_string())?;
            let same = match (before, now) {
                (
                    ProviderSelection::Catalog(SourceAdmission::ObservedAbsent),
                    FilesystemProvider::Absent,
                ) => true,
                (ProviderSelection::Extension(before), FilesystemProvider::Extension(now)) => {
                    *before == now
                }
                (
                    ProviderSelection::ExcludedSource {
                        file: selected,
                        is_package: was_package,
                        ..
                    },
                    FilesystemProvider::Source {
                        file, is_package, ..
                    },
                ) => *selected == file && *was_package == is_package,
                (
                    ProviderSelection::Catalog(SourceAdmission::Leaf(
                        _,
                        ProgramLeafKind::Namespace,
                    )),
                    FilesystemProvider::Namespace(roots),
                ) => self
                    .namespaces
                    .get(name.as_ref())
                    .is_some_and(|(_, before)| {
                        before.iter().eq(roots.iter().map(|root| &root.path))
                    }),
                (
                    ProviderSelection::Catalog(SourceAdmission::Leaf(
                        _,
                        ProgramLeafKind::RefusedSource,
                    )),
                    FilesystemProvider::Source {
                        file, is_package, ..
                    },
                ) => self.refused.get(name.as_ref()).is_some_and(|provider| {
                    provider.is_package == is_package && provider.capture.path() == file
                }),
                (
                    ProviderSelection::Catalog(SourceAdmission::Admitted(_)),
                    FilesystemProvider::Source {
                        file, is_package, ..
                    },
                ) => self.sources.get(name.as_ref()).is_some_and(|source| {
                    source.input.facts().package == is_package && source.capture.path() == file
                }),
                _ => false,
            };
            if !same {
                return Err(format!("filesystem provider changed during build: {name}"));
            }
        }
        Ok(())
    }
}

fn validate_file_entry(
    search: &SearchPlan,
    cwd: &Path,
    stdlib_root: Option<&Path>,
    selector: &Path,
    admitted: &FileEntry,
    lookups: Option<&ProviderLookups>,
) -> Result<(), String> {
    let current = search
        .file_entry(cwd, selector, stdlib_root, lookups)
        .map_err(|error| error.to_string())?;
    if current != *admitted {
        return Err(format!(
            "entry file changed during build: {}",
            selector.display()
        ));
    }
    Ok(())
}

fn validate_module_entries(
    search: &PlannedSearch<'_>,
    entries: &[(ModuleName, ModuleEntry)],
) -> Result<(), String> {
    for (request, admitted) in entries {
        let current = search
            .module_entry(request)
            .map_err(|error| error.to_string())?;
        if current.as_ref() != Some(admitted) {
            return Err(format!("entry module changed during build: {request}"));
        }
    }
    Ok(())
}

/// The selected consumer determines the product of admission. An image
/// holds executable sources for its solver. Only a graph can acquire or
/// publish a revision with declarations, callbacks and namespace proofs.
struct AdmissionFacts<'a> {
    id: ModuleId,
    package: bool,
    analysis: &'a SourceAnalysis,
}

trait SourceDemand: Sized {
    const SETTLE_GRAPH: bool;

    fn facts(&self) -> AdmissionFacts<'_>;

    fn source(&self) -> &ProgramSource;

    fn reuse(
        revisions: &mut SourceRevisions,
        view: SourceView,
        binding: ProgramBinding<'_>,
        prior: &Input,
    ) -> Arc<Self>;

    fn acquire(
        revisions: &mut SourceRevisions,
        view: SourceView,
        binding: ProgramBinding<'_>,
        id: ModuleId,
        captured: &CapturedSource,
    ) -> Result<Arc<Self>, SourceInputError>;
}

impl SourceDemand for Input {
    const SETTLE_GRAPH: bool = true;

    fn facts(&self) -> AdmissionFacts<'_> {
        AdmissionFacts {
            id: self.id,
            package: self.package,
            analysis: &self.analysis,
        }
    }

    fn source(&self) -> &ProgramSource {
        &self.source
    }

    fn reuse(
        revisions: &mut SourceRevisions,
        view: SourceView,
        binding: ProgramBinding<'_>,
        prior: &Input,
    ) -> Arc<Self> {
        let target = view.target;
        let revision = revisions
            .slots
            .entry(view)
            .or_insert_with(|| super::SourceRevision {
                products: Arc::clone(&prior.products),
                digest: prior.key.clone(),
                source: Arc::clone(&prior.source),
                namespaces: [(
                    binding.package.map(str::to_owned),
                    Arc::clone(&prior.namespace),
                )]
                .into_iter()
                .collect(),
            });
        OwnerSession::bind_program_input(binding, target, prior.id, revision)
    }

    fn acquire(
        revisions: &mut SourceRevisions,
        view: SourceView,
        binding: ProgramBinding<'_>,
        id: ModuleId,
        captured: &CapturedSource,
    ) -> Result<Arc<Self>, SourceInputError> {
        let target = view.target;
        let (revision, _) = revisions
            .acquire_with(view, &captured.syntax_key, || {
                Some(captured.text.as_str().into())
            })
            .map_err(SourceInputError::Refused)?
            .ok_or_else(|| {
                format!(
                    "source snapshot unavailable: {}",
                    binding.identity.module().unwrap_or("<string>")
                )
            })?;
        Ok(OwnerSession::bind_program_input(
            binding, target, id, revision,
        ))
    }
}

struct AdmittedSource<I = Input> {
    input: Arc<I>,
    capture: Arc<SourceCapture>,
    view: SourceAcquisition,
    codec_authority: Option<[u8; 32]>,
    /// As [`CapturedSource::text_is_bytes`].
    text_is_bytes: bool,
    /// The class statements of a pinned Lib member whose class the runtime owns.
    pinned_classes: super::super::PinnedClasses,
}

impl AdmittedSource {
    fn package(&self) -> Option<&str> {
        if self.input.package {
            Some(self.input.name())
        } else {
            self.input
                .name()
                .rsplit_once('.')
                .map(|(package, _)| package)
        }
    }

    fn body_source(&self) -> wire::SyntaxFactsSource {
        wire::SyntaxFactsSource {
            key: self.input.key.clone(),
            path: Some(
                self.capture
                    .path()
                    .to_str()
                    .expect("UTF-8 path checked at admission")
                    .to_owned(),
            ),
            text: None,
            package: self.package().map(str::to_owned),
            support_roots: self.view.support_roots.clone(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SourceAcquisition {
    logical_filename: Option<PathBuf>,
    support_roots: Vec<String>,
}

#[derive(Clone)]
struct RefusedProvider {
    id: ModuleId,
    owner: RootOwner,
    is_package: bool,
    capture: Arc<SourceCapture>,
    view: SourceAcquisition,
    diagnostic: Arc<SourceDiagnostic>,
}

/// The driver assesses the held physical generation. Local decode and
/// parse failures remain here to enforce which answers are admissible.
#[derive(Clone)]
pub(super) enum SourceAssessment {
    Refused(SyntaxDiagnostic),
    /// Text decoded from the held bytes by the selected codec authority.
    Decoded(String),
}

/// Where the files of the toolchain are on this host.
#[derive(Clone, Copy)]
struct ToolchainPaths<'a> {
    stdlib: Option<&'a Path>,
    upstream: Option<&'a Path>,
    /// The name of the package that has the SDK.
    package: Option<&'a str>,
}

impl ToolchainPaths<'_> {
    /// The path that the code of a toolchain module reports, on each host:
    /// `docs/spec/areas/core/0025_REPRODUCIBLE_AND_DETERMINISTIC_MODE.md`, 2.3.
    /// A module of the program has none and reports the file that it is from.
    fn logical(&self, path: &Path) -> Option<PathBuf> {
        let below = |root: Option<&Path>| path.strip_prefix(root?).ok();
        let (place, relative) =
            if let Some(relative) = below(self.upstream).or_else(|| below(self.stdlib)) {
                ("/__molt__/stdlib", relative)
            } else {
                let package = self.stdlib?.parent()?;
                if package.file_name()?.to_str() != self.package {
                    return None;
                }
                ("/__molt__", path.strip_prefix(package).ok()?)
            };
        // The path has one spelling, whatever the separator of the host is.
        let mut logical = place.to_owned();
        for part in relative {
            logical.push('/');
            logical.push_str(part.to_str()?);
        }
        Some(logical.into())
    }
}

/// Why a name has no provider. Each variant says what failed, so a reader can
/// tell a refusal of the program from a fault of the build.
#[derive(Debug)]
enum ProviderFailure {
    /// The search for the name.
    Lookup { name: String, error: LookupError },
    /// An image cannot hold the native artifact that the module supports.
    NativeSupport,
    /// The path of the file that the search found is not text.
    PathNotText(PathBuf),
    /// The toolchain promises a source of the name, and this place has none.
    Missing(PathBuf),
    /// What the search found cannot be read, or it is not what was admitted.
    Unread { owner: RootOwner, error: String },
    /// The admission broke a rule of its own.
    Rule(String),
}

impl std::fmt::Display for ProviderFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lookup { name, error } => write!(f, "filesystem provider {name}: {error}"),
            Self::PathNotText(path) => write!(f, "non-UTF-8 source path {}", path.display()),
            Self::Missing(path) => write!(f, "no source at {}", path.display()),
            Self::NativeSupport => f.write_str("an image does not support a native support source"),
            Self::Unread { error, .. } | Self::Rule(error) => f.write_str(error),
        }
    }
}

impl From<ProviderFailure> for String {
    fn from(failure: ProviderFailure) -> Self {
        failure.to_string()
    }
}

/// Policy for a selected file. The resolver owns its identity, package
/// status, physical path and resolver generation.
pub(super) struct SourceBinding {
    logical_filename: Option<PathBuf>,
    support_roots: Vec<String>,
    /// The digest a native artifact's manifest pins for this file.
    pinned: Option<[u8; 32]>,
    analysis: SourceAnalysis,
}

/// File entries can have a non-importable execution name.
struct SelectedSource {
    name: String,
    path: PathBuf,
    owner: RootOwner,
    is_package: bool,
}

/// Borrow the SDK's already admitted member digests for the whole revision.
/// A provider's execution policy cannot admit an unlisted SDK source.
#[derive(Clone, Copy)]
pub(super) enum SdkSources<'a> {
    Checkout(Option<&'a Path>),
    Installed {
        root: &'a Path,
        members: &'a BTreeMap<PathBuf, [u8; 32]>,
    },
}

impl SdkSources<'_> {
    fn root(&self) -> Option<&Path> {
        match self {
            Self::Checkout(_) => None,
            Self::Installed { root, .. } => Some(root),
        }
    }

    fn source_root(&self) -> Option<&Path> {
        match self {
            Self::Checkout(root) => *root,
            Self::Installed { root, .. } => Some(root),
        }
    }

    fn expected_digest(&self, path: &Path) -> Result<Option<&[u8; 32]>, String> {
        let Self::Installed { root, members } = self else {
            return Ok(None);
        };
        let Ok(member) = path.strip_prefix(root) else {
            return Ok(None);
        };
        members
            .get(member)
            .map(Some)
            .ok_or_else(|| format!("unlisted SDK source: {}", path.display()))
    }

    /// The file that the manifest promises for a module, if it is not there. An
    /// alias can place the module. The build can withhold a file that is there.
    fn lost(&self, name: &str, alias: Option<PathBuf>) -> Result<Option<PathBuf>, HostFault> {
        let Self::Installed { root, members } = self else {
            return Ok(None);
        };
        let module = match &alias {
            Some(place) => match place.strip_prefix(root) {
                Ok(member) => member.to_owned(),
                // The alias is not of the SDK, so no manifest promises it.
                Err(_) => return Ok(None),
            },
            None => PathBuf::from_iter(name.split('.')),
        };
        for file in [module.with_extension("py"), module.join("__init__.py")] {
            if members.contains_key(&file) {
                let file = root.join(file);
                if host::kind(&file).found()? != Some(Kind::File) {
                    return Ok(Some(file));
                }
            }
        }
        Ok(None)
    }

    fn admit_namespace(&self, path: &Path) -> Result<(), String> {
        if let Self::Installed { root, members } = self
            && let Ok(member) = path.strip_prefix(root)
        {
            let listed = members
                .range(member.to_path_buf()..)
                .next()
                .is_some_and(|(file, _)| file != member && file.starts_with(member));
            if !listed {
                return Err(format!("unlisted SDK namespace: {}", path.display()));
            }
            validate_sdk_directory(root, path)?;
        }
        Ok(())
    }
}

fn validate_sdk_directory(root: &Path, path: &Path) -> Result<(), String> {
    SourceCapture::rooted_directory(root, path)
        .map_err(|error| format!("cannot capture SDK namespace {}: {error}", path.display()))
}

fn verify_source_digest(
    capture: &SourceCapture,
    expected: Option<&[u8; 32]>,
) -> Result<(), String> {
    if expected.is_some_and(|expected| expected != capture.sha256()) {
        return Err(format!(
            "SDK source differs from its manifest: {}",
            capture.path().display()
        ));
    }
    Ok(())
}

/// The body behind a native module's name. Its digest is the module's
/// identity between two revisions of one program.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NativeBody {
    /// An admitted package artifact.
    Artifact([u8; 32]),
    /// Every candidate was refused. The name is still owned: the driver fails
    /// the build if the program reaches it.
    Refused,
    /// A standard library module that the runtime build compiles from the
    /// target release's own C text. The digest names that text.
    PinnedC([u8; 32]),
}

impl NativeBody {
    /// The digest of an admitted artifact, which can have Python support.
    fn artifact(&self) -> Option<&[u8; 32]> {
        match self {
            Self::Artifact(digest) => Some(digest),
            Self::Refused | Self::PinnedC(_) => None,
        }
    }

    fn location(self) -> wire::ProgramFilesystemModule {
        let (digest, provider) = match self {
            Self::Artifact(digest) => (Some(digest), wire::ProgramProviderKind::NativeArtifact),
            Self::Refused => (None, wire::ProgramProviderKind::RefusedNativeArtifact),
            Self::PinnedC(digest) => (Some(digest), wire::ProgramProviderKind::PinnedC),
        };
        wire::ProgramFilesystemModule {
            diagnostic: None,
            codegen_refusal: None,
            kind: wire::ProgramModuleKind::Extension,
            location: None,
            raw_sha256: digest.map(|bytes| bytes.to_vec()),
            syntax_sha256: None,
            portions: Vec::new(),
            premise: None,
            provider: Some(provider),
        }
    }
}

/// A target-qualified provider from the existing build input authority.
/// Its choice precedes the filesystem finder.
#[derive(Clone)]
pub(super) enum FixedProvider {
    RuntimeOnly,
    PolicyExcluded,
    NativeArtifact {
        body: NativeBody,
        runtime_imports: Arc<[ModuleName]>,
    },
}

enum ProviderSelection {
    Catalog(SourceAdmission),
    /// The policy excluded a located source without reading its bytes.
    ExcludedSource {
        file: PathBuf,
        is_package: bool,
        owner: RootOwner,
        external: bool,
    },
    /// The search found only this compiled module. No source is admitted.
    Extension(PathBuf),
}

/// Search determines the physical provider. Admission determines whether
/// this program may compile that provider's source.
#[derive(Default)]
struct SourceAdmissionPolicy {
    program_roots: Vec<PathBuf>,
    external_roots: Vec<PathBuf>,
    external_packages: Vec<ModuleName>,
    native: native_support::NativeSupport,
    upstream: Option<UpstreamStdlib>,
}

/// Search, capture and runtime demands share the same release rows. The
/// request locates Lib but cannot remove or add a member.
struct UpstreamStdlib {
    lib: PathBuf,
    release: &'static str,
    members: &'static [Member],
    /// Each frozen name and the member whose source it runs.
    frozen: &'static [(&'static str, &'static str)],
    import_members: Vec<&'static str>,
}

impl UpstreamStdlib {
    fn from_input(
        roots: &RootTable,
        input: &wire::UpstreamStdlib,
        prepath: &[String],
        target: TargetMinor,
        search: &mut SearchPlan,
    ) -> Result<Self, String> {
        let (release, members) = inventory(target.minor())
            .ok_or_else(|| format!("no pinned Lib for Python 3.{}", target.minor()))?;
        if input.release != release {
            return Err(format!(
                "CPython {} does not match pinned release {release}",
                input.release
            ));
        }
        // A release pin controls bytes once search reaches the stdlib. Only
        // startup providers precede the application's ordered roots. An
        // exact member scope keeps unlisted Lib files out of every lookup.
        let lib = roots.kind_path(input.root, wire::ProgramRootKind::Upstream)?;
        let protected: BTreeSet<_> = module_names(prepath)?.into_iter().collect();
        let (startup, ordinary): (Vec<_>, Vec<_>) = members
            .iter()
            .map(|member| module_name(member.name))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .partition(|name| {
                name.ancestors()
                    .any(|ancestor| protected.contains(&ancestor))
            });
        let sdk = roots.stdlib();
        let mut ordered: Vec<_> = search
            .default_roots()
            .iter()
            .take_while(|root| Some(root.path.as_path()) != sdk)
            .cloned()
            .collect();
        ordered.push(SearchRoot::toolchain(lib));
        let exact = |name| (name, SearchExtent::Module);
        let frozen = search
            .install_frozen_sources(target, lib)
            .map_err(|error| error.to_string())?;
        search
            .restrict_packages(
                startup.into_iter().map(exact),
                vec![SearchRoot::toolchain(lib)],
            )
            .and_then(|()| search.restrict_packages(ordinary.into_iter().map(exact), ordered))
            .map_err(|error| error.to_string())?;
        Ok(Self {
            lib: roots
                .kind_physical(input.root, wire::ProgramRootKind::Upstream)?
                .to_path_buf(),
            release,
            members,
            frozen,
            import_members: members
                .iter()
                .filter(|m| !m.runtime_imports.is_empty())
                .map(|m| m.name)
                .collect(),
        })
    }

    /// The generator orders rows by import identity, including packages.
    fn member(&self, name: &str) -> Option<&'static Member> {
        let name = self
            .frozen
            .iter()
            .find(|&&(frozen, _)| frozen == name)
            .map_or(name, |&(_, source)| source);
        self.members
            .binary_search_by(|m| m.name.cmp(name))
            .ok()
            .map(|index| &self.members[index])
    }

    /// [`Self::expected`] checked the digest of each source it gives this root.
    fn owns<I>(&self, source: &AdmittedSource<I>) -> bool {
        source.capture.root() == Some(self.lib.as_path())
    }

    fn runtime_imports<I>(
        &self,
        name: &str,
        source: &AdmittedSource<I>,
    ) -> &'static [&'static str] {
        if !self.owns(source) {
            return &[];
        }
        self.member(name)
            .map_or(&[], |member| member.runtime_imports)
    }

    /// The pinned digest of a listed module's file under Lib, with Lib as the
    /// capture root. A file under Lib that no listed module names is refused.
    fn expected(&self, name: &str, path: &Path) -> Result<Option<([u8; 32], &Path)>, String> {
        if !path.starts_with(&self.lib) {
            return Ok(None);
        }
        let pinned = self
            .member(name)
            .filter(|member| self.lib.join(member.relative) == path)
            .ok_or_else(|| {
                format!(
                    "unlisted CPython {} source: {}",
                    self.release,
                    path.display()
                )
            })?;
        Ok(Some((hex_digest(pinned.sha256)?, self.lib.as_path())))
    }
}

impl SourceAdmissionPolicy {
    fn from_input(
        roots: &RootTable,
        input: &wire::ProgramFilesystemInputs,
        target: TargetMinor,
        search: &mut SearchPlan,
    ) -> Result<Self, String> {
        let upstream_count = roots
            .roots
            .iter()
            .filter(|(kind, _)| *kind == wire::ProgramRootKind::Upstream)
            .count();
        if upstream_count != usize::from(input.upstream_stdlib.is_some()) {
            return Err("an upstream Lib root requires exactly one release declaration".into());
        }
        if input
            .upstream_stdlib
            .as_ref()
            .is_some_and(|lib| input.search.contains(&lib.root))
        {
            return Err("upstream Lib cannot be an unrestricted search root".into());
        }
        Ok(Self {
            program_roots: roots.physical_of(wire::ProgramRootKind::Program),
            external_roots: roots.physical_of(wire::ProgramRootKind::External),
            external_packages: module_names(&input.external_packages)?,
            native: native_support::NativeSupport::from_input(input, target)?,
            upstream: input
                .upstream_stdlib
                .as_ref()
                .map(|upstream| {
                    UpstreamStdlib::from_input(
                        roots,
                        upstream,
                        input
                            .sdk_search
                            .as_ref()
                            .map_or(&[], |policy| policy.stdlib_modules.as_slice()),
                        target,
                        search,
                    )
                })
                .transpose()?,
        })
    }

    fn requires_entry_import(
        &self,
        name: &str,
        path: &Path,
        entry_packages: &BTreeSet<PathBuf>,
    ) -> bool {
        let deepest = |roots: &[PathBuf]| {
            roots
                .iter()
                .filter(|root| path.starts_with(root))
                .map(|root| root.components().count())
                .max()
        };
        let Some(external) = deepest(&self.external_roots) else {
            return false;
        };
        deepest(&self.program_roots).is_none_or(|program| program < external)
            && !entry_packages
                .iter()
                .any(|root| path.starts_with(root) && root.components().count() >= external)
            && !self.external_packages.iter().any(|package| {
                let package = package.as_str();
                name == package
                    || name
                        .strip_prefix(package)
                        .is_some_and(|suffix| suffix.starts_with('.'))
            })
    }
}

/// One import request's importer, and whether the importer's executed code
/// reaches the import.
#[derive(Clone, Copy)]
struct ImportSite {
    importer: ModuleId,
    reached: bool,
}

#[derive(Clone, Copy)]
enum ProviderUse {
    Entry,
    Import { importer: ModuleId, reached: bool },
    NativeRuntime,
    Support,
}

impl ProviderSelection {
    fn admission(&self) -> SourceAdmission {
        match self {
            Self::Catalog(admission) => *admission,
            Self::ExcludedSource { .. } => SourceAdmission::PolicyExcluded,
            // The graph has no provider for the name. The image reads the
            // selection itself and refuses it.
            Self::Extension(_) => SourceAdmission::ObservedAbsent,
        }
    }
}

/// Every source of the solve that has a tree.
fn inputs<'a>(
    sources: &'a BTreeMap<String, AdmittedSource>,
    texts: &'a BTreeMap<TextId, Arc<Input>>,
) -> impl Iterator<Item = &'a Input> {
    sources
        .values()
        .map(|source| &*source.input)
        .chain(texts.values().map(|text| &**text))
}

struct DiscoveryStage<'prior, I = Input> {
    source_reads: usize,
    read_us: u64,
    provider_requests: usize,
    sources: BTreeMap<String, AdmittedSource<I>>,
    texts: ProgramTextSources,
    refused: BTreeMap<String, RefusedProvider>,
    namespaces: BTreeMap<String, (ModuleId, Vec<PathBuf>)>,
    native_artifacts: BTreeMap<String, (ModuleId, NativeBody)>,
    providers: ProgramProviderReads,
    resolved: BTreeMap<Box<str>, ProviderSelection>,
    work: VecDeque<Arc<I>>,
    scheduled: BTreeSet<ModuleId>,
    /// Only reached star sites read their definer's export proof. Revisit
    /// those sites when settlement adds a provider or widens a writer.
    star_readers: BTreeMap<String, Vec<(molt_discovery::SourceKey, String)>>,
    /// The reached from-imports of each initializer. Their providers prove
    /// what they bind (`qualified::imported_value`).
    value_readers: BTreeMap<String, Vec<ValueImport>>,
    entry_slots: BTreeSet<ModuleId>,
    external_entries: &'prior [ModuleName],
    entry_packages: BTreeSet<PathBuf>,
    closed_native_imports: BTreeSet<ModuleId>,
    /// Pinned CPython members whose runtime imports are resolved.
    closed_upstream_imports: BTreeSet<ModuleId>,
    context: String,
    next_slot: usize,
    prior: Option<&'prior DiscoveredSources>,
    fixed: &'prior BTreeMap<String, FixedProvider>,
    sdk_sources: SdkSources<'prior>,
    admission: &'prior SourceAdmissionPolicy,
    diagnostic_authority: [u8; 32],
    diagnose: &'prior mut dyn FnMut(&SourceCapture) -> Option<SourceAssessment>,
}

impl DiscoveryStage<'_> {
    /// Reflection can observe a namespace. It cannot change the initial
    /// binding supplied by the loader. Subsequent writes use the SSA
    /// clobber and callback premises, even when the key is computed.
    fn loader_name<'a>(&self, input: &'a Input) -> Option<&'a str> {
        input.identity.borrowed().module().filter(|name| {
            !self.entry_slots.contains(&input.id)
                && !self
                    .external_entries
                    .iter()
                    .any(|entry| entry.as_str() == *name)
        })
    }

    fn entry<'a>(&self, input: &'a Input) -> UnitEntry<'a> {
        match input.identity {
            SourceIdentity::Module(_) => UnitEntry::Module {
                imported_as: self.loader_name(input),
                origin: self.origin(input),
            },
            SourceIdentity::Text(_) => UnitEntry::PassedGlobals,
        }
    }

    fn origin(&self, input: &Input) -> SourceOrigin {
        let pinned = self.admission.upstream.as_ref().is_some_and(|upstream| {
            input
                .identity
                .borrowed()
                .module()
                .and_then(|name| self.sources.get(name))
                .is_some_and(|source| upstream.owns(source))
        });
        if pinned {
            SourceOrigin::PinnedLibrary
        } else {
            SourceOrigin::Program
        }
    }

    fn with_catalog<T>(
        &mut self,
        target: TargetMinor,
        platform: Option<&str>,
        read: impl FnOnce(&ProgramCatalog<'_, '_, '_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let policies = inputs(&self.sources, &self.texts.inputs)
            .map(|input| (input, input.policy(target, platform, self.entry(input))))
            .collect::<Vec<_>>();
        let modules = policies
            .iter()
            .map(|(input, policy)| (input.id, input.module(policy)))
            .collect::<Vec<_>>();
        let leaves =
            self.namespaces
                .iter()
                .map(|(name, (slot, _))| (*slot, name.as_str(), ProgramLeafKind::Namespace))
                .chain(self.native_artifacts.iter().map(|(name, (slot, _))| {
                    (*slot, name.as_str(), ProgramLeafKind::NativeArtifact)
                }))
                .chain(self.refused.iter().map(|(name, provider)| {
                    (provider.id, name.as_str(), ProgramLeafKind::RefusedSource)
                }));
        let catalog = ProgramCatalog::with_slots(modules.iter().map(|(id, row)| (*id, row)))
            .and_then(|catalog| catalog.with_leaves(leaves))
            .and_then(|catalog| catalog.with_provider_reads(std::mem::take(&mut self.providers)))
            .map_err(|error| format!("invalid filesystem source catalog: {error:?}"))?
            .require_provider_reads();
        let result = read(&catalog);
        self.providers = catalog.into_provider_reads();
        result
    }
}

impl<I: SourceDemand> DiscoveryStage<'_, I> {
    /// An image holds no native artifact, so it has no use for a source that
    /// supports one. That file need not be there.
    fn admit_image_source(&self, name: &str) -> Result<(), ProviderFailure> {
        if I::SETTLE_GRAPH {
            return Ok(());
        }
        if self.admission.native.supports_artifact(name) {
            return Err(ProviderFailure::NativeSupport);
        }
        Ok(())
    }

    /// Where the selected release or Molt must have a source of `name`, when the
    /// search finds none. Any other absent module is an import that fails at run
    /// time, and so is one below a package of the program.
    fn missing(
        &self,
        search: &PlannedSearch<'_>,
        name: &str,
    ) -> Result<Option<PathBuf>, ProviderFailure> {
        let place = match search.promised(name) {
            Some(path) => Some(path.to_path_buf()),
            None => {
                (self.sdk_sources.lost(name, search.alias_location(name))).map_err(|fault| {
                    ProviderFailure::Unread {
                        owner: RootOwner::Toolchain,
                        error: fault.to_string(),
                    }
                })?
            }
        };
        if place.is_none() {
            return Ok(None);
        }
        let owed = (search.below_toolchain(name)).map_err(|error| ProviderFailure::Lookup {
            name: name.to_owned(),
            error,
        })?;
        Ok(place.filter(|_| owed))
    }

    /// The entry has no source. An image says so only if the toolchain is whole.
    fn no_entry(&self, search: &PlannedSearch<'_>, gap: EntryGap) -> DiscoveryError {
        if !I::SETTLE_GRAPH && matches!(gap.cause, EntryGapCause::Absent) {
            match self.missing(search, &gap.module) {
                Ok(None) => {}
                Ok(Some(path)) => {
                    return DiscoveryError::entry::<I>(&gap.module, ProviderFailure::Missing(path));
                }
                Err(failure) => return DiscoveryError::entry::<I>(&gap.module, failure),
            }
        }
        DiscoveryError::NoEntry(gap)
    }

    fn allocate_slot(next_slot: &mut usize) -> Result<ModuleId, ProviderFailure> {
        let slot = *next_slot;
        *next_slot = slot
            .checked_add(1)
            .ok_or_else(|| ProviderFailure::Rule("source slot capacity exhausted".into()))?;
        Ok(ModuleId(slot))
    }

    fn admit_source(
        &mut self,
        session: &mut OwnerSession,
        target: TargetMinor,
        selected: SelectedSource,
        binding: SourceBinding,
    ) -> Result<SourceAdmission, ProviderFailure> {
        let SelectedSource {
            name,
            path,
            owner,
            is_package,
        } = selected;
        let package = if is_package {
            Some(name.as_str())
        } else {
            name.rsplit_once('.').map(|(package, _)| package)
        };
        let unread = |error: String| ProviderFailure::Unread { owner, error };
        let path_text = path
            .to_str()
            .ok_or_else(|| ProviderFailure::PathNotText(path.clone()))?;
        let policy = ProgramBinding {
            identity: SourceIdentity::Module(&name),
            package,
            is_package,
            analysis: binding.analysis,
        };
        let view = SourceAcquisition {
            logical_filename: binding
                .logical_filename
                .filter(|filename| *filename != path),
            support_roots: binding.support_roots,
        };
        let source_view =
            |digest| SourceView::new(Some(path_text), digest, target, &view.support_roots);
        let sdk_expected = self.sdk_sources.expected_digest(&path).map_err(unread)?;
        let upstream = match &self.admission.upstream {
            Some(upstream) => upstream.expected(&name, &path).map_err(unread)?,
            None => None,
        };
        // The Lib module whose pinned source this is.
        let pinned_module = upstream
            .is_some()
            .then(|| self.admission.upstream.as_ref()?.member(&name))
            .flatten()
            .map(|member| member.name);
        let sdk_root = sdk_expected
            .and(self.sdk_sources.root())
            .or(upstream.as_ref().map(|(_, root)| *root));
        // Each applicable manifest is an obligation, including on a cache
        // hit. One matching digest cannot overrule a different pin.
        let mut pins = [
            sdk_expected,
            upstream.as_ref().map(|(digest, _)| digest),
            binding.pinned.as_ref(),
        ]
        .into_iter()
        .flatten();
        let expected = pins.next();
        if pins.any(|pin| Some(pin) != expected) {
            return Err(unread(format!(
                "conflicting source digests for {name} at {path_text}"
            )));
        }
        let leaf = |id| SourceAdmission::Leaf(id, ProgramLeafKind::RefusedSource);
        if self.namespaces.contains_key(&name) || self.fixed.contains_key(&name) {
            return Err(ProviderFailure::Rule(format!(
                "conflicting provider kinds for {name}"
            )));
        }
        let conflict = || ProviderFailure::Rule(format!("conflicting providers for {name}"));
        if let Some(provider) = self.refused.get(&name) {
            if provider.capture.path() != path
                || provider.is_package != is_package
                || provider.view != view
            {
                return Err(conflict());
            }
            verify_source_digest(&provider.capture, expected).map_err(unread)?;
            return Ok(leaf(provider.id));
        }
        if let Some(prior) = self.sources.get(&name) {
            let facts = prior.input.facts();
            if prior.capture.path() == path
                && facts.package == is_package
                && prior.view == view
                && facts.analysis == &policy.analysis
            {
                verify_source_digest(&prior.capture, expected).map_err(unread)?;
                return Ok(SourceAdmission::Admitted(facts.id));
            }
            return Err(conflict());
        }
        let prior_refusal = self
            .prior
            .filter(|prior| prior.diagnostic_authority == self.diagnostic_authority)
            .and_then(|prior| prior.refused.get(&name));
        if let Some(prior) = prior_refusal
            && prior.is_package == is_package
            && prior.view == view
            && prior.capture.path() == path
            && prior.capture.root() == sdk_root
            && prior.capture.is_current()
        {
            verify_source_digest(&prior.capture, expected).map_err(unread)?;
            self.refused.insert(name.clone(), prior.clone());
            return Ok(leaf(prior.id));
        }
        let prior = self.prior.and_then(|prior| prior.sources.get(&name));
        if let Some(prior) = prior
            && prior.capture.path() == path
            && prior.capture.root() == sdk_root
            && prior.capture.is_current()
            && prior
                .codec_authority
                .is_none_or(|authority| authority == self.diagnostic_authority)
        {
            verify_source_digest(&prior.capture, expected).map_err(unread)?;
            // A new connection has no local source slots. The accepted
            // generation already holds the parsed tree and namespace for
            // precisely this view. Rebind policy from scratch on edits.
            if prior.view.support_roots == view.support_roots && prior.input.package == is_package {
                let slot = source_view(&prior.input.key);
                if session
                    .revisions
                    .slots
                    .get(&slot)
                    .is_none_or(|revision| revision.digest == prior.input.key)
                {
                    let id = prior.input.id;
                    let input = I::reuse(&mut session.revisions, slot, policy, &prior.input);
                    self.sources.insert(
                        name,
                        AdmittedSource {
                            input,
                            capture: Arc::clone(&prior.capture),
                            view,
                            codec_authority: prior.codec_authority,
                            text_is_bytes: prior.text_is_bytes,
                            pinned_classes: Arc::clone(&prior.pinned_classes),
                        },
                    );
                    return Ok(SourceAdmission::Admitted(id));
                }
            }
        }

        let started = Instant::now();
        let (capture, mut bytes) = match sdk_root {
            Some(root) => SourceCapture::read_rooted(root, &path),
            None => SourceCapture::read(&path),
        }
        .map_err(|error| unread(format!("cannot capture source {}: {error}", path.display())))?;
        self.source_reads += 1;
        let elapsed = started.elapsed();
        self.read_us += elapsed.as_micros() as u64;
        if let Some(stream) = &session.revisions.profile {
            CompilerEvent::new(
                CompilerStage::Read,
                Unit::Source {
                    digest: &bytes_to_lower_hex(capture.sha256()),
                    roots: &[],
                },
                elapsed,
                WorkResult::Computed,
            )
            .emit(stream);
        }
        verify_source_digest(&capture, expected).map_err(unread)?;
        let id = match prior {
            Some(prior) => prior.input.id,
            None => Self::allocate_slot(&mut self.next_slot)?,
        };
        let decoded = match CapturedSource::decode(&mut bytes, capture.sha256()) {
            Ok(source) => Ok((source, None)),
            Err(cause) => match (self.diagnose)(&capture) {
                Some(SourceAssessment::Refused(diagnostic)) => {
                    Err(SourceDiagnostic::Syntax(diagnostic))
                }
                Some(SourceAssessment::Decoded(text))
                    if matches!(cause, SourceDecodeError::Unsupported(_)) =>
                {
                    Ok((
                        CapturedSource::normalized(text, false, capture.sha256()),
                        Some(self.diagnostic_authority),
                    ))
                }
                Some(SourceAssessment::Decoded(_)) => {
                    return Err(ProviderFailure::Rule(format!(
                        "codec authority cannot replace invalid bytes: {}",
                        path.display()
                    )));
                }
                None if I::SETTLE_GRAPH => {
                    return Err(unread(format!("{}:1: {cause}", path.display())));
                }
                None => Err(SourceDiagnostic::Parser(encoding_refusal(&cause))),
            },
        };
        let diagnostic = match decoded {
            Ok((captured, codec_authority)) => {
                match I::acquire(
                    &mut session.revisions,
                    source_view(&captured.syntax_key),
                    policy,
                    id,
                    &captured,
                ) {
                    Ok(input) => {
                        // Only a pinned Lib file can bind a runtime class. An
                        // application module of the same name cannot.
                        let pinned_classes = if let Some(pinned_module) = pinned_module {
                            molt_discovery::pinned_class::pinned_classes(
                                input.source().tree(),
                                captured.text.as_str(),
                                pinned_module,
                                target,
                            )
                            .map_err(|refusal| unread(refusal.to_string()))?
                            .into()
                        } else {
                            super::super::PinnedClasses::default()
                        };
                        self.sources.insert(
                            name,
                            AdmittedSource {
                                input,
                                capture: Arc::new(capture),
                                view,
                                codec_authority,
                                text_is_bytes: captured.text_is_bytes,
                                pinned_classes,
                            },
                        );
                        return Ok(SourceAdmission::Admitted(id));
                    }
                    Err(SourceInputError::Refused(ProgramSourceRefusal::Codegen(refusal))) => {
                        SourceDiagnostic::Codegen(refusal)
                    }
                    Err(SourceInputError::Refused(
                        cause @ (ProgramSourceRefusal::Parse(_)
                        | ProgramSourceRefusal::SymbolTable(_)),
                    )) => match (self.diagnose)(&capture) {
                        Some(SourceAssessment::Refused(diagnostic)) => {
                            SourceDiagnostic::Syntax(diagnostic)
                        }
                        Some(SourceAssessment::Decoded(_)) => {
                            return Err(ProviderFailure::Rule(format!(
                                "codec authority cannot replace parsed source: {}",
                                path.display()
                            )));
                        }
                        None if I::SETTLE_GRAPH => {
                            return Err(unread(
                                SourceInputError::Refused(cause).into_message(&name),
                            ));
                        }
                        None => SourceDiagnostic::Parser(parser_refusal(&cause, &captured.text)),
                    },
                    Err(error) => return Err(ProviderFailure::Rule(error.into_message(&name))),
                }
            }
            Err(diagnostic) => diagnostic,
        };
        if !capture.is_current() {
            return Err(unread(format!(
                "source changed during diagnosis: {}",
                path.display()
            )));
        }
        // A refused provider is a different fact from an admitted source.
        let id = if prior.is_some() {
            Self::allocate_slot(&mut self.next_slot)?
        } else {
            id
        };
        self.refused.insert(
            name,
            RefusedProvider {
                id,
                owner,
                is_package,
                view,
                capture: Arc::new(capture),
                diagnostic: Arc::new(diagnostic),
            },
        );
        Ok(leaf(id))
    }

    fn admit_namespace(
        &mut self,
        name: &str,
        paths: Vec<PathBuf>,
    ) -> Result<ModuleId, ProviderFailure> {
        for path in &paths {
            (self.sdk_sources.admit_namespace(path)).map_err(|error| ProviderFailure::Unread {
                owner: RootOwner::Toolchain,
                error,
            })?;
        }
        if let Some((id, old)) = self.namespaces.get(name)
            && *old == paths
        {
            return Ok(*id);
        }
        if self.sources.contains_key(name)
            || self.refused.contains_key(name)
            || self.namespaces.contains_key(name)
        {
            return Err(ProviderFailure::Rule(format!(
                "conflicting providers for {name}"
            )));
        }
        let id = match self.prior.and_then(|prior| prior.namespaces.get(name)) {
            Some((id, old)) if *old == paths => *id,
            _ => Self::allocate_slot(&mut self.next_slot)?,
        };
        self.namespaces.insert(name.into(), (id, paths));
        Ok(id)
    }

    fn admit_fixed(
        &mut self,
        name: &str,
        provider: &FixedProvider,
    ) -> Result<SourceAdmission, ProviderFailure> {
        Ok(match provider {
            FixedProvider::RuntimeOnly => SourceAdmission::RuntimeOnly,
            FixedProvider::PolicyExcluded => SourceAdmission::PolicyExcluded,
            FixedProvider::NativeArtifact {
                body,
                runtime_imports,
            } => {
                let id = match self
                    .prior
                    .and_then(|prior| prior.native_artifacts.get(name))
                {
                    Some((id, old)) if old == body => *id,
                    _ => Self::allocate_slot(&mut self.next_slot)?,
                };
                self.native_artifacts.insert(name.into(), (id, *body));
                if runtime_imports.is_empty()
                    && !body
                        .artifact()
                        .is_some_and(|digest| self.admission.native.has_candidates(digest))
                {
                    self.closed_native_imports.insert(id);
                }
                SourceAdmission::Leaf(id, ProgramLeafKind::NativeArtifact)
            }
        })
    }

    fn resolve(
        &mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        name: &str,
        site: ImportSite,
    ) -> Result<SourceAdmission, String> {
        let ImportSite { importer, reached } = site;
        let answer = self.resolve_provider(
            session,
            search,
            target,
            source_policy,
            name,
            ProviderUse::Import { importer, reached },
        )?;
        self.providers
            .entry(importer)
            .or_default()
            .insert(name.into(), answer);
        Ok(answer)
    }

    fn resolve_provider(
        &mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        name: &str,
        usage: ProviderUse,
    ) -> Result<SourceAdmission, ProviderFailure> {
        self.admit_image_source(name)?;
        self.provider_requests += 1;
        // The filesystem search has one immutable ordered context for this
        // stage. A later direct entry import can admit a source already
        // located by another importer without asking the filesystem again.
        let may_admit_external = match usage {
            ProviderUse::Entry | ProviderUse::NativeRuntime => true,
            ProviderUse::Import { importer, reached } => {
                reached && self.entry_slots.contains(&importer)
            }
            ProviderUse::Support => false,
        };
        let profile = session.revisions.profile.as_ref().map(|_| Instant::now());
        let previous = match self.resolved.get(name) {
            Some(ProviderSelection::ExcludedSource { external: true, .. })
                if may_admit_external =>
            {
                self.resolved.remove(name)
            }
            Some(selection) => {
                if let (Some(start), Some(stream)) = (profile, &session.revisions.profile) {
                    CompilerEvent::new(
                        CompilerStage::Provider,
                        Unit::Provider {
                            name,
                            context: &self.context,
                            external: may_admit_external,
                        },
                        start.elapsed(),
                        WorkResult::Reused,
                    )
                    .emit(stream);
                }
                return Ok(selection.admission());
            }
            None => None,
        };
        let upgraded = previous.is_some();
        let selection = if let Some(provider) = self.fixed.get(name) {
            ProviderSelection::Catalog(self.admit_fixed(name, provider)?)
        } else {
            let provider = match previous {
                Some(ProviderSelection::ExcludedSource {
                    file,
                    is_package,
                    owner,
                    ..
                }) => FilesystemProvider::Source {
                    file,
                    is_package,
                    owner,
                },
                _ => search
                    .resolve(name)
                    .map_err(|error| ProviderFailure::Lookup {
                        name: name.to_owned(),
                        error,
                    })?,
            };
            match provider {
                FilesystemProvider::Absent => {
                    ProviderSelection::Catalog(SourceAdmission::ObservedAbsent)
                }
                FilesystemProvider::Extension(file) => ProviderSelection::Extension(file),
                FilesystemProvider::Namespace(roots) => {
                    let paths = roots.into_iter().map(|root| root.path).collect();
                    ProviderSelection::Catalog(SourceAdmission::Leaf(
                        self.admit_namespace(name, paths)?,
                        ProgramLeafKind::Namespace,
                    ))
                }
                FilesystemProvider::Source {
                    file,
                    is_package,
                    owner,
                } => {
                    if !may_admit_external
                        && self
                            .admission
                            .requires_entry_import(name, &file, &self.entry_packages)
                    {
                        ProviderSelection::ExcludedSource {
                            file,
                            is_package,
                            owner,
                            external: true,
                        }
                    } else if let Some(binding) = source_policy(name, &file, is_package)
                        .map_err(|error| ProviderFailure::Unread { owner, error })?
                    {
                        let selected = SelectedSource {
                            name: name.to_owned(),
                            path: file,
                            owner,
                            is_package,
                        };
                        ProviderSelection::Catalog(
                            self.admit_source(session, target, selected, binding)?,
                        )
                    } else {
                        if self.sources.contains_key(name) || self.refused.contains_key(name) {
                            return Err(ProviderFailure::Rule(format!(
                                "source policy conflicts with an admitted provider for {name}"
                            )));
                        }
                        ProviderSelection::ExcludedSource {
                            file,
                            is_package,
                            owner,
                            external: false,
                        }
                    }
                }
            }
        };
        let answer = selection.admission();
        if upgraded {
            for old in self
                .providers
                .values_mut()
                .filter_map(|reads| reads.get_mut(name))
            {
                *old = answer;
            }
        }
        if let (Some(start), Some(stream)) = (profile, &session.revisions.profile) {
            CompilerEvent::new(
                CompilerStage::Provider,
                Unit::Provider {
                    name,
                    context: &self.context,
                    external: may_admit_external,
                },
                start.elapsed(),
                WorkResult::Computed,
            )
            .emit(stream);
        }
        self.resolved.insert(name.into(), selection);
        Ok(answer)
    }

    fn validate_import_admission(&self, program: &SettledProgram) -> Result<(), String> {
        if self.admission.external_roots.is_empty() {
            return Ok(());
        }
        let mut diagnostics = Vec::new();
        for (importer, name, admission) in program.reached_providers() {
            if admission != SourceAdmission::PolicyExcluded {
                continue;
            }
            let Some(ProviderSelection::ExcludedSource {
                file,
                external: true,
                ..
            }) = self.resolved.get(name)
            else {
                continue;
            };
            let module = program
                .source(importer)
                .ok_or("excluded import lost its source owner")?;
            diagnostics.push(format!(
                "module {:?} imports {name:?} ({}), which resolves under an external root outside every admitted external package; admit its package {:?} as an external static package or move it under a program root",
                module.identity().module().unwrap_or("<string>"), file.display(), name.split('.').next().unwrap_or(name),
            ));
        }
        if diagnostics.is_empty() {
            Ok(())
        } else {
            Err(diagnostics.join("\n"))
        }
    }

    fn schedule_initializer(&mut self, name: &str, id: ModuleId) {
        if I::SETTLE_GRAPH && self.scheduled.insert(id) {
            self.work.push_back(Arc::clone(&self.sources[name].input));
        }
    }

    fn upstream_runtime_imports(&self, name: &str) -> &'static [&'static str] {
        match (&self.admission.upstream, self.sources.get(name)) {
            (Some(upstream), Some(source)) => upstream.runtime_imports(name, source),
            _ => &[],
        }
    }
}

impl DiscoveryStage<'_> {
    fn pending_runtime_imports<'a>(
        &self,
        requests: &'a SettledProgram,
    ) -> VecDeque<(&'a str, ModuleId)> {
        let open_upstream = |name: &str, id: ModuleId| {
            !self.closed_upstream_imports.contains(&id)
                && !self.upstream_runtime_imports(name).is_empty()
        };
        let natives_closed = self.closed_native_imports.len() == self.native_artifacts.len();
        let upstream_closed = self.admission.upstream.as_ref().is_none_or(|upstream| {
            upstream.import_members.iter().all(|&name| {
                self.sources.get(name).is_none_or(|source| {
                    !upstream.owns(source)
                        || self.closed_upstream_imports.contains(&source.input.id)
                })
            })
        });
        if natives_closed && upstream_closed {
            return VecDeque::new();
        }
        requests
            .reached_providers()
            .filter_map(|(_, name, answer)| match answer {
                SourceAdmission::Leaf(id, ProgramLeafKind::NativeArtifact)
                    if !self.closed_native_imports.contains(&id) =>
                {
                    Some((name, id))
                }
                SourceAdmission::Admitted(id) if open_upstream(name, id) => Some((name, id)),
                _ => None,
            })
            .collect()
    }

    fn close_runtime_imports<'a>(
        &'a mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        mut pending: VecDeque<(&'a str, ModuleId)>,
        roots: &mut BTreeSet<ModuleId>,
    ) -> Result<(), String> {
        let fixed = self.fixed;
        let native = &self.admission.native;
        while let Some((name, id)) = pending.pop_front() {
            let closed = if self.native_artifacts.contains_key(name) {
                &mut self.closed_native_imports
            } else {
                &mut self.closed_upstream_imports
            };
            if !closed.insert(id) {
                continue;
            }
            // A native artifact's manifest, or a pinned CPython member's
            // receipt, names the modules the runtime imports for it.
            let (native_imports, upstream_imports, artifact) = match fixed.get(name) {
                Some(FixedProvider::NativeArtifact {
                    runtime_imports,
                    body,
                }) => (runtime_imports.as_ref(), &[][..], body.artifact()),
                _ => {
                    let imports = self.upstream_runtime_imports(name);
                    if imports.is_empty() {
                        return Err(format!("provider {name} lost its admitted runtime imports"));
                    }
                    (&[][..], imports, None)
                }
            };
            // A support source runs under its artifact's package, which
            // native code may provide: its source parents are optional.
            for source in artifact.into_iter().flat_map(|digest| native.roots(digest)) {
                let source = source?.as_str();
                for parent in import_ancestors(source) {
                    if let SourceAdmission::Admitted(id) = self.resolve_provider(
                        session,
                        search,
                        target,
                        source_policy,
                        parent,
                        ProviderUse::NativeRuntime,
                    )? {
                        roots.insert(id);
                        self.schedule_initializer(parent, id);
                    }
                }
                match self.resolve_provider(
                    session,
                    search,
                    target,
                    source_policy,
                    source,
                    ProviderUse::NativeRuntime,
                )? {
                    SourceAdmission::Admitted(id) => {
                        roots.insert(id);
                        self.schedule_initializer(source, id);
                    }
                    SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => {}
                    _ => {
                        return Err(format!(
                            "native provider {name} has no support source {source}"
                        ));
                    }
                }
            }
            for name in native_imports
                .iter()
                .map(ModuleName::as_str)
                .chain(upstream_imports.iter().copied())
            {
                for candidate in import_ancestors(name).chain(std::iter::once(name)) {
                    match self.resolve_provider(
                        session,
                        search,
                        target,
                        source_policy,
                        candidate,
                        ProviderUse::NativeRuntime,
                    )? {
                        SourceAdmission::Admitted(id) => {
                            roots.insert(id);
                            self.schedule_initializer(candidate, id);
                        }
                        SourceAdmission::Leaf(_, ProgramLeafKind::Namespace) => {}
                        SourceAdmission::Leaf(id, ProgramLeafKind::NativeArtifact) => {
                            pending.push_back((candidate, id));
                        }
                        _ => break,
                    }
                }
            }
        }
        Ok(())
    }
}

impl<I: SourceDemand> DiscoveryStage<'_, I> {
    fn add_support_root(
        &mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        root_slots: &mut Vec<ModuleId>,
        root: &ModuleName,
    ) -> Result<ModuleId, String> {
        for parent in import_ancestors(root.as_str()) {
            match self.resolve_provider(
                session,
                search,
                target,
                source_policy,
                parent,
                ProviderUse::Support,
            )? {
                SourceAdmission::Admitted(id) => {
                    if !root_slots.contains(&id) {
                        root_slots.push(id);
                    }
                    self.schedule_initializer(parent, id);
                }
                SourceAdmission::Leaf(_, ProgramLeafKind::Namespace) => {}
                _ => {
                    return Err(format!(
                        "required support module {root} has no source parent {parent}"
                    ));
                }
            }
        }
        let name = root.as_str();
        match self.resolve_provider(
            session,
            search,
            target,
            source_policy,
            name,
            ProviderUse::Support,
        )? {
            SourceAdmission::Admitted(id) => {
                if !root_slots.contains(&id) {
                    root_slots.push(id);
                }
                self.schedule_initializer(name, id);
                Ok(id)
            }
            SourceAdmission::Leaf(id, ProgramLeafKind::RefusedSource) => Ok(id),
            _ => Err(format!("required support module has no source: {root}")),
        }
    }
}

impl DiscoveryStage<'_> {
    /// Expand only reached initializer imports. The call solver consumes the
    /// same cached scans when it projects cross-module callable effects.
    fn close_initializers(
        &mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        platform: Option<&str>,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
    ) -> Result<(), String> {
        let mut readers = Vec::new();
        while let Some(importer) = self.work.pop_front() {
            if !qualified::suites(&importer).is_empty() {
                readers.push(importer.name().to_owned());
            }
            let policy = importer.policy(target, platform, self.entry(&importer));
            for unit in session
                .filesystem
                .scans
                .initializer_units(&importer.module(&policy))
            {
                self.value_readers
                    .entry(importer.name().to_owned())
                    .or_default()
                    .extend(unit.bindings.iter().filter_map(|binding| {
                        match (&binding.member, &*binding.bases) {
                            (
                                molt_discovery::closed_world::scan::ImportedMember::Name(member),
                                [provider],
                            ) => Some(ValueImport {
                                alias: binding.alias,
                                provider: provider.clone(),
                                member: member.clone(),
                            }),
                            _ => None,
                        }
                    }));
                // A preliminary scan cannot yet know which slots a star
                // writes. Admit its providers first. The ordinary solver
                // issues the remaining imports under the answered premise.
                let names = if unit.star_modules.is_empty() {
                    &unit.imports
                } else {
                    for binding in &unit.bindings {
                        if matches!(
                            binding.member,
                            molt_discovery::closed_world::scan::ImportedMember::All
                        ) && let [base] = binding.bases.as_slice()
                            && unit.star_modules.contains(base)
                        {
                            self.star_readers
                                .entry(importer.name().to_owned())
                                .or_default()
                                .push((binding.alias, base.clone()));
                        }
                    }
                    &unit.star_modules
                };
                for name in names {
                    for candidate in import_ancestors(name).chain(std::iter::once(name.as_str())) {
                        match self.resolve(
                            session,
                            search,
                            target,
                            source_policy,
                            candidate,
                            ImportSite {
                                importer: importer.id,
                                reached: true,
                            },
                        )? {
                            SourceAdmission::Admitted(id) => {
                                self.schedule_initializer(candidate, id)
                            }
                            SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => break,
                            SourceAdmission::Leaf(..) => {}
                            _ => break,
                        }
                    }
                }
            }
        }
        for (name, sites) in &self.star_readers {
            let answers: Vec<_> = sites
                .iter()
                .filter_map(|(alias, base)| {
                    let provider = &self.sources.get(base)?.input;
                    let policy = provider.policy(target, platform, self.entry(provider));
                    let scan = session
                        .filesystem
                        .scans
                        .initializer_units(&provider.module(&policy))
                        .next()?;
                    let reader = &self.sources.get(name)?.input;
                    let answer = qualified::import_window(self, reader, *alias, provider)
                        .unwrap_or_else(|| {
                            molt_discovery::closed_world::premise::StarImport::Exit(
                                scan.all_exports.clone(),
                            )
                        });
                    Some((*alias, answer))
                })
                .collect();
            let input =
                Arc::get_mut(&mut self.sources.get_mut(name).expect("scheduled reader").input)
                    .ok_or("star importer still held after initializer expansion")?;
            input
                .callback
                .set_star_exports(&input.source.table().names, &answers);
        }
        qualified::update(
            self,
            readers,
            &ImportRedirects::default(),
            true,
            session.revisions.profile.as_ref(),
        )?;
        self.close_imported_values(session, target, platform)
    }

    /// Give each from-import what its provider proves of the bound value.
    /// A class header can name an imported class, so an answer can prove
    /// the next provider's. The premise only widens within a revision, so
    /// the answers settle.
    fn close_imported_values(
        &mut self,
        session: &mut OwnerSession,
        target: TargetMinor,
        platform: Option<&str>,
    ) -> Result<(), String> {
        loop {
            let mut changed = Vec::new();
            for (name, sites) in &self.value_readers {
                let reader = &self.sources.get(name).ok_or("missing import reader")?.input;
                let mut values = Vec::new();
                for site in sites {
                    let Some(provider) = self.sources.get(&site.provider) else {
                        continue;
                    };
                    let provider = &provider.input;
                    let policy = provider.policy(target, platform, self.entry(provider));
                    let module = provider.module(&policy);
                    let Some(unit) = session.filesystem.scans.initializer_units(&module).next()
                    else {
                        continue;
                    };
                    values.extend(
                        qualified::imported_value(self, reader, site, &unit.classes_exported)
                            .map(|value| (site.alias, value)),
                    );
                }
                changed.push((name.clone(), values));
            }
            let mut settled = true;
            for (name, values) in changed {
                let input =
                    Arc::get_mut(&mut self.sources.get_mut(&name).expect("scheduled reader").input)
                        .ok_or("import reader still held after initializer expansion")?;
                settled &= !input.callback.set_imported(values);
            }
            if settled {
                return Ok(());
            }
        }
    }
}

/// One reached `from provider import member`.
pub(super) struct ValueImport {
    alias: molt_discovery::SourceKey,
    provider: String,
    member: Box<str>,
}

/// The compiler sets the program's target, search policy and each source's
/// execution premises. The lookup engine issues no assumptions about them.
#[derive(Clone)]
pub(super) enum DiscoveryEntry {
    File(PathBuf),
    Module(ModuleName),
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum SupportRole {
    Explicit,
    Core,
    NativeRuntime,
    Spawn,
    ImportMachinery,
}

impl From<SupportRole> for wire::ProgramRootRole {
    fn from(role: SupportRole) -> Self {
        match role {
            SupportRole::Explicit => Self::Explicit,
            SupportRole::Core => Self::Core,
            SupportRole::NativeRuntime => Self::NativeRuntime,
            SupportRole::Spawn => Self::Spawn,
            SupportRole::ImportMachinery => Self::ImportMachinery,
        }
    }
}

/// The build supplies names from its admitted target and stdlib profile.
/// Compiling a support initializer does not schedule a runtime import.
#[derive(Clone, Copy, Default)]
pub(super) struct SupportRoots<'a> {
    explicit: &'a [ModuleName],
    core: &'a [ModuleName],
    spawn: Option<&'a ModuleName>,
    /// Admitted when reached code may run the import protocol; empty when
    /// the target's registry serves every import.
    machinery: &'a [ModuleName],
    /// Protocol implementations whose own bodies demand no machinery.
    machinery_implementation: &'a [ModuleName],
}

fn needs_spawn(program: &SettledProgram) -> bool {
    fn is_spawn_family(name: &str) -> bool {
        name.split('.').next() == Some("multiprocessing")
    }

    program.demand().modules.iter().any(|(&id, module)| {
        program
            .source(id)
            .and_then(|source| source.identity().module())
            .is_some_and(is_spawn_family)
            || module.candidates().any(|(name, _)| is_spawn_family(name))
    })
}

/// Only the last accepted graph survives the connection. New clients
/// recheck the input policy, source generations and all provider reads.
#[derive(Default)]
pub(in crate::backend_process) struct FilesystemState {
    admitted: Option<Arc<DiscoveredSources>>,
    // Typed scans belong to the workspace, not to a link or publication.
    // Exactly one solver at a time can extend the previous observations.
    scans: molt_discovery::closed_world::program::ProgramScanCache,
}

pub(super) struct FilesystemRevisionRequest<'a> {
    operation: u64,
    cwd: &'a Path,
    graph: DiscoveryRequest<'a>,
}

pub(super) struct StagedFilesystemRevision {
    operation: u64,
    base: Option<Arc<DiscoveredSources>>,
    pub(super) sources: Arc<DiscoveredSources>,
}

impl StagedFilesystemRevision {
    fn extends(&self, state: &FilesystemState) -> bool {
        match (&self.base, &state.admitted) {
            (Some(base), Some(admitted)) => Arc::ptr_eq(base, admitted),
            (None, None) => true,
            _ => false,
        }
    }
}

/// The output owner consumes this after obtaining publication custody.
pub(super) struct FilesystemOutputFence<'a>(&'a DiscoveredSources);

/// The result of an output attempt after its source generation was validated.
/// The borrow prevents it from escaping and admitting another revision.
pub(super) struct ValidatedFilesystemOutput<'a, T>(
    Result<T, String>,
    PhantomData<&'a DiscoveredSources>,
);

impl<'a> FilesystemOutputFence<'a> {
    pub(super) fn commit<T>(
        self,
        write: impl FnOnce() -> Result<T, String>,
    ) -> Result<ValidatedFilesystemOutput<'a, T>, String> {
        self.0.validate()?;
        Ok(ValidatedFilesystemOutput(write(), PhantomData))
    }
}

/// Only a validated source revision may supply an in-process answer.
/// A lookup or diagnostic owns no source generation or body.
pub(in crate::backend_process::owner_scans) enum Admission<T> {
    Held(T),
    Providers(Box<wire::ProgramFilesystemResult>),
    /// With the owner of the file.
    Rejected(Box<wire::ProgramRefusedSource>, RootOwner),
    /// The search of an image has no answer for the entry or for a package
    /// above it.
    Unprovided {
        module: String,
        gap: image::ProviderGap,
    },
    NeedsAssessment(Vec<wire::ProgramUndiagnosedSource>),
    NoEntry(EntryGap),
}

/// The entry module that a request names, and the module that stops it: the
/// entry, or a package above it.
#[derive(Debug, Eq, PartialEq, serde::Serialize)]
pub(in crate::backend_process::owner_scans) struct EntryGap {
    pub(in crate::backend_process::owner_scans) entry: String,
    pub(in crate::backend_process::owner_scans) module: String,
    pub(in crate::backend_process::owner_scans) cause: EntryGapCause,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::backend_process::owner_scans) enum EntryGapCause {
    /// The search finds no source.
    Absent,
    /// The source policy of the request does not admit it.
    Excluded,
    /// The name is no dotted run of identifiers.
    Name,
    /// A package runs by its `__main__` module, and it has none.
    Package,
}

impl EntryGap {
    fn new(entry: &ModuleName, module: &ModuleName, cause: EntryGapCause) -> Self {
        Self {
            entry: entry.as_str().to_owned(),
            module: module.as_str().to_owned(),
            cause,
        }
    }

    /// A selector whose value is no name of a module.
    fn no_name(selector: &wire::ProgramEntrySelector) -> Self {
        Self {
            entry: selector.value.clone(),
            module: selector.value.clone(),
            cause: EntryGapCause::Name,
        }
    }

    fn unprovided(entry: &ModuleName, package: &str, answer: SourceAdmission) -> Self {
        Self {
            entry: entry.as_str().to_owned(),
            module: package.to_owned(),
            cause: match answer {
                SourceAdmission::PolicyExcluded => EntryGapCause::Excluded,
                _ => EntryGapCause::Absent,
            },
        }
    }
}

impl std::fmt::Display for EntryGap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { entry, module, .. } = self;
        match self.cause {
            EntryGapCause::Absent if entry == module => {
                write!(f, "Entry module not found: {entry}")
            }
            EntryGapCause::Absent => write!(f, "Entry module {entry} has no provider for {module}"),
            EntryGapCause::Excluded => {
                write!(
                    f,
                    "Entry module {entry} is excluded by the source policy: {module}"
                )
            }
            EntryGapCause::Name => write!(f, "invalid filesystem module name: {entry}"),
            EntryGapCause::Package => write!(f, "No module named {entry}.__main__"),
        }
    }
}

impl OwnerSession {
    pub(super) fn check_filesystem_consumer(
        &self,
        request: &wire::ProgramRevisionRequest,
    ) -> Result<(), String> {
        if self.operation == Some(request.operation)
            && self.program.staged_filesystem.is_some()
            && (Some(request.revision) != self.program.revision
                || request.previous != self.program.revision)
        {
            return Err(
                "cannot replace the sources or schedule of a held filesystem revision".into(),
            );
        }
        Ok(())
    }

    // The shared owner never holds a lock during I/O, graph construction
    // or response serialization. A concurrent winner keeps its revision.
    #[cfg(molt_backend_daemon)]
    pub(in crate::backend_process) fn observe_graph(
        &mut self,
        workspace: &std::sync::Mutex<FilesystemState>,
    ) {
        let mut current = workspace
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.filesystem.admitted = current.admitted.clone();
        std::mem::swap(&mut self.filesystem.scans, &mut current.scans);
    }

    #[cfg(molt_backend_daemon)]
    pub(in crate::backend_process) fn accept_graph(
        &mut self,
        workspace: &std::sync::Mutex<FilesystemState>,
    ) {
        if let Some(staged) = &self.program.staged_filesystem {
            let mut current = workspace
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if staged.extends(&current) {
                current.admitted = Some(Arc::clone(&staged.sources));
                std::mem::swap(&mut current.scans, &mut self.filesystem.scans);
            }
        }
    }

    /// After lowering and linking, let the output owner hold its destination
    /// locks before consuming the source fence. Rejection leaves the last
    /// admitted graph in place.
    pub(super) fn publish_filesystem_revision<T>(
        &mut self,
        staged: StagedFilesystemRevision,
        publish: impl for<'a> FnOnce(
            FilesystemOutputFence<'a>,
        ) -> Result<ValidatedFilesystemOutput<'a, T>, String>,
    ) -> Result<T, String> {
        if self.operation != Some(staged.operation) || !staged.extends(&self.filesystem) {
            return Err("filesystem graph has been superseded".into());
        }
        let ValidatedFilesystemOutput(product, _) =
            publish(FilesystemOutputFence(&staged.sources))?;
        let product = product?;
        // Several module names can share a parsed file. Keep the accepted
        // physical paths and parsed generations instead of counting names.
        let sources = staged
            .sources
            .sources
            .values()
            .map(|source| (source.capture.path(), Arc::as_ptr(&source.input.source)))
            .collect::<HashSet<_>>();
        self.revisions.slots.retain(|view, revision| {
            view.target == staged.sources.target
                && matches!(&view.slot, super::SourceSlot::Path(path)
                    if sources.contains(&(Path::new(path), Arc::as_ptr(&revision.source))))
        });
        self.filesystem.admitted = Some(staged.sources);
        Ok(product)
    }
}

fn absolute_path(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(format!("filesystem search root must be absolute: {value}"));
    }
    Ok(path)
}

/// A request's admitted directories. A root's index is its identity on the
/// wire; its path only says where to read. Locations are matched against the
/// physical path, as the resolver and source capture report them.
struct RootTable {
    roots: Vec<(wire::ProgramRootKind, PathBuf)>,
    physical: Vec<PathBuf>,
}

impl RootTable {
    fn source_location(
        &self,
        file: &Path,
        package: bool,
    ) -> Result<wire::ProgramFilesystemModule, String> {
        Ok(wire::ProgramFilesystemModule {
            kind: if package {
                wire::ProgramModuleKind::Package
            } else {
                wire::ProgramModuleKind::Source
            },
            location: Some(self.locate(file)?),
            diagnostic: None,
            codegen_refusal: None,
            raw_sha256: None,
            syntax_sha256: None,
            portions: Vec::new(),
            provider: None,
            premise: None,
        })
    }

    fn namespace_location(
        &self,
        paths: &[PathBuf],
    ) -> Result<wire::ProgramFilesystemModule, String> {
        let portions = paths
            .iter()
            .map(|path| self.locate(path))
            .collect::<Result<_, _>>()?;
        Ok(wire::ProgramFilesystemModule {
            diagnostic: None,
            codegen_refusal: None,
            kind: wire::ProgramModuleKind::Namespace,
            location: None,
            raw_sha256: None,
            syntax_sha256: None,
            portions,
            premise: None,
            provider: Some(wire::ProgramProviderKind::Namespace),
        })
    }

    fn new(roots: &[wire::ProgramRoot]) -> Result<Self, String> {
        let roots = roots
            .iter()
            .map(|root| Ok((root.kind, absolute_path(&root.path)?)))
            .collect::<Result<Vec<_>, String>>()?;
        if roots
            .iter()
            .filter(|(kind, _)| *kind == wire::ProgramRootKind::Stdlib)
            .count()
            > 1
        {
            return Err("filesystem discovery admits one stdlib root".into());
        }
        let physical = roots
            .iter()
            .map(|(_, root)| match host::physical(root) {
                Host::Present(physical) => Ok(physical),
                // The search says whose root is not there.
                Host::Absent => Ok(root.clone()),
                Host::Fault(fault) => Err(format!("source root {fault}")),
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self { roots, physical })
    }

    fn root(&self, index: u32) -> Result<&(wire::ProgramRootKind, PathBuf), String> {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.roots.get(index))
            .ok_or_else(|| format!("unknown filesystem root {index}"))
    }

    /// The one place that says whose each kind of root is. An alias has the owner
    /// of the directory that it names.
    fn search_root(&self, index: u32) -> Result<SearchRoot, String> {
        use wire::ProgramRootKind::{Alias, External, Program, Search, Stdlib, Upstream};
        let (kind, path) = self.root(index)?;
        let owner = match kind {
            Stdlib | Upstream => RootOwner::Toolchain,
            Alias if self.stdlib() == Some(path) => RootOwner::Toolchain,
            Alias | External | Program | Search => RootOwner::Program,
        };
        Ok(SearchRoot {
            path: path.clone(),
            owner,
        })
    }

    fn search_roots(&self, indexes: &[u32]) -> Result<Vec<SearchRoot>, String> {
        indexes
            .iter()
            .map(|&index| self.search_root(index))
            .collect()
    }

    fn kind_path(&self, index: u32, kind: wire::ProgramRootKind) -> Result<&Path, String> {
        let (root_kind, path) = self.root(index)?;
        if *root_kind != kind {
            return Err(format!("filesystem root {index} is not a {kind:?} root"));
        }
        Ok(path)
    }

    /// Where the resolver reports files under root `index` of `kind`.
    fn kind_physical(&self, index: u32, kind: wire::ProgramRootKind) -> Result<&Path, String> {
        self.kind_path(index, kind)?;
        Ok(&self.physical[index as usize])
    }

    fn stdlib(&self) -> Option<&Path> {
        self.roots
            .iter()
            .find(|(kind, _)| *kind == wire::ProgramRootKind::Stdlib)
            .map(|(_, path)| path.as_path())
    }

    fn physical_of(&self, kind: wire::ProgramRootKind) -> Vec<PathBuf> {
        self.roots
            .iter()
            .zip(&self.physical)
            .filter(|((root_kind, _), _)| *root_kind == kind)
            .map(|(_, physical)| physical.clone())
            .collect()
    }

    fn index_of(&self, directory: &Path) -> Option<u32> {
        self.physical
            .iter()
            .position(|root| root == directory)
            .and_then(|index| u32::try_from(index).ok())
    }

    /// The deepest root that holds `path`, and the path below it with `/`
    /// separators.
    fn relative<'a>(&self, path: &'a Path) -> Result<(u32, &'a Path), String> {
        let (index, relative) = self
            .physical
            .iter()
            .enumerate()
            .filter_map(|(index, root)| {
                Some((
                    index,
                    root.components().count(),
                    path.strip_prefix(root).ok()?,
                ))
            })
            .max_by_key(|&(_, depth, _)| depth)
            .map(|(index, _, relative)| (index, relative))
            .ok_or_else(|| format!("{} lies under no admitted root", path.display()))?;
        if relative.to_str().is_none() {
            return Err(format!("non-UTF-8 source path {}", path.display()));
        }
        Ok((
            u32::try_from(index).map_err(|_| "filesystem root index overflow")?,
            relative,
        ))
    }

    fn locate(&self, path: &Path) -> Result<wire::ProgramRootPath, String> {
        let (root, relative) = self.relative(path)?;
        let relative_path = relative
            .components()
            .map(|part| {
                part.as_os_str()
                    .to_str()
                    .ok_or_else(|| format!("non-UTF-8 source path {}", path.display()))
            })
            .collect::<Result<Vec<_>, String>>()?
            .join("/");
        Ok(wire::ProgramRootPath {
            root,
            relative_path,
        })
    }
}

/// Derive three orders from the admitted authorities. A sealed SDK
/// package owns absent children as well. A target C provider can also
/// have an ordinary implementation. The toolchain follows the program.
fn apply_sdk_search(
    plan: &mut SearchPlan,
    sdk: &Path,
    policy: &wire::ProgramSdkSearch,
    target: TargetMinor,
    roots: &RootTable,
) -> Result<(), String> {
    plan.find_extensions(policy.extension_suffixes.clone());
    let toolchain = module_name(&policy.toolchain_package)?;
    let tests = module_name(&policy.regression_package)?;
    let fixtures = module_name(&policy.regression_data)?;
    if fixtures == tests || !fixtures.starts_with(&tests) {
        return Err("regression data must belong to the regression package".into());
    }
    // A root the target release lacks takes no SDK candidate. User sources
    // still resolve under normal precedence.
    let absent = absent_sdk_roots(target)?;
    let present = |name: &ModuleName| !absent.iter().any(|root| name.starts_with(root));
    // UpstreamStdlib orders indexed members. The SDK supplies C glue and
    // compiler-private support for the remaining names.
    let pinned: BTreeSet<_> = inventory(target.minor())
        .map(|(_, members)| members)
        .unwrap_or_default()
        .iter()
        .map(|member| module_name(member.name))
        .collect::<Result<_, _>>()?;
    let modules: BTreeSet<_> = module_names(&policy.stdlib_modules)?
        .into_iter()
        .filter(|name| present(name) && !pinned.contains(name))
        .collect();
    let mut preferred: BTreeSet<_> = module_names(&policy.extension_modules)?
        .into_iter()
        .filter(|name| {
            present(name)
                && !pinned.contains(name)
                && !name.starts_with(&toolchain)
                && !name.ancestors().any(|parent| modules.contains(&parent))
        })
        .collect();
    if modules.contains(&tests) {
        preferred.insert(fixtures.clone());
    }
    let sealed = modules
        .iter()
        .filter(|name| {
            !name.starts_with(&toolchain)
                && !(policy.use_checkout_tests && **name == tests)
                && !preferred.contains(*name)
                && !name
                    .ancestors()
                    .skip(1)
                    .any(|parent| modules.contains(&parent))
        })
        .cloned();
    let sources = sdk
        .parent()
        .and_then(Path::parent)
        .ok_or("SDK is missing its toolchain source directory")?;
    // An automatic project src can coincide with the compiler distribution.
    // Only an independently admitted external directory (e.g. site-packages)
    // supplies unrelated packages. Neither grants the compiler's children.
    let subtree = |name| (name, SearchExtent::Subtree);
    let mut program_first = plan.default_roots().to_vec();
    program_first.retain(|root| root.path != sources);
    match roots
        .index_of(sources)
        .map(|index| roots.root(index))
        .transpose()?
    {
        Some((wire::ProgramRootKind::External, _)) => plan
            .restrict_packages([subtree(toolchain.clone())], program_first.clone())
            .map_err(|error| error.to_string())?,
        _ => plan.remove_default_root(sources),
    }
    let mut sdk_first = vec![SearchRoot::toolchain(sdk)];
    sdk_first.extend(
        plan.default_roots()
            .iter()
            .filter(|root| root.path != sdk)
            .cloned(),
    );
    program_first.push(SearchRoot::toolchain(sources));
    let allowed = std::iter::once((toolchain.clone(), SearchExtent::Module)).chain(
        module_names(&policy.guest_sources)?
            .into_iter()
            .map(subtree),
    );
    let without_sdk: Vec<_> = plan
        .default_roots()
        .iter()
        .filter(|root| root.path != sdk)
        .cloned()
        .collect();
    plan.restrict_packages(sealed.map(subtree), vec![SearchRoot::toolchain(sdk)])
        .and_then(|()| plan.restrict_packages(preferred.into_iter().map(subtree), sdk_first))
        .and_then(|()| plan.restrict_packages(allowed, program_first))
        .and_then(|()| plan.restrict_packages(absent.into_iter().map(subtree), without_sdk))
        .map_err(|error| error.to_string())
}

fn module_name(value: &str) -> Result<ModuleName, String> {
    ModuleName::new(value).ok_or_else(|| format!("invalid filesystem module name: {value}"))
}

/// The stdlib roots the target release lacks.
fn absent_sdk_roots(target: TargetMinor) -> Result<Vec<ModuleName>, String> {
    crate::backend_process::stdlib_members_generated::absent_stdlib_roots(target.minor())
        .iter()
        .copied()
        .map(module_name)
        .collect()
}

fn module_names(values: &[String]) -> Result<Vec<ModuleName>, String> {
    values.iter().map(|value| module_name(value)).collect()
}

fn digest(bytes: &[u8]) -> Result<[u8; 32], String> {
    bytes
        .try_into()
        .map_err(|_| "expected a SHA-256 digest".into())
}

/// A source key is the lowercase hex of its SHA-256.
fn hex_digest(text: &str) -> Result<[u8; 32], String> {
    let invalid = || format!("source key is not a SHA-256 hex digest: {text}");
    let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
        return Err(invalid());
    };
    if pairs.len() != 32 {
        return Err(invalid());
    }
    let nibble = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut digest = [0; 32];
    for (slot, &[high, low]) in digest.iter_mut().zip(pairs) {
        *slot = (nibble(high).ok_or_else(invalid)? << 4) | nibble(low).ok_or_else(invalid)?;
    }
    Ok(digest)
}

fn sdk_members(
    members: Option<&[wire::ProgramSdkMember]>,
) -> Result<Option<BTreeMap<PathBuf, [u8; 32]>>, String> {
    use std::path::Component;
    let Some(members) = members else {
        return Ok(None);
    };
    let mut result = BTreeMap::new();
    for member in members {
        let path = PathBuf::from(&member.relative_path);
        if member.relative_path.is_empty()
            || path
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
            || result.insert(path, digest(&member.sha256)?).is_some()
        {
            return Err(format!(
                "invalid or duplicate SDK member: {}",
                member.relative_path
            ));
        }
    }
    Ok(Some(result))
}

fn fixed_providers(
    values: &[wire::ProgramFixedProvider],
    native: &native_support::NativeSupport,
) -> Result<BTreeMap<String, FixedProvider>, String> {
    use wire::ProgramProviderKind::*;
    let mut result = BTreeMap::new();
    let mut refusals = BTreeSet::new();
    for value in values {
        let name = module_name(&value.name)?;
        let mut names = BTreeSet::from([name]);
        let provider = match (
            value.kind,
            value.sha256.as_deref(),
            value.runtime_imports.as_slice(),
            value.python_exports.as_slice(),
        ) {
            (RuntimeOnly, None, [], []) => FixedProvider::RuntimeOnly,
            (PolicyExcluded, None, [], []) => FixedProvider::PolicyExcluded,
            (RefusedNativeArtifact, None, [], []) => {
                refusals.insert(value.name.as_str());
                continue;
            }
            (NativeArtifact, Some(bytes), imports, exports) => {
                let digest = digest(bytes)?;
                names.extend(
                    module_names(exports)?
                        .into_iter()
                        .filter(|name| native.provides_export(name)),
                );
                FixedProvider::NativeArtifact {
                    body: NativeBody::Artifact(digest),
                    runtime_imports: module_names(imports)?.into(),
                }
            }
            (PinnedC, Some(bytes), imports, []) => FixedProvider::NativeArtifact {
                body: NativeBody::PinnedC(digest(bytes)?),
                runtime_imports: module_names(imports)?.into(),
            },
            (Namespace | RefusedSource, _, _, _) => {
                return Err(format!("{} cannot be a fixed provider", value.name));
            }
            _ => return Err(format!("invalid fixed provider for {}", value.name)),
        };
        for name in names {
            if result
                .insert(name.as_str().to_owned(), provider.clone())
                .is_some()
            {
                return Err(format!("duplicate fixed provider {}", name.as_str()));
            }
        }
    }
    // A qualified artifact wins over a rejected candidate for the same
    // import. A name with only rejected candidates still blocks source lookup.
    for name in refusals {
        match result.get(name) {
            Some(FixedProvider::NativeArtifact {
                body: NativeBody::Artifact(_),
                ..
            }) => continue,
            Some(_) => return Err(format!("duplicate fixed provider {name}")),
            None => {}
        }
        result.insert(
            name.to_owned(),
            FixedProvider::NativeArtifact {
                body: NativeBody::Refused,
                runtime_imports: Arc::default(),
            },
        );
    }
    Ok(result)
}

#[derive(Clone)]
pub(super) struct DiscoveryRequest<'a> {
    plan: &'a SearchPlan,
    entries: Vec<DiscoveryEntry>,
    support: SupportRoots<'a>,
    target: TargetMinor,
    platform: Option<&'a str>,
    prior: Option<&'a DiscoveredSources>,
    fixed: &'a BTreeMap<String, FixedProvider>,
    admission: &'a SourceAdmissionPolicy,
    sdk_sources: SdkSources<'a>,
    plan_lowering: bool,
    /// Semantic identity of the diagnostic producer, including its grammar and
    /// codec policy. An authority change invalidates refusals, not parsed bodies.
    diagnostic_authority: [u8; 32],
}

/// An entry rejection belongs to the input that does not produce a program.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum DiscoveryError {
    Input(String),
    RejectedEntry {
        name: String,
        filename: PathBuf,
        owner: RootOwner,
        diagnostic: Arc<SourceDiagnostic>,
        capture: Arc<SourceCapture>,
    },
    NoEntry(EntryGap),
    /// As [`Admission::Unprovided`].
    Unprovided {
        module: String,
        gap: image::ProviderGap,
    },
}

impl DiscoveryError {
    /// The entry, or a package above it, has no provider. An image gives the
    /// cause that an import of the same module has.
    fn entry<I: SourceDemand>(module: &str, failure: ProviderFailure) -> Self {
        if I::SETTLE_GRAPH {
            return Self::Input(failure.into());
        }
        Self::Unprovided {
            module: module.to_owned(),
            gap: failure.into(),
        }
    }

    fn entry_lookup<I: SourceDemand>(name: &str, error: LookupError) -> Self {
        if I::SETTLE_GRAPH {
            return Self::Input(error.to_string());
        }
        let failure = ProviderFailure::Lookup {
            name: name.to_owned(),
            error,
        };
        Self::entry::<I>(name, failure)
    }
}

impl From<String> for DiscoveryError {
    fn from(message: String) -> Self {
        Self::Input(message)
    }
}

impl From<&str> for DiscoveryError {
    fn from(message: &str) -> Self {
        Self::Input(message.into())
    }
}

impl std::fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input(message) => f.write_str(message),
            Self::NoEntry(gap) => gap.fmt(f),
            Self::Unprovided { module, gap } => f.write_str(&gap.text(module)),
            Self::RejectedEntry {
                name,
                filename,
                diagnostic,
                ..
            } => {
                let SourceDiagnostic::Syntax(diagnostic) = diagnostic.as_ref() else {
                    return write!(
                        f,
                        "{}: source code generation refused module {name}",
                        filename.display()
                    );
                };
                let message = match &diagnostic.args {
                    SyntaxErrorArgs::Message(message)
                    | SyntaxErrorArgs::Located { message, .. } => message,
                };
                let exception = match diagnostic.kind {
                    SyntaxErrorKind::Syntax => "SyntaxError",
                    SyntaxErrorKind::Indentation => "IndentationError",
                    SyntaxErrorKind::Tab => "TabError",
                };
                write!(
                    f,
                    "{}: {exception}: {message} (module {name})",
                    filename.display()
                )
            }
        }
    }
}

impl std::error::Error for DiscoveryError {}

enum EntrySelection<'a> {
    File(&'a Path, &'a FileEntry),
    Module(&'a [(ModuleName, ModuleEntry)]),
}

impl<I> DiscoveryStage<'_, I> {
    fn rejected_entry(
        &self,
        name: String,
        cwd: &Path,
        target: TargetMinor,
        plan: &SearchPlan,
        selection: EntrySelection<'_>,
    ) -> DiscoveryError {
        let rejected = &self.refused[name.as_str()];
        if let Err(error) = (|| -> Result<(), String> {
            if let EntrySelection::Module(entries) = selection {
                let mut resolver =
                    FilesystemResolver::new(cwd, target).map_err(|error| error.to_string())?;
                let search = resolver.search_plan(plan);
                validate_module_entries(&search, entries)?;
                let current = search.resolve(&name).map_err(|error| error.to_string())?;
                if !matches!(current, FilesystemProvider::Source { file, is_package, .. }
                    if file == rejected.capture.path() && is_package == rejected.is_package)
                {
                    return Err(format!(
                        "entry source provider changed during diagnosis: {name}"
                    ));
                }
            } else if let EntrySelection::File(selector, admitted) = selection {
                validate_file_entry(
                    plan,
                    cwd,
                    self.sdk_sources.source_root(),
                    selector,
                    admitted,
                    None,
                )?;
            }
            if !rejected.capture.is_current() {
                return Err(format!(
                    "source changed during diagnosis: {}",
                    rejected.capture.path().display()
                ));
            }
            Ok(())
        })() {
            return error.into();
        }
        DiscoveryError::RejectedEntry {
            name,
            filename: rejected
                .view
                .logical_filename
                .as_deref()
                .unwrap_or_else(|| rejected.capture.path())
                .to_path_buf(),
            owner: rejected.owner,
            diagnostic: Arc::clone(&rejected.diagnostic),
            capture: Arc::clone(&rejected.capture),
        }
    }
}

/// The product resolver after entry and support admission. No import wave
/// has run. A requested module retains the exact tree and slot of its capture.
struct SourceSearch<'a, P, I = Input> {
    session: &'a mut OwnerSession,
    stage: DiscoveryStage<'a, I>,
    search: PlannedSearch<'a>,
    target: TargetMinor,
    source_policy: P,
    cwd: PathBuf,
    plan: &'a SearchPlan,
    entry_modules: Vec<(ModuleName, ModuleEntry)>,
    entry_files: Vec<(PathBuf, FileEntry)>,
}

/// Selection facts owned by the same revision, independent of which
/// operation consumes the sources.
pub(super) struct AdmittedRoots<'a> {
    pub(super) entry_names: Vec<String>,
    root_slots: Vec<ModuleId>,
    support_roots: BTreeMap<SupportRole, BTreeSet<ModuleId>>,
    support: SupportRoots<'a>,
    platform: Option<&'a str>,
    plan_lowering: bool,
    parses: usize,
    parse_us: u64,
    bind_us: u64,
}

#[cfg(test)]
pub(super) fn discover(
    session: &mut OwnerSession,
    resolver: &mut FilesystemResolver,
    request: DiscoveryRequest<'_>,
    // A located source may be excluded before it is opened. An error aborts
    // the revision and never becomes a missing provider.
    source_policy: impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
    diagnose: impl FnMut(&SourceCapture) -> Option<SourceAssessment>,
) -> Result<DiscoveredSources, DiscoveryError> {
    with_sources(session, resolver, request, source_policy, diagnose, settle)
}

fn with_sources<T, P, I: SourceDemand>(
    session: &mut OwnerSession,
    resolver: &mut FilesystemResolver,
    request: DiscoveryRequest<'_>,
    mut source_policy: P,
    mut diagnose: impl FnMut(&SourceCapture) -> Option<SourceAssessment>,
    operation: impl FnOnce(SourceSearch<'_, P, I>, AdmittedRoots<'_>) -> Result<T, DiscoveryError>,
) -> Result<T, DiscoveryError>
where
    P: FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
{
    if I::SETTLE_GRAPH
        && let Some(stream) = session.revisions.profile.clone()
    {
        session
            .evaluation
            .observe_solves(move |solve, elapsed| match solve {
                SolveEvent::Initializer { source, context } => CompilerEvent::new(
                    CompilerStage::Initializer,
                    Unit::Initializer {
                        module: source.module().unwrap_or("<string>"),
                        context,
                    },
                    elapsed,
                    WorkResult::Computed,
                )
                .emit(&stream),
                SolveEvent::Demand { catalog, work } => CompilerEvent::new(
                    CompilerStage::Demand,
                    Unit::Demand {
                        catalog,
                        reached: work.reached,
                        solves: work.solves,
                        rounds: work.rounds,
                        unit_visits: work.unit_visits,
                        propagation_us: work.propagation_us,
                        local_us: work.local_us,
                        initializer_us: work.initializer_us,
                        owner_us: work.owner_us,
                        owner_evaluations: work.owner_evaluations,
                        contextual_evaluations: work.contextual_evaluations,
                        carry_us: work.carry_us,
                        capture_us: work.capture_us,
                        finish_us: work.finish_us,
                        profile_us: work.profile_us,
                    },
                    elapsed,
                    WorkResult::Computed,
                )
                .emit(&stream),
            });
    }
    let DiscoveryRequest {
        plan,
        entries,
        support,
        target,
        platform,
        prior,
        fixed,
        admission,
        sdk_sources,
        plan_lowering,
        diagnostic_authority,
    } = request;
    if resolver.target() != target {
        return Err("filesystem resolver and compiler target disagree".into());
    }
    let cwd = resolver.cwd().to_path_buf();
    let mut key = CompilationCacheKey::new(b"resident-filesystem-resolver-scope");
    key.field(
        b"cwd",
        cwd.to_str()
            .ok_or("non-UTF-8 resolver working directory")?
            .as_bytes(),
    );
    key.field(b"target", &[target.minor()]);
    if let Some(platform) = platform {
        key.field(b"platform", platform.as_bytes());
    }
    for (package, extent, roots) in
        std::iter::once(("", SearchExtent::Subtree, plan.default_roots()))
            .chain(plan.package_roots())
    {
        key.field(
            match extent {
                SearchExtent::Module => b"module",
                SearchExtent::Subtree => b"package",
            },
            package.as_bytes(),
        );
        for root in roots {
            let path = (root.path.to_str())
                .ok_or_else(|| format!("non-UTF-8 resolver root {}", root.path.display()))?;
            key.field(b"root", path.as_bytes());
            key.field(b"owner", &[root.owner as u8]);
        }
    }
    // The same path can be an ordinary alias or a required frozen
    // source. Only the latter closes lookup of ordinary descendants.
    if let Some(upstream) = &admission.upstream {
        key.field(b"upstream-release", upstream.release.as_bytes());
    }
    for (name, root) in plan.package_aliases() {
        let path = (root.path.to_str())
            .ok_or_else(|| format!("non-UTF-8 resolver alias root {}", root.path.display()))?;
        key.field(b"alias-name", name.as_str().as_bytes());
        key.field(b"alias-root", path.as_bytes());
        key.field(b"alias-owner", &[root.owner as u8]);
    }
    for name in plan.withheld_packages() {
        key.field(b"withheld", name.as_str().as_bytes());
    }
    let context = key.finish_hex();
    let next_slot = prior.map_or(0, |prior| prior.next_slot);
    let prior = prior.filter(|prior| prior.context == context);
    let parses = session.revisions.parses;
    let parse_us = session.revisions.parse_us;
    let bind_us = session.revisions.bind_us;
    let mut stage = DiscoveryStage::<I> {
        source_reads: 0,
        read_us: 0,
        provider_requests: 0,
        sources: BTreeMap::new(),
        texts: ProgramTextSources::default(),
        refused: BTreeMap::new(),
        namespaces: BTreeMap::new(),
        native_artifacts: BTreeMap::new(),
        providers: BTreeMap::new(),
        resolved: BTreeMap::new(),
        work: VecDeque::new(),
        scheduled: BTreeSet::new(),
        star_readers: BTreeMap::new(),
        value_readers: BTreeMap::new(),
        entry_slots: BTreeSet::new(),
        external_entries: support.explicit,
        entry_packages: BTreeSet::new(),
        closed_native_imports: BTreeSet::new(),
        closed_upstream_imports: BTreeSet::new(),
        context,
        next_slot,
        prior,
        fixed,
        sdk_sources,
        admission,
        diagnostic_authority,
        diagnose: &mut diagnose,
    };
    let search = resolver.search_plan(plan);
    let mut root_slots =
        Vec::with_capacity(entries.len() + support.core.len() + support.explicit.len());
    let mut support_roots: BTreeMap<SupportRole, BTreeSet<ModuleId>> = BTreeMap::new();
    let mut entry_modules = Vec::new();
    let mut entry_files = Vec::new();
    let mut entry_names = Vec::new();
    for entry in entries {
        let mut parents = Vec::new();
        let (source, policy, selection) = match entry {
            DiscoveryEntry::File(selector) => {
                let selected = plan
                    .file_entry(&cwd, &selector, stage.sdk_sources.source_root(), None)
                    .map_err(|error| {
                        let name = selector.display().to_string();
                        DiscoveryError::entry_lookup::<I>(&name, error)
                    })?;
                let name = selected.name.as_str();
                let unprovided = |failure| DiscoveryError::entry::<I>(name, failure);
                stage.admit_image_source(name).map_err(unprovided)?;
                // The caller named this file, so it is the program's.
                let owner = RootOwner::Program;
                let Some(binding) = source_policy(name, &selected.file, selected.is_package)
                    .map_err(|error| unprovided(ProviderFailure::Unread { owner, error }))?
                else {
                    return Err(format!(
                        "Entry file {} is excluded by the source policy",
                        selector.display()
                    )
                    .into());
                };
                let source = SelectedSource {
                    name: selected.name.clone(),
                    path: selected.file.clone(),
                    owner,
                    is_package: selected.is_package,
                };
                entry_files.push((selector, selected));
                let (selector, admitted) = entry_files.last().expect("file entry was admitted");
                (source, binding, EntrySelection::File(selector, admitted))
            }
            DiscoveryEntry::Module(request) => {
                for parent in import_ancestors(request.as_str()) {
                    let answer = stage
                        .resolve_provider(
                            session,
                            &search,
                            target,
                            &mut source_policy,
                            parent,
                            ProviderUse::Entry,
                        )
                        .map_err(|failure| DiscoveryError::entry::<I>(parent, failure))?;
                    match answer {
                        SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => {
                            return Err(stage.rejected_entry(
                                parent.to_owned(),
                                &cwd,
                                target,
                                plan,
                                EntrySelection::Module(&[]),
                            ));
                        }
                        SourceAdmission::ObservedAbsent | SourceAdmission::PolicyExcluded => {
                            let gap = EntryGap::unprovided(&request, parent, answer);
                            return Err(stage.no_entry(&search, gap));
                        }
                        _ => parents.push((parent.to_owned(), answer)),
                    }
                }
                let admitted = search
                    .module_entry(&request)
                    .map_err(|error| DiscoveryError::entry_lookup::<I>(request.as_str(), error))?
                    .ok_or_else(|| {
                        let cause = EntryGapCause::Absent;
                        stage.no_entry(&search, EntryGap::new(&request, &request, cause))
                    })?;
                let main = format!("{request}.__main__");
                if !I::SETTLE_GRAPH && admitted.name == request {
                    let failure = match stage.missing(&search, &main) {
                        Ok(None) => None,
                        Ok(Some(path)) => Some(ProviderFailure::Missing(path)),
                        Err(failure) => Some(failure),
                    };
                    if let Some(failure) = failure {
                        return Err(DiscoveryError::entry::<I>(&main, failure));
                    }
                }
                let name = admitted.name.as_str();
                if name != request.as_str() {
                    let parent = request.as_str();
                    let answer = stage
                        .resolve_provider(
                            session,
                            &search,
                            target,
                            &mut source_policy,
                            parent,
                            ProviderUse::Entry,
                        )
                        .map_err(|failure| DiscoveryError::entry::<I>(parent, failure))?;
                    match answer {
                        SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => {
                            return Err(stage.rejected_entry(
                                parent.to_owned(),
                                &cwd,
                                target,
                                plan,
                                EntrySelection::Module(&[(request, admitted)]),
                            ));
                        }
                        SourceAdmission::ObservedAbsent | SourceAdmission::PolicyExcluded => {
                            let gap = EntryGap::unprovided(&request, parent, answer);
                            return Err(stage.no_entry(&search, gap));
                        }
                        _ => parents.push((parent.to_owned(), answer)),
                    }
                }
                let owner = admitted.owner;
                let unprovided = |failure| DiscoveryError::entry::<I>(name, failure);
                stage.admit_image_source(name).map_err(unprovided)?;
                let Some(binding) = source_policy(name, &admitted.file, admitted.is_package)
                    .map_err(|error| unprovided(ProviderFailure::Unread { owner, error }))?
                else {
                    let cause = EntryGapCause::Excluded;
                    return Err(DiscoveryError::NoEntry(EntryGap::new(
                        &request,
                        &admitted.name,
                        cause,
                    )));
                };
                let source = SelectedSource {
                    name: name.to_owned(),
                    path: admitted.file.clone(),
                    owner,
                    is_package: admitted.is_package,
                };
                entry_modules.push((request, admitted));
                let admitted = entry_modules.last().expect("module entry was admitted");
                (
                    source,
                    binding,
                    EntrySelection::Module(std::slice::from_ref(admitted)),
                )
            }
        };
        let name = source.name.clone();
        let SourceAdmission::Admitted(id) = stage
            .admit_source(session, target, source, policy)
            .map_err(|failure| DiscoveryError::entry::<I>(&name, failure))?
        else {
            return Err(stage.rejected_entry(name, &cwd, target, plan, selection));
        };
        if let Some(root) = match selection {
            EntrySelection::File(_, entry) => entry.package_root.as_ref(),
            EntrySelection::Module(entries) => entries
                .last()
                .and_then(|(_, entry)| entry.package_root.as_ref()),
        } {
            stage.entry_packages.insert(root.clone());
        }
        for (parent, answer) in parents {
            stage
                .providers
                .entry(id)
                .or_default()
                .entry(parent.as_str().into())
                .or_insert(answer);
            if let SourceAdmission::Admitted(parent_id) = answer {
                root_slots.push(parent_id);
                stage.schedule_initializer(&parent, parent_id);
            }
        }
        root_slots.push(id);
        stage.entry_slots.insert(id);
        entry_names.push(name.clone());
        stage.schedule_initializer(&name, id);
    }
    for (role, seeds) in [
        (SupportRole::Explicit, support.explicit),
        (SupportRole::Core, support.core),
    ] {
        for seed in seeds {
            let id = stage.add_support_root(
                session,
                &search,
                target,
                &mut source_policy,
                &mut root_slots,
                seed,
            )?;
            support_roots.entry(role).or_default().insert(id);
        }
    }
    operation(
        SourceSearch {
            session,
            stage,
            search,
            target,
            source_policy,
            cwd,
            plan,
            entry_modules,
            entry_files,
        },
        AdmittedRoots {
            entry_names,
            root_slots,
            support_roots,
            support,
            platform,
            plan_lowering,
            parses,
            parse_us,
            bind_us,
        },
    )
}

fn settle<P>(
    sources: SourceSearch<'_, P>,
    roots: AdmittedRoots<'_>,
) -> Result<DiscoveredSources, DiscoveryError>
where
    P: FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
{
    let SourceSearch {
        session,
        mut stage,
        search,
        target,
        mut source_policy,
        cwd,
        plan,
        entry_modules,
        entry_files,
    } = sources;
    let AdmittedRoots {
        entry_names,
        mut root_slots,
        mut support_roots,
        support,
        platform,
        plan_lowering,
        parses,
        parse_us,
        bind_us,
    } = roots;
    let prior = stage.prior;
    let diagnostic_authority = stage.diagnostic_authority;
    let mut work = super::DiscoveryWork::default();
    let before = session.filesystem.scans.demand_solves();
    let local_solves = session.filesystem.scans.local_solves();
    let local_us = session.filesystem.scans.local_us();
    let mut reached_writes = namespace::ReachedWrites::default();
    // Provider discovery starts narrow even on edits. Reuse local answers
    // across all its catalogs, without seeding any prior reachability.
    let mut sequence = ProviderSequence::start(&mut session.filesystem.scans);
    let empty = ProviderSequence::default();
    let previous = prior.map_or(&empty, |sources| &sources.sequence);
    let mut native_premise = None;
    let mut runtime_roots = HashSet::default();
    loop {
        stage.close_initializers(session, &search, target, platform, &mut source_policy)?;
        // Extension code is opaque at admission. Include its writes before
        // solving import demands, including any newly admitted support roots.
        let scope = (stage.native_artifacts.len(), stage.sources.len());
        if scope.0 != 0 && native_premise != Some(scope) {
            let start = Instant::now();
            namespace::close(
                &mut stage,
                &support_roots,
                &mut reached_writes,
                None,
                session.revisions.profile.as_ref(),
            )?;
            work.namespace_passes += 1;
            work.namespace_us += start.elapsed().as_micros() as u64;
            native_premise = Some(scope);
        }
        let start = Instant::now();
        let action = stage.with_catalog(target, platform, |catalog| {
            sequence
                .advance(
                    &mut session.filesystem.scans,
                    catalog,
                    &root_slots,
                    &mut session.evaluation,
                    previous,
                )
                .map_err(|error| format!("filesystem source demand: {error:?}"))
        })?;
        work.settling_passes += 1;
        work.provider_us += start.elapsed().as_micros() as u64;
        let answer = match action {
            CatalogAction::Resolve(queries) => {
                for query in queries.pending() {
                    let answer = stage.resolve(
                        session,
                        &search,
                        target,
                        &mut source_policy,
                        query.name,
                        ImportSite {
                            importer: query.importer,
                            reached: query.reached_by_import,
                        },
                    )?;
                    if query.reached_by_import
                        && let SourceAdmission::Admitted(id) = answer
                    {
                        stage.schedule_initializer(query.name, id);
                    }
                }
                continue;
            }
            CatalogAction::Settled(answer) => answer,
        };
        let spawn_root = support
            .spawn
            .filter(|_| !support_roots.contains_key(&SupportRole::Spawn) && needs_spawn(&answer));
        let settled = spawn_root.is_none();
        let native_imports = if settled {
            stage.pending_runtime_imports(&answer)
        } else {
            VecDeque::new()
        };
        let entry_reads =
            if settled && native_imports.is_empty() && !stage.admission.external_roots.is_empty() {
                answer
                    .reached_providers()
                    .filter_map(|(importer, name, admission)| {
                        (admission == SourceAdmission::PolicyExcluded
                            && stage.entry_slots.contains(&importer)
                            && matches!(
                                stage.resolved.get(name),
                                Some(ProviderSelection::ExcludedSource { external: true, .. })
                            ))
                        .then_some((importer, name))
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
        if let Some(spawn) = spawn_root {
            let id = stage.add_support_root(
                session,
                &search,
                target,
                &mut source_policy,
                &mut root_slots,
                spawn,
            )?;
            support_roots
                .entry(SupportRole::Spawn)
                .or_default()
                .insert(id);
            continue;
        }

        let mut native_roots = BTreeSet::new();
        if !native_imports.is_empty() {
            stage.close_runtime_imports(
                session,
                &search,
                target,
                &mut source_policy,
                native_imports,
                &mut native_roots,
            )?;
            for &root in &native_roots {
                if !root_slots.contains(&root) {
                    root_slots.push(root);
                }
            }
            support_roots
                .entry(SupportRole::NativeRuntime)
                .or_default()
                .extend(native_roots);
            continue;
        }
        if !entry_reads.is_empty() {
            for (importer, name) in entry_reads {
                if let SourceAdmission::Admitted(id) = stage.resolve(
                    session,
                    &search,
                    target,
                    &mut source_policy,
                    name,
                    ImportSite {
                        importer,
                        reached: true,
                    },
                )? {
                    stage.schedule_initializer(name, id);
                }
            }
            continue;
        }
        // Closure can expose new writers. Widen the held inputs and
        // let the resident solver re-evaluate just the affected reads.
        let start = Instant::now();
        let redirects = namespace::close(
            &mut stage,
            &support_roots,
            &mut reached_writes,
            Some(&answer),
            session.revisions.profile.as_ref(),
        )?;
        work.namespace_passes += 1;
        work.namespace_us += start.elapsed().as_micros() as u64;
        let Some(redirects) = redirects else {
            continue;
        };
        // Demand follows reached entry uses. A descriptor's publication
        // alone is not a call. Process new dependencies in registry order.
        let mut pending: Vec<_> = answer
            .demand()
            .runtime_calls
            .iter()
            .flat_map(|entry| entry.runtime_roots().iter().copied())
            .filter(|root| runtime_roots.insert(*root))
            .collect();
        if !pending.is_empty() {
            pending.sort_unstable_by_key(|root| root.index());
            for root in pending {
                let id = stage.add_support_root(
                    session,
                    &search,
                    target,
                    &mut source_policy,
                    &mut root_slots,
                    &module_name(root.name())?,
                )?;
                support_roots
                    .entry(SupportRole::NativeRuntime)
                    .or_default()
                    .insert(id);
            }
            continue;
        }
        if !support.machinery.is_empty()
            && !support_roots.contains_key(&SupportRole::ImportMachinery)
            && reached_writes.needs_machinery(
                &answer,
                inputs(&stage.sources, &stage.texts.inputs),
                support.machinery_implementation,
            )
        {
            for root in support.machinery {
                let id = stage.add_support_root(
                    session,
                    &search,
                    target,
                    &mut source_policy,
                    &mut root_slots,
                    root,
                )?;
                support_roots
                    .entry(SupportRole::ImportMachinery)
                    .or_default()
                    .insert(id);
            }
            continue;
        }
        let texts = stage.admit_texts(answer.demand(), target)?;
        if !texts.is_empty() {
            root_slots.extend(texts);
            continue;
        }
        let lowering = if plan_lowering {
            let start = Instant::now();
            let selected = answer
                .demand()
                .modules
                .iter()
                .filter(|(id, _)| !stage.texts.inputs.values().any(|text| text.id == **id))
                .map(|(&id, module)| (id, module.providers()))
                .collect();
            let plan = stage.with_catalog(target, platform, |catalog| {
                session
                    .filesystem
                    .scans
                    .plan_lowering(catalog, &selected)
                    .map_err(|error| format!("filesystem lowering schedule: {error:?}"))
            })?;
            work.lowering_plans += 1;
            work.planning_us += start.elapsed().as_micros() as u64;
            Some(plan)
        } else {
            None
        };
        if let Some(plan) = &lowering
            && !plan.provider_queries.is_empty()
        {
            // Lowering also reads providers from dormant definitions.
            // Admit their facts without scheduling an initializer.
            for (&importer, names) in &plan.provider_queries {
                for name in names {
                    // Names are sorted, so this batch can establish the
                    // parent's refusal before requesting any of its children.
                    if import_ancestors(name)
                        .any(|parent| names.contains(parent) && stage.refused.contains_key(parent))
                    {
                        continue;
                    }
                    stage.resolve(
                        session,
                        &search,
                        target,
                        &mut source_policy,
                        name,
                        ImportSite {
                            importer,
                            reached: false,
                        },
                    )?;
                }
            }
            continue;
        }
        stage.validate_import_admission(&answer)?;
        work.source_reads = stage.source_reads;
        work.read_us = stage.read_us;
        work.parses = session.revisions.parses - parses;
        work.parse_us = session.revisions.parse_us - parse_us;
        work.bind_us = session.revisions.bind_us - bind_us;
        work.providers = stage.resolved.len();
        work.provider_requests = stage.provider_requests;
        let evaluation = &session.evaluation;
        work.demand_us = evaluation.demand_us;
        work.demand_rounds = evaluation.demand_rounds;
        work.build_join = evaluation.build_join;
        work.tree_intern = evaluation.tree_intern;
        work.unit_visits = evaluation.unit_visits;
        work.distinct_units = evaluation.distinct_units;
        work.propagation_us = evaluation.propagation_us;
        work.initializer_us = evaluation.initializer_us;
        work.owner_us = evaluation.owner_us;
        work.owner_evaluations = evaluation.owner_evaluations;
        work.contextual_evaluations = evaluation.contextual_evaluations;
        work.carry_us = evaluation.carry_us;
        work.capture_us = evaluation.capture_us;
        work.finish_us = evaluation.finish_us;
        work.profile_us = evaluation.profile_us;
        work.local_solves = session.filesystem.scans.local_solves() - local_solves;
        work.local_us = session.filesystem.scans.local_us() - local_us;
        work.demand_solves = session.filesystem.scans.demand_solves() - before;
        session.program.work = work;
        return Ok(DiscoveredSources {
            support_captures: stage.admission.native.captures()?,
            request: None,
            program: answer,
            sequence: sequence.finish(&mut session.filesystem.scans),
            mapping_writes: reached_writes.mappings,
            voided_premises: reached_writes.voided,
            redirects,
            lowering,
            sources: stage.sources,
            texts: stage.texts,
            refused: stage.refused,
            namespaces: stage.namespaces,
            native_artifacts: stage.native_artifacts,
            support_roots,
            resolved: stage.resolved,
            sdk_root: stage.sdk_sources.root().map(Path::to_path_buf),
            stdlib_source_root: stage.sdk_sources.source_root().map(Path::to_path_buf),
            cwd,
            target,
            diagnostic_authority,
            search: plan.clone(),
            entry_names,
            entry_modules,
            entry_files,
            context: stage.context,
            next_slot: stage.next_slot,
            #[cfg(test)]
            settling_passes: work.settling_passes,
            #[cfg(test)]
            lowering_plans: work.lowering_plans,
        });
    }
}

#[cfg(test)]
mod tests;
