//! TIR invariant checker.
//!
//! Verifies that a [`TirFunction`] is well-formed SSA. Call
//! [`verify_function`] to get a list of [`VerifyError`]s; an empty list
//! means the function is valid.

use std::collections::BTreeSet;

use super::names::TirNameInterner;

use crate::deterministic_hash::{HashMap, HashSet};

use crate::tir::op_routing::NativeCallableBinding;

use super::blocks::{BlockId, Terminator};
use super::dominators::{self, ProgramPointDominance};
use super::function::TirFunction;
use super::op_kinds_generated::{
    MethodLookupRule, MethodPairUse, TirVerifyAttrRule, opcode_accepts_operand_count,
    opcode_accepts_result_count, opcode_canonical_kind_table, opcode_fixed_result_count_table,
    opcode_is_late_compiled_function_reference_table, opcode_method_lookup_rule_table,
    opcode_method_pair_use_table, opcode_tir_verify_attr_rule_table,
};
use super::ops::{AttrValue, OpCode, OpPayload, TirOp};
use super::types::TirType;
use super::values::ValueId;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A single verification error with location context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    /// Block where the error was detected (if applicable).
    pub block: Option<BlockId>,
    /// Op index within the block (if applicable).
    pub op_index: Option<usize>,
    /// Human-readable description.
    pub message: String,
}

impl VerifyError {
    fn func(msg: impl Into<String>) -> Self {
        Self {
            block: None,
            op_index: None,
            message: msg.into(),
        }
    }

    fn block(bid: BlockId, msg: impl Into<String>) -> Self {
        Self {
            block: Some(bid),
            op_index: None,
            message: msg.into(),
        }
    }

    fn op(bid: BlockId, op_idx: usize, msg: impl Into<String>) -> Self {
        Self {
            block: Some(bid),
            op_index: Some(op_idx),
            message: msg.into(),
        }
    }
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.block, self.op_index) {
            (None, _) => write!(f, "[func] {}", self.message),
            (Some(bid), None) => write!(f, "[^{}] {}", bid, self.message),
            (Some(bid), Some(idx)) => write!(f, "[^{} op#{}] {}", bid, idx, self.message),
        }
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Verify that `func` satisfies all TIR well-formedness invariants.
///
/// Returns `Ok(())` if the function is valid, or `Err(errors)` with a
/// non-empty list of all violations found.
pub fn verify_function(func: &TirFunction) -> Result<(), Vec<VerifyError>> {
    let mut errors = Vec::new();
    if let Err(shape_errors) = verify_operation_shapes(func) {
        errors.extend(shape_errors);
    }
    verify_entry_block(func, &mut errors);
    verify_no_duplicate_values(func, &mut errors);
    verify_op_attributes(func, &mut errors);
    verify_terminators(func, &mut errors);
    verify_block_args(func, &mut errors);
    verify_ssa(func, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

// ---------------------------------------------------------------------------
// Check 1: entry block exists
// ---------------------------------------------------------------------------

fn verify_entry_block(func: &TirFunction, errors: &mut Vec<VerifyError>) {
    if !func.blocks.contains_key(&func.entry_block) {
        errors.push(VerifyError::func(format!(
            "entry block ^{} does not exist in blocks map",
            func.entry_block
        )));
    }
    // A clone's proven entry types: none, or one exact scalar (or DynBox)
    // per parameter (design 78, slice 3).
    let exact = &func.exact_param_types;
    if !exact.is_empty() && exact.len() != func.param_names.len() {
        errors.push(VerifyError::func(format!(
            "exact_param_types names {} of {} parameters",
            exact.len(),
            func.param_names.len()
        )));
    }
    for ty in exact {
        if !matches!(
            ty,
            TirType::DynBox
                | TirType::I64
                | TirType::BigInt
                | TirType::Bool
                | TirType::F64
                | TirType::Str
                | TirType::None
                // A type flow class context (design 78, 3.2): an instance of
                // exactly one class statement.
                | TirType::Class(_)
        ) {
            errors.push(VerifyError::func(format!(
                "exact_param_types holds {ty:?}, which is neither an exact scalar nor an exact class"
            )));
        }
    }
}

// ---------------------------------------------------------------------------
// Check 2: no duplicate ValueIds
// ---------------------------------------------------------------------------

fn verify_no_duplicate_values(func: &TirFunction, errors: &mut Vec<VerifyError>) {
    let mut defined: HashSet<ValueId> = HashSet::default();

    for (bid, block) in &func.blocks {
        // Block arguments count as definitions.
        for arg in &block.args {
            if !defined.insert(arg.id) {
                errors.push(VerifyError::block(
                    *bid,
                    format!("duplicate definition of {}", arg.id),
                ));
            }
        }
        // Op results count as definitions.
        for (op_idx, op) in block.ops.iter().enumerate() {
            for result in &op.results {
                if !defined.insert(*result) {
                    errors.push(VerifyError::op(
                        *bid,
                        op_idx,
                        format!("duplicate definition of {}", result),
                    ));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Check 3: op-level attribute and operand validation
// ---------------------------------------------------------------------------

/// Shared generated shape admission, also usable before a target mutates its
/// output module. No whole-function SSA or program-closure assumptions apply.
pub fn verify_operation_shapes(func: &TirFunction) -> Result<(), Vec<VerifyError>> {
    let mut errors = Vec::new();
    let mut identity_places = None;
    for (bid, block) in &func.blocks {
        for (op_index, op) in block.ops.iter().enumerate() {
            if let Err(error) = super::ops::validate_op_attr_keys(
                op.opcode,
                op.origin,
                op.attrs.keys().map(String::as_str),
            ) {
                errors.push(VerifyError::op(*bid, op_index, error));
                continue;
            }
            if op.name_id().is_some()
                && !super::op_kinds_generated::opcode_has_ssa_name_table(op.opcode)
            {
                errors.push(VerifyError::op(
                    *bid,
                    op_index,
                    "this opcode cannot carry a name",
                ));
                continue;
            }
            if op
                .python_signature()
                .is_some_and(|sig| !sig.is_well_formed())
            {
                errors.push(VerifyError::op(*bid, op_index, "invalid Python signature"));
            }
            if let Some(names) = op.keyword_names() {
                if !names.is_well_formed()
                    || op
                        .keyword_call_callee_words()
                        .is_none_or(|words| op.operands.len() < words + names.len())
                    || op.argument_custody.is_empty()
                    || op
                        .argument_custody
                        .contains(&crate::ParameterCustody::Borrowed)
                {
                    errors.push(VerifyError::op(
                        *bid,
                        op_index,
                        "invalid keyword call operands",
                    ));
                }
            } else if op.origin == Some(crate::OpKind::CallKeywords) {
                errors.push(VerifyError::op(*bid, op_index, "keyword call has no names"));
            }
            if op.has_checked_invocation_binding()
                && super::call_targets::bound_invocation(&block.ops[..op_index], op).is_none()
            {
                errors.push(VerifyError::op(
                    *bid,
                    op_index,
                    "checked invocation must observe its compiled call's physical result",
                ));
                continue;
            }
            if let Some(index) = op.spliced_frame_identity_operand() {
                let places = identity_places.get_or_insert_with(|| {
                    func.blocks
                        .values()
                        .flat_map(|block| &block.ops)
                        .filter(|op| op.opcode == OpCode::SplicedFrameSlot)
                        .flat_map(|op| op.results.iter().copied())
                        .collect::<HashSet<_>>()
                });
                if !op.operands.get(index).is_some_and(|id| places.contains(id)) {
                    errors.push(VerifyError::op(
                        *bid,
                        op_index,
                        "spliced frame identity must borrow its activation's stack place",
                    ));
                    continue;
                }
            }

            let facts = op.definition_facts();
            if let Some(method) = &facts.exact_method
                && let Err(error) = method.validate_tir(op, func.names())
            {
                errors.push(VerifyError::op(*bid, op_index, error));
                continue;
            }
            if let Some(owners) = &facts.super_owners
                && let Err(error) = owners.validate_tir(op, func.names())
            {
                errors.push(VerifyError::op(*bid, op_index, error));
                continue;
            }
            let original_kind = op.origin;
            let kind = if op.opcode == super::ops::OpCode::Copy
                || (op.opcode == super::ops::OpCode::Call
                    && original_kind.is_some_and(|kind| {
                        super::op_kinds_generated::kind_to_opcode_table(kind) == Some(op.opcode)
                    })) {
                original_kind.or_else(|| opcode_canonical_kind_table(op.opcode))
            } else {
                opcode_canonical_kind_table(op.opcode)
            };
            let value = if super::op_kinds_generated::opcode_has_exception_label_table(op.opcode) {
                op.exception_label()
            } else if super::ops::has_field_offset(op.opcode, op.origin) {
                op.field_offset()
            } else if let Some(value) = op.payload.activation_wire_value() {
                Some(value)
            } else {
                match op.attrs.get("value") {
                    Some(AttrValue::Int(value)) => Some(*value),
                    Some(AttrValue::Str(_) | AttrValue::Bool(_) | AttrValue::Bytes(_)) | None => {
                        None
                    }
                }
            };
            let symbol = if super::op_kinds_generated::opcode_has_ssa_name_table(op.opcode) {
                op.name(func.names())
            } else {
                match op.attrs.get("s_value") {
                    Some(AttrValue::Str(symbol)) => Some(symbol.as_str()),
                    _ => None,
                }
            };
            if let Some(kind) = kind {
                if let Err(error) =
                    crate::ir_schema::validate_op_shape(kind, Some(op.operands.len()), value)
                {
                    errors.push(VerifyError::op(*bid, op_index, error.to_string()));
                    continue;
                }
                // Malformed wire shapes own diagnostic precedence; do not
                // diagnose the payload of a carrier already rejected above.
                if let Err(error) = crate::ir_schema::validate_program_slot_symbol(kind, symbol) {
                    errors.push(VerifyError::op(*bid, op_index, error.to_string()));
                    continue;
                }
            }
            // Class statement identity follows the wire spelling, which a typed
            // carrier (LoadAttr for `guarded_field_get`) keeps as its origin.
            let class_definition = op
                .routing()
                .class_definition
                .as_ref()
                .map(|definition| definition.symbol(func.names()));
            if facts.stable_instance_class
                && !matches!(
                    op.opcode,
                    OpCode::ObjectNewBound | OpCode::ObjectAllocPlanned
                )
            {
                errors.push(VerifyError::op(
                    *bid,
                    op_index,
                    "stable_instance_class must be carried by an allocation",
                ));
                continue;
            }
            if facts.release_plan.is_some()
                && !matches!(
                    op.opcode,
                    OpCode::ObjectNewBound | OpCode::ObjectAllocPlanned
                )
            {
                errors.push(VerifyError::op(
                    *bid,
                    op_index,
                    "release_plan requires an allocation",
                ));
                continue;
            }
            if facts.exact_field_slots.is_some()
                && original_kind.or(kind) != Some(crate::OpKind::ClassSetDefinition)
            {
                errors.push(VerifyError::op(
                    *bid,
                    op_index,
                    "exact_field_slots requires a class definition stamp",
                ));
                continue;
            }
            match original_kind.or(kind) {
                Some(kind) => {
                    let init_once_cell = class_definition.is_some()
                        && matches!(op.opcode, OpCode::ModuleGetGlobal | OpCode::StaticCellLoad)
                        && op
                            .global_slot()
                            .is_some_and(|slot| slot.cell && slot.init_once);
                    if let Err(error) = crate::ir_schema::validate_class_definition_symbol(
                        kind,
                        class_definition,
                        init_once_cell,
                    ) {
                        errors.push(VerifyError::op(*bid, op_index, error.to_string()));
                        continue;
                    }
                }
                None if class_definition.is_some() => {
                    errors.push(VerifyError::op(
                        *bid,
                        op_index,
                        format!(
                            "{:?} forbids `class_definition`; it has no wire class identity",
                            op.opcode
                        ),
                    ));
                    continue;
                }
                None => {}
            }
            if let Err(error) = crate::literal_payload::validate_tir_literal(op) {
                errors.push(VerifyError::op(*bid, op_index, error));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn verify_op_attributes(func: &TirFunction, errors: &mut Vec<VerifyError>) {
    for (bid, block) in &func.blocks {
        for (op_idx, op) in block.ops.iter().enumerate() {
            if !op.argument_custody.is_empty()
                && let Err(error) = crate::ir_schema::validate_custody_projection(
                    &op.argument_custody,
                    op.operands.len(),
                    "TIR argument custody",
                )
            {
                errors.push(VerifyError::op(*bid, op_idx, error));
                continue;
            }
            if let Some(index) = op.simple_ir_var().and_then(|var| var.operand_index())
                && index >= op.operands.len()
            {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    "SimpleIR variable operand index is out of bounds",
                ));
            }
            if !opcode_accepts_operand_count(op.opcode, op.operands.len()) {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    format!(
                        "{:?} has invalid operand count {}",
                        op.opcode,
                        op.operands.len()
                    ),
                ));
            }
            if let Some(candidate) = op.definition_facts().runtime_candidate
                && !(op.opcode == OpCode::Call
                    && op.origin == Some(crate::OpKind::CallFunc)
                    && op.argument_custody().is_some()
                    && super::call_targets::positional_runtime_candidate(
                        candidate,
                        op.operands.len(),
                    )
                    .is_some())
            {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    "invalid runtime candidate on owned positional call",
                ));
            }
            match (op.opcode, op.runtime) {
                (OpCode::CallRuntime, None) => errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    "CallRuntime requires its typed runtime entry",
                )),
                (OpCode::CallRuntime, Some(runtime)) => {
                    if !runtime.is_word_signature() {
                        errors.push(VerifyError::op(
                            *bid,
                            op_idx,
                            format!(
                                "CallRuntime of {} needs an all-word signature",
                                runtime.symbol()
                            ),
                        ));
                    }
                    let results = usize::from(runtime.returns_word());
                    // A machine helper may discard its raw return register.
                    // Owning word results still require an SSA definition.
                    let discarded_raw = op.results.is_empty()
                        && runtime.result()
                            == crate::runtime_fn_generated::RuntimeReturnContract::RawBits;
                    if op.operands.len() != runtime.params()
                        || (op.results.len() != results && !discarded_raw)
                    {
                        errors.push(VerifyError::op(
                            *bid,
                            op_idx,
                            format!(
                                "CallRuntime of {} takes {} operands and makes {} results, not {} and {}",
                                runtime.symbol(),
                                runtime.params(),
                                results,
                                op.operands.len(),
                                op.results.len()
                            ),
                        ));
                    }
                }
                (_, Some(runtime)) if !names_runtime_target(op, func.names(), runtime) => errors
                    .push(VerifyError::op(
                        *bid,
                        op_idx,
                        format!(
                            "{:?} carries runtime entry {} but names no such call target",
                            op.opcode,
                            runtime.symbol()
                        ),
                    )),
                (_, Some(_)) => {}
                (_, None) => {}
            }
            if op.callee.is_some() {
                // A typed callee belongs only to a generated function reference,
                // and replaces its spelling (HF-847 slice 1, I2).
                // Late TIR operations can name a compiled function directly.
                if !opcode_is_late_compiled_function_reference_table(op.opcode)
                    && op.function_reference_role() == crate::FunctionReferenceRole::None
                {
                    errors.push(VerifyError::op(
                        *bid,
                        op_idx,
                        format!(
                            "{:?} carries a callee but references no function",
                            op.opcode
                        ),
                    ));
                }
                if op.attrs.contains_key("s_value") {
                    errors.push(VerifyError::op(
                        *bid,
                        op_idx,
                        format!("{:?} carries both a callee and `s_value`", op.opcode),
                    ));
                }
            } else if op.opcode == OpCode::StringLiteralCellReady {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    "StringLiteralCellReady requires a typed function provider",
                ));
            } else if op.function_reference_role() == crate::FunctionReferenceRole::Required {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    format!("{:?} requires its admitted callee", op.opcode),
                ));
            }
            if op.opcode == OpCode::StringLiteralCellReady
                && op.payload.literal_bytes_value().is_none()
            {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    "StringLiteralCellReady requires the source literal bytes",
                ));
            }
            if op.opcode == OpCode::CheckException && op.exception_edge_kind().is_none() {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    "exceptional check requires a typed Origin or Unwind source",
                ));
            }
            if op.exception_source_kind().is_some() && op.opcode == OpCode::CheckException {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    "exception producer requires a typed source kind separate from check edge kind",
                ));
            }
            // Each payload variant belongs to its opcodes alone.
            let payload_admitted = match op.payload {
                OpPayload::None => true,
                OpPayload::Int(_) => op.opcode == OpCode::ConstInt,
                OpPayload::Bool(_) => op.opcode == OpCode::ConstBool,
                OpPayload::ExceptionLabel(_) => {
                    super::op_kinds_generated::opcode_has_exception_label_table(op.opcode)
                }
                OpPayload::FieldOffset(_) => super::ops::has_field_offset(op.opcode, op.origin),
                OpPayload::FrameEntry(value)
                | OpPayload::FrameHome(value)
                | OpPayload::PublishLocation(value)
                | OpPayload::ActivationSlot(value)
                | OpPayload::ResumeState(value) => {
                    OpPayload::activation(op.opcode, op.origin, value).as_ref() == Some(&op.payload)
                }
                OpPayload::Star(_) => op.opcode == OpCode::UnpackStar,
                OpPayload::OwnedLiteral(_) => {
                    op.opcode == OpCode::StringLiteralCellReady
                        || super::op_kinds_generated::opcode_owned_literal_payload_kind_table(
                            op.opcode,
                        )
                        .is_some()
                }
                OpPayload::FloatBits(_) => {
                    op.opcode == OpCode::ConstFloat
                        || (op.opcode == OpCode::Copy
                            && op.origin.is_some_and(|kind| {
                                super::op_kinds_generated::kind_to_opcode_table(kind).is_none()
                            }))
                }
            };
            if !payload_admitted {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    format!(
                        "{:?} op carries a payload it does not take: {:?}",
                        op.opcode, op.payload
                    ),
                ));
            }
            let frame_admission = op.frame_admission();
            if !frame_admission.is_empty()
                && (!matches!(
                    op.opcode,
                    OpCode::FrameEntryAdmits | OpCode::FrameRegionAdmits
                ) || !frame_admission.reservation.is_well_formed()
                    || (frame_admission.callable_admitted && op.opcode != OpCode::FrameEntryAdmits))
            {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    "invalid typed frame admission",
                ));
            }
            // Check required attributes per opcode.
            // String, bytes and bigint payloads are admitted by the shared
            // literal authority in verify_operation_shapes. Numeric constant
            // attribute handling remains separate from this generated table.
            match opcode_tir_verify_attr_rule_table(op.opcode) {
                TirVerifyAttrRule::CallCallee if !op_has_call_callee(op, func.names()) => {
                    // Direct calls carry a symbol; opaque calls carry a
                    // callable operand. Native direct symbols may have no
                    // operands, and builtins retain their own dispatch form.
                    errors.push(VerifyError::op(
                        *bid,
                        op_idx,
                        format!("{:?} op has no callee for its call target role", op.opcode),
                    ));
                }
                TirVerifyAttrRule::CallMethod
                    if op.name_id().is_none() && op.callee.is_none() && op.operands.is_empty() =>
                {
                    errors.push(VerifyError::op(
                        *bid,
                        op_idx,
                        "CallMethod op has no method (attr or operand)",
                    ));
                }
                TirVerifyAttrRule::MethodLoad
                    if op.name(func.names()).is_none_or(str::is_empty) =>
                {
                    errors.push(VerifyError::op(
                        *bid,
                        op_idx,
                        format!("{:?} op has no attribute name", op.opcode),
                    ));
                }
                TirVerifyAttrRule::UnpackShape => {
                    // The results are the arity: one authority, no attr.
                    // UnpackStar also needs a star that fits the results.
                    let star_fits = match (op.opcode, &op.payload) {
                        (OpCode::UnpackStar, OpPayload::Star(shape)) => {
                            shape.after(op.results.len()).is_some()
                        }
                        (OpCode::UnpackStar, _) => false,
                        _ => true,
                    };
                    if op.operands.len() != 1 || !star_fits {
                        errors.push(VerifyError::op(
                            *bid,
                            op_idx,
                            format!(
                                "{:?} requires one operand and a star that fits its results (operands={}, results={}, payload={:?})",
                                op.opcode,
                                op.operands.len(),
                                op.results.len(),
                                op.payload,
                            ),
                        ));
                    }
                }
                _ => {}
            }
            if op.is_async_work_poll() && !op.can_carry_async_work_poll() {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    format!("{:?} op cannot carry the async_work_poll marker", op.opcode),
                ));
            }
            verify_native_callable(*bid, op_idx, op, func.names(), errors);

            // Semantic arity remains fixed for inference; binding admission also
            // accounts for the registry's explicitly discardable result family.
            let expected_results = opcode_fixed_result_count_table(op.opcode);

            if let Some(expected) = expected_results
                && !opcode_accepts_result_count(op.opcode, op.results.len())
            {
                errors.push(VerifyError::op(
                    *bid,
                    op_idx,
                    format!(
                        "{:?} op has {} results but expected {}",
                        op.opcode,
                        op.results.len(),
                        expected
                    ),
                ));
            }
        }
    }
}

