//! Specialize only at the point where Python obtains the callee.
//! A direct descriptor needs an exact receiver. A builtin call stays generic
//! here: TIR binds it through the module's proved builtin mask.
use super::{
    Constant, ContainerMethod, DictLookup, Emitter, Lowered, Node, NodeId, OpKind, Operand,
    Position, ScopeId, Storage,
};

impl Emitter<'_> {
    pub(super) fn specialized_call(
        &mut self,
        func: NodeId,
        args: &[NodeId],
        pos: Option<Position>,
    ) -> Lowered<Option<Operand>> {
        let tree = self.tree;
        match tree.node(func) {
            Node::Attribute { value, attr, .. } => {
                let literal = if self.writable_frame {
                    *value
                } else {
                    self.reaching_value(*value)
                };
                let method = ContainerMethod::from_source(attr);
                let (operation, needs_default) = match tree.node(literal) {
                    Node::Dict { .. }
                        if DictLookup::from_source(attr) == Some(DictLookup::Get)
                            && matches!(args.len(), 1 | 2) =>
                    {
                        (OpKind::DictGet, args.len() == 1)
                    }
                    Node::Constant {
                        value: Constant::Str(_),
                    } if args.len() == 1 && method == Some(ContainerMethod::Join) => {
                        (OpKind::StringJoin, false)
                    }
                    _ => return Ok(None),
                };
                let mut operands = vec![self.captured_expression(*value)?.name];
                for &arg in args {
                    operands.push(self.captured_expression(arg)?.name);
                }
                if needs_default {
                    operands.push(self.literal(&Constant::None, pos).name);
                }
                Ok(Some(Operand::owned(
                    self.emit_value(operation, operands, pos),
                )))
            }
            _ => Ok(None),
        }
    }

    pub(super) fn guardable_builtin(&self, name: &str) -> bool {
        self.class_namespace.is_none()
            && self.stateful.is_none()
            && self.cells.is_empty()
            && self.type_names.is_empty()
            && self.callable_storage(name) == Some(Storage::Global)
            && !self
                .source
                .lexical_scopes()
                .scope(ScopeId::MODULE)
                .declarations
                .bound
                .contains(name)
    }
}
