//! The image solver borrows the product's source search one request at a time.
use super::wire;
use super::{
    AdmissionFacts, CapturedSource, FixedProvider, Input, ModuleId, ModuleName, NativeBody,
    Observed, ProgramBinding, ProgramLeafKind, ProviderCheck, ProviderFailure, ProviderLookups,
    ProviderPathKind, ProviderUse, RootOwner, SourceAdmission, SourceAnalysis, SourceBinding,
    SourceDemand, SourceInputError, SourceRevisions, SourceSearch, SourceView,
};
use crate::backend_process::owner_scans::image_program::SourceFile;
use crate::backend_process::syntax_facts::bind_image_source;
use molt_build_record::writer::{Found, Reads, path_text};
use molt_discovery::NodeId;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::filesystem::LookupError;
use molt_discovery::flow::solve::{Access, Load, Loaded, SourceId, Sources, Use};
use molt_discovery::pinned_class::PinnedClass;
use molt_source_capture::host::Kind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) struct ImageInput {
    id: ModuleId,
    source: Arc<ProgramSource>,
    package: bool,
    analysis: SourceAnalysis,
}

impl SourceDemand for ImageInput {
    const SETTLE_GRAPH: bool = false;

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
        _: &mut SourceRevisions,
        _: SourceView,
        binding: ProgramBinding<'_>,
        prior: &Input,
    ) -> Arc<Self> {
        Arc::new(Self {
            id: prior.id,
            source: Arc::clone(&prior.source),
            package: binding.is_package,
            analysis: binding.analysis,
        })
    }

    fn acquire(
        revisions: &mut SourceRevisions,
        mut view: SourceView,
        binding: ProgramBinding<'_>,
        id: ModuleId,
        captured: &CapturedSource,
    ) -> Result<Arc<Self>, SourceInputError> {
        let digest = &captured.syntax_key;
        let source = if revisions.installed_view(&mut view, digest) {
            Arc::clone(&revisions.slots[&view].source)
        } else {
            Arc::new(
                revisions
                    .parse_with(&view, digest, &captured.text, bind_image_source)
                    .map_err(SourceInputError::Refused)?,
            )
        };
        Ok(Arc::new(Self {
            id,
            source,
            package: binding.is_package,
            analysis: binding.analysis,
        }))
    }
}

pub(crate) enum ImageProvider<'a> {
    Source {
        id: SourceId,
        name: &'a str,
        filename: &'a Path,
        is_package: bool,
        stdlib: bool,
        pinned_classes: &'a [(NodeId, PinnedClass)],
        /// Of the bytes of the source.
        sha256: &'a [u8; 32],
        /// The file that the code of the module reports.
        file: Option<SourceFile>,
    },
    Namespace(&'a [PathBuf]),
    RuntimeOnly,
    NativeArtifact,
    /// A module that CPython implements in C and that the library compiled from
    /// the pinned text. Its C imports these modules by name.
    PinnedC(&'a [ModuleName]),
    Extension,
    ObservedAbsent,
    /// The parser refuses the source. The path is there when it is not text.
    Invalid {
        source: Result<Box<wire::ProgramRefusedSource>, &'a Path>,
        owner: RootOwner,
    },
    Excluded,
    /// The source is third-party code that neither the entry imports nor the
    /// request admits by its package.
    Unadmitted,
}

/// Why the search has no answer for one module, so that the image has none.
/// A guest import error is not one of these: it is an answer.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum ProviderGap {
    Refused(ProviderRefusal),
    Fault(ProviderFault),
}

/// The program needs what an image cannot hold. No file or directory that the
/// build could not read gives one of these.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", tag = "gap", content = "detail")]
pub(crate) enum ProviderRefusal {
    /// The module supports a native artifact, which an image cannot hold.
    NativeSupport,
    /// The runtime or a native artifact provides the module.
    NoSource,
}

