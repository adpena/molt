use crate::deterministic_hash::HashMap;
use crate::tir::op_kinds_generated::ProofKind;

use crate::ir::OpIR;

use super::super::call_targets::{gpu_runtime_fn_for_simple_kind, ingest_runtime_target};
use super::super::dominators;
use super::super::op_kinds_generated::{
    kind_to_opcode_table, opcode_ssa_s_value_attr_key_table,
    simpleir_first_trailing_result_arg_table,
};
use super::super::ops::{
    ASYNC_WORK_POLL_ATTR, AttrDict, AttrValue, OpCode, OpPayload, StarShape, TirOp,
};
use super::super::simple_def_use::{SimpleIrResultField, visit_simple_ir_results};
use super::super::types::TirType;
use super::super::values::ValueId;
use super::variables::{
    is_variable, simple_ir_ssa_result_count, simple_var_field_is_transport_fact,
    simple_var_field_is_value_operand, visit_simple_ir_ssa_result_slots,
};
use super::*;

impl<'a> SsaContext<'a> {
    /// Reserved singleton reads and ordinary names have one resolution path
    /// across semantic argument, var, and terminator reads. Unresolved fields
    /// on registered preserved operations remain transport metadata instead.
    /// Reserved `none` is never a mutable stack entry or a textual string literal.
    pub(super) fn resolve_known_or_reserved_operand(
        &mut self,
        op_idx: usize,
        name: &str,
        var_stacks: &HashMap<String, Vec<ValueId>>,
    ) -> Option<ValueId> {
        if name == "none" {
            Some(self.materialize_simple_literal(op_idx, name))
        } else if is_variable(name) {
            self.resolve_known_var(name, var_stacks)
        } else {
            None
        }
    }

    fn materialize_simple_literal(&mut self, op_idx: usize, value: &str) -> ValueId {
        let mut attrs = AttrDict::default();
        let opcode = if value == "none" {
            OpCode::ConstNone
        } else if let Ok(value) = value.parse::<i64>() {
            attrs.insert("value".into(), AttrValue::Int(value));
            OpCode::ConstInt
        } else if let Ok(value) = value.parse::<f64>() {
            attrs.insert("f_value".into(), AttrValue::Float(value));
            OpCode::ConstFloat
        } else {
            // Existing nonnumeric metadata literals (for example class names)
            // remain strings; this does not introduce boolean-token syntax.
            attrs.insert("s_value".into(), AttrValue::Str(value.to_string()));
            OpCode::ConstStr
        };
        let result = self.fresh_value_typed();
        let mut constant = TirOp::new(opcode, vec![], vec![result]).with_attrs(attrs);
        self.stamp_source_identity(&mut constant, op_idx);
        self.pending_inline_consts.push(constant);
        result
    }

