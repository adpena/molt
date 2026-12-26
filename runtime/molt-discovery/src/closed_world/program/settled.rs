//! Held output of an operation-scoped demand query, including the source
//! generations needed to interpret its module IDs, source keys and obligations.
use super::{
    CatalogReads, DemandDiscovery, DemandError, DemandOwner, DemandTransfers, LocalScans, ModuleId,
    OpenSolve, OwnedSourceIdentity, OwnerEvaluationCache, OwnerQuery, ProgramCatalog,
    ProgramModule, ProgramScanCache, ProgramSource, SourceAdmission, SourceIdentity,
};
use crate::closed_world::premise::CallbackWritable;
use crate::closed_world::transfer::UnitPolicyInputs;
use crate::tree::{SourceKey, Tree};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

pub struct SettledSource {
    identity: OwnedSourceIdentity,
    source: Arc<ProgramSource>,
    context: Option<Box<str>>,
    package: bool,
    policy: UnitPolicyInputs,
    callback: CallbackWritable,
    opaque: Option<Vec<SourceKey>>,
    local: Option<LocalScans>,
}

impl SettledSource {
    fn capture(module: &ProgramModule<'_, '_>, local: Option<LocalScans>) -> Self {
        Self {
            identity: module.identity.to_owned(),
            source: Arc::clone(module.source),
            context: module.context.module_name.map(Into::into),
            package: module.context.is_package,
            policy: module.policy.into(),
            callback: module.policy.callback.clone(),
            opaque: module.opaque_activation_sources.map(<[_]>::to_vec),
            local,
        }
    }

    fn same_policy(&self, module: &ProgramModule<'_, '_>) -> bool {
        self.identity.borrowed() == module.identity
            && self.context.as_deref() == module.context.module_name
            && self.package == module.context.is_package
            && self.policy == module.policy.into()
            && &self.callback == module.policy.callback
            && self.opaque.as_deref() == module.opaque_activation_sources
    }

    pub fn identity(&self) -> SourceIdentity<&str> {
        self.identity.borrowed()
    }
    pub fn source(&self) -> &ProgramSource {
        &self.source
    }
}

type Generations = BTreeMap<ModuleId, Arc<SettledSource>>;

pub struct SettledProgram {
    demand: Arc<DemandDiscovery>,
    sources: Arc<Generations>,
    catalog_reads: Arc<CatalogReads>,
}

/// While a lookup is unresolved only the provider questions escape. Drop
/// the intermediate flow graph. Its local reads prove those questions on
/// the next edit, including calls under finite activation arguments.
type OwnerReads = BTreeMap<ModuleId, Box<[DemandOwner]>>;

pub struct ProviderQueries {
    reads: Arc<CatalogReads>,
    sources: Arc<Generations>,
    owners: Arc<OwnerReads>,
}

#[derive(Clone)]
pub enum CatalogAction {
    Resolve(Arc<ProviderQueries>),
    Settled(Arc<SettledProgram>),
}

/// The resolver consumes one answer at a time. Order selects a candidate
/// only. The roots, local transfers, policies and resolver reads prove it.
type ProviderSteps = Vec<(Vec<ModuleId>, CatalogAction)>;

#[derive(Default)]
pub struct ProviderSequence {
    steps: ProviderSteps,
    transfers: DemandTransfers,
    /// The fixpoint of the latest solved wave. The next wave resumes it
    /// unless that wave changed a fact it consumed. `finish` ends it.
    open: Option<OpenSolve>,
}

impl ProviderSequence {
    /// A new discovery starts with no reached roots or provider answers.
    pub fn start(scans: &mut ProgramScanCache) -> Self {
        scans.demands = DemandTransfers::default();
        Self::default()
    }

