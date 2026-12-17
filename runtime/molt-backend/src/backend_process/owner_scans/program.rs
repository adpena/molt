//! One admitted source revision and its held program for all requested outputs.
mod projections;
mod splices;
use super::*;
use crate::backend_process::syntax_facts::source_key;
use molt_discovery::closed_world::program::{
    DemandOwner, LoweringPlan, LoweringStage, ModuleId, ProgramCatalog, ProgramLeafKind,
    ProgramModule, ProgramScanCache, SettledProgram, SourceAdmission,
};
use molt_discovery::closed_world::scan::LoweringImportRequirement;
use molt_ir::builtin_bindings::BuiltinBindings;
use molt_ir::content_digest::CompilationCacheKey;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

struct Input {
    id: ModuleId,
    name: String,
    key: String,
    source: Arc<ProgramSource>,
    context: Option<String>,
    resolver_context: Option<String>,
    package: bool,
    canonical: bool,
    native_class: bool,
    premise: wire::OwnerScanPremise,
    callback: CallbackWritable,
    opaque: Option<Vec<SourceKey>>,
    normal_none_intrinsics: Bits<4>,
    entry_members: Bits<3>,
    members: Bits<3>,
    namespace_reflected: bool,
    /// The module's deferred global writes; `None` when it reflects its own
    /// namespace.
    own_writes: Option<Vec<Box<str>>>,
    builtin_writes: Arc<[builtin_bindings::NamedWrite]>,
}

#[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
mod filesystem;
#[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
pub(super) use filesystem::FilesystemState;

impl Input {
    fn module<'a>(&'a self, policy: &'a UnitPolicy<'a>) -> ProgramModule<'a, 'a> {
        ProgramModule {
            name: &self.name,
            source: &self.source,
            context: ModuleContext {
                module_name: self.context.as_deref(),
                is_package: self.package,
            },
            policy,
            opaque_activation_sources: self.opaque.as_deref(),
        }
    }

    fn policy<'a>(&'a self, target: TargetMinor, platform: Option<&'a str>) -> UnitPolicy<'a> {
        UnitPolicy {
            callback: &self.callback,
            canonical_imports: self.canonical,
            noncanonical_imports: &self.premise.noncanonical_imports,
            callback_member_writes: self.members,
            entry_invalid_members: self.entry_members,
            normal_none_intrinsics: self.normal_none_intrinsics,
            foreign_writes_builtins: self
                .premise
                .foreign_writes
                .as_ref()
                .is_some_and(|names| names.iter().any(|name| name == "__builtins__")),
            target_minor: target.minor(),
            target_sys_platform: platform,
            native_class_preparation: self.native_class,
            activation_arguments: &[],
            code_rebinding: if self.premise.code_rebinding {
                CodeRebinding::Possible {
                    opaque_activation_sources: self.opaque.as_deref(),
                }
            } else {
                CodeRebinding::Closed
            },
        }
    }
}

struct LoweringSelection {
    modules: Vec<String>,
    leaves: Vec<wire::ProgramLoweringProvider>,
    with_closures: bool,
    leaf_slots: BTreeMap<String, ModuleId>,
}

type Rows = BTreeMap<String, Arc<wire::ProgramModuleResult>>;
struct Answer {
    revision: u64,
    program: Arc<SettledProgram>,
    rows: Arc<Rows>,
    previous: Option<(u64, Arc<Rows>)>,
}
impl Answer {
    fn delta(&self, request: &wire::ProgramEntryRequest) -> wire::ProgramEntryResult {
        let prior = if request.since == Some(self.revision) {
            Some(&self.rows)
        } else {
            self.previous
                .as_ref()
                .filter(|(r, _)| Some(*r) == request.since)
                .map(|(_, v)| v)
        };
        let (changed, withdrawn) = if prior.is_some_and(|old| Arc::ptr_eq(old, &self.rows)) {
            (Vec::new(), Vec::new())
        } else {
            let changed = self
                .rows
                .iter()
                .filter(|(name, row)| {
                    prior
                        .and_then(|old| old.get(*name))
                        .is_none_or(|old| old != *row)
                })
                .map(|(_, row)| (**row).clone())
                .collect();
            let withdrawn = prior
                .into_iter()
                .flat_map(|before| before.keys())
                .filter(|name| !self.rows.contains_key(*name))
                .cloned()
                .collect();
            (changed, withdrawn)
        };
        wire::ProgramEntryResult {
            entry: request.name.clone(),
            reset: prior.is_none(),
            changed,
            withdrawn,
            open_demands: self.program.demand().open_demands.len() as u64,
        }
    }
}

