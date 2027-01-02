//! A request has one source policy, including rejected inputs. Choose its
//! consumer before reading imports or settling a graph.
use super::image::ImageSearch;
use super::*;

type Projection<'a, T> =
    dyn FnOnce(&Arc<DiscoveredSources>, &RootTable, ProviderLookups) -> Result<T, String> + 'a;
type Binding<'a, T> = dyn FnOnce(&mut dyn ImageSearch, &[String]) -> Result<T, String> + 'a;

enum Consume<'a, T> {
    Graph(Box<Projection<'a, T>>),
    Image(Box<Binding<'a, T>>),
}

impl DiscoveredSources {
    /// Check the job domain before either consumer can hold this revision.
    /// Refused imports remain visible to the guest, but cannot enable support
    /// code or supply an entry. Reuse preserves this immutable membership.
    fn validate_job_domain(&self) -> Result<(), String> {
        let plan = self.lowering.as_ref().ok_or("missing lowering plan")?;
        let mut ids = BTreeSet::new();
        for (name, source) in &self.sources {
            if name != source.input.name() || !ids.insert(source.input.id) {
                return Err(format!("inconsistent admitted source {name}"));
            }
        }
        for entry in &self.entry_names {
            if !self
                .sources
                .get(entry)
                .is_some_and(|source| plan.dependencies.contains_key(&source.input.id))
            {
                return Err(format!("entry {entry} has no module row"));
            }
        }
        if !plan.dependencies.keys().all(|id| ids.contains(id)) {
            return Err("lowering plan names an unadmitted module".into());
        }
        if !self
            .support_roots
            .values()
            .flatten()
            .all(|id| ids.contains(id))
        {
            return Err("support root without an admitted source".into());
        }
        Ok(())
    }
}

impl OwnerSession {
    pub(in crate::backend_process::owner_scans) fn with_image_sources<T>(
        &mut self,
        request: &wire::ProgramRevisionRequest,
        bind: impl FnOnce(&mut dyn ImageSearch, &[String]) -> Result<T, String>,
    ) -> Result<Admission<T>, String> {
        let input = request
            .filesystem
            .as_ref()
            .ok_or("an image needs filesystem inputs")?;
        let target =
            TargetMinor::from_minor(request.target_minor).ok_or("unsupported discovery target")?;
        self.admit_filesystem(request, input, target, Consume::Image(Box::new(bind)))
    }

    pub(super) fn prepare_filesystem<T>(
        &mut self,
        request: &wire::ProgramRevisionRequest,
        input: &wire::ProgramFilesystemInputs,
        target: TargetMinor,
        consume: impl FnOnce(&Arc<DiscoveredSources>, &RootTable, ProviderLookups) -> Result<T, String>,
    ) -> Result<Admission<T>, String> {
        self.admit_filesystem(request, input, target, Consume::Graph(Box::new(consume)))
    }

    fn admit_filesystem<T>(
        &mut self,
        request: &wire::ProgramRevisionRequest,
        input: &wire::ProgramFilesystemInputs,
        target: TargetMinor,
        consumer: Consume<'_, T>,
    ) -> Result<Admission<T>, String> {
        if request.previous.is_some()
            || request.revision == 0
            || (self.operation == Some(request.operation) && self.program.revision.is_some())
            || request.initializers.is_some()
            || request.application_entries.is_some()
            || request.callables.is_some()
        {
            return Err("filesystem discovery requires an exclusive new source revision".into());
        }
        let cwd = absolute_path(&input.cwd)?;
        let roots = RootTable::new(&input.roots)?;
        if matches!(consumer, Consume::Graph(_))
            && let Some(prior) = self.filesystem.admitted.clone()
            && prior.target == target
            && prior.request.as_ref().is_some_and(|(policy, platform)| {
                policy.as_ref() == input && platform == &request.target_sys_platform
            })
            && let Ok(lookups) = prior.validated_lookups()
        {
            self.begin(request.operation);
            let held = StagedFilesystemRevision {
                operation: request.operation,
                base: Some(Arc::clone(&prior)),
                sources: Arc::clone(&prior),
            };
            if let Consume::Graph(consume) = consumer {
                return Ok(self.hold_graph(
                    request,
                    target,
                    held,
                    consume(&prior, &roots, lookups)?,
                ));
            }
        }
        let mut search = SearchPlan::new(roots.search_roots(&input.search)?);
        if let Some(policy) = &input.sdk_search {
            let root = roots
                .stdlib()
                .ok_or("SDK search requires the selected stdlib root")?;
            apply_sdk_search(&mut search, root, policy, target, &roots)?;
        }
        let absent = absent_sdk_roots(target)?;
        for alias in &input.aliases {
            let directory = roots.kind_path(alias.root, wire::ProgramRootKind::Alias)?;
            // An alias of the SDK names no root the target release lacks.
            if roots.stdlib() == Some(directory) {
                let package = module_name(&alias.package)?;
                search.withhold_packages(absent.iter().map(|root| package.join(root)));
            }
            search
                .alias_package(&alias.package, roots.search_root(alias.root)?)
                .map_err(|error| error.to_string())?;
        }
        let admission = SourceAdmissionPolicy::from_input(&roots, input, target, &mut search)?;
        let explicit = module_names(&input.explicit_roots)?;
        let core = module_names(&input.core_roots)?;
        let spawn = input.spawn_root.as_deref().map(module_name).transpose()?;
        let root = roots.stdlib();
        let members = sdk_members(input.stdlib_members.as_deref())?;
        let sdk_sources = match (root, &members) {
            (Some(root), Some(members)) => SdkSources::Installed { root, members },
            (root, None) => SdkSources::Checkout(root),
            (None, Some(_)) => return Err("stdlib member inventory requires a stdlib root".into()),
        };
        let fixed = fixed_providers(&input.providers, &admission.native)?;
        if input
            .selectors
            .first()
            .is_some_and(|row| row.kind == wire::ProgramEntrySelectorKind::Provider)
        {
            if !input.assessments.is_empty()
                || !input.explicit_roots.is_empty()
                || !input.core_roots.is_empty()
                || input.spawn_root.is_some()
            {
                return Err(
                    "provider lookup does not admit source assessments or execution roots".into(),
                );
            }
            let mut resolver =
                FilesystemResolver::new(&cwd, target).map_err(|error| error.to_string())?;
            let plan = resolver.search_plan(&search);
            let mut names = Vec::new();
            let mut modules = Vec::new();
            // Provider queries are observations, not imports. Keep one
            // answer per selector, including failures, without inventing a
            // graph slot or executing a speculative import in a try block.
            let mut entries = Vec::with_capacity(input.selectors.len());
            for row in &input.selectors {
                if row.kind != wire::ProgramEntrySelectorKind::Provider {
                    return Err("cannot combine provider lookup with entry selection".into());
                }
                let name = row.value.as_str();
                let location = match fixed.get(name) {
                    Some(FixedProvider::RuntimeOnly) => {
                        entries.push(wire::ProgramEntryResolution {
                            module: None,
                            path_root: None,
                            refusal: None,
                        });
                        continue;
                    }
                    Some(FixedProvider::PolicyExcluded) => None,
                    Some(FixedProvider::NativeArtifact { body, .. }) => Some(body.location()),
                    None => match plan.resolve(name).map_err(|error| error.to_string())? {
                        FilesystemProvider::Source {
                            file, is_package, ..
                        } => Some(roots.source_location(&file, is_package)?),
                        FilesystemProvider::Namespace(portions) => {
                            let portions: Vec<_> =
                                portions.into_iter().map(|root| root.path).collect();
                            Some(roots.namespace_location(&portions)?)
                        }
                        FilesystemProvider::Extension(_) | FilesystemProvider::Absent => None,
                    },
                };
                let (module, refusal) = if let Some(location) = location {
                    let slot =
                        u32::try_from(modules.len()).map_err(|_| "provider slot overflow")?;
                    names.push(row.value.clone());
                    modules.push(location);
                    (Some(slot), None)
                } else {
                    (
                        None,
                        Some(wire::ProgramResolutionRefusal {
                            kind: wire::ProgramResolutionRefusalKind::ModuleNotFoundError,
                            name: row.value.clone(),
                            module: None,
                            message: format!("No module named '{name}'"),
                        }),
                    )
                };
                entries.push(wire::ProgramEntryResolution {
                    module,
                    path_root: None,
                    refusal,
                });
            }
            return Ok(Admission::Providers(Box::new(
                wire::ProgramFilesystemResult {
                    lookups: Vec::new(),
                    entries,
                    module_names: names,
                    modules,
                    refusals: Vec::new(),
                    import_redirects: namespace::wire_redirects(&ImportRedirects::default()),
                    rejected_entry: None,
                    undiagnosed: Vec::new(),
                },
            )));
        }
        if let Some(row) = input.selectors.iter().find(|row| {
            row.kind == wire::ProgramEntrySelectorKind::Module
                && ModuleName::new(&row.value).is_none()
        }) {
            let cause = EntryGapCause::Name;
            return Ok(Admission::NoEntry(EntryGap::new(
                &row.value, &row.value, cause,
            )));
        }
        let selectors = input
            .selectors
            .iter()
            .map(|selector| match selector.kind {
                wire::ProgramEntrySelectorKind::File if !selector.value.is_empty() => {
                    Ok(DiscoveryEntry::File(PathBuf::from(&selector.value)))
                }
                wire::ProgramEntrySelectorKind::Module => {
                    module_name(&selector.value).map(DiscoveryEntry::Module)
                }
                _ => Err("empty filesystem entry selector".into()),
            })
            .collect::<Result<Vec<_>, String>>()?;
        if selectors.is_empty() {
            return Err("filesystem discovery requires an entry".into());
        }
        let machinery = module_names(&input.machinery_roots)?;
        let machinery_implementation = module_names(&input.machinery_implementation)?;
        // The driver's diagnostic authority answers each rejected generation
        // it was shown. An unanswered rejection is returned, not guessed.
        let mut assessments = Vec::with_capacity(input.assessments.len());
        for row in &input.assessments {
            let assessment = match (&row.diagnostic, &row.decoded_text) {
                (Some(diagnostic), None) => SourceAssessment::Refused(diagnostic.try_into()?),
                (None, Some(text)) => SourceAssessment::Decoded(text.clone()),
                _ => return Err("a source assessment needs one diagnostic or decoded text".into()),
            };
            let key = (row.path.as_str(), row.raw_digest.as_str());
            if assessments.iter().any(|(seen, _)| *seen == key) {
                return Err(format!("duplicate source assessment for {}", row.path));
            }
            assessments.push((key, assessment));
        }
        let mut undiagnosed = Vec::new();
        let base = self.filesystem.admitted.clone();
        let image = matches!(consumer, Consume::Image(_));
        let toolchain = image.then(|| ToolchainPaths {
            stdlib: root,
            upstream: admission.upstream.as_ref().map(|held| held.lib.as_path()),
            package: input
                .sdk_search
                .as_ref()
                .map(|policy| &*policy.toolchain_package),
        });
        let native = &admission.native;
        let revision = FilesystemRevisionRequest {
            operation: request.operation,
            cwd: &cwd,
            graph: DiscoveryRequest {
                plan: &search,
                entries: selectors,
                support: SupportRoots {
                    explicit: &explicit,
                    core: &core,
                    spawn: spawn.as_ref(),
                    machinery: &machinery,
                    machinery_implementation: &machinery_implementation,
                },
                target,
                platform: request.target_sys_platform.as_deref(),
                prior: None,
                fixed: &fixed,
                admission: &admission,
                sdk_sources,
                plan_lowering: true,
                diagnostic_authority: digest(&input.diagnostic_authority)?,
            },
        };
        let source_policy =
            |name: &str, path: &Path, _: bool| -> Result<Option<SourceBinding>, String> {
                let (support_roots, pinned) = match native.binding(name, path)? {
                    native_support::NativeBinding::Ordinary => (Vec::new(), None),
                    native_support::NativeBinding::Support { digest, roots } => {
                        (roots.to_vec(), Some(digest))
                    }
                    native_support::NativeBinding::Excluded => return Ok(None),
                };
                Ok(Some(SourceBinding {
                    logical_filename: toolchain.as_ref().and_then(|paths| paths.logical(path)),
                    support_roots,
                    pinned,
                    analysis: SourceAnalysis {
                        context: Some(name.to_owned()),
                        canonical_imports: input.canonical_imports,
                        native_class_preparation: true,
                    },
                }))
            };
        let diagnose = |capture: &SourceCapture| {
            let path = capture.path().to_str()?;
            let raw_digest = bytes_to_lower_hex(capture.sha256());
            let key = (path, raw_digest.as_str());
            let answer = assessments
                .iter()
                .find(|(seen, _)| *seen == key)
                .map(|(_, answer)| answer.clone());
            if answer.is_none() {
                undiagnosed.push(wire::ProgramUndiagnosedSource {
                    path: path.to_owned(),
                    raw_digest,
                });
            }
            answer
        };
        let staged = match consumer {
            Consume::Image(bind) => self.with_revision(
                revision,
                source_policy,
                diagnose,
                |mut sources: SourceSearch<'_, _, image::ImageInput>, entries| {
                    let value = bind(&mut sources, &entries.entry_names)?;
                    Ok((value, None))
                },
            ),
            Consume::Graph(consume) => {
                self.with_revision(revision, source_policy, diagnose, |sources, entries| {
                    let mut sources = settle(sources, entries)?;
                    sources.validate_job_domain()?;
                    sources.request =
                        Some((Box::new(input.clone()), request.target_sys_platform.clone()));
                    let lookups = sources.validated_lookups()?;
                    let sources = Arc::new(sources);
                    let value = consume(&sources, &roots, lookups)?;
                    Ok((value, Some(sources)))
                })
            }
        };
        let (value, graph) = match staged {
            Ok(answer) => answer,
            Err(DiscoveryError::RejectedEntry {
                name,
                owner,
                capture,
                diagnostic,
                ..
            }) => {
                let row = refused_row(&name, &capture, &diagnostic)?;
                return Ok(Admission::Rejected(Box::new(row), owner));
            }
            Err(DiscoveryError::Input(_)) if !image && !undiagnosed.is_empty() => {
                return Ok(Admission::NeedsAssessment(undiagnosed));
            }
            Err(DiscoveryError::Input(message)) => return Err(message),
            Err(DiscoveryError::NoEntry(gap)) => return Ok(Admission::NoEntry(gap)),
            Err(DiscoveryError::Unprovided { module, gap }) => {
                return Ok(Admission::Unprovided { module, gap });
            }
        };
        Ok(match graph {
            Some(sources) => self.hold_graph(
                request,
                target,
                StagedFilesystemRevision {
                    operation: request.operation,
                    base,
                    sources,
                },
                value,
            ),
            None => Admission::Held(value),
        })
    }

    fn hold_graph<T>(
        &mut self,
        request: &wire::ProgramRevisionRequest,
        target: TargetMinor,
        staged: StagedFilesystemRevision,
        answer: T,
    ) -> Admission<T> {
        self.program.revision = Some(request.revision);
        self.program.target = Some((target, request.target_sys_platform.clone()));
        self.program.staged_filesystem = Some(staged);
        Admission::Held(answer)
    }

    pub(in super::super) fn stage_filesystem_input(
        &mut self,
        request: &wire::ProgramRevisionRequest,
        input: &wire::ProgramFilesystemInputs,
        target: TargetMinor,
    ) -> Result<wire::ProgramRevisionResponse, String> {
        let answer =
            self.prepare_filesystem(request, input, target, |sources, roots, lookups| {
                let projection = Instant::now();
                let plan = sources
                    .lowering_projection()
                    .ok_or("filesystem revision did not settle a lowering plan")?;
                let selection = sources.selection(roots, &input.selectors, lookups)?;
                Ok((selection, plan, projection.elapsed()))
            })?;
        let diagnostic = |rejected_entry, undiagnosed| {
            (
                wire::ProgramFilesystemResult {
                    lookups: Vec::new(),
                    entries: Vec::new(),
                    modules: Vec::new(),
                    module_names: Vec::new(),
                    refusals: Vec::new(),
                    import_redirects: namespace::wire_redirects(&ImportRedirects::default()),
                    rejected_entry,
                    undiagnosed,
                },
                None,
            )
        };
        let (selection, lowering) = match answer {
            Admission::Held((selection, plan, elapsed)) => {
                self.program.work.projection_us = elapsed.as_micros() as u64;
                (selection, Some(plan))
            }
            Admission::Providers(selection) => (*selection, None),
            Admission::Rejected(entry, _) => diagnostic(Some(*entry), Vec::new()),
            Admission::NeedsAssessment(rows) => diagnostic(None, rows),
            Admission::NoEntry(gap) => return Err(gap.to_string()),
            Admission::Unprovided { module, gap } => return Err(gap.text(&module)),
        };
        Ok(wire::ProgramRevisionResponse {
            revision: request.revision,
            initializers: Vec::new(),
            callables: Vec::new(),
            application_entries: None,
            texts: None,
            lowering,
            filesystem: Some(selection),
        })
    }

    #[cfg(test)]
    pub(in super::super) fn stage_filesystem_revision(
        &mut self,
        request: FilesystemRevisionRequest<'_>,
        source_policy: impl FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
        diagnose: impl FnMut(&SourceCapture) -> Option<SourceAssessment>,
    ) -> Result<StagedFilesystemRevision, DiscoveryError> {
        let operation = request.operation;
        let base = self.filesystem.admitted.clone();
        let sources = self.with_revision(request, source_policy, diagnose, settle)?;
        Ok(StagedFilesystemRevision {
            operation,
            base,
            sources: Arc::new(sources),
        })
    }

    fn with_revision<T, P, I: SourceDemand>(
        &mut self,
        request: FilesystemRevisionRequest<'_>,
        source_policy: P,
        diagnose: impl FnMut(&SourceCapture) -> Option<SourceAssessment>,
        operation_fn: impl FnOnce(
            SourceSearch<'_, P, I>,
            AdmittedRoots<'_>,
        ) -> Result<T, DiscoveryError>,
    ) -> Result<T, DiscoveryError>
    where
        P: FnMut(&str, &Path, bool) -> Result<Option<SourceBinding>, String>,
    {
        let FilesystemRevisionRequest {
            operation,
            cwd,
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
                    self.evaluation.take_resident(),
                )
            });
            self.begin(operation);
            if let Some((revisions, evaluation)) = retained {
                self.revisions = revisions;
                self.evaluation = evaluation;
            } else {
                self.filesystem.scans = Default::default();
            }
        }
        let mut resolver =
            FilesystemResolver::new(cwd, graph.target).map_err(|error| error.to_string())?;
        let base = self.filesystem.admitted.clone();
        with_sources(
            self,
            &mut resolver,
            DiscoveryRequest {
                prior: base.as_deref(),
                ..graph
            },
            source_policy,
            diagnose,
            operation_fn,
        )
    }
}
