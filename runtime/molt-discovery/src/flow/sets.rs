//! One growing object set for each value, with the part that is still to move.
//!
//! Short runs use contiguous index and mask columns. Long runs use
//! ordered references to immutable intervals of the same columns.
//! Sharing follows contents, while each reader owns its delivery history.

use std::num::NonZeroU32;

use super::room::{Table, room_exact};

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

pub(super) fn opens((index, bits): Chunk) -> bool {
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
    // A tiled start indexes the live directory table. It can have the
    // same numeric value as an unrelated flat start.
    const TILED: u32 = 1 << 28;
    const LEN_MASK: u32 = Self::TILED - 1;

    fn tiled(self) -> bool {
        self.packed & Self::TILED != 0
    }

    fn same(self, other: Self) -> bool {
        self.start == other.start && self.tiled() == other.tiled() && self.len() == other.len()
    }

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

/// A fixed interval of word IDs. Adding a sparse key never shifts
/// another interval's contents or changes its identity.
const TILE: usize = 256;
const fn region(key: u32) -> u32 {
    key / TILE as u32
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Span<'a> {
    indices: &'a [u32],
    bits: &'a [u64],
}

impl<'a> Span<'a> {
    #[inline]
    fn discard(&mut self, n: usize) {
        self.indices = &self.indices[n..];
        self.bits = &self.bits[n..];
    }
    fn first(self) -> Option<Chunk> {
        Some((*self.indices.first()?, self.bits[0]))
    }
    fn prefix(self, n: usize) -> Self {
        Self {
            indices: &self.indices[..n],
            bits: &self.bits[..n],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TileId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Part {
    region: u32,
    id: TileId,
}

struct Tile {
    row: Row,
    count: u32,
    // The digest locates candidates. Equality always checks both columns.
    digest: u64,
    next: Option<TileId>,
}

impl Storage {
    #[inline]
    fn span(&self, row: Row) -> Span<'_> {
        debug_assert!(!row.tiled());
        let (columns, start) = self.read(row.offset());
        let end = start + row.len();
        Span {
            indices: &columns.indices[start..end],
            bits: &columns.bits[start..end],
        }
    }
}

/// The digest is additive on disjoint bits. Rotation is a permutation,
/// so each new bit contributes exactly once even inside an existing
/// mask. Hashes only select the chain for an exact column comparison.
#[inline]
fn contribution(key: u32, bits: u64) -> u64 {
    let factor = u64::from(key)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .rotate_right(32)
        | 1;
    bits.rotate_left(key).wrapping_mul(factor)
}

#[derive(Default)]
struct Directory {
    parts: Vec<Part>,
    extra: u32,
}

#[derive(Default)]
struct Tiles {
    storage: Storage,
    holes: [Vec<u32>; TILE.ilog2() as usize + 1],
    heads: super::IntMap<u64, TileId>,
    slots: Vec<Tile>,
    vacant: Vec<TileId>,
    rows: Vec<Directory>,
    free: Vec<u32>,
    insertions: Vec<(usize, Part)>,
}

impl Tiles {
    #[inline]
    fn span(&self, part: Part) -> Span<'_> {
        self.storage.span(self.slots[part.id.0 as usize].row)
    }

    /// Tiles already have exact owner counts. Their payload needs only
    /// page spans, with one free list for each power of two up to TILE.
    fn store(&mut self, words: Span<'_>) -> Row {
        let length = words.indices.len();
        let width = length.next_power_of_two();
        let start = self.holes[width.ilog2() as usize]
            .pop()
            .unwrap_or_else(|| self.storage.append(width));
        self.storage.acquire(start as usize, width);
        let (columns, at) = self.storage.write(start as usize);
        columns.indices[at..at + length].copy_from_slice(words.indices);
        columns.bits[at..at + length].copy_from_slice(words.bits);
        Row::allocated(start, length, 0)
    }

    fn intern(&mut self, words: Span<'_>) -> TileId {
        let mut digest = 0u64;
        for (&key, &bits) in words.indices.iter().zip(words.bits) {
            digest = digest.wrapping_add(contribution(key, bits));
        }
        self.intern_at(words, digest)
    }

    fn intern_at(&mut self, words: Span<'_>, digest: u64) -> TileId {
        let head = self.heads.get(&digest).copied();
        let mut link = head;
        while let Some(id) = link {
            let tile = &mut self.slots[id.0 as usize];
            if self.storage.span(tile.row) == words {
                tile.count = tile
                    .count
                    .checked_add(1)
                    .expect("too many references to a set tile");
                return id;
            }
            link = tile.next;
        }
        let tile = Tile {
            row: self.store(words),
            digest,
            next: head,
            count: 1,
        };
        let id = if let Some(id) = self.vacant.pop() {
            self.slots[id.0 as usize] = tile;
            id
        } else {
            let id = TileId(u32::try_from(self.slots.len()).expect("too many set tiles"));
            self.slots.push(tile);
            id
        };
        self.heads.insert(digest, id);
        id
    }

    fn release_part(&mut self, id: TileId) {
        let tile = &mut self.slots[id.0 as usize];
        tile.count -= 1;
        if tile.count != 0 {
            return;
        }
        let digest = tile.digest;
        let next = tile.next.take();
        let row = std::mem::take(&mut tile.row);
        self.storage.release(row.offset(), row.capacity());
        self.holes[row.capacity().ilog2() as usize].push(row.offset() as u32);
        let head = self.heads[&digest];
        if head == id {
            if let Some(next) = next {
                self.heads.insert(digest, next);
            } else {
                self.heads.remove(&digest);
            }
        } else {
            let mut prior = head;
            loop {
                let prev = &mut self.slots[prior.0 as usize];
                if prev.next == Some(id) {
                    prev.next = next;
                    break;
                }
                prior = prev.next.expect("unlinked live set tile");
            }
        }
        self.vacant.push(id);
    }

    fn publish(&mut self, parts: Vec<Part>, length: usize) -> Row {
        let slot = if let Some(slot) = self.free.pop() {
            self.rows[slot as usize].parts = parts;
            slot
        } else {
            let slot = u32::try_from(self.rows.len()).expect("too many set directories");
            self.rows.push(Directory { parts, extra: 0 });
            slot
        };
        let mut row = Row::allocated(slot, length, 0);
        row.packed |= Row::TILED;
        row
    }

    fn promote(&mut self, mut flat: Span<'_>) -> Row {
        let length = flat.indices.len();
        let mut parts = Vec::with_capacity(length.div_ceil(TILE));
        while let Some((key, _)) = flat.first() {
            let index = region(key);
            let n = flat.indices.partition_point(|&k| region(k) == index);
            let id = self.intern(flat.prefix(n));
            parts.push(Part { region: index, id });
            flat.discard(n);
        }
        self.publish(parts, length)
    }

    fn release(&mut self, row: Row) {
        let dir = &mut self.rows[row.offset()];
        if dir.extra != 0 {
            dir.extra -= 1;
            return;
        }
        for part in std::mem::take(&mut dir.parts) {
            self.release_part(part.id);
        }
        self.free.push(row.offset() as u32);
    }

    fn make_unique(&mut self, row: &mut Row) {
        let dir = &mut self.rows[row.offset()];
        if dir.extra == 0 {
            return;
        }
        dir.extra -= 1;
        let parts = dir.parts.clone();
        for part in &parts {
            let count = &mut self.slots[part.id.0 as usize].count;
            *count = count
                .checked_add(1)
                .expect("too many references to a set tile");
        }
        *row = self.publish(parts, row.len());
    }

    /// A drained change is a subset of its live producer. For each
    /// region represented in that change, identical immutable IDs prove
    /// the receiver already owns every offered bit. Ignore intervening
    /// regions that the change never mentions. The two directories are
    /// borrowed from the same pool for the lifetime of this comparison.
    fn covers(&self, source: Row, target: Row, mut change: &[Chunk]) -> bool {
        if !source.tiled() || !target.tiled() {
            return false;
        }
        let mut left = &self.rows[source.offset()].parts[..];
        let mut right = &self.rows[target.offset()].parts[..];
        while let Some(&(word, _)) = change.first() {
            let key = region(word);
            let Some(producer) = take_region(&mut left, key) else {
                return false;
            };
            if take_region(&mut right, key) != Some(producer) {
                return false;
            }
            // One sorted interval has at most TILE different word IDs.
            // A short final interval needs no boundary search.
            if region(change[change.len() - 1].0) == key {
                return true;
            }
            let bound = change.len().min(TILE);
            let count = 1 + change[1..bound].partition_point(|c| region(c.0) == key);
            change = &change[count..];
        }
        true
    }

    /// Walk only offered intervals. Delay the copy of a shared directory
    /// until the first new bit. Scatter inserted references in one reverse
    /// pass so a sparse batch never shifts a suffix once per new interval.
    fn update(
        &mut self,
        row: &mut Row,
        offered: &[Chunk],
        mut fresh: Option<&mut Vec<Chunk>>,
        scratch: &mut Union,
    ) -> Growth {
        if let Some(out) = &mut fresh {
            out.clear();
        }
        let mut growth = Growth::Unchanged;
        let mut length = row.len();
        let mut at = 0;
        self.insertions.clear();
        for batch in offered.chunk_by(|a, b| region(a.0) == region(b.0)) {
            let key = region(batch[0].0);
            let parts = &self.rows[row.offset()].parts;
            let mut remaining = &parts[at..];
            let old = take_region(&mut remaining, key);
            // A visited entry is consumed even on a duplicate offer.
            // Absent entries keep their insertion rank in the old row.
            at = parts.len() - remaining.len();
            let span = old.map(|p| self.span(p)).unwrap_or_default();
            let Some(first) = scratch.merge(span, batch, &mut fresh) else {
                continue;
            };
            length += scratch.len - span.indices.len();
            if growth == Growth::Unchanged {
                growth = if opens(first) {
                    Growth::Opened
                } else {
                    Growth::Members
                };
                self.make_unique(row);
            }
            let prior_digest = old.map_or(0, |p| self.slots[p.id.0 as usize].digest);
            let id = self.intern_at(scratch.span(), prior_digest.wrapping_add(scratch.delta));
            let part = Part { region: key, id };
            if let Some(prior) = old {
                self.rows[row.offset()].parts[at - 1] = part;
                self.release_part(prior.id);
            } else {
                self.insertions.push((at, part));
            }
        }
        if growth != Growth::Unchanged {
            let parts = &mut self.rows[row.offset()].parts;
            if let Some(&(_, fill)) = self.insertions.last() {
                let mut end = parts.len();
                parts.resize(end + self.insertions.len(), fill);
                for (i, &(rank, part)) in self.insertions.iter().enumerate().rev() {
                    parts.copy_within(rank..end, rank + i + 1);
                    parts[rank + i] = part;
                    end = rank;
                }
            }
            assert!(length <= Row::LEN_MASK as usize, "set row length overflow");
            row.packed = Row::TILED | length as u32;
        }
        growth
    }

    fn bytes(&self) -> usize {
        self.slots.capacity() * size_of::<Tile>()
            + self.storage.bytes()
            + self.holes.iter().map(Vec::capacity).sum::<usize>() * size_of::<u32>()
            + self.heads.capacity() * (size_of::<(u64, TileId)>() + 1)
            + self.vacant.capacity() * size_of::<TileId>()
            + self.rows.capacity() * size_of::<Directory>()
            + self
                .rows
                .iter()
                .map(|r| r.parts.capacity() * size_of::<Part>())
                .sum::<usize>()
            + self.free.capacity() * size_of::<u32>()
            + self.insertions.capacity() * size_of::<(usize, Part)>()
    }
}

/// One reusable workspace per pool. Unchanged intervals skip the copy.
struct Union {
    indices: [u32; TILE],
    bits: [u64; TILE],
    len: usize,
    delta: u64,
}

impl Default for Union {
    fn default() -> Self {
        Self {
            indices: [0; TILE],
            bits: [0; TILE],
            len: 0,
            delta: 0,
        }
    }
}

impl Union {
    fn span(&self) -> Span<'_> {
        Span {
            indices: &self.indices[..self.len],
            bits: &self.bits[..self.len],
        }
    }
    fn append(&mut self, words: Span<'_>) {
        let end = self.len + words.indices.len();
        self.indices[self.len..end].copy_from_slice(words.indices);
        self.bits[self.len..end].copy_from_slice(words.bits);
        self.len = end;
    }
    fn merge(
        &mut self,
        old: Span<'_>,
        batch: &[Chunk],
        fresh: &mut Option<&mut Vec<Chunk>>,
    ) -> Option<Chunk> {
        self.len = 0;
        self.delta = 0;
        let mut first = None;
        let mut cursor = 0;
        let mut start = 0;
        for &(k, bits) in batch {
            if bits == 0 {
                continue;
            }
            cursor += lower(&old.indices[cursor..], k);
            let hit = old.indices.get(cursor) == Some(&k);
            let before = if hit { old.bits[cursor] } else { 0 };
            let news = bits & !before;
            if news != 0 {
                first.get_or_insert((k, news));
                if let Some(out) = fresh {
                    out.push((k, news));
                }
                self.delta = self.delta.wrapping_add(contribution(k, news));
                if start < cursor {
                    let mut saved = old.prefix(cursor);
                    saved.discard(start);
                    self.append(saved);
                }
                self.indices[self.len] = k;
                self.bits[self.len] = bits | before;
                self.len += 1;
                start = cursor + usize::from(hit);
            }
            cursor += usize::from(hit);
        }
        if first.is_some() && start < old.indices.len() {
            let mut tail = old;
            tail.discard(start);
            self.append(tail);
        }
        first
    }
}

/// The sparse index and bits of one set in strictly increasing order.
/// The borrow protects both the directory and all of its member tiles.
#[derive(Clone, Copy)]
pub struct WordRun<'a> {
    pool: &'a Pool,
    row: Row,
}

