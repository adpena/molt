//! Namespace annotation evaluation and publication in source order.

use super::{BodyRefusal, Emitter, Lowered};
use molt_discovery::{NodeId, Position};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::{OpIR, OpKind};

impl<'t> Emitter<'t> {
    pub(super) fn setup_string_annotations(&mut self, namespace: String, pos: Option<Position>) {
        let key = self.string(molt_codegen_abi::NameId::DunderAnnotations.as_str());
        let missing = self.value(OpIR::new(OpKind::Missing), None).name;
        let existing = self.runtime_call(
            RuntimeFn::NamespaceGet,
            [namespace.clone(), key.clone(), missing.clone()],
            pos,
        );
        let absent = self.emit_value(OpKind::Is, [existing, missing], pos);
        let mut branch = OpIR::new(OpKind::If);
        branch.args = Some(vec![absent]);
        branch.type_hint =
            crate::source_bodies::kind_hint(molt_discovery::facts::result::Kind::Bool);
        self.push(branch, pos);
        let annotations = self.emit_value(OpKind::DictNew, [], pos);
        self.emit_effect(OpKind::StoreIndex, [namespace, key, annotations], pos);
        self.push(OpIR::new(OpKind::EndIf), pos);
    }

    pub(in crate::source_bodies) fn namespace_annotation(
        &mut self,
        name: &'t str,
        annotation: NodeId,
        value: Option<NodeId>,
        position: Position,
    ) -> Lowered<()> {
        let pos = Some(position);
        let module = self.module.clone().ok_or(BodyRefusal::Statement)?;
        if let Some(value) = value {
            let value = self.expression(value)?;
            self.store_source_name(&module, name, value.name, pos);
        }
        let result = if self.tree.future_annotations() {
            let text = self
                .tree
                .annotation_text(annotation)
                .ok_or(BodyRefusal::DeclarationLayout)?;
            self.string(text)
        } else if self.source.target().minor() < 14 {
            self.captured_expression(annotation)?.name
        } else {
            self.class_namespace
                .as_mut()
                .ok_or(BodyRefusal::DeclarationLayout)?
                .annotations
                .push((name, annotation));
            return Ok(());
        };
        let annotations = self
            .load_source_name(
                module,
                molt_codegen_abi::NameId::DunderAnnotations.as_str(),
                pos,
            )?
            .name;
        let key = self.string(name);
        self.emit_effect(OpKind::StoreIndex, [annotations, key, result], pos);
        Ok(())
    }
}