fn op_has_call_callee(op: &super::ops::TirOp, names: &TirNameInterner) -> bool {
    use super::op_kinds_generated::{SimpleIrCallTargetRole, simpleir_call_target_role};

    // Admit exactly the builtin identity and argument convention consumed by
    // lowering and analysis; attribute or operand presence is not authority.
    if op.opcode == super::ops::OpCode::CallBuiltin {
        return op.builtin_call(names).is_some();
    }
    if super::call_targets::direct_callee(op).is_some() || op.runtime.is_some() {
        return true;
    }
    let kind = op.origin.unwrap_or(crate::OpKind::Call);
    if simpleir_call_target_role(kind) != Some(SimpleIrCallTargetRole::Opaque) {
        return false;
    }
    // The native ABI validator below checks the complete metadata and arity.
    // Only invoke_ffi can replace its callable operand with a native symbol.
    !op.operands.is_empty()
        || (kind == crate::OpKind::InvokeFfi
            && op.routing().native_callable_binding == Some(NativeCallableBinding::DirectSymbol)
            && op
                .routing()
                .native_callable_symbol
                .as_ref()
                .is_some_and(|symbol| !names.resolve(*symbol).is_empty()))
}

fn push_native_callable_error(
    errors: &mut Vec<VerifyError>,
    bid: BlockId,
    op_idx: usize,
    message: impl Into<String>,
) {
    errors.push(VerifyError::op(bid, op_idx, message));
}

