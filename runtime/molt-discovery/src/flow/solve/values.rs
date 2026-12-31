//! Worklist values, copy edges, cycle contraction and watcher delivery.

use super::*;
use sets::Growth;
use watchers::Idle;

/// Many members of a contracted cycle can have missed the very same
/// deliveries. Keep a witness for one run of equal pending rows only.
#[derive(Default)]
pub(super) struct Replay {
    news: Vec<Chunk>,
    reads: Reads,
}

type Reads = IntMap<Read, Reader>;

/// Remove up to the remaining number of source objects, before any
/// projection. Sparse words can straddle a cancellation boundary.
fn take_window(bits: &mut u64, remaining: &mut u32) -> u64 {
    let before = *bits;
    let width = before.count_ones();
    if width <= *remaining {
        *remaining -= width;
        *bits = 0;
    } else {
        for _ in 0..*remaining {
            *bits &= *bits - 1;
        }
        *remaining = 0;
    }
    before ^ *bits
}

fn count(chunks: &[Chunk]) -> u64 {
    chunks.iter().map(|row| u64::from(row.1.count_ones())).sum()
}

/// One partition per delivered delta. The result and effects still belong
/// to each reader. Recursive subscriptions borrow a fresh pair of rows.
#[derive(Default)]
pub(super) struct BindingRows {
    direct: Vec<Chunk>,
    dispatch: Vec<u32>,
    closed: u64,
    projected: u64,
}

impl BindingRows {
    pub(super) fn bytes(&self) -> usize {
        self.direct.capacity() * size_of::<Chunk>() + self.dispatch.capacity() * size_of::<u32>()
    }

    fn partition(&mut self, masks: &[transfer::OperandMask], chunks: &[Chunk]) {
        self.direct.clear();
        self.dispatch.clear();
        self.closed = 0;
        self.projected = 0;
        for &(high, bits) in chunks {
            let mask = masks[high as usize];
            let direct = bits & mask.direct;
            if direct != 0 {
                self.direct.push((high, direct));
                self.closed += u64::from(direct.count_ones());
                self.projected += u64::from((bits & mask.projected).count_ones());
            }
            let dispatch = bits & !mask.direct;
            if dispatch != 0 {
                self.dispatch.extend(sets::objects(&[(high, dispatch)]));
            }
        }
    }
}

/// A first observation uses the live subscriber's own history. Only a
/// repeat pays for an independent computation. Later readers can depend
/// on that computation without inheriting the first subscriber's past.
enum Reader {
    Private,
    Shared(u32),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Read {
    value: u32,
    open: bool,
    name: u32,
    dst: u32,
    from: u32,
    cause: u32,
    rooted: u32,
}

/// The source ID indexes this row. A nonempty row's length determines
/// its power-of-two capacity, so only the slot within its band is stored.
#[derive(Clone, Copy, Default)]
struct EdgeRow {
    slot: u32,
    len: u32,
}

impl EdgeRow {
    fn band(self) -> usize {
        (u32::BITS - self.len.saturating_sub(1).leading_zeros()) as usize
    }
}

/// Each slot holds the destinations in insertion order, followed by an
/// optional directory of one-based positions. All slots in a band have
/// the same layout. A free slot stores the next free ID in its first word.
struct EdgeBand {
    data: Vec<u32>,
    free: u32,
    capacity: usize,
    stride: usize,
    bits: u32,
}

/// The lifetime peaks of different bands need not coincide. Limit the
/// extra space retained by each one after a burst of registrations.
fn grow_column<T: Default + Clone>(column: &mut Vec<T>, end: usize) {
    if end > column.capacity() {
        let limit = isize::MAX as usize / size_of::<T>();
        let extra = column.capacity() / 2;
        let target = column.capacity().saturating_add(extra).min(limit).max(end);
        room_exact(Table::CopyEdges, column, target);
    }
    column.resize(end, T::default());
}

impl EdgeBand {
    fn new(band: usize) -> Self {
        let capacity = 1usize
            .checked_shl(band as u32)
            .expect("copy row exceeds address space");
        // A short row fits in one cache line. Above that, reserve two
        // buckets per key. The last possible position must fit too.
        let bits = if capacity <= 64 / size_of::<u32>() {
            0
        } else if capacity <= u8::MAX as usize {
            8
        } else if capacity <= u16::MAX as usize {
            16
        } else {
            32
        };
        let buckets = capacity.checked_mul(2).expect("copy index overflow");
        // Indexed rows have whole groups of 32 buckets. Each group
        // occupies exactly `bits` words. Short rows have zero bits.
        let directory = buckets / u32::BITS as usize * bits as usize;
        Self {
            data: Vec::new(),
            free: NONE,
            capacity,
            stride: capacity.checked_add(directory).expect("copy slot overflow"),
            bits,
        }
    }

    fn start(&self, slot: u32) -> usize {
        // The slot was allocated at this stride and never moves bands.
        slot as usize * self.stride
    }

    fn acquire(&mut self) -> u32 {
        if self.free != NONE {
            let slot = self.free;
            self.free = self.data[self.start(slot)];
            return slot;
        }
        let start = self.data.len();
        let slot = u32::try_from(start / self.stride).expect("copy slot overflow");
        assert_ne!(slot, NONE, "too many copy slots");
        grow_column(
            &mut self.data,
            start.checked_add(self.stride).expect("copy pool overflow"),
        );
        slot
    }

    fn release(&mut self, slot: u32) {
        let start = self.start(slot);
        self.data[start] = self.free;
        self.free = slot;
    }

    /// Find a key or the vacant bit position for its next insertion.
    /// Triangular probing visits every bucket modulo a power of two.
    /// At least half the buckets of an indexed row are empty.
    fn vacant(
        keys: &[u32],
        table: &[u32],
        bits: u32,
        target: u32,
        capacity: usize,
    ) -> Option<(usize, u32)> {
        use std::hash::{BuildHasher, BuildHasherDefault};
        let hash = BuildHasherDefault::<crate::flow::IntHasher>::default().hash_one(target);
        let mask = 2 * capacity - 1;
        let mut bucket = hash as usize & mask;
        let mut step = 1;
        loop {
            // A bit address can exceed usize on a 32-bit host even
            // when the word containing it fits comfortably.
            let bit = bucket as u64 * u64::from(bits);
            let word = (bit / 32) as usize;
            let shift = (bit % 32) as u32;
            let position = (table[word] >> shift) & (u32::MAX >> (u32::BITS - bits));
            if position == 0 {
                return Some((word, shift));
            }
            if keys[position as usize - 1] == target {
                return None;
            }
            bucket = (bucket + step) & mask;
            step += 1;
        }
    }

    fn record(keys: &[u32], table: &mut [u32], bits: u32, target: u32, capacity: usize) -> bool {
        let Some((word, shift)) = Self::vacant(keys, table, bits, target, capacity) else {
            return false;
        };
        if keys.len() < capacity {
            table[word] |= (keys.len() as u32 + 1) << shift;
        }
        true
    }

