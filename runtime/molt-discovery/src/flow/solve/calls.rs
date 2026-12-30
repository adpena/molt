//! Bind argument runs to formal slots and return edges.

use super::*;

/// Explicit names select formal slots or NONE for the keyword pack.
/// The first position filled by name bounds the positional tail.
pub(super) struct Plan {
    slots: IntMap<u32, u32>,
    limit: usize,
    tail_inputs: u32,
}

impl Plan {
    /// All positional operands from the first expansion onward have
    /// identical possible destinations. A join costs one edge per input
    /// and output. Direct transfer costs their product.
    fn share_tail(&self, first: usize, into_pack: bool) -> bool {
        let inputs = u64::from(self.tail_inputs);
        let outputs = self.limit.saturating_sub(first) as u64 + u64::from(into_pack);
        inputs * outputs > inputs + outputs
    }
}

/// Resolve the whole call before installing any edges. A spread may
/// supply a required slot until the final result check proves otherwise.
/// The operands can be local or global, since only their roles matter.
pub(super) fn bind(
    function: &extent::Function,
    bound: bool,
    replaced: impl Fn(u32) -> bool,
    arguments: &[Argument],
    mut absent: impl FnMut(bool, Option<u32>) -> bool,
) -> Result<Plan, Raise> {
    let receiver = usize::from(bound);
    let positional = function.positional as usize;
    let mut supplied = receiver;
    let mut star = false;
    let mut tail_inputs = 0;
    let mut mapping = false;
    let mut slots = IntMap::default();
    for &(pass, _) in arguments {
        match pass {
            Pass::Positional => {
                supplied += 1;
                tail_inputs += u32::from(star);
            }
            Pass::Keyword(name) => {
                if slots.insert(name, NONE).is_some() {
                    return Err(Raise::Arguments);
                }
            }
            Pass::Star => {
                star = true;
                tail_inputs += 1;
            }
            Pass::Mapping => mapping = true,
            Pass::Each => (star, mapping) = (true, true),
        }
    }
    if supplied > positional && function.star.1 == NONE {
        return Err(Raise::Arguments);
    }

    let mut limit = positional;
    let mut unmatched = slots.len();
    let mut defaults = function.defaults.iter().peekable();
    for (at, &(name, parameter)) in function.parameters.iter().enumerate() {
        // Definition evaluates positional defaults then keyword-only
        // defaults in declaration order. Consume that sparse run once.
        let optional = defaults.next_if(|&&(slot, _)| slot == parameter).is_some();
        let named = at >= function.positional_only as usize;
        if named && let Some(slot) = slots.get_mut(&name) {
            if at < positional && at < supplied {
                return Err(Raise::Arguments);
            }
            limit = limit.min(at);
            *slot = parameter;
            unmatched -= 1;
            continue;
        }
        if optional || (at < positional && at < supplied) {
            continue;
        }
        // All explicit positions and names have already been excluded.
        let position = star && at < limit;
        let keyword = (mapping && named).then_some(name);
        if ((!position && keyword.is_none()) || absent(position, keyword)) && !replaced(parameter) {
            return Err(Raise::Missing(parameter));
        }
    }
    if unmatched != 0 && function.mapping.1 == NONE {
        return Err(Raise::Arguments);
    }
    Ok(Plan {
        slots,
        limit,
        tail_inputs,
    })
}

/// Only mappings can forward keys. Explicit names shadow their own
/// call's mappings. Keep both runs together, with no per-call allocator.
#[derive(Clone, Copy)]
struct Forwarded {
    start: u32,
    mappings: u32,
    end: u32,
    previous: u32,
}

#[derive(Clone, Copy)]
struct Projection {
    name: u32,
    sources: u32,
    previous: u32,
}

#[derive(Default)]
pub(super) struct Forwarding {
    // Heads of the call and projection chains for each keyword pack.
    heads: IntMap<u32, (u32, u32)>,
    calls: Vec<Forwarded>,
    projections: Vec<Projection>,
    operands: Vec<u32>,
}

