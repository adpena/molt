use molt_ir::deterministic_hash::HashMap;

use crate::ir::OpIR;
use crate::tir::ops::{AttrDict, AttrValue, OpCode, TirOp};
use crate::tir::simple_value_names::value_var;

// ---------------------------------------------------------------------------
// Structural annotation propagation
// ---------------------------------------------------------------------------

/// Annotate a SimpleIR [`OpIR`] with non-semantic transport metadata that is
/// still required by specific backend consumers.
pub(super) fn annotate_type_flags(opir: &mut OpIR, tir_op: &TirOp) {
    // Restore source-site coordinates for source/binary attribution and
    // traceback caret annotations. SourceSite is the only decoder for the
    // line/column attr family, so this boundary cannot drift on raw keys.
    if let Some(site) = tir_op.source_site() {
        opir.source_line.get_or_insert(site.line as i64);
        if let Some(col) = site.col {
            opir.col_offset.get_or_insert(col as i64);
        }
        if let Some(end_col) = site.end_col {
            opir.end_col_offset.get_or_insert(end_col as i64);
        }
    }
    if let Some(op_idx) = tir_op.source_op_index() {
        let value = i64::try_from(op_idx).expect("source op index exceeds i64");
        opir.source_op_idx.get_or_insert(value);
    }
}

pub(super) fn annotate_lowered_op(
    opir: &mut OpIR,
    tir_op: &TirOp,
    original_to_new_label: &HashMap<i64, i64>,
) {
    annotate_type_flags(opir, tir_op);
    opir.stable_instance_class =
        molt_ir::class_identity::stable_allocation_class(&tir_op.attrs).is_some();
    if let Some(AttrValue::Int(bits)) = tir_op.attrs.get("runtime_requirement_bits") {
        opir.runtime_requirement_bits = (*bits).try_into().unwrap_or_else(|_| {
            panic!("TIR runtime_requirement_bits is outside the generated bitset domain: {bits}")
        });
    }
    opir.proven_target = tir_op.proven_target();
    // The typed callee (HF-847 slice 1) travels to every SimpleIR consumer.
    opir.callee = tir_op.callee;
    // The typed runtime call target decoded at ingest (HF-821 B1). A lowering
    // that itself targets a runtime entry has already set it.
    if tir_op.runtime.is_some() {
        opir.runtime = tir_op.runtime;
    }
    opir.passes_execution_context = matches!(
        tir_op.attrs.get("passes_execution_context"),
        Some(AttrValue::Bool(true))
    );
    opir.exception_edge = tir_op.exception_edge_kind();
    opir.async_work_poll = tir_op.opcode != OpCode::CheckException && tir_op.is_async_work_poll();
    // A source call's typed operand custody is aligned with its operands,
    // which the call's lowering emits as `args`, in order.
    let argument_custody = tir_op.argument_custody();
    if let Some(custody) = &argument_custody {
        assert_eq!(
            opir.args.as_ref().map(Vec::len),
            Some(custody.len()),
            "`{}` lowered with operands misaligned from its argument custody",
            opir.kind
        );
    }
    // The rare transport facts, written in one step: an operation that
    // carries none keeps no cold storage (HF-887).
    opir.set_cold(|cold| {
        if let Some(AttrValue::Str(name)) = tir_op.attrs.get("builtin_name") {
            cold.builtin_name = Some(name.clone());
        }
        // Canonical callable provenance and execution-context threading are
        // typed SimpleIR transport fields carried as TIR attrs during
        // optimization. They must survive every relift/back-conversion before
        // target admission and source emission consume them.
        if let Some(AttrValue::Str(symbol)) = tir_op.attrs.get("runtime_symbol") {
            cold.runtime_symbol = Some(symbol.clone());
        }
        // The class statement a layout guard trusts (HF-220) is a typed
        // transport field; every relift and back-conversion keeps it.
        if let Some(AttrValue::Str(symbol)) = tir_op.attrs.get("class_definition") {
            cold.class_definition = Some(symbol.clone());
        }
        // An allocation's proven instance plan rides with it across every
        // relift (HF-202).
        if let Some(&AttrValue::Int(words)) =
            tir_op.attrs.get(molt_ir::class_identity::RELEASE_PLAN_ATTR)
        {
            cold.release_plan =
                Some(u16::try_from(words).expect("a release plan's field words come from a u16"));
        }
        cold.exact_method = molt_ir::class_identity::ExactMethod::from_tir(tir_op)
            .expect("verified method publication");
        cold.super_owners =
            molt_ir::class_identity::SuperOwners::from_tir(tir_op).expect("verified super owners");
        // A class definition stamp's exact field slots ride with its class.
        if let Some(AttrValue::Bytes(bytes)) = tir_op
            .attrs
            .get(molt_ir::class_identity::EXACT_FIELD_SLOTS_ATTR)
        {
            cold.exact_field_slots = Some(
                molt_ir::class_identity::decode_field_slots(bytes)
                    .expect("exact field slots decode from their own encoding"),
            );
        }
        // The module global slot a read or store names (call_anatomy.md 4.5)
        // is a typed transport fact; every relift and back-conversion keeps it.
        cold.global_slot = tir_op.global_slot();
        cold.method_site = tir_op.method_site();
        cold.runtime_candidate = molt_ir::tir::call_targets::runtime_candidate(tir_op);
        cold.python_signature = tir_op.python_signature();
        cold.keyword_names = tir_op.keyword_names();
        cold.exception_source = tir_op.exception_source_kind();
        cold.frame_location = tir_op.frame_location();
        if argument_custody.is_some() {
            cold.argument_custody = argument_custody;
        }
    });
    // Result-lifetime facts are TIR attrs, not opcode-local syntax. Preserve
    // them through every TIR -> SimpleIR custody boundary so native's
    // optimize-roundtrip -> terminal-drop relift sees the same finalizer facts
    // the frontend/SSA path proved. This covers object_new_bound, call_bind, and
    // any future result producer whose runtime class is proven to define __del__.
    if !tir_op.results.is_empty()
        && matches!(tir_op.attrs.get("defines_del"), Some(AttrValue::Bool(true)))
    {
        opir.defines_del = Some(true);
    }
    if (opir.kind.is_exception_check()
        || matches!(
            opir.kind,
            molt_ir::OpKind::TryStart | molt_ir::OpKind::TryEnd
        ))
        && let Some(orig_id) = opir.value
        && let Some(&new_id) = original_to_new_label.get(&orig_id)
    {
        opir.value = Some(new_id);
    }
}

