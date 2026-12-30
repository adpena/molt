//! Unknown effects travel back through the watchers that requested an
//! operation. Sharing a watcher must neither forget its other requesters
//! nor repeat a transfer for every value of every requester.
use super::image::{ImportCause, NameId};
use super::{CALL, STAR};
use super::{COPY, Constraint, FormatUse, IntMap, Kind, NONE, Op, Run, Solver};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum NativeEffects {
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Origin {
    Watch(u32),
    /// A computation that all requests for one value share.
    Shared(u32),
    Dispatch(u32),
}

/// A statement or the environment can receive effects, but only a
/// computation can have readers of its own.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reader {
    Source(u32, u32),
    Computation(Origin),
    Environment,
}

enum Work {
    Hold(u32, u32),
    Propagate(Origin),
}

/// One bit per possible cause. Joins add information. An open dispatch
/// can call native code without a summary and does not erase a known
/// target, anchor, or export problem at the same operation.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Causes(u8);

impl Causes {
    fn bit(cause: ImportCause) -> u8 {
        1 << cause as u8
    }
    fn of(cause: ImportCause) -> Self {
        let mut bits = Self::bit(cause);
        if cause == ImportCause::Open {
            bits |= Self::bit(ImportCause::Native);
        }
        Self(bits)
    }
    fn members(self) -> impl Iterator<Item = ImportCause> {
        let mut bits = self.0;
        std::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let next = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            Some(ImportCause::ALL[next])
        })
    }
}

/// Most computations have just one reader. Keep it beside the cause
/// masks and only allocate links when the list grows beyond one.
#[derive(Clone, Copy, Default)]
enum Readers {
    #[default]
    Empty,
    One(Reader),
    Many(u32),
}

impl Readers {
    /// A one-based link preserves zero as the end of the list.
    fn prepend(links: &mut Vec<(Reader, u32)>, reader: Reader, next: u32) -> u32 {
        links.push((reader, next));
        u32::try_from(links.len()).expect("effect link index overflow")
    }

    /// Repeated dispatches often make the same request consecutively.
    /// Other repeats are harmless because joins queue only new causes.
    fn subscribe(&mut self, reader: Reader, links: &mut Vec<(Reader, u32)>) -> bool {
        let next = match *self {
            Self::Empty => {
                *self = Self::One(reader);
                return true;
            }
            Self::One(old) if old == reader => return false,
            Self::One(old) => Self::prepend(links, old, 0),
            Self::Many(first) if links[(first - 1) as usize].0 == reader => return false,
            Self::Many(first) => first,
        };
        *self = Self::Many(Self::prepend(links, reader, next));
        true
    }
}

/// An effect propagates at most once per bit, even through a cycle.
#[derive(Default)]
struct Notice {
    known: Causes,
    pending: Causes,
    readers: Readers,
}

#[derive(Default)]
struct Notices {
    watch: Vec<Notice>,
    dispatch: Vec<Notice>,
    // Only a sparse subset of solver values own shared computations.
    shared: IntMap<u32, Notice>,
}

#[derive(Default)]
pub(super) struct Effects {
    source: Vec<Vec<Causes>>,
    environment: Causes,
    notices: Notices,
    links: Vec<(Reader, u32)>,
    pending: Vec<Work>,
}

fn slot<T: Default>(column: &mut Vec<T>, id: u32) -> &mut T {
    let at = id as usize;
    if column.len() <= at {
        column.resize_with(at + 1, T::default);
    }
    &mut column[at]
}

impl Notices {
    fn get(&mut self, origin: Origin) -> &mut Notice {
        match origin {
            Origin::Watch(id) => slot(&mut self.watch, id),
            Origin::Shared(id) => self.shared.entry(id).or_default(),
            Origin::Dispatch(id) => slot(&mut self.dispatch, id),
        }
    }
}

