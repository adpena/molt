//! One growing object set for each value, with the part that is still to move.
//!
//! A set is a sorted run in two columns sharing a single allocation index.
//! Search touches only 32-bit keys. Equality compares two primitive slices.
//! A batch that at least doubles a run buys a tighter fit. Smaller
//! increments keep room for growth. Identical transitions can share
//! immutable runs without sharing the state of their readers.

use std::num::NonZeroU32;

/// `(object >> 6, bits)`.
pub type Chunk = (u32, u64);

/// A join describes this offer, even if an older delta is still queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Growth {
    Unchanged,
    Members,
    /// The first arrival of the open marker also exposes prior members.
    Opened,
}

pub(super) const fn singleton(object: u32) -> Chunk {
    (object >> 6, 1 << (object & 63))
}

fn opens((index, bits): Chunk) -> bool {
    let (word, mask) = singleton(super::STAR);
    index == word && bits & mask != 0
}

// A block spans 64 bytes of indices. One counter per block costs
// four bytes per 192 bytes of word slots, before allocation slack.
const BLOCK: usize = 64 / size_of::<u32>();

/// The band ends at the next power of two. A class counts quanta
/// below that end. Even its smallest span exceeds half the band end,
/// so monotone growth within the allocation never changes the band.
#[derive(Clone, Copy)]
struct Row {
    // One-based so Pending::First needs no separate tag word.
    start: NonZeroU32,
    // A u32 object universe has at most 2^26 distinct word indices.
    // Two bits name the class. One indicates a boundary tag at start - 1.
    packed: u32,
}

impl Default for Row {
    fn default() -> Self {
        Self {
            start: NonZeroU32::MIN,
            packed: 0,
        }
    }
}

impl Row {
    fn allocated(offset: u32, length: usize, class: usize) -> Self {
        debug_assert!(length <= Self::LEN_MASK as usize && class < 4);
        Self {
            start: NonZeroU32::MIN
                .checked_add(offset)
                .expect("set allocation outside pool"),
            packed: length as u32 | ((class as u32) << 30),
        }
    }

    fn offset(self) -> usize {
        (self.start.get() - 1) as usize
    }

    const FRONT: u32 = 1 << 29;
    const LEN_MASK: u32 = Self::FRONT - 1;

    fn len(self) -> usize {
        (self.packed & Self::LEN_MASK) as usize
    }

    fn class(self) -> usize {
        (self.packed >> 30) as usize
    }

    fn quantum(upper: usize) -> usize {
        (upper / 8).max(BLOCK).min(upper)
    }

    fn span(upper: usize, class: usize) -> usize {
        upper - class * Self::quantum(upper)
    }

    fn capacity(self) -> usize {
        if self.len() == 0 {
            return 0;
        }
        Self::span(self.len().next_power_of_two(), self.class())
    }

    fn wide(self) -> bool {
        self.len() > BLOCK / 2
    }
}

/// The sparse index and bits of one set, in strictly increasing word
/// order. A value may be absent from the pool until its first insertion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WordRun<'a> {
    indices: &'a [u32],
    bits: &'a [u64],
}

impl<'a> WordRun<'a> {
    pub fn len(&self) -> usize {
        self.indices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    pub fn is_open(&self) -> bool {
        !self.is_empty() && opens((self.indices[0], self.bits[0]))
    }

    pub fn first(&self) -> Option<Chunk> {
        self.iter().next()
    }

    pub fn iter(self) -> impl ExactSizeIterator<Item = Chunk> + 'a {
        self.indices.iter().copied().zip(self.bits.iter().copied())
    }

    /// Visit set bits in object order, without materializing a member list.
    pub fn objects(self) -> impl Iterator<Item = u32> + 'a {
        self.iter().flat_map(word_members)
    }

    pub fn members(&self, out: &mut Vec<u32>) {
        out.clear();
        out.extend(self.objects());
    }

    pub fn to_vec(&self) -> Vec<Chunk> {
        self.iter().collect()
    }
}

/// The word columns and the value tables each share an address space.
/// Grow both partners by half to bound slack while keeping amortized
/// constant insertion. Only speculative growth may stop at the limit.
fn reserve_columns<A, B>(left: &mut Vec<A>, right: &mut Vec<B>, end: usize) {
    debug_assert_eq!(left.len(), right.len());
    let available = left.capacity().min(right.capacity());
    let width = size_of::<A>().max(size_of::<B>()).max(1);
    let limit = (u32::MAX as usize).min(isize::MAX as usize / width);
    assert!(end <= limit, "set columns exceed the row address space");
    if end > available {
        let target = available.saturating_add(available / 2).clamp(end, limit);
        // A move can keep both allocations live. Grow the larger
        // current allocation before its partner consumes more space.
        if right.capacity() * size_of::<B>() > left.capacity() * size_of::<A>() {
            right.reserve_exact(target - right.len());
            left.reserve_exact(target - left.len());
        } else {
            left.reserve_exact(target - left.len());
            right.reserve_exact(target - right.len());
        }
    }
}

/// Insertion rank in the old run and index in this offer.
#[derive(Clone, Copy)]
struct Gap {
    rank: u32,
    source: u32,
}

#[derive(Default)]
struct Pool {
    gaps: Vec<Gap>,
    extra_owners: Vec<u32>,
    indices: Vec<u32>,
    bits: Vec<u64>,
    free: [[Vec<u32>; 4]; 31],
}

