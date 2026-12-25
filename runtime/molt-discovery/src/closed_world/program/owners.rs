//! Deferred source scans keyed by the source revision's own CPython positions.

use crate::SourceKind;
use std::collections::HashMap;

use std::sync::{Arc, OnceLock, Weak};

use super::{ModuleId, OwnedSourceIdentity, ProgramModule, ProgramSource, SourceIdentity};
use crate::TargetMinor;
use crate::closed_world::premise::{PolicyReadLog, PolicyReads};
use crate::closed_world::scan::{ScanUnit, UnitScan, scan_unit};
use crate::closed_world::scope::{ScopeKind, ScopeTree};
use crate::closed_world::transfer::{ModuleEvaluation, UnitPolicy};
use crate::closed_world::transfer::{SolvedModule, UnitPolicyInputs};
use crate::lexical::parameter_nodes;
use crate::tree::{Node, NodeId, SourceKey, Tree};

struct OwnerEntry {
    node: NodeId,
    transfer: OnceLock<Option<OwnerTransferKind>>,
}

pub(super) struct OwnerIndex(HashMap<SourceKey, Option<OwnerEntry>>);

impl OwnerIndex {
    pub(super) fn new(tree: &Tree, scopes: &ScopeTree) -> Self {
        let mut owners = HashMap::new();
        for scope in &scopes.scopes {
            if scope.kind == ScopeKind::Function
                || (scope.kind == ScopeKind::Comprehension
                    && matches!(tree.node(scope.node), Node::GeneratorExp { .. }))
            {
                // Ambiguous keys cannot establish a particular declaration.
                owners
                    .entry(tree.source_key(scope.node))
                    .and_modify(|node| *node = None)
                    .or_insert_with(|| {
                        Some(OwnerEntry {
                            node: scope.node,
                            transfer: OnceLock::new(),
                        })
                    });
            }
        }
        Self(owners)
    }
}

impl ProgramSource {
    /// Function and lambda declaration sites of this source revision.
    /// An ambiguous coordinate keeps its key but cannot authorize lowering.
    pub fn callable_owners(&self) -> Vec<(SourceKey, Option<NodeId>)> {
        let mut entries: Vec<_> = self
            .owner_index()
            .0
            .iter()
            .filter(|(key, _)| {
                matches!(
                    key.kind,
                    SourceKind::FunctionDef | SourceKind::AsyncFunctionDef | SourceKind::Lambda
                )
            })
            .map(|(&key, entry)| (key, entry.as_ref().map(|entry| entry.node)))
            .collect();
        entries.sort_unstable_by_key(|&(key, _)| key);
        entries
    }

    /// A coordinate uniquely names one executable deferred body in this revision.
    pub fn has_owner(&self, key: SourceKey) -> bool {
        self.owner_index().0.get(&key).is_some_and(Option::is_some)
    }

    pub fn transfer_kind(&self, key: SourceKey) -> Option<OwnerTransferKind> {
        let entry = self.owner_index().0.get(&key)?.as_ref()?;
        *entry
            .transfer
            .get_or_init(|| owner_transfer_kind(&self.tree, entry.node))
    }

