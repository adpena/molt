//! Specialize only at the point where Python obtains the callee.
//! A direct descriptor needs an exact receiver. A live builtin instead
//! requires the active frame's binding guard before evaluating arguments.
use super::{
    Constant, ContainerMethod, DictLookup, Emitter, Lowered, Node, NodeId, OpIR, OpKind, Operand,
    Position, RuntimeFn, ScopeId, Storage,
};
use molt_discovery::catalog_generated::builtin_guard_mask;
use molt_python_identity::{PythonIdentity, builtin_identity};

impl Emitter<'_> {
    pub(super) fn specialized_call(
        &mut self,
        func: NodeId,
        args: &[NodeId],
        pos: Option<Position>,
    ) -> Lowered<Option<Operand>> {
        let tree = self.tree;
        match tree.node(func) {
            Node::Name { id, .. } if let [arg] = args => {
                let Some((identity, _)) = builtin_identity(id) else {
                    return Ok(None);
                };
                let operation = match identity {
                    PythonIdentity::BUILTIN_ORD => OpKind::Ord,
                    PythonIdentity::BUILTIN_BYTEARRAY => OpKind::BytearrayFromObj,
                    PythonIdentity::BUILTIN_STR => OpKind::StrFromObj,
                    PythonIdentity::BUILTIN_REPR => OpKind::ReprFromObj,
                    _ => return Ok(None),
                };
                let Some(mask) = builtin_guard_mask(identity) else {
                    return Ok(None);
                };
                if !self.guardable_builtin(id) || !self.simple_operand(*arg) {
                    return Ok(None);
                }
                let bits = self.int(mask);
                let guard =
                    self.runtime_call(RuntimeFn::GuardBuiltinBindings, [bits], tree.position(func));
                self.begin_if(guard, pos);
                let fast = if operation == OpKind::Ord
                    && let Node::Subscript { value, slice, .. } = tree.node(*arg)
                    && !matches!(tree.node(*slice), Node::Slice { .. })
                {
                    let receiver = self.captured_expression(*value)?;
                    let key = self.captured_expression(*slice)?;
                    self.emit_value(OpKind::OrdAt, [receiver.name, key.name], pos)
                } else {
                    let operand = self.captured_expression(*arg)?;
                    let mut convert = OpIR::new(operation);
                    convert.args = Some(vec![operand.name]);
                    // A user protocol may return a string subclass.
                    if matches!(operation, OpKind::StrFromObj | OpKind::ReprFromObj)
                        && matches!(tree.node(*arg), Node::Constant { .. })
                    {
                        convert.type_hint =
                            Some(molt_discovery::facts::result::Kind::Str.name().to_owned());
                    }
                    self.value(convert, pos).name
                };
                self.push(OpIR::new(OpKind::Else), pos);
                let slow = self.dynamic_source_call(None, func, args, &[], pos)?;
                self.push(OpIR::new(OpKind::EndIf), pos);
                Ok(Some(Operand::owned(self.emit_value(
                    OpKind::Phi,
                    [fast, slow.name],
                    None,
                ))))
            }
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
                    } if args.len() == 1 && method != Some(ContainerMethod::Split) => (
                        match method {
                            Some(ContainerMethod::Join) => OpKind::StringJoin,
                            Some(ContainerMethod::Startswith) => OpKind::StringStartswith,
                            Some(ContainerMethod::Endswith) => OpKind::StringEndswith,
                            _ => return Ok(None),
                        },
                        false,
                    ),
                    Node::Constant {
                        value: Constant::Bytes(_),
                    } if args.len() == 1 => (
                        match method {
                            Some(ContainerMethod::Startswith) => OpKind::BytesStartswith,
                            Some(ContainerMethod::Endswith) => OpKind::BytesEndswith,
                            _ => return Ok(None),
                        },
                        false,
                    ),
                    Node::Constant {
                        value: Constant::Str(_),
                    } if method == Some(ContainerMethod::Split) && args.len() <= 2 => (
                        if args.len() == 2 {
                            OpKind::StringSplitMax
                        } else {
                            OpKind::StringSplit
                        },
                        args.is_empty(),
                    ),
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

    // No nested declarations, assignments, suspensions or further guards
    // can be duplicated into the two arms.
    fn simple_operand(&self, site: NodeId) -> bool {
        let leaf = |id| {
            matches!(
                self.tree.node(id),
                Node::Name { .. } | Node::Constant { .. }
            )
        };
        let Node::Subscript { value, slice, .. } = self.tree.node(site) else {
            return leaf(site);
        };
        leaf(*value)
            && match self.tree.node(*slice) {
                Node::Slice { lower, upper, step } => {
                    [*lower, *upper, *step].into_iter().flatten().all(leaf)
                }
                _ => leaf(*slice),
            }
    }
}
