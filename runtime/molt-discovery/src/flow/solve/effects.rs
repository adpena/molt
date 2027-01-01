//! Unknown effects travel back through the watchers that requested an
//! operation. Sharing a watcher must neither forget its other requesters
//! nor repeat a transfer for every value of every requester.
use super::image::{ImportCause, NameId};
use super::watchers::Column;
use super::{
    Access, COPY, Constraint, FormatUse, IntMap, IntSet, Kind, Known, NONE, Op, Run, Solver, Use,
};
use super::{CALL, ExposureCause, STAR};
use crate::flow::room::{Table, room};
use std::time::{Duration, Instant};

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
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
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

/// Computations have one full-width ID. Only a source needs two
/// coordinates. Keep those pairs out of every notice and list entry.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Destination {
    Watch,
    Shared,
    Dispatch,
    Environment,
    Source,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Readers {
    #[default]
    Empty,
    One(Destination),
    Many,
}

/// Known causes and the reader kind share a byte. Joining a cause
/// touches only this column. Its reader address retains all 32 bits.
#[derive(Clone, Copy, Default)]
struct Notice {
    route_and_known: u8,
    pending: Causes,
}

impl Notice {
    const MASK: u8 = (1 << Delivery::BITS) - 1;

    fn known(self) -> Causes {
        Causes(self.route_and_known & Self::MASK)
    }

    fn readers(self) -> Readers {
        match self.route_and_known >> Delivery::BITS {
            0 => Readers::Empty,
            1 => Readers::Many,
            d => Readers::One(Delivery::DESTINATIONS[(d - 2) as usize]),
        }
    }

    fn route(&mut self, readers: Readers) {
        const {
            assert!(Delivery::DESTINATIONS.len() + 2 <= 1 << (8 - Delivery::BITS));
        }
        let kind = match readers {
            Readers::Empty => 0,
            Readers::Many => 1,
            Readers::One(d) => 2 + d as u8,
        };
        self.route_and_known = (kind << Delivery::BITS) | self.known().0;
    }

    /// Return true exactly when this origin needs a new queue entry.
    fn join(&mut self, causes: Causes) -> bool {
        debug_assert_eq!(causes.0 & !Self::MASK, 0);
        let delta = causes.0 & !self.known().0;
        if delta == 0 {
            return false;
        }
        let queue = self.pending.0 == 0;
        self.route_and_known |= delta;
        self.pending.0 |= delta;
        queue
    }
}

const NOTICES: usize = 1024;

struct NoticeBlock {
    state: [Notice; NOTICES],
    address: [u32; NOTICES],
}

/// Only allocate a block once an origin in it observes an effect or
/// gains a reader. Watch and dispatch IDs occupy independent spaces.
#[derive(Default)]
struct NoticeColumn {
    blocks: Vec<Option<Box<NoticeBlock>>>,
}

impl NoticeColumn {
    fn get(&mut self, id: u32) -> (&mut Notice, &mut u32) {
        let page = slot(&mut self.blocks, id / (NOTICES as u32)).get_or_insert_with(|| {
            Box::new(NoticeBlock {
                state: [Notice::default(); NOTICES],
                address: [0; NOTICES],
            })
        });
        let offset = id as usize % NOTICES;
        (&mut page.state[offset], &mut page.address[offset])
    }

    fn bytes(&self) -> usize {
        self.blocks.capacity() * size_of::<Option<Box<NoticeBlock>>>()
            + self.blocks.iter().flatten().count() * size_of::<NoticeBlock>()
    }
}

/// One byte per link. The destination and tail are immutable. The
/// lower bits record causes already delivered to this entire suffix.
/// The masks in Notice still belong to the individual computation.
#[derive(Clone, Copy)]
struct Delivery(u8);

impl Delivery {
    const BITS: usize = ImportCause::ALL.len();
    const DESTINATIONS: [Destination; 5] = [
        Destination::Watch,
        Destination::Shared,
        Destination::Dispatch,
        Destination::Environment,
        Destination::Source,
    ];

