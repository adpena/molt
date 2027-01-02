//! A source owns one set of immutable tuple objects. Initialization builds
//! them in dependency order. All frames read the same source and slot.
use super::super::{BodyRefusal, Emitter, ImportHook, Lowered, ModuleImportPolicy};
use molt_discovery::closed_world::program::{ProgramSource, TupleConstant, TupleId};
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
            .ok_or(BodyRefusal::TupleLayout)?;
        let Some(module) = self.module_name else {
            // No module owns a text, so no image holds its tuples.
            return Ok(self.build_tuple(id, pos));
        };
        let module = self.boxed_module_slot(module);
        let index = self.int(i64::from(id.index()));
        Ok(self.runtime_call(RuntimeFn::ModuleConstant, [module, index], pos))
    }

    /// Build the tuples of the source once and give them to the row of `module`.
    /// The initializer does this before any frame of the module can read one.
    /// The runtime keeps the first table, so a second run changes no identity.
    pub(super) fn install_tuple_constants(&mut self, module: &str) {
        let source = self.source;
        let rows = source.tuple_constants().rows();
        if rows.is_empty() {
            return;
        }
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
                    TupleConstant::Scalar(key) => scalar(&key.0),
                };
                members.push(self.literal(&value, None).name);
            }
            objects.push(self.emit_value(OpKind::TupleNew, members, None));
        }
        let pool = self.emit_value(OpKind::TupleNew, objects, None);
        let owner = self.boxed_module_slot(module);
        self.runtime_call(RuntimeFn::ModuleConstantsInstall, [owner, pool], None);
    }

    fn build_tuple(&mut self, id: TupleId, pos: Option<Position>) -> String {
        let row = &self.source.tuple_constants().rows()[id.index() as usize];
        let members: Vec<_> = row
            .iter()
            .map(|item| match item {
                TupleConstant::Tuple(child) => self.build_tuple(*child, pos),
                TupleConstant::Ellipsis => self.literal(&Constant::Ellipsis, pos).name,
                TupleConstant::Scalar(key) => self.literal(&scalar(&key.0), pos).name,
            })
            .collect();
        self.emit_value(OpKind::TupleNew, members, pos)
    }
}

fn scalar(value: &Scalar) -> Constant {
    match value {
        Scalar::Bool(true) => Constant::True,
        Scalar::Bool(false) => Constant::False,
        Scalar::None => Constant::None,
        Scalar::Int(integer) => Constant::Int(integer.clone()),
        Scalar::Str(text) => Constant::Str(text.clone()),
        Scalar::Bytes(bytes) => Constant::Bytes(bytes.clone()),
        Scalar::Float(value) => Constant::Float(*value),
        Scalar::Complex(real, imag) => Constant::Complex(*real, *imag),
    }
}

/// The same table in the application entry, for a program whose initializers
/// do not all come from Rust.
pub fn emit_tuple_constants(
    source: &ProgramSource,
    module: &str,
    next: &mut usize,
    into: &mut Vec<OpIR>,
) {
    let fixed = BTreeMap::new();
    let mut emit = Emitter::new(
        source,
        Some(module),
        &[],
        Default::default(),
        ModuleImportPolicy {
            fixed_rows: &fixed,
            hook: ImportHook::Canonical,
        },
    );
    emit.next_temp = *next;
    emit.install_tuple_constants(module);
    *next = emit.next_temp;
    // The application entry owns its exception edges.
    into.extend(
        emit.ops
            .into_iter()
            .map(|row| row.op)
            .filter(|op| !op.kind.is_exception_check()),
    );
}