    fn append(&mut self, row: &mut EdgeRow, target: u32) -> Admission {
        let start = self.start(row.slot);
        let (keys, table) = self.data[start..start + self.stride].split_at_mut(self.capacity);
        let n = row.len as usize;
        let fresh = if table.is_empty() {
            !keys[..n].contains(&target)
        } else {
            Self::record(&keys[..n], table, self.bits, target, self.capacity)
        };
        if !fresh {
            Admission::Present
        } else if n == self.capacity {
            Admission::Grow
        } else {
            keys[n] = target;
            row.len = row.len.checked_add(1).expect("too many copy destinations");
            Admission::Inserted
        }
    }

    fn install(&mut self, existing: &[u32], target: u32) -> EdgeRow {
        let slot = self.acquire();
        let start = self.start(slot);
        let (keys, table) = self.data[start..start + self.stride].split_at_mut(self.capacity);
        let n = existing.len();
        keys[..n].copy_from_slice(existing);
        keys[n] = target;
        if !table.is_empty() {
            table.fill(0);
            for i in 0..=n {
                let fresh = Self::record(&keys[..i], table, self.bits, keys[i], self.capacity);
                debug_assert!(fresh);
            }
        }
        EdgeRow {
            slot,
            len: u32::try_from(n + 1).expect("too many copy destinations"),
        }
    }
}

enum Admission {
    Present,
    Inserted,
    Grow,
}

#[derive(Default)]
pub(super) struct CopyEdges {
    rows: Vec<EdgeRow>,
    bands: Vec<EdgeBand>,
}

impl CopyEdges {
    fn grow(&mut self, length: usize) {
        grow_column(&mut self.rows, length);
    }

    pub(super) fn targets(&self, value: u32) -> &[u32] {
        let row = self.rows[value as usize];
        if row.len == 0 {
            return &[];
        }
        let band = &self.bands[row.band()];
        let start = band.start(row.slot);
        &band.data[start..start + row.len as usize]
    }

    /// Membership is exact for registered IDs. A miss cannot rule out
    /// an edge through a retired ID that now resolves to the destination.
    fn contains(&self, src: u32, dst: u32) -> bool {
        let row = self.rows[src as usize];
        if row.len == 0 {
            return false;
        }
        let band = &self.bands[row.band()];
        let start = band.start(row.slot);
        let (keys, table) = band.data[start..start + band.stride].split_at(band.capacity);
        let keys = &keys[..row.len as usize];
        if table.is_empty() {
            keys.contains(&dst)
        } else {
            EdgeBand::vacant(keys, table, band.bits, dst, band.capacity).is_none()
        }
    }

    fn insert(&mut self, src: u32, dst: u32) -> bool {
        let row = &mut self.rows[src as usize];
        if row.len == 0 {
            if self.bands.is_empty() {
                self.bands.push(EdgeBand::new(0));
            }
            *row = self.bands[0].install(&[], dst);
            return true;
        }
        let index = row.band();
        match self.bands[index].append(row, dst) {
            Admission::Present => false,
            Admission::Inserted => true,
            Admission::Grow => {
                if self.bands.len() == index + 1 {
                    self.bands.push(EdgeBand::new(index + 1));
                }
                let (before, after) = self.bands.split_at_mut(index + 1);
                let old = &mut before[index];
                let start = old.start(row.slot);
                let moved = after[0].install(&old.data[start..start + old.capacity], dst);
                old.release(row.slot);
                *row = moved;
                true
            }
        }
    }

    fn retire(&mut self, src: u32) {
        let row = std::mem::take(&mut self.rows[src as usize]);
        if row.len != 0 {
            self.bands[row.band()].release(row.slot);
        }
    }

    pub(super) fn bytes(&self) -> usize {
        self.rows.capacity() * size_of::<EdgeRow>()
            + self.bands.capacity() * size_of::<EdgeBand>()
            + self
                .bands
                .iter()
                .map(|band| band.data.capacity() * size_of::<u32>())
                .sum::<usize>()
    }
}

#[derive(Clone, Copy)]
struct Walk {
    value: u32,
    remaining: u32,
}

/// Scratch for one depth-first search at a time. Values are already
/// dense. Reusing the stack and stamping visits avoids allocating a
/// hash table and path on each candidate edge.
#[derive(Default)]
pub(super) struct CycleSearch {
    path: Vec<Walk>,
    visited: Vec<u32>,
    generation: u32,
    /// The most recent exhaustive search left the equal reachable
    /// values and their unequal boundary marked with this generation.
    /// A partial search cannot provide a negative answer.
    exhausted: Option<u32>,
    /// A distinct nonzero stamp marks vertices whose entire reachable
    /// copy graph is acyclic. Zero means no certificates are live.
    closed: u32,
}

impl CycleSearch {
    fn begin(&mut self, count: usize, first: u32, remaining: u32) {
        self.exhausted = None;
        self.path.clear();
        self.path.push(Walk {
            value: first,
            remaining,
        });
        self.visited.resize(count, 0);
        // Reserve the certificate stamp and a visit stamp from the same
        // sequence. Old stamps can never become live again after a wrap.
        if self.generation >= u32::MAX - 1 {
            self.visited.fill(0);
            self.generation = 0;
            self.closed = 0;
        }
        if self.closed == 0 {
            self.generation += 1;
            self.closed = self.generation;
        }
        self.generation += 1;
        self.visited[first as usize] = self.generation;
    }

    fn is_closed(&self, value: u32) -> bool {
        self.closed != 0 && self.visited.get(value as usize) == Some(&self.closed)
    }

    fn certify(&mut self, value: u32) {
        self.visited[value as usize] = self.closed;
    }

    fn invalidate(&mut self) {
        self.closed = 0;
        self.exhausted = None;
    }

    fn marked(&self, value: u32) -> bool {
        self.visited.get(value as usize) == Some(&self.generation)
    }

    // Any change to a reached value or the boundary can open a path.
    // New unrelated values do not affect reachability from this root.
    fn changed(&mut self, value: u32) {
        if self.exhausted.is_some() && self.marked(value) {
            self.exhausted = None;
        }
    }

    fn visit(&mut self, value: u32) -> bool {
        std::mem::replace(&mut self.visited[value as usize], self.generation) != self.generation
    }

    pub(super) fn bytes(&self) -> usize {
        self.path.capacity() * size_of::<Walk>() + self.visited.capacity() * size_of::<u32>()
    }
}

impl Solver<'_> {
    pub(super) fn value(&mut self) -> u32 {
        let id = self.parent.len() as u32;
        self.grow_values(id as usize + 1);
        id
    }

