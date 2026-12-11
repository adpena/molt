//! Effect rules of expression evaluation (`python_effects.py` and the
//! binding flow's effect constants), over the generated effect-mask
//! authority (`effects_generated`). Each rule reads only result facts.

use crate::catalog_generated::RELEASE_ROOTED_IDENTITIES;
use crate::effects_generated::{
    PYTHON_EFFECT_ALLOCATES as ALLOCATES,
    PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON as EXECUTES_ARBITRARY_PYTHON,
    PYTHON_EFFECT_INVOKES_COMPARISON_CALLBACK as INVOKES_COMPARISON_CALLBACK,
    PYTHON_EFFECT_INVOKES_CONTEXT_CALLBACK as INVOKES_CONTEXT_CALLBACK,
    PYTHON_EFFECT_INVOKES_DESCRIPTOR as INVOKES_DESCRIPTOR,
    PYTHON_EFFECT_INVOKES_IMPORT_SYSTEM as INVOKES_IMPORT_SYSTEM,
    PYTHON_EFFECT_INVOKES_ITERATION_CALLBACK as INVOKES_ITERATION_CALLBACK,
    PYTHON_EFFECT_RAISES as RAISES, PYTHON_EFFECT_READS_FRAME_STATE as READS_FRAME_STATE,
    PYTHON_EFFECT_READS_GLOBAL_NAMESPACE as READS_GLOBAL_NAMESPACE,
    PYTHON_EFFECT_READS_OBJECT_STATE as READS_OBJECT_STATE,
    PYTHON_EFFECT_REFLECTS_NAMESPACE as REFLECTS_NAMESPACE,
    PYTHON_EFFECT_RELEASES_REFERENCE as RELEASES_REFERENCE,
    PYTHON_EFFECT_RUNS_FINALIZER as RUNS_FINALIZER,
    PYTHON_EFFECT_RUNS_WEAKREF_CALLBACK as RUNS_WEAKREF_CALLBACK,
    PYTHON_EFFECT_SUSPENDS as SUSPENDS, PYTHON_EFFECT_WRITES_FRAME_STATE as WRITES_FRAME_STATE,
    PYTHON_EFFECT_WRITES_GLOBAL_NAMESPACE as WRITES_GLOBAL_NAMESPACE,
    PYTHON_EFFECT_WRITES_MODULE_METADATA as WRITES_MODULE_METADATA,
    PYTHON_EFFECT_WRITES_OBJECT_STATE as WRITES_OBJECT_STATE, PythonEffectMask,
};
use crate::facts::result::{Kind, ResultId, Results};
use molt_python_identity::IdentityMask;

/// The effects that forbid eliding the evaluated callee temporary
/// (`_CALLEE_ELISION_FORBIDDEN_EFFECTS`): any of them may publish or replace
/// a retained value.
pub const CALLEE_ELISION_FORBIDDEN_EFFECTS: PythonEffectMask = EXECUTES_ARBITRARY_PYTHON
    | INVOKES_COMPARISON_CALLBACK
    | INVOKES_CONTEXT_CALLBACK
    | INVOKES_DESCRIPTOR
    | INVOKES_IMPORT_SYSTEM
    | INVOKES_ITERATION_CALLBACK
    | READS_FRAME_STATE
    | READS_GLOBAL_NAMESPACE
    | REFLECTS_NAMESPACE
    | RUNS_FINALIZER
    | RUNS_WEAKREF_CALLBACK
    | SUSPENDS
    | WRITES_FRAME_STATE
    | WRITES_GLOBAL_NAMESPACE
    | WRITES_MODULE_METADATA
    | WRITES_OBJECT_STATE;

/// The effects after which a binding's mutable contents expire
/// (`_apply_effects`: `WRITES_OBJECT_STATE` or a callback boundary calls
/// `invalidate_mutable_contents`): an alias may have written the object.
pub const CONTENT_INVALIDATING_EFFECTS: PythonEffectMask = WRITES_OBJECT_STATE
    | EXECUTES_ARBITRARY_PYTHON
    | RUNS_FINALIZER
    | RUNS_WEAKREF_CALLBACK
    | INVOKES_DESCRIPTOR
    | INVOKES_ITERATION_CALLBACK
    | INVOKES_CONTEXT_CALLBACK
    | INVOKES_COMPARISON_CALLBACK;

/// `_CALLEE_RETENTION_FORBIDDEN_EFFECTS`.
pub const CALLEE_RETENTION_FORBIDDEN_EFFECTS: PythonEffectMask = CALLEE_ELISION_FORBIDDEN_EFFECTS
    & !(READS_FRAME_STATE | READS_GLOBAL_NAMESPACE | REFLECTS_NAMESPACE);

/// The comparison boundary of an unknown truth or ordering
/// (`EXECUTES_ARBITRARY_PYTHON | INVOKES_COMPARISON_CALLBACK | RAISES`).
pub const COMPARISON_CALLBACK_EFFECTS: PythonEffectMask =
    EXECUTES_ARBITRARY_PYTHON | INVOKES_COMPARISON_CALLBACK | RAISES;

/// `StaticExpressionResult.is_exact_scalar`: a builtin representation proof.
pub fn is_exact_scalar(results: &Results, result: ResultId) -> bool {
    !results.get(result).scalar_kinds.is_empty()
}