    fn new(destination: Destination) -> Self {
        const {
            assert!(Self::DESTINATIONS.len() <= 1 << (8 - Self::BITS));
            let mut i = 0;
            while i < Self::DESTINATIONS.len() {
                assert!(Self::DESTINATIONS[i] as usize == i);
                i += 1;
            }
        }
        Self((destination as u8) << Self::BITS)
    }

    fn destination(self) -> Destination {
        Self::DESTINATIONS[(self.0 >> Self::BITS) as usize]
    }

    fn delta(&mut self, causes: Causes) -> Causes {
        let fresh = causes.0 & !self.0;
        self.0 |= fresh;
        Causes(fresh)
    }
}

/// An immutable cons list per reader sequence. Sharing preserves
/// order, including repeats. Extending a list leaves old heads valid.
#[derive(Default)]
struct Links {
    // The reader lists of every effect are the longest table of a large
    // program. Blocks keep their place, so growth never copies them.
    rows: Column<(u32, u32)>,
    delivery: Column<Delivery>,
    // A bounded directory of recent heads. Separate the first link
    // from extensions so a promotion cannot evict its own tail.
    recent: Vec<[u32; 2]>,
    sites: Column<(u32, u32)>,
}

impl Links {
    fn address(&mut self, reader: Reader) -> (Destination, u32) {
        match reader {
            Reader::Computation(Origin::Watch(id)) => (Destination::Watch, id),
            Reader::Computation(Origin::Shared(id)) => (Destination::Shared, id),
            Reader::Computation(Origin::Dispatch(id)) => (Destination::Dispatch, id),
            Reader::Environment => (Destination::Environment, 0),
            Reader::Source(module, at) => (Destination::Source, self.sites.push((module, at))),
        }
    }

    fn reader(&self, destination: Destination, id: u32) -> Reader {
        match destination {
            Destination::Watch => Reader::Computation(Origin::Watch(id)),
            Destination::Shared => Reader::Computation(Origin::Shared(id)),
            Destination::Dispatch => Reader::Computation(Origin::Dispatch(id)),
            Destination::Environment => Reader::Environment,
            Destination::Source => {
                let (module, at) = self.sites.get(id);
                Reader::Source(module, at)
            }
        }
    }

    fn prepend(&mut self, destination: Destination, index: u32, next: u32) -> u32 {
        // 8 KiB once a list spills. Collisions only cost sharing.
        const BITS: u32 = 10;
        if self.recent.is_empty() {
            self.recent.resize(1 << BITS, [0; 2]);
        }
        let hash = index.wrapping_mul(0x9e37_79b9)
            ^ next.wrapping_mul(0x85eb_ca6b).rotate_left(13)
            ^ (destination as u32).wrapping_mul(0xc2b2_ae35);
        let bucket = (hash >> (u32::BITS - BITS)) as usize;
        let entry = &mut self.recent[bucket][usize::from(next != 0)];
        if *entry != 0 {
            let slot = *entry - 1;
            if self.rows.get(slot) == (index, next)
                && self.delivery.get(slot).destination() == destination
            {
                return *entry;
            }
        }
        let slot = self.rows.push((index, next));
        self.delivery.push(Delivery::new(destination));
        *entry = slot.checked_add(1).expect("effect link index overflow");
        *entry
    }

    fn get(&self, first: u32) -> (Reader, u32) {
        let slot = first - 1;
        let (index, next) = self.rows.get(slot);
        (
            self.reader(self.delivery.get(slot).destination(), index),
            next,
        )
    }

    fn bytes(&self) -> usize {
        self.rows.bytes()
            + self.sites.bytes()
            + self.delivery.bytes()
            + self.recent.capacity() * size_of::<[u32; 2]>()
    }
}