    pub(super) fn grow_values(&mut self, length: usize) {
        let more = length - self.parent.len();
        room(Table::Values, &mut self.parent, more);
        room(Table::Values, &mut self.queued, more);
        room(Table::Values, &mut self.watchers, more);
        self.sets.grow(length);
        self.edges.grow(length);
        self.queued.resize(length, Pending::Idle);
        self.watchers.resize(length, NONE);
        // The other columns already have the row when its id exists.
        self.parent.extend(self.parent.len() as u32..length as u32);
    }

    pub(super) fn find(&mut self, mut value: u32) -> u32 {
        while self.parent[value as usize] != value {
            let up = self.parent[self.parent[value as usize] as usize];
            self.parent[value as usize] = up;
            value = up;
        }
        value
    }

    pub(super) fn root(&self, mut value: u32) -> u32 {
        while self.parent[value as usize] != value {
            value = self.parent[value as usize];
        }
        value
    }

    pub(super) fn enqueue(&mut self, value: u32) {
        self.cycle_search.changed(value);
        // A queued sink can gain its final marker before its next delivery.
        if value == self.held_values {
            self.refresh_exposure();
        }
        let state = &mut self.queued[value as usize];
        if *state == Pending::Escape {
            return;
        }
        if value == self.held_values || self.sets.delta(value).is_open() {
            *state = Pending::Escape;
            room(Table::Queue, &mut self.escapes, 1);
            self.escapes.push_back(value);
        } else if *state == Pending::Idle {
            *state = Pending::Copy;
            room(Table::Queue, &mut self.queue, 1);
            if self.options.order == WorkOrder::Newest {
                self.queue.push_front(value);
            } else {
                self.queue.push_back(value);
            }
        }
    }

    pub(super) fn process_held(&self) -> bool {
        !matches!(self.exposure, Exposure::Local)
    }

    pub(super) fn complete_sink(&self) -> bool {
        matches!(self.exposure, Exposure::Complete(_))
    }

    /// Mark the change before publishing earlier allocations. Both markers
    /// can already be present, even if the allocation list is empty.
    pub(super) fn expose_process(&mut self, cause: ExposureCause<image::NameId>, dst: u32) -> bool {
        if self.process_held() {
            return false;
        }
        self.exposure = Exposure::Process(First {
            cause,
            dst,
            charged: self.cost(),
        });
        self.refresh_exposure();
        true
    }

    fn refresh_exposure(&mut self) {
        if let Exposure::Process(first) = self.exposure {
            let held = self.sets.full(self.held_values);
            if held.is_open() && self.sets.contains(self.held_values, ANY) {
                self.exposure = Exposure::Complete(first);
            }
        }
    }

    pub(super) fn join(&mut self, value: u32, added: &[Chunk]) {
        let value = self.find(value);
        self.extend_value(value, added);
    }

    /// A new opening exposes everything already in the row. Later
    /// growth only needs to expose the incoming batch. Queue the sink
    /// first, before a pending copy can be promoted to escape.
    fn extend_value(&mut self, value: u32, added: &[Chunk]) {
        let growth = self.sets.join(value, added);
        self.queue_growth(value, added, growth);
    }

    fn queue_growth(&mut self, value: u32, added: &[Chunk], growth: Growth) {
        if growth == Growth::Unchanged {
            return;
        }
        if !self.complete_sink() && self.sets.full(value).is_open() {
            let held = self.root(self.held_values);
            if value != held && value != self.root(self.allocated) {
                let exposed = if growth == Growth::Opened {
                    self.copied.clear();
                    self.copied.extend(self.sets.full(value).iter());
                    &self.copied[..]
                } else {
                    added
                };
                if self.sets.join(held, exposed) != Growth::Unchanged {
                    self.enqueue(held);
                }
            }
        }
        self.enqueue(value);
    }

    /// Publish even a discarded result. Return the sink that already
    /// accounts for this object. Before the first heap walk a concrete
    /// allocation and a transfer to unseen code are distinct obligations.
    fn publish(&mut self, object: u32) -> Option<u32> {
        if self.held[object as usize] {
            // Only the Hold reader sets this bit, after delivery.
            return Some(self.held_values);
        }
        if object <= ANY {
            return None;
        }
        let sink = if self.process_held() {
            self.held_values
        } else {
            self.allocated
        };
        self.join(sink, &[sets::singleton(object)]);
        Some(sink)
    }

    pub(super) fn add(&mut self, value: u32, object: u32) -> Given {
        let published = self.publish(object);
        if value != self.void && published != Some(value) {
            let dst = self.find(value);
            // Opening is idempotent. A concrete alternative still
            // carries its own obligations beside an open marker.
            if object != STAR || !self.sets.full(dst).is_open() {
                self.extend_value(dst, &[sets::singleton(object)]);
            }
        }
        Given::to(value)
    }

    /// A rule makes `value` open: unseen code can put each object there.
    pub(super) fn open(&mut self, value: u32) -> Given {
        self.add(value, STAR)
    }

    pub(super) fn edge(&mut self, src: u32, dst: u32, family: usize) -> Given {
        let given = Given::to(dst);
        if dst == self.void {
            return given;
        }
        let (src, dst) = (self.find(src), self.find(dst));
        if src == dst
            || (dst == self.held_values && self.complete_sink())
            || !self.edges.insert(src, dst)
        {
            return given;
        }
        // A new edge can only break a certificate if its source
        // belongs to the certified subgraph. Payload growth cannot.
        if self.cycle_search.is_closed(src) {
            self.cycle_search.invalidate();
        } else {
            self.cycle_search.changed(src);
        }
        self.edge_counts[family] += 1;
        // With a complete sink, newly opened values require no separate
        // exposure. A covered first delivery can retain the producer's row.
        if self.complete_sink()
            && let Some(growth) = self.sets.inherit(src, dst)
        {
            if growth != Growth::Unchanged {
                self.enqueue(dst);
            }
            return given;
        }
        let mut copied = std::mem::take(&mut self.copied);
        copied.clear();
        // The edge remains live even when all of today's bits were
        // delivered on other edges. Only its difference can grow dst.
        let offered = self.sets.full(src);
        let known = self.sets.full(dst);
        if known.is_empty() {
            copied.extend(offered.iter());
        } else {
            copied.extend(offered.difference(known));
        }
        if !copied.is_empty() {
            self.extend_value(dst, &copied);
        }
        self.copied = copied;
        given
    }

    pub(super) fn watch(&mut self, value: u32, constraint: Constraint) -> Given {
        let value = self.find(value);
        let (id, fresh) = self.constraints.register(value, constraint, self.now);
        self.requester(id);
        if !fresh {
            return Given::to(constraint.result(&self.call_sites).unwrap_or(self.void));
        }
        self.subscribe(value, id)
    }