    pub fn advance(
        &mut self,
        scans: &mut ProgramScanCache,
        catalog: &ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
        evaluation: &mut OwnerEvaluationCache,
        prior: &Self,
    ) -> Result<CatalogAction, DemandError> {
        let entries = root_set(roots);
        let candidate = prior.steps.get(self.steps.len());
        let inherited = candidate.and_then(|(previous, action)| {
            if previous != &entries {
                return None;
            }
            match action {
                CatalogAction::Resolve(queries) => {
                    if !admissible(catalog, &queries.reads, &queries.sources) {
                        return None;
                    }
                    let sources =
                        scans.renew_sources(&queries.sources, catalog, evaluation, |id| {
                            Some(queries.owners.get(&id)?.iter())
                        })?;
                    Some(CatalogAction::Resolve(Arc::new(ProviderQueries {
                        sources,
                        reads: Arc::clone(&queries.reads),
                        owners: Arc::clone(&queries.owners),
                    })))
                }
                CatalogAction::Settled(program) if program.admissible(catalog) => scans
                    .replay_settled(program, catalog, evaluation)
                    .map(CatalogAction::Settled),
                CatalogAction::Settled(_) => None,
            }
        });
        let action = if let Some(action) = inherited {
            let sources = match &action {
                CatalogAction::Resolve(queries) => &queries.sources,
                CatalogAction::Settled(answer) => &answer.sources,
            };
            for (&id, generation) in sources.iter() {
                self.transfers
                    .inherit(id, &prior.transfers, &generation.source);
            }
            action
        } else {
            // Even the first build is a series of widening catalogs.
            // Only a standalone solve can discard earlier policy views.
            scans.settle_resident(
                catalog,
                &entries,
                evaluation,
                Request::Providers {
                    prior: &prior.transfers,
                    open: &mut self.open,
                },
            )?
        };
        self.steps.push((entries, action.clone()));
        Ok(action)
    }

    pub fn finish(mut self, scans: &mut ProgramScanCache) -> Self {
        self.open = None;
        self.transfers.publish(std::mem::take(&mut scans.demands));
        self
    }
}

fn root_set(roots: &[ModuleId]) -> Vec<ModuleId> {
    let mut entries = roots.to_vec();
    entries.sort_unstable();
    entries.dedup();
    entries
}

impl ProviderQueries {
    pub fn pending(&self) -> impl Iterator<Item = PendingProvider<'_>> {
        pending_providers(&self.reads)
    }
}

pub struct PendingProvider<'a> {
    pub importer: ModuleId,
    pub name: &'a str,
    /// A reached import can start the provider's initializer. A publication
    /// lookup alone only asks for binding information.
    pub reached_by_import: bool,
}

fn pending_providers(catalog_reads: &CatalogReads) -> impl Iterator<Item = PendingProvider<'_>> {
    catalog_reads.iter().flat_map(|(&importer, reads)| {
        reads.iter().filter_map(move |(name, read)| {
            (read.answer == SourceAdmission::RequiresResolver).then_some(PendingProvider {
                importer,
                name,
                reached_by_import: read.reached_by_import,
            })
        })
    })
}

impl SettledProgram {
    pub fn demand(&self) -> &DemandDiscovery {
        &self.demand
    }
    pub fn source(&self, module: ModuleId) -> Option<&SettledSource> {
        self.sources.get(&module).map(Arc::as_ref)
    }

    /// Include reads issued by callable publication as well as unit imports.
    pub fn pending_providers(&self) -> impl Iterator<Item = PendingProvider<'_>> {
        pending_providers(&self.catalog_reads)
    }

    pub fn reached_providers(&self) -> impl Iterator<Item = (ModuleId, &str, SourceAdmission)> {
        self.catalog_reads.iter().flat_map(|(&importer, reads)| {
            reads.iter().filter_map(move |(name, read)| {
                read.reached_by_import
                    .then_some((importer, name.as_ref(), read.answer))
            })
        })
    }

    fn admissible(&self, catalog: &ProgramCatalog<'_, '_, '_>) -> bool {
        admissible(catalog, &self.catalog_reads, &self.sources)
    }
}

fn admissible(
    catalog: &ProgramCatalog<'_, '_, '_>,
    reads: &CatalogReads,
    sources: &Generations,
) -> bool {
    catalog.holds_reads(reads)
        && sources.iter().all(|(id, generation)| {
            catalog
                .modules
                .get(id)
                .is_some_and(|module| generation.same_policy(module))
        })
}

/// The cross-module solve reads the module root and indexes publication
/// by LocalSymbol. All other source positions travel in the evaluated scans.
/// The only tree indices in a scan identify local initializer calls.
fn same_coordinates(prior: &ProgramSource, current: &ProgramSource, local: &LocalScans) -> bool {
    let old_tree = prior.tree();
    let new_tree = current.tree();
    if std::iter::once(Tree::ROOT)
        .chain(
            local
                .initializer
                .local_calls
                .iter()
                .flat_map(|call| [call.site, call.definition]),
        )
        .any(|id| old_tree.source_key(id) != new_tree.source_key(id))
    {
        return false;
    }
    let old = &prior.table().names;
    let new = &current.table().names;
    old == new
}

#[derive(Default)]
pub(super) struct SettledOutputs {
    revision: Weak<()>,
    outputs: BTreeMap<Vec<ModuleId>, Arc<SettledProgram>>,
    pub(super) solves: usize,
}