impl Notice {
    /// Reader addresses live in the parallel column. Promotion moves
    /// only the address of a source and never duplicates its coordinates.
    fn subscribe(&mut self, address: &mut u32, reader: Reader, links: &mut Links) -> bool {
        let next = match self.readers() {
            Readers::Empty => {
                let (destination, index) = links.address(reader);
                self.route(Readers::One(destination));
                *address = index;
                return true;
            }
            Readers::One(old) if links.reader(old, *address) == reader => return false,
            Readers::One(old) => links.prepend(old, *address, 0),
            Readers::Many if links.get(*address).0 == reader => return false,
            Readers::Many => *address,
        };
        let (destination, index) = links.address(reader);
        self.route(Readers::Many);
        *address = links.prepend(destination, index, next);
        true
    }
}

#[derive(Default)]
struct Notices {
    watch: NoticeColumn,
    dispatch: NoticeColumn,
    // A sparse subset of values own shared computations.
    shared: IntMap<u32, (Notice, u32)>,
}

#[derive(Default)]
pub(super) struct Effects {
    source: Vec<Vec<Causes>>,
    environment: Causes,
    notices: Notices,
    links: Links,
    pending: Vec<Work>,
    /// Who asked for each absent module. The seal finds the statements.
    absences: IntSet<(Reader, u32)>,
}

/// The name of an absent module, and the module and place of the statement that
/// asks for it.
type Absence = (u32, Option<(u32, u32)>);

/// What the seal did to find the statements that ask for absent modules.
#[derive(Clone, Copy, Debug, Default)]
pub struct AbsenceWalk {
    pub names: usize,
    /// Reader links followed, each at most once for each name.
    pub links: usize,
    pub elapsed: Duration,
}

fn slot<T: Default>(column: &mut Vec<T>, id: u32) -> &mut T {
    let at = id as usize;
    if column.len() <= at {
        column.resize_with(at + 1, T::default);
    }
    &mut column[at]
}

impl Notices {
    fn get(&mut self, origin: Origin) -> (&mut Notice, &mut u32) {
        match origin {
            Origin::Watch(id) => self.watch.get(id),
            Origin::Shared(id) => {
                room(Table::EffectNotices, &mut self.shared, 1);
                let (state, address) = self.shared.entry(id).or_default();
                (state, address)
            }
            Origin::Dispatch(id) => self.dispatch.get(id),
        }
    }
}

impl Effects {
    pub(super) fn tables(&self) -> [(Table, usize); 3] {
        let sources = self.source.iter();
        let notices = self.source.capacity() * size_of::<Vec<Causes>>()
            + sources
                .map(|row| row.capacity() * size_of::<Causes>())
                .sum::<usize>()
            + self.notices.watch.bytes()
            + self.notices.dispatch.bytes()
            + self.notices.shared.capacity() * (size_of::<(u32, (Notice, u32))>() + 1);
        [
            (Table::EffectNotices, notices),
            (
                Table::EffectLinks,
                self.links.bytes() + self.absences.capacity() * (size_of::<(Reader, u32)>() + 1),
            ),
            (
                Table::EffectQueue,
                self.pending.capacity() * size_of::<Work>(),
            ),
        ]
    }

