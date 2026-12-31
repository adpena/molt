//! The bodies between the final program and the object.
//!
//! Workers start the bodies in row order, and one writer joins them in the same
//! order while they run. A body that is ready before an earlier one waits here.
//! The writer counts the bytes that wait and those of the largest body, so no
//! worker starts a body that the admitted memory cannot hold.

use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// `B` is a body that no worker has, and `C` is what a worker made of one.
pub(super) struct CodegenWindow<B, C> {
    state: Mutex<InFlight<B, C>>,
    changed: Condvar,
}

struct InFlight<B, C> {
    unstarted: std::iter::Enumerate<std::vec::IntoIter<B>>,
    running: u64,
    /// By row, with the bytes of each.
    ready: BTreeMap<usize, (C, u64)>,
    /// The bytes of `ready`, and of the body that the writer joins.
    waiting: u64,
    largest: u64,
    joined: u64,
    /// The memory that the limit left when the first body started.
    room: u64,
}

impl<B, C> InFlight<B, C> {
    /// One body always runs, so a program that fills the memory still ends. The
    /// object holds the joined bytes, and its emission makes one more copy.
    fn has_room(&self) -> bool {
        let started = (self.running + 1).saturating_mul(self.largest);
        let held = self
            .joined
            .saturating_mul(2)
            .saturating_add(self.waiting)
            .saturating_add(started);
        (self.running == 0 && self.waiting == 0) || held <= self.room
    }
}

impl<B, C> CodegenWindow<B, C> {
    /// `room` is `None` for a process without a memory limit.
    pub(super) fn new(bodies: Vec<B>, room: Option<u64>) -> Self {
        Self {
            state: Mutex::new(InFlight {
                unstarted: bodies.into_iter().enumerate(),
                running: 0,
                ready: BTreeMap::new(),
                waiting: 0,
                largest: 0,
                joined: 0,
                room: room.unwrap_or(u64::MAX),
            }),
            changed: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, InFlight<B, C>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, InFlight<B, C>>) -> MutexGuard<'a, InFlight<B, C>> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The next body for a worker, when the memory has room for it.
    pub(super) fn start(&self) -> Option<(usize, B)> {
        let mut state = self.state();
        while state.unstarted.len() != 0 && !state.has_room() {
            state = self.wait(state);
        }
        let body = state.unstarted.next()?;
        state.running += 1;
        Some(body)
    }

    pub(super) fn finish(&self, row: usize, made: C, bytes: u64) {
        let mut state = self.state();
        state.running -= 1;
        state.waiting += bytes;
        state.largest = state.largest.max(bytes);
        state.ready.insert(row, (made, bytes));
        self.changed.notify_all();
    }

    /// Wait for the body of `row`, which the writer then joins.
    fn take(&self, row: usize) -> (C, u64) {
        let mut state = self.state();
        loop {
            if let Some(made) = state.ready.remove(&row) {
                return made;
            }
            state = self.wait(state);
        }
    }

    /// Give each body to `join`, in row order. `join` says if the object has it.
    pub(super) fn join_each(&self, rows: usize, mut join: impl FnMut(C) -> bool) {
        // A writer that stops early leaves no worker that waits for room.
        struct Close<'a, B, C>(&'a CodegenWindow<B, C>);
        impl<B, C> Drop for Close<'_, B, C> {
            fn drop(&mut self) {
                self.0.state().unstarted = Vec::new().into_iter().enumerate();
                self.0.changed.notify_all();
            }
        }
        let _close = Close(self);
        for row in 0..rows {
            let (made, bytes) = self.take(row);
            let joined = join(made);
            let mut state = self.state();
            state.waiting -= bytes;
            if joined {
                state.joined += bytes;
            }
            self.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// The bytes that workers and the writer hold never pass the room, but for
    /// the one body that always runs. Each row reaches the writer in order.
    #[test]
    fn a_window_holds_its_room_and_ends_without_any() {
        for (room, most) in [(Some(0), 1), (Some(120), 12), (None, 64)] {
            let bodies: Vec<usize> = (0..64).collect();
            let window = CodegenWindow::new(bodies, room);
            let held = AtomicU64::new(0);
            let peak = AtomicU64::new(0);
            let mut rows = Vec::new();
            // The first body gives the size that the later ones are charged.
            let (row, body) = window.start().unwrap();
            held.fetch_add(1, Ordering::SeqCst);
            window.finish(row, body, 10);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        while let Some((row, body)) = window.start() {
                            let now = held.fetch_add(1, Ordering::SeqCst) + 1;
                            peak.fetch_max(now, Ordering::SeqCst);
                            std::thread::yield_now();
                            window.finish(row, body, 10);
                        }
                    });
                }
                window.join_each(64, |row| {
                    rows.push(row);
                    held.fetch_sub(1, Ordering::SeqCst);
                    // A row that the object does not take frees its room.
                    false
                });
            });
            assert!(rows.iter().copied().eq(0..64));
            assert!(peak.into_inner() <= most, "room {room:?}");
        }
    }
}
