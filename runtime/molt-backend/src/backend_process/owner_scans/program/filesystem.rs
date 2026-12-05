//! Resident execution discovery stages, using the hosted filesystem resolver.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use molt_build_record::reader::SourceCapture;
use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::{
    LoweringPlan, ModuleId, ProgramCatalog, ProgramLeafKind, ProgramProviderReads, SettledProgram,
    SourceAdmission, import_ancestors,
};
use molt_discovery::filesystem::{
    FilesystemProvider, FilesystemResolver, ModuleEntry, ModuleName, PlannedSearch, SearchPlan,
};
use molt_ir::content_digest::CompilationCacheKey;

use super::{CapturedSource, Input, OwnerSession, wire};

/// The provider reads and byte observations that gave the settled program
/// its imports. Keep this staged until the build-input owner admits them.
pub(super) struct DiscoveredSources {
    program: Arc<SettledProgram>,
    lowering: Option<Arc<LoweringPlan>>,
    sources: BTreeMap<String, (Arc<Input>, Arc<SourceCapture>)>,
    refused: BTreeMap<String, RefusedProvider>,
    namespaces: BTreeMap<String, (ModuleId, Vec<PathBuf>)>,
    native_artifacts: BTreeMap<String, (ModuleId, [u8; 32])>,
    providers: ProgramProviderReads,
    resolved: BTreeMap<Box<str>, SourceAdmission>,
    cwd: PathBuf,
    target: TargetMinor,
    search: SearchPlan,
    entry_modules: Vec<(ModuleName, ModuleEntry)>,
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
        for source in self
            .sources
            .values()
            .map(|(_, source)| source)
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

    fn validate_providers(&self) -> Result<(), String> {
        let mut fresh =
            FilesystemResolver::new(&self.cwd, self.target).map_err(|error| error.to_string())?;
        let search = fresh
            .search_plan(&self.search)
            .map_err(|error| error.to_string())?;
        for (request, admitted) in &self.entry_modules {
            let current = search
                .module_entry(request)
                .map_err(|error| error.to_string())?;
            if current.as_ref() != Some(admitted) {
                return Err(format!("entry module changed during build: {request}"));
            }
        }
        for (name, before) in &self.resolved {
            if matches!(
                before,
                SourceAdmission::RuntimeOnly
                    | SourceAdmission::PolicyExcluded
                    | SourceAdmission::Leaf(_, ProgramLeafKind::NativeArtifact)
            ) {
                continue; // Their authority is already admitted as a build input.
            }
            let now = search.resolve(name).map_err(|error| error.to_string())?;
            let same = match (*before, now) {
                (SourceAdmission::ObservedAbsent, FilesystemProvider::Absent) => true,
                (
                    SourceAdmission::Leaf(_, ProgramLeafKind::Namespace),
                    FilesystemProvider::Namespace(paths),
                ) => self
                    .namespaces
                    .get(name.as_ref())
                    .is_some_and(|(_, before)| *before == paths),
                (
                    SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource),
                    FilesystemProvider::Source { file, is_package },
                ) => self.refused.get(name.as_ref()).is_some_and(|provider| {
                    provider.is_package == is_package && provider.capture.path() == file
                }),
                (SourceAdmission::Admitted(_), FilesystemProvider::Source { file, is_package }) => {
                    self.sources
                        .get(name.as_ref())
                        .is_some_and(|(input, source)| {
                            input.package == is_package && source.path() == file
                        })
                }
                _ => false,
            };
            if !same {
                return Err(format!("filesystem provider changed during build: {name}"));
            }
        }
        Ok(())
    }
}

struct RefusedProvider {
    id: ModuleId,
    is_package: bool,
    capture: Arc<SourceCapture>,
    evidence: RefusedSourceGeneration,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Clone, Debug))]
struct RefusedSourceGeneration {
    path: PathBuf,
    source_sha256: [u8; 32],
    /// Identity of the exact import-time exception from the source authority.
    diagnostic_sha256: [u8; 32],
}

