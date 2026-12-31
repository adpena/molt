//! Transfer rules for ordinary and open operands on the same value graph.

use super::*;

/// The rule chooses the form of its input before a reader decodes any
/// objects. A binding can copy identities. An initializer's argument
/// needs only a union and an open marker.
pub(super) enum Delivery {
    Members(Inputs),
    Binding { dst: u32, inputs: Inputs },
    ImportArgument(u32),
}

/// Two independent facts per object. A mutable container has both bits.
/// An object with neither bit has never been requested.
#[derive(Clone, Copy, Default)]
pub(super) struct ImportMask {
    retain: u64,
    open: u64,
}

/// Only these concrete projections need storage. Each object publishes
/// membership once, independent of subscriber, receiver and delivery.
#[derive(Clone, Copy)]
pub(super) enum Filter {
    Text,
    Methods,
    Callable,
    Types,
    Item,
    Tables,
    Spread,
    Modules,
    Containers,
}

impl Filter {
    const COLUMNS: [Self; 9] = [
        Self::Text,
        Self::Methods,
        Self::Callable,
        Self::Types,
        Self::Item,
        Self::Tables,
        Self::Spread,
        Self::Modules,
        Self::Containers,
    ];

    const fn accepts(self, kind: Kind) -> bool {
        use Kind as K;
        const TABLES: u32 = bit(K::Container) | bit(K::Space);
        let mask = match self {
            Self::Text => bit(K::Constant) | bit(K::Text),
            Self::Methods => METHODS,
            Self::Callable => METHODS | bit(K::Instance) | bit(K::Class),
            Self::Types => bit(K::Class) | bit(K::Native),
            Self::Item => TABLES | bit(K::Class),
            Self::Tables => TABLES,
            Self::Spread => bit(K::Instance) | bit(K::Class) | bit(K::Container),
            Self::Modules => bit(K::Module),
            Self::Containers => bit(K::Container),
        };
        bit(kind) & (mask | bit(K::Star)) != 0
    }
}

#[derive(Clone, Copy)]
pub(super) enum Selection {
    All,
    Marker,
    Restricted(Filter),
}

/// Spellings control what a reader does after selection.
#[derive(Clone, Copy)]
pub(super) struct Inputs {
    pub(super) selection: Selection,
    spellings: bool,
}

impl Inputs {
    pub(super) fn accepts(self, kind: Kind) -> bool {
        match self.selection {
            Selection::All => true,
            Selection::Marker => kind == Kind::Star,
            Selection::Restricted(filter) => filter.accepts(kind),
        }
    }
}

const fn bit(kind: Kind) -> u32 {
    1 << kind as u8
}

const METHODS: u32 = bit(Kind::Function) | bit(Kind::Bound) | bit(Kind::Native) | bit(Kind::Finder);

/// A binding copies every identity in direct, including when the input
/// is open. Only the projected subset counts as concrete operands then.
#[derive(Clone, Copy, Default)]
pub(super) struct OperandMask {
    columns: [u64; Filter::COLUMNS.len()],
    pub(super) direct: u64,
    pub(super) projected: u64,
    /// The namespaces of one object, and native methods bound to them.
    pub(super) namespaces: u64,
}

impl OperandMask {
    pub(super) fn project(&self, filter: Filter, bits: u64) -> u64 {
        self.columns[filter as usize] & bits
    }

    pub(super) fn register(&mut self, index: usize, kind: Kind, b: u32, namespace: bool) {
        let flag = 1u64 << (index % 64);
        if namespace {
            self.namespaces |= flag;
        }
        for filter in Filter::COLUMNS {
            if filter.accepts(kind) {
                self.columns[filter as usize] |= flag;
            }
        }
        if kind.binds_to_self(b) {
            self.direct |= flag;
            if bit(kind) & METHODS != 0 {
                self.projected |= flag;
            }
        }
    }
}

/// A bound method preserves its receiver on another class. Only
/// unbound natives can consult the descriptor table at binding time.
impl Kind {
    pub(super) fn binds_to_self(self, b: u32) -> bool {
        match self {
            Kind::Native => b != NONE,
            Kind::Star | Kind::Function | Kind::Instance => false,
            Kind::Bound
            | Kind::Any
            | Kind::Constant
            | Kind::Text
            | Kind::Module
            | Kind::Space
            | Kind::Class
            | Kind::Container
            | Kind::Finder
            | Kind::Names
            | Kind::Super => true,
        }
    }
}

