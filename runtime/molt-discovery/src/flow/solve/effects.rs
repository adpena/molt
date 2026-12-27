//! Unknown effects travel back through the watchers that requested an
//! operation. Sharing a watcher must neither forget its other requesters
//! nor repeat a transfer for every value of every requester.
use super::image::{ImportCause, NameId};
use super::{CALL, STAR};
use super::{COPY, Constraint, Kind, NONE, Op, Run, Solver};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum NativeEffects {
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Origin {
    Source(u32, u32),
    Watch(u32),
    /// A computation that all requests for one value share.
    Shared(u32),
    Dispatch(u32),
    Environment,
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
        ImportCause::ALL
            .into_iter()
            .filter(move |&c| self.0 & Self::bit(c) != 0)
    }
}

/// Sources and intermediate results already have dense, solve-local IDs.
/// Store their effect masks beside a one-based link to their first reader.
/// An effect propagates at most once per bit, even through a cycle.
#[derive(Default)]
struct Notice {
    known: Causes,
    pending: Causes,
    held: bool,
    first: u32,
}

#[derive(Default)]
pub(super) struct Effects {
    source: Vec<Vec<Notice>>,
    environment: Notice,
    watch: Vec<Notice>,
    shared: Vec<Notice>,
    dispatch: Vec<Notice>,
    links: Vec<(Origin, u32)>,
    pending: Vec<Origin>,
}

fn slot<T: Default>(column: &mut Vec<T>, id: u32) -> &mut T {
    let at = id as usize;
    if column.len() <= at {
        column.resize_with(at + 1, T::default);
    }
    &mut column[at]
}

impl Effects {
    fn notice(&mut self, origin: Origin) -> &mut Notice {
        match origin {
            Origin::Source(module, at) => slot(slot(&mut self.source, module), at),
            Origin::Watch(id) => slot(&mut self.watch, id),
            Origin::Shared(id) => slot(&mut self.shared, id),
            Origin::Dispatch(id) => slot(&mut self.dispatch, id),
            Origin::Environment => &mut self.environment,
        }
    }

    fn raise(&mut self, origin: Origin, cause: ImportCause) {
        self.join(origin, Causes::of(cause));
    }
    fn join(&mut self, origin: Origin, causes: Causes) {
        let row = self.notice(origin);
        let delta = causes.0 & !row.known.0;
        if delta == 0 {
            return;
        }
        let queue = row.pending.0 == 0;
        row.known.0 |= delta;
        row.pending.0 |= delta;
        if queue {
            self.pending.push(origin);
        }
    }

    fn subscribe(&mut self, on: Origin, reader: Origin) {
        if on == reader {
            return;
        }
        let notice = self.notice(on);
        let (first, known) = (notice.first, notice.known);
        // Repeated dispatches often make the same request consecutively.
        // Other repeats are harmless: join queues only a new cause.
        if first != 0 && self.links[(first - 1) as usize].0 == reader {
            return;
        }
        self.links.push((reader, first));
        self.notice(on).first =
            u32::try_from(self.links.len()).expect("effect link index overflow");
        if known.0 != 0 {
            self.join(reader, known);
        }
    }
    fn next_hold(&mut self) -> Option<(u32, u32)> {
        while let Some(origin) = self.pending.pop() {
            let notice = self.notice(origin);
            let causes = std::mem::take(&mut notice.pending);
            match origin {
                Origin::Source(module, at) => {
                    if !std::mem::replace(&mut notice.held, true) {
                        return Some((module, at));
                    }
                }
                Origin::Watch(_) | Origin::Shared(_) | Origin::Dispatch(_) => {
                    let mut link = notice.first;
                    while link != 0 {
                        let (reader, next) = self.links[(link - 1) as usize];
                        self.join(reader, causes);
                        link = next;
                    }
                }
                Origin::Environment => {}
            }
        }
        None
    }
    pub(super) fn sites(&self) -> impl Iterator<Item = (Option<(u32, u32)>, ImportCause)> + '_ {
        let sources = self.source.iter().enumerate().flat_map(|(module, rows)| {
            rows.iter()
                .enumerate()
                .filter(|(_, notice)| notice.known.0 != 0)
                .map(move |(at, notice)| (Some((module as u32, at as u32)), notice.known))
        });
        sources
            .chain(std::iter::once((None, self.environment.known)))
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

