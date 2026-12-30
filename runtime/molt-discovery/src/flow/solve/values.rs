//! Worklist values, copy edges, cycle contraction and watcher delivery.

use super::*;
use sets::Growth;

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
        column.reserve_exact(target - column.len());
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

    /// Probe a wide row, recording the next position if there is space.
    /// A full row only tests membership before growing. Triangular probing
    /// visits every bucket modulo a power of two. At least half are empty.
    fn record(keys: &[u32], table: &mut [u32], bits: u32, target: u32, capacity: usize) -> bool {
        use std::hash::{BuildHasher, BuildHasherDefault};
        let hash = BuildHasherDefault::<crate::flow::IntHasher>::default().hash_one(target);
        let mask = 2 * capacity - 1;
        let mut bucket = hash as usize & mask;
        let mut step = 1;
        loop {
            // A bit address can exceed usize on a 32-bit host even
            // when the word containing it fits comfortably.
            let bit = bucket as u64 * u64::from(bits);
            let word = &mut table[(bit / 32) as usize];
            let shift = bit % 32;
            let position = (*word >> shift) & (u32::MAX >> (u32::BITS - bits));
            if position == 0 {
                if keys.len() < capacity {
                    *word |= (keys.len() as u32 + 1) << shift;
                }
                return true;
            }
            if keys[position as usize - 1] == target {
                return false;
            }
            bucket = (bucket + step) & mask;
            step += 1;
        }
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
    /// A distinct nonzero stamp marks vertices whose entire reachable
    /// copy graph is acyclic. Zero means no certificates are live.
    closed: u32,
}

impl CycleSearch {
    fn begin(&mut self, count: usize, first: u32, remaining: u32) {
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
        self.parent.extend(self.parent.len() as u32..length as u32);
        self.sets.grow(length);
        self.queued.resize(length, Pending::Idle);
        self.edges.grow(length);
        self.watchers.resize(length, NONE);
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
        let state = &mut self.queued[value as usize];
        if *state == Pending::Escape {
            return;
        }
        if value == self.held_values || self.sets.delta(value).is_open() {
            *state = Pending::Escape;
            self.escapes.push_back(value);
        } else if *state == Pending::Idle {
            *state = Pending::Copy;
            if self.options.order == WorkOrder::Newest {
                self.queue.push_front(value);
            } else {
                self.queue.push_back(value);
            }
        }
    }

    /// After process escape every concrete object arrives at its producer.
    /// STAR and ANY are abstract sentinels, so wait for both before
    /// discarding input edges to this sink.
    fn complete_sink(&self) -> bool {
        self.state_held
            && self
                .sets
                .full(self.held_values)
                .first()
                .is_some_and(|(word, bits)| word == 0 && bits & 3 == 3)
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
        let sink = if self.state_held {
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
        }
        self.edge_counts[family] += 1;
        let mut copied = std::mem::take(&mut self.copied);
        copied.clear();
        copied.extend(self.sets.full(src).iter());
        self.join(dst, &copied);
        self.copied = copied;
        given
    }

    pub(super) fn watch(&mut self, value: u32, constraint: Constraint) -> Given {
        let value = self.find(value);
        let (index, fresh) = self.constraints.insert_full((value, constraint));
        let id = u32::try_from(index).expect("watcher ID overflow");
        self.requester(id);
        if !fresh {
            return Given::to(constraint.result().unwrap_or(self.void));
        }
        self.constraint_cause.push(self.now);
        self.done.push(0);
        self.subscribe(value, id)
    }