/// The build could not do its work. No change of the program is the repair, and
/// nothing keeps the cause for a later build.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case", tag = "gap", content = "detail")]
pub(crate) enum ProviderFault {
    /// The selected release or Molt promises a source, and this place has none.
    Missing(String),
    /// A file or a directory cannot be read, or it is not the admitted one.
    Unread { owner: RootOwner, error: String },
    /// A link gives the source a real path that is not text, and each stage names
    /// a file as text.
    NotText(#[serde(serialize_with = "path_text")] PathBuf),
    /// The search broke its own rule.
    Internal(SearchFault),
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SearchFault {
    /// The admission of a provider says which rule.
    Rule(String),
    /// It admitted a source and does not have it.
    LostSource,
    /// It gave no provider, not even an absent one.
    UnresolvedProvider,
    /// No source id is left.
    NoSourceId,
}

impl From<ProviderRefusal> for ProviderGap {
    fn from(refusal: ProviderRefusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<ProviderFault> for ProviderGap {
    fn from(fault: ProviderFault) -> Self {
        Self::Fault(fault)
    }
}

impl ProviderGap {
    /// What a user reads. The gap does not name its module.
    pub(crate) fn text(&self, module: &str) -> String {
        match self {
            Self::Refused(refusal) => refusal.text(module),
            Self::Fault(fault) => fault.text(module),
        }
    }
}

impl ProviderRefusal {
    pub(crate) fn text(&self, module: &str) -> String {
        match self {
            Self::NativeSupport => {
                format!("{module} supports a native artifact, which an image cannot hold")
            }
            Self::NoSource => format!("{module} has no Python source"),
        }
    }
}

impl ProviderFault {
    pub(crate) fn text(&self, module: &str) -> String {
        match self {
            Self::Missing(path) => format!("the toolchain has no source of {module}: {path}"),
            Self::Unread { owner, error } => {
                let owner = match owner {
                    RootOwner::Toolchain => "the toolchain",
                    RootOwner::Program => "the program",
                };
                format!("{owner} gave no source of {module}: {error}")
            }
            Self::NotText(path) => {
                format!("the path of {module} is not text: {}", path.display())
            }
            Self::Internal(fault) => format!("the search failed on {module}: {fault:?}"),
        }
    }
}

pub(crate) trait ImageSearch: Sources {
    /// `load`, with the reason that no answer exists.
    fn select(&mut self, name: &str, usage: Use) -> Result<Load, ProviderGap>;

    /// The module name and the source of an answer.
    fn origin(&self, id: SourceId) -> Option<(&str, &ProgramSource)>;

    /// Report the decision already made for this name. Never start another lookup.
    fn provider(&self, name: &str) -> Option<ImageProvider<'_>>;

    /// Each module that the pinned release gives, with its frozen names.
    fn pinned_names(&self) -> Vec<String>;

    /// Refuse a source or a provider that changed after its capture. The
    /// graph route has the same check. Both borrow the admitted captures.
    /// `reads` takes each source and each lookup that this confirms.
    fn unchanged(&self, reads: Option<&mut Reads>) -> Result<(), String>;
}

impl<P> ImageSearch for SourceSearch<'_, P, ImageInput>
where
    P: FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
{
    fn select(&mut self, name: &str, usage: Use) -> Result<Load, ProviderGap> {
        self.answer(name, usage)
    }

    fn origin(&self, id: SourceId) -> Option<(&str, &ProgramSource)> {
        let (name, source) = (self.stage.sources.iter())
            .find(|(_, source)| source_id(source.input.id).is_ok_and(|other| other == id))?;
        Some((name, &source.input.source))
    }

    fn provider(&self, name: &str) -> Option<ImageProvider<'_>> {
        let stage = &self.stage;
        let is_stdlib = |path: &Path| {
            let upstream = stage.admission.upstream.as_ref();
            (stage.sdk_sources.source_root()).is_some_and(|root| path.starts_with(root))
                || upstream.is_some_and(|upstream| path.starts_with(&upstream.lib))
        };
        if let Some((name, source)) = stage.sources.get_key_value(name) {
            let path = source.capture.path();
            let logical = source.view.logical_filename.as_deref();
            return Some(ImageProvider::Source {
                id: source_id(source.input.id).ok()?,
                name,
                filename: logical.unwrap_or(path),
                is_package: source.input.package,
                pinned_classes: &source.pinned_classes,
                stdlib: is_stdlib(path),
                sha256: source.capture.sha256(),
                file: logical.is_none().then(|| SourceFile {
                    sha256: *source.capture.sha256(),
                    text_is_bytes: source.text_is_bytes,
                }),
            });
        }
        // The request decides it, also when only the C of another module asks.
        if let Some(FixedProvider::NativeArtifact {
            body: NativeBody::PinnedC(_),
            runtime_imports,
        }) = stage.fixed.get(name)
        {
            return Some(ImageProvider::PinnedC(runtime_imports));
        }
        let selection = stage.resolved.get(name)?;
        if matches!(selection, super::ProviderSelection::Extension(_)) {
            return Some(ImageProvider::Extension);
        }
        if matches!(
            selection,
            super::ProviderSelection::ExcludedSource { external: true, .. }
        ) {
            return Some(ImageProvider::Unadmitted);
        }
        Some(match selection.admission() {
            SourceAdmission::PolicyExcluded => ImageProvider::Excluded,
            SourceAdmission::ObservedAbsent => ImageProvider::ObservedAbsent,
            SourceAdmission::RuntimeOnly => ImageProvider::RuntimeOnly,
            SourceAdmission::Leaf(_, ProgramLeafKind::NativeArtifact) => {
                ImageProvider::NativeArtifact
            }
            SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => {
                let refused = stage.refused.get(name)?;
                let path = refused.capture.path();
                let logical = refused.view.logical_filename.as_deref();
                ImageProvider::Invalid {
                    source: super::refused_row(name, &refused.capture, &refused.diagnostic)
                        .map(|mut row| {
                            if let Some(logical) = logical.and_then(Path::to_str) {
                                row.path = logical.to_owned();
                            }
                            Box::new(row)
                        })
                        .map_err(|_| path),
                    owner: refused.owner,
                }
            }
            SourceAdmission::Leaf(_, ProgramLeafKind::Namespace) => {
                ImageProvider::Namespace(&stage.namespaces.get(name)?.1)
            }
            SourceAdmission::Admitted(_) | SourceAdmission::RequiresResolver => return None,
        })
    }

    fn pinned_names(&self) -> Vec<String> {
        let upstream = self.stage.admission.upstream.iter();
        upstream
            .flat_map(|upstream| {
                let members = upstream.members.iter().map(|member| member.name);
                members.chain(upstream.frozen.iter().map(|(name, _)| *name))
            })
            .map(str::to_owned)
            .collect()
    }

    fn unchanged(&self, reads: Option<&mut Reads>) -> Result<(), String> {
        let stage = &self.stage;
        let lookups = reads.as_ref().map(|_| ProviderLookups::default());
        Observed {
            support_captures: &[],
            cwd: &self.cwd,
            target: self.target,
            search: self.plan,
            stdlib_source_root: stage.sdk_sources.source_root(),
            sdk_root: stage.sdk_sources.root(),
            entry_modules: &self.entry_modules,
            entry_files: &self.entry_files,
            sources: &stage.sources,
            refused: &stage.refused,
            namespaces: &stage.namespaces,
            resolved: &stage.resolved,
        }
        .validate_with(lookups.as_ref())?;
        let Some((reads, lookups)) = reads.zip(lookups) else {
            return Ok(());
        };
        let sources = stage.sources.values().map(|source| &source.capture);
        for capture in sources.chain(stage.refused.values().map(|refused| &refused.capture)) {
            reads.file(capture);
        }
        for (path, check, kind) in lookups.into_paths() {
            let found = match kind {
                ProviderPathKind::Absent => Found::Absent,
                ProviderPathKind::File => Found::of(Kind::File),
                ProviderPathKind::Directory => Found::of(Kind::Directory),
            };
            reads.lookup(&path, check == ProviderCheck::Entry, found);
        }
        Ok(())
    }
}

impl<P> SourceSearch<'_, P, ImageInput>
where
    P: FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
{
    fn answer(&mut self, name: &str, usage: Use) -> Result<Load, ProviderGap> {
        let stage = &mut self.stage;
        // File selectors and package entry points have already been
        // resolved. Never search again by the display name of that entry.
        // The solver records its own edges. Do not build the provider
        // wave's importer map as well.
        let selection = if let Some(source) = stage.sources.get(name) {
            SourceAdmission::Admitted(source.input.id)
        } else {
            stage.resolve_provider(
                self.session,
                &self.search,
                self.target,
                &mut self.source_policy,
                name,
                // Only live code asks, so an import of the entry is a reached one.
                match usage {
                    Use::Import(id) => ProviderUse::Import {
                        importer: ModuleId(id.0 as usize),
                        reached: true,
                    },
                    _ => ProviderUse::Support,
                },
            )?
        };
        Ok(match selection {
            SourceAdmission::Admitted(id) => {
                let input = &stage
                    .sources
                    .get(name)
                    .filter(|source| source.input.id == id)
                    .ok_or(ProviderFault::Internal(SearchFault::LostSource))?
                    .input;
                Load::Source(Loaded {
                    runtime_imports: stage.upstream_runtime_imports(name),
                    id: source_id(id)?,
                    source: Arc::clone(&input.source),
                    is_package: input.package,
                })
            }
            SourceAdmission::PolicyExcluded => Load::Excluded,
            SourceAdmission::ObservedAbsent
            | SourceAdmission::Leaf(_, ProgramLeafKind::Namespace) => {
                // A namespace has the name of a lost package when its directory
                // is there.
                if let Some(path) = stage.missing(&self.search, name)? {
                    return Err(ProviderFailure::Missing(path).into());
                }
                if matches!(selection, SourceAdmission::Leaf(..)) {
                    return Ok(Load::Namespace);
                }
                // CPython finds this file, so the module is not absent.
                if matches!(
                    stage.resolved.get(name),
                    Some(super::ProviderSelection::Extension(_))
                ) {
                    Load::Invalid
                } else {
                    Load::Absent
                }
            }
            // It has no source, so its import and each of its names are open. The
            // image gives it its row.
            SourceAdmission::Leaf(_, ProgramLeafKind::NativeArtifact)
                if matches!(
                    stage.native_artifacts.get(name),
                    Some((_, NativeBody::PinnedC(_)))
                ) =>
            {
                Load::Absent
            }
            SourceAdmission::RuntimeOnly
            | SourceAdmission::Leaf(_, ProgramLeafKind::NativeArtifact) => {
                return Err(ProviderRefusal::NoSource.into());
            }
            SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => Load::Invalid,
            SourceAdmission::RequiresResolver => {
                return Err(ProviderFault::Internal(SearchFault::UnresolvedProvider).into());
            }
        })
    }
}

impl From<ProviderFailure> for ProviderGap {
    /// No error of a read, a directory or a search gives a [`ProviderRefusal`].
    fn from(failure: ProviderFailure) -> Self {
        let error = failure.to_string();
        Self::Fault(match failure {
            ProviderFailure::NativeSupport => return ProviderRefusal::NativeSupport.into(),
            ProviderFailure::PathNotText(path)
            | ProviderFailure::Lookup {
                error: LookupError::NonUtf8Path(path),
                ..
            } => ProviderFault::NotText(path),
            ProviderFailure::Missing(path)
            | ProviderFailure::Lookup {
                error: LookupError::MissingFrozenSource { path, .. },
                ..
            } => ProviderFault::Missing(path.display().to_string()),
            ProviderFailure::Unread { owner, .. } => ProviderFault::Unread { owner, error },
            ProviderFailure::Rule(_) => ProviderFault::Internal(SearchFault::Rule(error)),
            ProviderFailure::Lookup { error: cause, .. } => match cause {
                LookupError::NoDirectory(root) => ProviderFault::Unread {
                    owner: root.owner,
                    error,
                },
                LookupError::Unread { owner, .. } => ProviderFault::Unread { owner, error },
                LookupError::EntryFile(_) => ProviderFault::Unread {
                    owner: RootOwner::Program,
                    error,
                },
                // The request and the plan refuse each of these before a search.
                LookupError::SearchPaths(_)
                | LookupError::InvalidPackageRule(_)
                | LookupError::InvalidPackageAlias(_)
                | LookupError::FrozenConflict(_)
                | LookupError::MissingFrozenSource { .. }
                | LookupError::NonUtf8Path(_) => ProviderFault::Internal(SearchFault::Rule(error)),
            },
        })
    }
}

impl<P> Sources for SourceSearch<'_, P, ImageInput>
where
    P: FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
{
    /// An import of the entry can admit third-party code. No other use can.
    fn access(&self, usage: Use) -> Access {
        match usage {
            Use::Import(id) if self.stage.entry_slots.contains(&ModuleId(id.0 as usize)) => {
                Access::Specific(usage)
            }
            _ => Access::Independent,
        }
    }
    fn load(&mut self, name: &str, usage: Use) -> Load {
        self.select(name, usage)
            .unwrap_or_else(|gap| Load::Failed(format!("{gap:?}").into()))
    }
}

fn source_id(slot: ModuleId) -> Result<SourceId, ProviderGap> {
    slot.0
        .try_into()
        .map(SourceId)
        .map_err(|_| ProviderFault::Internal(SearchFault::NoSourceId).into())
}