impl Pool {
    fn run(&self, row: Row) -> WordRun<'_> {
        let start = row.offset();
        let end = start + row.len();
        WordRun {
            indices: &self.indices[start..end],
            bits: &self.bits[start..end],
        }
    }

    fn append(&mut self, capacity: usize) -> u32 {
        let start = self.indices.len();
        let end = start.checked_add(capacity).expect("set pool size overflow");
        reserve_columns(&mut self.indices, &mut self.bits, end);
        self.indices.resize(end, 0);
        self.bits.resize(end, 0);
        start as u32
    }

    fn relocate(&mut self, from: std::ops::Range<usize>, to: usize) {
        self.indices.copy_within(from.clone(), to);
        self.bits.copy_within(from, to);
    }

    fn duplicate(&mut self, row: Row) -> Row {
        let copy = self.allocate(row.len(), 0);
        let start = row.offset();
        self.relocate(start..start + row.len(), copy.offset());
        copy
    }

    /// Keep logical reads independent of where unused capacity sits.
    /// The last spare index before the live run holds the distance
    /// back to the physical allocation. No extra slot is allocated.
    fn base(&self, row: Row) -> usize {
        let start = row.offset();
        if row.packed & Row::FRONT != 0 {
            start - self.indices[start - 1] as usize
        } else {
            start
        }
    }

    fn place(&mut self, base: usize, start: usize, length: usize, class: usize) -> Row {
        let mut row = Row::allocated(start as u32, length, class);
        debug_assert!(base <= start && start + length <= base + row.capacity());
        if start != base {
            self.indices[start - 1] = (start - base) as u32;
            row.packed |= Row::FRONT;
        }
        row
    }

    /// Each wide allocation occupies at least one block. Only physical
    /// bases, not moving logical starts, uniquely identify their blocks.
    fn owner_slot(&self, row: Row) -> Option<usize> {
        row.wide().then(|| self.base(row) / BLOCK)
    }

    fn retain(&mut self, row: Row) -> Row {
        let Some(slot) = self.owner_slot(row) else {
            return self.duplicate(row);
        };
        if slot >= self.extra_owners.len() {
            self.extra_owners.resize(slot + 1, 0);
        }
        let count = &mut self.extra_owners[slot];
        *count = count.checked_add(1).expect("too many owners of a set run");
        row
    }

    fn extra(&self, row: Row) -> u32 {
        self.owner_slot(row)
            .and_then(|slot| self.extra_owners.get(slot))
            .copied()
            .unwrap_or(0)
    }

    fn admits(&self, row: Row, words: usize) -> bool {
        row.len() <= words || !row.wide() || self.extra(row) > 0
    }

    /// A short offer may split an existing group. Never use it to
    /// compare whole unrelated runs, or move the last owner to the new
    /// group. That would let two lockstep appends copy their entire
    /// growing history each time. One of the extra owners is the saved
    /// input. A second one must remain after moving the current reader.
    fn matches(&self, before: Row, current: Row, words: usize) -> bool {
        if before.len() != current.len() {
            return false;
        }
        if before.len() > words && before.wide() {
            return before.start == current.start && self.extra(before) >= 2;
        }
        before.start == current.start || self.run(before) == self.run(current)
    }

    fn release(&mut self, row: Row) {
        if let Some(slot) = self.owner_slot(row)
            && let Some(n) = self.extra_owners.get_mut(slot)
            && *n != 0
        {
            *n -= 1;
            return;
        }
        if row.len() != 0 {
            let band = row.len().next_power_of_two().trailing_zeros() as usize;
            let base = self.base(row);
            self.free[band][row.class()].push(base as u32);
        }
    }

    /// A batch at least as large as the old row pays for a tighter fit.
    fn allocate(&mut self, length: usize, previous: usize) -> Row {
        assert!(length <= Row::LEN_MASK as usize, "set row length overflow");
        if length == 0 {
            return Row::default();
        }
        let upper = length.next_power_of_two();
        let band = upper.trailing_zeros() as usize;
        let preferred = if length - previous >= previous {
            (upper - length) / Row::quantum(upper)
        } else {
            0
        };
        let (class, start) = (0..=preferred)
            .rev()
            .find_map(|c| self.free[band][c].pop().map(|start| (c, start)))
            .unwrap_or_else(|| (preferred, self.append(Row::span(upper, preferred))));
        let front = (Row::span(upper, class) - length) / 2;
        self.place(start as usize, start as usize + front, length, class)
    }

    /// Merge an ordered batch into a run. Only a set with readers
    /// needs to record which bits changed for later delivery.
    fn absorb(
        &mut self,
        row: &mut Row,
        offered: &[Chunk],
        mut fresh: Option<&mut Vec<Chunk>>,
    ) -> Growth {
        if let Some(out) = &mut fresh {
            out.clear();
        }
        if self.extra(*row) != 0 {
            // Duplicate offers never detach a shared run.
            let run = self.run(*row);
            let mut i = 0;
            let contained = offered.iter().all(|&(key, bits)| {
                if bits == 0 {
                    return true;
                }
                i += lower(&run.indices[i..], key);
                run.indices.get(i) == Some(&key) && bits & !run.bits[i] == 0
            });
            if contained {
                return Growth::Unchanged;
            }
            let copy = self.duplicate(*row);
            self.release(*row);
            *row = copy;
        }
        let start = row.offset();
        let end = start + row.len();
        let known = &self.indices[start..end];
        let data = &mut self.bits[start..end];
        let mut at = 0;
        self.gaps.clear();
        let mut absent = 0;
        let mut growth = Growth::Unchanged;
        for (source, &(high, bits)) in offered.iter().enumerate() {
            if bits == 0 {
                continue;
            }
            at += lower(&known[at..], high);
            let news = if known.get(at) == Some(&high) {
                let old = &mut data[at];
                at += 1;
                let news = bits & !*old;
                if news == 0 {
                    continue;
                }
                *old |= bits;
                news
            } else {
                if !known.is_empty() {
                    self.gaps.push(Gap {
                        rank: at as u32,
                        source: u32::try_from(source).expect("set offer index overflow"),
                    });
                }
                absent += 1;
                bits
            };
            // The open marker is the lowest object ID. Only the first
            // changed word can introduce it, including in an existing slot.
            if growth == Growth::Unchanged {
                growth = if opens((high, news)) {
                    Growth::Opened
                } else {
                    Growth::Members
                };
            }
            if let Some(out) = &mut fresh {
                out.push((high, news));
            }
        }
        if absent != 0 {
            *row = if known.is_empty() {
                self.initial(offered, absent)
            } else {
                self.insert(*row, offered)
            };
        }
        growth
    }

    fn initial(&mut self, offered: &[Chunk], length: usize) -> Row {
        let row = self.allocate(length, 0);
        let mut at = row.offset();
        for &(high, bits) in offered {
            if bits != 0 {
                self.indices[at] = high;
                self.bits[at] = bits;
                at += 1;
            }
        }
        debug_assert_eq!(at, row.offset() + length);
        row
    }

    /// The gaps partition the old row into spans. Gap i will occupy
    /// rank[i] + i. Span i precedes gap i and shifts by i positions
    /// relative to the new start. Equal ranks give empty spans.
    fn span(&self, i: usize, length: usize) -> std::ops::Range<usize> {
        let from = if i == 0 {
            0
        } else {
            self.gaps[i - 1].rank as usize
        };
        let end = self.gaps.get(i).map_or(length, |gap| gap.rank as usize);
        from..end
    }

    /// Spending k slots on the left leaves exactly span k in place.
    /// Prefer the longest feasible span. If even that would move more
    /// than a one-sided insertion, return to the base once. This bounds
    /// the penalty to one row per allocation even for repeated appends.
    fn spend_front(&self, length: usize, front: usize, tail: usize) -> usize {
        let holes = self.gaps.len();
        let first = holes.saturating_sub(tail);
        let last = holes.min(front);
        let mut best = first;
        let mut fixed = self.span(first, length).len();
        for i in first + 1..=last {
            let size = self.span(i, length).len();
            if size > fixed {
                best = i;
                fixed = size;
            }
        }
        if fixed < self.gaps[0].rank as usize {
            front
        } else {
            best
        }
    }

    fn move_span(&mut self, row: Row, start: usize, i: usize) {
        let span = self.span(i, row.len());
        if !span.is_empty() {
            let old = row.offset();
            self.relocate(old + span.start..old + span.end, start + span.start + i);
        }
    }

    fn insert(&mut self, row: Row, offered: &[Chunk]) -> Row {
        let holes = self.gaps.len();
        let length = row.len() + holes;
        let next = if length > row.capacity() {
            // Scatter directly to a disjoint allocation, including
            // the prefix. Each old word is copied exactly once.
            let next = self.allocate(length, row.len());
            for i in 0..=holes {
                self.move_span(row, next.offset(), i);
            }
            self.release(row);
            next
        } else {
            let base = self.base(row);
            let front = row.offset() - base;
            let tail = row.capacity() - row.len() - front;
            let k = self.spend_front(row.len(), front, tail);
            let start = row.offset() - k;
            // Left movers consume their sources in ascending order,
            // right movers in reverse. A return to base can move even
            // the final span left (k > holes).
            for i in 0..k.min(holes + 1) {
                self.move_span(row, start, i);
            }
            for i in (k + 1..=holes).rev() {
                self.move_span(row, start, i);
            }
            self.place(base, start, length, row.class())
        };
        for (i, gap) in self.gaps.iter().enumerate() {
            let at = next.offset() + gap.rank as usize + i;
            (self.indices[at], self.bits[at]) = offered[gap.source as usize];
        }
        next
    }

    fn bytes(&self) -> usize {
        (self.indices.capacity()
            + self.extra_owners.capacity()
            + self.free.iter().flatten().map(Vec::capacity).sum::<usize>())
            * size_of::<u32>()
            + self.bits.capacity() * size_of::<u64>()
            + self.gaps.capacity() * size_of::<Gap>()
    }
}

