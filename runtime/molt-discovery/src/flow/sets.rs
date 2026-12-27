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
    /// The capacity is `1 << class`, or 0 while `length` is 0.
    class: u8,
    owned: bool,
}

#[derive(Default)]
pub struct Sets {
    pool: Vec<Chunk>,
    free: [Vec<u32>; 32],
    full: Vec<Row>,
    /// The members of `full` that no edge and no constraint has seen.
    delta: Vec<Row>,
    fresh: Vec<Chunk>,
    pub words_joined: u64,
    pub unions: [Unions; 3],
    /// Who asks: 0 an edge that moves news, 1 a new edge, 2 one object.
    pub asker: usize,
}

/// The unions of a run, for a diagnostic.
#[derive(Clone, Copy, Debug, Default)]
pub struct Unions {
    pub all: u64,
    pub empty: u64,
    pub idle: u64,
    pub offered: u64,
    pub fresh: u64,
}

impl Sets {
    /// Give each value below `length` an empty set.
    pub fn grow(&mut self, length: usize) {
        self.full.resize(length, Row::default());
        self.delta.resize(length, Row::default());
    }

    fn run(&self, row: Row) -> &[Chunk] {
        &self.pool[row.start as usize..(row.start + row.length) as usize]
    }

    pub fn full(&self, value: u32) -> &[Chunk] {
        self.run(self.full[value as usize])
    }

    pub fn delta(&self, value: u32) -> &[Chunk] {
        self.run(self.delta[value as usize])
    }

    fn release(&mut self, row: Row) {
        if row.owned {
            self.free[row.class as usize].push(row.start);
        }
    }

    /// Room for `length` chunks; the first `row.length` stay.
    fn reserve(&mut self, row: &mut Row, length: usize) {
        if row.owned && length <= 1 << row.class {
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
        *row = Row {
            start,
            length: row.length,
            class,
            owned: true,
        };
    }

    /// Add chunks to a run. Both are sorted.
    fn add(&mut self, mut row: Row, added: &[Chunk]) -> Row {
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
        let row = std::mem::take(&mut self.full[value as usize]);
        let entries = self.run(row).to_vec();
        self.release(row);
        let pending = std::mem::take(&mut self.delta[value as usize]);
        self.release(pending);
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
        let known = self.full(value);
        let mut at = 0;
        for &(high, bits) in added {
            let bits = match mask {
                None => bits,
                Some(mask) => bits & mask[high as usize],
            };
            if bits == 0 {
                continue;
            }
            at += known[at..].partition_point(|chunk| chunk.0 < high);
            let old = known.get(at).filter(|chunk| chunk.0 == high);
            let bits = bits & !old.map_or(0, |chunk| chunk.1);
            if bits != 0 {
                fresh.push((high, bits));
            }
        }
        let grew = !fresh.is_empty();
        let count = |chunks: &[Chunk]| -> u64 {
            chunks.iter().map(|row| u64::from(row.1.count_ones())).sum()
        };
        let row = &mut self.unions[self.asker];
        row.all += 1;
        row.empty += u64::from(added.is_empty());
        row.idle += u64::from(!grew && !added.is_empty());
        row.offered += count(added);
        row.fresh += count(&fresh);
        if grew {
            self.full[value as usize] = self.add(self.full[value as usize], &fresh);
            self.delta[value as usize] = self.add(self.delta[value as usize], &fresh);
        }
        self.fresh = fresh;
    }

    /// Move the unseen part of the set of `value` to `out`.
    pub fn take_delta(&mut self, value: u32, out: &mut Vec<Chunk>) {
        out.clear();
        out.extend_from_slice(self.delta(value));
        let row = std::mem::take(&mut self.delta[value as usize]);
        self.release(row);
    }

    /// The members of `value` that constraints have seen.
    pub fn seen(&self, value: u32, out: &mut Vec<Chunk>) {
        out.clear();
        subtract(self.full(value), self.delta(value), out);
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
        let old = std::mem::take(&mut self.delta[keep as usize]);
        self.release(old);
        self.delta[keep as usize] = self.add(Row::default(), &news);
        for column in [&mut self.full, &mut self.delta] {
            let row = std::mem::take(&mut column[gone as usize]);
            if row.owned {
                self.free[row.class as usize].push(row.start);
            }
        }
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
            + (self.full.capacity() + self.delta.capacity()) * size_of::<Row>()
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