impl SettledOutputs {
    fn enter(&mut self, catalog: &ProgramCatalog<'_, '_, '_>) {
        if self.revision.ptr_eq(&Arc::downgrade(&catalog.revision)) {
            return;
        }
        self.outputs.retain(|_, result| result.admissible(catalog));
        self.revision = Arc::downgrade(&catalog.revision);
    }
}

/// A standalone caller consumes a complete result even for a partial
/// catalog. The provider sequence asks only for unresolved reads until
/// the catalog can answer every question.
enum Request<'a> {
    Complete,
    Providers {
        prior: &'a DemandTransfers,
        open: &'a mut Option<OpenSolve>,
    },
}

impl ProgramScanCache {
    /// Cumulative demand solves. Replaying an admissible answer does no solve.
    pub fn demand_solves(&self) -> usize {
        self.settled.solves
    }

    fn renew_sources<'a, I: Iterator<Item = &'a DemandOwner>>(
        &mut self,
        sources: &Arc<Generations>,
        catalog: &ProgramCatalog<'_, '_, '_>,
        evaluation: &mut OwnerEvaluationCache,
        owners: impl Fn(ModuleId) -> Option<I>,
    ) -> Option<Arc<Generations>> {
        let mut current = Arc::clone(sources);
        for (&id, generation) in sources.iter() {
            let module = catalog.modules[&id];
            if Arc::ptr_eq(&generation.source, module.source) {
                continue;
            }
            let before = generation.local.as_ref()?;
            let local = self.evaluate(module);
            if *before != local || !same_coordinates(&generation.source, module.source, &local) {
                return None;
            }
            // The admitted generation and matching policy reproduce the
            // old observation on an edit. An unchanged generation never
            // reopens an owner or holds its prior scan here.
            let old = ProgramModule {
                identity: module.identity,
                source: &generation.source,
                context: module.context.clone(),
                policy: module.policy,
                opaque_activation_sources: module.opaque_activation_sources,
            };
            let mut earlier = OwnerEvaluationCache::default();
            for owner in owners(id)? {
                let query = OwnerQuery {
                    owner: owner.source,
                    arguments: &owner.arguments,
                    opaque_activation_sources: old.opaque_activation_sources,
                };
                let queries = [query];
                let (previous, _) = old
                    .scan_owners_observed(Some(id), &queries, &mut earlier)
                    .ok()?;
                let (current, _) = module
                    .scan_owners_observed(Some(id), &queries, evaluation)
                    .ok()?;
                if previous != current {
                    return None;
                }
            }
            Arc::make_mut(&mut current)
                .insert(id, Arc::new(SettledSource::capture(module, Some(local))));
        }
        Some(current)
    }

    fn replay_settled(
        &mut self,
        prior: &Arc<SettledProgram>,
        catalog: &ProgramCatalog<'_, '_, '_>,
        evaluation: &mut OwnerEvaluationCache,
    ) -> Option<Arc<SettledProgram>> {
        let sources = self.renew_sources(&prior.sources, catalog, evaluation, |id| {
            Some(prior.demand.modules.get(&id)?.demanded.keys())
        })?;
        if Arc::ptr_eq(&sources, &prior.sources) {
            return Some(Arc::clone(prior));
        }
        Some(Arc::new(SettledProgram {
            demand: Arc::clone(&prior.demand),
            sources,
            catalog_reads: Arc::clone(&prior.catalog_reads),
        }))
    }

    /// Return the same held answer to successive binary consumers when the
    /// observed program and its positive and negative source admission agree.
    pub fn settle(
        &mut self,
        catalog: &ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
    ) -> Result<Arc<SettledProgram>, DemandError> {
        match self.settle_resident(
            catalog,
            roots,
            &mut OwnerEvaluationCache::default(),
            Request::Complete,
        )? {
            CatalogAction::Settled(answer) => Ok(answer),
            CatalogAction::Resolve(_) => {
                unreachable!("standalone requests always project the program")
            }
        }
    }