/// The part of a value already delivered to existing readers. A late
/// reader can query the marker without enumerating any concrete words.
pub(super) struct SeenWords<'a> {
    full: WordRun<'a>,
    pending: WordRun<'a>,
}

impl<'a> SeenWords<'a> {
    pub(super) fn is_open(&self) -> bool {
        self.full.is_open() && !self.pending.is_open()
    }

    pub(super) fn iter(self) -> impl Iterator<Item = Chunk> + 'a {
        self.full.difference(self.pending)
    }
}

impl std::fmt::Debug for WordRun<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl PartialEq for WordRun<'_> {
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }
        if std::ptr::eq(self.pool, other.pool) {
            if self.row.same(other.row) {
                return true;
            }
            if self.row.tiled() && other.row.tiled() {
                return self.parts() == other.parts();
            }
        }
        if !self.row.tiled() && !other.row.tiled() {
            return self.head() == other.head();
        }
        self.iter().eq(other.iter())
    }
}

impl Eq for WordRun<'_> {}

struct Words<'a> {
    tiles: &'a Tiles,
    remaining: &'a [Part],
    span: Span<'a>,
    left: usize,
    at: usize,
}

impl Iterator for Words<'_> {
    type Item = Chunk;
    #[inline]
    fn next(&mut self) -> Option<Chunk> {
        if self.at == self.span.indices.len() {
            let (first, tail) = self.remaining.split_first()?;
            self.span = self.tiles.span(*first);
            self.remaining = tail;
            self.at = 0;
        }
        let word = (self.span.indices[self.at], self.span.bits[self.at]);
        self.at += 1;
        self.left -= 1;
        Some(word)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}
impl ExactSizeIterator for Words<'_> {}

/// A subtraction or a subset check can ignore shared intervals. The
/// intersection of two pending histories must still visit every word.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shared {
    Omit,
    Visit,
}

/// Both directories are in absolute word order. Consume each matched
/// interval only once, including when the two rows have different gaps.
#[inline]
fn take_region(parts: &mut &[Part], key: u32) -> Option<Part> {
    if parts.first()?.region < key {
        let mut skip = 1;
        if parts.len() > 1 && parts[1].region < key {
            skip += parts[1..].partition_point(|p| p.region < key);
        }
        *parts = &parts[skip..];
    }
    let (&part, tail) = parts.split_first()?;
    if part.region != key {
        return None;
    }
    *parts = tail;
    Some(part)
}

