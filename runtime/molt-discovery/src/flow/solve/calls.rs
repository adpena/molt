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
    let accepts_extra = function.mapping.1 != NONE;
    let mut unmatched = slots.len();
    let mut missing = None;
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
        if missing.is_some() || optional || (at < positional && at < supplied) {
            continue;
        }
        // All explicit positions and names have already been excluded.
        let position = star && at < limit;
        let keyword = (mapping && named).then_some(name);
        if ((!position && keyword.is_none()) || absent(position, keyword)) && !replaced(parameter) {
            // A default can supply an omitted argument, but it cannot
            // make an unexpected keyword valid. Keep the first missing
            // slot and finish resolving any outstanding explicit names.
            missing = Some(parameter);
            if unmatched == 0 || accepts_extra {
                break;
            }
        }
    }
    if unmatched != 0 && !accepts_extra {
        return Err(Raise::Arguments);
    }
    if let Some(parameter) = missing {
        return Err(Raise::Missing(parameter));
    }
    Ok(Plan {
        slots,
        limit,
        tail_inputs,
    })
}

/// A completed binding fixes the ordinary argument edges and the return
/// projection. Only the implicit first argument varies across receivers.
/// Keep the original destinations so edge insertion can resolve later merges.
#[derive(Clone, Copy)]
pub(super) struct BoundCall {
    key: (u32, CallSiteId),
    outcome: BoundOutcome,
}

#[derive(Clone, Copy)]
enum BoundOutcome {
    Supply(ReceiverTransfer),
    Rejected,
}

#[derive(Clone, Copy)]
enum ReceiverTransfer {
    Formal(u32),
    Pack { head: u32, rest: u32 },
}

impl ReceiverTransfer {
    fn supply(self, solver: &mut Solver<'_>, receiver: u32) {
        match self {
            Self::Formal(slot) => {
                solver.edge(receiver, slot, CALL);
            }
            Self::Pack { head, rest } => {
                solver.edge(receiver, head, CALL);
                solver.edge(receiver, rest, CALL);
            }
        }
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
                self.watch(
                    src,
                    Constraint::Keyword {
                        keys: Keywords::One(name),
                        dst,
                    },
                );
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

    pub(super) fn expanded_argument(&mut self, pass: Pass, value: u32) -> u32 {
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
    pub(super) fn expand_arguments(&mut self, arguments: Run) {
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
                        self.watch(
                            value,
                            Constraint::Keyword {
                                keys: Keywords::One(name),
                                dst,
                            },
                        );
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

    /// Return the head destination when the receiver itself fills it.
    fn bind_head(
        &mut self,
        pack: u32,
        positional: u32,
        receiver: u32,
        arguments: Run,
    ) -> Option<u32> {
        let head = self.derive(Derived::PackHead(pack)).0;
        let mut skip = positional;
        if receiver != NONE {
            let Some(remaining) = skip.checked_sub(1) else {
                return Some(head);
            };
            skip = remaining;
        }
        self.first_argument(arguments, head, Head::Pack(pack), skip);
        None
    }

    /// An unknown argument can be both any named field of the keyword
    /// pack and an entry in its aggregate contents.
    fn pack_unknown(&mut self, mapping: u32, value: u32) {
        let unmatched = self.derive(Derived::UnknownEntry(mapping)).0;
        let rest = self.cell(mapping, self.words.rest);
        self.edge(value, unmatched, CALL);
        self.edge(value, rest, CALL);
    }

    pub(super) fn invoke(&mut self, call: Invocation, phase: BindingPhase) -> Flow {
        let Invocation { callee, site } = call;
        let CallOperands {
            arguments,
            dst,
            from,
        } = self.call_sites.operands(site);
        let (object, receiver) = match self.kind[callee as usize] {
            Kind::Function => (callee, NONE),
            Kind::Bound => (self.a[callee as usize], self.b[callee as usize]),
            _ => unreachable!("only a source call can bind"),
        };
        let function = self.a[object as usize];
        let index = function as usize;
        let key = (phase == BindingPhase::Dispatch && receiver != NONE).then_some((object, site));
        if let Some(previous) = self.functions[index].bound_call
            && Some(previous.key) == key
        {
            let BoundOutcome::Supply(transfer) = previous.outcome else {
                return Flow::Raises(Raise::Arguments);
            };
            transfer.supply(self, receiver);
            return Given::to(dst).into();
        }
        let import = self.functions[index].import.and_then(import_callable);
        // Spreads carry protocol effects and imports observe actual operands.
        // Both require their own subscriptions at each dispatch origin.
        let reusable = key.filter(|_| {
            import.is_none()
                && self.arguments[arguments.range()]
                    .iter()
                    .all(|(pass, _)| matches!(pass, Pass::Positional | Pass::Keyword(_)))
        });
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
                } else if let Raise::Arguments = reason
                    && let Some(key) = reusable
                {
                    // A structural argument conflict cannot be repaired by
                    // adding a default. A Missing result above can change.
                    self.functions[index].bound_call = Some(BoundCall {
                        key,
                        outcome: BoundOutcome::Rejected,
                    });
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
        if let Some(signature) = import {
            self.import_call(signature, receiver, arguments, dst, from, None);
        }
        let mut head = None;
        if let Some(pack) = pack {
            if plan.limit < positional {
                self.empty_pack(pack);
            } else {
                head = self.bind_head(pack, function.positional, receiver, arguments);
            }
        }
        let mut completed = None;
        if receiver != NONE {
            let transfer = match head {
                Some(head) => ReceiverTransfer::Pack {
                    head,
                    rest: star.expect("a pack has an aggregate"),
                },
                None => ReceiverTransfer::Formal(binding.definite(function.parameters[0].1)),
            };
            transfer.supply(self, receiver);
            completed = reusable.map(|key| BoundCall {
                key,
                outcome: BoundOutcome::Supply(transfer),
            });
            at = 1;
        }
        let mut mappings = None;
        // Copy one row at a time. A transfer can append to this column.
        for i in arguments.range() {
            let (pass, value) = self.arguments[i];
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
                    let first = mappings.is_none();
                    if let Some(reader) = *mappings.get_or_insert_with(|| {
                        let start = function.positional_only.max(at.min(positional) as u32);
                        let sinks = function.parameters[start as usize..]
                            .iter()
                            .filter(|(name, _)| !plan.slots.contains_key(name))
                            .map(|&(name, slot)| (name, binding.possible(slot)));
                        self.argument_reader(arguments, sinks)
                    }) {
                        self.watch(value, reader);
                    }
                    if let (Some(mapping), Some(rest)) = (mapping, mapping_rest) {
                        // General indexing observes the aggregate. Preserve
                        // the original mappings for later named projections.
                        self.edge(element, rest, CALL);
                        if first {
                            self.forward_mapping(mapping, arguments, &plan.slots);
                        }
                    }
                }
            }
        }
        let region = self.modules[module as usize].region + function.region;
        binding.defaults(self, function);
        self.enter(region);
        // Publish only after the invariant edges are live. A reentrant call
        // during installation must still perform a complete binding.
        if let Some(call) = completed {
            self.functions[index].bound_call = Some(call);
        }
        Given::to(dst).into()
    }
}
