//! Source-call demand at the operation boundary. Retain unresolved effects
//! alongside every may-origin: periodic re-evaluation of C3 publications
//! must never turn a normal-exit candidate into proof of an actual import.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Weak};

use super::ProgramSource;
use super::demand_flow::{Callable, CallableFlow, Use, Value};
use super::{
    CatalogModules, CatalogReads, ImportedCallContext, ModuleDiscovery, ModuleId,
    OwnerEvaluationCache, OwnerQuery, OwnerQueryError, ProgramInputError, ProgramModule,
    ProgramScanCache, ReachedProgram, UnitDiscovery,
};
use crate::SourceKey;
use crate::catalog_generated::DemandPhase;
use crate::closed_world::partitions::{ParameterClass, UNMATCHED_ARGUMENT};
use crate::closed_world::premise::CallbackWritable;
use crate::closed_world::scan::{Declaration, FunctionKind, UnitScan};
use crate::closed_world::transfer::{Selector, SourceCall, UnitPolicyInputs};

/// A deferred body in the owning source, including the spellings propagated
/// by its reached caller. An empty argument list denotes the ordinary scan.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DemandOwner {
    pub source: SourceKey,
    pub arguments: Vec<(usize, Box<str>)>,
}

/// One source fact whose activation still needs the general runtime/value
/// semantics. Source and consumer remain in this operation's catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OpenDemand {
    pub module: ModuleId,
    pub source: SourceKey,
    pub phase: DemandPhase,
    pub argument_count: Option<u32>,
    pub enclosing_owner: Option<SourceKey>,
    pub argument_call: Option<SourceKey>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DemandDiscovery {
    pub modules: BTreeMap<ModuleId, ModuleDiscovery>,
    pub read_callables: BTreeSet<(ModuleId, SourceKey)>,
    pub open_demands: BTreeSet<OpenDemand>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemandError {
    Catalog(ProgramInputError),
    Body(ModuleId, OwnerQueryError),
}

fn reached_units(module: &ModuleDiscovery) -> impl Iterator<Item = &UnitDiscovery> {
    std::iter::once(&module.initializer)
        .chain(module.owners.values())
        .chain(module.contextual_calls.values().map(|call| &call.unit))
        .chain(module.demanded.values())
}

fn parameters(declaration: &Declaration) -> Vec<SourceKey> {
    let mut slots = declaration.positional.clone();
    for (_, parameter) in &declaration.keywords {
        if !slots.contains(parameter) {
            slots.push(*parameter);
        }
    }
    slots
}

/// Bind explicit, direct operands with the declaration's own positional and
/// keyword tables. A packed, missing, multiply-bound or unknown actual has
/// no finite-string specialization. Generic activation remains available.
fn direct_operands(call: &SourceCall, declaration: &Declaration) -> Option<Vec<(usize, usize)>> {
    if call.arguments.is_empty() {
        return None;
    }
    let slots = parameters(declaration);
    let mut assigned = BTreeSet::new();
    let mut arguments = Vec::new();
    for (index, (selector, _, _)) in call.arguments.iter().enumerate() {
        let parameter = match selector {
            Some(Selector::Position(index)) => declaration.positional.get(*index),
            Some(Selector::Keyword(name)) => declaration
                .keywords
                .iter()
                .find(|(formal, _)| formal == name.as_ref())
                .map(|(_, parameter)| parameter),
            None => return None,
        }?;
        if !assigned.insert(*parameter) {
            return None;
        }
        let slot = slots
            .iter()
            .position(|p| p == parameter)
            .expect("a declared formal");
        arguments.push((slot, index));
    }
    if declaration
        .required
        .iter()
        .any(|formal| !assigned.contains(formal))
    {
        return None;
    }
    arguments.sort_unstable();
    Some(arguments)
}

#[derive(Default)]
struct SourceDemands {
    flow: CallableFlow,
    sites: Vec<(ModuleId, Arc<UnitScan>, usize)>,
    call_ids: HashMap<(ModuleId, *const UnitScan, usize), usize>,
    targets: BTreeSet<(usize, Callable)>,
    observed: HashSet<(ModuleId, *const UnitScan)>,
    read: BTreeSet<(ModuleId, SourceKey)>,
    open: BTreeSet<OpenDemand>,
    entered: BTreeSet<(ModuleId, SourceKey)>,
    waiting: HashMap<(ModuleId, SourceKey), BTreeSet<OpenDemand>>,
    partitions: HashMap<(ModuleId, SourceKey), Vec<ParameterClass>>,
    scheduled: BTreeSet<(ModuleId, DemandOwner)>,
    literal_inputs: BTreeSet<Box<str>>,
    sinks: BTreeSet<(ModuleId, SourceKey)>,
}

impl SourceDemands {
    fn observe(&mut self, module: ModuleId, scan: &Arc<UnitScan>) {
        if !self.observed.insert((module, Arc::as_ptr(scan))) {
            return;
        }
        if let Some(function) = &scan.function {
            self.enter(module, function.owner);
        }
        for decl in &scan.declarations {
            self.flow
                .publish(Value::Source(module, decl.owner), (module, decl.owner));
        }
        for (index, call) in scan.calls.iter().enumerate() {
            if scan.reached_call_sites.binary_search(&call.owner).is_err() {
                continue;
            }
            let site = self.sites.len();
            self.sites.push((module, Arc::clone(scan), index));
            self.call_ids
                .insert((module, Arc::as_ptr(scan), index), site);
            let selected = Value::Callee(site);
            self.flow.register(selected, Use::Invoke(site));
            for callee in &call.callees {
                self.flow
                    .register(Value::Source(module, *callee), Use::Forward(selected));
            }
        }
        for request in &scan.demands {
            let demand = OpenDemand {
                module,
                source: request.source,
                phase: request.phase,
                argument_count: request.argument_count,
                enclosing_owner: request.owner,
                argument_call: request.argument_call,
            };
            if let Some(owner) = request.owner
                && !self.entered.contains(&(module, owner))
            {
                self.waiting
                    .entry((module, owner))
                    .or_default()
                    .insert(demand);
            } else {
                self.activate(demand);
            }
        }
    }

    fn enter(&mut self, module: ModuleId, owner: SourceKey) {
        if self.entered.insert((module, owner))
            && let Some(deferred) = self.waiting.remove(&(module, owner))
        {
            for demand in deferred {
                self.activate(demand);
            }
        }
    }

    fn activate(&mut self, demand: OpenDemand) {
        self.open.insert(demand);
        if demand.argument_call.is_none() {
            self.flow.register(
                Value::Source(demand.module, demand.source),
                Use::Demand(demand),
            );
        }
    }

    fn call(
        &mut self,
        caller: ModuleId,
        module: ModuleId,
        declaration: &Declaration,
        site: &SourceCall,
    ) {
        if declaration.kind != FunctionKind::Sync {
            return;
        }
        self.scheduled.insert((
            module,
            DemandOwner {
                source: declaration.owner,
                arguments: Vec::new(),
            },
        ));
        let Some(operands) = direct_operands(site, declaration) else {
            return;
        };
        let formals = parameters(declaration);
        for &(slot, index) in &operands {
            let formal = Value::Source(module, formals[slot]);
            for source in &site.arguments[index].1 {
                self.flow
                    .register(Value::Source(caller, *source), Use::Forward(formal));
            }
        }
        if !self.sinks.contains(&(module, declaration.owner)) {
            return;
        }
        if let Some(frame) = site.frame
            && operands.iter().any(|(_, index)| {
                site.argument_strings
                    .get(*index)
                    .is_none_or(Option::is_none)
            })
        {
            self.sinks.insert((caller, frame));
        }
        let classes = self.partitions.get(&(module, declaration.owner));
        let arguments: Vec<_> = operands
            .into_iter()
            .filter_map(|(formal, actual)| {
                let value = site.argument_strings.get(actual)?.as_ref()?;
                let value = match classes
                    .and_then(|cs| cs.get(formal))
                    .and_then(Option::as_ref)
                {
                    Some(literals) if !literals.contains(value) => UNMATCHED_ARGUMENT.into(),
                    _ => value.clone(),
                };
                Some((formal, value))
            })
            .collect();
        if !arguments.is_empty() {
            if arguments
                .iter()
                .all(|(_, s)| s.as_ref() == UNMATCHED_ARGUMENT || self.literal_inputs.contains(s))
            {
                self.scheduled.insert((
                    module,
                    DemandOwner {
                        source: declaration.owner,
                        arguments,
                    },
                ));
            } else {
                // A contextual string constructed by arbitrary recursion can
                // grow without bound. Keep the precise open call for the
                // general solver instead of scheduling an unbounded sequence.
                self.open.insert(OpenDemand {
                    module: caller,
                    source: site.owner,
                    phase: DemandPhase::Call,
                    argument_count: None,
                    enclosing_owner: site.frame,
                    argument_call: None,
                });
            }
        }
    }

    fn collect(
        &mut self,
        graph: &BTreeMap<ModuleId, ModuleDiscovery>,
        inputs: &CatalogModules<'_, '_, '_>,
    ) {
        for (&id, module) in graph {
            let ordinary = std::iter::once(&module.initializer)
                .chain(module.owners.values())
                .chain(
                    module
                        .demanded
                        .iter()
                        .filter(|(owner, _)| owner.arguments.is_empty())
                        .map(|(_, unit)| unit),
                );
            for unit in ordinary {
                for (owner, classes) in &unit.scan.partitions {
                    self.partitions
                        .entry((id, *owner))
                        .or_insert_with(|| classes.clone());
                }
                self.literal_inputs.extend(
                    unit.scan
                        .calls
                        .iter()
                        .flat_map(|call| call.argument_strings.iter().flatten().cloned()),
                );
                if let Some(function) = &unit.scan.function
                    && unit
                        .scan
                        .sites
                        .iter()
                        .any(|site| site.request.is_none() && site.source.kind == "Call")
                {
                    self.sinks.insert((id, function.owner));
                }
            }
        }
        let declarations: HashMap<_, _> = graph
            .iter()
            .flat_map(|(&id, module)| {
                reached_units(module).flat_map(move |unit| {
                    unit.scan
                        .declarations
                        .iter()
                        .map(move |declaration| ((id, declaration.owner), declaration))
                })
            })
            .collect();
        for (&id, module) in graph {
            for unit in reached_units(module) {
                self.observe(id, &unit.scan);
            }
            for row in &module.imported_functions {
                let tree = inputs[&id].source.tree();
                let unit = match &row.context {
                    ImportedCallContext::Initializer => Some(&module.initializer),
                    ImportedCallContext::Owner(owner) => module
                        .owners
                        .iter()
                        .find(|(node, _)| tree.source_key(**node) == *owner)
                        .map(|(_, unit)| unit),
                    ImportedCallContext::Contextual { site, .. } => module
                        .contextual_calls
                        .iter()
                        .find(|(node, _)| tree.source_key(**node) == *site)
                        .map(|(_, activation)| &activation.unit),
                    ImportedCallContext::Demanded(owner) => module.demanded.get(owner),
                }
                .expect("the publication names its reached scan");
                for target in &row.functions {
                    for (index, call) in unit.scan.calls.iter().enumerate() {
                        if row.call_sites.contains(&call.owner)
                            && let Some(&site) =
                                self.call_ids.get(&(id, Arc::as_ptr(&unit.scan), index))
                        {
                            self.flow
                                .publish(Value::Callee(site), (target.module, target.declaration));
                        }
                    }
                }
            }
        }
        let mut effects = Vec::new();
        loop {
            self.flow.drain(&mut effects);
            if effects.is_empty() {
                break;
            }
            for ((module, source), usage) in effects.drain(..) {
                let Some(declaration) = declarations.get(&(module, source)) else {
                    continue;
                };
                match usage {
                    Use::Demand(demand) => match demand.phase {
                        DemandPhase::Read | DemandPhase::Factory => {
                            self.read.insert((module, source));
                        }
                        DemandPhase::Call if declaration.kind != FunctionKind::Sync => {}
                        DemandPhase::Call
                        | DemandPhase::Escape
                        | DemandPhase::Expose
                        | DemandPhase::Resume => {
                            self.scheduled.insert((
                                module,
                                DemandOwner {
                                    source,
                                    arguments: Vec::new(),
                                },
                            ));
                        }
                        _ => {}
                    },
                    Use::Invoke(site) => {
                        self.targets.insert((site, (module, source)));
                        let (caller, unit, index) = &self.sites[site];
                        let (caller, unit, index) = (*caller, Arc::clone(unit), *index);
                        self.call(caller, module, declaration, &unit.calls[index]);
                    }
                    Use::Forward(_) => unreachable!("forwarding belongs to the value queue"),
                }
            }
        }
        // Newly admitted import sinks can refine an already reached site.
        let sites: Vec<_> = self
            .targets
            .iter()
            .copied()
            .filter(|(_, target)| self.sinks.contains(target))
            .collect();
        for (site, (module, source)) in sites {
            let (caller, unit, index) = &self.sites[site];
            let (caller, unit, index) = (*caller, Arc::clone(unit), *index);
            self.call(
                caller,
                module,
                declarations[&(module, source)],
                &unit.calls[index],
            );
        }
    }
}

/// One source's latest observation. An entry may share this local answer with
/// a sibling output even when their root-reachable graphs differ. Source,
/// target, import context and the complete write premise qualify every reuse.
struct CachedDemandRows {
    source: Weak<ProgramSource>,
    context: Option<Box<str>>,
    is_package: bool,
    inputs: UnitPolicyInputs,
    callback: CallbackWritable,
    opaque: Option<Vec<SourceKey>>,
    rows: BTreeMap<DemandOwner, Arc<UnitScan>>,
}

#[derive(Default)]
pub(super) struct DemandScanCache {
    sources: HashMap<Box<str>, CachedDemandRows>,
    evaluation: OwnerEvaluationCache,
    #[cfg(test)]
    pub(super) evaluations: usize,
}

impl DemandScanCache {
    pub(super) fn scan(
        &mut self,
        module: &ProgramModule<'_, '_>,
        owner: &DemandOwner,
    ) -> Result<Arc<UnitScan>, OwnerQueryError> {
        let inputs = UnitPolicyInputs::from(module.policy);
        let valid = self.sources.get(module.name).is_some_and(|entry| {
            std::ptr::eq(entry.source.as_ptr(), Arc::as_ptr(module.source))
                && entry.inputs == inputs
                && &entry.callback == module.policy.callback
                && entry.context.as_deref() == module.context.module_name
                && entry.is_package == module.context.is_package
                && entry.opaque.as_deref() == module.opaque_activation_sources
        });
        if !valid {
            self.sources.insert(
                module.name.into(),
                CachedDemandRows {
                    source: Arc::downgrade(module.source),
                    context: module.context.module_name.map(Into::into),
                    is_package: module.context.is_package,
                    inputs,
                    callback: module.policy.callback.clone(),
                    opaque: module.opaque_activation_sources.map(<[SourceKey]>::to_vec),
                    rows: BTreeMap::new(),
                },
            );
        }
        let entry = self.sources.get_mut(module.name).expect("validated source");
        if let Some(row) = entry.rows.get(owner) {
            return Ok(Arc::clone(row));
        }
        let query = OwnerQuery {
            owner: owner.source,
            arguments: &owner.arguments,
            opaque_activation_sources: module.opaque_activation_sources,
        };
        let row = Arc::new(
            module
                .scan_owners_resident(&[query], &mut self.evaluation)?
                .pop()
                .expect("one scheduled body"),
        );
        entry.rows.insert(owner.clone(), Arc::clone(&row));
        #[cfg(test)]
        {
            self.evaluations += 1;
        }
        Ok(row)
    }
}

impl ProgramScanCache {
    /// Solve reached source calls without serializing local transfers. The
    /// caller owns actual source resolution and open runtime obligations.
    pub fn discover_demands(
        &mut self,
        modules: &[ProgramModule<'_, '_>],
        roots: &[ModuleId],
    ) -> Result<DemandDiscovery, DemandError> {
        let catalog = super::ProgramCatalog::new(modules).map_err(DemandError::Catalog)?;
        self.discover_catalog_demands(&catalog, roots)
    }

    pub fn discover_catalog_demands(
        &mut self,
        catalog: &super::ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
    ) -> Result<DemandDiscovery, DemandError> {
        self.solve_catalog_demands(catalog, roots, None)
    }

    pub(super) fn solve_catalog_demands(
        &mut self,
        catalog: &super::ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
        reads: Option<&mut CatalogReads>,
    ) -> Result<DemandDiscovery, DemandError> {
        let modules = &catalog.modules;
        let mut program =
            ReachedProgram::new(catalog, roots, reads).map_err(DemandError::Catalog)?;
        let mut demands = SourceDemands::default();
        let mut scanned = BTreeSet::new();
        loop {
            program.initialize(modules, &mut |module| self.evaluate(module));
            program.project(modules);
            loop {
                let previous_sinks = demands.sinks.len();
                demands.collect(&program.discovered, modules);
                if demands.sinks.len() == previous_sinks {
                    break;
                }
            }
            let next: Vec<_> = demands.scheduled.difference(&scanned).cloned().collect();
            if next.is_empty() {
                break;
            }
            for (id, owner) in next {
                scanned.insert((id, owner.clone()));
                let module = modules[&id];
                let scan = self
                    .demands
                    .scan(module, &owner)
                    .map_err(|err| DemandError::Body(id, err))?;
                let unit = program.admit(id, scan);
                program
                    .discovered
                    .get_mut(&id)
                    .expect("reached provider")
                    .demanded
                    .insert(owner, unit);
            }
        }
        self.demands.sources.retain(|name, cached| {
            catalog.names.get(name.as_ref()).is_some_and(|id| {
                std::ptr::eq(cached.source.as_ptr(), Arc::as_ptr(modules[id].source))
            })
        });
        self.modules.retain(|name, cached| {
            catalog.names.get(name.as_ref()).is_some_and(|id| {
                std::ptr::eq(
                    cached.observation.source.as_ptr(),
                    Arc::as_ptr(modules[id].source),
                )
            })
        });
        Ok(DemandDiscovery {
            modules: program.discovered,
            read_callables: demands.read,
            open_demands: demands.open,
        })
    }
}
