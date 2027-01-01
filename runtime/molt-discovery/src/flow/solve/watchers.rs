//! A rule keeps its insertion ID and registration receiver across merges.
//! Only delivery resolves the receiver's current representative.

use super::{CallSiteId, Constraint, IntMap, Invocation};
use crate::flow::IntHasher;
use crate::flow::room::{Table, admit, buckets, room};
use hashbrown::HashTable;
use hashbrown::hash_table::Entry;
use std::hash::{BuildHasher, BuildHasherDefault};

type Key = (u32, Constraint);

/// Callees at one call site arrive in runs of object IDs. Retain one
/// membership word per occupied group. The origin is an insertion ID,
/// never a position in this directory or a function/receiver projection.
#[derive(Default)]
pub(super) struct Dispatches {
    count: usize,
    groups: super::IntMap<(CallSiteId, u32), DispatchGroup>,
    rows: Vec<[u32; u32::BITS as usize]>,
}

struct DispatchGroup {
    present: u32,
    origins: Origins,
}

#[derive(Clone, Copy)]
enum Origins {
    /// The nth set bit has ID first + n, even when objects have gaps.
    Ranked(u32),
    /// Insertion broke rank order or another group took the next ID.
    Indexed(u32),
}

impl Dispatches {
    pub(super) fn len(&self) -> usize {
        self.count
    }

    pub(super) fn bytes(&self) -> usize {
        self.groups.capacity() * (size_of::<((CallSiteId, u32), DispatchGroup)>() + 1)
            + self.rows.capacity() * size_of::<[u32; u32::BITS as usize]>()
    }

    pub(super) fn register(&mut self, site: CallSiteId, object: u32) -> (u32, bool) {
        let slot = object % u32::BITS;
        let bit = 1u32 << slot;
        let next = self.len();
        room(Table::Dispatches, &mut self.groups, 1);
        let group = self
            .groups
            .entry((site, object / u32::BITS))
            .or_insert_with(|| DispatchGroup {
                present: 0,
                origins: Origins::Ranked(u32::try_from(next).expect("dispatch ID overflow")),
            });
        let present = group.present;
        if present & bit != 0 {
            let id = match group.origins {
                Origins::Ranked(first) => first + (present & (bit - 1)).count_ones(),
                Origins::Indexed(index) => self.rows[index as usize][slot as usize],
            };
            return (id, false);
        }
        let id = u32::try_from(next).expect("dispatch ID overflow");
        if let Origins::Ranked(first) = group.origins
            && (present >= bit || id - first != present.count_ones())
        {
            // Relocate only the lookup, never the origin. Earlier readers
            // can still be queued against any of these exact IDs.
            let index = u32::try_from(self.rows.len()).expect("dispatch row overflow");
            let mut row = [0; u32::BITS as usize];
            let mut bits = present;
            let mut origin = first;
            while bits != 0 {
                row[bits.trailing_zeros() as usize] = origin;
                origin += 1;
                bits &= bits - 1;
            }
            room(Table::Dispatches, &mut self.rows, 1);
            self.rows.push(row);
            group.origins = Origins::Indexed(index);
        }
        if let Origins::Indexed(index) = group.origins {
            self.rows[index as usize][slot as usize] = id;
        }
        group.present |= bit;
        self.count += 1;
        (id, true)
    }
}

#[cfg(test)]
#[test]
fn dispatches_preserve_each_pair_through_growth_and_replay() {
    let mut registry = Dispatches::default();
    let mut order = Vec::new();
    // A sparse ascending run uses rank, then promotes on a late gap.
    for obj in [0, 2, 8, 31, 1] {
        let index = order.len() as u32;
        assert_eq!(registry.register(CallSiteId(3), obj), (index, true));
        assert_eq!(registry.register(CallSiteId(3), obj), (index, false));
        order.push((CallSiteId(3), obj));
    }
    assert_eq!(registry.rows.len(), 1);
    for step in 0..1024_u32 {
        let object = step.wrapping_mul(37) & 1023;
        for s in [2, 0, 1] {
            let site = CallSiteId(s);
            let obj = if s == 1 { u32::MAX - object } else { object };
            let expected = order.len() as u32;
            assert_eq!(registry.register(site, obj), (expected, true));
            assert_eq!(registry.register(site, obj), (expected, false));
            order.push((site, obj));
        }
    }
    for (index, &(site, object)) in order.iter().enumerate().rev() {
        assert_eq!(registry.register(site, object), (index as u32, false));
    }
    assert_eq!(registry.len(), order.len());
}

