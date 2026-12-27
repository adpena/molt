//! One growing object set for each value, with the part that is still to move.
//!
//! A set is a sorted run of 64-bit chunks in one pool. A run grows in place
//! up to its capacity and then moves to a run of twice the size. The old run
//! goes to a free list, so a set that grows leaves no copies behind.

/// `(object >> 6, bits)`.
pub type Chunk = (u32, u64);

#[derive(Clone, Copy, Default)]
struct Row {
    start: u32,
    length: u32,
}

/// Runs grow monotonically. Their current length determines the pool
/// class, so a row needs no separate capacity or ownership flags.
impl Row {
    fn capacity(self) -> usize {
        if self.length == 0 {
            0
        } else {
            (self.length as usize).next_power_of_two()
        }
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

#[derive(Default)]
pub struct Sets {
    pool: Vec<Chunk>,
    free: [Vec<u32>; 32],
    full: Vec<Row>,
    /// The members of `full` that no edge and no constraint has seen.
    delta: Vec<Pending>,
    fresh: Vec<Chunk>,
    pub words_joined: u64,
}

impl Sets {
    /// Give each value below `length` an empty set.
    pub fn grow(&mut self, length: usize) {
        self.full.resize(length, Row::default());
        self.delta.resize(length, Pending::First);
    }

    fn run(&self, row: Row) -> &[Chunk] {
        &self.pool[row.start as usize..(row.start + row.length) as usize]
    }

    pub fn full(&self, value: u32) -> &[Chunk] {
        self.run(self.full[value as usize])
    }

    pub fn delta(&self, value: u32) -> &[Chunk] {
        match self.delta[value as usize] {
            Pending::First => self.full(value),
            Pending::Since(row) => self.run(row),
        }
    }

    fn reset_pending(&mut self, value: u32, next: Pending) {
        if let Pending::Since(row) = std::mem::replace(&mut self.delta[value as usize], next) {
            self.release(row);
        }
    }

    fn clear(&mut self, value: u32) {
        let row = std::mem::take(&mut self.full[value as usize]);
        self.release(row);
        self.reset_pending(value, Pending::First);
    }

    fn release(&mut self, row: Row) {
        if row.length != 0 {
            self.free[row.capacity().trailing_zeros() as usize].push(row.start);
        }
    }

    /// Room for `length` chunks; the first `row.length` stay.
    fn reserve(&mut self, row: &mut Row, length: usize) {
        if length <= row.capacity() {
            return;
        }
        let class = length.next_power_of_two().trailing_zeros() as u8;
        let start = self.free[class as usize].pop().unwrap_or_else(|| {
            let start = self.pool.len();
            self.pool.resize(start + (1 << class), (0, 0));
            start as u32
        });
        let old = row.start as usize..(row.start + row.length) as usize;
        self.pool.copy_within(old, start as usize);
        self.release(*row);
        row.start = start;
    }

    /// Add chunks to a run. Both are sorted.
    fn add(&mut self, row: Row, added: &[Chunk]) -> Row {
        if added.is_empty() {
            return row;
        }
        let known = self.run(row);
        let mut at = 0;
        let mut absent = 0;
        for &(high, _) in added {
            at += known[at..].partition_point(|chunk| chunk.0 < high);
            absent += usize::from(known.get(at).is_none_or(|chunk| chunk.0 != high));
        }
        self.extend(row, added, absent)
    }

    fn extend(&mut self, mut row: Row, added: &[Chunk], absent: usize) -> Row {
        let length = row.length as usize;
        self.reserve(&mut row, length + absent);
        let start = row.start as usize;
        // Merge from the end, so that no chunk is read after it is written.
        let (mut from, mut to) = (length, length + absent);
        for &(high, bits) in added.iter().rev() {
            while from > 0 && self.pool[start + from - 1].0 > high {
                from -= 1;
                to -= 1;
                self.pool[start + to] = self.pool[start + from];
            }
            to -= 1;
            if from > 0 && self.pool[start + from - 1].0 == high {
                from -= 1;
                self.pool[start + to] = (high, self.pool[start + from].1 | bits);
            } else {
                self.pool[start + to] = (high, bits);
            }
        }
        row.length = (length + absent) as u32;
        row
    }

    /// Move out the pending allocation inventory at the first heap escape.
    /// This sink has no readers. New allocations go straight to the held set.
    pub(super) fn drain(&mut self, value: u32) -> Vec<Chunk> {
        let entries = self.full(value).to_vec();
        self.clear(value);
        entries
    }

    /// Add `added` to the set of `value`.
    pub fn join(&mut self, value: u32, added: &[Chunk]) {
        self.union(value, added, None)
    }

    /// Keep the selector intersection sorted and merge the fresh words
    /// into both output runs once, regardless of the input's population.
    pub(super) fn join_operands(&mut self, value: u32, added: &[Chunk], mask: &[u64]) {
        self.union(value, added, Some(mask))
    }

    fn union(&mut self, value: u32, added: &[Chunk], mask: Option<&[u64]>) {
        self.words_joined += added.len() as u64;
        let mut fresh = std::mem::take(&mut self.fresh);
        fresh.clear();
        let id = value as usize;
        let row = self.full[id];
        let known = &mut self.pool[row.start as usize..][..row.length as usize];
        let mut at = 0;
        let mut absent = 0;
        for &(high, bits) in added {
            let bits = match mask {
                None => bits,
                Some(mask) => bits & mask[high as usize],
            };
            if bits == 0 {
                continue;
            }
            if known.get(at).is_some_and(|word| word.0 < high) {
                at += known[at..].partition_point(|chunk| chunk.0 < high);
            }
            if let Some((_, old)) = known.get_mut(at).filter(|chunk| chunk.0 == high) {
                let news = bits & !*old;
                if news != 0 {
                    *old |= news;
                    fresh.push((high, news));
                }
                at += 1;
            } else {
                fresh.push((high, bits));
                absent += 1;
            }
        }
        // The probe already updated every existing word. Only new word
        // positions require a wider run. OR is idempotent on the overlaps.
        if absent != 0 {
            self.full[id] = self.extend(row, &fresh, absent);
        }
        if !fresh.is_empty()
            && let Pending::Since(pending) = self.delta[id]
        {
            self.delta[id] = Pending::Since(self.add(pending, &fresh));
        }
        self.fresh = fresh;
    }

    /// Move the unseen part of the set of `value` to `out`.
    pub fn take_delta(&mut self, value: u32, out: &mut Vec<Chunk>) {
        out.clear();
        out.extend_from_slice(self.delta(value));
        self.reset_pending(value, Pending::Since(Row::default()));
    }

    /// The members of `value` that constraints have seen.
    pub fn seen(&self, value: u32, out: &mut Vec<Chunk>) {
        out.clear();
        if let Pending::Since(row) = self.delta[value as usize] {
            subtract(self.full(value), self.run(row), out);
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
        subtract(&theirs, &ours, &mut of_gone);
        subtract(&ours, &theirs, &mut of_keep);
        let unread = self.full(gone).to_vec();
        self.join(keep, &unread);
        let mut news = Vec::new();
        let mut rest = Vec::new();
        subtract(self.delta(keep), &theirs, &mut rest);
        subtract(&rest, &ours, &mut news);
        self.clear(gone);
        let pending = self.add(Row::default(), &news);
        self.reset_pending(keep, Pending::Since(pending));
        (of_gone, of_keep)
    }

    pub fn contains(&self, value: u32, object: u32) -> bool {
        let chunks = self.full(value);
        chunks
            .binary_search_by_key(&(object >> 6), |chunk| chunk.0)
            .is_ok_and(|at| chunks[at].1 >> (object & 63) & 1 == 1)
    }

    pub fn len(&self, value: u32) -> usize {
        self.full(value)
            .iter()
            .map(|chunk| chunk.1.count_ones() as usize)
            .sum()
    }

    pub fn is_empty(&self, value: u32) -> bool {
        self.full[value as usize].length == 0
    }

    /// The bytes of the pool and of the rows.
    pub fn bytes(&self) -> usize {
        self.pool.capacity() * size_of::<Chunk>()
            + self.full.capacity() * size_of::<Row>()
            + self.delta.capacity() * size_of::<Pending>()
    }
}

/// The members of `left` that are not in `right`.
fn subtract(left: &[Chunk], right: &[Chunk], out: &mut Vec<Chunk>) {
    let mut at = 0;
    for &(high, bits) in left {
        at += right[at..].partition_point(|chunk| chunk.0 < high);
        let other = right.get(at).filter(|chunk| chunk.0 == high);
        let bits = bits & !other.map_or(0, |chunk| chunk.1);
        if bits != 0 {
            out.push((high, bits));
        }
    }
}

pub fn members(chunks: &[Chunk], out: &mut Vec<u32>) {
    out.clear();
    for &(high, mut bits) in chunks {
        while bits != 0 {
            out.push(high << 6 | bits.trailing_zeros());
            bits &= bits - 1;
        }
    }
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
                    assert!(std::ptr::eq(sets.full(id), sets.delta(id)));
                    sets.take_delta(id, &mut sent);
                    assert_eq!(sent, first);
                }
                sets.join(id, &added);
                sets.seen(id, &mut sent);
                assert_eq!(sent, first);
                assert_eq!(sets.delta(id), chunks(next & !seen));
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
        let mut released = Vec::new();
        for (class, starts) in sets.free.iter().enumerate() {
            for &start in starts {
                released.extend(start..start + (1 << class));
            }
        }
        released.sort_unstable();
        assert!(released.into_iter().eq(0..sets.pool.len() as u32));
    }

    #[test]
    fn first_delivery_shares_relocated_words_and_drain_includes_later_facts() {
        let mut sets = Sets::default();
        sets.grow(1);
        sets.join(0, &[(4, 2)]);
        let mask = [3, 0, 0, 0, 7, 1];
        let offered = [(0, 5), (1, 8), (4, 13), (5, 1)];
        sets.join_operands(0, &offered, &mask);
        assert_eq!(sets.delta(0), &[(0, 1), (4, 7), (5, 1)]);
        assert!(std::ptr::eq(sets.full(0), sets.delta(0)));
        let mut sent = Vec::new();
        sets.take_delta(0, &mut sent);
        sets.join_operands(0, &offered, &mask);
        assert!(sets.delta(0).is_empty());
        sets.join(0, &[(0, 2), (2, 1), (4, 8)]);
        assert_eq!(sets.delta(0), &[(0, 2), (2, 1), (4, 8)]);
        assert_eq!(sets.words_joined, 12);
        assert_eq!(sets.drain(0), [(0, 3), (2, 1), (4, 15), (5, 1)]);
        assert!(sets.delta(0).is_empty());
        assert!(sets.full(0).is_empty());
    }
}
