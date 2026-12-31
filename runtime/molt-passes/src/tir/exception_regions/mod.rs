//! Backend-neutral ExceptionRegion ownership facts.
//!
//! This analysis is the current backend-neutral authority for handler-owned
//! exception MatchRef release facts. Current TIR still carries several
//! exception-stack operations as `Copy` + `origin`; this analysis
//! recognizes those carriers, computes the path-local match-ref release
//! boundary, feeds pass-manager diagnostics, and drives shared TIR drop
//! insertion on activated targets.
//!
//! The path-state CFG traversal engine that underpins these facts lives in
//! [`path_state`].

use std::collections::{BTreeMap, BTreeSet};

use super::analysis::{Analysis, AnalysisId};
use super::blocks::BlockId;
use super::dominators;
use super::function::TirFunction;
use super::passes::check_exception_elim::classify::RaiseFacts;
use super::values::ValueId;

use self::path_state::{
    AnonymousHandlerDestinations, ExceptionPathInputs, StateResumeStacks,
    compute_state_resume_stacks, is_match_ref_source, iter_ops, match_ref_release_owner,
    original_kind, path_states_before, reachable_region_pops,
};

mod path_state;

#[cfg(test)]
mod tests;

pub use self::path_state::{exception_pop_owner_states, lazy_region_labels};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExceptionOpPosition {
    pub block: BlockId,
    pub op_index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ExceptionRegionToken {
    Labeled(i64),
    Anonymous(ExceptionOpPosition),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExceptionMatchRefRelease {
    pub release: ExceptionOpPosition,
    pub owner: ExceptionRegionToken,
    pub entry_predecessors: Vec<BlockId>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExceptionMatchReleaseFact {
    pub value: ValueId,
    pub owner: ExceptionRegionToken,
    pub entry_predecessors: Vec<BlockId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionMatchRefFact {
    pub value: ValueId,
    pub producer: ExceptionOpPosition,
    pub releases: Vec<ExceptionOpPosition>,
    pub release_facts: Vec<ExceptionMatchRefRelease>,
    pub source_kind: molt_ir::OpKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExceptionRegionDiagnosticKind {
    UnresolvedResumeState,
    AmbiguousProducerDepth,
    MatchWithoutReachablePop,
    AmbiguousEventSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionRegionDiagnostic {
    pub kind: ExceptionRegionDiagnosticKind,
    /// Match-reference diagnostics name their value; malformed suspension
    /// sites need not produce a value and are identified by position instead.
    pub value: Option<ValueId>,
    pub position: ExceptionOpPosition,
    pub message: String,
}

/// Total classification of lexical exception custody at one exact TIR
/// boundary. Absence from the path-state map is a proven unreachable boundary,
/// not a missing handler and not depth zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExceptionBoundaryHandler {
    Unreachable,
    DepthZero,
    Labeled(i64),
    Anonymous {
        owner: ExceptionOpPosition,
        destination: i64,
    },
}

/// Incomplete resume analysis and reachable boundaries whose lexical custody
/// or recovered destination is not singular remain explicit fail-closed errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExceptionBoundaryHandlerError {
    UnresolvedResumeState {
        diagnostic: ExceptionRegionDiagnostic,
    },
    AnonymousDestination {
        position: ExceptionOpPosition,
        owner: ExceptionOpPosition,
        destinations: BTreeSet<i64>,
    },
    Ambiguous {
        position: ExceptionOpPosition,
        states: BTreeSet<Option<ExceptionRegionToken>>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExceptionRegionFacts {
    /// Active lexical handler at every reachable op/block-exit boundary.
    /// Multiple entries are preserved so consumers can fail closed rather
    /// than guessing when CFG paths carry different exception stacks.
    lexical_handlers_before: BTreeMap<ExceptionOpPosition, BTreeSet<Option<ExceptionRegionToken>>>,
    /// Concrete label destinations recovered for legacy/hand-built unlabeled
    /// try regions. Canonical frontend regions carry this identity directly;
    /// this map keeps anonymous TIR owners representable without weakening
    /// backend label/cleanup invariants.
    anonymous_handler_destinations: BTreeMap<ExceptionOpPosition, BTreeSet<i64>>,
    pub match_refs: BTreeMap<ValueId, ExceptionMatchRefFact>,
    pub release_to_matches: BTreeMap<ExceptionOpPosition, Vec<ValueId>>,
    pub release_to_match_facts: BTreeMap<ExceptionOpPosition, Vec<ExceptionMatchReleaseFact>>,
    pub diagnostics: Vec<ExceptionRegionDiagnostic>,
}

impl ExceptionRegionFacts {
    /// Classify one op or block-exit boundary from the same path-state authority
    /// that owns exception-region reachability and lexical handler stacks.
    pub fn lexical_handler_before(
        &self,
        position: ExceptionOpPosition,
    ) -> Result<ExceptionBoundaryHandler, ExceptionBoundaryHandlerError> {
        if let Some(diagnostic) = self.diagnostics.iter().find(|diagnostic| {
            diagnostic.kind == ExceptionRegionDiagnosticKind::UnresolvedResumeState
        }) {
            return Err(ExceptionBoundaryHandlerError::UnresolvedResumeState {
                diagnostic: diagnostic.clone(),
            });
        }
        let Some(states) = self.lexical_handlers_before.get(&position) else {
            return Ok(ExceptionBoundaryHandler::Unreachable);
        };
        if states.len() != 1 {
            return Err(ExceptionBoundaryHandlerError::Ambiguous {
                position,
                states: states.clone(),
            });
        }
        match states.iter().next().copied().flatten() {
            None => Ok(ExceptionBoundaryHandler::DepthZero),
            Some(ExceptionRegionToken::Labeled(label)) => {
                Ok(ExceptionBoundaryHandler::Labeled(label))
            }
            Some(ExceptionRegionToken::Anonymous(owner)) => {
                let destinations = self
                    .anonymous_handler_destinations
                    .get(&owner)
                    .cloned()
                    .unwrap_or_default();
                if destinations.len() == 1 {
                    Ok(ExceptionBoundaryHandler::Anonymous {
                        owner,
                        destination: *destinations.iter().next().unwrap(),
                    })
                } else {
                    Err(ExceptionBoundaryHandlerError::AnonymousDestination {
                        position,
                        owner,
                        destinations,
                    })
                }
            }
        }
    }
}

fn observe_anonymous_handler_destinations(
    func: &TirFunction,
    handlers: &BTreeMap<ExceptionOpPosition, BTreeSet<Option<ExceptionRegionToken>>>,
) -> BTreeMap<ExceptionOpPosition, BTreeSet<i64>> {
    let mut destinations: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for (position, states) in handlers {
        if states.len() != 1 {
            continue;
        }
        let Some(ExceptionRegionToken::Anonymous(owner)) = states.iter().next().copied().flatten()
        else {
            continue;
        };
        let Some(block) = func.get_block(position.block) else {
            continue;
        };
        let candidate = block.ops.get(position.op_index).and_then(|op| {
            if dominators::is_exception_transfer_edge(op.opcode) {
                op.exception_label()
            } else if op.opcode == super::ops::OpCode::TryEnd && op.exception_label().is_none() {
                func.label_id_map.get(&position.block.0).copied()
            } else {
                None
            }
        });
        if let Some(label) = candidate {
            destinations.entry(owner).or_default().insert(label);
        }
    }
    destinations
}

fn exception_region_path_authority(
    inputs: &ExceptionPathInputs<'_>,
) -> Result<
    (
        StateResumeStacks,
        path_state::Boundaries,
        AnonymousHandlerDestinations,
    ),
    Vec<ExceptionRegionDiagnostic>,
> {
    let mut anonymous_destinations = AnonymousHandlerDestinations::new();
    loop {
        let state_resume_stacks = compute_state_resume_stacks(inputs, &anonymous_destinations)?;
        let boundaries =
            path_state::boundaries(inputs, &state_resume_stacks, &anonymous_destinations);
        let observed = observe_anonymous_handler_destinations(inputs.func, &boundaries.handlers);
        let mut changed = false;
        for (owner, labels) in observed {
            let destinations = anonymous_destinations.entry(owner).or_default();
            for label in labels {
                changed |= destinations.insert(label);
            }
        }
        if !changed {
            return Ok((state_resume_stacks, boundaries, anonymous_destinations));
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExceptionPopOwnerStates {
    pub all: BTreeSet<Option<ExceptionRegionToken>>,
    pub by_terminator_pred: BTreeMap<BlockId, BTreeSet<Option<ExceptionRegionToken>>>,
}

pub struct ExceptionRegions;

impl Analysis for ExceptionRegions {
    type Result = ExceptionRegionFacts;
    const ID: AnalysisId = AnalysisId::ExceptionRegions;
    const CFG_SENSITIVE: bool = true;
    const OPS_SENSITIVE: bool = true;

    fn compute(func: &TirFunction) -> Self::Result {
        compute_exception_region_facts(func)
    }
}

pub fn compute_exception_region_facts(func: &TirFunction) -> ExceptionRegionFacts {
    analyze(&ExceptionPathInputs::new(func))
}

/// One immutable body per verification boundary. Never trust the pass's
/// analysis cache here: a pass may have misreported its mutation class.
pub(crate) struct ExceptionChecks<'a> {
    func: &'a TirFunction,
    facts: std::cell::OnceCell<(ExceptionRegionFacts, RaiseFacts)>,
}

impl<'a> ExceptionChecks<'a> {
    pub(crate) fn new(func: &'a TirFunction) -> Self {
        Self {
            func,
            facts: std::cell::OnceCell::new(),
        }
    }

    pub(crate) fn body(&self) -> &'a TirFunction {
        self.func
    }

    fn facts(&self) -> &(ExceptionRegionFacts, RaiseFacts) {
        self.facts.get_or_init(|| {
            let inputs = ExceptionPathInputs::new(self.func);
            (analyze(&inputs), inputs.raise)
        })
    }

    pub(crate) fn regions(&self) -> &ExceptionRegionFacts {
        &self.facts().0
    }

    pub(crate) fn raise(&self) -> &RaiseFacts {
        &self.facts().1
    }
}

fn analyze(inputs: &ExceptionPathInputs<'_>) -> ExceptionRegionFacts {
    let func = inputs.func;
    let (state_resume_stacks, boundaries, anonymous_handler_destinations) =
        match exception_region_path_authority(inputs) {
            Ok(authority) => authority,
            Err(diagnostics) => {
                return ExceptionRegionFacts {
                    diagnostics,
                    ..ExceptionRegionFacts::default()
                };
            }
        };
    let mut facts = ExceptionRegionFacts {
        anonymous_handler_destinations: anonymous_handler_destinations.clone(),
        lexical_handlers_before: boundaries.handlers,
        ..ExceptionRegionFacts::default()
    };
    for (position, sources) in boundaries.events {
        let Some(op) = func
            .get_block(position.block)
            .and_then(|b| b.ops.get(position.op_index))
        else {
            continue;
        };
        use path_state::PendingSource;
        let origin = sources.contains(&PendingSource::Origin);
        let unwind = sources.contains(&PendingSource::Unwind);
        let declared = op.exception_edge_kind();
        use super::op_kinds_generated::ExceptionEdgeKind;
        if sources.contains(&PendingSource::Mixed)
            || (origin && unwind)
            || (origin && declared == Some(ExceptionEdgeKind::Unwind))
            || (unwind && declared == Some(ExceptionEdgeKind::Origin))
        {
            facts.diagnostics.push(ExceptionRegionDiagnostic {
                kind: ExceptionRegionDiagnosticKind::AmbiguousEventSource, value: None, position,
                message: format!("exceptional check {:?} consumes incompatible pending sources {:?}; split the producer; block operations: {:?}", declared, sources, func.block(position.block).ops.iter().take(8).map(|producer| (producer.opcode, producer.origin, producer.exception_source_kind())).collect::<Vec<_>>()),
            });
        }
    }
    for (producer, op) in iter_ops(func) {
        let Some(source_kind) = original_kind(op) else {
            continue;
        };
        if !is_match_ref_source(source_kind) {
            continue;
        }
        let Some(&value) = op.results.first() else {
            continue;
        };
        let producer_states: Vec<_> = path_states_before(
            inputs,
            &state_resume_stacks,
            &anonymous_handler_destinations,
            producer,
        )
        .into_iter()
        .collect();
        let owning_tokens: BTreeSet<_> = producer_states
            .iter()
            .filter_map(|state| state.handler_owner())
            .collect();
        let unowned_non_finally_reachable = producer_states
            .iter()
            .any(|state| !state.has_observer_custody());
        if producer_states
            .iter()
            .all(|state| !state.has_observer_custody())
        {
            // Depth-zero exception reads are observers of pending/global
            // exception state, not handler-owned MatchRefs. They have no
            // handler-region `exception_pop` release boundary; ordinary
            // value/lifetime tracking owns them.
            continue;
        }
        if unowned_non_finally_reachable {
            if source_kind == molt_ir::OpKind::ExceptionLast {
                // `exception_last` is also used by module/function exception-exit
                // cleanup blocks as a public observer of the active exception.
                // Mixed depth-zero and handler-owned reachability at such a site
                // does not make the value a handler MatchRef; ordinary value/drop
                // ownership handles it.
                continue;
            }
            facts.diagnostics.push(ExceptionRegionDiagnostic {
                kind: ExceptionRegionDiagnosticKind::AmbiguousProducerDepth,
                value: Some(value),
                position: producer,
                message: format!(
                    "exception match ref v{} from {source_kind} is reachable with ambiguous exception-region owners: {:?}",
                    value.0, producer_states
                ),
            });
            facts.match_refs.insert(
                value,
                ExceptionMatchRefFact {
                    value,
                    producer,
                    releases: Vec::new(),
                    release_facts: Vec::new(),
                    source_kind,
                },
            );
            continue;
        }

        let mut producer_states_by_owner: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let mut unmapped_non_finally_state_reachable = false;
        for state in &producer_states {
            let Some(owner) = match_ref_release_owner(source_kind, state, &owning_tokens) else {
                if !state.has_observer_custody() {
                    unmapped_non_finally_state_reachable = true;
                }
                continue;
            };
            producer_states_by_owner
                .entry(owner)
                .or_default()
                .push(state.clone());
        }

        if producer_states_by_owner.is_empty() {
            // Depth-zero exception reads are observers of pending/global
            // exception state, not handler-owned MatchRefs. They have no
            // handler-region `exception_pop` release boundary; ordinary
            // value/lifetime tracking owns them.
            continue;
        }

        if unmapped_non_finally_state_reachable && source_kind != molt_ir::OpKind::ExceptionLast {
            facts.diagnostics.push(ExceptionRegionDiagnostic {
                kind: ExceptionRegionDiagnosticKind::AmbiguousProducerDepth,
                value: Some(value),
                position: producer,
                message: format!(
                    "exception match ref v{} from {source_kind} is reachable with ambiguous exception-region owners: {:?}",
                    value.0, producer_states
                ),
            });
            facts.match_refs.insert(
                value,
                ExceptionMatchRefFact {
                    value,
                    producer,
                    releases: Vec::new(),
                    release_facts: Vec::new(),
                    source_kind,
                },
            );
            continue;
        }

        let mut release_positions = BTreeSet::new();
        let mut release_facts = BTreeSet::new();
        let diagnostics_before = facts.diagnostics.len();
        for (owner, owner_states) in producer_states_by_owner {
            let release_candidates = reachable_region_pops(
                inputs,
                &state_resume_stacks,
                &anonymous_handler_destinations,
                producer,
                owner,
                &owner_states,
            );
            if release_candidates.is_empty() {
                if source_kind == molt_ir::OpKind::ExceptionLast {
                    continue;
                }
                facts.diagnostics.push(ExceptionRegionDiagnostic {
                    kind: ExceptionRegionDiagnosticKind::MatchWithoutReachablePop,
                    value: Some(value),
                    position: producer,
                    message: format!(
                        "exception match ref v{} from {source_kind} owned by {:?} has no reachable exception_pop",
                        value.0, owner
                    ),
                });
                continue;
            }
            for (release_pos, entry_predecessors) in release_candidates {
                let entry_predecessors: Vec<_> = entry_predecessors.into_iter().collect();
                release_positions.insert(release_pos);
                release_facts.insert(ExceptionMatchRefRelease {
                    release: release_pos,
                    owner,
                    entry_predecessors: entry_predecessors.clone(),
                });
                facts
                    .release_to_match_facts
                    .entry(release_pos)
                    .or_default()
                    .push(ExceptionMatchReleaseFact {
                        value,
                        owner,
                        entry_predecessors,
                    });
            }
        }
        if release_facts.is_empty() && source_kind == molt_ir::OpKind::ExceptionLast {
            continue;
        }

        let releases: Vec<_> = release_positions.into_iter().collect();
        if releases.is_empty() && facts.diagnostics.len() == diagnostics_before {
            continue;
        }
        for release_pos in releases.iter().copied() {
            facts
                .release_to_matches
                .entry(release_pos)
                .or_default()
                .push(value);
        }
        facts.match_refs.insert(
            value,
            ExceptionMatchRefFact {
                value,
                producer,
                releases,
                release_facts: release_facts.into_iter().collect(),
                source_kind,
            },
        );
    }
    for values in facts.release_to_matches.values_mut() {
        values.sort_unstable_by_key(|value| value.0);
        values.dedup();
    }
    for values in facts.release_to_match_facts.values_mut() {
        values.sort_unstable();
        values.dedup();
    }
    facts
}

/// Fail-closed verifier for exception-region ownership facts.
///
/// The analysis computes backend-neutral release boundaries for handler-match
/// references. Diagnostics mean the compiler could otherwise choose a backend
/// local fallback or leak/double-release path, so the pass boundary treats them
/// as hard TIR verification failures.
pub fn verify_exception_regions(func: &TirFunction) -> Result<(), Vec<ExceptionRegionDiagnostic>> {
    let facts = compute_exception_region_facts(func);
    if facts.diagnostics.is_empty() {
        Ok(())
    } else {
        Err(facts.diagnostics)
    }
}
