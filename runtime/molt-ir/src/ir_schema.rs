use crate::native_callable_abi::{NATIVE_CALLABLE_ABI_CHOICES, parse_native_callable_abi};
use crate::tir::op_kinds_generated::{
    SimpleIrCallTargetRole, SimpleIrOpValueRule, SimpleIrReturnShape, SimpleIrRuntimeRequirements,
    SimpleIrVarFieldRole, kind_consumed_operand_table, kind_is_source_call,
    kind_source_call_callable_operand, kind_to_opcode_table, simpleir_backend_service_kind,
    simpleir_call_target_role, simpleir_op_shape, simpleir_return_shape,
    simpleir_var_field_role_table,
};
use crate::{OpIR, ParameterCustody};

const BCE_SAFE_KINDS: &[crate::OpKind] = &[crate::OpKind::Index, crate::OpKind::StoreIndex];
/// The reads and stores of a module global that a global slot can serve
/// (call_anatomy.md 4.5): reads of the frame's globals, stores into the
/// module's own namespace and stores into the frame's globals.
const GLOBAL_SLOT_KINDS: &[crate::OpKind] = &[
    crate::OpKind::ModuleGetGlobal,
    crate::OpKind::GlobalSlotGet,
    crate::OpKind::StaticCellSet,
    crate::OpKind::StaticCellLoad,
    crate::OpKind::ModuleSetAttr,
    crate::OpKind::DictSet,
];
/// A compiled method site's load and the call that consumes its pair
/// (call_anatomy.md 4.5 "Methods").
const METHOD_SITE_KINDS: &[crate::OpKind] = &[
    crate::OpKind::LoadMethod,
    crate::OpKind::LoadSpecialMethod,
    crate::OpKind::CallLoadedMethod,
];
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpShapeViolation {
    ForbiddenVar,
    ForbiddenValue,
    BuiltinExceptionSpelling,
    CodeSlotSymbol,
    UnboundCodeSlot,
    ModuleSlotSymbol,
    UnboundModuleSlot,
    ClassDefinitionSymbol,
    ForbiddenClassDefinition,
    ForbiddenExactFieldSlots,
    ForbiddenStableInstanceClass,
    UnboundClassDefinition,
    MissingResult,
    ForbiddenResult(String),
    Unnormalized {
        source_op_idx: Option<i64>,
    },
    InvalidModuleRegistry {
        reason: String,
    },
    CodeSlotCount {
        expected: usize,
        actual: Option<i64>,
    },
    OperandCount {
        expected: usize,
        actual: Option<usize>,
    },
    NonNegativeValue {
        actual: Option<i64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpShapeDiagnostic {
    pub family: &'static str,
    pub kind: String,
    pub violation: OpShapeViolation,
}

impl std::fmt::Display for OpShapeDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[family={}] `{}` ", self.family, self.kind)?;
        match &self.violation {
            OpShapeViolation::ForbiddenVar => {
                write!(f, "forbids `var`; `args` is the sole input carrier")
            }
            OpShapeViolation::ForbiddenValue => {
                write!(f, "forbids numeric `value`; program identity is symbolic")
            }
            OpShapeViolation::BuiltinExceptionSpelling => {
                write!(f, "forbids `s_value`; the builtin exception tag is the sole identity")
            }
            OpShapeViolation::CodeSlotSymbol => {
                write!(f, "requires a nonempty code-owner symbol in `s_value`")
            }
            OpShapeViolation::UnboundCodeSlot => {
                write!(
                    f,
                    "references a code-owner symbol without a program binding"
                )
            }
            OpShapeViolation::ModuleSlotSymbol => {
                write!(f, "requires a nonempty canonical module name in `s_value`")
            }
            OpShapeViolation::UnboundModuleSlot => {
                write!(
                    f,
                    "references a module name without a program registry binding"
                )
            }
            OpShapeViolation::ClassDefinitionSymbol => {
                write!(
                    f,
                    "requires a nonempty class statement symbol in `class_definition`"
                )
            }
            OpShapeViolation::ForbiddenClassDefinition => {
                write!(
                    f,
                    "forbids `class_definition`; this operation names no class statement"
                )
            }
            OpShapeViolation::ForbiddenStableInstanceClass => {
                write!(f, "only object_new_bound carries a stable instance class")
            }
            OpShapeViolation::ForbiddenExactFieldSlots => {
                write!(
                    f,
                    "forbids `exact_field_slots`; only a class definition stamp carries a class's field slots"
                )
            }
            OpShapeViolation::UnboundClassDefinition => {
                write!(
                    f,
                    "references a class statement symbol without a program binding"
                )
            }
            OpShapeViolation::InvalidModuleRegistry { reason } => {
                write!(f, "has invalid program registry: {reason}")
            }
            OpShapeViolation::MissingResult => write!(f, "requires a nonempty result in `out`"),
            OpShapeViolation::ForbiddenResult(name) => {
                write!(f, "cannot declare a value result `{name}`")
            }
            OpShapeViolation::Unnormalized { source_op_idx } => {
                write!(
                    f,
                    "pre-SSA operation remains in normalized executable SimpleIR"
                )?;
                if let Some(source_op_idx) = source_op_idx {
                    write!(f, " (source op#{source_op_idx})")?;
                }
                Ok(())
            }
            OpShapeViolation::CodeSlotCount { expected, actual } => {
                write!(
                    f,
                    "requires program binding count {expected}, found {actual:?}"
                )
            }
            OpShapeViolation::OperandCount { expected, actual } => {
                write!(f, "requires `args` length {expected}, found ")?;
                match actual {
                    Some(actual) => write!(f, "{actual}"),
                    None => write!(f, "none"),
                }
            }
            OpShapeViolation::NonNegativeValue { actual } => {
                write!(
                    f,
                    "requires explicit nonnegative integer `value`, found {actual:?}"
                )
            }
        }
    }
}

impl std::error::Error for OpShapeDiagnostic {}