/// Before the first dequeue, all known facts are pending. A subsequent
/// arrival must never be visible through a row the solver is visiting.
#[derive(Clone, Copy, Default)]
enum Pending {
    #[default]
    First,
    Since(Row),
}

/// One witness per independent stream. Full and pending rows never
/// own the same allocation. A first delivery borrows the full row.
struct Transition {
    before: Row,
    after: Row,
    growth: Growth,
}

#[derive(Default)]
struct History {
    recent: Option<Transition>,
    offered: Vec<Chunk>,
}

impl History {
    fn evict(&mut self, pool: &mut Pool) {
        if let Some(last) = self.recent.take() {
            pool.release(last.before);
            pool.release(last.after);
        }
    }

    /// None leaves the row for a private merge. On a hit the saved
    /// difference already belongs to this transition. Only an admitted
    /// miss may replace it, even if a private merge intervenes.
    fn try_share(
        &mut self,
        pool: &mut Pool,
        row: &mut Row,
        offered: &[Chunk],
        saved: Option<&mut Vec<Chunk>>,
    ) -> Option<Growth> {
        let words = offered.len();
        if (words <= BLOCK / 2 && !row.wide()) || !pool.admits(*row, words) {
            return None;
        }
        if let Some(last) = &self.recent
            && self.offered == offered
            && pool.matches(last.before, *row, words)
        {
            pool.release(*row);
            *row = pool.retain(last.after);
            return Some(last.growth);
        }
        // An old witness alone cannot pay for the next copy.
        self.evict(pool);
        if !pool.admits(*row, words) {
            return None;
        }
        let before = pool.retain(*row);
        let growth = pool.absorb(row, offered, saved);
        if growth == Growth::Unchanged {
            pool.release(before);
        } else {
            self.offered.clear();
            self.offered.extend_from_slice(offered);
            self.recent = Some(Transition {
                before,
                after: pool.retain(*row),
                growth,
            });
        }
        Some(growth)
    }
}

#[derive(Default)]
pub struct Sets {
    membership: History,
    delivery: History,
    saved: Vec<Chunk>,
    pool: Pool,
    full: Vec<Row>,
    /// The members of `full` that no edge and no constraint has seen.
    delta: Vec<Pending>,
    fresh: Vec<Chunk>,
    pub words_joined: u64,
}

impl Sets {
    /// Add empty sets up to `length`. Live runs own their pool ranges.
    pub fn grow(&mut self, length: usize) {
        assert!(length >= self.full.len(), "cannot shrink the set table");
        reserve_columns(&mut self.full, &mut self.delta, length);
        self.full.resize(length, Row::default());
        self.delta.resize(length, Pending::First);
    }