impl Effects {
    pub(super) fn bytes(&self) -> usize {
        self.source.capacity() * size_of::<Vec<Causes>>()
            + self
                .source
                .iter()
                .map(|row| row.capacity() * size_of::<Causes>())
                .sum::<usize>()
            + (self.notices.watch.capacity() + self.notices.dispatch.capacity())
                * size_of::<Notice>()
            + self.notices.shared.capacity() * (size_of::<(u32, Notice)>() + 1)
            + self.links.capacity() * size_of::<(Reader, u32)>()
            + self.pending.capacity() * size_of::<Work>()
    }

    fn raise(&mut self, reader: Reader, cause: ImportCause) {
        self.join(reader, Causes::of(cause));
    }

    fn join(&mut self, reader: Reader, causes: Causes) {
        debug_assert_ne!(causes.0, 0);
        match reader {
            Reader::Source(module, at) => {
                // A source holds its operands on the first cause. Its mask
                // stays nonempty even after that work leaves the queue.
                let known = slot(slot(&mut self.source, module), at);
                if known.0 == 0 {
                    self.pending.push(Work::Hold(module, at));
                }
                known.0 |= causes.0;
            }
            Reader::Environment => self.environment.0 |= causes.0,
            Reader::Computation(origin) => {
                let row = self.notices.get(origin);
                let delta = causes.0 & !row.known.0;
                if delta == 0 {
                    return;
                }
                let queue = row.pending.0 == 0;
                row.known.0 |= delta;
                row.pending.0 |= delta;
                if queue {
                    self.pending.push(Work::Propagate(origin));
                }
            }
        }
    }

    fn subscribe(&mut self, on: Origin, reader: Reader) {
        if reader == Reader::Computation(on) {
            return;
        }
        let notice = self.notices.get(on);
        if notice.readers.subscribe(reader, &mut self.links) && notice.known.0 != 0 {
            let known = notice.known;
            self.join(reader, known);
        }
    }

    fn next_hold(&mut self) -> Option<(u32, u32)> {
        while let Some(work) = self.pending.pop() {
            match work {
                Work::Hold(module, at) => return Some((module, at)),
                Work::Propagate(origin) => {
                    let notice = self.notices.get(origin);
                    let causes = std::mem::take(&mut notice.pending);
                    let readers = notice.readers;
                    match readers {
                        Readers::Empty => {}
                        Readers::One(reader) => self.join(reader, causes),
                        Readers::Many(mut link) => {
                            while link != 0 {
                                let (reader, next) = self.links[(link - 1) as usize];
                                self.join(reader, causes);
                                link = next;
                            }
                        }
                    }
                }
            }
        }
        None
    }
    pub(super) fn sites(&self) -> impl Iterator<Item = (Option<(u32, u32)>, ImportCause)> + '_ {
        self.sites_in(0..self.source.len() as u32)
    }

    /// Walk modules in the caller's order. The environment precedes every
    /// site, and each module's operations already have increasing indices.
    pub(super) fn sites_in(
        &self,
        order: impl Iterator<Item = u32>,
    ) -> impl Iterator<Item = (Option<(u32, u32)>, ImportCause)> {
        let sources = order.flat_map(|module| {
            let rows = self
                .source
                .get(module as usize)
                .map_or(&[][..], Vec::as_slice);
            rows.iter()
                .copied()
                .enumerate()
                .filter(|(_, causes)| causes.0 != 0)
                .map(move |(at, causes)| (Some((module, at as u32)), causes))
        });
        std::iter::once((None, self.environment))
            .chain(sources)
            .flat_map(|(site, causes)| causes.members().map(move |cause| (site, cause)))
    }
}