    /// The normalized names, attributes and import aliases inspected by the
    /// static file-execution resolver in the complete source revision.
    pub fn references_any(&self, spellings: &[String]) -> bool {
        self.tree.nodes.iter().any(|node| {
            let name = match node {
                Node::Name { id, .. } | Node::Alias { name: id, .. } => {
                    id.rsplit('.').next().expect("split yields the name")
                }
                Node::Attribute { attr, .. } => attr,
                _ => return false,
            };
            spellings.iter().any(|spelling| spelling == name)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerTransferKind {
    CallFree,
    StraightLineCalls,
}

/// Match the same owner shape at syntax admission and deferred evaluation.
pub(crate) fn owner_transfer_kind(tree: &Tree, node: NodeId) -> Option<OwnerTransferKind> {
    let mut pending = vec![node];
    let mut has_call = false;
    let mut straight_line = true;
    while let Some(child) = pending.pop() {
        let current = tree.node(child);
        match current {
            Node::FunctionDef { type_params, .. } if child == node && type_params.is_empty() => {}
            Node::Lambda { .. } | Node::GeneratorExp { .. } if child == node => {}
            Node::Call { .. } => has_call = true,
            Node::Return { .. }
            | Node::Name { .. }
            | Node::Attribute { .. }
            | Node::Arguments { .. }
            | Node::Arg { .. }
            | Node::Keyword { .. }
            | Node::Constant { .. }
            | Node::Expr { .. }
            | Node::Tuple { .. }
            | Node::List { .. } => {}
            Node::FunctionDef { .. }
            | Node::Lambda { .. }
            | Node::GeneratorExp { .. }
            | Node::ClassDef { .. }
            | Node::TypeAlias { .. }
            | Node::TemplateStr { .. }
            | Node::Import { .. }
            | Node::ImportFrom { .. } => return None,
            _ => straight_line = false,
        }
        if has_call && !straight_line {
            return None;
        }
        current.for_each_child(|child| pending.push(child));
    }
    Some(if has_call {
        OwnerTransferKind::StraightLineCalls
    } else {
        OwnerTransferKind::CallFree
    })
}

/// One demand for the deferred body at `owner`, with its proved finite strings
/// in the declaration's parameter order. Each query carries the activation
/// visibility used by the scan projection.
pub struct OwnerQuery<'a> {
    pub owner: SourceKey,
    pub arguments: &'a [(usize, Box<str>)],
    pub opaque_activation_sources: Option<&'a [SourceKey]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerQueryError {
    TargetMismatch {
        source: TargetMinor,
        policy_minor: u8,
    },
    ContextualBasePolicy,
    UnknownOwner(SourceKey),
    UnsupportedOwner(SourceKey),
    AmbiguousOwner(SourceKey),
    NonFunctionArguments(SourceKey),
    InvalidArgumentSlot {
        owner: SourceKey,
        slot: usize,
    },
}

/// The observer cannot provide an answer or extend the lifetime of any tree.
pub enum SolveEvent<'a> {
    Initializer {
        source: SourceIdentity<&'a str>,
        context: usize,
    },
    Demand {
        catalog: u64,
        work: DemandWork,
    },
}

/// Cumulative work of the operation when a demand wave settles. Clocks are
/// disjoint: owner evaluation excludes the initializer solves it starts.
#[derive(Clone, Copy, Debug, Default)]
pub struct DemandWork {
    /// Modules in the settled fixpoint (not cumulative).
    pub reached: usize,
    pub solves: usize,
    pub rounds: usize,
    pub unit_visits: usize,
    pub propagation_us: u64,
    pub local_us: u64,
    pub initializer_us: u64,
    pub owner_us: u64,
    pub owner_evaluations: usize,
    pub contextual_evaluations: usize,
    pub carry_us: u64,
    pub capture_us: u64,
    pub finish_us: u64,
    pub profile_us: u64,
}

type Observer = dyn Fn(SolveEvent<'_>, std::time::Duration) + Send + Sync;

struct Inputs {
    generation: Weak<ProgramSource>,
    policy: UnitPolicyInputs,
    callback: crate::closed_world::premise::CallbackWritable,
    opaque: Option<Vec<SourceKey>>,
    import: Option<Box<str>>,
    package: bool,
}

pub(super) struct SolveProfile {
    contexts: HashMap<OwnedSourceIdentity, Vec<Inputs>>,
    pub(super) observe: Box<Observer>,
}

impl SolveProfile {
    // IDs are session-local and only used for measurement. Distinguish even
    // unobserved policy differences rather than claiming a spurious repeat.
    pub(super) fn context(
        &mut self,
        module: &ProgramModule<'_, '_>,
        policy: &UnitPolicy<'_>,
    ) -> usize {
        let rows = self.contexts.entry(module.identity.to_owned()).or_default();
        let inputs = UnitPolicyInputs::from(policy);
        let generation = Arc::downgrade(module.source);
        if let Some(id) = rows.iter().position(|prior| {
            prior.generation.ptr_eq(&generation)
                && prior.policy == inputs
                && &prior.callback == policy.callback
                && prior.opaque.as_deref() == module.opaque_activation_sources
                && prior.import.as_deref() == module.context.module_name
                && prior.package == module.context.is_package
        }) {
            return id;
        }
        rows.push(Inputs {
            generation,
            policy: inputs,
            callback: policy.callback.clone(),
            opaque: module.opaque_activation_sources.map(<[_]>::to_vec),
            import: module.context.module_name.map(Into::into),
            package: module.context.is_package,
        });
        rows.len() - 1
    }
}

/// One context-free fixpoint per reached module in this operation. A module
/// id selects a candidate only. Source generation and observed policy reads
/// establish equivalence. Standalone owner requests share one anonymous slot.
/// No borrowed module views or contextual argument valuations survive.
#[derive(Default)]
pub struct OwnerEvaluationCache {
    pub(super) profile: Option<Box<SolveProfile>>,
    /// Nested demand intervals for this operation. A distinct unit is one
    /// (source, transfer) observed in a single demand fixpoint.
    pub demand_us: u64,
    pub propagation_us: u64,
    pub initializer_us: u64,
    pub demand_rounds: usize,
    /// Program interner calls in this operation's demand solves (`build_join`).
    pub build_join: u64,
    /// Local interner calls that built the reached module tables (`tree_intern`).
    pub tree_intern: u64,
    pub unit_visits: usize,
    pub distinct_units: usize,
    /// Demanded owner rows evaluated on a transfer-cache miss: wall time
    /// without the initializer solves inside it, and counts.
    pub owner_us: u64,
    pub owner_evaluations: usize,
    pub contextual_evaluations: usize,
    /// Checking and resuming an open solve at a wave (`carry_us`).
    pub carry_us: u64,
    /// Capturing a wave's source leases and reads (`capture_us`).
    pub capture_us: u64,
    /// Deriving a settled wave's must-facts (`finish_us`).
    pub finish_us: u64,
    /// Profile bookkeeping only: context ids and catalog keys (`profile_us`).
    pub profile_us: u64,
    retained: HashMap<Option<ModuleId>, ResidentEvaluation>,
    contextual_solves: u64,
    contextual: HashMap<Option<ModuleId>, ResidentEvaluation>,
    initializer_solves: u64,
    foreign_slots: Vec<Box<str>>,
    normal_result_reads: molt_python_identity::IdentityMask,
}

impl OwnerEvaluationCache {
    pub fn observe_solves(
        &mut self,
        observe: impl Fn(SolveEvent<'_>, std::time::Duration) + Send + Sync + 'static,
    ) {
        self.profile.get_or_insert_with(|| {
            Box::new(SolveProfile {
                contexts: HashMap::new(),
                observe: Box::new(observe),
            })
        });
    }

    fn record_initializer(
        &mut self,
        module: &ProgramModule<'_, '_>,
        policy: &UnitPolicy<'_>,
        elapsed: std::time::Duration,
    ) {
        self.initializer_us += elapsed.as_micros() as u64;
        if let Some(profile) = &mut self.profile {
            let start = std::time::Instant::now();
            let context = profile.context(module, policy);
            self.profile_us += start.elapsed().as_micros() as u64;
            (profile.observe)(
                SolveEvent::Initializer {
                    source: module.identity,
                    context,
                },
                elapsed,
            );
        }
    }

    /// Transfer only source-backed initializer solutions. A new operation
    /// owns fresh read logs, statistics and anonymous queries. Even a live
    /// generation must pass ResidentEvaluation::valid_for before resuming.
    pub fn take_resident(&mut self) -> Self {
        let mut retained = std::mem::take(&mut self.retained);
        let mut contextual = std::mem::take(&mut self.contextual);
        for slots in [&mut retained, &mut contextual] {
            slots.retain(|slot, row| slot.is_some() && row.source.strong_count() != 0);
        }
        Self {
            profile: self.profile.take(),
            retained,
            contextual,
            ..Self::default()
        }
    }

    pub fn normal_result_reads(&self) -> molt_python_identity::IdentityMask {
        self.normal_result_reads
    }

    pub fn foreign_slots(&self) -> &[Box<str>] {
        &self.foreign_slots
    }

    pub fn contextual_solves(&self) -> u64 {
        self.contextual_solves
    }

    pub fn initializer_solves(&self) -> u64 {
        self.initializer_solves
    }
}

struct ResidentEvaluation {
    source: Weak<ProgramSource>,
    inputs: UnitPolicyInputs,
    reads: PolicyReads,
    solved: SolvedModule,
}

impl ResidentEvaluation {
    fn valid_for(&self, module: &ProgramModule<'_, '_>) -> bool {
        std::ptr::eq(self.source.as_ptr(), Arc::as_ptr(module.source))
            && self.inputs.holds_under(module.policy, &self.reads)
            && self.reads.holds_under(module.policy.callback)
    }
}

impl ProgramModule<'_, '_> {
    /// Answer one batch under the module's base premise, in request order.
    /// Context-free queries share the module binding evaluation. Each distinct
    /// contextual query receives its own argument facts and evaluator.
    pub fn scan_owners(
        &self,
        queries: &[OwnerQuery<'_>],
    ) -> Result<Vec<UnitScan>, OwnerQueryError> {
        self.scan_owners_resident(queries, &mut OwnerEvaluationCache::default())
    }

    /// Resume the immediately preceding local fixpoint when every source and
    /// binding input agrees. Contextual activations always own a fresh solve.
    pub fn scan_owners_resident(
        &self,
        queries: &[OwnerQuery<'_>],
        cache: &mut OwnerEvaluationCache,
    ) -> Result<Vec<UnitScan>, OwnerQueryError> {
        let (result, reads) = self.scan_owners_observed(None, queries, cache)?;
        if queries.is_empty() {
            cache.foreign_slots.clear();
            cache.normal_result_reads = Default::default();
            return Ok(result);
        }
        cache.normal_result_reads = reads.normal_results();
        cache.foreign_slots = reads
            .named_slots()
            .map(|id| Box::from(self.source.table().names.get(id)))
            .collect();
        // UnitPolicy reads this spelling before constructing the evaluator.
        cache
            .foreign_slots
            .push(crate::module_names::MODULE_BUILTINS.into());
        cache.foreign_slots.sort_unstable();
        cache.foreign_slots.dedup();
        Ok(result)
    }

    /// Native demand keeps the binding observations in source coordinates.
    /// Only an external scan request needs the spelling projection above.
    pub(super) fn scan_owners_observed(
        &self,
        slot: Option<ModuleId>,
        queries: &[OwnerQuery<'_>],
        cache: &mut OwnerEvaluationCache,
    ) -> Result<(Vec<UnitScan>, PolicyReads), OwnerQueryError> {
        let source = self.source;
        if source.target.minor() != self.policy.target_minor {
            return Err(OwnerQueryError::TargetMismatch {
                source: source.target,
                policy_minor: self.policy.target_minor,
            });
        }
        if !self.policy.activation_arguments.is_empty() {
            return Err(OwnerQueryError::ContextualBasePolicy);
        }
        if queries.is_empty() {
            return Ok((Vec::new(), PolicyReads::default()));
        }
        let log = PolicyReadLog::default();
        // A contextual solve does not consume the previous ordinary
        // evaluator. Its dependencies must not include that unrelated work.
        let prior = if queries.iter().any(|query| query.arguments.is_empty()) {
            cache.retained.remove(&slot)
        } else {
            None
        };
        let mut shared = prior.and_then(|prior| {
            prior.valid_for(self).then(|| {
                log.extend(prior.reads);
                ModuleEvaluation::resume(
                    &source.tree,
                    source.table(),
                    self.policy,
                    prior.solved,
                    &log,
                )
            })
        });
        let mut result = Vec::with_capacity(queries.len());
        for query in queries {
            if !matches!(
                query.owner.kind,
                SourceKind::FunctionDef
                    | SourceKind::AsyncFunctionDef
                    | SourceKind::Lambda
                    | SourceKind::GeneratorExp
            ) {
                return Err(OwnerQueryError::UnsupportedOwner(query.owner));
            }
            let owner = match source.owner_index().0.get(&query.owner) {
                Some(Some(entry)) => entry.node,
                Some(None) => return Err(OwnerQueryError::AmbiguousOwner(query.owner)),
                None => return Err(OwnerQueryError::UnknownOwner(query.owner)),
            };
            let scan = |evaluation: &mut ModuleEvaluation<'_>| {
                scan_unit(
                    &source.tree,
                    source.table(),
                    evaluation,
                    &self.context,
                    ScanUnit::Owner(owner),
                    query.opaque_activation_sources,
                )
                .expect("the source owner index contains scope nodes")
            };
            let unit = if query.arguments.is_empty() {
                scan(shared.get_or_insert_with(|| {
                    cache.initializer_solves += 1;
                    let start = std::time::Instant::now();
                    let evaluation = ModuleEvaluation::observing(
                        &source.tree,
                        source.table(),
                        self.policy,
                        Some(&log),
                    );
                    cache.record_initializer(self, self.policy, start.elapsed());
                    evaluation
                }))
            } else {
                let args = match *source.tree.node(owner) {
                    Node::FunctionDef { args, .. } | Node::Lambda { args, .. } => args,
                    _ => return Err(OwnerQueryError::NonFunctionArguments(query.owner)),
                };
                let parameters = parameter_nodes(&source.tree, args);
                let mut values = Vec::with_capacity(query.arguments.len());
                let mut previous = None;
                for (slot, spelling) in query.arguments {
                    let invalid = || OwnerQueryError::InvalidArgumentSlot {
                        owner: query.owner,
                        slot: *slot,
                    };
                    if previous.is_some_and(|last| last >= *slot) {
                        return Err(invalid());
                    }
                    let parameter = parameters.get(*slot).ok_or_else(invalid)?;
                    values.push((*parameter, spelling.clone()));
                    previous = Some(*slot);
                }
                let policy = UnitPolicy {
                    activation_arguments: &values,
                    ..*self.policy
                };
                // Contextual string witnesses change the result domain even
                // before a parameter is read. Keep a distinct initializer
                // snapshot and never write activation results back to it.
                let solved = if let Some(seed) = cache
                    .contextual
                    .get(&slot)
                    .filter(|seed| seed.valid_for(self))
                {
                    log.extend(seed.reads.clone());
                    seed.solved.clone()
                } else {
                    cache.initializer_solves += 1;
                    cache.contextual_solves += 1;
                    let observations = PolicyReadLog::default();
                    let start = std::time::Instant::now();
                    let solved = ModuleEvaluation::observing(
                        &source.tree,
                        source.table(),
                        &policy,
                        Some(&observations),
                    )
                    .retain();
                    cache.record_initializer(self, &policy, start.elapsed());
                    let independent = !observations.parameter_read();
                    let reads = observations.finish();
                    if independent {
                        cache.contextual.insert(
                            slot,
                            ResidentEvaluation {
                                source: Arc::downgrade(source),
                                inputs: UnitPolicyInputs::observed(self.policy, &reads),
                                reads: reads.clone(),
                                solved: solved.clone(),
                            },
                        );
                    }
                    log.extend(reads);
                    solved
                };
                scan(&mut ModuleEvaluation::resume(
                    &source.tree,
                    source.table(),
                    &policy,
                    solved,
                    &log,
                ))
            };
            result.push(unit);
        }
        let retained = shared.map(ModuleEvaluation::retain);
        let reads = log.finish();
        if let Some(solved) = retained {
            cache.retained.insert(
                slot,
                ResidentEvaluation {
                    source: Arc::downgrade(source),
                    inputs: UnitPolicyInputs::observed(self.policy, &reads),
                    reads: reads.clone(),
                    solved,
                },
            );
        }
        Ok((result, reads))
    }
}