fn verify_native_callable(
    bid: BlockId,
    op_idx: usize,
    op: &super::ops::TirOp,
    names: &TirNameInterner,
    errors: &mut Vec<VerifyError>,
) {
    let routing = op.routing();
    if matches!(
        op.opcode,
        super::ops::OpCode::CallNative | super::ops::OpCode::NativeSymbolAddr
    ) {
        if routing.native_callable_export.is_some()
            || routing.native_callable_binding.is_some()
            || !routing.native_symbol_target().is_some_and(|(symbol, _)| {
                let spelling = names.resolve(symbol);
                !spelling.trim().is_empty() && !spelling.chars().any(char::is_control)
            })
        {
            push_native_callable_error(
                errors,
                bid,
                op_idx,
                "lowered native operation requires its symbol and ABI in typed routing",
            );
        }
        return;
    }
    if !routing.has_native_callable() {
        return;
    }

    if op.opcode != super::ops::OpCode::Call || op.origin != Some(crate::OpKind::InvokeFfi) {
        push_native_callable_error(
            errors,
            bid,
            op_idx,
            "native callable metadata belongs only on invoke_ffi call ops",
        );
    }

    let Some(export_name) = routing
        .native_callable_export
        .as_ref()
        .map(|&name| names.resolve(name))
    else {
        push_native_callable_error(
            errors,
            bid,
            op_idx,
            "invoke_ffi native callable export requires native_callable_export",
        );
        return;
    };
    if export_name.trim().is_empty() || export_name.chars().any(char::is_control) {
        push_native_callable_error(
            errors,
            bid,
            op_idx,
            "invoke_ffi native_callable_export must be nonempty and printable",
        );
    }

    let Some(binding) = routing.native_callable_binding else {
        push_native_callable_error(
            errors,
            bid,
            op_idx,
            format!(
                "invoke_ffi native callable export `{export_name}` requires native_callable_binding"
            ),
        );
        return;
    };
    let Some(parsed_abi) = routing.native_callable_abi else {
        push_native_callable_error(
            errors,
            bid,
            op_idx,
            format!(
                "invoke_ffi native callable export `{export_name}` requires native_callable_abi"
            ),
        );
        return;
    };
    let abi = parsed_abi.token();

    if binding == NativeCallableBinding::ModuleAttr && parsed_abi.requires_direct_symbol_binding() {
        push_native_callable_error(
            errors,
            bid,
            op_idx,
            format!(
                "invoke_ffi native callable export `{export_name}` uses module_attr direct-symbol ABI `{abi}`"
            ),
        );
    }

    if binding == NativeCallableBinding::DirectSymbol {
        let Some(symbol) = routing
            .native_callable_symbol
            .as_ref()
            .map(|&name| names.resolve(name))
        else {
            push_native_callable_error(
                errors,
                bid,
                op_idx,
                format!(
                    "invoke_ffi native callable export `{export_name}` direct_symbol requires native_callable_symbol"
                ),
            );
            return;
        };
        if symbol.trim().is_empty() || symbol.chars().any(char::is_control) {
            push_native_callable_error(
                errors,
                bid,
                op_idx,
                "invoke_ffi native_callable_symbol must be nonempty and printable",
            );
        }
    }

    if let Some(fixed_payload_arity) = parsed_abi.fixed_arity() {
        let expected =
            fixed_payload_arity + usize::from(binding == NativeCallableBinding::ModuleAttr);
        if op.operands.len() != expected {
            push_native_callable_error(
                errors,
                bid,
                op_idx,
                format!(
                    "invoke_ffi native callable export `{export_name}` with ABI `{abi}` has {} operand(s), expected {expected}",
                    op.operands.len()
                ),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Check 4: every block has a well-formed terminator (block exists in function)
// ---------------------------------------------------------------------------

fn verify_terminators(func: &TirFunction, errors: &mut Vec<VerifyError>) {
    for (bid, block) in &func.blocks {
        match &block.terminator {
            Terminator::Branch { target, .. } => {
                if !func.blocks.contains_key(target) {
                    errors.push(VerifyError::block(
                        *bid,
                        format!("branch target ^{} does not exist", target),
                    ));
                }
            }
            Terminator::CondBranch {
                then_block,
                else_block,
                ..
            } => {
                if !func.blocks.contains_key(then_block) {
                    errors.push(VerifyError::block(
                        *bid,
                        format!("cond_branch then_block ^{} does not exist", then_block),
                    ));
                }
                if !func.blocks.contains_key(else_block) {
                    errors.push(VerifyError::block(
                        *bid,
                        format!("cond_branch else_block ^{} does not exist", else_block),
                    ));
                }
            }
            Terminator::Switch { cases, default, .. }
            | Terminator::StateDispatch { cases, default, .. } => {
                if !func.blocks.contains_key(default) {
                    errors.push(VerifyError::block(
                        *bid,
                        format!("switch default block ^{} does not exist", default),
                    ));
                }
                for (case_val, target, _) in cases {
                    if !func.blocks.contains_key(target) {
                        errors.push(VerifyError::block(
                            *bid,
                            format!("switch case {} target ^{} does not exist", case_val, target),
                        ));
                    }
                }
            }
            Terminator::Return { values } => {
                if !func.return_abi.returns_value() && !values.is_empty() {
                    errors.push(VerifyError::block(
                        *bid,
                        "value return through a void function ABI",
                    ));
                }
                if values.len() > 1 {
                    errors.push(VerifyError::block(
                        *bid,
                        format!(
                            "Python function return carries at most one object, found {} values",
                            values.len()
                        ),
                    ));
                }
            }
            Terminator::Unwind | Terminator::Unreachable => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Loaded method pairs: `self_or_null` is visible only to its consuming boundary
// ---------------------------------------------------------------------------

/// A pair's validity, or the pairs it is valid by (one per reachable binding
/// edge into the block whose argument it expands).
enum PairRule {
    Valid,
    Invalid,
    Edges(Vec<(ValueId, ValueId)>),
}

/// A method load's second result is CPython's `self` or NULL. NULL is a
/// sentinel word, not a Python value, so no operation may observe it except
/// operand 1 of `CallLoadedMethod` or `CallargsPushMethodReceiver`. Edges may carry it: a terminator or an
/// exception transfer binds it to a block argument, which then carries the
/// same word. Drop insertion may release it (`DecRef` of the sentinel is a
/// no-op). The frontend emits one call per load; the number of call
/// operations is not fixed afterwards, because unreachable-code removal can
/// delete the call and block cloning (versioning, peeling) can copy it onto
/// disjoint paths.
///
/// A call's operands 0 and 1 are one pair: on every path they are the
/// callable and `self_or_null` of one load execution (HF-1043). The pair is
/// the typed value checked, never each word alone. A pair is valid when it
/// is one load's two results, or when it expands at the block that binds
/// one of its words: both words are arguments of that block, or the other
/// word's definition reaches the block's entry, and every reachable edge into
/// the block binds a valid pair. This is the greatest fixpoint, so a pair
/// carried around a loop is valid. SSA repair merges both words of one load
/// over the same edges, so a versioned loop whose clone's pair joins the
/// original's keeps a valid pair; a callable and `self` of different loads,
/// a pair swapped on one edge, or a word merged with another value is not.
/// `CallargsPushMethodReceiver` takes only the `self_or_null` word: it must be
/// the second word of some valid pair.
fn verify_loaded_method_pairs(
    func: &TirFunction,
    dom: &ProgramPointDominance,
    definitions: &HashMap<ValueId, (BlockId, Option<usize>)>,
    errors: &mut Vec<VerifyError>,
) {
    // Structural checks visit dead blocks, but their retained instructions
    // cannot observe a sentinel or add an executable pair binding.
    let executable = || {
        func.blocks
            .iter()
            .filter(|(bid, _)| dom.is_reachable(**bid))
    };
    // Each method load's results; the second words may hold the sentinel.
    let mut loads: HashMap<ValueId, (BlockId, usize)> = HashMap::default();
    let mut reaching: HashMap<ValueId, BTreeSet<(BlockId, usize)>> = HashMap::default();
    let mut has_consumer = false;
    for (bid, block) in executable() {
        for (op_idx, op) in block.ops.iter().enumerate() {
            has_consumer |= opcode_method_pair_use_table(op.opcode) != MethodPairUse::None;
            if opcode_method_lookup_rule_table(op.opcode) != MethodLookupRule::None
                && let [callable, self_or_null] = op.results[..]
            {
                loads.insert(callable, (*bid, op_idx));
                loads.insert(self_or_null, (*bid, op_idx));
                reaching.insert(self_or_null, BTreeSet::from([(*bid, op_idx)]));
            }
        }
    }
    if reaching.is_empty() && !has_consumer {
        return;
    }
    // Every reachable edge that binds block arguments: terminators and
    // exception transfers that leave through their edge. The entry block's
    // arguments are the function's parameters, bound by the call.
    let exception_targets = dominators::exception_label_to_block(func);
    let mut incoming: HashMap<BlockId, Vec<Vec<ValueId>>> = HashMap::default();
    for (_, block) in executable() {
        for op in &block.ops {
            if dominators::exception_edge_binds_handler_arguments(op.opcode)
                && let Some(target) = dominators::exception_transfer_target(op, &exception_targets)
            {
                incoming
                    .entry(target)
                    .or_default()
                    .push(op.exception_payload().to_vec());
            }
        }
        block.terminator.for_each_edge(|target, args| {
            incoming.entry(target).or_default().push(args.to_vec());
        });
    }

    // `reaching`: the loads whose `self_or_null` word each value may hold.
    loop {
        let mut changed = false;
        for (target, edges) in &incoming {
            let Some(block) = func.blocks.get(target) else {
                continue;
            };
            for args in edges {
                for (arg, value) in block.args.iter().zip(args) {
                    let Some(from) = reaching.get(value).cloned() else {
                        continue;
                    };
                    let into = reaching.entry(arg.id).or_default();
                    let before = into.len();
                    into.extend(from);
                    changed |= into.len() != before;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let argument_position = |value: ValueId| -> Option<(BlockId, usize)> {
        let &(block, None) = definitions.get(&value)? else {
            return None;
        };
        if block == func.entry_block {
            return None;
        }
        func.blocks[&block]
            .args
            .iter()
            .position(|arg| arg.id == value)
            .map(|position| (block, position))
    };
    let reaches_entry = |value: ValueId, block: BlockId| {
        definitions.get(&value).is_some_and(|&(def_block, def_op)| {
            dom.definition_available(def_block, def_op, block, 0)
        })
    };
    let rule = |(callable, self_or_null): (ValueId, ValueId)| -> PairRule {
        if let (Some(left), Some(right)) = (loads.get(&callable), loads.get(&self_or_null))
            && left == right
            && func.blocks[&left.0].ops[left.1].results[..] == [callable, self_or_null]
        {
            return PairRule::Valid;
        }
        let expand = |block: BlockId, callable_at: Option<usize>, self_at: Option<usize>| {
            let pairs: Option<Vec<_>> = incoming
                .get(&block)
                .into_iter()
                .flatten()
                .map(|args| {
                    Some((
                        callable_at.map_or(Some(callable), |i| args.get(i).copied())?,
                        self_at.map_or(Some(self_or_null), |i| args.get(i).copied())?,
                    ))
                })
                .collect();
            pairs.map_or(PairRule::Invalid, PairRule::Edges)
        };
        match (argument_position(callable), argument_position(self_or_null)) {
            (Some((left, i)), Some((right, j))) if left == right => expand(left, Some(i), Some(j)),
            (_, Some((block, j))) if reaches_entry(callable, block) => expand(block, None, Some(j)),
            (Some((block, i)), _) if reaches_entry(self_or_null, block) => {
                expand(block, Some(i), None)
            }
            _ => PairRule::Invalid,
        }
    };

    // The pairs each consumer needs, then every pair they expand into.
    let mut candidates: Vec<(ValueId, ValueId)> = Vec::new();
    for (_, block) in executable() {
        for op in &block.ops {
            match (opcode_method_pair_use_table(op.opcode), &op.operands[..]) {
                (MethodPairUse::Pair, [callable, self_or_null, ..]) => {
                    candidates.push((*callable, *self_or_null));
                }
                (MethodPairUse::SelfWord, [_, self_or_null, ..]) => {
                    if let Some((block, j)) = argument_position(*self_or_null) {
                        for (i, arg) in func.blocks[&block].args.iter().enumerate() {
                            if i != j {
                                candidates.push((arg.id, *self_or_null));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut rules: HashMap<(ValueId, ValueId), PairRule> = HashMap::default();
    let mut users: HashMap<(ValueId, ValueId), Vec<(ValueId, ValueId)>> = HashMap::default();
    while let Some(pair) = candidates.pop() {
        if rules.contains_key(&pair) {
            continue;
        }
        let pair_rule = rule(pair);
        if let PairRule::Edges(needed) = &pair_rule {
            for &need in needed {
                users.entry(need).or_default().push(pair);
                candidates.push(need);
            }
        }
        rules.insert(pair, pair_rule);
    }
    // Greatest fixpoint: assume every expanded pair valid, then retract each
    // that needs a retracted or invalid pair.
    let mut invalid: HashSet<(ValueId, ValueId)> = rules
        .iter()
        .filter(|(_, rule)| matches!(rule, PairRule::Invalid))
        .map(|(pair, _)| *pair)
        .collect();
    let mut retracted: Vec<(ValueId, ValueId)> = invalid.iter().copied().collect();
    while let Some(pair) = retracted.pop() {
        for user in users.get(&pair).into_iter().flatten() {
            if invalid.insert(*user) {
                retracted.push(*user);
            }
        }
    }
    let valid = |pair: (ValueId, ValueId)| rules.contains_key(&pair) && !invalid.contains(&pair);
    // The first pair, through the expansion edges, that is not one load's
    // results: the diagnostic names the edge that broke the pair.
    let broken_leaf = |pair: (ValueId, ValueId)| {
        let mut seen = HashSet::default();
        let mut work = vec![pair];
        while let Some(pair) = work.pop() {
            if !seen.insert(pair) {
                continue;
            }
            match rules.get(&pair) {
                Some(PairRule::Edges(needed)) => {
                    work.extend(needed.iter().copied().filter(|need| invalid.contains(need)));
                }
                _ => return pair,
            }
        }
        pair
    };

    // Ordinary lookup of a proven function returns two owned Python
    // objects. Its second word is the receiver captured at lookup, even if
    // the original home changes during argument evaluation. A generic load
    // or a super lookup may still produce the sentinel.
    let may_be_null = |value: &ValueId| {
        reaching.get(value).is_some_and(|loads| {
            loads.iter().any(|&(block, i)| {
                let load = &func.blocks[&block].ops[i];
                !(matches!(load.opcode, OpCode::LoadMethod | OpCode::LoadSpecialMethod)
                    && load.proven_target())
            })
        })
    };
    let loaded = |value: &ValueId| reaching.contains_key(value);
    for (bid, block) in executable() {
        for (op_idx, op) in block.ops.iter().enumerate() {
            if op.opcode == OpCode::DecRef || dominators::is_exception_transfer_edge(op.opcode) {
                continue;
            }
            let observed = match opcode_method_pair_use_table(op.opcode) {
                MethodPairUse::SelfWord => {
                    match op.operands.get(1).copied() {
                    Some(value) if loaded(&value) => {
                        let paired = loads.contains_key(&value)
                            || argument_position(value).is_some_and(|(block, j)| {
                                func.blocks[&block]
                                    .args
                                    .iter()
                                    .enumerate()
                                    .any(|(i, arg)| i != j && valid((arg.id, value)))
                            })
                            || argument_position(value).is_some_and(|(block, _)| {
                                incoming.get(&block).is_none_or(Vec::is_empty)
                            });
                        if !paired {
                            errors.push(VerifyError::op(
                                *bid,
                                op_idx,
                                "CallargsPushMethodReceiver operand 1 is not the self_or_null of one method load on every path",
                            ));
                        }
                    }
                    _ => errors.push(VerifyError::op(
                        *bid,
                        op_idx,
                        "CallargsPushMethodReceiver operand 1 must be a method load's self_or_null",
                    )),
                }
                    op.operands.iter().take(1).copied().collect()
                }
                MethodPairUse::Pair => {
                    match (op.operands.first().copied(), op.operands.get(1).copied()) {
                        (Some(callable), Some(self_or_null)) if loaded(&self_or_null) => {
                            if !valid((callable, self_or_null)) {
                                let (leaf_callable, leaf_self) =
                                    broken_leaf((callable, self_or_null));
                                errors.push(VerifyError::op(
                                *bid,
                                op_idx,
                                format!(
                                    "CallLoadedMethod operands 0 and 1 must be the callable and \
                                     self_or_null of one method load on every path; the pair \
                                     ({leaf_callable}, {leaf_self}) on one path is not"
                                ),
                            ));
                            }
                        }
                        _ => errors.push(VerifyError::op(
                            *bid,
                            op_idx,
                            "CallLoadedMethod operand 1 must be a method load's self_or_null",
                        )),
                    }
                    let mut observed = op.operands.clone();
                    if observed.len() > 1 {
                        observed.remove(1);
                    }
                    observed
                }
                MethodPairUse::None => op.operands.clone(),
            };
            for operand in observed {
                if may_be_null(&operand) {
                    errors.push(VerifyError::op(
                        *bid,
                        op_idx,
                        format!("{:?} observes self_or_null {operand}", op.opcode),
                    ));
                }
            }
        }
        if let Some(value) = block_terminator_condition(&block.terminator)
            && may_be_null(&value)
        {
            errors.push(VerifyError::block(
                *bid,
                format!("terminator branches on self_or_null {value}"),
            ));
        }
        if let Terminator::Return { values } = &block.terminator {
            for value in values {
                if may_be_null(value) {
                    errors.push(VerifyError::block(
                        *bid,
                        format!("return observes self_or_null {value}"),
                    ));
                }
            }
        }
    }
}

/// The value a terminator decides on, if it has one.
fn block_terminator_condition(terminator: &Terminator) -> Option<ValueId> {
    match terminator {
        Terminator::CondBranch { cond, .. } => Some(*cond),
        Terminator::Switch { value, .. } => Some(*value),
        // StateDispatch decides on the frame's resume state, not an SSA value.
        Terminator::StateDispatch { .. }
        | Terminator::Branch { .. }
        | Terminator::Return { .. }
        | Terminator::Unwind
        | Terminator::Unreachable => None,
    }
}

// ---------------------------------------------------------------------------
// Check 4: branch arg counts match target block param counts
// ---------------------------------------------------------------------------

fn verify_block_args(func: &TirFunction, errors: &mut Vec<VerifyError>) {
    let arg_count = |bid: &BlockId| -> Option<usize> { func.blocks.get(bid).map(|b| b.args.len()) };
    let exception_targets = dominators::exception_label_to_block(func);

    for (bid, block) in &func.blocks {
        for (op_index, op) in block.ops.iter().enumerate() {
            if !dominators::is_exception_transfer_edge(op.opcode) {
                continue;
            }
            let Some(label) = op.exception_label() else {
                if dominators::exception_edge_binds_handler_arguments(op.opcode) {
                    errors.push(VerifyError::op(
                        *bid,
                        op_index,
                        format!("{:?} requires a typed exception target label", op.opcode),
                    ));
                }
                continue;
            };
            let Some(target) = exception_targets.get(&label) else {
                errors.push(VerifyError::op(
                    *bid,
                    op_index,
                    format!("implicit exception edge label {label} has no unique target block"),
                ));
                continue;
            };
            let Some(expected) = arg_count(target) else {
                errors.push(VerifyError::op(
                    *bid,
                    op_index,
                    format!("implicit exception edge label {label} targets block ^{target} which does not exist"),
                ));
                continue;
            };
            if op.exception_payload().len() != expected {
                errors.push(VerifyError::op(
                    *bid,
                    op_index,
                    format!(
                        "implicit exception edge to ^{} passes {} args but block expects {}",
                        target,
                        op.exception_payload().len(),
                        expected
                    ),
                ));
            }
        }
        match &block.terminator {
            Terminator::Branch { target, args } => {
                if let Some(expected) = arg_count(target)
                    && args.len() != expected
                {
                    errors.push(VerifyError::block(
                        *bid,
                        format!(
                            "branch to ^{} passes {} args but block expects {}",
                            target,
                            args.len(),
                            expected
                        ),
                    ));
                }
            }
            Terminator::CondBranch {
                then_block,
                then_args,
                else_block,
                else_args,
                ..
            } => {
                if let Some(expected) = arg_count(then_block)
                    && then_args.len() != expected
                {
                    errors.push(VerifyError::block(
                        *bid,
                        format!(
                            "cond_branch to ^{} passes {} then_args but block expects {}",
                            then_block,
                            then_args.len(),
                            expected
                        ),
                    ));
                }
                if let Some(expected) = arg_count(else_block)
                    && else_args.len() != expected
                {
                    errors.push(VerifyError::block(
                        *bid,
                        format!(
                            "cond_branch to ^{} passes {} else_args but block expects {}",
                            else_block,
                            else_args.len(),
                            expected
                        ),
                    ));
                }
            }
            Terminator::Switch {
                cases,
                default,
                default_args,
                ..
            }
            | Terminator::StateDispatch {
                cases,
                default,
                default_args,
                ..
            } => {
                if let Some(expected) = arg_count(default)
                    && default_args.len() != expected
                {
                    errors.push(VerifyError::block(
                        *bid,
                        format!(
                            "switch default ^{} passed {} args but block expects {}",
                            default,
                            default_args.len(),
                            expected
                        ),
                    ));
                }
                for (case_val, target, args) in cases {
                    if let Some(expected) = arg_count(target)
                        && args.len() != expected
                    {
                        errors.push(VerifyError::block(
                            *bid,
                            format!(
                                "switch case {} to ^{} passes {} args but block expects {}",
                                case_val,
                                target,
                                args.len(),
                                expected
                            ),
                        ));
                    }
                }
            }
            Terminator::Return { .. } | Terminator::Unwind | Terminator::Unreachable => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Check 5: SSA dominance — every use must be dominated by its definition
// ---------------------------------------------------------------------------

fn verify_ssa(func: &TirFunction, errors: &mut Vec<VerifyError>) {
    // Include every executable exceptional entry at its observation position.
    // Retained, unreachable region labels remain structurally verified above,
    // but do not manufacture execution paths or SSA dominance obligations.
    let dom = ProgramPointDominance::compute_executable(func);
    let mut definitions = HashMap::default();

    for (bid, block) in &func.blocks {
        for arg in &block.args {
            definitions.insert(arg.id, (*bid, None));
        }
        for (op_idx, op) in block.ops.iter().enumerate() {
            for result in &op.results {
                definitions.insert(*result, (*bid, Some(op_idx)));
            }
        }
    }

    // Check every operand use.
    let check_use =
        |bid: BlockId, op_idx: Option<usize>, used: ValueId, errors: &mut Vec<VerifyError>| {
            match definitions.get(&used) {
                None => {
                    let msg = format!("{} used but never defined", used);
                    match op_idx {
                        Some(i) => errors.push(VerifyError::op(bid, i, msg)),
                        None => errors.push(VerifyError::block(bid, msg)),
                    }
                }
                Some(&(def_bid, def_op)) => {
                    let position = op_idx.unwrap_or(usize::MAX);
                    if !dom.definition_available(def_bid, def_op, bid, position) {
                        let msg = if def_bid == bid && def_op.is_some_and(|index| index >= position)
                        {
                            format!(
                                "{} used at op#{} but defined later at op#{}",
                                used,
                                position,
                                def_op.unwrap()
                            )
                        } else {
                            format!(
                                "{} defined in ^{} does not dominate use in ^{}",
                                used, def_bid, bid
                            )
                        };
                        match op_idx {
                            Some(i) => errors.push(VerifyError::op(bid, i, msg)),
                            None => errors.push(VerifyError::block(bid, msg)),
                        }
                    }
                }
            }
        };

    for (bid, block) in &func.blocks {
        // Skip unreachable blocks — their ops may reference values whose
        // definitions no longer dominate them after optimization passes
        // changed the CFG (e.g., SCCP branch folding).
        if !dom.is_reachable(*bid) {
            continue;
        }
        for (op_idx, op) in block.ops.iter().enumerate() {
            for operand in &op.operands {
                check_use(*bid, Some(op_idx), *operand, errors);
            }
        }
        // Check terminator operands.
        match &block.terminator {
            Terminator::Branch { args, .. } => {
                for v in args {
                    check_use(*bid, None, *v, errors);
                }
            }
            Terminator::CondBranch {
                cond,
                then_args,
                else_args,
                ..
            } => {
                check_use(*bid, None, *cond, errors);
                for v in then_args {
                    check_use(*bid, None, *v, errors);
                }
                for v in else_args {
                    check_use(*bid, None, *v, errors);
                }
            }
            Terminator::Switch {
                value,
                cases,
                default_args,
                ..
            } => {
                check_use(*bid, None, *value, errors);
                for (_, _, args) in cases {
                    for v in args {
                        check_use(*bid, None, *v, errors);
                    }
                }
                for v in default_args {
                    check_use(*bid, None, *v, errors);
                }
            }
            Terminator::StateDispatch {
                cases,
                default_args,
                ..
            } => {
                for (_, _, args) in cases {
                    for v in args {
                        check_use(*bid, None, *v, errors);
                    }
                }
                for v in default_args {
                    check_use(*bid, None, *v, errors);
                }
            }
            Terminator::Return { values } => {
                for v in values {
                    check_use(*bid, None, *v, errors);
                }
            }
            Terminator::Unwind | Terminator::Unreachable => {}
        }
    }
    verify_loaded_method_pairs(func, &dom, &definitions, errors);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The operation's call target must authorize its runtime entry. Fixed GPU
/// calls carry their entry directly. Other calls use the existing name and ABI
/// admission rules (HF-821 B1).
fn names_runtime_target(
    op: &TirOp,
    names: &TirNameInterner,
    runtime: crate::runtime_fn_generated::RuntimeFn,
) -> bool {
    if op.opcode == OpCode::CallMethod {
        return op.callee.is_none()
            && matches!(op.name(names), Some(hint)
            if super::call_targets::bound_builtin_method(hint, op.operands.len()) == Some(runtime));
    }
    if op
        .origin
        .and_then(super::call_targets::gpu_runtime_fn_for_simple_kind)
        .is_some()
    {
        return super::call_targets::runtime_call_symbol(op).is_some();
    }
    let target = match op.attrs.get("s_value") {
        Some(AttrValue::Str(symbol)) => symbol.as_str(),
        _ => return false,
    };
    crate::runtime_fn_generated::RuntimeFn::from_symbol(target) == Some(runtime)
        && op.callee.is_none()
        && ((op.opcode == OpCode::AllocTask && runtime.poll_key().is_some())
            || super::call_targets::runtime_call_symbol(op).is_some()
            || matches!(
                op.origin,
                Some(crate::OpKind::BuiltinFunc | crate::OpKind::CallAsync)
            ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OpKind;

    /// A method load's `self_or_null` is a non-object word (HF-216). The
    /// verifier admits it as operand 1 of a call or receiver prefix, as a block
    /// argument carried there, and as a `DecRef` operand, and nowhere else.
    /// A call takes both words of one load, also through a loop header.
    #[test]
    fn loaded_method_self_or_null_reaches_only_its_call() {
        use super::super::blocks::TirBlock;
        use super::super::ops::{OpCode, TirOp};
        use super::super::types::TirType;
        use super::super::values::TirValue;

        enum Shape {
            Direct,
            Prefix,
            PrefixOfPlainValue,
            PrefixObservesBuilder,
            Carried,
            UnreachableCarry,
            Released,
            Observed,
            CallOfPlainValue,
            CallWithoutLoad,
            Returned,
            Branched,
            Nameless,
            Crossed,
            MergedWithReceiver,
            TwoLoadsMerged,
            TwoLoadsMixed,
            SwappedOnEdge,
            LoopCarried,
        }
        let op = |opcode,
                  operands: Vec<ValueId>,
                  results: Vec<ValueId>,
                  name: Option<crate::tir::names::TirNameId>| {
            let mut op = TirOp::new(opcode, operands, results);
            op.set_name(name);
            op
        };
        let build = |shape: &Shape| {
            let mut func = TirFunction::new(
                "loaded_method".into(),
                vec![TirType::DynBox],
                TirType::DynBox,
                crate::FunctionReturnAbi::Value,
            );
            let receiver = ValueId(0);
            let callable = func.fresh_value();
            let self_or_null = func.fresh_value();
            let result = func.fresh_value();
            let name = (!matches!(shape, Shape::Nameless)).then(|| func.intern_name("m"));
            let entry = func.entry_block;
            let load = op(
                OpCode::LoadMethod,
                vec![receiver],
                vec![callable, self_or_null],
                name,
            );
            let call = |callable, self_or_null| {
                op(
                    OpCode::CallLoadedMethod,
                    vec![callable, self_or_null],
                    vec![result],
                    None,
                )
            };
            let mut entry_ops = vec![load];
            let mut terminator = Terminator::Return {
                values: vec![result],
            };
            let pair_args = |func: &mut TirFunction| {
                let ids = [func.fresh_value(), func.fresh_value()];
                (
                    ids,
                    ids.iter()
                        .map(|&id| TirValue {
                            id,
                            ty: TirType::DynBox,
                        })
                        .collect::<Vec<_>>(),
                )
            };
            match shape {
                Shape::Direct | Shape::Nameless => entry_ops.push(call(callable, self_or_null)),
                Shape::Prefix | Shape::PrefixOfPlainValue | Shape::PrefixObservesBuilder => {
                    let prefix_receiver = if matches!(shape, Shape::PrefixOfPlainValue) {
                        receiver
                    } else {
                        self_or_null
                    };
                    let builder = if matches!(shape, Shape::PrefixObservesBuilder) {
                        self_or_null
                    } else {
                        receiver
                    };
                    entry_ops.push(op(
                        OpCode::CallargsPushMethodReceiver,
                        vec![builder, prefix_receiver],
                        vec![],
                        None,
                    ));
                    entry_ops.push(op(OpCode::Copy, vec![callable], vec![result], None));
                }
                Shape::Carried | Shape::UnreachableCarry => {
                    let target = func.fresh_block();
                    let carried_callable = func.fresh_value();
                    let carried_self = func.fresh_value();
                    func.blocks.insert(
                        target,
                        TirBlock {
                            id: target,
                            args: vec![
                                TirValue {
                                    id: carried_callable,
                                    ty: TirType::DynBox,
                                },
                                TirValue {
                                    id: carried_self,
                                    ty: TirType::DynBox,
                                },
                            ],
                            ops: vec![call(carried_callable, carried_self)],
                            terminator: Terminator::Return {
                                values: vec![result],
                            },
                        },
                    );
                    terminator = Terminator::Branch {
                        target,
                        args: vec![callable, self_or_null],
                    };
                    if matches!(shape, Shape::UnreachableCarry) {
                        let dead = func.fresh_block();
                        func.blocks.insert(
                            dead,
                            TirBlock {
                                id: dead,
                                args: vec![],
                                ops: std::mem::take(&mut entry_ops),
                                terminator,
                            },
                        );
                        terminator = Terminator::Return {
                            values: vec![receiver],
                        };
                    }
                }
                Shape::Released => {
                    entry_ops.push(op(OpCode::DecRef, vec![self_or_null], vec![], None));
                    entry_ops.push(op(OpCode::DecRef, vec![callable], vec![], None));
                    entry_ops.push(op(OpCode::Copy, vec![receiver], vec![result], None));
                }
                Shape::Observed => {
                    entry_ops.push(op(OpCode::Copy, vec![self_or_null], vec![result], None));
                    entry_ops.push(op(OpCode::DecRef, vec![callable], vec![], None));
                }
                Shape::CallOfPlainValue => entry_ops.push(call(callable, receiver)),
                Shape::CallWithoutLoad => {
                    entry_ops.clear();
                    entry_ops.push(call(receiver, receiver));
                }
                Shape::Returned => {
                    entry_ops.push(op(OpCode::DecRef, vec![callable], vec![], None));
                    terminator = Terminator::Return {
                        values: vec![self_or_null],
                    };
                }
                Shape::Crossed => {
                    let other_callable = func.fresh_value();
                    let other_self = func.fresh_value();
                    entry_ops.push(op(
                        OpCode::LoadMethod,
                        vec![receiver],
                        vec![other_callable, other_self],
                        Some(func.intern_name("other")),
                    ));
                    entry_ops.push(call(callable, other_self));
                    entry_ops.push(op(OpCode::DecRef, vec![other_callable], vec![], None));
                    entry_ops.push(op(OpCode::DecRef, vec![self_or_null], vec![], None));
                }
                Shape::MergedWithReceiver => {
                    let join = func.fresh_block();
                    let ([joined_callable, joined_self], args) = pair_args(&mut func);
                    func.blocks.insert(
                        join,
                        TirBlock {
                            id: join,
                            args,
                            ops: vec![call(joined_callable, joined_self)],
                            terminator: Terminator::Return {
                                values: vec![result],
                            },
                        },
                    );
                    terminator = Terminator::CondBranch {
                        cond: receiver,
                        then_block: join,
                        then_args: vec![callable, self_or_null],
                        else_block: join,
                        else_args: vec![callable, receiver],
                    };
                }
                Shape::TwoLoadsMerged | Shape::TwoLoadsMixed | Shape::SwappedOnEdge => {
                    let other_callable = func.fresh_value();
                    let other_self = func.fresh_value();
                    entry_ops.push(op(
                        OpCode::LoadMethod,
                        vec![receiver],
                        vec![other_callable, other_self],
                        Some(func.intern_name("other")),
                    ));
                    let join = func.fresh_block();
                    let ([joined_callable, joined_self], args) = pair_args(&mut func);
                    func.blocks.insert(
                        join,
                        TirBlock {
                            id: join,
                            args,
                            ops: vec![call(joined_callable, joined_self)],
                            terminator: Terminator::Return {
                                values: vec![result],
                            },
                        },
                    );
                    let else_args = match shape {
                        Shape::TwoLoadsMerged => vec![other_callable, other_self],
                        Shape::TwoLoadsMixed => vec![callable, other_self],
                        _ => vec![self_or_null, callable],
                    };
                    terminator = Terminator::CondBranch {
                        cond: receiver,
                        then_block: join,
                        then_args: vec![callable, self_or_null],
                        else_block: join,
                        else_args,
                    };
                }
                Shape::LoopCarried => {
                    let header = func.fresh_block();
                    let body = func.fresh_block();
                    let exit = func.fresh_block();
                    let ([header_callable, header_self], args) = pair_args(&mut func);
                    func.blocks.insert(
                        header,
                        TirBlock {
                            id: header,
                            args,
                            ops: vec![],
                            terminator: Terminator::CondBranch {
                                cond: receiver,
                                then_block: body,
                                then_args: vec![],
                                else_block: exit,
                                else_args: vec![],
                            },
                        },
                    );
                    func.blocks.insert(
                        body,
                        TirBlock {
                            id: body,
                            args: vec![],
                            ops: vec![],
                            terminator: Terminator::Branch {
                                target: header,
                                args: vec![header_callable, header_self],
                            },
                        },
                    );
                    func.blocks.insert(
                        exit,
                        TirBlock {
                            id: exit,
                            args: vec![],
                            ops: vec![call(header_callable, header_self)],
                            terminator: Terminator::Return {
                                values: vec![result],
                            },
                        },
                    );
                    terminator = Terminator::Branch {
                        target: header,
                        args: vec![callable, self_or_null],
                    };
                }
                Shape::Branched => {
                    let target = func.fresh_block();
                    func.blocks.insert(
                        target,
                        TirBlock {
                            id: target,
                            args: vec![],
                            ops: vec![call(callable, self_or_null)],
                            terminator: Terminator::Return {
                                values: vec![result],
                            },
                        },
                    );
                    terminator = Terminator::CondBranch {
                        cond: self_or_null,
                        then_block: target,
                        then_args: vec![],
                        else_block: target,
                        else_args: vec![],
                    };
                }
            }
            let block = func.blocks.get_mut(&entry).unwrap();
            block.ops = entry_ops;
            block.terminator = terminator;
            func
        };
        for opcode in [OpCode::LoadMethod, OpCode::LoadSuperMethod] {
            let mut func = build(&Shape::Returned);
            let load = &mut func.blocks.get_mut(&func.entry_block).unwrap().ops[0];
            load.opcode = opcode;
            load.set_proven_target(true);
            let mut errors = Vec::new();
            verify_ssa(&func, &mut errors);
            assert_eq!(errors.is_empty(), opcode == OpCode::LoadMethod);
        }
        for (shape, expected) in [
            (Shape::Direct, None),
            (Shape::Prefix, None),
            (
                Shape::PrefixOfPlainValue,
                Some("operand 1 must be a method load's self_or_null"),
            ),
            (
                Shape::PrefixObservesBuilder,
                Some("CallargsPushMethodReceiver observes self_or_null"),
            ),
            (Shape::Carried, None),
            (Shape::UnreachableCarry, None),
            (Shape::Released, None),
            (Shape::Observed, Some("Copy observes self_or_null")),
            (
                Shape::CallOfPlainValue,
                Some("operand 1 must be a method load's self_or_null"),
            ),
            (
                Shape::CallWithoutLoad,
                Some("operand 1 must be a method load's self_or_null"),
            ),
            (Shape::Returned, Some("return observes self_or_null")),
            (Shape::Branched, Some("terminator branches on self_or_null")),
            (Shape::Nameless, Some("has no attribute name")),
            (
                Shape::Crossed,
                Some("must be the callable and self_or_null of one method load"),
            ),
            (
                Shape::MergedWithReceiver,
                Some("the pair (%1, %0) on one path is not"),
            ),
            (Shape::TwoLoadsMerged, None),
            (
                Shape::TwoLoadsMixed,
                Some("the pair (%1, %5) on one path is not"),
            ),
            (Shape::SwappedOnEdge, Some("observes self_or_null")),
            (Shape::LoopCarried, None),
        ] {
            let func = build(&shape);
            let result = verify_function(&func);
            match expected {
                None => assert!(result.is_ok(), "{func:?}: {result:?}"),
                Some(message) => {
                    let errors = result.expect_err(message);
                    assert!(
                        errors.iter().any(|error| error.message.contains(message)),
                        "{message}: {errors:?}"
                    );
                }
            }
        }

        let mut func = build(&Shape::Carried);
        let Terminator::Branch { args, .. } =
            &mut func.blocks.get_mut(&func.entry_block).unwrap().terminator
        else {
            panic!("the carried pair must use a branch");
        };
        args.truncate(1);
        let errors = verify_function(&func).expect_err("a short edge cannot bind a pair");
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("expects 2"))
        );
    }

    /// The verifier must admit the identity that lowering actually transports.
    /// Operand presence cannot turn a direct call into a dynamic one, and a
    /// symbol on an opaque spelling cannot replace its callable operand.
    #[test]
    fn call_target_roles_require_transportable_identity() {
        use super::super::ops::{AttrDict, OpCode, TirOp};
        use super::super::types::TirType;
        use crate::runtime_fn_generated::RuntimeFn;

        let check = |opcode,
                     original: Option<crate::OpKind>,
                     target: Option<AttrValue>,
                     callee: Option<crate::FunctionId>,
                     runtime,
                     operands,
                     valid| {
            let mut func = TirFunction::new(
                "call_role".into(),
                vec![TirType::DynBox],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            );
            let mut attrs = AttrDict::default();
            let name = match &target {
                Some(AttrValue::Str(text)) if opcode == OpCode::CallBuiltin => {
                    Some(func.intern_name(text))
                }
                _ => None,
            };
            if let Some(value) = target
                && name.is_none()
            {
                attrs.insert("s_value".into(), value);
            }
            let block = func.blocks.get_mut(&func.entry_block).unwrap();
            let mut op = TirOp::new(
                opcode,
                if operands { vec![ValueId(0)] } else { vec![] },
                vec![],
            )
            .with_origin(original)
            .with_callee(callee)
            .with_runtime(runtime)
            .with_attrs(attrs);
            op.set_name(name);
            block.ops.push(op);
            block.terminator = Terminator::Return { values: vec![] };
            let result = verify_function(&func);
            if valid {
                assert!(result.is_ok(), "{func:?}: {result:?}");
            } else {
                let errors = result.expect_err("untransportable call identity must fail");
                assert!(
                    errors
                        .iter()
                        .any(|error| error.message.contains("has no callee")
                            || error.message.contains("carries runtime entry")
                            || error.message.contains("requires its admitted callee")),
                    "{errors:?}"
                );
            }
        };
        for kind in [
            None,
            Some(crate::OpKind::Call),
            Some(crate::OpKind::CallInternal),
        ] {
            for operands in [false, true] {
                let original = kind;
                check(
                    OpCode::Call,
                    original,
                    None,
                    Some(crate::FunctionId(0)),
                    None,
                    operands,
                    true,
                );
                for target in [
                    None,
                    Some(AttrValue::Str(String::new())),
                    Some(AttrValue::Int(1)),
                ] {
                    check(OpCode::Call, original, target, None, None, operands, false);
                }
            }
        }
        for kind in [
            crate::OpKind::CallFunc,
            crate::OpKind::CallFunction,
            crate::OpKind::CallIndirect,
            crate::OpKind::CallBind,
            crate::OpKind::InvokeFfi,
        ] {
            for target in [None, Some(AttrValue::Str("incidental".into()))] {
                for operands in [false, true] {
                    check(
                        OpCode::Call,
                        Some(kind),
                        target.clone(),
                        None,
                        None,
                        operands,
                        operands,
                    );
                }
            }
        }
        for (kind, runtime) in [
            (crate::OpKind::GpuThreadId, RuntimeFn::GpuThreadId),
            (crate::OpKind::GpuBarrier, RuntimeFn::GpuBarrier),
        ] {
            check(
                OpCode::Call,
                Some(kind),
                None,
                None,
                Some(runtime),
                false,
                true,
            );
            check(
                OpCode::Call,
                Some(kind),
                None,
                None,
                Some(RuntimeFn::GpuBlockId),
                true,
                false,
            );
        }
        // Dedicated builtin dispatch retains its separate admission contract.
        check(OpCode::CallBuiltin, None, None, None, None, true, true);
        check(
            OpCode::CallBuiltin,
            None,
            Some(AttrValue::Str("len".into())),
            None,
            None,
            false,
            true,
        );
        check(OpCode::CallBuiltin, None, None, None, None, false, false);
    }

    /// HF-874: a guarded call names its function. The callable operand is
    /// the guard's subject, not a target; a guarded call with no callee and
    /// no symbol has nothing to call on its proven path.
    #[test]
    fn required_function_references_name_their_function() {
        use super::super::ops::{OpCode, TirOp};
        use super::super::types::TirType;

        let check = |callee: Option<crate::FunctionId>, symbol: Option<&str>| {
            let mut func = TirFunction::new(
                "guarded".into(),
                vec![TirType::DynBox],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            );
            let mut call = TirOp::new(OpCode::Call, vec![ValueId(0)], vec![])
                .with_origin(crate::OpKind::CallGuarded);
            call.callee = callee;
            if let Some(symbol) = symbol {
                call.attrs
                    .insert("s_value".into(), AttrValue::Str(symbol.into()));
            }
            let block = func.blocks.get_mut(&func.entry_block).unwrap();
            block.ops.push(call);
            block.terminator = Terminator::Return { values: vec![] };
            verify_function(&func)
        };
        check(Some(crate::FunctionId(2)), None).expect("a typed callee names the function");
        for symbol in [None, Some("py.m.target")] {
            let errors = check(None, symbol).expect_err("a guarded call with no target");
            assert!(
                errors
                    .iter()
                    .any(|error| error.message.contains("requires its admitted callee")),
                "{errors:?}"
            );
        }
    }

    /// Admission follows the executable builtin convention, including named
    /// zero-argument calls and the specialized range/print wire spellings.
    #[test]
    fn builtin_call_admission_uses_canonical_dispatch_contract() {
        use super::super::ops::{AttrDict, OpCode, TirOp};
        use super::super::types::TirType;

        let check = |origin: Option<crate::OpKind>,
                     name: Option<&str>,
                     attrs: AttrDict,
                     operands: usize,
                     results: usize,
                     valid: bool| {
            let expected_error = if attrs.is_empty() {
                "CallBuiltin op has no callee"
            } else {
                "legacy s_value attribute is forbidden on named operations"
            };
            let mut func = TirFunction::new(
                "builtin_admission".into(),
                vec![TirType::DynBox; operands],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            );
            let results = (0..results).map(|_| func.fresh_value()).collect();
            let name = name.map(|name| func.intern_name(name));
            let block = func.blocks.get_mut(&func.entry_block).unwrap();
            let mut op = TirOp::new(
                OpCode::CallBuiltin,
                (0..operands).map(|index| ValueId(index as u32)).collect(),
                results,
            )
            .with_origin(origin)
            .with_attrs(attrs);
            op.set_name(name);
            block.ops.push(op);
            block.terminator = Terminator::Return { values: vec![] };
            let result = verify_function(&func);
            if valid {
                assert!(result.is_ok(), "{func:?}: {result:?}");
            } else {
                let errors = result.expect_err("malformed builtin dispatch must fail admission");
                assert!(
                    errors
                        .iter()
                        .any(|error| error.message.contains(expected_error)),
                    "{errors:?}"
                );
            }
        };
        for operands in [0, 1, 3] {
            for results in [0, 1] {
                check(
                    None,
                    Some("len"),
                    AttrDict::default(),
                    operands,
                    results,
                    true,
                );
                check(
                    None,
                    Some("len"),
                    AttrDict::from_iter([("s_value".into(), AttrValue::Str("len".into()))]),
                    operands,
                    results,
                    false,
                );
                check(
                    None,
                    None,
                    AttrDict::default(),
                    operands,
                    results,
                    operands != 0,
                );
                for kind in [crate::OpKind::Print, crate::OpKind::BuiltinPrint] {
                    check(
                        Some(kind),
                        None,
                        AttrDict::default(),
                        operands,
                        results,
                        true,
                    );
                }
            }
        }
        for operands in 0..=4 {
            check(
                Some(OpKind::RangeNew),
                None,
                AttrDict::default(),
                operands,
                1,
                operands == 3,
            );
        }
        for operands in [0, 1] {
            check(None, Some(""), AttrDict::default(), operands, 1, false);
            for value in [AttrValue::Str(String::new()), AttrValue::Int(1)] {
                check(
                    None,
                    None,
                    AttrDict::from_iter([("s_value".into(), value)]),
                    operands,
                    1,
                    false,
                );
            }
            let mut names = TirNameInterner::default();
            let len = names.intern("len");
            for name in [None, Some(len)] {
                let mut op = TirOp::new(
                    OpCode::CallBuiltin,
                    vec![ValueId(0); operands],
                    vec![ValueId(1)],
                )
                .with_callee(crate::FunctionId(0));
                op.set_name(name);
                assert!(op.builtin_call(&names).is_none());
            }
            for routing in [
                crate::tir::op_routing::OpRouting {
                    runtime_symbol: Some(len),
                    ..Default::default()
                },
                crate::tir::op_routing::OpRouting {
                    native_callable_symbol: Some(len),
                    ..Default::default()
                },
                crate::tir::op_routing::OpRouting {
                    native_callable_export: Some(len),
                    ..Default::default()
                },
            ] {
                let op = TirOp::new(OpCode::CallBuiltin, vec![ValueId(0); operands], vec![])
                    .with_name(len)
                    .with_routing(routing);
                assert!(op.builtin_call(&names).is_none());
            }
        }
        check(
            None,
            Some("len"),
            AttrDict::from_iter([("s_value".into(), AttrValue::Str("abs".into()))]),
            3,
            1,
            false,
        );
        for origin in [crate::OpKind::Print, crate::OpKind::RangeNew] {
            check(Some(origin), Some("len"), AttrDict::default(), 3, 1, false);
        }
        check(None, Some("len"), AttrDict::default(), 1, 2, false);
    }

    #[test]
    fn generated_preserved_shapes_fail_before_target_lowering() {
        use super::super::op_kinds_generated::{SIMPLEIR_OP_SHAPES, SimpleIrOpValueRule};
        use super::super::ops::{AttrDict, OpCode, OpPayload, TirOp};
        use super::super::types::TirType;
        for shape in SIMPLEIR_OP_SHAPES {
            let mut func = TirFunction::new(
                "preserved_shape".into(),
                vec![],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            );
            let origin = Some(shape.kind);
            let mut attrs = AttrDict::default();
            let mut payload = OpPayload::None;
            if shape.value_rule == SimpleIrOpValueRule::NonNegative {
                if let Some(activation) = OpPayload::activation(OpCode::Copy, origin, 0) {
                    payload = activation;
                } else {
                    attrs.insert("value".into(), AttrValue::Int(0));
                }
            }
            let symbol = match shape.kind {
                crate::OpKind::CodeSlotSet
                | crate::OpKind::NamespaceCodeCompiled
                | crate::OpKind::FunctionInitCompiled
                | crate::OpKind::TraceEnterSlot => Some("preserved_shape"),
                crate::OpKind::ModuleSlot | crate::OpKind::StaticCellBase => Some("fixture.module"),
                _ => None,
            };
            let module_slot = matches!(
                shape.kind,
                crate::OpKind::ModuleSlot | crate::OpKind::StaticCellBase
            );
            let name = symbol
                .filter(|_| module_slot)
                .map(|symbol| func.intern_name(symbol));
            if let Some(symbol) = symbol.filter(|_| !module_slot) {
                attrs.insert("s_value".into(), AttrValue::Str(symbol.into()));
            }
            let routing = crate::tir::op_routing::OpRouting {
                class_definition: shape.kind.carries_class_definition().then(|| {
                    crate::tir::op_routing::ClassDefinition::intern(
                        "class:fixture:Owner",
                        func.names_mut(),
                    )
                }),
                ..Default::default()
            };
            let mut op = TirOp::new(
                match shape.kind {
                    crate::OpKind::ModuleSlot => OpCode::ModuleSlot,
                    crate::OpKind::StaticCellBase => OpCode::StaticCellBase,
                    _ => OpCode::Copy,
                },
                (0..shape.operands).map(|i| ValueId(i as u32)).collect(),
                if module_slot {
                    vec![ValueId(100)]
                } else {
                    vec![]
                },
            )
            .with_origin(origin)
            .with_attrs(attrs)
            .with_payload(payload)
            .with_routing(routing);
            op.set_name(name);
            func.blocks.get_mut(&func.entry_block).unwrap().ops.push(op);
            assert!(verify_operation_shapes(&func).is_ok(), "{}", shape.kind);
            func.blocks.get_mut(&func.entry_block).unwrap().ops[0]
                .operands
                .push(ValueId(101));
            let errors = verify_operation_shapes(&func).unwrap_err();
            assert_eq!(errors.len(), 1);
            assert!(errors[0].message.contains(shape.kind.as_str()));
            assert!(errors[0].message.contains("args"));
            let op = &mut func.blocks.get_mut(&func.entry_block).unwrap().ops[0];
            op.operands.pop();
            if shape.value_rule == SimpleIrOpValueRule::NonNegative {
                if op.payload == OpPayload::None {
                    op.attrs.insert("value".into(), AttrValue::Str("0".into()));
                } else {
                    op.payload = OpPayload::None;
                }
                assert!(
                    verify_operation_shapes(&func).unwrap_err()[0]
                        .message
                        .contains("explicit nonnegative")
                );
            }
            if symbol.is_some() {
                for symbol in [
                    None,
                    Some(AttrValue::Str(String::new())),
                    Some(AttrValue::Int(0)),
                ] {
                    let name = match &symbol {
                        Some(AttrValue::Str(symbol)) if module_slot => {
                            Some(func.intern_name(symbol))
                        }
                        _ => None,
                    };
                    let op = &mut func.blocks.get_mut(&func.entry_block).unwrap().ops[0];
                    if module_slot {
                        op.set_name(name);
                    } else {
                        op.attrs.remove("s_value");
                        if let Some(symbol) = symbol {
                            op.attrs.insert("s_value".into(), symbol);
                        }
                    }
                    let errors = verify_operation_shapes(&func).unwrap_err();
                    assert_eq!(errors.len(), 1);
                    let expected = if module_slot {
                        "nonempty canonical module name"
                    } else {
                        "nonempty code-owner symbol"
                    };
                    assert!(errors[0].message.contains(expected), "{errors:?}");
                }
            }
        }
    }

    /// HF-220: a layout guard's carrier keeps its class statement through
    /// its wire spelling, and no other operation may claim one.
    #[test]
    fn class_statement_identity_follows_the_wire_spelling() {
        use super::super::types::TirType;
        let check = |opcode: OpCode, original: crate::OpKind, class_definition: Option<&str>| {
            let mut func = TirFunction::new(
                "class_identity".into(),
                vec![],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            );
            let operands = if opcode == OpCode::LoadAttr { 2 } else { 1 };
            let op = TirOp::new(
                opcode,
                (0..operands).map(ValueId).collect(),
                vec![ValueId(100)],
            )
            .with_origin(original)
            .with_routing(crate::tir::op_routing::OpRouting {
                class_definition: class_definition.map(|symbol| {
                    crate::tir::op_routing::ClassDefinition::intern(symbol, func.names_mut())
                }),
                ..Default::default()
            });
            func.blocks.get_mut(&func.entry_block).unwrap().ops.push(op);
            verify_operation_shapes(&func).map_err(|errors| errors[0].message.clone())
        };
        let symbol = || Some("class:m:P");
        assert!(check(OpCode::LoadAttr, crate::OpKind::GuardedFieldGet, symbol()).is_ok());
        for missing in [None, Some("")] {
            let error =
                check(OpCode::LoadAttr, crate::OpKind::GuardedFieldGet, missing).unwrap_err();
            assert!(error.contains("class statement symbol"), "{error}");
        }
        let error =
            check(OpCode::LoadAttr, crate::OpKind::GetAttrGenericPtr, symbol()).unwrap_err();
        assert!(error.contains("forbids `class_definition`"), "{error}");
    }

    #[test]
    fn structured_operations_have_no_wire_shape_or_class_identity() {
        for opcode in [OpCode::ScfFor, OpCode::ScfWhile] {
            assert_eq!(opcode_canonical_kind_table(opcode), None);
            let mut func = TirFunction::new(
                "structured".into(),
                vec![],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            );
            func.blocks
                .get_mut(&func.entry_block)
                .unwrap()
                .ops
                .push(TirOp::new(opcode, vec![], vec![]).with_dialect(Dialect::Scf));
            assert!(verify_operation_shapes(&func).is_ok());
            let definition =
                crate::tir::op_routing::ClassDefinition::intern("class:m:P", func.names_mut());
            let op = &mut func.blocks.get_mut(&func.entry_block).unwrap().ops[0];
            op.set_routing(crate::tir::op_routing::OpRouting {
                class_definition: Some(definition),
                ..Default::default()
            });
            assert!(
                verify_operation_shapes(&func).unwrap_err()[0]
                    .message
                    .contains("forbids `class_definition`")
            );
            let op = &mut func.blocks.get_mut(&func.entry_block).unwrap().ops[0];
            op.set_routing(Default::default());
            op.attrs
                .insert("_original_kind".into(), AttrValue::Str("nop".into()));
            assert!(
                verify_operation_shapes(&func).unwrap_err()[0]
                    .message
                    .contains("_original_kind")
            );
        }
    }

    #[test]
    fn retired_operations_fail_at_wire_admission() {
        for kind in [
            "store_init",
            "guarded_field_init",
            "object_new_bound_stack",
            "list_repeat_range",
        ] {
            let error = serde_json::from_value::<crate::OpIR>(serde_json::json!({"kind":kind}))
                .unwrap_err();
            assert!(error.to_string().contains(kind), "{error}");
        }
    }

    use crate::tir::blocks::{BlockId, Terminator, TirBlock};
    use crate::tir::function::TirFunction;
    use crate::tir::ops::{AttrDict, Dialect, OpCode, TirOp};
    use crate::tir::types::TirType;
    use crate::tir::values::{TirValue, ValueId};

    /// Build a minimal valid function: add(i64, i64) -> i64.
    fn valid_add_function() -> TirFunction {
        let mut func = TirFunction::new(
            "add".into(),
            vec![TirType::I64, TirType::I64],
            TirType::I64,
            crate::FunctionReturnAbi::Value,
        );
        let result = ValueId(func.next_value);
        func.next_value += 1;

        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(TirOp::new(
            OpCode::Add,
            vec![ValueId(0), ValueId(1)],
            vec![result],
        ));
        entry.terminator = Terminator::Return {
            values: vec![result],
        };

        func
    }

    #[test]
    fn valid_function_passes_verification() {
        let func = valid_add_function();
        assert!(
            verify_function(&func).is_ok(),
            "valid add function should pass: {:?}",
            verify_function(&func).err()
        );
    }

    #[test]
    fn async_work_marker_rejects_unrelated_tir_opcodes() {
        let mut func = valid_add_function();
        func.blocks.get_mut(&func.entry_block).unwrap().ops[0].set_exception_frame_metadata(
            super::super::ops::ExceptionFrameMetadata {
                async_work_poll: true,
                ..Default::default()
            },
        );
        let errors = verify_function(&func).expect_err("Add cannot service async work");
        assert!(errors.iter().any(|error| {
            error
                .message
                .contains("cannot carry the async_work_poll marker")
        }));
    }

    #[test]
    fn direct_symbol_pyinit_with_name_spec_and_module_verifies() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![TirType::DynBox; 3],
            TirType::DynBox,
            crate::FunctionReturnAbi::Value,
        );
        let result = func.fresh_value();
        let routing = crate::tir::op_routing::OpRouting {
            native_callable_binding: Some(
                crate::tir::op_routing::NativeCallableBinding::DirectSymbol,
            ),
            native_callable_export: Some(
                func.intern_name("__molt_static_pyinit__.nativepkg._native"),
            ),
            native_callable_symbol: Some(func.intern_name("PyInit__native")),
            native_callable_abi: Some(
                crate::native_callable_abi::NativeCallableAbi::PyinitModuleV1,
            ),
            ..Default::default()
        };
        let origin = Some(crate::OpKind::InvokeFfi);

        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(
            TirOp::new(
                OpCode::Call,
                vec![ValueId(0), ValueId(1), ValueId(2)],
                vec![result],
            )
            .with_origin(origin)
            .with_routing(routing),
        );
        entry.terminator = Terminator::Return {
            values: vec![result],
        };

        assert!(
            verify_function(&func).is_ok(),
            "direct-symbol native call should verify: {:?}",
            verify_function(&func).err()
        );
    }

    #[test]
    fn module_attr_object_callargs_native_callable_verifies() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![TirType::DynBox, TirType::DynBox],
            TirType::DynBox,
            crate::FunctionReturnAbi::Value,
        );
        let result = func.fresh_value();
        let routing = crate::tir::op_routing::OpRouting {
            native_callable_binding: Some(
                crate::tir::op_routing::NativeCallableBinding::ModuleAttr,
            ),
            native_callable_export: Some(func.intern_name("scipy.ndimage.gaussian_filter")),
            native_callable_abi: Some(
                crate::native_callable_abi::NativeCallableAbi::ObjectCallargsV1,
            ),
            ..Default::default()
        };
        let origin = Some(crate::OpKind::InvokeFfi);

        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(
            TirOp::new(OpCode::Call, vec![ValueId(0), ValueId(1)], vec![result])
                .with_origin(origin)
                .with_routing(routing),
        );
        entry.terminator = Terminator::Return {
            values: vec![result],
        };

        assert!(
            verify_function(&func).is_ok(),
            "module_attr object-callargs native call should verify: {:?}",
            verify_function(&func).err()
        );
    }

    #[test]
    fn module_attr_direct_symbol_abi_fails_closed() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![TirType::DynBox, TirType::DynBox],
            TirType::DynBox,
            crate::FunctionReturnAbi::Value,
        );
        let result = func.fresh_value();
        let routing = crate::tir::op_routing::OpRouting {
            native_callable_binding: Some(
                crate::tir::op_routing::NativeCallableBinding::ModuleAttr,
            ),
            native_callable_export: Some(func.intern_name("scipy.ndimage.distance_transform_edt")),
            native_callable_abi: Some(crate::native_callable_abi::NativeCallableAbi::ForwardF32V1),
            ..Default::default()
        };
        let origin = Some(crate::OpKind::InvokeFfi);

        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(
            TirOp::new(OpCode::Call, vec![ValueId(0), ValueId(1)], vec![result])
                .with_origin(origin)
                .with_routing(routing),
        );
        entry.terminator = Terminator::Return {
            values: vec![result],
        };

        let result = verify_function(&func);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("module_attr direct-symbol ABI")),
            "expected module_attr ABI-shape error, got: {:?}",
            errors
        );
    }

    #[test]
    fn module_attr_native_callable_without_operand_still_fails() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::DynBox,
            crate::FunctionReturnAbi::Value,
        );
        let result = func.fresh_value();
        let routing = crate::tir::op_routing::OpRouting {
            native_callable_binding: Some(
                crate::tir::op_routing::NativeCallableBinding::ModuleAttr,
            ),
            native_callable_symbol: Some(func.intern_name("scipy.ndimage.distance_transform_edt")),
            ..Default::default()
        };
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry
            .ops
            .push(TirOp::new(OpCode::Call, vec![], vec![result]).with_routing(routing));
        entry.terminator = Terminator::Return {
            values: vec![result],
        };

        let result = verify_function(&func);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors.iter().any(|e| e.message.contains("has no callee")),
            "expected missing callee error, got: {:?}",
            errors
        );
    }

    fn unpack_function(
        opcode: OpCode,
        operand_count: usize,
        result_count: usize,
        payload: OpPayload,
    ) -> TirFunction {
        let mut func = TirFunction::new(
            "unpack".into(),
            vec![TirType::DynBox; operand_count],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let results: Vec<ValueId> = (0..result_count).map(|_| func.fresh_value()).collect();
        let operands = (0..operand_count).map(|idx| ValueId(idx as u32)).collect();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry
            .ops
            .push(TirOp::new(opcode, operands, results).with_payload(payload));
        entry.terminator = Terminator::Return { values: vec![] };
        func
    }

    #[test]
    fn unpack_shape_is_verified() {
        use OpCode::{UnpackSequence as Seq, UnpackStar as Star};
        let star = |before| OpPayload::Star(super::super::ops::StarShape { before });
        assert!(verify_function(&unpack_function(Seq, 1, 2, OpPayload::None)).is_ok());
        assert!(verify_function(&unpack_function(Seq, 1, 0, OpPayload::None)).is_ok());
        assert!(verify_function(&unpack_function(Star, 1, 1, star(0))).is_ok());
        assert!(verify_function(&unpack_function(Star, 1, 3, star(2))).is_ok());
        for malformed in [
            unpack_function(Seq, 0, 0, OpPayload::None),
            unpack_function(Seq, 2, 2, OpPayload::None),
            unpack_function(Star, 1, 2, OpPayload::None),
            unpack_function(Star, 1, 2, star(2)),
            unpack_function(Star, 1, 0, star(0)),
        ] {
            let errors = verify_function(&malformed).expect_err("malformed unpack must fail");
            assert!(
                errors
                    .iter()
                    .any(|error| error.message.contains("requires one operand and a star")),
                "unexpected errors: {errors:?}"
            );
        }
        let errors = verify_function(&unpack_function(Seq, 1, 1, star(0)))
            .expect_err("a payload on an opcode that takes none must fail");
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("carries a payload")),
            "unexpected errors: {errors:?}"
        );
    }

    #[test]
    fn missing_entry_block_fails() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        // Set entry_block to a non-existent block id.
        func.entry_block = BlockId(99);
        let result = verify_function(&func);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors.iter().any(|e| e.message.contains("entry block")),
            "expected entry block error, got: {:?}",
            errors
        );
    }

    #[test]
    fn branch_to_nonexistent_block_fails() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        // Point the entry block terminator to a block that doesn't exist.
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.terminator = Terminator::Branch {
            target: BlockId(99),
            args: vec![],
        };
        let result = verify_function(&func);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors.iter().any(|e| e.message.contains("does not exist")),
            "expected 'does not exist' error, got: {:?}",
            errors
        );
    }

    #[test]
    fn wrong_branch_arg_count_fails() {
        // Entry branches to bb1 but passes 1 arg; bb1 expects 0.
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );

        // Add a const so we have ValueId(0) defined.
        let v0 = func.fresh_value();
        let bb1 = func.fresh_block();

        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry
            .ops
            .push(TirOp::new(OpCode::ConstNone, vec![], vec![v0]));
        entry.terminator = Terminator::Branch {
            target: bb1,
            args: vec![v0], // passing 1 arg
        };

        // bb1 expects no args.
        func.blocks.insert(
            bb1,
            TirBlock {
                id: bb1,
                args: vec![], // expects 0
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            },
        );

        let result = verify_function(&func);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors.iter().any(|e| e.message.contains("expects")),
            "expected arg-count error, got: {:?}",
            errors
        );
    }

    #[test]
    fn implicit_exception_edges_reject_missing_or_ambiguous_targets_without_panicking() {
        for value in [
            None,
            Some(AttrValue::Str("77".into())),
            Some(AttrValue::Bool(true)),
        ] {
            let mut func = TirFunction::new(
                "missing_handler".into(),
                vec![],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            );
            let mut attrs = AttrDict::default();
            if let Some(value) = &value {
                attrs.insert("value".into(), value.clone());
            }
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry.ops.push(
                TirOp::new(OpCode::CheckException, vec![], vec![])
                    .with_attrs(attrs)
                    .with_exception_edge_kind(
                        super::super::op_kinds_generated::ExceptionEdgeKind::Origin,
                    ),
            );
            entry.terminator = Terminator::Return { values: vec![] };
            let errors = verify_function(&func).expect_err("observation must name its target");
            let message = if value.is_none() {
                "requires a typed exception target label"
            } else {
                "legacy value attr is forbidden on exception labels"
            };
            assert!(
                errors.iter().any(|error| error.message.contains(message)),
                "{errors:?}"
            );
        }
        for opcode in [OpCode::CheckException, OpCode::TryStart] {
            for labels in [vec![], vec![(99, 77)], vec![(0, 77), (99, 77)]] {
                for reverse in [false, true] {
                    let mut func = TirFunction::new(
                        "invalid_handler".into(),
                        vec![],
                        TirType::None,
                        crate::FunctionReturnAbi::Void,
                    );
                    let mut labels = labels.clone();
                    if reverse {
                        labels.reverse();
                    }
                    func.label_id_map.extend(labels);
                    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
                    entry.ops.push(
                        TirOp::new(opcode, vec![], vec![])
                            .with_exception_label(77)
                            .with_exception_frame_metadata(
                                super::super::ops::ExceptionFrameMetadata {
                                    edge: (opcode == OpCode::CheckException).then_some(
                                        super::super::op_kinds_generated::ExceptionEdgeKind::Origin,
                                    ),
                                    ..Default::default()
                                },
                            ),
                    );
                    entry.terminator = Terminator::Return { values: vec![] };
                    let errors =
                        verify_function(&func).expect_err("invalid handler must be diagnosed");
                    assert_eq!(errors.len(), 1, "{opcode:?}: {errors:?}");
                    assert_eq!(errors[0].block, Some(func.entry_block));
                    assert_eq!(errors[0].op_index, Some(0));
                    assert!(
                        errors[0]
                            .message
                            .contains("implicit exception edge label 77")
                    );
                    assert_eq!(
                        dominators::executable_reverse_postorder(&func),
                        vec![func.entry_block]
                    );
                    assert_eq!(dominators::build_pred_map(&func).len(), 1);
                }
            }
        }
    }

    #[test]
    fn implicit_exception_edge_arg_count_is_verified_for_the_full_opcode_family() {
        for opcode in [OpCode::CheckException, OpCode::TryStart] {
            let mut func = TirFunction::new(
                "exception_edge".into(),
                vec![TirType::DynBox],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            );
            let handler = func.fresh_block();
            let handler_arg = func.fresh_value();
            func.value_types.insert(handler_arg, TirType::DynBox);
            func.label_id_map.insert(handler.0, 77);
            func.blocks.insert(
                handler,
                TirBlock {
                    id: handler,
                    args: vec![TirValue {
                        id: handler_arg,
                        ty: TirType::DynBox,
                    }],
                    ops: vec![],
                    terminator: Terminator::Return { values: vec![] },
                },
            );
            func.blocks.get_mut(&func.entry_block).unwrap().ops.push(
                TirOp::new(opcode, vec![], vec![])
                    .with_exception_label(77)
                    .with_exception_frame_metadata(super::super::ops::ExceptionFrameMetadata {
                        edge: (opcode == OpCode::CheckException)
                            .then_some(super::super::op_kinds_generated::ExceptionEdgeKind::Origin),
                        ..Default::default()
                    }),
            );
            func.blocks.get_mut(&func.entry_block).unwrap().terminator =
                Terminator::Return { values: vec![] };

            let errors = verify_function(&func).expect_err("missing exception payload must fail");
            assert!(
                errors
                    .iter()
                    .any(|error| error.message.contains("implicit exception edge")),
                "unexpected errors for {opcode:?}: {errors:?}"
            );

            func.blocks.get_mut(&func.entry_block).unwrap().ops[0].operands = vec![ValueId(0)];
            assert!(
                verify_function(&func).is_ok(),
                "one payload per handler arg must verify for {opcode:?}: {:?}",
                verify_function(&func).err()
            );
        }
    }

    #[test]
    fn duplicate_value_definition_fails() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let v0 = func.fresh_value();
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        // Define v0 twice.
        entry
            .ops
            .push(TirOp::new(OpCode::ConstNone, vec![], vec![v0]));
        // The duplicate definition.
        entry
            .ops
            .push(TirOp::new(OpCode::ConstNone, vec![], vec![v0]));
        entry.terminator = Terminator::Return { values: vec![] };

        let result = verify_function(&func);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors.iter().any(|e| e.message.contains("duplicate")),
            "expected duplicate error, got: {:?}",
            errors
        );
    }

    #[test]
    fn multiple_python_return_values_fail_before_target_lowering() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![TirType::I64, TirType::I64],
            TirType::I64,
            crate::FunctionReturnAbi::Value,
        );
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.terminator = Terminator::Return {
            values: vec![ValueId(0), ValueId(1)],
        };

        let errors = verify_function(&func).expect_err("multi-value Python return must fail");
        assert!(errors.iter().any(|error| {
            error
                .message
                .contains("Python function return carries at most one object")
        }));
    }

    #[test]
    fn use_of_undefined_value_fails() {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let undefined = ValueId(999);
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        // `undefined` is never defined.
        entry
            .ops
            .push(TirOp::new(OpCode::Neg, vec![undefined], vec![]));
        entry.terminator = Terminator::Return { values: vec![] };

        let result = verify_function(&func);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(
            errors.iter().any(|e| e.message.contains("never defined")),
            "expected undefined value error, got: {:?}",
            errors
        );
    }

    #[test]
    fn valid_multi_block_function_passes() {
        // Build: func @branch(bool) -> i64
        //   ^bb0(%0: bool):
        //     cond_br %0, ^bb1, ^bb2
        //   ^bb1:
        //     %2 = const_int {value: 1}
        //     return %2
        //   ^bb2:
        //     %3 = const_int {value: 0}
        //     return %3
        let mut func = TirFunction::new(
            "branch".into(),
            vec![TirType::Bool],
            TirType::I64,
            crate::FunctionReturnAbi::Value,
        );

        let bb1 = func.fresh_block();
        let bb2 = func.fresh_block();

        let v1 = func.fresh_value();
        let v2 = func.fresh_value();

        // Entry.
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.terminator = Terminator::CondBranch {
            cond: ValueId(0),
            then_block: bb1,
            then_args: vec![],
            else_block: bb2,
            else_args: vec![],
        };

        // bb1.
        func.blocks.insert(
            bb1,
            TirBlock {
                id: bb1,
                args: vec![],
                ops: vec![TirOp::const_int(1, v1)],
                terminator: Terminator::Return { values: vec![v1] },
            },
        );

        // bb2.
        func.blocks.insert(
            bb2,
            TirBlock {
                id: bb2,
                args: vec![],
                ops: vec![TirOp::const_int(0, v2)],
                terminator: Terminator::Return { values: vec![v2] },
            },
        );

        assert!(
            verify_function(&func).is_ok(),
            "multi-block branch function should pass: {:?}",
            verify_function(&func).err()
        );
    }

    fn capture_op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
        TirOp::new(opcode, operands, results)
    }

    fn capture_transfer(opcode: OpCode, label: i64, operands: Vec<ValueId>) -> TirOp {
        let mut op = capture_op(opcode, operands, vec![]);
        op.set_exception_label(Some(label));
        if opcode == OpCode::CheckException {
            op.set_exception_edge_kind(super::super::op_kinds_generated::ExceptionEdgeKind::Origin);
        }
        op
    }

    #[test]
    fn exceptional_captures_require_definition_before_every_observation() {
        for early_observation in [false, true] {
            let mut func = TirFunction::new(
                "exceptional_capture".into(),
                vec![],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            );
            let handler = func.fresh_block();
            let continuation = func.fresh_block();
            let owner = func.fresh_value();
            let handler_owner = func.fresh_value();
            for value in [owner, handler_owner] {
                func.value_types.insert(value, TirType::DynBox);
            }
            func.label_id_map.insert(handler.0, 17);
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            // Registration precedes allocation but does not execute the handler.
            entry
                .ops
                .push(capture_transfer(OpCode::TryStart, 17, vec![]));
            if early_observation {
                entry
                    .ops
                    .push(capture_transfer(OpCode::CheckException, 17, vec![]));
            }
            entry
                .ops
                .push(capture_op(OpCode::BuildList, vec![], vec![owner]));
            entry
                .ops
                .push(capture_transfer(OpCode::CheckException, 17, vec![]));
            entry.terminator = Terminator::Return { values: vec![] };
            func.blocks.insert(
                handler,
                TirBlock {
                    id: handler,
                    args: vec![],
                    ops: vec![
                        capture_op(OpCode::DecRef, vec![owner], vec![]),
                        capture_op(OpCode::BuildList, vec![], vec![handler_owner]),
                    ],
                    terminator: Terminator::Branch {
                        target: continuation,
                        args: vec![],
                    },
                },
            );
            func.blocks.insert(
                continuation,
                TirBlock {
                    id: continuation,
                    args: vec![],
                    ops: vec![capture_op(OpCode::DecRef, vec![handler_owner], vec![])],
                    terminator: Terminator::Return { values: vec![] },
                },
            );
            let result = verify_function(&func);
            if early_observation {
                let errors = result.expect_err("early exceptional entry skips the captured owner");
                assert!(
                    errors.iter().any(|error| error.block == Some(handler)
                        && error.op_index == Some(0)
                        && error.message.contains("does not dominate")),
                    "missing captured-owner rejection: {errors:?}"
                );
            } else {
                result.expect("protected and handler-local definitions reach every executable use");
            }
        }
    }

    #[test]
    fn shared_exceptional_tail_checks_all_arms_and_explicit_payloads() {
        for capture_arm_local in [false, true] {
            let mut func = TirFunction::new(
                "shared_capture".into(),
                vec![TirType::Bool],
                TirType::None,
                crate::FunctionReturnAbi::Void,
            );
            let left = func.fresh_block();
            let right = func.fresh_block();
            let cleanup = func.fresh_block();
            let common = func.fresh_value();
            let left_owner = func.fresh_value();
            let right_owner = func.fresh_value();
            let payload = func.fresh_value();
            for value in [common, left_owner, right_owner, payload] {
                func.value_types.insert(value, TirType::DynBox);
            }
            func.label_id_map.insert(cleanup.0, 19);
            let entry = func.blocks.get_mut(&func.entry_block).unwrap();
            entry
                .ops
                .push(capture_op(OpCode::BuildList, vec![], vec![common]));
            entry.terminator = Terminator::CondBranch {
                cond: ValueId(0),
                then_block: left,
                then_args: vec![],
                else_block: right,
                else_args: vec![],
            };
            for (id, owner) in [(left, left_owner), (right, right_owner)] {
                func.blocks.insert(
                    id,
                    TirBlock {
                        id,
                        args: vec![],
                        ops: vec![
                            capture_op(OpCode::BuildList, vec![], vec![owner]),
                            capture_transfer(OpCode::CheckException, 19, vec![owner]),
                        ],
                        terminator: Terminator::Return { values: vec![] },
                    },
                );
            }
            func.blocks.insert(
                cleanup,
                TirBlock {
                    id: cleanup,
                    args: vec![TirValue {
                        id: payload,
                        ty: TirType::DynBox,
                    }],
                    ops: vec![
                        capture_op(
                            OpCode::DecRef,
                            vec![if capture_arm_local {
                                left_owner
                            } else {
                                common
                            }],
                            vec![],
                        ),
                        capture_op(OpCode::DecRef, vec![payload], vec![]),
                    ],
                    terminator: Terminator::Return { values: vec![] },
                },
            );
            let result = verify_function(&func);
            if capture_arm_local {
                let errors = result.expect_err("right entry does not define left's captured owner");
                assert!(
                    errors.iter().any(|error| error.block == Some(cleanup)
                        && error.op_index == Some(0)
                        && error.message.contains("does not dominate")),
                    "missing cross-arm capture rejection: {errors:?}"
                );
            } else {
                result.expect("common capture and arm-specific explicit payload are available");
            }
        }
    }

    #[test]
    fn dominator_metadata_handles_reachable_and_unreachable_blocks() {
        let mut func = TirFunction::new(
            "dom_meta".into(),
            vec![TirType::Bool, TirType::I64],
            TirType::I64,
            crate::FunctionReturnAbi::Value,
        );
        let bb_then = func.fresh_block();
        let bb_else = func.fresh_block();
        let bb_join = func.fresh_block();
        let bb_dead = func.fresh_block();

        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.terminator = Terminator::CondBranch {
            cond: ValueId(0),
            then_block: bb_then,
            then_args: vec![],
            else_block: bb_else,
            else_args: vec![],
        };

        func.blocks.insert(
            bb_then,
            TirBlock {
                id: bb_then,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Branch {
                    target: bb_join,
                    args: vec![],
                },
            },
        );
        func.blocks.insert(
            bb_else,
            TirBlock {
                id: bb_else,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Branch {
                    target: bb_join,
                    args: vec![],
                },
            },
        );
        func.blocks.insert(
            bb_join,
            TirBlock {
                id: bb_join,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Return {
                    values: vec![ValueId(1)],
                },
            },
        );
        func.blocks.insert(
            bb_dead,
            TirBlock {
                id: bb_dead,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Unreachable,
            },
        );

        let dom_tree = ProgramPointDominance::compute_executable(&func);
        assert!(dom_tree.definition_available(func.entry_block, None, bb_then, 0));
        assert!(dom_tree.definition_available(func.entry_block, None, bb_else, 0));
        assert!(dom_tree.definition_available(func.entry_block, None, bb_join, 0));
        assert!(!dom_tree.definition_available(bb_then, None, bb_join, 0));
        assert!(!dom_tree.definition_available(bb_else, None, bb_join, 0));
        assert!(!dom_tree.definition_available(bb_dead, None, bb_dead, 0));
        assert!(!dom_tree.definition_available(BlockId(99), None, BlockId(99), 0));
        assert!(!dom_tree.definition_available(func.entry_block, None, bb_dead, 0));
    }

    #[test]
    fn dominator_metadata_matches_path_reference() {
        let mut func = TirFunction::new(
            "dom_ref".into(),
            vec![TirType::Bool],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let entry = func.entry_block;

        let mut blocks = Vec::new();
        for _ in 0..12 {
            blocks.push(func.fresh_block());
        }
        let unreachable = func.fresh_block();

        let entry_block = func.blocks.get_mut(&entry).unwrap();
        entry_block.terminator = Terminator::CondBranch {
            cond: ValueId(0),
            then_block: blocks[0],
            then_args: vec![],
            else_block: blocks[1],
            else_args: vec![],
        };

        for (idx, bid) in blocks.iter().enumerate() {
            let terminator = if idx == blocks.len() - 1 {
                Terminator::Return { values: vec![] }
            } else if idx % 3 == 0 {
                Terminator::CondBranch {
                    cond: ValueId(0),
                    then_block: blocks[idx + 1],
                    then_args: vec![],
                    else_block: blocks[(idx + 2).min(blocks.len() - 1)],
                    else_args: vec![],
                }
            } else {
                Terminator::Branch {
                    target: blocks[idx + 1],
                    args: vec![],
                }
            };
            func.blocks.insert(
                *bid,
                TirBlock {
                    id: *bid,
                    args: vec![],
                    ops: vec![],
                    terminator,
                },
            );
        }
        func.blocks.insert(
            unreachable,
            TirBlock {
                id: unreachable,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Unreachable,
            },
        );

        let dom_tree = ProgramPointDominance::compute_executable(&func);
        let policy = dominators::CfgEdgePolicy::TerminatorOnly;
        let predecessors = dominators::build_pred_map_with(&func, policy);
        let block_tree = dominators::compute_dominator_tree_with(&func, &predecessors, policy);
        let mut all_blocks = vec![entry];
        all_blocks.extend(blocks.iter().copied());
        all_blocks.push(unreachable);
        // Independent oracle: `a` dominates `b` when `b` is reachable and no
        // path from the entry reaches `b` once `a` is removed.
        let reaches = |banned: Option<BlockId>, target: BlockId| {
            let mut seen = HashSet::default();
            let mut stack = vec![entry];
            while let Some(block) = stack.pop() {
                if Some(block) == banned || !seen.insert(block) {
                    continue;
                }
                if block == target {
                    return true;
                }
                stack.extend(func.blocks[&block].terminator.successors());
            }
            false
        };

        for &a in &all_blocks {
            for &b in &all_blocks {
                let expected = reaches(None, b) && !reaches(Some(a), b);
                assert_eq!(
                    dom_tree.definition_available(a, None, b, 0),
                    expected,
                    "program-point dominance mismatch: {} -> {}",
                    a,
                    b
                );
                assert_eq!(
                    block_tree.dominates(a, b),
                    expected,
                    "block dominance mismatch: {} -> {}",
                    a,
                    b
                );
            }
        }
    }
}
