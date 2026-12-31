//! Specialize only at the point where Python obtains the callee.
//! A direct descriptor needs an exact receiver. A builtin call stays generic
//! here: TIR binds it through the module's proved builtin mask.
use super::{
    BindingId, BodyRefusal, Constant, DictLookup, Emitter, Home, Lowered, Node, NodeId, OpIR,
    OpKind, Operand, Position, ScopeId, Storage,
};
use molt_codegen_abi::BuiltinTypeTag;
use molt_discovery::symtable::ImplicitName;
use molt_discovery::{Ctx, Tree};

/// The `super()` of `super().name` that CPython loads without its call
/// (`can_optimize_super_call`): it reads `super`, the `__class__` cell and
/// the first parameter in this order.
struct SuperSite {
    call: NodeId,
    func: NodeId,
    class: BindingId,
    parameter: NodeId,
}

struct SuperOperands {
    callable: String,
    cell: String,
    /// The cell check still has to run before the call.
    unchecked: bool,
    first: String,
}

impl Emitter<'_> {
    pub(super) fn specialized_call(
        &mut self,
        func: NodeId,
        args: &[NodeId],
        pos: Option<Position>,
    ) -> Lowered<Option<Operand>> {
        let tree = self.tree;
        let Node::Attribute { value, attr, .. } = tree.node(func) else {
            return Ok(None);
        };
        let literal = if self.writable_frame {
            *value
        } else {
            self.reaching_value(*value)
        };
        if !matches!(tree.node(literal), Node::Dict { .. })
            || DictLookup::from_source(attr) != Some(DictLookup::Get)
            || !matches!(args.len(), 1 | 2)
        {
            return Ok(None);
        }
        let (operation, needs_default) = (OpKind::DictGet, args.len() == 1);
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

    fn super_site(&self, value: NodeId, attr: &str) -> Option<SuperSite> {
        let tree = self.tree;
        let Node::Call {
            func,
            args,
            keywords,
        } = tree.node(value)
        else {
            return None;
        };
        // An inlined comprehension can shadow the parameter's name. The call
        // itself then reads the argument from the frame.
        if !(args.is_empty() && keywords.is_empty())
            || !matches!(tree.node(*func), Node::Name { id, ctx: Ctx::Load } if **id == *ImplicitName::Super.text())
            || attr == ImplicitName::Class.text()
            || self.class_namespace.is_some()
            || self.evaluating_type
            || !self.type_names.is_empty()
            || !self.inline_slots.is_empty()
        {
            return None;
        }
        let (scopes, scope) = self.callable_scope?;
        let symbols = scopes.symbols();
        if scopes.resolve(*func) != Storage::Global
            || symbols.implicit(Tree::ROOT, ImplicitName::Super).is_some()
        {
            return None;
        }
        let owner = scopes.scope(scope).node;
        let (Node::FunctionDef { args, .. } | Node::Lambda { args, .. }) = tree.node(owner) else {
            return None;
        };
        let Node::Arguments {
            posonlyargs, args, ..
        } = tree.node(*args)
        else {
            return None;
        };
        let parameter = *posonlyargs.first().or(args.first())?;
        let (access, class) = symbols.implicit(owner, ImplicitName::Class)?;
        let molt_discovery::symtable::Storage::Cell(home) = access.storage else {
            return None;
        };
        (scopes.execution_scope(home) != Some(scope)).then_some(SuperSite {
            call: value,
            func: *func,
            class: class?,
            parameter,
        })
    }

    fn super_operands(&mut self, site: &SuperSite) -> Lowered<SuperOperands> {
        let pos = self.tree.position(site.call);
        let callable = self.captured_expression(site.func)?.name;
        let cell = self
            .binding_cell(site.class, pos)
            .ok_or(BodyRefusal::MissingCell)?;
        let Node::Arg { arg: name, .. } = self.tree.node(site.parameter) else {
            return Err(BodyRefusal::ParameterLayout);
        };
        let key = self.binding(site.parameter)?;
        let storage = self.source.lexical_scopes().resolve(site.parameter);
        // An unbound class cell raises before an unbound parameter. A
        // parameter that is certainly bound leaves nothing to order, and the
        // method load checks the cell itself.
        let bound = storage == Storage::Fast
            && self.stateful.is_none()
            && !self.writable_frame
            && self.homes[self.fast_slot(key)?] != Home::MaybeUnbound;
        if !bound {
            self.load_free_cell(ImplicitName::Class.text(), cell.clone(), pos);
        }
        let first = match storage {
            Storage::Fast => {
                let slot = self.fast_slot(key)?;
                if let Some(frame) = &self.stateful {
                    let offset = frame.lexical_offsets[slot];
                    self.load_task_local(name, offset, pos)
                } else {
                    self.load_local(slot, name, pos)
                }
            }
            Storage::Cell(owner) => {
                let cell = self
                    .binding_cell(key, pos)
                    .ok_or(BodyRefusal::MissingCell)?;
                self.cell_value(name, owner, cell, pos)
            }
            _ => return Err(BodyRefusal::BindingStorage),
        };
        Ok(SuperOperands {
            callable,
            cell,
            unchecked: bound,
            first: first.name,
        })
    }

    /// Call what the name `super` holds, after the reads that precede it.
    fn super_call(&mut self, site: &SuperSite, operands: SuperOperands) -> String {
        let pos = self.tree.position(site.call);
        if operands.unchecked {
            self.load_free_cell(ImplicitName::Class.text(), operands.cell, pos);
        }
        self.source_call(vec![operands.callable], None, pos).name
    }

    /// The object of a loaded attribute.
    pub(super) fn attribute_object(&mut self, value: NodeId, attr: &str) -> Lowered<String> {
        let Some(site) = self.super_site(value, attr) else {
            return Ok(self.captured_expression(value)?.name);
        };
        let operands = self.super_operands(&site)?;
        Ok(self.super_call(&site, operands))
    }

    /// The callable and the receiver word of a method call.
    pub(super) fn method_pair(
        &mut self,
        value: NodeId,
        attr: &str,
        pos: Option<Position>,
    ) -> Lowered<[String; 2]> {
        let Some(site) = self.super_site(value, attr) else {
            let receiver = self.captured_expression(value)?;
            return Ok(self.load_method(OpKind::LoadMethod, vec![receiver.name], attr, pos));
        };
        let operands = self.super_operands(&site)?;
        // CPython tests the global on each load. Another object is called.
        let tag = self.int(BuiltinTypeTag::Super as i64);
        let builtin = self.emit_value(OpKind::BuiltinType, [tag], pos);
        let same = self.emit_value(OpKind::Is, [operands.callable.clone(), builtin], pos);
        self.begin_if(same, pos);
        let direct = vec![operands.cell.clone(), operands.first.clone()];
        let direct = self.load_method(OpKind::LoadSuperMethod, direct, attr, pos);
        self.push(OpIR::new(OpKind::Else), pos);
        let object = self.super_call(&site, operands);
        let called = self.load_method(OpKind::LoadMethod, vec![object], attr, pos);
        self.push(OpIR::new(OpKind::EndIf), pos);
        let [callable, receiver] = direct;
        let [other_callable, other_receiver] = called;
        // Both words of one load join over the same edges (HF-1043).
        Ok([
            self.emit_value(OpKind::Phi, [callable, other_callable], None),
            self.emit_value(OpKind::Phi, [receiver, other_receiver], None),
        ])
    }

    pub(super) fn guardable_builtin(&self, site: NodeId, name: &str) -> bool {
        self.class_namespace.is_none()
            && self.stateful.is_none()
            && self.cells.is_empty()
            && self.type_names.is_empty()
            && self.source.lexical_scopes().resolve(site) == Storage::Global
            && !self
                .source
                .lexical_scopes()
                .scope(ScopeId::MODULE)
                .declarations
                .bound
                .contains(name)
    }
}
