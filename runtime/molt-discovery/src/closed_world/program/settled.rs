//! Held output of an operation-scoped demand query, including the source
//! generations needed to interpret its module IDs, source keys and obligations.
use super::{
    CatalogReads, DemandDiscovery, DemandError, DemandTransfers, LocalScans, ModuleId,
    OwnerEvaluationCache, ProgramCatalog, ProgramModule, ProgramScanCache, ProgramSource,
    SourceAdmission,
};
use crate::closed_world::cfg::NameId;
use crate::closed_world::premise::CallbackWritable;
use crate::closed_world::transfer::UnitPolicyInputs;
use crate::tree::{NodeId, SourceKey};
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

pub struct SettledProgram {
    demand: Arc<DemandDiscovery>,
    sources: BTreeMap<ModuleId, Arc<SettledSource>>,
    catalog_reads: Arc<CatalogReads>,
}

pub struct PendingProvider<'a> {
    pub importer: ModuleId,
    pub name: &'a str,
    /// A reached import can start the provider's initializer. A publication
    /// lookup alone only asks for binding information.
    pub reached_by_import: bool,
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
        self.catalog_reads.iter().flat_map(|(&importer, reads)| {
            reads.iter().filter_map(move |(name, read)| {
                (read.answer == SourceAdmission::RequiresResolver).then_some(PendingProvider {
                    importer,
                    name,
                    reached_by_import: read.reached_by_import,
                })
            })
        })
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
        catalog.holds_reads(&self.catalog_reads)
            && self.sources.iter().all(|(id, generation)| {
                catalog
                    .modules
                    .get(id)
                    .is_some_and(|module| generation.same_policy(module))
            })
    }
}

/// An equal typed transfer is reusable only if each embedded ID still names
/// the same source position or spelling. Layout changes require an explicit
/// coordinate correspondence and are refused by this equality cutoff.
fn same_coordinates(prior: &ProgramSource, current: &ProgramSource) -> bool {
    let old_tree = prior.tree();
    let new_tree = current.tree();
    if old_tree.len() != new_tree.len()
        || (0..old_tree.len()).any(|index| {
            let id = NodeId(u32::try_from(index).expect("a tree's node index fits NodeId"));
            old_tree.source_key(id) != new_tree.source_key(id)
        })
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
    #[cfg(test)]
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
    fn replay_settled(
        &mut self,
        prior: &Arc<SettledProgram>,
        catalog: &ProgramCatalog<'_, '_, '_>,
        evaluation: &mut OwnerEvaluationCache,
        prior_transfers: Option<&DemandTransfers>,
    ) -> Option<Arc<SettledProgram>> {
        let mut replacements = Vec::new();
        for (&id, generation) in &prior.sources {
            let module = catalog.modules[&id];
            if Arc::ptr_eq(&generation.source, module.source) {
                continue;
            }
            let before = generation.local.as_ref()?;
            let reached = prior.demand.modules.get(&id)?;
            if !same_coordinates(&generation.source, module.source) {
                return None;
            }
            let local = self.evaluate(module);
            if *before != local {
                return None;
            }
            for (owner, unit) in &reached.demanded {
                let scan = self
                    .demands
                    .scan(id, module, owner, evaluation, prior_transfers)
                    .ok()?;
                if unit.scan() != scan.as_ref() {
                    return None;
                }
            }
            replacements.push((id, Arc::new(SettledSource::capture(module, Some(local)))));
        }
        if replacements.is_empty() {
            return Some(Arc::clone(prior));
        }
        let mut sources = prior.sources.clone();
        sources.extend(replacements);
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
    pub fn settle_resident(
        &mut self,
        catalog: &ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
        evaluation: &mut OwnerEvaluationCache,
        prior_transfers: Option<&DemandTransfers>,
    ) -> Result<Arc<SettledProgram>, DemandError> {
        self.settled.enter(catalog);
        let mut entries = roots.to_vec();
        entries.sort_unstable();
        entries.dedup();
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
        #[cfg(test)]
        {
            self.settled.solves += 1;
        }
        let demand = self.solve_catalog_demands(
            catalog,
            &entries,
            Some(&mut catalog_reads),
            evaluation,
            prior_transfers,
        )?;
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
                let local = self
                    .modules
                    .get(module.name)
                    .map(|entry| entry.scans.clone());
                (id, Arc::new(SettledSource::capture(module, local)))
            })
            .collect();
        let answer = Arc::new(SettledProgram {
            demand: Arc::new(demand),
            sources,
            catalog_reads: Arc::new(catalog_reads),
        });
        self.settled.outputs.insert(entries, Arc::clone(&answer));
        Ok(answer)
    }
}