    fn queue(&mut self, work: Work) {
        room(Table::EffectQueue, &mut self.pending, 1);
        self.pending.push(work);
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
                let first = known.0 == 0;
                known.0 |= causes.0;
                if first {
                    self.queue(Work::Hold(module, at));
                }
            }
            Reader::Environment => self.environment.0 |= causes.0,
            Reader::Computation(origin) => {
                let (notice, _) = self.notices.get(origin);
                if notice.join(causes) {
                    self.queue(Work::Propagate(origin));
                }
            }
        }
    }

    fn subscribe(&mut self, on: Origin, reader: Reader) {
        if reader == Reader::Computation(on) {
            return;
        }
        let (notice, address) = self.notices.get(on);
        if notice.subscribe(address, reader, &mut self.links) && notice.known().0 != 0 {
            let known = notice.known();
            self.join(reader, known);
        }
    }

    fn next_hold(&mut self) -> Option<(u32, u32)> {
        while let Some(work) = self.pending.pop() {
            match work {
                Work::Hold(module, at) => return Some((module, at)),
                Work::Propagate(origin) => {
                    let (notice, address) = self.notices.get(origin);
                    let causes = std::mem::take(&mut notice.pending);
                    let index = *address;
                    match notice.readers() {
                        Readers::Empty => {}
                        Readers::One(destination) => {
                            self.join(self.links.reader(destination, index), causes)
                        }
                        Readers::Many => {
                            let mut link = index;
                            let mut remaining = causes;
                            while link != 0 {
                                // join only queues work. No propagation can
                                // re-enter until this entire walk finishes.
                                remaining = self.links.delivery.at_mut(link - 1).delta(remaining);
                                if remaining.0 == 0 {
                                    break;
                                }
                                let (reader, next) = self.links.get(link);
                                self.join(reader, remaining);
                                link = next;
                            }
                        }
                    }
                }
            }
        }
        None
    }

    /// Each absent module with each statement that asks for it. No statement:
    /// a root or the runtime asks. A computation leads to its statements by
    /// the links that carry its effects.
    pub(super) fn absences(&mut self) -> (Vec<Absence>, AbsenceWalk) {
        let start = Instant::now();
        let mut walk = AbsenceWalk::default();
        let mut rows = Vec::new();
        let mut asked: Vec<_> = self.absences.iter().copied().collect();
        asked.sort_unstable_by_key(|&(_, name)| name);
        for run in asked.chunk_by(|a, b| a.1 == b.1) {
            let name = run[0].1;
            walk.names += 1;
            let first = rows.len();
            let mut computations = IntSet::<Origin>::default();
            let mut links = IntSet::<u32>::default();
            let mut readers: Vec<_> = run.iter().map(|row| row.0).collect();
            while let Some(reader) = readers.pop() {
                let origin = match reader {
                    Reader::Source(module, at) => {
                        rows.push((name, Some((module, at))));
                        continue;
                    }
                    Reader::Environment => {
                        rows.push((name, None));
                        continue;
                    }
                    Reader::Computation(origin) => origin,
                };
                if !computations.insert(origin) {
                    continue;
                }
                let (notice, address) = self.notices.get(origin);
                match notice.readers() {
                    Readers::Empty => {}
                    Readers::One(destination) => {
                        walk.links += 1;
                        readers.push(self.links.reader(destination, *address));
                    }
                    Readers::Many => {
                        // Lists share their tails, so a known link ends one.
                        let mut link = *address;
                        while link != 0 && links.insert(link) {
                            walk.links += 1;
                            let (reader, next) = self.links.get(link);
                            readers.push(reader);
                            link = next;
                        }
                    }
                }
            }
            if rows.len() == first {
                rows.push((name, None));
            }
        }
        walk.elapsed = start.elapsed();
        (rows, walk)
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
            NativeEffects::All => {
                self.report.unmodelled.insert(native);
                self.all_effects(
                    ExposureCause::Native(NameId(native)),
                    receiver,
                    arguments,
                    dst,
                );
            }
        }
    }

    pub(super) fn all_effects(
        &mut self,
        cause: ExposureCause<NameId>,
        receiver: u32,
        arguments: Run,
        dst: u32,
    ) {
        self.unlistable(ImportCause::Native);
        self.add(dst, STAR);
        if receiver != NONE {
            self.give(receiver);
        }
        // Once all allocations and both markers are covered, no operand
        // can extend the sink. The result, cause and receiver above remain
        // necessary, including for a receiver first published by this call.
        if self.complete_sink() {
            return;
        }
        let held = self.held_values;
        for at in arguments.range() {
            let value = self.arguments[at].1;
            self.edge(value, held, CALL);
        }
        if self.expose_process(cause, dst) {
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

    /// The import of `name` finds no module. The error names the first absent
    /// module of the path.
    pub(super) fn absence(&mut self, name: u32, usage: Use) {
        let access = self.sources.access(usage);
        let first = self.first_absent_above(name, access).unwrap_or(name);
        self.record_absence(first);
    }

    /// As [`Self::absence`], for a request that forgives an absent `name`.
    pub(super) fn absence_above(&mut self, name: u32, usage: Use) {
        let access = self.sources.access(usage);
        if let Some(first) = self.first_absent_above(name, access) {
            self.record_absence(first);
        }
    }

    fn first_absent_above(&self, name: u32, access: Access) -> Option<u32> {
        let text = self.names.text(name);
        text.match_indices('.').find_map(|(end, _)| {
            let parent = self.names.find(&text[..end])?;
            (self.requests.get(&(parent, access)) == Some(&Known::Absent)).then_some(parent)
        })
    }

    fn record_absence(&mut self, name: u32) {
        let reader = self.effect_origin();
        room(Table::EffectLinks, &mut self.effects.absences, 1);
        self.effects.absences.insert((reader, name));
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
                | Constraint::FromList { .. }
                // The read of the same list reports its unknown names.
                | Constraint::ExportedChild { .. } => (),
                Constraint::Exported { .. } | Constraint::Exports { .. } => {
                    self.unlistable(ImportCause::Export)
                }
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
    fn shared_suffixes_propagate_once_but_replay_only_their_owners_history() {
        use ImportCause::{Anchor, Native, Open, Target};
        assert_eq!(size_of::<Delivery>(), 1);
        let mut effects = Effects::default();
        let a = Origin::Dispatch(0);
        let b = Origin::Shared(0);
        let common = [Origin::Watch(0), Origin::Watch(1)];
        for (at, reader) in common.into_iter().enumerate() {
            effects.subscribe(reader, Reader::Source(0, at as u32));
        }
        assert!(effects.links.recent.is_empty());
        for owner in [a, b] {
            for reader in common {
                effects.subscribe(owner, Reader::Computation(reader));
            }
        }
        assert_eq!(effects.links.rows.len(), 2);
        effects.raise(Reader::Computation(a), Open);
        assert_eq!(effects.next_hold(), Some((0, 0)));
        assert_eq!(effects.next_hold(), Some((0, 1)));
        assert_eq!(effects.next_hold(), None);

        // Only b grows. Its new reader must not inherit a's Open.
        effects.subscribe(b, Reader::Source(0, 2));
        assert_eq!(effects.next_hold(), None);
        effects.raise(Reader::Computation(b), Native);
        effects.raise(Reader::Computation(b), Target);
        assert_eq!(effects.next_hold(), Some((0, 2)));
        assert_eq!(effects.next_hold(), None);
        effects.raise(Reader::Computation(a), Anchor);
        effects.subscribe(a, Reader::Source(0, 3));
        assert_eq!(effects.next_hold(), Some((0, 3)));
        assert_eq!(effects.next_hold(), None);
        assert_eq!(effects.source[0].len(), 4);
        for (at, causes) in effects.source[0].iter().enumerate() {
            let expected: &[ImportCause] = match at {
                0 | 1 => &[Open, Native, Target, Anchor],
                2 => &[Native, Target],
                _ => &[Open, Native, Anchor],
            };
            let actual: Vec<_> = causes.members().collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn directory_eviction_keeps_the_exact_destination_and_tail() {
        let mut links = Links::default();
        let tail = links.prepend(Destination::Watch, u32::MAX, 0);
        let count = links.recent.len() as u32 * 2;
        let mut head = tail;
        for _ in 0..count {
            head = links.prepend(Destination::Shared, u32::MAX, head);
        }
        for _ in 0..count {
            let (reader, next) = links.get(head);
            assert!(reader == Reader::Computation(Origin::Shared(u32::MAX)));
            head = next;
        }
        assert_eq!(head, tail);
        assert!(links.get(tail) == (Reader::Computation(Origin::Watch(u32::MAX)), 0));
    }

    #[test]
    fn routing_preserves_every_cause_and_queue_transition() {
        let mut routes = vec![Readers::Empty, Readers::Many];
        routes.extend(Delivery::DESTINATIONS.map(Readers::One));
        for mask in 0..=Notice::MASK {
            let mut row = Notice::default();
            assert_eq!(row.join(Causes(mask)), mask != 0);
            for &route in &routes {
                row.route(route);
                assert!(row.readers() == route);
                assert_eq!(row.known().0, mask);
                assert_eq!(row.pending.0, mask);
                assert!(!row.join(Causes(mask)));
            }
            assert_eq!(std::mem::take(&mut row.pending).0, mask);
            assert!(!row.join(Causes(mask)));
            assert_eq!(row.join(Causes(Notice::MASK)), mask != Notice::MASK);
            assert_eq!(row.pending.0, Notice::MASK ^ mask);
            assert_eq!(row.known().0, Notice::MASK);
            assert!(row.readers() == *routes.last().unwrap());
        }
    }

    #[test]
    fn delayed_subscribers_keep_their_origin_across_block_boundaries() {
        let mut effects = Effects::default();
        let n = NOTICES as u32;
        let ids = [
            Origin::Watch(n - 1),
            Origin::Watch(n),
            Origin::Dispatch(n),
            Origin::Dispatch(n * 12 + 3),
            Origin::Shared(n),
        ];
        for (i, &on) in ids.iter().enumerate() {
            effects.raise(Reader::Computation(on), ImportCause::ALL[i]);
        }
        assert_eq!(effects.next_hold(), None);
        for (i, &on) in ids.iter().enumerate().rev() {
            let reader = Reader::Source(0, i as u32);
            effects.subscribe(on, reader);
            effects.subscribe(on, reader);
            assert_eq!(effects.next_hold(), Some((0, i as u32)));
            assert_eq!(effects.next_hold(), None);
            assert_eq!(effects.source[0][i].0, Causes::of(ImportCause::ALL[i]).0);
        }
        assert_eq!(effects.notices.dispatch.blocks.iter().flatten().count(), 2);
        assert_eq!(effects.notices.watch.blocks.iter().flatten().count(), 2);
        assert_eq!(effects.notices.shared.len(), 1);
    }
    #[test]
    fn effect_addresses_preserve_all_bits_and_move_sites_once() {
        assert_eq!(size_of::<Notice>(), 2);
        assert_eq!(size_of::<NoticeBlock>(), 6 * NOTICES);
        let mut address = 0;
        assert_eq!(size_of::<Destination>(), 1);
        let mut links = Links::default();
        let mut notice = Notice::default();
        let readers = [
            Reader::Source(u32::MAX, 0),
            Reader::Computation(Origin::Dispatch(u32::MAX)),
            Reader::Computation(Origin::Watch(0)),
            Reader::Computation(Origin::Shared(u32::MAX)),
            Reader::Environment,
            Reader::Source(0, u32::MAX),
        ];
        for reader in readers {
            assert!(notice.subscribe(&mut address, reader, &mut links));
            assert!(!notice.subscribe(&mut address, reader, &mut links));
        }
        assert_eq!(links.sites.len(), 2);
        assert_eq!(links.sites.get(0), (u32::MAX, 0));
        assert_eq!(links.sites.get(1), (0, u32::MAX));
        assert_eq!(links.rows.len(), readers.len());
        assert_eq!(links.delivery.len(), links.rows.len());
        let mut at = address;
        for expected in readers.into_iter().rev() {
            let (reader, next) = links.get(at);
            assert!(reader == expected);
            at = next;
        }
        assert_eq!(at, 0);
    }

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
            assert_eq!(effects.links.rows.len(), [0, 2, 3][id as usize]);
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
