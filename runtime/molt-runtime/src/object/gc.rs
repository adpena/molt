//! Tier-2 cyclic garbage collector (CPython 3.12 `gc_collect_main` parity).
//!
//! molt reclaims the acyclic majority with precise reference counting (Tier 1,
//! the TIR drop-insertion pipeline). Pure RC cannot reclaim a self-sustaining
//! reference cycle: `a.peer = b; b.peer = a`, once both stack roots are dropped,
//! leaves each node pinned at refcount 1 by its peer. This module adds the
//! CPython-parity cycle collector that reclaims exactly those cycles.
//!
//! ## Algorithm — CPython's partition form (the proven dual of Bacon-Rajan
//! synchronous trial deletion; same garbage set, iterative, gc-module parity)
//!
//! `deduce_unreachable` over the tracked candidate set:
//!   1. `update_refs`: snapshot each tracked object's refcount into a transient
//!      `gc_refs` map; mark it COLLECTING.
//!   2. `subtract_refs`: for each tracked object, `traverse` its children and
//!      decrement `gc_refs` of every child that is itself in the
//!      candidate set. After this, `gc_refs > 0` ⟺ the object is
//!      referenced from OUTSIDE the candidate set (a root);
//!      `gc_refs == 0` ⟺ a cycle candidate.
//!   3. `move_unreachable`: BFS from the roots (`gc_refs > 0`). A root re-marks all
//!      its transitive referents reachable (`gc_refs := 1`). The
//!      objects still at `gc_refs == 0` after the BFS are the
//!      unreachable cycle garbage.
//!
//! Then the CPython 3.12 destruction order (verbatim — the most parity-sensitive
//! contract, do NOT reorder; verified against CPython 3.12 `Modules/gcmodule.c`
//! `gc_collect_main`):
//!   - move_legacy_finalizers / move_legacy_finalizer_reachable: NO-OP for molt.
//!     molt has no legacy `tp_del`; every finalizer is a PEP-442 `tp_finalize`-class
//!     `__del__`, so normal collection leaves `gc.garbage` empty (every
//!     `__del__`-bearing cycle is collectable). `DEBUG_SAVEALL` is the explicit
//!     retention mode. These two steps collapse but their POSITION (before
//!     weakrefs) is documented here so the surviving order matches CPython.
//!   - `handle_weakref_callbacks`: over the WHOLE unreachable set, end every weak
//!     reference that has a callback, then run the callbacks of the references
//!     outside the set. Other references stay usable for the finalizers. Before
//!     3.15 they end here too.
//!   - `finalize_garbage`: run each object's `__del__` ONCE (set FINALIZER_RAN),
//!     in unreachable-list order.
//!   - `handle_resurrected_objects`: re-run `deduce_unreachable` over the
//!     post-finalization set; anything a `__del__` resurrected (re-rooted) leaves
//!     the collectable set. MANDATORY — omitting it is use-after-free on resurrected
//!     objects.
//!   - `clear_weakrefs`: end every remaining link to and from the final set, with no
//!     callback. A finalizer may have made new references, and a clear can run
//!     Python code that must not reach a half-cleared object.
//!   - `delete_garbage`: `clear` (tp_clear) each still-unreachable object — drop its
//!     children's refs IN PLACE without freeing the container. The RC cascade then
//!     collapses the cycle through the normal `dec_ref` path.
//!
//! ## Data-structure adaptation to molt's NaN-boxed runtime
//!
//! The managed header has no intrusive GC links. The candidate set, the
//! `gc_refs` scratch, and the unreachable set have TRANSIENT logical contents under
//! the stop-the-world/GIL boundary. Their allocation-backed workspace is reused
//! across collections and explicitly released at runtime teardown; no object pointer
//! survives a lease. Per-object `gc_refs` lives in a `HashMap` keyed by the object's
//! EXPOSED-PROVENANCE address (Miri strict-provenance clean — never an auxiliary
//! sidecar address, which is metadata rather than object identity). The COLLECTING
//! bit has a dedicated assignment in the header `flags` registry.
//!
//! ## MayFormCycle (the GREEN bit)
//!
//! The acyclic majority pays ZERO. A type that cannot transitively hold a reference
//! cycle (int/float/bool/str/bytes/None and the runtime's leaf types) is GREEN: it is
//! never registered in the tracked set, never scanned, never `clear`ed. The
//! generated heap-kind authority tracks every cycle-capable owner; exact dicts and
//! tuples are dynamically projected with CPython-compatible timing.

use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::runtime_flags::{self, RuntimeFlag};
use molt_obj_model::address_hash::{RegistryAddressHash, address_word_hash};
#[cfg(any(target_arch = "wasm32", not(feature = "free-threaded")))]
use std::cell::Cell;
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::ffi::c_void;
use std::os::raw::c_int;
#[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::Instant;

use crate::object::weakref::{
    WeakClear, weakref_clear_garbage, weakref_end_links, weakref_end_references_in,
};
use crate::object::{
    HEADER_FLAG_FINALIZER_RAN, HEADER_FLAG_GC_ACCOUNTED, HEADER_FLAG_GC_COLLECTING,
    HEADER_FLAG_GC_PINNED, HEADER_FLAG_HAS_ABI_VIEW, PtrSlot, dec_ref_ptr, header_from_obj_ptr,
    object_has_finalizer, object_type_id,
};
use crate::{
    GC_REGISTRY_LOCK_CONTENTION_COUNT, GC_REGISTRY_LOCK_WAIT_NS, GC_SNAPSHOT_ALLOC_FAILURE_COUNT,
    GC_TRACK_COUNT, GC_TRACKED_HIGH_WATER, GC_TRACKED_LIVE, GC_UNTRACK_COUNT, MoltObject, PyToken,
    profile_enabled_unchecked, profile_hit_bytes_unchecked, profile_hit_unchecked,
};
use molt_cpython_abi::{NativeGcEdge, NativeGcEdgeWire};
use molt_obj_model::python_version::PythonVersionInfo;
use molt_obj_model::python_version_generated::DEFAULT_TARGET_PYTHON_VERSION;

mod membership;
use membership::Generation;
pub(crate) use membership::Membership;

use molt_codegen_abi::{GC_GENERATION_LISTS, GC_GENERATIONS, GcTargetFeature, GcTargetFeatures};
pub(crate) const OLDEST_GENERATION: u8 = (GC_GENERATIONS - 1) as u8;
pub(crate) const PERMANENT_GENERATION: u8 = GC_GENERATIONS as u8;
const DEBUG_STATS: i64 = 1;

/// The collector defaults a CPython minor version starts its interpreter with:
/// `gc.get_threshold()` is `(700, 10, 10)` on 3.12 and `(2000, 10, 10)` from
/// 3.13 on; from 3.14 on an empty dict is tracked from creation instead of on
/// its first container insertion; from 3.15 on `gc.get_stats()` and the
/// callback info report `candidates` and `duration` (`Modules/gcmodule.c`
/// `gc_get_stats_impl`, `Python/gc.c` `invoke_gc_callback`); 3.12 alone
/// defers a release at trashcan nesting 50 (`object::bounded_release`). The committed
/// compiled target selects one policy for the runtime
/// (`GcRuntimeState::adopt_target`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GcTargetPolicy {
    thresholds: [i64; GC_GENERATIONS],
    features: GcTargetFeatures,
}

impl GcTargetPolicy {
    const fn for_target(target: PythonVersionInfo) -> Self {
        let mut features = GcTargetFeatures::EMPTY;
        if target.at_least(3, 14) {
            features = features.with(GcTargetFeature::TracksEmptyDicts);
        }
        if target.at_least(3, 15) {
            features = features.with(GcTargetFeature::ReportsCollectionCost);
        }
        let thresholds = if target.at_least(3, 13) {
            [2000, 10, 10]
        } else {
            features = features.with(GcTargetFeature::CountsTrashcanNesting);
            [700, 10, 10]
        };
        Self {
            thresholds,
            features,
        }
    }

    /// The policy of the compiler's default target, which a runtime projects
    /// until the compiled startup commits its target.
    const fn default_target() -> Self {
        Self::for_target(DEFAULT_TARGET_PYTHON_VERSION)
    }
}
const DEBUG_COLLECTABLE: i64 = 2;
const DEBUG_SAVEALL: i64 = 32;

/// A control-plane word selected by the same concurrency policy as object
/// reference counts: a plain cell under the deterministic GIL (including
/// wasm32), and lock-free atomic state only for an explicitly free-threaded
/// native build. Automatic collection itself remains fail-closed in the latter
/// mode until the runtime owns a real stop-the-world epoch.
#[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
#[repr(transparent)]
struct GcWord(AtomicU64);

#[cfg(any(target_arch = "wasm32", not(feature = "free-threaded")))]
#[repr(transparent)]
struct GcWord(Cell<u64>);

impl GcWord {
    const fn new(value: u64) -> Self {
        #[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
        {
            Self(AtomicU64::new(value))
        }
        #[cfg(any(target_arch = "wasm32", not(feature = "free-threaded")))]
        {
            Self(Cell::new(value))
        }
    }

    #[inline(always)]
    fn load(&self, order: AtomicOrdering) -> u64 {
        #[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
        {
            self.0.load(order)
        }
        #[cfg(any(target_arch = "wasm32", not(feature = "free-threaded")))]
        {
            let _ = order;
            self.0.get()
        }
    }

    #[inline(always)]
    fn store(&self, value: u64, order: AtomicOrdering) {
        #[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
        self.0.store(value, order);
        #[cfg(any(target_arch = "wasm32", not(feature = "free-threaded")))]
        {
            let _ = order;
            self.0.set(value);
        }
    }

    #[inline(always)]
    fn swap(&self, value: u64, order: AtomicOrdering) -> u64 {
        #[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
        {
            self.0.swap(value, order)
        }
        #[cfg(any(target_arch = "wasm32", not(feature = "free-threaded")))]
        {
            let _ = order;
            self.0.replace(value)
        }
    }

    #[inline]
    fn try_update<F>(
        &self,
        set_order: AtomicOrdering,
        fetch_order: AtomicOrdering,
        update: F,
    ) -> Result<u64, u64>
    where
        F: FnMut(u64) -> Option<u64>,
    {
        #[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
        {
            self.0.try_update(set_order, fetch_order, update)
        }
        #[cfg(any(target_arch = "wasm32", not(feature = "free-threaded")))]
        {
            let _ = (set_order, fetch_order);
            let observed = self.0.get();
            let mut update = update;
            let Some(next) = update(observed) else {
                return Err(observed);
            };
            self.0.set(next);
            Ok(observed)
        }
    }
}

/// Only generated target features can enter the collector's policy word.
#[repr(transparent)]
struct GcTargetFeatureWord(GcWord);

impl GcTargetFeatureWord {
    const fn new(features: GcTargetFeatures) -> Self {
        Self(GcWord::new(features.bits()))
    }

    fn store(&self, features: GcTargetFeatures) {
        self.0.store(features.bits(), AtomicOrdering::Relaxed);
    }

    #[inline(always)]
    fn contains(&self, feature: GcTargetFeature) -> bool {
        self.0.load(AtomicOrdering::Relaxed) & feature.mask() != 0
    }

    #[cfg(test)]
    fn snapshot(&self) -> GcTargetFeatures {
        GcTargetFeatures::from_bits(self.0.load(AtomicOrdering::Relaxed))
            .expect("collector policy word stores admitted target features")
    }
}

/// Running statistics of one generation, CPython's `gc_generation_stats`:
/// `candidates` counts the objects each collection considered and traversed
/// (`deduce_unreachable`'s count) and `duration_ns` the summed time from the
/// snapshot to the end of the clear phase.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct GenerationStats {
    pub(crate) collections: u64,
    pub(crate) collected: u64,
    pub(crate) uncollectable: u64,
    pub(crate) candidates: u64,
    pub(crate) duration_ns: u64,
}

struct GenerationStatsWords {
    collections: GcWord,
    collected: GcWord,
    uncollectable: GcWord,
    candidates: GcWord,
    duration_ns: GcWord,
}

#[derive(Default)]
struct GcApiRoots {
    callbacks: u64,
    garbage: u64,
}

impl GenerationStatsWords {
    const fn new() -> Self {
        Self {
            collections: GcWord::new(0),
            collected: GcWord::new(0),
            uncollectable: GcWord::new(0),
            candidates: GcWord::new(0),
            duration_ns: GcWord::new(0),
        }
    }

    fn words(&self) -> [&GcWord; 5] {
        [
            &self.collections,
            &self.collected,
            &self.uncollectable,
            &self.candidates,
            &self.duration_ns,
        ]
    }

    fn snapshot(&self) -> GenerationStats {
        let [
            collections,
            collected,
            uncollectable,
            candidates,
            duration_ns,
        ] = self.words().map(|word| word.load(AtomicOrdering::Relaxed));
        GenerationStats {
            collections,
            collected,
            uncollectable,
            candidates,
            duration_ns,
        }
    }

    fn reset(&self) {
        for word in self.words() {
            word.store(0, AtomicOrdering::Relaxed);
        }
    }

    /// CPython's `add_stats`: one more collection and its counts.
    fn add(&self, collection: GenerationStats) {
        let deltas = [
            collection.collections,
            collection.collected,
            collection.uncollectable,
            collection.candidates,
            collection.duration_ns,
        ];
        for (word, delta) in self.words().into_iter().zip(deltas) {
            word.try_update(AtomicOrdering::Relaxed, AtomicOrdering::Relaxed, |value| {
                value.checked_add(delta)
            })
            .unwrap_or_else(|_| std::process::abort());
        }
    }

    #[cfg(test)]
    fn restore(&self, snapshot: GenerationStats) {
        let values = [
            snapshot.collections,
            snapshot.collected,
            snapshot.uncollectable,
            snapshot.candidates,
            snapshot.duration_ns,
        ];
        for (word, value) in self.words().into_iter().zip(values) {
            word.store(value, AtomicOrdering::Relaxed);
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) struct GcTestTargetSnapshot {
    thresholds: [u64; GC_GENERATIONS],
    thresholds_explicit: u64,
    features: GcTargetFeatures,
}

#[cfg(test)]
pub(crate) struct GcRuntimeTestSnapshot {
    enabled: u64,
    pending: u64,
    debug_flags: u64,
    target: GcTestTargetSnapshot,
    counts: [u64; GC_GENERATIONS],
    stats: [GenerationStats; GC_GENERATIONS],
    long_lived_total: u64,
    long_lived_pending: u64,
}

// Per-runtime GC authority: scheduling policy, counters, and the membership of
// this runtime's tracked objects ([`Membership`]). It is embedded in
// `RuntimeState`, so shutdown/re-init cannot inherit thresholds, pending work,
// statistics or members from a prior embedded interpreter, and an isolate's
// objects never share a table with another runtime's.
//
// The thresholds, the counts and the membership lead a fixed layout, the GC
// record: compiled code tracks and untracks a plain instance inline at these
// offsets (`molt_codegen_abi::object_lifecycle`), through the record address
// the thread record lends for the bound runtime, so each isolate's code
// reaches its own record.
molt_codegen_abi::define_gc_runtime_state!(GcWord, Membership;
    pending_work: std::sync::Arc<crate::state::pending_work::PendingWork>,
    enabled: GcWord,
    pending: GcWord,
    /// Nonzero while a collection runs (CPython `gcstate->collecting`).
    collecting: GcWord,
    debug_flags: GcWord,
    /// Nonzero once `gc.set_threshold` (or the C API) chose the thresholds;
    /// committing the compiled target then keeps them.
    thresholds_explicit: GcWord,
    target_features: GcTargetFeatureWord,
    stats: [GenerationStatsWords; GC_GENERATIONS],
    long_lived_total: GcWord,
    long_lived_pending: GcWord,
    api_roots: Mutex<GcApiRoots>,
    #[cfg(debug_assertions)]
    membership_borrowed: std::sync::atomic::AtomicBool,
);

// Cell-backed words are accessed only while `PyToken` proves the deterministic
// runtime GIL. The free-threaded representation of the control words is
// atomic; membership is reached only through `with_membership`, whose
// `PyToken` proves the GIL that serializes execution in every build.
unsafe impl Sync for GcRuntimeState {}
// The isolate lifecycle catches setup/teardown panics under exclusive execution
// custody and preserves a failed RuntimeState allocation. These control words
// cannot be exposed through an unwound borrow of the cell-backed representation.
impl std::panic::RefUnwindSafe for GcRuntimeState {}
impl std::panic::UnwindSafe for GcRuntimeState {}

impl GcRuntimeState {
    pub(crate) fn new(
        pending_work: std::sync::Arc<crate::state::pending_work::PendingWork>,
    ) -> Self {
        let policy = GcTargetPolicy::default_target();
        Self {
            pending_work,
            enabled: GcWord::new(1),
            pending: GcWord::new(0),
            collecting: GcWord::new(0),
            debug_flags: GcWord::new(0),
            thresholds: policy
                .thresholds
                .map(|threshold| GcWord::new(threshold as u64)),
            thresholds_explicit: GcWord::new(0),
            target_features: GcTargetFeatureWord::new(policy.features),
            counts: [const { GcWord::new(0) }; GC_GENERATIONS],
            stats: std::array::from_fn(|_| GenerationStatsWords::new()),
            long_lived_total: GcWord::new(0),
            long_lived_pending: GcWord::new(0),
            api_roots: Mutex::new(GcApiRoots {
                callbacks: 0,
                garbage: 0,
            }),
            membership: std::cell::UnsafeCell::new(Membership::new()),
            #[cfg(debug_assertions)]
            membership_borrowed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Run `body` with exclusive access to this runtime's membership. The
    /// token proves the GIL; `body` must not re-enter tracking, which no
    /// membership operation does (debug builds check it).
    #[inline(always)]
    fn with_membership<R>(&self, _py: &PyToken<'_>, body: impl FnOnce(&mut Membership) -> R) -> R {
        #[cfg(debug_assertions)]
        let _borrow = {
            assert!(
                !self.membership_borrowed.swap(true, AtomicOrdering::Relaxed),
                "GC membership re-entered"
            );
            std::mem::DropGuard::new(&self.membership_borrowed, |borrowed| {
                borrowed.store(false, AtomicOrdering::Relaxed);
            })
        };
        // SAFETY: the GIL serializes every access, and no body re-enters.
        body(unsafe { &mut *self.membership.get() })
    }

    #[inline(always)]
    fn assert_custody() {
        #[cfg(not(feature = "free-threaded"))]
        crate::gil_assert();
    }

    pub(crate) fn enabled(&self) -> bool {
        Self::assert_custody();
        self.enabled.load(AtomicOrdering::Relaxed) != 0
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        Self::assert_custody();
        self.enabled
            .store(u64::from(enabled), AtomicOrdering::Relaxed);
        if !enabled {
            self.pending.store(0, AtomicOrdering::Relaxed);
        } else {
            self.schedule_if_due();
        }
    }

    pub(crate) fn thresholds(&self) -> [i64; GC_GENERATIONS] {
        Self::assert_custody();
        std::array::from_fn(|index| self.thresholds[index].load(AtomicOrdering::Relaxed) as i64)
    }

    pub(crate) fn set_thresholds(&self, thresholds: [i64; GC_GENERATIONS]) {
        Self::assert_custody();
        self.thresholds_explicit.store(1, AtomicOrdering::Relaxed);
        self.store_thresholds(thresholds);
    }

    fn store_thresholds(&self, thresholds: [i64; GC_GENERATIONS]) {
        for (word, threshold) in self.thresholds.iter().zip(thresholds) {
            word.store(threshold as u64, AtomicOrdering::Relaxed);
        }
        self.pending.store(0, AtomicOrdering::Relaxed);
        self.schedule_if_due();
    }

    /// Adopt the collector policy of the compiled target, as CPython
    /// initializes its collector state per interpreter. The compiled startup
    /// calls this once when it commits the target; thresholds a host already
    /// set explicitly stay.
    pub(crate) fn adopt_target(&self, target: PythonVersionInfo) {
        Self::assert_custody();
        let policy = GcTargetPolicy::for_target(target);
        self.target_features.store(policy.features);
        if self.thresholds_explicit.load(AtomicOrdering::Relaxed) == 0 {
            self.store_thresholds(policy.thresholds);
        }
    }

    /// Test fixtures that swap the committed target adopt its policy here and
    /// hand back the prior policy words for [`Self::restore_test_target`].
    #[cfg(test)]
    pub(crate) fn enter_test_target(&self, target: PythonVersionInfo) -> GcTestTargetSnapshot {
        Self::assert_custody();
        let prior = self.test_target_snapshot();
        let policy = GcTargetPolicy::for_target(target);
        self.target_features.store(policy.features);
        if prior.thresholds_explicit == 0 {
            for (word, threshold) in self.thresholds.iter().zip(policy.thresholds) {
                word.store(threshold as u64, AtomicOrdering::Relaxed);
            }
        }
        prior
    }

    #[cfg(test)]
    fn test_target_snapshot(&self) -> GcTestTargetSnapshot {
        GcTestTargetSnapshot {
            thresholds: self
                .thresholds
                .each_ref()
                .map(|word| word.load(AtomicOrdering::Relaxed)),
            thresholds_explicit: self.thresholds_explicit.load(AtomicOrdering::Relaxed),
            features: self.target_features.snapshot(),
        }
    }

    #[cfg(test)]
    pub(crate) fn restore_test_target(&self, prior: GcTestTargetSnapshot) {
        Self::assert_custody();
        for (word, threshold) in self.thresholds.iter().zip(prior.thresholds) {
            word.store(threshold, AtomicOrdering::Relaxed);
        }
        self.thresholds_explicit
            .store(prior.thresholds_explicit, AtomicOrdering::Relaxed);
        self.target_features.store(prior.features);
    }

    /// Whether the target tracks an empty dict from creation (3.14+); before
    /// 3.14 a dict is tracked on its first container insertion and a full
    /// collection untracks a dict whose values cannot form a cycle.
    #[inline(always)]
    pub(crate) fn tracks_empty_dicts(&self) -> bool {
        self.target_features
            .contains(GcTargetFeature::TracksEmptyDicts)
    }

    /// Whether statistics and callback info report `candidates` and
    /// `duration` (3.15+).
    pub(crate) fn reports_collection_cost(&self) -> bool {
        self.target_features
            .contains(GcTargetFeature::ReportsCollectionCost)
    }

    /// Whether terminal releases count CPython 3.12's trashcan nesting.
    #[inline(always)]
    pub(crate) fn counts_trashcan_nesting(&self) -> bool {
        self.target_features
            .contains(GcTargetFeature::CountsTrashcanNesting)
    }

    pub(crate) fn counts(&self) -> [i64; GC_GENERATIONS] {
        Self::assert_custody();
        std::array::from_fn(|index| self.counts[index].load(AtomicOrdering::Relaxed) as i64)
    }

    pub(crate) fn debug_flags(&self) -> i64 {
        Self::assert_custody();
        self.debug_flags.load(AtomicOrdering::Relaxed) as i64
    }

    pub(crate) fn set_debug_flags(&self, flags: i64) {
        Self::assert_custody();
        self.debug_flags
            .store(flags as u64, AtomicOrdering::Relaxed);
    }

    pub(crate) fn generation_stats(&self) -> [GenerationStats; GC_GENERATIONS] {
        Self::assert_custody();
        std::array::from_fn(|index| self.stats[index].snapshot())
    }

    #[cfg(test)]
    pub(crate) fn runtime_test_snapshot(&self) -> GcRuntimeTestSnapshot {
        Self::assert_custody();
        GcRuntimeTestSnapshot {
            enabled: self.enabled.load(AtomicOrdering::Relaxed),
            pending: self.pending.load(AtomicOrdering::Relaxed),
            debug_flags: self.debug_flags.load(AtomicOrdering::Relaxed),
            target: self.test_target_snapshot(),
            counts: std::array::from_fn(|index| self.counts[index].load(AtomicOrdering::Relaxed)),
            stats: self.generation_stats(),
            long_lived_total: self.long_lived_total.load(AtomicOrdering::Relaxed),
            long_lived_pending: self.long_lived_pending.load(AtomicOrdering::Relaxed),
        }
    }

    #[cfg(test)]
    pub(crate) fn restore_runtime_test_snapshot(&self, snapshot: &GcRuntimeTestSnapshot) {
        Self::assert_custody();
        self.enabled
            .store(snapshot.enabled, AtomicOrdering::Relaxed);
        self.pending
            .store(snapshot.pending, AtomicOrdering::Relaxed);
        self.debug_flags
            .store(snapshot.debug_flags, AtomicOrdering::Relaxed);
        self.restore_test_target(snapshot.target);
        for index in 0..GC_GENERATIONS {
            self.counts[index].store(snapshot.counts[index], AtomicOrdering::Relaxed);
            self.stats[index].restore(snapshot.stats[index]);
        }
        self.long_lived_total
            .store(snapshot.long_lived_total, AtomicOrdering::Relaxed);
        self.long_lived_pending
            .store(snapshot.long_lived_pending, AtomicOrdering::Relaxed);
        self.pending_work
            .serviced(molt_codegen_abi::PendingWorkKind::GarbageCollection, || {
                self.collection_scheduled()
            });
    }

    pub(crate) fn on_allocation(&self) {
        Self::assert_custody();
        self.counts[0]
            .try_update(AtomicOrdering::Relaxed, AtomicOrdering::Relaxed, |count| {
                count.checked_add(1)
            })
            .unwrap_or_else(|_| std::process::abort());
        self.schedule_if_due();
    }

    pub(crate) fn on_deallocation(&self) {
        Self::assert_custody();
        let _ =
            self.counts[0].try_update(AtomicOrdering::Relaxed, AtomicOrdering::Relaxed, |count| {
                (count != 0).then(|| count - 1)
            });
    }

    #[inline]
    fn schedule_if_due(&self) {
        if cfg!(feature = "free-threaded") || !self.enabled() {
            return;
        }
        let threshold0 = self.thresholds[0].load(AtomicOrdering::Relaxed) as i64;
        let count0 = self.counts[0].load(AtomicOrdering::Relaxed) as i64;
        // The running collection has yet to reset the count it answers.
        if threshold0 != 0
            && count0 > threshold0
            && self.collecting.load(AtomicOrdering::Relaxed) == 0
        {
            self.pending.store(1, AtomicOrdering::Release);
            // CPython `_Py_ScheduleGC(tstate)`: the allocating thread collects.
            crate::state::thread_state::request_on_current(
                molt_codegen_abi::PendingWorkKind::GarbageCollection,
                &self.pending_work,
            );
        }
    }

    pub(crate) fn collection_scheduled(&self) -> bool {
        self.pending.load(AtomicOrdering::Acquire) != 0
    }

    fn take_scheduled_generation(&self) -> Option<u8> {
        Self::assert_custody();
        if self.pending.swap(0, AtomicOrdering::AcqRel) == 0 || !self.enabled() {
            return None;
        }
        for generation in (0..GC_GENERATIONS).rev() {
            let count = self.counts[generation].load(AtomicOrdering::Relaxed) as i64;
            let threshold = self.thresholds[generation].load(AtomicOrdering::Relaxed) as i64;
            if count <= threshold {
                continue;
            }
            if generation == GC_GENERATIONS - 1 {
                let pending = self.long_lived_pending.load(AtomicOrdering::Relaxed);
                let total = self.long_lived_total.load(AtomicOrdering::Relaxed);
                if pending < total / 4 {
                    continue;
                }
            }
            return Some(generation as u8);
        }
        None
    }

    fn rearm_pending(&self) {
        Self::assert_custody();
        self.pending.store(1, AtomicOrdering::Release);
        self.pending_work
            .request(molt_codegen_abi::PendingWorkKind::GarbageCollection);
    }

    fn begin_collection(&self, generation: u8) {
        Self::assert_custody();
        let generation = generation as usize;
        if generation + 1 < GC_GENERATIONS {
            self.counts[generation + 1]
                .try_update(AtomicOrdering::Relaxed, AtomicOrdering::Relaxed, |count| {
                    count.checked_add(1)
                })
                .unwrap_or_else(|_| std::process::abort());
        }
        for count in &self.counts[..=generation] {
            count.store(0, AtomicOrdering::Relaxed);
        }
    }

    /// Record one completed collection: `collection` holds its own counts
    /// (one collection, its collected objects, candidates and duration).
    fn finish_collection(&self, generation: u8, collection: GenerationStats, survivors: usize) {
        Self::assert_custody();
        let generation = generation as usize;
        self.stats[generation].add(collection);
        if generation == GC_GENERATIONS - 2 {
            self.long_lived_pending
                .try_update(AtomicOrdering::Relaxed, AtomicOrdering::Relaxed, |value| {
                    value.checked_add(survivors as u64)
                })
                .unwrap_or_else(|_| std::process::abort());
        } else if generation == GC_GENERATIONS - 1 {
            self.long_lived_pending.store(0, AtomicOrdering::Relaxed);
            self.long_lived_total
                .store(survivors as u64, AtomicOrdering::Relaxed);
        }
    }

    /// Embedded teardown: the next runtime starts from the policy of the
    /// target it keeps.
    pub(crate) fn reset(&self, target: PythonVersionInfo) {
        Self::assert_custody();
        self.enabled.store(1, AtomicOrdering::Relaxed);
        self.pending.store(0, AtomicOrdering::Relaxed);
        self.debug_flags.store(0, AtomicOrdering::Relaxed);
        let policy = GcTargetPolicy::for_target(target);
        self.thresholds_explicit.store(0, AtomicOrdering::Relaxed);
        self.target_features.store(policy.features);
        for (index, threshold) in policy.thresholds.into_iter().enumerate() {
            self.thresholds[index].store(threshold as u64, AtomicOrdering::Relaxed);
            self.counts[index].store(0, AtomicOrdering::Relaxed);
            self.stats[index].reset();
        }
        self.long_lived_total.store(0, AtomicOrdering::Relaxed);
        self.long_lived_pending.store(0, AtomicOrdering::Relaxed);
        let roots = self
            .api_roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(roots.callbacks, 0, "GC callback root survived teardown");
        assert_eq!(roots.garbage, 0, "GC garbage root survived teardown");
    }

    fn api_root_bits(&self, py: &PyToken<'_>, callbacks: bool) -> u64 {
        Self::assert_custody();
        let read = |roots: &GcApiRoots| {
            if callbacks {
                roots.callbacks
            } else {
                roots.garbage
            }
        };
        {
            let roots = self
                .api_roots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let bits = read(&roots);
            if bits != 0 {
                crate::inc_ref_bits(py, bits);
                return bits;
            }
        }

        // Never allocate while holding the root mutex: allocation may reach an
        // automatic-GC safepoint and recursively ask for the callback list.
        let ptr = crate::alloc_list(py, &[]);
        if ptr.is_null() {
            return MoltObject::none().bits();
        }
        let created = MoltObject::from_ptr(ptr).bits();
        let mut roots = self
            .api_roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let slot = if callbacks {
            &mut roots.callbacks
        } else {
            &mut roots.garbage
        };
        if *slot == 0 {
            *slot = created;
            crate::inc_ref_bits(py, created);
            created
        } else {
            let existing = *slot;
            crate::inc_ref_bits(py, existing);
            drop(roots);
            crate::dec_ref_bits(py, created);
            existing
        }
    }

    pub(crate) fn callbacks_bits(&self, py: &PyToken<'_>) -> u64 {
        self.api_root_bits(py, true)
    }

    pub(crate) fn garbage_bits(&self, py: &PyToken<'_>) -> u64 {
        self.api_root_bits(py, false)
    }

    pub(crate) fn existing_api_root_bits(&self, py: &PyToken<'_>, callbacks: bool) -> u64 {
        Self::assert_custody();
        let roots = self
            .api_roots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let bits = if callbacks {
            roots.callbacks
        } else {
            roots.garbage
        };
        if bits != 0 {
            crate::inc_ref_bits(py, bits);
        }
        bits
    }

    pub(crate) fn clear_api_roots(&self, py: &PyToken<'_>) -> bool {
        Self::assert_custody();
        let (callbacks, garbage) = {
            let mut roots = self
                .api_roots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let values = (roots.callbacks, roots.garbage);
            roots.callbacks = 0;
            roots.garbage = 0;
            values
        };
        let changed = callbacks != 0 || garbage != 0;
        for bits in [callbacks, garbage] {
            if bits != 0 {
                crate::dec_ref_bits(py, bits);
            }
        }
        changed
    }
}

pub(crate) fn gc_clear_api_roots(py: &PyToken<'_>) -> bool {
    crate::runtime_state(py).gc.clear_api_roots(py)
}

// Membership of live cycle-capable objects (CPython's three gc-tracked
// generations and its permanent generation). A runtime object carries its own
// membership word, the GC head before its header ([`membership`]), and its
// runtime's [`Membership`] keeps one dense member list per generation. Each
// member receives a monotonic allocation ordinal, and collection snapshots
// sort by that ordinal; allocator addresses and list order therefore cannot
// change finalizer/clear order across identical runs. Members enter at
// allocation of a non-GREEN object and leave at free. GREEN/atomic objects
// never enter.
//
// Native CPython GC nodes live in ABI-owned memory with no GC head, so they
// keep one process-wide table keyed by address ([`NativeNodes`]). The C-API
// tracking path is the only user of that table.

/// Runtime-owned lifecycle metadata for a native CPython GC node.
///
/// Native memory and refcounts remain ABI-owned; membership,
/// generations, deterministic order, finalization state, and collector pins
/// live here beside Molt heap membership so there is exactly one collector and
/// one embedded-runtime teardown authority.
#[derive(Clone, Copy)]
struct NativeTrackedEntry {
    runtime_owner: usize,
    allocation_id: u64,
    generation: u8,
    tracked: bool,
    finalized: bool,
    pinned: bool,
    // Intrusive deferred-deallocation links reuse allocation identity metadata.
    // A queued object remains enrolled, with C refcount zero and tracking off.
    deferred_next: usize,
    deferred: bool,
    restore_tracked: bool,
}

/// Every runtime's native GC nodes, keyed by C object address. Native isolates
/// call the C API under their own GIL, so the table keeps a mutex; each entry
/// records its owning runtime, and every reader selects its own runtime's
/// entries.
type NativeNodes = HashMap<usize, NativeTrackedEntry, RegistryAddressHash>;

static NATIVE_NODES: Mutex<NativeNodes> =
    Mutex::new(HashMap::with_hasher(RegistryAddressHash::new()));

// Outstanding isolate lifetimes, including failed teardown. Process class
// retirement and embedded teardown refuse while any isolate may still own
// native nodes or C records.
static RETAINED_ISOLATES: AtomicUsize = AtomicUsize::new(0);

type NativeNodesGuard = MutexGuard<'static, NativeNodes>;

fn lock_native_nodes() -> NativeNodesGuard {
    if !profile_enabled_unchecked() {
        return NATIVE_NODES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
    match NATIVE_NODES.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => {
            profile_hit_unchecked(&GC_REGISTRY_LOCK_CONTENTION_COUNT);
            let started = Instant::now();
            let guard = NATIVE_NODES
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let wait_ns = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            profile_hit_bytes_unchecked(&GC_REGISTRY_LOCK_WAIT_NS, wait_ns);
            guard
        }
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
    }
}

/// A native isolate keeps the process from retiring until its own membership
/// and C owners retire. Dropping this token does not release a failed owner:
/// the caller must preserve its RuntimeState allocation and only process exit
/// may reclaim it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct IsolateGcOwner {
    identity: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl IsolateGcOwner {
    pub(crate) fn new(state: &crate::RuntimeState) -> Self {
        RETAINED_ISOLATES.fetch_add(1, AtomicOrdering::AcqRel);
        Self {
            identity: state.identity(),
        }
    }

    pub(crate) fn retire(self, py: &PyToken<'_>, state: &crate::RuntimeState) {
        crate::gil_assert();
        assert_eq!(state.identity(), self.identity, "isolate GC owner mismatch");
        assert_eq!(
            molt_cpython_abi::api::object::runtime_retained_thread_state_count_for(self.identity),
            0,
            "isolate retained C thread-state owners after teardown"
        );
        assert!(
            state.gc.with_membership(py, |membership| membership.len()) == 0
                && lock_native_nodes()
                    .values()
                    .all(|entry| entry.runtime_owner != self.identity),
            "isolate retained GC membership after teardown"
        );
        let previous = RETAINED_ISOLATES.fetch_sub(1, AtomicOrdering::AcqRel);
        assert_ne!(previous, 0, "isolate GC owner count underflow");
    }
}

#[inline]
fn profile_gc_track() {
    if profile_enabled_unchecked() {
        GC_TRACK_COUNT.fetch_add(1, AtomicOrdering::Relaxed);
        let live = GC_TRACKED_LIVE.fetch_add(1, AtomicOrdering::Relaxed) + 1;
        GC_TRACKED_HIGH_WATER.fetch_max(live, AtomicOrdering::Relaxed);
    }
}

#[inline]
fn profile_gc_untrack(count: u64) {
    if profile_enabled_unchecked() {
        GC_UNTRACK_COUNT.fetch_add(count, AtomicOrdering::Relaxed);
        let _ =
            GC_TRACKED_LIVE.try_update(AtomicOrdering::Relaxed, AtomicOrdering::Relaxed, |live| {
                Some(live.saturating_sub(count))
            });
    }
}

/// `MOLT_TRACE_GC=1` enables collector tracing (candidate/unreachable/collected
/// counts) to stderr. Diagnostic-only; never part of observable program behavior.
fn gc_trace_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_GC)
}

/// Optional type-filtered reference-deduction ledger for cycle-collector
/// diagnostics. The environment is parsed once, so the collector's hot path is
/// a single predictable `Option` check when disabled. A numeric heap type id
/// reports each candidate's effective refcount, every internal-edge
/// subtraction that targets that type, and the reachable source that re-roots
/// a zero-trial-count candidate during propagation.
fn gc_trace_type_filter() -> Option<u32> {
    static TYPE_ID: OnceLock<Option<u32>> = OnceLock::new();
    *TYPE_ID.get_or_init(|| {
        std::env::var("MOLT_TRACE_GC_TYPE")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|&type_id| super::is_valid_heap_type_id(type_id))
    })
}

/// MayFormCycle: `true` when an object of this `type_id` can transitively hold a
/// reference cycle and must therefore be tracked by the collector. The complement
/// (GREEN) is sound-conservative: a GREEN object provably cannot be part of a cycle,
/// so it pays zero collector cost.
///
/// The generated heap-kind table classifies the complete ref-holding family. Fixed
/// tracked kinds enter directly; exact dicts and tuples use CPython-compatible
/// dynamic projection. The lifecycle handler owns exhaustive visit and clear
/// dispatch, so adding a kind without both operations fails structural generation
/// tests instead of silently creating a leak lane.
#[inline]
pub(crate) fn may_form_cycle(type_id: u32) -> bool {
    !matches!(
        super::heap_track_projection(type_id),
        None | Some(super::HeapTrackProjection::Never)
    )
}

/// The sole runtime-object membership insertion. Every admitted identity owns
/// the one-shot allocation claim, including explicit tracking and promotion.
/// Existing dictionary allocation claims are preserved without recounting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GcMembershipAdmission {
    Inserted,
    AlreadyTracked,
    ImmortalRoot,
}

