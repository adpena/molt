//! Retained inline and owned storage at a TIR phase boundary.
//! Count owned allocations, excluding shared interners and temporary
//! allocator churn. A cleared Vec still owns its allocation.
use super::ops::{OpPayload, OwnedLiteral, TirOp};

// List each additive counter once. A new field is always included in
// both per-function telemetry and the sum of verified fragments.
macro_rules! counters {
    ($($vis:vis $field:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
        pub struct OpFootprint {
            $($vis $field: u64,)+
        }

        impl std::ops::AddAssign for OpFootprint {
            fn add_assign(&mut self, rhs: Self) {
                $(self.$field += rhs.$field;)+
            }
        }
    };
}

counters! {
    pub ops,
    pub heap_bytes,
    pub direct_allocations,
    pub nested_allocations,
    origin,
    runtime,
    callee,
    definition_facts,
    exact_result,
    routing,
    exception_frame,
    name,
    simple_ir_var,
    simple_ir_out,
    source_span,
    source_site,
    source_op_index,
    boxed_payload,
    argument_custody,
    simple_ir_results,
    operand_buffers,
    result_buffers,
}

impl OpFootprint {
    pub fn observe(&mut self, op: &TirOp) {
        self.ops += 1;
        fn capacity_bytes<T>(values: &Vec<T>) -> usize {
            values.capacity() * size_of::<T>()
        }
        let payload = match &op.payload {
            OpPayload::OwnedLiteral(literal) => {
                self.nested(match literal.as_ref() {
                    OwnedLiteral::Text(text) => text.len(),
                    OwnedLiteral::Bytes(bytes) => bytes.len(),
                });
                size_of_val(literal.as_ref())
            }
            OpPayload::ClassLayout(layout) => size_of_val(layout.as_ref()),
            _ => 0,
        };
        if let Some(facts) = &op.definition_facts {
            if let Some(slots) = &facts.exact_field_slots {
                self.nested(capacity_bytes(slots));
            }
            if let Some(supers) = &facts.super_owners {
                self.nested(capacity_bytes(&supers.owners));
            }
        }
        if let Some(routing) = &op.routing {
            if let Some(names) = &routing.keyword_names {
                self.nested(size_of_val(names.as_ref()));
                self.nested(capacity_bytes(&names.0));
            }
            if let Some(sig) = &routing.python_signature {
                self.nested(size_of_val(sig.as_ref()));
                self.nested(capacity_bytes(&sig.positional));
                self.nested(capacity_bytes(&sig.keyword_only));
                self.nested(capacity_bytes(&sig.keyword_only_defaults));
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
        for (count, bytes) in [
            (
                &mut self.definition_facts,
                op.definition_facts.as_deref().map_or(0, size_of_val),
            ),
            (
                &mut self.exact_result,
                op.exact_result.as_deref().map_or(0, size_of_val),
            ),
            (
                &mut self.routing,
                op.routing.as_deref().map_or(0, size_of_val),
            ),
            (
                &mut self.exception_frame,
                op.exception_frame.as_deref().map_or(0, size_of_val),
            ),
            (
                &mut self.argument_custody,
                size_of_val(op.argument_custody.as_ref()),
            ),
            (
                &mut self.simple_ir_results,
                size_of_val(op.simple_ir_results.as_ref()),
            ),
            (&mut self.operand_buffers, capacity_bytes(&op.operands)),
            (&mut self.result_buffers, capacity_bytes(&op.results)),
            (&mut self.boxed_payload, payload),
        ] {
            *count += u64::from(bytes != 0);
            self.direct_allocations += u64::from(bytes != 0);
            self.heap_bytes += bytes as u64;
        }
    }

    fn nested(&mut self, bytes: usize) {
        self.nested_allocations += u64::from(bytes != 0);
        self.heap_bytes += bytes as u64;
    }
}