struct Alignment<'a> {
    left: &'a Tiles,
    right: &'a Tiles,
    pending: &'a [Part],
    against: &'a [Part],
    offered: Span<'a>,
    known: Span<'a>,
    omit_shared: bool,
    tiled_right: bool,
}

impl Alignment<'_> {
    /// Match directory entries before following either payload. A tile
    /// ID means the same contents only within its owning live pool.
    fn advance(&mut self) -> Option<()> {
        loop {
            let (&part, remaining) = self.pending.split_first()?;
            self.pending = remaining;
            if self.tiled_right {
                let matched = take_region(&mut self.against, part.region);
                if self.omit_shared && matched == Some(part) {
                    continue;
                }
                self.known = matched.map(|p| self.right.span(p)).unwrap_or_default();
            }
            self.offered = self.left.span(part);
            return Some(());
        }
    }
}

impl Iterator for Alignment<'_> {
    type Item = (u32, u64, u64);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.offered.indices.is_empty() {
            self.advance()?;
        }
        let (key, bits) = self.offered.first()?;
        self.offered.discard(1);
        // A flat left run can straddle many regions on the right.
        if !self.against.is_empty() && self.against[0].region <= region(key) {
            self.known = take_region(&mut self.against, region(key))
                .map(|p| self.right.span(p))
                .unwrap_or_default();
        }
        self.known.discard(lower(self.known.indices, key));
        let existing = if self.known.indices.first() == Some(&key) {
            let result = self.known.bits[0];
            self.known.discard(1);
            result
        } else {
            0
        };
        Some((key, bits, existing))
    }
}

impl<'a> WordRun<'a> {
    fn parts(self) -> &'a [Part] {
        &self.pool.tiles.rows[self.row.offset()].parts
    }

    #[inline]
    fn head(self) -> Span<'a> {
        if self.row.tiled() {
            self.pool.tiles.span(self.parts()[0])
        } else {
            self.pool.flat(self.row)
        }
    }

    pub fn len(&self) -> usize {
        self.row.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn is_open(&self) -> bool {
        self.first().is_some_and(opens)
    }
    pub fn first(&self) -> Option<Chunk> {
        self.head().first()
    }

    #[inline]
    pub fn iter(self) -> impl ExactSizeIterator<Item = Chunk> + 'a {
        Words {
            tiles: &self.pool.tiles,
            remaining: if self.row.tiled() {
                &self.parts()[1..]
            } else {
                &[]
            },
            span: self.head(),
            left: self.len(),
            at: 0,
        }
    }

    fn bits_at(self, key: u32) -> u64 {
        let span = if self.row.tiled() {
            let parts = self.parts();
            let Ok(at) = parts.binary_search_by_key(&region(key), |p| p.region) else {
                return 0;
            };
            self.pool.tiles.span(parts[at])
        } else {
            self.head()
        };
        span.indices.binary_search(&key).map_or(0, |i| span.bits[i])
    }

    fn aligned(self, other: Self, shared: Shared) -> Alignment<'a> {
        let cursor = |row: Self| {
            if row.row.tiled() {
                (row.parts(), Span::default())
            } else {
                (&[][..], row.head())
            }
        };
        let (pending, offered) = cursor(self);
        let (against, known) = cursor(other);
        Alignment {
            left: &self.pool.tiles,
            right: &other.pool.tiles,
            pending,
            against,
            offered,
            known,
            omit_shared: shared == Shared::Omit && std::ptr::eq(self.pool, other.pool),
            tiled_right: other.row.tiled(),
        }
    }

    /// The change a new edge can deliver. Both runs are immutable
    /// until the receiver absorbs this difference.
    pub(super) fn difference(self, known: Self) -> impl Iterator<Item = Chunk> + 'a {
        self.aligned(known, Shared::Omit)
            .filter_map(|(key, bits, existing)| {
                let fresh = bits & !existing;
                (fresh != 0).then_some((key, fresh))
            })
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

/// The two value tables share one address space.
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
            room_exact(Table::Sets, right, target);
            room_exact(Table::Sets, left, target);
        } else {
            room_exact(Table::Sets, left, target);
            room_exact(Table::Sets, right, target);
        }
    }
}

/// Insertion rank in the old run and index in this offer.
#[derive(Clone, Copy)]
struct Gap {
    rank: u32,
    source: u32,
}

/// Absolute word offsets keep rows compact. Each run lives in one pair
/// of contiguous slices, even when the run covers several address pages.
/// Growing the directory never relocates a live word.
const PAGE: usize = 1 << 13;

#[derive(Default)]
struct Columns {
    indices: Box<[u32]>,
    bits: Box<[u64]>,
}

impl Columns {
    fn new(width: usize) -> Self {
        Self {
            indices: vec![0; width].into_boxed_slice(),
            bits: vec![0; width].into_boxed_slice(),
        }
    }

    fn bytes(&self) -> usize {
        self.indices.len() * size_of::<u32>() + self.bits.len() * size_of::<u64>()
    }
}

#[derive(Default)]
struct Page {
    /// Continuations of a wide run point back to the first page.
    first: usize,
    issued: usize,
    live: usize,
    columns: Columns,
}

struct Storage {
    pages: Vec<Page>,
    tail: usize,
    /// Keep at most one normal buffer for alternating release and growth.
    spare: Columns,
}

impl Default for Storage {
    fn default() -> Self {
        Self {
            pages: vec![Page::default()],
            tail: 0,
            spare: Columns::default(),
        }
    }
}

impl Storage {
    fn locate(&self, offset: usize) -> (usize, usize) {
        let first = self.pages[offset / PAGE].first;
        (first, offset - first * PAGE)
    }

    fn read(&self, offset: usize) -> (&Columns, usize) {
        let (first, at) = self.locate(offset);
        (&self.pages[first].columns, at)
    }

    fn write(&mut self, offset: usize) -> (&mut Columns, usize) {
        let (first, at) = self.locate(offset);
        (&mut self.pages[first].columns, at)
    }

    fn append(&mut self, width: usize) -> u32 {
        let mut first = self.tail;
        if width > PAGE - self.pages[first].issued {
            first = self.pages.len();
            let room = (u32::MAX as usize).saturating_sub(first.saturating_mul(PAGE));
            assert!(width <= room, "set columns exceed the row address space");
            self.pages
                .resize_with(first + width.div_ceil(PAGE), || Page {
                    first,
                    ..Page::default()
                });
            if width <= PAGE {
                self.tail = first;
            }
        }
        let page = &mut self.pages[first];
        let start = first * PAGE + page.issued;
        assert!(
            width <= u32::MAX as usize - start,
            "set columns exceed the row address space"
        );
        page.issued += width;
        start as u32
    }

    /// Free lists own logical spans. Their contents are dead, so a span
    /// can recover any backing buffer before its caller fills the run.
    fn acquire(&mut self, base: usize, width: usize) {
        let page = &mut self.pages[base / PAGE];
        if page.live == 0 {
            page.columns = if page.issued <= PAGE && !self.spare.indices.is_empty() {
                std::mem::take(&mut self.spare)
            } else {
                Columns::new(page.issued.max(PAGE))
            };
        }
        page.live += width;
        debug_assert!(page.live <= page.issued);
    }

    fn release(&mut self, base: usize, width: usize) {
        let page = &mut self.pages[base / PAGE];
        page.live -= width;
        if page.live == 0 {
            let empty = std::mem::take(&mut page.columns);
            if page.issued <= PAGE {
                self.spare = empty;
            }
        }
    }

    fn relocate(&mut self, from: std::ops::Range<usize>, to: usize) {
        let len = from.len();
        let (source, a) = self.locate(from.start);
        let (target, b) = self.locate(to);
        if source == target {
            let row = &mut self.pages[source].columns;
            row.indices.copy_within(a..a + len, b);
            row.bits.copy_within(a..a + len, b);
        } else {
            let [src, dst] = self
                .pages
                .get_disjoint_mut([source, target])
                .expect("distinct set pages");
            dst.columns.indices[b..b + len].copy_from_slice(&src.columns.indices[a..a + len]);
            dst.columns.bits[b..b + len].copy_from_slice(&src.columns.bits[a..a + len]);
        }
    }