impl RefusedSourceGeneration {
    fn verify(&self, path: &Path, capture: &SourceCapture) -> Result<(), String> {
        if self.path != path || &self.source_sha256 != capture.sha256() {
            return Err(format!(
                "refused source changed during build: {}",
                path.display()
            ));
        }
        Ok(())
    }
}

pub(super) struct SourceBinding {
    input: wire::ProgramSourceInput,
    /// A source authority has already supplied the exact import-time exception
    /// for these bytes. A bare parser or decoder error cannot attest to it.
    refusal: Option<RefusedSourceGeneration>,
    /// Upstream source members have an expected digest from the admitted
    /// toolchain inventory. A project source acquires its digest at capture.
    expected_sha256: Option<[u8; 32]>,
}

impl SourceBinding {
    fn verify(&self, capture: &SourceCapture) -> Result<(), String> {
        if self
            .expected_sha256
            .as_ref()
            .is_some_and(|digest| digest != capture.sha256())
        {
            return Err(format!(
                "SDK source differs from its manifest: {}",
                capture.path().display()
            ));
        }
        Ok(())
    }
}

/// A target-qualified provider from the existing build input authority.
/// Its choice precedes the filesystem finder.
#[derive(Clone, Copy)]
pub(super) enum FixedProvider {
    RuntimeOnly,
    PolicyExcluded,
    NativeArtifact([u8; 32]),
}

struct DiscoveryStage<'prior> {
    sources: BTreeMap<String, (Arc<Input>, Arc<SourceCapture>)>,
    refused: BTreeMap<String, RefusedProvider>,
    namespaces: BTreeMap<String, (ModuleId, Vec<PathBuf>)>,
    native_artifacts: BTreeMap<String, (ModuleId, [u8; 32])>,
    providers: ProgramProviderReads,
    resolved: BTreeMap<Box<str>, SourceAdmission>,
    work: VecDeque<Arc<Input>>,
    scheduled: BTreeSet<ModuleId>,
    context: String,
    next_slot: usize,
    prior: Option<&'prior DiscoveredSources>,
    fixed: &'prior BTreeMap<String, FixedProvider>,
}