/// Watchers and delayed field reads both use lists of (payload, next).
/// IDs survive splices and remain consecutive across blocks. Only the
/// directory and the first, initially small block ever need to grow.
type Link = (u32, u32);

#[derive(Default)]
pub(super) struct Subscriptions {
    blocks: Vec<Vec<Link>>,
    next: u32,
}

impl Subscriptions {
    pub(super) fn prepend(&mut self, head: &mut u32, payload: u32) {
        let id = self.next;
        let next = id.checked_add(1).expect("subscription ID overflow");
        let index = id as usize;
        if index.is_multiple_of(BLOCK) {
            self.blocks.push(Vec::with_capacity(index.min(BLOCK)));
        }
        self.blocks[index / BLOCK].push((payload, *head));
        self.next = next;
        *head = id;
    }

    pub(super) fn get(&self, id: u32) -> Link {
        self.blocks[id as usize / BLOCK][id as usize % BLOCK]
    }

    pub(super) fn relink(&mut self, id: u32, next: u32) {
        self.blocks[id as usize / BLOCK][id as usize % BLOCK].1 = next;
    }

    pub(super) fn bytes(&self) -> usize {
        self.blocks.capacity() * size_of::<Vec<Link>>()
            + self.blocks.iter().map(Vec::capacity).sum::<usize>() * size_of::<Link>()
    }
}

/// Readers are numbered in registration order even when their operands
/// have different widths. A call needs only its site. A default retry
/// also names the callee. A binding names both receiver and class.
#[derive(Clone, Copy)]
enum Operation {
    Call(CallSiteId),
    Rebind(u32),
    Bind(u32),
    Transfer(u32),
}

#[derive(Clone, Copy)]
struct Binding {
    receiver: u32,
    class: u32,
    dst: u32,
    from: u32,
}

#[derive(Default)]
struct Operands {
    retries: Column<Invocation>,
    bindings: Column<Binding>,
    transfers: Column<Constraint>,
}

impl Operands {
    fn store(&mut self, rule: Constraint) -> Operation {
        match rule {
            Constraint::Call { site } => Operation::Call(site),
            Constraint::Rebind(call) => Operation::Rebind(self.retries.push(call)),
            Constraint::Bind {
                receiver,
                class,
                dst,
                from,
            } => Operation::Bind(self.bindings.push(Binding {
                receiver,
                class,
                dst,
                from,
            })),
            transfer => Operation::Transfer(self.transfers.push(transfer)),
        }
    }

    fn load(&self, operation: Operation) -> Constraint {
        match operation {
            Operation::Call(site) => Constraint::Call { site },
            Operation::Rebind(id) => Constraint::Rebind(self.retries.get(id)),
            Operation::Bind(id) => {
                let Binding {
                    receiver,
                    class,
                    dst,
                    from,
                } = self.bindings.get(id);
                Constraint::Bind {
                    receiver,
                    class,
                    dst,
                    from,
                }
            }
            Operation::Transfer(id) => self.transfers.get(id),
        }
    }

    fn bytes(&self) -> usize {
        self.retries.bytes() + self.bindings.bytes() + self.transfers.bytes()
    }
}

struct Watcher {
    receiver: u32,
    operation: Operation,
    /// The region that installed the rule.
    cause: u32,
}

/// Rehashing the directory reads only these two words. A tag match
/// still requires equality of the receiver and the entire rule.
struct WatchSlot {
    tag: u32,
    id: u32,
}

impl WatchSlot {
    fn hash(tag: u32) -> u64 {
        BuildHasherDefault::<IntHasher>::default().hash_one(tag)
    }
}

// Keep complete blocks in place as the index grows. Only the last
// block can have spare rows. A small solve grows within that block.
const BLOCK: usize = 1024;

/// Stable positions across growth. Only the directory and the first
/// partially filled block ever need to move.
pub(super) struct Column<T> {
    blocks: Vec<Vec<T>>,
}

impl<T> Default for Column<T> {
    fn default() -> Self {
        Self { blocks: Vec::new() }
    }
}

impl<T> Column<T> {
    pub(super) fn len(&self) -> usize {
        self.blocks
            .last()
            .map_or(0, |tail| (self.blocks.len() - 1) * BLOCK + tail.len())
    }

    pub(super) fn push(&mut self, value: T) -> u32 {
        let next = self.len();
        let id = u32::try_from(next).expect("column overflow");
        if next.is_multiple_of(BLOCK) {
            self.blocks.push(Vec::with_capacity(next.min(BLOCK)));
        }
        self.blocks[next / BLOCK].push(value);
        id
    }

    fn at(&self, id: u32) -> &T {
        &self.blocks[id as usize / BLOCK][id as usize % BLOCK]
    }

