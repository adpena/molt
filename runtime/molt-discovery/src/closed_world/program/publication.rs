//! A program-level projection of possible function origins from module
//! initializer exits. The import closure supplies source candidates. A
//! from-import still needs proof of the module and namespace it observes.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use petgraph::algo::kosaraju_scc;
use petgraph::graph::{DiGraph, NodeIndex};

use super::{
    CatalogLookup, ModuleDiscovery, ModuleId, ProgramModule, SourceAdmission, UnitDiscovery,
};
use crate::catalog_generated::{PythonIdentity, UNBOUND_IDENTITY};
use crate::closed_world::cfg::NameId;
use crate::closed_world::incidences::Incidences;
use crate::closed_world::scan::{SourceBinding, UnitScan};
use crate::closed_world::scope::{ScopeId, Storage};
use crate::closed_world::transfer::ModuleEvaluation;
use crate::tree::SourceKey;

/// A function declaration, identified in its own module's source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PublishedFunction {
    pub module: ModuleId,
    pub declaration: SourceKey,
}

/// A condition the normal-exit projection cannot discharge for an import
/// read. Several conditions can apply to one binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicationObligation {
    /// Resolve the actual import provider and the value selected by the read.
    ImportResolution,
    /// The read can see an earlier initializer state. The source closure
    /// does not establish an execution order or successful initialization.
    InitializationOrder,
    /// The initializer's admitted edge to this provider lies on a cycle.
    /// Other cycles can pass through requests that still need resolution.
    ImportCycle,
    /// No normal exit of the admitted provider's initializer was reachable.
    NoNormalInitializerExit,
    /// The member is absent or possibly unbound in the normal-exit SSA.
    MemberMayBeAbsentAtExit,
    /// The supplied write premise permits external or deferred mutation,
    /// or the provider's write premise is unavailable.
    NamespaceWrites,
    /// The provider's initializer can write the member via a star import.
    StarImportWrite,
    /// PEP 562 can supply a value when the actual read finds no attribute.
    ModuleGetattr,
    /// A candidate flows through another from-import. Resolving that
    /// intermediate read requires its own provider, timing and writer facts.
    ReexportBinding { module: ModuleId, alias: SourceKey },
}

/// Where an observed call executes in the importing module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportedCallContext {
    Initializer,
    Owner(SourceKey),
    Contextual { site: SourceKey, owner: SourceKey },
    Demanded(super::DemandOwner),
}