    /// Connect another source of deltas to an existing reader. The reader
    /// keeps its receiver, effect site, and history across every subscription.
    pub(super) fn subscribe(&mut self, value: u32, id: u32) -> Given {
        let constraint = self.constraints[id as usize].1;
        let given = Given::to(constraint.result().unwrap_or(self.void));
        self.links.push((id, self.watchers[value as usize]));
        self.watchers[value as usize] = self.links.len() as u32 - 1;
        // The queued delta reaches the new watcher; give it the rest now.
        let (mut seen, mut members) = (Vec::new(), Vec::new());
        self.sets.seen(value, &mut seen);
        // A projection can install another projection on the very same
        // delivered value. Flat argument lists must not grow the call stack.
        if !seen.is_empty()
            && matches!(
                constraint,
                Constraint::First { .. }
                    | Constraint::Resume { .. }
                    | Constraint::Keyword { .. }
                    | Constraint::ImportPack(..)
                    | Constraint::ImportSpread(_)
            )
        {
            self.missed.push(([Vec::new(), vec![id]], seen));
            return given;
        }
        sets::members(&seen, &mut members);
        self.feed(id, &seen, &members);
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
        self.cycle_tried.insert((src, dst));
        let degree = self.edges.rows[dst as usize].len;
        if degree == 0 || self.cycle_search.is_closed(dst) {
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
    }

    /// The payloads of a linked list.
    pub(super) fn list(&self, mut at: u32) -> impl Iterator<Item = u32> + '_ {
        std::iter::from_fn(move || {
            if at == NONE {
                return None;
            }
            let (payload, next) = self.links[at as usize];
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

    /// Give the edges and the constraints of one side of a merge what only
    /// the other side saw.
    pub(super) fn catch_up(&mut self) -> bool {
        let Some(([edges, watchers], news)) = self.missed.pop() else {
            return false;
        };
        for target in edges {
            self.join(target, &news);
        }
        if watchers.is_empty() {
            return true;
        }
        let mut members = Vec::new();
        sets::members(&news, &mut members);
        for constraint in watchers {
            self.feed(constraint, &news, &members);
        }
        true
    }

    /// Project each delivery against the reader's current receiver. Its
    /// spellings can arrive from a private row that stays closed even when
    /// a merge has opened the value that the operation actually reads.
    pub(super) fn feed(&mut self, id: u32, chunks: &[Chunk], members: &[u32]) {
        let (receiver, constraint) = self.constraints[id as usize];
        let value = self.find(receiver);
        self.fed += members.len() as u64;
        let open = self.sets.full(value).is_open()
            && ![self.root(self.held_values), self.root(self.allocated)].contains(&value);
        let bind = match constraint {
            Constraint::Bind { dst, .. } => Some(dst),
            _ => None,
        };
        let plain = |this: &Self, high: u32| this.plain.get(high as usize).copied().unwrap_or(0);
        if let Some(dst) = bind {
            // Most of what a lookup finds binds to itself, so it goes to the
            // result as one set.
            if dst != self.void {
                let mut same = std::mem::take(&mut self.copied);
                same.clear();
                same.extend(
                    chunks
                        .iter()
                        .map(|&(high, bits)| (high, bits & plain(self, high)))
                        .filter(|row| row.1 != 0),
                );
                if !same.is_empty() {
                    self.join(dst, &same);
                }
                self.copied = same;
            }
        }
        for &object in members {
            if bind.is_some() && plain(self, object >> 6) >> (object & 63) & 1 == 1 {
                continue;
            }
            self.apply(id, constraint, object, open && object != STAR);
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
        // Each side still has to see what only the other side saw. What
        // neither saw is the news of the merged value.
        let (of_gone, of_keep) = self.sets.merge(keep, gone);
        let edges: Vec<_> = self.edges.targets(gone).iter().rev().copied().collect();
        let mut watchers = Vec::new();
        let mut at = self.watchers[gone as usize];
        while at != NONE {
            watchers.push(at);
            at = self.links[at as usize].1;
        }
        if !of_gone.is_empty() {
            let news = [
                self.edges.targets(keep).iter().rev().copied().collect(),
                self.list(self.watchers[keep as usize]).collect(),
            ];
            self.missed.push((news, of_gone));
        }
        if !of_keep.is_empty() {
            let news = [
                edges.clone(),
                watchers
                    .iter()
                    .map(|&at| self.links[at as usize].0)
                    .collect(),
            ];
            self.missed.push((news, of_keep));
        }
        // The retired source can never be admitted again. Both histories
        // have already captured their recipients, including any self edges.
        self.edges.retire(gone);
        for dst in edges {
            let target = self.find(dst);
            if target != keep {
                // Keep the key at transfer time. A later contraction can
                // change its representative, just as for a new copy edge.
                self.edges.insert(keep, target);
            }
        }
        for at in watchers {
            // One subscription per original input. Preserve both histories
            // when their values coalesce after a cycle.
            self.links[at as usize].1 = self.watchers[keep as usize];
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
                assert!(graph.insert(src, key));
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
        assert_eq!(graph.targets(1), colliding);
        assert!(graph.targets(2).iter().rev().eq(&colliding));

        // Exercise the last one-based position in both narrow formats
        // and promotion to a full word, including duplicates at capacity.
        let mut expected = Vec::new();
        for i in 0..=65536u32 {
            let target = NONE - 1 - i;
            expected.push(target);
            assert!(graph.insert(3, target));
            assert!(!graph.insert(3, target));
            if expected.len().is_power_of_two() {
                assert_eq!(graph.targets(3), expected);
            }
        }
        assert_eq!(graph.targets(3), expected);
        for &target in &expected {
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