    pub fn full(&self, value: u32) -> WordRun<'_> {
        self.pool.run(self.full[value as usize])
    }

    pub fn delta(&self, value: u32) -> WordRun<'_> {
        match self.delta[value as usize] {
            Pending::First => self.full(value),
            Pending::Since(row) => self.pool.run(row),
        }
    }

    fn reset_pending(&mut self, value: u32, next: Pending) {
        if let Pending::Since(row) = std::mem::replace(&mut self.delta[value as usize], next) {
            self.pool.release(row);
        }
    }

    fn clear(&mut self, value: u32) {
        let row = std::mem::take(&mut self.full[value as usize]);
        self.pool.release(row);
        self.reset_pending(value, Pending::First);
    }

    /// Move out the pending allocation inventory at the first heap escape.
    /// This sink has no readers. New allocations go straight to the held set.
    pub(super) fn drain(&mut self, value: u32) -> Vec<Chunk> {
        let entries = self.full(value).to_vec();
        self.clear(value);
        entries
    }

    /// Take one reader's row apart before changing its representation.
    /// Keep delivered members separate from the next queued delivery.
    pub(super) fn drain_partition(&mut self, value: u32) -> (Vec<Chunk>, Vec<Chunk>) {
        let mut seen = Vec::new();
        self.seen(value, &mut seen);
        let queued = self.delta(value).to_vec();
        self.clear(value);
        (seen, queued)
    }

    /// Add `added` to the set of `value`.
    pub fn join(&mut self, value: u32, added: &[Chunk]) -> Growth {
        self.words_joined += added.len() as u64;
        let id = value as usize;
        let full = &mut self.full[id];
        let pending = &mut self.delta[id];
        if added.is_empty() {
            return Growth::Unchanged;
        }
        let (growth, fresh) =
            match self
                .membership
                .try_share(&mut self.pool, full, added, Some(&mut self.saved))
            {
                Some(growth) => (growth, &self.saved),
                None => {
                    let out = matches!(pending, Pending::Since(_)).then_some(&mut self.fresh);
                    (self.pool.absorb(full, added, out), &self.fresh)
                }
            };
        // Pending is a subset of full. Only the difference belongs
        // to the next delivery, regardless of the offer's full size.
        if growth != Growth::Unchanged
            && let Pending::Since(row) = pending
        {
            let queued = self
                .delivery
                .try_share(&mut self.pool, row, fresh, None)
                .unwrap_or_else(|| self.pool.absorb(row, fresh, None));
            debug_assert_eq!(queued, growth);
        }
        growth
    }

    /// Move the unseen part of the set of `value` to `out`.
    pub fn take_delta(&mut self, value: u32, out: &mut Vec<Chunk>) {
        out.clear();
        out.extend(self.delta(value).iter());
        self.reset_pending(value, Pending::Since(Row::default()));
    }

    /// The members of `value` that constraints have seen.
    pub fn seen(&self, value: u32, out: &mut Vec<Chunk>) {
        out.clear();
        if let Pending::Since(row) = self.delta[value as usize] {
            subtract(self.full(value).iter(), self.pool.run(row).iter(), out);
        }
    }

    /// Put the set of `gone` into the set of `keep`. The delta is then what
    /// neither had seen. Gives what only `gone` had seen and what only
    /// `keep` had seen.
    pub fn merge(&mut self, keep: u32, gone: u32) -> (Vec<Chunk>, Vec<Chunk>) {
        let (mut ours, mut theirs) = (Vec::new(), Vec::new());
        self.seen(keep, &mut ours);
        self.seen(gone, &mut theirs);
        let (mut of_gone, mut of_keep) = (Vec::new(), Vec::new());
        subtract(theirs.iter().copied(), ours.iter().copied(), &mut of_gone);
        subtract(ours.iter().copied(), theirs.iter().copied(), &mut of_keep);
        let unread = self.full(gone).to_vec();
        self.join(keep, &unread);
        let mut news = Vec::new();
        let mut rest = Vec::new();
        subtract(self.delta(keep).iter(), theirs.iter().copied(), &mut rest);
        subtract(rest.iter().copied(), ours.iter().copied(), &mut news);
        self.clear(gone);
        let pending = self.pool.initial(&news, news.len());
        self.reset_pending(keep, Pending::Since(pending));
        (of_gone, of_keep)
    }

    pub fn contains(&self, value: u32, object: u32) -> bool {
        let chunks = self.full(value);
        let (word, mask) = singleton(object);
        chunks
            .indices
            .binary_search(&word)
            .is_ok_and(|at| chunks.bits[at] & mask != 0)
    }

    pub fn len(&self, value: u32) -> usize {
        self.full(value)
            .bits
            .iter()
            .map(|bits| bits.count_ones() as usize)
            .sum()
    }

    pub fn is_empty(&self, value: u32) -> bool {
        self.full[value as usize].len() == 0
    }

    /// The bytes of the pool and of the rows.
    pub fn bytes(&self) -> usize {
        self.pool.bytes()
            + (self.fresh.capacity()
                + self.saved.capacity()
                + self.membership.offered.capacity()
                + self.delivery.offered.capacity())
                * size_of::<Chunk>()
            + self.full.capacity() * size_of::<Row>()
            + self.delta.capacity() * size_of::<Pending>()
    }
}

/// Advance an ordered cursor. Adjacent and past-the-end probes cost
/// constant time. Bound a larger gap by doubling before binary search.
#[inline]
fn lower(words: &[u32], high: u32) -> usize {
    if words.first().is_none_or(|word| *word >= high) {
        return 0;
    }
    let last = words.len() - 1;
    if words[last] < high {
        return words.len();
    }
    let (mut start, mut end) = (1, 1);
    while words[end] < high {
        start = end + 1;
        end = (end * 2).min(last);
    }
    start + words[start..end].partition_point(|word| *word < high)
}

/// The members of `left` that are not in `right`.
fn subtract(
    left: impl Iterator<Item = Chunk>,
    right: impl Iterator<Item = Chunk>,
    out: &mut Vec<Chunk>,
) {
    let mut right = right.peekable();
    for (high, bits) in left {
        while right.peek().is_some_and(|word| word.0 < high) {
            right.next();
        }
        let other = right.next_if(|word| word.0 == high);
        let bits = bits & !other.map_or(0, |chunk| chunk.1);
        if bits != 0 {
            out.push((high, bits));
        }
    }
}

