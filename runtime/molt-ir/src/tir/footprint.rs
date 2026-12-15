//! Retained inline and owned storage at a TIR phase boundary.
//! Count owned allocations, excluding shared interners and temporary
//! allocator churn. A cleared Vec still owns its allocation.
use super::ops::{OpPayload, OwnedLiteral, TirOp};

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct OpFootprint {
    pub ops: u64,
    pub direct_allocations: u64,
    pub nested_allocations: u64,
    origin: u64,
    runtime: u64,
    callee: u64,
    definition_facts: u64,
    exact_result: u64,
    routing: u64,
    exception_frame: u64,
    name: u64,
    simple_ir_var: u64,
    simple_ir_out: u64,
    source_span: u64,
    source_site: u64,
    source_op_index: u64,
    boxed_payload: u64,
    argument_custody: u64,
    simple_ir_results: u64,
    operand_buffers: u64,
    result_buffers: u64,
}

impl OpFootprint {
    pub fn observe(&mut self, op: &TirOp) {
        self.ops += 1;
        if let OpPayload::OwnedLiteral(literal) = &op.payload {
            self.nested_allocations += u64::from(match literal.as_ref() {
                OwnedLiteral::Text(text) => !text.is_empty(),
                OwnedLiteral::Bytes(bytes) => !bytes.is_empty(),
            });
        }
        if let Some(facts) = &op.definition_facts {
            self.nested_allocations += u64::from(
                facts
                    .exact_field_slots
                    .as_ref()
                    .is_some_and(|v| v.capacity() != 0),
            );
            self.nested_allocations += u64::from(
                facts
                    .super_owners
                    .as_ref()
                    .is_some_and(|v| v.owners.capacity() != 0),
            );
        }
        if let Some(routing) = &op.routing {
            if let Some(names) = &routing.keyword_names {
                self.nested_allocations += 1 + u64::from(names.0.capacity() != 0);
            }
            if let Some(sig) = &routing.python_signature {
                self.nested_allocations += 1
                    + u64::from(sig.positional.capacity() != 0)
                    + u64::from(sig.keyword_only.capacity() != 0)
                    + u64::from(sig.keyword_only_defaults.capacity() != 0);
            }
        }
        self.origin += u64::from(op.origin.is_some());
        self.runtime += u64::from(op.runtime.is_some());
        self.callee += u64::from(op.callee.is_some());
        self.name += u64::from(op.name.is_some());
        self.simple_ir_var += u64::from(op.simple_ir_var.is_some());
        self.simple_ir_out += u64::from(op.simple_ir_out.is_some());
        self.source_span += u64::from(op.source_span.is_some());
        self.source_site += u64::from(op.source_site.is_some());
        self.source_op_index += u64::from(op.source_op_index.is_some());
        for (count, allocated) in [
            (&mut self.definition_facts, op.definition_facts.is_some()),
            (&mut self.exact_result, op.exact_result.is_some()),
            (&mut self.routing, op.routing.is_some()),
            (&mut self.exception_frame, op.exception_frame.is_some()),
            (&mut self.argument_custody, !op.argument_custody.is_empty()),
            (
                &mut self.simple_ir_results,
                !op.simple_ir_results.is_empty(),
            ),
            (&mut self.operand_buffers, op.operands.capacity() != 0),
            (&mut self.result_buffers, op.results.capacity() != 0),
            (
                &mut self.boxed_payload,
                matches!(
                    op.payload,
                    OpPayload::OwnedLiteral(_) | OpPayload::ClassLayout(_)
                ),
            ),
        ] {
            *count += u64::from(allocated);
            self.direct_allocations += u64::from(allocated);
        }
    }
}