    pub(super) fn at_mut(&mut self, id: u32) -> &mut T {
        &mut self.blocks[id as usize / BLOCK][id as usize % BLOCK]
    }

    pub(super) fn bytes(&self) -> usize {
        self.blocks.capacity() * size_of::<Vec<T>>()
            + self.blocks.iter().map(Vec::capacity).sum::<usize>() * size_of::<T>()
    }
}

impl<T: Copy> Column<T> {
    pub(super) fn get(&self, id: u32) -> T {
        *self.at(id)
    }
}

/// Sort progress belongs to a registration ID, including a snapshot.
/// Most watchers never discharge a whole sort. Keep those reads cheap
/// and allocate 512 bytes at a time on the first positive result.
const MASKS: usize = 64;
type Progress = [u64; MASKS];

#[derive(Default)]
pub(super) struct Watchers {
    progress: Vec<Option<Box<Progress>>>,
    rows: Column<Watcher>,
    operands: Operands,
    index: HashTable<WatchSlot>,
    /// The rules that no delivery feeds: a twin does the work, or it is done.
    idle: Bits,
    twins: usize,
    /// The idle rules that did all of their work.
    finished: Bits,
    /// The finished rules that the open marker has not reached.
    waiting: Bits,
    finishes: usize,
    /// How many finished rules a finished rule on a list stands for.
    stands_for: IntMap<u32, u32>,
    unfed: u64,
}

/// What a delivery still owes a rule that is idle.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Idle {
    /// An equal rule of the same value has the work.
    Joined,
    /// Each object is known to change nothing.
    Finished,
    /// As `Finished`, but the open marker still has its effect.
    Waiting,
}

/// One bit per registration ID.
#[derive(Default)]
struct Bits(Vec<u64>);

impl Bits {
    fn has(&self, id: u32) -> bool {
        (self.0.get(id as usize / 64)).is_some_and(|word| word >> (id % 64) & 1 != 0)
    }

    /// Return whether the bit was new.
    fn insert(&mut self, id: u32) -> bool {
        let (word, bit) = (id as usize / 64, 1u64 << (id % 64));
        if self.0.len() <= word {
            self.0.resize(word + 1, 0);
        }
        let fresh = self.0[word] & bit == 0;
        self.0[word] |= bit;
        fresh
    }

    fn remove(&mut self, id: u32) {
        if let Some(word) = self.0.get_mut(id as usize / 64) {
            *word &= !(1 << (id % 64));
        }
    }

    fn bytes(&self) -> usize {
        self.0.capacity() * size_of::<u64>()
    }
}

impl Watchers {
    /// The rule never runs again. Its twin stays on the list of the value.
    pub(super) fn join(&mut self, id: u32) {
        self.twins += usize::from(self.idle.insert(id));
    }

    /// The rule did all of its work: no later object can add to it. `marker`:
    /// the open marker reached it. Without that the rule stays on its list,
    /// because the marker has an effect of its own. Call this before the last
    /// work, which can reenter. Return whether the rule was not done before.
    pub(super) fn finish(&mut self, id: u32, marker: bool) -> bool {
        let fresh = self.finished.insert(id);
        if fresh {
            self.idle.insert(id);
            self.finishes += 1;
        }
        if marker {
            self.waiting.remove(id);
        } else if fresh {
            self.waiting.insert(id);
        }
        fresh
    }

    pub(super) fn idle(&self, id: u32) -> Option<Idle> {
        if !self.idle.has(id) {
            None
        } else if !self.finished.has(id) {
            Some(Idle::Joined)
        } else if self.waiting.has(id) {
            Some(Idle::Waiting)
        } else {
            Some(Idle::Finished)
        }
    }

    pub(super) fn is_finished(&self, id: u32) -> bool {
        self.finished.has(id)
    }

    /// Rules that finished. Observation, and a cheap sign of a new one.
    pub(super) fn finishes(&self) -> usize {
        self.finishes
    }

    /// Objects that finished rules did not get.
    pub(super) fn unfed(&self) -> u64 {
        self.unfed
    }

    pub(super) fn spare(&mut self, id: u32, objects: u64) {
        let rules = self.stands_for.get(&id).copied().unwrap_or(1);
        self.unfed += u64::from(rules) * objects;
    }

    /// `gone` leaves its list, and `kept` counts for both from here on.
    pub(super) fn stand_for(&mut self, kept: u32, gone: u32) {
        let more = self.stands_for.remove(&gone).unwrap_or(1);
        *self.stands_for.entry(kept).or_insert(1) += more;
    }

