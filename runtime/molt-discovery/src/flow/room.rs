//! Growth of the solver's large tables, and the refusal when it has no room.
//!
//! A table that cannot grow ends the solve, not the process. Growth happens
//! deep inside a transfer that must give back an id, so the refusal unwinds to
//! [`solve`](super::solve::Solver::solve), which keeps it as its completion.

use std::collections::{HashMap, HashSet, TryReserveError, VecDeque};
use std::hash::{BuildHasher, Hash};

/// The tables that grow with a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Table {
    Values,
    Sets,
    CopyEdges,
    CycleSearch,
    Queue,
    Objects,
    Cells,
    Globals,
    Lookups,
    BoundLookups,
    Derived,
    NamesRead,
    Constraints,
    Subscriptions,
    CallSites,
    Dispatches,
    Arguments,
    Keywords,
    ImportCalls,
    EffectLinks,
    EffectNotices,
    EffectQueue,
    Sources,
}

/// Why a solve ended before its fixed point: its tables need more memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Exhausted {
    /// The table that asked, or the largest one if the budget ended the solve.
    pub table: Table,
    pub table_bytes: usize,
    /// The one allocation that the host refused.
    pub request_bytes: Option<usize>,
    /// What all tables hold.
    pub held_bytes: usize,
    pub budget_bytes: Option<usize>,
}

/// The payload of the unwind.
pub(super) struct Refused {
    pub table: Table,
    pub bytes: usize,
}

#[cold]
fn refuse(table: Table, bytes: usize) -> ! {
    // No panic hook runs: this is an answer, not a fault.
    std::panic::resume_unwind(Box::new(Refused { table, bytes }))
}

/// A container that can say no to more rows.
pub(super) trait Grow {
    fn try_grow(&mut self, more: usize) -> Result<(), TryReserveError>;
    /// The size of the allocation that `more` rows need.
    fn request(&self, more: usize) -> usize;
}

fn doubled<T>(capacity: usize, length: usize, more: usize) -> usize {
    let rows = capacity.saturating_mul(2).max(length.saturating_add(more));
    rows.saturating_mul(size_of::<T>())
}

/// A hash table fills at most seven of eight buckets and has one control byte
/// for each. Its few trailing control bytes are not counted.
pub(super) fn buckets<T>(capacity: usize, more: usize) -> usize {
    let rows = capacity.saturating_add(more);
    let buckets = (rows.saturating_mul(8) / 7).checked_next_power_of_two();
    buckets
        .unwrap_or(usize::MAX)
        .saturating_mul(size_of::<T>() + 1)
}

impl<T> Grow for Vec<T> {
    fn try_grow(&mut self, more: usize) -> Result<(), TryReserveError> {
        self.try_reserve(more)
    }
    fn request(&self, more: usize) -> usize {
        doubled::<T>(self.capacity(), self.len(), more)
    }
}

impl<T> Grow for VecDeque<T> {
    fn try_grow(&mut self, more: usize) -> Result<(), TryReserveError> {
        self.try_reserve(more)
    }
    fn request(&self, more: usize) -> usize {
        doubled::<T>(self.capacity(), self.len(), more)
    }
}

impl<K: Eq + Hash, V, S: BuildHasher> Grow for HashMap<K, V, S> {
    fn try_grow(&mut self, more: usize) -> Result<(), TryReserveError> {
        self.try_reserve(more)
    }
    fn request(&self, more: usize) -> usize {
        buckets::<(K, V)>(self.capacity(), more)
    }
}

impl<K: Eq + Hash, S: BuildHasher> Grow for HashSet<K, S> {
    fn try_grow(&mut self, more: usize) -> Result<(), TryReserveError> {
        self.try_reserve(more)
    }
    fn request(&self, more: usize) -> usize {
        buckets::<K>(self.capacity(), more)
    }
}

/// Make room for `more` rows, or end the solve.
#[inline]
pub(super) fn room(of: Table, rows: &mut impl Grow, more: usize) {
    if rows.try_grow(more).is_err() {
        refuse(of, rows.request(more));
    }
}

/// As [`room`], for a column whose caller chose its capacity.
pub(super) fn room_exact<T>(of: Table, column: &mut Vec<T>, capacity: usize) {
    if column.try_reserve_exact(capacity - column.len()).is_err() {
        refuse(of, capacity.saturating_mul(size_of::<T>()));
    }
}

/// As [`room`], for a container that reported the refusal itself.
pub(super) fn admit<E>(of: Table, grown: Result<(), E>, request: impl FnOnce() -> usize) {
    if grown.is_err() {
        refuse(of, request());
    }
}