    pub(super) fn translate_op(
        &mut self,
        bid: usize,
        op_idx: usize,
        op: &OpIR,
        var_stacks: &HashMap<String, Vec<ValueId>>,
    ) -> TirOp {
        // A class allocation whose plain layout the closed world proved
        // (`class_model.release_plan`) is its own opcode: it runs no Python
        // and only its own allocation can fail (design alloc.design.md S1).
        let opcode = if op.kind == crate::OpKind::ObjectNewBound && op.cold().release_plan.is_some()
        {
            OpCode::ObjectAllocPlanned
        } else {
            kind_to_opcode(op.kind)
        };
        let mapped_kind = kind_to_opcode_table(op.kind).is_some();
        // Resolve operands from args.
        // SimpleIR args can be variable names OR inline constants (e.g., "1", "3.14").
        // Variables resolve via var_stacks; constants get a fresh ConstInt/ConstFloat value.
        let mut operands = Vec::new();
        if let Some(args) = &op.args {
            let read_arity = simpleir_first_trailing_result_arg_table(op.kind)
                .unwrap_or(args.len())
                .min(args.len());
            for a in args.iter().take(read_arity) {
                let value = self
                    .resolve_known_or_reserved_operand(op_idx, a, var_stacks)
                    .unwrap_or_else(|| self.materialize_simple_literal(op_idx, a));
                operands.push(value);
            }
        }
        // If `var` is an input (not a local-slot mutation target or transport
        // spelling), resolve it too. For `copy_var`/`load_var`, an explicit
        // args[0] is the value source and `var` is local-name transport.
        let mut var_operand_index = None;
        if simple_var_field_is_value_operand(op)
            && let Some(v) = &op.var
            && let Some(vid) = if mapped_kind {
                self.resolve_known_or_reserved_operand(op_idx, v, var_stacks)
            } else if is_variable(v) {
                // A registered preserved operation carries unresolved `var` verbatim;
                // only an actual SSA name proves that this field is a read.
                self.resolve_known_var(v, var_stacks)
            } else {
                None
            }
        {
            var_operand_index = Some(operands.len());
            operands.push(vid);
        }
        if dominators::is_exception_transfer_edge(opcode)
            && let Some(target_bid) = self.cfg.exception_target(bid)
        {
            // Exception-transfer operands are the target block's serialized
            // SSA environment, not ordinary SimpleIR value operands. Frontend
            // transfer ops have no explicit data operands; replacing rather
            // than appending makes this one authority for CheckException,
            // TryStart, and every generated wire alias. Target resolution reuses
            // the exact CFG edge that placed the handler's block arguments.
            operands.clear();
            var_operand_index = None;
            operands.extend(self.collect_branch_args(target_bid, var_stacks));
        }

        // Create result value if this op produces an output.
        let mut results = Vec::new();
        // A wire destination names a result for later use. The instruction
        // still produces its fixed result slots when that name is discarded.
        let result_count = simple_ir_ssa_result_count(op).max(
            crate::tir::op_kinds_generated::opcode_fixed_result_count_table(opcode).unwrap_or(0),
        );
        results.reserve(result_count);
        for _ in 0..result_count {
            results.push(self.fresh_value_typed());
        }

        // An unpack's arity is its result count; a starred unpack's wire
        // `value` is the typed star position. Neither becomes an attr.
        let payload = match op.kind {
            crate::OpKind::UnpackStar => match op.value.map(u32::try_from) {
                Some(Ok(before)) => OpPayload::Star(StarShape { before }),
                _ => OpPayload::None,
            },
            _ => OpPayload::None,
        };
        let value = match op.kind {
            crate::OpKind::UnpackSequence | crate::OpKind::UnpackStar => None,
            _ => op.value,
        };

        // Build attrs from literal values on the op.
        let mut attrs = AttrDict::default();
        if let Some(v) = value {
            // ConstBool values must be stored as AttrValue::Bool so that
            // downstream passes (SCCP, canonicalize, GVN) can read the
            // boolean constant correctly.  The SSA lift previously stored
            // all values as AttrValue::Int, which made ConstBool(True)
            // and ConstBool(False) indistinguishable to passes that only
            // pattern-matched on AttrValue::Bool.
            if op.kind == crate::OpKind::ConstBool {
                attrs.insert("value".into(), AttrValue::Bool(v != 0));
            } else {
                attrs.insert("value".into(), AttrValue::Int(v));
            }
        }
        if let Some(v) = op.cold().f_value {
            attrs.insert("f_value".into(), AttrValue::Float(v));
        }
        if let Some(ref v) = op.s_value {
            attrs.insert("s_value".into(), AttrValue::Str(v.clone()));
        }
        if op.s_value.is_none()
            && let Some(function) = gpu_runtime_fn_for_simple_kind(op.kind)
        {
            attrs.insert(
                "s_value".into(),
                AttrValue::Str(function.symbol().to_string()),
            );
        }
        if let Some(ref v) = op.bytes {
            attrs.insert("bytes".into(), AttrValue::Bytes(v.clone()));
        }
        // Preserve additional SimpleIR metadata fields that the native backend
        // reads on specific op kinds (task kind/closure size, container_type, var).
        // Without these, passthrough ops lose critical information.
        if let Some(ref v) = op.cold().task_kind {
            attrs.insert("task_kind".into(), AttrValue::Str(v.clone()));
        }
        if let Some(v) = op.cold().task_closure_size {
            attrs.insert("task_closure_size".into(), AttrValue::Int(v));
        }
        if let Some(ref v) = op.cold().container_type {
            attrs.insert("container_type".into(), AttrValue::Str(v.clone()));
        }
        if let Some(ref v) = op.cold().native_callable_export {
            attrs.insert("native_callable_export".into(), AttrValue::Str(v.clone()));
        }
        if let Some(ref v) = op.cold().native_callable_binding {
            attrs.insert("native_callable_binding".into(), AttrValue::Str(v.clone()));
        }
        if let Some(ref v) = op.cold().native_callable_symbol {
            attrs.insert("native_callable_symbol".into(), AttrValue::Str(v.clone()));
        }
        if let Some(ref v) = op.cold().native_callable_abi {
            attrs.insert("native_callable_abi".into(), AttrValue::Str(v.clone()));
        }
        if let Some(ref v) = op.cold().builtin_name {
            attrs.insert("builtin_name".into(), AttrValue::Str(v.clone()));
        }
        if let Some(candidate) = op.cold().runtime_candidate
            && super::super::call_targets::positional_runtime_candidate(
                candidate,
                op.args.as_ref().map_or(0, Vec::len),
            )
            .is_some()
        {
            attrs.insert(
                super::super::call_targets::RUNTIME_CANDIDATE_ATTR.into(),
                AttrValue::RuntimeCandidate(candidate),
            );
        }
        if let Some(ref v) = op.cold().runtime_symbol {
            attrs.insert("runtime_symbol".into(), AttrValue::Str(v.clone()));
        }
        if let Some(ref v) = op.cold().class_definition {
            attrs.insert("class_definition".into(), AttrValue::Str(v.clone()));
        }
        if op.stable_instance_class {
            attrs.insert(
                ProofKind::StableInstanceClass.attr().into(),
                AttrValue::Bool(true),
            );
        }
        if let Some(method) = &op.cold().exact_method {
            attrs.insert(
                crate::class_identity::ExactMethod::ATTR.into(),
                method.encode(),
            );
        }
        if let Some(owners) = &op.cold().super_owners {
            attrs.insert(
                crate::class_identity::SuperOwners::ATTR.into(),
                owners.encode(),
            );
        }
        if let Some(slots) = &op.cold().exact_field_slots {
            attrs.insert(
                crate::class_identity::EXACT_FIELD_SLOTS_ATTR.into(),
                AttrValue::Bytes(crate::class_identity::encode_field_slots(slots)),
            );
        }
        if let Some(words) = op.cold().release_plan {
            attrs.insert(
                crate::class_identity::RELEASE_PLAN_ATTR.into(),
                AttrValue::Int(i64::from(words)),
            );
        }
        if op.runtime_requirement_bits != 0 {
            attrs.insert(
                "runtime_requirement_bits".into(),
                AttrValue::Int(i64::from(op.runtime_requirement_bits)),
            );
        }
        if op.passes_execution_context {
            attrs.insert("passes_execution_context".into(), AttrValue::Bool(true));
        }
        // Finalizer fact for `object_new_bound`: the instance's class defines
        // `__del__` (frontend-resolved through the MRO, excluding `object`). The
        // escape pass reads this to keep the instance heap-allocated with a live
        // refcount — never stack-promoting it to an IMMORTAL object and never
        // stripping its IncRef/DecRef — so the finalizer-aware `dec_ref_ptr`
        // dispatches `__del__` at the last reference drop.
        if op.defines_del == Some(true) {
            attrs.insert("defines_del".into(), AttrValue::Bool(true));
        }
        // Named-local fact (#58): generic lift, same shape as `defines_del`.
        if op.bound_local == Some(true) {
            attrs.insert("bound_local".into(), AttrValue::Bool(true));
        }
        if let Some(offset) = op.cold().await_slot {
            attrs.insert(
                crate::ir_schema::AWAIT_SLOT_ATTR.into(),
                AttrValue::Int(i64::from(offset)),
            );
        }
        if op.frame_slot_release == Some(true) {
            attrs.insert("frame_slot_release".into(), AttrValue::Bool(true));
        }
        if op.cold().lazy_handler_level == Some(true) {
            attrs.insert(
                crate::ir_schema::LAZY_HANDLER_LEVEL_ATTR.into(),
                AttrValue::Bool(true),
            );
        }
        if let Some(ref out) = op.out {
            attrs.insert("_simple_out".into(), AttrValue::Str(out.clone()));
        }
        let mut positional_results = false;
        visit_simple_ir_results(op, |result| {
            positional_results |= result.field == SimpleIrResultField::Var;
            if positional_results && let Some(name) = result.name {
                let index = match result.field {
                    SimpleIrResultField::Var => 0,
                    SimpleIrResultField::Out => 1,
                    SimpleIrResultField::Arg(_) => {
                        unreachable!("fixed results cannot carry trailing outputs")
                    }
                };
                attrs.insert(
                    format!("_simple_result_{index}"),
                    AttrValue::Str(name.to_string()),
                );
            }
        });
        // Trailing-argument results (e.g. `unpack_sequence` outputs) are SSA
        // values with authored names, unlike binding destinations, which name
        // mutable storage. Record them so re-lifts recover them as source
        // names: the synthetic `_v{N}` allocator only avoids spellings it
        // knows, and an unrecorded output name could be reissued to an
        // unrelated value and inherit its raw-carrier representation.
        if simpleir_first_trailing_result_arg_table(op.kind).is_some() {
            visit_simple_ir_ssa_result_slots(op, |name, index| {
                if let Some(name) = name {
                    attrs.insert(
                        format!("_simple_result_{index}"),
                        AttrValue::Str(name.to_string()),
                    );
                }
            });
        }
        // Preserve only the structural class-id hint needed by object
        // allocation round-trips. TIR scalar authority lives in `value_types`
        // and the refined LIR facts.
        if let Some(ref th) = op.type_hint {
            attrs.insert("_type_hint".into(), AttrValue::Str(th.clone()));
        }
        // An allocation's result is exactly an instance of the class
        // statement it names (I6, C1): the only producer of `Class(id)`.
        if op.kind == crate::OpKind::ObjectNewBound
            && let Some(id) = crate::class_identity::stable_allocation_class(&attrs)
        {
            let class = TirType::Class(id);
            for &result in &results {
                self.value_types.insert(result, class.clone());
            }
        }
        if let Some(source) = op.cold().exception_source {
            attrs.insert("exception_source".into(), AttrValue::Int(source as i64));
        }
        if let Some(edge) = op.exception_edge {
            attrs.insert("exception_edge".into(), AttrValue::Int(edge as i64));
        }
        if let Some(location) = op.cold().frame_location {
            attrs.insert(
                super::super::ops::FRAME_LOCATION_ATTR.into(),
                AttrValue::Int(location),
            );
        }
        if op.async_work_poll {
            assert!(
                op.kind.may_carry_async_work_poll_marker(),
                "SimpleIR op {:?} cannot carry the async-work poll marker",
                op.kind
            );
        }
        if op.async_work_poll || op.kind.is_async_work_poll() {
            attrs.insert(ASYNC_WORK_POLL_ATTR.into(), AttrValue::Bool(true));
        }

        // Opcode-specific attr key aliases: the lowering reads SimpleIR's
        // `s_value` under generated stable names. The registry owns opcode
        // membership; SSA owns copying the live attr payload.
        if let Some(ref v) = op.s_value
            && let Some(attr_key) = opcode_ssa_s_value_attr_key_table(opcode)
        {
            attrs.insert(attr_key.into(), AttrValue::Str(v.clone()));
        }

        // range_new maps to CallBuiltin but has no s_value to provide the
        // callee name.  Set it explicitly so downstream passes (range_devirt)
        // can pattern-match on name = "range".
        if op.kind == crate::OpKind::RangeNew && !attrs.contains_key("name") {
            attrs.insert("name".into(), AttrValue::Str("range".into()));
        }

        // Preserve the SimpleIR `var` spelling as transport metadata for
        // re-emission. For `copy_var`/`load_var` it is both resolved into an SSA
        // operand above and carried here as the original local-name fact; the
        // operand is value authority, `_var` is stream-identity authority.
        if simple_var_field_is_transport_fact(op.kind)
            && let Some(ref v) = op.var
        {
            attrs.insert("_var".into(), AttrValue::Str(v.clone()));
            // Record only a value actually resolved above. Unresolved var
            // spellings remain transport metadata; lowering must
            // never guess that the final positional argument came from var.
            if let Some(index) = var_operand_index {
                attrs.insert("_simple_var_operand".into(), AttrValue::Int(index as i64));
            }
        }

        // Preserve specialization identity on Copy carriers and mapped aliases.
        let origin = ((opcode == OpCode::Copy && !mapped_kind)
            || op.kind.preserves_original_kind_for_ssa())
        .then_some(op.kind);

        let mut tir_op = TirOp::new(opcode, operands, results)
            .with_origin(origin)
            .with_runtime(ingest_runtime_target(op))
            .with_callee(op.callee)
            .with_payload(payload)
            .with_attrs(attrs);
        tir_op.set_global_slot(op.cold().global_slot.as_ref());
        tir_op.set_method_site(op.cold().method_site);
        tir_op.set_proven_target(op.proven_target);
        tir_op.set_python_signature(op.cold().python_signature.as_ref());
        tir_op.set_keyword_names(op.cold().keyword_names.as_ref());
        // A source call's typed operand custody is aligned with `args`,
        // which are exactly the call's operands.
        if let Some(custody) = &op.cold().argument_custody {
            tir_op.set_argument_custody(custody);
        }
        self.stamp_source_identity(&mut tir_op, op_idx);
        tir_op
    }
}

