//! Scheduling and premise closures for admitted lowering dependencies.
//!
//! A module cycle is one scheduling unit and has one shared transitive
//! premise closure. Known providers outside the lowering set can supply facts
//! but cannot acquire a lowering job.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use petgraph::algo::kosaraju_scc;
use petgraph::graphmap::DiGraphMap;

use super::{
    CatalogLookup, CatalogReads, ModuleId, ProgramCatalog, ProgramInputError, ProgramModule,
    ProgramScanCache, SourceAdmission, SourceObservation,
};
use crate::closed_world::premise::PolicyReadLog;
use crate::closed_world::scan::{LoweringImportInventory, LoweringImportObligation};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ComponentId(usize);

struct Component {
    members: Box<[ModuleId]>,
    dependencies: BTreeSet<ComponentId>,
    external: BTreeSet<ModuleId>,
    closure: OnceLock<Box<[ModuleId]>>,
}

pub enum LoweringStage {
    Independent(Box<[ModuleId]>),
    Cycle(Box<[ModuleId]>),
}

pub struct LoweringSchedule {
    component_of: BTreeMap<ModuleId, ComponentId>,
    components: Vec<Component>,
    stages: Vec<LoweringStage>,
}

impl LoweringSchedule {
    /// Edges run from a lowering unit to a provider. IDs must belong to the
    /// admitted catalog; keys name the units selected for this build.
    fn from_dependencies(
        dependencies: &BTreeMap<ModuleId, BTreeSet<ModuleId>>,
        stable_rank: impl Fn(ModuleId) -> usize,
    ) -> Self {
        let mut graph = DiGraphMap::<ModuleId, ()>::with_capacity(dependencies.len(), 0);
        for &module in dependencies.keys() {
            graph.add_node(module);
        }
        for (&module, providers) in dependencies {
            for &provider in providers {
                if dependencies.contains_key(&provider) {
                    graph.add_edge(module, provider, ());
                }
            }
        }

        let mut components = Vec::new();
        let mut component_of = BTreeMap::new();
        for mut members in kosaraju_scc(&graph) {
            members.sort_unstable_by_key(|&module| stable_rank(module));
            let id = ComponentId(components.len());
            component_of.extend(members.iter().map(|&module| (module, id)));
            components.push(Component {
                members: members.into_boxed_slice(),
                dependencies: BTreeSet::new(),
                external: BTreeSet::new(),
                closure: OnceLock::new(),
            });
        }
        for (&module, providers) in dependencies {
            let id = component_of[&module];
            let component = &mut components[id.0];
            for &provider in providers {
                match component_of.get(&provider) {
                    Some(&dependency) if dependency != id => {
                        component.dependencies.insert(dependency);
                    }
                    None => {
                        component.external.insert(provider);
                    }
                    Some(_) => {}
                }
            }
        }

        // Kosaraju supplies components in reverse topological order. Every
        // provider component therefore already has a rank when a dependent
        // is visited.
        let mut ranks = Vec::with_capacity(components.len());
        let mut waves: BTreeMap<usize, Vec<&Component>> = BTreeMap::new();
        for component in &components {
            let rank = component
                .dependencies
                .iter()
                .map(|provider| ranks[provider.0] + 1)
                .max()
                .unwrap_or(0);
            ranks.push(rank);
            waves.entry(rank).or_default().push(component);
        }

        let mut stages = Vec::new();
        for mut wave in waves.into_values() {
            wave.sort_unstable_by_key(|component| stable_rank(component.members[0]));
            let mut independent = Vec::new();
            for component in wave {
                match component.members.as_ref() {
                    &[module] => independent.push(module),
                    _ => stages.push(LoweringStage::Cycle(component.members.clone())),
                }
            }
            if !independent.is_empty() {
                stages.push(LoweringStage::Independent(independent.into_boxed_slice()));
            }
        }
        Self {
            component_of,
            components,
            stages,
        }
    }

    pub fn stages(&self) -> &[LoweringStage] {
        &self.stages
    }