impl Solver<'_> {
    pub(super) fn inputs(&self, row: Constraint, open: bool) -> Delivery {
        use Constraint as C;
        use Kind as K;
        use Selection::{All, Marker, Restricted};
        let inputs = |concrete, spellings| Inputs {
            selection: if open { concrete } else { All },
            spellings,
        };
        let (concrete, spellings) = match row {
            C::ImportArgument { dst } => return Delivery::ImportArgument(dst),
            C::Member { .. } | C::DeleteKey { .. } | C::Test { .. } | C::Truth { .. } => {
                (Marker, true)
            }
            C::Key { .. }
            | C::Find { .. }
            | C::PackageParent { .. }
            | C::ImportName { .. }
            | C::Relative { .. }
            | C::FromList { .. }
            | C::Exported { .. } => (Restricted(Filter::Text), true),
            C::Level { .. } => (Restricted(Filter::Text), false),
            C::Format { .. }
            | C::PackagePath { .. }
            | C::PackageContext { .. }
            | C::ImportPack(..)
            | C::ImportSpread(_)
            | C::Defaults { .. }
            | C::Rebind(_)
            | C::Super { .. }
            | C::SuperOf { .. }
            | C::Attribute { .. }
            | C::SetAttribute { .. }
            | C::DeleteAttribute { .. } => (All, false),
            C::Initializer { .. } => (Restricted(Filter::Methods), false),
            C::Bind { dst, .. } => {
                return Delivery::Binding {
                    dst,
                    inputs: inputs(Restricted(Filter::Methods), false),
                };
            }
            C::Call { .. } => (Restricted(Filter::Callable), false),
            C::Inherit { .. } | C::InheritAfter { .. } | C::InheritAll { .. } => {
                (Restricted(Filter::Types), false)
            }
            // A metaclass lookup still binds the actual class.
            C::Meta { receiver, .. } => (
                if self.kind[receiver as usize] == K::Class {
                    Restricted(Filter::Types)
                } else {
                    Marker
                },
                false,
            ),
            // Key protocols, slice identity and writes survive opening.
            C::Item { .. } => (Restricted(Filter::Item), false),
            C::SetItem { .. } | C::DeleteItem { .. } => (Restricted(Filter::Tables), false),
            C::Spread { .. } => (Restricted(Filter::Spread), false),
            C::Exports { .. } => (Restricted(Filter::Modules), false),
            C::First { .. }
            | C::Resume { .. }
            | C::Keyword { .. }
            | C::Unpack { .. }
            | C::Iterate { .. }
            | C::Contents { .. }
            | C::ExportSequence { .. } => (Restricted(Filter::Containers), false),
            C::Next { .. }
            | C::Slot { .. }
            | C::Left { .. }
            | C::Reflected { .. }
            | C::Await { .. }
            | C::Slice { .. }
            | C::Below { .. }
            | C::Accept { .. }
            | C::Order { .. }
            | C::Adopt { .. }
            | C::Descriptor { .. }
            | C::Base { .. }
            | C::Construct { .. }
            | C::Ordered { .. }
            | C::Named { .. }
            | C::Hold
            | C::Reached { .. }
            | C::Evaluated { .. } => (Marker, false),
        };
        Delivery::Members(inputs(concrete, spellings))
    }

    // Object kind and callable identity are stable. Resolve a callable
    // only when a projection needs it, even within a partially used word.
    fn import_mask(&mut self, high: u32, bits: u64) -> ImportMask {
        let at = high as usize;
        if at >= self.import_masks.len() {
            self.import_masks.resize(at + 1, ImportMask::default());
        }
        let mut mask = self.import_masks[at];
        let missing = bits & !(mask.retain | mask.open);
        if missing == 0 {
            return mask;
        }
        for object in sets::objects(&[(high, missing)]) {
            let index = object as usize;
            let bit = sets::singleton(object).1;
            let keep = match self.kind[index] {
                Kind::Container => {
                    // __init__ may store a name that is read after the call.
                    mask.open |= bit;
                    true
                }
                Kind::Constant | Kind::Text | Kind::Module | Kind::Space | Kind::Finder => true,
                Kind::Native => self.identity(self.a[index]).is_some_and(import_operand),
                Kind::Function => self.functions[self.a[index] as usize].import.is_some(),
                Kind::Star
                | Kind::Any
                | Kind::Bound
                | Kind::Class
                | Kind::Instance
                | Kind::Names
                | Kind::Super => false,
            };
            if keep {
                mask.retain |= bit;
            } else {
                mask.open |= bit;
            }
        }
        self.import_masks[at] = mask;
        mask
    }

    /// A projection of published objects creates no objects or calls.
    /// Join the retained bits once, even if unknown alternatives also
    /// open the result. Restrict both masks to the current delivery.
    pub(super) fn import_argument(&mut self, dst: u32, chunks: &[Chunk]) {
        let mut retained = std::mem::take(&mut self.copied);
        retained.clear();
        let mut open = false;
        for (i, &(high, bits)) in chunks.iter().enumerate() {
            if i != 0 && i.is_multiple_of(Self::POLL_WORDS) && self.late() {
                self.copied = retained;
                return;
            }
            let mask = self.import_mask(high, bits);
            self.fed += u64::from(bits.count_ones());
            open |= bits & mask.open != 0;
            let kept = bits & mask.retain;
            if kept != 0 {
                retained.push((high, kept));
            }
        }
        if open {
            self.open(dst);
        }
        if !retained.is_empty() {
            self.join(dst, &retained);
        }
        self.copied = retained;
    }

    /// The bit for the sort of `object`, or none.
    pub(super) fn sort(&mut self, object: u32) -> u64 {
        let at = object as usize;
        if self.sorts[at] == UNSORTED {
            let kind = self.kind[at];
            self.sorts[at] = match kind {
                Kind::Star | Kind::Module | Kind::Class | Kind::Instance | Kind::Finder => OWN,
                // The registry and the names of any frame are no one object.
                Kind::Space if !self.namespace(object) => OWN,
                _ => {
                    let next = (self.sort_ids.len() as u32).min(u32::from(OWN)) as u8;
                    let key = (kind as u8, self.native_type(object));
                    *self.sort_ids.entry(key).or_insert(next)
                }
            };
        }
        1_u64.checked_shl(u32::from(self.sorts[at])).unwrap_or(0)
    }

    pub(super) fn display(&self, object: u32) -> Option<(usize, Site)> {
        let module = *self.displays.get(&object)? as usize;
        let row = &self.modules[module];
        let local = object - (row.object + 1);
        Some((module, row.extent.sites[local as usize]))
    }

    /// Positions must remain valid until the unpack reads them.
    pub(super) fn unpack_items(&self, object: u32) -> Option<(usize, Run)> {
        let (module, site) = self.display(object)?;
        match site {
            Site::Tuple(_, items) | Site::ImmediateList(_, items) => Some((module, items)),
            _ => None,
        }
    }

    fn store_field(&mut self, object: u32, key: u32, src: u32) {
        self.watch(
            key,
            Constraint::Key {
                space: object,
                src,
                dst: NONE,
            },
        );
    }

    fn store_item(&mut self, id: u32, object: u32, key: u32, src: u32) {
        let cell = self.cell(object, self.words.rest);
        self.edge(src, cell, STORE);
        self.edge(key, cell, STORE);
        if self.a[object as usize] == self.words.dict
            && matches!(
                self.display(object),
                Some((_, Site::Pairs(..) | Site::Kwargs(..)))
            )
        {
            match self
                .fields
                .entry(object)
                .or_insert(FieldDemand::Deferred(NONE))
            {
                FieldDemand::Observed { .. } => self.store_field(object, key, src),
                FieldDemand::Deferred(head) => {
                    self.links.prepend(head, id);
                }
            }
        }
    }

    fn observe_fields(&mut self, object: u32, module: usize, initial: Run) {
        let demand = self
            .fields
            .entry(object)
            .or_insert(FieldDemand::Deferred(NONE));
        let FieldDemand::Deferred(pending) = *demand else {
            return;
        };
        *demand = FieldDemand::Observed {
            readers: NONE,
            added: 0,
            deferred: 0,
        };
        let offset = self.modules[module].value;
        for at in initial.range().step_by(2) {
            let items = &self.modules[module].extent.elements;
            let (key, src) = (offset + items[at], offset + items[at + 1]);
            self.store_field(object, key, src);
        }
        // Activating a key can install new constraints. Read its id again
        // from the stable link instead of borrowing the watcher table.
        let mut at = pending;
        while at != NONE {
            let (id, next) = self.links.get(at);
            let Constraint::SetItem { key, src, .. } = self.constraints.key(id).1 else {
                unreachable!("only item stores can defer a dictionary field");
            };
            // The store still owns evaluation of its key, irrespective
            // of whether a keyword read preceded or followed the write.
            let outer = self.origin.replace(effects::Origin::Watch(id));
            let cause = std::mem::replace(&mut self.now, self.constraints.cause(id));
            self.store_field(object, key, src);
            self.now = cause;
            self.origin = outer;
            at = next;
        }
    }

    /// Execute the remaining concrete obligation. Some projected cases
    /// preserve only part of the operation, the rest use the ordinary rule.
    fn project_operand(&mut self, id: u32, object: u32, row: Constraint) -> Projection {
        use Constraint as C;
        use Projection::{Absorbed, Transfer};
        if self.namespace(object) && self.share_namespace(id, object, row) {
            return Absorbed;
        }
        let kind = self.kind[object as usize];
        match (kind, row) {
            (Kind::Class, C::Call { site }) => {
                let CallOperands {
                    dst,
                    arguments,
                    from,
                } = self.call_sites.operands(site);
                let instance = self.unique(Kind::Instance, object, NONE);
                self.add(dst, instance);
                let init = self.words.init;
                let found = self.lookup(object, init);
                self.watch(found, C::Initializer { arguments, from });
                Absorbed
            }
            (Kind::Instance, C::Attribute { name, dst, from }) => {
                self.read(object, name, dst);
                let class = self.a[object as usize];
                let found = self.lookup(class, name);
                self.watch(
                    found,
                    C::Bind {
                        receiver: STAR,
                        class,
                        dst,
                        from,
                    },
                );
                Absorbed
            }
            (Kind::Container, C::Unpack { plan, from }) => {
                if !self.unpack_sequence(object, plan, from, true) {
                    self.project_initial(object, plan.element());
                    self.publish_middle(plan, from);
                }
                Absorbed
            }
            (Kind::Container, C::Iterate { dst, .. } | C::Spread { dst }) => {
                self.project_initial(object, dst);
                Absorbed
            }
            (Kind::Container, C::Contents { dst } | C::ExportSequence { dst }) => {
                let cell = self.cell(object, self.words.rest);
                self.edge(cell, dst, LOAD);
                Absorbed
            }
            _ => Transfer,
        }
    }

    /// An open operand can be the namespace of any held object. Run the
    /// operation on the one that stands for all of them. Its members are
    /// held already, so this adds no escape.
    fn share_namespace(&mut self, id: u32, object: u32, row: Constraint) -> bool {
        use Constraint as C;
        let any = self.any_namespace();
        let shared = match (self.kind[object as usize], row) {
            (
                Kind::Space,
                C::Attribute { .. } | C::Item { .. } | C::SetItem { .. } | C::DeleteItem { .. },
            ) => any,
            (Kind::Native, C::Call { .. }) => {
                self.unique(Kind::Native, self.a[object as usize], any)
            }
            _ => return false,
        };
        let origin = self.origin;
        self.transfer(row, shared);
        // The marker of the same operand already opened the result.
        let _ = self.apply_one(id, row, shared);
        self.origin = origin;
        // Every other namespace does the same here.
        self.typed = self.kind[object as usize] == Kind::Space;
        true
    }

    /// The marker can arrive after a namespace did. The result must not
    /// depend on that, so the marker looks for the ones before it.
    fn share_earlier_namespaces(&mut self, id: u32, row: Constraint) {
        use Constraint as C;
        if !matches!(
            row,
            C::Attribute { .. }
                | C::Item { .. }
                | C::SetItem { .. }
                | C::DeleteItem { .. }
                | C::Call { .. }
        ) {
            return;
        }
        let (receiver, _) = self.constraints.key(id);
        let value = self.find(receiver);
        if !self.projects(value) {
            return;
        }
        let known: Vec<Chunk> = (self.sets.full(value).iter())
            .map(|(high, bits)| (high, bits & self.operand_masks[high as usize].namespaces))
            .filter(|&(_, bits)| bits != 0)
            .collect();
        let mut spaces = false;
        for object in sets::objects(&known) {
            if self.report.unfinished {
                return;
            }
            // One view is enough. A native method also has its own name.
            if self.kind[object as usize] != Kind::Space || !std::mem::replace(&mut spaces, true) {
                self.share_namespace(id, object, row);
            }
        }
        self.typed = false;
    }

    /// The open arm accounts for unknown writes. Keep the initial
    /// operands of this allocation separate from unrelated held cells.
    fn project_initial(&mut self, object: u32, dst: u32) {
        if let Some((module, site)) = self.display(object)
            && let Some(initial) = site.initial()
        {
            let offset = self.modules[module].value;
            for i in initial.range() {
                let src = self.modules[module].extent.elements[i];
                self.edge(offset + src, dst, LOAD);
            }
        }
    }

    /// For a display with stable slots, validate the complete
    /// alternative before exposing any of them, including an empty pack.
    fn unpack_sequence(
        &mut self,
        object: u32,
        plan: extent::Unpack,
        from: u32,
        projected: bool,
    ) -> bool {
        let Some((module, initial)) = self.unpack_items(object) else {
            return false;
        };
        if !projected {
            self.contents(object);
        }
        if plan.accepts(initial.length) {
            let base = self.modules[module].value;
            for (position, i) in initial.range().enumerate() {
                let src = base + self.modules[module].extent.elements[i];
                self.edge(src, plan.destination(position as u32, initial.length), LOAD);
            }
            self.publish_middle(plan, from);
        }
        true
    }

    /// Keep the list's initial operand visible to projected reads.
    fn publish_middle(&mut self, plan: extent::Unpack, from: u32) {
        let Some(star) = plan.star else {
            return;
        };
        if self
            .displays
            .insert(star.list, self.frame_module[from as usize])
            .is_none()
        {
            let elements = self.cell(star.list, self.words.rest);
            self.edge(plan.target(star.position), elements, STORE);
            self.make(star.list, from);
            self.add(plan.outputs.start + star.position, star.list);
        }
    }

    fn iterate(&mut self, object: u32, dst: u32, from: u32) -> Flow {
        match self.kind[object as usize] {
            Kind::Star => self
                .open_operation(OpenOperation::Operator, NONE, Run::default(), dst)
                .into(),
            // The names of a mapping, or the parts of a constant.
            Kind::Space | Kind::Constant | Kind::Text | Kind::Any => self.add(dst, ANY).into(),
            Kind::Container => {
                // A heap escape can expose the elements but cannot replace
                // the slots of a fixed tuple. Keep a single union of the
                // original positions for every iteration of this object.
                let contents = if matches!(self.display(object), Some((_, Site::Tuple(..)))) {
                    self.memo(Derived::TupleItems(object), |this, items| {
                        this.project_initial(object, items);
                        this.edge(items, this.held_values, LOAD);
                    })
                } else {
                    self.contents(object)
                };
                self.edge(contents, dst, LOAD).into()
            }
            _ => {
                let iterator = self.memo(Derived::Iterator(object), |this, iterator| {
                    this.slot(object, this.words.iter, Run::default(), iterator, NONE);
                });
                self.watch(iterator, Constraint::Next { dst, from });
                let unknown = self.unknown;
                let rows = self.pass(&[(Pass::Positional, unknown)]);
                let slot = self.slot(object, self.words.getitem, rows, dst, from);
                slot.0.into()
            }
        }
    }

    pub(super) fn apply(
        &mut self,
        id: u32,
        constraint: Constraint,
        object: u32,
        projected: bool,
        inputs: Inputs,
    ) {
        // Every binding of a function shares its attribute cells.
        // Reuse only a completed read by this exact watcher. A method
        // or descriptor on the native type may observe the receiver.
        if let Constraint::Attribute { .. } = constraint
            && self.kind[object as usize] == Kind::Bound
        {
            let function = self.a[object as usize];
            let index = self.a[function as usize];
            if self.functions[index as usize].bound_reader == id {
                return;
            }
        }
        let sort = self.sort(object);
        if sort != 0 && self.constraints.done(id) & sort != 0 {
            return;
        }
        let typed = std::mem::replace(&mut self.typed, false);
        let cause = self.constraints.cause(id);
        let outer = std::mem::replace(&mut self.now, cause);
        let origin = self.origin.replace(effects::Origin::Watch(id));
        let flow = if projected
            && matches!(
                self.project_operand(id, object, constraint),
                Projection::Absorbed
            ) {
            Flow::Before
        } else if self.kind[object as usize] == Kind::Text && inputs.spellings {
            // Register under the original requester. Existing members replay
            // once, and later spellings reach every interested operation.
            let members = self.b[object as usize];
            self.materialize_text(members);
            self.subscribe(members, id).into()
        } else {
            if object == STAR {
                self.share_earlier_namespaces(id, constraint);
            }
            self.transfer(constraint, object);
            self.apply_one(id, constraint, object)
        };
        if !self.report.unfinished
            && let Some(dst) = flow.unreached(|| constraint.result(&self.call_sites))
        {
            // No rule spoke for the result.
            self.open_operation(OpenOperation::Unmodelled, object, Run::default(), dst);
        }
        if std::mem::replace(&mut self.typed, typed) && !self.report.unfinished {
            self.constraints.mark(id, sort);
        }
        self.origin = origin;
        self.now = outer;
    }

    #[allow(clippy::too_many_lines)]
    fn apply_one(&mut self, id: u32, constraint: Constraint, object: u32) -> Flow {
        let kind = self.kind[object as usize];
        let (a, b) = (self.a[object as usize], self.b[object as usize]);
        match constraint {
            Constraint::Format {
                fragments,
                conversion,
                dst,
                usage,
            } => self
                .format_field(object, fragments, conversion, usage, dst)
                .unwrap_or_else(|| self.add(dst, ANY))
                .into(),
            Constraint::Member {
                target,
                access,
                from,
            } => {
                if let Some(name) = self.scalar_name(object) {
                    let operation = match access {
                        MemberAccess::Read(dst) => Constraint::Attribute { name, dst, from },
                        MemberAccess::Store(src) => Constraint::SetAttribute { name, src, from },
                        MemberAccess::Delete => Constraint::DeleteAttribute { name, from },
                    };
                    self.watch(target, operation);
                }
                Flow::Effect
            }
            Constraint::Attribute { name, dst, from } => {
                let result = self.attribute(object, name, dst, from);
                // A sort is (kind, native type). Only this reader can
                // reuse the answer. A nested lookup may be doing work
                // for a different receiver or a different spelling.
                self.typed = match kind {
                    // A native type selects its own class table. Other
                    // natives use one table with no bound receiver.
                    Kind::Native => !self.natives.is_type(a),
                    Kind::Bound => {
                        // The missing-member effect has escaped the heap.
                        // Producers now publish every receiver, and this
                        // reader follows late writes through live cells.
                        if self.process_held()
                            && self.natives.get(self.words.method, name).is_none()
                        {
                            let index = self.a[a as usize];
                            self.functions[index as usize].bound_reader = id;
                        }
                        false
                    }
                    Kind::Constant | Kind::Text => {
                        match self.natives.get(self.native_type(object), name) {
                            // Scalar methods all bind to ANY. Descriptors
                            // can observe the individual receiver's cells.
                            Some(NativeRead::Method(_)) => true,
                            Some(NativeRead::Descriptor(_)) => false,
                            // An unknown operation publishes the open
                            // result and its effects here. Once the heap
                            // escapes, producers expose every receiver.
                            None => self.process_held(),
                        }
                    }
                    _ => false,
                };
                result.into()
            }
            Constraint::SetAttribute { name, src, from } => {
                self.set_attribute(object, name, src, from);
                Flow::Effect
            }
            Constraint::DeleteAttribute { name, from } => {
                self.delete_attribute(object, name, from);
                Flow::Effect
            }
            Constraint::Item { key, dst, from } => match kind {
                Kind::Container => {
                    // Only sequence subscriptions can return a slice of
                    // the receiver. A mapping with a slice key returns a value.
                    if a == self.words.list || a == self.words.tuple || a == self.words.result {
                        let sliced = self.derive(Derived::Sliced(key, dst)).0;
                        self.add(sliced, object);
                        self.watch(key, Constraint::Slice { sliced, dst });
                    }
                    self.keyed(key, object, from);
                    let contents = self.contents(object);
                    self.edge(contents, dst, LOAD).into()
                }
                Kind::Space => {
                    self.keyed(key, object, from);
                    let row = Constraint::Key {
                        space: object,
                        src: NONE,
                        dst,
                    };
                    self.watch(key, row).into()
                }
                Kind::Native => {
                    let arguments = self.pass(&[(Pass::Positional, key)]);
                    let name = self.words.class_getitem;
                    let action = MemberUse::Invoke(arguments);
                    self.member_result(a, name, object, action, dst, from)
                        .into()
                }
                _ => {
                    let arguments = self.pass(&[(Pass::Positional, key)]);
                    let slot = self.slot(object, self.words.getitem, arguments, dst, from);
                    if kind == Kind::Class {
                        let name = self.words.class_getitem;
                        let found = self.lookup(object, name);
                        let hook = self.derive(Derived::Hook(object, NONE, name)).0;
                        self.bind(found, name, NONE, object, hook, from);
                        self.call(hook, arguments, dst, from);
                    }
                    slot.0.into()
                }
            },
            Constraint::SetItem { key, src, from } => {
                match kind {
                    Kind::Container => {
                        self.store_item(id, object, key, src);
                        self.keyed(key, object, from);
                    }
                    Kind::Space => {
                        let row = Constraint::Key {
                            space: object,
                            src,
                            dst: NONE,
                        };
                        self.watch(key, row);
                        self.keyed(key, object, from);
                    }
                    _ => {
                        let rows = self.pass(&[(Pass::Positional, key), (Pass::Positional, src)]);
                        let void = self.void;
                        self.slot(object, self.words.setitem, rows, void, from);
                    }
                }
                Flow::Effect
            }
            Constraint::DeleteItem { key, from } => {
                match kind {
                    Kind::Container => self.keyed(key, object, from),
                    Kind::Space => {
                        self.watch(key, Constraint::DeleteKey { space: a });
                        self.keyed(key, object, from);
                    }
                    _ => {
                        let rows = self.pass(&[(Pass::Positional, key)]);
                        let void = self.void;
                        self.slot(object, self.words.delitem, rows, void, from);
                    }
                }
                Flow::Effect
            }
            Constraint::DeleteKey { space } => {
                if self.kind[space as usize] == Kind::Class {
                    match self.scalar_name(object) {
                        Some(name) => self.uncover(space, name),
                        None => self.uncover_all(space),
                    }
                }
                Flow::Effect
            }
            Constraint::Slice { sliced, dst } => {
                let whole = kind == Kind::Star || kind == Kind::Container && a == self.words.slice;
                if whole {
                    self.edge(sliced, dst, LOAD);
                }
                self.typed = !whole;
                Flow::Effect
            }
            Constraint::Key { space, src, dst } => {
                let name = self.scalar_name(object);
                self.typed = kind != Kind::Constant;
                match (name, src) {
                    (Some(name), NONE) => self.read(self.a[space as usize], name, dst).into(),
                    (Some(name), src) => {
                        if self.kind[space as usize] != Kind::Container
                            || !self.defer_field(space, name, src)
                        {
                            self.write(space, name, src);
                        }
                        Flow::Effect
                    }
                    (None, NONE) => {
                        let contents = self.contents(space);
                        self.edge(contents, dst, LOAD).into()
                    }
                    (None, src) if self.kind[space as usize] == Kind::Container => {
                        let unmatched = self.derive(Derived::UnknownEntry(space)).0;
                        self.edge(src, unmatched, STORE);
                        Flow::Effect
                    }
                    (None, src) => {
                        self.write(space, self.words.rest, src);
                        Flow::Effect
                    }
                }
            }
            Constraint::Contents { dst } => match kind {
                Kind::Star => self.open(dst).into(),
                Kind::Container | Kind::Space => {
                    let contents = self.contents(object);
                    self.edge(contents, dst, LOAD).into()
                }
                // `keys()` gives the names and `__getitem__` the values.
                _ => {
                    let from = NONE;
                    let keys = self.derive(Derived::Hook(object, NONE, self.words.keys)).0;
                    self.attribute(object, self.words.keys, keys, from);
                    let names = self.derive(Derived::Entry(keys)).0;
                    self.call(keys, Run::default(), names, from);
                    let element = self.derive(Derived::Element(names)).0;
                    self.watch(names, Constraint::Iterate { dst: element, from });
                    let rows = self.pass(&[(Pass::Positional, element)]);
                    let slot = self.slot(object, self.words.getitem, rows, dst, from);
                    slot.0.into()
                }
            },
            Constraint::ImportPack(cursor, pack) => {
                // Only existence is needed. The head's value edge carries
                // further contributions from this or any later call.
                if !self.constraints.mark(id, u64::MAX) {
                    return Flow::Before;
                }
                self.resume_import(cursor, pack);
                Flow::Effect
            }
            Constraint::ImportSpread(cursor) => {
                self.spread_import(cursor, object);
                Flow::Effect
            }
            Constraint::Keyword { keys, dst } => {
                if let Some((module, site @ (Site::Pairs(..) | Site::Kwargs(..)))) =
                    self.display(object)
                {
                    // Literal key evaluation is shared by all observers,
                    // even when only the first one activates the fields.
                    let unmatched = self.derive(Derived::UnknownEntry(object)).0;
                    self.shared(unmatched, |this| {
                        this.observe_fields(object, module, site.initial().unwrap_or_default());
                    });
                    match site {
                        Site::Kwargs(_, local) => {
                            let extent = self.modules[module].extent.clone();
                            self.project_pack(object, &extent.functions[local as usize], keys, dst);
                        }
                        _ => self.project_fields(object, id, keys, dst),
                    }
                    if self.stored(object) {
                        self.open(unmatched);
                    }
                    self.edge(unmatched, dst, LOAD).into()
                } else if kind == Kind::Container {
                    let all = self.members_of(object);
                    self.edge(all, dst, LOAD).into()
                } else {
                    let value = self.only(object);
                    self.watch(value, Constraint::Contents { dst }).into()
                }
            }
            Constraint::Resume { rest, dst, head } => {
                self.first_argument(rest, dst, head, 0);
                Given::to(dst).into()
            }
            Constraint::First {
                rest,
                dst,
                head,
                skip,
            } => {
                let site = self.display(object);
                if skip == 0
                    && let Some((_, Site::Args(_))) = site
                {
                    let first = self.derive(Derived::PackHead(object)).0;
                    if rest.length != 0 || matches!(head, Head::Pack(_)) {
                        let empty = self.derive(Derived::EmptyPack(object)).0;
                        self.watch(empty, Constraint::Resume { rest, dst, head });
                    }
                    self.edge(first, dst, LOAD).into()
                } else if let Some((_, Site::Tuple(_, initial))) = site
                    && skip >= initial.length
                {
                    self.first_argument(rest, dst, head, skip - initial.length);
                    Given::to(dst).into()
                } else if let Some((module, Site::Tuple(_, initial) | Site::TupleHead(_, initial))) =
                    site
                    && (skip == 0 || matches!(site, Some((_, Site::Tuple(..)))))
                {
                    let row = &self.modules[module];
                    let first = row.value + row.extent.elements[(initial.start + skip) as usize];
                    self.edge(first, dst, LOAD).into()
                } else if skip != 0 {
                    // An unknown length can straddle the fixed parameters.
                    // Its aggregate bounds the head. Definite positions in
                    // the suffix can still rule out an empty surplus.
                    let Head::Pack(pack) = head else {
                        unreachable!("only a surplus pack skips fixed positions");
                    };
                    let aggregate = self.cell(pack, self.words.rest);
                    let head = u32::from(matches!(site, Some((_, Site::TupleHead(..)))));
                    let tail = self.arguments[rest.range()]
                        .iter()
                        .filter(|row| row.0 == Pass::Positional)
                        .count();
                    if tail <= (skip - head) as usize {
                        self.empty_pack(pack);
                    }
                    self.edge(aggregate, dst, LOAD).into()
                } else {
                    self.first_argument(rest, dst, head, 0);
                    if kind == Kind::Container {
                        let source = self.cell(object, self.words.rest);
                        self.edge(source, dst, LOAD).into()
                    } else {
                        let value = self.only(object);
                        self.watch(value, Constraint::Iterate { dst, from: NONE })
                            .into()
                    }
                }
            }
            Constraint::Unpack { plan, from } => {
                if kind == Kind::Container && self.unpack_sequence(object, plan, from, false) {
                    Flow::Effect
                } else {
                    let flow = self.iterate(object, plan.element(), from);
                    self.publish_middle(plan, from);
                    flow
                }
            }
            Constraint::Iterate { dst, from } => self.iterate(object, dst, from),
            Constraint::Spread { dst } => {
                if matches!(kind, Kind::Instance | Kind::Class) {
                    for name in [self.words.len, self.words.length_hint] {
                        self.slot(object, name, Run::default(), self.void, NONE);
                    }
                }
                self.iterate(object, dst, NONE)
            }
            Constraint::Next { dst, from } => match kind {
                Kind::Container => {
                    let contents = self.contents(object);
                    self.edge(contents, dst, LOAD).into()
                }
                _ => self.typed_slot(object, self.words.next, Run::default(), dst, from),
            },
            Constraint::Await { dst, from } => match kind {
                Kind::Container => {
                    let contents = self.contents(object);
                    self.edge(contents, dst, LOAD).into()
                }
                _ => {
                    let waiter = self.memo(Derived::Waiter(object), |this, waiter| {
                        this.slot(object, this.words.await_, Run::default(), waiter, NONE);
                    });
                    self.watch(waiter, Constraint::Next { dst, from });
                    // The result is the argument of a `StopIteration`.
                    let raised = self.raised;
                    self.watch(
                        raised,
                        Constraint::Attribute {
                            name: self.words.value,
                            dst,
                            from,
                        },
                    )
                    .into()
                }
            },
            Constraint::Slot {
                name,
                arguments,
                dst,
                from,
            } => self.typed_slot(object, name, arguments, dst, from),
            Constraint::Left {
                operator,
                left,
                right,
                dst,
                from,
            } => {
                let arguments = self.pass(&[(Pass::Positional, right)]);
                let mut typed = true;
                let flow = match operator {
                    Operator::Is { .. } => Flow::Effect,
                    // `Truth` has the rule for two constants.
                    Operator::Compare { .. }
                        if matches!(kind, Kind::Constant | Kind::Text | Kind::Any) =>
                    {
                        Flow::Effect
                    }
                    Operator::Compare { forward, .. } => {
                        typed = self.slot(object, forward, arguments, dst, from).1;
                        Flow::Effect
                    }
                    Operator::Arithmetic {
                        forward, in_place, ..
                    } => {
                        let slot = self.slot(object, forward, arguments, dst, from);
                        typed = slot.1;
                        if in_place != NONE {
                            typed &= self.slot(object, in_place, arguments, dst, from).1;
                        }
                        slot.0.into()
                    }
                };
                let (name, compare) = match operator {
                    Operator::Is { .. } => {
                        self.typed = true;
                        return flow;
                    }
                    Operator::Compare { reflected, .. } => (reflected, true),
                    Operator::Arithmetic { reflected, .. } => (reflected, false),
                };
                let arguments = self.pass(&[(Pass::Positional, left)]);
                let row = Constraint::Reflected {
                    name,
                    arguments,
                    compare,
                    dst,
                    from,
                };
                self.watch(right, row);
                self.typed = typed;
                flow
            }
            Constraint::Reflected {
                name,
                arguments,
                compare,
                dst,
                from,
            } => {
                if compare && matches!(kind, Kind::Constant | Kind::Text | Kind::Any) {
                    self.typed = true;
                    return Flow::Effect;
                }
                self.typed_slot(object, name, arguments, dst, from)
            }
            Constraint::Truth { node, side } => {
                self.truth(node, side as usize, object);
                let row = &self.comparisons[node as usize];
                self.typed = kind != Kind::Constant
                    && (matches!(kind, Kind::Any | Kind::Native)
                        || matches!(row.operator, Operator::Compare { .. }));
                if row.given == [true; 3] {
                    self.constraints.mark(id, u64::MAX);
                }
                Flow::Effect
            }
            Constraint::Super {
                above,
                name,
                dst,
                from,
            } => {
                let types = match kind {
                    Kind::Star => {
                        // The dynamic receiver may be unknown while super()
                        // still names the class whose bases it searches.
                        if above != NONE {
                            let found = self.definitions_after(above, above, name);
                            self.bind(found, name, STAR, above, dst, from);
                        }
                        return self
                            .open_operation(OpenOperation::Operator, NONE, Run::default(), dst)
                            .into();
                    }
                    Kind::Class => {
                        let own = self.only(object);
                        let row = Constraint::SuperOf {
                            above,
                            receiver: NONE,
                            class: NONE,
                            name,
                            dst,
                            from,
                        };
                        self.watch(own, row);
                        self.classes[a as usize].metas
                    }
                    Kind::Module | Kind::Instance => self.classes_of(object),
                    // The type of each other object is native for its life.
                    _ if above != NONE => return Flow::Raises(Raise::NoInstance),
                    _ => self.classes_of(object),
                };
                let row = Constraint::SuperOf {
                    above,
                    receiver: object,
                    class: NONE,
                    name,
                    dst,
                    from,
                };
                self.watch(types, row).into()
            }
            Constraint::SuperOf {
                above,
                receiver,
                class,
                name,
                dst,
                from,
            } => {
                if class != NONE {
                    let found = self.definitions_after(class, above, name);
                    return self.bind(found, name, receiver, class, dst, from).into();
                }
                let found = match kind {
                    Kind::Class if above != NONE => {
                        let row = Constraint::SuperOf {
                            above,
                            receiver,
                            class: object,
                            name,
                            dst,
                            from,
                        };
                        let accepted = self.accepted(object, above);
                        return self.watch(accepted, row).into();
                    }
                    Kind::Class => self.definitions_after(object, above, name),
                    Kind::Native if above != NONE => {
                        return Flow::Raises(Raise::NoInstance);
                    }
                    _ => {
                        let found = self.derive(Derived::Raw(object, name)).0;
                        let own = self.only(object);
                        self.watch(own, Constraint::InheritAll { name, dst: found });
                        found
                    }
                };
                self.bind(found, name, receiver, object, dst, from).into()
            }
            Constraint::Adopt { object: owner } => {
                if kind == Kind::Star {
                    self.hold_cells(owner);
                } else {
                    let rest = self.cell(owner, self.words.rest);
                    let one = self.only(object);
                    self.watch(one, Constraint::Contents { dst: rest });
                }
                Flow::Effect
            }
            Constraint::Descriptor {
                receiver,
                src,
                from,
            } => {
                let void = self.void;
                let first = self.only(receiver);
                let mut rows = vec![(Pass::Positional, first)];
                let name = if src == NONE {
                    self.words.delete
                } else {
                    rows.push((Pass::Positional, src));
                    self.words.set
                };
                if kind == Kind::Native {
                    if matches!(self.parts.get(&a), Some((NativeRead::Descriptor(_), _))) {
                        let rows = self.pass(&rows[1..]);
                        self.native(a, receiver, rows, void, from);
                    }
                } else {
                    let rows = self.pass(&rows);
                    self.slot(object, name, rows, void, from);
                }
                Flow::Effect
            }
            Constraint::ImportArgument { .. } => {
                unreachable!("import arguments are projected before member dispatch")
            }
            Constraint::Initializer { arguments, from } => {
                let callee = match kind {
                    Kind::Function => {
                        let receiver = self.only(STAR);
                        self.unique(Kind::Bound, object, receiver)
                    }
                    Kind::Bound | Kind::Native | Kind::Finder => object,
                    _ => return Flow::Effect,
                };
                let callable = self.only(callee);
                let mut rows = self.arguments[arguments.range()].to_vec();
                for (_, v) in &mut rows {
                    let source = *v;
                    *v = self.memo(Derived::ImportArgument(source), |this, dst| {
                        this.watch(source, Constraint::ImportArgument { dst });
                    });
                }
                let projected = self.pass(&rows);
                self.call(callable, projected, self.void, from);
                Flow::Effect
            }
            Constraint::Defaults { function } => {
                self.positional_defaults(function, object);
                Flow::Effect
            }
            Constraint::Rebind(call) => {
                // The first default rechecks the next missing slot. Later
                // values reach existing edges without dispatching again.
                if !self.constraints.mark(id, u64::MAX) {
                    return Flow::Before;
                }
                self.invoke(call, BindingPhase::Replacement)
            }
            Constraint::Call { site } => {
                // Publish the shared origin before binding can reenter. A
                // repeat still subscribes the current watcher to its effects.
                let (origin, fresh) = self.called.register(site, object);
                self.request_dispatch(origin);
                if !fresh {
                    return Flow::Before;
                }
                if matches!(kind, Kind::Function | Kind::Bound) {
                    return self.invoke(
                        Invocation {
                            callee: object,
                            site,
                        },
                        BindingPhase::Dispatch,
                    );
                }
                let CallOperands {
                    arguments,
                    dst,
                    from,
                } = self.call_sites.operands(site);
                match kind {
                    Kind::Class => self.construct(object, arguments, dst, from).into(),
                    Kind::Native => self.native(a, b, arguments, dst, from).into(),
                    Kind::Star => {
                        self.demand_native(self.words.call, NativeDemand::Slot);
                        self.open_operation(OpenOperation::Call, NONE, arguments, dst)
                            .into()
                    }
                    Kind::Finder => {
                        let finder = self
                            .finder(object)
                            .expect("source finder has an acquisition identity");
                        self.find_native(finder, arguments, dst)
                    }
                    _ => self.typed_slot(object, self.words.call, arguments, dst, from),
                }
            }
            Constraint::Test { then, other, from } => {
                let truth = match kind {
                    Kind::Constant => Some(self.literal(a).truth()),
                    Kind::Module | Kind::Function | Kind::Bound | Kind::Native | Kind::Finder => {
                        Some(true)
                    }
                    _ => None,
                };
                if truth != Some(false) {
                    self.enter(then);
                }
                if truth != Some(true) {
                    self.enter(other);
                }
                if truth.is_none() && !matches!(kind, Kind::Constant | Kind::Text | Kind::Any) {
                    let void = self.void;
                    let mut typed = true;
                    for name in [self.words.bool_, self.words.len] {
                        typed &= self.slot(object, name, Run::default(), void, from).1;
                    }
                    self.typed = typed;
                } else {
                    self.typed = kind != Kind::Constant;
                }
                Flow::Effect
            }
            Constraint::Bind {
                receiver,
                class,
                dst,
                from,
            } => match kind {
                Kind::Function if receiver != NONE => {
                    // A class object is a particular receiver. Reading the
                    // same metaclass method on another class must not add
                    // that class to an earlier bound method. Instance calls
                    // still share their abstract receiver set by function.
                    let receivers =
                        if matches!(self.kind[receiver as usize], Kind::Star | Kind::Class) {
                            self.only(receiver)
                        } else {
                            let receivers = self.derive(Derived::Receivers(object)).0;
                            self.add(receivers, receiver);
                            receivers
                        };
                    let bound = self.unique(Kind::Bound, object, receivers);
                    self.add(dst, bound).into()
                }
                // A member of a type binds. A function of a module does not.
                Kind::Native if !kind.binds_to_self(b) && self.parts.contains_key(&a) => {
                    let receiver = if receiver == NONE { class } else { receiver };
                    if matches!(self.parts.get(&a), Some((NativeRead::Descriptor(_), _))) {
                        self.native(a, receiver, Run::default(), dst, from).into()
                    } else {
                        let bound = self.unique(Kind::Native, a, receiver);
                        self.add(dst, bound).into()
                    }
                }
                Kind::Star => {
                    let receiver = if receiver == NONE { class } else { receiver };
                    self.open_operation(OpenOperation::Descriptor, receiver, Run::default(), dst)
                        .into()
                }
                Kind::Instance => {
                    let unknown = self.unknown;
                    let first = if receiver == NONE {
                        unknown
                    } else {
                        self.only(receiver)
                    };
                    let class = self.only(class);
                    let rows = self.pass(&[(Pass::Positional, first), (Pass::Positional, class)]);
                    self.slot(object, self.words.get, rows, dst, from);
                    self.add(dst, object).into()
                }
                _ => self.add(dst, object).into(),
            },
            Constraint::Inherit { name, dst } => match kind {
                Kind::Class => {
                    let found = self.lookup(object, name);
                    self.edge(found, dst, LOAD).into()
                }
                Kind::Star => self.open(dst).into(),
                Kind::Native => match self.natives.get(a, name) {
                    Some(read) => {
                        let native = self.member_name(read, name);
                        let native = self.unique(Kind::Native, native, NONE);
                        self.add(dst, native).into()
                    }
                    None => self.open(dst).into(),
                },
                _ => Flow::Raises(Raise::NoType),
            },
            Constraint::InheritAfter { above, name, dst } => {
                if kind == Kind::Class {
                    let found = self.definitions_after(object, above, name);
                    self.edge(found, dst, LOAD).into()
                } else {
                    let own = self.only(object);
                    self.watch(own, Constraint::Inherit { name, dst }).into()
                }
            }
            Constraint::Below { above, dst } => {
                match kind {
                    Kind::Class => {
                        let below = self.below(object, above);
                        self.edge(below, dst, COPY);
                    }
                    Kind::Star => {
                        self.open(dst);
                    }
                    _ => {}
                }
                Flow::Effect
            }
            Constraint::Accept { dst } => {
                if kind == Kind::Native {
                    return Flow::Raises(Raise::NoInstance);
                }
                self.add(dst, ANY).into()
            }
            Constraint::Order { class, above } => {
                self.compare(class, above);
                Flow::Effect
            }
            Constraint::InheritAll { name, dst } => {
                if kind == Kind::Class {
                    let found = self.every_definition(object, name);
                    self.edge(found, dst, LOAD).into()
                } else {
                    let own = self.only(object);
                    self.watch(own, Constraint::Inherit { name, dst }).into()
                }
            }
            Constraint::Meta {
                receiver,
                name,
                dst,
                from,
            } => match kind {
                Kind::Class => {
                    let found = self.lookup(object, name);
                    self.bind(found, name, receiver, object, dst, from).into()
                }
                Kind::Native => {
                    (self.member_result(a, name, receiver, MemberUse::Read, dst, from)).into()
                }
                Kind::Star => self
                    .open_operation(OpenOperation::Descriptor, receiver, Run::default(), dst)
                    .into(),
                _ => Flow::Raises(Raise::NoType),
            },
            Constraint::Base { class, from } => {
                let metas = self.classes[self.a[class as usize] as usize].metas;
                match kind {
                    Kind::Class => {
                        let theirs = self.classes[a as usize].metas;
                        self.edge(theirs, metas, COPY);
                        let hook = self.lookup(object, self.words.init_subclass);
                        let key = Derived::Hook(object, class, self.words.init_subclass);
                        let bound = self.derive(key).0;
                        self.bind(hook, self.words.init_subclass, NONE, class, bound, from);
                        let keywords = self.class_keywords(class);
                        let void = self.void;
                        self.call(bound, keywords, void, from);
                    }
                    Kind::Star => {
                        self.open(metas);
                        // Unseen code gets the class in `__init_subclass__`.
                        self.open_operation(OpenOperation::Operator, class, Run::default(), metas);
                    }
                    Kind::Native if self.natives.is_type(a) => {}
                    _ => {
                        let bases = self.classes[self.a[class as usize] as usize].bases;
                        let rows = self.pass(&[(Pass::Positional, bases)]);
                        let hook = self.words.mro_entries;
                        let hook_value = self.derive(Derived::Hook(object, NONE, hook)).0;
                        self.attribute(object, hook, hook_value, from);
                        let found = self.derive(Derived::Hook(object, class, hook)).0;
                        self.call(hook_value, rows, found, from);
                        self.watch(found, Constraint::Iterate { dst: bases, from });
                    }
                }
                Flow::Effect
            }
            Constraint::Construct { class, from } => {
                let space = self.unique(Kind::Space, class, NONE);
                let row = self.a[class as usize] as usize;
                // The class statement gives its own name.
                let name = {
                    let class = &self.classes[row];
                    let module = &self.modules[class.module as usize];
                    module.extent.classes[class.local as usize].title
                };
                let name = self.name_value(name);
                let (space, bases) = (self.only(space), self.classes[row].bases);
                if kind == Kind::Star {
                    // An unseen metaclass can have an `mro` too. This covers
                    // each metaclass that the open value absorbs.
                    self.rebased.insert(class);
                    self.reorder(class);
                    self.uncover_all(class);
                    self.open(bases);
                }
                let prepared = self.classes[row].prepared;
                let (namespace, _) = self.derive(Derived::Namespace(class));
                self.edge(space, namespace, COPY);
                self.edge(prepared, namespace, COPY);
                let space = namespace;
                let mut rows = vec![
                    (Pass::Positional, name),
                    (Pass::Positional, bases),
                    (Pass::Positional, space),
                ];
                let keywords = self.class_keywords(class);
                rows.extend_from_slice(&self.arguments[keywords.range()]);
                let module = self.classes[row].module as usize;
                let result = {
                    let module = &self.modules[module];
                    let local = self.classes[row].local as usize;
                    module.value + module.extent.classes[local].result
                };
                // `type.__new__` gives the class.
                self.add(result, class);
                let mut head = vec![(Pass::Positional, name), (Pass::Positional, bases)];
                head.extend_from_slice(&rows[3..]);
                let head = self.pass(&head);
                // Preparation is an attribute read on the metaclass. The
                // class under construction is only a receiver for __init__.
                if !(kind == Kind::Native && a == self.words.type_) {
                    let prepare = self.words.prepare;
                    let hook = self.derive(Derived::Hook(object, NONE, prepare)).0;
                    self.attribute(object, prepare, hook, from);
                    self.call(hook, head, prepared, from);
                }
                match kind {
                    Kind::Class => {
                        let arguments = self.pass(&rows);
                        let init = self.words.init;
                        let found = self.lookup(object, init);
                        let bound = self.derive(Derived::Hook(object, class, init)).0;
                        self.bind(found, init, class, object, bound, from);
                        self.call(bound, arguments, self.void, from);
                        let found = self.lookup(object, self.words.mro);
                        self.watch(
                            found,
                            Constraint::Ordered {
                                class,
                                meta: object,
                                from,
                            },
                        );
                        let meta = self.only(object);
                        rows.insert(0, (Pass::Positional, meta));
                        let arguments = self.pass(&rows);
                        let found = self.lookup(object, self.words.new);
                        self.call(found, arguments, result, from);
                    }
                    Kind::Native if a == self.words.type_ => {}
                    _ => {
                        let arguments = self.pass(&rows);
                        let meta = self.only(object);
                        self.call(meta, arguments, result, from);
                    }
                }
                Flow::Effect
            }
            Constraint::Ordered { class, meta, from } => {
                // `type.mro` gives the order that the solver computes. Any
                // other one gives the classes to search, in its own order.
                let own = (NativeRead::Method(self.words.type_), self.words.mro);
                if kind != Kind::Native || self.parts.get(&a) != Some(&own) {
                    self.rebased.insert(class);
                    self.reorder(class);
                    self.uncover_all(class);
                    let key = Derived::Hook(meta, class, self.words.mro);
                    let bound = self.derive(key).0;
                    let this = self.only(object);
                    self.watch(
                        this,
                        Constraint::Bind {
                            receiver: class,
                            class: meta,
                            dst: bound,
                            from,
                        },
                    );
                    let order = self.derive(Derived::Entry(bound)).0;
                    self.call(bound, Run::default(), order, from);
                    let bases = self.classes[self.a[class as usize] as usize].bases;
                    self.watch(order, Constraint::Iterate { dst: bases, from });
                }
                Flow::Effect
            }
            Constraint::Named { class, from } => {
                let unknown = self.unknown;
                let class = self.only(class);
                let rows = self.pass(&[(Pass::Positional, class), (Pass::Positional, unknown)]);
                let void = self.void;
                self.slot(object, self.words.set_name, rows, void, from);
                Flow::Effect
            }
            Constraint::Find { finder, dst } => {
                // A missing argument raises before optional lookup can
                // supply a fallback. Wait for an actual name operand.
                if finder == Acquisition::Optional {
                    let none = self.scalar(Scalar::None);
                    self.add(dst, none);
                }
                if let Some(name) = self.scalar_name(object) {
                    let native = self.unique(Kind::Native, name, NONE);
                    self.add(dst, native).into()
                } else {
                    self.open(dst).into()
                }
            }
            Constraint::PackageContext { package } => {
                self.package_context(object, package);
                Flow::Effect
            }
            Constraint::PackagePath { module, package } => {
                self.edge(module, package, LOAD);
                Flow::Effect
            }
            Constraint::PackageParent { dst } => if let Some(name) = self.text_of(object)
                && let Some((parent, _)) = name.rsplit_once('.')
            {
                let parent = self.names.id(parent);
                let value = self.name_value(parent);
                self.edge(value, dst, LOAD)
            } else {
                Given::to(dst)
            }
            .into(),
            Constraint::Level {
                globals,
                name,
                fromlist,
                dst,
                from,
            } => {
                let Some(level) = self.import_level(object) else {
                    return self.unknown_import(dst, from, NONE).into();
                };
                // Positive levels on __import__ are relative to its
                // explicit globals mapping, not the caller's frame.
                let package = if level == 0 {
                    NONE
                } else if globals == NONE {
                    return self.unknown_import(dst, from, NONE).into();
                } else {
                    // The call's exact positional width proves neither
                    // __spec__.parent nor the absence of a later write.
                    // Keep named witnesses without closing the site.
                    self.unknown_import(dst, from, NONE);
                    self.memo(Derived::Package(globals), |this, package| {
                        this.watch(globals, Constraint::PackageContext { package });
                    })
                };
                let row = Constraint::ImportName {
                    package,
                    fromlist,
                    level,
                    leaf: false,
                    dst,
                    from,
                };
                self.watch(name, row).into()
            }
            Constraint::ImportName {
                package,
                fromlist,
                level,
                leaf,
                dst,
                from,
            } => {
                let Some(name) = self.text_of(object) else {
                    return self.unknown_import(dst, from, NONE).into();
                };
                // The import transaction validates its absolute name before
                // consulting the registry or iterating the fromlist. An empty
                // relative tail instead requests the anchor itself.
                if !leaf && level == 0 && name.is_empty() {
                    self.open(self.raised);
                    return Flow::Raises(Raise::InvalidAnchor);
                }
                if level > 0 || name.starts_with('.') {
                    if package == NONE {
                        return self.unknown_import(dst, from, NONE).into();
                    }
                    let tail = if level == 0 {
                        name.trim_start_matches('.')
                    } else {
                        &name
                    };
                    let level = if level == 0 {
                        (name.len() - tail.len()) as u32
                    } else {
                        level
                    };
                    let row = Constraint::Relative {
                        level,
                        name: self.names.id(tail),
                        binding: RelativeBinding::Call { fromlist, leaf },
                        dst,
                        from,
                        at: NONE,
                    };
                    return self.watch(package, row).into();
                }
                let full = self.names.id(&name);
                self.imported_call(full, full, fromlist, leaf, dst, from)
                    .into()
            }
            Constraint::FromList { full, dst, from } => {
                // A wildcard is an instruction, not an attribute key.
                if kind != Kind::Constant {
                    self.unknown_import(dst, from, NONE);
                } else if matches!(self.literal(a), Scalar::Str(text) if text.as_utf8() == Some("*"))
                {
                    if let Some(cell) = self.registered(full) {
                        self.watch(
                            cell,
                            Constraint::Exports {
                                full,
                                from,
                                usage: ExportUse::Prepare,
                            },
                        );
                    }
                } else if let Some(member) = self.scalar_name(object) {
                    self.import_member(full, member, true, self.void, from);
                }
                // A non-text constant raises TypeError before lookup.
                Flow::Effect
            }
            Constraint::Relative {
                level,
                name,
                binding,
                dst,
                from,
                at,
            } => match self.text_of(object) {
                Some(package) => {
                    let Some(full) =
                        package_relative_name(&package, level as usize, self.names.text(name))
                    else {
                        self.open(self.raised);
                        return Flow::Raises(Raise::InvalidAnchor);
                    };
                    let full = self.names.id(&full);
                    match binding {
                        RelativeBinding::Statement { member, leaf } => {
                            self.import_member(full, member, leaf, dst, from)
                        }
                        RelativeBinding::Call { fromlist, leaf } => {
                            self.imported_call(full, name, fromlist, leaf, dst, from)
                        }
                    }
                    .into()
                }
                // With `None` the import machinery asks `__spec__`.
                None if kind == Kind::Constant && !matches!(self.literal(a), Scalar::None) => {
                    Flow::Raises(Raise::NoText)
                }
                None => self.unknown_import(dst, from, at).into(),
            },
            Constraint::Exports { full, from, usage } => {
                if usage == ExportUse::Bind {
                    let target = self.modules[self.frame_module[from as usize] as usize].object;
                    match kind {
                        Kind::Module => {
                            self.demand_all(object);
                            self.project_globals(object, target);
                        }
                        _ => {
                            let rest = self.cell(target, self.words.rest);
                            let one = self.only(object);
                            self.watch(one, Constraint::Contents { dst: rest });
                        }
                    }
                }
                let all = self.derive(Derived::Hook(object, NONE, self.words.all)).0;
                self.attribute(object, self.words.all, all, from);
                let element = self.derive(Derived::Element(all)).0;
                self.watch(all, Constraint::Iterate { dst: element, from });
                self.watch(all, Constraint::ExportSequence { dst: element });
                let row = Constraint::Exported {
                    source: object,
                    full,
                    from,
                    usage,
                };
                self.watch(element, row);
                Flow::Effect
            }
            Constraint::Exported {
                source,
                full,
                from,
                usage,
            } => {
                // The transaction keeps the receiver while it iterates
                // __all__. Looking up the path again would send a member
                // of one module to every other possible registry value.
                if let Some(name) = self.scalar_name(object) {
                    let dst = match usage {
                        ExportUse::Bind => {
                            let target =
                                self.modules[self.frame_module[from as usize] as usize].object;
                            self.cell(target, name)
                        }
                        ExportUse::Prepare => self.void,
                    };
                    self.attribute(source, name, dst, from);
                    self.import_child(full, name, dst);
                } else {
                    match usage {
                        ExportUse::Bind => {
                            self.search_modules();
                            self.unlistable(ImportCause::Export);
                        }
                        ExportUse::Prepare if kind != Kind::Constant => {
                            self.unknown_import(self.void, from, NONE);
                        }
                        // A non-string item raises before looking up a member.
                        ExportUse::Prepare => {}
                    }
                }
                Flow::Effect
            }
            Constraint::ExportSequence { dst } => {
                if kind == Kind::Container {
                    let members = self.cell(object, self.words.rest);
                    self.edge(members, dst, LOAD);
                }
                Flow::Effect
            }
            Constraint::Hold => {
                self.hold(object);
                Flow::Effect
            }
            Constraint::Evaluated { from } => {
                // Without globals, or with `None`, the code has the caller's.
                let absent = match kind {
                    Kind::Star | Kind::Any => true,
                    Kind::Constant => matches!(self.literal(a), Scalar::None),
                    _ => false,
                };
                if absent {
                    self.hold_caller(from);
                }
                Flow::Effect
            }
            Constraint::Reached { dst } => {
                if !matches!(kind, Kind::Constant | Kind::Text | Kind::Any) {
                    let made = self.unique(Kind::Container, self.words.result, NONE);
                    let cell = self.cell(made, self.words.rest);
                    self.open(cell);
                    self.add(dst, made);
                }
                Flow::Effect
            }
        }
    }

    fn typed_slot(&mut self, object: u32, name: u32, arguments: Run, dst: u32, from: u32) -> Flow {
        let (given, typed) = self.slot(object, name, arguments, dst, from);
        self.typed = typed;
        given.into()
    }

    /// Key identity is independent of whether a constant came from
    /// source or from a previous transformation. Never turn non-UTF-8
    /// Python strings into replacement characters.
    fn scalar_name(&mut self, object: u32) -> Option<u32> {
        if self.kind[object as usize] != Kind::Constant {
            return None;
        }
        let index = self.a[object as usize] as usize;
        let name = &mut self.scalar_names[index];
        if *name == NONE {
            let (Literal(Scalar::Str(text)), _) =
                self.literals.get_index(index).expect("scalar index")
            else {
                return None;
            };
            *name = self.names.id(text.as_utf8()?);
        }
        Some(*name)
    }

    pub(super) fn text_of(&self, object: u32) -> Option<String> {
        if self.kind[object as usize] != Kind::Constant {
            return None;
        }
        match self.literal(self.a[object as usize]) {
            Scalar::Str(text) => text.as_utf8().map(str::to_owned),
            _ => None,
        }
    }

    /// The solve does not know which module an import names. `at` is the
    /// statement in the module of `from`, or `NONE` for a call with the
    /// result `dst`. A set, so the order of the work does not change it.
    pub(super) fn unknown_import(&mut self, dst: u32, from: u32, at: u32) -> Given {
        self.report.unknown_imports += 1;
        // An unknown name exposes any module already in the registry,
        // including those registered by later fixed-point iterations.
        {
            self.give(self.registry);
        }
        self.search_modules();
        if at == NONE {
            self.unlistable(ImportCause::Target);
        } else {
            self.unlistable_statement(self.frame_module[from as usize], at, ImportCause::Anchor);
        }
        self.open(dst)
    }

    pub(super) fn compared_values(&mut self, operator: Operator, values: [u32; 2], dst: u32) {
        let node = self.comparisons.len() as u32;
        self.comparisons.push(Comparison {
            operator,
            dst,
            sorts: [0; 2],
            constants: [Vec::new(), Vec::new()],
            given: [false; 3],
        });
        for (side, value) in (0..).zip(values) {
            self.watch(value, Constraint::Truth { node, side });
        }
    }

    /// `object` comes to one operand: the results with the other operand.
    pub(super) fn truth(&mut self, node: u32, side: usize, object: u32) {
        let sort = match self.kind[object as usize] {
            Kind::Star => OPEN,
            Kind::Any => UNKNOWN,
            Kind::Constant => SCALAR,
            Kind::Native => BUILTIN,
            _ => OTHER,
        };
        let across = 1 - side;
        let row = &self.comparisons[node as usize];
        let (operator, met) = (row.operator, row.sorts[across]);
        let mut gives = [false; 3];
        match operator {
            Operator::Compare { .. } => {
                gives[2] = met & !SCALAR != 0 || sort != SCALAR && met != 0;
            }
            Operator::Is { negated } => {
                let (unknown, different) = match sort {
                    OPEN => (u8::MAX, 0),
                    UNKNOWN => (OPEN | UNKNOWN | SCALAR, BUILTIN | OTHER),
                    SCALAR => (OPEN | UNKNOWN, BUILTIN | OTHER),
                    // Two spellings can name one native object.
                    BUILTIN => (OPEN | BUILTIN, UNKNOWN | SCALAR | OTHER),
                    // Allocation sites are not identities. Interning and
                    // namespace adoption can make distinct sites alias.
                    _ => (OPEN | OTHER, UNKNOWN | SCALAR | BUILTIN),
                };
                gives[2] = met & unknown != 0;
                gives[usize::from(negated)] = met & different != 0;
            }
            Operator::Arithmetic { .. } => return,
        }
        if sort == SCALAR {
            for &constant in &row.constants[across] {
                if (0..3).all(|at| gives[at] || row.given[at]) {
                    break;
                }
                let pair = if side == 0 {
                    (object, constant)
                } else {
                    (constant, object)
                };
                let known = match operator {
                    Operator::Is { negated } => {
                        self.identical(pair.0, pair.1).map(|same| same != negated)
                    }
                    Operator::Compare { order, .. } => self.ordered(order, pair.0, pair.1),
                    Operator::Arithmetic { .. } => None,
                };
                gives[known.map_or(2, usize::from)] = true;
            }
        }
        // An unknown result is also each known one, in every work order.
        if gives[2] {
            gives = [true; 3];
        }
        let row = &mut self.comparisons[node as usize];
        row.sorts[side] |= sort;
        if sort == SCALAR {
            row.constants[side].push(object);
        }
        let dst = row.dst;
        for (at, gives) in gives.into_iter().enumerate() {
            if gives && !std::mem::replace(&mut self.comparisons[node as usize].given[at], true) {
                let result = if at == 2 {
                    ANY
                } else {
                    self.scalar(Scalar::Bool(at == 1))
                };
                self.add(dst, result);
            }
        }
    }

    /// `is` for two constants, if it is known.
    fn identical(&self, left: u32, right: u32) -> Option<bool> {
        let scalar = |object: u32| self.literal(self.a[object as usize]);
        let (left, right) = (scalar(left), scalar(right));
        if !left.same_literal(right) {
            return Some(false);
        }
        matches!(left, Scalar::None | Scalar::Bool(_)).then_some(true)
    }

    /// The result of a comparison of two constants, if it is known.
    fn ordered(&self, order: CompareOrder, left: u32, right: u32) -> Option<bool> {
        use std::cmp::Ordering;
        let scalar = |object: u32| self.literal(self.a[object as usize]);
        let (left, right) = (scalar(left), scalar(right));
        let compared = || left.py_cmp(right);
        match order {
            CompareOrder::Equal => Some(left.py_eq(right)),
            CompareOrder::NotEqual => Some(!left.py_eq(right)),
            CompareOrder::Less => compared().map(|order| order == Ordering::Less),
            CompareOrder::LessEqual => compared().map(|order| order != Ordering::Greater),
            CompareOrder::Greater => compared().map(|order| order == Ordering::Greater),
            CompareOrder::GreaterEqual => compared().map(|order| order != Ordering::Less),
        }
    }

    /// Bind what `name` found in `class` to `receiver`. The class statement
    /// makes `__new__` a static method and two others class methods.
    pub(super) fn bind(
        &mut self,
        found: u32,
        name: u32,
        receiver: u32,
        class: u32,
        dst: u32,
        from: u32,
    ) -> Given {
        if name == self.words.new {
            return self.edge(found, dst, LOAD);
        }
        let by_class = name == self.words.init_subclass || name == self.words.class_getitem;
        // Only functions in the initial class namespace are automatically
        // class methods. The lookup also contains later ordinary stores.
        if by_class && receiver == NONE {
            self.watch(
                found,
                Constraint::Bind {
                    receiver,
                    class,
                    dst,
                    from,
                },
            );
        }
        let row = Constraint::Bind {
            receiver: if by_class && receiver == NONE {
                class
            } else {
                receiver
            },
            class,
            dst,
            from,
        };
        self.watch(found, row)
    }

    /// What the types of `object` define for `name`, not bound.
    fn raw(&mut self, object: u32, name: u32) -> u32 {
        self.memo(Derived::Raw(object, name), |this, raw| {
            let types = if this.kind[object as usize] == Kind::Class {
                this.classes[this.a[object as usize] as usize].metas
            } else {
                this.classes_of(object)
            };
            this.watch(types, Constraint::Inherit { name, dst: raw });
        })
    }

    fn delete_attribute(&mut self, object: u32, name: u32, from: u32) {
        let kind = self.kind[object as usize];
        if kind == Kind::Class {
            self.uncover(object, name);
        }
        let key = self.name_value(name);
        let rows = self.pass(&[(Pass::Positional, key)]);
        let void = self.void;
        self.slot(object, self.words.delattr, rows, void, from);
        if matches!(kind, Kind::Class | Kind::Instance) {
            let raw = self.raw(object, name);
            let row = Constraint::Descriptor {
                receiver: object,
                src: NONE,
                from,
            };
            self.watch(raw, row);
        }
    }

    fn class_keywords(&mut self, class: u32) -> Run {
        let row = &self.classes[self.a[class as usize] as usize];
        let (module, local) = (row.module as usize, row.local as usize);
        let run = self.modules[module].extent.classes[local].keywords;
        let run = Run {
            start: run.start + self.modules[module].argument,
            ..run
        };
        let metaclass = self.words.metaclass;
        let rows: Vec<Argument> = self.arguments[run.range()]
            .iter()
            .filter(|row| row.0 != Pass::Keyword(metaclass))
            .copied()
            .collect();
        self.pass(&rows)
    }

    pub(super) fn attribute(&mut self, object: u32, name: u32, dst: u32, from: u32) -> Given {
        let kind = self.kind[object as usize];
        let a = self.a[object as usize];
        match kind {
            // An open value can be a frame or a function of any module.
            Kind::Star => {
                self.demand_native(name, NativeDemand::Attribute);
                let given = self.open(dst);
                // An open receiver can select an inherited native descriptor.
                // Keep only provider-confirmed import operands alongside it.
                if let Some(&method) = self.rooted_methods.get(&name) {
                    let bound = self.unique(Kind::Native, method, STAR);
                    self.add(dst, bound);
                }
                // A `__getattr__` that unseen code holds gets the name.
                let key = self.name_value(name);
                self.edge(key, self.held_values, CALL);
                if name == self.words.frame_globals || name == self.words.globals {
                    let names = self.any_frame(true);
                    self.add(dst, names);
                } else if name == self.frame_locals {
                    let names = self.any_frame(false);
                    self.add(dst, names);
                }
                given
            }
            Kind::Module | Kind::Function | Kind::Bound => {
                self.read(object, name, dst);
                if kind == Kind::Function
                    && self.names.text(name) == molt_codegen_abi::NameId::DunderKwdefaults.as_str()
                {
                    self.keyword_defaults(object, dst);
                }
                if kind == Kind::Module {
                    let hook = self.cell(object, self.words.getattr);
                    let key = self.name_value(name);
                    let rows = self.pass(&[(Pass::Positional, key)]);
                    self.call(hook, rows, dst, from);
                }
                let owner = self.native_type(object);
                self.member_result(owner, name, object, MemberUse::Read, dst, from)
            }
            Kind::Native => {
                let is_type = self.natives.is_type(a);
                let owner = if is_type { a } else { self.words.native };
                self.member_result(owner, name, NONE, MemberUse::Read, dst, from)
            }
            Kind::Any
            | Kind::Constant
            | Kind::Text
            | Kind::Container
            | Kind::Space
            | Kind::Names => {
                let owner = self.native_type(object);
                self.member_result(owner, name, object, MemberUse::Read, dst, from)
            }
            Kind::Finder => {
                let owner = self.words.function;
                self.member_result(owner, name, NONE, MemberUse::Read, dst, from)
            }
            Kind::Super => {
                let receivers = self.b[object as usize];
                let above = self.cell_class.get(&a).copied().unwrap_or(NONE);
                let row = Constraint::Super {
                    above,
                    name,
                    dst,
                    from,
                };
                let given = self.watch(receivers, row);
                // `__self__`, `__thisclass__` and `__self_class__`.
                let owner = self.words.super_;
                if !matches!(self.natives.get(owner, name), Some(NativeRead::Method(_))) {
                    self.member_result(owner, name, object, MemberUse::Read, dst, from);
                }
                given
            }
            Kind::Class => {
                let found = self.lookup(object, name);
                self.bind(found, name, NONE, object, dst, from);
                let meta = self.special(object, name);
                self.edge(meta, dst, LOAD);
                self.missing(object, name, dst, from)
            }
            Kind::Instance => {
                self.read(object, name, dst);
                let found = self.special(object, name);
                self.edge(found, dst, LOAD);
                self.missing(object, name, dst, from)
            }
        }
    }

    /// The hooks that can answer an attribute read of a class or instance.
    pub(super) fn missing(&mut self, object: u32, name: u32, dst: u32, from: u32) -> Given {
        let key = self.name_value(name);
        let rows = self.pass(&[(Pass::Positional, key)]);
        let own = self.special(object, self.words.getattr);
        self.call(own, rows, dst, from);
        let every = self.special(object, self.words.getattribute);
        self.call(every, rows, dst, from)
    }

    /// Exact builtin scalars with an empty spec have no Python callback.
    /// This proof comes from the scalar, never from a missing catalog row.
    /// Preserve registered runtime providers even if the result widens.
    fn scalar_format_protocol(
        &mut self,
        object: u32,
        conversion: ConversionFlag,
        usage: FormatUse,
    ) -> bool {
        let owner = self.native_type(object);
        let converted = match conversion {
            ConversionFlag::None => owner,
            _ => self.words.string,
        };
        let mut pure = true;
        let repr = matches!(conversion, ConversionFlag::Repr | ConversionFlag::Ascii);
        for (ty, name, required) in [
            (converted, self.words.format, true),
            (owner, self.words.str_, !repr),
            (owner, self.words.repr, repr || owner != self.words.string),
        ] {
            if !required {
                continue;
            }
            if let Some(read) = self.natives.get(ty, name) {
                // The original body owns protocol execution. Callers
                // require the same decision on whether the value is exact.
                let FormatUse::Body(from) = usage else {
                    pure &= matches!(read, NativeRead::Method(_));
                    continue;
                };
                let native = self.member_name(read, name);
                match read {
                    NativeRead::Method(_) => self.reach(native),
                    NativeRead::Descriptor(_) => {
                        // A converted string can have a different type from
                        // the operand. Run the descriptor with that uncertainty.
                        let receiver = if ty == owner { object } else { ANY };
                        self.native(native, receiver, Run::default(), self.void, from);
                        pure = false;
                    }
                }
            }
        }
        pure
    }

    /// A conversion may return a str subclass with its own __format__.
    /// Follow that result, keeping the requesting field as the effect site.
    fn format_effects(&mut self, object: u32, conversion: ConversionFlag, from: u32, field: u32) {
        let dst = if conversion == ConversionFlag::None {
            let spec = self.pass(&[(Pass::Positional, self.unknown)]);
            self.slot(object, self.words.format, spec, self.void, from);
            self.void
        } else {
            let (converted, new) = self.derive(Derived::Converted(field));
            if new {
                self.watch(
                    converted,
                    Constraint::Format {
                        fragments: None,
                        conversion: ConversionFlag::None,
                        dst: self.void,
                        usage: FormatUse::Body(from),
                    },
                );
            }
            converted
        };
        // Default formatting can delegate to str and object.__str__ to repr.
        if matches!(conversion, ConversionFlag::None | ConversionFlag::Str) {
            self.slot(object, self.words.str_, Run::default(), dst, from);
        }
        self.slot(object, self.words.repr, Run::default(), dst, from);
    }

    fn format_field(
        &mut self,
        object: u32,
        fragments: Option<spellings::Affixes>,
        conversion: ConversionFlag,
        usage: FormatUse,
        dst: u32,
    ) -> Option<Given> {
        use crate::facts::text::formatted_text;
        use std::borrow::Cow;
        let at = object as usize;
        let scalar = self.a[at];
        let Some(affixes) = fragments.filter(|_| match self.kind[at] {
            Kind::Text => true,
            Kind::Constant => matches!(
                self.literal(scalar),
                Scalar::Str(_) | Scalar::Int(_) | Scalar::Bool(_) | Scalar::None
            ),
            _ => false,
        }) else {
            if let FormatUse::Body(from) = usage {
                self.format_effects(object, conversion, from, dst);
            }
            return None;
        };
        if !self.scalar_format_protocol(object, conversion, usage) {
            return None;
        }
        let identity = affixes.is_empty(self);
        if self.kind[at] == Kind::Text || self.b[at] == ScalarOrigin::Terminal as u32 {
            return (identity && matches!(conversion, ConversionFlag::None | ConversionFlag::Str))
                .then(|| self.add(dst, object));
        }
        let part = formatted_text(self.literal(scalar), conversion, &mut |_| true)?;
        if identity && matches!(part, Cow::Borrowed(_)) {
            return Some(self.add(dst, object));
        }
        if !affixes.admits(self, &part) {
            return None;
        }
        let fragment = match part {
            Cow::Borrowed(_) => self.first_constant(scalar),
            Cow::Owned(text) => self.intern(Scalar::Str(text), ScalarOrigin::Terminal),
        };
        Some(self.group_text(dst, affixes, fragment))
    }

    pub(super) fn name_value(&mut self, name: u32) -> u32 {
        let index = name as usize;
        if let Some(&value) = self.reflected.get(index)
            && value != NONE
        {
            return value;
        }
        let text = self.names.text(name).to_owned();
        // A reflected key can be the output of a previous transformation.
        // Passing through Names must never renew its source capability.
        let scalar = self.terminal_text(text.into());
        let value = self.only(scalar);
        if index >= self.reflected.len() {
            self.reflected.resize(self.names.slots(), NONE);
        }
        self.reflected[index] = value;
        self.scalar_names[self.a[scalar as usize] as usize] = name;
        value
    }

    fn set_attribute(&mut self, object: u32, name: u32, src: u32, from: u32) {
        let void = self.void;
        let kind = self.kind[object as usize];
        match kind {
            Kind::Star => {
                // A `__setattr__` that unseen code holds gets the name too.
                let key = self.name_value(name);
                let rows = self.pass(&[(Pass::Positional, key), (Pass::Positional, src)]);
                self.open_operation(OpenOperation::Operator, NONE, rows, void);
                if name == self.class_name || name == self.words.bases {
                    let row = Constraint::SetAttribute { name, src, from };
                    self.watch(self.held_values, row);
                } else {
                    self.store(name, src);
                }
            }
            Kind::Module | Kind::Function | Kind::Bound | Kind::Class | Kind::Instance => {
                if kind == Kind::Function {
                    self.signature_store(object, name, src);
                }
                if name == self.dict_name {
                    self.watch(src, Constraint::Adopt { object });
                    return;
                }
                if name == self.class_name {
                    let types = if kind == Kind::Class {
                        self.classes[self.a[object as usize] as usize].metas
                    } else {
                        self.classes_of(object)
                    };
                    self.edge(src, types, STORE);
                    return;
                }
                if name == self.words.bases && kind == Kind::Class {
                    self.rebased.insert(object);
                    self.reorder(object);
                    let bases = self.classes[self.a[object as usize] as usize].bases;
                    self.watch(src, Constraint::Iterate { dst: bases, from });
                    return;
                }
                self.write(object, name, src);
                let key = self.name_value(name);
                let rows = self.pass(&[(Pass::Positional, key), (Pass::Positional, src)]);
                self.slot(object, self.words.setattr, rows, void, from);
                if matches!(kind, Kind::Class | Kind::Instance) {
                    let raw = self.raw(object, name);
                    let row = Constraint::Descriptor {
                        receiver: object,
                        src,
                        from,
                    };
                    self.watch(raw, row);
                } else {
                    self.store_native(object, name, src, from);
                }
            }
            _ => self.store_native(object, name, src, from),
        }
    }
}