/// Map a SimpleIR wire kind to a TIR `OpCode`.
///
/// The kind→opcode table is the single-source-of-truth op-kind registry
/// (`runtime/molt-ir/src/tir/op_kinds.toml`, generated into
/// [`crate::tir::op_kinds_generated::kind_to_opcode_table`]; see
/// `docs/design/foundation/25_op_kind_registry.md`). A kind with no first-class
/// opcode uses `OpCode::Copy` with the typed kind in `TirOp::origin`.
/// Wire decoding rejects unregistered spellings before SSA conversion.
fn kind_to_opcode(kind: crate::OpKind) -> OpCode {
    kind_to_opcode_table(kind).unwrap_or(OpCode::Copy)
}

#[cfg(test)]
mod positional_result_tests {
    use super::*;
    use crate::tir::cfg::CFG;

    #[test]
    fn fixed_results_allocate_discarded_slots_and_keep_surviving_return_identity() {
        for kind in [
            crate::OpKind::CheckedAdd,
            crate::OpKind::CheckedMul,
            crate::OpKind::IterNextUnboxed,
        ] {
            for discarded in [None, Some("none")] {
                for (var, out, returned, index) in [
                    (discarded, Some("flag"), Some("flag"), 1),
                    (Some("value"), discarded, Some("value"), 0),
                    (discarded, discarded, None, 0),
                ] {
                    let ops = vec![
                        OpIR {
                            kind: crate::OpKind::ConstInt,
                            out: Some("source".into()),
                            value: Some(1),
                            ..crate::OpIR::new(crate::OpKind::ConstInt)
                        },
                        OpIR {
                            kind,
                            var: var.map(str::to_string),
                            out: out.map(str::to_string),
                            args: Some(if kind == crate::OpKind::IterNextUnboxed {
                                vec!["source".into()]
                            } else {
                                vec!["source".into(), "source".into()]
                            }),
                            ..crate::OpIR::new(kind)
                        },
                        OpIR {
                            kind: if returned.is_some() {
                                crate::OpKind::Ret
                            } else {
                                crate::OpKind::RetVoid
                            },
                            args: returned.map(|name| vec![name.to_string()]),
                            ..crate::OpIR::new(if returned.is_some() {
                                crate::OpKind::Ret
                            } else {
                                crate::OpKind::RetVoid
                            })
                        },
                    ];
                    let cfg = CFG::build(&ops);
                    let output = super::super::convert_to_ssa(&cfg, &ops);
                    let op = output
                        .blocks
                        .iter()
                        .flat_map(|block| &block.ops)
                        .find(|op| op.opcode == kind_to_opcode(kind))
                        .unwrap();
                    assert_eq!(op.results.len(), 2, "{kind}");
                    if let Some(name) = returned {
                        assert_eq!(
                            op.attrs.get(&format!("_simple_result_{index}")),
                            Some(&AttrValue::Str(name.into()))
                        );
                        let returned = output
                            .blocks
                            .iter()
                            .find_map(|block| match &block.terminator {
                                crate::tir::blocks::Terminator::Return { values } => {
                                    values.first().copied()
                                }
                                _ => None,
                            })
                            .expect("returned surviving result");
                        assert_eq!(returned, op.results[index], "{kind}");
                    }
                }
            }
        }
    }