    /// Materialize a premise closure only when that component needs it. A
    /// query can use already answered provider closures without traversing
    /// their edges a second time.
    pub fn closure(&self, module: ModuleId) -> Option<&[ModuleId]> {
        let &root = self.component_of.get(&module)?;
        Some(self.components[root.0].closure.get_or_init(|| {
            let mut reached = BTreeSet::new();
            let mut visited = BTreeSet::new();
            let mut pending = vec![root];
            while let Some(id) = pending.pop() {
                if !visited.insert(id) {
                    continue;
                }
                let component = &self.components[id.0];
                if let Some(providers) = component.closure.get() {
                    reached.extend(providers.iter().copied());
                } else {
                    reached.extend(component.members.iter().copied());
                    reached.extend(component.external.iter().copied());
                    pending.extend(component.dependencies.iter().copied());
                }
            }
            reached.into_iter().collect()
        }))
    }
}

/// The schedule and the source sites that still need admitted runtime
/// import custody. Catalog reads include both present and missing providers.
pub struct LoweringPlan {
    pub schedule: LoweringSchedule,
    pub dependencies: BTreeMap<ModuleId, BTreeSet<ModuleId>>,
    pub open_imports: BTreeMap<ModuleId, Box<[LoweringImportObligation]>>,
    /// Provider names still awaiting admission in each importer's context.
    pub provider_queries: BTreeMap<ModuleId, BTreeSet<Box<str>>>,
    catalog_reads: CatalogReads,
}

impl LoweringPlan {
    /// Validate just the provider reads. Reuse also requires the source
    /// revisions and lowering premises that produced this plan.
    pub fn catalog_reads_hold(&self, catalog: &ProgramCatalog<'_, '_, '_>) -> bool {
        catalog.holds_reads(&self.catalog_reads)
    }
}

struct CachedInventory {
    observation: SourceObservation,
    answer: LoweringImportInventory,
}

struct RetainedPlan {
    modules: BTreeMap<ModuleId, Box<str>>,
    plan: Arc<LoweringPlan>,
}

#[derive(Default)]
pub(super) struct InventoryCache {
    answers: BTreeMap<ModuleId, CachedInventory>,
    retained: Option<RetainedPlan>,
    #[cfg(test)]
    pub(super) evaluations: usize,
}

impl InventoryCache {
    fn answer(
        &mut self,
        id: ModuleId,
        module: &ProgramModule<'_, '_>,
    ) -> (&LoweringImportInventory, bool) {
        let retained = self.answers.entry(id);
        let entry = match retained {
            std::collections::btree_map::Entry::Occupied(prior)
                if prior.get().observation.holds(module) =>
            {
                return (&prior.into_mut().answer, true);
            }
            entry => entry,
        };
        #[cfg(test)]
        {
            self.evaluations += 1;
        }
        let reads = PolicyReadLog::default();
        let answer =
            module
                .source
                .lowering_import_inventory(&module.context, module.policy, &reads);
        let same = matches!(&entry, std::collections::btree_map::Entry::Occupied(prior)
            if prior.get().answer == answer);
        let current = entry.insert_entry(CachedInventory {
            observation: SourceObservation::new(module, reads.finish()),
            answer,
        });
        (&current.into_mut().answer, same)
    }
}

