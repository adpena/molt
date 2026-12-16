use super::function::TirFunction;
use super::op_kinds_generated::{SimpleIrCallTargetRole, simpleir_call_target_role};
use super::ops::{OpCode, TirOp};
use super::types::TirType;
use crate::ir::GuardedDispatch;
use crate::runtime_calls::{BOUND_BUILTIN_METHODS, WordHelper};
use crate::runtime_fn_generated::{RuntimeBoxedAbi, RuntimeFn};

/// How a named attribute reaches the runtime. Physical slots and guarded
/// field operations carry other evidence and do not use this contract.
#[derive(Clone, Copy)]
pub enum AttributeName<'a> {
    Operand,
    Literal(&'a str),
    Bytes(&'a str),
    Site(crate::OpKind, &'a str),
}

impl TirOp {
    pub fn named_attribute<'a>(
        &self,
        names: &'a super::names::TirNameInterner,
    ) -> Option<(RuntimeFn, AttributeName<'a>)> {
        use super::op_kinds_generated::{
            RuntimeArgumentRule as Rule, opcode_runtime_argument_rule_table,
        };
        use crate::OpKind;
        if let Some(kind) = self.origin
            && let Some((opcode, entry)) = kind.raw_attribute_target()
        {
            if self.opcode != opcode {
                return None;
            }
            let name = self.name(names)?;
            return Some((
                entry,
                if opcode == OpCode::Copy {
                    AttributeName::Bytes(name)
                } else {
                    AttributeName::Site(kind, name)
                },
            ));
        }
        let (function, dynamic, count) =
            match (opcode_runtime_argument_rule_table(self.opcode), self.origin) {
                (
                    Rule::GetAttr,
                    Some(
                        OpKind::Load
                        | OpKind::GuardedLoad
                        | OpKind::GuardedFieldGet
                        | OpKind::ExceptionFieldGet,
                    ),
                )
                | (Rule::SetAttr, Some(OpKind::Store | OpKind::GuardedFieldSet)) => return None,
                (Rule::GetAttr, _) => (RuntimeFn::GetAttrName, OpKind::GetAttrName, 2),
                (Rule::SetAttr, _) => (RuntimeFn::SetAttrName, OpKind::SetAttrName, 3),
                (Rule::DelAttr, _) => (RuntimeFn::DelAttrName, OpKind::DelAttrName, 2),
                (
                    Rule::None | Rule::Unary | Rule::ReadItem | Rule::WriteItem | Rule::DeleteItem,
                    _,
                ) => return None,
            };
        let name = if self.origin == Some(dynamic) && self.operands.len() == count {
            AttributeName::Operand
        } else {
            AttributeName::Literal(self.name(names)?)
        };
        Some((function, name))
    }

    /// Both executors use the item protocol selected by the operation.
    /// Only a read carrying the bounds proof may omit the check.
    pub fn item_runtime(&self) -> Option<RuntimeFn> {
        use super::op_kinds_generated::{
            ProofKind, RuntimeArgumentRule as Rule, opcode_runtime_argument_rule_table,
        };
        match opcode_runtime_argument_rule_table(self.opcode) {
            Rule::ReadItem if self.has_proof(ProofKind::BoundsChecked) => {
                Some(RuntimeFn::GetitemUnchecked)
            }
            Rule::ReadItem => Some(RuntimeFn::GetitemMethod),
            Rule::WriteItem => Some(RuntimeFn::SetitemMethod),
            Rule::DeleteItem => Some(RuntimeFn::DelitemMethod),
            Rule::None | Rule::Unary | Rule::GetAttr | Rule::SetAttr | Rule::DelAttr => None,
        }
    }

    /// Direct unary operations select their attached entry by the same
    /// generated binding as a preserved operation.
    pub fn unary_runtime_abi(&self) -> Option<RuntimeBoxedAbi> {
        use super::op_kinds_generated::{RuntimeArgumentRule, opcode_runtime_argument_rule_table};
        if opcode_runtime_argument_rule_table(self.opcode) != RuntimeArgumentRule::Unary {
            return None;
        }
        let kind = super::op_kinds_generated::opcode_canonical_kind_table(self.opcode)?;
        self.preserved_boxed_abi(kind)
            .ok()
            .flatten()
            .filter(|abi| abi.arity() == 1)
    }

    /// Classify the positional ABI before either lowering or executing a
    /// preserved operation. A known runtime entry of a different form is
    /// distinct from an operation with no runtime binding.
    pub fn preserved_boxed_abi(
        &self,
        kind: crate::OpKind,
    ) -> Result<Option<RuntimeBoxedAbi>, RuntimeFn> {
        use crate::runtime_fn_generated::{preserved_op_runtime_fn, runtime_boxed_op_abi};
        if let Some(abi) = crate::runtime_calls::RuntimeCall::from_op(kind)
            .map(|call| call.boxed_abi())
            .or_else(|| runtime_boxed_op_abi(kind))
        {
            return Ok(Some(abi));
        }
        let Some(function) = preserved_op_runtime_fn(kind) else {
            return Ok(None);
        };
        function
            .boxed_abi()
            .filter(|abi| abi.arity() == self.operands.len())
            .map(Some)
            .ok_or(function)
    }

    /// The declaration's Python arity excludes its hidden environment.
    /// Callers and code constructors bind the same document row.
    pub fn compiled_callable(&self) -> Option<(crate::FunctionId, usize, bool)> {
        if self.opcode != OpCode::Copy {
            return None;
        }
        let closure = match self.origin? {
            crate::OpKind::FuncNew => false,
            crate::OpKind::FuncNewClosure => true,
            _ => return None,
        };
        let arity = usize::try_from(self.payload.callable_arity().unwrap_or(0)).ok()?;
        Some((self.callee?, arity, closure))
    }

    /// The target must admit both construction and subsequent invocation.
    /// Validate it before resolving a mutable public name, even on a hit.
    pub fn builtin_callable(
        &self,
    ) -> Result<
        (
            RuntimeFn,
            u64,
            crate::runtime_callable_abi_generated::RuntimeCallableTrampolineAbi,
        ),
        String,
    > {
        let function = self
            .runtime
            .ok_or("builtin_func has no admitted runtime entry")?;
        let Some((key, trampoline)) = function
            .callable()
            .and_then(|callable| callable.trampoline.map(|abi| (callable.key, abi)))
        else {
            return Err(format!(
                "builtin_func target `{}` has no runtime callable ABI; use func_new for compiled functions",
                function.symbol()
            ));
        };
        let arity = self.payload.callable_arity().unwrap_or(0);
        if usize::try_from(arity) != Ok(function.params()) {
            return Err(format!(
                "builtin_func arity mismatch for `{}`: manifest requires {}, got {arity}",
                function.symbol(),
                function.params()
            ));
        }
        Ok((function, key, trampoline))
    }

    /// Both forms consume the builder. An ordinary call also adopts the
    /// callable. Expanded arguments retain their own keyword mapping.
    pub fn builder_call(&self) -> Option<(crate::OpKind, RuntimeFn)> {
        use crate::OpKind;
        let kind = self.origin?;
        if self.opcode != OpCode::Call || self.operands.len() < 2 {
            return None;
        }
        let borrowed = match kind {
            OpKind::CallBind => RuntimeFn::CallBindIc,
            OpKind::CallIndirect => RuntimeFn::CallIndirectIc,
            _ => return None,
        };
        Some((
            kind,
            if self.operand_custody(0) == crate::ir::ParameterCustody::Transferred {
                RuntimeFn::CallBindIcOwned
            } else {
                borrowed
            },
        ))
    }

    pub fn is_positional_source_call(&self) -> bool {
        use crate::OpKind;
        self.opcode == OpCode::CallClassCandidate
            || (matches!(self.opcode.word_helper(), Some(WordHelper::BoundMethod))
                && self.runtime.is_none()
                && !self.operands.is_empty())
            || (self.opcode == OpCode::Call
                && matches!(self.origin, Some(OpKind::CallFunc | OpKind::CallFunction))
                && !self.operands.is_empty())
    }

    pub fn runtime_candidate_key(&self) -> u64 {
        self.definition_facts()
            .runtime_candidate
            .map_or(0, |candidate| {
                candidate
                    .callable()
                    .expect("verified runtime candidate")
                    .key
            })
    }

    /// Both the preserved SimpleIR constructor and first-class TIR pass
    /// the same contiguous range of borrowed object words to the runtime.
    pub fn fixed_sequence_constructor(&self) -> Option<RuntimeFn> {
        let kind = if self.opcode == OpCode::Copy {
            self.origin?
        } else {
            super::op_kinds_generated::opcode_canonical_kind_table(self.opcode)?
        };
        crate::runtime_fn_generated::fixed_sequence_constructor(kind)
    }
}

/// One identity/result authority for lifting and every TIR GPU call consumer.
const GPU_RUNTIME_INTRINSICS: &[(crate::OpKind, RuntimeFn, TirType)] = &[
    (
        crate::OpKind::GpuThreadId,
        RuntimeFn::GpuThreadId,
        TirType::I64,
    ),
    (
        crate::OpKind::GpuBlockId,
        RuntimeFn::GpuBlockId,
        TirType::I64,
    ),
    (
        crate::OpKind::GpuBlockDim,
        RuntimeFn::GpuBlockDim,
        TirType::I64,
    ),
    (
        crate::OpKind::GpuGridDim,
        RuntimeFn::GpuGridDim,
        TirType::I64,
    ),
    (
        crate::OpKind::GpuBarrier,
        RuntimeFn::GpuBarrier,
        TirType::None,
    ),
];

/// Runtime helper produced when SimpleIR GPU intrinsics are lifted into
/// first-class TIR `Call` ops.
pub fn gpu_runtime_fn_for_simple_kind(kind: crate::OpKind) -> Option<RuntimeFn> {
    GPU_RUNTIME_INTRINSICS
        .iter()
        .find_map(|(source, function, _)| (*source == kind).then_some(*function))
}

/// Decode the frontend's exact builtin bound-method fact at its wire boundary.
fn bound_builtin_method(hint: &str, operands: usize) -> Option<RuntimeFn> {
    BOUND_BUILTIN_METHODS
        .iter()
        .find_map(|&(runtime, spelling)| {
            (spelling == hint && runtime.params() == operands).then_some(runtime)
        })
}

impl TirOp {
    /// A bound method consumes the method object as its first borrowed
    /// word. Like an explicit runtime call it can invoke a typed helper.
    pub fn word_helper_target(&self) -> Option<RuntimeFn> {
        let runtime = self.runtime?;
        if self.callee.is_some() || runtime.params() != self.operands.len() {
            return None;
        }
        match self.opcode.word_helper()? {
            WordHelper::Direct => Some(runtime),
            WordHelper::BoundMethod => (self.name_id().is_none()
                && BOUND_BUILTIN_METHODS
                    .iter()
                    .any(|&(function, _)| function == runtime))
            .then_some(runtime),
        }
    }
}

/// The runtime entry a SimpleIR operation executes, decoded once at TIR
/// ingest (HF-821 B1). A GPU intrinsic names its fixed helper; a call whose
/// generated role admits a runtime target (`call`), `builtin_func` and
/// `call_async` (its poll function) name theirs in `s_value`. Every other operation, including `call_internal`
/// (always a compiled function), has none. The result travels on the op's
/// typed `runtime` field; no backend decodes a symbol.
pub fn ingest_runtime_target(op: &crate::OpIR) -> Option<RuntimeFn> {
    if op.callee.is_some() {
        return None;
    }
    if op.kind == crate::OpKind::CallMethod {
        return bound_builtin_method(op.s_value.as_deref()?, op.args.as_deref()?.len());
    }
    if let Some(function) = gpu_runtime_fn_for_simple_kind(op.kind) {
        return Some(function);
    }
    runtime_symbol_for_kind(op.kind, op.s_value.as_deref()?)
}

/// Resolve a runtime spelling at the legacy wire's target boundary.
pub(crate) fn runtime_symbol_for_kind(kind: crate::OpKind, symbol: &str) -> Option<RuntimeFn> {
    if !carries_runtime_symbol(kind) {
        return None;
    }
    let runtime = RuntimeFn::from_symbol(symbol)?;
    (kind != crate::OpKind::AllocTask || runtime.poll_key().is_some()).then_some(runtime)
}

/// Wire operations whose `s_value` is the runtime entry's link symbol.
fn carries_runtime_symbol(kind: crate::OpKind) -> bool {
    kind == crate::OpKind::AllocTask
        || constructs_runtime_value(kind)
        || simpleir_call_target_role(kind) == Some(SimpleIrCallTargetRole::ExternalOrRuntime)
}

fn constructs_runtime_value(kind: crate::OpKind) -> bool {
    matches!(kind, crate::OpKind::BuiltinFunc | crate::OpKind::CallAsync)
}

/// These preserved operations retain a runtime entry for a value they produce.
pub(super) fn runtime_value_constructor(op: &TirOp) -> bool {
    op.opcode == OpCode::Copy && op.origin.is_some_and(constructs_runtime_value)
}

/// Emit the existing SimpleIR spelling from the admitted TIR entry.
pub fn simpleir_runtime_spelling(kind: crate::OpKind, runtime: RuntimeFn) -> Option<&'static str> {
    if kind == crate::OpKind::CallMethod {
        return BOUND_BUILTIN_METHODS
            .iter()
            .find_map(|&(function, hint)| (function == runtime).then_some(hint));
    }
    carries_runtime_symbol(kind).then(|| runtime.symbol())
}