    /// Retain shareable answers in the workspace. The mutable evaluator
    /// stays on its compiler worker and is used only when an answer misses.
    fn settle_resident(
        &mut self,
        catalog: &ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
        evaluation: &mut OwnerEvaluationCache,
        request: Request<'_>,
    ) -> Result<CatalogAction, DemandError> {
        let providers = matches!(request, Request::Providers { .. });
        let mut standalone = None;
        let (prior_transfers, open) = match request {
            Request::Complete => (None, &mut standalone),
            Request::Providers { prior, open } => (Some(prior), open),
        };
        self.settled.enter(catalog);
        let entries = root_set(roots);
        if let Some(prior) = self.settled.outputs.get(&entries).cloned() {
            if let Some(answer) = self.replay_settled(&prior, catalog, evaluation) {
                if !Arc::ptr_eq(&prior, &answer) {
                    self.settled.outputs.insert(entries, Arc::clone(&answer));
                }
                if providers && answer.pending_providers().next().is_some() {
                    // A standalone reader may already hold this partial result.
                    let owners = answer
                        .demand
                        .modules
                        .iter()
                        .map(|(&id, module)| (id, module.demanded.keys().cloned().collect()))
                        .collect();
                    return Ok(CatalogAction::Resolve(Arc::new(ProviderQueries {
                        sources: Arc::clone(&answer.sources),
                        reads: Arc::clone(&answer.catalog_reads),
                        owners: Arc::new(owners),
                    })));
                }
                return Ok(CatalogAction::Settled(answer));
            }
            self.settled.outputs.remove(&entries);
        }
        let start = std::time::Instant::now();
        let solved = self.settle_open(open, catalog, &entries, evaluation, prior_transfers)?;
        let catalog_reads = solved.reads();
        let captured = std::time::Instant::now();
        // Publication can also consult a provider's name table without
        // scheduling the provider. Retain its source lease with the answer.
        let touched: BTreeSet<_> = solved
            .modules()
            .keys()
            .copied()
            .chain(
                catalog_reads
                    .values()
                    .flat_map(BTreeMap::values)
                    .filter_map(|read| read.answer.source()),
            )
            .collect();
        let sources = touched
            .into_iter()
            .map(|id| {
                let module = catalog.modules[&id];
                let local = self.local(module);
                (id, Arc::new(SettledSource::capture(module, local)))
            })
            .collect();
        evaluation.capture_us += captured.elapsed().as_micros() as u64;
        let action = if providers && pending_providers(catalog_reads).next().is_some() {
            // Transfer the keys and exact observations. The open solve keeps
            // the graph for the next wave; no terminal projection escapes.
            let owners = solved
                .modules()
                .iter()
                .map(|(&id, module)| (id, module.demanded.keys().cloned().collect()))
                .collect();
            CatalogAction::Resolve(Arc::new(ProviderQueries {
                reads: Arc::new(catalog_reads.clone()),
                sources: Arc::new(sources),
                owners: Arc::new(owners),
            }))
        } else {
            let finished = std::time::Instant::now();
            let demand = Arc::new(solved.discovery());
            evaluation.finish_us += finished.elapsed().as_micros() as u64;
            CatalogAction::Settled(Arc::new(SettledProgram {
                demand,
                sources: Arc::new(sources),
                catalog_reads: Arc::new(catalog_reads.clone()),
            }))
        };
        let elapsed = start.elapsed();
        evaluation.demand_us += elapsed.as_micros() as u64;
        if let Some(profile) = &mut evaluation.profile {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let hashing = std::time::Instant::now();
            let mut key = DefaultHasher::new();
            entries.hash(&mut key);
            catalog.require_provider_read.hash(&mut key);
            catalog.providers.hash(&mut key);
            catalog
                .leaf_names
                .iter()
                .collect::<BTreeMap<_, _>>()
                .hash(&mut key);
            for (id, module) in catalog.modules.iter().collect::<BTreeMap<_, _>>() {
                id.hash(&mut key);
                module.identity.hash(&mut key);
                profile.context(module, module.policy).hash(&mut key);
            }
            evaluation.profile_us += hashing.elapsed().as_micros() as u64;
            (profile.observe)(
                super::SolveEvent::Demand {
                    catalog: key.finish(),
                    work: super::DemandWork {
                        reached: solved.modules().len(),
                        solves: self.settled.solves,
                        rounds: evaluation.demand_rounds,
                        unit_visits: evaluation.unit_visits,
                        propagation_us: evaluation.propagation_us,
                        local_us: self.local_us,
                        initializer_us: evaluation.initializer_us,
                        owner_us: evaluation.owner_us,
                        owner_evaluations: evaluation.owner_evaluations,
                        contextual_evaluations: evaluation.contextual_evaluations,
                        carry_us: evaluation.carry_us,
                        capture_us: evaluation.capture_us,
                        finish_us: evaluation.finish_us,
                        profile_us: evaluation.profile_us,
                    },
                },
                elapsed,
            );
        }
        if let CatalogAction::Settled(answer) = &action {
            self.settled.outputs.insert(entries, Arc::clone(answer));
        }
        Ok(action)
    }
}