impl ProgramScanCache {
    /// Plan lowering from admitted source revisions. Execution discovery
    /// still owns which modules must be admitted to the catalog.
    pub fn plan_lowering(
        &mut self,
        catalog: &ProgramCatalog<'_, '_, '_>,
        selected: &BTreeSet<ModuleId>,
    ) -> Result<Arc<LoweringPlan>, ProgramInputError> {
        let retained = if let Some(prior) = &self.lowering.retained
            && prior.modules.len() == selected.len()
            && selected.iter().all(|id| {
                catalog.modules.get(id).is_some_and(|module| {
                    prior
                        .modules
                        .get(id)
                        .is_some_and(|name| name.as_ref() == module.name)
                })
            })
            && prior.plan.catalog_reads_hold(catalog)
        {
            Some(Arc::clone(&prior.plan))
        } else {
            None
        };
        if let Some(plan) = retained
            && selected
                .iter()
                .all(|&id| self.lowering.answer(id, catalog.modules[&id]).1)
        {
            return Ok(plan);
        }
        let mut ordered = selected
            .iter()
            .map(|&id| {
                catalog
                    .modules
                    .get(&id)
                    .map(|module| (id, *module))
                    .ok_or(ProgramInputError::InvalidModuleSlot(id))
            })
            .collect::<Result<Vec<_>, _>>()?;
        ordered.sort_unstable_by_key(|(_, module)| module.name);

        let mut dependencies = BTreeMap::new();
        let mut open_imports = BTreeMap::new();
        let mut provider_queries = BTreeMap::new();
        let mut catalog_reads = BTreeMap::new();
        let mut lookup = CatalogLookup {
            names: &catalog.names,
            leaf_names: &catalog.leaf_names,
            providers: &catalog.providers,
            reads: Some(&mut catalog_reads),
        };
        let ranks: BTreeMap<_, _> = ordered
            .iter()
            .enumerate()
            .map(|(rank, (module, _))| (*module, rank))
            .collect();
        let modules = ordered
            .iter()
            .map(|(id, module)| (*id, module.name.into()))
            .collect();
        self.lowering.answers.retain(|id, _| selected.contains(id));
        for (id, module) in ordered {
            let (inventory, _) = self.lowering.answer(id, module);
            let prefixes = inventory.providers.iter().flat_map(|name| {
                name.match_indices('.')
                    .map(|(index, _)| &name[..index])
                    .chain(std::iter::once(name.as_str()))
            });
            let mut providers = BTreeSet::new();
            let mut unresolved = BTreeSet::new();
            for name in prefixes {
                if name == "molt" && module.name.starts_with("molt.") {
                    continue;
                }
                let direct = lookup.resolve(id, name);
                let alias = name
                    .strip_prefix("molt.stdlib.")
                    .map(|name| lookup.resolve(id, name));
                if direct == SourceAdmission::RequiresResolver
                    && alias.is_none_or(|answer| answer == SourceAdmission::RequiresResolver)
                {
                    unresolved.insert(name.into());
                }
                providers.extend(
                    std::iter::once(direct)
                        .chain(alias)
                        .filter_map(SourceAdmission::dependency)
                        .filter(|dep| *dep != id),
                );
            }
            dependencies.insert(id, providers);
            if !unresolved.is_empty() {
                provider_queries.insert(id, unresolved);
            }
            if !inventory.obligations.is_empty() {
                open_imports.insert(id, inventory.obligations.clone());
            }
        }
        let plan = Arc::new(LoweringPlan {
            schedule: LoweringSchedule::from_dependencies(&dependencies, |module| ranks[&module]),
            dependencies,
            open_imports,
            provider_queries,
            catalog_reads,
        });
        self.lowering.retained = Some(RetainedPlan {
            modules,
            plan: Arc::clone(&plan),
        });
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_share_one_closure_and_external_providers_never_get_jobs() {
        let [a, b, provider, independent, external] = [0, 1, 2, 3, 4].map(ModuleId);
        let schedule = LoweringSchedule::from_dependencies(
            &BTreeMap::from([
                (a, BTreeSet::from([b, provider])),
                (b, BTreeSet::from([a, external])),
                (provider, BTreeSet::new()),
                (independent, BTreeSet::new()),
            ]),
            |module| module.0,
        );
        let [
            LoweringStage::Independent(ready),
            LoweringStage::Cycle(cycle),
        ] = schedule.stages()
        else {
            panic!("the independent modules must be ready before the cycle");
        };
        assert_eq!(ready.as_ref(), [provider, independent]);
        assert_eq!(cycle.as_ref(), [a, b]);
        assert!(
            schedule
                .components
                .iter()
                .all(|group| group.closure.get().is_none())
        );
        let closure = schedule.closure(b).unwrap();
        assert_eq!(closure, [a, b, provider, external]);
        assert!(std::ptr::eq(schedule.closure(a).unwrap(), closure));
        assert_eq!(schedule.closure(provider).unwrap(), [provider]);
        assert_eq!(schedule.closure(independent).unwrap(), [independent]);
        assert!(schedule.closure(external).is_none());
    }
}