    pub(super) fn twins(&self) -> usize {
        self.twins
    }

    pub(super) fn register(&mut self, receiver: u32, rule: Constraint, cause: u32) -> (u32, bool) {
        let key = (receiver, rule);
        let tag = BuildHasherDefault::<IntHasher>::default().hash_one(key) as u32;
        self.intern(key, tag, cause)
    }

    fn intern(&mut self, key: Key, tag: u32, cause: u32) -> (u32, bool) {
        let request = buckets::<WatchSlot>(self.index.capacity(), 1);
        let grown = (self.index).try_reserve(1, |row| WatchSlot::hash(row.tag));
        admit(Table::Constraints, grown, || request);
        let rows = &self.rows;
        let operands = &self.operands;
        let slot = match self.index.entry(
            WatchSlot::hash(tag),
            |row| {
                if row.tag != tag {
                    return false;
                }
                let reader = rows.at(row.id);
                reader.receiver == key.0 && operands.load(reader.operation) == key.1
            },
            |row| WatchSlot::hash(row.tag),
        ) {
            Entry::Occupied(entry) => return (entry.get().id, false),
            Entry::Vacant(slot) => slot,
        };
        let id = Self::append(&mut self.rows, &mut self.operands, key, cause);
        slot.insert(WatchSlot { tag, id });
        (id, true)
    }

    /// A shared read has a separate effect origin and progress mask. It must
    /// never take the place of a live subscription on the same receiver.
    pub(super) fn snapshot(&mut self, value: u32, rule: Constraint, cause: u32) -> u32 {
        Self::append(&mut self.rows, &mut self.operands, (value, rule), cause)
    }

    fn append(
        rows: &mut Column<Watcher>,
        operands: &mut Operands,
        (receiver, rule): Key,
        cause: u32,
    ) -> u32 {
        rows.push(Watcher {
            receiver,
            operation: operands.store(rule),
            cause,
        })
    }

    /// Only a merged receiver can introduce an alias. Check its header
    /// before following an operand index during the fan-out scan.
    pub(super) fn aliased_read(&self, id: u32, parents: &[u32]) -> bool {
        let row = self.rows.at(id);
        parents[row.receiver as usize] != row.receiver
            && matches!(
                self.operands.load(row.operation),
                Constraint::Attribute { .. }
            )
    }

    pub(super) fn key(&self, id: u32) -> Key {
        let row = self.rows.at(id);
        (row.receiver, self.operands.load(row.operation))
    }

    pub(super) fn cause(&self, id: u32) -> u32 {
        self.rows.at(id).cause
    }

    /// Unwritten masks are zero. A read cannot grow the table.
    pub(super) fn done(&self, id: u32) -> u64 {
        let at = id as usize;
        match self.progress.get(at / MASKS) {
            Some(Some(page)) => page[at % MASKS],
            _ => 0,
        }
    }

    /// Join newly discharged sorts into the current mask. A nested
    /// transfer can already have made progress since the caller read it.
    /// Return whether any bit was new.
    pub(super) fn mark(&mut self, id: u32, sorts: u64) -> bool {
        if sorts == 0 {
            return false;
        }
        let at = id as usize;
        let page = at / MASKS;
        if self.progress.len() <= page {
            self.progress.resize_with(page + 1, || None);
        }
        let block = self.progress[page].get_or_insert_with(|| Box::new([0; MASKS]));
        let mask = &mut block[at % MASKS];
        let old = *mask;
        *mask |= sorts;
        *mask != old
    }

    pub(super) fn bytes(&self) -> usize {
        self.rows.bytes()
            + self.operands.bytes()
            + self.progress.capacity() * size_of::<Option<Box<Progress>>>()
            + self.progress.iter().flatten().count() * size_of::<Progress>()
            + self.index.allocation_size()
            + self.idle.bytes()
            + self.finished.bytes()
            + self.waiting.bytes()
            + self.stands_for.capacity() * (size_of::<(u32, u32)>() + 1)
    }