    /// Connect another source of deltas to an existing reader. The reader
    /// keeps its receiver, effect site, and history across every subscription.
    pub(super) fn subscribe(&mut self, value: u32, id: u32) -> Given {
        let (receiver, constraint) = self.constraints.key(id);
        let given = Given::to(constraint.result(&self.call_sites).unwrap_or(self.void));
        self.links.prepend(&mut self.watchers[value as usize], id);
        let Some(history) = self.sets.history(value) else {
            return given;
        };
        // A projection can install another projection on the same value.
        // Preserve its place in the deferred queue even on a large row.
        let deferred = matches!(
            constraint,
            Constraint::First { .. }
                | Constraint::Resume { .. }
                | Constraint::Keyword { .. }
                | Constraint::ImportPack(..)
                | Constraint::ImportSpread(_)
        );
        // Selection belongs to the receiver. Membership belongs to this
        // source, which can instead be a private row of spellings.
        if !deferred
            && self.projects(self.root(receiver))
            && let transfer::Delivery::Members(inputs) = self.inputs(constraint, true)
            && matches!(inputs.selection, transfer::Selection::Marker)
        {
            if history.is_open() {
                self.deliver(&[id], &[sets::singleton(STAR)]);
            }
            return given;
        }
        let mut seen = std::mem::take(&mut self.prior);
        seen.clear();
        seen.extend(history.iter());
        if deferred && !seen.is_empty() {
            self.missed.push(([Vec::new(), vec![id]], seen));
            return given;
        }
        self.deliver(&[id], &seen);
        self.prior = seen;
        given
    }

