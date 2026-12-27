//! Bind argument runs to formal slots and return edges.

use super::*;

impl Solver<'_> {
    /// The module of a function, its extent and its row there.
    pub(super) fn function(&self, function: u32) -> (u32, Rc<Extent>, usize) {
        let row = &self.functions[function as usize];
        let extent = Rc::clone(&self.modules[row.module as usize].extent);
        (row.module, extent, row.local as usize)
    }

    /// What a call of `function` gives.
    pub(super) fn result(&mut self, module: u32, function: &extent::Function) -> u32 {
        let base = self.modules[module as usize].value + function.result;
        if function.generator == NONE {
            return base;
        }
        let object = self.modules[module as usize].object + 1 + function.generator;
        self.only(object)
    }

    pub(super) fn invoke(
        &mut self,
        function: u32,
        receiver: u32,
        arguments: Run,
        dst: u32,
        from: u32,
    ) -> Given {
        let import = self.functions[function as usize].import;
        let (module, extent, local) = self.function(function);
        let function = &extent.functions[local];
        let base = self.modules[module as usize].value;
        let first = self.modules[module as usize].object + 1;
        let result = self.result(module, function);
        let given = self.edge(result, dst, CALL);
        let rest = self.words.rest;
        let star = (function.star.1 != NONE).then(|| first + function.star.1);
        let mapping = (function.mapping.1 != NONE).then(|| first + function.mapping.1);
        let star = star.map(|object| self.cell(object, rest));
        let mapping_rest = mapping.map(|object| self.cell(object, rest));
        let positional = function.positional as usize;
        let mut at = 0usize;
        let mut spread = false;
        let mut rows = Vec::new();
        if receiver != NONE {
            rows.push((Pass::Positional, receiver));
        }
        rows.extend_from_slice(&self.arguments[arguments.range()]);
        // Use the catalog's argument roles at the call before the source
        // body transforms its arguments. Its ordinary effects still run.
        if let Some(identity) = import {
            self.import_call(identity, &rows, dst, from);
        }
        for (pass, value) in rows {
            match pass {
                Pass::Positional if !spread => {
                    if at < positional {
                        self.edge(value, base + function.parameters[at].1, CALL);
                    } else if let Some(star) = star {
                        self.edge(value, star, CALL);
                    }
                    at += 1;
                }
                Pass::Positional | Pass::Star => {
                    let value = if pass == Pass::Star {
                        spread = true;
                        self.memo(Derived::Element(value), |this, element| {
                            this.watch(
                                value,
                                Constraint::Iterate {
                                    dst: element,
                                    from: NONE,
                                },
                            );
                        })
                    } else {
                        value
                    };
                    for &(_, parameter) in &function.parameters[at.min(positional)..positional] {
                        self.edge(value, base + parameter, CALL);
                    }
                    if let Some(star) = star {
                        self.edge(value, star, CALL);
                    }
                }
                Pass::Keyword(name) => {
                    let known = function.parameters[function.positional_only as usize..]
                        .iter()
                        .find(|row| row.0 == name);
                    if let Some(&(_, parameter)) = known {
                        self.edge(value, base + parameter, CALL);
                    } else if let Some(mapping) = mapping {
                        let cell = self.cell(mapping, name);
                        self.edge(value, cell, CALL);
                    }
                }
                Pass::Each => {
                    spread = true;
                    for &(_, parameter) in &function.parameters {
                        self.edge(value, base + parameter, CALL);
                    }
                    for rest in star.into_iter().chain(mapping_rest) {
                        self.edge(value, rest, CALL);
                    }
                }
                Pass::Mapping => {
                    let element = self.memo(Derived::Entry(value), |this, element| {
                        this.watch(value, Constraint::Contents { dst: element });
                    });
                    let named = &function.parameters[function.positional_only as usize..];
                    for &(_, parameter) in named {
                        self.edge(element, base + parameter, CALL);
                    }
                    if let Some(rest) = mapping_rest {
                        self.edge(element, rest, CALL);
                    }
                }
            }
        }
        let region = self.modules[module as usize].region + function.region;
        self.enter(region);
        given
    }
}