/// `binary_operation_effects`: exact scalar operands dispatch no Python;
/// unknown operands may run reflected or in-place operators and retire
/// their operands after a callback.
pub fn binary_operation_effects(
    results: &Results,
    left: ResultId,
    right: ResultId,
    inplace: bool,
) -> PythonEffectMask {
    let mut effects = ALLOCATES | RAISES | RELEASES_REFERENCE;
    if !(is_exact_scalar(results, left) && is_exact_scalar(results, right)) {
        effects |= EXECUTES_ARBITRARY_PYTHON;
        if inplace {
            effects |= WRITES_OBJECT_STATE;
        }
        if results.get(left).release_may_call || results.get(right).release_may_call {
            effects |= RUNS_FINALIZER | RUNS_WEAKREF_CALLBACK;
        }
    }
    effects
}

/// `unary_operation_effects`: exact scalar protocols are inert except bool
/// inversion's warning path.
pub fn unary_operation_effects(
    results: &Results,
    operand: ResultId,
    invert: bool,
) -> PythonEffectMask {
    let mut effects = ALLOCATES | RAISES | RELEASES_REFERENCE;
    let data = results.get(operand);
    if !is_exact_scalar(results, operand) || (invert && data.scalar_kinds.contains(Kind::Bool)) {
        effects |= EXECUTES_ARBITRARY_PYTHON | INVOKES_COMPARISON_CALLBACK;
        if data.release_may_call {
            effects |= RUNS_FINALIZER | RUNS_WEAKREF_CALLBACK;
        }
    }
    effects
}

/// `iterable_unpack_effects` of a value of `kind`: a builtin container
/// unpacks without Python; anything else iterates through its protocol.
pub fn iterable_unpack_effects(kind: Kind) -> PythonEffectMask {
    match kind {
        Kind::Tuple
        | Kind::List
        | Kind::Set
        | Kind::Frozenset
        | Kind::Dict
        | Kind::Str
        | Kind::Bytes
        | Kind::Bytearray
        | Kind::Range => 0,
        _ => EXECUTES_ARBITRARY_PYTHON | INVOKES_ITERATION_CALLBACK | RAISES,
    }
}

/// `_identity_can_release`: whether dropping a reference to a value of
/// these identities may release its contents (only the executing
/// function's globals and the immortal sentinels are rooted).
pub fn identity_can_release(identities: IdentityMask) -> bool {
    !(identities & !RELEASE_ROOTED_IDENTITIES).is_empty()
}

/// `_result_after_retained_boundary`: alias-sensitive facts expire when a
/// retained value can be exposed across `boundary`.
pub fn after_retained_boundary(
    results: &mut Results,
    result: ResultId,
    boundary: PythonEffectMask,
) -> ResultId {
    if boundary & CALLEE_ELISION_FORBIDDEN_EFFECTS != 0 {
        results.without_mutable_contents(result, false)
    } else {
        result
    }
}

/// `_key_effects`: the effects of hashing `result` as a key, or each item
/// it expands to (`expanded`). An expanded bytearray yields inert integers;
/// a bytearray, list, set or dict used as a key raises.
pub fn key_effects(results: &Results, result: ResultId, expanded: bool) -> PythonEffectMask {
    let callbacks = EXECUTES_ARBITRARY_PYTHON | INVOKES_COMPARISON_CALLBACK | RAISES;
    let mut mask = 0;
    let mut pending = vec![(result, expanded)];
    let mut seen = std::collections::HashSet::new();
    while let Some((current, as_sequence)) = pending.pop() {
        if !seen.insert((current, as_sequence)) {
            continue;
        }
        let data = results.get(current);
        if !as_sequence {
            match data.kind {
                Kind::Unknown => return mask | callbacks,
                Kind::Bytearray | Kind::List | Kind::Set | Kind::Dict => {
                    mask |= RAISES;
                    continue;
                }
                Kind::Tuple | Kind::Frozenset => {}
                _ => continue,
            }
        }
        match data.items {
            None => {
                if !matches!(
                    data.kind,
                    Kind::Str | Kind::Bytes | Kind::Bytearray | Kind::Range
                ) {
                    return mask | callbacks;
                }
            }
            Some(items) => pending.extend(
                results
                    .item_list(items)
                    .iter()
                    .map(|item| (item.result, item.expanded)),
            ),
        }
    }
    mask
}

/// `AccumulatedKeyEffects`: inserting a key runs equality on the keys
/// already in the destination once any of them may call back.
#[derive(Default)]
pub struct KeyEffects {
    existing_callbacks: PythonEffectMask,
}

impl KeyEffects {
    fn insert(&mut self, incoming: PythonEffectMask, empty: bool) -> PythonEffectMask {
        if empty {
            return incoming;
        }
        let boundary = incoming | self.existing_callbacks;
        if incoming & INVOKES_COMPARISON_CALLBACK != 0 {
            self.existing_callbacks = COMPARISON_CALLBACK_EFFECTS;
        }
        boundary
    }

    /// One key.
    pub fn add(&mut self, results: &Results, key: ResultId) -> PythonEffectMask {
        self.insert(key_effects(results, key, false), false)
    }

    /// Every key `source` expands to.
    pub fn extend(&mut self, results: &Results, source: ResultId) -> PythonEffectMask {
        let data = results.get(source);
        let empty = data.truth == Some(false)
            || data
                .items
                .is_some_and(|items| results.item_list(items).is_empty());
        self.insert(key_effects(results, source, true), empty)
    }
}

/// `mapping_unpack_effects`: a builtin dictionary expands its keys; any
/// other mapping runs its `keys` and `__getitem__`.
pub fn mapping_unpack_effects(results: &Results, result: ResultId) -> PythonEffectMask {
    if results.get(result).kind == Kind::Dict {
        return key_effects(results, result, true);
    }
    EXECUTES_ARBITRARY_PYTHON | INVOKES_ITERATION_CALLBACK | READS_OBJECT_STATE | RAISES
}