    /// An edge that moved nothing between equal sets may close a cycle.
    pub(super) fn try_cycle(&mut self, src: u32, dst: u32) {
        let (src, dst) = (self.find(src), self.find(dst));
        let sinks = [self.held_values, self.allocated].map(|sink| self.root(sink));
        if src == dst || sinks.contains(&src) {
            return;
        }
        // An unequal pair can become equal later. Only cache a real
        // search, but never rescan whole runs for a pair already tried.
        let (left, right) = (self.sets.full(src), self.sets.full(dst));
        if left.len() != right.len() || self.cycle_tried.contains(&(src, dst)) || left != right {
            return;
        }
        room(Table::CycleSearch, &mut self.cycle_tried, 1);
        self.cycle_tried.insert((src, dst));
        let degree = self.edges.rows[dst as usize].len;
        if degree == 0 || self.cycle_search.is_closed(dst) {
            return;
        }
        // Equal payloads and a reciprocal copy prove a cycle. Contract
        // the two representatives before exploring longer paths. The
        // ordinary merge keeps each reader's own delivery history.
        if self.edges.contains(dst, src) {
            self.report.cycle_visits += 1;
            if self.report.cycle_visits.is_multiple_of(1 << 16) && self.late() {
                return;
            }
            self.merge(src, dst);
            self.report.cycles += 1;
            return;
        }
        // A cycle needs an equal-set path from dst back to src.
        // Marked values equal to the old root were fully explored.
        // Every edge out of that region leads to another marked value
        // or to a structurally acyclic subgraph. Boundary values differ
        // from the root and cannot supply the start of this proof.
        if let Some(root) = self.cycle_search.exhausted
            && self.cycle_search.marked(dst)
            && !self.cycle_search.marked(src)
            && (dst == root || self.sets.full(dst) == self.sets.full(root))
        {
            return;
        }
        self.cycle_search.begin(self.parent.len(), dst, degree);
        // An unresolved child disqualifies all its active ancestors.
        // Only this prefix of the stack lacks a proof. Independent
        // siblings can still close on the way back up.
        let mut unresolved = 0;
        let mut budget = degree;
        'search: while let Some(walk) = self.cycle_search.path.last_mut() {
            if walk.remaining == 0 {
                let value = walk.value;
                self.cycle_search.path.pop();
                let depth = self.cycle_search.path.len();
                if depth >= unresolved {
                    self.cycle_search.certify(value);
                } else {
                    unresolved = depth;
                }
                continue;
            }
            walk.remaining -= 1;
            let target = self.edges.targets(walk.value)[walk.remaining as usize];
            self.report.cycle_visits += 1;
            if self.report.cycle_visits.is_multiple_of(1 << 16) && self.late() {
                return;
            }
            let target = self.find(target);
            if target == src {
                for at in 0..self.cycle_search.path.len() {
                    self.merge(src, self.cycle_search.path[at].value);
                }
                self.report.cycles += 1;
                return;
            }
            if self.cycle_search.is_closed(target) {
                continue;
            }
            let remaining = self.edges.rows[target as usize].len;
            if remaining == 0 {
                // Stamp leaves too. A later edge out of a leaf must
                // invalidate every proof that depended on it.
                self.cycle_search.certify(target);
            } else if !self.cycle_search.visit(target) {
                // A back edge or a previously unresolved subtree.
                unresolved = self.cycle_search.path.len();
            } else if self.sets.full(target) == self.sets.full(src) {
                self.cycle_search.path.push(Walk {
                    value: target,
                    remaining,
                });
            } else if remaining <= budget {
                // Equality stops here. A structural proof can still
                // succeed before this row receives its pending delta.
                // Bound extra reads by the starting row's width. Never
                // mark a child visited through an ineligible path.
                budget -= remaining;
                for i in 0..remaining {
                    let child = self.root(self.edges.targets(target)[i as usize]);
                    self.report.cycle_visits += 1;
                    if self.report.cycle_visits.is_multiple_of(1 << 16) && self.late() {
                        return;
                    }
                    if self.edges.rows[child as usize].len == 0 {
                        self.cycle_search.certify(child);
                    } else if !self.cycle_search.is_closed(child) {
                        unresolved = self.cycle_search.path.len();
                        continue 'search;
                    }
                }
                self.cycle_search.certify(target);
            } else {
                unresolved = self.cycle_search.path.len();
            }
        }
        if self.cycle_search.marked(dst) {
            self.cycle_search.exhausted = Some(dst);
        }
    }

    /// The payloads of a linked list.
    pub(super) fn list(&self, mut at: u32) -> impl Iterator<Item = u32> + '_ {
        std::iter::from_fn(move || {
            if at == NONE {
                return None;
            }
            let (payload, next) = self.links.get(at);
            at = next;
            Some(payload)
        })
    }

    /// Does `first` have fewer edges and watchers than `second`? It walks no
    /// further than the shorter of the two.
    fn shorter(&self, first: u32, second: u32) -> bool {
        let subscribers = |value: u32| {
            self.edges
                .targets(value)
                .iter()
                .copied()
                .chain(self.list(self.watchers[value as usize]))
        };
        let mut one = subscribers(first);
        subscribers(second).any(|_| one.next().is_none())
    }

    /// A large copy fanout is itself a work list. Check the deadline
    /// within it, using the same work interval as cycle traversal. A
    /// replay has no separate producer left to contract.
    pub(super) fn forward(&mut self, source: Option<u32>, edges: &[u32], delta: &[Chunk]) -> bool {
        if edges.is_empty() || delta.is_empty() {
            return true;
        }
        let batch = (1usize << 16).div_ceil(delta.len());
        for group in edges.chunks(batch) {
            if self.late() {
                return false;
            }
            for &target in group {
                if let Some(value) = source {
                    // An earlier edge of this delivery can contract either endpoint.
                    let (src, dst) = (self.find(value), self.find(target));
                    let growth = self.sets.forward(src, dst, delta);
                    self.queue_growth(dst, delta, growth);
                    // A covered copy can still prove a cycle.
                    self.try_cycle(src, dst);
                } else {
                    self.join(target, delta);
                }
            }
        }
        true
    }

    /// Give the edges and the constraints of one side of a merge what only
    /// the other side saw.
    pub(super) fn catch_up(&mut self) -> bool {
        let Some(([edges, watchers], news)) = self.missed.pop() else {
            return false;
        };
        if self.forward(None, &edges, &news) && !watchers.is_empty() {
            let mut replay = std::mem::take(&mut self.replay);
            if replay.news != news {
                replay.reads.clear();
                replay.news = news;
            }
            self.distribute(&watchers, &replay.news, Some(&mut replay.reads));
            self.replay = replay;
        }
        if self.missed.is_empty() {
            self.replay = Replay::default();
        }
        true
    }

    /// A single reader consumes the set bits directly. For fan-out, decode
    /// them once and share the snapshot across the entire delivery.
    pub(super) fn deliver(&mut self, watchers: &[u32], chunks: &[Chunk]) {
        // Registration already interns each (receiver, rule). Only
        // merged receivers can contribute the same attribute read
        // twice in an ordinary delivery. Nested deliveries own their
        // own table, even when they read the same receiver.
        let aliases = watchers.len() > 1
            && watchers
                .iter()
                .any(|&id| self.constraints.aliased_read(id, &self.parent));
        let mut reads = Reads::default();
        self.distribute(watchers, chunks, aliases.then_some(&mut reads));
    }

    fn distribute(&mut self, watchers: &[u32], chunks: &[Chunk], mut shared: Option<&mut Reads>) {
        if chunks.is_empty() || watchers.is_empty() {
            return;
        }
        self.join_twins(watchers, chunks);
        // A nested subscription gets its own partition until its parent
        // has consumed this snapshot. Only binding readers acquire one.
        let mut bindings = None;
        let mut objects = None;
        let mut finished = 0;
        if let &[id] = watchers {
            if let Some(idle) = self.constraints.idle(id) {
                self.spare(id, idle, chunks, &mut objects);
            } else if self.admit_delivery(chunks.len()) {
                self.feed(id, chunks, None, &mut bindings, shared);
            }
            finished += usize::from(self.constraints.idle(id) == Some(Idle::Finished));
        } else {
            let mut members = std::mem::take(&mut self.members);
            members.clear();
            for &id in watchers {
                if let Some(idle) = self.constraints.idle(id) {
                    finished += usize::from(idle != Idle::Joined);
                    self.spare(id, idle, chunks, &mut objects);
                    continue;
                }
                if !self.admit_delivery(chunks.len()) {
                    break;
                }
                self.feed(
                    id,
                    chunks,
                    Some(&mut members),
                    &mut bindings,
                    shared.as_deref_mut(),
                );
            }
            self.members = members;
        }
        if let Some(rows) = bindings {
            self.binding_rows = rows;
        }
        if finished != 0 {
            self.unlink_finished(watchers[0], 2 * watchers.len());
        }
    }

    /// The rule is idle, so this delivery costs it no scan. A finished rule
    /// still takes the open marker, whose effect does not depend on its work.
    fn spare(&mut self, id: u32, idle: Idle, chunks: &[Chunk], objects: &mut Option<u64>) {
        if idle == Idle::Joined {
            return;
        }
        let (receiver, constraint) = self.constraints.key(id);
        let open = self.projects(self.root(receiver));
        let transfer::Delivery::Members(inputs) = self.inputs(constraint, open) else {
            unreachable!("a rule that finishes reads single objects");
        };
        let marker = sets::opens(chunks[0]);
        let mut spared = if matches!(inputs.selection, transfer::Selection::Marker) {
            u64::from(marker)
        } else {
            *objects.get_or_insert_with(|| count(chunks))
        };
        if idle == Idle::Waiting && marker {
            self.apply(id, constraint, STAR, false, inputs);
            self.charge(1);
            spared -= 1;
        }
        self.constraints.spare(id, spared);
    }

    /// Take finished rules off the list of the value that `reader` waits on.
    /// One of them stays and counts for the others. A rule that also reads
    /// rows of spellings is on more than one list, so it stays. The walk is
    /// at most twice as long as the delivery that found a finished rule.
    fn unlink_finished(&mut self, reader: u32, most: usize) {
        let value = self.root(self.constraints.key(reader).0);
        let (mut kept, mut before) = (None, NONE);
        let mut at = self.watchers[value as usize];
        for _ in 0..most {
            if at == NONE {
                break;
            }
            let (id, next) = self.links.get(at);
            if self.constraints.idle(id) == Some(Idle::Finished)
                && matches!(self.inputs(self.constraints.key(id).1, false),
                    transfer::Delivery::Members(inputs) if !inputs.spellings)
            {
                if let Some(kept) = kept {
                    self.constraints.stand_for(kept, id);
                    self.links.relink(before, next);
                    at = next;
                    continue;
                }
                kept = Some(id);
            }
            before = at;
            at = next;
        }
    }

    /// A merge can make two rules of one value equal: the same operation on
    /// the same current values, for the same region. Each object of the value
    /// reaches both, so one of them does the work of both. The other one
    /// leaves the list and depends on its twin for the effects.
    ///
    /// The search reads each rule of the value. It runs only before a delivery
    /// that feeds many times that number of objects. A merge cannot decide
    /// this: the turn that caused it can hold a list of rules in flight.
    fn join_twins(&mut self, watchers: &[u32], chunks: &[Chunk]) {
        const OBJECTS_PER_RULE: u64 = 256;
        let most = |objects: u64| (watchers.len() as u64 * objects / OBJECTS_PER_RULE) as usize;
        // The runtime loads a module for a native here, and that request is
        // not the request of a region.
        if self.rooted != NONE || most(chunks.len() as u64 * u64::from(u64::BITS)) < 2 {
            return;
        }
        let most = most(count(chunks));
        let value = self.root(self.constraints.key(watchers[0]).0);
        let mut links = Vec::new();
        let mut at = self.watchers[value as usize];
        while at != NONE {
            if links.len() == most {
                return;
            }
            links.push(at);
            at = self.links.get(at).1;
        }
        if links.len() < 2 {
            return;
        }
        // A rule outside this delivery had these objects, or its own replay
        // has them. It goes first, so the work that is done already counts.
        let delivered: IntSet<u32> = watchers.iter().copied().collect();
        let mut rules = IntMap::<(Constraint, u32), u32>::default();
        let before = self.constraints.twins();
        for now in [false, true] {
            for &at in links.iter().rev() {
                let id = self.links.get(at).0;
                let (receiver, rule) = self.constraints.key(id);
                // A private row of spellings also lists rules of other values.
                if delivered.contains(&id) != now
                    || self.constraints.idle(id).is_some()
                    || self.root(receiver) != value
                {
                    continue;
                }
                let rule = rule.current(|value| self.root(value));
                let key = (rule, self.constraints.cause(id));
                let twin = *rules.entry(key).or_insert(id);
                if twin != id {
                    self.constraints.join(id);
                    let outer = self.origin.replace(effects::Origin::Watch(id));
                    self.requester(twin);
                    self.origin = outer;
                }
            }
        }
        if self.constraints.twins() != before {
            let mut head = NONE;
            for &at in links.iter().rev() {
                if self.constraints.idle(self.links.get(at).0) != Some(Idle::Joined) {
                    self.links.relink(at, head);
                    head = at;
                }
            }
            self.watchers[value as usize] = head;
        }
    }

    fn projects(&self, value: u32) -> bool {
        self.sets.full(value).is_open()
            && ![self.root(self.held_values), self.root(self.allocated)].contains(&value)
    }

    /// Project each delivery against the reader's current receiver. Its
    /// spellings can arrive from a private row that stays closed even when
    /// a merge has opened the value that the operation actually reads.
    fn feed(
        &mut self,
        mut id: u32,
        chunks: &[Chunk],
        decoded: Option<&mut Vec<u32>>,
        bindings: &mut Option<BindingRows>,
        shared: Option<&mut Reads>,
    ) {
        let (receiver, constraint) = self.constraints.key(id);
        let value = self.find(receiver);
        let open = self.projects(value);
        // An attribute read depends on the current receiver, projection
        // and caller, not the spelling of its original graph vertex.
        // Only this snapshot is shared. Its effects flow to each reader,
        // never from one reader's earlier history to another's.
        if let Some(reads) = shared
            && let Constraint::Attribute { name, dst, from } = constraint
        {
            let cause = self.constraints.cause(id);
            let key = Read {
                value,
                open,
                name,
                dst,
                from,
                cause,
                rooted: self.rooted,
            };
            use std::collections::hash_map::Entry;
            match reads.entry(key) {
                Entry::Vacant(row) => {
                    row.insert(Reader::Private);
                }
                Entry::Occupied(mut row) => {
                    let (owner, fresh) = match *row.get() {
                        Reader::Private => {
                            let owner = self.constraints.snapshot(value, constraint, cause);
                            row.insert(Reader::Shared(owner));
                            (owner, true)
                        }
                        Reader::Shared(owner) => (owner, false),
                    };
                    let outer = self.origin.replace(effects::Origin::Watch(id));
                    self.requester(owner);
                    self.origin = outer;
                    if !fresh {
                        return;
                    }
                    id = owner;
                }
            }
        }
        let inputs = self.inputs(constraint, open);
        let inputs = match inputs {
            transfer::Delivery::ImportArgument(dst) => return self.import_argument(dst, chunks),
            transfer::Delivery::Binding { dst, inputs } => {
                // Copy all self-binding identities before running any descriptor
                // or method. Only the residual needs individual dispatch.
                let rows = bindings.get_or_insert_with(|| {
                    let mut rows = std::mem::take(&mut self.binding_rows);
                    rows.partition(&self.operand_masks, chunks);
                    rows
                });
                if dst != self.void && !rows.direct.is_empty() {
                    self.join(dst, &rows.direct);
                }
                self.transfer_members(id, constraint, open, inputs, rows.dispatch.iter().copied());
                self.charge(if open { rows.projected } else { rows.closed });
                return;
            }
            transfer::Delivery::Members(inputs) => inputs,
        };
        match inputs.selection {
            transfer::Selection::Marker => {
                if chunks.first().copied().is_some_and(sets::opens) {
                    self.apply(id, constraint, STAR, false, inputs);
                    self.charge(1);
                }
                return;
            }
            transfer::Selection::Restricted(filter) => {
                // Intersect with this immutable delta before decoding.
                // A nested registration may append to the very same word.
                let width = Self::POLL_WORDS as u32 * u64::BITS;
                let mut remaining = width;
                let mut count = 0;
                'delivery: for &(high, mut bits) in chunks {
                    while bits != 0 {
                        if remaining == 0 {
                            if self.late() {
                                break 'delivery;
                            }
                            remaining = width;
                        }
                        let window = take_window(&mut bits, &mut remaining);
                        let selected = self.operand_masks[high as usize].project(filter, window);
                        for object in sets::objects(&[(high, selected)]) {
                            count += 1;
                            self.apply(id, constraint, object, open && object != STAR, inputs);
                            if self.report.unfinished {
                                break 'delivery;
                            }
                        }
                    }
                }
                self.charge(count);
                return;
            }
            transfer::Selection::All => {}
        }
        // Do not decode a row until a concrete reader survives both
        // sharing and the marker projection.
        let fed = if let Some(members) = decoded {
            if members.is_empty() {
                sets::members(chunks, members);
            }
            self.transfer_members(id, constraint, open, inputs, members.iter().copied())
        } else {
            self.transfer_members(id, constraint, open, inputs, sets::objects(chunks))
        };
        if self.constraints.is_finished(id) {
            self.constraints.spare(id, count(chunks) - fed);
        }
    }

    fn transfer_members(
        &mut self,
        id: u32,
        constraint: Constraint,
        open: bool,
        inputs: transfer::Inputs,
        members: impl Iterator<Item = u32>,
    ) -> u64 {
        let mut count = 0u64;
        let finishes = self.constraints.finishes();
        // A single large row also needs polls inside the scan. Rejected
        // inputs still cost work, but never contribute to the fed total.
        for (i, object) in members.enumerate() {
            if i != 0 && i.is_multiple_of(Self::POLL_WORDS * u64::BITS as usize) && self.late() {
                break;
            }
            if !inputs.accepts(self.kind[object as usize]) {
                continue;
            }
            count += 1;
            self.apply(id, constraint, object, open && object != STAR, inputs);
            if self.report.unfinished {
                break;
            }
            // The marker is the first object of a row, so it is not behind.
            if self.constraints.finishes() != finishes && self.constraints.is_finished(id) {
                break;
            }
        }
        self.charge(count);
        count
    }

    /// Count the objects that a reader took. One delivery can feed more
    /// than a whole small solve, so it also tells its counts.
    fn charge(&mut self, objects: u64) {
        self.fed += objects;
        self.observe();
    }

    /// Tell the counts each 2^26 units of work. Observation only.
    pub(super) fn observe(&mut self) {
        let work = self.cost() + self.report.cycle_visits as u64;
        if work >= self.next_pulse {
            self.next_pulse = work + (1 << 26);
            self.pulse(false);
            self.weigh();
        }
    }

    pub(super) fn merge(&mut self, keep: u32, gone: u32) {
        let (keep, gone) = (self.find(keep), self.find(gone));
        if keep == gone {
            return;
        }
        // The side with the shorter lists moves, so a value that joins a
        // large cycle costs what it has and not what the cycle has.
        let (keep, gone) = if self.shorter(keep, gone) {
            (gone, keep)
        } else {
            (keep, gone)
        };
        self.cycle_search.invalidate();
        self.parent[gone as usize] = keep;
        // Copy edges append in registration order. Preserve the original
        // reader boundary without copying a possibly large survivor row.
        let retained = self.edges.targets(keep).len();
        let mut edges: Vec<_> = self.edges.targets(gone).iter().rev().copied().collect();
        let mut watchers = Vec::new();
        let mut at = self.watchers[gone as usize];
        while at != NONE {
            watchers.push(at);
            at = self.links.get(at).1;
        }
        // Only newly connected destinations can have missed the
        // survivor's deliveries. Self edges already see the union.
        // An existing edge has its original delivery, even if that
        // delivery is still in flight. Watchers own separate histories.
        self.edges.retire(gone);
        edges.retain_mut(|dst| {
            *dst = self.find(*dst);
            *dst != keep && self.edges.insert(keep, *dst)
        });

        let moved = !edges.is_empty() || !watchers.is_empty();
        let mut of_keep = Vec::new();
        let of_gone = self
            .sets
            .merge_into(keep, gone, moved.then_some(&mut of_keep));
        if !of_gone.is_empty() {
            let news = [
                self.edges.targets(keep)[..retained]
                    .iter()
                    .rev()
                    .copied()
                    .collect(),
                self.list(self.watchers[keep as usize]).collect(),
            ];
            self.missed.push((news, of_gone));
        }
        if !of_keep.is_empty() {
            let ids = watchers.iter().map(|&at| self.links.get(at).0).collect();
            self.missed.push(([edges, ids], of_keep));
        }
        for at in watchers {
            // One subscription per original input. Preserve both histories
            // when their values coalesce after a cycle.
            self.links.relink(at, self.watchers[keep as usize]);
            self.watchers[keep as usize] = at;
        }
        let whole = self.sets.full(keep);
        if !self.complete_sink() && whole.is_open() {
            let whole = whole.to_vec();
            self.join(self.held_values, &whole);
        }
        if !self.sets.delta(keep).is_empty() {
            self.enqueue(keep);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::{BuildHasher, BuildHasherDefault};

    #[test]
    fn marker_history_uses_the_receiver_for_selection_and_the_source_for_membership() {
        use crate::flow::solve::image::tests::Program;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for (marker, first) in [
                (None, false),
                (Some(false), true),
                (Some(false), false),
                (Some(true), false),
            ] {
                let mut sources = Program("");
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                let receiver = solver.value();
                let source = solver.value();
                solver.sets.join(receiver, &[sets::singleton(STAR)]);
                let (id, _) = solver
                    .constraints
                    .register(receiver, Constraint::Hold, NONE);
                solver.sets.join(source, &[sets::singleton(ANY)]);
                if marker == Some(true) {
                    solver.sets.join(source, &[sets::singleton(STAR)]);
                }
                if !first {
                    solver.sets.take_delta(source, &mut Vec::new());
                }
                if marker == Some(false) {
                    solver.sets.join(source, &[sets::singleton(STAR)]);
                }
                let before = solver.fed;
                let capacity = solver.prior.capacity();
                solver.subscribe(source, id);
                assert_eq!(solver.fed - before, u64::from(marker == Some(true)));
                assert_eq!(solver.prior.capacity(), capacity);
                assert_eq!(solver.held[STAR as usize], marker == Some(true));
                assert!(!solver.held[ANY as usize]);
                assert!(
                    solver
                        .list(solver.watchers[source as usize])
                        .any(|reader| reader == id)
                );
                solver.enqueue(source);
                solver.settle();
                assert_eq!(solver.fed - before, u64::from(marker.is_some()));
                assert_eq!(solver.held[STAR as usize], marker.is_some());
            }
        }
    }

    /// A module set cannot show a lost effect or a rule that left without an
    /// equal one, because another reader often reaches the same module.
    #[test]
    fn a_rule_joins_only_an_equal_rule_of_its_value() {
        use crate::flow::solve::image::tests::Program;
        const OBJECTS: usize = 600;
        for (one_result, one_cause) in [(true, true), (false, true), (true, false)] {
            let mut sources = Program("a = 1\nb = 2\nc = 3\n");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
            solver.solve(&["__main__".to_owned()]);
            let module = (solver.modules.iter())
                .position(|module| solver.names.text(module.name) == "__main__")
                .unwrap();
            let region = solver.modules[module].region;
            let receivers = [solver.value(), solver.value()];
            let results = [solver.value(), solver.value()];
            let mut ids = Vec::new();
            for side in 0..2 {
                let rule = Constraint::Contents { dst: results[side] };
                solver.now = if side == 0 || one_cause { region } else { NONE };
                let id = (solver.constraints)
                    .register(receivers[side], rule, solver.now)
                    .0;
                solver.site = side as u32;
                solver.now = region;
                solver.requester(id);
                solver.subscribe(receivers[side], id);
                ids.push(id);
            }
            (solver.now, solver.site) = (NONE, NONE);
            let list = solver.words.list;
            for _ in 0..OBJECTS {
                let object = solver.object(Kind::Container, list, NONE);
                solver.add(receivers[0], object);
            }
            solver.settle();
            if one_result {
                solver.merge(results[0], results[1]);
            }
            let before = solver.fed;
            solver.merge(receivers[0], receivers[1]);
            solver.settle();
            let joined = one_result && one_cause;
            assert_eq!(solver.constraints.twins(), usize::from(joined));
            let fed = if joined { 0 } else { OBJECTS as u64 };
            assert_eq!(solver.fed - before, fed);
            // Both statements still get what the remaining rules find.
            let late = solver.object(Kind::Container, list, NONE);
            let rest = solver.cell(late, solver.words.rest);
            solver.add(rest, ANY);
            solver.add(receivers[0], late);
            solver.settle();
            for result in results {
                assert!(solver.sets.contains(solver.root(result), ANY));
            }
            solver.origin = Some(effects::Origin::Watch(ids[0]));
            solver.unlistable(ImportCause::Target);
            solver.origin = Some(effects::Origin::Watch(ids[1]));
            solver.unlistable(ImportCause::Anchor);
            solver.origin = None;
            solver.settle();
            let reached = |site, cause| {
                (solver.effects.sites())
                    .any(|(at, found)| at == Some((module as u32, site)) && found == cause)
            };
            assert!(reached(0, ImportCause::Target) && reached(1, ImportCause::Anchor));
            assert_eq!(reached(1, ImportCause::Target), joined);
            assert!(!reached(0, ImportCause::Anchor));
        }
    }

    /// The rule that waited for a default needs one object. The later ones
    /// reach the call by the edge of the default, and only the open marker
    /// still has an effect of its own.
    #[test]
    fn a_finished_rule_takes_no_more_objects_and_loses_no_result() {
        use crate::flow::solve::image::tests::Program;
        const OBJECTS: u64 = 600;
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            let mut sources = Program("def pick(x): return x\n");
            let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
            solver.solve(&["__main__".to_owned()]);
            let module = (solver.modules.iter())
                .position(|module| solver.names.text(module.name) == "__main__")
                .unwrap();
            let function = (solver.kind.iter())
                .position(|&kind| kind == Kind::Function)
                .unwrap() as u32;
            let (callee, dst, other) = (solver.value(), solver.value(), solver.value());
            solver.add(callee, function);
            (solver.now, solver.site) = (solver.modules[module].region, 0);
            solver.call(callee, Run::default(), dst, NONE);
            (solver.now, solver.site) = (NONE, NONE);
            solver.settle();
            let default = (solver.constraints.iter())
                .find_map(|(value, rule)| {
                    matches!(rule, Constraint::Rebind(call)
                        if solver.call_sites.operands(call.site).dst == dst)
                    .then_some(value)
                })
                .expect("the call waits for a default");
            let list = solver.words.list;
            let object = |solver: &mut Solver<'_>, value| {
                let object = solver.object(Kind::Container, list, NONE);
                solver.add(value, object);
                object
            };
            let (finishes, unfed) = (solver.constraints.finishes(), solver.constraints.unfed());
            object(&mut solver, default);
            solver.settle();
            assert_eq!(solver.constraints.finishes(), finishes + 1);
            assert_eq!(solver.constraints.unfed(), unfed);
            // Defaults bound after the call, then a merge of the parameter.
            let late: Vec<_> = (0..OBJECTS).map(|_| object(&mut solver, default)).collect();
            solver.settle();
            assert_eq!(solver.constraints.unfed(), unfed + OBJECTS);
            let merged = object(&mut solver, other);
            solver.settle();
            solver.merge(default, other);
            solver.settle();
            assert_eq!(solver.constraints.unfed(), unfed + OBJECTS + 1);
            for object in late.into_iter().chain([merged]) {
                assert!(solver.sets.contains(solver.root(dst), object), "{order:?}");
            }
            let open = |solver: &Solver<'_>| {
                (solver.effects.sites())
                    .any(|(at, cause)| at == Some((module as u32, 0)) && cause == ImportCause::Open)
            };
            assert!(!open(&solver), "{order:?}");
            solver.open(default);
            solver.settle();
            assert!(open(&solver), "{order:?}");
            assert_eq!(solver.constraints.finishes(), finishes + 1);
        }
    }

    #[test]
    fn projected_words_preserve_original_poll_boundaries() {
        use transfer::Filter;
        let mut masks = [transfer::OperandMask::default(); 4];
        let bits = 1 | (1u64 << 21) | (1u64 << 63);
        for high in [0, 3] {
            for (pos, kind) in [(0, Kind::Star), (21, Kind::Class), (63, Kind::Text)] {
                let actual = if high == 0 { kind } else { Kind::Container };
                masks[high].register(high * 64 + pos, actual, NONE);
            }
        }
        let mut remaining = 2;
        let mut pending = bits;
        let first = take_window(&mut pending, &mut remaining);
        assert_eq!(remaining, 0);
        assert_eq!(pending, 1u64 << 63);
        assert_eq!(masks[0].project(Filter::Text, first), 1);
        assert_eq!(masks[0].project(Filter::Text, pending), pending);
        assert_eq!(masks[3].project(Filter::Text, bits), 0);
        assert_eq!(masks[3].project(Filter::Containers, bits), bits);
    }

    #[test]
    fn binding_masks_account_for_open_and_closed_operands_separately() {
        let mut masks = [transfer::OperandMask::default(); 3];
        for (object, kind, b) in [
            (0, Kind::Star, NONE),
            (3, Kind::Bound, NONE),
            (63, Kind::Container, NONE),
            (65, Kind::Native, NONE),
            (68, Kind::Native, 3),
            (129, Kind::Function, NONE),
        ] {
            masks[object / 64].register(object, kind, b);
        }
        let mut rows = BindingRows::default();
        rows.partition(&masks, &[(0, 1 | 8 | 1 << 63), (1, 18), (2, 2)]);
        assert_eq!(rows.direct, [(0, 8 | 1 << 63), (1, 16)]);
        assert_eq!(rows.dispatch, [0, 65, 129]);
        assert_eq!((rows.closed, rows.projected), (3, 2));
        rows.partition(&masks, &[(0, 1 << 63)]);
        assert_eq!(rows.direct, [(0, 1 << 63)]);
        assert!(rows.dispatch.is_empty());
        assert_eq!((rows.closed, rows.projected), (1, 0));
    }

    #[test]
    fn directory_positions_survive_collisions_growth_and_recycling() {
        // All keys in this group share a starting bucket through capacity
        // 128. A stale directory in a reused slot would point outside
        // the new row or suppress an insertion.
        let hasher = BuildHasherDefault::<crate::flow::IntHasher>::default();
        let colliding: Vec<u32> = (0..NONE)
            .filter(|&k| hasher.hash_one(k) & 255 == 0)
            .take(128)
            .collect();
        let mut graph = CopyEdges::default();
        graph.grow(4);
        for src in 0..2 {
            for &key in &colliding {
                assert!(!graph.contains(src, key));
                assert!(graph.insert(src, key));
                assert!(graph.contains(src, key));
                assert!(!graph.insert(src, key));
            }
            assert_eq!(graph.targets(src), colliding);
        }
        graph.retire(0);
        let reserved = graph.bytes();
        for &key in colliding.iter().rev() {
            assert!(graph.insert(2, key));
        }
        assert_eq!(graph.bytes(), reserved);
        assert!(graph.targets(0).is_empty());
        for &key in &colliding {
            assert!(!graph.contains(0, key));
            assert!(graph.contains(1, key));
            assert!(graph.contains(2, key));
        }
        assert_eq!(graph.targets(1), colliding);
        assert!(graph.targets(2).iter().rev().eq(&colliding));

        // Exercise the last one-based position in both narrow formats
        // and promotion to a full word, including duplicates at capacity.
        let mut expected = Vec::new();
        for i in 0..=65536u32 {
            let target = NONE - 1 - i;
            expected.push(target);
            assert!(graph.insert(3, target));
            assert!(graph.contains(3, target));
            assert!(!graph.insert(3, target));
            if expected.len().is_power_of_two() {
                assert_eq!(graph.targets(3), expected);
            }
        }
        assert_eq!(graph.targets(3), expected);
        for &target in &expected {
            assert!(graph.contains(3, target));
            assert!(!graph.insert(3, target));
        }
        assert_eq!(
            EdgeRow {
                slot: 0,
                len: u32::MAX
            }
            .band(),
            32
        );
    }
}