impl DiscoveryStage<'_> {
    fn slot(&mut self) -> Result<ModuleId, String> {
        let slot = self.next_slot;
        self.next_slot = slot
            .checked_add(1)
            .ok_or("source slot capacity exhausted")?;
        Ok(ModuleId(slot))
    }

    fn admit_source(
        &mut self,
        session: &mut OwnerSession,
        target: TargetMinor,
        path: PathBuf,
        mut binding: SourceBinding,
    ) -> Result<SourceAdmission, String> {
        let row = &binding.input;
        if self.namespaces.contains_key(&row.name) || self.fixed.contains_key(&row.name) {
            return Err(format!("conflicting provider kinds for {}", row.name));
        }
        if let Some(evidence) = binding.refusal.take() {
            return self.admit_refused(path, binding, evidence);
        }
        if self.refused.contains_key(&row.name) {
            return Err(format!("conflicting providers for {}", row.name));
        }
        if let Some((prior, observation)) = self.sources.get(&row.name) {
            if observation.path() == path && prior.package == row.is_package {
                binding.verify(observation)?;
                return Ok(SourceAdmission::Admitted(prior.id));
            }
            return Err(format!("conflicting providers for {}", row.name));
        }
        binding.input.source.path = Some(
            path.to_str()
                .ok_or_else(|| format!("non-UTF-8 source path {}", path.display()))?
                .into(),
        );
        binding.input.source.text = None;
        let prior = self
            .prior
            .and_then(|prior| prior.sources.get(&binding.input.name));
        let id = match prior {
            Some((input, _)) => input.id,
            None => self.slot()?,
        };
        let (input, physical) = match prior {
            Some((input, capture)) if capture.path() == path && capture.is_current() => {
                binding.verify(capture)?;
                binding.input.source.key.clone_from(&input.key);
                (
                    session.program_input(&binding.input, target, id)?,
                    Arc::clone(capture),
                )
            }
            _ => {
                let (capture, bytes) = SourceCapture::read(&path).map_err(|error| {
                    format!("cannot capture source {}: {error}", path.display())
                })?;
                binding.verify(&capture)?;
                let captured = CapturedSource::decode(bytes, capture.sha256())
                    .map_err(|error| format!("{}:1: {error}", path.display()))?;
                binding.input.source.key.clone_from(&captured.syntax_key);
                let input = session.program_input_from_source(
                    &binding.input,
                    target,
                    id,
                    Some(&captured),
                )?;
                (input, Arc::new(capture))
            }
        };
        self.sources.insert(binding.input.name, (input, physical));
        Ok(SourceAdmission::Admitted(id))
    }

    fn admit_refused(
        &mut self,
        path: PathBuf,
        binding: SourceBinding,
        evidence: RefusedSourceGeneration,
    ) -> Result<SourceAdmission, String> {
        let row = &binding.input;
        let leaf = |id| SourceAdmission::Leaf(id, ProgramLeafKind::RefusedSource);
        if self.sources.contains_key(&row.name) {
            return Err(format!("conflicting providers for {}", row.name));
        }
        if let Some(provider) = self.refused.get(&row.name) {
            if provider.evidence != evidence || provider.is_package != row.is_package {
                return Err(format!("conflicting providers for {}", row.name));
            }
            binding.verify(&provider.capture)?;
            evidence.verify(&path, &provider.capture)?;
            return Ok(leaf(provider.id));
        }
        let (id, capture) = match self.prior.and_then(|prior| prior.refused.get(&row.name)) {
            Some(prior)
                if prior.is_package == row.is_package
                    && prior.evidence == evidence
                    && prior.capture.path() == path
                    && prior.capture.is_current() =>
            {
                (prior.id, Arc::clone(&prior.capture))
            }
            _ => {
                let (capture, _) = SourceCapture::read(&path).map_err(|error| {
                    format!("cannot capture refused source {}: {error}", path.display())
                })?;
                (self.slot()?, Arc::new(capture))
            }
        };
        binding.verify(&capture)?;
        evidence.verify(&path, &capture)?;
        let is_package = row.is_package;
        self.refused.insert(
            binding.input.name,
            RefusedProvider {
                id,
                is_package,
                capture,
                evidence,
            },
        );
        Ok(leaf(id))
    }

    fn admit_namespace(&mut self, name: &str, paths: Vec<PathBuf>) -> Result<ModuleId, String> {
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
            _ => self.slot()?,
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
                    _ => self.slot()?,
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
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<SourceBinding, String>,
        importer: ModuleId,
        name: &str,
    ) -> Result<SourceAdmission, String> {
        // The filesystem search has one immutable ordered context for this
        // stage. Retain the outcome once, but record each importer's read.
        let answer = match self.resolved.get(name) {
            Some(&answer) => answer,
            None => {
                let answer = if let Some(&provider) = self.fixed.get(name) {
                    self.admit_fixed(name, provider)?
                } else {
                    match search
                        .resolve(name)
                        .map_err(|error| format!("filesystem provider {name}: {error}"))?
                    {
                        FilesystemProvider::Absent => SourceAdmission::ObservedAbsent,
                        FilesystemProvider::Namespace(paths) => SourceAdmission::Leaf(
                            self.admit_namespace(name, paths)?,
                            ProgramLeafKind::Namespace,
                        ),
                        FilesystemProvider::Source { file, is_package } => {
                            let mut binding = source_policy(name, &file, is_package)?;
                            if binding.input.name != name || binding.input.is_package != is_package
                            {
                                return Err(format!(
                                    "provider policy changed the identity of {name}"
                                ));
                            }
                            binding.input.resolver_context = Some(self.context.clone());
                            self.admit_source(session, target, file, binding)?
                        }
                    }
                };
                self.resolved.insert(name.into(), answer);
                answer
            }
        };
        self.providers
            .entry(importer)
            .or_default()
            .entry(name.into())
            .or_insert(answer);
        Ok(answer)
    }

    fn schedule_initializer(&mut self, name: &str, id: ModuleId) {
        if self.scheduled.insert(id) {
            self.work.push_back(Arc::clone(&self.sources[name].0));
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
        source_policy: &mut impl FnMut(&str, &Path, bool) -> Result<SourceBinding, String>,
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
    File(PathBuf, SourceBinding),
    Module(ModuleName),
}

pub(super) struct DiscoveryRequest<'a> {
    plan: &'a SearchPlan,
    entries: Vec<DiscoveryEntry>,
    target: TargetMinor,
    platform: Option<&'a str>,
    prior: Option<&'a DiscoveredSources>,
    fixed: &'a BTreeMap<String, FixedProvider>,
    plan_lowering: bool,
}