#[derive(Default)]
pub(super) struct ProgramState {
    revision: Option<u64>,
    update: Option<[u8; 32]>,
    target: Option<(TargetMinor, Option<String>)>,
    sources: BTreeMap<String, Arc<Input>>,
    next_source_slot: usize,
    cache: ProgramScanCache,
    projections: projections::SourceProjections,
    answers: BTreeMap<String, Answer>,
    lowering: Option<LoweringSelection>,
    /// The builtin bindings of the settled revision that computed them.
    builtin_bindings: Option<(u64, BuiltinBindings)>,
}

enum SourceInputError {
    Unavailable(String),
    Refused(ProgramSourceRefusal),
}

struct ProgramBinding<'a> {
    name: &'a str,
    context: Option<&'a str>,
    resolver_context: Option<&'a str>,
    package: Option<&'a str>,
    is_package: bool,
    canonical: bool,
    namespace_reflected: bool,
    native_class: bool,
    premise: &'a wire::OwnerScanPremise,
}

impl From<String> for SourceInputError {
    fn from(message: String) -> Self {
        Self::Unavailable(message)
    }
}

impl From<&str> for SourceInputError {
    fn from(message: &str) -> Self {
        Self::Unavailable(message.into())
    }
}

impl SourceInputError {
    fn into_message(self, name: &str) -> String {
        match self {
            Self::Refused(error) => format!("source admission for {name}: {error:?}"),
            Self::Unavailable(message) => message,
        }
    }
}

impl OwnerSession {
    fn program_input(
        &mut self,
        row: &wire::ProgramSourceInput,
        target: TargetMinor,
        id: ModuleId,
    ) -> Result<Arc<Input>, String> {
        let input = &row.source;
        if row.name.is_empty()
            || !is_sha256(&input.key)
            || row
                .resolver_context
                .as_deref()
                .is_some_and(|key| !is_sha256(key))
            || input
                .text
                .as_ref()
                .is_some_and(|text| text_key(text) != input.key)
        {
            return Err("invalid complete source revision".into());
        }
        let (revision, _) = self
            .revisions
            .acquire(target, input)
            .map_err(|error| SourceInputError::Refused(error).into_message(&row.name))?
            .ok_or_else(|| format!("source snapshot unavailable: {}", row.name))?;
        let binding = ProgramBinding {
            name: &row.name,
            context: row.context_name.as_deref(),
            resolver_context: row.resolver_context.as_deref(),
            package: input.package.as_deref(),
            is_package: row.is_package,
            canonical: row.canonical_imports,
            namespace_reflected: row.namespace_reflected,
            native_class: row.native_class_preparation,
            premise: &row.premise,
        };
        Self::bind_program_input(&binding, target, id, revision)
            .map_err(|error| error.into_message(&row.name))
    }