/// A runtime candidate can bypass binding only for its boxed, borrowing
/// positional ABI. Frame trampolines and machine helpers keep generic CALL.
pub fn positional_runtime_candidate(runtime: RuntimeFn, operands: usize) -> Option<u64> {
    use crate::runtime_callable_abi_generated::{
        RuntimeCallableTrampolineAbi, RuntimeExecutionContext,
    };
    use crate::runtime_fn_generated::RuntimeBoxedReturn;
    let callable = runtime.callable()?;
    (runtime.context() == RuntimeExecutionContext::Attached
        && callable.trampoline == Some(RuntimeCallableTrampolineAbi::UnpackArgs)
        && runtime.boxed_abi()?.result == RuntimeBoxedReturn::OwnedValue
        && runtime.params().checked_add(1) == Some(operands))
    .then_some(callable.key)
}

/// Whether `op` is a direct call by its preserved source role. Absent
/// transport metadata denotes a canonical first-class TIR `Call`. Preserved
/// SimpleIR spellings must prove a direct role through the generated schema.
/// A registered direct call transported through `Copy` keeps its target, but
/// a plain Copy never gains call identity.
fn has_direct_role(op: &TirOp) -> bool {
    if !matches!(op.opcode, OpCode::Call | OpCode::Copy) || !op.has_valid_shape() {
        return false;
    }
    match op.origin {
        None => op.opcode == OpCode::Call,
        Some(kind) => matches!(
            simpleir_call_target_role(kind),
            Some(
                SimpleIrCallTargetRole::ExternalOrRuntime
                    | SimpleIrCallTargetRole::InternalRequired
            )
        ),
    }
}

