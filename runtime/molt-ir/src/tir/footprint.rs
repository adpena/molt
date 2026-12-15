//! Retained inline and directly owned storage at a TIR phase boundary.
//! No allocator hooks. Nested allocations inside a fact and allocator churn
//! are outside the census. A cleared Vec still owns its allocation.
use super::ops::{OpPayload, TirOp};

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct OpFootprint {
    pub ops: u64,
    pub direct_allocations: u64,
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
