//! Resident execution discovery stages, using the hosted filesystem resolver.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::{
    LoweringPlan, ModuleId, ProgramCatalog, ProgramLeafKind, ProgramProviderReads,
    ProgramScanCache, SettledProgram, SourceAdmission, import_ancestors,
};
use molt_discovery::filesystem::{
    FileEntry, FilesystemProvider, FilesystemResolver, ModuleEntry, ModuleName, PlannedSearch,
    SearchPlan,
};
use molt_ir::content_digest::CompilationCacheKey;
use molt_source_capture::SourceCapture;

use crate::backend_process::syntax_facts::CapturedSource;

use super::{
    Input, OwnerSession, ProgramBinding, ProgramSourceRefusal, ProgramState, SourceInputError,
    SourceRevisions, SourceView, project_lowering, wire,
};

/// The provider reads and byte observations that gave the settled program
/// its imports. Keep this staged until the build-input owner admits them.
pub(super) struct DiscoveredSources {
    program: Arc<SettledProgram>,
    lowering: Option<Arc<LoweringPlan>>,
    sources: BTreeMap<String, AdmittedSource>,
    refused: BTreeMap<String, RefusedProvider>,
    namespaces: BTreeMap<String, (ModuleId, Vec<PathBuf>)>,
    native_artifacts: BTreeMap<String, (ModuleId, [u8; 32])>,
    support_roots: BTreeMap<SupportRole, BTreeSet<ModuleId>>,
    providers: ProgramProviderReads,
    resolved: BTreeMap<Box<str>, ProviderSelection>,
    sdk_root: Option<PathBuf>,
    stdlib_source_root: Option<PathBuf>,
    cwd: PathBuf,
    target: TargetMinor,
    diagnostic_authority: [u8; 32],
    search: SearchPlan,
    entry_modules: Vec<(ModuleName, ModuleEntry)>,
    entry_files: Vec<(PathBuf, FileEntry)>,
    context: String,
    next_slot: usize,
    #[cfg(test)]
    settling_passes: usize,
}