pub fn members(chunks: &[Chunk], out: &mut Vec<u32>) {
    out.clear();
    out.extend(chunks.iter().copied().flat_map(word_members));
}

fn word_members((high, mut bits): Chunk) -> impl Iterator<Item = u32> {
    std::iter::from_fn(move || {
        if bits == 0 {
            return None;
        }
        let object = high << 6 | bits.trailing_zeros();
        bits &= bits - 1;
        Some(object)
    })
}

// Exhaust all four histories (unseen and seen on each side) over words
// that overlap, span distant positions, and leave a gap between chunks.
#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(bits: u8) -> Vec<Chunk> {
        [
            (0, (u64::from(bits & 1) << 63) | u64::from(bits >> 1 & 1)),
            (4, u64::from(bits >> 2 & 1)),
        ]
        .into_iter()
        .filter(|&(_, bits)| bits != 0)
        .collect()
    }

    #[test]
    fn first_delivery_skips_empty_words_even_in_a_reused_run() {
        let mut sets = Sets::default();
        sets.grow(2);
        sets.join(0, &[(1, 1)]);
        sets.join(1, &[(8, 4)]);
        sets.drain(0);
        sets.join(0, &[(0, 0), (3, 1), (5, 0)]);
        assert_eq!(sets.full(0).to_vec(), [(3, 1)]);
        assert_eq!(sets.full(1).to_vec(), [(8, 4)]);
        sets.join(0, &[(0, 1), (2, 0), (3, 2), (4, 0), (6, 4), (7, 0)]);
        assert_eq!(sets.fresh.capacity(), 0);
        let mut sent = Vec::new();
        sets.take_delta(0, &mut sent);
        assert_eq!(sent, [(0, 1), (3, 3), (6, 4)]);
        sets.join(0, &[(3, 7)]);
        sets.join(0, &[(3, 7)]);
        sets.take_delta(0, &mut sent);
        assert_eq!(sent, [(3, 4)]);
        sets.join(0, &[(3, 7)]);
        assert!(sets.delta(0).is_empty());
        assert_eq!(sets.full(1).to_vec(), [(8, 4)]);
    }

    #[test]
    fn pool_growth_preserves_both_columns_with_unequal_capacity() {
        let mut pool = Pool::default();
        pool.indices.reserve_exact(16);
        assert_eq!(pool.append(1), 0);
        pool.indices[0] = 17;
        pool.bits[0] = 31;
        pool.bits.reserve_exact(32);
        assert_eq!(pool.append(16), 1);
        assert_eq!(pool.indices.len(), 17);
        assert_eq!(pool.bits.len(), 17);
        assert_eq!((pool.indices[0], pool.bits[0]), (17, 31));
    }

    #[test]
    #[should_panic(expected = "set columns exceed the row address space")]
    fn impossible_pool_size_fails_before_allocating_either_column() {
        Pool::default().append(usize::MAX);
    }

    #[test]
    fn growing_tables_preserves_delivered_and_undelivered_rows() {
        let mut sets = Sets::default();
        sets.grow(2);
        sets.join(0, &[(1, 2)]);
        sets.join(1, &[(3, 4)]);
        let mut sent = Vec::new();
        sets.take_delta(1, &mut sent);
        sets.join(1, &[(3, 5)]);
        let length = sets.full.capacity().max(sets.delta.capacity()) + 1;
        sets.grow(length);
        assert_eq!(sets.full(0).to_vec(), [(1, 2)]);
        assert_eq!(sets.delta(0), sets.full(0));
        assert_eq!(sets.full(1).to_vec(), [(3, 5)]);
        assert_eq!(sets.delta(1).to_vec(), [(3, 1)]);
        assert!(sets.full(2).is_empty() && sets.delta(2).is_empty());
    }

    #[test]
    #[should_panic(expected = "set columns exceed the row address space")]
    fn impossible_value_count_fails_before_allocating_either_table() {
        Sets::default().grow(usize::MAX);
    }

    #[test]
    #[should_panic(expected = "cannot shrink the set table")]
    fn shrinking_would_abandon_live_pool_ranges() {
        let mut sets = Sets::default();
        sets.grow(2);
        sets.join(1, &[(3, 4)]);
        sets.grow(1);
    }

    #[test]
    fn equality_compares_all_indices_and_all_bits() {
        let mut sets = Sets::default();
        sets.grow(4);
        for (id, last) in [(0, (19, 1)), (1, (20, 1)), (2, (19, 3)), (3, (19, 1))] {
            sets.join(id, &[(0, 1), (1, 2), last]);
        }
        assert_ne!(sets.full(0), sets.full(1));
        assert_ne!(sets.full(0), sets.full(2));
        assert_eq!(sets.full(0), sets.full(3));
    }

    // A full word can gain bits when it has no position in the pending
    // row. Interleave such gains with growth in both rows and with
    // rejected words. A map oracle has no shared pool or merge cursor.
    #[test]
    fn inserts_move_only_the_unseen_bits_across_word_gaps() {
        use std::collections::BTreeMap;
        let mut sets = Sets::default();
        sets.grow(1);
        let mut state = 71u64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            state.rotate_left(17)
        };
        let mut full = BTreeMap::<u32, u64>::new();
        let mut pending = full.clone();
        let mut sent = Vec::new();
        let words =
            |map: &BTreeMap<u32, u64>| map.iter().map(|(&k, &v)| (k, v)).collect::<Vec<_>>();
        let mut offered = 0;
        for round in 0..96 {
            let mut batch = BTreeMap::new();
            for _ in 0..(next() % 128) {
                let index = (next() % 4096) as u32;
                batch.insert(index, next());
            }
            batch.insert(0, next());
            batch.insert(4095, next());
            let additions = words(&batch);
            offered += additions.len() as u64;
            sets.join(0, &additions);
            for (high, bits) in batch {
                let fresh = bits & !full.get(&high).copied().unwrap_or(0);
                if fresh != 0 {
                    *full.entry(high).or_default() |= fresh;
                    *pending.entry(high).or_default() |= fresh;
                }
            }
            assert_eq!(sets.full(0).to_vec(), words(&full));
            assert_eq!(sets.delta(0).to_vec(), words(&pending));
            if round % 5 == 0 {
                sets.take_delta(0, &mut sent);
                assert_eq!(sent, words(&pending));
                pending.clear();
            }
        }
        assert_eq!(sets.words_joined, offered);
    }

    #[test]
    fn cycles_keep_each_subscribers_history_and_release_each_run_once() {
        let mut sets = Sets::default();
        sets.grow(2);
        let mut sent = Vec::new();
        for state in 0u16..4096 {
            let [left, right, more_left, more_right] =
                [0, 3, 6, 9].map(|shift| ((state >> shift) & 7) as u8);
            let before = sets.words_joined;
            let mut offered = 0;
            for (id, seen, next) in [(0, left, more_left), (1, right, more_right)] {
                let first = chunks(seen);
                let added = chunks(next);
                offered += first.len() + added.len();
                sets.join(id, &first);
                if seen != 0 {
                    assert!(std::ptr::eq(sets.full(id).indices, sets.delta(id).indices));
                    assert!(std::ptr::eq(sets.full(id).bits, sets.delta(id).bits));
                    sets.take_delta(id, &mut sent);
                    assert_eq!(sent, first);
                }
                sets.join(id, &added);
                sets.seen(id, &mut sent);
                assert_eq!(sent, first);
                assert_eq!(sets.delta(id).to_vec(), chunks(next & !seen));
            }
            offered += sets.full(1).len();
            let (to_left, to_right) = sets.merge(0, 1);
            assert_eq!(to_left, chunks(right & !left));
            assert_eq!(to_right, chunks(left & !right));
            assert_eq!(sets.words_joined - before, offered as u64);
            assert!(sets.full(1).is_empty() && sets.delta(1).is_empty());
            sets.seen(0, &mut sent);
            assert_eq!(sent, chunks(left | right));
            sets.take_delta(0, &mut sent);
            assert_eq!(sent, chunks((more_left | more_right) & !(left | right)));
            assert_eq!(sets.drain(0), chunks(left | right | more_left | more_right));
        }
        assert_reclaimed(sets);
    }

    fn assert_reclaimed(mut sets: Sets) {
        sets.membership.evict(&mut sets.pool);
        sets.delivery.evict(&mut sets.pool);
        for value in 0..sets.full.len() {
            sets.clear(value as u32);
        }
        assert!(sets.pool.extra_owners.iter().all(|&n| n == 0));
        let mut released = Vec::new();
        for (band, bins) in sets.pool.free.iter().enumerate() {
            for (class, starts) in bins.iter().enumerate() {
                for &start in starts {
                    released.extend(start..start + Row::span(1 << band, class) as u32);
                }
            }
        }
        released.sort_unstable();
        assert_eq!(sets.pool.indices.len(), sets.pool.bits.len());
        assert!(released.into_iter().eq(0..sets.pool.indices.len() as u32));
    }

    fn run(first: u32, length: usize, bits: u64) -> Vec<Chunk> {
        (first..first + length as u32).map(|i| (i, bits)).collect()
    }

    #[test]
    fn ranked_inserts_preserve_every_small_union_and_delta() {
        // Include equal ranks, matches before and after gaps, zero words
        // and offers that overlap both old and new bits of one word.
        let mut pool = Pool::default();
        let mut fresh = Vec::new();
        for before in 0..128u32 {
            let old: Vec<_> = (0..7)
                .filter(|k| before & (1 << k) != 0)
                .map(|k| (k, 2))
                .collect();
            for after in 0..128u32 {
                let mut row = pool.initial(&old, old.len());
                let mut offered = Vec::new();
                let mut union = Vec::new();
                let mut delta = Vec::new();
                for k in 0..7 {
                    let prior = if before & (1 << k) == 0 { 0 } else { 2 };
                    let bits = if after & (1 << k) == 0 { 0 } else { 3 };
                    offered.push((k, bits));
                    if bits | prior != 0 {
                        union.push((k, bits | prior));
                    }
                    if bits & !prior != 0 {
                        delta.push((k, bits & !prior));
                    }
                }
                pool.absorb(&mut row, &offered, Some(&mut fresh));
                assert_eq!(pool.run(row).to_vec(), union);
                assert_eq!(fresh, delta);
                pool.release(row);
            }
        }
    }

    #[test]
    fn ownership_follows_the_base_across_blocks_and_split_deliveries() {
        let mut sets = Sets::default();
        sets.grow(6);
        // Pack three short allocations immediately before a pair of
        // wide ones. Both logical starts cross an ownership block.
        for (id, width) in [8, 4, 2].into_iter().enumerate() {
            sets.join(id as u32, &run(1, width, 1));
        }
        let batch = run(1, BLOCK / 2 + 1, 2);
        let mut sent = Vec::new();
        for id in 3..6 {
            sets.take_delta(id, &mut sent);
            sets.join(id, &batch);
        }
        let Pending::Since(pending) = sets.delta[3] else {
            panic!()
        };
        for row in [sets.full[3], pending] {
            assert_eq!(sets.pool.base(row) % BLOCK, BLOCK - 2);
            assert_ne!(sets.pool.owner_slot(row), Some(row.offset() / BLOCK));
            assert_eq!(sets.pool.extra(row), 3);
        }
        sets.take_delta(3, &mut sent);
        assert_eq!(sent, batch);
        let change = [(0, 0), (1, 2), (3, 4), (20, 1)];
        assert_eq!(sets.join(4, &change), Growth::Members);
        sets.membership.evict(&mut sets.pool);
        sets.delivery.evict(&mut sets.pool);
        assert_eq!(sets.drain_partition(3), (batch.clone(), vec![]));
        let mut changed = batch.clone();
        changed[2].1 |= 4;
        changed.push((20, 1));
        assert_eq!(sets.drain_partition(4), (vec![], changed));
        assert_eq!(sets.drain_partition(5), (vec![], batch));
        assert_reclaimed(sets);
    }

    #[test]
    fn repeated_end_insertions_pay_for_at_most_one_return_per_allocation() {
        for (descending, keep_last) in [(false, false), (false, true), (true, false)] {
            let mut pool = Pool::default();
            let mut row = Row::default();
            if keep_last {
                pool.absorb(&mut row, &[(u32::MAX >> 6, 1)], None);
            }
            let mut returned = false;
            for i in 0..4096 {
                let key = if descending { 4096 - i } else { i };
                let old = row;
                let base = pool.base(old);
                pool.absorb(&mut row, &[(key, 2)], None);
                if pool.base(row) != base || old.len() == 0 {
                    returned = false;
                } else if old.offset() != row.offset() {
                    // A prepend can leave every old word in place.
                    // At the other end a shift must retire all front slack.
                    if descending {
                        assert_eq!(old.offset(), row.offset() + 1);
                    } else {
                        assert!(!returned);
                        assert_eq!(row.offset(), base);
                        returned = true;
                    }
                }
                assert_eq!(row.len(), old.len() + 1);
                assert_eq!(
                    pool.run(row).indices[if descending { 0 } else { i as usize }],
                    key
                );
            }
        }
    }

    #[test]
    fn unaligned_wide_runs_never_count_their_short_neighbors() {
        let mut sets = Sets::default();
        sets.grow(6);
        let short = run(0, BLOCK / 2, 2);
        let wide = run(0, BLOCK / 2 + 1, 4);
        sets.join(0, &short);
        sets.join(1, &wide);
        sets.join(2, &wide);
        assert_eq!(sets.pool.base(sets.full[1]), BLOCK / 2);
        assert_eq!(sets.full[1].start, sets.full[2].start);
        assert_eq!(sets.drain(0), short);
        assert_eq!(sets.join(1, &wide), Growth::Unchanged);
        assert_eq!(sets.full[1].start, sets.full[2].start);
        assert_eq!(sets.join(1, &[(0, 1)]), Growth::Opened);
        assert!(!sets.full(2).is_open());
        assert_eq!(sets.drain(2), wide);
        for id in 3..6 {
            sets.join(id, &short);
            assert_eq!(sets.full(id).to_vec(), short);
        }
        assert_reclaimed(sets);
    }

    #[test]
    fn a_matching_full_set_does_not_supply_another_readers_delta() {
        let mut sets = Sets::default();
        sets.grow(4);
        let mut sent = Vec::new();
        let old = run(1, BLOCK, 1);
        let next = run(1, BLOCK, 2);
        let both = run(1, BLOCK, 3);
        for id in 0..4 {
            sets.join(id, &old);
        }
        sets.take_delta(0, &mut sent);
        sets.take_delta(1, &mut sent);
        sets.take_delta(2, &mut sent);
        for id in 0..4 {
            sets.join(id, &next);
        }
        sets.take_delta(2, &mut sent);
        assert_eq!(sent, next);
        let more = run(1, BLOCK, 4);
        for id in 0..4 {
            sets.join(id, &more);
            assert_eq!(sets.full(id).to_vec(), run(1, BLOCK, 7));
        }
        assert_eq!(sets.drain_partition(0), (old.clone(), run(1, BLOCK, 6)));
        assert_eq!(sets.drain_partition(1), (old, run(1, BLOCK, 6)));
        assert_eq!(sets.drain_partition(2), (both, more));
        assert_eq!(sets.drain_partition(3), (Vec::new(), run(1, BLOCK, 7)));
        assert_reclaimed(sets);
    }

    #[test]
    fn full_and_pending_can_share_independently_across_a_drain() {
        let mut sets = Sets::default();
        sets.grow(5);
        let old = run(1, BLOCK, 2);
        for id in 0..3 {
            sets.join(id, &old);
        }
        let mut sent = Vec::new();
        sets.take_delta(1, &mut sent);
        sets.take_delta(2, &mut sent);
        sets.take_delta(3, &mut sent);
        sets.take_delta(4, &mut sent);
        let offer = run(0, BLOCK + 1, 3);
        let mut fresh = run(0, BLOCK + 1, 1);
        fresh[0].1 = 3;
        // First needs no private pending row. A later reader does.
        assert_eq!(sets.join(0, &offer), Growth::Opened);
        sets.join(4, &[(90, 1)]);
        assert_eq!(sets.join(1, &offer), Growth::Opened);
        assert_eq!(sets.full[0].start, sets.full[1].start);
        assert_eq!(sets.delta(1).to_vec(), fresh);
        // Distinct membership, exactly the same fresh input.
        sets.join(3, &fresh);
        assert_ne!(sets.full[1].start, sets.full[3].start);
        assert!(std::ptr::eq(sets.delta(1).indices, sets.delta(3).indices));
        // Same offer as above, different prior membership.
        sets.join(2, &fresh);
        sets.join(4, &offer);
        assert_eq!(sets.delta(4).len(), offer.len() + 1);
        assert_eq!(sets.drain_partition(1), (old, fresh.clone()));
        assert_eq!(sets.drain_partition(3), (Vec::new(), fresh));
        assert_reclaimed(sets);
    }

    #[test]
    fn narrow_offers_must_leave_a_predecessor_for_each_wide_run() {
        let mut sets = Sets::default();
        sets.grow(3);
        let mut sent = Vec::new();
        let base = run(0, BLOCK, 4);
        for id in 0..3 {
            sets.take_delta(id, &mut sent);
            sets.join(id, &base);
        }
        sets.take_delta(2, &mut sent);
        assert_eq!(sent, base);
        // Only the full transition can reuse this change. The
        // second pending owner must retain its own predecessor.
        let more = [(BLOCK as u32, 2)];
        sets.join(0, &more);
        sets.join(1, &more);
        assert_eq!(sets.full[0].start, sets.full[1].start);
        assert_eq!(sets.delta(0), sets.delta(1));
        assert!(!std::ptr::eq(sets.delta(0).indices, sets.delta(1).indices));
        assert!(sets.delta(2).is_empty());
        assert_eq!(sets.full(2).to_vec(), base);
        for index in BLOCK + 1..BLOCK * 8 {
            for id in 0..2 {
                sets.join(id, &[(index as u32, 2)]);
            }
            assert_ne!(sets.full[0].start, sets.full[1].start);
            assert_eq!(sets.full(0), sets.full(1));
            assert!(sets.membership.recent.is_none());
            assert!(sets.delivery.recent.is_none());
        }
        assert_reclaimed(sets);
    }

    #[test]
    fn shared_transitions_keep_merge_and_dequeue_histories_independent() {
        let mut sets = Sets::default();
        sets.grow(5);
        let mut sent = Vec::new();
        let base = run(1, BLOCK + 1, 2);
        let change = [(0, 1)];
        for id in 0..5 {
            sets.join(id, &base);
        }
        for id in 0..4 {
            assert_eq!(sets.join(id, &change), Growth::Opened);
            assert_eq!(sets.full[id as usize].start, sets.full[0].start);
        }
        sets.take_delta(1, &mut sent);
        let mut union = change.to_vec();
        union.extend(&base);
        assert_eq!(sent, union);
        let (from_gone, from_keep) = sets.merge(0, 1);
        assert_eq!(from_gone, union);
        assert!(from_keep.is_empty() && sets.delta(0).is_empty());
        assert!(sets.full(1).is_empty());
        assert_eq!(sets.drain(2), union);
        assert_eq!(sets.delta(3).to_vec(), union);
        assert_eq!(sets.delta(4).to_vec(), base);
        assert_reclaimed(sets);
    }

    #[test]
    fn pool_addresses_and_the_empty_delivery_have_distinct_encodings() {
        for offset in [0, BLOCK as u32 - 1, BLOCK as u32, u32::MAX - 1] {
            let row = Row::allocated(offset, 1, 0);
            assert_eq!(row.offset(), offset as usize);
        }
        let mut sets = Sets::default();
        sets.grow(2);
        sets.take_delta(1, &mut Vec::new());
        assert!(matches!(sets.delta[0], Pending::First));
        assert!(matches!(sets.delta[1], Pending::Since(row) if row.len()==0));
    }

    #[test]
    #[should_panic(expected = "set allocation outside pool")]
    fn an_unaddressable_start_cannot_become_an_empty_delivery() {
        Row::allocated(u32::MAX, 1, 0);
    }

    #[test]
    fn recycled_storage_keeps_its_width_when_a_run_moves_or_forks() {
        assert_eq!(size_of::<Row>(), 8);
        assert_eq!(size_of::<Pending>(), 8);
        for band in 0..=12 {
            let upper = 1usize << band;
            let quantum = Row::quantum(upper);
            for class in 0..=(upper - upper / 2 - 1) / quantum {
                let mut pool = Pool::default();
                let cap = upper - quantum * class;
                let source = pool.allocate(cap, 0);
                assert_eq!(source.capacity(), cap);
                assert_eq!(source.len(), cap);
                pool.release(source);

                // Ask for the smallest row in the band. Its class
                // must reflect the actual span taken from the free list.
                let need = upper / 2 + 1;
                let mut reused = pool.initial(&run(1, need, 1), need);
                assert_eq!(pool.base(reused), pool.base(source));
                assert_eq!(reused.capacity(), cap);
                let copy = pool.duplicate(reused);
                assert_eq!(copy.capacity(), need.div_ceil(quantum) * quantum);
                assert_eq!(copy.len(), need);
                pool.absorb(&mut reused, &run(need as u32 + 1, cap - need, 1), None);
                assert_eq!(pool.base(reused), pool.base(source));
                assert_eq!(reused.class(), class);
                assert_eq!(reused.len(), cap);
                pool.release(reused);
                pool.release(copy);
            }
        }
    }

    #[test]
    #[should_panic(expected = "set row length overflow")]
    fn packed_length_is_checked_before_allocating() {
        Pool::default().allocate(Row::LEN_MASK as usize + 1, 0);
    }

    #[test]
    fn retained_runs_survive_replacement_of_every_reader() {
        let mut sets = Sets::default();
        sets.grow(4);
        let mut seen = Vec::new();
        let wide = run(1, 4 * BLOCK + 1, 1);
        for id in 0..4 {
            sets.take_delta(id, &mut seen);
            assert_eq!(sets.join(id, &wide), Growth::Members);
            assert_eq!(sets.drain(id), wide);
        }
        // The saved result now has no current reader. A later
        // subscriber still acquires both independent runs.
        sets.take_delta(0, &mut seen);
        sets.join(0, &wide);
        assert_eq!(sets.delta(0).to_vec(), wide);
        assert_eq!(sets.full(0).to_vec(), wide);
        assert_reclaimed(sets);
    }

    #[test]
    fn first_delivery_shares_relocated_words_and_drain_includes_later_facts() {
        let mut sets = Sets::default();
        sets.grow(1);
        sets.join(0, &[(4, 2)]);
        let offered = [(0, 1), (1, 0), (4, 5), (5, 1)];
        sets.join(0, &offered);
        assert_eq!(sets.delta(0).to_vec(), &[(0, 1), (4, 7), (5, 1)]);
        assert!(std::ptr::eq(sets.full(0).indices, sets.delta(0).indices));
        assert!(std::ptr::eq(sets.full(0).bits, sets.delta(0).bits));
        let mut sent = Vec::new();
        sets.take_delta(0, &mut sent);
        sets.join(0, &offered);
        assert!(sets.delta(0).is_empty());
        sets.join(0, &[(0, 2), (2, 1), (4, 8)]);
        assert_eq!(sets.delta(0).to_vec(), &[(0, 2), (2, 1), (4, 8)]);
        assert_eq!(sets.words_joined, 12);
        assert_eq!(sets.drain(0), [(0, 3), (2, 1), (4, 15), (5, 1)]);
        assert!(sets.delta(0).is_empty());
        assert!(sets.full(0).is_empty());
    }
}
