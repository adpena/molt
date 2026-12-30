//! Namespace annotation evaluation and publication in source order.

use super::{BodyRefusal, Emitter, Lowered, Operand};
use molt_discovery::closed_world::scope::{
    CodeNameLayout, DeferredAnnotation, DeferredAnnotations, SuiteCopy,
};
use molt_discovery::lexical::AnnotationExecution;
use molt_discovery::symtable::{BindingId, CONDITIONAL_ANNOTATIONS};
use molt_discovery::{NodeId, Position};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::{OpIR, OpKind};

/// The annotations of one namespace, and the copy of its statements that
/// lowering is in. A copy that holds no annotation has no place in the plan.
pub(in crate::source_bodies) struct AnnotationSuite<'t> {
    pub(in crate::source_bodies) plan: DeferredAnnotations<'t>,
    pub(in crate::source_bodies) copy: Option<SuiteCopy>,
}

impl<'t> AnnotationSuite<'t> {
    pub(super) fn new(plan: DeferredAnnotations<'t>) -> Self {
        Self {
            plan,
            copy: Some(SuiteCopy::BODY),
        }
    }
}

impl<'t> Emitter<'t> {
    pub(super) fn namespace_annotation_mapping(
        &mut self,
        layout: &CodeNameLayout<'_>,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        let result = self.value(OpIR::new(OpKind::DictNew), pos);
        for (expr, DeferredAnnotation { name, ordinal }) in layout.deferred_annotations.iter() {
            let pos = self.tree.position(expr);
            if let Some(ordinal) = ordinal {
                // Each expression can run arbitrary code, including changing
                // the executed ordinals before the next read.
                let state = if layout.shared_annotation_state {
                    let active = self.value(OpIR::new(OpKind::ConstNone), None).name;
                    self.load_module_global(active, CONDITIONAL_ANNOTATIONS, pos)?
                } else {
                    self.executed_class_annotations(layout.frame.conditional_annotations, pos)?
                };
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
            if ordinal.is_some() {
                self.push(OpIR::new(OpKind::EndIf), pos);
            }
        }
        Ok(result)
    }

    /// The set of ordinals that one class body has executed. The body and
    /// its `__annotate__` share it through the class's own cell.
    fn executed_class_annotations(
        &mut self,
        key: Option<BindingId>,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        let cell = key
            .and_then(|key| self.binding_cell(key, pos))
            .ok_or(BodyRefusal::MissingCell)?;
        Ok(self.load_free_cell(CONDITIONAL_ANNOTATIONS, cell, pos))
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
                let class = self
                    .class_namespace
                    .as_ref()
                    .map(|class| class.conditional_annotations);
                let deferred = self
                    .annotations
                    .as_ref()
                    .and_then(|suite| suite.plan.get(suite.copy?, annotation))
                    .ok_or(BodyRefusal::AnnotationSlot)?;
                let Some(ordinal) = deferred.ordinal else {
                    // Only a class has annotations that always run.
                    return class.map(drop).ok_or(BodyRefusal::AnnotationSlot);
                };
                let state = match class {
                    Some(key) => self.executed_class_annotations(key, pos)?,
                    None => self.load_module_global(module, CONDITIONAL_ANNOTATIONS, pos)?,
                };
                let index = self.int(ordinal as i64);
                self.emit_effect(OpKind::SetAdd, [state.name, index], pos);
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