impl DiscoveredSources {
    /// Fence this generation's sources and providers before publication, for
    /// cold and edited builds alike. A previous build record only proves a
    /// reusable input and cannot validate a changed source as current.
    pub(super) fn validate(&self) -> Result<(), String> {
        self.validate_providers()?;
        if let Some(root) = &self.sdk_root {
            for (_, portions) in self.namespaces.values() {
                for path in portions.iter().filter(|path| path.starts_with(root)) {
                    validate_sdk_directory(root, path)?;
                }
            }
        }
        for source in self
            .sources
            .values()
            .map(|source| &source.capture)
            .chain(self.refused.values().map(|provider| &provider.capture))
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

    /// Project only for a caller that still consumes names and wire source
    /// keys. Native lowering can read the held typed plan directly.
    pub(super) fn lowering_projection(&self) -> Option<wire::ProgramLoweringPlan> {
        let plan = self.lowering.as_deref()?;
        let names = self
            .sources
            .iter()
            .map(|(name, source)| (source.input.id, name.as_str()))
            .chain(
                self.refused
                    .iter()
                    .map(|(name, provider)| (provider.id, name.as_str())),
            )
            .chain(
                self.namespaces
                    .iter()
                    .map(|(name, (id, _))| (*id, name.as_str())),
            )
            .chain(
                self.native_artifacts
                    .iter()
                    .map(|(name, (id, _))| (*id, name.as_str())),
            )
            .collect::<BTreeMap<_, _>>();
        Some(project_lowering(
            plan,
            |id| names[&id],
            |name| &self.sources[name].input,
            true,
        ))
    }

    fn validate_providers(&self) -> Result<(), String> {
        let mut fresh =
            FilesystemResolver::new(&self.cwd, self.target).map_err(|error| error.to_string())?;
        let search = fresh.search_plan(&self.search);
        validate_module_entries(&search, &self.entry_modules)?;
        for (selector, admitted) in &self.entry_files {
            validate_file_entry(
                &self.search,
                &self.cwd,
                self.stdlib_source_root.as_deref(),
                selector,
                admitted,
            )?;
        }
        for (name, before) in &self.resolved {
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
                (
                    ProviderSelection::ExcludedSource {
                        file: selected,
                        is_package: was_package,
                    },
                    FilesystemProvider::Source { file, is_package },
                ) => *selected == file && *was_package == is_package,
                (
                    ProviderSelection::Catalog(SourceAdmission::Leaf(
                        _,
                        ProgramLeafKind::Namespace,
                    )),
                    FilesystemProvider::Namespace(paths),
                ) => self
                    .namespaces
                    .get(name.as_ref())
                    .is_some_and(|(_, before)| *before == paths),
                (
                    ProviderSelection::Catalog(SourceAdmission::Leaf(
                        _,
                        ProgramLeafKind::RefusedSource,
                    )),
                    FilesystemProvider::Source { file, is_package },
                ) => self.refused.get(name.as_ref()).is_some_and(|provider| {
                    provider.is_package == is_package && provider.capture.path() == file
                }),
                (
                    ProviderSelection::Catalog(SourceAdmission::Admitted(_)),
                    FilesystemProvider::Source { file, is_package },
                ) => self.sources.get(name.as_ref()).is_some_and(|source| {
                    source.input.package == is_package && source.capture.path() == file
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
) -> Result<(), String> {
    let current = search
        .file_entry(cwd, selector, stdlib_root)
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

struct AdmittedSource {
    input: Arc<Input>,
    capture: Arc<SourceCapture>,
    codec: Option<CodecProvenance>,
}

#[derive(Clone)]
struct CodecProvenance {
    authority: [u8; 32],
    logical_filename: PathBuf,
}

#[derive(Clone)]
struct RefusedProvider {
    id: ModuleId,
    is_package: bool,
    capture: Arc<SourceCapture>,
    logical_filename: PathBuf,
    support_roots: Vec<String>,
    diagnostic: Arc<SyntaxDiagnostic>,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum SyntaxErrorKind {
    Syntax,
    Indentation,
    Tab,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct SyntaxLocation {
    pub(super) filename: Option<String>,
    pub(super) lineno: Option<i64>,
    pub(super) offset: Option<i64>,
    pub(super) text: Option<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum SyntaxErrorArgs {
    Message(Box<str>),
    Located {
        message: Box<str>,
        location: SyntaxLocation,
        /// None denotes a four-item location tuple. Some retains both
        /// positional values, including explicit Python None.
        end: Option<(Option<i64>, Option<i64>)>,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum SyntaxOverride {
    Message(Option<String>),
    Filename(Option<String>),
    Line(Option<i64>),
    Offset(Option<i64>),
    Text(Option<String>),
    EndLine(Option<i64>),
    EndOffset(Option<i64>),
    PrintFileAndLine(Option<i64>),
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct SyntaxDiagnostic {
    pub(super) kind: SyntaxErrorKind,
    pub(super) args: SyntaxErrorArgs,
    pub(super) overrides: Box<[SyntaxOverride]>,
}

pub(super) enum SyntaxRejection<'a> {
    Decode {
        bytes: &'a [u8],
        cause: &'a std::io::Error,
    },
    Parse {
        text: &'a str,
        cause: &'a ProgramSourceRefusal,
    },
}

/// Invoked only after verifying the physical generation and detecting a
/// source rejection. An unsupported codec or an uncertain parser result can
/// be declined. Neither an I/O error nor a failed premise can enter here.
pub(super) struct RejectedSource<'a> {
    pub(super) capture: &'a SourceCapture,
    pub(super) logical_filename: &'a Path,
    pub(super) target: TargetMinor,
    pub(super) rejection: SyntaxRejection<'a>,
}

pub(super) enum SourceAssessment {
    Refused(SyntaxDiagnostic),
    /// Text decoded from the held bytes by the selected codec authority.
    Decoded(String),
}

/// Policy for a selected file. The resolver owns its identity, package
/// status, physical path and resolver generation.
pub(super) struct SourceBinding {
    context_name: Option<String>,
    logical_filename: Option<PathBuf>,
    support_roots: Vec<String>,
    canonical_imports: bool,
    namespace_reflected: bool,
    native_class_preparation: bool,
    premise: wire::OwnerScanPremise,
}

/// File entries can have a non-importable execution name.
struct SelectedSource {
    name: String,
    path: PathBuf,
    is_package: bool,
}

/// Borrow the SDK's already admitted member digests for the whole revision.
/// A provider's execution policy cannot admit an unlisted SDK source.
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

/// A target-qualified provider from the existing build input authority.
/// Its choice precedes the filesystem finder.
#[derive(Clone, Copy)]
pub(super) enum FixedProvider {
    RuntimeOnly,
    PolicyExcluded,
    NativeArtifact([u8; 32]),
}

enum ProviderSelection {
    Catalog(SourceAdmission),
    /// The policy excluded a located source without reading its bytes.
    ExcludedSource {
        file: PathBuf,
        is_package: bool,
    },
}

impl ProviderSelection {
    fn admission(&self) -> SourceAdmission {
        match self {
            Self::Catalog(admission) => *admission,
            Self::ExcludedSource { .. } => SourceAdmission::PolicyExcluded,
        }
    }
}

struct DiscoveryStage<'prior> {
    sources: BTreeMap<String, AdmittedSource>,
    refused: BTreeMap<String, RefusedProvider>,
    namespaces: BTreeMap<String, (ModuleId, Vec<PathBuf>)>,
    native_artifacts: BTreeMap<String, (ModuleId, [u8; 32])>,
    providers: ProgramProviderReads,
    resolved: BTreeMap<Box<str>, ProviderSelection>,
    work: VecDeque<Arc<Input>>,
    scheduled: BTreeSet<ModuleId>,
    context: String,
    next_slot: usize,
    prior: Option<&'prior DiscoveredSources>,
    fixed: &'prior BTreeMap<String, FixedProvider>,
    sdk_sources: SdkSources<'prior>,
    diagnostic_authority: [u8; 32],
    diagnose: &'prior mut dyn FnMut(RejectedSource<'_>) -> Option<SourceAssessment>,
}

impl DiscoveryStage<'_> {
    fn allocate_slot(next_slot: &mut usize) -> Result<ModuleId, String> {
        let slot = *next_slot;
        *next_slot = slot
            .checked_add(1)
            .ok_or("source slot capacity exhausted")?;
        Ok(ModuleId(slot))
    }

    fn admit_source(
        &mut self,
        session: &mut OwnerSession,
        target: TargetMinor,
        selected: SelectedSource,
        binding: SourceBinding,
    ) -> Result<SourceAdmission, String> {
        let SelectedSource {
            name,
            path,
            is_package,
        } = selected;
        let package = if is_package {
            Some(name.as_str())
        } else {
            name.rsplit_once('.').map(|(package, _)| package)
        };
        let path_text = path
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 source path {}", path.display()))?;
        let policy = ProgramBinding {
            name: &name,
            context: binding.context_name.as_deref(),
            resolver_context: Some(&self.context),
            package,
            is_package,
            canonical: binding.canonical_imports,
            namespace_reflected: binding.namespace_reflected,
            native_class: binding.native_class_preparation,
            premise: &binding.premise,
        };
        let source_view =
            |digest| SourceView::new(Some(path_text), digest, target, &binding.support_roots);
        let expected = self.sdk_sources.expected_digest(&path)?;
        let sdk_root = expected.and(self.sdk_sources.root());
        let leaf = |id| SourceAdmission::Leaf(id, ProgramLeafKind::RefusedSource);
        let logical_filename = binding.logical_filename.as_deref().unwrap_or(&path);
        if self.namespaces.contains_key(&name) || self.fixed.contains_key(&name) {
            return Err(format!("conflicting provider kinds for {}", name));
        }
        let conflict = || format!("conflicting providers for {}", name);
        if let Some(provider) = self.refused.get(&name) {
            if provider.capture.path() != path
                || provider.is_package != is_package
                || provider.logical_filename != logical_filename
                || provider.support_roots != binding.support_roots
            {
                return Err(conflict());
            }
            verify_source_digest(&provider.capture, expected)?;
            return Ok(leaf(provider.id));
        }
        if let Some(prior) = self.sources.get(&name) {
            if prior.capture.path() == path
                && prior.input.package == is_package
                && prior
                    .codec
                    .as_ref()
                    .is_none_or(|codec| codec.logical_filename == logical_filename)
            {
                verify_source_digest(&prior.capture, expected)?;
                return Ok(SourceAdmission::Admitted(prior.input.id));
            }
            return Err(conflict());
        }
        let prior_refusal = self
            .prior
            .filter(|prior| prior.diagnostic_authority == self.diagnostic_authority)
            .and_then(|prior| prior.refused.get(&name));
        if let Some(prior) = prior_refusal
            && prior.is_package == is_package
            && prior.logical_filename == logical_filename
            && prior.support_roots == binding.support_roots
            && prior.capture.path() == path
            && prior.capture.root() == sdk_root
            && prior.capture.is_current()
        {
            verify_source_digest(&prior.capture, expected)?;
            self.refused.insert(name.clone(), prior.clone());
            return Ok(leaf(prior.id));
        }
        let prior = self.prior.and_then(|prior| prior.sources.get(&name));
        if let Some(prior) = prior
            && prior.capture.path() == path
            && prior.capture.root() == sdk_root
            && prior.capture.is_current()
            && prior.codec.as_ref().is_none_or(|codec| {
                codec.authority == self.diagnostic_authority
                    && codec.logical_filename == logical_filename
            })
        {
            verify_source_digest(&prior.capture, expected)?;
            let revision = session
                .revisions
                .acquire_with(source_view(&prior.input.key), &prior.input.key, || None)
                .map_err(|error| SourceInputError::Refused(error).into_message(&name))?;
            if let Some((revision, _)) = revision {
                let id = prior.input.id;
                let input = OwnerSession::bind_program_input(&policy, target, id, revision)
                    .map_err(|error| error.into_message(&name))?;
                self.sources.insert(
                    name,
                    AdmittedSource {
                        input,
                        capture: Arc::clone(&prior.capture),
                        codec: prior.codec.clone(),
                    },
                );
                return Ok(SourceAdmission::Admitted(id));
            }
        }

        let (capture, mut bytes) = match sdk_root {
            Some(root) => SourceCapture::read_rooted(root, &path),
            None => SourceCapture::read(&path),
        }
        .map_err(|error| format!("cannot capture source {}: {error}", path.display()))?;
        verify_source_digest(&capture, expected)?;
        let id = match prior {
            Some(prior) => prior.input.id,
            None => Self::allocate_slot(&mut self.next_slot)?,
        };
        let decoded = match CapturedSource::decode(&mut bytes, capture.sha256()) {
            Ok(source) => Ok((source, None)),
            Err(cause) => match (self.diagnose)(RejectedSource {
                capture: &capture,
                logical_filename,
                target,
                rejection: SyntaxRejection::Decode {
                    bytes: &bytes,
                    cause: &cause,
                },
            }) {
                Some(SourceAssessment::Refused(diagnostic)) => Err(diagnostic),
                Some(SourceAssessment::Decoded(text))
                    if cause.kind() == std::io::ErrorKind::Unsupported =>
                {
                    Ok((
                        CapturedSource::normalized(text, false, capture.sha256()),
                        Some(CodecProvenance {
                            authority: self.diagnostic_authority,
                            logical_filename: logical_filename.to_path_buf(),
                        }),
                    ))
                }
                Some(SourceAssessment::Decoded(_)) => {
                    return Err(format!(
                        "codec authority cannot replace invalid bytes: {}",
                        path.display()
                    ));
                }
                None => return Err(format!("{}:1: {cause}", path.display())),
            },
        };
        let diagnostic = match decoded {
            Ok((captured, codec)) => {
                let digest = &captured.syntax_key;
                let input = session
                    .revisions
                    .acquire_with(source_view(digest), digest, || {
                        Some(captured.text.as_str().into())
                    })
                    .map_err(SourceInputError::Refused)
                    .and_then(|revision| {
                        let (revision, _) = revision
                            .ok_or_else(|| format!("source snapshot unavailable: {name}"))?;
                        OwnerSession::bind_program_input(&policy, target, id, revision)
                    });
                match input {
                    Ok(input) => {
                        self.sources.insert(
                            name,
                            AdmittedSource {
                                input,
                                capture: Arc::new(capture),
                                codec,
                            },
                        );
                        return Ok(SourceAdmission::Admitted(id));
                    }
                    Err(SourceInputError::Refused(
                        cause @ (ProgramSourceRefusal::Parse(_)
                        | ProgramSourceRefusal::SymbolTable(_)),
                    )) => match (self.diagnose)(RejectedSource {
                        capture: &capture,
                        logical_filename,
                        target,
                        rejection: SyntaxRejection::Parse {
                            text: &captured.text,
                            cause: &cause,
                        },
                    }) {
                        Some(SourceAssessment::Refused(diagnostic)) => diagnostic,
                        Some(SourceAssessment::Decoded(_)) => {
                            return Err(format!(
                                "codec authority cannot replace parsed source: {}",
                                path.display()
                            ));
                        }
                        None => {
                            return Err(SourceInputError::Refused(cause).into_message(&name));
                        }
                    },
                    Err(error) => return Err(error.into_message(&name)),
                }
            }
            Err(diagnostic) => diagnostic,
        };
        if !capture.is_current() {
            return Err(format!(
                "source changed during diagnosis: {}",
                path.display()
            ));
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
                is_package,
                logical_filename: logical_filename.to_path_buf(),
                capture: Arc::new(capture),
                support_roots: binding.support_roots,
                diagnostic: Arc::new(diagnostic),
            },
        );
        Ok(leaf(id))
    }

    fn admit_namespace(&mut self, name: &str, paths: Vec<PathBuf>) -> Result<ModuleId, String> {
        for path in &paths {
            self.sdk_sources.admit_namespace(path)?;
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
            return Err(format!("conflicting providers for {name}"));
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
        provider: FixedProvider,
    ) -> Result<SourceAdmission, String> {
        Ok(match provider {
            FixedProvider::RuntimeOnly => SourceAdmission::RuntimeOnly,
            FixedProvider::PolicyExcluded => SourceAdmission::PolicyExcluded,
            FixedProvider::NativeArtifact(digest) => {
                let id = match self
                    .prior
                    .and_then(|prior| prior.native_artifacts.get(name))
                {
                    Some((id, old)) if *old == digest => *id,
                    _ => Self::allocate_slot(&mut self.next_slot)?,
                };
                self.native_artifacts.insert(name.into(), (id, digest));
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
        importer: ModuleId,
        name: &str,
    ) -> Result<SourceAdmission, String> {
        let answer = self.resolve_provider(session, search, target, source_policy, name)?;
        self.providers
            .entry(importer)
            .or_default()
            .entry(name.into())
            .or_insert(answer);
        Ok(answer)
    }

    fn resolve_provider(
        &mut self,
        session: &mut OwnerSession,
        search: &PlannedSearch<'_>,
        target: TargetMinor,
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        name: &str,
    ) -> Result<SourceAdmission, String> {
        // The filesystem search has one immutable ordered context for this
        // stage. Retain the outcome once, but record each importer's read.
        Ok(match self.resolved.get(name) {
            Some(selection) => selection.admission(),
            None => {
                let selection = if let Some(&provider) = self.fixed.get(name) {
                    ProviderSelection::Catalog(self.admit_fixed(name, provider)?)
                } else {
                    match search
                        .resolve(name)
                        .map_err(|error| format!("filesystem provider {name}: {error}"))?
                    {
                        FilesystemProvider::Absent => {
                            ProviderSelection::Catalog(SourceAdmission::ObservedAbsent)
                        }
                        FilesystemProvider::Namespace(paths) => {
                            ProviderSelection::Catalog(SourceAdmission::Leaf(
                                self.admit_namespace(name, paths)?,
                                ProgramLeafKind::Namespace,
                            ))
                        }
                        FilesystemProvider::Source { file, is_package } => {
                            match source_policy(name, &file, is_package)? {
                                Some(binding) => {
                                    let selected = SelectedSource {
                                        name: name.to_owned(),
                                        path: file,
                                        is_package,
                                    };
                                    ProviderSelection::Catalog(
                                        self.admit_source(session, target, selected, binding)?,
                                    )
                                }
                                None => {
                                    if self.sources.contains_key(name)
                                        || self.refused.contains_key(name)
                                    {
                                        return Err(format!(
                                            "source policy conflicts with an admitted provider for {name}"
                                        ));
                                    }
                                    ProviderSelection::ExcludedSource { file, is_package }
                                }
                            }
                        }
                    }
                };
                let answer = selection.admission();
                self.resolved.insert(name.into(), selection);
                answer
            }
        })
    }

    fn schedule_initializer(&mut self, name: &str, id: ModuleId) {
        if self.scheduled.insert(id) {
            self.work.push_back(Arc::clone(&self.sources[name].input));
        }
    }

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
            match self.resolve_provider(session, search, target, source_policy, parent)? {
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
        match self.resolve_provider(session, search, target, source_policy, name)? {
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
        while let Some(importer) = self.work.pop_front() {
            let policy = importer.policy(target, platform);
            for unit in session
                .program
                .cache
                .initializer_units(&importer.module(&policy))
            {
                for name in &unit.imports {
                    for candidate in import_ancestors(name).chain(std::iter::once(name.as_str())) {
                        match self.resolve(
                            session,
                            search,
                            target,
                            source_policy,
                            importer.id,
                            candidate,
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
        Ok(())
    }
}

/// The compiler sets the program's target, search policy and each source's
/// execution premises. The lookup engine issues no assumptions about them.
pub(super) enum DiscoveryEntry {
    File(PathBuf),
    Module(ModuleName),
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum SupportRole {
    Explicit,
    Core,
    Spawn,
}

/// The build supplies names from its admitted target and stdlib profile.
/// Compiling a support initializer does not schedule a runtime import.
#[derive(Default)]
pub(super) struct SupportRoots<'a> {
    explicit: &'a [ModuleName],
    core: &'a [ModuleName],
    spawn: Option<&'a ModuleName>,
}

fn needs_spawn(program: &SettledProgram) -> bool {
    fn is_spawn_family(name: &str) -> bool {
        name.split('.').next() == Some("multiprocessing")
    }

    program.demand().modules.iter().any(|(&id, module)| {
        program
            .source(id)
            .is_some_and(|source| is_spawn_family(source.name()))
            || module
                .reached_units()
                .any(|unit| unit.candidates().any(|(name, _)| is_spawn_family(name)))
    })
}

/// One owner holds the resolver and the last accepted graph for a workspace.
#[derive(Default)]
pub(in crate::backend_process::owner_scans) struct FilesystemState {
    resolver: Option<FilesystemResolver>,
    admitted: Option<Arc<DiscoveredSources>>,
}

/// The state a completed connection can hand to its successor. The request
/// ID, pending body fragments and link state remain connection-local.
pub(super) struct RetainedFilesystemWorkspace {
    filesystem: FilesystemState,
    revisions: SourceRevisions,
    scans: ProgramScanCache,
}

pub(super) enum FilesystemRefresh<'a> {
    /// The input observer could not establish a complete change set.
    Fresh,
    /// Paths observed to change since the currently held database generation.
    Changed(&'a [PathBuf]),
}

pub(super) struct FilesystemRevisionRequest<'a> {
    operation: u64,
    cwd: &'a Path,
    refresh: FilesystemRefresh<'a>,
    graph: DiscoveryRequest<'a>,
}

pub(super) struct StagedFilesystemRevision {
    operation: u64,
    base: Option<Arc<DiscoveredSources>>,
    pub(super) sources: Arc<DiscoveredSources>,
    resolver: FilesystemResolver,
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

impl OwnerSession {
    pub(super) fn into_retained_filesystem(self) -> Option<RetainedFilesystemWorkspace> {
        self.filesystem.admitted.as_ref()?;
        Some(RetainedFilesystemWorkspace {
            filesystem: self.filesystem,
            revisions: self.revisions,
            scans: self.program.cache,
        })
    }

    pub(super) fn from_retained_filesystem(retained: RetainedFilesystemWorkspace) -> Self {
        Self {
            filesystem: retained.filesystem,
            revisions: retained.revisions,
            program: ProgramState {
                cache: retained.scans,
                ..ProgramState::default()
            },
            ..Self::default()
        }
    }

    pub(super) fn stage_filesystem_revision(
        &mut self,
        request: FilesystemRevisionRequest<'_>,
        source_policy: impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        diagnose: impl FnMut(RejectedSource<'_>) -> Option<SourceAssessment>,
    ) -> Result<StagedFilesystemRevision, DiscoveryError> {
        let FilesystemRevisionRequest {
            operation,
            cwd,
            refresh,
            graph,
        } = request;
        if self.operation != Some(operation) {
            // Syntax and scan entries carry their source and premise identities.
            // The graph solver checks them on use. Request-local publication
            // state still starts empty for every build.
            let same_workspace = self
                .filesystem
                .admitted
                .as_ref()
                .is_some_and(|prior| prior.cwd == cwd && prior.target == graph.target);
            let retained = same_workspace.then(|| {
                (
                    std::mem::take(&mut self.revisions),
                    std::mem::take(&mut self.program.cache),
                )
            });
            self.begin(operation);
            if let Some((revisions, scans)) = retained {
                self.revisions = revisions;
                self.program.cache = scans;
            }
        }
        let mut resolver = match (self.filesystem.resolver.take(), refresh) {
            (Some(mut resolver), FilesystemRefresh::Changed(paths))
                if resolver.cwd() == cwd && resolver.target() == graph.target =>
            {
                resolver
                    .synchronize(paths)
                    .map_err(|error| error.to_string())?;
                resolver
            }
            _ => FilesystemResolver::new(cwd, graph.target).map_err(|error| error.to_string())?,
        };
        let base = self.filesystem.admitted.clone();
        let sources = discover(
            self,
            &mut resolver,
            DiscoveryRequest {
                prior: base.as_deref(),
                ..graph
            },
            source_policy,
            diagnose,
        )?;
        Ok(StagedFilesystemRevision {
            operation,
            base,
            sources: Arc::new(sources),
            resolver,
        })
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
        let same_base = match (&staged.base, &self.filesystem.admitted) {
            (Some(base), Some(admitted)) => Arc::ptr_eq(base, admitted),
            (None, None) => true,
            _ => false,
        };
        if self.operation != Some(staged.operation) || !same_base {
            return Err("filesystem graph has been superseded".into());
        }
        let ValidatedFilesystemOutput(product, _) =
            publish(FilesystemOutputFence(&staged.sources))?;
        // The resolver indexes the observed filesystem, independently of the
        // accepted product. Reuse a validated database after a write failure,
        // but discard one whose source fence may have caught a missed edit.
        self.filesystem.resolver = Some(staged.resolver);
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

pub(super) struct DiscoveryRequest<'a> {
    plan: &'a SearchPlan,
    entries: Vec<DiscoveryEntry>,
    support: SupportRoots<'a>,
    target: TargetMinor,
    platform: Option<&'a str>,
    prior: Option<&'a DiscoveredSources>,
    fixed: &'a BTreeMap<String, FixedProvider>,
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
        diagnostic: Arc<SyntaxDiagnostic>,
    },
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
            Self::RejectedEntry {
                name,
                filename,
                diagnostic,
            } => {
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

impl DiscoveryStage<'_> {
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
                if !matches!(current, FilesystemProvider::Source { file, is_package }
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
            filename: rejected.logical_filename.clone(),
            diagnostic: Arc::clone(&rejected.diagnostic),
        }
    }
}

pub(super) fn discover(
    session: &mut OwnerSession,
    resolver: &mut FilesystemResolver,
    request: DiscoveryRequest<'_>,
    // A located source may be excluded before it is opened. An error aborts
    // the revision and never becomes a missing provider.
    mut source_policy: impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
    mut diagnose: impl FnMut(RejectedSource<'_>) -> Option<SourceAssessment>,
) -> Result<DiscoveredSources, DiscoveryError> {
    let DiscoveryRequest {
        plan,
        entries,
        support,
        target,
        platform,
        prior,
        fixed,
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
    for (package, roots) in std::iter::once(("", plan.default_roots())).chain(plan.package_roots())
    {
        key.field(b"package", package.as_bytes());
        for root in roots {
            let root = root
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 resolver root {}", root.display()))?;
            key.field(b"root", root.as_bytes());
        }
    }
    for (name, root) in plan.package_aliases() {
        let root = root
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 resolver alias root {}", root.display()))?;
        key.field(b"alias-name", name.as_str().as_bytes());
        key.field(b"alias-root", root.as_bytes());
    }
    let context = key.finish_hex();
    let next_slot = prior.map_or(0, |prior| prior.next_slot);
    let prior = prior.filter(|prior| prior.context == context);
    let mut stage = DiscoveryStage {
        sources: BTreeMap::new(),
        refused: BTreeMap::new(),
        namespaces: BTreeMap::new(),
        native_artifacts: BTreeMap::new(),
        providers: BTreeMap::new(),
        resolved: BTreeMap::new(),
        work: VecDeque::new(),
        scheduled: BTreeSet::new(),
        context,
        next_slot,
        prior,
        fixed,
        sdk_sources,
        diagnostic_authority,
        diagnose: &mut diagnose,
    };
    let search = resolver.search_plan(plan);
    let mut root_slots =
        Vec::with_capacity(entries.len() + support.core.len() + support.explicit.len());
    let mut support_roots: BTreeMap<SupportRole, BTreeSet<ModuleId>> = BTreeMap::new();
    let mut entry_modules = Vec::new();
    let mut entry_files = Vec::new();
    for entry in entries {
        let mut parents = Vec::new();
        let (source, policy, selection) = match entry {
            DiscoveryEntry::File(selector) => {
                let selected = plan
                    .file_entry(&cwd, &selector, stage.sdk_sources.source_root())
                    .map_err(|error| error.to_string())?;
                let Some(binding) =
                    source_policy(&selected.name, &selected.file, selected.is_package)?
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
                    is_package: selected.is_package,
                };
                entry_files.push((selector, selected));
                let (selector, admitted) = entry_files.last().expect("file entry was admitted");
                (source, binding, EntrySelection::File(selector, admitted))
            }
            DiscoveryEntry::Module(request) => {
                for parent in import_ancestors(request.as_str()) {
                    let answer = stage.resolve_provider(
                        session,
                        &search,
                        target,
                        &mut source_policy,
                        parent,
                    )?;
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
                            return Err(format!(
                                "Entry module {request} has no provider for {parent}"
                            )
                            .into());
                        }
                        _ => parents.push((parent.to_owned(), answer)),
                    }
                }
                let admitted = search
                    .module_entry(&request)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| format!("Entry module not found: {request}"))?;
                let name = admitted.name.as_str();
                if name != request.as_str() {
                    let parent = request.as_str();
                    let answer = stage.resolve_provider(
                        session,
                        &search,
                        target,
                        &mut source_policy,
                        parent,
                    )?;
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
                            return Err(format!(
                                "Entry module {name} has no provider for {parent}"
                            )
                            .into());
                        }
                        _ => parents.push((parent.to_owned(), answer)),
                    }
                }
                let Some(binding) = source_policy(name, &admitted.file, admitted.is_package)?
                else {
                    return Err(
                        format!("Entry module {request} is excluded by the source policy").into(),
                    );
                };
                let source = SelectedSource {
                    name: name.to_owned(),
                    path: admitted.file.clone(),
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
        let SourceAdmission::Admitted(id) = stage.admit_source(session, target, source, policy)?
        else {
            return Err(stage.rejected_entry(name, &cwd, target, plan, selection));
        };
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
    #[cfg(test)]
    let mut settling_passes = 0;
    loop {
        stage.close_initializers(session, &search, target, platform, &mut source_policy)?;
        #[cfg(test)]
        {
            settling_passes += 1;
        }
        let (answer, spawn_root, lowering) = {
            let policies = stage
                .sources
                .values()
                .map(|source| (&source.input, source.input.policy(target, platform)))
                .collect::<Vec<_>>();
            let modules = policies
                .iter()
                .map(|(input, policy)| (input.id, input.module(policy)))
                .collect::<Vec<_>>();
            let leaves = stage
                .namespaces
                .iter()
                .map(|(name, (slot, _))| (*slot, name.as_str(), ProgramLeafKind::Namespace))
                .chain(stage.native_artifacts.iter().map(|(name, (slot, _))| {
                    (*slot, name.as_str(), ProgramLeafKind::NativeArtifact)
                }))
                .chain(stage.refused.iter().map(|(name, provider)| {
                    (provider.id, name.as_str(), ProgramLeafKind::RefusedSource)
                }));
            let catalog = ProgramCatalog::with_slots(modules.iter().map(|(id, row)| (*id, row)))
                .and_then(|catalog| catalog.with_leaves(leaves))
                .and_then(|catalog| {
                    catalog.with_provider_reads(std::mem::take(&mut stage.providers))
                })
                .map_err(|error| format!("invalid filesystem source catalog: {error:?}"))?
                .require_provider_reads();
            let answer = session
                .program
                .cache
                .settle_resident(&catalog, &root_slots, &mut session.evaluation)
                .map_err(|error| format!("filesystem source demand: {error:?}"))?;
            let providers_pending = answer.pending_providers().next().is_some();
            let spawn_root = support.spawn.filter(|_| {
                !providers_pending
                    && !support_roots.contains_key(&SupportRole::Spawn)
                    && needs_spawn(&answer)
            });
            let lowering = if plan_lowering && !providers_pending && spawn_root.is_none() {
                let selected = answer.demand().modules.keys().copied().collect();
                Some(
                    session
                        .program
                        .cache
                        .plan_lowering(&catalog, &selected)
                        .map_err(|error| format!("filesystem lowering schedule: {error:?}"))?,
                )
            } else {
                None
            };
            stage.providers = catalog.into_provider_reads();
            (answer, spawn_root, lowering)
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
        let mut pending = answer.pending_providers().peekable();
        if pending.peek().is_none() {
            drop(pending);
            if let Some(plan) = &lowering
                && !plan.provider_queries.is_empty()
            {
                // Lowering also reads providers from dormant definitions.
                // Admit their facts without scheduling an initializer.
                for (&importer, names) in &plan.provider_queries {
                    for name in names {
                        // Names are sorted, so this batch can establish the
                        // parent's refusal before requesting any of its children.
                        if import_ancestors(name).any(|parent| {
                            names.contains(parent) && stage.refused.contains_key(parent)
                        }) {
                            continue;
                        }
                        stage.resolve(
                            session,
                            &search,
                            target,
                            &mut source_policy,
                            importer,
                            name,
                        )?;
                    }
                }
                continue;
            }
            return Ok(DiscoveredSources {
                program: answer,
                lowering,
                sources: stage.sources,
                refused: stage.refused,
                namespaces: stage.namespaces,
                native_artifacts: stage.native_artifacts,
                support_roots,
                providers: stage.providers,
                resolved: stage.resolved,
                sdk_root: stage.sdk_sources.root().map(Path::to_path_buf),
                stdlib_source_root: stage.sdk_sources.source_root().map(Path::to_path_buf),
                cwd,
                target,
                diagnostic_authority,
                search: plan.clone(),
                entry_modules,
                entry_files,
                context: stage.context,
                next_slot: stage.next_slot,
                #[cfg(test)]
                settling_passes,
            });
        }
        for query in pending {
            let answer = stage.resolve(
                session,
                &search,
                target,
                &mut source_policy,
                query.importer,
                query.name,
            )?;
            if query.reached_by_import
                && let SourceAdmission::Admitted(id) = answer
            {
                stage.schedule_initializer(query.name, id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend_process::owner_scans::program::tests::source;
    use crate::backend_process::syntax_facts::text_key;
    use sha2::{Digest, Sha256};
    use std::fs;

    fn link_directory(root: &Path, alias: &Path, target: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join(target), root.join(alias)).unwrap();
        #[cfg(windows)]
        {
            let output = std::process::Command::new("cmd.exe")
                .current_dir(root)
                .args(["/d", "/c", "mklink", "/J"])
                .arg(alias)
                .arg(target)
                .output()
                .unwrap();
            assert!(output.status.success(), "junction fixture: {output:?}");
        }
    }

    fn unlink_directory(path: &Path) {
        #[cfg(unix)]
        fs::remove_file(path).unwrap();
        #[cfg(windows)]
        fs::remove_dir(path).unwrap();
    }

    fn unsealed(name: &str) -> SourceBinding {
        let input = source(name, "");
        SourceBinding {
            context_name: input.context_name,
            logical_filename: None,
            support_roots: input.source.support_roots,
            canonical_imports: input.canonical_imports,
            namespace_reflected: input.namespace_reflected,
            native_class_preparation: input.native_class_preparation,
            premise: input.premise,
        }
    }

    #[test]
    fn excluded_sources_stay_unopened_and_keep_their_provider_fence() {
        let scratch = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(scratch.path()).unwrap();
        let vendor = cwd.join("vendor");
        fs::create_dir(&vendor).unwrap();
        fs::write(vendor.join("dep.py"), "def invalid(\n").unwrap();
        let entry = cwd.join("app.py");
        fs::write(&entry, "import dep\n").unwrap();
        let plan = SearchPlan::new(vec![cwd.clone(), vendor.clone()]);
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let run = |session: &mut OwnerSession,
                   resolver: &mut FilesystemResolver,
                   prior: Option<&DiscoveredSources>| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    plan: &plan,
                    entries: vec![DiscoveryEntry::File(entry.clone())],
                    support: SupportRoots::default(),
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, path, _| Ok((!path.starts_with(&vendor)).then(|| unsealed(name))),
                |_| panic!("a policy-excluded source must not reach the parser"),
            )
            .unwrap()
        };
        let excluded = run(&mut session, &mut resolver, None);
        let app = excluded.sources["app"].input.id;
        assert_eq!(
            excluded.providers[&app]["dep"],
            SourceAdmission::PolicyExcluded
        );
        assert!(!excluded.sources.contains_key("dep"));
        assert!(excluded.refused.is_empty());
        excluded.validate().unwrap();

        let shadow = cwd.join("dep.py");
        fs::write(&shadow, "pass\n").unwrap();
        assert_eq!(
            excluded.validate().unwrap_err(),
            "filesystem provider changed during build: dep"
        );
        resolver.synchronize(std::slice::from_ref(&shadow)).unwrap();
        let admitted = run(&mut session, &mut resolver, Some(&excluded));
        assert_eq!(admitted.sources["dep"].capture.path(), shadow);
        assert_eq!(
            admitted.providers[&app]["dep"],
            SourceAdmission::Admitted(admitted.sources["dep"].input.id)
        );
        admitted.validate().unwrap();
    }

    #[test]
    fn profile_roots_and_reached_spawn_share_the_execution_graph() {
        let scratch = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(scratch.path()).unwrap();
        for package in ["included", "multiprocessing"] {
            fs::create_dir_all(cwd.join(package)).unwrap();
            fs::write(cwd.join(package).join("__init__.py"), "pass\n").unwrap();
        }
        for (path, source) in [
            ("included/child.py", "pass\n"),
            ("foundation.py", "import core_dependency\n"),
            ("core_dependency.py", "pass\n"),
            ("multiprocessing_extra.py", "pass\n"),
            ("multiprocessing/spawn.py", "import spawn_dependency\n"),
            ("spawn_dependency.py", "pass\n"),
        ] {
            fs::write(cwd.join(path), source).unwrap();
        }
        let path = cwd.join("app.py");
        let dormant = "import multiprocessing_extra\ndef invoke():\n    import multiprocessing\n";
        fs::write(&path, dormant).unwrap();
        let target = TargetMinor::Py315;
        let mut session = OwnerSession::default();
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let plan = SearchPlan::new(vec![cwd.clone()]);
        let name = |name| ModuleName::new_static(name).unwrap();
        let explicit = [name("included.child")];
        let core = [name("foundation")];
        let missing = [name("missing")];
        let spawn = name("multiprocessing.spawn");
        let run =
            |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior, core, spawn| {
                discover(
                    session,
                    resolver,
                    DiscoveryRequest {
                        plan: &plan,
                        entries: vec![DiscoveryEntry::File(path.clone())],
                        support: SupportRoots {
                            explicit: &explicit,
                            core,
                            spawn,
                        },
                        target,
                        platform: None,
                        prior,
                        fixed: &BTreeMap::new(),
                        sdk_sources: SdkSources::Checkout(None),
                        plan_lowering: true,
                        diagnostic_authority: [0; 32],
                    },
                    |name, _, _| Ok(Some(unsealed(name))),
                    |_| panic!("valid sources need no diagnostic"),
                )
            };
        let cold = run(&mut session, &mut resolver, None, &core[..], Some(&spawn)).unwrap();
        let names_in_demand = |answer: &DiscoveredSources| {
            answer
                .program
                .demand()
                .modules
                .keys()
                .map(|id| answer.program.source(*id).unwrap().name().to_owned())
                .collect::<BTreeSet<_>>()
        };
        let names = names_in_demand(&cold);
        for name in [
            "included",
            "included.child",
            "foundation",
            "core_dependency",
            "multiprocessing_extra",
        ] {
            assert!(names.contains(name), "missing {name}");
        }
        assert_eq!(
            cold.support_roots[&SupportRole::Explicit],
            BTreeSet::from([cold.sources["included.child"].input.id])
        );
        assert_eq!(
            cold.support_roots[&SupportRole::Core],
            BTreeSet::from([cold.sources["foundation"].input.id])
        );
        assert!(!names.contains("multiprocessing"));
        assert!(!cold.support_roots.contains_key(&SupportRole::Spawn));
        assert!(cold.lowering_projection().is_some());

        fs::write(&path, format!("{dormant}invoke()\n")).unwrap();
        resolver.synchronize(std::slice::from_ref(&path)).unwrap();
        let activated = run(
            &mut session,
            &mut resolver,
            Some(&cold),
            &core,
            Some(&spawn),
        )
        .unwrap();
        let names = names_in_demand(&activated);
        assert!(names.contains("multiprocessing.spawn"));
        assert!(names.contains("spawn_dependency"));
        assert_eq!(
            activated.support_roots[&SupportRole::Spawn],
            BTreeSet::from([activated.sources["multiprocessing.spawn"].input.id])
        );
        activated.validate().unwrap();

        let disabled = run(&mut session, &mut resolver, Some(&activated), &core, None).unwrap();
        assert!(!disabled.support_roots.contains_key(&SupportRole::Spawn));
        assert!(!names_in_demand(&disabled).contains("spawn_dependency"));
        assert!(matches!(
            run(&mut session, &mut resolver, Some(&disabled), &missing, None),
            Err(DiscoveryError::Input(message)) if message == "required support module has no source: missing"
        ));
    }

    #[test]
    fn filesystem_refused_package_blocks_child_until_repaired() {
        assert_refused_package_blocks_child(
            "try:\n    import broken.child\nexcept SyntaxError:\n    pass\n",
            false,
        );
    }

    #[test]
    fn filesystem_lowering_stops_at_refused_package_until_repaired() {
        assert_refused_package_blocks_child("def dormant():\n    import broken.child\n", true);
    }

    fn assert_refused_package_blocks_child(entry_text: &str, plan_lowering: bool) {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let entry = cwd.join("app.py");
        let package = cwd.join("broken");
        let init = package.join("__init__.py");
        let child = package.join("child.py");
        let invalid = b"\xef\xbb\xbfvalue = '\xff'\n";
        fs::write(&entry, entry_text).unwrap();
        fs::create_dir(&package).unwrap();
        fs::write(&init, invalid).unwrap();
        fs::write(&child, "value = 19\n").unwrap();
        let logical_filename = PathBuf::from("logical/__init__.py");
        let diagnostic = || {
            SyntaxDiagnostic {
            kind: SyntaxErrorKind::Syntax,
            args: SyntaxErrorArgs::Located {
                message: "Non-UTF-8 code starting with '\\xff' on line 1, but no encoding declared; see https://peps.python.org/pep-0263/ for details".into(),
                location: SyntaxLocation {
                    filename: None,
                    lineno: Some(1),
                    offset: Some(10),
                    text: Some("value = '�'".into()),
                },
                end: Some((Some(1), Some(10))),
            },
            overrides: Box::new([SyntaxOverride::Filename(Some(
                logical_filename.to_str().unwrap().into(),
            ))]),
        }
        };
        let classifications = std::cell::Cell::new(0);
        let authority = [1; 32];
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let run = |session: &mut OwnerSession,
                   resolver: &mut FilesystemResolver,
                   prior,
                   diagnose: bool,
                   expected_sha256: Option<[u8; 32]>,
                   diagnostic_authority| {
            let members = expected_sha256
                .map(|digest| BTreeMap::from([(PathBuf::from("__init__.py"), digest)]));
            let sdk_sources = match &members {
                Some(members) => SdkSources::Installed {
                    root: &package,
                    members,
                },
                None => SdkSources::Checkout(None),
            };
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &SearchPlan::new(vec![cwd.clone()]),
                    entries: vec![DiscoveryEntry::File(entry.clone())],
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    sdk_sources,
                    plan_lowering,
                    diagnostic_authority,
                },
                |name, _, _| {
                    let mut source = unsealed(name);
                    if name == "broken" {
                        source.logical_filename = Some(logical_filename.clone());
                    }
                    Ok(Some(source))
                },
                |rejected| {
                    classifications.set(classifications.get() + 1);
                    assert_eq!(rejected.capture.path(), init);
                    assert_eq!(rejected.logical_filename, logical_filename);
                    assert_eq!(rejected.target, target);
                    match rejected.rejection {
                        SyntaxRejection::Decode { bytes, cause } => {
                            assert_eq!(bytes, invalid);
                            assert_eq!(cause.kind(), std::io::ErrorKind::InvalidData);
                        }
                        SyntaxRejection::Parse { .. } => panic!("invalid bytes reached the parser"),
                    }
                    diagnose.then(|| SourceAssessment::Refused(diagnostic()))
                },
            )
        };
        assert!(run(&mut session, &mut resolver, None, false, None, authority).is_err());
        assert_eq!(classifications.get(), 1);
        let mismatched = run(
            &mut session,
            &mut resolver,
            None,
            true,
            Some([0; 32]),
            authority,
        )
        .err()
        .unwrap();
        assert!(
            mismatched
                .to_string()
                .contains("SDK source differs from its manifest")
        );
        assert_eq!(classifications.get(), 1);
        let first = run(&mut session, &mut resolver, None, true, None, authority).unwrap();
        assert_eq!(classifications.get(), 2);
        first.validate().unwrap();
        let app = first.sources["app"].input.id;
        let refused = first.refused["broken"].id;
        assert_eq!(
            first.providers[&app]["broken"],
            SourceAdmission::Leaf(refused, ProgramLeafKind::RefusedSource)
        );
        assert_eq!(
            first.refused["broken"].capture.sha256(),
            &<[u8; 32]>::from(Sha256::digest(invalid))
        );
        assert_eq!(*first.refused["broken"].diagnostic, diagnostic());
        assert!(!first.resolved.contains_key("broken.child"));
        assert_eq!(first.program.pending_providers().count(), 0);
        if plan_lowering {
            let lowering = first.lowering.as_ref().unwrap();
            assert!(lowering.provider_queries.is_empty());
            assert_eq!(lowering.dependencies[&app], BTreeSet::from([refused]));
            assert_eq!(first.program.demand().modules.len(), 1);
            let projection = first.lowering_projection().unwrap();
            let [module] = projection.modules.as_slice() else {
                panic!("the refused package cannot gain a source lowering job");
            };
            assert_eq!(module.name, "app");
            assert_eq!(module.source_key, first.sources["app"].input.key);
            assert_eq!(module.dependencies, ["broken"]);
            assert!(module.provider_queries.is_empty());
        }

        let unchanged = run(
            &mut session,
            &mut resolver,
            Some(&first),
            false,
            None,
            authority,
        )
        .unwrap();
        assert_eq!(classifications.get(), 2);
        assert!(Arc::ptr_eq(
            &first.refused["broken"].diagnostic,
            &unchanged.refused["broken"].diagnostic
        ));
        assert!(Arc::ptr_eq(&first.program, &unchanged.program));
        assert!(Arc::ptr_eq(
            &first.refused["broken"].capture,
            &unchanged.refused["broken"].capture
        ));
        assert!(
            run(
                &mut session,
                &mut resolver,
                Some(&unchanged),
                false,
                None,
                [2; 32]
            )
            .is_err()
        );
        assert_eq!(classifications.get(), 3);

        fs::write(&init, "value = 17\n").unwrap();
        resolver.synchronize(std::slice::from_ref(&init)).unwrap();
        assert!(unchanged.validate().is_err());
        let repaired = run(
            &mut session,
            &mut resolver,
            Some(&unchanged),
            false,
            None,
            authority,
        )
        .unwrap();
        assert_eq!(classifications.get(), 3);
        repaired.validate().unwrap();
        assert!(repaired.refused.is_empty());
        assert_eq!(
            repaired.providers[&app]["broken.child"],
            SourceAdmission::Admitted(repaired.sources["broken.child"].input.id)
        );
        if plan_lowering {
            let lowering = repaired.lowering.as_ref().unwrap();
            let parent = repaired.sources["broken"].input.id;
            let child = repaired.sources["broken.child"].input.id;
            assert!(lowering.provider_queries.is_empty());
            assert_eq!(lowering.dependencies[&app], BTreeSet::from([parent, child]));
            assert_eq!(repaired.program.demand().modules.len(), 1);
            let projection = repaired.lowering_projection().unwrap();
            assert_eq!(
                projection.modules[0].dependencies,
                ["broken", "broken.child"]
            );
        }
    }

    #[test]
    fn entry_diagnostic_keeps_target_and_logical_filename() {
        assert_entry_diagnostic(DiagnosticChange::None);
    }

    #[test]
    fn entry_diagnostic_refuses_a_changed_physical_generation() {
        assert_entry_diagnostic(DiagnosticChange::Contents);
    }

    #[test]
    fn entry_diagnostic_refuses_a_changed_file_selector() {
        assert_entry_diagnostic(DiagnosticChange::Selector);
    }

    #[derive(Clone, Copy)]
    enum DiagnosticChange {
        None,
        Contents,
        Selector,
    }

    fn assert_entry_diagnostic(change: DiagnosticChange) {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let original = cwd.join("original");
        let alias = Path::new("candidate");
        let path = original.join("entry.py");
        let selector = cwd.join(alias).join("entry.py");
        let logical = PathBuf::from("logical/__init__.py");
        let code = "def f():\r\npass\r\n";
        fs::create_dir(&original).unwrap();
        fs::write(&path, code).unwrap();
        link_directory(&cwd, alias, Path::new("original"));
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let result = discover(
            &mut session,
            &mut resolver,
            DiscoveryRequest {
                support: SupportRoots::default(),
                plan: &SearchPlan::new(vec![original]),
                entries: vec![DiscoveryEntry::File(selector.clone())],
                target,
                platform: None,
                prior: None,
                fixed: &BTreeMap::new(),
                sdk_sources: SdkSources::Checkout(None),
                plan_lowering: true,
                diagnostic_authority: [0; 32],
            },
            |name, selected, _| {
                assert_eq!(
                    name, "entry",
                    "an invalid entry cannot discover other imports"
                );
                assert_eq!(selected, path);
                let mut binding = unsealed(name);
                binding.logical_filename = Some(logical.clone());
                Ok(Some(binding))
            },
            |request| {
                assert_eq!(request.capture.path(), path);
                assert_eq!(
                    request.capture.sha256(),
                    &<[u8; 32]>::from(Sha256::digest(code))
                );
                assert_eq!(request.logical_filename, logical);
                assert_eq!(request.target, target);
                let SyntaxRejection::Parse {
                    text,
                    cause: ProgramSourceRefusal::Parse(_),
                } = request.rejection
                else {
                    panic!("expected a grammar rejection");
                };
                assert_eq!(text, "def f():\npass\n");
                match change {
                    DiagnosticChange::None => {}
                    DiagnosticChange::Contents => fs::write(&path, "pass\n").unwrap(),
                    DiagnosticChange::Selector => {
                        let replacement = Path::new("replacement");
                        fs::create_dir(cwd.join(replacement)).unwrap();
                        fs::write(cwd.join(replacement).join("entry.py"), "pass\n").unwrap();
                        unlink_directory(&cwd.join(alias));
                        link_directory(&cwd, alias, replacement);
                    }
                }
                Some(SourceAssessment::Refused(SyntaxDiagnostic {
                    kind: SyntaxErrorKind::Indentation,
                    args: SyntaxErrorArgs::Located {
                        message: "expected an indented block after function definition on line 1"
                            .into(),
                        location: SyntaxLocation {
                            filename: Some(logical.display().to_string()),
                            lineno: Some(2),
                            offset: Some(1),
                            text: Some("pass\n".into()),
                        },
                        end: Some((Some(2), Some(5))),
                    },
                    overrides: Box::new([]),
                }))
            },
        );
        let stale_message = match change {
            DiagnosticChange::None => None,
            DiagnosticChange::Contents => Some("source changed during diagnosis"),
            DiagnosticChange::Selector => Some("entry file changed during build"),
        };
        if let Some(stale_message) = stale_message {
            assert!(matches!(result, Err(DiscoveryError::Input(message))
                if message.contains(stale_message)));
            return;
        }
        let Some(error @ DiscoveryError::RejectedEntry { .. }) = result.err() else {
            panic!("the entry must return a typed syntax diagnostic");
        };
        assert_eq!(
            error.to_string(),
            "logical/__init__.py: IndentationError: expected an indented block after function definition on line 1 (module entry)"
        );
        let DiscoveryError::RejectedEntry {
            name,
            filename,
            diagnostic,
        } = error
        else {
            unreachable!();
        };
        assert_eq!(name, "entry");
        assert_eq!(filename, logical);
        assert_eq!(diagnostic.kind, SyntaxErrorKind::Indentation);
        assert!(diagnostic.overrides.is_empty());
        assert!(matches!(diagnostic.args, SyntaxErrorArgs::Located {
            ref location, end: Some((Some(2), Some(5))), ..
        } if location.text.as_deref() == Some("pass\n")));
    }

    #[test]
    fn module_entry_refuses_its_parent_before_admitting_the_child() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let package = cwd.join("package");
        fs::create_dir(&package).unwrap();
        let init = package.join("__init__.py");
        let child = package.join("child.py");
        fs::write(&init, "):\n").unwrap();
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let plan = SearchPlan::new(vec![cwd]);
        for child_present in [false, true] {
            if child_present {
                fs::write(&child, "def f():\npass\n").unwrap();
                resolver.synchronize(std::slice::from_ref(&child)).unwrap();
            }
            let result = discover(
                &mut session,
                &mut resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &plan,
                    entries: vec![DiscoveryEntry::Module(
                        ModuleName::new_static("package.child").unwrap(),
                    )],
                    target,
                    platform: None,
                    prior: None,
                    fixed: &BTreeMap::new(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| {
                    assert_eq!(name, "package", "the child must not be admitted");
                    Ok(Some(unsealed(name)))
                },
                |rejected| {
                    assert_eq!(rejected.capture.path(), init);
                    assert!(matches!(
                        rejected.rejection,
                        SyntaxRejection::Parse { text: "):\n", .. }
                    ));
                    Some(SourceAssessment::Refused(SyntaxDiagnostic {
                        kind: SyntaxErrorKind::Syntax,
                        args: SyntaxErrorArgs::Located {
                            message: "unmatched ')'".into(),
                            location: SyntaxLocation {
                                filename: Some(init.display().to_string()),
                                lineno: Some(1),
                                offset: Some(1),
                                text: Some("):".into()),
                            },
                            end: Some((Some(1), Some(1))),
                        },
                        overrides: Box::new([]),
                    }))
                },
            );
            assert!(
                matches!(result, Err(DiscoveryError::RejectedEntry { name, filename, .. })
                if name == "package" && filename == init)
            );
        }
    }

    #[test]
    fn unavailable_codec_feeds_captured_bytes_to_the_normal_parser() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let path = cwd.join("app.py");
        let raw = b"# coding: utf-7\r\nvalue = '+AOk-'\r\n";
        fs::write(&path, raw).unwrap();
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let plan = SearchPlan::new(vec![cwd]);
        let discover_entry =
            |session: &mut OwnerSession,
             resolver: &mut FilesystemResolver,
             prior,
             diagnostic_authority,
             support_roots: Vec<String>,
             diagnose: &mut dyn FnMut(RejectedSource<'_>) -> Option<SourceAssessment>| {
                discover(
                    session,
                    resolver,
                    DiscoveryRequest {
                        support: SupportRoots::default(),
                        plan: &plan,
                        entries: vec![DiscoveryEntry::File(path.clone())],
                        target,
                        platform: None,
                        prior,
                        fixed: &BTreeMap::new(),
                        sdk_sources: SdkSources::Checkout(None),
                        plan_lowering: true,
                        diagnostic_authority,
                    },
                    |name, selected, _| {
                        assert_eq!(selected, path, "the entry has no imports");
                        let mut binding = unsealed(name);
                        binding.support_roots.clone_from(&support_roots);
                        Ok(Some(binding))
                    },
                    diagnose,
                )
            };
        let mut decode = |request: RejectedSource<'_>| {
            assert_eq!(request.capture.path(), path);
            let SyntaxRejection::Decode { bytes, cause } = request.rejection else {
                panic!("expected a codec request");
            };
            assert_eq!(bytes, raw);
            assert_eq!(cause.kind(), std::io::ErrorKind::Unsupported);
            Some(SourceAssessment::Decoded(
                "# coding: utf-7\r\nvalue = 'é'\r\n".into(),
            ))
        };
        let parsed = discover_entry(
            &mut session,
            &mut resolver,
            None,
            [1; 32],
            Vec::new(),
            &mut decode,
        )
        .unwrap();
        parsed.validate().unwrap();
        let AdmittedSource { input, capture, .. } = &parsed.sources["app"];
        assert_eq!(input.key, text_key("# coding: utf-7\nvalue = 'é'\n"));
        assert_eq!(capture.sha256(), &<[u8; 32]>::from(Sha256::digest(raw)));
        let retained = discover_entry(
            &mut session,
            &mut resolver,
            Some(&parsed),
            [1; 32],
            Vec::new(),
            &mut |_| panic!("the unchanged parsed view should be reused"),
        )
        .unwrap();
        assert!(Arc::ptr_eq(capture, &retained.sources["app"].capture));

        let changed_authority = discover_entry(
            &mut session,
            &mut resolver,
            Some(&parsed),
            [2; 32],
            Vec::new(),
            &mut |_| None,
        );
        assert!(matches!(changed_authority, Err(DiscoveryError::Input(_))));

        let new_view = discover_entry(
            &mut session,
            &mut resolver,
            Some(&parsed),
            [1; 32],
            vec!["value".into()],
            &mut decode,
        )
        .unwrap();
        assert_eq!(new_view.sources["app"].input.key, input.key);
        assert_eq!(new_view.sources["app"].capture.sha256(), capture.sha256());
    }

    #[test]
    fn successor_session_keeps_the_accepted_graph_after_a_missed_shadow_change() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let high = cwd.join("high");
        let low = cwd.join("low");
        fs::create_dir(&high).unwrap();
        fs::create_dir(&low).unwrap();
        let entry = cwd.join("app.py");
        let old = low.join("provider.py");
        let new = high.join("provider.py");
        fs::write(&entry, "import provider\n").unwrap();
        fs::write(&old, "value = 1\n").unwrap();
        let plan = SearchPlan::new(vec![high, low]);
        let target = TargetMinor::Py315;
        let stage = |session: &mut OwnerSession, operation, refresh| {
            session
                .stage_filesystem_revision(
                    FilesystemRevisionRequest {
                        operation,
                        cwd: &cwd,
                        refresh,
                        graph: DiscoveryRequest {
                            support: SupportRoots::default(),
                            plan: &plan,
                            entries: vec![DiscoveryEntry::File(entry.clone())],
                            target,
                            platform: None,
                            prior: None,
                            fixed: &BTreeMap::new(),
                            sdk_sources: SdkSources::Checkout(None),
                            plan_lowering: true,
                            diagnostic_authority: [0; 32],
                        },
                    },
                    |name, _, _| Ok(Some(unsealed(name))),
                    |_| panic!("all files are valid"),
                )
                .unwrap()
        };
        let mut session = OwnerSession::default();
        let original = stage(&mut session, 1, FilesystemRefresh::Fresh);
        let old_graph = Arc::clone(&original.sources);
        session
            .publish_filesystem_revision(original, |fence| fence.commit(|| Ok(())))
            .unwrap();
        let workspace = session.into_retained_filesystem().unwrap();
        std::thread::scope(|scope| {
            scope
                .spawn(move || {
                    let mut session = OwnerSession::from_retained_filesystem(workspace);
                    assert_eq!(session.operation, None);
                    assert!(session.filesystem.resolver.is_some());

                    let stale = stage(&mut session, 2, FilesystemRefresh::Changed(&[]));
                    assert!(session.filesystem.resolver.is_none());
                    assert!(Arc::ptr_eq(&old_graph.program, &stale.sources.program));
                    assert!(Arc::ptr_eq(
                        &old_graph.sources["provider"].capture,
                        &stale.sources.sources["provider"].capture
                    ));
                    // A shadow can appear while the publisher obtains custody.
                    // Validation must still reject it before the first write.
                    assert_eq!(
                        session
                            .publish_filesystem_revision(stale, |fence| {
                                fs::write(&new, "value = 2\n").unwrap();
                                fence.commit(|| -> Result<(), String> {
                                    panic!("a rejected graph cannot publish output")
                                })
                            })
                            .unwrap_err(),
                        "filesystem provider changed during build: provider"
                    );
                    assert!(session.filesystem.resolver.is_none());
                    assert!(Arc::ptr_eq(
                        session.filesystem.admitted.as_ref().unwrap(),
                        &old_graph
                    ));

                    let recovered = stage(&mut session, 2, FilesystemRefresh::Changed(&[]));
                    assert_eq!(recovered.sources.sources["provider"].capture.path(), new);
                    let superseded = stage(&mut session, 2, FilesystemRefresh::Changed(&[]));
                    let failed = stage(&mut session, 2, FilesystemRefresh::Changed(&[]));
                    assert_eq!(
                        session
                            .publish_filesystem_revision(failed, |fence| {
                                fence.commit(|| Err::<(), _>("output commit failed".into()))
                            })
                            .unwrap_err(),
                        "output commit failed"
                    );
                    assert!(session.filesystem.resolver.is_some());
                    assert!(Arc::ptr_eq(
                        session.filesystem.admitted.as_ref().unwrap(),
                        &old_graph
                    ));

                    session
                        .publish_filesystem_revision(recovered, |fence| fence.commit(|| Ok(())))
                        .unwrap();
                    assert!(session.filesystem.resolver.is_some());
                    assert_eq!(
                        session
                            .publish_filesystem_revision::<()>(superseded, |_| {
                                panic!("a superseded graph cannot publish output")
                            })
                            .unwrap_err(),
                        "filesystem graph has been superseded"
                    );
                    assert_eq!(session.revisions.slots.len(), 2);
                    assert_eq!(
                        session.filesystem.admitted.as_ref().unwrap().sources["provider"]
                            .capture
                            .path(),
                        new
                    );
                })
                .join()
                .unwrap();
        });
    }

    #[test]
    fn selected_file_is_rechecked_under_publication_custody() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let original_root = Path::new("original");
        let replacement_root = Path::new("replacement");
        let alias = Path::new("candidate");
        let old = cwd.join(original_root).join("command.py");
        let replacement = cwd.join(replacement_root).join("command.py");
        let selector = alias.join("command.py");
        fs::create_dir(cwd.join(original_root)).unwrap();
        fs::create_dir(cwd.join(replacement_root)).unwrap();
        fs::write(&old, "value = 1\n").unwrap();
        fs::write(&replacement, "value = 2\n").unwrap();
        link_directory(&cwd, alias, original_root);

        let plan = SearchPlan::new(vec![cwd.clone()]);
        let stage = |session: &mut OwnerSession, operation| {
            session
                .stage_filesystem_revision(
                    FilesystemRevisionRequest {
                        operation,
                        cwd: &cwd,
                        refresh: FilesystemRefresh::Fresh,
                        graph: DiscoveryRequest {
                            plan: &plan,
                            entries: vec![DiscoveryEntry::File(selector.clone())],
                            support: SupportRoots::default(),
                            target: TargetMinor::Py315,
                            platform: None,
                            prior: None,
                            fixed: &BTreeMap::new(),
                            sdk_sources: SdkSources::Checkout(None),
                            plan_lowering: true,
                            diagnostic_authority: [0; 32],
                        },
                    },
                    |name, _, _| Ok(Some(unsealed(name))),
                    |_| panic!("both sources parse"),
                )
                .unwrap()
        };
        let mut session = OwnerSession::default();
        let staged = stage(&mut session, 1);
        let original = &staged.sources.sources["original.command"].capture;
        assert_eq!(original.path(), old);
        assert!(original.is_current());
        unlink_directory(&cwd.join(alias));
        link_directory(&cwd, alias, replacement_root);
        let error = session
            .publish_filesystem_revision(staged, |fence| {
                fence.commit(|| -> Result<(), String> { panic!("stale file cannot publish") })
            })
            .unwrap_err();
        assert_eq!(
            error,
            format!("entry file changed during build: {}", selector.display())
        );

        let admitted = stage(&mut session, 2);
        assert_eq!(
            admitted.sources.sources["replacement.command"]
                .capture
                .path(),
            replacement
        );
        session
            .publish_filesystem_revision(admitted, |fence| fence.commit(|| Ok(())))
            .unwrap();
    }

    #[test]
    fn module_entry_admission_and_publication_share_the_import_resolver() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let source = cwd.join("vendor");
        fs::create_dir(&source).unwrap();
        fs::create_dir(cwd.join("logical")).unwrap();
        fs::write(cwd.join("logical/__init__.py"), "root = True\n").unwrap();
        let init = source.join("__init__.py");
        let main = source.join("__main__.py");
        fs::write(&init, "value = 1\n").unwrap();
        let mut plan = SearchPlan::new(vec![cwd.clone()]);
        plan.alias_package("logical.vendor", source).unwrap();
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let fixed = BTreeMap::new();
        let run = |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &plan,
                    entries: vec![DiscoveryEntry::Module(
                        ModuleName::new_static("logical.vendor").unwrap(),
                    )],
                    target,
                    platform: None,
                    prior,
                    fixed: &fixed,
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| Ok(Some(unsealed(name))),
                |_| panic!("valid sources must never need a diagnostic"),
            )
            .unwrap()
        };
        let first = run(&mut session, &mut resolver, None);
        assert_eq!(first.sources["logical.vendor"].capture.path(), init);
        first.validate().unwrap();

        fs::write(&main, "value = 2\n").unwrap();
        assert_eq!(
            first.validate().unwrap_err(),
            "entry module changed during build: logical.vendor"
        );
        resolver.synchronize(std::slice::from_ref(&main)).unwrap();
        let next = run(&mut session, &mut resolver, Some(&first));
        assert_eq!(next.sources["logical.vendor.__main__"].capture.path(), main);
        assert_eq!(next.sources["logical.vendor"].capture.path(), init);
        assert!(
            next.program
                .demand()
                .modules
                .contains_key(&next.sources["logical"].input.id)
        );
        next.validate().unwrap();
    }

    #[test]
    fn a_root_owns_source_admission_and_reuses_syntax_across_byte_generations() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let entry = cwd.join("app.py");
        let plugins = cwd.join("plugins");
        let support = plugins.join("support.py");
        fs::create_dir_all(&plugins).unwrap();
        fs::write(
            &entry,
            "from plugins.support import value\ndef dormant():\n    import unused\n    import optional\n",
        )
        .unwrap();
        fs::write(cwd.join("unused.py"), "raise RuntimeError\n").unwrap();
        let original = b"value = 73\n";
        let edited = b"\xef\xbb\xbfvalue = 73\r\n";
        fs::write(&support, original).unwrap();
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let run = |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &SearchPlan::new(vec![cwd.clone()]),
                    entries: vec![DiscoveryEntry::File(entry.clone())],
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| Ok(Some(unsealed(name))),
                |_| panic!("valid sources must never need a diagnostic"),
            )
            .unwrap()
        };
        let first = run(&mut session, &mut resolver, None);
        first.validate().unwrap();
        assert_eq!(first.program.pending_providers().count(), 0);
        assert_eq!(first.settling_passes, 2);
        assert_eq!(
            first.sources.keys().map(String::as_str).collect::<Vec<_>>(),
            ["app", "plugins.support", "unused"]
        );
        let app = &first.sources["app"].input;
        let unused = first.sources["unused"].input.id;
        let plan = first.lowering.as_ref().unwrap();
        assert!(plan.provider_queries.is_empty());
        assert!(plan.dependencies[&app.id].contains(&unused));
        assert!(!plan.dependencies.contains_key(&unused));
        assert!(!first.program.demand().modules.contains_key(&unused));
        assert_eq!(
            first.providers[&app.id]["optional"],
            SourceAdmission::ObservedAbsent
        );
        let AdmittedSource {
            input: source_before,
            capture: physical_before,
            ..
        } = &first.sources["plugins.support"];
        let (namespace, portions) = &first.namespaces["plugins"];
        assert_eq!(portions, std::slice::from_ref(&plugins));
        assert_eq!(
            first.providers[&app.id]["plugins"],
            SourceAdmission::Leaf(*namespace, ProgramLeafKind::Namespace)
        );
        assert_eq!(
            first.providers[&app.id]["plugins.support"],
            SourceAdmission::Admitted(source_before.id)
        );
        assert_eq!(
            *physical_before.sha256(),
            <[u8; 32]>::from(Sha256::digest(original))
        );

        fs::write(&support, edited).unwrap();
        assert!(
            first
                .validate()
                .unwrap_err()
                .starts_with("source changed during build:")
        );
        resolver
            .synchronize(std::slice::from_ref(&support))
            .unwrap();
        let second = run(&mut session, &mut resolver, Some(&first));
        let AdmittedSource {
            input: source_after,
            capture: physical_after,
            ..
        } = &second.sources["plugins.support"];
        assert_eq!(
            *physical_after.sha256(),
            <[u8; 32]>::from(Sha256::digest(edited))
        );
        assert_ne!(physical_after.sha256(), physical_before.sha256());
        assert_eq!(source_before.id, source_after.id);
        assert_eq!(source_before.key, source_after.key);
        assert!(Arc::ptr_eq(&source_before.source, &source_after.source));
        assert!(Arc::ptr_eq(
            &first.sources["app"].capture,
            &second.sources["app"].capture
        ));

        let unchanged = run(&mut session, &mut resolver, Some(&second));
        assert!(Arc::ptr_eq(&second.program, &unchanged.program));
        assert!(Arc::ptr_eq(
            second.lowering.as_ref().unwrap(),
            unchanged.lowering.as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            physical_after,
            &unchanged.sources["plugins.support"].capture
        ));

        let initializer = plugins.join("__init__.py");
        let registration = cwd.join("registration.py");
        fs::write(&initializer, "import registration\n").unwrap();
        fs::write(&registration, "value = 17\n").unwrap();
        fs::remove_file(&support).unwrap();
        resolver
            .synchronize(&[initializer, registration, support.clone()])
            .unwrap();
        let third = run(&mut session, &mut resolver, Some(&unchanged));
        let root = third.sources["app"].input.id;
        let package = third.sources["plugins"].input.id;
        let dependency = third.sources["registration"].input.id;
        assert_eq!(third.program.pending_providers().count(), 0);
        assert_eq!(
            third.providers[&root]["plugins"],
            SourceAdmission::Admitted(package)
        );
        assert_eq!(
            third.providers[&root]["plugins.support"],
            SourceAdmission::ObservedAbsent
        );
        assert_eq!(
            third.providers[&package]["registration"],
            SourceAdmission::Admitted(dependency)
        );
        assert!(!third.sources.contains_key("plugins.support"));
        assert!(!third.namespaces.contains_key("plugins"));
        third.validate().unwrap();
        // No watcher event reached the resident database. Negative lookup
        // revalidation still rejects a newly available provider.
        fs::write(&support, original).unwrap();
        assert_eq!(
            third.validate().unwrap_err(),
            "filesystem provider changed during build: plugins.support"
        );
    }

    #[test]
    fn initializer_import_depth_does_not_restart_program_settlement() {
        const CHAIN: usize = 48;
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let entry = cwd.join("app.py");
        fs::write(&entry, "import layer_0\n").unwrap();
        for index in 0..CHAIN {
            let source = if index + 1 == CHAIN {
                "import layer_0\n".into()
            } else {
                format!("import layer_{}\n", index + 1)
            };
            fs::write(cwd.join(format!("layer_{index}.py")), source).unwrap();
        }
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let run = |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &SearchPlan::new(vec![cwd.clone()]),
                    entries: vec![DiscoveryEntry::File(entry.clone())],
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: false,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| Ok(Some(unsealed(name))),
                |_| panic!("valid sources must never need a diagnostic"),
            )
            .unwrap()
        };
        let answer = run(&mut session, &mut resolver, None);
        assert_eq!(answer.settling_passes, 1);
        assert_eq!(answer.sources.len(), CHAIN + 1);
        assert_eq!(answer.program.demand().modules.len(), CHAIN + 1);
        assert_eq!(answer.program.pending_providers().count(), 0);

        let relay = cwd.join("relay.py");
        fs::write(&relay, "def activate():\n    import layer_0\n").unwrap();
        fs::write(&entry, "from relay import activate\nactivate()\n").unwrap();
        resolver.synchronize(&[entry.clone(), relay]).unwrap();
        let reached = run(&mut session, &mut resolver, Some(&answer));
        assert_eq!(reached.settling_passes, 2);
        assert_eq!(reached.program.demand().modules.len(), CHAIN + 2);

        fs::write(&entry, "from relay import activate\n").unwrap();
        resolver.synchronize(&[entry.clone()]).unwrap();
        let dormant = run(&mut session, &mut resolver, Some(&reached));
        assert_eq!(dormant.settling_passes, 1);
        assert_eq!(dormant.program.demand().modules.len(), 2);
        assert!(!dormant.sources.contains_key("layer_0"));
    }

    #[test]
    fn selected_sdk_package_keeps_one_root_and_validates_only_that_scope() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let project = cwd.join("project");
        let sdk = cwd.join("sdk");
        let legacy = cwd.join("legacy");
        for root in [&project, &sdk, &legacy] {
            fs::create_dir_all(root.join("sealed")).unwrap();
            fs::write(root.join("sealed/__init__.py"), "pass\n").unwrap();
            fs::write(root.join("ordinary.py"), "pass\n").unwrap();
        }
        let entry = project.join("app.py");
        let available = sdk.join("sealed/available.py");
        let absent = sdk.join("sealed/unavailable.py");
        fs::write(
            &entry,
            "import ordinary\nimport sealed.available\nimport sealed.unavailable\nimport process_bridge\nimport frozen_helper\nimport target_refused\n",
        )
        .unwrap();
        fs::write(&available, "value = 17\n").unwrap();
        fs::write(legacy.join("sealed/unavailable.py"), "value = 99\n").unwrap();
        for name in ["process_bridge", "frozen_helper", "target_refused"] {
            fs::write(project.join(format!("{name}.py")), "raise RuntimeError\n").unwrap();
        }

        let mut plan = SearchPlan::new(vec![project.clone(), legacy.clone(), sdk.clone()]);
        plan.restrict_package("sealed".into(), vec![sdk.clone()])
            .unwrap();
        assert!(
            plan.restrict_package("sealed..unavailable".into(), vec![legacy.clone()])
                .is_err()
        );
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let expected: [u8; 32] = Sha256::digest(b"value = 17\n").into();
        let fixed = BTreeMap::from([
            (
                "process_bridge".into(),
                FixedProvider::NativeArtifact([1; 32]),
            ),
            ("frozen_helper".into(), FixedProvider::RuntimeOnly),
            ("target_refused".into(), FixedProvider::PolicyExcluded),
        ]);
        let run =
            |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior, expected| {
                let members = BTreeMap::from([
                    (
                        PathBuf::from("sealed/__init__.py"),
                        Sha256::digest(b"pass\n").into(),
                    ),
                    (PathBuf::from("sealed/available.py"), expected),
                ]);
                discover(
                    session,
                    resolver,
                    DiscoveryRequest {
                        support: SupportRoots::default(),
                        plan: &plan,
                        entries: vec![DiscoveryEntry::File(entry.clone())],
                        target,
                        platform: None,
                        prior,
                        fixed: &fixed,
                        sdk_sources: SdkSources::Installed {
                            root: &sdk,
                            members: &members,
                        },
                        plan_lowering: true,
                        diagnostic_authority: [0; 32],
                    },
                    |name, _, _| Ok(Some(unsealed(name))),
                    |_| panic!("valid sources must never need a diagnostic"),
                )
            };
        let answer = run(&mut session, &mut resolver, None, expected).unwrap();
        let root = answer.sources["app"].input.id;
        assert_eq!(
            answer.sources["ordinary"].capture.path(),
            project.join("ordinary.py")
        );
        assert_eq!(
            answer.sources["sealed"].capture.path(),
            sdk.join("sealed/__init__.py")
        );
        assert_eq!(answer.sources["sealed.available"].capture.path(), available);
        assert_eq!(
            answer.providers[&root]["sealed.unavailable"],
            SourceAdmission::ObservedAbsent
        );
        assert_eq!(
            answer.providers[&root]["process_bridge"],
            SourceAdmission::Leaf(
                answer.native_artifacts["process_bridge"].0,
                ProgramLeafKind::NativeArtifact
            )
        );
        assert_eq!(
            answer.providers[&root]["frozen_helper"],
            SourceAdmission::RuntimeOnly
        );
        assert_eq!(
            answer.providers[&root]["target_refused"],
            SourceAdmission::PolicyExcluded
        );
        assert_eq!(answer.sources.len(), 4);
        let native = answer.native_artifacts["process_bridge"].0;
        let lowering = answer.lowering.as_ref().unwrap();
        assert!(lowering.dependencies[&root].contains(&native));
        assert!(!lowering.dependencies.contains_key(&native));
        answer.validate().unwrap();

        fs::write(project.join("sealed/unavailable.py"), "value = 100\n").unwrap();
        answer.validate().unwrap();
        fs::write(&absent, "value = 101\n").unwrap();
        assert_eq!(
            answer.validate().unwrap_err(),
            "filesystem provider changed during build: sealed.unavailable"
        );
        resolver.synchronize(std::slice::from_ref(&absent)).unwrap();
        assert_eq!(
            run(&mut session, &mut resolver, Some(&answer), expected).err(),
            Some(DiscoveryError::Input(format!(
                "unlisted SDK source: {}",
                absent.display()
            )))
        );
        fs::remove_file(&absent).unwrap();
        resolver.synchronize(&[absent]).unwrap();
        let unlisted_namespace = sdk.join("sealed/unavailable");
        fs::create_dir(&unlisted_namespace).unwrap();
        resolver
            .synchronize(std::slice::from_ref(&unlisted_namespace))
            .unwrap();
        assert_eq!(
            run(&mut session, &mut resolver, Some(&answer), expected).err(),
            Some(DiscoveryError::Input(format!(
                "unlisted SDK namespace: {}",
                unlisted_namespace.display()
            )))
        );
        fs::remove_dir(&unlisted_namespace).unwrap();
        resolver.synchronize(&[unlisted_namespace]).unwrap();

        let wrong_digest = Sha256::digest(b"value = 18\n").into();
        let expected_error = format!(
            "SDK source differs from its manifest: {}",
            available.display()
        );
        assert_eq!(
            run(&mut session, &mut resolver, Some(&answer), wrong_digest).err(),
            Some(DiscoveryError::Input(expected_error.clone()))
        );
        let sealed = Path::new("sdk").join("sealed");
        let outside = Path::new("outside");
        fs::rename(cwd.join(&sealed), cwd.join(outside)).unwrap();
        link_directory(&cwd, &sealed, outside);
        resolver.synchronize(&[cwd.join(&sealed)]).unwrap();
        assert!(matches!(
            run(&mut session, &mut resolver, Some(&answer), expected),
            Err(DiscoveryError::Input(message)) if message.starts_with("cannot capture source ")
        ));
        unlink_directory(&cwd.join(&sealed));
        fs::rename(cwd.join(outside), cwd.join(&sealed)).unwrap();
        resolver.synchronize(&[cwd.join(sealed)]).unwrap();
        fs::write(&available, "value = 18\n").unwrap();
        assert_eq!(
            run(&mut session, &mut resolver, Some(&answer), expected).err(),
            Some(DiscoveryError::Input(expected_error))
        );
    }
}