    fn bytes(&self) -> usize {
        self.pages.capacity() * size_of::<Page>()
            + self.spare.bytes()
            + self.pages.iter().map(|p| p.columns.bytes()).sum::<usize>()
    }
}

#[derive(Default)]
struct Pool {
    tiles: Tiles,
    scratch: Union,
    gaps: Vec<Gap>,
    extra_owners: Vec<u32>,
    storage: Storage,
    free: [[Vec<u32>; 4]; 31],
}

impl Pool {
    fn run(&self, row: Row) -> WordRun<'_> {
        WordRun { pool: self, row }
    }

    fn flat(&self, row: Row) -> Span<'_> {
        self.storage.span(row)
    }

    fn duplicate(&mut self, row: Row) -> Row {
        let copy = self.allocate(row.len(), 0);
        let start = row.offset();
        self.storage
            .relocate(start..start + row.len(), copy.offset());
        copy
    }

    /// Keep logical reads independent of where unused capacity sits.
    /// The last spare index before the live run holds the distance
    /// back to the physical allocation. No extra slot is allocated.
    fn base(&self, row: Row) -> usize {
        let start = row.offset();
        if row.packed & Row::FRONT != 0 {
            let (columns, at) = self.storage.read(start - 1);
            start - columns.indices[at] as usize
        } else {
            start
        }
    }

    fn place(&mut self, base: usize, start: usize, length: usize, class: usize) -> Row {
        let mut row = Row::allocated(start as u32, length, class);
        debug_assert!(base <= start && start + length <= base + row.capacity());
        if start != base {
            let (columns, at) = self.storage.write(start - 1);
            columns.indices[at] = (start - base) as u32;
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
        if row.tiled() {
            let extra = &mut self.tiles.rows[row.offset()].extra;
            *extra = extra
                .checked_add(1)
                .expect("too many owners of a set directory");
            return row;
        }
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
        if row.tiled() {
            return self.tiles.rows[row.offset()].extra;
        }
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
            return before.same(current) && self.extra(before) >= 2;
        }
        before.same(current) || self.run(before) == self.run(current)
    }

    fn release(&mut self, row: Row) {
        if row.tiled() {
            self.tiles.release(row);
            return;
        }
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
            self.storage.release(base, row.capacity());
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
            .unwrap_or_else(|| (preferred, self.storage.append(Row::span(upper, preferred))));
        let width = Row::span(upper, class);
        self.storage.acquire(start as usize, width);
        let front = (width - length) / 2;
        self.place(start as usize, start as usize + front, length, class)
    }

    /// A row crosses the interval threshold at most once. A directory
    /// retains ownership of every referenced tile until its final release.
    fn partition(&mut self, row: Row) -> Row {
        if row.len() <= TILE {
            return row;
        }
        let (columns, start) = self.storage.read(row.offset());
        let range = start..start + row.len();
        let tiled = self.tiles.promote(Span {
            indices: &columns.indices[range.clone()],
            bits: &columns.bits[range],
        });
        self.release(row);
        tiled
    }

    fn update(
        &mut self,
        row: &mut Row,
        offered: &[Chunk],
        fresh: Option<&mut Vec<Chunk>>,
    ) -> Growth {
        if row.tiled() {
            return self.tiles.update(row, offered, fresh, &mut self.scratch);
        }
        let growth = self.absorb(row, offered, fresh);
        *row = self.partition(*row);
        growth
    }

    fn pending(&mut self, words: &[Chunk]) -> Row {
        let row = self.initial(words, words.len());
        self.partition(row)
    }

    /// Merge an ordered batch into a run. Only a set with readers
    /// needs to record which bits changed for later delivery.
    fn absorb(
        &mut self,
        row: &mut Row,
        mut offered: &[Chunk],
        mut fresh: Option<&mut Vec<Chunk>>,
    ) -> Growth {
        if let Some(out) = &mut fresh {
            out.clear();
        }
        let mut at = 0;
        if self.extra(*row) != 0 {
            // The copy preserves ranks. Keep the first changed word and
            // its lower bound so the union skips the proven prefix.
            let run = self.flat(*row);
            loop {
                let Some(&(key, bits)) = offered.first() else {
                    return Growth::Unchanged;
                };
                if bits != 0 {
                    at += lower(&run.indices[at..], key);
                    if run.indices.get(at) != Some(&key) || bits & !run.bits[at] != 0 {
                        break;
                    }
                    at += 1;
                }
                offered = &offered[1..];
            }
            let copy = self.duplicate(*row);
            self.release(*row);
            *row = copy;
        }
        let (columns, start) = self.storage.write(row.offset());
        let end = start + row.len();
        let known = &columns.indices[start..end];
        let data = &mut columns.bits[start..end];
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
        let (columns, start) = self.storage.write(row.offset());
        let mut at = start;
        for &(high, bits) in offered {
            if bits != 0 {
                columns.indices[at] = high;
                columns.bits[at] = bits;
                at += 1;
            }
        }
        debug_assert_eq!(at, start + length);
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
            self.storage
                .relocate(old + span.start..old + span.end, start + span.start + i);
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
        let (columns, start) = self.storage.write(next.offset());
        for (i, gap) in self.gaps.iter().enumerate() {
            let at = start + gap.rank as usize + i;
            (columns.indices[at], columns.bits[at]) = offered[gap.source as usize];
        }
        next
    }

    fn bytes(&self) -> usize {
        self.storage.bytes()
            + self.tiles.bytes()
            + (self.extra_owners.capacity()
                + self.free.iter().flatten().map(Vec::capacity).sum::<usize>())
                * size_of::<u32>()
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
    peers: Peers,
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
        let growth = pool.update(row, offered, saved);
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

/// A weak directory for equal results reached by different transitions.
/// Each slot names a reader, never an allocation. Draining, moving or
/// retiring that reader requires no invalidation. Recheck the entire
/// current row before taking ownership, even on a directory hit.
#[derive(Default)]
struct Peers(Vec<u32>);

impl Peers {
    /// A comparison can cost the width of the result. Charge it either
    /// to a batch at least as wide as the old input, or to crossing a
    /// power of two. Between drains the sum of crossed widths is linear
    /// in the number of inserted words, even for lockstep appends.
    fn eligible(before: usize, after: Row, batch: usize) -> bool {
        after.wide() && (batch >= before || after.len() > before.next_power_of_two())
    }

    fn share(
        &mut self,
        pool: &mut Pool,
        row: Row,
        reader: u32,
        count: usize,
        current: impl FnOnce(usize) -> Option<Row>,
    ) -> Row {
        use std::hash::Hasher;
        let slots = count.div_ceil(BLOCK).next_power_of_two();
        if slots > self.0.len() {
            self.0.resize(slots, super::NONE);
        }
        let words = pool.run(row);
        let mut hash = super::IntHasher::default();
        hash.write_usize(words.len());
        // Sample one mask per cache line. A collision costs one failed
        // comparison and replaces the hint. No probing or retained rows.
        if row.tiled() {
            for part in words.parts() {
                hash.write_u32(part.id.0);
            }
        } else {
            let span = words.head();
            for &bits in span.bits.iter().step_by(64 / size_of::<u64>()) {
                hash.write_u64(bits);
            }
            hash.write_u32(span.indices[words.len() - 1]);
            hash.write_u64(span.bits[words.len() - 1]);
        }
        let at = hash.finish() as usize & (slots - 1);
        let peer = std::mem::replace(&mut self.0[at], reader);
        if peer != super::NONE
            && peer != reader
            && let Some(other) = current(peer as usize)
            && !row.same(other)
            && words == pool.run(other)
        {
            pool.release(row);
            return pool.retain(other);
        }
        row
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

    /// Forward a drained change of a live producer. Its full set
    /// contains every bit in the change, even after cycle contraction.
    /// Equal membership certifies the entire offer. Delivery histories
    /// can differ and must remain untouched.
    pub(super) fn forward(&mut self, src: u32, dst: u32, delta: &[Chunk]) -> Growth {
        let from = self.full[src as usize];
        let to = self.full[dst as usize];
        // Shared storage gives a constant-time proof. Compare separate
        // columns only when the offer pays for their whole width.
        let whole = from.len() == to.len()
            && (from.same(to)
                || (from.len() == delta.len() && self.pool.run(from) == self.pool.run(to)));
        if whole || self.pool.tiles.covers(from, to, delta) {
            // Logical work counts offers, including covered ones.
            self.words_joined += delta.len() as u64;
            return Growth::Unchanged;
        }
        self.join(dst, delta)
    }

    /// Add `added` to the set of `value`. Word indices must strictly increase.
    pub fn join(&mut self, value: u32, added: &[Chunk]) -> Growth {
        self.words_joined += added.len() as u64;
        let id = value as usize;
        let full = &mut self.full[id];
        let previous = full.len();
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
                    (self.pool.update(full, added, out), &self.fresh)
                }
            };
        // Pending is a subset of full. Only the difference belongs
        // to the next delivery, regardless of the offer's full size.
        if growth != Growth::Unchanged
            && let Pending::Since(row) = pending
        {
            let old = row.len();
            let queued = self
                .delivery
                .try_share(&mut self.pool, row, fresh, None)
                .unwrap_or_else(|| self.pool.update(row, fresh, None));
            debug_assert_eq!(queued, growth);
            if Peers::eligible(old, *row, fresh.len()) {
                let after = *row;
                let shared = self.delivery.peers.share(
                    &mut self.pool,
                    after,
                    value,
                    self.delta.len(),
                    |i| match self.delta[i] {
                        Pending::Since(row) => Some(row),
                        Pending::First => None,
                    },
                );
                self.delta[id] = Pending::Since(shared);
            }
        }
        if growth != Growth::Unchanged && Peers::eligible(previous, *full, added.len()) {
            let after = *full;
            self.full[id] =
                self.membership
                    .peers
                    .share(&mut self.pool, after, value, self.full.len(), |i| {
                        Some(self.full[i])
                    });
        }
        growth
    }

    /// A new reader has no private delivery history yet. If its current
    /// input is covered by the producer, the union is exactly the producer's
    /// immutable row. Growth of either value will detach it on first write.
    /// Return None when a private union or a separate delta is required.
    pub(super) fn inherit(&mut self, src: u32, dst: u32) -> Option<Growth> {
        let source = self.full[src as usize];
        let target = self.full[dst as usize];
        if source.len() == 0 || (target.len() != 0 && source.same(target)) {
            return Some(Growth::Unchanged);
        }
        if !source.wide()
            || !matches!(self.delta[dst as usize], Pending::First)
            || target.len() > source.len()
        {
            return None;
        }
        let incoming = self.pool.run(source);
        let prior = self.pool.run(target);
        let mut equal = prior.len() == incoming.len();
        for (_, bits, offered) in prior.aligned(incoming, Shared::Omit) {
            if bits & !offered != 0 {
                return None;
            }
            equal &= bits == offered;
        }
        if equal {
            return Some(Growth::Unchanged);
        }
        let opened = !prior.is_open() && incoming.is_open();
        self.full[dst as usize] = self.pool.retain(source);
        self.pool.release(target);
        Some(if opened {
            Growth::Opened
        } else {
            Growth::Members
        })
    }

    /// Move the unseen part of the set of `value` to `out`.
    pub fn take_delta(&mut self, value: u32, out: &mut Vec<Chunk>) {
        out.clear();
        out.extend(self.delta(value).iter());
        self.reset_pending(value, Pending::Since(Row::default()));
    }

    /// Before the first delivery the entire value is pending.
    pub(super) fn history(&self, value: u32) -> Option<SeenWords<'_>> {
        match self.delta[value as usize] {
            Pending::First => None,
            Pending::Since(row) => Some(SeenWords {
                full: self.full(value),
                pending: self.pool.run(row),
            }),
        }
    }

    /// The members of `value` that constraints have seen.
    pub fn seen(&self, value: u32, out: &mut Vec<Chunk>) {
        out.clear();
        if let Some(history) = self.history(value) {
            out.extend(history.iter());
        }
    }

    /// Put the set of `gone` into the set of `keep`. The delta is then what
    /// neither had seen. Gives what only `gone` had seen and what only
    /// `keep` had seen.
    pub fn merge(&mut self, keep: u32, gone: u32) -> (Vec<Chunk>, Vec<Chunk>) {
        let mut moved = Vec::new();
        let retained = self.merge_into(keep, gone, Some(&mut moved));
        (retained, moved)
    }

    /// Return the replay for existing readers. Append the other direction
    /// only when readers moved. Both delivery histories always contribute
    /// to the merged pending set, even if a side has no readers left.
    pub(super) fn merge_into(
        &mut self,
        keep: u32,
        gone: u32,
        moved: Option<&mut Vec<Chunk>>,
    ) -> Vec<Chunk> {
        // In a copy cycle the two full sets already agree. Within
        // that common universe the delivered sets are complements of
        // the pending sets. A reader on either side missed exactly its
        // own pending bits minus the other side's pending bits. Only
        // their intersection is still pending for both.
        if self.full(keep) == self.full(gone) {
            let left = self.delta(keep);
            let right = self.delta(gone);
            let to_left: Vec<_> = left.difference(right).collect();
            if let Some(out) = moved {
                out.extend(right.difference(left));
            }
            if !to_left.is_empty() {
                let both: Vec<_> = left
                    .aligned(right, Shared::Visit)
                    .filter_map(|(key, a, b)| {
                        let bits = a & b;
                        (bits != 0).then_some((key, bits))
                    })
                    .collect();
                let pending = self.pool.pending(&both);
                self.reset_pending(keep, Pending::Since(pending));
            }
            self.clear(gone);
            return to_left;
        }

        let (mut ours, mut theirs) = (Vec::new(), Vec::new());
        self.seen(keep, &mut ours);
        self.seen(gone, &mut theirs);
        let mut of_gone = Vec::new();
        subtract(theirs.iter().copied(), ours.iter().copied(), &mut of_gone);
        if let Some(out) = moved {
            subtract(ours.iter().copied(), theirs.iter().copied(), out);
        }
        let unread = self.full(gone).to_vec();
        self.join(keep, &unread);
        let mut news = Vec::new();
        let mut rest = Vec::new();
        subtract(self.delta(keep).iter(), theirs.iter().copied(), &mut rest);
        subtract(rest.iter().copied(), ours.iter().copied(), &mut news);
        self.clear(gone);
        let pending = self.pool.pending(&news);
        self.reset_pending(keep, Pending::Since(pending));
        of_gone
    }

    pub fn contains(&self, value: u32, object: u32) -> bool {
        let chunks = self.full(value);
        let (word, mask) = singleton(object);
        chunks.bits_at(word) & mask != 0
    }

    pub fn len(&self, value: u32) -> usize {
        self.full(value)
            .iter()
            .map(|(_, bits)| bits.count_ones() as usize)
            .sum()
    }

    pub fn is_empty(&self, value: u32) -> bool {
        self.full[value as usize].len() == 0
    }

    /// The bytes of the pool and of the rows.
    pub fn bytes(&self) -> usize {
        self.pool.bytes()
            + (self.membership.peers.0.capacity() + self.delivery.peers.0.capacity())
                * size_of::<u32>()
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

pub(super) fn objects(chunks: &[Chunk]) -> impl Iterator<Item = u32> + '_ {
    chunks.iter().copied().flat_map(word_members)
}