    #[cfg(test)]
    pub(super) fn iter(&self) -> impl Iterator<Item = Key> {
        self.rows
            .blocks
            .iter()
            .flatten()
            .map(|row| (row.receiver, self.operands.load(row.operation)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscriptions_keep_order_and_payloads_across_splices() {
        let mut links = Subscriptions::default();
        let mut head = super::super::NONE;
        let n = (BLOCK * 3 + 5) as u32;
        for id in 0..n {
            links.prepend(&mut head, u32::MAX - id);
            assert_eq!(head, id);
        }
        let first = BLOCK as u32;
        let boundary = links.get(first).1;
        assert_eq!(boundary, first - 1);
        links.relink(first, 0);
        while head != super::super::NONE {
            let (payload, next) = links.get(head);
            assert_eq!(payload, u32::MAX - head);
            assert_eq!(
                next,
                if head == first {
                    0
                } else {
                    head.wrapping_sub(1)
                }
            );
            head = next;
        }
        assert_eq!(links.get(boundary), (u32::MAX - boundary, boundary - 1));
        links.relink(first, boundary);
        assert_eq!(links.get(first).1, boundary);
    }

    #[test]
    fn masks_are_lazy_and_independent_across_pages_and_snapshots() {
        let mut rules = Watchers::default();
        let rule = Constraint::Contents { dst: 0 };
        for i in 0..(BLOCK * 3) as u32 {
            let (id, fresh) = rules.register(i, rule, 1);
            assert!(fresh);
            assert_eq!(id, i);
            assert_eq!(rules.done(id), 0);
            assert!(!rules.mark(id, 0));
        }
        assert_eq!(rules.progress.capacity(), 0);
        let shared = rules.snapshot(0, rule, 1);
        assert!(rules.mark(shared, u64::MAX));
        assert!(!rules.mark(shared, u64::MAX));
        assert_eq!(rules.done(0), 0);
        assert!(rules.mark(0, 1 << 63));
        assert!(rules.mark(0, 1));
        assert!(!rules.mark(0, 1 << 63));
        assert_eq!(rules.done(0), 1 << 63 | 1);
        assert_eq!(rules.done(shared), u64::MAX);
        let edge = MASKS as u32;
        assert!(rules.mark(edge - 1, 3));
        assert_eq!(rules.done(edge), 0);
        assert_eq!(rules.progress.iter().flatten().count(), 2);
        assert!(rules.mark(edge, 5));
        assert!(rules.mark(edge - 1, u64::MAX));
        assert!(!rules.mark(edge - 1, u64::MAX));
        assert_eq!(rules.done(edge), 5);
        assert_eq!(rules.progress.iter().flatten().count(), 3);
        assert_eq!(rules.register(0, rule, 2), (0, false));
        assert_eq!(rules.done(0), 1 << 63 | 1);
    }

    #[test]
    fn sort_progress_matches_dense_union_in_adversarial_order() {
        let mut rules = Watchers::default();
        let n = BLOCK * 4;
        let mut dense = vec![0u64; n];
        for i in 0..n as u32 {
            assert_eq!(rules.snapshot(i, Constraint::Contents { dst: i }, 0), i);
        }
        for step in 0..n * 9 {
            let at = (step * 2711) % n;
            let bit = 1u64.rotate_left((step / 17) as u32);
            let before = dense[at];
            dense[at] |= bit;
            assert_eq!(rules.mark(at as u32, bit), dense[at] != before);
            assert_eq!(rules.done(at as u32), dense[at]);
        }
        for (i, &expected) in dense.iter().enumerate() {
            assert_eq!(rules.done(i as u32), expected);
        }
    }

    #[test]
    fn colliding_rules_keep_their_origin_and_progress_across_growth() {
        let mut rules = Watchers::default();
        let key = |receiver, dst| (receiver, Constraint::Contents { dst });
        // Force a tag collision on each component of the registration key.
        let keys = [key(0, 1), key(0, 2), key(1, 1)];
        for (i, &item) in keys.iter().enumerate() {
            let (id, fresh) = rules.intern(item, 0, 9);
            assert!(fresh);
            assert_eq!(id as usize, i);
            assert!(rules.mark(id, 1 << i));
        }
        for dst in 0..BLOCK as u32 {
            let (id, fresh) = rules.register(2, Constraint::Contents { dst }, 10);
            assert!(fresh);
            assert_eq!(id as usize, keys.len() + dst as usize);
        }
        for at in [BLOCK - 1, BLOCK] {
            let dst = (at - keys.len()) as u32;
            let (id, fresh) = rules.register(2, Constraint::Contents { dst }, 11);
            assert!(!fresh);
            assert_eq!(id as usize, at);
            assert_eq!(rules.key(id), key(2, dst));
            assert_eq!(rules.cause(id), 10);
            assert_eq!(rules.done(id), 0);
        }
        for (i, &item) in keys.iter().enumerate().rev() {
            let (id, fresh) = rules.intern(item, 0, 11);
            assert!(!fresh);
            assert_eq!(id as usize, i);
            assert_eq!(rules.key(id), item);
            assert_eq!(rules.cause(id), 9);
            assert_eq!(rules.done(id), 1 << i);
        }
    }
}
