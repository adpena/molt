//! A source owns one set of immutable tuple objects. Initialization builds
//! them in dependency order. All frames read the same source and slot.
use super::super::{BodyRefusal, Emitter, ImportHook, Lowered, ModuleImportPolicy};
use molt_discovery::closed_world::program::{ProgramSource, TupleConstant};
use molt_discovery::value::Scalar;
use molt_discovery::{Constant, NodeId, Position};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::{OpIR, OpKind};
use std::collections::BTreeMap;

impl Emitter<'_> {
    pub(in crate::source_bodies) fn boxed_module_slot(&mut self, module: &str) -> String {
        let mut slot = OpIR::new(OpKind::ModuleSlot);
        slot.s_value = Some(module.to_owned());
        let raw = self.value(slot, None).name;
        self.emit_value(OpKind::Box, [raw], None)
    }

    pub(in crate::source_bodies) fn load_tuple(
        &mut self,
        site: NodeId,
        pos: Option<Position>,
    ) -> Lowered<String> {
        let id = self
            .source
            .tuple_constants()
            .at(site)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let module = self.boxed_module_slot(self.module_name);
        let index = self.int(i64::from(id.index()));
        Ok(self.runtime_call(RuntimeFn::ModuleConstant, [module, index], pos))
    }
}

pub fn emit_tuple_constants(
    source: &ProgramSource,
    module: &str,
    next: &mut usize,
    into: &mut Vec<OpIR>,
) {
    let rows = source.tuple_constants().rows();
    if rows.is_empty() {
        return;
    }
    let fixed = BTreeMap::new();
    let mut emit = Emitter::new(
        source,
        module,
        &[],
        Default::default(),
        ModuleImportPolicy {
            fixed_rows: &fixed,
            hook: ImportHook::Canonical,
        },
    );
    emit.next_temp = *next;
    let mut objects: Vec<String> = Vec::with_capacity(rows.len());
    for row in rows {
        let mut members = Vec::with_capacity(row.len());
        for item in row {
            let value = match item {
                TupleConstant::Tuple(child) => {
                    members.push(objects[child.index() as usize].clone());
                    continue;
                }
                TupleConstant::Ellipsis => Constant::Ellipsis,
                TupleConstant::Scalar(key) => match &key.0 {
                    Scalar::Bool(true) => Constant::True,
                    Scalar::Bool(false) => Constant::False,
                    Scalar::None => Constant::None,
                    Scalar::Int(integer) => Constant::Int(integer.clone()),
                    Scalar::Str(text) => Constant::Str(text.clone()),
                    Scalar::Bytes(bytes) => Constant::Bytes(bytes.clone()),
                    Scalar::Float(value) => Constant::Float(*value),
                    Scalar::Complex(real, imag) => Constant::Complex(*real, *imag),
                },
            };
            members.push(emit.literal(&value, None).name);
        }
        objects.push(emit.emit_value(OpKind::TupleNew, members, None));
    }
    let pool = emit.emit_value(OpKind::TupleNew, objects, None);
    let owner = emit.boxed_module_slot(module);
    emit.runtime_call(RuntimeFn::ModuleConstantsInstall, [owner, pool], None);
    *next = emit.next_temp;
    // The application entry owns its exception edges.
    into.extend(
        emit.ops
            .into_iter()
            .map(|row| row.op)
            .filter(|op| !op.kind.is_exception_check()),
    );
}