/// The boxed runtime entry a direct call executes, with its physical arity.
pub fn direct_boxed_runtime(op: &TirOp) -> Option<RuntimeFn> {
    let runtime = op.runtime?;
    if op.callee.is_some()
        || !has_direct_role(op)
        || op.origin.is_some_and(|kind| {
            simpleir_call_target_role(kind) != Some(SimpleIrCallTargetRole::ExternalOrRuntime)
        })
        || runtime.params() != op.operands.len()
    {
        return None;
    }
    runtime.boxed_abi().map(|_| runtime)
}

/// The compiled function a direct call enters (HF-847 slice 1): its typed
/// callee, never a spelling. An opaque call never has one.
pub fn direct_callee(op: &TirOp) -> Option<crate::FunctionId> {
    op.callee.filter(|_| has_direct_role(op))
}

pub fn guarded_dispatch(op: &TirOp) -> Option<GuardedDispatch> {
    (op.opcode == OpCode::Call && op.origin == Some(crate::OpKind::CallGuarded))
        .then(|| GuardedDispatch::from_proof(op.proven_target()))
}

pub fn is_compiled_invocation(op: &TirOp) -> bool {
    op.runtime.is_none()
        && (matches!(op.opcode, OpCode::CallLoadedMethod | OpCode::DirectCall)
            || static_call(op).is_some()
            || guarded_dispatch(op).is_some())
}