    fn bind_program_input(
        binding: &ProgramBinding<'_>,
        target: TargetMinor,
        id: ModuleId,
        revision: &mut SourceRevision,
    ) -> Result<Arc<Input>, SourceInputError> {
        let namespace = revision
            .namespaces
            .entry(binding.package.map(str::to_owned))
            .or_insert_with(|| {
                OwnerNamespace::from(&namespace_summary(
                    revision.source.tree(),
                    binding.package,
                    target,
                ))
            });
        let names = |xs: &[String]| {
            xs.iter()
                .map(|s| Box::<str>::from(s.as_str()))
                .collect::<Vec<_>>()
        };
        let premise = binding.premise;
        let members = |xs: &[u64]| {
            xs.try_into()
                .map(Bits::<3>)
                .map_err(|_| "invalid member mask in source revision")
        };
        let callback = CallbackWritable::from_spelled_premise(
            &revision.source.table().names,
            premise.foreign_writes.as_deref().map(names).as_deref(),
            premise.foreign_universe.as_deref().map(names).as_deref(),
            if binding.namespace_reflected {
                None
            } else {
                namespace.own_writes.as_deref()
            },
        );
        let opaque = premise
            .opaque_activation_sources
            .as_ref()
            .map(|rows| {
                rows.iter()
                    .map(|k| activation_key(k).ok_or("invalid activation source kind"))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        Ok(Arc::new(Input {
            id,
            name: binding.name.to_owned(),
            key: revision.digest.clone(),
            source: Arc::clone(&revision.source),
            context: binding.context.map(str::to_owned),
            resolver_context: binding.resolver_context.map(str::to_owned),
            package: binding.is_package,
            canonical: binding.canonical,
            native_class: binding.native_class,
            premise: premise.clone(),
            callback,
            opaque,
            normal_none_intrinsics: normal_none_intrinsics(premise)?,
            entry_members: members(&premise.entry_member_writes)?,
            members: members(&premise.member_writes)?,
            namespace_reflected: binding.namespace_reflected,
            own_writes: namespace.own_writes.clone(),
            builtin_writes: Arc::clone(&namespace.builtin_writes),
        }))
    }

    /// The settled program's builtin bindings, computed once per revision.
    /// A session that holds no settled program has none.
    pub(in crate::backend_process) fn builtin_bindings(&mut self) -> BuiltinBindings {
        let Some(revision) = self.program.revision else {
            return BuiltinBindings::NoOwnerSession;
        };
        if let Some((cached, bindings)) = &self.program.builtin_bindings
            && *cached == revision
        {
            return bindings.clone();
        }
        let inputs = self
            .program
            .sources
            .values()
            .map(|input| builtin_bindings::ModuleInputs {
                name: &input.name,
                tree: input.source.tree(),
                scopes: input.source.lexical_scopes(),
                own_writes: input.own_writes.as_deref(),
                foreign_writes: input.premise.foreign_writes.as_deref(),
                namespace_reflected: input.namespace_reflected,
                code_rebinding: input.premise.code_rebinding,
                members: input.members,
                writes: &input.builtin_writes,
            })
            .collect::<Vec<_>>();
        let bindings = builtin_bindings::builtin_bindings(&inputs);
        self.program.builtin_bindings = Some((revision, bindings.clone()));
        bindings
    }

    pub(in crate::backend_process) fn settle_program(
        &mut self,
        request: &wire::ProgramRevisionRequest,
    ) -> Result<wire::ProgramRevisionResponse, String> {
        let target =
            TargetMinor::from_minor(request.target_minor).ok_or("unsupported discovery target")?;
        if self.operation != Some(request.operation) {
            if request.previous.is_some() {
                return Err("unknown program operation".into());
            }
            let mut fresh = Self::default();
            fresh.begin(request.operation);
            let response = fresh.settle_program(request)?;
            *self = fresh;
            return Ok(response);
        }
        projections::validate(request)?;
        let policy = (target, request.target_sys_platform.clone());
        if self
            .program
            .target
            .as_ref()
            .is_some_and(|prior| *prior != policy)
        {
            return Err("target changed within a program operation".into());
        }
        let current = self.program.revision;
        let updating =
            !request.changed.is_empty() || !request.withdrawn.is_empty() || current.is_none();
        let update = updating
            .then(|| -> Result<_, String> {
                let mut key = CompilationCacheKey::new(b"resident-program-source-update");
                key.digest_field(b"delta", |mut writer| {
                    rmp_serde::encode::write(
                        &mut writer,
                        &(request.previous, &request.changed, &request.withdrawn),
                    )
                    .map_err(|error| error.to_string())
                })?;
                Ok(key.finish_bytes())
            })
            .transpose()?;
        let same = current == Some(request.revision);
        if same {
            if updating && update != self.program.update || !updating && request.previous != current
            {
                return Err("inconsistent program revision retry".into());
            }
        } else if current != request.previous || current.is_some_and(|n| request.revision <= n) {
            return Err("stale program revision".into());
        }
        if request
            .entries
            .iter()
            .map(|e| &e.name)
            .collect::<BTreeSet<_>>()
            .len()
            != request.entries.len()
        {
            return Err("duplicate program entry".into());
        }
        if request.application_entries.is_some() && request.initializers.is_some() {
            return Err(
                "application entries require the completed source initializer request".into(),
            );
        }
        let retained_lowering = same
            && request.lowering.as_ref().is_some_and(|lowering| {
                lowering.since == current
                    && self.program.lowering.as_ref().is_some_and(|prior| {
                        prior.modules == lowering.modules
                            && prior.leaves == lowering.leaves
                            && prior.with_closures == lowering.with_closures
                    })
            });
        if same
            && (request.lowering.is_none() || retained_lowering)
            && request.entries.iter().all(|e| {
                self.program
                    .answers
                    .get(&e.name)
                    .is_some_and(|a| a.revision == request.revision)
            })
        {
            let initializers = self.publish_initializers(
                target,
                request.target_sys_platform.as_deref(),
                request.initializers.as_ref(),
            )?;
            let application_entries =
                self.publish_application_entries(request.application_entries.as_ref(), target)?;
            let (projection_hits, layout_hits) = self.program.projections.apply(request);
            return Ok(wire::ProgramRevisionResponse {
                revision: request.revision,
                projection_hits,
                layout_hits,
                splices: splices::admit(request, target),
                initializers,
                application_entries,
                lowering: retained_lowering.then_some(wire::ProgramLoweringResult {
                    revision: request.revision,
                    plan: None,
                }),
                entries: request
                    .entries
                    .iter()
                    .map(|e| self.program.answers[&e.name].delta(e))
                    .collect(),
            });
        }
        // Stage only admitted changes. The old source table stays intact
        // while each requested root and publication checks the successor.
        let mut changes = BTreeMap::new();
        let mut next_source_slot = self.program.next_source_slot;
        if !same {
            for key in &request.withdrawn {
                if !self.program.sources.contains_key(key)
                    || changes.insert(key.as_str(), None).is_some()
                {
                    return Err("unknown or duplicate withdrawn source".into());
                }
            }
            for row in &request.changed {
                let slot = changes.entry(row.name.as_str());
                let std::collections::btree_map::Entry::Vacant(slot) = slot else {
                    return Err("duplicate changed source".into());
                };
                let id = match self.program.sources.get(&row.name) {
                    Some(previous) => previous.id,
                    None => {
                        let id = ModuleId(next_source_slot);
                        next_source_slot = next_source_slot
                            .checked_add(1)
                            .ok_or("source slot capacity exhausted")?;
                        id
                    }
                };
                slot.insert(Some(self.program_input(row, target, id)?));
            }
        }
        let sources = &self.program.sources;
        let find_input = |name: &str| match changes.get(name) {
            Some(change) => change.as_deref(),
            None => sources.get(name).map(Arc::as_ref),
        };
        let policies = sources
            .iter()
            .filter_map(|(name, input)| (!changes.contains_key(name.as_str())).then_some(input))
            .chain(changes.values().flatten())
            .map(|input| {
                (
                    input,
                    input.policy(target, request.target_sys_platform.as_deref()),
                )
            })
            .collect::<Vec<_>>();
        let modules = policies
            .iter()
            .map(|(input, policy)| (input.id, input.module(policy)))
            .collect::<Vec<_>>();
        let catalog = ProgramCatalog::with_slots(modules.iter().map(|(id, module)| (*id, module)))
            .map_err(|e| format!("invalid source catalog: {e:?}"))?;
        let input_for = |name: &str| find_input(name).expect("admitted source cannot be withdrawn");
        let mut solved = Vec::with_capacity(request.entries.len());
        for entry in &request.entries {
            let id = catalog
                .module_id(&entry.name)
                .ok_or("unadmitted entry name")?;
            let answer = self
                .program
                .cache
                .settle_resident(&catalog, &[id], &mut self.evaluation)
                .map_err(|e| format!("program demand failure: {e:?}"))?;
            let prior = self.program.answers.get(&entry.name);
            let rows = if let Some(a) = prior
                && Arc::ptr_eq(&a.program, &answer)
                && a.rows.values().all(|row| {
                    let source = input_for(&row.name);
                    row.source_key == source.key && row.resolver_context == source.resolver_context
                }) {
                Arc::clone(&a.rows)
            } else {
                Arc::new(project(&answer, input_for))
            };
            solved.push((entry.name.clone(), answer, rows));
        }
        let mut staged_lowering = None;
        let lowering = if let Some(lowering) = &request.lowering {
            let plan = if retained_lowering {
                None
            } else {
                let mut selected = BTreeSet::new();
                for name in &lowering.modules {
                    let id = catalog.module_id(name).ok_or("unadmitted lowering unit")?;
                    if !selected.insert(id) {
                        return Err("duplicate lowering unit".into());
                    }
                }
                let mut leaf_slots = BTreeMap::new();
                let mut leaves = Vec::with_capacity(lowering.leaves.len());
                for leaf in &lowering.leaves {
                    let id = if let Some(&id) = self
                        .program
                        .lowering
                        .as_ref()
                        .and_then(|prior| prior.leaf_slots.get(&leaf.name))
                    {
                        id
                    } else {
                        let id = ModuleId(next_source_slot);
                        next_source_slot = next_source_slot
                            .checked_add(1)
                            .ok_or("module slot capacity exhausted")?;
                        id
                    };
                    if leaf_slots.insert(leaf.name.clone(), id).is_some() {
                        return Err("duplicate non-source provider".into());
                    }
                    let kind = match leaf.kind {
                        wire::ProgramLoweringProviderKind::NativeArtifact => {
                            ProgramLeafKind::NativeArtifact
                        }
                        wire::ProgramLoweringProviderKind::Namespace => ProgramLeafKind::Namespace,
                        wire::ProgramLoweringProviderKind::RefusedSource => {
                            ProgramLeafKind::RefusedSource
                        }
                    };
                    leaves.push((id, leaf.name.as_str(), kind));
                }
                let catalog = catalog
                    .with_leaves(leaves.into_iter())
                    .map_err(|e| format!("invalid lowering providers: {e:?}"))?;
                let plan = self
                    .program
                    .cache
                    .plan_lowering(&catalog, &selected)
                    .map_err(|e| format!("lowering plan failure: {e:?}"))?;
                let plan = project_lowering(
                    &plan,
                    |id| {
                        catalog
                            .module_name(id)
                            .expect("planned source belongs to its catalog")
                    },
                    input_for,
                    lowering.with_closures,
                );
                staged_lowering = Some(LoweringSelection {
                    modules: lowering.modules.clone(),
                    leaves: lowering.leaves.clone(),
                    with_closures: lowering.with_closures,
                    leaf_slots,
                });
                Some(plan)
            };
            Some(wire::ProgramLoweringResult {
                revision: request.revision,
                plan,
            })
        } else {
            None
        };
        let initializers = self.publish_initializers(
            target,
            request.target_sys_platform.as_deref(),
            request.initializers.as_ref(),
        )?;
        let application_entries =
            self.publish_application_entries(request.application_entries.as_ref(), target)?;
        // Publish the revision only after every root and initializer is ready.
        for (name, change) in changes {
            if let Some(input) = change {
                self.program.sources.insert(name.into(), input);
            } else {
                self.program.sources.remove(name);
                self.program.answers.remove(name);
            }
        }
        self.program.next_source_slot = next_source_slot;
        self.program.revision = Some(request.revision);
        self.program.target = Some(policy);
        if !same {
            self.program.update = update;
        }
        if !same || request.lowering.is_some() && !retained_lowering {
            self.program.lowering = staged_lowering;
        }
        for (name, program, rows) in solved {
            let previous = self.program.answers.remove(&name).and_then(|a| {
                if a.revision == request.revision {
                    a.previous
                } else {
                    Some((a.revision, a.rows))
                }
            });
            self.program.answers.insert(
                name,
                Answer {
                    revision: request.revision,
                    program,
                    rows,
                    previous,
                },
            );
        }
        let (projection_hits, layout_hits) = self.program.projections.apply(request);
        Ok(wire::ProgramRevisionResponse {
            revision: request.revision,
            projection_hits,
            layout_hits,
            splices: splices::admit(request, target),
            initializers,
            application_entries,
            lowering,
            entries: request
                .entries
                .iter()
                .map(|e| self.program.answers[&e.name].delta(e))
                .collect(),
        })
    }
}

fn project_lowering<'a>(
    plan: &LoweringPlan,
    name: impl Fn(ModuleId) -> &'a str,
    input_for: impl Fn(&str) -> &'a Input,
    with_closures: bool,
) -> wire::ProgramLoweringPlan {
    let mut closure_names = Vec::new();
    let mut closures = Vec::new();
    let mut closure_of = BTreeMap::new();
    let schedule = plan.schedule();
    if with_closures {
        let mut slots = BTreeMap::new();
        for stage in schedule.stages() {
            let (members, width) = match stage {
                LoweringStage::Independent(members) => (members, 1),
                LoweringStage::Cycle(members) => (members, members.len()),
            };
            for component in members.chunks(width) {
                let slot = u32::try_from(closures.len()).expect("wire closure capacity");
                closure_of.extend(component.iter().map(|&id| (id, slot)));
                let modules = schedule
                    .closure(component[0])
                    .expect("scheduled component")
                    .iter()
                    .map(|&id| {
                        *slots.entry(id).or_insert_with(|| {
                            let slot =
                                u32::try_from(closure_names.len()).expect("wire module capacity");
                            closure_names.push(name(id).to_owned());
                            slot
                        })
                    })
                    .collect();
                closures.push(wire::ProgramLoweringClosure { modules });
            }
        }
    }
    let mut modules: Vec<_> = plan
        .dependencies
        .iter()
        .map(|(&id, providers)| {
            let module = name(id);
            let source = input_for(module);
            let mut dependencies: Vec<_> = providers
                .iter()
                .map(|&provider| name(provider).to_owned())
                .collect();
            dependencies.sort_unstable();
            wire::ProgramLoweringModule {
                name: module.into(),
                source_key: source.key.clone(),
                resolver_context: source.resolver_context.clone(),
                dependencies,
                closure: closure_of.get(&id).copied(),
                open_imports: plan
                    .open_imports
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .map(|obligation| wire::ProgramLoweringImport {
                        source: source_key(obligation.source),
                        requirement: match obligation.requirement {
                            LoweringImportRequirement::ResolveAtRuntime => {
                                wire::ProgramLoweringImportRequirement::ResolveAtRuntime
                            }
                            LoweringImportRequirement::ExecuteRuntimeProtocol => {
                                wire::ProgramLoweringImportRequirement::ExecuteRuntimeProtocol
                            }
                            LoweringImportRequirement::ReadStarExports => {
                                wire::ProgramLoweringImportRequirement::ReadStarExports
                            }
                        },
                        candidates: obligation.candidates.clone(),
                    })
                    .collect(),
                provider_queries: plan
                    .provider_queries
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .map(|candidate| candidate.to_string())
                    .collect(),
            }
        })
        .collect();
    modules.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    let stages = schedule
        .stages()
        .iter()
        .map(|stage| {
            let (members, cycle) = match stage {
                LoweringStage::Cycle(members) => (members, true),
                LoweringStage::Independent(members) => (members, false),
            };
            wire::ProgramLoweringStage {
                modules: members
                    .iter()
                    .map(|&module| name(module).to_owned())
                    .collect(),
                cycle,
            }
        })
        .collect();
    wire::ProgramLoweringPlan {
        modules,
        stages,
        closure_names,
        closures,
    }
}

fn project<'a>(program: &SettledProgram, input_for: impl Fn(&str) -> &'a Input) -> Rows {
    let mut rows = Rows::new();
    let graph = program.demand();
    for (&id, module) in &graph.modules {
        let source = program.source(id).expect("reached source lease");
        let input = input_for(source.name());
        let tree = input.source.tree();
        let mut bodies: BTreeSet<_> = module.demanded.keys().cloned().collect();
        for owner in module
            .owners
            .keys()
            .copied()
            .chain(module.contextual_calls.values().map(|c| c.definition))
        {
            bodies.insert(DemandOwner {
                source: tree.source_key(owner),
                arguments: Vec::new(),
            });
        }
        let units = std::iter::once(&module.initializer)
            .chain(module.owners.values())
            .chain(module.contextual_calls.values().map(|c| &c.unit))
            .chain(module.demanded.values());
        let missing = units
            .flat_map(|u| u.candidates())
            .filter_map(|(n, s)| (s == SourceAdmission::RequiresResolver).then_some(n))
            .collect::<BTreeSet<_>>();
        rows.insert(
            input.name.clone(),
            Arc::new(wire::ProgramModuleResult {
                name: input.name.clone(),
                source_key: input.key.clone(),
                resolver_context: input.resolver_context.clone(),
                bodies: bodies
                    .into_iter()
                    .map(|o| wire::DeferredOwnerQuery {
                        owner: source_key(o.source),
                        arguments: o
                            .arguments
                            .into_iter()
                            .map(|(slot, value)| wire::OwnerScanArgument {
                                slot: slot as u32,
                                value: value.into(),
                            })
                            .collect(),
                    })
                    .collect(),
                reads: graph
                    .read_callables
                    .iter()
                    .filter(|(provider, _)| *provider == id)
                    .map(|(_, k)| source_key(*k))
                    .collect(),
                requires_resolver: missing.into_iter().map(str::to_owned).collect(),
            }),
        );
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn source(name: &str, text: &str) -> wire::ProgramSourceInput {
        wire::ProgramSourceInput {
            name: name.into(),
            source: wire::SyntaxFactsSource {
                key: text_key(text),
                path: None,
                text: Some(text.into()),
                package: None,
                support_roots: Vec::new(),
            },
            context_name: Some(name.into()),
            resolver_context: Some(text_key("test ordered roots")),
            is_package: false,
            canonical_imports: true,
            namespace_reflected: false,
            native_class_preparation: false,
            premise: wire::OwnerScanPremise {
                foreign_writes: Some(Vec::new()),
                foreign_universe: Some(Vec::new()),
                noncanonical_imports: Vec::new(),
                member_writes: vec![0; 3],
                entry_member_writes: vec![0; 3],
                normal_none_intrinsics: vec![0; 4],
                code_rebinding: false,
                opaque_activation_sources: None,
            },
        }
    }

    #[test]
    fn lowering_plan_uses_the_same_admitted_revision_as_execution() {
        let mut owners = OwnerSession::default();
        let mut request = wire::ProgramRevisionRequest {
            operation: 1,
            revision: 1,
            previous: None,
            target_minor: 15,
            target_sys_platform: None,
            changed: vec![source(
                "entry",
                "def dormant():\n    import provider\n    if False:\n        import ignored\n",
            )],
            withdrawn: Vec::new(),
            entries: vec![wire::ProgramEntryRequest {
                name: "entry".into(),
                since: None,
            }],
            projections: None,
            splices: None,
            initializers: None,
            application_entries: None,
            lowering: Some(wire::ProgramLoweringRequest {
                modules: vec!["entry".into()],
                leaves: Vec::new(),
                with_closures: false,
                since: None,
            }),
        };
        let baseline = owners.settle_program(&request).unwrap();
        let lowering = baseline.lowering.unwrap().plan.unwrap();
        assert!(lowering.modules[0].dependencies.is_empty());
        assert!(lowering.modules[0].open_imports.is_empty());
        assert_eq!(lowering.modules[0].provider_queries, ["provider"]);
        assert_eq!(
            lowering.modules[0].source_key,
            request.changed[0].source.key
        );

        request.previous = Some(1);
        request.revision = 2;
        request.entries[0].since = request.previous;
        request.changed = vec![source("provider", "value = 17\n"), source("ignored", "")];
        request
            .lowering
            .as_mut()
            .unwrap()
            .modules
            .push("missing".into());
        assert!(
            matches!(owners.settle_program(&request), Err(error) if error == "unadmitted lowering unit")
        );
        assert_eq!(owners.program.revision, Some(1));
        assert!(!owners.program.sources.contains_key("provider"));

        request.lowering.as_mut().unwrap().modules[1] = "provider".into();
        let response = owners.settle_program(&request).unwrap();
        assert!(
            response.entries[0].changed.is_empty(),
            "dormant import scheduled no execution"
        );
        let admitted = response.lowering.unwrap().plan.unwrap();
        assert_eq!(admitted.modules[0].dependencies, ["provider"]);
        assert!(admitted.modules[0].provider_queries.is_empty());
        assert_eq!(admitted.stages[0].modules, ["provider"]);
        assert_eq!(admitted.stages[1].modules, ["entry"]);
        assert_eq!(
            owners
                .settle_program(&request)
                .unwrap()
                .lowering
                .unwrap()
                .plan,
            Some(admitted)
        );
        request.lowering.as_mut().unwrap().since = Some(2);
        let retained = owners.settle_program(&request).unwrap().lowering.unwrap();
        assert_eq!(retained.revision, 2);
        assert!(retained.plan.is_none());
        request.lowering.as_mut().unwrap().modules.pop();
        assert_eq!(
            owners
                .settle_program(&request)
                .unwrap()
                .lowering
                .unwrap()
                .plan
                .unwrap()
                .modules
                .len(),
            1,
            "a retained revision alone cannot qualify another selection"
        );

        request.previous = Some(2);
        request.revision = 3;
        request.entries[0].since = request.previous;
        request.changed.clear();
        request.withdrawn = vec!["provider".into()];
        assert_eq!(
            owners
                .settle_program(&request)
                .unwrap()
                .lowering
                .unwrap()
                .plan,
            Some(lowering)
        );
    }

    #[test]
    fn syntax_admission_keeps_native_support_separate_from_the_full_source() {
        let mut owners = OwnerSession::default();
        let full = source(
            "entry",
            concat!(
                "import kept\nimport dropped\nimport ns.extension\n",
                "def keep(): return kept.value, ns.extension.value\n",
                "def discard(): return dropped.value\n",
            ),
        );
        let mut sliced = full.clone();
        sliced.source.support_roots = vec!["keep".into()];
        crate::backend_process::syntax_facts::serve_syntax_facts(
            &wire::SyntaxFactsRequest {
                operation: Some(1),
                target_minor: 15,
                store: None,
                stdlib_member: None,
                sources: vec![sliced.source.clone()],
            },
            &mut owners,
        )
        .unwrap();
        let (resident, parsed) = owners
            .revisions
            .acquire(TargetMinor::Py315, &sliced.source)
            .unwrap()
            .unwrap();
        assert!(
            !parsed,
            "the syntax wave already admitted this support selection"
        );
        let sliced_program = Arc::clone(&resident.source);
        let (resident, parsed) = owners
            .revisions
            .acquire(TargetMinor::Py315, &full.source)
            .unwrap()
            .unwrap();
        assert!(
            parsed,
            "a support selection cannot answer for the complete module"
        );
        assert!(!Arc::ptr_eq(&sliced_program, &resident.source));

        let mut request = wire::ProgramRevisionRequest {
            operation: 1,
            revision: 1,
            previous: None,
            target_minor: 15,
            target_sys_platform: None,
            changed: vec![
                sliced,
                source("kept", "value = 17\n"),
                source("dropped", "value = 19\n"),
            ],
            withdrawn: Vec::new(),
            entries: Vec::new(),
            projections: None,
            splices: None,
            initializers: None,
            application_entries: None,
            lowering: Some(wire::ProgramLoweringRequest {
                modules: vec!["entry".into()],
                with_closures: true,
                leaves: vec![
                    wire::ProgramLoweringProvider {
                        name: "ns".into(),
                        kind: wire::ProgramLoweringProviderKind::Namespace,
                    },
                    wire::ProgramLoweringProvider {
                        name: "ns.extension".into(),
                        kind: wire::ProgramLoweringProviderKind::NativeArtifact,
                    },
                ],
                since: None,
            }),
        };
        let accepted = owners.settle_program(&request).unwrap();
        let plan = accepted.lowering.unwrap().plan.unwrap();
        assert_eq!(plan.modules[0].dependencies, ["kept", "ns", "ns.extension"]);
        assert_eq!(plan.stages[0].modules, ["entry"]);
        let closure = &plan.closures[plan.modules[0].closure.unwrap() as usize];
        assert_eq!(
            closure
                .modules
                .iter()
                .map(|&slot| plan.closure_names[slot as usize].as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["entry", "kept", "ns", "ns.extension"])
        );
        request.previous = Some(1);
        request.revision = 2;
        request.changed = vec![full];
        let accepted = owners.settle_program(&request).unwrap();
        assert_eq!(
            accepted.lowering.unwrap().plan.unwrap().modules[0].dependencies,
            ["dropped", "kept", "ns", "ns.extension"]
        );
    }

    #[test]
    fn resident_roots_reuse_answers_across_unrelated_catalog_insertion() {
        let mut owners = OwnerSession::default();
        let mut request = wire::ProgramRevisionRequest {
            operation: 1,
            revision: 1,
            previous: None,
            target_minor: 15,
            target_sys_platform: None,
            changed: vec![source("entry", "import provider\n")],
            withdrawn: Vec::new(),
            entries: vec![wire::ProgramEntryRequest {
                name: "entry".into(),
                since: None,
            }],
            projections: None,
            splices: None,
            initializers: None,
            application_entries: None,
            lowering: None,
        };
        let baseline = owners.settle_program(&request).unwrap();
        assert_eq!(
            baseline.entries[0].changed[0].requires_resolver[0],
            "provider"
        );
        let initial = &owners.program.answers["entry"];
        let initial_program = Arc::clone(&initial.program);
        let initial_rows = Arc::clone(&initial.rows);

        request.previous = Some(1);
        request.revision = 2;
        request.entries[0].since = request.previous;
        request.changed = vec![source("before_entry", "value = 3\n")];
        let unrelated = owners.settle_program(&request).unwrap();
        let current = &owners.program.answers["entry"];
        assert!(Arc::ptr_eq(&initial_program, &current.program));
        assert!(Arc::ptr_eq(&initial_rows, &current.rows));
        assert!(unrelated.entries[0].changed.is_empty());
        assert!(unrelated.entries[0].withdrawn.is_empty());

        request.previous = Some(2);
        request.revision = 3;
        request.entries[0].since = request.previous;
        request.changed = vec![source("provider", "value = 17\n")];
        let admitted = owners.settle_program(&request).unwrap();
        assert!(!Arc::ptr_eq(
            &initial_program,
            &owners.program.answers["entry"].program
        ));
        assert_eq!(admitted.entries[0].changed.len(), 2);
        assert!(admitted.entries[0].changed[0].requires_resolver.is_empty());

        request.previous = Some(3);
        request.revision = 4;
        request.entries[0].since = request.previous;
        request.changed.clear();
        request.withdrawn = vec!["provider".into()];
        let withdrawn = owners.settle_program(&request).unwrap();
        assert_eq!(withdrawn.entries[0].withdrawn, ["provider"]);
        assert_eq!(withdrawn.entries[0].changed, baseline.entries[0].changed);

        request.previous = Some(4);
        request.revision = 5;
        request.entries[0].since = request.previous;
        request.withdrawn = vec!["before_entry".into()];
        request.entries.push(wire::ProgramEntryRequest {
            name: "missing_root".into(),
            since: None,
        });
        assert!(
            matches!(owners.settle_program(&request), Err(error) if error == "unadmitted entry name")
        );
        assert_eq!(owners.program.revision, Some(4));
        assert!(owners.program.sources.contains_key("before_entry"));

        request.entries.pop();
        let retried = owners.settle_program(&request).unwrap();
        assert_eq!(owners.program.revision, Some(5));
        assert!(!owners.program.sources.contains_key("before_entry"));
        assert!(retried.entries[0].changed.is_empty());
        assert!(retried.entries[0].withdrawn.is_empty());
    }
}