// ---------------------------------------------------------------------------
// Helper utilities
// ---------------------------------------------------------------------------

pub(super) fn binary_op(kind: molt_ir::OpKind, op: &TirOp, out: Option<String>) -> OpIR {
    OpIR {
        kind,
        args: Some(operand_args(op)),
        out,
        ..OpIR::new(kind)
    }
}

pub(super) fn unary_op(kind: molt_ir::OpKind, op: &TirOp, out: Option<String>) -> OpIR {
    OpIR {
        kind,
        args: Some(operand_args(op)),
        out,
        ..OpIR::new(kind)
    }
}

pub(super) fn operand_args(op: &TirOp) -> Vec<String> {
    op.operands.iter().map(|v| value_var(*v)).collect()
}

pub(super) fn attr_int(attrs: &AttrDict, key: &str) -> Option<i64> {
    match attrs.get(key) {
        Some(AttrValue::Int(i)) => Some(*i),
        _ => None,
    }
}

pub(super) fn attr_float(attrs: &AttrDict, key: &str) -> Option<f64> {
    match attrs.get(key) {
        Some(AttrValue::Float(f)) => Some(*f),
        _ => None,
    }
}

pub(super) fn attr_str(attrs: &AttrDict, key: &str) -> Option<String> {
    match attrs.get(key) {
        Some(AttrValue::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

/// TIR results and SimpleIR stream outputs are separate: zero-result
/// side-effect ops may still carry `_simple_out` for round-trip fidelity.
pub(super) fn result_or_stream_out(op: &TirOp, result_out: Option<String>) -> Option<String> {
    result_out.or_else(|| attr_str(&op.attrs, "_simple_out"))
}

pub(super) fn attr_bool(attrs: &AttrDict, key: &str) -> Option<bool> {
    match attrs.get(key) {
        Some(AttrValue::Bool(b)) => Some(*b),
        _ => None,
    }
}

pub(super) fn attr_bytes(attrs: &AttrDict, key: &str) -> Option<Vec<u8>> {
    match attrs.get(key) {
        Some(AttrValue::Bytes(b)) => Some(b.clone()),
        _ => None,
    }
}