pub fn members(chunks: &[Chunk], out: &mut Vec<u32>) {
    out.clear();
    out.extend(objects(chunks));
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
    #[test]
    fn forwarding_certifies_only_regions_present_in_the_change() {
        let mut sets = Sets::default();
        sets.grow(4);
        let mut base = run(0, 3 * TILE, 4);
        base.extend(run(8 * TILE as u32, TILE, 2));
        base.push((u32::MAX >> 6, 1 << 63));
        for v in 0..3 {
            sets.join(v, &base);
        }
        let mut sent = Vec::new();
        sets.take_delta(0, &mut sent);
        sets.take_delta(1, &mut sent);
        sets.join(1, &[(301, 8), (5 * TILE as u32, 1)]);
        sets.join(2, &[(301, 8)]);
        sets.join(0, &[(301, 2)]);
        sets.take_delta(0, &mut sent);
        let pending = sets.delta(1).to_vec();
        let mut change = run(0, TILE, 4);
        change.extend([
            (2 * TILE as u32, 4),
            (8 * TILE as u32, 2),
            (u32::MAX >> 6, 1 << 63),
        ]);
        let before = sets.words_joined;
        for dst in [1u32, 2] {
            assert!(
                sets.pool
                    .tiles
                    .covers(sets.full[0], sets.full[dst as usize], &change)
            );
            assert_eq!(sets.forward(0, dst, &change), Growth::Unchanged);
        }
        assert_eq!(sets.words_joined - before, 2 * change.len() as u64);
        assert_eq!(sets.delta(1).to_vec(), pending);
        assert_eq!(sets.delta(2), sets.full(2));
        // A changed word inside a region must revoke that proof, even
        // when the outermost entries still match and lengths are equal.
        change.insert(TILE, (301, 2));
        assert!(!sets.pool.tiles.covers(sets.full[0], sets.full[2], &change));
        assert_eq!(sets.forward(0, 2, &change), Growth::Members);
        assert!(sets.contains(2, 301 * 64 + 1));
        assert_eq!(sets.forward(0, 1, &change), Growth::Members);
        assert_eq!(sets.delta(1).to_vec(), [(301, 10), (5 * TILE as u32, 1)]);
        assert_reclaimed(sets);
    }

    #[test]
    fn difference_skips_shared_regions_but_intersection_visits_them() {
        let mut sets = Sets::default();
        sets.grow(3);
        let mut common = run(0, TILE, 6);
        common.extend(run(4 * TILE as u32, TILE, 2));
        common.push((u32::MAX >> 6, 1 << 63));
        sets.join(0, &common);
        sets.join(1, &common);
        sets.join(0, &[(301, 3), (513, 8), (770, 1)]);
        sets.join(1, &[(256, 4), (301, 1), (1023, 16)]);
        let left = sets.full(0);
        let right = sets.full(1);
        let unshared = left.aligned(right, Shared::Omit).collect::<Vec<_>>();
        assert_eq!(unshared, [(301, 3, 1), (513, 8, 0), (770, 1, 0)]);
        assert_eq!(
            left.difference(right).collect::<Vec<_>>(),
            [(301, 2), (513, 8), (770, 1)]
        );
        assert_eq!(
            right.difference(left).collect::<Vec<_>>(),
            [(256, 4), (1023, 16)]
        );
        assert_eq!(left.aligned(right, Shared::Visit).count(), left.len());
        assert_eq!(sets.inherit(0, 1), None);

        // Independent drains followed by an equal full set. Only the
        // common words are pending for both readers after contraction.
        let mut sent = Vec::new();
        sets.take_delta(0, &mut sent);
        sets.take_delta(1, &mut sent);
        let mut more = run(0, TILE, 8);
        more.extend(run(4 * TILE as u32, TILE, 32));
        sets.join(0, &more);
        sets.join(1, &more);
        sets.join(0, &[(256, 4), (1023, 16)]);
        sets.join(1, &[(301, 2), (513, 8), (770, 1)]);
        assert_eq!(sets.full(0), sets.full(1));
        let (a, b) = sets.merge(0, 1);
        assert_eq!(a, [(256, 4), (1023, 16)]);
        assert_eq!(b, [(301, 2), (513, 8), (770, 1)]);
        assert_eq!(sets.delta(0).to_vec(), more);
        assert_reclaimed(sets);
    }

    #[test]
    fn equal_local_ids_never_cover_another_pools_words() {
        let mut a = Sets::default();
        let mut b = Sets::default();
        a.grow(2);
        b.grow(1);
        let left = run(0, 3 * TILE, 3);
        let right = run(0, 3 * TILE, 1);
        a.join(0, &left);
        b.join(0, &right);
        assert_eq!(a.full(0).parts(), b.full(0).parts());
        assert_ne!(a.full(0), b.full(0));
        assert_eq!(
            a.full(0).difference(b.full(0)).collect::<Vec<_>>(),
            run(0, 3 * TILE, 2)
        );
        assert!(b.full(0).difference(a.full(0)).next().is_none());

        // Mixed flat and tiled readers must cross region boundaries
        // correctly even when only one of the runs supplies a directory.
        let flat = [(0, 4), (256, 1), (500, 6), (512, 3), (4096, 4)];
        a.join(1, &flat);
        assert_eq!(
            a.full(1).difference(a.full(0)).collect::<Vec<_>>(),
            [(0, 4), (500, 4), (4096, 4)]
        );
        let mut result = left;
        result[256].1 = 2;
        result[500].1 = 1;
        result.remove(512);
        assert_eq!(a.full(0).difference(a.full(1)).collect::<Vec<_>>(), result);
        assert_reclaimed(a);
        assert_reclaimed(b);
    }

    #[test]
    fn tile_collisions_check_keys_and_bits_and_reclaim_every_link() {
        let mut tiles = Tiles::default();
        let a = Span {
            indices: &[1, 2],
            bits: &[3, 4],
        };
        let b = Span {
            indices: &[1, 3],
            bits: &[3, 4],
        };
        let c = Span {
            indices: &[1, 2],
            bits: &[3, 5],
        };
        let left = tiles.intern_at(a, 0);
        let middle = tiles.intern_at(b, 0);
        let right = tiles.intern_at(c, 0);
        assert!(left != middle && middle != right && left != right);
        assert_eq!(tiles.intern_at(a, 0), left);
        tiles.release_part(middle);
        tiles.release_part(left);
        let again = tiles.intern_at(b, 0);
        assert_eq!(again, middle);
        tiles.release_part(left);
        tiles.release_part(again);
        tiles.release_part(right);
        assert!(tiles.heads.is_empty());
        assert_eq!(tiles.vacant.len(), 3);
    }

    #[test]
    fn shared_tiles_detach_only_changed_ranges_across_drain_and_merge() {
        let mut sets = Sets::default();
        sets.grow(4);
        let mut data = run(1, TILE, 2);
        data.extend(run(4 * TILE as u32, TILE, 4));
        data.push((u32::MAX >> 6, 1 << 63));
        sets.join(0, &data);
        assert_eq!(sets.inherit(0, 1), Some(Growth::Members));
        let mut sent = Vec::new();
        sets.take_delta(1, &mut sent);
        assert_eq!(sent, data);
        let original = sets.full(0).parts().to_vec();
        assert_eq!(original.len(), 4);
        assert_eq!(sets.join(1, &data), Growth::Unchanged);
        assert!(sets.full[0].same(sets.full[1]));
        let added = [
            (0, 1),
            (2, 8),
            (256, 2),
            (257, 0),
            (513, 1),
            (768, 2),
            (1536, 4),
        ];
        assert_eq!(sets.join(1, &added), Growth::Opened);
        let after = sets.full(1).parts();
        assert_eq!(after.len(), 7);
        assert_ne!(after[0], original[0]);
        assert_eq!(after[1], original[1]);
        assert_eq!(after[4], original[2]);
        assert_eq!(after[6], original[3]);
        assert!(sets.contains(1, u32::MAX));
        assert!(!sets.contains(1, 257 * 64));
        assert!(sets.contains(1, 513 * 64));
        let fresh = [(0, 1), (2, 8), (513, 1), (768, 2), (1536, 4)];
        assert_eq!(sets.delta(1).to_vec(), fresh);
        assert_eq!(
            sets.full(1).difference(sets.full(0)).collect::<Vec<_>>(),
            fresh
        );
        assert_eq!(sets.full(0).to_vec(), data);
        assert_eq!(sets.len(1), data.len() + fresh.len());
        let union = sets.full(1).to_vec();
        sets.join(2, &union);
        // A single construction must intern the same IDs as the
        // incremental two-batch update, including disjoint mask bits.
        assert_eq!(sets.full(1).parts(), sets.full(2).parts());
        let (ours, theirs) = sets.merge(2, 1);
        assert_eq!(ours, data);
        assert!(theirs.is_empty());
        assert_eq!(sets.delta(2).to_vec(), fresh);
        assert_eq!(sets.drain_partition(2), (data.clone(), fresh.to_vec()));
        assert_eq!(sets.drain(0), data);
        assert_reclaimed(sets);
    }

    #[test]
    fn tiled_joins_and_independent_deliveries_match_sparse_map() {
        use std::collections::BTreeMap;
        let mut sets = Sets::default();
        sets.grow(3);
        let mut known = BTreeMap::<u32, u64>::new();
        let mut queued = [BTreeMap::new(), BTreeMap::new(), BTreeMap::new()];
        let mut sent = Vec::new();
        for i in 0..94u32 {
            let batch: Vec<_> = (0..123u32)
                .map(|j| {
                    let key = j * 271 + (j * 17 + i * 11) % 13;
                    let bits = if (i + j) % 7 == 0 {
                        0
                    } else {
                        1u64 << ((i + j) % 61)
                    };
                    (key, bits)
                })
                .collect();
            for &(key, bits) in &batch {
                if bits == 0 {
                    continue;
                }
                let old = known.entry(key).or_default();
                let fresh = bits & !*old;
                if fresh != 0 {
                    *old |= fresh;
                    for pending in &mut queued {
                        *pending.entry(key).or_insert(0u64) |= fresh;
                    }
                }
            }
            for id in 0..3u32 {
                sets.join(id, &batch);
                let pending = &mut queued[id as usize];
                let full = sets.full(id);
                assert_eq!(full.iter().len(), known.len());
                assert!(full.iter().eq(known.iter().map(|(&k, &b)| (k, b))));
                assert!(
                    sets.delta(id)
                        .iter()
                        .eq(pending.iter().map(|(&k, &b)| (k, b)))
                );
                if i % (id + 2) == 0 {
                    sets.take_delta(id, &mut sent);
                    assert!(sent.iter().copied().eq(std::mem::take(pending)));
                }
            }
        }
        assert_reclaimed(sets);
    }

    #[test]
    fn streamed_and_shared_members_follow_object_order_across_word_boundaries() {
        let offered = [(0, 1 | 1 << 63), (1, 1), (12, 0), (u32::MAX >> 6, 1 << 63)];
        let expected = [0, 63, 64, u32::MAX];
        let mut shared = vec![42];
        assert!(objects(&offered).eq(expected));
        members(&offered, &mut shared);
        assert_eq!(shared, expected);
        members(&[], &mut shared);
        assert!(shared.is_empty());
        assert_eq!(objects(&[]).next(), None);
    }

    #[test]
    fn sharing_the_first_offer_keeps_each_readers_history() {
        let mut sets = Sets::default();
        sets.grow(4);
        let words: Vec<_> = (0..BLOCK as u32 * 4).map(|i| (i, 7)).collect();
        sets.join(0, &words);
        sets.join(1, &[(2, 4), (4, 1)]);
        sets.join(2, &[(2, 8)]);
        sets.join(3, &[(0, 1)]);
        assert_eq!(sets.inherit(0, 2), None);
        assert_eq!(sets.inherit(0, 1), Some(Growth::Opened));
        assert_eq!(sets.inherit(0, 3), Some(Growth::Members));
        assert_eq!(sets.inherit(1, 3), Some(Growth::Unchanged));
        assert_eq!(sets.full[0].start, sets.full[1].start);
        let mut moved = Vec::new();
        sets.take_delta(1, &mut moved);
        assert_eq!(moved, words);
        sets.join(0, &[(0, 8)]);
        assert_eq!(sets.inherit(0, 1), None);
        assert_eq!(sets.full(1).to_vec(), words);
        assert!(sets.delta(1).is_empty());
        sets.join(1, &[(5, 9)]);
        assert_eq!(sets.delta(1).to_vec(), [(5, 8)]);
        assert_eq!(sets.delta(3).to_vec(), words);
        assert_eq!(sets.full(2).to_vec(), [(2, 8)]);
    }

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
    fn growth_preserves_both_columns_with_unequal_capacity() {
        let mut keys = Vec::<u32>::with_capacity(16);
        let mut bits = Vec::<u64>::with_capacity(32);
        keys.push(17);
        bits.push(31);
        reserve_columns(&mut keys, &mut bits, 17);
        assert!(keys.capacity() >= 17 && bits.capacity() >= 17);
        assert_eq!((keys[0], bits[0]), (17, 31));
    }

    #[test]
    fn recycling_pages_keeps_live_runs_and_continuations_stable() {
        let mut pool = Pool::default();
        let a = run(1, PAGE / 2, 2);
        let first = pool.initial(&a, a.len());
        let second = pool.duplicate(first);
        let backing = pool.run(first).head().bits.as_ptr();
        let third = pool.duplicate(second);
        assert_eq!(pool.run(first).head().bits.as_ptr(), backing);
        assert_eq!(pool.run(third), pool.run(second));
        pool.release(first);
        assert_eq!(pool.run(second).to_vec(), a);
        pool.release(second);
        assert!(pool.storage.pages[0].columns.bits.is_empty());
        let other = run(11, PAGE / 2, 7);
        let recovered = pool.initial(&other, other.len());
        assert_eq!(pool.run(recovered).to_vec(), other);
        assert_eq!(pool.run(third).to_vec(), a);
        // The front tag can lie in a continuation. Growth moves a
        // suffix in place, then a duplicate crosses to a fresh page.
        let large = run(1, PAGE * 8 + 1, 1);
        let mut row = pool.allocate(large.len(), large.len() - 1);
        let base = pool.base(row);
        assert!(row.offset() - base > PAGE);
        let (columns, start) = pool.storage.write(row.offset());
        for (i, &(k, v)) in large.iter().enumerate() {
            columns.indices[start + i] = k;
            columns.bits[start + i] = v;
        }
        let copy = pool.duplicate(row);
        pool.absorb(&mut row, &[(0, 3)], None);
        assert_eq!(pool.base(row), base);
        assert_eq!(pool.run(row).first(), Some((0, 3)));
        assert!(pool.run(row).iter().skip(1).eq(large.iter().copied()));
        pool.release(row);
        assert_eq!(pool.run(copy).to_vec(), large);
        pool.release(copy);
        pool.release(recovered);
        pool.release(third);
        assert!(
            pool.storage
                .pages
                .iter()
                .all(|p| p.live == 0 && p.columns.bits.is_empty())
        );
    }

    #[test]
    #[should_panic(expected = "set columns exceed the row address space")]
    fn impossible_pool_size_fails_before_allocating_either_column() {
        Storage::default().append(usize::MAX);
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
            // A new reader may already hold part of every word, with
            // arbitrary gaps. Check the exact difference by spelling out
            // the already delivered bits in the independent map oracle.
            let delivered: Vec<_> = full
                .iter()
                .filter_map(|(&key, &bits)| {
                    let seen = bits & !pending.get(&key).copied().unwrap_or(0);
                    (seen != 0).then_some((key, seen))
                })
                .collect();
            let mut seen = Vec::new();
            sets.seen(0, &mut seen);
            assert_eq!(seen, delivered);
            assert!(sets.delta(0).difference(sets.full(0)).next().is_none());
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
        for (state, replay) in (0u16..4096).flat_map(|s| [(s, false), (s, true)]) {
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
                    assert!(std::ptr::eq(
                        sets.full(id).head().indices,
                        sets.delta(id).head().indices
                    ));
                    assert!(std::ptr::eq(
                        sets.full(id).head().bits,
                        sets.delta(id).head().bits
                    ));
                    sets.take_delta(id, &mut sent);
                    assert_eq!(sent, first);
                }
                sets.join(id, &added);
                sets.seen(id, &mut sent);
                assert_eq!(sent, first);
                assert_eq!(sets.delta(id).to_vec(), chunks(next & !seen));
            }
            if (left | more_left) != (right | more_right) {
                offered += chunks(right | more_right).len();
            }
            let to_left = if replay {
                let (to_left, to_right) = sets.merge(0, 1);
                assert_eq!(to_right, chunks(left & !right));
                to_left
            } else {
                sets.merge_into(0, 1, None)
            };
            assert_eq!(to_left, chunks(right & !left));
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
        let tiles = &sets.pool.tiles;
        assert!(tiles.heads.is_empty());
        assert_eq!(tiles.slots.len(), tiles.vacant.len());
        assert_eq!(tiles.rows.len(), tiles.free.len());
        assert!(tiles.slots.iter().all(|t| t.count == 0 && t.row.len() == 0));
        assert!(
            tiles
                .rows
                .iter()
                .all(|r| r.extra == 0 && r.parts.is_empty())
        );
        assert!(
            tiles
                .storage
                .pages
                .iter()
                .all(|p| p.live == 0 && p.columns.bytes() == 0)
        );
        let mut released = Vec::new();
        for (band, bins) in sets.pool.free.iter().enumerate() {
            for (class, starts) in bins.iter().enumerate() {
                for &start in starts {
                    released.extend(start..start + Row::span(1 << band, class) as u32);
                }
            }
        }
        released.sort_unstable();
        assert!(
            sets.pool
                .storage
                .pages
                .iter()
                .all(|p| p.live == 0 && p.columns.indices.is_empty() && p.columns.bits.is_empty())
        );
        let issued = sets.pool.storage.pages.iter().flat_map(|p| {
            let start = (p.first * PAGE) as u32;
            start..start + p.issued as u32
        });
        assert!(released.into_iter().eq(issued));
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
                    pool.run(row).head().indices[if descending { 0 } else { i as usize }],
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
    fn covered_copies_preserve_each_readers_pending_bits() {
        let mut sets = Sets::default();
        sets.grow(3);
        let data = run(1, BLOCK, 2);
        for id in 0..3 {
            sets.join(id, &data);
        }
        assert_eq!(sets.full[0].start, sets.full[1].start);
        let mut change = Vec::new();
        sets.take_delta(0, &mut change);
        sets.take_delta(2, &mut Vec::new());
        let before = sets.words_joined;
        for dst in [1, 2] {
            assert_eq!(sets.forward(0, dst, &change), Growth::Unchanged);
        }
        assert_eq!(sets.words_joined - before, 2 * data.len() as u64);
        assert_eq!(sets.delta(1).to_vec(), data);
        assert!(sets.delta(2).is_empty());

        // Detachment invalidates the proof even when no index changes.
        let extra = [(3, 8)];
        sets.join(0, &extra);
        sets.take_delta(0, &mut change);
        assert_eq!(sets.forward(0, 2, &change), Growth::Members);
        assert_eq!(sets.delta(2).to_vec(), extra);
        assert_eq!(sets.delta(1).to_vec(), data);
        assert_reclaimed(sets);
    }

    #[test]
    fn detached_prefix_preserves_word_ranks_and_pending_bits() {
        for bits in [2, 3] {
            let mut sets = Sets::default();
            sets.grow(2);
            let data: Vec<_> = (0..32).step_by(2).map(|k| (k, 2)).collect();
            sets.join(0, &data);
            sets.join(1, &data);
            assert!(sets.full[0].same(sets.full[1]));
            assert!(!sets.full[0].tiled());
            let mut sent = Vec::new();
            sets.take_delta(0, &mut sent);
            let offer = [(0, 2), (1, 0), (4, bits), (5, 4), (7, 8), (8, 2)];
            assert_eq!(sets.join(0, &offer), Growth::Members);
            let mut fresh = vec![(5, 4), (7, 8)];
            if bits == 3 {
                fresh.insert(0, (4, 1));
            }
            assert_eq!(sets.delta(0).to_vec(), fresh);
            assert_eq!(sets.full(1).to_vec(), data);
            sets.take_delta(1, &mut sent);
            assert_eq!(sent, data);
            sets.take_delta(0, &mut sent);
            assert_eq!(sent, fresh);
            let mut union = data;
            union[2].1 = bits;
            union.insert(3, (5, 4));
            union.insert(5, (7, 8));
            assert_eq!(sets.full(0).to_vec(), union);
            assert_reclaimed(sets);
        }
    }

    #[test]
    fn same_width_alone_never_certifies_a_forwarded_change() {
        let mut sets = Sets::default();
        sets.grow(4);
        let data = [(0, 1), (3, 4), (11, 8)];
        for (id, words) in [
            data,
            [(0, 2), (3, 4), (11, 8)],
            [(0, 1), (4, 4), (11, 8)],
            data,
        ]
        .iter()
        .enumerate()
        {
            sets.join(id as u32, words);
            sets.take_delta(id as u32, &mut Vec::new());
        }
        assert_ne!(sets.full[0].start, sets.full[3].start);
        assert_eq!(sets.forward(0, 1, &data), Growth::Opened);
        assert_eq!(sets.forward(0, 2, &data), Growth::Members);
        assert_eq!(sets.forward(0, 3, &data), Growth::Unchanged);
        assert_eq!(sets.delta(1).to_vec(), [(0, 1)]);
        assert_eq!(sets.delta(2).to_vec(), [(3, 4)]);
        assert!(sets.delta(3).is_empty());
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
        assert!(std::ptr::eq(
            sets.delta(1).head().indices,
            sets.delta(3).head().indices
        ));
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
        // Start inside the band. A single append cannot pay for
        // a comparison until the next power of two is crossed.
        let base = run(0, BLOCK + 1, 4);
        for id in 0..3 {
            sets.take_delta(id, &mut sent);
            sets.join(id, &base);
        }
        sets.take_delta(2, &mut sent);
        assert_eq!(sent, base);
        // Only the full transition can reuse this change. The
        // second pending owner must retain its own predecessor.
        let more = [(base.len() as u32, 2)];
        sets.join(0, &more);
        sets.join(1, &more);
        assert_eq!(sets.full[0].start, sets.full[1].start);
        assert_eq!(sets.delta(0), sets.delta(1));
        assert!(!std::ptr::eq(
            sets.delta(0).head().indices,
            sets.delta(1).head().indices
        ));
        assert!(sets.delta(2).is_empty());
        assert_eq!(sets.full(2).to_vec(), base);
        for index in base.len() + 1..BLOCK * 8 {
            for id in 0..2 {
                sets.join(id, &[(index as u32, 2)]);
            }
            // Only the first append in a new band can reunite the
            // two owners. The next append must split them again.
            assert_eq!(
                sets.full[0].start == sets.full[1].start,
                index.is_power_of_two()
            );
            assert_eq!(sets.full(0), sets.full(1));
            assert_eq!(sets.delta(0), sets.delta(1));
            assert_eq!(
                std::ptr::eq(sets.delta(0).head().indices, sets.delta(1).head().indices),
                index.is_power_of_two()
            );
            assert_eq!(sets.full(2).to_vec(), base);
            assert!(sets.delta(2).is_empty());
            assert!(sets.membership.recent.is_none());
            assert!(sets.delivery.recent.is_none());
        }
        assert_reclaimed(sets);
    }

    #[test]
    fn equal_results_from_distinct_transitions_share_only_live_storage() {
        let mut sets = Sets::default();
        sets.grow(6);
        let mut sent = Vec::new();
        let words = run(1, BLOCK * 2, 3);
        sets.join(0, &words[..4]);
        sets.join(1, &words[..7]);
        sets.take_delta(0, &mut sent);
        sets.take_delta(1, &mut sent);
        sets.join(0, &words[4..]);
        sets.join(1, &words[7..]);
        assert_eq!(sets.full[0].start, sets.full[1].start);
        assert_eq!(sets.delta(0).to_vec(), words[4..]);
        assert_eq!(sets.delta(1).to_vec(), words[7..]);
        sets.take_delta(1, &mut sent);
        assert_eq!(sent, words[7..]);
        // A reader can change and then retire while still indexed.
        sets.join(1, &[(0, 1)]);
        assert_eq!(sets.drain(1)[0], (0, 1));
        assert_eq!(sets.full(0).to_vec(), words);
        // One directory slot forces collisions. An unsampled bit and
        // a distinct first key must both prevent aliasing.
        let mut masks = words.clone();
        masks[3].1 = 9;
        let mut keys = words.clone();
        keys[0].0 = 0;
        for (i, w) in [(2, &masks), (3, &words), (4, &keys), (5, &words)] {
            sets.take_delta(i, &mut sent);
            sets.join(i, w);
            assert_eq!(sets.full(i).to_vec(), *w);
            assert_eq!(sets.delta(i).to_vec(), *w);
            assert!(!std::ptr::eq(
                sets.full(i).head().bits,
                sets.delta(i).head().bits
            ));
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
        assert!(std::ptr::eq(
            sets.full(0).head().indices,
            sets.delta(0).head().indices
        ));
        assert!(std::ptr::eq(
            sets.full(0).head().bits,
            sets.delta(0).head().bits
        ));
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
