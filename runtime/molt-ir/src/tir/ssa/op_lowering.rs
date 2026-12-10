use crate::deterministic_hash::HashMap;
use crate::tir::ops::OpDefinitionFacts;

use crate::ir::OpIR;
use crate::literal_payload::LiteralPayload;

use super::super::call_targets::{gpu_runtime_fn_for_simple_kind, ingest_runtime_target};
use super::super::dominators;
use super::super::op_flags::TirOpFlag;
use super::super::op_kinds_generated::{
    LiteralPayloadKind, SimpleIrCallTargetRole, SimpleIrRuntimeRequirements, kind_to_opcode_table,
    opcode_has_exception_label_table, opcode_has_ssa_name_table, opcode_literal_payload_kind_table,
    simpleir_call_target_role, simpleir_first_trailing_result_arg_table,
};
use super::super::ops::{
    AttrDict, AttrValue, ExceptionFrameMetadata, OpCode, OpPayload, StarShape, TirOp,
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
        let mut payload = OpPayload::None;
        let opcode = if value == "none" {
            OpCode::ConstNone
        } else if let Ok(value) = value.parse::<i64>() {
            payload = OpPayload::Int(value);
            OpCode::ConstInt
        } else if let Ok(value) = value.parse::<f64>() {
            payload = OpPayload::float(value);
            OpCode::ConstFloat
        } else {
            // Existing nonnumeric metadata literals (for example class names)
            // remain strings; this does not introduce boolean-token syntax.
            payload = OpPayload::literal_text(value);
            OpCode::ConstStr
        };
        let result = self.fresh_value_typed();
        let mut constant = TirOp::new(opcode, vec![], vec![result]).with_payload(payload);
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
        let literal_kind = opcode_literal_payload_kind_table(opcode);
        let owned_literal = matches!(literal_kind, Some(LiteralPayloadKind::Owned(_)));
        let activation = op
            .value
            .and_then(|value| OpPayload::activation(opcode, Some(op.kind), value));
        let (payload, value) = if op.kind == crate::OpKind::UnpackStar {
            let payload = match op.value.map(u32::try_from) {
                Some(Ok(before)) => OpPayload::Star(StarShape { before }),
                _ => OpPayload::None,
            };
            (payload, None)
        } else if let Some(payload) = activation {
            (payload, None)
        } else {
            match literal_kind {
                Some(LiteralPayloadKind::Int) => {
                    (op.value.map_or(OpPayload::None, OpPayload::Int), None)
                }
                Some(LiteralPayloadKind::Bool) => (
                    op.value
                        .map_or(OpPayload::None, |value| OpPayload::Bool(value != 0)),
                    None,
                ),
                Some(LiteralPayloadKind::Float) => (
                    op.cold().f_value.map_or(OpPayload::None, OpPayload::float),
                    op.value,
                ),
                None if opcode == OpCode::Copy && !mapped_kind => (
                    op.cold().f_value.map_or(OpPayload::None, OpPayload::float),
                    op.value,
                ),
                None if opcode_has_exception_label_table(opcode) => (
                    op.value.map_or(OpPayload::None, OpPayload::ExceptionLabel),
                    None,
                ),
                None if super::super::ops::has_field_offset(opcode, Some(op.kind)) => (
                    op.value.map_or(OpPayload::None, OpPayload::FieldOffset),
                    None,
                ),
                Some(LiteralPayloadKind::Owned(_)) => (
                    LiteralPayload::from_simple(op)
                        .map_or(OpPayload::None, LiteralPayload::into_tir),
                    op.value,
                ),
                Some(LiteralPayloadKind::None) | None => {
                    let value = op
                        .value
                        .filter(|_| op.kind != crate::OpKind::UnpackSequence);
                    (OpPayload::None, value)
                }
            }
        };

        // Build attrs from literal values on the op.
        let mut attrs = AttrDict::default();
        let carries_name = opcode_has_ssa_name_table(opcode);
        if let Some(v) = value {
            attrs.insert("value".into(), AttrValue::Int(v));
        }
        use super::super::op_routing::NativeCallableBinding;
        let target_is_operand_or_binding = match simpleir_call_target_role(op.kind) {
            Some(SimpleIrCallTargetRole::Opaque) => {
                op.kind != crate::OpKind::InvokeFfi
                    || op
                        .cold()
                        .native_callable_binding
                        .as_deref()
                        .and_then(NativeCallableBinding::from_token)
                        == Some(NativeCallableBinding::DirectSymbol)
            }
            _ => false,
        };
        if let Some(ref v) = op.s_value
            && !owned_literal
            && !carries_name
            && !target_is_operand_or_binding
        {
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
        if let Some(ref v) = op.bytes
            && !owned_literal
        {
            attrs.insert("bytes".into(), AttrValue::Bytes(v.clone()));
        }
        // Preserve additional SimpleIR metadata fields that the native backend
        // reads on specific op kinds (task kind/closure size, container_type, var).
        // Without these, passthrough ops lose critical information.
        let runtime_candidate = op.cold().runtime_candidate.filter(|&candidate| {
            super::super::call_targets::positional_runtime_candidate(
                candidate,
                op.args.as_ref().map_or(0, Vec::len),
            )
            .is_some()
        });
        let simple_ir_out = op.out.as_deref().map(|name| self.op_names.intern(name));
        let mut simple_ir_results = Vec::new();
        let mut record_result = |index: usize, name: &str| {
            if index >= simple_ir_results.len() {
                simple_ir_results.resize(index + 1, None);
            }
            simple_ir_results[index] = Some(self.op_names.intern(name));
        };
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
                record_result(index, name);
            }
        });
        // Trailing outputs are SSA values. Their authored names reserve those
        // spellings so an unrelated synthesized result cannot inherit them.
        if simpleir_first_trailing_result_arg_table(op.kind).is_some() {
            visit_simple_ir_ssa_result_slots(op, |name, index| {
                if let Some(name) = name {
                    record_result(index, name);
                }
            });
        }
        if op.async_work_poll {
            assert!(
                op.kind.may_carry_async_work_poll_marker(),
                "SimpleIR op {:?} cannot carry the async-work poll marker",
                op.kind
            );
        }

        let name = if carries_name {
            op.s_value
                .as_deref()
                .or((op.kind == crate::OpKind::RangeNew).then_some("range"))
                .map(|text| self.op_names.intern(text))
        } else {
            None
        };

        // A SimpleIR read may supply an SSA operand. Preserve its exact slot
        // so a relift never consumes an unrelated positional argument.
        let simple_ir_var = op
            .var
            .as_deref()
            .filter(|_| simple_var_field_is_transport_fact(op.kind))
            .map(|var| {
                super::super::ops::SimpleIrVar::new(self.op_names.intern(var), var_operand_index)
            });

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
        tir_op.set_name(name);
        tir_op.set_simple_ir_var(simple_ir_var);
        tir_op.simple_ir_out = simple_ir_out;
        tir_op.set_simple_ir_result_names(simple_ir_results);
        let cold = op.cold();
        tir_op.set_flag(TirOpFlag::DefinesDel, op.defines_del == Some(true));
        tir_op.set_flag(TirOpFlag::BoundLocal, op.bound_local == Some(true));
        tir_op.set_flag(
            TirOpFlag::FrameSlotRelease,
            op.frame_slot_release == Some(true),
        );
        tir_op.set_flag(
            TirOpFlag::PassesExecutionContext,
            op.passes_execution_context,
        );
        tir_op.set_runtime_requirements(
            SimpleIrRuntimeRequirements::from_bits(op.runtime_requirement_bits)
                .expect("SimpleIR admits the runtime requirement mask"),
        );
        tir_op.set_routing(super::super::op_routing::OpRouting::lift(
            op,
            &mut self.op_names,
        ));
        tir_op.set_exception_frame_metadata(ExceptionFrameMetadata {
            source: cold.exception_source,
            edge: op.exception_edge,
            location: cold.frame_location,
            await_slot: cold.await_slot,
            lazy_handler_level: cold.lazy_handler_level == Some(true),
            async_work_poll: op.async_work_poll || op.kind.is_async_work_poll(),
            ..Default::default()
        });
        tir_op.set_definition_facts(OpDefinitionFacts {
            exact_method: cold
                .exact_method
                .as_ref()
                .map(|method| method.intern(&mut self.op_names)),
            super_owners: cold
                .super_owners
                .as_ref()
                .map(|owners| owners.intern(&mut self.op_names)),
            exact_field_slots: cold.exact_field_slots.as_ref().map(|slots| {
                slots
                    .iter()
                    .map(|(name, offset)| (self.op_names.intern(name), *offset))
                    .collect()
            }),
            release_plan: cold.release_plan,
            stable_instance_class: op.stable_instance_class,
            runtime_candidate,
        });
        // Only a stable allocation creates an exact Class(id) result.
        if op.kind == crate::OpKind::ObjectNewBound
            && let Some(id) = crate::class_identity::stable_allocation_class(&tir_op)
        {
            for &result in &tir_op.results {
                self.value_types.insert(result, TirType::Class(id));
            }
        }
        tir_op.set_proven_target(op.proven_target);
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
                        assert_eq!(op.simple_ir_result_name(index), output.names.find(name));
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
                unpack.simple_ir_result_name(index),
                output.names.find(name),
                "unpack output {index} must keep its authored name"
            );
        }
    }
}