/// The compiled invocation whose pending state reaches this observation.
/// Releasing an admitted recursion slot preserves that state.
pub fn invocation_before_observer(preceding: &[TirOp]) -> Option<(usize, &TirOp)> {
    let (last, prefix) = preceding.split_last()?;
    let (index, call) = if last.opcode == OpCode::RecursionRelease && last.has_valid_shape() {
        (prefix.len().checked_sub(1)?, prefix.last()?)
    } else {
        (prefix.len(), last)
    };
    (call.results.len() == 1 && call.has_valid_shape() && is_compiled_invocation(call))
        .then_some((index, call))
}

/// Both operations leave the pending state and the call's SSA identity intact.
pub fn preserves_invocation_observation(op: &TirOp) -> bool {
    (op.opcode == OpCode::RecursionRelease && op.has_valid_shape()) || op.is_plain_value_copy()
}

/// Validate the invocation operand before either backend allocates machine IR.
pub(super) fn bound_invocation(
    preceding: &[TirOp],
    observer: &TirOp,
) -> Option<(usize, super::values::ValueId)> {
    let word = observer.checked_invocation_source()?;
    let (index, call) = preceding
        .iter()
        .enumerate()
        .rev()
        .find(|(_, op)| !preserves_invocation_observation(op))?;
    (call.results.as_slice() == [word] && call.has_valid_shape() && is_compiled_invocation(call))
        .then_some((index, word))
}