impl Forwarding {
    pub(super) fn bytes(&self) -> usize {
        self.heads.capacity() * (size_of::<(u32, (u32, u32))>() + 1)
            + self.calls.capacity() * size_of::<Forwarded>()
            + self.projections.capacity() * size_of::<Projection>()
            + self.operands.capacity() * size_of::<u32>()
    }

    fn offset(&self) -> u32 {
        u32::try_from(self.operands.len()).expect("too many forwarded operands")
    }

    fn record(&mut self, pack: u32, plan: &Plan, rows: &[Argument]) -> (Forwarded, u32) {
        let start = self.offset();
        self.operands.extend(plan.slots.keys().copied());
        self.operands[start as usize..].sort_unstable();
        let mappings = self.offset();
        self.operands.extend(
            rows.iter()
                .filter_map(|&(pass, value)| (pass == Pass::Mapping).then_some(value)),
        );
        let end = self.offset();
        let (call, projection) = self.heads.entry(pack).or_insert((NONE, NONE));
        let row = Forwarded {
            start,
            mappings,
            end,
            previous: *call,
        };
        *call = u32::try_from(self.calls.len()).expect("too many mapping calls");
        self.calls.push(row);
        (row, *projection)
    }

    fn observe(&mut self, pack: u32, name: u32, sources: u32) -> u32 {
        let (call, projection) = self.heads.entry(pack).or_insert((NONE, NONE));
        let row = Projection {
            name,
            sources,
            previous: *projection,
        };
        *projection = u32::try_from(self.projections.len()).expect("too many mapping projections");
        self.projections.push(row);
        *call
    }
}

/// A receiver followed by an append-only argument run. Read one row
/// at a time. Dispatch can grow the column between two reads.
pub(super) struct Operands {
    receiver: Option<u32>,
    indices: std::ops::Range<usize>,
}

impl Operands {
    pub(super) fn new(receiver: u32, arguments: Run) -> Self {
        Self {
            receiver: (receiver != NONE).then_some(receiver),
            indices: arguments.range(),
        }
    }

    pub(super) fn next(&mut self, solver: &Solver<'_>) -> Option<Argument> {
        if let Some(receiver) = self.receiver.take() {
            return Some((Pass::Positional, receiver));
        }
        self.indices.next().map(|at| solver.arguments[at])
    }
}