    fn effect_origin(&self) -> Origin {
        if let Some(origin) = self.sharing {
            origin
        } else if self.applying.1 != NONE {
            Origin::Watch(self.applying.1)
        } else if self.site != NONE && self.now != NONE {
            Origin::Source(self.region_module[self.now as usize], self.site)
        } else {
            Origin::Environment
        }
    }
    /// The enclosing transfer restores the previous scope on return.
    pub(super) fn request_dispatch(&mut self, id: u32) {
        let origin = Origin::Dispatch(id);
        self.depend(origin);
        self.sharing = Some(origin);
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
        let outer = self.sharing.replace(Origin::Shared(value));
        body(self);
        self.sharing = outer;
    }

    /// Run the work of the statement `at`, whatever asked for it.
    pub(super) fn statement(&mut self, module: u32, at: u32, body: impl FnOnce(&mut Self)) {
        let applying = std::mem::replace(&mut self.applying, (NONE, NONE, NONE));
        let sharing = self.sharing.take();
        let site = std::mem::replace(&mut self.site, at);
        debug_assert_eq!(self.region_module[self.now as usize], module);
        body(self);
        self.applying = applying;
        self.sharing = sharing;
        self.site = site;
    }

    fn depend(&mut self, on: Origin) {
        self.effects.subscribe(on, self.effect_origin());
    }

    pub(super) fn unlistable(&mut self, cause: ImportCause) {
        self.effects.raise(self.effect_origin(), cause);
    }
    pub(super) fn unlistable_statement(&mut self, module: u32, at: u32, cause: ImportCause) {
        self.effects.raise(Origin::Source(module, at), cause);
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
    pub(super) fn transfer(&mut self, id: u32, object: u32) {
        match self.kind[object as usize] {
            Kind::Star => match self.constraints[id as usize] {
                // The sink only retains values. It executes no operation on STAR.
                Constraint::Hold
                | Constraint::ExportSequence { .. }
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
                | Constraint::Iterate { .. }
                | Constraint::Next { .. }
                | Constraint::Slot { .. }
                | Constraint::Initializer { .. }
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
            Op::Unmodelled { arguments, .. } => Some(arguments),
            Op::Binary { left, right, .. } => {
                keep(left);
                keep(right);
                None
            }
            Op::Test { src, .. }
            | Op::Raise { src }
            | Op::Copy { src, .. }
            | Op::Contents { src, .. }
            | Op::Iterate { src, .. }
            | Op::Await { src, .. }
            | Op::SetGlobal { src, .. } => {
                keep(src);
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
    fn a_late_reader_in_a_cycle_gets_each_cause_and_holds_operands_once() {
        use ImportCause::{Anchor, Native, Open, Target};
        let mut effects = Effects::default();
        let (watch, shared, site) = (Origin::Watch(2), Origin::Shared(4), Origin::Source(8, 16));
        effects.subscribe(watch, shared);
        effects.subscribe(shared, watch);
        effects.raise(watch, Target);
        effects.raise(watch, Open);
        assert_eq!(effects.next_hold(), None);
        effects.subscribe(shared, site);
        effects.subscribe(shared, site);
        assert_eq!(effects.next_hold(), Some((8, 16)));
        effects.raise(shared, Anchor);
        assert_eq!(effects.next_hold(), None);
        let mut causes: Vec<_> = effects
            .sites()
            .map(|(at, cause)| {
                assert_eq!(at, Some((8, 16)));
                cause
            })
            .collect();
        causes.sort_unstable();
        assert_eq!(causes, [Open, Native, Target, Anchor]);
    }
}
