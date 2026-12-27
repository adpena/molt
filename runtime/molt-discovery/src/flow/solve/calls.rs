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

    /// Source functions and compiler bindings keep different object
    /// identities. Both can implement the same acquisition operation.
    pub(super) fn finder(&self, object: u32) -> Option<Acquisition> {
        let index = object as usize;
        let a = self.a[index];
        let identity = match self.kind[index] {
            Kind::Finder => self.functions[a as usize].import,
            Kind::Native if self.b[index] == NONE => {
                intrinsic_callable_identity(self.names.text(a))
            }
            _ => None,
        };
        identity.and_then(Acquisition::of)
    }

    fn expanded_argument(&mut self, pass: Pass, value: u32) -> u32 {
        // Expansion includes protocol effects. A value created by an
        // unrelated iterator or slot lookup does not own those effects.
        match pass {
            Pass::Star => self.memo(Derived::Spread(value), |this, dst| {
                this.watch(value, Constraint::Iterate { dst, from: NONE });
            }),
            Pass::Mapping => self.memo(Derived::Keywords(value), |this, dst| {
                this.watch(value, Constraint::Contents { dst });
            }),
            _ => unreachable!("only expansions have an element projection"),
        }
    }

    /// An explicit keyword precludes every expansion from supplying the
    /// same parameter in a successful call, regardless of their order.
    pub(super) fn find_native(&mut self, finder: Acquisition, arguments: Run, dst: u32) -> Flow {
        if arguments.length == 0 {
            return Flow::Raises(Raise::NoArgument);
        }
        let named = self.arguments[arguments.range()]
            .iter()
            .find_map(|&(pass, value)| {
                matches!(pass, Pass::Keyword(key)
                if self.names.text(key) == molt_codegen_abi::NameId::Name.as_str())
                .then_some(value)
            });
        // Evaluation of every expansion is unconditional. Selection of
        // the first positional operand depends on earlier spreads.
        for i in arguments.range() {
            let (pass, value) = self.arguments[i];
            if matches!(pass, Pass::Star | Pass::Mapping) {
                self.expanded_argument(pass, value);
            }
        }
        let name = named.unwrap_or_else(|| {
            if let (Pass::Positional, first) = self.arguments[arguments.start as usize] {
                return first;
            }
            self.memo(Derived::FirstArgument(arguments), |this, dst| {
                this.first_argument(arguments, dst, NONE);
            })
        });
        self.watch(name, Constraint::Find { finder, dst });
        Given::to(dst).into()
    }

    /// Continue along a call only when the previous spread has an
    /// alternative that can be empty. A later assignment can add one.
    pub(super) fn first_argument(&mut self, arguments: Run, dst: u32, pack: u32) {
        for i in arguments.range() {
            let (pass, value) = self.arguments[i];
            match pass {
                Pass::Positional => {
                    self.edge(value, dst, CALL);
                    return;
                }
                Pass::Star => {
                    let start = i as u32 + 1;
                    let rest = Run {
                        start,
                        length: arguments.start + arguments.length - start,
                    };
                    self.watch(value, Constraint::First { rest, dst, pack });
                    return;
                }
                Pass::Mapping if pack == NONE => {
                    let name = self.names.id(molt_codegen_abi::NameId::Name.as_str());
                    self.watch(value, Constraint::Keyword { name, dst });
                }
                Pass::Each => {
                    self.open(dst);
                    self.edge(value, dst, CALL);
                }
                Pass::Keyword(_) | Pass::Mapping => {}
            }
        }
        if pack != NONE {
            self.empty_pack(pack);
        }
    }

    /// The pack itself witnesses a call that supplied no surplus arguments.
    /// Absence of a head at an intermediate worklist step proves nothing.
    pub(super) fn empty_pack(&mut self, pack: u32) {
        let empty = self.derive(Derived::EmptyPack(pack)).0;
        self.add(empty, pack);
    }

    fn bind_head(&mut self, pack: u32, aggregate: u32, positional: usize, rows: &[Argument]) {
        let head = self.derive(Derived::PackHead(pack)).0;
        if rows
            .iter()
            .take(positional)
            .any(|(pass, _)| matches!(pass, Pass::Star | Pass::Each))
        {
            // The split between the fixed parameters and the pack depends
            // on the length of a spread. Preserve all possible assignments.
            self.edge(aggregate, head, CALL);
            self.empty_pack(pack);
            return;
        }
        let surplus = &rows[positional.min(rows.len())..];
        match surplus.first() {
            Some(&(Pass::Positional, value)) => {
                self.edge(value, head, CALL);
            }
            Some((Pass::Star | Pass::Each, _)) => {
                let args = self.pass(surplus);
                self.first_argument(args, head, pack);
            }
            _ => self.empty_pack(pack),
        }
    }

    /// An unknown argument can be both any named field of the keyword
    /// pack and an entry in its aggregate contents.
    fn pack_unknown(&mut self, mapping: u32, value: u32) {
        let unmatched = self.derive(Derived::UnknownEntry(mapping)).0;
        let rest = self.cell(mapping, self.words.rest);
        self.edge(value, unmatched, CALL);
        self.edge(value, rest, CALL);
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
        let pack = (function.star.1 != NONE).then(|| first + function.star.1);
        let mapping = (function.mapping.1 != NONE).then(|| first + function.mapping.1);
        let star = pack.map(|object| self.cell(object, rest));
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
        if let (Some(pack), Some(aggregate)) = (pack, star) {
            self.bind_head(pack, aggregate, positional, &rows);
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
                        self.expanded_argument(Pass::Star, value)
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
                    let known = function.named_parameters().iter().find(|row| row.0 == name);
                    if let Some(&(_, parameter)) = known {
                        self.edge(value, base + parameter, CALL);
                    } else if let (Some(mapping), Some(rest)) = (mapping, mapping_rest) {
                        let cell = self.cell(mapping, name);
                        self.edge(value, cell, CALL);
                        // Projected item access sees the aggregate without
                        // enumerating arbitrary objects.
                        self.edge(value, rest, CALL);
                    }
                }
                Pass::Each => {
                    spread = true;
                    for &(_, parameter) in &function.parameters {
                        self.edge(value, base + parameter, CALL);
                    }
                    if let Some(rest) = star {
                        self.edge(value, rest, CALL);
                    }
                    if let Some(mapping) = mapping {
                        self.pack_unknown(mapping, value);
                    }
                }
                Pass::Mapping => {
                    let element = self.expanded_argument(Pass::Mapping, value);
                    for &(name, parameter) in function.named_parameters() {
                        self.watch(
                            value,
                            Constraint::Keyword {
                                name,
                                dst: base + parameter,
                            },
                        );
                    }
                    if let (Some(mapping), Some(rest)) = (mapping, mapping_rest) {
                        // General indexing observes the aggregate. Preserve
                        // the original mappings for later named projections.
                        self.edge(element, rest, CALL);
                        let sources = self.derive(Derived::Forwarded(mapping)).0;
                        self.edge(value, sources, CALL);
                    }
                }
            }
        }
        let region = self.modules[module as usize].region + function.region;
        self.enter(region);
        given
    }
}
