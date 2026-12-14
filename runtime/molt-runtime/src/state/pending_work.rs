//! Eval-breaker summary for a runtime or attached thread. Sources publish their own work before setting
//! a bit; this summary never owns callbacks, objects, or their lifetimes.

use molt_codegen_abi::{PendingWorkKind, PendingWorkWord};
use std::sync::atomic::Ordering;

/// One aligned word lent to compiled code by its execution record. The
/// execution lease retains the owning runtime across callbacks, isolate
/// switches and shutdown.
#[repr(transparent)]
pub(crate) struct PendingWork(PendingWorkWord);

impl PendingWork {
    pub(crate) const fn new() -> Self {
        Self(PendingWorkWord::new(0))
    }

    /// Async-signal-safe; callers must publish the source before notifying.
    #[inline]
    pub(crate) fn request(&self, kind: PendingWorkKind) {
        self.0.fetch_or(kind.mask(), Ordering::Release);
    }

    /// Call only after the service attempt, then recheck the source *after*
    /// clearing. A producer before the RMW is acquired here and found by the
    /// source recheck; a producer after it either is found or sets the bit
    /// itself. Never replace this with a load followed by a summary store.
    pub(crate) fn serviced(&self, kind: PendingWorkKind, remains: impl FnOnce() -> bool) {
        self.0.fetch_and(!kind.mask(), Ordering::AcqRel);
        if remains() {
            self.request(kind);
        }
    }

    /// Clear `kind` and report whether it was requested. For a request with
    /// no source to recheck: a producer after the RMW sets the bit again.
    pub(crate) fn take(&self, kind: PendingWorkKind) -> bool {
        let mask = kind.mask();
        self.0.fetch_and(!mask, Ordering::AcqRel) & mask != 0
    }

    pub(crate) fn word_ptr(&self) -> *const PendingWorkWord {
        &self.0
    }
}

#[cfg(test)]
mod tests;