/// Retirement applies to both wire spellings and preserved origins, regardless
/// of which typed opcode currently carries the operation.
///
/// Reject retired spellings and validate generated operand/integer shape without
/// assuming a complete program, value definitions, slot-table initialization or
/// execution-context ownership. Existing result-role/cardinality facts remain
/// the result authority; this checker does not duplicate them.
/// Both SimpleIR and preserved TIR operations project into this same checker.
/// Check one operation's operand count and `value` against its kind's shape.
/// A frame entry's `value`, when present, is a synchronous frame's home count
/// and clear order (`crate::frame_entry::FrameShape`), which sizes
/// its inline record push; it is never a code identity: the symbol is.
pub fn validate_op_shape(
    kind: crate::OpKind,
    operands: Option<usize>,
    value: Option<i64>,
) -> Result<(), OpShapeDiagnostic> {
    if matches!(
        kind,
        crate::OpKind::Call
            | crate::OpKind::CallInternal
            | crate::OpKind::CodeSlotSet
            | crate::OpKind::NamespaceCodeCompiled
            | crate::OpKind::FunctionInitCompiled
            | crate::OpKind::ModuleSlot
    ) && value.is_some()
    {
        return Err(OpShapeDiagnostic {
            family: if kind == crate::OpKind::ModuleSlot {
                "module_registry"
            } else {
                "code_metadata"
            },
            kind: kind.to_string(),
            violation: OpShapeViolation::ForbiddenValue,
        });
    }
    let Some(shape) = simpleir_op_shape(kind) else {
        return Ok(());
    };
    let violation = if operands.unwrap_or(0) != shape.operands {
        Some(OpShapeViolation::OperandCount {
            expected: shape.operands,
            actual: operands,
        })
    } else if (shape.value_rule == SimpleIrOpValueRule::NonNegative
        && value.is_none_or(|value| value < 0))
        || (kind == crate::OpKind::TraceEnterSlot && value.is_some_and(|shape| shape < 0))
    {
        Some(OpShapeViolation::NonNegativeValue { actual: value })
    } else {
        None
    };
    match violation {
        Some(violation) => Err(OpShapeDiagnostic {
            family: shape.family,
            kind: shape.kind.to_string(),
            violation,
        }),
        None => Ok(()),
    }
}

pub fn validate_program_slot_symbol(
    kind: crate::OpKind,
    symbol: Option<&str>,
) -> Result<(), OpShapeDiagnostic> {
    use crate::code_slots::ProgramSlotKind;
    let Some(slot) = kind
        .program_slot_kind()
        .filter(|_| symbol.is_none_or(str::is_empty))
    else {
        return Ok(());
    };
    let (family, violation) = match slot {
        ProgramSlotKind::Code => ("code_metadata", OpShapeViolation::CodeSlotSymbol),
        ProgramSlotKind::Module => ("module_registry", OpShapeViolation::ModuleSlotSymbol),
    };
    Err(OpShapeDiagnostic {
        family,
        kind: kind.to_string(),
        violation,
    })
}

/// Generated carriers require a class statement symbol. An init-dominated
/// static cell read may also name the class object it loads.
pub fn validate_class_definition_symbol(
    kind: crate::OpKind,
    symbol: Option<&str>,
    init_once_cell: bool,
) -> Result<(), OpShapeDiagnostic> {
    let required = kind.carries_class_definition();
    let optional = init_once_cell
        && matches!(
            kind,
            crate::OpKind::ModuleGetGlobal | crate::OpKind::StaticCellLoad
        );
    let violation = match symbol {
        None if required => OpShapeViolation::ClassDefinitionSymbol,
        Some("") if required || optional => OpShapeViolation::ClassDefinitionSymbol,
        Some(_) if !required && !optional => OpShapeViolation::ForbiddenClassDefinition,
        _ => return Ok(()),
    };
    Err(OpShapeDiagnostic {
        family: "class_layout",
        kind: kind.to_string(),
        violation,
    })
}

/// `exact_field_slots` rides only on the class definition stamp, the one op
/// that names a class statement when it runs (`exact_receiver_fields`).
pub fn validate_exact_field_slots(
    kind: crate::OpKind,
    slots: Option<&[(String, i64)]>,
) -> Result<(), OpShapeDiagnostic> {
    if slots.is_none() || kind == crate::OpKind::ClassSetDefinition {
        return Ok(());
    }
    Err(OpShapeDiagnostic {
        family: "class_layout",
        kind: kind.to_string(),
        violation: OpShapeViolation::ForbiddenExactFieldSlots,
    })
}

fn validate_simple_op_shape(op: &OpIR) -> Result<(), OpShapeDiagnostic> {
    use crate::tir::op_kinds_generated::opcode_fixed_result_count_table;
    if op.kind.is_structural()
        || kind_to_opcode_table(op.kind).and_then(opcode_fixed_result_count_table) == Some(0)
    {
        let mut result = None;
        crate::tir::simple_def_use::visit_simple_ir_result_names(op, |name| result = Some(name));
        if let Some(name) = result {
            return Err(OpShapeDiagnostic {
                family: "value_transport",
                kind: op.kind.to_string(),
                violation: OpShapeViolation::ForbiddenResult(name.to_owned()),
            });
        }
    }
    validate_op_shape(op.kind, op.args.as_ref().map(Vec::len), op.value)?;
    if op.s_value.is_some()
        && matches!(
            crate::tir::op_kinds_generated::numeric_immediate_for_kind_table(op.kind, 0),
            Some(crate::tir::ops::OpPayload::BuiltinExceptionTag(_))
        )
    {
        return Err(OpShapeDiagnostic {
            family: "builtin_exception",
            kind: op.kind.to_string(),
            violation: OpShapeViolation::BuiltinExceptionSpelling,
        });
    }
    validate_program_slot_symbol(op.kind, op.s_value.as_deref())?;
    validate_class_definition_symbol(
        op.kind,
        op.cold().class_definition.as_deref(),
        op.cold()
            .global_slot
            .as_ref()
            .is_some_and(|slot| slot.cell && slot.init_once),
    )?;
    validate_exact_field_slots(op.kind, op.cold().exact_field_slots.as_deref())?;
    if op.stable_instance_class && op.kind != crate::OpKind::ObjectNewBound {
        return Err(OpShapeDiagnostic {
            family: "class_layout",
            kind: op.kind.to_string(),
            violation: OpShapeViolation::ForbiddenStableInstanceClass,
        });
    }
    if op.kind == crate::OpKind::ModuleSlot
        && op
            .out
            .as_deref()
            .is_none_or(|out| out.is_empty() || out == "none")
    {
        return Err(OpShapeDiagnostic {
            family: "module_registry",
            kind: op.kind.to_string(),
            violation: OpShapeViolation::MissingResult,
        });
    }
    if let Some(shape) = simpleir_op_shape(op.kind)
        && simpleir_var_field_role_table(op.kind) == SimpleIrVarFieldRole::Forbidden
        && op.var.is_some()
    {
        return Err(OpShapeDiagnostic {
            family: shape.family,
            kind: shape.kind.to_string(),
            violation: OpShapeViolation::ForbiddenVar,
        });
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionOpShapeDiagnostic {
    pub function: String,
    pub op_index: usize,
    pub shape: OpShapeDiagnostic,
}

impl std::fmt::Display for FunctionOpShapeDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "function `{}` op#{}: {}",
            self.function, self.op_index, self.shape
        )
    }
}

