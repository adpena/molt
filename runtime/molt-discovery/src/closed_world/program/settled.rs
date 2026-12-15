//! Held output of an operation-scoped demand query, including the source
//! generations needed to interpret its module IDs, source keys and obligations.
use super::{
    CatalogReads, DemandDiscovery, DemandError, DemandOwner, DemandTransfers, LocalScans, ModuleId,
    OwnerEvaluationCache, ProgramCatalog, ProgramModule, ProgramScanCache, ProgramSource,
    SourceAdmission, UnitScan,
};
use crate::closed_world::cfg::NameId;
use crate::closed_world::premise::CallbackWritable;
use crate::closed_world::transfer::UnitPolicyInputs;
use crate::tree::{SourceKey, Tree};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

pub struct SettledSource {
    name: Box<str>,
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
            name: module.name.into(),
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
        self.name.as_ref() == module.name
            && self.context.as_deref() == module.context.module_name
            && self.package == module.context.is_package
            && self.policy == module.policy.into()
            && &self.callback == module.policy.callback
            && self.opaque.as_deref() == module.opaque_activation_sources
    }

    pub fn name(&self) -> &str {
        &self.name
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
type OwnerReads = BTreeMap<ModuleId, Box<[(DemandOwner, Arc<UnitScan>)]>>;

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
            let transfers = Some(&prior.transfers);
            match action {
                CatalogAction::Resolve(queries) => {
                    if !admissible(catalog, &queries.reads, &queries.sources) {
                        return None;
                    }
                    let sources = scans.renew_sources(
                        &queries.sources,
                        catalog,
                        evaluation,
                        transfers,
                        |id| {
                            Some(
                                queries
                                    .owners
                                    .get(&id)?
                                    .iter()
                                    .map(|(owner, scan)| (owner, scan.as_ref())),
                            )
                        },
                    )?;
                    Some(CatalogAction::Resolve(Arc::new(ProviderQueries {
                        sources,
                        reads: Arc::clone(&queries.reads),
                        owners: Arc::clone(&queries.owners),
                    })))
                }
                CatalogAction::Settled(program) if program.admissible(catalog) => scans
                    .replay_settled(program, catalog, evaluation, transfers)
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
            let answer =
                scans.settle_resident(catalog, &entries, evaluation, Some(&prior.transfers))?;
            if answer.pending_providers().next().is_some() {
                let owners = answer
                    .demand
                    .modules
                    .iter()
                    .map(|(&id, module)| {
                        (
                            id,
                            module
                                .demanded
                                .iter()
                                .map(|(owner, unit)| (owner.clone(), Arc::clone(&unit.scan)))
                                .collect(),
                        )
                    })
                    .collect();
                CatalogAction::Resolve(Arc::new(ProviderQueries {
                    sources: Arc::clone(&answer.sources),
                    reads: Arc::clone(&answer.catalog_reads),
                    owners: Arc::new(owners),
                }))
            } else {
                CatalogAction::Settled(answer)
            }
        };
        self.steps.push((entries, action.clone()));
        Ok(action)
    }

    pub fn finish(mut self, scans: &mut ProgramScanCache) -> Self {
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
/// by NameId. All other source positions travel in the evaluated scans.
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
    old.len() == new.len()
        && (0..old.len()).all(|index| {
            let id =
                NameId::from_index(u32::try_from(index).expect("an interned name fits NameId"));
            old.get(id) == new.get(id)
        })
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

impl ProgramScanCache {
    /// Cumulative demand solves. Replaying an admissible answer does no solve.
    pub fn demand_solves(&self) -> usize {
        self.settled.solves
    }

    fn renew_sources<'a, I: Iterator<Item = (&'a DemandOwner, &'a UnitScan)>>(
        &mut self,
        sources: &Arc<Generations>,
        catalog: &ProgramCatalog<'_, '_, '_>,
        evaluation: &mut OwnerEvaluationCache,
        prior_transfers: Option<&DemandTransfers>,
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
            for (owner, previous) in owners(id)? {
                let scan = self
                    .demands
                    .scan(id, module, owner, evaluation, prior_transfers)
                    .ok()?;
                if previous != scan.as_ref() {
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
        prior_transfers: Option<&DemandTransfers>,
    ) -> Option<Arc<SettledProgram>> {
        let sources =
            self.renew_sources(&prior.sources, catalog, evaluation, prior_transfers, |id| {
                Some(
                    prior
                        .demand
                        .modules
                        .get(&id)?
                        .demanded
                        .iter()
                        .map(|(owner, unit)| (owner, unit.scan())),
                )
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
        self.settle_resident(catalog, roots, &mut OwnerEvaluationCache::default(), None)
    }

    /// Retain shareable answers in the workspace. The mutable evaluator
    /// stays on its compiler worker and is used only when an answer misses.
    fn settle_resident(
        &mut self,
        catalog: &ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
        evaluation: &mut OwnerEvaluationCache,
        prior_transfers: Option<&DemandTransfers>,
    ) -> Result<Arc<SettledProgram>, DemandError> {
        self.settled.enter(catalog);
        let entries = root_set(roots);
        if let Some(prior) = self.settled.outputs.get(&entries).cloned() {
            if let Some(answer) = self.replay_settled(&prior, catalog, evaluation, prior_transfers)
            {
                if !Arc::ptr_eq(&prior, &answer) {
                    self.settled.outputs.insert(entries, Arc::clone(&answer));
                }
                return Ok(answer);
            }
            self.settled.outputs.remove(&entries);
        }
        let mut catalog_reads = CatalogReads::new();
        self.settled.solves += 1;
        let start = std::time::Instant::now();
        let demand = self.solve_catalog_demands(
            catalog,
            &entries,
            Some(&mut catalog_reads),
            evaluation,
            prior_transfers,
        )?;
        let elapsed = start.elapsed();
        evaluation.demand_us += elapsed.as_micros() as u64;
        if let Some(profile) = &mut evaluation.profile {
            use std::hash::{DefaultHasher, Hash, Hasher};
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
                module.name.hash(&mut key);
                profile.context(module, module.policy).hash(&mut key);
            }
            (profile.observe)(
                super::SolveEvent::Demand {
                    catalog: key.finish(),
                },
                elapsed,
            );
        }
        // Publication can also consult a provider's name table without
        // scheduling the provider. Retain its source lease with the answer.
        let touched: BTreeSet<_> = demand
            .modules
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
        let answer = Arc::new(SettledProgram {
            demand: Arc::new(demand),
            sources: Arc::new(sources),
            catalog_reads: Arc::new(catalog_reads),
        });
        self.settled.outputs.insert(entries, Arc::clone(&answer));
        Ok(answer)
    }
}