pub(super) fn discover(
    session: &mut OwnerSession,
    resolver: &mut FilesystemResolver,
    request: DiscoveryRequest<'_>,
    mut source_policy: impl FnMut(&str, &Path, bool) -> Result<SourceBinding, String>,
) -> Result<DiscoveredSources, String> {
    let DiscoveryRequest {
        plan,
        entries,
        target,
        platform,
        prior,
        fixed,
        plan_lowering,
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
    };
    let search = resolver
        .search_plan(plan)
        .map_err(|error| error.to_string())?;
    let mut root_slots = Vec::with_capacity(entries.len());
    let mut entry_modules = Vec::new();
    for entry in entries {
        let (path, mut entry, module_entry) = match entry {
            DiscoveryEntry::File(path, binding) => (path, binding, false),
            DiscoveryEntry::Module(request) => {
                let admitted = search
                    .module_entry(&request)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| format!("Entry module not found: {request}"))?;
                let name = admitted.name.as_str();
                let binding = source_policy(name, &admitted.file, admitted.is_package)?;
                if binding.input.name != name || binding.input.is_package != admitted.is_package {
                    return Err(format!("provider policy changed the identity of {name}"));
                }
                let path = admitted.file.clone();
                entry_modules.push((request, admitted));
                (path, binding, true)
            }
        };
        entry.input.resolver_context = Some(stage.context.clone());
        let name = entry.input.name.clone();
        let SourceAdmission::Admitted(id) = stage.admit_source(session, target, path, entry)?
        else {
            return Err(format!("entry source was refused: {name}"));
        };
        if module_entry {
            for parent in import_ancestors(&name) {
                match stage.resolve(session, &search, target, &mut source_policy, id, parent)? {
                    SourceAdmission::Admitted(parent_id) => {
                        root_slots.push(parent_id);
                        stage.schedule_initializer(parent, parent_id);
                    }
                    SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource) => {
                        return Err(format!("entry source parent was refused: {parent}"));
                    }
                    SourceAdmission::Leaf(..) | SourceAdmission::RuntimeOnly => {}
                    _ => return Err(format!("Entry module {name} has no provider for {parent}")),
                }
            }
        }
        root_slots.push(id);
        stage.schedule_initializer(&name, id);
    }
    #[cfg(test)]
    let mut settling_passes = 0;
    loop {
        stage.close_initializers(session, &search, target, platform, &mut source_policy)?;
        #[cfg(test)]
        {
            settling_passes += 1;
        }
        let (answer, lowering) = {
            let policies = stage
                .sources
                .values()
                .map(|(input, _)| (input, input.policy(target, platform)))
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
                .settle(&catalog, &root_slots)
                .map_err(|error| format!("filesystem source demand: {error:?}"))?;
            let lowering = if plan_lowering && answer.pending_providers().next().is_none() {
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
            (answer, lowering)
        };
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
                providers: stage.providers,
                resolved: stage.resolved,
                cwd,
                target,
                search: plan.clone(),
                entry_modules,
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
    use sha2::{Digest, Sha256};
    use std::fs;

    fn unsealed(name: &str, is_package: bool) -> SourceBinding {
        let mut input = source(name, "");
        input.source.package = if is_package {
            Some(name.into())
        } else {
            name.rsplit_once('.').map(|(package, _)| package.into())
        };
        input.is_package = is_package;
        SourceBinding {
            input,
            refusal: None,
            expected_sha256: None,
        }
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
        let evidence = RefusedSourceGeneration {
            path: init.clone(),
            source_sha256: Sha256::digest(invalid).into(),
            diagnostic_sha256: Sha256::digest(b"diagnostic for the captured bytes").into(),
        };
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let run = |session: &mut OwnerSession,
                   resolver: &mut FilesystemResolver,
                   prior,
                   attach_refusal| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    plan: &SearchPlan::new(vec![cwd.clone()]),
                    entries: vec![DiscoveryEntry::File(entry.clone(), unsealed("app", false))],
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    plan_lowering,
                },
                |name, _, is_package| {
                    let mut source = unsealed(name, is_package);
                    if name == "broken" && attach_refusal {
                        source.refusal = Some(evidence.clone());
                    }
                    Ok(source)
                },
            )
        };
        assert!(run(&mut session, &mut resolver, None, false).is_err());
        let first = run(&mut session, &mut resolver, None, true).unwrap();
        first.validate().unwrap();
        let app = first.sources["app"].0.id;
        let refused = first.refused["broken"].id;
        assert_eq!(
            first.providers[&app]["broken"],
            SourceAdmission::Leaf(refused, ProgramLeafKind::RefusedSource)
        );
        assert_eq!(first.refused["broken"].evidence, evidence);
        assert!(!first.resolved.contains_key("broken.child"));
        assert_eq!(first.program.pending_providers().count(), 0);
        if plan_lowering {
            let lowering = first.lowering.as_ref().unwrap();
            assert!(lowering.provider_queries.is_empty());
            assert_eq!(lowering.dependencies[&app], BTreeSet::from([refused]));
            assert_eq!(first.program.demand().modules.len(), 1);
        }

        let unchanged = run(&mut session, &mut resolver, Some(&first), true).unwrap();
        assert!(Arc::ptr_eq(&first.program, &unchanged.program));
        assert!(Arc::ptr_eq(
            &first.refused["broken"].capture,
            &unchanged.refused["broken"].capture
        ));
        fs::write(&init, "value = 17\n").unwrap();
        resolver.synchronize(std::slice::from_ref(&init)).unwrap();
        assert!(unchanged.validate().is_err());
        assert!(run(&mut session, &mut resolver, Some(&unchanged), true).is_err());
        let repaired = run(&mut session, &mut resolver, Some(&unchanged), false).unwrap();
        repaired.validate().unwrap();
        assert!(repaired.refused.is_empty());
        assert_eq!(
            repaired.providers[&app]["broken.child"],
            SourceAdmission::Admitted(repaired.sources["broken.child"].0.id)
        );
        if plan_lowering {
            let lowering = repaired.lowering.as_ref().unwrap();
            let parent = repaired.sources["broken"].0.id;
            let child = repaired.sources["broken.child"].0.id;
            assert!(lowering.provider_queries.is_empty());
            assert_eq!(lowering.dependencies[&app], BTreeSet::from([parent, child]));
            assert_eq!(repaired.program.demand().modules.len(), 1);
        }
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
                    plan: &plan,
                    entries: vec![DiscoveryEntry::Module(
                        ModuleName::new_static("logical.vendor").unwrap(),
                    )],
                    target,
                    platform: None,
                    prior,
                    fixed: &fixed,
                    plan_lowering: true,
                },
                |name, _, is_package| Ok(unsealed(name, is_package)),
            )
            .unwrap()
        };
        let first = run(&mut session, &mut resolver, None);
        assert_eq!(first.sources["logical.vendor"].1.path(), init);
        first.validate().unwrap();

        fs::write(&main, "value = 2\n").unwrap();
        assert_eq!(
            first.validate().unwrap_err(),
            "entry module changed during build: logical.vendor"
        );
        resolver.synchronize(std::slice::from_ref(&main)).unwrap();
        let next = run(&mut session, &mut resolver, Some(&first));
        assert_eq!(next.sources["logical.vendor.__main__"].1.path(), main);
        assert_eq!(next.sources["logical.vendor"].1.path(), init);
        assert!(
            next.program
                .demand()
                .modules
                .contains_key(&next.sources["logical"].0.id)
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
                    plan: &SearchPlan::new(vec![cwd.clone()]),
                    entries: vec![DiscoveryEntry::File(entry.clone(), unsealed("app", false))],
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    plan_lowering: true,
                },
                |name, _, is_package| Ok(unsealed(name, is_package)),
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
        let app = &first.sources["app"].0;
        let unused = first.sources["unused"].0.id;
        let plan = first.lowering.as_ref().unwrap();
        assert!(plan.provider_queries.is_empty());
        assert!(plan.dependencies[&app.id].contains(&unused));
        assert!(!plan.dependencies.contains_key(&unused));
        assert!(!first.program.demand().modules.contains_key(&unused));
        assert_eq!(
            first.providers[&app.id]["optional"],
            SourceAdmission::ObservedAbsent
        );
        let (source_before, physical_before) = &first.sources["plugins.support"];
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
        let (source_after, physical_after) = &second.sources["plugins.support"];
        assert_eq!(
            *physical_after.sha256(),
            <[u8; 32]>::from(Sha256::digest(edited))
        );
        assert_ne!(physical_after.sha256(), physical_before.sha256());
        assert_eq!(source_before.id, source_after.id);
        assert_eq!(source_before.key, source_after.key);
        assert!(Arc::ptr_eq(&source_before.source, &source_after.source));
        assert!(Arc::ptr_eq(
            &first.sources["app"].1,
            &second.sources["app"].1
        ));

        let unchanged = run(&mut session, &mut resolver, Some(&second));
        assert!(Arc::ptr_eq(&second.program, &unchanged.program));
        assert!(Arc::ptr_eq(
            second.lowering.as_ref().unwrap(),
            unchanged.lowering.as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            physical_after,
            &unchanged.sources["plugins.support"].1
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
        let root = third.sources["app"].0.id;
        let package = third.sources["plugins"].0.id;
        let dependency = third.sources["registration"].0.id;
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
                    plan: &SearchPlan::new(vec![cwd.clone()]),
                    entries: vec![DiscoveryEntry::File(entry.clone(), unsealed("app", false))],
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    plan_lowering: false,
                },
                |name, _, is_package| Ok(unsealed(name, is_package)),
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
            plan.restrict_package("sealed.unavailable".into(), vec![legacy.clone()])
                .is_err()
        );
        let target = TargetMinor::Py315;
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let initializer = sdk.join("sealed/__init__.py");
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
                discover(
                    session,
                    resolver,
                    DiscoveryRequest {
                        plan: &plan,
                        entries: vec![DiscoveryEntry::File(entry.clone(), unsealed("app", false))],
                        target,
                        platform: None,
                        prior,
                        fixed: &fixed,
                        plan_lowering: true,
                    },
                    |name, path, is_package| {
                        let mut binding = unsealed(name, is_package);
                        let expected_sha256 = if path == initializer {
                            Some(Sha256::digest(b"pass\n").into())
                        } else if path == available {
                            Some(expected)
                        } else if path.starts_with(&sdk) {
                            return Err(format!("unlisted SDK source: {}", path.display()));
                        } else {
                            None
                        };
                        binding.expected_sha256 = expected_sha256;
                        Ok(binding)
                    },
                )
            };
        let answer = run(&mut session, &mut resolver, None, expected).unwrap();
        let root = answer.sources["app"].0.id;
        assert_eq!(
            answer.sources["ordinary"].1.path(),
            project.join("ordinary.py")
        );
        assert_eq!(
            answer.sources["sealed"].1.path(),
            sdk.join("sealed/__init__.py")
        );
        assert_eq!(answer.sources["sealed.available"].1.path(), available);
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
        fs::remove_file(absent).unwrap();

        let wrong_digest = Sha256::digest(b"value = 18\n").into();
        let expected_error = format!(
            "SDK source differs from its manifest: {}",
            available.display()
        );
        assert_eq!(
            run(&mut session, &mut resolver, Some(&answer), wrong_digest).err(),
            Some(expected_error.clone())
        );
        fs::write(&available, "value = 18\n").unwrap();
        assert_eq!(
            run(&mut session, &mut resolver, Some(&answer), expected).err(),
            Some(expected_error)
        );
    }
}