/// Allocation accounting outlives changes to membership and owned payloads.
/// Constructors may enter more than once as a native class edge is initialized;
/// the existing header owns the one allocation claim, not the current projection.
#[inline]
unsafe fn gc_account_allocation(state: &crate::RuntimeState, ptr: *mut u8) {
    let header = unsafe { &*header_from_obj_ptr(ptr) };
    if header.fetch_or_flags(HEADER_FLAG_GC_ACCOUNTED) & HEADER_FLAG_GC_ACCOUNTED == 0 {
        state.gc.on_allocation();
    }
}

/// Whether `ptr`'s allocation reserved a GC head. Only head-bearing objects
/// can be tracked; the allocator decides once, from the kind it allocates.
#[inline(always)]
unsafe fn has_gc_head(ptr: *mut u8) -> bool {
    unsafe { (*header_from_obj_ptr(ptr)).has_flag(super::HEADER_FLAG_GC_HEAD) }
}

fn gc_admit_membership(py: &PyToken<'_>, ptr: *mut u8) -> GcMembershipAdmission {
    let flags = unsafe { (*header_from_obj_ptr(ptr)).load_metadata_flags() };
    assert!(
        flags & super::HEADER_FLAG_GC_HEAD != 0,
        "cycle-capable object allocated without a GC head"
    );
    // Most allocations have no C view. Read an existing view's lifetime only
    // after that header fastpath, and release the bridge lock before touching
    // membership. Explicit C immortality is a process root; later dictionary
    // promotion must not undo SetImmortal's untracking.
    let immortal_root = flags & super::HEADER_FLAG_HAS_ABI_VIEW != 0
        && molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .is_immortal_c_view(MoltObject::from_ptr(ptr).bits());
    // One runtime-state resolution serves membership and the count.
    let state = crate::runtime_state(py);
    let admission = state.gc.with_membership(py, |membership| unsafe {
        membership.admit(PtrSlot(ptr), immortal_root)
    });
    match admission {
        GcMembershipAdmission::ImmortalRoot => return admission,
        GcMembershipAdmission::Inserted => profile_gc_track(),
        GcMembershipAdmission::AlreadyTracked => {}
    }
    unsafe { gc_account_allocation(state, ptr) };
    admission
}

/// Honor an explicit C-API tracking request for an already allocated runtime
/// object. Dynamic dict/tuple demotion is a collector optimization, not a ban
/// on explicit enrollment. Admission establishes the one-shot allocation claim
/// and preserves an existing claim across untrack/retrack. Duplicate tracking
/// violates the public C API precondition.
pub(crate) unsafe fn gc_track_existing(py: &PyToken<'_>, ptr: *mut u8) -> bool {
    // An allocation without a head (an exact `object()`) is never a member.
    if !unsafe { has_gc_head(ptr) } {
        return false;
    }
    let projection = super::heap_track_projection(unsafe { object_type_id(ptr) });
    match projection {
        None | Some(super::HeapTrackProjection::Never) => return false,
        Some(super::HeapTrackProjection::NativeSubtype)
            if !unsafe { super::native_instance::has_fields(ptr) } =>
        {
            return false;
        }
        Some(super::HeapTrackProjection::ForeignDynamic)
            if !unsafe { super::heap_lifecycle::projected_track_state(py, ptr) } =>
        {
            return false;
        }
        _ => {}
    }
    matches!(
        gc_admit_membership(py, ptr),
        GcMembershipAdmission::Inserted | GcMembershipAdmission::ImmortalRoot
    )
}

/// Promote an exact dictionary without recounting its allocation. Unpublished
/// construction uses the same sticky tracking law; the publication bit still
/// prevents collector snapshots from observing an incomplete payload.
/// Mutations never demote: CPython 3.12/3.13 untrack dictionaries only during a
/// full collection; 3.14 keeps every dictionary tracked for its whole lifetime.
pub(crate) unsafe fn gc_track_dict(py: &PyToken<'_>, ptr: *mut u8) {
    gc_admit_membership(py, ptr);
}

/// Track only the newly published references, before releasing displaced edges.
/// This is independent of dictionary size and shares the collector's child law.
pub(crate) unsafe fn gc_track_owned_references(py: &PyToken<'_>, ptr: *mut u8, bits: &[u64]) {
    let code = super::heap_track_projection(unsafe { object_type_id(ptr) })
        == Some(super::HeapTrackProjection::CodeDynamic);
    if code
        && !bits
            .iter()
            .copied()
            .any(super::heap_lifecycle::code_metadata_requires_tracking)
    {
        return;
    }
    if !unsafe { gc_is_tracked(ptr) }
        && (code
            || bits
                .iter()
                .copied()
                .any(super::heap_lifecycle::value_requires_tracking))
    {
        gc_admit_membership(py, ptr);
    }
}

/// One heap object by its physical identity, managed or C-owned.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum GcNode {
    Runtime(PtrSlot),
    Native(usize),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum GcApiTarget {
    Node(GcNode),
    Inline(u64),
}

impl GcNode {
    #[inline]
    fn runtime_ptr(self) -> Option<*mut u8> {
        match self {
            Self::Runtime(ptr) => Some(ptr.0),
            Self::Native(_) => None,
        }
    }
}

/// A candidate's place in one deduction. CPython keeps it in `PyGC_Head`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mark {
    /// Outside the running deduction: an unpublished member, kept only so
    /// that a member's list position indexes the candidate array.
    Outside,
    /// Possibly unreachable.
    Tentative,
    /// Reachable from outside the candidates.
    Reachable,
}

/// A stable deduction can keep a candidate's sole outgoing candidate index.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CandidateSuccessors(u32);

impl CandidateSuccessors {
    // Collection admission requires len < NOT_CANDIDATE, so neither value
    // can be an index even when the selected members fill the scratch domain.
    const UNKNOWN: Self = Self(NOT_CANDIDATE);
    const EMPTY: Self = Self(NOT_CANDIDATE - 1);

    #[inline(always)]
    fn include(&mut self, index: usize) {
        let edge = Self(index as u32);
        debug_assert!(edge.0 < Self::EMPTY.0);
        if *self == Self::EMPTY {
            *self = edge;
        } else if *self != edge {
            *self = Self::UNKNOWN;
        }
    }

    #[inline(always)]
    fn single(self) -> Option<usize> {
        (self.0 < Self::EMPTY.0).then_some(self.0 as usize)
    }
}

/// One collection candidate. The trial count and mark live beside the node,
/// so an edge visit reads one entry, found through the child's own GC head.
#[derive(Clone, Copy)]
struct GcCandidate {
    allocation_id: u64,
    node: GcNode,
    /// Trial reference count while a deduction runs (CPython's `gc_refs`).
    refs: i64,
    mark: Mark,
    successors: CandidateSuccessors,
}

impl GcCandidate {
    #[inline(always)]
    fn new(allocation_id: u64, node: GcNode, mark: Mark) -> Self {
        Self {
            allocation_id,
            node,
            refs: 0,
            mark,
            successors: CandidateSuccessors::UNKNOWN,
        }
    }
}

/// Untrack the reachable exact tuples, then (full collections before 3.14)
/// the reachable exact dicts, whose values cannot form a cycle; returns how
/// many left. `dicts` is spare scratch with room for every candidate.
unsafe fn reproject_reachable_containers(
    py: &PyToken<'_>,
    candidates: &[GcCandidate],
    dicts: &mut Vec<usize>,
    generation: u8,
) -> usize {
    let untrack_dicts =
        generation == OLDEST_GENERATION && !crate::runtime_state(py).gc.tracks_empty_dicts();
    let mut untracked = 0;
    let mut untrack_if_atomic = |ptr: *mut u8, type_id: u32| {
        if !unsafe { super::heap_lifecycle::projected_track_state(py, ptr) } {
            unsafe { gc_untrack(py, ptr, type_id, GcUntrackReason::DynamicProjection) };
            untracked += 1;
        }
    };
    // Tuples must be demoted first, even when a referring dictionary was
    // allocated earlier. Both phases precede weakref callbacks and finalizers.
    dicts.clear();
    for (candidate_index, candidate) in candidates.iter().enumerate() {
        // CPython runs deduce_unreachable first and untracks atomic tuples only
        // from the reachable generation list. An unreachable tuple remains a
        // candidate for this collection and contributes to gc.collect()'s count.
        if candidate.mark != Mark::Reachable {
            continue;
        }
        let Some(ptr) = candidate.node.runtime_ptr() else {
            continue;
        };
        let type_id = unsafe { object_type_id(ptr) };
        match super::heap_track_projection(type_id) {
            Some(super::HeapTrackProjection::TupleDynamic) => untrack_if_atomic(ptr, type_id),
            Some(super::HeapTrackProjection::DictDynamic) if untrack_dicts => {
                scratch_push(dicts, candidate_index);
            }
            _ => {}
        }
    }
    for &candidate_index in dicts.iter() {
        let ptr = candidates[candidate_index]
            .node
            .runtime_ptr()
            .expect("dict candidate is a runtime object");
        untrack_if_atomic(ptr, unsafe { object_type_id(ptr) });
    }
    dicts.clear();
    untracked
}

/// Register a freshly-allocated object in the tracked set IFF it can form a cycle.
/// Called from the allocator for every heap object; GREEN types return immediately.
///
/// # Safety
/// `ptr` must be a live object pointer (data pointer, past the header).
#[inline]
pub(crate) unsafe fn gc_track_if_cyclic(py: &PyToken<'_>, ptr: *mut u8, type_id: u32) {
    let projection = super::heap_track_projection(type_id);
    if matches!(
        projection,
        None | Some(super::HeapTrackProjection::Never | super::HeapTrackProjection::CodeDynamic)
    ) {
        // Exact code metadata stays outside GC accounting, like the former
        // atomic code path. Publication of a mutable child admits and accounts
        // the code object exactly once through gc_track_owned_references.
        return;
    }
    if projection == Some(super::HeapTrackProjection::NativeSubtype)
        && !unsafe { super::native_instance::has_fields(ptr) }
    {
        return;
    }
    if projection == Some(super::HeapTrackProjection::ForeignDynamic) {
        // Foreign payload identity is not valid until constructor publication.
        // Its generated dynamic projection performs the first registry insert,
        // so non-GC wrappers never touch membership storage.
        return;
    }
    if projection == Some(super::HeapTrackProjection::DictDynamic)
        && !crate::runtime_state(py).gc.tracks_empty_dicts()
    {
        // Count allocation while an empty dictionary is untracked.
        // Insertions promote it without recounting; deallocation
        // retires this allocation independently of current membership.
        unsafe { gc_account_allocation(crate::runtime_state(py), ptr) };
        return;
    }
    gc_admit_membership(py, ptr);
}

/// Release-publish a completely initialized heap payload to the collector.
/// Constructors call this exactly once after every payload/class/sidecar edge is
/// valid. Registry membership may precede publication, but snapshots never expose
/// an unpublished entry.
#[inline]
pub(crate) unsafe fn gc_publish_initialized(py: &PyToken<'_>, ptr: *mut u8) {
    unsafe { (*header_from_obj_ptr(ptr)).gc_publish_initialized() };
    if super::heap_track_projection(unsafe { object_type_id(ptr) })
        == Some(super::HeapTrackProjection::ForeignDynamic)
        && unsafe { super::heap_lifecycle::projected_track_state(py, ptr) }
    {
        gc_admit_membership(py, ptr);
    }
}

/// Remove an object from the tracked set as it is freed. Called from the
/// deallocator for every freed object. Unenrolled allocations return through the
/// header fast path; previously enrolled objects retire even after clear has
/// detached the native identity or class edge that originally admitted them.
///
/// # Safety
/// `ptr` identifies the object being freed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GcUntrackReason {
    Deallocation,
    DynamicProjection,
    ExplicitControl,
}

pub(crate) unsafe fn gc_untrack(
    py: &PyToken<'_>,
    ptr: *mut u8,
    type_id: u32,
    reason: GcUntrackReason,
) {
    if !may_form_cycle(type_id) {
        return;
    }
    let header = unsafe { &*header_from_obj_ptr(ptr) };
    let flags = header.load_metadata_flags();
    if flags & HEADER_FLAG_GC_ACCOUNTED == 0 {
        return;
    }
    let projection = super::heap_track_projection(type_id);
    if reason == GcUntrackReason::Deallocation
        && header.fetch_and_flags(!HEADER_FLAG_GC_ACCOUNTED) & HEADER_FLAG_GC_ACCOUNTED == 0
    {
        return;
    }
    // One runtime-state resolution serves membership and the count. The
    // membership asserts that the object's head names this runtime's entry.
    let state = crate::runtime_state(py);
    let removed = flags & super::HEADER_FLAG_GC_HEAD != 0
        && state
            .gc
            .with_membership(py, |membership| unsafe { membership.remove(PtrSlot(ptr)) })
            .is_some();
    if removed {
        profile_gc_untrack(1);
    }
    // CPython's generation-0 counter is allocations minus deallocations of GC
    // objects, not current tracked-set membership. Dynamically projected exact
    // dicts/tuples still retire their original allocation here.
    if reason == GcUntrackReason::Deallocation
        && projection == Some(super::HeapTrackProjection::ForeignDynamic)
    {
        assert!(
            removed,
            "enrolled foreign wrapper lost dynamic GC membership before deallocation"
        );
    }
    if reason == GcUntrackReason::Deallocation {
        state.gc.on_deallocation();
    }
}

/// The runtime header owns the one-shot finalizer state, independently of
/// current collector membership. Untracking/retracking never clears this bit.
pub(crate) unsafe fn gc_is_finalized(ptr: *mut u8) -> bool {
    unsafe { (*header_from_obj_ptr(ptr)).has_flag(HEADER_FLAG_FINALIZER_RAN) }
}

/// Is this object currently in the tracked set? Backs `gc.is_tracked`. The
/// object's own header and GC head answer; no table is consulted.
///
/// # Safety
/// `ptr` is a live runtime object.
pub(crate) unsafe fn gc_is_tracked(ptr: *mut u8) -> bool {
    unsafe { has_gc_head(ptr) && Membership::is_tracked(PtrSlot(ptr)) }
}

/// Whether this runtime's membership names `ptr`. Test support: it reads no
/// object memory, so a test may ask about an object that a collection freed.
#[cfg(test)]
pub(crate) fn gc_membership_names(py: &PyToken<'_>, ptr: *mut u8) -> bool {
    crate::runtime_state(py)
        .gc
        .with_membership(py, |membership| {
            Generation::all().any(|generation| {
                membership
                    .members(generation)
                    .iter()
                    .any(|member| member.slot.0 == ptr)
            })
        })
}

/// Admit one ABI-owned native allocation into the runtime's shared GC
/// lifecycle. Admission is separate from tracking, matching `PyObject_GC_New`
/// followed by `PyObject_GC_Track` and retaining finalized state across an
/// untrack/retrack transition.
pub(crate) fn native_gc_allocate(py: &PyToken<'_>, address: usize) -> bool {
    if address == 0 {
        return false;
    }
    let state = crate::runtime_state(py);
    let mut nodes = lock_native_nodes();
    if let Some(entry) = nodes.get(&address) {
        assert_eq!(
            entry.runtime_owner,
            state.identity(),
            "native GC admission crossed runtime ownership"
        );
        // Generic `tp_alloc` and a subtype's `tp_new` may both publish the same
        // live allocation. Identity admission is idempotent; address reuse is
        // impossible until the matching deallocate-before-free transition.
        return true;
    }
    // Native nodes share their runtime's ordinal sequence, so a snapshot
    // orders runtime and native candidates together.
    let allocation_id = state
        .gc
        .with_membership(py, |membership| membership.take_ordinal());
    nodes.insert(
        address,
        NativeTrackedEntry {
            runtime_owner: state.identity(),
            allocation_id,
            generation: 0,
            tracked: false,
            finalized: false,
            pinned: false,
            deferred_next: 0,
            deferred: false,
            restore_tracked: false,
        },
    );
    drop(nodes);
    state.gc.on_allocation();
    true
}

/// Re-enroll a live native object unless its C header is a process-lifetime root.
///
/// # Safety
/// An enrolled `address` must identify a live, initialized `PyObject` header.
pub(crate) unsafe fn native_gc_track(address: usize) -> bool {
    if address == 0 {
        return false;
    }
    let mut nodes = lock_native_nodes();
    let Some(entry) = nodes.get_mut(&address) else {
        return false;
    };
    assert_native_gc_owner(entry);
    if entry.deferred {
        return false;
    }
    if !entry.tracked {
        if molt_cpython_abi::abi_types::is_immortal_refcnt(unsafe {
            molt_cpython_abi::native_gc_node_refcount(address)
        }) {
            return true;
        }
        entry.tracked = true;
        entry.generation = 0;
        profile_gc_track();
    }
    true
}

pub(crate) fn native_gc_untrack(address: usize) {
    if address == 0 {
        return;
    }
    let mut nodes = lock_native_nodes();
    let Some(entry) = nodes.get_mut(&address) else {
        return;
    };
    assert_native_gc_owner(entry);
    if entry.tracked {
        entry.tracked = false;
        profile_gc_untrack(1);
    }
}

/// Attach an already allocated node to its thread's native destruction queue.
/// This transition never allocates, runs a callback, changes the C refcount, or
/// retires identity. The queued node cannot become a cycle-collection candidate.
pub(crate) fn native_gc_defer(address: usize, next: usize, restore_tracking: bool) -> bool {
    if address == 0 || address == next {
        return false;
    }
    let mut nodes = lock_native_nodes();
    let Some(entry) = nodes.get_mut(&address) else {
        return false;
    };
    assert_native_gc_owner(entry);
    if entry.pinned || entry.deferred {
        return false;
    }
    assert_eq!(
        unsafe { molt_cpython_abi::native_gc_node_refcount(address) },
        0,
        "queueing a native object with live C references"
    );
    entry.deferred_next = next;
    entry.restore_tracked = restore_tracking && entry.tracked;
    entry.deferred = true;
    if entry.tracked {
        entry.tracked = false;
        profile_gc_untrack(1);
    }
    true
}

