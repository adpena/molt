//! Factor a pointwise return out of the shared evaluation of a body.
//! The actual reaches both the body and the caller. Only stores through
//! a frame can reach the caller from outside this argument binding.

use super::*;

pub(super) struct Binding {
    base: u32,
    returned: Option<Returned>,
}

struct Returned {
    parameter: u32,
    input: u32,
    supplied: bool,
}

impl Binding {
    /// One binding decision serves the shared body and the return path.
    pub(super) fn definite(&mut self, parameter: u32) -> u32 {
        if let Some(row) = &mut self.returned
            && row.parameter == parameter
        {
            row.supplied = true;
        }
        self.possible(parameter)
    }

    pub(super) fn possible(&self, parameter: u32) -> u32 {
        match &self.returned {
            Some(row) if row.parameter == parameter => row.input,
            _ => self.base + parameter,
        }
    }

    pub(super) fn defaults(self, solver: &mut Solver<'_>, function: &extent::Function) {
        if let Some(row) = self.returned
            && !row.supplied
        {
            if let Some(&(_, value)) = function.defaults.iter().find(|&&(p, _)| p == row.parameter)
            {
                solver.edge(self.base + value, row.input, CALL);
            }
            let default = solver.replacement_default(self.base + row.parameter);
            solver.edge(default, row.input, CALL);
        }
    }
}

impl Solver<'_> {
    /// Register before any frame can be read, held or written. Always use
    /// the original location, independent of copy cycle contraction.
    pub(super) fn return_stores(&mut self, base: u32, extent: &Extent) {
        for &at in &extent.return_ops {
            let slot = base
                + extent.ops[at as usize]
                    .pointwise_input()
                    .expect("proven return input");
            let (writes, fresh) = self.derive(Derived::FrameStores(slot));
            if fresh {
                self.edge(writes, slot, STORE);
            }
        }
    }

    pub(super) fn store_target(&self, value: u32) -> u32 {
        self.derived
            .get(&Derived::FrameStores(value))
            .copied()
            .unwrap_or(value)
    }

    pub(super) fn return_binding(
        &mut self,
        module: u32,
        function: &extent::Function,
        dst: u32,
    ) -> Binding {
        let owner = &self.modules[module as usize];
        let base = owner.value;
        let mut binding = Binding {
            base,
            returned: None,
        };
        if function.return_path.length == 0 || dst == self.void {
            let result = self.result(module, function);
            self.edge(result, dst, CALL);
            return binding;
        }

        let extent = Rc::clone(&owner.extent);
        let path = &extent.return_ops[function.return_path.range()];
        let parameter = extent.ops[path[0] as usize]
            .pointwise_input()
            .expect("return begins at a parameter");
        let (input, new) = self.derive(Derived::Returned(base + parameter, dst));
        binding.returned = Some(Returned {
            parameter,
            input,
            supplied: false,
        });
        if new {
            // The caller's destination may also receive other callees.
            // It must never supply the formal.
            self.edge(input, base + parameter, CALL);
            let mut target = dst;
            for &at in path.iter().rev() {
                let op = extent.ops[at as usize];
                let source = base + op.pointwise_input().expect("proven return input");
                let writes = self.derived[&Derived::FrameStores(source)];
                if let Op::Format {
                    fragments,
                    conversion,
                    dst: field,
                    ..
                } = op
                {
                    let output = self.derive(Derived::Returned(base + field, dst)).0;
                    let fragments = self.affixes(module, fragments);
                    let operand = self.derive(Derived::ReturnOperand(base + field, dst)).0;
                    self.edge(output, target, CALL);
                    self.watch(
                        operand,
                        Constraint::Format {
                            fragments,
                            conversion,
                            dst: output,
                            usage: FormatUse::Projection,
                        },
                    );
                    target = operand;
                }
                // A write to a later alias must not flow back into the parameter.
                self.edge(writes, target, STORE);
            }
            self.edge(input, target, CALL);
        }
        binding
    }
}
