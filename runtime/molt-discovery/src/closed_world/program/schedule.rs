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
    CatalogReads, ModuleId, OwnedSourceIdentity, ProgramCatalog, ProgramInputError,
    ProgramLeafKind, ProgramModule, ProgramScanCache, SourceAdmission, SourceObservation,
    import_ancestors,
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
    schedule: OnceLock<LoweringSchedule>,
    ranks: BTreeMap<ModuleId, usize>,
    pub dependencies: BTreeMap<ModuleId, BTreeSet<ModuleId>>,
    pub open_imports: BTreeMap<ModuleId, Box<[LoweringImportObligation]>>,
    /// Provider names still awaiting admission in each importer's context.
    pub provider_queries: BTreeMap<ModuleId, BTreeSet<Box<str>>>,
    catalog_reads: CatalogReads,
}

impl LoweringPlan {
    /// Build components only when a consumer needs a schedule. Resolving
    /// pending providers does not visit the component graph.
    pub fn schedule(&self) -> &LoweringSchedule {
        self.schedule.get_or_init(|| {
            LoweringSchedule::from_dependencies(&self.dependencies, |module| self.ranks[&module])
        })
    }

    /// Validate just the provider reads. Reuse also requires the source
    /// revisions and lowering premises that produced this plan.
    pub fn catalog_reads_hold(&self, catalog: &ProgramCatalog<'_, '_, '_>) -> bool {
        catalog.holds_reads(&self.catalog_reads)
    }
}

struct CachedInventory {
    observation: SourceObservation,
    answer: Arc<LoweringImportInventory>,
}

struct PlannedModule {
    identity: OwnedSourceIdentity,
    inventory: Arc<LoweringImportInventory>,
    discovered: BTreeSet<ModuleId>,
}

struct RetainedPlan {
    modules: BTreeMap<ModuleId, PlannedModule>,
    plan: Arc<LoweringPlan>,
}

#[derive(Default)]
pub(super) struct InventoryCache {
    answers: BTreeMap<ModuleId, CachedInventory>,
    completed: Option<Arc<RetainedPlan>>,
    pending: Option<Arc<RetainedPlan>>,
    #[cfg(test)]
    pub(super) evaluations: usize,
}

impl InventoryCache {
    fn answer(
        &mut self,
        id: ModuleId,
        module: &ProgramModule<'_, '_>,
    ) -> &Arc<LoweringImportInventory> {
        let retained = self.answers.entry(id);
        let entry = match retained {
            std::collections::btree_map::Entry::Occupied(prior)
                if prior.get().observation.holds(module) =>
            {
                return &prior.into_mut().answer;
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
        let answer = match &entry {
            std::collections::btree_map::Entry::Occupied(prior)
                if prior.get().answer.as_ref() == &answer =>
            {
                Arc::clone(&prior.get().answer)
            }
            _ => Arc::new(answer),
        };
        let current = entry.insert_entry(CachedInventory {
            observation: SourceObservation::new(module, reads.finish()),
            answer,
        });
        &current.into_mut().answer
    }
}

impl ProgramScanCache {
    /// Plan lowering from admitted source revisions. Execution discovery
    /// still owns which modules must be admitted to the catalog: `selected`
    /// maps each one to the admitted providers its reached units import.
    /// Those include contextual imports (`import_module(f"pkg.{key}")` under
    /// a proven `key`) that the lexical inventory cannot name, so a provider
    /// reached only that way is still a dependency and a dispatch root.
    pub fn plan_lowering(
        &mut self,
        catalog: &ProgramCatalog<'_, '_, '_>,
        selected: &BTreeMap<ModuleId, BTreeSet<ModuleId>>,
    ) -> Result<Arc<LoweringPlan>, ProgramInputError> {
        let retained = [
            self.lowering.pending.clone(),
            self.lowering.completed.clone(),
        ];
        for prior in retained.into_iter().flatten() {
            if prior.modules.len() == selected.len()
                && prior.modules.iter().all(|(id, planned)| {
                    selected.get(id) == Some(&planned.discovered)
                        && catalog
                            .modules
                            .get(id)
                            .is_some_and(|module| planned.identity.borrowed() == module.identity)
                })
                && prior.plan.catalog_reads_hold(catalog)
                && prior.modules.iter().all(|(&id, planned)| {
                    let answer = self.lowering.answer(id, catalog.modules[&id]);
                    Arc::ptr_eq(&planned.inventory, answer)
                        || planned.inventory.as_ref() == answer.as_ref()
                })
            {
                return Ok(Arc::clone(&prior.plan));
            }
        }
        let mut ordered = selected
            .keys()
            .map(|&id| {
                catalog
                    .modules
                    .get(&id)
                    .map(|module| (id, *module))
                    .ok_or(ProgramInputError::InvalidModuleSlot(id))
            })
            .collect::<Result<Vec<_>, _>>()?;
        ordered.sort_unstable_by_key(|(_, module)| module.identity);

        let mut dependencies = BTreeMap::new();
        let mut open_imports = BTreeMap::new();
        let mut provider_queries = BTreeMap::new();
        let mut catalog_reads = BTreeMap::new();
        let mut lookup = catalog.lookup(Some(&mut catalog_reads));
        let ranks: BTreeMap<_, _> = ordered
            .iter()
            .enumerate()
            .map(|(rank, (module, _))| (*module, rank))
            .collect();
        self.lowering
            .answers
            .retain(|id, _| selected.contains_key(id));
        for (id, module) in ordered {
            let inventory = self.lowering.answer(id, module);
            let mut providers = BTreeSet::new();
            let mut unresolved = BTreeSet::new();
            for candidate in &inventory.providers {
                for name in import_ancestors(candidate).chain(std::iter::once(candidate.as_str())) {
                    if name == "molt"
                        && module
                            .identity
                            .module()
                            .is_some_and(|module| module.starts_with("molt."))
                    {
                        continue;
                    }
                    let direct = lookup.resolve(id, name);
                    if lookup.require_provider_read
                        && matches!(
                            direct,
                            SourceAdmission::Leaf(_, ProgramLeafKind::RefusedSource)
                        )
                    {
                        providers.extend(direct.dependency());
                        // The parent's diagnostic is part of this plan. A
                        // repaired parent invalidates the read and allows its
                        // children to enter a subsequent plan.
                        break;
                    }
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
            }
            providers.extend(selected[&id].iter().copied().filter(|dep| *dep != id));
            dependencies.insert(id, providers);
            if !unresolved.is_empty() {
                provider_queries.insert(id, unresolved);
            }
            if !inventory.obligations.is_empty() {
                open_imports.insert(id, inventory.obligations.clone());
            }
        }
        let plan = Arc::new(LoweringPlan {
            schedule: OnceLock::new(),
            ranks,
            dependencies,
            open_imports,
            provider_queries,
            catalog_reads,
        });
        // A plan owns the answers that produced it. The per-module observations
        // can advance while a successor resolves its providers.
        let modules = selected
            .iter()
            .map(|(&id, discovered)| {
                (
                    id,
                    PlannedModule {
                        identity: catalog.modules[&id].identity.to_owned(),
                        inventory: Arc::clone(&self.lowering.answers[&id].answer),
                        discovered: discovered.clone(),
                    },
                )
            })
            .collect();
        let retained = Some(Arc::new(RetainedPlan {
            modules,
            plan: Arc::clone(&plan),
        }));
        if plan.provider_queries.is_empty() {
            self.lowering.completed = retained;
            self.lowering.pending = None;
        } else {
            self.lowering.pending = retained;
        }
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