/// Remove one intrusive link before the caller invokes the object's actual
/// destructor. CPython 3.14 restores prior tracking at this common entry;
/// older local participants enter their slots already untracked.
pub(crate) fn native_gc_resume(address: usize) -> usize {
    let mut nodes = lock_native_nodes();
    let entry = nodes
        .get_mut(&address)
        .expect("queued native allocation identity disappeared");
    assert_native_gc_owner(entry);
    assert!(
        !entry.pinned && !entry.tracked,
        "queued native GC state changed"
    );
    assert!(entry.deferred, "native allocation was not queued");
    entry.deferred = false;
    let next = std::mem::take(&mut entry.deferred_next);
    if std::mem::take(&mut entry.restore_tracked) {
        entry.tracked = true;
        entry.generation = 0;
        profile_gc_track();
    }
    next
}

pub(crate) fn native_gc_deallocate(py: &PyToken<'_>, address: usize) {
    if address == 0 {
        return;
    }
    let mut nodes = lock_native_nodes();
    let Entry::Occupied(slot) = nodes.entry(address) else {
        return;
    };
    assert_eq!(
        slot.get().runtime_owner,
        crate::runtime_state(py).identity(),
        "native GC deallocation crossed runtime ownership"
    );
    assert!(
        !slot.get().pinned,
        "native GC node deallocated while collector-pinned"
    );
    assert!(
        !slot.get().deferred,
        "native GC node deallocated while queued"
    );
    let entry = slot.remove();
    if entry.tracked {
        profile_gc_untrack(1);
    }
    drop(nodes);
    crate::runtime_state(py).gc.on_deallocation();
}

pub(crate) fn native_gc_is_enrolled(address: usize) -> bool {
    address != 0 && lock_native_nodes().contains_key(&address)
}

pub(crate) fn native_gc_is_tracked(address: usize) -> bool {
    address != 0
        && lock_native_nodes()
            .get(&address)
            .is_some_and(|entry| entry.tracked)
}

pub(crate) fn native_gc_is_finalized(address: usize) -> bool {
    address != 0
        && lock_native_nodes()
            .get(&address)
            .is_some_and(|entry| entry.finalized)
}

pub(crate) fn native_gc_claim_finalizer(address: usize) -> c_int {
    if address == 0 {
        return -1;
    }
    let mut nodes = lock_native_nodes();
    let Some(entry) = nodes.get_mut(&address) else {
        return -1;
    };
    assert_native_gc_owner(entry);
    if entry.finalized {
        return 0;
    }
    entry.finalized = true;
    1
}

fn assert_native_gc_owner(entry: &NativeTrackedEntry) {
    let current = crate::state::runtime_state::runtime_state_for_gil()
        .expect("native GC mutation requires a live runtime");
    assert_eq!(
        entry.runtime_owner,
        current.identity(),
        "native GC mutation crossed runtime ownership"
    );
}

fn native_gc_set_pinned(address: usize, pinned: bool) {
    let mut nodes = lock_native_nodes();
    let entry = nodes
        .get_mut(&address)
        .expect("native GC node lost shared-registry membership during collection");
    assert_native_gc_owner(entry);
    assert_ne!(entry.pinned, pinned, "native GC pin transition repeated");
    entry.pinned = pinned;
}

fn native_gc_is_pinned(address: usize) -> bool {
    lock_native_nodes()
        .get(&address)
        .is_some_and(|entry| entry.pinned)
}

/// Process retirement cannot proceed while an isolate still owns native nodes
/// or C records, including a failed isolate whose state allocation is preserved.
pub(crate) fn gc_has_live_isolate_owners() -> bool {
    RETAINED_ISOLATES.load(AtomicOrdering::Acquire) != 0
}

/// Native tp_clear/tp_dealloc can own C type references. An isolate may retire
/// only after its own native owners drain; unrelated primary owners stay live.
pub(crate) fn gc_has_live_native_nodes_for(state: &crate::RuntimeState) -> bool {
    crate::gil_assert();
    let identity = state.identity();
    lock_native_nodes()
        .values()
        .any(|entry| entry.runtime_owner == identity)
}

/// The surviving native GC nodes of `state` (or of every runtime when `state`
/// is `None`), for the retirement failure message: count, then up to `limit`
/// nodes as type name, C reference count and lifecycle flags.
///
/// Each registered address is a live allocation: the table entry is removed
/// in the deallocate-before-free transition, so reading the object header of a
/// registered node is sound. Called only on the failure path.
pub(crate) fn gc_live_native_node_summary(
    state: Option<&crate::RuntimeState>,
    limit: usize,
) -> String {
    crate::gil_assert();
    let identity = state.map(crate::RuntimeState::identity);
    let mut nodes: Vec<(u64, String)> = Vec::new();
    for (&address, entry) in lock_native_nodes().iter() {
        if identity.is_some_and(|identity| entry.runtime_owner != identity) {
            continue;
        }
        let object = address as *const molt_cpython_abi::abi_types::PyObject;
        // SAFETY: a registered native node is a live allocation (see above).
        let (refcount, type_name) = unsafe {
            let type_object = (*object).ob_type;
            let name = if type_object.is_null() || (*type_object).tp_name.is_null() {
                String::from("<no type>")
            } else {
                std::ffi::CStr::from_ptr((*type_object).tp_name)
                    .to_string_lossy()
                    .into_owned()
            };
            ((*object).refcount.get(), name)
        };
        nodes.push((
            entry.allocation_id,
            format!(
                "{type_name} refcnt={refcount} tracked={} finalized={} pinned={} deferred={}",
                entry.tracked, entry.finalized, entry.pinned, entry.deferred
            ),
        ));
    }
    nodes.sort_unstable_by_key(|(allocation_id, _)| *allocation_id);
    let shown: Vec<String> = nodes
        .iter()
        .take(limit)
        .map(|(allocation_id, text)| format!("#{allocation_id} {text}"))
        .collect();
    format!("{} live native node(s): {}", nodes.len(), shown.join("; "))
}

/// Aggregate native-owner refusal remains authoritative for process retirement.
pub(crate) fn gc_has_live_native_nodes() -> bool {
    crate::gil_assert();
    !lock_native_nodes().is_empty()
}

/// Untrack every remaining member at embedded-runtime teardown, after the
/// callback-capable drains, and release peak membership and native-table
/// capacity. A survivor that a later retirement frees then reads "untracked".
pub(crate) fn gc_reset_membership(py: &PyToken<'_>, state: &crate::RuntimeState) {
    assert_eq!(
        RETAINED_ISOLATES.load(AtomicOrdering::Acquire),
        0,
        "runtime teardown reached GC registry reset with live or failed isolate owners"
    );
    {
        let mut nodes = lock_native_nodes();
        let native_live = nodes.len();
        assert_eq!(
            native_live, 0,
            "runtime teardown reached GC registry reset with {native_live} live native nodes; ABI-owned allocations must retire before embedded re-init"
        );
        *nodes = HashMap::with_hasher(RegistryAddressHash::new());
    }
    let removed = state.gc.with_membership(py, Membership::release_all);
    profile_gc_untrack(removed as u64);
}

#[inline]
fn try_reserve_total<T>(values: &mut Vec<T>, required: usize) -> bool {
    values.capacity() >= required
        || values
            .try_reserve_exact(required.saturating_sub(values.len()))
            .is_ok()
}

#[derive(Clone, Copy)]
enum MemberSelection {
    Through(u8),
    Exact(u8),
    Ordinary,
    All,
}

impl MemberSelection {
    #[inline]
    fn contains(self, generation: u8) -> bool {
        match self {
            Self::Through(maximum) => generation <= maximum,
            Self::Exact(expected) => generation == expected,
            Self::Ordinary => generation < PERMANENT_GENERATION,
            Self::All => true,
        }
    }

    /// The generations whose member lists this selection reads.
    fn generations(self) -> impl Iterator<Item = Generation> {
        Generation::all().filter(move |generation| self.contains(generation.raw()))
    }
}

/// Copy the selected generations' published members of this runtime, and its
/// tracked native nodes, into `candidates` in allocation-ordinal order. No
/// callback runs while membership is borrowed.
fn snapshot_members(
    py: &PyToken<'_>,
    candidates: &mut Vec<GcCandidate>,
    selection: MemberSelection,
) -> bool {
    let state = crate::runtime_state(py);
    let owner = state.identity();
    candidates.clear();
    let nodes = lock_native_nodes();
    let complete = state.gc.with_membership(py, |membership| {
        let runtime = selection
            .generations()
            .map(|generation| membership.members(generation).len())
            .sum::<usize>();
        let native = nodes
            .values()
            .filter(|entry| {
                entry.runtime_owner == owner
                    && entry.tracked
                    && selection.contains(entry.generation)
            })
            .count();
        if !try_reserve_total(candidates, runtime + native) {
            return false;
        }
        // Only the selected generations' member lists: a young collection
        // visits young objects alone.
        for generation in selection.generations() {
            candidates.extend(membership.members(generation).iter().filter_map(|member| {
                // Acquire pairs with constructor publication. Membership may
                // precede publication, but a snapshot never traverses a
                // partially initialized payload.
                unsafe { (*header_from_obj_ptr(member.slot.0)).gc_is_published() }.then_some(
                    GcCandidate::new(
                        member.ordinal,
                        GcNode::Runtime(member.slot),
                        Mark::Tentative,
                    ),
                )
            }));
        }
        true
    });
    if !complete {
        profile_hit_unchecked(&GC_SNAPSHOT_ALLOC_FAILURE_COUNT);
        return false;
    }
    candidates.extend(nodes.iter().filter_map(|(&address, entry)| {
        (entry.runtime_owner == owner && entry.tracked && selection.contains(entry.generation))
            .then_some(GcCandidate::new(
                entry.allocation_id,
                GcNode::Native(address),
                Mark::Tentative,
            ))
    }));
    drop(nodes);
    candidates.sort_unstable_by_key(|candidate| candidate.allocation_id);
    // A repeated candidate would subtract its references twice.
    debug_assert!(
        candidates
            .windows(2)
            .all(|pair| pair[0].allocation_id != pair[1].allocation_id),
        "GC snapshot repeated a candidate"
    );
    true
}

/// Snapshot a collection's candidates into `scratch`: each selected
/// generation's member list copied whole, in membership order, then this
/// runtime's tracked native nodes. A member at position `p` of list `g` is
/// candidate `cohort.bases[g] + p`, so [`CandidateLookup`] finds a traversed
/// child from its own GC head with no table. An unpublished member keeps its
/// slot as [`Mark::Outside`], never traversed. Unlike [`snapshot_members`]
/// it does not sort: deduction is order-free, and only the unreachable set it
/// returns is put in allocation order. Returns how many candidates the
/// collection scans; no callback runs while membership is borrowed.
fn snapshot_collection(
    py: &PyToken<'_>,
    scratch: &mut GcScratch,
    selection: MemberSelection,
) -> Option<usize> {
    let state = crate::runtime_state(py);
    let owner = state.identity();
    let GcScratch {
        candidates,
        cohort,
        positions,
        natives,
        ..
    } = scratch;
    candidates.clear();
    natives.clear();
    *cohort = CohortPlaces::default();
    for table in positions.iter_mut() {
        table.clear();
    }
    let nodes = lock_native_nodes();
    let selected_native = |entry: &&NativeTrackedEntry| {
        entry.runtime_owner == owner && entry.tracked && selection.contains(entry.generation)
    };
    let mut scanned = 0usize;
    let complete = state.gc.with_membership(py, |membership| {
        let runtime = selection
            .generations()
            .map(|generation| membership.members(generation).len())
            .sum::<usize>();
        let native = nodes
            .values()
            .filter(|entry| selected_native(entry))
            .count();
        if runtime.saturating_add(native) >= NOT_CANDIDATE as usize
            || !try_reserve_total(candidates, runtime + native)
            || natives.try_reserve(native).is_err()
        {
            return false;
        }
        for generation in selection.generations() {
            let members = membership.members(generation);
            cohort.bases[generation.list()] = candidates.len();
            cohort.lens[generation.list()] = members.len();
            candidates.extend(members.iter().map(|member| {
                // Acquire pairs with constructor publication. Membership may
                // precede publication, but a snapshot never traverses a
                // partially initialized payload.
                let published = unsafe { (*header_from_obj_ptr(member.slot.0)).gc_is_published() };
                scanned += usize::from(published);
                let mut candidate = GcCandidate::new(
                    member.ordinal,
                    GcNode::Runtime(member.slot),
                    if published {
                        Mark::Tentative
                    } else {
                        Mark::Outside
                    },
                );
                if published {
                    // CPython's update_refs, from the header this read loaded.
                    candidate.refs = unsafe { effective_gc_refcount(member.slot.0) };
                }
                candidate
            }));
        }
        true
    });
    if !complete {
        profile_hit_unchecked(&GC_SNAPSHOT_ALLOC_FAILURE_COUNT);
        return None;
    }
    for (&address, entry) in nodes.iter() {
        if selected_native(&entry) {
            natives.insert(address, candidates.len());
            candidates.push(GcCandidate::new(
                entry.allocation_id,
                GcNode::Native(address),
                Mark::Tentative,
            ));
            scanned += 1;
        }
    }
    Some(scanned)
}

/// Move every ordinary tracked object to CPython's permanent generation.
/// Allocation order and membership remain unchanged; normal collection
/// snapshots exclude these entries until `unfreeze()` restores generation 2.
pub(crate) fn freeze_tracked_members(py: &PyToken<'_>) {
    let state = crate::runtime_state(py);
    let owner = state.identity();
    state.gc.with_membership(py, |membership| {
        for generation in
            Generation::all().filter(|generation| *generation != Generation::PERMANENT)
        {
            membership.move_generation(generation, Generation::PERMANENT);
        }
    });
    for entry in lock_native_nodes().values_mut() {
        if entry.runtime_owner == owner && entry.tracked && entry.generation < PERMANENT_GENERATION
        {
            entry.generation = PERMANENT_GENERATION;
        }
    }
}

pub(crate) fn unfreeze_tracked_members(py: &PyToken<'_>) {
    let state = crate::runtime_state(py);
    let owner = state.identity();
    state.gc.with_membership(py, |membership| {
        membership.move_generation(Generation::PERMANENT, Generation::new(OLDEST_GENERATION));
    });
    for entry in lock_native_nodes().values_mut() {
        if entry.runtime_owner == owner && entry.tracked && entry.generation == PERMANENT_GENERATION
        {
            entry.generation = OLDEST_GENERATION;
        }
    }
}

pub(crate) fn permanent_generation_count(py: &PyToken<'_>) -> usize {
    let state = crate::runtime_state(py);
    let owner = state.identity();
    let runtime = state.gc.with_membership(py, |membership| {
        membership.members(Generation::PERMANENT).len()
    });
    let native = lock_native_nodes()
        .values()
        .filter(|entry| {
            entry.runtime_owner == owner
                && entry.tracked
                && entry.generation == PERMANENT_GENERATION
        })
        .count();
    runtime + native
}

/// Move every member of the collected generations `0..=generation`, and this
/// runtime's native nodes there, to `target`: CPython's
/// `gc_list_merge(young, old)`. Promotion moves whole member lists, so it
/// reads no candidate and needs no pin: the unreachable members move with the
/// survivors, and those that die leave `target` as they are freed, as CPython
/// moves an unreachable object that outlives its collection to the older
/// generation. One membership borrow and one native-table lock make it a
/// single metadata transaction.
fn promote_collected_generations(py: &PyToken<'_>, generation: u8, target: u8) {
    let state = crate::runtime_state(py);
    let owner = state.identity();
    let target_list = Generation::new(target);
    let mut nodes = lock_native_nodes();
    state.gc.with_membership(py, |membership| {
        for raw in (0..=generation).filter(|&raw| raw != target) {
            membership.move_generation(Generation::new(raw), target_list);
        }
    });
    for entry in nodes.values_mut() {
        if entry.runtime_owner == owner && entry.tracked && entry.generation <= generation {
            entry.generation = target;
        }
    }
}

// ---------------------------------------------------------------------------
// molt_traverse / molt_clear — the single child-enumeration authority
// ---------------------------------------------------------------------------

/// Visit every heap-pointer CHILD of `ptr` (a tracked container), passing each
/// child's RAW OBJECT POINTER to `visit`. This is molt's `tp_traverse`: the single
/// source of truth for "what does this object reference". It enumerates EXACTLY the
/// children that the deallocator's `dec_ref` cascade releases — the collector must
/// see the same edges the deallocator frees, or it would leak (missed edge) or
/// double-free (cleared an edge the dealloc also frees). Generated exhaustive
/// dispatch plus lifecycle edge-equivalence tests pin this contract.
///
/// Primitive children (int/float/bool/None/str/bytes — anything that is not a heap
/// pointer, or a GREEN leaf) are skipped: only TAG_PTR values reach `visit`.
///
/// # Safety
/// `ptr` must be a live object of a `may_form_cycle` type. The GIL is held (the
/// `TYPE_ID_OBJECT` arm reads class metadata through the shared inline-field walker).
#[cfg(test)]
pub(crate) unsafe fn molt_traverse(py: &PyToken<'_>, ptr: *mut u8, visit: &mut dyn FnMut(*mut u8)) {
    unsafe { super::heap_lifecycle::visit_owned_edges(py, ptr, visit) }
}

struct NativeVisitContext<'a> {
    visit: &'a mut dyn FnMut(NativeGcEdge),
}

#[inline(always)]
fn node_from_native_gc_edge(edge: NativeGcEdge) -> Option<GcNode> {
    match edge {
        NativeGcEdge::ManagedHandle(bits) => crate::obj_from_bits(bits)
            .as_ptr()
            .map(|ptr| GcNode::Runtime(PtrSlot(ptr))),
        NativeGcEdge::NativePointer(ptr) => Some(GcNode::Native(ptr.as_ptr().expose_provenance())),
    }
}