/// Possible function origins for a from-import binding used by one or more
/// reached calls. An empty candidate list leaves the read unresolved.
///
/// A candidate names provenance carried by the normal-exit bindings of an
/// admitted source initializer. A from-import captures a value at its own
/// read, and a call can have callee origins outside this binding. Every row
/// retains the obligations of converting this relation to call proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedFunctionPublication {
    /// The alias and call sites belong to the importing module.
    pub binding: SourceKey,
    pub context: ImportedCallContext,
    pub call_sites: Vec<SourceKey>,
    pub provider: SourceAdmission,
    pub functions: Vec<PublishedFunction>,
    pub unresolved: Vec<PublicationObligation>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum InitializerPublication {
    NoNormalExit,
    Normal {
        /// Indexed by the provider's own NameId.
        names: Vec<Option<ExitBinding>>,
        has_star_import: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ExitBinding {
    declarations: Vec<SourceKey>,
    reexports: Vec<FromImport>,
    may_be_absent: bool,
    star_clean: bool,
}

/// Index of a from-import in this module initializer's scanned bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FromImport(usize);

/// Project module storage from the transfer's solved normal-exit SSA. The
/// callable declaration supplies shape; reaching value provenance supplies
/// identity. A same-spelled declaration alone cannot publish a function.
pub(super) fn normal_exit(
    module: &ProgramModule<'_, '_>,
    evaluation: &ModuleEvaluation<'_>,
    scan: &UnitScan,
) -> InitializerPublication {
    let flow = scan.initializer_flow.as_ref().expect("an initializer scan");
    if !flow.normal_exit {
        return InitializerPublication::NoNormalExit;
    }
    let ssa = module.source.table().graphs[ScopeId::MODULE.index()].ssa();
    let aliases: HashMap<_, _> = scan
        .bindings
        .iter()
        .enumerate()
        .filter(|(_, binding)| {
            binding
                .member
                .as_deref()
                .is_some_and(|member| member != "*")
        })
        .map(|(index, binding)| (binding.alias, FromImport(index)))
        .collect();
    let mut names = Vec::with_capacity(module.source.table().names.len());
    names.resize_with(module.source.table().names.len(), || None);
    for &(var, value) in &ssa.exits {
        let var = ssa.var(var);
        if var.storage != Storage::Global {
            continue;
        }
        let value = evaluation.initializer_exit_value(value);
        let mut declarations = Vec::new();
        if value
            .identities
            .intersects(PythonIdentity::USER_FUNCTION.mask())
        {
            declarations.extend(value.origins.iter().copied().filter(|origin| {
                scan.declarations
                    .binary_search_by_key(origin, |declaration| declaration.owner)
                    .is_ok()
            }));
        }
        names[var.name.index()] = Some(ExitBinding {
            declarations,
            reexports: value
                .origins
                .iter()
                .filter_map(|origin| aliases.get(origin).copied())
                .collect(),
            may_be_absent: value.identities.is_empty()
                || value.identities.intersects(UNBOUND_IDENTITY),
            star_clean: value.star_clean,
        });
    }
    InitializerPublication::Normal {
        names,
        has_star_import: scan
            .bindings
            .iter()
            .any(|binding| binding.member.as_deref() == Some("*")),
    }
}

/// Join from-import callee provenance with the admitted provider's exit
/// values after source closure. The closure is neither widened nor used
/// to run any newly identified candidate body.
pub(super) fn project_calls(
    modules: &[ProgramModule<'_, '_>],
    catalog: &mut CatalogLookup<'_, '_>,
    publications: &[Option<Arc<InitializerPublication>>],
    discovered: &mut BTreeMap<ModuleId, ModuleDiscovery>,
) {
    let components = import_components(modules.len(), discovered);
    let mut requests = VecDeque::new();
    for (&importer, module) in discovered.iter_mut() {
        module.imported_functions.clear();
        let tree = modules[importer.0].source.tree();
        let initializer = &module.initializer;
        let initializer_bindings = from_import_bindings(initializer);
        let initializer_direct: HashSet<_> = admitted_providers(initializer).collect();
        let units =
            std::iter::once((ImportedCallContext::Initializer, initializer))
                .chain(module.owners.iter().map(|(&owner, unit)| {
                    (ImportedCallContext::Owner(tree.source_key(owner)), unit)
                }))
                .chain(module.contextual_calls.iter().map(|(&site, activation)| {
                    (
                        ImportedCallContext::Contextual {
                            site: tree.source_key(site),
                            owner: tree.source_key(activation.definition),
                        },
                        &activation.unit,
                    )
                }))
                .chain(
                    module
                        .demanded
                        .iter()
                        .map(|(owner, unit)| (ImportedCallContext::Demanded(owner.clone()), unit)),
                );
        for (context, unit) in units {
            if unit.scan().reached_call_sites.is_empty() {
                continue;
            }
            let owner_bindings = if context == ImportedCallContext::Initializer {
                HashMap::new()
            } else {
                from_import_bindings(unit)
            };
            let sites = calls_by_alias(unit, &owner_bindings, &initializer_bindings);
            if sites.is_empty() {
                continue;
            }
            let owner_direct: HashSet<_> = if owner_bindings.is_empty() {
                HashSet::new()
            } else {
                admitted_providers(unit).collect()
            };
            for (alias, call_sites) in sites {
                let (binding, direct) = if let Some(binding) = owner_bindings.get(&alias) {
                    (binding, &owner_direct)
                } else {
                    (&initializer_bindings[&alias], &initializer_direct)
                };
                let member = binding.member.as_deref().expect("from-import member");
                for base in &binding.bases {
                    let mut row = ImportedFunctionPublication {
                        binding: binding.alias,
                        context: context.clone(),
                        call_sites: call_sites.clone(),
                        provider: SourceAdmission::RequiresResolver,
                        functions: Vec::new(),
                        unresolved: vec![
                            PublicationObligation::ImportResolution,
                            PublicationObligation::InitializationOrder,
                            PublicationObligation::ModuleGetattr,
                        ],
                    };
                    if let Some(provider) = catalog.resolve(base)
                        && let Some(publication) = &publications[provider.0]
                    {
                        let member_name = qualify_provider(
                            &mut row,
                            provider,
                            &modules[provider.0],
                            publication,
                            member,
                            direct.contains(&provider)
                                && components[importer.0] == components[provider.0],
                        );
                        if let Some(name) = member_name {
                            requests.push_back((
                                Member {
                                    module: provider,
                                    name,
                                },
                                CallBinding {
                                    importer,
                                    index: module.imported_functions.len(),
                                },
                            ));
                        }
                    } else {
                        row.unresolved.push(PublicationObligation::NamespaceWrites);
                    }
                    module.imported_functions.push(row);
                }
            }
        }
    }
    propagate_origins(modules, catalog, publications, discovered, requests);
}

/// A binding is addressed in its provider's own interner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Member {
    module: ModuleId,
    name: NameId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CallBinding {
    importer: ModuleId,
    index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Origin {
    Function(SourceKey),
    Reexport(SourceKey),
    Provider(Member),
}

fn propagate_origins(
    modules: &[ProgramModule<'_, '_>],
    catalog: &mut CatalogLookup<'_, '_>,
    publications: &[Option<Arc<InitializerPublication>>],
    discovered: &mut BTreeMap<ModuleId, ModuleDiscovery>,
    mut requests: VecDeque<(Member, CallBinding)>,
) {
    // An unresolved intermediate read stays visible even when its possible
    // source lies outside the catalog or a cycle never reaches a declaration.
    let mut incidences: HashMap<Member, Incidences<Origin, CallBinding>> = HashMap::new();
    while let Some((member, consumer)) = requests.pop_front() {
        let row = incidences.entry(member).or_insert_with(|| {
            let mut row = Incidences::default();
            if let Some(InitializerPublication::Normal { names, .. }) =
                publications[member.module.0].as_deref()
                && let Some(binding) = &names[member.name.index()]
            {
                for &declaration in &binding.declarations {
                    row.publish(Origin::Function(declaration));
                }
                // Resolve the admitted source coordinates only when a call
                // actually demands this exit. Every intermediate alias keeps
                // its own unresolved read obligation.
                let bindings = &discovered[&member.module].initializer.scan().bindings;
                for &FromImport(index) in &binding.reexports {
                    let alias = &bindings[index];
                    row.publish(Origin::Reexport(alias.alias));
                    let name: Box<str> =
                        alias.member.as_deref().expect("from-import member").into();
                    for base in &alias.bases {
                        if let Some(provider) = catalog.resolve(base)
                            && let Some(name) = modules[provider.0].source.table().names.find(&name)
                        {
                            row.publish(Origin::Provider(Member {
                                module: provider,
                                name,
                            }));
                        }
                    }
                }
            }
            row
        });
        if row.demand(consumer) {
            row.drain(|origin, consumer| {
                let projection = &mut discovered
                    .get_mut(&consumer.importer)
                    .expect("reached importer")
                    .imported_functions[consumer.index];
                match *origin {
                    Origin::Function(declaration) => {
                        projection.functions.push(PublishedFunction {
                            module: member.module,
                            declaration,
                        });
                    }
                    Origin::Reexport(alias) => {
                        let obligation = PublicationObligation::ReexportBinding {
                            module: member.module,
                            alias,
                        };
                        if !projection.unresolved.contains(&obligation) {
                            projection.unresolved.push(obligation);
                        }
                    }
                    Origin::Provider(target) => requests.push_back((target, *consumer)),
                }
            });
        }
    }
    for module in discovered.values_mut() {
        for row in &mut module.imported_functions {
            row.functions.sort_unstable();
            row.functions.dedup();
        }
    }
}

fn from_import_bindings(unit: &UnitDiscovery) -> HashMap<SourceKey, &SourceBinding> {
    unit.scan()
        .bindings
        .iter()
        .filter(|binding| {
            binding
                .member
                .as_deref()
                .is_some_and(|member| member != "*")
        })
        .map(|binding| (binding.alias, binding))
        .collect()
}

/// SourceCall owns the selected callee origins. A lexical site becomes
/// a caller in this relation only when its particular unit reached it.
fn calls_by_alias(
    unit: &UnitDiscovery,
    owner_bindings: &HashMap<SourceKey, &SourceBinding>,
    initializer_bindings: &HashMap<SourceKey, &SourceBinding>,
) -> BTreeMap<SourceKey, Vec<SourceKey>> {
    let scan = unit.scan();
    let mut sites = BTreeMap::<_, Vec<_>>::new();
    if owner_bindings.is_empty() && initializer_bindings.is_empty() {
        return sites;
    }
    for call in &scan.calls {
        if scan.reached_call_sites.binary_search(&call.owner).is_ok() {
            for &callee in &call.callees {
                if owner_bindings.contains_key(&callee)
                    || initializer_bindings.contains_key(&callee)
                {
                    sites.entry(callee).or_default().push(call.owner);
                }
            }
        }
    }
    sites
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ImportComponentId(usize);

/// Strong components of the admitted candidate graph, indexed by ModuleId.
/// Both kinds of activated owner contribute edges reached during initialization.
fn import_components(
    module_count: usize,
    discovered: &BTreeMap<ModuleId, ModuleDiscovery>,
) -> Vec<ImportComponentId> {
    let mut graph = DiGraph::<(), ()>::with_capacity(module_count, 0);
    for _ in 0..module_count {
        graph.add_node(());
    }
    for (&importer, module) in discovered {
        let units = std::iter::once(&module.initializer)
            .chain(module.owners.values())
            .chain(module.contextual_calls.values().map(|call| &call.unit))
            .chain(module.demanded.values());
        for provider in units.flat_map(admitted_providers) {
            graph.add_edge(NodeIndex::new(importer.0), NodeIndex::new(provider.0), ());
        }
    }
    let mut components = vec![ImportComponentId(0); module_count];
    for (index, members) in kosaraju_scc(&graph).into_iter().enumerate() {
        for member in members {
            components[member.index()] = ImportComponentId(index);
        }
    }
    components
}

fn admitted_providers(unit: &UnitDiscovery) -> impl Iterator<Item = ModuleId> + '_ {
    unit.candidates()
        .filter_map(|(_, admission)| match admission {
            SourceAdmission::Admitted(provider) => Some(provider),
            SourceAdmission::RequiresResolver => None,
        })
}

fn qualify_provider(
    row: &mut ImportedFunctionPublication,
    provider: ModuleId,
    module: &ProgramModule<'_, '_>,
    publication: &InitializerPublication,
    member: &str,
    cyclic: bool,
) -> Option<NameId> {
    row.provider = SourceAdmission::Admitted(provider);
    if cyclic {
        row.unresolved.push(PublicationObligation::ImportCycle);
    }
    // A source binding crosses module-local interners here. The remaining
    // lookup and write-premise queries use the provider's typed NameId.
    let name = module.source.table().names.find(member);
    if module.policy.callback.admits_provider_member(name, member) {
        row.unresolved.push(PublicationObligation::NamespaceWrites);
    }
    let InitializerPublication::Normal {
        names,
        has_star_import,
    } = publication
    else {
        row.unresolved
            .push(PublicationObligation::NoNormalInitializerExit);
        return None;
    };
    let binding = name.and_then(|name| names[name.index()].as_ref());
    if binding.is_none_or(|binding| binding.may_be_absent) {
        row.unresolved
            .push(PublicationObligation::MemberMayBeAbsentAtExit);
    }
    if binding.map_or(*has_star_import, |binding| !binding.star_clean) {
        row.unresolved.push(PublicationObligation::StarImportWrite);
    }
    name
}

#[cfg(test)]
mod tests;
