//! Deferred executions (`DeferredExecution`): the source code an operation
//! may run later through a value it touches, and why (its demand phase).
//!
//! An operation's effect mask decides which protocol of its operands can
//! run (`_operand_dispatch_deferred`): a release-only boundary retires
//! them, a descriptor boundary runs their descriptor hooks (and may retire
//! an overwritten value), any other callback runs their object protocol.
//! Each operand contributes its source origins and the escape-phase
//! deferred references it carries.

use crate::SourceKind;
use crate::effects_generated::{
    PYTHON_CAPABILITY_NO_PYTHON_CALLBACKS_FORBIDDEN_EFFECTS as NO_PYTHON_CALLBACKS,
    PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON as EXECUTES_ARBITRARY_PYTHON,
    PYTHON_EFFECT_INVOKES_DESCRIPTOR as INVOKES_DESCRIPTOR,
    PYTHON_EFFECT_RELEASES_REFERENCE as RELEASES_REFERENCE,
    PYTHON_EFFECT_RUNS_FINALIZER as RUNS_FINALIZER,
    PYTHON_EFFECT_RUNS_WEAKREF_CALLBACK as RUNS_WEAKREF_CALLBACK, PythonEffectMask,
};
use crate::facts::result::{Deferred, DemandPhase, ResultId, Results};

/// The effects of retiring a reference (`_RELEASE_CALLBACK_EFFECTS`).
pub const RELEASE_CALLBACK_EFFECTS: PythonEffectMask =
    RELEASES_REFERENCE | RUNS_FINALIZER | RUNS_WEAKREF_CALLBACK;

/// The callbacks only the general object protocol covers
/// (`_NON_DESCRIPTOR_CALLBACK_EFFECTS`).
pub const NON_DESCRIPTOR_CALLBACK_EFFECTS: PythonEffectMask = NO_PYTHON_CALLBACKS
    & !(INVOKES_DESCRIPTOR | EXECUTES_ARBITRARY_PYTHON | RELEASE_CALLBACK_EFFECTS);

/// `_operand_dispatch_deferred`: the deferred executions an operation with
/// `effects` attaches to `operands` (their contents' origins when
/// `contents`), at the release, descriptor or `protocol` phase.
pub fn operand_dispatch(
    results: &Results,
    effects: PythonEffectMask,
    operands: &[ResultId],
    contents: bool,
    protocol: DemandPhase,
) -> Vec<Deferred> {
    if effects & NO_PYTHON_CALLBACKS == 0 {
        return Vec::new();
    }
    let phase = if effects & !RELEASE_CALLBACK_EFFECTS == 0 {
        DemandPhase::Release
    } else if effects & INVOKES_DESCRIPTOR != 0 && effects & NON_DESCRIPTOR_CALLBACK_EFFECTS == 0 {
        DemandPhase::Descriptor
    } else {
        protocol
    };
    let phases: &[DemandPhase] =
        if phase == DemandPhase::Descriptor && effects & RELEASE_CALLBACK_EFFECTS != 0 {
            &[DemandPhase::Descriptor, DemandPhase::Release]
        } else {
            std::slice::from_ref(&phase)
        };
    let mut out = Vec::new();
    for &operand in operands {
        let data = results.get(operand);
        let origins = if contents {
            data.exposed_source_origins
        } else {
            data.source_origins
        };
        for &source in results.keys(origins) {
            for &phase in phases {
                out.push(Deferred {
                    source,
                    phase,
                    argument_call: None,
                });
            }
        }
        let refs = if contents {
            data.exposed_deferred
        } else {
            data.deferred
        };
        for reference in results.deferred_set(refs) {
            if reference.phase != DemandPhase::Escape {
                continue;
            }
            for &phase in phases {
                out.push(Deferred {
                    source: reference.source,
                    phase: if reference.source.kind == SourceKind::Module {
                        DemandPhase::Escape
                    } else {
                        phase
                    },
                    argument_call: None,
                });
            }
        }
    }
    out
}

/// A set of deferred executions in Python's sort order: by source, phase
/// name and argument call (the scan projects them so, for parity).
pub fn sorted(mut refs: Vec<Deferred>) -> Vec<Deferred> {
    refs.sort_by(|left, right| {
        (left.source, left.phase.name(), left.argument_call).cmp(&(
            right.source,
            right.phase.name(),
            right.argument_call,
        ))
    });
    refs.dedup();
    refs
}