    #[test]
    fn trailing_argument_results_keep_their_authored_names() {
        let ops = vec![
            OpIR {
                kind: crate::OpKind::ConstNone,
                out: Some("pair".into()),
                ..crate::OpIR::new(crate::OpKind::ConstNone)
            },
            OpIR {
                kind: crate::OpKind::UnpackSequence,
                args: Some(vec!["pair".into(), "first".into(), "second".into()]),
                value: Some(2),
                ..crate::OpIR::new(crate::OpKind::UnpackSequence)
            },
            OpIR {
                kind: crate::OpKind::Ret,
                args: Some(vec!["second".into()]),
                ..crate::OpIR::new(crate::OpKind::Ret)
            },
        ];
        let cfg = CFG::build(&ops);
        let output = super::super::convert_to_ssa(&cfg, &ops);
        let unpack = output
            .blocks
            .iter()
            .flat_map(|block| &block.ops)
            .find(|op| op.opcode == OpCode::UnpackSequence)
            .expect("unpack_sequence lifts to a first-class opcode");
        assert_eq!(unpack.results.len(), 2);
        for (index, name) in ["first", "second"].into_iter().enumerate() {
            assert_eq!(
                unpack.attrs.get(&format!("_simple_result_{index}")),
                Some(&AttrValue::Str(name.into())),
                "unpack output {index} must keep its authored name"
            );
        }
    }
}