impl std::error::Error for FunctionOpShapeDiagnostic {}

/// Check the post-normalization contract without changing operations or replaying
/// SSA. Authored frontend transport may contain pre-SSA operations; normalized
/// executable consumers and final projections may not. The generated registry
/// owns this classification. Successful validation allocates nothing.
pub fn validate_normalized_simple_ir_ops(
    function: &str,
    ops: &[OpIR],
) -> Result<(), FunctionOpShapeDiagnostic> {
    for (op_index, op) in ops.iter().enumerate() {
        if op.kind.is_pre_ssa_rewritten() {
            return Err(FunctionOpShapeDiagnostic {
                function: function.into(),
                op_index,
                shape: OpShapeDiagnostic {
                    family: "normalization",
                    kind: op.kind.to_string(),
                    violation: OpShapeViolation::Unnormalized {
                        source_op_idx: op.source_op_idx,
                    },
                },
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod normalized_tests;

pub fn validate_function_op_shapes(
    func: &crate::FunctionIR,
) -> Result<(), FunctionOpShapeDiagnostic> {
    for (op_index, op) in func.ops.iter().enumerate() {
        validate_simple_op_shape(op).map_err(|shape| FunctionOpShapeDiagnostic {
            function: func.name.clone(),
            op_index,
            shape,
        })?;
    }
    Ok(())
}

/// Admission for external programs, before any backend may prune or rewrite
/// their operations. Internal function lowering uses the shape validator above
/// and may re-lift explicitly registered backend-private carriers.
pub fn validate_simple_ir_op_shapes(ir: &crate::SimpleIR) -> Result<(), FunctionOpShapeDiagnostic> {
    ir.functions
        .iter()
        .try_for_each(validate_function_admission_op_shapes)
}

/// The external-program admission of one function; it reads no other function.
pub fn validate_function_admission_op_shapes(
    func: &crate::FunctionIR,
) -> Result<(), FunctionOpShapeDiagnostic> {
    validate_function_op_shapes(func)
}

/// Validate the control-label transport of the typed StateDispatch terminator.
/// Source IR without a map is lifted before terminal activation lowering.
/// Explicit maps must cover the saved state of each executable suspension;
/// an omitted state is invalid, never permission to infer another dispatch map.
pub fn validate_state_dispatch(ops: &[OpIR]) -> Result<(), String> {
    use std::collections::BTreeSet;
    let mut labels = BTreeSet::new();
    let mut duplicate_labels = BTreeSet::new();
    let mut layout = None;
    for op in ops {
        if op.kind == crate::OpKind::StateSwitch {
            layout = op.value;
        }
        if matches!(op.kind, crate::OpKind::Label | crate::OpKind::StateLabel)
            && let Some(label) = op.value
            && !labels.insert(label)
        {
            duplicate_labels.insert(label);
        }
    }
    let mut switches = 0;
    for (index, op) in ops.iter().enumerate() {
        if op.kind == crate::OpKind::StateSwitch {
            switches += 1;
            if switches > 1 {
                return Err(format!("op#{index}: multiple state_switch dispatch sites"));
            }
        }
        if let Some(slot) = op.cold().await_slot {
            let end = i64::from(slot) + 8;
            if !layout.is_some_and(|size| end <= size) {
                return Err(format!(
                    "op#{index}: await slot {slot} lies outside the frontend frame layout"
                ));
            }
        }
        let Some(targets) = &op.cold().state_targets else {
            continue;
        };
        if op.kind != crate::OpKind::StateSwitch {
            return Err(format!(
                "op#{index}: state_targets requires state_switch, found `{}`",
                op.kind
            ));
        }
        let mut states = BTreeSet::new();
        for &(state, label) in targets {
            if !states.insert(state) {
                return Err(format!("op#{index}: duplicate saved state {state}"));
            }
            if !labels.contains(&label) || duplicate_labels.contains(&label) {
                return Err(format!(
                    "op#{index}: saved state {state} requires one control label {label}"
                ));
            }
        }
    }
    crate::simple_verify::validate_explicit_state_resume_coverage(ops)
}

pub(crate) fn validate_required_fields(op: &OpIR) -> Result<(), String> {
    if op.kind == crate::OpKind::CallargsNew {
        op.call_argument_form()?;
    }
    // Interpret symbol metadata only on executable/callable carriers, never
    // arbitrary string literals. The service-to-kind relation has one owner.
    let direct_symbol = (simpleir_call_target_role(op.kind).is_some()
        || op.kind.has_function_reference_s_value()
        || op.kind == crate::OpKind::BuiltinFunc
        || kind_to_opcode_table(op.kind) == Some(crate::tir::ops::OpCode::CallBuiltin))
    .then_some(op.s_value.as_deref())
    .flatten();
    for symbol in [
        direct_symbol,
        op.cold().runtime_symbol.as_deref(),
        op.cold().builtin_name.as_deref(),
        op.cold().native_callable_symbol.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(kind) = simpleir_backend_service_kind(symbol) {
            return Err(format!(
                "backend service `{symbol}` cannot use generic `{}` transport; use `{kind}` operation",
                op.kind
            ));
        }
    }
    validate_simple_op_shape(op).map_err(|error| error.to_string())?;
    match (op.kind, op.cold().await_slot) {
        (crate::OpKind::StateTransition, Some(slot)) if slot % 8 == 0 => {}
        (crate::OpKind::StateTransition, _) => {
            return Err("state_transition requires an aligned await slot".into());
        }
        (_, Some(_)) => return Err("await_slot requires state_transition".into()),
        _ => {}
    }
    crate::literal_payload::validate_simple_literal(op)?;
    validate_value_transport(op)?;
    validate_representation_fields(op)
}

/// Canonical field roles and alias facts govern value transport before any
/// backend sees it. A malformed transport is never a backend support decision.
fn validate_value_transport(op: &OpIR) -> Result<(), String> {
    use crate::tir::op_kinds_generated::{
        copy_kind_is_explicit_no_heap_move_table, copy_kind_mints_owned_alias_ref_table,
    };
    use crate::tir::simple_def_use::{simple_ir_binding, visit_simple_ir_reads};

    let binding = simpleir_var_field_role_table(op.kind) == SimpleIrVarFieldRole::Definition;
    if binding {
        let destination = simple_ir_binding(op).map(|binding| binding.destination);
        if destination.is_none_or(|name| name.is_empty() || name == "none") {
            return Err(format!(
                "{} requires a non-empty, non-reserved binding destination",
                op.kind
            ));
        }
    }
    if copy_kind_is_explicit_no_heap_move_table(op.kind)
        || copy_kind_mints_owned_alias_ref_table(op.kind)
    {
        // Ownership transparency identifies the result's alias, not the number
        // of reads. Runtime guards also read their expected tag. Their exact
        // generated shape owns that arity; ordinary copy transports are unary.
        let expected = simpleir_op_shape(op.kind).map_or(1, |shape| shape.operands);
        let mut actual = 0;
        visit_simple_ir_reads(op, |_| actual += 1);
        if actual != expected {
            return Err(format!(
                "{} requires exactly {expected} semantic source operand(s), found {actual}",
                op.kind
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_function_param_types(
    function_name: &str,
    params: &[String],
    param_types: Option<&[String]>,
) -> Result<(), String> {
    let Some(param_types) = param_types else {
        return Ok(());
    };
    if param_types.len() != params.len() {
        return Err(format!(
            "function `{function_name}` has {} params but {} param_types",
            params.len(),
            param_types.len()
        ));
    }
    for (idx, ty) in param_types.iter().enumerate() {
        validate_clean_symbol(
            ty,
            &format!("function `{function_name}` param_types[{idx}]"),
        )?;
    }
    Ok(())
}

fn validate_representation_fields(op: &OpIR) -> Result<(), String> {
    if simpleir_var_field_role_table(op.kind) == SimpleIrVarFieldRole::Forbidden && op.var.is_some()
    {
        return Err(format!(
            "return-family op `{}` forbids `var`; `args` is the sole value carrier",
            op.kind
        ));
    }
    let args_len = op.args.as_ref().map_or(0, Vec::len);
    match simpleir_return_shape(op.kind) {
        SimpleIrReturnShape::Value if args_len != 1 => {
            return Err(format!(
                "value return op `{}` requires exactly one `args` operand, found {args_len}",
                op.kind
            ));
        }
        SimpleIrReturnShape::Void if args_len != 0 => {
            return Err(format!(
                "void return op `{}` forbids `args` operands, found {args_len}",
                op.kind
            ));
        }
        _ => {}
    }
    if let Some(container_type) = op.cold().container_type.as_deref() {
        validate_clean_symbol(container_type, &format!("op `{}` container_type", op.kind))?;
        if crate::tir::op_routing::ContainerType::from_token(container_type).is_none() {
            return Err(format!(
                "op `{}` has unsupported container_type `{container_type}`",
                op.kind
            ));
        }
    }
    if let Some(kind) = op.cold().task_kind.as_deref()
        && crate::task_kind::TaskKind::parse(kind).is_none()
    {
        return Err(format!(
            "op `{}` has unsupported task_kind `{kind}`",
            op.kind
        ));
    }
    if matches!(
        op.kind,
        crate::OpKind::FuncNew | crate::OpKind::FuncNewClosure
    ) {
        match (op.cold().task_kind.as_deref(), op.cold().task_closure_size) {
            (None, None) => {}
            (Some(kind), Some(_))
                if !crate::task_kind::TaskKind::parse(kind)
                    .is_some_and(crate::task_kind::TaskKind::callable) =>
            {
                return Err(format!(
                    "op `{}` has unsupported callable task_kind `{kind}`",
                    op.kind
                ));
            }
            (Some(_), Some(size)) if size < 0 => {
                return Err(format!(
                    "op `{}` has negative task_closure_size `{size}`",
                    op.kind
                ));
            }
            (Some(_), Some(_)) => {}
            _ => {
                return Err(format!(
                    "op `{}` must carry task_kind and task_closure_size together",
                    op.kind
                ));
            }
        }
    } else if op.kind == crate::OpKind::StateSwitch {
        // A split dispatch carries its frame's byte size; the spill area
        // begins at the frontend layout's size (`value`), never past the end.
        if let Some(size) = op.cold().task_closure_size
            && (size < 0 || op.value.is_some_and(|base| size < base))
        {
            return Err(format!(
                "op `{}` frame size `{size}` is below its layout size",
                op.kind
            ));
        }
    } else if op.cold().task_closure_size.is_some() {
        return Err(format!("op `{}` cannot carry task_closure_size", op.kind));
    }
    if op.cold().global_slot.is_some() && !GLOBAL_SLOT_KINDS.contains(&op.kind) {
        return Err(format!("op `{}` cannot carry global_slot", op.kind));
    }
    // A static cell can certify its one initialization store or a dominated read.
    if let Some(slot) = &op.cold().global_slot
        && (slot.init_once || op.kind == crate::OpKind::StaticCellLoad)
        && !(slot.cell
            && slot.init_once
            && matches!(
                op.kind,
                crate::OpKind::ModuleGetGlobal
                    | crate::OpKind::StaticCellLoad
                    | crate::OpKind::StaticCellSet
            ))
    {
        return Err(format!(
            "op `{}` cannot carry an init_once global_slot",
            op.kind
        ));
    }
    if op.cold().runtime_candidate.is_some()
        && (op.kind != crate::OpKind::CallFunc || op.cold().argument_custody.is_none())
    {
        return Err("runtime_candidate requires an owned call_func".into());
    }
    if op.cold().method_site.is_some() && !METHOD_SITE_KINDS.contains(&op.kind) {
        return Err(format!("op `{}` cannot carry method_site", op.kind));
    }
    if op.proven_target
        && !matches!(
            op.kind,
            crate::OpKind::CallGuarded
                | crate::OpKind::CallKeywords
                | crate::OpKind::LoadMethod
                | crate::OpKind::LoadSpecialMethod
                | crate::OpKind::LoadSuperMethod
        )
    {
        return Err(format!("op `{}` cannot carry proven_target", op.kind));
    }
    if let Some(signature) = &op.cold().python_signature {
        // A def's shape on the op that creates its function, or on a keyword
        // call integration proved enters that function (HF-670).
        let creation = matches!(
            op.kind,
            crate::OpKind::FuncNew | crate::OpKind::FuncNewClosure
        ) && op.cold().task_kind.is_none()
            && op.value == i64::try_from(signature.parameter_count()).ok();
        let proven_call = op.kind == crate::OpKind::CallKeywords && op.proven_target;
        // A stable cell load carries the actual function object and its shape.
        // Wire fragments spell the target until decoded into their own table.
        let published = matches!(
            op.kind,
            crate::OpKind::ModuleGetGlobal | crate::OpKind::StaticCellLoad
        ) && op
            .cold()
            .global_slot
            .as_ref()
            .is_some_and(|slot| slot.cell && slot.init_once)
            && (op.callee.is_some() || op.s_value.as_deref().is_some_and(|s| !s.is_empty()));
        if !signature.is_well_formed() || !(creation || proven_call || published) {
            return Err(format!("invalid python_signature on op `{}`", op.kind));
        }
    }
    match (
        &op.cold().keyword_names,
        crate::call_binding::keyword_call_callee_words(op.kind),
    ) {
        (None, _) if op.kind != crate::OpKind::CallKeywords => {}
        // A keyword CALL adopts its whole value stack: the callable and
        // every value (the vector entry's custody contract, HF-670).
        (Some(names), Some(callee_words))
            if names.is_well_formed()
                && op
                    .args
                    .as_ref()
                    .is_some_and(|args| args.len() >= callee_words + names.len())
                && op.cold().argument_custody.as_ref().is_some_and(|custody| {
                    custody
                        .iter()
                        .all(|&operand| operand == crate::ParameterCustody::Transferred)
                }) => {}
        _ => {
            return Err(format!(
                "op `{}` needs keyword_names exactly when it is call_keywords (a call_loaded_method may carry them), one distinct name per keyword value, adopting every operand",
                op.kind
            ));
        }
    }
    if let Some(slot) = op.cold().task_vararg_slot
        && (op.kind != crate::OpKind::FuncNew
            || op.cold().task_kind.is_none()
            || op.direct_shape
            || op.value != Some(i64::from(slot) + 1))
    {
        return Err(format!("invalid task vararg slot on op `{}`", op.kind));
    }
    if op.direct_shape && op.kind != crate::OpKind::FuncNew {
        return Err(format!("op `{}` cannot carry direct_shape", op.kind));
    }
    if let Some(method) = &op.cold().exact_method {
        method.validate(Some(op.kind), op.value)?;
        if op.cold().task_kind.is_some() {
            return Err("a task factory cannot publish an exact method".into());
        }
    }
    if let Some(owners) = &op.cold().super_owners {
        owners.validate(Some(op.kind))?;
    }
    if op.cold().release_plan.is_some() && op.kind != crate::OpKind::ObjectNewBound {
        return Err(format!("op `{}` cannot carry release_plan", op.kind));
    }
    // A typed callee belongs only to a function reference and replaces its
    // spelling (HF-847 slice 1, I2): after decode no op carries both.
    match (op.function_reference_role(), op.callee) {
        (crate::FunctionReferenceRole::None, Some(_)) => {
            return Err(format!("op `{}` cannot carry a callee", op.kind));
        }
        (_, Some(_)) if op.s_value.is_some() => {
            return Err(format!(
                "op `{}` carries both a callee and the symbol `s_value`",
                op.kind
            ));
        }
        // A required reference names its function, by callee or by symbol
        // (HF-874): a call with no target must fail admission, not panic in
        // a backend's function compiler.
        (crate::FunctionReferenceRole::Required, None)
            if op.s_value.as_deref().is_none_or(str::is_empty) =>
        {
            return Err(format!("op `{}` names no function to reference", op.kind));
        }
        _ => {}
    }
    if op.bce_safe == Some(true) && !BCE_SAFE_KINDS.contains(&op.kind) {
        return Err(format!("op `{}` cannot carry bce_safe", op.kind));
    }
    if op.arena_eligible.is_some() {
        return Err(format!(
            "op `{}` cannot carry arena_eligible: {}",
            op.kind,
            crate::tir::target_info::COMPILER_ARENA_PLACEMENT_UNSUPPORTED
        ));
    }
    if let Some(type_hint) = op.type_hint.as_deref() {
        validate_clean_symbol(type_hint, &format!("op `{}` type_hint", op.kind))?;
    }
    if op.kind == crate::OpKind::BuiltinFunc {
        let name_arg_count = op.args.as_ref().map_or(0, Vec::len);
        match op.cold().builtin_name.as_deref() {
            Some(builtin_name) => {
                validate_clean_symbol(builtin_name, "builtin_func builtin_name")?;
                match name_arg_count {
                    1 => {}
                    0 => {
                        return Err(
                            "builtin_func builtin_name requires exactly one name operand, found none"
                                .to_string(),
                        );
                    }
                    found => {
                        return Err(format!(
                            "builtin_func builtin_name requires exactly one name operand, found {found}",
                        ));
                    }
                }
            }
            None if name_arg_count == 0 => {}
            None => {
                return Err(format!(
                    "builtin_func name operand requires builtin_name metadata, found {name_arg_count} operand(s)",
                ));
            }
        }
    } else if op.cold().builtin_name.is_some() {
        return Err(format!("op `{}` cannot carry builtin_name", op.kind));
    }
    if let Some(runtime_symbol) = op.cold().runtime_symbol.as_deref() {
        validate_clean_symbol(runtime_symbol, &format!("op `{}` runtime_symbol", op.kind))?;
        if !op.kind.may_carry_runtime_symbol() {
            return Err(format!("op `{}` cannot carry runtime_symbol", op.kind));
        }
    }
    if op.runtime_requirement_bits != 0 {
        if !op.kind.may_carry_runtime_requirement_bits() {
            return Err(format!(
                "op `{}` cannot carry runtime_requirement_bits",
                op.kind
            ));
        }
        if SimpleIrRuntimeRequirements::from_bits(op.runtime_requirement_bits).is_none() {
            return Err(format!(
                "op `{}` carries unknown runtime_requirement_bits {}",
                op.kind, op.runtime_requirement_bits
            ));
        }
    }
    if op.async_work_poll && !op.kind.may_carry_async_work_poll_marker() {
        return Err(format!("op `{}` cannot carry async_work_poll", op.kind));
    }
    if op.kind.is_exception_check() != op.exception_edge.is_some() {
        return Err(format!(
            "op `{}` requires an exceptional edge kind exactly when it is a check",
            op.kind
        ));
    }
    if op.kind.is_exception_check() && op.cold().exception_source.is_some() {
        return Err("exceptional checks carry an edge kind, not a producer source kind".into());
    }
    if let Some(location) = op.cold().frame_location
        && (location < 0
            || op.exception_edge != Some(crate::tir::op_kinds_generated::ExceptionEdgeKind::Origin))
    {
        return Err(format!(
            "op `{}` may carry a nonnegative frame_location only as an Origin check",
            op.kind
        ));
    }
    if op.unwind
        && (op.kind != crate::OpKind::RetVoid
            || op.args.as_ref().is_some_and(|args| !args.is_empty()))
    {
        return Err("unwind must be a value-less ret_void".into());
    }
    validate_argument_custody(op)?;
    validate_native_callable_fields(op)?;
    Ok(())
}

fn validate_native_callable_fields(op: &OpIR) -> Result<(), String> {
    let has_native_callable = op.cold().native_callable_export.is_some()
        || op.cold().native_callable_binding.is_some()
        || op.cold().native_callable_symbol.is_some()
        || op.cold().native_callable_abi.is_some();
    if !has_native_callable {
        return Ok(());
    }
    if op.kind != crate::OpKind::InvokeFfi {
        return Err(format!(
            "op `{}` cannot carry native callable export metadata",
            op.kind
        ));
    }
    let Some(export_name) = op.cold().native_callable_export.as_deref() else {
        return Err(
            "invoke_ffi native callable export requires native_callable_export".to_string(),
        );
    };
    validate_clean_symbol(export_name, "invoke_ffi native_callable_export")?;
    let Some(binding) = op.cold().native_callable_binding.as_deref() else {
        return Err(format!(
            "invoke_ffi native callable export `{export_name}` requires native_callable_binding"
        ));
    };
    let Some(binding) = crate::tir::op_routing::NativeCallableBinding::from_token(binding) else {
        return Err(format!(
            "invoke_ffi native callable export `{export_name}` has unsupported binding `{binding}`"
        ));
    };
    let Some(abi) = op.cold().native_callable_abi.as_deref() else {
        return Err(format!(
            "invoke_ffi native callable export `{export_name}` requires native_callable_abi"
        ));
    };
    validate_clean_symbol(abi, "invoke_ffi native_callable_abi")?;
    let Some(parsed_abi) = parse_native_callable_abi(abi) else {
        return Err(format!(
            "invoke_ffi native callable export `{export_name}` has unknown native_callable_abi `{abi}`; expected one of: {NATIVE_CALLABLE_ABI_CHOICES}"
        ));
    };
    if binding == crate::tir::op_routing::NativeCallableBinding::ModuleAttr
        && parsed_abi.requires_direct_symbol_binding()
    {
        return Err(format!(
            "invoke_ffi native callable export `{export_name}` uses module_attr direct-symbol ABI `{abi}`"
        ));
    }
    if binding == crate::tir::op_routing::NativeCallableBinding::DirectSymbol {
        let Some(symbol) = op.cold().native_callable_symbol.as_deref() else {
            return Err(format!(
                "invoke_ffi native callable export `{export_name}` direct_symbol requires native_callable_symbol"
            ));
        };
        validate_clean_symbol(symbol, "invoke_ffi native_callable_symbol")?;
    }
    let Some(args) = op.args.as_ref() else {
        return Err(format!(
            "invoke_ffi native callable export `{export_name}` requires an args payload"
        ));
    };
    if let Some(fixed_payload_arity) = parsed_abi.fixed_arity() {
        let expected = fixed_payload_arity
            + usize::from(binding == crate::tir::op_routing::NativeCallableBinding::ModuleAttr);
        if args.len() != expected {
            return Err(format!(
                "invoke_ffi native callable export `{export_name}` with ABI `{abi}` has {} argument(s), expected {expected}",
                args.len()
            ));
        }
    }
    Ok(())
}

/// Custody vectors have one encoding: absent (every position borrowed), or one
/// entry per position naming at least one transfer.
pub(crate) fn validate_custody_projection(
    custody: &[ParameterCustody],
    positions: usize,
    what: &str,
) -> Result<(), String> {
    if custody.len() != positions {
        return Err(format!(
            "{what} names {} entries for {positions} positions",
            custody.len()
        ));
    }
    if !custody.contains(&ParameterCustody::Transferred) {
        return Err(format!(
            "{what} transfers nothing; all-borrowed custody is absent"
        ));
    }
    Ok(())
}

/// Typed `argument_custody` marks a source Python call instruction, on a
/// spelling with a generated `[[source_call_kind]]` row. A raw direct call
/// carries its target's parameter custody, which the whole-document check
/// compares. A dynamic source call adopts every argument, as CPython's CALL
/// does. Its callable goes with its call form: a builder call's form is its
/// builder's, checked against the builder's `callargs_new`, and every other
/// callable belongs to an ordinary call, which adopts it.
fn validate_argument_custody(op: &OpIR) -> Result<(), String> {
    let Some(custody) = op.cold().argument_custody.as_deref() else {
        return Ok(());
    };
    if !kind_is_source_call(op.kind) {
        return Err(format!("op `{}` cannot carry argument_custody", op.kind));
    }
    validate_custody_projection(
        custody,
        op.args.as_ref().map_or(0, Vec::len),
        &format!("op `{}` argument_custody", op.kind),
    )?;
    if matches!(
        simpleir_call_target_role(op.kind),
        Some(SimpleIrCallTargetRole::InternalRequired | SimpleIrCallTargetRole::ExternalOrRuntime)
    ) {
        return Ok(());
    }
    let callable = kind_source_call_callable_operand(op.kind);
    let builder_call = kind_consumed_operand_table(op.kind, custody.len()).is_some();
    for (position, &actual) in custody.iter().enumerate() {
        if builder_call && Some(position) == callable {
            continue;
        }
        if actual != ParameterCustody::Transferred {
            return Err(format!(
                "op `{}` operand {position} custody {actual:?} disagrees with its source call, which adopts it",
                op.kind,
            ));
        }
    }
    Ok(())
}

fn validate_clean_symbol(value: &str, label: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{label} must be nonempty"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{label} must not contain control characters"));
    }
    Ok(())
}

#[cfg(test)]
mod op_shape_tests {
    use super::*;
    use crate::tir::op_kinds_generated::SIMPLEIR_OP_SHAPES;

    /// HF-874: a required function reference with neither a callee nor a
    /// symbol fails admission; the native backend once panicked on it.
    #[test]
    fn required_function_references_name_their_function() {
        for kind in [
            crate::OpKind::CallGuarded,
            crate::OpKind::CallInternal,
            crate::OpKind::FuncNew,
            crate::OpKind::FuncNewClosure,
        ] {
            assert_eq!(
                kind.function_reference_role(),
                crate::FunctionReferenceRole::Required
            );
            let named = |callee, s_value: Option<&str>| OpIR {
                callee,
                s_value: s_value.map(str::to_string),
                ..OpIR::new(kind)
            };
            assert!(
                validate_representation_fields(&named(Some(crate::FunctionId(1)), None)).is_ok()
            );
            assert!(validate_representation_fields(&named(None, Some("py.m.f"))).is_ok());
            for unnamed in [named(None, None), named(None, Some(""))] {
                let error = validate_representation_fields(&unnamed).unwrap_err();
                assert!(error.contains("names no function to reference"), "{error}");
            }
        }
    }

    #[test]
    fn state_transition_rejects_the_retired_frame_result_operand() {
        let mut op = OpIR {
            kind: crate::OpKind::StateTransition,
            args: Some(vec!["future".into(), "pending".into()]),
            value: Some(1),
            out: Some("ready".into()),
            ..OpIR::new(crate::OpKind::StateTransition)
        }
        .with_cold(|cold| {
            cold.await_slot = Some(0);
        });
        validate_simple_op_shape(&op).unwrap();
        op.args.as_mut().unwrap().insert(1, "result_slot".into());
        assert_eq!(
            validate_simple_op_shape(&op).unwrap_err().violation,
            OpShapeViolation::OperandCount {
                expected: 2,
                actual: Some(3),
            },
        );
    }

    #[test]
    fn executable_symbols_reject_numeric_identity_without_erasing_dynamic_diagnostics() {
        for (kind, operands) in [
            (crate::OpKind::Call, 0),
            (crate::OpKind::CallInternal, 0),
            (crate::OpKind::CodeSlotSet, 2),
            (crate::OpKind::ModuleSlot, 0),
        ] {
            assert!(validate_op_shape(kind, Some(operands), None).is_ok());
            for value in [i64::MIN, -1, 0, 1, i64::MAX] {
                let error = validate_op_shape(kind, Some(operands), Some(value)).unwrap_err();
                assert_eq!(error.kind, kind.as_str());
                assert_eq!(error.violation, OpShapeViolation::ForbiddenValue);
            }
        }
        // A frame entry may carry its synchronous frame's home count.
        for homes in [None, Some(0), Some(3)] {
            assert!(validate_op_shape(crate::OpKind::TraceEnterSlot, Some(0), homes).is_ok());
        }
        assert_eq!(
            validate_op_shape(crate::OpKind::TraceEnterSlot, Some(0), Some(-1))
                .unwrap_err()
                .violation,
            OpShapeViolation::NonNegativeValue { actual: Some(-1) }
        );
        for kind in [crate::OpKind::CodeSlotSet, crate::OpKind::TraceEnterSlot] {
            for symbol in [None, Some("")] {
                assert_eq!(
                    validate_program_slot_symbol(kind, symbol)
                        .unwrap_err()
                        .violation,
                    OpShapeViolation::CodeSlotSymbol
                );
            }
            assert!(validate_program_slot_symbol(kind, Some("module.function")).is_ok());
        }
        assert!(validate_op_shape(crate::OpKind::CallFunc, Some(1), Some(7)).is_ok());
        assert!(validate_op_shape(crate::OpKind::CodeSlotsInit, None, Some(7)).is_ok());
        for symbol in [None, Some("")] {
            assert_eq!(
                validate_program_slot_symbol(crate::OpKind::ModuleSlot, symbol)
                    .unwrap_err()
                    .violation,
                OpShapeViolation::ModuleSlotSymbol
            );
        }
        let mut slot = OpIR {
            kind: crate::OpKind::ModuleSlot,
            s_value: Some("pkg.sub".into()),
            ..crate::OpIR::new(crate::OpKind::ModuleSlot)
        };
        assert_eq!(
            validate_simple_op_shape(&slot).unwrap_err().violation,
            OpShapeViolation::MissingResult
        );
        slot.out = Some("v0".into());
        assert!(validate_simple_op_shape(&slot).is_ok());
    }

    /// HF-220: the generated carriers name a class statement; nothing else may.
    #[test]
    fn class_statement_symbols_belong_to_their_generated_carriers_only() {
        use crate::tir::op_kinds_generated::SIMPLEIR_CLASS_DEFINITION_CARRIER_KINDS;
        for &kind in SIMPLEIR_CLASS_DEFINITION_CARRIER_KINDS {
            assert!(validate_class_definition_symbol(kind, Some("class:m:P"), false).is_ok());
            for symbol in [None, Some("")] {
                assert_eq!(
                    validate_class_definition_symbol(kind, symbol, false)
                        .unwrap_err()
                        .violation,
                    OpShapeViolation::ClassDefinitionSymbol
                );
            }
        }
        for kind in [crate::OpKind::GetAttrGenericPtr, crate::OpKind::CodeSlotSet] {
            assert!(validate_class_definition_symbol(kind, None, false).is_ok());
            assert_eq!(
                validate_class_definition_symbol(kind, Some("class:m:P"), false)
                    .unwrap_err()
                    .violation,
                OpShapeViolation::ForbiddenClassDefinition
            );
        }
        for kind in [
            crate::OpKind::ModuleGetGlobal,
            crate::OpKind::StaticCellLoad,
        ] {
            assert!(validate_class_definition_symbol(kind, Some("class:m:P"), true).is_ok());
            assert!(validate_class_definition_symbol(kind, Some("class:m:P"), false).is_err());
            assert!(validate_class_definition_symbol(kind, Some(""), true).is_err());
        }
        let mut guard = OpIR {
            kind: crate::OpKind::GuardLayout,
            args: Some(vec!["obj".into(), "version".into()]),
            out: Some("ok".into()),
            ..crate::OpIR::new(crate::OpKind::GuardLayout)
        };
        assert_eq!(
            validate_simple_op_shape(&guard).unwrap_err().violation,
            OpShapeViolation::ClassDefinitionSymbol
        );
        guard.cold_mut().class_definition = Some("class:m:P".into());
        assert!(validate_simple_op_shape(&guard).is_ok());
        // The retired class-handle operand is a shape error, not a fallback.
        guard.args = Some(vec!["obj".into(), "class".into(), "version".into()]);
        assert!(matches!(
            validate_simple_op_shape(&guard).unwrap_err().violation,
            OpShapeViolation::OperandCount { .. }
        ));
    }

    #[test]
    fn generated_shapes_reject_incomplete_and_excess_payloads_without_defaults() {
        for shape in SIMPLEIR_OP_SHAPES {
            let value = (shape.value_rule == SimpleIrOpValueRule::NonNegative).then_some(0);
            assert!(validate_op_shape(shape.kind, Some(shape.operands), value).is_ok());
            assert!(matches!(
                validate_op_shape(shape.kind, Some(shape.operands + 1), value),
                Err(OpShapeDiagnostic {
                    violation: OpShapeViolation::OperandCount { .. },
                    ..
                })
            ));
            if shape.operands > 0 {
                for actual in [None, Some(shape.operands - 1)] {
                    assert!(matches!(
                        validate_op_shape(shape.kind, actual, value),
                        Err(OpShapeDiagnostic {
                            violation: OpShapeViolation::OperandCount { .. },
                            ..
                        })
                    ));
                }
            } else {
                assert!(validate_op_shape(shape.kind, None, value).is_ok());
            }
            if shape.value_rule == SimpleIrOpValueRule::NonNegative {
                for value in [None, Some(-1), Some(i64::MIN)] {
                    assert!(matches!(
                        validate_op_shape(shape.kind, Some(shape.operands), value),
                        Err(OpShapeDiagnostic {
                            violation: OpShapeViolation::NonNegativeValue { .. },
                            ..
                        })
                    ));
                }
                assert!(
                    validate_op_shape(shape.kind, Some(shape.operands), Some(i64::MAX)).is_ok()
                );
            }
        }
        let mut matcher = OpIR::new(crate::OpKind::ExceptionMatchBuiltin);
        matcher.args = Some(vec!["error".into()]);
        matcher.value = Some(31); // TypeError
        assert!(validate_simple_op_shape(&matcher).is_ok());
        matcher.s_value = Some("ValueError".into());
        assert!(matches!(
            validate_simple_op_shape(&matcher),
            Err(OpShapeDiagnostic {
                violation: OpShapeViolation::BuiltinExceptionSpelling,
                ..
            })
        ));
        // Source lines are not code-slot identities and retain their distinct policy.
        assert!(validate_op_shape(crate::OpKind::Line, None, None).is_ok());
        assert!(validate_op_shape(crate::OpKind::CodeNew, Some(9), None).is_ok());
    }
}