impl Solver<'_> {
    /// Missing native facts must not become a proof of purity.
    fn effect_of(&self, _native: NameId) -> NativeEffects {
        NativeEffects::All
    }

    pub(super) fn apply_native_effect(
        &mut self,
        native: u32,
        receiver: u32,
        arguments: Run,
        dst: u32,
        _from: u32,
    ) {
        match self.effect_of(NameId(native)) {
            NativeEffects::All => self.all_effects(native, receiver, arguments, dst),
        }
    }

    fn all_effects(&mut self, native: u32, receiver: u32, arguments: Run, dst: u32) {
        self.unlistable(ImportCause::Native);
        self.report.unmodelled.insert(native);
        self.add(dst, STAR);
        if receiver != NONE {
            self.give(receiver);
        }
        let held = self.held_values;
        for at in arguments.range() {
            let value = self.arguments[at].1;
            self.edge(value, held, CALL);
        }
        if !std::mem::replace(&mut self.state_held, true) {
            // A heap walker can see objects that survive solely through
            // a closure, a suspended frame or a function's private state.
            let prior = self.sets.drain(self.allocated);
            self.join(self.held_values, &prior);
            let registry = self.registry;
            self.give(registry);
            let locals = self.any_frame(false);
            self.give(locals);
        }
    }

    fn effect_origin(&self) -> Reader {
        if let Some(origin) = self.origin {
            Reader::Computation(origin)
        } else if self.site != NONE && self.now != NONE {
            Reader::Source(self.region_module[self.now as usize], self.site)
        } else {
            Reader::Environment
        }
    }
    /// The enclosing transfer restores the previous scope on return.
    pub(super) fn request_dispatch(&mut self, id: u32) {
        let origin = Origin::Dispatch(id);
        self.depend(origin);
        self.origin = Some(origin);
    }

    pub(super) fn requester(&mut self, id: u32) {
        self.depend(Origin::Watch(id));
    }

    /// The work that runs now uses the shared computation of `value`.
    pub(super) fn request(&mut self, value: u32) {
        self.depend(Origin::Shared(value));
    }

    /// Run the shared computation of `value`, or more of it.
    pub(super) fn shared(&mut self, value: u32, body: impl FnOnce(&mut Self)) {
        self.request(value);
        self.resume_shared(value, body);
    }

    /// A later producer can supply an earlier request without becoming
    /// a consumer of that request's effects.
    pub(super) fn resume_shared(&mut self, value: u32, body: impl FnOnce(&mut Self)) {
        let outer = self.origin.replace(Origin::Shared(value));
        body(self);
        self.origin = outer;
    }

    /// Run the work of the statement `at`, whatever asked for it.
    pub(super) fn statement(&mut self, module: u32, at: u32, body: impl FnOnce(&mut Self)) {
        let outer = self.origin.take();
        let site = std::mem::replace(&mut self.site, at);
        debug_assert_eq!(self.region_module[self.now as usize], module);
        body(self);
        self.origin = outer;
        self.site = site;
    }

    fn depend(&mut self, on: Origin) {
        self.effects.subscribe(on, self.effect_origin());
    }

    pub(super) fn unlistable(&mut self, cause: ImportCause) {
        self.effects.raise(self.effect_origin(), cause);
    }
    pub(super) fn unlistable_statement(&mut self, module: u32, at: u32, cause: ImportCause) {
        self.effects.raise(Reader::Source(module, at), cause);
    }
    pub(super) fn propagate_effect(&mut self) -> bool {
        let Some((module, at)) = self.effects.next_hold() else {
            return false;
        };
        self.hold_operands(module, at);
        true
    }
    // An open value can stand for any callable, including a native with
    // no summary. No set of signatures observed so far bounds its effects.
    pub(super) fn transfer(&mut self, constraint: Constraint, object: u32) {
        // The original field is the unique requester of protocol effects.
        if matches!(
            constraint,
            Constraint::Format {
                usage: FormatUse::Projection,
                ..
            }
        ) {
            return;
        }
        match self.kind[object as usize] {
            Kind::Star => match constraint {
                // The sink only retains values. It executes no operation on STAR.
                Constraint::Hold
                | Constraint::ExportSequence { .. }
                | Constraint::PackagePath { .. }
                | Constraint::PackageContext { .. }
                | Constraint::PackageParent { .. }
                | Constraint::ImportPack(..)
                | Constraint::ImportSpread(_)
                | Constraint::ImportArgument { .. } => (),
                Constraint::Relative { .. }
                | Constraint::Level { .. }
                | Constraint::ImportName { .. }
                | Constraint::FromList { .. } => (),
                Constraint::Exported { .. }
                | Constraint::Submodules { .. }
                | Constraint::ImportStar { .. } => self.unlistable(ImportCause::Export),
                Constraint::Member { .. }
                | Constraint::Attribute { .. }
                | Constraint::SetAttribute { .. }
                | Constraint::DeleteAttribute { .. }
                | Constraint::Item { .. }
                | Constraint::SetItem { .. }
                | Constraint::Key { .. }
                | Constraint::Contents { .. }
                | Constraint::Keyword { .. }
                | Constraint::First { .. }
                | Constraint::Resume { .. }
                | Constraint::Unpack { .. }
                | Constraint::Iterate { .. }
                | Constraint::Spread { .. }
                | Constraint::Next { .. }
                | Constraint::Format { .. }
                | Constraint::Slot { .. }
                | Constraint::Initializer { .. }
                | Constraint::Rebind(_)
                | Constraint::Defaults { .. }
                | Constraint::Call { .. }
                | Constraint::Test { .. }
                | Constraint::Left { .. }
                | Constraint::Reflected { .. }
                | Constraint::Truth { .. }
                | Constraint::Await { .. }
                | Constraint::DeleteItem { .. }
                | Constraint::DeleteKey { .. }
                | Constraint::Slice { .. }
                | Constraint::Super { .. }
                | Constraint::SuperOf { .. }
                | Constraint::InheritAfter { .. }
                | Constraint::Below { .. }
                | Constraint::Accept { .. }
                | Constraint::Order { .. }
                | Constraint::InheritAll { .. }
                | Constraint::Adopt { .. }
                | Constraint::Descriptor { .. }
                | Constraint::Bind { .. }
                | Constraint::Inherit { .. }
                | Constraint::Meta { .. }
                | Constraint::Base { .. }
                | Constraint::Construct { .. }
                | Constraint::Named { .. }
                | Constraint::Ordered { .. }
                | Constraint::Find { .. }
                | Constraint::Reached { .. }
                | Constraint::Evaluated { .. } => self.unlistable(ImportCause::Open),
            },
            // Concrete dispatch still visits native() for its effect row.
            Kind::Native
            | Kind::Finder
            | Kind::Function
            | Kind::Bound
            | Kind::Class
            | Kind::Instance
            | Kind::Container
            | Kind::Space
            | Kind::Module
            | Kind::Names
            | Kind::Super
            | Kind::Constant
            | Kind::Text
            | Kind::Any => (),
        }
    }
    fn hold_operands(&mut self, module: u32, at: u32) {
        let row = &self.modules[module as usize];
        let (v, o, p) = (row.value, row.object + 1, row.argument);
        let op = row.extent.ops[at as usize];
        let held = self.held_values;
        let mut keep = |value| self.edge(v + value, held, COPY);
        let arguments = match op {
            Op::Item { object, key, .. } | Op::DeleteItem { object, key } => {
                keep(object);
                keep(key);
                None
            }
            Op::SetItem { object, key, src } => {
                keep(object);
                keep(key);
                keep(src);
                None
            }
            Op::SetAttribute { object, src, .. } => {
                keep(object);
                keep(src);
                None
            }
            Op::Attribute { object, .. } | Op::DeleteAttribute { object, .. } => {
                keep(object);
                None
            }
            Op::Slot {
                object, arguments, ..
            } => {
                keep(object);
                Some(arguments)
            }
            Op::Call {
                callee, arguments, ..
            } => {
                keep(callee);
                Some(arguments)
            }
            Op::Runtime { arguments, .. } | Op::Unmodelled { arguments, .. } => Some(arguments),
            Op::Binary { left, right, .. } => {
                keep(left);
                keep(right);
                None
            }
            Op::Test { src, .. }
            | Op::Raise { src }
            | Op::Format { src, .. }
            | Op::Copy { src, .. }
            | Op::Contents { src, .. }
            | Op::Iterate { src, .. }
            | Op::Await { src, .. }
            | Op::SetGlobal { src, .. } => {
                keep(src);
                None
            }
            Op::Unpack { src, plan } => {
                keep(src);
                if let Some(star) = plan.star {
                    keep(plan.outputs.start + star.position);
                }
                None
            }
            Op::SetClassName { class, src, .. } => {
                keep(src);
                self.give(o + class);
                None
            }
            Op::ClassName { class, .. } => {
                self.give(o + class);
                None
            }
            Op::Object { object, .. } => {
                self.give(o + object);
                None
            }
            Op::Import { .. }
            | Op::ImportFrom { .. }
            | Op::ImportLazy { .. }
            | Op::ImportStar { .. }
            | Op::Constant { .. }
            | Op::Global { .. }
            | Op::Any { .. }
            | Op::Open { .. }
            | Op::Caught { .. } => None,
        };
        if let Some(Run { start, length }) = arguments {
            for index in (Run {
                start: p + start,
                length,
            })
            .range()
            {
                self.edge(self.arguments[index].1, held, COPY);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_sparse_computation_promotes_once_and_preserves_reader_order() {
        let mut effects = Effects::default();
        let on = Origin::Shared(65535);
        let computation = Reader::Computation(on);
        effects.subscribe(on, computation);
        for id in 0..3 {
            let reader = Reader::Source(0, id);
            effects.subscribe(on, reader);
            effects.subscribe(on, reader);
            assert_eq!(effects.links.len(), [0, 2, 3][id as usize]);
        }
        assert_eq!(effects.notices.shared.len(), 1);
        // Propagation visits the newest reader first. The work stack
        // reverses that order a second time when yielding the holds.
        effects.raise(computation, ImportCause::Target);
        for id in 0..3 {
            assert_eq!(effects.next_hold(), Some((0, id)));
        }
        effects.raise(computation, ImportCause::Export);
        assert_eq!(effects.next_hold(), None);
        let expected = (0..3).flat_map(|id| {
            [ImportCause::Export, ImportCause::Target].map(|cause| (Some((0, id)), cause))
        });
        assert_eq!(
            effects.sites().collect::<Vec<_>>(),
            expected.collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_late_reader_in_a_cycle_gets_each_cause_and_holds_operands_once() {
        use ImportCause::{Anchor, Export, Native, Open, Target};
        assert_eq!(size_of::<Causes>(), 1);
        for (bit, cause) in ImportCause::ALL.into_iter().enumerate() {
            assert_eq!(bit, cause as usize);
        }
        let mut effects = Effects::default();
        let (watch, shared, site) = (Origin::Watch(2), Origin::Shared(4), Reader::Source(8, 16));
        effects.subscribe(watch, Reader::Computation(shared));
        effects.subscribe(shared, Reader::Computation(watch));
        effects.raise(Reader::Computation(watch), Target);
        effects.subscribe(watch, Reader::Environment);
        effects.raise(Reader::Computation(watch), Open);
        assert_eq!(effects.next_hold(), None);
        effects.subscribe(shared, site);
        effects.subscribe(shared, site);
        effects.raise(site, Export);
        effects.raise(Reader::Source(2, 9), Target);
        assert_eq!(effects.next_hold(), Some((2, 9)));
        assert_eq!(effects.next_hold(), Some((8, 16)));
        effects.raise(Reader::Computation(shared), Anchor);
        assert_eq!(effects.next_hold(), None);
        // Only the subscription can deliver the late Anchor to (8, 16).
        effects.raise(Reader::Source(2, 9), Anchor);
        assert!(effects.pending.is_empty());
        assert_eq!(
            effects.sites().collect::<Vec<_>>(),
            [
                (None, Open),
                (None, Native),
                (None, Target),
                (None, Anchor),
                (Some((2, 9)), Target),
                (Some((2, 9)), Anchor),
                (Some((8, 16)), Open),
                (Some((8, 16)), Native),
                (Some((8, 16)), Export),
                (Some((8, 16)), Target),
                (Some((8, 16)), Anchor),
            ]
        );
    }
}
