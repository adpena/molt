//! One source revision, all requested outputs, and a held native graph for
//! each consumer. The external resolver provides admitted sources and names.
mod projections;
mod splices;
use super::*;
use crate::backend_process::syntax_facts::source_key;
use molt_discovery::closed_world::program::{
    DemandOwner, ModuleId, ProgramCatalog, ProgramModule, ProgramScanCache, SettledProgram,
    SourceAdmission,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

struct Input {
    name: String,
    key: String,
    source: Arc<ProgramSource>,
    context: Option<String>,
    package: bool,
    canonical: bool,
    native_class: bool,
    premise: wire::OwnerScanPremise,
    callback: CallbackWritable,
    opaque: Option<Vec<SourceKey>>,
    normal_none_intrinsics: Bits<4>,
    entry_members: Bits<3>,
    members: Bits<3>,
}
impl Input {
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

type Rows = BTreeMap<String, Arc<wire::ProgramModuleResult>>;
struct Answer {
    revision: u64,
    program: Arc<SettledProgram>,
    rows: Rows,
    previous: Option<(u64, Rows)>,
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
    cache: ProgramScanCache,
    projections: projections::SourceProjections,
    answers: BTreeMap<String, Answer>,
}

impl OwnerSession {
    fn program_input(
        &mut self,
        row: &wire::ProgramSourceInput,
        target: TargetMinor,
    ) -> Result<Arc<Input>, String> {
        let input = &row.source;
        if row.name.is_empty()
            || !is_sha256(&input.key)
            || !input.support_roots.is_empty()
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
            .map_err(|e| format!("source admission for {}: {e:?}", row.name))?
            .ok_or_else(|| format!("source snapshot unavailable: {}", row.name))?;
        let namespace = revision
            .namespaces
            .entry(input.package.clone())
            .or_insert_with(|| {
                OwnerNamespace::from(&namespace_summary(
                    revision.source.tree(),
                    input.package.as_deref(),
                    target,
                ))
            });
        let names = |xs: &[String]| {
            xs.iter()
                .map(|s| Box::<str>::from(s.as_str()))
                .collect::<Vec<_>>()
        };
        let premise = &row.premise;
        let members = |xs: &[u64]| {
            xs.try_into()
                .map(Bits::<3>)
                .map_err(|_| "invalid member mask in source revision")
        };
        let callback = CallbackWritable::from_spelled_premise(
            &revision.source.table().names,
            premise.foreign_writes.as_deref().map(names).as_deref(),
            premise.foreign_universe.as_deref().map(names).as_deref(),
            if row.namespace_reflected {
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
            name: row.name.clone(),
            key: input.key.clone(),
            source: Arc::clone(&revision.source),
            context: row.context_name.clone(),
            package: row.is_package,
            canonical: row.canonical_imports,
            native_class: row.native_class_preparation,
            premise: premise.clone(),
            callback,
            opaque,
            normal_none_intrinsics: normal_none_intrinsics(premise)?,
            entry_members: members(&premise.entry_member_writes)?,
            members: members(&premise.member_writes)?,
        }))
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
        let update = updating.then(|| -> [u8; 32] {
            Sha256::digest(
                serde_json::to_vec(&(request.previous, &request.changed, &request.withdrawn))
                    .expect("typed source delta"),
            )
            .into()
        });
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
        if same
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
                entries: request
                    .entries
                    .iter()
                    .map(|e| self.program.answers[&e.name].delta(e))
                    .collect(),
            });
        }
        let mut sources = self.program.sources.clone();
        if !same {
            let mut touched = BTreeSet::new();
            for key in &request.withdrawn {
                if !touched.insert(key) || sources.remove(key).is_none() {
                    return Err("unknown or duplicate withdrawn source".into());
                }
            }
            for row in &request.changed {
                if !touched.insert(&row.name) {
                    return Err("duplicate changed source".into());
                }
                sources.insert(row.name.clone(), self.program_input(row, target)?);
            }
        }
        let ordered = sources.values().collect::<Vec<_>>();
        let policies = ordered
            .iter()
            .map(|m| m.policy(target, request.target_sys_platform.as_deref()))
            .collect::<Vec<_>>();
        let modules = ordered
            .iter()
            .zip(&policies)
            .map(|(m, p)| ProgramModule {
                name: &m.name,
                source: &m.source,
                context: ModuleContext {
                    module_name: m.context.as_deref(),
                    is_package: m.package,
                },
                policy: p,
                opaque_activation_sources: m.opaque.as_deref(),
            })
            .collect::<Vec<_>>();
        let catalog =
            ProgramCatalog::new(&modules).map_err(|e| format!("invalid source catalog: {e:?}"))?;
        let mut solved = Vec::with_capacity(request.entries.len());
        for entry in &request.entries {
            let id = ordered
                .binary_search_by(|m| m.name.as_str().cmp(&entry.name))
                .map(ModuleId)
                .map_err(|_| "unadmitted entry name")?;
            let answer = self
                .program
                .cache
                .settle(&catalog, &[id])
                .map_err(|e| format!("program demand failure: {e:?}"))?;
            let prior = self.program.answers.get(&entry.name);
            let rows = if let Some(a) = prior
                && Arc::ptr_eq(&a.program, &answer)
            {
                a.rows.clone()
            } else {
                project(&answer, &ordered)
            };
            solved.push((entry.name.clone(), answer, rows));
        }
        let initializers = self.publish_initializers(
            target,
            request.target_sys_platform.as_deref(),
            request.initializers.as_ref(),
        )?;
        let application_entries =
            self.publish_application_entries(request.application_entries.as_ref(), target)?;
        // Publish the revision only after every root and initializer is ready.
        self.program.sources = sources;
        self.program.revision = Some(request.revision);
        self.program.target = Some(policy);
        if !same {
            self.program.update = update;
        }
        self.program
            .answers
            .retain(|name, _| self.program.sources.contains_key(name));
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
            entries: request
                .entries
                .iter()
                .map(|e| self.program.answers[&e.name].delta(e))
                .collect(),
        })
    }
}

fn project(program: &SettledProgram, inputs: &[&Arc<Input>]) -> Rows {
    let mut rows = Rows::new();
    let graph = program.demand();
    for (&id, module) in &graph.modules {
        let input = inputs[id.0];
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
