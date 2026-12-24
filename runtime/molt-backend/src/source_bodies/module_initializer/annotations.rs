//! Namespace annotation evaluation and publication in source order.

use super::{BodyRefusal, Emitter, Lowered, Operand};
use molt_discovery::closed_world::scope::CodeNameLayout;
use molt_discovery::lexical::AnnotationExecution;
use molt_discovery::{NodeId, Position};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::{OpIR, OpKind};

impl<'t> Emitter<'t> {
    pub(super) fn namespace_annotation_mapping(
        &mut self,
        layout: &CodeNameLayout<'_>,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        let result = self.value(OpIR::new(OpKind::DictNew), pos);
        for (ordinal, (&expr, &name)) in layout.deferred_annotations.iter().enumerate() {
            let pos = self.tree.position(expr);
            if layout.shared_annotation_state {
                // Each expression can run arbitrary code, including changing
                // the module's executed ordinals before the next read.
                let active = self.value(OpIR::new(OpKind::ConstNone), None).name;
                let state = self.load_module_global(
                    active,
                    molt_discovery::symtable::CONDITIONAL_ANNOTATIONS,
                    pos,
                )?;
                let index = self.int(ordinal as i64);
                let present = self.emit_value(OpKind::Contains, [state.name, index], pos);
                self.begin_if(present, pos);
            }
            let value = self.captured_expression(expr)?;
            let key = self.string(name);
            self.emit_effect(
                OpKind::StoreIndex,
                [result.name.clone(), key, value.name],
                pos,
            );
            if layout.shared_annotation_state {
                self.push(OpIR::new(OpKind::EndIf), pos);
            }
        }
        Ok(result)
    }

    pub(super) fn setup_annotation_mapping(&mut self, namespace: String, pos: Option<Position>) {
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
        site: NodeId,
        name: &'t str,
        annotation: NodeId,
        value: Option<NodeId>,
        position: Position,
    ) -> Lowered<()> {
        let pos = Some(position);
        let module = self.module.clone().ok_or(BodyRefusal::MissingActivation)?;
        if let Some(value) = value {
            let value = self.expression(value)?;
            self.store_source_name(site, &module, name, value.name, pos)?;
        }
        let result = match self.source.lexical_scopes().annotation_execution {
            AnnotationExecution::Stringized => {
                let text = self
                    .tree
                    .annotation_text(annotation)
                    .ok_or(BodyRefusal::AnnotationText)?;
                self.string(text)
            }
            AnnotationExecution::Eager => self.captured_expression(annotation)?.name,
            AnnotationExecution::Deferred => {
                if self.class_namespace.is_none() {
                    let ordinal = self
                        .module_code
                        .and_then(|layout| layout.deferred_annotations.get_index_of(&annotation))
                        .ok_or(BodyRefusal::AnnotationSlot)?;
                    let state = self.load_module_global(
                        module,
                        molt_discovery::symtable::CONDITIONAL_ANNOTATIONS,
                        pos,
                    )?;
                    let index = self.int(ordinal as i64);
                    self.emit_effect(OpKind::SetAdd, [state.name, index], pos);
                }
                return Ok(());
            }
        };
        let key = molt_codegen_abi::NameId::DunderAnnotations.as_str();
        let annotations = if let Some(class) = &self.class_namespace {
            self.lookup_class_mapping(class.mapping.clone(), module, key, None, pos)?
        } else {
            self.load_module_global(module, key, pos)?
        }
        .name;
        let key = self.string(name);
        self.emit_effect(OpKind::StoreIndex, [annotations, key, result], pos);
        Ok(())
    }
}
