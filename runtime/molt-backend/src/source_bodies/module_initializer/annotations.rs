//! Namespace annotation evaluation and publication in source order.

use super::{BodyRefusal, Emitter, Lowered, Operand};
use molt_discovery::closed_world::scope::CodeNameLayout;
use molt_discovery::lexical::AnnotationExecution;
use molt_discovery::symtable::CONDITIONAL_ANNOTATIONS;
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
        for (&expr, annotation) in &layout.deferred_annotations {
            let pos = self.tree.position(expr);
            if let Some(ordinal) = annotation.ordinal {
                // Each expression can run arbitrary code, including changing
                // the executed ordinals before the next read.
                let state = if layout.shared_annotation_state {
                    let active = self.value(OpIR::new(OpKind::ConstNone), None).name;
                    self.load_module_global(active, CONDITIONAL_ANNOTATIONS, pos)?
                } else {
                    // A class keeps its executed set in a cell, never in its
                    // mapping.
                    let cell = layout
                        .frame
                        .conditional_annotations
                        .and_then(|key| self.binding_cell(key, pos))
                        .ok_or(BodyRefusal::MissingCell)?;
                    self.load_free_cell(CONDITIONAL_ANNOTATIONS, cell, pos)
                };
                let index = self.int(ordinal.into());
                let present = self.emit_value(OpKind::Contains, [state.name, index], pos);
                self.begin_if(present, pos);
            }
            let value = self.captured_expression(expr)?;
            let key = self.string(annotation.name);
            self.emit_effect(
                OpKind::StoreIndex,
                [result.name.clone(), key, value.name],
                pos,
            );
            if annotation.ordinal.is_some() {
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
                let state = if let Some(class) = &self.class_namespace {
                    class
                        .conditional_annotations
                        .get(&annotation)
                        .copied()
                        .zip(class.executed_annotations.clone())
                        .map(|(ordinal, cell)| {
                            (
                                ordinal,
                                self.load_free_cell(CONDITIONAL_ANNOTATIONS, cell, pos),
                            )
                        })
                } else {
                    let ordinal = self
                        .module_code
                        .and_then(|layout| layout.deferred_annotations.get(&annotation)?.ordinal)
                        .ok_or(BodyRefusal::AnnotationSlot)?;
                    let state = self.load_module_global(module, CONDITIONAL_ANNOTATIONS, pos)?;
                    Some((ordinal, state))
                };
                if let Some((ordinal, state)) = state {
                    let index = self.int(ordinal.into());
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
