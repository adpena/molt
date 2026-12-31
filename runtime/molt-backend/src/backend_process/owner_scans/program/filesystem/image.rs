//! The image solver borrows the product's source search one request at a time.
use super::{
    AdmissionFacts, CapturedSource, DiscoveryError, Input, ModuleId, Observed, ProgramBinding,
    ProgramLeafKind, ProviderCheck, ProviderLookups, ProviderPathKind, ProviderUse,
    SourceAdmission, SourceAnalysis, SourceBinding, SourceDemand, SourceInputError,
    SourceRevisions, SourceSearch, SourceView,
};
use crate::backend_process::syntax_facts::bind_image_source;
use molt_build_record::writer::{Found, Reads};
use molt_discovery::NodeId;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::flow::solve::{Access, Load, Loaded, SourceId, Sources, Use};
use molt_discovery::pinned_class::PinnedClass;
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
        capture: Option<&'a [u8; 32]>,
        support_roots: &'a [String],
        is_package: bool,
        stdlib: bool,
        pinned_classes: &'a [(NodeId, PinnedClass)],
    },
    Namespace(&'a [PathBuf]),
    RuntimeOnly,
    NativeArtifact,
    Extension,
    ObservedAbsent,
    Invalid,
    Excluded,
    /// The source is third-party code that neither the entry imports nor the
    /// request admits by its package.
    Unadmitted,
}

pub(crate) trait ImageSearch: Sources {
    /// Report the decision already made for this name. Never start another lookup.
    fn provider(&self, name: &str) -> Option<ImageProvider<'_>>;

    /// The name under which the search found this source.
    fn module(&self, id: SourceId) -> Option<&str>;

    /// Refuse a source or a provider that changed after its capture. The
    /// graph route has the same check. Both borrow the admitted captures.
    /// `reads` takes each source and each lookup that this confirms.
    fn unchanged(&self, reads: Option<&mut Reads>) -> Result<(), String>;
}

impl<P> ImageSearch for SourceSearch<'_, P, ImageInput>
where
    P: FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
{
    fn provider(&self, name: &str) -> Option<ImageProvider<'_>> {
        let stage = &self.stage;
        if let Some((name, source)) = stage.sources.get_key_value(name) {
            let path = source.capture.path();
            return Some(ImageProvider::Source {
                id: source_id(source.input.id).ok()?,
                name,
                capture: source
                    .codec_authority
                    .is_none()
                    .then_some(source.capture.sha256()),
                support_roots: &source.view.support_roots,
                filename: source.view.logical_filename.as_deref().unwrap_or(path),
                is_package: source.input.package,
                pinned_classes: &source.pinned_classes,
                stdlib: stage
                    .sdk_sources
                    .source_root()
                    .is_some_and(|root| path.starts_with(root))
                    || stage
                        .admission
                        .upstream
                        .as_ref()
                        .is_some_and(|upstream| path.starts_with(&upstream.lib)),
            });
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
            SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => ImageProvider::Invalid,
            SourceAdmission::Leaf(_, ProgramLeafKind::Namespace) => {
                ImageProvider::Namespace(&stage.namespaces.get(name)?.1)
            }
            SourceAdmission::Admitted(_) | SourceAdmission::RequiresResolver => return None,
        })
    }

    fn module(&self, id: SourceId) -> Option<&str> {
        let slot = ModuleId(id.0 as usize);
        let mut sources = self.stage.sources.iter();
        sources.find_map(|(name, source)| (source.input.id == slot).then_some(name.as_str()))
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
            reads.file(capture.path(), *capture.sha256());
        }
        for (path, check, kind) in lookups.into_paths() {
            let found = match kind {
                ProviderPathKind::Absent => Found::Absent,
                ProviderPathKind::File => Found::File,
                ProviderPathKind::Directory => Found::Directory,
                ProviderPathKind::Unlisted => {
                    reads.refuse(format!("cannot list {}", path.display()));
                    continue;
                }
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
    fn select(&mut self, name: &str, usage: Use) -> Result<Load, DiscoveryError> {
        let stage = &mut self.stage;
        stage.admission.native.require_image_source(name)?;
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
                if !stage.upstream_runtime_imports(name).is_empty() {
                    return Err(format!("unresolved upstream runtime imports for {name}").into());
                }
                let input = &stage
                    .sources
                    .get(name)
                    .filter(|source| source.input.id == id)
                    .ok_or_else(|| format!("lost source of {name}"))?
                    .input;
                Load::Source(Loaded {
                    id: source_id(id)?,
                    source: Arc::clone(&input.source),
                    is_package: input.package,
                })
            }
            SourceAdmission::PolicyExcluded => Load::Excluded,
            SourceAdmission::ObservedAbsent => {
                // A missing file promised by the selected release is a
                // provisioning failure. An ordinary absent module remains
                // a catchable import at run time.
                if let Some(upstream) = &stage.admission.upstream
                    && let Some(member) = upstream.member(name)
                {
                    return Err(format!(
                        "missing pinned CPython {} source for {name}: {}",
                        upstream.release,
                        upstream.lib.join(member.relative).display()
                    )
                    .into());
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
            SourceAdmission::RuntimeOnly
            | SourceAdmission::Leaf(_, ProgramLeafKind::NativeArtifact) => {
                return Err(
                    format!("image needs an admitted source or namespace for {name}").into(),
                );
            }
            SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => Load::Invalid,
            SourceAdmission::Leaf(_, ProgramLeafKind::Namespace) => Load::Namespace,
            SourceAdmission::RequiresResolver => {
                return Err(format!("provider of {name} was not resolved").into());
            }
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
            .unwrap_or_else(|error| Load::Failed(error.to_string().into_boxed_str()))
    }
}

fn source_id(slot: ModuleId) -> Result<SourceId, String> {
    slot.0
        .try_into()
        .map(SourceId)
        .map_err(|_| "source id capacity exhausted".into())
}
