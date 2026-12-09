use molt_ir::deterministic_hash::HashMap;

use crate::ir::OpIR;
use crate::tir::ops::{AttrDict, AttrValue, OpCode, TirOp};
use crate::tir::simple_value_names::SimpleValueNames;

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
    names: &molt_ir::tir::names::TirNameInterner,
    original_to_new_label: &HashMap<i64, i64>,
) {
    annotate_type_flags(opir, tir_op);
    opir.stable_instance_class = molt_ir::class_identity::stable_allocation_class(tir_op).is_some();
    let requirement_bits = tir_op.flags().requirements().bits();
    if requirement_bits != 0 {
        opir.runtime_requirement_bits = requirement_bits;
    }
    opir.proven_target = tir_op.proven_target();
    // The typed callee (HF-847 slice 1) travels to every SimpleIR consumer.
    opir.callee = tir_op.callee;
    // The typed runtime call target decoded at ingest (HF-821 B1). A lowering
    // that itself targets a runtime entry has already set it.
    if tir_op.runtime.is_some() {
        opir.runtime = tir_op.runtime;
    }
    opir.passes_execution_context =
        tir_op.has_flag(molt_ir::tir::op_flags::TirOpFlag::PassesExecutionContext);
    opir.exception_edge = tir_op.exception_edge_kind();
    opir.async_work_poll = tir_op.opcode != OpCode::CheckException && tir_op.is_async_work_poll();
    // A source call's typed operand custody is aligned with its operands,
    // which the call's lowering emits as `args`, in order.
    let argument_custody = tir_op.argument_custody().map(<[_]>::to_vec);
    if let Some(custody) = &argument_custody {
        assert_eq!(
            opir.args.as_ref().map(Vec::len),
            Some(custody.len()),
            "`{}` lowered with operands misaligned from its argument custody",
            opir.kind
        );
    }
    // The rare transport facts, written in one step. An operation that
    // carries none keeps no cold storage (HF-887).
    opir.set_cold(|cold| {
        let routing = tir_op.routing();
        cold.builtin_name = routing
            .builtin_name
            .as_ref()
            .map(|&name| names.resolve(name).to_owned());
        cold.runtime_symbol = routing
            .runtime_symbol
            .as_ref()
            .map(|&name| names.resolve(name).to_owned());
        cold.class_definition = routing
            .class_definition
            .as_ref()
            .map(|name| name.symbol(names).to_owned());
        let facts = tir_op.definition_facts();
        cold.release_plan = facts.release_plan;
        cold.exact_method = facts.exact_method.clone();
        cold.super_owners = facts.super_owners.clone();
        cold.exact_field_slots = facts.exact_field_slots.as_ref().map(|slots| {
            slots
                .iter()
                .map(|&(name, offset)| (names.resolve(name).to_owned(), offset))
                .collect()
        });
        // The module global slot a read or store names (call_anatomy.md 4.5)
        // is a typed transport fact; every relift and back-conversion keeps it.
        cold.global_slot = tir_op
            .global_slot()
            .map(|slot| slot.map_module(|name| names.resolve(*name).to_owned()));
        cold.method_site = tir_op.method_site();
        cold.runtime_candidate = facts.runtime_candidate;
        cold.python_signature = tir_op
            .python_signature()
            .map(|signature| signature.map_names(|&name| names.resolve(name).to_owned()));
        cold.keyword_names = tir_op
            .keyword_names()
            .map(|keywords| keywords.map_names(|&name| names.resolve(name).to_owned()));
        cold.exception_source = tir_op.exception_source_kind();
        cold.frame_location = tir_op.frame_location();
        if argument_custody.is_some() {
            cold.argument_custody = argument_custody;
        }
    });
    // Result-lifetime flags apply to any result producer. Preserve
    // them through every TIR -> SimpleIR custody boundary so native's
    // optimize-roundtrip -> terminal-drop relift sees the same finalizer facts
    // the frontend/SSA path proved. This covers object_new_bound, call_bind, and
    // any future result producer whose runtime class is proven to define __del__.
    if !tir_op.results.is_empty() && tir_op.has_flag(molt_ir::tir::op_flags::TirOpFlag::DefinesDel)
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

pub(super) fn operand_op(
    kind: molt_ir::OpKind,
    op: &TirOp,
    out: Option<String>,
    value_names: &SimpleValueNames,
) -> OpIR {
    OpIR {
        kind,
        args: Some(operand_args(op, value_names)),
        out,
        ..OpIR::new(kind)
    }
}

pub(super) fn operand_args(op: &TirOp, value_names: &SimpleValueNames) -> Vec<String> {
    op.operands
        .iter()
        .map(|&id| value_names.value_name(id))
        .collect()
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

/// Zero-result side effects may still carry an authored stream output.
pub(super) fn result_or_stream_out(
    op: &TirOp,
    names: &molt_ir::tir::names::TirNameInterner,
    result_out: Option<String>,
) -> Option<String> {
    result_out.or_else(|| op.simple_ir_out_spelling(names).map(str::to_owned))
}

pub(super) fn attr_bytes(attrs: &AttrDict, key: &str) -> Option<Vec<u8>> {
    match attrs.get(key) {
        Some(AttrValue::Bytes(b)) => Some(b.clone()),
        _ => None,
    }
}