unsafe extern "C" fn native_gc_visit_edge(edge: NativeGcEdgeWire, context: *mut c_void) -> c_int {
    let Some(edge) = edge.decode() else {
        return -1;
    };
    let context = unsafe { &mut *context.cast::<NativeVisitContext<'_>>() };
    (context.visit)(edge);
    0
}

/// Keep the physical edge carrier until its consumer chooses collector-node
/// identity or public API value identity. Both consumers retain the same native
/// tp_traverse protocol, callback status handling, and edge multiplicity.
unsafe fn visit_native_owned_edges(address: usize, visit: &mut dyn FnMut(NativeGcEdge)) -> bool {
    let mut context = NativeVisitContext { visit };
    let result = unsafe {
        molt_cpython_abi::native_gc_node_visit(
            address,
            native_gc_visit_edge,
            std::ptr::from_mut(&mut context).cast::<c_void>(),
        )
    };
    result == 0
}

/// Visit the generalized shared-GC graph. Runtime owners use the generated
/// lifecycle authority; `TYPE_ID_FOREIGN` contributes its enrolled native
/// custody edge; native nodes delegate allocation-free traversal to
/// their ABI layout authority.
#[inline(always)]
unsafe fn traverse_node(py: &PyToken<'_>, node: GcNode, mut visit: impl FnMut(GcNode)) -> bool {
    match node {
        GcNode::Runtime(ptr) => unsafe {
            // An exact bare container owns only its items: one header and aux
            // read select the direct walk, as CPython's list, tuple and dict
            // tp_traverse visit their items and nothing else.
            if super::heap_lifecycle::visit_bare_container_values(ptr.0, &mut |bits| {
                if let Some(child) = crate::obj_from_bits(bits).as_ptr() {
                    visit(GcNode::Runtime(PtrSlot(child)));
                }
            }) {
                return true;
            }
            let status = super::heap_lifecycle::visit_owned_gc_edges(py, ptr.0, &mut |edge| {
                if let Some(child) = node_from_native_gc_edge(edge) {
                    visit(child);
                }
            });
            if status != 0 {
                return false;
            }
            if object_type_id(ptr.0) == super::TYPE_ID_FOREIGN {
                let address = super::foreign::foreign_ptr_from_obj(ptr.0);
                if native_gc_is_enrolled(address) {
                    visit(GcNode::Native(address));
                }
            }
            true
        },
        GcNode::Native(address) => unsafe {
            visit_native_owned_edges(address, &mut |edge| {
                if let Some(child) = node_from_native_gc_edge(edge) {
                    visit(child);
                }
            })
        },
    }
}

/// molt's `tp_clear`: drop every heap-pointer child reference IN PLACE, emptying the
/// container's backing store WITHOUT freeing the container itself. Called by the
/// collector's `delete_garbage` on each unreachable cycle member; the resulting
/// `dec_ref` cascade collapses the cycle through the normal RC path. The container's
/// own memory is freed by that cascade (when its refcount, now no longer pinned by a
/// cleared peer, reaches zero) — `clear` must NOT free it directly (freeing while
/// other members still reference it would double-free).
///
/// # Safety
/// `ptr` must be a live object of a `may_form_cycle` type.
#[cfg(test)]
pub(crate) unsafe fn molt_clear(py: &PyToken<'_>, ptr: *mut u8) {
    unsafe { super::heap_lifecycle::clear_cycle_edges(py, ptr) }
}

// ---------------------------------------------------------------------------
// The collector — deduce_unreachable + CPython 6-step destruction
// ---------------------------------------------------------------------------

/// Result of one collection. Python's count includes unreachable objects kept
/// by DEBUG_SAVEALL or a native clear callback; retirement separately measures
/// whether the original tracked allocation cohort actually made progress.
pub(crate) struct CollectStats {
    /// Original unreachable allocation identities no longer in the tracked
    /// cohort after releasing collector pins. Python's collected count also
    /// includes retained garbage and does not establish fixed-point progress.
    pub(crate) retired: usize,
    pub(crate) collected: usize,
    /// The completed collection found no unreachable candidate, so it ran no
    /// weakref callback or finalizer and changed no owner: a repeat over an
    /// unchanged object graph finds nothing either.
    pub(crate) quiescent: bool,
    /// This collection's own statistics, which the stop callbacks report.
    pub(crate) collection: GenerationStats,
    #[cfg(test)]
    pub(crate) survivors: usize,
    pub(crate) status: GcCollectStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GcCollectStatus {
    Completed,
    ReentrantNoop,
    ResourceError(&'static str),
    CallbackError(&'static str),
    UnsupportedConcurrency,
}

impl CollectStats {
    fn completed(collection: GenerationStats, survivors: usize) -> Self {
        #[cfg(not(test))]
        let _ = survivors;
        Self {
            retired: 0,
            collected: collection.collected as usize,
            quiescent: false,
            collection,
            #[cfg(test)]
            survivors,
            status: GcCollectStatus::Completed,
        }
    }

    #[cfg(test)]
    pub(crate) fn candidates(&self) -> usize {
        self.collection.candidates as usize
    }

    fn failure(py: &PyToken<'_>, status: GcCollectStatus) -> Self {
        let code = match status {
            GcCollectStatus::Completed => 0,
            GcCollectStatus::ReentrantNoop => 1,
            GcCollectStatus::ResourceError(_) => 2,
            GcCollectStatus::UnsupportedConcurrency => 3,
            GcCollectStatus::CallbackError(_) => 4,
        };
        crate::runtime_state(py)
            .gc_last_failure
            .store(code, AtomicOrdering::Release);
        Self {
            retired: 0,
            collected: 0,
            quiescent: false,
            collection: GenerationStats::default(),
            #[cfg(test)]
            survivors: 0,
            status,
        }
    }
}

#[inline]
unsafe fn header_refcount(ptr: *mut u8) -> u32 {
    unsafe {
        let header = header_from_obj_ptr(ptr);
        (*header).ref_count_snapshot()
    }
}

/// A tracked member that holds no heap reference has no outgoing edge: its
/// traversal visits nothing, so trial deletion skips it (CPython traverses it
/// anyway). It stays a full candidate: other candidates' edges still subtract
/// from its trial count and mark it reachable, so the unreachable set, the
/// collected count, `DEBUG_SAVEALL` and membership stay CPython's. An exact
/// builtin list keeps its heap-edge count exact
/// (`tracked_vec_heap_edge_count`), so it answers with a few loads; a list
/// with a class edge or a C view keeps its traversal. The answer is read at
/// each traversal, never snapshotted: a finalizer between deductions may give
/// the list an edge.
#[inline]
unsafe fn holds_no_heap_edge(ptr: *mut u8) -> bool {
    unsafe {
        if object_type_id(ptr) != crate::TYPE_ID_LIST
            || super::object_class_bits(ptr) != 0
            || (*header_from_obj_ptr(ptr)).has_flag(HEADER_FLAG_HAS_ABI_VIEW)
        {
            return false;
        }
        let storage = super::layout::seq_vec_ptr(ptr);
        !storage.is_null() && super::backing::tracked_vec_heap_edge_count(storage) == 0
    }
}

/// [`holds_no_heap_edge`] for a candidate node; a native node always traverses.
#[inline(always)]
unsafe fn node_holds_no_heap_edge(node: GcNode) -> bool {
    node.runtime_ptr()
        .is_some_and(|ptr| unsafe { holds_no_heap_edge(ptr) })
}

#[inline]
unsafe fn effective_gc_refcount(ptr: *mut u8) -> i64 {
    // Use a target-independent signed lane. On wasm32, `u32 as isize` turns
    // every count above i32::MAX negative and could classify a live object as
    // unreachable. The runtime permits every non-immortal u32 count, so GC
    // scratch must represent that complete domain on every architecture.
    let mut raw = i64::from(unsafe { header_refcount(ptr) });
    let header = unsafe { header_from_obj_ptr(ptr) };
    // Collector pins are physical lifetime owners but not reachability roots.
    // This scratch projection is the only place the runtime discounts a pin;
    // header/ABI-view retain and release keep its full ownership contribution.
    if unsafe { (*header).has_flag(HEADER_FLAG_GC_PINNED) } {
        raw -= 1;
    }
    if !unsafe { (*header).has_flag(HEADER_FLAG_HAS_ABI_VIEW) } {
        return raw;
    }
    let bits = MoltObject::from_ptr(ptr).bits();
    let adjusted = raw
        + i64::try_from(molt_cpython_abi::bridge::GLOBAL_BRIDGE.gc_ref_adjustment(bits))
            .unwrap_or_else(|_| std::process::abort());
    if molt_cpython_abi::bridge::GLOBAL_BRIDGE.has_finalizing_pin(bits) {
        adjusted.max(1)
    } else {
        adjusted
    }
}

unsafe fn effective_node_refcount(node: GcNode) -> i64 {
    match node {
        GcNode::Runtime(ptr) => unsafe { effective_gc_refcount(ptr.0) },
        GcNode::Native(address) => {
            let raw = unsafe { molt_cpython_abi::native_gc_node_refcount(address) };
            if raw <= 0 {
                std::process::abort();
            }
            let mut effective = i64::try_from(raw).unwrap_or_else(|_| std::process::abort());
            let mirrors =
                i64::try_from(molt_cpython_abi::bridge::GLOBAL_BRIDGE.mirrored_c_refcount(address))
                    .unwrap_or_else(|_| std::process::abort());
            if mirrors > effective {
                eprintln!(
                    "molt fatal: native GC mirror references exceed C ownership: address={address:#x} refs={raw} mirrors={mirrors}"
                );
                std::process::abort();
            }
            // Private clean projections mirror the runtime graph even when
            // their target is native. Ordinary physical C edges remain counted.
            effective -= mirrors;
            if native_gc_is_pinned(address) {
                effective -= 1;
            }
            effective
        }
    }
}

unsafe fn pin_node(node: GcNode) {
    match node {
        GcNode::Runtime(ptr) => {
            let header = unsafe { header_from_obj_ptr(ptr.0) };
            unsafe { (*header).pin_for_gc(MoltObject::from_ptr(ptr.0).bits()) };
        }
        GcNode::Native(address) => {
            unsafe { molt_cpython_abi::native_gc_node_incref(address) };
            native_gc_set_pinned(address, true);
        }
    }
}

unsafe fn release_node_pin(py: &PyToken<'_>, node: GcNode) {
    match node {
        GcNode::Runtime(ptr) => {
            let header = unsafe { header_from_obj_ptr(ptr.0) };
            let flags = unsafe { (*header).fetch_and_flags(!HEADER_FLAG_GC_PINNED) };
            if flags & HEADER_FLAG_GC_PINNED == 0 {
                eprintln!("molt fatal: cycle collector released an unowned pin");
                std::process::abort();
            }
            // Retire the physical owner through the same bridge/finalization
            // transaction as every other reference, including ABI-view objects.
            unsafe { dec_ref_ptr(py, ptr.0) };
        }
        GcNode::Native(address) => {
            native_gc_set_pinned(address, false);
            unsafe { molt_cpython_abi::native_gc_node_decref(address) };
        }
    }
}

unsafe fn detach_requirements(
    py: &PyToken<'_>,
    candidates: &[GcCandidate],
    indices: &[usize],
) -> (usize, usize) {
    let mut edges = 0usize;
    let mut resources = 0usize;
    for &index in indices {
        let Some(ptr) = candidates[index].node.runtime_ptr() else {
            continue;
        };
        unsafe {
            edges = edges
                .checked_add(super::heap_lifecycle::detached_managed_edge_count(py, ptr))
                .unwrap_or_else(|| std::process::abort());
            resources = resources
                .checked_add(super::heap_lifecycle::detached_resource_count(ptr))
                .unwrap_or_else(|| std::process::abort());
        }
    }
    (edges, resources)
}

#[inline]
unsafe fn header_set_collecting(ptr: *mut u8, on: bool) {
    unsafe {
        let header = header_from_obj_ptr(ptr);
        if on {
            (*header).fetch_or_flags(HEADER_FLAG_GC_COLLECTING);
        } else {
            (*header).fetch_and_flags(!HEADER_FLAG_GC_COLLECTING);
        }
    }
}

#[inline]
unsafe fn header_is_collecting(ptr: *mut u8) -> bool {
    unsafe {
        let header = header_from_obj_ptr(ptr);
        (*header).has_flag(HEADER_FLAG_GC_COLLECTING)
    }
}

#[inline]
unsafe fn node_set_collecting(node: GcNode, on: bool) {
    if let Some(ptr) = node.runtime_ptr() {
        unsafe { header_set_collecting(ptr, on) };
    }
}

unsafe fn clear_node(
    py: &PyToken<'_>,
    node: GcNode,
    detached: &mut super::heap_lifecycle::DetachedEdgeSink,
) -> bool {
    match node {
        GcNode::Runtime(ptr) => {
            // Public tp_clear owns callback errors. Collection reports them at
            // this boundary and restores the caller's two error channels.
            molt_cpython_abi::api::errors::with_preserved_error(|| unsafe {
                let status =
                    super::heap_lifecycle::try_clear_cycle_edges_with_sink(py, ptr.0, detached);
                if status != 0 {
                    let view = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .handle_to_borrowed_pyobj(MoltObject::from_ptr(ptr.0).bits());
                    molt_cpython_abi::api::errors::PyErr_WriteUnraisable(view);
                }
                status == 0
            })
        }
        GcNode::Native(address) => {
            match unsafe { molt_cpython_abi::native_gc_node_clear(address) } {
                0 | 1 => true,
                -1 => false,
                _ => std::process::abort(),
            }
        }
    }
}

/// `deduce_unreachable` (CPython): partition `candidates` into reachable (re-rooted)
/// and unreachable (cycle garbage). Returns the unreachable pointers in deterministic
/// order. Sets/clears the COLLECTING flag on candidates as part of the partition; on
/// return, ONLY the returned unreachable objects still carry COLLECTING (so the
/// weakref pass can ask `gc_is_collecting` of any object). Reachable objects have
/// COLLECTING cleared.
///
/// # Safety
/// `candidates` are live tracked objects; the GIL is held.
#[derive(Default)]
struct GcScratch {
    candidates: Vec<GcCandidate>,
    /// Where each collected member list starts in `candidates`.
    cohort: CohortPlaces,
    /// After finalizers: per generation, member position to unreachable
    /// candidate index (`NOT_CANDIDATE` elsewhere). Read through
    /// [`CandidateLookup`].
    positions: [Vec<u32>; GC_GENERATION_LISTS],
    /// Native candidates by address; native nodes carry no Molt GC head.
    natives: HashMap<usize, usize, ScratchAddressHash>,
    queue: Vec<usize>,
    first_unreachable: Vec<usize>,
    first_unreachable_nodes: Vec<GcNode>,
    final_unreachable: Vec<usize>,
    api_values: Vec<u64>,
    api_targets: Vec<u64>,
    api_value_membership: HashSet<u64, ScratchAddressHash>,
    api_target_membership: HashSet<GcApiTarget, ScratchAddressHash>,
}

/// Scratch keys are object addresses, typed tags and NaN-boxed words.
/// They are only inserted, queried and cleared, never iterated, so the hash
/// function cannot change collection order. One multiply per word replaces
/// SipHash-1-3 (`RandomState`).
#[derive(Default)]
struct ScratchAddressHasher(u64);

type ScratchAddressHash = std::hash::BuildHasherDefault<ScratchAddressHasher>;

#[cfg(test)]
#[path = "gc/scratch_hash_tests.rs"]
mod scratch_hash_tests;

impl std::hash::Hasher for ScratchAddressHasher {
    #[inline(always)]
    fn write_u64(&mut self, word: u64) {
        // Boxed API targets retain all 64 bits on wasm32 as well as native.
        self.0 = address_word_hash(self.0.rotate_left(26) ^ word);
    }

    #[inline(always)]
    fn write_usize(&mut self, word: usize) {
        self.write_u64(word as u64);
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }
}

impl GcScratch {
    fn acquire() -> GcScratchLease {
        let scratch = gc_scratch_pool()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop()
            .unwrap_or_default();
        GcScratchLease {
            scratch: Some(scratch),
            candidate_pins: CandidatePins::None,
        }
    }

    fn try_prepare_candidates(&mut self) -> bool {
        let len = self.candidates.len();
        self.queue.clear();
        self.first_unreachable.clear();
        self.first_unreachable_nodes.clear();
        self.final_unreachable.clear();
        self.api_values.clear();
        self.api_targets.clear();
        self.api_value_membership.clear();
        self.api_target_membership.clear();
        try_reserve_total(&mut self.queue, len)
            && try_reserve_total(&mut self.first_unreachable, len)
            && try_reserve_total(&mut self.first_unreachable_nodes, len)
            && try_reserve_total(&mut self.final_unreachable, len)
    }

    /// The candidates a collection scans: all but unpublished members.
    fn scanned_candidates(&self) -> impl Iterator<Item = &GcCandidate> {
        self.candidates
            .iter()
            .filter(|candidate| candidate.mark != Mark::Outside)
    }

    fn clear_for_reuse(&mut self) {
        self.candidates.clear();
        self.cohort = CohortPlaces::default();
        for table in &mut self.positions {
            table.clear();
        }
        self.natives.clear();
        self.queue.clear();
        self.first_unreachable.clear();
        self.first_unreachable_nodes.clear();
        self.final_unreachable.clear();
        self.api_values.clear();
        self.api_targets.clear();
        self.api_value_membership.clear();
        self.api_target_membership.clear();
    }
}

/// One collection may run per runtime at a time, while collection callbacks may
/// re-enter read-only GC introspection and therefore lease a second workspace.
/// `PtrSlot` is the runtime's canonical cross-thread opaque-pointer carrier, so
/// cached capacity needs no alternate raw-pointer `Send` promise. Runtime
/// teardown drops every learned high-water buffer explicitly.
fn gc_scratch_pool() -> &'static Mutex<Vec<GcScratch>> {
    static POOL: OnceLock<Mutex<Vec<GcScratch>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(Vec::new()))
}

/// Which snapshot identities a lease keeps alive.
#[derive(Clone, Copy, Eq, PartialEq)]
enum CandidatePins {
    None,
    /// Collector pins on every scanned candidate: traversal can run extension
    /// code, which may drop the last reference to any of them.
    Cohort,
    /// Collector pins on the first unreachable set only. Nothing runs during
    /// a traversal of runtime objects, and promotion moves whole member lists,
    /// so no reachable candidate is read after a callback can free it.
    Unreachable,
    /// Ordinary holds on an introspection snapshot.
    Api,
}

struct GcScratchLease {
    scratch: Option<GcScratch>,
    candidate_pins: CandidatePins,
}

impl GcScratchLease {
    /// Raw snapshot identities must remain live across arbitrary extension
    /// callbacks. Collector pins use the existing discounted lifetime owner;
    /// nested API snapshots use ordinary holds, which are real temporary roots.
    unsafe fn pin_candidates(&mut self, py: &PyToken<'_>, kind: CandidatePins) {
        assert!(self.candidate_pins == CandidatePins::None);
        let scratch = self.scratch.as_ref().expect("live GC workspace lease");
        match kind {
            CandidatePins::None => unreachable!(),
            CandidatePins::Cohort => {
                for candidate in scratch.scanned_candidates() {
                    unsafe { pin_node(candidate.node) };
                }
            }
            CandidatePins::Unreachable => {
                for &index in &scratch.first_unreachable {
                    unsafe { pin_node(scratch.candidates[index].node) };
                }
            }
            CandidatePins::Api => {
                for candidate in &scratch.candidates {
                    match candidate.node {
                        GcNode::Runtime(ptr) => {
                            crate::inc_ref_bits(py, MoltObject::from_ptr(ptr.0).bits())
                        }
                        GcNode::Native(address) => unsafe {
                            molt_cpython_abi::native_gc_node_incref(address)
                        },
                    }
                }
            }
        }
        self.candidate_pins = kind;
    }

    fn release_candidate_pins(&mut self, py: &PyToken<'_>) {
        let kind = std::mem::replace(&mut self.candidate_pins, CandidatePins::None);
        let scratch = self.scratch.as_ref().expect("live GC workspace lease");
        match kind {
            CandidatePins::None => {}
            CandidatePins::Cohort => molt_cpython_abi::api::errors::with_preserved_error(|| {
                for candidate in scratch.scanned_candidates() {
                    unsafe { release_node_pin(py, candidate.node) };
                }
            }),
            CandidatePins::Unreachable => {
                molt_cpython_abi::api::errors::with_preserved_error(|| {
                    for &index in &scratch.first_unreachable {
                        unsafe { release_node_pin(py, scratch.candidates[index].node) };
                    }
                })
            }
            CandidatePins::Api => super::foreign::retire_native_reference(|| {
                for candidate in &scratch.candidates {
                    match candidate.node {
                        GcNode::Runtime(ptr) => {
                            crate::dec_ref_bits(py, MoltObject::from_ptr(ptr.0).bits())
                        }
                        GcNode::Native(address) => unsafe {
                            molt_cpython_abi::native_gc_node_decref(address)
                        },
                    }
                }
            }),
        }
    }
}

impl std::ops::Deref for GcScratchLease {
    type Target = GcScratch;

    fn deref(&self) -> &Self::Target {
        self.scratch.as_ref().expect("live GC workspace lease")
    }
}

impl std::ops::DerefMut for GcScratchLease {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.scratch.as_mut().expect("live GC workspace lease")
    }
}

impl Drop for GcScratchLease {
    fn drop(&mut self) {
        if self.candidate_pins != CandidatePins::None {
            crate::concurrency::gil::with_gil(|py| self.release_candidate_pins(py));
        }
        let mut scratch = self.scratch.take().expect("live GC workspace lease");
        scratch.clear_for_reuse();
        let mut pool = gc_scratch_pool()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.push(scratch);
    }
}

/// Release the current runtime thread's cached collector high-water capacity.
/// Called only after heap and registry teardown, so no live pointer can remain.
pub(crate) fn gc_reset_workspace() {
    gc_scratch_pool()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

fn snapshot_api_values(
    py: &PyToken<'_>,
    scratch: &mut GcScratch,
    selection: MemberSelection,
) -> Result<(), GcIntrospectionError> {
    if !snapshot_members(py, &mut scratch.candidates, selection) {
        return Err(GcIntrospectionError::Resource(
            "GC membership snapshot allocation failed",
        ));
    }
    scratch.api_values.clear();
    if !try_reserve_total(&mut scratch.api_values, scratch.candidates.len()) {
        return Err(GcIntrospectionError::Resource(
            "GC introspection result allocation failed",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GcIntrospectionError {
    Resource(&'static str),
    Callback(&'static str),
    UnsupportedConcurrency,
}

#[inline]
fn require_pointer_snapshot_epoch() -> Result<(), GcIntrospectionError> {
    if cfg!(feature = "free-threaded") {
        Err(GcIntrospectionError::UnsupportedConcurrency)
    } else {
        Ok(())
    }
}

/// One visibility rule for Python introspection and public C tp_traverse.
/// Native aliases are checked without allocating a C view or foreign wrapper.
/// This must never filter the collector's physical ownership graph.
pub(crate) unsafe fn public_gc_value_is_visible(bits: u64) -> bool {
    crate::obj_from_bits(bits)
        .as_ptr()
        .is_none_or(|ptr| !unsafe { super::object_is_internal_owner(ptr) })
}

pub(crate) unsafe fn public_gc_edge_is_visible(edge: NativeGcEdge) -> bool {
    match edge {
        NativeGcEdge::ManagedHandle(bits) => unsafe { public_gc_value_is_visible(bits) },
        NativeGcEdge::NativePointer(ptr) => molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .molt_handle_for_pyobj(ptr.as_ptr())
            .is_none_or(|value| unsafe { public_gc_value_is_visible(value.bits()) }),
    }
}

unsafe fn node_api_is_visible(node: GcNode) -> bool {
    match node {
        GcNode::Runtime(ptr) => unsafe {
            public_gc_value_is_visible(MoltObject::from_ptr(ptr.0).bits())
        },
        GcNode::Native(address) => std::ptr::NonNull::new(std::ptr::with_exposed_provenance_mut(
            address,
        ))
        .is_none_or(|ptr| unsafe { public_gc_edge_is_visible(NativeGcEdge::NativePointer(ptr)) }),
    }
}

enum PublicGcValue {
    Hidden,
    Visible { bits: u64, owned: bool },
}

/// Hidden is an intentional omission, distinct from native projection failure.
/// Visible native nodes return an owned temporary for the caller to release.
unsafe fn node_api_value(_py: &PyToken<'_>, node: GcNode) -> Option<PublicGcValue> {
    if !unsafe { node_api_is_visible(node) } {
        return Some(PublicGcValue::Hidden);
    }
    match node {
        GcNode::Runtime(ptr) => Some(PublicGcValue::Visible {
            bits: MoltObject::from_ptr(ptr.0).bits(),
            owned: false,
        }),
        GcNode::Native(address) => unsafe {
            molt_cpython_abi::bridge::GLOBAL_BRIDGE
                .molt_value_for_pyobj(std::ptr::with_exposed_provenance_mut::<
                    molt_cpython_abi::abi_types::PyObject,
                >(address))
                .map(|bits| PublicGcValue::Visible { bits, owned: true })
        },
    }
}

#[inline]
unsafe fn api_target_from_bits(bits: u64) -> GcApiTarget {
    let Some(ptr) = crate::obj_from_bits(bits).as_ptr() else {
        return GcApiTarget::Inline(bits);
    };
    if unsafe { object_type_id(ptr) } == super::TYPE_ID_FOREIGN {
        let address = unsafe { super::foreign::foreign_ptr_from_obj(ptr) };
        return GcApiTarget::Node(GcNode::Native(address));
    }
    GcApiTarget::Node(GcNode::Runtime(PtrSlot(ptr)))
}

/// A native physical pointer can already denote an inline numeric value,
/// singleton, or registered runtime binding. Public referent/referrer identity
/// uses that canonical value without observing mutable state or allocating a
/// foreign wrapper merely to compare it. Unbound native objects keep their
/// native identity; collector classification remains unchanged.
unsafe fn api_target_from_native_gc_edge(edge: NativeGcEdge) -> GcApiTarget {
    match edge {
        NativeGcEdge::ManagedHandle(bits) => unsafe { api_target_from_bits(bits) },
        NativeGcEdge::NativePointer(ptr) => {
            match molt_cpython_abi::bridge::GLOBAL_BRIDGE.molt_handle_for_pyobj(ptr.as_ptr()) {
                Some(value) => unsafe { api_target_from_bits(value.bits()) },
                None => GcApiTarget::Node(GcNode::Native(ptr.as_ptr().expose_provenance())),
            }
        }
    }
}

/// Introspection retains inline payload values and uses the same physical
/// mixed-edge authority as collection. Foreign wrappers expose their native
/// object's referents rather than the wrapper's private custody edge.
unsafe fn visit_api_referents(
    py: &PyToken<'_>,
    node: GcNode,
    visit: &mut dyn FnMut(GcApiTarget),
) -> bool {
    if !unsafe { node_api_is_visible(node) } {
        return true;
    }
    let node = match node {
        GcNode::Runtime(ptr) => unsafe {
            if object_type_id(ptr.0) == super::TYPE_ID_FOREIGN {
                let address = super::foreign::foreign_ptr_from_obj(ptr.0);
                if !native_gc_is_enrolled(address) {
                    // Its only runtime edge is the private class reference.
                    return true;
                }
                GcNode::Native(address)
            } else {
                node
            }
        },
        GcNode::Native(_) => node,
    };
    let mut visit_public = |edge| unsafe {
        if public_gc_edge_is_visible(edge) {
            visit(api_target_from_native_gc_edge(edge));
        }
    };
    unsafe {
        match node {
            GcNode::Runtime(ptr) => {
                super::heap_lifecycle::visit_owned_gc_edges(py, ptr.0, &mut visit_public) == 0
            }
            GcNode::Native(address) => visit_native_owned_edges(address, &mut visit_public),
        }
    }
}

/// Build `gc.get_objects()` from the same deterministic registry snapshot used
/// by collection. `None` excludes the permanent generation; `Some(g)` selects
/// exactly one ordinary generation, matching CPython's public contract.
pub(crate) fn get_objects(
    py: &PyToken<'_>,
    generation: Option<u8>,
) -> Result<*mut u8, GcIntrospectionError> {
    require_pointer_snapshot_epoch()?;
    let selection = generation.map_or(MemberSelection::Ordinary, MemberSelection::Exact);
    let mut scratch = GcScratch::acquire();
    snapshot_api_values(py, &mut scratch, selection)?;
    unsafe { scratch.pin_candidates(py, CandidatePins::Api) };
    let GcScratch {
        candidates,
        api_values,
        api_targets,
        api_value_membership,
        ..
    } = &mut *scratch;
    if !try_reserve_total(api_targets, candidates.len())
        || api_value_membership.try_reserve(candidates.len()).is_err()
    {
        return Err(GcIntrospectionError::Resource(
            "GC native introspection ownership allocation failed",
        ));
    }
    for candidate in candidates.iter() {
        let Some(projected) = (unsafe { node_api_value(py, candidate.node) }) else {
            for bits in api_targets.drain(..) {
                crate::dec_ref_bits(py, bits);
            }
            return Err(GcIntrospectionError::Resource(
                "GC native introspection projection failed",
            ));
        };
        let PublicGcValue::Visible { bits, owned } = projected else {
            continue;
        };
        if !api_value_membership.insert(bits) {
            if owned {
                crate::dec_ref_bits(py, bits);
            }
            continue;
        }
        api_values.push(bits);
        if owned {
            api_targets.push(bits);
        }
    }
    let result = crate::alloc_list(py, &scratch.api_values);
    for bits in scratch.api_targets.drain(..) {
        crate::dec_ref_bits(py, bits);
    }
    (!result.is_null())
        .then_some(result)
        .ok_or(GcIntrospectionError::Resource(
            "GC introspection result allocation failed",
        ))
}

/// Build `gc.get_referents(*objects)` from the exhaustive lifecycle value
/// authority. Unlike cycle traversal, this intentionally retains inline values.
pub(crate) unsafe fn get_referents(
    py: &PyToken<'_>,
    objects_ptr: *mut u8,
) -> Result<*mut u8, GcIntrospectionError> {
    require_pointer_snapshot_epoch()?;
    let objects = unsafe {
        super::seq_access::snapshot(py, objects_ptr, "GC introspection argument snapshot failed")
    }
    .ok_or(GcIntrospectionError::Resource(
        "GC introspection argument snapshot failed",
    ))?;
    let mut scratch = GcScratch::acquire();
    scratch.api_values.clear();
    scratch.api_targets.clear();
    let mut projection_failed = false;
    let mut callback_failed = false;
    // Traverse once outside argument-storage locks. Each yielded referent gets
    // its own temporary owner before m_traverse may continue and clear state.
    for &bits in objects.iter() {
        let Some(ptr) = crate::obj_from_bits(bits).as_ptr() else {
            continue;
        };
        let traversed = unsafe {
            visit_api_referents(py, GcNode::Runtime(PtrSlot(ptr)), &mut |child| {
                if projection_failed {
                    return;
                }
                if scratch.api_values.try_reserve(1).is_err()
                    || scratch.api_targets.try_reserve(1).is_err()
                {
                    projection_failed = true;
                    return;
                }
                let projected = match child {
                    GcApiTarget::Inline(bits) => {
                        Some(PublicGcValue::Visible { bits, owned: false })
                    }
                    GcApiTarget::Node(node) => node_api_value(py, node),
                };
                let Some(projected) = projected else {
                    projection_failed = true;
                    return;
                };
                let PublicGcValue::Visible {
                    bits: child_bits,
                    owned,
                } = projected
                else {
                    return;
                };
                if !owned {
                    crate::inc_ref_bits(py, child_bits);
                }
                scratch.api_values.push(child_bits);
                scratch.api_targets.push(child_bits);
            })
        };
        callback_failed |= !traversed;
        if projection_failed || callback_failed {
            break;
        }
    }
    let result = if callback_failed {
        Err(GcIntrospectionError::Callback(
            "GC referent traversal failed",
        ))
    } else if projection_failed {
        Err(GcIntrospectionError::Resource(
            "GC referent projection failed",
        ))
    } else {
        let result = crate::alloc_list(py, &scratch.api_values);
        (!result.is_null())
            .then_some(result)
            .ok_or(GcIntrospectionError::Resource(
                "GC introspection result allocation failed",
            ))
    };
    for bits in scratch.api_targets.drain(..) {
        crate::dec_ref_bits(py, bits);
    }
    drop(objects);
    result
}

/// Build `gc.get_referrers(*objects)` by scanning every tracked generation,
/// including the frozen permanent generation, through the same lifecycle value
/// authority. Each referring container appears once regardless of edge count.
pub(crate) unsafe fn get_referrers(
    py: &PyToken<'_>,
    objects_ptr: *mut u8,
) -> Result<*mut u8, GcIntrospectionError> {
    require_pointer_snapshot_epoch()?;
    let mut scratch = GcScratch::acquire();
    snapshot_api_values(py, &mut scratch, MemberSelection::All)?;
    unsafe { scratch.pin_candidates(py, CandidatePins::Api) };
    scratch.api_target_membership.clear();
    let target_count = unsafe { super::seq_access::with_borrowed(objects_ptr, <[u64]>::len) };
    if scratch.api_target_membership.capacity() < target_count
        && scratch
            .api_target_membership
            .try_reserve(target_count)
            .is_err()
    {
        return Err(GcIntrospectionError::Resource(
            "GC introspection target allocation failed",
        ));
    }
    unsafe {
        super::seq_access::with_borrowed(objects_ptr, |values| {
            scratch.api_target_membership.extend(
                values
                    .iter()
                    .copied()
                    .map(|bits| api_target_from_bits(bits)),
            )
        });
    }
    if scratch.api_target_membership.is_empty() {
        return Ok(crate::alloc_list(py, &[]));
    }
    let args_identity = objects_ptr.expose_provenance();
    let GcScratch {
        candidates,
        api_values,
        api_targets,
        api_value_membership,
        api_target_membership,
        ..
    } = &mut *scratch;
    if !try_reserve_total(api_targets, candidates.len())
        || api_value_membership.try_reserve(candidates.len()).is_err()
    {
        return Err(GcIntrospectionError::Resource(
            "GC native referrer ownership allocation failed",
        ));
    }
    for candidate in candidates.iter() {
        let mut refers = false;
        if let GcNode::Runtime(ptr) = candidate.node
            && ptr.0.expose_provenance() == args_identity
        {
            continue;
        }
        let traversed = unsafe {
            visit_api_referents(py, candidate.node, &mut |child| {
                refers |= api_target_membership.contains(&child);
            })
        };
        if !traversed {
            for bits in api_targets.drain(..) {
                crate::dec_ref_bits(py, bits);
            }
            return Err(GcIntrospectionError::Callback(
                "GC referrer traversal failed",
            ));
        }
        if refers {
            let Some(projected) = (unsafe { node_api_value(py, candidate.node) }) else {
                for bits in api_targets.drain(..) {
                    crate::dec_ref_bits(py, bits);
                }
                return Err(GcIntrospectionError::Resource(
                    "GC native referrer projection failed",
                ));
            };
            let PublicGcValue::Visible { bits, owned } = projected else {
                continue;
            };
            if !api_value_membership.insert(bits) {
                if owned {
                    crate::dec_ref_bits(py, bits);
                }
                continue;
            }
            api_values.push(bits);
            if owned {
                api_targets.push(bits);
            }
        }
    }
    let result = crate::alloc_list(py, &scratch.api_values);
    for bits in scratch.api_targets.drain(..) {
        crate::dec_ref_bits(py, bits);
    }
    (!result.is_null())
        .then_some(result)
        .ok_or(GcIntrospectionError::Resource(
            "GC introspection result allocation failed",
        ))
}

#[inline]
fn scratch_push(storage: &mut Vec<usize>, value: usize) {
    if storage.len() >= storage.capacity() {
        std::process::abort();
    }
    storage.push(value);
}

/// A member position outside the collection snapshot.
const NOT_CANDIDATE: u32 = u32::MAX;

/// Where each collected member list starts in the candidate array, and how
/// many members it had: a member at position `p < lens[g]` of list `g` is
/// candidate `bases[g] + p`. Lists outside the collection have length zero.
#[derive(Clone, Copy, Default)]
struct CohortPlaces {
    bases: [usize; GC_GENERATION_LISTS],
    lens: [usize; GC_GENERATION_LISTS],
}

/// How a runtime child's GC head maps to a candidate index.
#[derive(Clone, Copy)]
enum CandidatePlaces<'a> {
    /// Members still at their snapshot places: the index is computed.
    Cohort(CohortPlaces),
    /// The unreachable set after finalizers moved members: one table per
    /// list maps a position to its candidate.
    Reindexed(&'a [Vec<u32>; GC_GENERATION_LISTS]),
}

/// Find a traversed child among this collection's candidates, as CPython keeps
/// a collection's scratch count in each object's `PyGC_Head` instead of an
/// address map. A runtime child's own GC head names its generation and member
/// position, which give its candidate index. The candidate at that index is
/// compared with the child, so a stale position (a member moved by extension
/// code during traversal) can only miss, never name another object, and a
/// miss leaves the child reachable for this collection: conservative, never
/// unsound. Native nodes, which carry no Molt GC head, are found by address.
#[derive(Clone, Copy)]
struct CandidateLookup<'a> {
    places: CandidatePlaces<'a>,
    natives: &'a HashMap<usize, usize, ScratchAddressHash>,
}

impl CandidateLookup<'_> {
    /// # Safety
    /// `node` is a live node reached through an owned edge; the GIL is held.
    #[inline(always)]
    unsafe fn index_of(&self, candidates: &[GcCandidate], node: GcNode) -> Option<usize> {
        let index = match node {
            GcNode::Runtime(slot) => unsafe {
                if !has_gc_head(slot.0) {
                    return None;
                }
                let (generation, position) = Membership::place(slot)?;
                let list = generation.list();
                match self.places {
                    CandidatePlaces::Cohort(cohort) => {
                        if position >= cohort.lens[list] {
                            return None;
                        }
                        cohort.bases[list] + position
                    }
                    CandidatePlaces::Reindexed(tables) => {
                        let index = *tables[list].get(position)?;
                        if index == NOT_CANDIDATE {
                            return None;
                        }
                        index as usize
                    }
                }
            },
            GcNode::Native(address) => *self.natives.get(&address)?,
        };
        (candidates.get(index)?.node == node).then_some(index)
    }
}

/// The candidates one deduction partitions.
#[derive(Clone, Copy)]
enum Domain<'a> {
    /// Every scanned candidate of the snapshot.
    Cohort,
    /// The first unreachable set, after finalizers ran.
    Unreachable(&'a [usize]),
}

impl Domain<'_> {
    /// Run `step` on each candidate index of the domain; stop at the first
    /// `false`.
    #[inline(always)]
    fn try_for_each(
        self,
        candidates: &mut [GcCandidate],
        mut step: impl FnMut(&mut [GcCandidate], usize) -> bool,
    ) -> bool {
        match self {
            Self::Cohort => {
                for index in 0..candidates.len() {
                    if candidates[index].mark != Mark::Outside && !step(candidates, index) {
                        return false;
                    }
                }
            }
            Self::Unreachable(indices) => {
                for &index in indices {
                    if !step(candidates, index) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

#[inline(always)]
unsafe fn traced_runtime_node(filter: Option<u32>, node: GcNode) -> bool {
    filter.is_some_and(|type_id| {
        node.runtime_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) } == type_id)
    })
}

/// Mark a root or a newly reached child. In a stable cohort, follow a
/// resolved chain immediately; only a source that needs a fresh traversal
/// enters the collector worklist.
#[inline(always)]
fn mark_reachable<const STABLE_COHORT: bool>(
    candidates: &mut [GcCandidate],
    mut index: usize,
    queue: &mut Vec<usize>,
    follow_successors: bool,
) {
    loop {
        let candidate = &mut candidates[index];
        if candidate.mark != Mark::Tentative {
            return;
        }
        candidate.mark = Mark::Reachable;
        if STABLE_COHORT {
            if candidate.successors == CandidateSuccessors::EMPTY {
                return;
            }
            if follow_successors && let Some(child_index) = candidate.successors.single() {
                index = child_index;
                continue;
            }
        }
        scratch_push(queue, index);
        return;
    }
}

/// CPython's `deduce_unreachable` over `domain`: trial-count each candidate's
/// references (`update_refs`), subtract the references candidates hold to
/// each other (`subtract_refs`), then mark everything reachable from a
/// candidate with an outside reference (`move_unreachable`). Pushes the
/// candidates left `Tentative`, in domain order, to `output`. A candidate
/// already `Reachable` from an earlier deduction is outside the domain and
/// keeps its mark. Each traversal is monomorphized; an edge costs the child's
/// head load and one candidate entry.
///
/// A stable cohort has no extension traversal and contains only managed
/// candidates already counted by the snapshot. Its ownership graph and
/// candidate indices stay valid until both passes finish.
unsafe fn deduce<const STABLE_COHORT: bool>(
    py: &PyToken<'_>,
    candidates: &mut [GcCandidate],
    lookup: CandidateLookup<'_>,
    domain: Domain<'_>,
    queue: &mut Vec<usize>,
    output: &mut Vec<usize>,
) -> bool {
    let filter = gc_trace_type_filter();
    // Selective GC tracing keeps the existing worklist order and parent
    // attribution even when the destination is already resolved.
    let follow_successors = STABLE_COHORT && filter.is_none();
    queue.clear();
    output.clear();

    if !STABLE_COHORT {
        domain.try_for_each(candidates, |candidates, index| {
            let candidate = &mut candidates[index];
            candidate.refs = unsafe { effective_node_refcount(candidate.node) };
            candidate.mark = Mark::Tentative;
            if unsafe { traced_runtime_node(filter, candidate.node) } {
                eprintln!(
                    "molt gc ref init: index={index} node={:?} refs={}",
                    candidate.node, candidate.refs
                );
            }
            true
        });
    }

    let subtracted = domain.try_for_each(candidates, |candidates, index| {
        let source = candidates[index].node;
        if unsafe { node_holds_no_heap_edge(source) } {
            if STABLE_COHORT {
                candidates[index].successors = CandidateSuccessors::EMPTY;
            }
            return true;
        }
        let mut successors = CandidateSuccessors::EMPTY;
        let complete = unsafe {
            traverse_node(py, source, |child| {
                if let Some(child_index) = lookup.index_of(candidates, child) {
                    let entry = &mut candidates[child_index];
                    if entry.mark == Mark::Tentative {
                        entry.refs -= 1;
                        if STABLE_COHORT {
                            successors.include(child_index);
                        }
                        if traced_runtime_node(filter, child) {
                            eprintln!(
                                "molt gc ref subtract: source={source:?} child={child:?} refs={}→{}",
                                entry.refs + 1,
                                entry.refs
                            );
                        }
                    }
                }
            })
        };
        if STABLE_COHORT {
            candidates[index].successors = successors;
        }
        complete
    });
    if !subtracted {
        return false;
    }

    domain.try_for_each(candidates, |candidates, index| {
        let candidate = &mut candidates[index];
        if unsafe { traced_runtime_node(filter, candidate.node) } {
            eprintln!(
                "molt gc ref final: index={index} node={:?} refs={}",
                candidate.node, candidate.refs
            );
        }
        if candidate.refs > 0 {
            mark_reachable::<STABLE_COHORT>(candidates, index, queue, follow_successors);
        }
        true
    });

    while let Some(index) = queue.pop() {
        let source = candidates[index].node;
        if !STABLE_COHORT && unsafe { node_holds_no_heap_edge(source) } {
            continue;
        }
        let mut mark_child = |candidates: &mut [GcCandidate], child_index: usize| {
            if candidates[child_index].mark == Mark::Tentative {
                let child = candidates[child_index].node;
                if unsafe { traced_runtime_node(filter, child) } {
                    eprintln!(
                        "molt gc ref reroot: source={source:?} source_refs={} child={child:?} child_refs={}",
                        candidates[index].refs, candidates[child_index].refs
                    );
                }
                mark_reachable::<STABLE_COHORT>(candidates, child_index, queue, follow_successors);
            }
        };
        if STABLE_COHORT && let Some(child_index) = candidates[index].successors.single() {
            mark_child(candidates, child_index);
            continue;
        }
        let traversed = unsafe {
            traverse_node(py, source, |child| {
                if let Some(child_index) = lookup.index_of(candidates, child) {
                    mark_child(candidates, child_index);
                }
            })
        };
        if !traversed {
            return false;
        }
    }

    domain.try_for_each(candidates, |candidates, index| {
        if candidates[index].mark == Mark::Tentative {
            scratch_push(output, index);
        }
        true
    });
    true
}

/// The first deduction over the whole snapshot. Puts the unreachable set in
/// allocation order and marks its runtime objects `COLLECTING` for the
/// weakref pass; nothing else carries the flag.
unsafe fn deduce_all<const STABLE_COHORT: bool>(py: &PyToken<'_>, scratch: &mut GcScratch) -> bool {
    let GcScratch {
        candidates,
        cohort,
        natives,
        queue,
        first_unreachable,
        first_unreachable_nodes,
        ..
    } = scratch;
    let lookup = CandidateLookup {
        places: CandidatePlaces::Cohort(*cohort),
        natives,
    };
    if !unsafe {
        deduce::<STABLE_COHORT>(
            py,
            candidates,
            lookup,
            Domain::Cohort,
            queue,
            first_unreachable,
        )
    } {
        return false;
    }
    // Candidates follow membership order, which swap-removal permutes; the
    // unreachable set, the order of every finalizer, weakref and clear, follows
    // allocation order.
    first_unreachable
        .sort_unstable_by_key(|&candidate_index| candidates[candidate_index].allocation_id);
    first_unreachable_nodes.clear();
    for &candidate_index in first_unreachable.iter() {
        let node = candidates[candidate_index].node;
        if first_unreachable_nodes.len() >= first_unreachable_nodes.capacity() {
            std::process::abort();
        }
        first_unreachable_nodes.push(node);
        if let Some(ptr) = node.runtime_ptr() {
            unsafe { header_set_collecting(ptr, true) };
        }
    }
    true
}

/// Deduce the first unreachable set again after finalizers. Returns how many
/// of it finalizers resurrected; they leave `COLLECTING`.
unsafe fn deduce_after_finalizers(py: &PyToken<'_>, scratch: &mut GcScratch) -> Option<usize> {
    let GcScratch {
        candidates,
        positions,
        natives,
        queue,
        first_unreachable,
        final_unreachable,
        ..
    } = scratch;
    // Finalizers moved members: index the set again at its current places.
    for table in positions.iter_mut() {
        table.clear();
    }
    for &candidate_index in first_unreachable.iter() {
        let GcNode::Runtime(slot) = candidates[candidate_index].node else {
            continue;
        };
        let Some((generation, position)) = (unsafe { Membership::place(slot) }) else {
            continue;
        };
        let table = &mut positions[generation.list()];
        if table.len() <= position {
            if table.try_reserve(position + 1 - table.len()).is_err() {
                return None;
            }
            table.resize(position + 1, NOT_CANDIDATE);
        }
        table[position] = candidate_index as u32;
    }
    let lookup = CandidateLookup {
        places: CandidatePlaces::Reindexed(positions),
        natives,
    };
    if !unsafe {
        deduce::<false>(
            py,
            candidates,
            lookup,
            Domain::Unreachable(first_unreachable),
            queue,
            final_unreachable,
        )
    } {
        return None;
    }
    let mut resurrected = 0;
    for &candidate_index in first_unreachable.iter() {
        let candidate = candidates[candidate_index];
        if candidate.mark == Mark::Reachable {
            resurrected += 1;
            unsafe { node_set_collecting(candidate.node, false) };
        }
    }
    Some(resurrected)
}

/// CPython's `invoke_gc_callback` info dict for one phase: the start phase
/// reports a zeroed collection, the stop phase the finished one.
fn gc_callback_info(
    py: &PyToken<'_>,
    generation: u8,
    collection: &GenerationStats,
) -> Option<*mut u8> {
    let reports_cost = crate::runtime_state(py).gc.reports_collection_cost();
    let generation = MoltObject::from_int(i64::from(generation)).bits();
    let [collected, uncollectable, candidates] = [
        collection.collected,
        collection.uncollectable,
        collection.candidates,
    ]
    .map(gc_count_bits);
    let duration = MoltObject::from_float(duration_seconds(collection.duration_ns)).bits();
    let entries: &[(&[u8], u64)] = &[
        (b"generation", generation),
        (b"collected", collected),
        (b"uncollectable", uncollectable),
        (b"candidates", candidates),
        (b"duration", duration),
    ];
    let entries = if reports_cost { entries } else { &entries[..3] };
    let info = gc_info_dict(py, entries);
    (!info.is_null()).then_some(info)
}

/// One generation's `gc.get_stats()` dict (`gc_get_stats_impl`). Null when an
/// allocation fails.
pub(crate) fn gc_stats_dict(py: &PyToken<'_>, stats: GenerationStats) -> *mut u8 {
    let reports_cost = crate::runtime_state(py).gc.reports_collection_cost();
    let [collections, collected, uncollectable, candidates] = [
        stats.collections,
        stats.collected,
        stats.uncollectable,
        stats.candidates,
    ]
    .map(gc_count_bits);
    let duration = MoltObject::from_float(duration_seconds(stats.duration_ns)).bits();
    let entries: &[(&[u8], u64)] = &[
        (b"collections", collections),
        (b"collected", collected),
        (b"uncollectable", uncollectable),
        (b"candidates", candidates),
        (b"duration", duration),
    ];
    gc_info_dict(py, if reports_cost { entries } else { &entries[..3] })
}

/// A collector count as an inline int; counts never reach the inline limit.
fn gc_count_bits(count: u64) -> u64 {
    let count = i64::try_from(count).unwrap_or_else(|_| std::process::abort());
    MoltObject::from_int(count).bits()
}

/// CPython's `PyTime_AsSecondsDouble` of a nanosecond duration.
fn duration_seconds(nanos: u64) -> f64 {
    nanos as f64 / 1e9
}

/// A dict of `entries` in their order, the values being inline (non-owned)
/// ints or floats. Null when an allocation fails.
fn gc_info_dict(py: &PyToken<'_>, entries: &[(&[u8], u64)]) -> *mut u8 {
    let mut pairs = [0u64; 12];
    debug_assert!(entries.len() * 2 <= pairs.len());
    for (index, &(key, value)) in entries.iter().enumerate() {
        let key_ptr = crate::alloc_string(py, key);
        if key_ptr.is_null() {
            for &bits in pairs[..index * 2].iter().step_by(2) {
                crate::dec_ref_bits(py, bits);
            }
            return std::ptr::null_mut();
        }
        pairs[index * 2] = MoltObject::from_ptr(key_ptr).bits();
        pairs[index * 2 + 1] = value;
    }
    let pairs = &pairs[..entries.len() * 2];
    let info = crate::alloc_dict_with_pairs(py, pairs);
    for &bits in pairs.iter().step_by(2) {
        crate::dec_ref_bits(py, bits);
    }
    info
}

fn invoke_gc_callbacks(
    py: &PyToken<'_>,
    scratch: &mut GcScratch,
    phase: &'static [u8],
    generation: u8,
    collection: &GenerationStats,
) -> Result<bool, &'static str> {
    let callbacks_bits = crate::runtime_state(py).gc.existing_api_root_bits(py, true);
    if callbacks_bits == 0 {
        return Ok(false);
    }
    let Some(callbacks_ptr) = crate::obj_from_bits(callbacks_bits).as_ptr() else {
        crate::dec_ref_bits(py, callbacks_bits);
        return Ok(false);
    };
    scratch.api_targets.clear();
    let callback_count =
        unsafe { super::seq_access::with_borrowed(callbacks_ptr, |callbacks| callbacks.len()) };
    if !try_reserve_total(&mut scratch.api_targets, callback_count) {
        crate::dec_ref_bits(py, callbacks_bits);
        return Err("GC callback snapshot allocation failed");
    }
    unsafe {
        super::seq_access::with_borrowed(callbacks_ptr, |callbacks| {
            for &callback in callbacks {
                crate::inc_ref_bits(py, callback);
                scratch.api_targets.push(callback);
            }
        });
    }
    crate::dec_ref_bits(py, callbacks_bits);
    if scratch.api_targets.is_empty() {
        return Ok(false);
    }

    let phase_ptr = crate::alloc_string(py, phase);
    let Some(info_ptr) = gc_callback_info(py, generation, collection) else {
        for callback in scratch.api_targets.drain(..) {
            crate::dec_ref_bits(py, callback);
        }
        if !phase_ptr.is_null() {
            crate::dec_ref_bits(py, MoltObject::from_ptr(phase_ptr).bits());
        }
        return Err("GC callback argument allocation failed");
    };
    if phase_ptr.is_null() {
        for callback in scratch.api_targets.drain(..) {
            crate::dec_ref_bits(py, callback);
        }
        crate::dec_ref_bits(py, MoltObject::from_ptr(info_ptr).bits());
        return Err("GC callback argument allocation failed");
    }
    let phase_bits = MoltObject::from_ptr(phase_ptr).bits();
    let info_bits = MoltObject::from_ptr(info_ptr).bits();
    for callback in scratch.api_targets.drain(..) {
        let result = crate::builtins::exceptions::run_unraisable(
            py,
            callback,
            Some("Exception ignored in gc callback"),
            || unsafe {
                crate::call::dispatch::call_callable2(py, callback, phase_bits, info_bits)
            },
        );
        if !crate::obj_from_bits(result).is_none() {
            crate::dec_ref_bits(py, result);
        }
        crate::dec_ref_bits(py, callback);
    }
    crate::dec_ref_bits(py, phase_bits);
    crate::dec_ref_bits(py, info_bits);
    Ok(true)
}

fn completed_collection(
    py: &PyToken<'_>,
    generation: u8,
    started: std::time::Instant,
    collected: usize,
    candidates: usize,
    survivors: usize,
) -> CollectStats {
    let duration_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let collection = GenerationStats {
        collections: 1,
        collected: collected as u64,
        uncollectable: 0,
        candidates: candidates as u64,
        duration_ns,
    };
    crate::runtime_state(py)
        .gc
        .finish_collection(generation, collection, survivors);
    CollectStats::completed(collection, survivors)
}

// Retirement counts the first-unreachable candidates whose tracking lifetime
// (allocation ordinal) ended. A native tp_clear may succeed without removing
// its cycle. Its public GC count is still positive, but the unchanged cohort
// supplies no progress. Neither half dereferences a released pin.

/// Arm the runtime half while every candidate is still pinned: each runtime
/// candidate's own head says whether its lifetime already ended; membership
/// counts each still-live watched lifetime that leaves while the pins drop.
/// Returns the runtime candidates that already left.
fn arm_retirement_watch(py: &PyToken<'_>, scratch: &GcScratch) -> usize {
    crate::runtime_state(py)
        .gc
        .with_membership(py, |membership| unsafe {
            membership.arm_watch(scratch.first_unreachable.iter().filter_map(|&index| {
                let candidate = scratch.candidates[index];
                candidate
                    .node
                    .runtime_ptr()
                    .map(|ptr| (PtrSlot(ptr), candidate.allocation_id))
            }))
        })
}

/// Runtime candidates that left while the pins dropped.
fn disarm_retirement_watch(py: &PyToken<'_>) -> usize {
    crate::runtime_state(py)
        .gc
        .with_membership(py, Membership::disarm_watch)
}

/// The native half: a native node is observed by address in its table, whose
/// entry outlives the C object only until deallocation.
fn retired_native_count(scratch: &GcScratch) -> usize {
    if scratch.first_unreachable.is_empty() {
        return 0;
    }
    let nodes = lock_native_nodes();
    scratch
        .first_unreachable
        .iter()
        .filter(|&&index| {
            let candidate = scratch.candidates[index];
            let GcNode::Native(address) = candidate.node else {
                return false;
            };
            nodes
                .get(&address)
                .filter(|entry| entry.tracked)
                .map(|entry| entry.allocation_id)
                != Some(candidate.allocation_id)
        })
        .count()
}

/// Collect one CPython generation, including every younger generation.
/// Stop-the-world under the deterministic GIL.
///
/// # Safety
/// The GIL must be held (asserted). The runtime's `collecting` word refuses
/// a second collection while one runs.
pub(crate) unsafe fn collect_generation(py: &PyToken<'_>, generation: u8) -> CollectStats {
    unsafe {
        crate::gil_assert();
        debug_assert!((generation as usize) < GC_GENERATIONS);

        if cfg!(feature = "free-threaded") {
            // Raw candidate traversal requires a runtime-owned stop-the-world
            // epoch. Until the free-threaded scheduler exposes that guard, fail
            // before snapshot/mutation instead of treating a GIL token as STW.
            return CollectStats::failure(py, GcCollectStatus::UnsupportedConcurrency);
        }

        // Reentrancy guard: a `__del__` run during finalization must not recursively
        // launch another collection (CPython sets `gcstate->collecting`).
        let collecting = &crate::runtime_state(py).gc.collecting;
        if collecting.swap(1, AtomicOrdering::AcqRel) != 0 {
            return CollectStats::failure(py, GcCollectStatus::ReentrantNoop);
        }
        let _guard = std::mem::DropGuard::new(collecting, |collecting| {
            collecting.store(0, AtomicOrdering::Release);
        });
        crate::runtime_state(py)
            .gc_last_failure
            .store(0, AtomicOrdering::Release);
        let mut scratch = GcScratch::acquire();
        let start_callbacks_ran = match invoke_gc_callbacks(
            py,
            &mut scratch,
            b"start",
            generation,
            &GenerationStats::default(),
        ) {
            Ok(ran) => ran,
            Err(message) => {
                return CollectStats::failure(py, GcCollectStatus::ResourceError(message));
            }
        };
        // CPython reads the clock after the start callbacks.
        let started = std::time::Instant::now();
        let mut outcome = (|| {
            crate::runtime_state(py).gc.begin_collection(generation);

            // Snapshot directly into the reusable collector workspace. The registry
            // mutex is released before traversal so re-entrant dec_ref during
            // finalize/clear can update it; allocation ordinals preserve order.
            let Some(scanned) =
                snapshot_collection(py, &mut scratch, MemberSelection::Through(generation))
            else {
                return CollectStats::failure(
                    py,
                    GcCollectStatus::ResourceError("GC membership snapshot allocation failed"),
                );
            };
            let target_generation = generation.saturating_add(1).min(OLDEST_GENERATION);
            let debug_flags = crate::runtime_state(py).gc.debug_flags();
            if gc_trace_enabled() || debug_flags & DEBUG_STATS != 0 {
                eprintln!("molt gc: generation={generation} candidates={scanned}",);
            }
            if scanned == 0 {
                return completed_collection(py, generation, started, 0, 0, 0);
            }

            if !scratch.try_prepare_candidates()
                || !crate::runtime_state(py)
                    .gc
                    .with_membership(py, |membership| {
                        membership.try_reserve_watch(scratch.candidates.len())
                    })
            {
                profile_hit_unchecked(&GC_SNAPSHOT_ALLOC_FAILURE_COUNT);
                return CollectStats::failure(
                    py,
                    GcCollectStatus::ResourceError("cycle-collector scratch allocation failed"),
                );
            }

            // A raw candidate identity must stay live wherever a callback can
            // drop its last reference. Traversal of a native node or of a C-API
            // module runs extension code, so such a cohort pins every candidate
            // before deduction. Otherwise nothing runs until the weakref pass,
            // and the first unreachable set, the only candidates read after a
            // callback, is pinned before it. Collector pins are discounted from
            // effective GC refcounts through the pin flag.
            let traversal_runs_extension_code =
                !scratch.natives.is_empty() || crate::c_api::c_api_module_traverse_registered(py);
            if traversal_runs_extension_code {
                scratch.pin_candidates(py, CandidatePins::Cohort);
            }

            // STEP 1-3: trial-deletion partition in the reusable candidate array.
            // Pins taken after the snapshot leave its counts exact (effective
            // counts discount a pin), but a cohort whose traversal runs
            // extension code is counted again at deduction. Without extension
            // reentry both passes also see the same ownership graph.
            let deduced = if traversal_runs_extension_code {
                deduce_all::<false>(py, &mut scratch)
            } else {
                deduce_all::<true>(py, &mut scratch)
            };
            if !deduced {
                return CollectStats::failure(
                    py,
                    GcCollectStatus::CallbackError("GC traversal callback failed"),
                );
            }
            if !traversal_runs_extension_code {
                scratch.pin_candidates(py, CandidatePins::Unreachable);
            }
            let untracked = {
                let GcScratch {
                    candidates, queue, ..
                } = &mut *scratch;
                reproject_reachable_containers(py, candidates, queue, generation)
            };
            let mut survivors = scanned - scratch.first_unreachable.len() - untracked;
            if gc_trace_enabled() || debug_flags & DEBUG_STATS != 0 {
                eprintln!(
                    "molt gc: deduce_unreachable unreachable={}",
                    scratch.first_unreachable.len()
                );
            }
            if scratch.first_unreachable.is_empty() {
                promote_collected_generations(py, generation, target_generation);
                return completed_collection(py, generation, started, 0, scanned, survivors);
            }

            // Reserve the current detach high-water before any callback. Finalizers
            // may grow a still-unreachable container; that case is revalidated
            // fallibly before mutation and restores every pin on failure.
            let (initial_edges, initial_resources) =
                detach_requirements(py, &scratch.candidates, &scratch.first_unreachable);
            let Some(mut detached) = super::heap_lifecycle::DetachedEdgeSink::try_with_capacities(
                initial_edges,
                initial_resources,
            ) else {
                for &candidate_index in &scratch.first_unreachable {
                    node_set_collecting(scratch.candidates[candidate_index].node, false);
                }
                profile_hit_unchecked(&GC_SNAPSHOT_ALLOC_FAILURE_COUNT);
                return CollectStats::failure(
                    py,
                    GcCollectStatus::ResourceError("detached-edge reservation failed"),
                );
            };

            // CPython promotes the reachable partition before weakref callbacks and
            // finalizers. Once the detach reservation succeeds, the collection has
            // a stable destruction workspace and promotion cannot be rolled back.
            promote_collected_generations(py, generation, target_generation);

            // CPython before 3.15 ends every weak reference to the garbage here,
            // and every reference inside it.
            let weak_clear = if crate::object::ops_sys::runtime_target_at_least(py, 3, 15) {
                WeakClear::Watched
            } else {
                WeakClear::All
            };
            let due = weakref_end_links(
                py,
                scratch.first_unreachable_nodes.iter().copied(),
                weak_clear,
                |wr_ptr| header_is_collecting(wr_ptr),
            );
            if weak_clear == WeakClear::All {
                weakref_end_references_in(py, scratch.first_unreachable_nodes.iter().copied());
            }
            due.run(py);

            for &candidate_index in &scratch.first_unreachable {
                run_node_finalizer_once(py, scratch.candidates[candidate_index].node);
            }

            // Reuse the exact same index, refs, mark, queue, and output storage.
            // No allocation is permitted in the post-callback resurrection partition.
            let Some(resurrected) = deduce_after_finalizers(py, &mut scratch) else {
                for &index in &scratch.first_unreachable {
                    node_set_collecting(scratch.candidates[index].node, false);
                }
                return CollectStats::failure(
                    py,
                    GcCollectStatus::CallbackError("post-finalizer GC traversal callback failed"),
                );
            };
            survivors += resurrected;
            if scratch.final_unreachable.is_empty() {
                return completed_collection(py, generation, started, 0, scanned, survivors);
            }

            // CPython 3.12 has no second pass: the callback of a reference that a
            // finalizer made runs when its object dies.
            let second_pass = crate::object::ops_sys::runtime_target_at_least(py, 3, 13);
            if second_pass {
                weakref_clear_garbage(
                    py,
                    scratch
                        .final_unreachable
                        .iter()
                        .map(|&index| scratch.candidates[index].node),
                );
            }

            let collected = scratch.final_unreachable.len();
            if gc_trace_enabled() || debug_flags & DEBUG_STATS != 0 {
                eprintln!("molt gc: delete_garbage collected={collected}");
            }

            if debug_flags & DEBUG_COLLECTABLE != 0 {
                for &candidate_index in &scratch.final_unreachable {
                    match scratch.candidates[candidate_index].node {
                        GcNode::Runtime(ptr) => {
                            let object = MoltObject::from_ptr(ptr.0);
                            eprintln!(
                                "gc: collectable <{}>",
                                object_type_name(py, TypeNameForm::TpName, object.bits())
                            );
                        }
                        GcNode::Native(address) => {
                            eprintln!("gc: collectable <native 0x{address:x}>");
                        }
                    }
                }
            }

            if debug_flags & DEBUG_SAVEALL != 0 {
                let garbage_bits = crate::runtime_state(py)
                    .gc
                    .existing_api_root_bits(py, false);
                if garbage_bits == 0 {
                    for &candidate_index in &scratch.final_unreachable {
                        node_set_collecting(scratch.candidates[candidate_index].node, false);
                    }
                    return CollectStats::failure(
                        py,
                        GcCollectStatus::ResourceError(
                            "gc.garbage is unavailable for DEBUG_SAVEALL",
                        ),
                    );
                }
                let mut appended_all = true;
                let final_count = scratch.final_unreachable.len();
                scratch.api_value_membership.clear();
                if scratch
                    .api_value_membership
                    .try_reserve(final_count)
                    .is_err()
                {
                    crate::dec_ref_bits(py, garbage_bits);
                    for &candidate_index in &scratch.final_unreachable {
                        node_set_collecting(scratch.candidates[candidate_index].node, false);
                    }
                    return CollectStats::failure(
                        py,
                        GcCollectStatus::ResourceError("gc.garbage identity allocation failed"),
                    );
                }
                let GcScratch {
                    candidates,
                    final_unreachable,
                    api_value_membership,
                    ..
                } = &mut *scratch;
                for &candidate_index in final_unreachable.iter() {
                    let Some(projected) = node_api_value(py, candidates[candidate_index].node)
                    else {
                        appended_all = false;
                        continue;
                    };
                    let PublicGcValue::Visible { bits, owned } = projected else {
                        continue;
                    };
                    if !api_value_membership.insert(bits) {
                        if owned {
                            crate::dec_ref_bits(py, bits);
                        }
                        continue;
                    }
                    appended_all &= crate::object::ops_list::list_append(
                        py,
                        garbage_bits,
                        bits,
                        std::ptr::null_mut(),
                    );
                    if owned {
                        crate::dec_ref_bits(py, bits);
                    }
                }
                crate::dec_ref_bits(py, garbage_bits);
                for &candidate_index in &scratch.final_unreachable {
                    node_set_collecting(scratch.candidates[candidate_index].node, false);
                }
                if !appended_all {
                    return CollectStats::failure(
                        py,
                        GcCollectStatus::ResourceError("gc.garbage append failed"),
                    );
                }
                return completed_collection(
                    py, generation, started, collected, scanned, survivors,
                );
            }

            let (required_edges, required_resources) =
                detach_requirements(py, &scratch.candidates, &scratch.final_unreachable);
            if !detached.try_ensure_capacities(required_edges, required_resources) {
                for &candidate_index in &scratch.final_unreachable {
                    node_set_collecting(scratch.candidates[candidate_index].node, false);
                }
                profile_hit_unchecked(&GC_SNAPSHOT_ALLOC_FAILURE_COUNT);
                return CollectStats::failure(
                    py,
                    GcCollectStatus::ResourceError(
                        "post-finalizer detached-edge reservation failed",
                    ),
                );
            }

            // Those links also end before the first clear, so that no Python code
            // reaches a half-cleared object. Nothing below returns before `run`.
            let due = (!second_pass).then(|| {
                let garbage = scratch
                    .final_unreachable
                    .iter()
                    .map(|&index| scratch.candidates[index].node);
                let due = weakref_end_links(py, garbage.clone(), WeakClear::All, |wr_ptr| {
                    header_is_collecting(wr_ptr)
                });
                weakref_end_references_in(py, garbage);
                due
            });

            for &candidate_index in &scratch.final_unreachable {
                node_set_collecting(scratch.candidates[candidate_index].node, false);
            }
            let mut cleared_all = true;
            for &candidate_index in &scratch.final_unreachable {
                cleared_all &=
                    clear_node(py, scratch.candidates[candidate_index].node, &mut detached);
            }
            molt_cpython_abi::api::errors::with_preserved_error(|| detached.release_all(py));
            if let Some(due) = due {
                due.run(py);
            }

            if !cleared_all {
                return CollectStats::failure(
                    py,
                    GcCollectStatus::CallbackError("GC clear failed"),
                );
            }

            crate::runtime_state(py)
                .gc_last_failure
                .store(0, AtomicOrdering::Release);
            completed_collection(py, generation, started, collected, scanned, survivors)
        })();
        let completed = outcome.status == GcCollectStatus::Completed;
        let found_unreachable = !scratch.first_unreachable.is_empty();
        let ended_before_release = if completed {
            arm_retirement_watch(py, &scratch)
        } else {
            0
        };
        scratch.release_candidate_pins(py);
        if completed {
            outcome.retired =
                ended_before_release + disarm_retirement_watch(py) + retired_native_count(&scratch);
            if gc_trace_enabled() {
                eprintln!(
                    "molt gc: completed collected={} retired={}",
                    outcome.collected, outcome.retired
                );
            }
        }
        let stop_callbacks_ran =
            invoke_gc_callbacks(py, &mut scratch, b"stop", generation, &outcome.collection)
                .unwrap_or(true);
        // A gc callback is Python code that may change any owner.
        outcome.quiescent =
            completed && !found_unreachable && !start_callbacks_ran && !stop_callbacks_ran;
        outcome
    }
}

/// Full explicit/shutdown collection (the default `gc.collect()` generation).
pub(crate) unsafe fn collect_cycles(py: &PyToken<'_>) -> CollectStats {
    unsafe { collect_generation(py, OLDEST_GENERATION) }
}

/// Consume an allocation-scheduled collection at a generated runtime safepoint.
/// A recursive finalizer poll re-arms the request for the next outer safepoint;
/// resource failure likewise preserves pressure rather than silently disabling
/// automatic GC.
#[inline]
pub(crate) unsafe fn collect_pending(py: &PyToken<'_>, state: &GcRuntimeState) -> CollectStats {
    let Some(generation) = state.take_scheduled_generation() else {
        return CollectStats::completed(GenerationStats::default(), 0);
    };
    unsafe { collect_scheduled_generation(py, state, generation) }
}

#[cold]
#[inline(never)]
unsafe fn collect_scheduled_generation(
    py: &PyToken<'_>,
    state: &GcRuntimeState,
    generation: u8,
) -> CollectStats {
    let outcome = molt_cpython_abi::api::errors::with_preserved_error(|| unsafe {
        let outcome = collect_generation(py, generation);
        if matches!(outcome.status, GcCollectStatus::CallbackError(_)) {
            molt_cpython_abi::api::errors::PyErr_WriteUnraisable(std::ptr::null_mut());
        }
        outcome
    });
    if matches!(
        outcome.status,
        GcCollectStatus::ReentrantNoop
            | GcCollectStatus::ResourceError(_)
            | GcCollectStatus::CallbackError(_)
    ) {
        state.rearm_pending();
    }
    outcome
}

/// Run an object's `__del__` exactly once during cyclic finalization, WITHOUT the
/// acyclic path's inc/dec-self + `prev>1` resurrection verdict (which is wrong in a
/// cycle, where every member has rc≥1 from its peers — `prev>1` would always be
/// true). Resurrection in the cycle path is detected by the re-run of
/// `deduce_unreachable`, not here. Shares the underlying `__del__`-invocation
/// machinery with the acyclic path via `maybe_run_object_finalizer_for_cycle`.
///
/// # Safety
/// GIL held; `ptr` is a live unreachable object.
unsafe fn run_finalizer_once(py: &PyToken<'_>, ptr: *mut u8) {
    unsafe {
        let header = header_from_obj_ptr(ptr);
        if !object_has_finalizer(py, ptr) {
            return;
        }
        if (*header).has_flag(HEADER_FLAG_FINALIZER_RAN) {
            return;
        }
        crate::object::maybe_run_object_finalizer_for_cycle(py, ptr);
    }
}

unsafe fn run_node_finalizer_once(py: &PyToken<'_>, node: GcNode) {
    match node {
        GcNode::Runtime(ptr) => unsafe { run_finalizer_once(py, ptr.0) },
        GcNode::Native(address) => {
            match unsafe { molt_cpython_abi::native_gc_node_finalize(address) } {
                0 | 1 => {}
                -1 => std::process::abort(),
                _ => std::process::abort(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::builders::{alloc_dict_with_pairs, alloc_list, alloc_tuple};
    use crate::object::dec_ref_bits;
    use crate::object::{
        TYPE_ID_DICT, TYPE_ID_EXCEPTION, TYPE_ID_LIST, TYPE_ID_OBJECT, TYPE_ID_SET, TYPE_ID_TUPLE,
    };
    use crate::{DEALLOC_COUNT, dict_set_in_place, exception_pending, obj_from_bits};
    use molt_cpython_abi::abi_types::{PyLong_Type, PyObject};
    use std::sync::atomic::Ordering;

    #[test]
    #[cfg(not(feature = "free-threaded"))]
    fn empty_cell_hides_only_the_missing_marker_from_public_traversal() {
        use crate::object::builders::{
            CanonicalSpecialSingleton, canonical_special_singleton_bits,
        };
        use crate::object::cells::{alloc_cell, cell_replace_value};
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;

        let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            let singleton = |kind| canonical_special_singleton_bits(py, kind);
            let missing = singleton(CanonicalSpecialSingleton::Missing);
            let cell = alloc_cell(py, missing);
            let ordinary = super::super::alloc_object(
                py,
                std::mem::size_of::<super::super::MoltHeader>(),
                TYPE_ID_OBJECT,
            );
            assert!(!cell.is_null() && !ordinary.is_null());
            let cell_bits = MoltObject::from_ptr(cell).bits();
            let ordinary_bits = MoltObject::from_ptr(ordinary).bits();
            let args = alloc_tuple(py, &[cell_bits]);
            assert!(!args.is_null());
            unsafe {
                for (bits, visible) in [(missing, false), (ordinary_bits, true)] {
                    let alias = GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits);
                    let edge = NativeGcEdge::NativePointer(std::ptr::NonNull::new(alias).unwrap());
                    assert_eq!(public_gc_edge_is_visible(edge), visible);
                }
                for value in [
                    missing,
                    ordinary_bits,
                    MoltObject::none().bits(),
                    singleton(CanonicalSpecialSingleton::Ellipsis),
                    singleton(CanonicalSpecialSingleton::NotImplemented),
                    missing,
                ] {
                    cell_replace_value(py, cell, value);
                    let mut physical = Vec::new();
                    super::super::heap_lifecycle::visit_payload_owned_values(
                        py,
                        cell,
                        &mut |bits| physical.push(bits),
                    );
                    assert_eq!(physical, [value]);
                    let referents = get_referents(py, args).unwrap();
                    super::super::seq_access::with_borrowed(referents, |values| {
                        if value == missing {
                            assert!(values.is_empty());
                        } else {
                            assert_eq!(values, &[value]);
                        }
                    });
                    dec_ref_bits(py, MoltObject::from_ptr(referents).bits());
                }
            }
            dec_ref_bits(py, MoltObject::from_ptr(args).bits());
            dec_ref_bits(py, cell_bits);
            dec_ref_bits(py, ordinary_bits);
            assert!(!exception_pending(py));
        });
    }

    #[test]
    #[cfg(not(feature = "free-threaded"))]
    fn internal_dict_privacy_survives_tracking_and_retained_iterator_lifetimes() {
        let transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            for minor in [12, 13, 14] {
                transaction.with_target_python_minor(py, minor, || unsafe {
                    let hidden = super::super::builders::alloc_internal_dict(py);
                    let ordinary = alloc_dict_with_pairs(py, &[]);
                    assert!(!hidden.is_null() && !ordinary.is_null());
                    let hidden_bits = MoltObject::from_ptr(hidden).bits();
                    let ordinary_bits = MoltObject::from_ptr(ordinary).bits();
                    // No platform slot has ever owned this object: privacy must
                    // already hold before a caller publishes its private root.
                    let objects = get_objects(py, None).unwrap();
                    super::super::seq_access::with_borrowed(objects, |values| {
                        assert!(!values.contains(&hidden_bits));
                        assert_eq!(values.contains(&ordinary_bits), minor >= 14);
                    });
                    dec_ref_bits(py, MoltObject::from_ptr(objects).bits());

                    let child = alloc_list(py, &[]);
                    let child_bits = MoltObject::from_ptr(child).bits();
                    let key = MoltObject::from_int(13).bits();
                    assert!(dict_set_in_place(py, hidden, key, child_bits));
                    assert!(dict_set_in_place(py, ordinary, key, child_bits));
                    assert!(gc_is_tracked(hidden) && gc_is_tracked(ordinary));
                    let objects = get_objects(py, None).unwrap();
                    super::super::seq_access::with_borrowed(objects, |values| {
                        assert!(!values.contains(&hidden_bits));
                        assert!(values.contains(&ordinary_bits));
                    });
                    dec_ref_bits(py, MoltObject::from_ptr(objects).bits());
                    let targets = alloc_tuple(py, &[child_bits]);
                    let referrers = get_referrers(py, targets).unwrap();
                    super::super::seq_access::with_borrowed(referrers, |values| {
                        assert!(!values.contains(&hidden_bits));
                        assert!(values.contains(&ordinary_bits));
                    });
                    dec_ref_bits(py, MoltObject::from_ptr(referrers).bits());
                    dec_ref_bits(py, MoltObject::from_ptr(targets).bits());

                    let view = crate::molt_dict_items_attached_body(py, hidden_bits);
                    let iterator = crate::molt_iter_attached_body(py, view);
                    assert!(!exception_pending(py));
                    // Drop the root just as the platform's terminal swap does.
                    // The view/iterator now supply all remaining root ownership.
                    dec_ref_bits(py, hidden_bits);
                    for (source, expected_visible) in
                        [(iterator, Some(view)), (view, None), (hidden_bits, None)]
                    {
                        let args = alloc_tuple(py, &[source]);
                        let referents = get_referents(py, args).unwrap();
                        super::super::seq_access::with_borrowed(referents, |values| {
                            assert!(!values.contains(&hidden_bits));
                            if let Some(expected) = expected_visible {
                                assert!(values.contains(&expected));
                            }
                            if source == hidden_bits {
                                assert!(values.is_empty(), "private sources expose no children");
                            }
                        });
                        dec_ref_bits(py, MoltObject::from_ptr(referents).bits());
                        dec_ref_bits(py, MoltObject::from_ptr(args).bits());
                    }
                    let mut physical = Vec::new();
                    assert_eq!(
                        super::super::heap_lifecycle::visit_owned_gc_edges(
                            py,
                            obj_from_bits(view).as_ptr().unwrap(),
                            &mut |edge| {
                                if let NativeGcEdge::ManagedHandle(bits) = edge {
                                    physical.push(bits);
                                }
                            },
                        ),
                        0
                    );
                    assert!(
                        physical.contains(&hidden_bits),
                        "collector keeps the ownership edge"
                    );
                    let args = alloc_tuple(py, &[ordinary_bits]);
                    let referents = get_referents(py, args).unwrap();
                    super::super::seq_access::with_borrowed(referents, |values| {
                        assert!(values.contains(&key) && values.contains(&child_bits));
                    });
                    dec_ref_bits(py, MoltObject::from_ptr(referents).bits());
                    dec_ref_bits(py, MoltObject::from_ptr(args).bits());
                    dec_ref_bits(py, iterator);
                    dec_ref_bits(py, view);
                    dec_ref_bits(py, ordinary_bits);
                    dec_ref_bits(py, child_bits);
                    assert!(!exception_pending(py));
                });
            }
        });
    }

    /// Teardown skips a collection only after a quiescent one (HF-747), so a
    /// collection that finds garbage must never report quiescent, and one
    /// over an unchanged graph must.
    #[test]
    #[cfg(not(feature = "free-threaded"))]
    fn collection_is_quiescent_only_when_nothing_was_unreachable() {
        let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            let settled = unsafe { collect_cycles(py) };
            assert_eq!(settled.status, GcCollectStatus::Completed);
            assert!(settled.quiescent);
            let list = alloc_list(py, &[]);
            let bits = MoltObject::from_ptr(list).bits();
            assert!(crate::object::ops_list::list_append(
                py,
                bits,
                bits,
                std::ptr::null_mut()
            ));
            dec_ref_bits(py, bits);
            let found = unsafe { collect_cycles(py) };
            assert_eq!(found.status, GcCollectStatus::Completed);
            assert_eq!(found.retired, 1);
            assert!(!found.quiescent);
            let again = unsafe { collect_cycles(py) };
            assert_eq!(again.retired, 0);
            assert!(again.quiescent);
        });
    }

    #[test]
    #[cfg(not(feature = "free-threaded"))]
    fn internal_dict_cycles_remain_collectible_without_saveall_publication() {
        let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            let state = &crate::runtime_state(py).gc;
            let garbage = state.garbage_bits(py);
            for public_peer in [false, true] {
                let hidden = super::super::builders::alloc_internal_dict(py);
                let hidden_bits = MoltObject::from_ptr(hidden).bits();
                let peer = public_peer.then(|| alloc_list(py, &[hidden_bits]));
                let child = peer.map_or(hidden_bits, |ptr| MoltObject::from_ptr(ptr).bits());
                assert!(unsafe {
                    dict_set_in_place(py, hidden, MoltObject::from_int(1).bits(), child)
                });
                if public_peer {
                    dec_ref_bits(py, child);
                }
                dec_ref_bits(py, hidden_bits);
                state.set_debug_flags(DEBUG_SAVEALL);
                let saved = unsafe { collect_cycles(py) };
                assert_eq!(saved.status, GcCollectStatus::Completed);
                assert_eq!(saved.retired, 0);
                assert!(unsafe { gc_is_tracked(hidden) });
                unsafe {
                    super::super::seq_access::with_borrowed(
                        obj_from_bits(garbage).as_ptr().unwrap(),
                        |values| {
                            assert!(!values.contains(&hidden_bits));
                            if public_peer {
                                assert!(values.contains(&child));
                            }
                        },
                    );
                }
                state.set_debug_flags(0);
                crate::molt_list_clear_attached_body(py, garbage);
                let reclaimed = unsafe { collect_cycles(py) };
                assert_eq!(reclaimed.status, GcCollectStatus::Completed);
                assert_eq!(reclaimed.retired, if public_peer { 2 } else { 1 });
                assert!(!gc_membership_names(py, hidden));
            }
            dec_ref_bits(py, garbage);
        });
    }

    #[test]
    fn native_nodes_share_registry_order_and_retain_lifecycle_metadata() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let mut first_object = PyObject::new(1, &raw mut PyLong_Type);
            let mut second_object = PyObject::new(1, &raw mut PyLong_Type);
            let first = std::ptr::from_mut(&mut first_object).expose_provenance();
            let second = std::ptr::from_mut(&mut second_object).expose_provenance();
            assert!(native_gc_allocate(_py, first));
            assert!(native_gc_allocate(_py, first), "admission is idempotent");
            assert!(native_gc_allocate(_py, second));
            assert!(!native_gc_is_tracked(first));
            assert!(unsafe { native_gc_track(first) });
            assert!(unsafe { native_gc_track(second) });

            let mut candidates = Vec::new();
            assert!(snapshot_members(_py, &mut candidates, MemberSelection::All));
            let native = candidates
                .iter()
                .filter_map(|candidate| match candidate.node {
                    GcNode::Native(address) if address == first || address == second => {
                        Some(address)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(native, [first, second]);
            let original_unreachable = candidates.iter().enumerate().filter_map(|(index, candidate)| {
                matches!(candidate.node, GcNode::Native(address) if address == first || address == second).then_some(index)
            }).collect();
            let original = GcScratch {
                candidates,
                first_unreachable: original_unreachable,
                ..Default::default()
            };
            assert_eq!(retired_native_count(&original), 0);

            assert_eq!(native_gc_claim_finalizer(first), 1);
            assert_eq!(native_gc_claim_finalizer(first), 0);
            native_gc_untrack(first);
            assert!(!native_gc_is_tracked(first));
            assert!(native_gc_is_finalized(first));
            assert!(unsafe { native_gc_track(first) });
            assert!(native_gc_is_finalized(first));

            native_gc_untrack(first);
            first_object
                .refcount
                .set(molt_cpython_abi::abi_types::IMMORTAL_REFCNT);
            assert!(unsafe { native_gc_track(first) });
            assert_eq!(
                first_object.refcount.get(),
                molt_cpython_abi::abi_types::IMMORTAL_REFCNT,
                "tracking cannot change the native object's lifetime"
            );
            assert!(
                !native_gc_is_tracked(first),
                "native immortality remains untracked"
            );
            assert!(native_gc_is_finalized(first));
            native_gc_untrack(second);
            native_gc_deallocate(_py, first);
            native_gc_deallocate(_py, second);
            assert!(!native_gc_is_enrolled(first));
            assert!(!native_gc_is_enrolled(second));
            unsafe {
                (*std::ptr::with_exposed_provenance_mut::<PyObject>(first))
                    .refcount
                    .set(1);
            }
            assert!(native_gc_allocate(_py, first));
            assert!(unsafe { native_gc_track(first) });
            assert_eq!(
                retired_native_count(&original),
                2,
                "reusing an address does not resurrect its original allocation generation"
            );
            native_gc_deallocate(_py, first);
        });
    }

    #[test]
    fn embedded_teardown_fails_closed_on_live_native_identity() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let address = 0x3030usize;
            assert!(native_gc_allocate(_py, address));
            let state = crate::runtime_state(_py);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                gc_reset_membership(_py, state)
            }));
            assert!(result.is_err());
            native_gc_deallocate(_py, address);
        });
    }

    #[test]
    fn foreign_dynamic_projection_tracks_only_enrolled_native_identity() {
        use molt_cpython_abi::api::refcount::OwnedPyObject;

        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        crate::cpython_abi_hooks::register_cpython_hooks();
        crate::with_gil_entry_nopanic!(_py, {
            let state = &crate::runtime_state(_py).gc;
            state.set_enabled(false);
            let allocation_count = state.counts()[0];
            let atomic_owner = unsafe {
                OwnedPyObject::from_owned(molt_cpython_abi::api::memory::_PyObject_New(
                    &raw mut PyLong_Type,
                ))
            };
            let atomic_pointer = atomic_owner.as_ptr();
            assert!(!atomic_pointer.is_null());
            let atomic_bits = unsafe {
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.molt_value_for_pyobj(atomic_pointer)
            }
            .expect("atomic foreign wrapper");
            let atomic = crate::obj_from_bits(atomic_bits)
                .as_ptr()
                .expect("foreign wrapper");
            assert!(!unsafe { gc_is_tracked(atomic) });
            assert_eq!(state.counts()[0], allocation_count);
            dec_ref_bits(_py, atomic_bits);
            assert_eq!(unsafe { (*atomic_pointer).refcount.get() }, 1);
            assert_eq!(state.counts()[0], allocation_count);
            drop(atomic_owner);

            // Cleanup collections also run during assertion unwinds. Use real
            // native storage so an enrolled identity never outlives a stack
            // header or exposes a list payload that was not allocated.
            let gc_owner = unsafe {
                OwnedPyObject::from_owned(molt_cpython_abi::api::memory::_PyObject_GC_New(
                    &raw mut molt_cpython_abi::abi_types::PyExc_RuntimeError,
                ))
            };
            let gc_pointer = gc_owner.as_ptr();
            assert!(!gc_pointer.is_null());
            let gc_address = gc_pointer.expose_provenance();
            assert!(native_gc_is_enrolled(gc_address));
            let enrolled_bits =
                unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.molt_value_for_pyobj(gc_pointer) }
                    .expect("enrolled foreign wrapper");
            let enrolled = crate::obj_from_bits(enrolled_bits)
                .as_ptr()
                .expect("enrolled foreign wrapper");
            assert!(unsafe { gc_is_tracked(enrolled) });
            assert_eq!(state.counts()[0], allocation_count + 2);
            let bridge = &molt_cpython_abi::bridge::GLOBAL_BRIDGE;
            assert!(bridge.managed_handle_for_pyobj(gc_pointer).is_none());
            assert_eq!(
                unsafe { bridge.handle_to_borrowed_pyobj(enrolled_bits) },
                gc_pointer
            );
            assert!(unsafe { native_gc_track(gc_address) });
            unsafe { molt_cpython_abi::api::memory::PyObject_GC_UnTrack(gc_pointer.cast()) };
            assert!(!native_gc_is_tracked(gc_address));
            assert!(
                unsafe { gc_is_tracked(enrolled) },
                "native untracking preserves wrapper membership"
            );
            assert_eq!(state.counts()[0], allocation_count + 2);
            // Exercise the collector's real clear-before-final-pin-release path.
            // The native allocation still has its external C owner, but the
            // wrapper no longer has the payload that admitted it to membership.
            assert_eq!(
                unsafe { super::super::heap_lifecycle::try_clear_cycle_edges(_py, enrolled) },
                0
            );
            assert_eq!(
                unsafe { super::super::foreign::foreign_ptr_from_obj(enrolled) },
                0
            );
            assert!(unsafe { gc_is_tracked(enrolled) });
            assert_eq!(unsafe { (*gc_pointer).refcount.get() }, 1);
            assert_eq!(state.counts()[0], allocation_count + 2);
            dec_ref_bits(_py, enrolled_bits);
            assert!(!unsafe { gc_is_tracked(enrolled) });
            assert_eq!(unsafe { (*gc_pointer).refcount.get() }, 1);
            assert_eq!(state.counts()[0], allocation_count + 1);
            drop(gc_owner);
            assert!(!native_gc_is_enrolled(gc_address));
            assert_eq!(state.counts()[0], allocation_count);
        });
    }

    #[test]
    fn allocation_accounting_survives_membership_demotion_and_explicit_untracking() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            let state = &crate::runtime_state(py).gc;
            state.set_enabled(false);
            let allocation_count = state.counts()[0];
            let dictionary = alloc_dict_with_pairs(py, &[]);
            let tuple = alloc_tuple(py, &[MoltObject::from_int(7).bits()]);
            let list = alloc_list(py, &[]);
            assert!(!dictionary.is_null() && !tuple.is_null() && !list.is_null());
            assert_eq!(state.counts()[0], allocation_count + 3);
            unsafe {
                gc_untrack(
                    py,
                    dictionary,
                    TYPE_ID_DICT,
                    GcUntrackReason::DynamicProjection,
                );
                gc_untrack(py, tuple, TYPE_ID_TUPLE, GcUntrackReason::DynamicProjection);
                assert!(!gc_is_tracked(dictionary));
                assert!(!gc_is_tracked(tuple));
                for _ in 0..2 {
                    gc_untrack(py, list, TYPE_ID_LIST, GcUntrackReason::ExplicitControl);
                    assert!(!gc_is_tracked(list));
                    assert_eq!(state.counts()[0], allocation_count + 3);
                    assert!(gc_track_existing(py, list));
                    assert!(gc_is_tracked(list));
                    assert_eq!(state.counts()[0], allocation_count + 3);
                }
                gc_untrack(py, list, TYPE_ID_LIST, GcUntrackReason::ExplicitControl);
            }
            for (index, ptr) in [dictionary, tuple, list].into_iter().enumerate() {
                dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
                assert!(!unsafe { gc_is_tracked(ptr) });
                assert_eq!(state.counts()[0], allocation_count + 2 - index as i64);
            }
        });
    }

    #[test]
    #[cfg(not(feature = "free-threaded"))]
    fn promoted_scalar_lists_share_gc_lifetime_through_cycle_retirement() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            let state = &crate::runtime_state(py).gc;
            state.set_enabled(false);
            for family in ["int", "bool", "wide_int"] {
                let allocation_count = state.counts()[0];
                let ptr = match family {
                    "int" => crate::object::builders::alloc_list_int_from_raw_slice(py, &[]),
                    "bool" => crate::object::builders::alloc_list_bool_from_raw_slice(py, &[]),
                    // The raw constructor calls integer promotion directly when
                    // its first heap-sized value outgrows the scalar prefix.
                    "wide_int" => {
                        crate::object::builders::alloc_list_int_from_raw_slice(py, &[1, i64::MAX])
                    }
                    _ => unreachable!(),
                }
                .expect("scalar list allocation");
                let bits = MoltObject::from_ptr(ptr).bits();
                let already_promoted = family == "wide_int";
                assert_eq!(unsafe { gc_is_tracked(ptr) }, already_promoted, "{family}");
                assert_eq!(
                    state.counts()[0],
                    allocation_count + i64::from(already_promoted),
                    "{family}",
                );
                crate::molt_list_append_attached_body(py, bits, bits);
                assert!(!exception_pending(py));
                assert_eq!(unsafe { object_type_id(ptr) }, TYPE_ID_LIST);
                assert!(unsafe { gc_is_tracked(ptr) }, "{family}");
                assert_eq!(state.counts()[0], allocation_count + 1, "{family}");
                dec_ref_bits(py, bits);
                let outcome = unsafe { collect_cycles(py) };
                assert_eq!(outcome.status, GcCollectStatus::Completed, "{family}");
                // This opaque lookup also proves the collector did not leave
                // the terminal object's old address in membership storage.
                assert!(!gc_membership_names(py, ptr), "{family}");
            }
        });
    }

    #[test]
    #[ignore = "release cyclic-GC workspace allocation/time probe"]
    fn repeated_reachable_collection_workspace_bench() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            const OBJECTS: usize = 4_096;
            const ROUNDS: usize = 101;
            let state = &crate::runtime_state(_py).gc;
            state.set_enabled(false);
            let _ = unsafe { collect_cycles(_py) };
            let roots = (0..OBJECTS)
                .map(|_| {
                    let ptr = alloc_list(_py, &[]);
                    assert!(!ptr.is_null());
                    MoltObject::from_ptr(ptr).bits()
                })
                .collect::<Vec<_>>();

            // Warm all lazy runtime and collector state outside the sample.
            assert_eq!(unsafe { collect_cycles(_py) }.collected, 0);
            let mut samples = Vec::with_capacity(ROUNDS);
            for _ in 0..ROUNDS {
                let started = std::time::Instant::now();
                assert_eq!(unsafe { collect_cycles(_py) }.collected, 0);
                samples.push(started.elapsed().as_nanos() as u64);
            }
            samples.sort_unstable();

            println!(
                "{{\"objects\":{OBJECTS},\"rounds\":{ROUNDS},\"median_ns\":{},\"p95_ns\":{}}}",
                samples[ROUNDS / 2],
                samples[ROUNDS * 95 / 100],
            );
            for bits in roots {
                dec_ref_bits(_py, bits);
            }
        });
    }

    #[cfg(feature = "l7-attestation-probe")]
    #[test]
    #[ignore = "cycle-capable allocation/deallocation membership hot-path probe"]
    fn cycle_capable_membership_hot_path_bench() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            const OBJECTS: usize = 4_096;
            const ROUNDS: usize = 31;
            let state = &crate::runtime_state(_py).gc;
            state.set_enabled(false);
            let _ = unsafe { collect_cycles(_py) };
            let mut roots = Vec::with_capacity(OBJECTS);

            // Warm allocator, membership lists, and Vec capacity outside the sample.
            for _ in 0..OBJECTS {
                let ptr = alloc_list(_py, &[]);
                assert!(!ptr.is_null());
                roots.push(MoltObject::from_ptr(ptr).bits());
            }
            for bits in roots.drain(..) {
                dec_ref_bits(_py, bits);
            }

            let mut alloc_ns = Vec::with_capacity(ROUNDS);
            let mut dealloc_ns = Vec::with_capacity(ROUNDS);
            let mut round_ns = Vec::with_capacity(ROUNDS);
            crate::attestation_probe::reset();
            crate::attestation_probe::set_tracking(true);
            let members_before = state.with_membership(_py, |membership| membership.len());
            for _ in 0..ROUNDS {
                let round_started = std::time::Instant::now();
                let alloc_started = std::time::Instant::now();
                for _ in 0..OBJECTS {
                    let ptr = alloc_list(_py, &[]);
                    assert!(!ptr.is_null());
                    roots.push(MoltObject::from_ptr(ptr).bits());
                }
                alloc_ns.push(alloc_started.elapsed().as_nanos() as u64);
                let dealloc_started = std::time::Instant::now();
                for bits in roots.drain(..) {
                    dec_ref_bits(_py, bits);
                }
                dealloc_ns.push(dealloc_started.elapsed().as_nanos() as u64);
                round_ns.push(round_started.elapsed().as_nanos() as u64);
            }
            crate::attestation_probe::set_tracking(false);
            let observed = crate::attestation_probe::snapshot();
            let members_after = state.with_membership(_py, |membership| membership.len());
            alloc_ns.sort_unstable();
            dealloc_ns.sort_unstable();
            round_ns.sort_unstable();
            println!(
                "{{\"objects\":{OBJECTS},\"rounds\":{ROUNDS},\"allocations\":{},\"allocated_bytes\":{},\"peak_live_bytes\":{},\"alloc_median_ns\":{},\"alloc_p95_ns\":{},\"dealloc_median_ns\":{},\"dealloc_p95_ns\":{},\"round_median_ns\":{},\"round_p95_ns\":{}}}",
                observed.allocations,
                observed.allocated_bytes,
                observed.peak_live_bytes,
                alloc_ns[ROUNDS / 2],
                alloc_ns[ROUNDS * 95 / 100],
                dealloc_ns[ROUNDS / 2],
                dealloc_ns[ROUNDS * 95 / 100],
                round_ns[ROUNDS / 2],
                round_ns[ROUNDS * 95 / 100],
            );
            assert_eq!(members_after, members_before, "every tracked list retired");
        });
    }

    #[cfg(feature = "l7-attestation-probe")]
    #[test]
    fn repeated_reachable_collection_workspace_allocations() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let state = &crate::runtime_state(_py).gc;
            state.set_enabled(false);
            let _ = unsafe { collect_cycles(_py) };
            let roots = (0..256)
                .map(|_| {
                    let ptr = alloc_list(_py, &[]);
                    assert!(!ptr.is_null());
                    MoltObject::from_ptr(ptr).bits()
                })
                .collect::<Vec<_>>();
            assert_eq!(unsafe { collect_cycles(_py) }.collected, 0);

            crate::attestation_probe::reset();
            crate::attestation_probe::set_tracking(true);
            for _ in 0..100 {
                assert_eq!(unsafe { collect_cycles(_py) }.collected, 0);
            }
            crate::attestation_probe::set_tracking(false);
            let observed = crate::attestation_probe::snapshot();
            println!("{observed:?}");
            assert_eq!(observed.allocations, 0, "{observed:?}");
            assert_eq!(observed.allocated_bytes, 0, "{observed:?}");
            assert_eq!(observed.peak_live_bytes, 0, "{observed:?}");

            for bits in roots {
                dec_ref_bits(_py, bits);
            }
        });
    }

    #[test]
    fn generation_control_matches_cpython_threshold_and_count_semantics() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let state = GcRuntimeState::new(std::sync::Arc::new(
                crate::state::pending_work::PendingWork::new(),
            ));
            assert!(state.enabled());
            // `gc.get_threshold()` of each managed CPython interpreter.
            // `gc.get_stats()` keys: `candidates` and `duration` from 3.15.
            // Trashcan nesting: `_PyTrash_UNWIND_LEVEL` on 3.12 only.
            let target = |minor| PythonVersionInfo {
                minor,
                ..DEFAULT_TARGET_PYTHON_VERSION
            };
            for (minor, thresholds, tracks_empty_dicts, reports_cost, trashcan) in [
                (12, [700, 10, 10], false, false, true),
                (13, [2000, 10, 10], false, false, false),
                (14, [2000, 10, 10], true, false, false),
                (15, [2000, 10, 10], true, true, false),
            ] {
                state.adopt_target(target(minor));
                assert_eq!(state.thresholds(), thresholds, "3.{minor}");
                assert_eq!(state.tracks_empty_dicts(), tracks_empty_dicts, "3.{minor}");
                assert_eq!(state.reports_collection_cost(), reports_cost, "3.{minor}");
                assert_eq!(state.counts_trashcan_nesting(), trashcan, "3.{minor}");
            }
            // Thresholds a host chose before the target commit stay.
            state.set_thresholds([5, 6, 7]);
            state.adopt_target(target(12));
            assert_eq!(state.thresholds(), [5, 6, 7]);
            assert!(!state.tracks_empty_dicts());
            state.reset(target(15));
            assert_eq!(state.thresholds(), [2000, 10, 10]);
            assert!(state.tracks_empty_dicts());
            state.adopt_target(target(12));
            assert_eq!(state.thresholds(), [700, 10, 10]);
            assert_eq!(state.counts(), [0, 0, 0]);

            state.set_thresholds([2, 1, 1]);
            state.on_allocation();
            state.on_allocation();
            assert_eq!(state.take_scheduled_generation(), None);
            state.on_allocation();
            assert_eq!(state.take_scheduled_generation(), Some(0));
            state.begin_collection(0);
            let collection = GenerationStats {
                collections: 1,
                collected: 2,
                uncollectable: 0,
                candidates: 3,
                duration_ns: 40,
            };
            state.finish_collection(0, collection, 1);
            assert_eq!(state.counts(), [0, 1, 0]);
            assert_eq!(state.generation_stats()[0], collection);

            state.set_enabled(false);
            for _ in 0..8 {
                state.on_allocation();
            }
            assert_eq!(state.take_scheduled_generation(), None);
            state.set_enabled(true);
            assert_eq!(state.take_scheduled_generation(), Some(0));

            state.set_thresholds([0, 1, 1]);
            for _ in 0..8 {
                state.on_allocation();
            }
            assert_eq!(state.take_scheduled_generation(), None);
        });
    }

    #[test]
    fn young_collection_excludes_promoted_long_lived_objects() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let state = &crate::runtime_state(_py).gc;
            state.set_enabled(false);
            let _ = unsafe { collect_cycles(_py) };

            let long_lived = (0..512)
                .map(|_| {
                    let ptr = alloc_list(_py, &[]);
                    assert!(!ptr.is_null());
                    MoltObject::from_ptr(ptr).bits()
                })
                .collect::<Vec<_>>();
            let promotion = unsafe { collect_generation(_py, 0) };
            assert_eq!(promotion.status, GcCollectStatus::Completed);
            assert_eq!(promotion.candidates(), 512);
            assert_eq!(promotion.survivors, 512);

            let young = (0..16)
                .map(|_| {
                    let ptr = alloc_list(_py, &[]);
                    assert!(!ptr.is_null());
                    MoltObject::from_ptr(ptr).bits()
                })
                .collect::<Vec<_>>();
            let young_only = unsafe { collect_generation(_py, 0) };
            assert_eq!(young_only.status, GcCollectStatus::Completed);
            assert_eq!(young_only.candidates(), 16);
            assert_eq!(young_only.survivors, 16);
            assert_eq!(promotion.candidates() / young_only.candidates(), 32);

            for bits in young.into_iter().chain(long_lived) {
                dec_ref_bits(_py, bits);
            }
        });
    }

    #[test]
    fn automatic_collection_is_deferred_to_the_runtime_safepoint() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let state = &crate::runtime_state(_py).gc;
            state.set_enabled(false);
            let _ = unsafe { collect_cycles(_py) };
            state.set_thresholds([2, 10, 10]);
            state.set_enabled(true);
            assert_eq!(state.counts(), [0, 0, 0]);
            let collections_before = state.generation_stats()[0].collections;

            let roots = (0..3)
                .map(|_| {
                    let ptr = alloc_list(_py, &[]);
                    assert!(!ptr.is_null());
                    MoltObject::from_ptr(ptr).bits()
                })
                .collect::<Vec<_>>();
            assert_eq!(state.counts()[0], 3);
            assert_eq!(state.generation_stats()[0].collections, collections_before);

            let outcome = unsafe { collect_pending(_py, state) };
            assert_eq!(outcome.status, GcCollectStatus::Completed);
            assert_eq!(outcome.candidates(), 3);
            assert_eq!(outcome.survivors, 3);
            assert_eq!(state.counts(), [0, 1, 0]);
            assert_eq!(
                state.generation_stats()[0].collections,
                collections_before + 1
            );

            for bits in roots {
                dec_ref_bits(_py, bits);
            }
        });
    }

    #[test]
    #[ignore = "generational GC long-lived/young scan and tail-latency probe"]
    fn generational_scan_reduction_bench() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            const LONG_LIVED: usize = 4_096;
            const YOUNG: usize = 64;
            const ROUNDS: usize = 31;
            let state = &crate::runtime_state(_py).gc;
            state.set_enabled(false);
            let baseline = unsafe { collect_cycles(_py) }.candidates();
            let roots = (0..LONG_LIVED)
                .map(|_| {
                    let ptr = alloc_list(_py, &[]);
                    assert!(!ptr.is_null());
                    MoltObject::from_ptr(ptr).bits()
                })
                .collect::<Vec<_>>();
            let full_scan = unsafe { collect_cycles(_py) }.candidates();
            assert!(
                (baseline + LONG_LIVED).abs_diff(full_scan) <= baseline,
                "long-lived population did not enter the full-generation snapshot: baseline={baseline} full={full_scan}"
            );

            let mut young_ns = Vec::with_capacity(ROUNDS);
            for _ in 0..ROUNDS {
                let young = (0..YOUNG)
                    .map(|_| {
                        let ptr = alloc_list(_py, &[]);
                        assert!(!ptr.is_null());
                        MoltObject::from_ptr(ptr).bits()
                    })
                    .collect::<Vec<_>>();
                let started = Instant::now();
                let outcome = unsafe { collect_generation(_py, 0) };
                young_ns.push(started.elapsed().as_nanos() as u64);
                assert_eq!(outcome.candidates(), YOUNG);
                for bits in young {
                    dec_ref_bits(_py, bits);
                }
            }
            let mut full_ns = Vec::with_capacity(ROUNDS);
            for _ in 0..ROUNDS {
                let started = Instant::now();
                let outcome = unsafe { collect_cycles(_py) };
                full_ns.push(started.elapsed().as_nanos() as u64);
                assert_eq!(outcome.candidates(), full_scan);
            }
            young_ns.sort_unstable();
            full_ns.sort_unstable();
            println!(
                "{{\"long_lived\":{LONG_LIVED},\"young\":{YOUNG},\"rounds\":{ROUNDS},\"scan_reduction_x\":{},\"young_median_ns\":{},\"young_p95_ns\":{},\"full_median_ns\":{},\"full_p95_ns\":{}}}",
                full_scan / YOUNG,
                young_ns[ROUNDS / 2],
                young_ns[ROUNDS * 95 / 100],
                full_ns[ROUNDS / 2],
                full_ns[ROUNDS * 95 / 100],
            );
            for bits in roots {
                dec_ref_bits(_py, bits);
            }
        });
    }

    /// The native-node hash feeds two consumers: the SwissTable bucket (low
    /// bits) and its control tag (top seven bits). Aligned heap addresses have
    /// zero low bits, so a plain multiply leaves the bucket bits empty and an
    /// identity hash leaves both skewed; both fail these bounds.
    #[test]
    fn registry_address_hash_spreads_compact_arenas_across_every_consumer() {
        for stride in [16usize, 24, 32, 48, 4096] {
            let mut buckets = [0usize; 64];
            let mut tags = [0usize; 128];
            for index in 0..4096usize {
                let hash = address_word_hash((0x1_0000 + index * stride) as u64);
                buckets[(hash & 63) as usize] += 1;
                tags[(hash >> 57) as usize] += 1;
            }
            for (name, counts, low, high) in [
                ("bucket", &buckets[..], 32, 100),
                ("tag", &tags[..], 16, 64),
            ] {
                assert!(
                    counts.iter().all(|&count| (low..high).contains(&count)),
                    "stride {stride}: {name} distribution is skewed: {counts:?}"
                );
            }
        }
    }

    /// The native-node table hashes its key as exactly one address word.
    #[test]
    fn registry_keys_hash_as_their_address() {
        use std::hash::BuildHasher;
        let build = RegistryAddressHash::default();
        assert_eq!(
            build.hash_one(0x7f00_1230usize),
            address_word_hash(0x7f00_1230)
        );
    }

    #[test]
    fn may_form_cycle_is_green_for_leaf_types() {
        // GREEN: leaf/atomic types pay zero — never tracked.
        assert!(may_form_cycle(crate::object::TYPE_ID_STRING));
        assert!(!may_form_cycle(crate::object::TYPE_ID_BIGINT));
        assert!(!may_form_cycle(crate::object::TYPE_ID_FLOAT));
        // Tracked: the canonical cycle formers.
        assert!(may_form_cycle(TYPE_ID_OBJECT));
        assert!(may_form_cycle(TYPE_ID_DICT));
        assert!(may_form_cycle(TYPE_ID_LIST));
        assert!(may_form_cycle(TYPE_ID_TUPLE));
        assert!(may_form_cycle(TYPE_ID_SET));
        assert!(may_form_cycle(TYPE_ID_EXCEPTION));
    }

    #[cfg(feature = "free-threaded")]
    #[test]
    fn free_threaded_collection_rejects_known_cycle_before_mutation() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let left = alloc_list(_py, &[]);
            let right = alloc_list(_py, &[]);
            let left_bits = MoltObject::from_ptr(left).bits();
            let right_bits = MoltObject::from_ptr(right).bits();
            crate::molt_list_append_attached_body(_py, left_bits, right_bits);
            crate::molt_list_append_attached_body(_py, right_bits, left_bits);

            let left_before = unsafe { header_refcount(left) };
            let right_before = unsafe { header_refcount(right) };
            let outcome = unsafe { collect_cycles(_py) };
            assert_eq!(outcome.status, GcCollectStatus::UnsupportedConcurrency);
            assert_eq!(outcome.collected, 0);
            assert_eq!(unsafe { header_refcount(left) }, left_before);
            assert_eq!(unsafe { header_refcount(right) }, right_before);
            assert!(unsafe { gc_is_tracked(left) && gc_is_tracked(right) });
            assert!(matches!(
                get_objects(_py, None),
                Err(GcIntrospectionError::UnsupportedConcurrency)
            ));
            let args = alloc_tuple(_py, &[left_bits]);
            assert!(matches!(
                unsafe { get_referents(_py, args) },
                Err(GcIntrospectionError::UnsupportedConcurrency)
            ));
            assert!(matches!(
                unsafe { get_referrers(_py, args) },
                Err(GcIntrospectionError::UnsupportedConcurrency)
            ));
            assert_eq!(
                crate::runtime_state(_py)
                    .gc_last_failure
                    .load(AtomicOrdering::Acquire),
                3
            );

            // Retained stack roots make deterministic test cleanup safe even
            // though the feature deliberately refuses cyclic collection.
            unsafe { super::molt_clear(_py, left) };
            unsafe { super::molt_clear(_py, right) };
            dec_ref_bits(_py, MoltObject::from_ptr(args).bits());
            dec_ref_bits(_py, left_bits);
            dec_ref_bits(_py, right_bits);
        });
    }

    #[test]
    fn lifecycle_visit_is_side_effect_free_and_clear_is_idempotent() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let left = alloc_list(_py, &[]);
            let right = alloc_list(_py, &[]);
            let left_bits = MoltObject::from_ptr(left).bits();
            let right_bits = MoltObject::from_ptr(right).bits();
            let owner = alloc_list(_py, &[left_bits, right_bits]);
            assert!(!left.is_null() && !right.is_null() && !owner.is_null());

            let before = unsafe { (header_refcount(left), header_refcount(right)) };
            let mut visited = Vec::new();
            unsafe {
                super::molt_traverse(_py, owner, &mut |child| visited.push(child));
            }
            assert_eq!(visited, vec![left, right]);
            assert_eq!(
                unsafe { (header_refcount(left), header_refcount(right)) },
                before,
                "visit must not transiently INCREF/DECREF owned edges"
            );

            unsafe { super::molt_clear(_py, owner) };
            assert_eq!(unsafe { header_refcount(left) }, before.0 - 1);
            assert_eq!(unsafe { header_refcount(right) }, before.1 - 1);
            let after_first_clear = unsafe { (header_refcount(left), header_refcount(right)) };
            unsafe { super::molt_clear(_py, owner) };
            assert_eq!(
                unsafe { (header_refcount(left), header_refcount(right)) },
                after_first_clear,
                "a second clear must release no edge twice"
            );

            dec_ref_bits(_py, MoltObject::from_ptr(owner).bits());
            dec_ref_bits(_py, left_bits);
            dec_ref_bits(_py, right_bits);
        });
    }

    #[test]
    fn dynamic_dict_and_tuple_tracking_matches_cpython_timing() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            for minor in [12, 13, 14] {
                _guard.with_target_python_minor(_py, minor, || {
                    check_dynamic_container_tracking(_py, minor);
                });
            }
        });
    }

    fn check_dynamic_container_tracking(_py: &PyToken<'_>, minor: i64) {
        unsafe {
            let always_track_dicts = minor >= 14;
            let empty_dict = alloc_dict_with_pairs(_py, &[]);
            assert_eq!(gc_is_tracked(empty_dict), always_track_dicts);

            let direct_dict_bits = crate::molt_dict_new_attached_body(_py, 16);
            let direct_dict = obj_from_bits(direct_dict_bits)
                .as_ptr()
                .expect("direct dict allocation");
            assert_eq!(gc_is_tracked(direct_dict), always_track_dicts);

            let atomic_dict = alloc_dict_with_pairs(
                _py,
                &[
                    MoltObject::from_int(1).bits(),
                    MoltObject::from_int(2).bits(),
                ],
            );
            assert_eq!(gc_is_tracked(atomic_dict), always_track_dicts);

            let list = alloc_list(_py, &[]);
            let list_bits = MoltObject::from_ptr(list).bits();
            let container_dict =
                alloc_dict_with_pairs(_py, &[MoltObject::from_int(1).bits(), list_bits]);
            assert!(gc_is_tracked(container_dict));

            let key = MoltObject::from_int(1).bits();
            let atomic = MoltObject::from_int(2).bits();
            let duplicate = alloc_dict_with_pairs(_py, &[key, list_bits, key, atomic]);
            assert!(
                gc_is_tracked(duplicate),
                "construction preserves sticky tracking"
            );

            // The dictionary is allocated and tracked BEFORE its new tuple.
            // Candidate-order demotion would leave it tracked one GC too long.
            let tuple_dict = alloc_dict_with_pairs(_py, &[key, list_bits]);
            let late_tuple = alloc_tuple(_py, &[atomic]);
            assert!(dict_set_in_place(
                _py,
                tuple_dict,
                key,
                MoltObject::from_ptr(late_tuple).bits(),
            ));
            collect_cycles(_py);
            assert!(!gc_is_tracked(late_tuple));
            assert_eq!(
                gc_is_tracked(tuple_dict),
                always_track_dicts,
                "tuple and dictionary must demote in the same full collection"
            );

            for operation in 0..6 {
                let mapping = alloc_dict_with_pairs(_py, &[key, list_bits]);
                let bits = MoltObject::from_ptr(mapping).bits();
                match operation {
                    0 => assert!(dict_set_in_place(_py, mapping, key, atomic)),
                    1 => {
                        assert!(crate::object::ops::dict_del_in_place(_py, mapping, key).unwrap());
                    }
                    2 => {
                        let value = crate::object::ops_dict::molt_dict_pop_attached_body(
                            _py,
                            bits,
                            key,
                            MoltObject::none().bits(),
                            MoltObject::from_int(0).bits(),
                        );
                        assert_eq!(value, list_bits);
                        dec_ref_bits(_py, value);
                    }
                    3 => {
                        let pair =
                            crate::object::ops_dict::molt_dict_popitem_attached_body(_py, bits);
                        assert!(obj_from_bits(pair).as_ptr().is_some());
                        dec_ref_bits(_py, pair);
                    }
                    4 => crate::object::ops::dict_clear_in_place(_py, mapping),
                    5 => {
                        assert!(crate::object::ops_dict::dict_update_apply(
                            _py,
                            crate::DictUpdateTarget::Storage(bits),
                            MoltObject::from_ptr(atomic_dict).bits(),
                        ));
                    }
                    _ => unreachable!(),
                }
                assert!(!exception_pending(_py));
                assert!(gc_is_tracked(mapping), "3.{minor}, operation={operation}");
                for generation in [0, 1] {
                    collect_generation(_py, generation);
                    assert!(
                        gc_is_tracked(mapping),
                        "minor collection must not demote dicts"
                    );
                }
                collect_cycles(_py);
                assert_eq!(gc_is_tracked(mapping), always_track_dicts);
                dec_ref_bits(_py, bits);
            }

            let atomic_tuple = alloc_tuple(_py, &[MoltObject::from_int(1).bits()]);
            assert!(gc_is_tracked(atomic_tuple));
            let _ = collect_cycles(_py);
            assert!(!gc_is_tracked(atomic_tuple));

            let container_tuple = alloc_tuple(_py, &[list_bits]);
            assert!(gc_is_tracked(container_tuple));
            let _ = collect_cycles(_py);
            assert!(gc_is_tracked(container_tuple));

            // An untracked mutable child can acquire a back edge at any time.
            let child = alloc_dict_with_pairs(_py, &[]);
            let child_bits = MoltObject::from_ptr(child).bits();
            let parent = alloc_dict_with_pairs(_py, &[key, child_bits]);
            let parent_bits = MoltObject::from_ptr(parent).bits();
            collect_cycles(_py);
            assert!(gc_is_tracked(parent));
            assert!(dict_set_in_place(_py, child, key, parent_bits));
            dec_ref_bits(_py, child_bits);
            dec_ref_bits(_py, parent_bits);
            assert_eq!(
                collect_cycles(_py).collected,
                2,
                "late back edge must be collectible"
            );

            dec_ref_bits(_py, MoltObject::from_ptr(empty_dict).bits());
            dec_ref_bits(_py, direct_dict_bits);
            dec_ref_bits(_py, MoltObject::from_ptr(atomic_dict).bits());
            dec_ref_bits(_py, MoltObject::from_ptr(container_dict).bits());
            dec_ref_bits(_py, MoltObject::from_ptr(atomic_tuple).bits());
            dec_ref_bits(_py, MoltObject::from_ptr(container_tuple).bits());
            dec_ref_bits(_py, MoltObject::from_ptr(duplicate).bits());
            dec_ref_bits(_py, MoltObject::from_ptr(tuple_dict).bits());
            dec_ref_bits(_py, MoltObject::from_ptr(late_tuple).bits());
            dec_ref_bits(_py, list_bits);
        }
    }

    #[test]
    fn physical_gc_edges_preserve_native_targets_and_managed_multiplicity() {
        use molt_cpython_abi::abi_types::{PyBaseExceptionObject, PyExc_RuntimeError};
        use molt_cpython_abi::api::refcount::{Py_DECREF, Py_INCREF};

        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            let owner =
                crate::alloc_exception(py, crate::BuiltinExc::RuntimeError, "physical GC edge");
            assert!(!owner.is_null());
            let bits = MoltObject::from_ptr(owner).bits();
            crate::builtins::exceptions::exception_replace_field_bits(
                py,
                bits,
                crate::builtins::exceptions::ExceptionFieldSlot::Context,
                bits,
            )
            .expect("runtime self edge");
            let view =
                unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) };
            assert!(!view.is_null());
            let owner_node = GcNode::Runtime(PtrSlot(owner));
            let mut children = Vec::new();
            unsafe { traverse_node(py, owner_node, &mut |child| children.push(child)) };
            assert_eq!(
                children
                    .iter()
                    .filter(|&&child| child == owner_node)
                    .count(),
                2,
                "runtime context and its physical C owner are separate edges",
            );

            #[cfg(not(feature = "free-threaded"))]
            unsafe {
                let scalar_bits = MoltObject::from_int(37).bits();
                let scalar =
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE.owned_handle_to_pyobj(scalar_bits);
                assert!(!scalar.is_null());
                assert!(
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE
                        .managed_handle_for_pyobj(scalar)
                        .is_none()
                );
                (*view.cast::<PyBaseExceptionObject>()).notes = scalar;
                let args = alloc_tuple(py, &[bits]);
                let referents = get_referents(py, args).expect("physical scalar referents");
                assert!(super::super::seq_access::with_borrowed(
                    referents,
                    |values| { values.contains(&scalar_bits) }
                ));
                let targets = alloc_tuple(py, &[scalar_bits]);
                let referrers = get_referrers(py, targets).expect("physical scalar referrers");
                assert!(
                    super::super::seq_access::with_borrowed(referrers, |values| {
                        values.contains(&bits)
                    }),
                    "the physical C carrier must match the inline public target"
                );
                dec_ref_bits(py, MoltObject::from_ptr(referrers).bits());
                dec_ref_bits(py, MoltObject::from_ptr(targets).bits());
                dec_ref_bits(py, MoltObject::from_ptr(referents).bits());
                dec_ref_bits(py, MoltObject::from_ptr(args).bits());
                (*view.cast::<PyBaseExceptionObject>()).notes = std::ptr::null_mut();
                Py_DECREF(scalar);
            }

            // Use the real C allocation/lifetime authority. An assertion unwind
            // must not leave an enrolled address pointing into a dead Rust frame.
            let native_owner = unsafe {
                molt_cpython_abi::api::refcount::OwnedPyObject::from_owned(
                    molt_cpython_abi::api::memory::_PyObject_GC_New(&raw mut PyExc_RuntimeError),
                )
            };
            let native_ptr = native_owner.as_ptr();
            assert!(!native_ptr.is_null());
            let native = native_ptr.cast::<PyBaseExceptionObject>();
            let address = native_ptr.expose_provenance();
            assert!(native_gc_is_enrolled(address));
            let native_bits =
                unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.molt_value_for_pyobj(native_ptr) }
                    .expect("native custody wrapper");
            #[cfg(not(feature = "free-threaded"))]
            unsafe {
                assert!(native_gc_track(address));
                let scalar_bits = MoltObject::from_int(120037).bits();
                let scalar =
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE.owned_handle_to_pyobj(scalar_bits);
                assert!(!scalar.is_null());
                assert_eq!(
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE.managed_handle_for_pyobj(scalar),
                    Some(scalar_bits),
                    "noncached scalar C storage projects its canonical managed identity"
                );
                (*native).notes = scalar;
                let args = alloc_tuple(py, &[native_bits]);
                let referents =
                    get_referents(py, args).expect("native tp_traverse scalar referents");
                assert!(super::super::seq_access::with_borrowed(
                    referents,
                    |values| { values.contains(&scalar_bits) }
                ));
                let targets = alloc_tuple(py, &[scalar_bits]);
                let referrers =
                    get_referrers(py, targets).expect("native tp_traverse scalar referrers");
                assert!(
                    super::super::seq_access::with_borrowed(referrers, |values| {
                        values.contains(&native_bits)
                    }),
                    "native tp_traverse uses the same public target identity"
                );
                dec_ref_bits(py, MoltObject::from_ptr(referrers).bits());
                dec_ref_bits(py, MoltObject::from_ptr(targets).bits());
                dec_ref_bits(py, MoltObject::from_ptr(referents).bits());
                dec_ref_bits(py, MoltObject::from_ptr(args).bits());
                (*native).notes = std::ptr::null_mut();
                Py_DECREF(scalar);

                // The native tp_traverse callback can also yield a canonical
                // C alias for private runtime storage. Public projections must
                // omit it while the collector still follows the physical edge.
                let hidden = super::super::builders::alloc_internal_dict(py);
                let hidden_bits = MoltObject::from_ptr(hidden).bits();
                // Keep the fixture's runtime owner independently of the C
                // field's new reference; this crossing must not consume it.
                let hidden_view = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                    .borrowed_handle_to_new_pyobj(hidden_bits);
                assert!(!hidden_view.is_null());
                assert_eq!(
                    (*super::super::header_from_obj_ptr(hidden)).ref_count_snapshot(),
                    2,
                    "fixture root and C view retain distinct runtime owners"
                );
                (*native).notes = hidden_view;
                let args = alloc_tuple(py, &[native_bits]);
                let referents = get_referents(py, args).unwrap();
                assert!(!super::super::seq_access::with_borrowed(
                    referents,
                    |values| { values.contains(&hidden_bits) }
                ));
                let targets = alloc_tuple(py, &[hidden_bits]);
                let referrers = get_referrers(py, targets).unwrap();
                assert!(super::super::seq_access::with_borrowed(
                    referrers,
                    |values| values.is_empty()
                ));
                let mut physical_hidden = false;
                traverse_node(py, GcNode::Native(address), &mut |child| {
                    physical_hidden |= child == GcNode::Runtime(PtrSlot(hidden));
                });
                assert!(physical_hidden);
                dec_ref_bits(py, MoltObject::from_ptr(referrers).bits());
                dec_ref_bits(py, MoltObject::from_ptr(targets).bits());
                dec_ref_bits(py, MoltObject::from_ptr(referents).bits());
                dec_ref_bits(py, MoltObject::from_ptr(args).bits());
                (*native).notes = std::ptr::null_mut();
                Py_DECREF(hidden_view);
                assert_eq!(
                    (*hidden_view).refcount.get(),
                    1,
                    "only the runtime owner's borrowed-view bias remains"
                );
                assert_eq!(
                    (*super::super::header_from_obj_ptr(hidden)).ref_count_snapshot(),
                    2,
                    "the runtime root and stable view hold survive C-field retirement"
                );
                dec_ref_bits(py, hidden_bits);
            }
            let list = alloc_list(py, &[native_bits]);
            assert!(!list.is_null());
            let list_bits = MoltObject::from_ptr(list).bits();
            assert!(
                !unsafe {
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(list_bits)
                }
                .is_null()
            );
            assert_eq!(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.mirrored_c_refcount(address),
                1
            );
            assert_eq!(
                unsafe { (*native).ob_base.refcount.get() },
                3,
                "root, wrapper custody, clean list mirror"
            );
            assert_eq!(
                unsafe { effective_node_refcount(GcNode::Native(address)) },
                2
            );
            unsafe {
                let physical = view.cast::<PyBaseExceptionObject>();
                Py_INCREF(native_ptr);
                Py_INCREF(native_ptr);
                let old_context = std::mem::replace(&mut (*physical).context, native_ptr);
                (*physical).cause = native_ptr;
                Py_DECREF(old_context);
            }
            children.clear();
            unsafe { traverse_node(py, owner_node, &mut |child| children.push(child)) };
            assert_eq!(
                children
                    .iter()
                    .filter(|&&child| child == GcNode::Native(address))
                    .count(),
                2,
                "two C fields retain two native edges",
            );
            assert_eq!(
                children
                    .iter()
                    .filter(|&&child| child == owner_node)
                    .count(),
                1
            );
            let mut referents = Vec::new();
            unsafe { visit_api_referents(py, owner_node, &mut |child| referents.push(child)) };
            assert_eq!(
                referents
                    .iter()
                    .filter(|&&child| child == GcApiTarget::Node(GcNode::Native(address)))
                    .count(),
                2,
                "introspection uses the same physical native-edge authority",
            );
            assert_eq!(
                unsafe { (*native).ob_base.refcount.get() },
                5,
                "visits do not acquire references"
            );
            assert_eq!(
                unsafe { effective_node_refcount(GcNode::Native(address)) },
                4
            );
            unsafe { molt_clear(py, owner) };
            assert_eq!(
                unsafe { (*native).ob_base.refcount.get() },
                3,
                "clearing releases each physical edge once"
            );
            dec_ref_bits(py, bits);
            dec_ref_bits(py, list_bits);
            dec_ref_bits(py, native_bits);
            assert_eq!(unsafe { (*native).ob_base.refcount.get() }, 1);
            assert_eq!(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.mirrored_c_refcount(address),
                0
            );
            drop(native_owner);
            assert!(!native_gc_is_enrolled(address));
        });
    }

    unsafe extern "C" fn physical_module_noop(
        _self: *mut PyObject,
        _args: *mut PyObject,
    ) -> *mut PyObject {
        unsafe {
            molt_cpython_abi::api::object::Py_NewRef(&raw mut molt_cpython_abi::abi_types::Py_None)
        }
    }

    #[test]
    fn cfunction_self_module_cycle_retires_its_physical_view() {
        use molt_cpython_abi::abi_types::{METH_NOARGS, PyCFunctionObject, PyMethodDef};
        use molt_cpython_abi::api::{errors, object, refcount};
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;

        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        crate::cpython_abi_hooks::register_cpython_hooks();
        crate::with_gil_entry_nopanic!(py, {
            let mut method = PyMethodDef {
                ml_name: c"self_module_cycle".as_ptr(),
                ml_meth: Some(physical_module_noop),
                ml_flags: METH_NOARGS,
                ml_doc: std::ptr::null(),
            };
            let callable = unsafe {
                object::PyCFunction_NewEx(
                    &raw mut method,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            assert!(!callable.is_null());
            let bits = GLOBAL_BRIDGE
                .molt_handle_for_pyobj(callable)
                .unwrap()
                .bits();
            let runtime = crate::obj_from_bits(bits).as_ptr().unwrap();
            assert!(unsafe { gc_is_tracked(runtime) });
            assert_eq!(
                GLOBAL_BRIDGE.set_cfunction_module(bits, Some(bits)),
                Some(true)
            );
            assert_eq!(
                unsafe { (*callable.cast::<PyCFunctionObject>()).m_module },
                callable
            );
            unsafe { refcount::Py_DECREF(callable) };
            let result = unsafe { collect_cycles(py) };
            assert!(
                result.collected > 0,
                "the independent physical self edge is cycle garbage"
            );
            assert!(
                GLOBAL_BRIDGE.managed_handle_for_pyobj(callable).is_none(),
                "the view must actually retire, not just be reported as collected",
            );
            assert!(!crate::exception_pending(py));
            assert!(unsafe { errors::PyErr_Occurred() }.is_null());
        });
    }

    #[repr(C)]
    struct ModuleClearWitness {
        object: PyObject,
        callable_bits: u64,
        callable: *mut PyObject,
        receiver: *mut PyObject,
        releases: usize,
        saw_empty_module: bool,
        saw_receiver_mirror: bool,
    }

    unsafe extern "C" fn observe_module_clear(object: *mut PyObject) {
        use molt_cpython_abi::abi_types::{PyCFunctionObject, PyExc_ValueError};
        use molt_cpython_abi::api::errors;
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;

        // Ordinary tp_dealloc owns preservation of its incoming error. The
        // raw detached-edge sink does not promise collector-level suppression.
        errors::with_preserved_error(|| {
            let witness = unsafe { &mut *object.cast::<ModuleClearWitness>() };
            witness.releases += 1;
            // Reenter the bridge: publication must have released its lock before
            // this ordinary C decref invokes the module's finalizer.
            witness.saw_empty_module = GLOBAL_BRIDGE.cfunction_module(witness.callable_bits)
                == Some(Ok(MoltObject::none().bits()));
            witness.saw_receiver_mirror =
                unsafe {
                    (*witness.callable.cast::<PyCFunctionObject>()).m_self == witness.receiver
                } && GLOBAL_BRIDGE.mirrored_c_refcount(witness.receiver.addr()) > 0;
            unsafe {
                errors::PyErr_SetString(
                    (&raw mut PyExc_ValueError).cast(),
                    c"module finalizer".as_ptr(),
                )
            };
        });
    }

    #[test]
    fn cfunction_module_clear_defers_release_and_preserves_slot_mirrors() {
        use molt_cpython_abi::abi_types::{
            METH_NOARGS, PyCFunctionObject, PyMethodDef, PyTypeObject,
        };
        use molt_cpython_abi::api::{errors, object, refcount};
        use molt_cpython_abi::bridge::GLOBAL_BRIDGE;

        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        crate::cpython_abi_hooks::register_cpython_hooks();
        crate::with_gil_entry_nopanic!(py, {
            let receiver = alloc_list(py, &[]);
            assert!(!receiver.is_null());
            let receiver_bits = MoltObject::from_ptr(receiver).bits();
            let receiver_view = unsafe { GLOBAL_BRIDGE.handle_to_borrowed_pyobj(receiver_bits) };
            assert!(!receiver_view.is_null());
            let mut method = PyMethodDef {
                ml_name: c"module_clear_witness".as_ptr(),
                ml_meth: Some(physical_module_noop),
                ml_flags: METH_NOARGS,
                ml_doc: std::ptr::null(),
            };
            let callable = unsafe {
                object::PyCFunction_NewEx(&raw mut method, receiver_view, std::ptr::null_mut())
            };
            assert!(!callable.is_null());
            let bits = GLOBAL_BRIDGE
                .molt_handle_for_pyobj(callable)
                .unwrap()
                .bits();
            let runtime = crate::obj_from_bits(bits).as_ptr().unwrap();
            let mirrors = GLOBAL_BRIDGE.mirrored_c_refcount(receiver_view.addr());
            assert!(mirrors > 0);
            let mut module_type: PyTypeObject = unsafe { std::mem::zeroed() };
            module_type.tp_name = c"ModuleClearWitness".as_ptr();
            module_type.tp_dealloc = Some(observe_module_clear);
            let mut module = ModuleClearWitness {
                object: PyObject::new(1, &raw mut module_type),
                callable_bits: bits,
                callable,
                receiver: receiver_view,
                releases: 0,
                saw_empty_module: false,
                saw_receiver_mirror: false,
            };
            // Transfer the fixture's sole ordinary C owner directly into the
            // writable physical field. There is no mirrored ledger entry.
            unsafe { (*callable.cast::<PyCFunctionObject>()).m_module = &raw mut module.object };
            let (edges, resources) =
                unsafe { super::super::heap_lifecycle::terminal_detach_capacity(py, runtime) };
            assert!(
                resources > 0,
                "physical function fields reserve a detached resource"
            );
            let mut sink = super::super::heap_lifecycle::DetachedEdgeSink::terminal_with_capacities(
                edges, resources,
            );
            unsafe {
                super::super::heap_lifecycle::clear_cycle_edges_with_sink(py, runtime, &mut sink)
            };
            assert!(unsafe { (*callable.cast::<PyCFunctionObject>()).m_module }.is_null());
            assert_eq!(module.releases, 0, "publishing NULL must not run callbacks");
            let prior = unsafe {
                errors::PyErr_SetString(
                    (&raw mut molt_cpython_abi::abi_types::PyExc_KeyError).cast(),
                    c"incoming module-clear error".as_ptr(),
                );
                let prior = refcount::OwnedPyObject::from_owned(errors::PyErr_GetRaisedException());
                assert!(!prior.as_ptr().is_null());
                errors::PyErr_SetRaisedException(object::Py_NewRef(prior.as_ptr()));
                prior
            };
            sink.release_all(py);
            assert_eq!(module.releases, 1);
            assert!(module.saw_empty_module && module.saw_receiver_mirror);
            assert_eq!(
                GLOBAL_BRIDGE.mirrored_c_refcount(receiver_view.addr()),
                mirrors
            );
            let restored =
                unsafe { refcount::OwnedPyObject::from_owned(errors::PyErr_GetRaisedException()) };
            assert_eq!(
                restored.as_ptr(),
                prior.as_ptr(),
                "the native destructor must preserve the exact incoming raised object"
            );
            drop(restored);
            drop(prior);
            assert!(unsafe { errors::PyErr_Occurred() }.is_null());
            unsafe {
                super::super::heap_lifecycle::clear_cycle_edges_with_sink(py, runtime, &mut sink)
            };
            sink.release_all(py);
            assert_eq!(module.releases, 1, "repeated clear is idempotent");
            unsafe { refcount::Py_DECREF(callable) };
            assert_eq!(
                module.releases, 1,
                "terminal release cannot release the old module twice"
            );
            assert_eq!(GLOBAL_BRIDGE.mirrored_c_refcount(receiver_view.addr()), 0);
            dec_ref_bits(py, receiver_bits);
            assert!(!crate::exception_pending(py));
        });
    }

    #[test]
    fn exception_self_cycle_with_physical_abi_projection_is_collectible() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        crate::cpython_abi_hooks::register_cpython_hooks();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = crate::alloc_exception(_py, crate::BuiltinExc::RuntimeError, "cycle");
            assert!(!ptr.is_null());
            let bits = MoltObject::from_ptr(ptr).bits();
            crate::builtins::exceptions::exception_replace_field_bits(
                _py,
                bits,
                crate::builtins::exceptions::ExceptionFieldSlot::Context,
                bits,
            )
            .expect("self context edge");

            let view =
                unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) };
            assert!(!view.is_null());
            let exception_view = view.cast::<molt_cpython_abi::abi_types::PyBaseExceptionObject>();
            assert_ne!(
                unsafe { (*exception_view).context },
                std::ptr::null_mut(),
                "the physical context projection must be a second owned GC edge"
            );

            crate::dec_ref_bits(_py, bits);
            let stats = unsafe { collect_cycles(_py) };
            assert_eq!(
                stats.collected, 2,
                "the exception and its tracked args tuple are both cycle-garbage candidates"
            );
            assert!(!crate::exception_pending(_py));
        });
    }

    #[test]
    fn exception_landing_external_c_ref_roots_self_cycle_until_released() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        molt_cpython_abi::bridge::molt_cpython_abi_init();
        crate::cpython_abi_hooks::register_cpython_hooks();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = crate::alloc_exception(
                _py,
                crate::BuiltinExc::RuntimeError,
                "externally rooted cycle",
            );
            assert!(!ptr.is_null());
            let bits = MoltObject::from_ptr(ptr).bits();
            crate::builtins::exceptions::exception_replace_field_bits(
                _py,
                bits,
                crate::builtins::exceptions::ExceptionFieldSlot::Context,
                bits,
            )
            .expect("self context edge");
            let view =
                unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) };
            assert!(!view.is_null());
            unsafe { molt_cpython_abi::api::refcount::Py_INCREF(view) };

            crate::dec_ref_bits(_py, bits);
            assert_eq!(
                unsafe { collect_cycles(_py) }.collected,
                0,
                "the direct C reference is an external GC root"
            );
            unsafe { molt_cpython_abi::api::refcount::Py_DECREF(view) };
            assert_eq!(
                unsafe { collect_cycles(_py) }.collected,
                1,
                "the prior collection projected the atomic args tuple out of GC; releasing the direct C root exposes the exception cycle"
            );
            assert!(!crate::exception_pending(_py));
        });
    }

    /// End-to-end proof: a 2-cycle of lists `a -> b -> a`, unreachable after the
    /// stack roots are dropped, is RECLAIMED by `collect_cycles` (pure RC cannot —
    /// each list stays pinned at rc 1 by its peer). Asserts the deallocator actually
    /// ran (DEALLOC_COUNT rose by the two cycle members) and both are gone from the
    /// tracked registry.
    #[test]
    fn collect_reclaims_unreachable_list_cycle() {
        let _lock = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        // Force-enable the alloc/dealloc counters so DEALLOC_COUNT is a live signal
        // (otherwise `profile_hit` is a no-op and the deallocation is invisible to the
        // counter, though `gc_is_tracked` below remains an unconditional proof).
        crate::state::metrics::enable_profile_for_test();
        crate::with_gil_entry_nopanic!(_py, {
            // a = []; b = []
            let a_ptr = alloc_list(_py, &[]);
            let b_ptr = alloc_list(_py, &[]);
            assert!(!a_ptr.is_null() && !b_ptr.is_null());
            let a_bits = MoltObject::from_ptr(a_ptr).bits();
            let b_bits = MoltObject::from_ptr(b_ptr).bits();

            // a.append(b); b.append(a)  (molt_list_append inc_refs the element).
            crate::molt_list_append_attached_body(_py, a_bits, b_bits);
            crate::molt_list_append_attached_body(_py, b_bits, a_bits);

            // Both must be tracked (cycle-capable containers registered at alloc).
            assert!(unsafe { gc_is_tracked(a_ptr) }, "list a should be tracked");
            assert!(unsafe { gc_is_tracked(b_ptr) }, "list b should be tracked");

            // Drop the stack roots. Now a.rc == 1 (held by b) and b.rc == 1 (held by
            // a): a classic unreachable RC cycle that leaks without a collector.
            dec_ref_bits(_py, a_bits);
            dec_ref_bits(_py, b_bits);
            assert!(
                unsafe { gc_is_tracked(a_ptr) },
                "cycle must still be alive (leaked) before collection"
            );

            let before = DEALLOC_COUNT.load(Ordering::Relaxed);
            let stats = unsafe { collect_cycles(_py) };
            let after = DEALLOC_COUNT.load(Ordering::Relaxed);

            assert_eq!(stats.collected, 2, "both cycle members are collectable");
            assert_eq!(
                stats.retired, 2,
                "both original allocation identities retired"
            );
            assert_eq!(
                after - before,
                2,
                "the deallocator must actually free both list objects"
            );
            assert!(
                !unsafe { gc_is_tracked(a_ptr) },
                "list a must be untracked after reclamation"
            );
            assert!(
                !unsafe { gc_is_tracked(b_ptr) },
                "list b must be untracked after reclamation"
            );
        });
    }

    #[test]
    fn collect_reclaims_cross_shape_list_tuple_cycle() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let list = alloc_list(_py, &[]);
            let list_bits = MoltObject::from_ptr(list).bits();
            let tuple = alloc_tuple(_py, &[list_bits]);
            let tuple_bits = MoltObject::from_ptr(tuple).bits();
            crate::molt_list_append_attached_body(_py, list_bits, tuple_bits);

            assert!(unsafe { gc_is_tracked(list) });
            assert!(unsafe { gc_is_tracked(tuple) });
            dec_ref_bits(_py, list_bits);
            dec_ref_bits(_py, tuple_bits);

            let stats = unsafe { collect_cycles(_py) };
            assert_eq!(stats.collected, 2);
            assert!(!gc_membership_names(_py, list));
            assert!(!gc_membership_names(_py, tuple));
        });
    }

    #[test]
    #[cfg(not(feature = "free-threaded"))]
    fn retained_saveall_garbage_is_not_retirement_progress() {
        let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(py, {
            let state = &crate::runtime_state(py).gc;
            let garbage = state.garbage_bits(py);
            state.set_debug_flags(DEBUG_SAVEALL);
            let list = alloc_list(py, &[]);
            let bits = MoltObject::from_ptr(list).bits();
            crate::molt_list_append_attached_body(py, bits, bits);
            dec_ref_bits(py, bits);
            let stats = unsafe { collect_cycles(py) };
            assert_eq!(stats.status, GcCollectStatus::Completed);
            assert_eq!(stats.collected, 1);
            assert_eq!(
                stats.retired, 0,
                "retaining collectable garbage cannot keep teardown busy"
            );
            assert!(unsafe { gc_is_tracked(list) });
            state.set_debug_flags(0);
            crate::molt_list_clear_attached_body(py, garbage);
            dec_ref_bits(py, garbage);
            let stats = unsafe { collect_cycles(py) };
            assert_eq!((stats.collected, stats.retired), (1, 1));
            assert!(!gc_membership_names(py, list));
        });
    }

    /// Negative case: a cycle that is STILL REACHABLE from a live external root must
    /// NOT be collected (no false reclamation). `outer` holds `a`, and `a -> b -> a`
    /// is a cycle, but `outer` keeps it alive.
    #[test]
    fn collect_spares_externally_reachable_cycle() {
        let _lock = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::state::metrics::enable_profile_for_test();
        crate::with_gil_entry_nopanic!(_py, {
            let a_ptr = alloc_list(_py, &[]);
            let b_ptr = alloc_list(_py, &[]);
            let outer_ptr = alloc_list(_py, &[]);
            assert!(!a_ptr.is_null() && !b_ptr.is_null() && !outer_ptr.is_null());
            let a_bits = MoltObject::from_ptr(a_ptr).bits();
            let b_bits = MoltObject::from_ptr(b_ptr).bits();
            let outer_bits = MoltObject::from_ptr(outer_ptr).bits();

            crate::molt_list_append_attached_body(_py, a_bits, b_bits); // a -> b
            crate::molt_list_append_attached_body(_py, b_bits, a_bits); // b -> a (cycle)
            crate::molt_list_append_attached_body(_py, outer_bits, a_bits); // outer -> a (external root)

            // Drop the a/b stack roots; `outer` (still held) keeps the cycle alive.
            dec_ref_bits(_py, a_bits);
            dec_ref_bits(_py, b_bits);

            let before = DEALLOC_COUNT.load(Ordering::Relaxed);
            let stats = unsafe { collect_cycles(_py) };
            let after = DEALLOC_COUNT.load(Ordering::Relaxed);

            assert_eq!(
                stats.collected, 0,
                "externally-reachable cycle is NOT garbage"
            );
            assert_eq!(after - before, 0, "nothing may be freed");
            assert!(
                unsafe { gc_is_tracked(a_ptr) },
                "a must remain alive (reachable via outer)"
            );

            // Clean up: dropping outer breaks the external root; the now-unreachable
            // cycle is reclaimable by a subsequent collection.
            dec_ref_bits(_py, outer_bits);
            let stats2 = unsafe { collect_cycles(_py) };
            assert_eq!(
                stats2.collected, 2,
                "after the external root drops, the cycle is collectable"
            );
        });
    }

    #[test]
    fn collector_pin_owns_physical_lifetime_without_becoming_a_gc_root() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            for viewed in [false, true] {
                let ptr = alloc_list(_py, &[]);
                let bits = MoltObject::from_ptr(ptr).bits();
                if viewed {
                    assert!(
                        !unsafe {
                            molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits)
                        }
                        .is_null()
                    );
                }
                let stable_hold = u32::from(viewed);
                let node = GcNode::Runtime(PtrSlot(ptr));
                unsafe {
                    assert_eq!(header_refcount(ptr), 1 + stable_hold);
                    pin_node(node);
                    assert_eq!(header_refcount(ptr), 2 + stable_hold);
                    assert_eq!(effective_gc_refcount(ptr), 1);
                    dec_ref_bits(_py, bits);
                    assert_eq!(header_refcount(ptr), 1 + stable_hold);
                    assert_eq!(effective_gc_refcount(ptr), 0, "pin is not a GC root");
                    assert!(gc_is_tracked(ptr), "pin keeps allocation live");
                    assert!(!molt_cpython_abi::bridge::GLOBAL_BRIDGE.has_finalizing_pin(bits));
                    crate::inc_ref_bits(_py, bits);
                    assert_eq!(effective_gc_refcount(ptr), 1);
                    release_node_pin(_py, node);
                    assert!(!(*header_from_obj_ptr(ptr)).has_flag(HEADER_FLAG_GC_PINNED));
                    assert_eq!(header_refcount(ptr), 1 + stable_hold);
                    assert_eq!(effective_gc_refcount(ptr), 1);
                    dec_ref_bits(_py, bits);
                    assert!(
                        !gc_is_tracked(ptr),
                        "final ordinary owner destroys allocation"
                    );
                }
            }
        });
    }

    #[test]
    fn collector_pin_rebases_view_only_bias_and_defers_last_c_owner_destruction() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = alloc_list(_py, &[]);
            let bits = MoltObject::from_ptr(ptr).bits();
            let bridge = &molt_cpython_abi::bridge::GLOBAL_BRIDGE;
            let view = unsafe { bridge.handle_to_borrowed_pyobj(bits) };
            assert!(!view.is_null());
            let node = GcNode::Runtime(PtrSlot(ptr));
            unsafe {
                molt_cpython_abi::api::refcount::Py_INCREF(view);
                dec_ref_bits(_py, bits);
                assert_eq!(header_refcount(ptr), 1, "only stable view hold remains");
                assert_eq!(
                    (*view).refcount.get(),
                    1,
                    "one direct C owner, no runtime bias"
                );
                pin_node(node);
                assert_eq!(header_refcount(ptr), 2);
                assert_eq!(
                    (*view).refcount.get(),
                    2,
                    "physical pin restores runtime-owner bias"
                );
                assert_eq!(
                    effective_gc_refcount(ptr),
                    1,
                    "direct C owner is still a root"
                );
                release_node_pin(_py, node);
                assert_eq!(header_refcount(ptr), 1);
                assert_eq!(
                    (*view).refcount.get(),
                    1,
                    "pin release retires runtime-owner bias"
                );
                assert!(!bridge.has_finalizing_pin(bits));

                pin_node(node);
                molt_cpython_abi::api::refcount::Py_DECREF(view);
                assert_eq!(
                    (*view).refcount.get(),
                    1,
                    "physical pin retains runtime-owner bias"
                );
                assert_eq!(header_refcount(ptr), 2);
                assert_eq!(effective_gc_refcount(ptr), 0);
                assert!(
                    !bridge.has_finalizing_pin(bits),
                    "collector pin defers terminal claim"
                );
                release_node_pin(_py, node);
                assert!(
                    !gc_is_tracked(ptr),
                    "last physical pin completes view retirement"
                );
            }
        });
    }

    #[test]
    fn collector_pin_keeps_exception_view_live_through_physical_projection_detach() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = crate::alloc_exception(
                _py,
                crate::BuiltinExc::RuntimeError,
                "collector pin projection",
            );
            let bits = MoltObject::from_ptr(ptr).bits();
            crate::builtins::exceptions::exception_replace_field_bits(
                _py,
                bits,
                crate::builtins::exceptions::ExceptionFieldSlot::Context,
                bits,
            )
            .expect("self context edge");
            let bridge = &molt_cpython_abi::bridge::GLOBAL_BRIDGE;
            let view = unsafe { bridge.handle_to_borrowed_pyobj(bits) };
            assert!(!view.is_null());
            let node = GcNode::Runtime(PtrSlot(ptr));
            unsafe {
                pin_node(node);
                dec_ref_bits(_py, bits);
                super::super::heap_lifecycle::clear_cycle_edges(_py, ptr);
                assert_eq!(
                    header_refcount(ptr),
                    2,
                    "stable view hold plus physical collector pin"
                );
                assert_eq!(effective_gc_refcount(ptr), 0);
                assert!(!bridge.has_finalizing_pin(bits));
                let projection = view.cast::<molt_cpython_abi::abi_types::PyBaseExceptionObject>();
                assert!(
                    (*projection).context.is_null(),
                    "projection publishes cleared state first"
                );
                release_node_pin(_py, node);
                assert!(!gc_is_tracked(ptr));
            }
            assert!(!crate::exception_pending(_py));
        });
    }

    #[test]
    fn weak_registry_upgrade_preserves_collector_owned_abi_view() {
        let _guard = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::with_gil_entry_nopanic!(_py, {
            let reference_type = crate::builtin_classes(_py).reference_type;
            let weak = unsafe {
                crate::alloc_instance_for_class(
                    _py,
                    obj_from_bits(reference_type).as_ptr().unwrap(),
                )
            };
            let ptr = crate::object::builders::alloc_set_with_entries(_py, &[]);
            let bits = MoltObject::from_ptr(ptr).bits();
            assert_eq!(
                crate::molt_weakref_register_attached_body(
                    _py,
                    weak,
                    bits,
                    MoltObject::none().bits()
                ),
                MoltObject::from_bool(true).bits(),
            );
            let bridge = &molt_cpython_abi::bridge::GLOBAL_BRIDGE;
            let view = unsafe { bridge.handle_to_borrowed_pyobj(bits) };
            assert!(!view.is_null());
            let node = GcNode::Runtime(PtrSlot(ptr));
            unsafe {
                molt_cpython_abi::api::refcount::Py_INCREF(view);
                dec_ref_bits(_py, bits);
                pin_node(node);
                molt_cpython_abi::api::refcount::Py_DECREF(view);
                let owned = crate::object::weakref::weakref_peek_owned(_py, weak)
                    .unwrap()
                    .expect("registry upgrades the still-live physical collector owner");
                assert_eq!(owned, bits);
                assert_eq!(
                    header_refcount(ptr),
                    3,
                    "stable hold, collector, upgraded owner"
                );
                assert_eq!(
                    (*view).refcount.get(),
                    1,
                    "one runtime-owner bias regardless of owner count"
                );
                release_node_pin(_py, node);
                assert_eq!(header_refcount(ptr), 2);
                assert!(!bridge.has_finalizing_pin(bits));
                dec_ref_bits(_py, owned);
                assert!(!gc_is_tracked(ptr));
            }
            assert_eq!(
                crate::object::weakref::weakref_peek_owned(_py, weak),
                Ok(None)
            );
            dec_ref_bits(_py, weak);
        });
    }

    #[test]
    fn abi_view_hold_does_not_root_an_unreachable_cycle() {
        let _lock = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::cpython_abi_hooks::register_cpython_hooks();
        crate::with_gil_entry_nopanic!(_py, {
            let a_ptr = alloc_list(_py, &[]);
            let b_ptr = alloc_list(_py, &[]);
            let a_bits = MoltObject::from_ptr(a_ptr).bits();
            let b_bits = MoltObject::from_ptr(b_ptr).bits();
            crate::molt_list_append_attached_body(_py, a_bits, b_bits);
            crate::molt_list_append_attached_body(_py, b_bits, a_bits);
            let view =
                unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(a_bits) };
            assert!(!view.is_null());
            dec_ref_bits(_py, a_bits);
            dec_ref_bits(_py, b_bits);
            let stats = unsafe { collect_cycles(_py) };
            assert_eq!(stats.collected, 2, "view hold is not a GC root");
        });
    }

    #[test]
    fn direct_c_reference_roots_viewed_cycle_until_released() {
        let _lock = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
        crate::cpython_abi_hooks::register_cpython_hooks();
        crate::with_gil_entry_nopanic!(_py, {
            let a_ptr = alloc_list(_py, &[]);
            let b_ptr = alloc_list(_py, &[]);
            let a_bits = MoltObject::from_ptr(a_ptr).bits();
            let b_bits = MoltObject::from_ptr(b_ptr).bits();
            crate::molt_list_append_attached_body(_py, a_bits, b_bits);
            crate::molt_list_append_attached_body(_py, b_bits, a_bits);
            let view =
                unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(a_bits) };
            assert!(!view.is_null());
            unsafe { molt_cpython_abi::api::refcount::Py_INCREF(view) };
            dec_ref_bits(_py, a_bits);
            dec_ref_bits(_py, b_bits);
            assert_eq!(unsafe { collect_cycles(_py) }.collected, 0);
            unsafe { molt_cpython_abi::api::refcount::Py_DECREF(view) };
            assert_eq!(unsafe { collect_cycles(_py) }.collected, 2);
        });
    }
}