/// The declaration and argument layout validated at a terminal call site.
/// A guarded candidate still needs its callable even before admission proves
/// that the compiled target will run.
pub fn final_call_arguments(
    op: &TirOp,
) -> Option<(crate::FunctionId, crate::ir::CompiledCallArguments)> {
    use crate::ir::CompiledCallArguments;
    let callee = op.callee?;
    let count = op.operands.len();
    let arguments = if let Some(dispatch) = guarded_dispatch(op) {
        CompiledCallArguments::Captured(count, dispatch)
    } else if op.opcode == OpCode::DirectCall {
        CompiledCallArguments::Direct(count)
    } else {
        direct_callee(op)?;
        CompiledCallArguments::Parameters(count)
    };
    Some((callee, arguments))
}

/// A call whose callee and argument binding the program proves: the compiled
/// function it enters and the operands bound to that function's parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticCall<'a> {
    pub callee: crate::FunctionId,
    /// The function object captured by a proven guarded call, when carried.
    pub callable: Option<super::values::ValueId>,
    pub arguments: &'a [super::values::ValueId],
}

/// The ABI binding of a proved invocation. The captured callable supplies
/// an environment only when the callee has a hidden closure parameter.
pub struct BoundCallArguments<'a> {
    pub closure_callable: Option<super::values::ValueId>,
    pub positional: &'a [super::values::ValueId],
}

impl BoundCallArguments<'_> {
    pub fn first_positional(&self) -> usize {
        usize::from(self.closure_callable.is_some())
    }
}

impl<'a> StaticCall<'a> {
    pub fn bind(self, callee: &TirFunction) -> Option<BoundCallArguments<'a>> {
        let closure_callable = if callee.has_closure_parameter() {
            Some(self.callable?)
        } else {
            None
        };
        let arguments = BoundCallArguments {
            closure_callable,
            positional: self.arguments,
        };
        (arguments.first_positional() + arguments.positional.len() == callee.param_types.len())
            .then_some(arguments)
    }
}

/// The static call `op` makes (HF-773 slice D): a direct call, whose operands
/// are its arguments, or a `call_guarded` whose callee integration proved
/// (`proven_target`, HF-846 slice 2), whose operand 0 is the callee's function
/// object and whose remaining operands bind its parameters positionally. The
/// late stage enters a proven call's target directly, handing it the function
/// object for its frame record, so the call graph, the inliner and every other
/// whole-program consumer read both as the same edge.
pub fn static_call(op: &TirOp) -> Option<StaticCall<'_>> {
    if let Some(callee) = direct_callee(op) {
        return Some(StaticCall {
            callee,
            callable: None,
            arguments: &op.operands,
        });
    }
    if guarded_dispatch(op) != Some(GuardedDispatch::Required) || !op.has_valid_shape() {
        return None;
    }
    let (&callable, arguments) = op.operands.split_first()?;
    Some(StaticCall {
        callee: op.callee?,
        callable: Some(callable),
        arguments,
    })
}