impl Solver<'_> {
    /// The destination of a replacement default feeds the shared body.
    /// A projected return subscribes only when the actual was omitted.
    pub(super) fn replacement_default(&mut self, slot: u32) -> u32 {
        let (value, fresh) = self.derive(Derived::Default(slot));
        if fresh {
            self.edge(value, slot, CALL);
        }
        value
    }

    pub(super) fn has_default(&self, slot: u32) -> bool {
        self.derived
            .get(&Derived::Default(slot))
            .is_some_and(|&value| !self.nothing(value))
    }

    /// Materialize the original keyword-default dictionary only on read.
    /// Its fields alias the same slots that a replacement mapping feeds.
    pub(super) fn keyword_defaults(&mut self, object: u32, dst: u32) {
        let (module, extent, local) = self.function(self.a[object as usize]);
        let f = &extent.functions[local];
        let named = &f.parameters[f.positional as usize..];
        let Some(&(last, _)) = f.defaults.last() else {
            return;
        };
        if !named.iter().any(|&(_, slot)| slot == last) {
            return;
        }
        let base = self.modules[module as usize].value;
        let frame = self.modules[module as usize].frame + f.frame;
        let names = self.unique(Kind::Names, frame, object);
        let mapping = self.unique(Kind::Space, names, NONE);
        let mut defaults = f.defaults.iter().rev().peekable();
        for &(name, slot) in named.iter().rev() {
            let field = self.replacement_default(base + slot);
            self.location(names, name, Some(field));
            if let Some(&(_, value)) = defaults.next_if(|&&(key, _)| key == slot) {
                self.edge(base + value, field, COPY);
            }
        }
        self.add(dst, mapping);
    }

    pub(super) fn signature_store(&mut self, object: u32, name: u32, src: u32) {
        use molt_codegen_abi::NameId::{DunderCode, DunderDefaults, DunderKwdefaults};
        let field = self.names.text(name);
        let function = self.a[object as usize];
        if field == DunderDefaults.as_str() {
            self.watch(src, Constraint::Defaults { function });
        } else if field == DunderKwdefaults.as_str() {
            let (module, extent, local) = self.function(function);
            let f = &extent.functions[local];
            let base = self.modules[module as usize].value;
            for &(name, slot) in &f.parameters[f.positional as usize..] {
                let dst = self.replacement_default(base + slot);
                self.watch(src, Constraint::Keyword { name, dst });
            }
        } else if field == DunderCode.as_str() {
            let (module, extent, local) = self.function(function);
            let f = &extent.functions[local];
            let base = self.modules[module as usize].value;
            let result = self.derive(Derived::CodeResult(object)).0;
            self.open(result);
            self.open(base + f.result);
            for &(_, slot) in &f.parameters {
                self.open(self.store_target(base + slot));
            }
        }
    }

    pub(super) fn positional_defaults(&mut self, function: u32, object: u32) {
        let (module, extent, local) = self.function(function);
        let f = &extent.functions[local];
        let base = self.modules[module as usize].value;
        let positions = &f.parameters[..f.positional as usize];
        if let Some((owner, Site::Tuple(_, items))) = self.display(object) {
            for (&(_, slot), at) in positions.iter().rev().zip(items.range().rev()) {
                let row = &self.modules[owner];
                let src = row.value + row.extent.elements[at];
                let dst = self.replacement_default(base + slot);
                self.edge(src, dst, CALL);
            }
        } else if self.kind[object as usize] == Kind::Star
            || (self.kind[object as usize] == Kind::Container
                && self.a[object as usize] == self.words.tuple)
        {
            for &(_, slot) in positions {
                let dst = self.replacement_default(base + slot);
                self.open(dst);
            }
        }
    }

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
                this.watch(value, Constraint::Spread { dst });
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
            return Flow::Raises(Raise::Arguments);
        }
        let named = self.arguments[arguments.range()]
            .iter()
            .find_map(|&(pass, value)| {
                matches!(pass, Pass::Keyword(key)
                if self.names.text(key) == molt_codegen_abi::NameId::Name.as_str())
                .then_some(value)
            });
        self.expand_arguments(arguments);
        let name = named.unwrap_or_else(|| {
            self.first_parameter(arguments, Some(molt_codegen_abi::NameId::Name.as_str()))
        });
        self.watch(name, Constraint::Find { finder, dst });
        Given::to(dst).into()
    }

    /// Resolve an otherwise unbound leading parameter. The same run
    /// can reach callables with different keyword eligibility.
    pub(super) fn first_parameter(&mut self, arguments: Run, keyword: Option<&str>) -> u32 {
        if let Some(&(Pass::Positional, first)) = self.arguments[arguments.range()].first() {
            return first;
        }
        let (key, head) = match keyword {
            Some(text) => {
                let name = self.names.id(text);
                (Derived::FirstArgument(arguments, name), Head::Named(name))
            }
            None => (Derived::FirstPositional(arguments), Head::PositionalOnly),
        };
        self.memo(key, |this, dst| {
            this.first_argument(arguments, dst, head, 0)
        })
    }

    /// Evaluating operands can call user code even when binding fails.
    fn expand_arguments(&mut self, arguments: Run) {
        for i in arguments.range() {
            let (pass, value) = self.arguments[i];
            if matches!(pass, Pass::Star | Pass::Mapping) {
                self.expanded_argument(pass, value);
            }
        }
    }

    /// Continue along a call only when the previous spread has an
    /// alternative that can be empty. A later assignment can add one.
    pub(super) fn first_argument(&mut self, arguments: Run, dst: u32, head: Head, mut skip: u32) {
        for i in arguments.range() {
            let (pass, value) = self.arguments[i];
            match pass {
                Pass::Positional if skip > 0 => skip -= 1,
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
                    self.watch(
                        value,
                        Constraint::First {
                            rest,
                            dst,
                            head,
                            skip,
                        },
                    );
                    return;
                }
                Pass::Mapping => {
                    if let Head::Named(name) = head {
                        self.watch(value, Constraint::Keyword { name, dst });
                    }
                }
                Pass::Each => {
                    self.open(dst);
                    self.edge(value, dst, CALL);
                }
                Pass::Keyword(_) => {}
            }
        }
        if let Head::Pack(pack) = head {
            self.empty_pack(pack);
        }
    }

    /// The pack itself witnesses a call that supplied no surplus arguments.
    /// Absence of a head at an intermediate worklist step proves nothing.
    pub(super) fn empty_pack(&mut self, pack: u32) {
        let empty = self.derive(Derived::EmptyPack(pack)).0;
        self.add(empty, pack);
    }

    fn bind_head(&mut self, pack: u32, positional: u32, receiver: u32, arguments: Run) {
        let head = self.derive(Derived::PackHead(pack)).0;
        let mut skip = positional;
        if receiver != NONE {
            let Some(remaining) = skip.checked_sub(1) else {
                self.edge(receiver, head, CALL);
                return;
            };
            skip = remaining;
        }
        self.first_argument(arguments, head, Head::Pack(pack), skip);
    }

    fn forward_key(&mut self, row: Forwarded, name: u32, sources: u32) {
        let explicit = &self.forwarding.operands[row.start as usize..row.mappings as usize];
        if explicit.binary_search(&name).is_err() {
            for at in row.mappings..row.end {
                self.edge(self.forwarding.operands[at as usize], sources, CALL);
            }
        }
    }

    /// Visit only observed projections, independent of unrelated pack cells.
    fn forward_mapping(&mut self, pack: u32, arguments: Run, plan: &Plan) {
        let (row, mut at) = self
            .forwarding
            .record(pack, plan, &self.arguments[arguments.range()]);
        while at != NONE {
            let projection = self.forwarding.projections[at as usize];
            self.forward_key(row, projection.name, projection.sources);
            at = projection.previous;
        }
    }

    /// Join a newly requested field to earlier calls, once per pack and name.
    pub(super) fn forwarded_sources(&mut self, pack: u32, name: u32) -> u32 {
        let (sources, fresh) = self.derive(Derived::Forwarded(pack, name));
        if fresh {
            let mut at = self.forwarding.observe(pack, name, sources);
            while at != NONE {
                let row = self.forwarding.calls[at as usize];
                self.forward_key(row, name, sources);
                at = row.previous;
            }
        }
        sources
    }

    /// An unknown argument can be both any named field of the keyword
    /// pack and an entry in its aggregate contents.
    fn pack_unknown(&mut self, mapping: u32, value: u32) {
        let unmatched = self.derive(Derived::UnknownEntry(mapping)).0;
        let rest = self.cell(mapping, self.words.rest);
        self.edge(value, unmatched, CALL);
        self.edge(value, rest, CALL);
    }

    pub(super) fn invoke(&mut self, call: Invocation) -> Flow {
        let Invocation {
            callee,
            arguments,
            dst,
            from,
        } = call;
        let (object, receiver) = match self.kind[callee as usize] {
            Kind::Function => (callee, NONE),
            Kind::Bound => (self.a[callee as usize], self.b[callee as usize]),
            _ => unreachable!("only a source call can bind"),
        };
        let function = self.a[object as usize];
        let import = self.functions[function as usize].import;
        let (module, extent, local) = self.function(function);
        let function = &extent.functions[local];
        let base = self.modules[module as usize].value;
        let plan = match bind(
            function,
            receiver != NONE,
            |slot| self.has_default(base + slot),
            &self.arguments[arguments.range()],
            |_, _| false,
        ) {
            Ok(plan) => plan,
            Err(reason) => {
                self.expand_arguments(arguments);
                let code = self.derive(Derived::CodeResult(object)).0;
                self.edge(code, dst, CALL);
                if let Raise::Missing(slot) = reason {
                    let value = self.replacement_default(base + slot);
                    self.watch(value, Constraint::Rebind(call));
                }
                return Flow::Raises(reason);
            }
        };
        let first = self.modules[module as usize].object + 1;
        let mut binding = self.return_binding(module, function, dst);
        let rest = self.words.rest;
        let pack = (function.star.1 != NONE).then(|| first + function.star.1);
        let mapping = (function.mapping.1 != NONE).then(|| first + function.mapping.1);
        let star = pack.map(|object| self.cell(object, rest));
        let mapping_rest = mapping.map(|object| self.cell(object, rest));
        let positional = function.positional as usize;
        let mut at = 0usize;
        let mut spread = false;
        let mut tail = None;
        // Use the catalog's argument roles at the call before the source
        // body transforms its arguments. Its ordinary effects still run.
        if let Some(identity) = import {
            self.import_call(identity, receiver, arguments, dst, from);
        }
        if let Some(pack) = pack {
            if plan.limit < positional {
                self.empty_pack(pack);
            } else {
                self.bind_head(pack, function.positional, receiver, arguments);
            }
        }
        let mut forwarded = false;
        let mut rows = Operands::new(receiver, arguments);
        while let Some((pass, value)) = rows.next(self) {
            match pass {
                Pass::Positional if !spread => {
                    if at < positional {
                        self.edge(value, binding.definite(function.parameters[at].1), CALL);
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
                    // Expand at every call for protocol effects. Share only
                    // the resulting values, never the ordered pack head.
                    if let Some((joined, fresh)) = tail {
                        if fresh {
                            self.edge(value, joined, CALL);
                        }
                        continue;
                    }
                    let surplus = star.filter(|_| plan.limit == positional);
                    let source = if plan.share_tail(at, surplus.is_some()) {
                        let (joined, fresh) = self.derive(Derived::PositionalTail(arguments));
                        tail = Some((joined, fresh));
                        if fresh {
                            self.edge(value, joined, CALL);
                        }
                        joined
                    } else {
                        value
                    };
                    for &(_, parameter) in &function.parameters[at.min(plan.limit)..plan.limit] {
                        self.edge(source, binding.possible(parameter), CALL);
                    }
                    if let Some(rest) = surplus {
                        self.edge(source, rest, CALL);
                    }
                }
                Pass::Keyword(name) => {
                    let parameter = plan.slots[&name];
                    if parameter != NONE {
                        self.edge(value, binding.definite(parameter), CALL);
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
                        self.edge(value, binding.possible(parameter), CALL);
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
                    let first_named = function.positional_only.max(at.min(positional) as u32);
                    for &(name, parameter) in &function.parameters[first_named as usize..] {
                        if plan.slots.contains_key(&name) {
                            continue;
                        }
                        self.watch(
                            value,
                            Constraint::Keyword {
                                name,
                                dst: binding.possible(parameter),
                            },
                        );
                    }
                    if let (Some(mapping), Some(rest)) = (mapping, mapping_rest) {
                        // General indexing observes the aggregate. Preserve
                        // the original mappings for later named projections.
                        self.edge(element, rest, CALL);
                        if !forwarded {
                            self.forward_mapping(mapping, arguments, &plan);
                            forwarded = true;
                        }
                    }
                }
            }
        }
        let region = self.modules[module as usize].region + function.region;
        binding.defaults(self, function);
        self.enter(region);
        Given::to(dst).into()
    }
}