/// The admitted runtime target of a direct call or a preserved call carrier.
pub fn direct_runtime_entry(op: &TirOp) -> Option<RuntimeFn> {
    if op.callee.is_some()
        || !matches!(op.opcode, OpCode::Call | OpCode::Copy)
        || !op.has_valid_shape()
    {
        return None;
    }
    let runtime = op.runtime?;
    let admitted = match op.origin {
        None => op.opcode == OpCode::Call,
        Some(kind) => match gpu_runtime_fn_for_simple_kind(kind) {
            Some(expected) => op.opcode == OpCode::Call && runtime == expected,
            None => {
                simpleir_call_target_role(kind) == Some(SimpleIrCallTargetRole::ExternalOrRuntime)
            }
        },
    };
    admitted.then_some(runtime)
}

/// Exact result shape of a fixed GPU call, independent of annotations.
/// GPU helpers have at most one captured result; variable-result `Call` schema
/// admission alone cannot authorize extra slots. Opaque calls never gain
/// intrinsic identity from their symbol spelling.
pub fn gpu_runtime_result_type_for_op(op: &TirOp) -> Option<TirType> {
    if op.opcode != OpCode::Call
        || op.callee.is_some()
        || op.results.len() > 1
        || !op.has_valid_shape()
    {
        return None;
    }
    // Every genuine GPU lift preserves its source spelling. Requiring that
    // explicit provenance prevents an ordinary module call whose function name
    // happens to equal a runtime helper from minting a fixed scalar result.
    let kind = op.origin?;
    let runtime = op.runtime?;
    GPU_RUNTIME_INTRINSICS
        .iter()
        .find_map(|(source, entry, ty)| (*source == kind && *entry == runtime).then(|| ty.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::values::ValueId;

    fn call(runtime: Option<RuntimeFn>, original: Option<crate::OpKind>) -> TirOp {
        TirOp::new(OpCode::Call, vec![], vec![ValueId(0)])
            .with_origin(original)
            .with_runtime(runtime)
    }

    #[test]
    fn gpu_simple_kinds_map_to_runtime_symbols() {
        for (kind, runtime, result_type) in [
            (
                crate::OpKind::GpuThreadId,
                RuntimeFn::GpuThreadId,
                TirType::I64,
            ),
            (
                crate::OpKind::GpuBlockId,
                RuntimeFn::GpuBlockId,
                TirType::I64,
            ),
            (
                crate::OpKind::GpuBlockDim,
                RuntimeFn::GpuBlockDim,
                TirType::I64,
            ),
            (
                crate::OpKind::GpuGridDim,
                RuntimeFn::GpuGridDim,
                TirType::I64,
            ),
            (
                crate::OpKind::GpuBarrier,
                RuntimeFn::GpuBarrier,
                TirType::None,
            ),
        ] {
            assert_eq!(gpu_runtime_fn_for_simple_kind(kind), Some(runtime));
            let intrinsic = call(Some(runtime), Some(kind));
            assert_eq!(direct_runtime_entry(&intrinsic), Some(runtime));
            assert_eq!(
                gpu_runtime_result_type_for_op(&intrinsic),
                Some(result_type)
            );
            for original in [None, Some(crate::OpKind::Call)] {
                let op = call(Some(runtime), original);
                assert_eq!(direct_runtime_entry(&op), Some(runtime));
                assert_eq!(gpu_runtime_result_type_for_op(&op), None);
            }
        }
        assert_eq!(gpu_runtime_fn_for_simple_kind(crate::OpKind::Call), None);
        assert_eq!(gpu_runtime_result_type_for_op(&call(None, None)), None);
    }

    #[test]
    fn opaque_original_kinds_cannot_mint_fixed_gpu_facts() {
        for kind in [
            crate::OpKind::CallFunc,
            crate::OpKind::CallFunction,
            crate::OpKind::CallIndirect,
            crate::OpKind::CallBind,
            crate::OpKind::CallGuarded,
            crate::OpKind::InvokeFfi,
        ] {
            for runtime in [
                RuntimeFn::GpuThreadId,
                RuntimeFn::GpuBarrier,
                RuntimeFn::Len,
            ] {
                let op = call(Some(runtime), Some(kind));
                assert_eq!(direct_runtime_entry(&op), None, "{kind}: {runtime:?}");
                assert_eq!(
                    gpu_runtime_result_type_for_op(&op),
                    None,
                    "{kind}: {runtime:?}"
                );
            }
        }
    }

    #[test]
    fn copy_transport_requires_a_registered_direct_call_role() {
        for original in [
            None,
            Some(crate::OpKind::Copy),
            Some(crate::OpKind::CallFunc),
            Some(crate::OpKind::Call),
            Some(crate::OpKind::CallInternal),
            Some(crate::OpKind::GpuThreadId),
        ] {
            let mut op = call(Some(RuntimeFn::GpuThreadId), original);
            op.opcode = OpCode::Copy;
            let direct = original == Some(crate::OpKind::Call);
            assert_eq!(direct_runtime_entry(&op).is_some(), direct, "{original:?}");
            assert_eq!(gpu_runtime_result_type_for_op(&op), None, "{original:?}");
        }
    }

    #[test]
    fn a_compiled_callee_is_typed_and_never_a_runtime_symbol() {
        let mut op = TirOp::new(OpCode::Call, vec![], vec![ValueId(0)])
            .with_origin(crate::OpKind::CallInternal)
            .with_callee(crate::FunctionId(4));
        assert_eq!(direct_callee(&op), Some(crate::FunctionId(4)));
        assert_eq!(direct_runtime_entry(&op), None);
        op.origin = Some(crate::OpKind::CallGuarded);
        assert_eq!(
            direct_callee(&op),
            None,
            "an opaque call has no direct callee"
        );
        op.origin = None;
        op.opcode = OpCode::Copy;
        assert_eq!(
            direct_callee(&op),
            None,
            "a plain Copy gains no call identity"
        );
    }

    #[test]
    fn candidate_initializer_is_not_the_class_call_target() {
        let op = TirOp::new(
            OpCode::CallClassCandidate,
            vec![ValueId(8), ValueId(9)],
            vec![ValueId(0)],
        )
        .with_origin(crate::OpKind::CallClassCandidate)
        .with_callee(crate::FunctionId(3));
        assert_eq!(direct_callee(&op), None);
        assert_eq!(static_call(&op), None);
        assert!(final_call_arguments(&op).is_none());
    }

    #[test]
    fn a_proven_guarded_call_binds_the_operands_after_its_callee_word() {
        let mut op = TirOp::new(OpCode::Call, vec![ValueId(7), ValueId(8)], vec![ValueId(0)])
            .with_origin(crate::OpKind::CallInternal)
            .with_callee(crate::FunctionId(4));
        assert_eq!(
            static_call(&op),
            Some(StaticCall {
                callee: crate::FunctionId(4),
                callable: None,
                arguments: &[ValueId(7), ValueId(8)],
            })
        );
        op.origin = Some(crate::OpKind::CallGuarded);
        assert_eq!(
            static_call(&op),
            None,
            "an unproven guarded call checks its target at run time"
        );
        op.set_proven_target(true);
        assert_eq!(
            static_call(&op),
            Some(StaticCall {
                callee: crate::FunctionId(4),
                callable: Some(ValueId(7)),
                arguments: &[ValueId(8)],
            })
        );
        assert_eq!(direct_callee(&op), None, "the operands are not arguments");
        op.callee = None;
        assert_eq!(static_call(&op), None);
    }

    #[test]
    fn gpu_identity_rejects_mismatched_metadata_opcode_and_result_shape() {
        let internal = call(
            Some(RuntimeFn::GpuThreadId),
            Some(crate::OpKind::CallInternal),
        );
        assert_eq!(direct_runtime_entry(&internal), None);
        assert_eq!(gpu_runtime_result_type_for_op(&internal), None);
        let mut op = call(
            Some(RuntimeFn::GpuThreadId),
            Some(crate::OpKind::GpuBarrier),
        );
        assert_eq!(gpu_runtime_result_type_for_op(&op), None);
        op.origin = None;
        assert_eq!(gpu_runtime_result_type_for_op(&op), None);
        op.opcode = OpCode::Copy;
        assert_eq!(gpu_runtime_result_type_for_op(&op), None);
        op.opcode = OpCode::Call;
        op.results.push(ValueId(1));
        assert_eq!(gpu_runtime_result_type_for_op(&op), None);
        op.results.clear();
        assert_eq!(gpu_runtime_result_type_for_op(&op), None);
        op.origin = Some(crate::OpKind::GpuThreadId);
        assert_eq!(gpu_runtime_result_type_for_op(&op), Some(TirType::I64));
    }

    fn simple(kind: crate::OpKind, symbol: Option<&str>) -> crate::OpIR {
        crate::OpIR {
            s_value: symbol.map(Into::into),
            ..crate::OpIR::new(kind)
        }
    }

    #[test]
    fn allocation_admits_only_runtime_polls_without_a_compiled_provider() {
        let poll = RuntimeFn::AsyncSleepPoll;
        let mut allocation = simple(crate::OpKind::AllocTask, Some(poll.symbol()));
        assert_eq!(ingest_runtime_target(&allocation), Some(poll));
        allocation.callee = Some(crate::FunctionId::from_index(0));
        assert_eq!(ingest_runtime_target(&allocation), None);
        let ordinary = simple(crate::OpKind::AllocTask, Some(RuntimeFn::Add.symbol()));
        assert_eq!(ingest_runtime_target(&ordinary), None);
    }

    /// The ingest decode types exactly the ops whose role names a runtime
    /// target, and nothing it could mistake for one (HF-821 B1).
    #[test]
    fn ingest_types_runtime_targets_by_role() {
        use crate::OpKind;
        let len = RuntimeFn::Len.symbol();
        for (hint, arity, expected) in [
            ("BoundMethod:list:append", 2, RuntimeFn::FastListAppend),
            ("BoundMethod:dict:get", 3, RuntimeFn::FastDictGet),
            ("BoundMethod:str:join", 2, RuntimeFn::FastStrJoin),
            (
                "BoundMethod:str:startswith",
                2,
                RuntimeFn::FastStrStartswith,
            ),
            ("BoundMethod:str:upper", 1, RuntimeFn::FastStrUpper),
            ("BoundMethod:str:lower", 1, RuntimeFn::FastStrLower),
            ("BoundMethod:str:strip", 1, RuntimeFn::FastStrStrip),
        ] {
            let mut method = simple(OpKind::CallMethod, Some(hint));
            method.args = Some(vec!["arg".into(); arity]);
            assert_eq!(ingest_runtime_target(&method), Some(expected));
            method.args.as_mut().unwrap().push("extra".into());
            assert_eq!(ingest_runtime_target(&method), None);
        }
        assert_eq!(
            ingest_runtime_target(&simple(OpKind::Call, Some(len))),
            Some(RuntimeFn::Len)
        );
        assert_eq!(
            ingest_runtime_target(&simple(OpKind::BuiltinFunc, Some(len))),
            Some(RuntimeFn::Len)
        );
        assert_eq!(
            ingest_runtime_target(&simple(
                OpKind::CallAsync,
                Some(RuntimeFn::AsyncSleep.symbol())
            )),
            Some(RuntimeFn::AsyncSleep)
        );
        assert_eq!(
            ingest_runtime_target(&simple(OpKind::GpuThreadId, None)),
            Some(RuntimeFn::GpuThreadId)
        );
        // A compiled callee, an internal call and an opaque call never gain a
        // runtime identity, even when the spelling matches an entry.
        assert_eq!(
            ingest_runtime_target(&simple(OpKind::Call, Some("module__f"))),
            None
        );
        assert_eq!(
            ingest_runtime_target(&simple(OpKind::CallInternal, Some(len))),
            None
        );
        assert_eq!(
            ingest_runtime_target(&simple(OpKind::CallFunc, Some(len))),
            None
        );
        assert_eq!(
            ingest_runtime_target(&simple(OpKind::ConstStr, Some(len))),
            None
        );
    }
}
