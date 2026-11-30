use crate::BuiltinExc;
use crate::runtime_flags::{self, RuntimeFlag};
use std::alloc::Layout;
#[cfg(target_arch = "wasm32")]
use std::cell::Cell;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock};

use molt_codegen_abi::{
    MoltFlags, MoltRefCount, RefCountRelease, RefCountRevivalWindow, RetainError,
};
use molt_obj_model::{MoltObject, resolve_opaque_ptr, resolve_ptr};
use num_bigint::BigInt;

/// Global type version counter. Incremented whenever ANY class is modified
/// (attribute set/deleted, base class changed, __dict__ mutated).
/// Inline caches compare against this to detect staleness.
///
/// Release/acquire ordering makes the epoch a publication boundary for class
/// dictionary/MRO mutation. The default GIL path does not need the fence, but
/// free-threaded readers must never observe a new epoch with stale type state.
static GLOBAL_TYPE_VERSION: AtomicU64 = AtomicU64::new(1);

#[inline(always)]
pub fn global_type_version() -> u64 {
    GLOBAL_TYPE_VERSION.load(AtomicOrdering::Acquire)
}

#[inline(always)]
pub fn bump_type_version() -> u64 {
    GLOBAL_TYPE_VERSION
        .try_update(AtomicOrdering::AcqRel, AtomicOrdering::Acquire, |version| {
            version.checked_add(1)
        })
        .expect("global type generation exhausted")
        + 1
}

pub(crate) mod accessors;
pub(crate) mod aux_header;
pub(crate) mod backing;
pub(crate) mod bounded_release;
pub(crate) mod buffer2d;
pub(crate) mod buffer_exports;
pub(crate) mod builders;
pub(crate) mod cells;
pub(crate) mod class_layout;
#[cfg(test)]
mod class_shape_tests;
pub(crate) mod class_storage;
pub(crate) mod class_subclasses;
pub(crate) mod code_layout;
pub(crate) mod field_storage;
#[cfg(test)]
mod finalizer_declaration_tests;
pub(crate) mod foreign;
pub(crate) mod function_metadata;
pub(crate) mod gc;
#[allow(dead_code)]
pub(crate) mod heap_kinds_generated;
pub(crate) mod heap_lifecycle;
#[cfg(test)]
mod immortal_owner_tests;
pub(crate) mod iterable;
pub(crate) mod layout;
pub(crate) mod lifecycle_plan;
pub(crate) mod list_mutation;
#[cfg(test)]
mod list_representation_tests;
pub(crate) mod list_storage;
pub(crate) mod mapping_merge;
pub(crate) use molt_runtime_core::molt_vec;
pub(crate) mod memoryview;
pub(crate) mod native_handle;
pub(crate) mod native_instance;
pub(crate) mod ops;
pub(crate) mod ops_arith;
pub(crate) mod ops_builtins;
pub(crate) mod ops_bytes;
pub(crate) mod ops_compare;
pub(crate) mod ops_convert;
pub(crate) mod ops_dict;
pub(crate) mod ops_encoding;
pub(crate) mod ops_format;
pub(crate) mod ops_hash;
pub(crate) mod ops_heapq;
pub(crate) mod ops_iter;
pub(crate) mod ops_list;
pub(crate) mod ops_memoryview;
pub(crate) mod ops_set;
pub(crate) mod ops_slice;
pub(crate) mod ops_string;
pub(crate) mod ops_sys;
pub(crate) mod ops_vec;
pub(crate) mod payload_refs;
pub(crate) mod refcount_opt;
pub(crate) mod seq_access;
pub(crate) mod sequence_index;
pub mod string_intern;
pub(crate) mod tuple_storage;
pub(crate) mod type_ids;
pub(crate) mod utf8_cache;
pub(crate) mod weak_container;
pub(crate) mod weakref;
#[cfg(test)]
mod wrapper_representation_tests;

#[allow(unused_imports)]
pub(crate) use type_ids::*;

use aux_header::{
    MoltAuxSidecar, SidecarPlacement, alloc_aux_sidecar, aux_sidecar_from_word, aux_sidecar_size,
    init_prefix_sidecar, retire_aux_sidecar,
};

#[cfg(molt_net)]
use crate::async_rt::poll::ws_wait_poll_fn_addr;
use crate::{
    ALLOC_BYTES_DICT, ALLOC_BYTES_EXCEPTION, ALLOC_BYTES_LIST, ALLOC_BYTES_STRING,
    ALLOC_BYTES_TOTAL, ALLOC_BYTES_TUPLE, ALLOC_CALLARGS_COUNT, ALLOC_COUNT, ALLOC_DICT_COUNT,
    ALLOC_EXCEPTION_COUNT, ALLOC_OBJECT_COUNT, ALLOC_STRING_COUNT, ALLOC_TUPLE_COUNT,
    AUX_CLASS_INLINE_COUNT, AUX_STATE_INLINE_COUNT, DEALLOC_BIGINT_COUNT, DEALLOC_BYTES_EXCEPTION,
    DEALLOC_BYTES_TOTAL, DEALLOC_COUNT, DEALLOC_DICT_COUNT, DEALLOC_EXCEPTION_COUNT,
    DEALLOC_OBJECT_COUNT, DEALLOC_STRING_COUNT, DEALLOC_TUPLE_COUNT, PyToken,
    TYPE_ID_ASYNC_GENERATOR, TYPE_ID_BIGINT, TYPE_ID_BYTEARRAY, TYPE_ID_CODE, TYPE_ID_DICT,
    TYPE_ID_EXCEPTION, TYPE_ID_FILE_HANDLE, TYPE_ID_FUNCTION, TYPE_ID_GENERATOR, TYPE_ID_ITER,
    TYPE_ID_LIST_BUILDER, TYPE_ID_OBJECT, TYPE_ID_STRING, TYPE_ID_TUPLE, asyncgen_call_finalizer,
    builtin_classes_if_initialized, bytearray_data, bytearray_len, bytearray_vec_ptr,
    code_filename_bits, code_name_bits, code_names_bits, code_varnames_bits,
    contextlib_async_exitstack_enter_context_poll_fn_addr,
    contextlib_async_exitstack_exit_poll_fn_addr, contextlib_asyncgen_enter_poll_fn_addr,
    contextlib_asyncgen_exit_poll_fn_addr, dict_entries_ptr, dict_table_ptr, map_iters_ptr,
    process_poll_fn_addr, profile_hit, profile_hit_bytes, seq_vec_ptr, set_entries_ptr,
    set_table_ptr, thread_poll_fn_addr, utf8_cache_forget, weakref_clear_for_ptr, zip_iters_ptr,
};
#[cfg(molt_net)]
use crate::{
    asyncio_fd_watcher_poll_fn_addr, asyncio_server_accept_loop_poll_fn_addr,
    asyncio_sock_accept_poll_fn_addr, asyncio_sock_connect_poll_fn_addr,
    asyncio_sock_recv_into_poll_fn_addr, asyncio_sock_recv_poll_fn_addr,
    asyncio_sock_recvfrom_into_poll_fn_addr, asyncio_sock_recvfrom_poll_fn_addr,
    asyncio_sock_sendall_poll_fn_addr, asyncio_sock_sendto_poll_fn_addr,
    asyncio_socket_reader_read_poll_fn_addr, asyncio_socket_reader_readline_poll_fn_addr,
    asyncio_stream_reader_read_poll_fn_addr, asyncio_stream_reader_readline_poll_fn_addr,
    asyncio_stream_send_all_poll_fn_addr, io_wait_detach_resource, io_wait_poll_fn_addr,
    ws_wait_detach_resource,
};
fn debug_alloc_list_builder() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_ALLOC_LIST_BUILDER)
}

fn debug_alloc_object() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_ALLOC_OBJECT)
}

fn debug_oom() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_OOM)
}

#[inline]
fn debug_rc_object() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_RC_OBJECT)
}

#[inline]
fn debug_dec_ref_zero() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_DECREF_ZERO)
}

#[inline]
fn debug_file_rc() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_FILE_RC)
}

#[inline]
fn trace_object_state() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_OBJECT_STATE)
}

/// Cached debug flag for tracing BigInt refcount inc/dec on the hot path.
/// Reading the env var on every refcount op would call libc `getenv` (mutex-
/// guarded), which dominates throughput on integer-heavy benchmarks even
/// when the var is unset. Cache once at first use.
#[inline]
fn debug_bigint_rc() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_BIGINT_RC)
}

#[inline]
fn debug_object_rc() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_OBJECT_RC)
}

/// Cached `MOLT_TRACE_EXC_RC` flag for tracing exception-object refcount
/// inc/dec/resurrect/free on the hot path. Like `debug_bigint_rc`, this gates a
/// diagnostic that prints every refcount transition of a `TYPE_ID_EXCEPTION`
/// object — the tool that pinned the exception-heavy retention leak (#77): a
/// raised-and-caught exception accrues 3 inc_ref but only 2 dec_ref per
/// iteration and ends at refcount 2, never freed. The live ownership authority
/// is the ExceptionRegions/drop-insertion model in design 45. Reading the env
/// refcount op would take the libc environ lock per call and tax every program,
/// so cache it once at first use — the diagnostic is exactly zero-cost when off.
#[inline]
fn trace_exception_rc() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_EXC_RC)
}

/// Cached physical-type filter for refcount ownership transitions. Paired with
/// `MOLT_TRACE_GC_TYPE`, this exposes the producer/consumer ledger and the
/// collector's internal-edge deductions for any generated heap kind without a
/// type-specific diagnostic lane or a hot-path environment lookup.
#[inline]
fn trace_rc_type_filter() -> Option<u32> {
    static TYPE_ID: OnceLock<Option<u32>> = OnceLock::new();
    *TYPE_ID.get_or_init(|| {
        std::env::var("MOLT_TRACE_RC_TYPE")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|&type_id| is_valid_heap_type_id(type_id))
    })
}

#[inline]
fn trace_decref_zero_function_all() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_DECREF_ZERO_FUNCTION_ALL)
}

/// Whether any per-transition refcount knob above is set. Derived once from
/// those canonical knobs so each inlined `inc_ref_ptr`/`dec_ref_ptr` edge pays
/// one cached branch; the outlined tracers still apply every knob's own filter.
#[inline]
pub(crate) fn rc_transition_trace_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        trace_exception_rc()
            || trace_rc_type_filter().is_some()
            || debug_bigint_rc()
            || debug_object_rc()
            || debug_file_rc()
            || debug_rc_object()
    })
}

fn flush_file_handle_on_drop(_py: &PyToken<'_>, handle: &mut MoltFileHandle) {
    if handle.write_buf.is_empty() {
        return;
    }
    let Some(backend_state) = handle.state.as_ref().cloned() else {
        return;
    };
    let Ok(mut guard) = backend_state.backend.lock() else {
        handle.write_buf.clear();
        return;
    };
    let Some(backend) = guard.as_mut() else {
        handle.write_buf.clear();
        return;
    };
    let bytes = std::mem::take(&mut handle.write_buf);
    let bytes = &bytes[std::mem::replace(&mut handle.write_start, 0)..];
    match backend {
        MoltFileBackend::File(file) => {
            let mut written = 0usize;
            while written < bytes.len() {
                match file.write(&bytes[written..]) {
                    Ok(0) => break,
                    Ok(n) => written += n,
                    Err(_) => break,
                }
            }
            let _ = file.flush();
        }
        MoltFileBackend::Memory(mem) => {
            if handle.mem_bits == 0 || obj_from_bits(handle.mem_bits).is_none() {
                return;
            }
            let Some(mem_ptr) = obj_from_bits(handle.mem_bits).as_ptr() else {
                return;
            };
            if unsafe { object_type_id(mem_ptr) } != TYPE_ID_BYTEARRAY {
                return;
            }
            let vec_ptr = unsafe { bytearray_vec_ptr(mem_ptr) };
            if vec_ptr.is_null() {
                return;
            }
            let Some(end) = mem.pos.checked_add(bytes.len()) else {
                return;
            };
            let new_len = unsafe { (*vec_ptr).len() }.max(end);
            if unsafe { buffer_exports::bytearray_is_exported(mem_ptr) } {
                return;
            }
            if unsafe {
                buffer_exports::bytearray_try_mutate(mem_ptr, new_len, |data| {
                    data.resize(new_len, 0);
                    data[mem.pos..end].copy_from_slice(bytes);
                })
            }
            .is_ok()
            {
                mem.pos = end;
            }
        }
        MoltFileBackend::Text(_) => {}
    }
}

fn debug_alloc_object_type() -> Option<u32> {
    static FILTER: OnceLock<Option<u32>> = OnceLock::new();
    *FILTER.get_or_init(|| {
        std::env::var("MOLT_DEBUG_ALLOC_OBJECT_TYPE")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
    })
}

#[repr(C)]
pub struct MoltHeader {
    pub type_id: u32,        // 4 bytes
    ref_count: MoltRefCount, // 4 bytes; representation owned by `molt-codegen-abi`
    flags: MoltFlags,        // 4 bytes (semantic bits declared below)
    pub size_class: u16,     // 2 bytes — index into SIZE_CLASS_TABLE
    pub aux_kind: u16,       // 2 bytes — interpretation of aux
    pub aux: MoltAuxWord,    // 8 bytes — inline value or stable sidecar address
}
// Total: 24 bytes. The common class/state lanes stay inline; coexistence,
// polling, and oversized allocations use one stable per-object sidecar.

const _: () = {
    assert!(std::mem::size_of::<MoltHeader>() == molt_codegen_abi::HEADER_SIZE_BYTES as usize);
    assert!(std::mem::align_of::<MoltHeader>() <= molt_codegen_abi::HEADER_ALLOC_ALIGN_BYTES);
    assert!(std::mem::offset_of!(MoltHeader, aux_kind) == 14);
    assert!(std::mem::offset_of!(MoltHeader, aux) == 16);
    assert!(
        std::mem::size_of::<MoltHeader>()
            .is_multiple_of(molt_codegen_abi::HEADER_ALLOC_ALIGN_BYTES)
    );
};

impl MoltHeader {
    /// Start the lifetime of the refcount field in freshly allocated storage.
    /// Calling an atomic method on merely zero-filled bytes is not sufficient
    /// to construct an `AtomicU32` under Rust's object-lifetime rules.
    #[inline(always)]
    pub(crate) unsafe fn initialize_refcount_before_publication(header: *mut Self, value: u32) {
        unsafe {
            std::ptr::write(
                std::ptr::addr_of_mut!((*header).ref_count),
                MoltRefCount::new(value),
            );
        }
    }

    /// Diagnostic/ABI snapshot under the active concurrency contract. This is
    /// atomic in native free-threaded builds and GIL-confined otherwise. The
    /// value is never an ownership token and cannot justify a later dereference.
    #[inline(always)]
    pub fn ref_count_snapshot(&self) -> u32 {
        self.ref_count.snapshot_acquire()
    }

    /// Snapshot used only while the caller already owns the object or holds
    /// mutation authority. It avoids an unnecessary acquire on ARM.
    #[inline(always)]
    pub(crate) fn owned_ref_count_snapshot(&self) -> u32 {
        self.ref_count.snapshot_owned()
    }

    #[inline(always)]
    pub(crate) fn is_uniquely_owned(&self) -> bool {
        self.ref_count.snapshot_acquire() == 1
    }

    /// Retain an object through an existing owned reference.
    #[inline(always)]
    pub(crate) fn retain_owned(&self, count: usize, label: &str) -> u32 {
        if self.has_flag(HEADER_FLAG_IMMORTAL) {
            return self.ref_count.snapshot_owned();
        }
        let Ok(count) = u32::try_from(count) else {
            fatal_refcount_overflow(label, self.ref_count.snapshot_owned(), count);
        };
        match self
            .ref_count
            .retain_owned(count, || self.has_flag(HEADER_FLAG_DEALLOCATING))
        {
            Ok(previous) => previous,
            Err(RetainError::Overflow) => {
                fatal_refcount_overflow(label, self.ref_count.snapshot_owned(), count as usize)
            }
            Err(RetainError::Zero | RetainError::Deallocating | RetainError::Immortal) => {
                fatal_terminal_retain(label)
            }
        }
    }

    /// Retain a physical runtime owner and update a canonical ABI-view
    /// bias in the same bridge transaction. `flags` must be a synchronized
    /// snapshot taken while the caller's existing owner keeps the header live.
    #[inline(always)]
    pub(crate) fn retain_owned_mirrored(
        &self,
        bits: u64,
        count: usize,
        label: &str,
        flags: u32,
    ) -> u32 {
        if flags & HEADER_FLAG_IMMORTAL != 0 {
            return self.ref_count.snapshot_owned();
        }
        if flags & HEADER_FLAG_HAS_ABI_VIEW == 0 {
            return self.retain_owned(count, label);
        }
        self.retain_owned_abi_view(bits, count, label)
    }

    /// Mirrored retain of an object with a canonical C view. Views are rare, so
    /// the bridge transaction stays out of every inlined `inc_ref_ptr` edge.
    #[inline(never)]
    fn retain_owned_abi_view(&self, bits: u64, count: usize, label: &str) -> u32 {
        // Collector pins own physical lifetime just like ordinary references.
        // Only GC reachability accounting subtracts them; subtracting a pin
        // here would decouple the bridge bias from the live header owners.
        molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .transition_runtime_owner_add(bits, true, 0, || Some(self.retain_owned(count, label)))
            .unwrap_or_else(|| {
                eprintln!("molt fatal: canonical ABI view disappeared during owned retain");
                std::process::abort();
            })
    }

    /// Upgrade registry custody to one ordinary owner only while the object is live.
    #[inline(always)]
    pub(crate) fn try_retain_live(&self) -> bool {
        self.try_retain_live_previous().is_some()
    }

    /// Checked registry upgrade with the exact pre-increment count for mirrored
    /// ABI-view ownership transitions.
    #[inline(always)]
    pub(crate) fn try_retain_live_previous(&self) -> Option<u32> {
        const REJECTED: u32 = HEADER_FLAG_REVIVAL_WINDOW | HEADER_FLAG_DEALLOCATING;
        if self.has_flag(REJECTED | HEADER_FLAG_IMMORTAL) {
            return None;
        }
        self.ref_count
            .try_retain_live_previous(|| self.has_flag(REJECTED))
    }

    /// Release one owned reference. A terminal result carries the acquire
    /// fence required before payload destruction.
    #[inline(always)]
    pub(crate) fn release_owned(&self, label: &str) -> RefCountRelease {
        match self.ref_count.release_owned() {
            Ok(transition) => transition,
            Err(previous) => fatal_invalid_release(label, previous),
        }
    }

    /// Establish immortal refcount and flags before canonical-owner publication.
    #[inline(always)]
    pub(crate) fn make_immortal(&self) {
        // SAFETY: the canonical owner has exclusive custody before publishing
        // this allocation. Ordinary caches must never immortalize shared values.
        unsafe { self.ref_count.make_immortal_exclusive() };
        self.fetch_or_flags(HEADER_FLAG_IMMORTAL);
    }

    /// Runtime-shutdown-only inverse of `make_immortal`.
    #[inline(always)]
    pub(crate) fn make_mortal_for_shutdown(&self) {
        // SAFETY: runtime shutdown has stopped concurrent owner transitions.
        unsafe { self.ref_count.make_mortal_for_shutdown_exclusive() };
    }

    /// Bridge-only restoration of the stable ABI-view hold.
    #[inline(always)]
    pub(crate) fn restore_stable_view_hold(&self) {
        // SAFETY: the bridge owns the sole stable-view lifecycle transition.
        unsafe { self.ref_count.restore_stable_view_hold_exclusive() };
    }

    /// Bridge-only retirement of the stable ABI-view hold.
    #[inline(always)]
    pub(crate) fn retire_stable_view_hold(&self) {
        // SAFETY: the bridge proved the stable view is the final hold.
        unsafe { self.ref_count.retire_stable_view_hold_exclusive() };
    }

    /// Add the collector's physical lifetime owner through the canonical
    /// ABI-view transaction, then mark it as non-rooting for GC reachability.
    /// The pin must keep RuntimeOwned bias until its matching ordinary release;
    /// clearing cycle edges cannot finalize an object while this owner exists.
    #[inline(always)]
    pub(crate) fn pin_for_gc(&self, bits: u64) {
        let flags = self.load_synchronized_flags();
        if flags & HEADER_FLAG_GC_PINNED != 0 {
            eprintln!("molt fatal: object pinned twice by cycle collector");
            std::process::abort();
        }
        self.retain_owned_mirrored(bits, 1, "cycle collector pin", flags);
        self.fetch_or_flags(HEADER_FLAG_GC_PINNED);
    }

    /// Open the sole Python-visible finalizer/weakref revival window.
    #[inline(always)]
    pub(crate) fn open_revival_window(
        &self,
        has_stable_view_hold: bool,
    ) -> RefCountRevivalWindow<'_> {
        let expected = u32::from(has_stable_view_hold);
        // Publish the non-upgradeable lifecycle state before exposing the
        // internal rc pin. A registry reader can therefore never mistake the
        // finalizer/weakref window for an ordinary live owner.
        if self.fetch_or_flags(HEADER_FLAG_REVIVAL_WINDOW) & HEADER_FLAG_REVIVAL_WINDOW != 0 {
            eprintln!("molt fatal: object opened a nested revival window");
            std::process::abort();
        }
        match self.ref_count.open_revival_window(has_stable_view_hold) {
            Ok(baseline) => baseline,
            Err(previous) => {
                eprintln!(
                    "molt fatal: invalid refcount opening revival window (expected={expected}, actual={previous})"
                );
                std::process::abort();
            }
        }
    }

    #[inline(always)]
    pub(crate) fn close_revival_window(&self, window: RefCountRevivalWindow<'_>) -> u32 {
        let expected = window.baseline();
        let previous = match window.close() {
            Ok(previous) => previous,
            Err(actual) => {
                eprintln!(
                    "molt fatal: invalid refcount closing revival window (expected={expected}, actual={actual})"
                );
                std::process::abort();
            }
        };
        if self.fetch_and_flags(!HEADER_FLAG_REVIVAL_WINDOW) & HEADER_FLAG_REVIVAL_WINDOW == 0 {
            eprintln!("molt fatal: object closed a missing revival window");
            std::process::abort();
        }
        previous
    }
}

#[cold]
#[inline(never)]
fn fatal_terminal_retain(label: &str) -> ! {
    eprintln!("molt fatal: owned retain attempted after terminal death in {label}");
    std::process::abort()
}

#[cold]
#[inline(never)]
fn fatal_refcount_overflow(label: &str, current: u32, count: usize) -> ! {
    eprintln!("molt fatal: refcount overflow in {label} (count={current}, add={count})");
    std::process::abort()
}

#[cold]
#[inline(never)]
fn fatal_invalid_release(label: &str, previous: u32) -> ! {
    eprintln!("molt fatal: invalid refcount release in {label} (previous={previous})");
    std::process::abort()
}

/// Flags in this class directly coordinate cross-thread state or object
/// lifetime. Every other flag is metadata whose payload visibility is already
/// established by `GC_UNPUBLISHED` publication, the GIL, or its owning lock.
const HEADER_FLAG_SYNCHRONIZED_STATE_MASK: u32 = HEADER_FLAG_CORO_RUNNING
    | HEADER_FLAG_CORO_STARTED
    | HEADER_FLAG_SPAWN_RETAIN
    | HEADER_FLAG_CANCEL_PENDING
    | HEADER_FLAG_BLOCK_ON
    | HEADER_FLAG_TASK_QUEUED
    | HEADER_FLAG_TASK_RUNNING
    | HEADER_FLAG_TASK_WAKE_PENDING
    | HEADER_FLAG_TASK_DONE
    | HEADER_FLAG_FINALIZER_RAN
    | HEADER_FLAG_HAS_WEAKREF
    | HEADER_FLAG_GC_COLLECTING
    | HEADER_FLAG_HAS_ABI_VIEW
    | HEADER_FLAG_GC_ACCOUNTED
    | HEADER_FLAG_GC_PINNED
    | HEADER_FLAG_DEALLOCATING
    | HEADER_FLAG_IS_WEAKREF;

#[inline(always)]
const fn flag_transition_is_synchronized(changed: u32) -> bool {
    changed & HEADER_FLAG_SYNCHRONIZED_STATE_MASK != 0
}

const HEADER_FLAGS_REFCOUNT_CUSTODY: u32 = molt_codegen_abi::HEADER_FLAGS_REFCOUNT_CUSTODY;

impl MoltHeader {
    /// Sole producer of the count word's runtime-custody bit. A transition
    /// that publishes a custody flag places the count word under custody
    /// before and after the flag publication; a transition that retires the
    /// last custody flag returns it to plain custody and re-checks, so racing
    /// publishers converge on "custody flag present => custody bit present".
    /// Every call site passes constant masks, so non-custody flags fold away.
    #[inline(always)]
    fn refcount_custody_before(&self, set: u32) {
        if set & HEADER_FLAGS_REFCOUNT_CUSTODY != 0 {
            self.ref_count.enter_runtime_custody();
        }
    }

    #[inline(always)]
    fn refcount_custody_after(&self, set: u32, previous: u32, current: u32) {
        if set & HEADER_FLAGS_REFCOUNT_CUSTODY != 0 {
            self.ref_count.enter_runtime_custody();
        }
        if previous & !current & HEADER_FLAGS_REFCOUNT_CUSTODY != 0
            && current & HEADER_FLAGS_REFCOUNT_CUSTODY == 0
        {
            self.ref_count.leave_runtime_custody();
            if self.load_synchronized_flags() & HEADER_FLAGS_REFCOUNT_CUSTODY != 0 {
                self.ref_count.enter_runtime_custody();
            }
        }
    }

    /// Construct the flag word before an object is published. This pointer API
    /// deliberately avoids creating a reference to uninitialized atomic state.
    /// The refcount word must already be initialized.
    #[inline(always)]
    pub(crate) unsafe fn initialize_flags_before_publication(header: *mut Self, value: u32) {
        unsafe {
            std::ptr::write(
                std::ptr::addr_of_mut!((*header).flags),
                MoltFlags::new(value),
            );
            if value & HEADER_FLAGS_REFCOUNT_CUSTODY != 0 {
                (*header).ref_count.enter_runtime_custody();
            }
        }
    }

    /// Construct an unpublished collector state directly, without any
    /// intermediate published flag word. The refcount word must already be
    /// initialized.
    #[inline(always)]
    pub(crate) unsafe fn initialize_flags_gc_unpublished(header: *mut Self, value: u32) {
        unsafe {
            std::ptr::write(
                std::ptr::addr_of_mut!((*header).flags),
                MoltFlags::new_unpublished(value),
            );
            if value & HEADER_FLAGS_REFCOUNT_CUSTODY != 0 {
                (*header).ref_count.enter_runtime_custody();
            }
        }
    }

    #[inline(always)]
    pub(crate) fn load_metadata_flags(&self) -> u32 {
        self.flags.load(AtomicOrdering::Relaxed)
    }

    #[inline(always)]
    pub(crate) fn load_synchronized_flags(&self) -> u32 {
        self.flags.load(AtomicOrdering::Acquire)
    }

    #[inline(always)]
    pub(crate) fn has_flag(&self, flag: u32) -> bool {
        let ordering = if flag_transition_is_synchronized(flag) {
            AtomicOrdering::Acquire
        } else {
            AtomicOrdering::Relaxed
        };
        self.flags.load(ordering) & flag != 0
    }

    #[inline(always)]
    #[cfg(test)]
    pub(crate) fn store_flags(&self, value: u32) {
        self.refcount_custody_before(value);
        let previous = self.flags.load(AtomicOrdering::Acquire);
        self.flags.store(value, AtomicOrdering::Release);
        self.refcount_custody_after(value, previous, value);
    }

    #[inline(always)]
    pub(crate) fn fetch_or_flags(&self, value: u32) -> u32 {
        self.refcount_custody_before(value);
        let previous = if flag_transition_is_synchronized(value) {
            self.flags.update_synchronized(value, 0)
        } else {
            self.flags.update_relaxed(value, 0)
        };
        self.refcount_custody_after(value, previous, previous | value);
        previous
    }

    /// Record that the object holds a heap reference
    /// (`HEADER_FLAG_CONTAINS_REFS`). Under the GIL a set flag
    /// costs one load and no read-modify-write; a free-threaded build always
    /// ORs, since another thread may clear the flag between a load and a store.
    #[inline(always)]
    pub(crate) fn mark_contains_refs(&self) {
        #[cfg(not(feature = "free-threaded"))]
        if self.has_flag(HEADER_FLAG_CONTAINS_REFS) {
            return;
        }
        self.fetch_or_flags(HEADER_FLAG_CONTAINS_REFS);
    }

    #[inline(always)]
    pub(crate) fn fetch_and_flags(&self, value: u32) -> u32 {
        let clear = !value;
        let previous = if flag_transition_is_synchronized(clear) {
            self.flags.update_synchronized(0, clear)
        } else {
            self.flags.update_relaxed(0, clear)
        };
        self.refcount_custody_after(0, previous, previous & value);
        previous
    }

    #[inline(always)]
    pub(crate) fn compare_exchange_synchronized_flags(
        &self,
        current: u32,
        new: u32,
    ) -> Result<u32, u32> {
        let set = new & !current;
        self.refcount_custody_before(set);
        let result = self.flags.compare_exchange(
            current,
            new,
            AtomicOrdering::AcqRel,
            AtomicOrdering::Acquire,
        );
        match result {
            Ok(previous) => self.refcount_custody_after(set, previous, new),
            // A failed publication may have entered custody for a flag that
            // never appeared: settle against the observed word.
            Err(observed) => self.refcount_custody_after(0, set | observed, observed),
        }
        result
    }

    /// Atomically apply one coherent flag-state transition. Callers that move
    /// between states (not merely publish a sticky bit) must use this instead
    /// of independent clear/set operations, so lock-free readers never observe
    /// a torn intermediate state.
    #[inline(always)]
    pub(crate) fn update_flags(&self, set: u32, clear: u32) -> u32 {
        self.refcount_custody_before(set);
        let previous = if flag_transition_is_synchronized(set | clear) {
            self.flags.update_synchronized(set, clear)
        } else {
            self.flags.update_relaxed(set, clear)
        };
        self.refcount_custody_after(set, previous, (previous | set) & !clear);
        previous
    }

    /// Clear and return the selected bits as one indivisible consume action.
    #[inline(always)]
    pub(crate) fn take_flags(&self, selected: u32) -> u32 {
        self.fetch_and_flags(!selected) & selected
    }

    /// Publish `set` only while every `forbidden` bit remains clear. The
    /// predicate and publication share one CAS, closing check-then-set races at
    /// terminal lifetime boundaries.
    #[inline(always)]
    pub(crate) fn try_set_flags_unless(&self, set: u32, forbidden: u32) -> bool {
        let mut observed = self.load_synchronized_flags();
        loop {
            if observed & forbidden != 0 {
                return false;
            }
            let updated = observed | set;
            if updated == observed {
                return true;
            }
            match self.compare_exchange_synchronized_flags(observed, updated) {
                Ok(_) => return true,
                Err(actual) => observed = actual,
            }
        }
    }

    #[inline(always)]
    pub(crate) fn gc_publish_initialized(&self) {
        self.flags.publish_initialized();
    }

    #[inline(always)]
    pub(crate) fn gc_is_published(&self) -> bool {
        self.flags.is_published()
    }
}

const _: () = {
    assert!(std::mem::offset_of!(MoltHeader, flags) == 8);
};

/// Eight-byte auxiliary storage that is atomic on native free-thread-capable
/// targets and a zero-overhead `Cell` on wasm32's single-threaded runtime.
#[cfg(not(target_arch = "wasm32"))]
#[repr(transparent)]
pub struct MoltAuxWord(AtomicU64);

#[cfg(target_arch = "wasm32")]
#[repr(transparent)]
pub struct MoltAuxWord(Cell<u64>);

impl MoltAuxWord {
    /// The word's address, for storage that compiled code also writes (a
    /// stateful frame record's header).
    #[inline]
    pub const fn as_ptr(&self) -> *mut u64 {
        self.0.as_ptr()
    }

    #[inline]
    pub const fn new(value: u64) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self(AtomicU64::new(value))
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self(Cell::new(value))
        }
    }

    #[inline]
    pub fn load(&self, order: AtomicOrdering) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.0.load(order)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = order;
            self.0.get()
        }
    }

    #[inline]
    pub fn store(&self, value: u64, order: AtomicOrdering) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.0.store(value, order);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = order;
            self.0.set(value);
        }
    }

    #[inline]
    pub fn swap(&self, value: u64, order: AtomicOrdering) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.0.swap(value, order)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = order;
            self.0.replace(value)
        }
    }

    #[inline]
    pub fn compare_exchange(
        &self,
        current: u64,
        new: u64,
        success: AtomicOrdering,
        failure: AtomicOrdering,
    ) -> Result<u64, u64> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.0.compare_exchange(current, new, success, failure)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (success, failure);
            let observed = self.0.get();
            if observed == current {
                self.0.set(new);
                Ok(observed)
            } else {
                Err(observed)
            }
        }
    }

    #[inline]
    pub fn fetch_or(&self, value: u64, order: AtomicOrdering) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.0.fetch_or(value, order)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = order;
            let old = self.0.get();
            self.0.set(old | value);
            old
        }
    }

    #[inline]
    pub fn try_update<F>(
        &self,
        set_order: AtomicOrdering,
        fetch_order: AtomicOrdering,
        f: F,
    ) -> Result<u64, u64>
    where
        F: FnMut(u64) -> Option<u64>,
    {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.0.try_update(set_order, fetch_order, f)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (set_order, fetch_order);
            let mut f = f;
            let old = self.0.get();
            if let Some(new) = f(old) {
                self.0.set(new);
                Ok(old)
            } else {
                Err(old)
            }
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<MoltAuxWord>() == std::mem::size_of::<u64>());
    assert!(std::mem::align_of::<MoltAuxWord>() == std::mem::align_of::<u64>());
};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PtrSlot(pub(crate) *mut u8);

// Raw pointers are guarded by locks; it is safe to share slots across threads.
unsafe impl Send for PtrSlot {}
unsafe impl Sync for PtrSlot {}

#[repr(C)]
pub(crate) struct Buffer2D {
    pub(crate) rows: u64,
    pub(crate) cols: u64,
    pub(crate) data: buffer2d::Buffer2DStorage,
}

/// Ownership of a memoryview descriptor, carried in the existing status byte.
/// Callback descendants retain their root as an ordinary GC edge; that edge
/// neither extends the caller's export nor prevents explicit root.release().
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoryViewKind {
    Ordinary,
    RestrictedRelease,
    CallbackRoot,
    CallbackExpired,
    CallbackDerived,
    RestrictedCallbackRoot,
    RestrictedCallbackExpired,
    RestrictedCallbackDerived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoryViewScope {
    Independent,
    Root,
    Expired,
    Derived,
}

impl MemoryViewKind {
    pub(crate) fn scope(self) -> MemoryViewScope {
        match self {
            Self::Ordinary | Self::RestrictedRelease => MemoryViewScope::Independent,
            Self::CallbackRoot | Self::RestrictedCallbackRoot => MemoryViewScope::Root,
            Self::CallbackExpired | Self::RestrictedCallbackExpired => MemoryViewScope::Expired,
            Self::CallbackDerived | Self::RestrictedCallbackDerived => MemoryViewScope::Derived,
        }
    }

    pub(crate) fn restricted(self) -> bool {
        matches!(
            self,
            Self::RestrictedRelease
                | Self::RestrictedCallbackRoot
                | Self::RestrictedCallbackExpired
                | Self::RestrictedCallbackDerived
        )
    }

    pub(crate) fn restrict(self) -> Self {
        match self.scope() {
            MemoryViewScope::Independent => Self::RestrictedRelease,
            MemoryViewScope::Root => Self::RestrictedCallbackRoot,
            MemoryViewScope::Expired => Self::RestrictedCallbackExpired,
            MemoryViewScope::Derived => Self::RestrictedCallbackDerived,
        }
    }

    pub(crate) fn expire(self) -> Self {
        debug_assert_eq!(self.scope(), MemoryViewScope::Root);
        if self.restricted() {
            Self::RestrictedCallbackExpired
        } else {
            Self::CallbackExpired
        }
    }
}

#[repr(C)]
pub(crate) struct MemoryView {
    pub(crate) owner_bits: u64,
    pub(crate) base_bits: u64,
    pub(crate) data: *mut u8,
    pub(crate) offset: isize,
    pub(crate) len: usize,
    pub(crate) itemsize: usize,
    pub(crate) stride: isize,
    pub(crate) readonly: u8,
    pub(crate) ndim: u8,
    pub(crate) released: u8,
    pub(crate) kind: MemoryViewKind,
    pub(crate) _pad: [u8; 4],
    pub(crate) format_bits: u64,
    pub(crate) shape_ptr: *mut crate::object::molt_vec::MoltVec<isize>,
    pub(crate) strides_ptr: *mut crate::object::molt_vec::MoltVec<isize>,
    pub(crate) exports: buffer_exports::BufferExports,
    pub(crate) native_lease: Option<crate::object::foreign::RuntimeBufferLease>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoryViewFormatKind {
    Signed,
    Unsigned,
    Float,
    Bool,
    Char,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MemoryViewFormat {
    pub(crate) code: u8,
    pub(crate) itemsize: usize,
    pub(crate) kind: MemoryViewFormatKind,
}

pub(crate) enum MoltFileBackend {
    File(std::fs::File),
    Memory(MoltMemoryBackend),
    Text(MoltTextBackend),
}

pub(crate) struct MoltMemoryBackend {
    pub(crate) pos: usize,
}

pub(crate) struct MoltTextBackend {
    pub(crate) data: Vec<char>,
    pub(crate) pos: usize,
}

pub(crate) struct MoltFileState {
    pub(crate) backend: Mutex<Option<MoltFileBackend>>,
    #[cfg(windows)]
    pub(crate) crt_fd: Mutex<Option<i64>>,
    /// The backend wraps a descriptor that this state borrows: a WASI
    /// standard stream (WASI has no `dup`, so it wraps the host's fds 0-2) or
    /// a descriptor passed to `open(fd, closefd=False)`. Releasing the state
    /// leaves the descriptor open, as CPython's `FileIO` does.
    pub(crate) host_descriptor: bool,
}

impl Drop for MoltFileState {
    fn drop(&mut self) {
        // Explicit close consumes this same owner. Failed construction may
        // retire the state before a Python handle can perform that close.
        #[cfg(windows)]
        {
            let fd = match self.crt_fd.get_mut() {
                Ok(fd) => fd.take(),
                Err(poisoned) => poisoned.into_inner().take(),
            };
            if let Some(fd) = fd
                && !self.host_descriptor
            {
                unsafe {
                    libc::close(fd as libc::c_int);
                }
            }
            // The File owns a private duplicate of the descriptor's OS handle
            // (`file_from_fd`), so it drops with this state either way.
        }
        #[cfg(not(windows))]
        if self.host_descriptor {
            let backend = match self.backend.get_mut() {
                Ok(backend) => backend.take(),
                Err(poisoned) => poisoned.into_inner().take(),
            };
            if let Some(MoltFileBackend::File(file)) = backend {
                // Release the wrapper without closing the borrowed descriptor.
                std::mem::forget(file);
            }
        }
    }
}

/// Allocated only for a buffered stream whose raw operation may execute Python.
/// Python values stay in the handle's traced edges, not in the synchronization owner.
pub(crate) struct BufferedOperation {
    pub(crate) owner: std::sync::Mutex<BufferedOperationOwner>,
    pub(crate) ready: std::sync::Condvar,
}

#[derive(Default)]
pub(crate) struct BufferedOperationOwner {
    pub(crate) thread: u64,
    // Observable pending bytes while the operation temporarily owns write_buf.
    pub(crate) pending: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileAttachment {
    Uninitialized,
    Attached,
    Detached,
}

pub(crate) struct MoltFileHandle {
    pub(crate) buffered_operation: Option<Arc<BufferedOperation>>,
    // Last proven raw position; readers advance it through actual raw reads.
    pub(crate) buffered_raw_position: Option<i64>,
    // One Python dictionary owner shared by every native IO handle family.
    pub(crate) dict_bits: u64,
    pub(crate) state: Option<Arc<MoltFileState>>,
    pub(crate) readable: bool,
    pub(crate) writable: bool,
    pub(crate) text: bool,
    pub(crate) closefd: bool,
    pub(crate) owns_fd: bool,
    pub(crate) closed: bool,
    pub(crate) attachment: FileAttachment,
    pub(crate) line_buffering: bool,
    pub(crate) write_through: bool,
    pub(crate) buffer_size: i64,
    pub(crate) name_bits: u64,
    pub(crate) mode: String,
    pub(crate) encoding: Option<String>,
    pub(crate) encoding_original: Option<String>,
    pub(crate) text_bom_seen: bool,
    pub(crate) text_bom_written: bool,
    pub(crate) errors: Option<String>,
    pub(crate) newline: Option<String>,
    pub(crate) buffer_bits: u64,
    pub(crate) pending_byte: Option<u8>,
    pub(crate) text_pending_bytes: Vec<u8>,
    pub(crate) text_pending_text: Vec<u8>,
    pub(crate) mem_bits: u64,
    pub(crate) read_buf: Vec<u8>,
    pub(crate) read_pos: usize,
    pub(crate) write_buf: Vec<u8>,
    pub(crate) write_start: usize,
    pub(crate) newlines_mask: u8,
    pub(crate) newlines_len: u8,
    pub(crate) newlines_seen: [u8; 3],
}

pub(crate) const NEWLINE_KIND_LF: u8 = 1;
pub(crate) const NEWLINE_KIND_CR: u8 = 1 << 1;
pub(crate) const NEWLINE_KIND_CRLF: u8 = 1 << 2;

pub(crate) const HEADER_FLAG_HAS_PTRS: u32 = molt_codegen_abi::HEADER_FLAG_HAS_PTRS;
/// Transient internal finalizer/weakref pin. Non-owning registries must not
/// upgrade this pin into an external owner; ordinary owned resurrection remains
/// legal until death commits with `DEALLOCATING`.
pub(crate) const HEADER_FLAG_REVIVAL_WINDOW: u32 = 1 << 1;
/// A native coroutine's body runs (`cr_running`). A generator keeps its whole
/// frame state in its control region's state word instead.
pub(crate) const HEADER_FLAG_CORO_RUNNING: u32 = 1 << 2;
/// A native coroutine's body has run at least once.
pub(crate) const HEADER_FLAG_CORO_STARTED: u32 = 1 << 3;
pub(crate) const HEADER_FLAG_SPAWN_RETAIN: u32 = molt_codegen_abi::HEADER_FLAG_SPAWN_RETAIN;
pub(crate) const HEADER_FLAG_CANCEL_PENDING: u32 = 1 << 5;
pub(crate) const HEADER_FLAG_BLOCK_ON: u32 = 1 << 6;
pub(crate) const HEADER_FLAG_TASK_QUEUED: u32 = 1 << 7;
pub(crate) const HEADER_FLAG_TASK_RUNNING: u32 = 1 << 8;
pub(crate) const HEADER_FLAG_TASK_WAKE_PENDING: u32 = 1 << 9;
pub(crate) const HEADER_FLAG_TASK_DONE: u32 = 1 << 10;
/// The allocation reserved a GC head (`gc::GC_HEAD_BYTES`) before this header: the
/// word that records the object's collector membership. Set once, before
/// publication, by the allocator, and read by tracking and by deallocation.
pub(crate) const HEADER_FLAG_GC_HEAD: u32 = molt_codegen_abi::HEADER_FLAG_GC_HEAD;
pub(crate) const HEADER_FLAG_COROUTINE: u32 = 1 << 12;
/// Runtime-owned storage whose identity must never escape through public heap
/// introspection. Set while unpublished and retained for the object's lifetime;
/// internal RC and cycle traversal still observe every owned edge.
pub(crate) const HEADER_FLAG_INTERNAL_OWNER: u32 = 1 << 13;

#[inline]
pub(crate) unsafe fn object_is_internal_owner(ptr: *mut u8) -> bool {
    let flags = unsafe { (*header_from_obj_ptr(ptr)).load_synchronized_flags() };
    flags & HEADER_FLAG_INTERNAL_OWNER != 0
}

/// This allocation contributes to generation-0 allocation accounting. Membership
/// may change and payload/class edges may be cleared while this lifetime claim
/// remains set; terminal retirement consumes it exactly once.
pub(crate) const HEADER_FLAG_GC_ACCOUNTED: u32 = molt_codegen_abi::HEADER_FLAG_GC_ACCOUNTED;
// CPython-like "immortal" objects: refcount ops are skipped and the object is never freed.
// Use this only for runtime singletons/cached builtin callables.
pub(crate) const HEADER_FLAG_IMMORTAL: u32 = molt_codegen_abi::HEADER_FLAG_IMMORTAL;
// Ensure __del__ runs at most once even if the object resurrects itself.
pub(crate) const HEADER_FLAG_FINALIZER_RAN: u32 = 1 << 16;
// String content is an ASCII identifier stored in the global intern pool.
// Objects with this flag are also immortal (never freed).
pub(crate) const HEADER_FLAG_INTERNED: u32 = 1 << 17;
/// Internal class field-offset dictionaries become immutable at class seal.
pub(crate) const HEADER_FLAG_FROZEN_LAYOUT_MAP: u32 = 1 << 18;
/// Container (list, tuple, dict, set) has at least one element that is a heap
/// pointer (TAG_PTR).  When this flag is clear, `dec_ref` cleanup can skip
/// iterating over elements because they are all primitives (int/float/bool/None).
pub(crate) const HEADER_FLAG_CONTAINS_REFS: u32 = molt_codegen_abi::HEADER_FLAG_CONTAINS_REFS;

/// Compiler-owned boxed-word allocation (`molt_alloc` or its scalar arena
/// form). A classless, otherwise unshaped payload owns every boxed field; this
/// is not an arbitrary-byte malloc contract. Class-shaped instances retain
/// their sealed physical layout and task payloads retain their task shape.
pub(crate) const HEADER_FLAG_RAW_ALLOC: u32 = 1 << 20;

/// Storage belongs to a caller-managed scope (arena or native frame). Ordinary
/// refcounts and terminal edge destruction still apply; only backing storage
/// reclamation/accounting belongs to the scope. Every owner must be released
/// before the scope ends. Scoped storage is not an immortal Python lifetime.
pub(crate) const HEADER_FLAG_SCOPED: u32 = molt_codegen_abi::HEADER_FLAG_SCOPED;

/// `TYPE_ID_TYPE` metadata bit: this class's own namespace declares `__del__`.
/// Inherited eligibility is projected from current MRO declaration bits.
pub(crate) const HEADER_FLAG_CLASS_DECLARES_FINALIZER: u32 = 1 << 22;
/// `TYPE_ID_OBJECT` meaning of bit 22: the instance has had an instance
/// dictionary (sticky). Compiled field reads and stores test it
/// (`molt_codegen_abi::field_slot`). Instances and classes are disjoint
/// kinds, and every reader of either meaning tests the type id first.
pub(crate) use molt_codegen_abi::HEADER_FLAG_HAS_INSTANCE_DICT;
const _: () = assert!(
    HEADER_FLAG_HAS_INSTANCE_DICT == HEADER_FLAG_CLASS_DECLARES_FINALIZER
        && TYPE_ID_OBJECT != TYPE_ID_TYPE,
    "the instance-dictionary bit is the TYPE_ID_OBJECT meaning of the class finalizer bit",
);

/// `TYPE_ID_FUNCTION` metadata bit: raw positional calls must route through the
/// argument binder before any fixed-arity ABI call. This is set for functions
/// with keyword-only params/defaults, `*args`, `**kwargs`, or a builtin bind
/// kind, and lets native inline probes reject complex call shapes with one
/// header-flag test.
pub(crate) const HEADER_FLAG_FUNC_REQUIRES_BINDER: u32 = 1 << 23;

/// `TYPE_ID_FUNCTION` metadata bit: this function object is a C-extension
/// trampoline whose C ABI convention owns arity validation.
pub(crate) const HEADER_FLAG_FUNC_VARIADIC_TRAMPOLINE: u32 = 1 << 26;
/// Transient stop-the-world cycle collector candidate bit.
pub(crate) const HEADER_FLAG_GC_COLLECTING: u32 = 1 << 25;
/// A canonical CPython ABI view exists for this heap object. This is the
/// lock-free negative membership authority for ordinary runtime RC/GC paths.
pub(crate) use molt_codegen_abi::HEADER_FLAG_HAS_ABI_VIEW;
/// This object is itself a registered weakref and owns its callback edge in
/// the runtime registry. The Python shim carries no duplicate lifetime state.
/// Transient cycle-collector pin for an ABI-rooted candidate.
pub(crate) const HEADER_FLAG_GC_PINNED: u32 = 1 << 28;
pub(crate) const HEADER_FLAG_GC_UNPUBLISHED: u32 = molt_codegen_abi::HEADER_FLAG_GC_UNPUBLISHED;
/// Terminal lifetime state: the object is untracked and every externally
/// discoverable sidecar is being detached before any child edge is released.
pub(crate) use molt_codegen_abi::HEADER_FLAG_DEALLOCATING;

/// Lifetime-boundary bit: this object has had at least one weakref registered.
/// It gates the finalizer resurrection window and subsequent weakref detach.
/// Once `__del__` declines to resurrect, DEALLOCATING is published before the
/// weakrefs are cleared: callbacks observe a dead referent and cannot reopen
/// ownership. The sticky bit preserves a zero-lock negative path for objects
/// that never participated in weakref state.
pub(crate) const HEADER_FLAG_HAS_WEAKREF: u32 = molt_codegen_abi::HEADER_FLAG_HAS_WEAKREF;
/// Marks weak-reference objects themselves, distinct from referents whose
/// sticky `HAS_WEAKREF` bit opens the finalization window.
pub(crate) const HEADER_FLAG_IS_WEAKREF: u32 = 1 << 31;

// Keep every persistent and transient lifetime bit in this single registry and
// fail compilation on any future collision. Cold type policy intentionally
// lives in the type payload rather than consuming hot RC/GC header capacity.
const HEADER_FLAG_REGISTRY: [u32; 32] = [
    HEADER_FLAG_HAS_PTRS,
    HEADER_FLAG_REVIVAL_WINDOW,
    HEADER_FLAG_CORO_RUNNING,
    HEADER_FLAG_CORO_STARTED,
    HEADER_FLAG_SPAWN_RETAIN,
    HEADER_FLAG_CANCEL_PENDING,
    HEADER_FLAG_BLOCK_ON,
    HEADER_FLAG_TASK_QUEUED,
    HEADER_FLAG_TASK_RUNNING,
    HEADER_FLAG_TASK_WAKE_PENDING,
    HEADER_FLAG_TASK_DONE,
    HEADER_FLAG_GC_HEAD,
    HEADER_FLAG_COROUTINE,
    HEADER_FLAG_INTERNAL_OWNER,
    HEADER_FLAG_GC_ACCOUNTED,
    HEADER_FLAG_IMMORTAL,
    HEADER_FLAG_FINALIZER_RAN,
    HEADER_FLAG_INTERNED,
    HEADER_FLAG_FROZEN_LAYOUT_MAP,
    HEADER_FLAG_CONTAINS_REFS,
    HEADER_FLAG_RAW_ALLOC,
    HEADER_FLAG_SCOPED,
    HEADER_FLAG_CLASS_DECLARES_FINALIZER,
    HEADER_FLAG_FUNC_REQUIRES_BINDER,
    HEADER_FLAG_HAS_WEAKREF,
    HEADER_FLAG_GC_COLLECTING,
    HEADER_FLAG_FUNC_VARIADIC_TRAMPOLINE,
    HEADER_FLAG_HAS_ABI_VIEW,
    HEADER_FLAG_GC_PINNED,
    HEADER_FLAG_GC_UNPUBLISHED,
    HEADER_FLAG_DEALLOCATING,
    HEADER_FLAG_IS_WEAKREF,
];

const _: () = {
    let mut i = 0;
    while i < HEADER_FLAG_REGISTRY.len() {
        assert!(HEADER_FLAG_REGISTRY[i].count_ones() == 1);
        let mut j = i + 1;
        while j < HEADER_FLAG_REGISTRY.len() {
            assert!(HEADER_FLAG_REGISTRY[i] & HEADER_FLAG_REGISTRY[j] == 0);
            j += 1;
        }
        i += 1;
    }
};

const CLASS_POLICY_NOT_BASE: u64 = 1;
const CLASS_POLICY_IMMUTABLE: u64 = 1 << 1;
const CLASS_POLICY_INSTANCE_KIND_EXPLICIT: u64 = 1 << 2;
const CLASS_POLICY_INSTANCE_SHAPE_EXPLICIT: u64 = 1 << 3;
const CLASS_POLICY_DEFINITION_FINISHED: u64 = 1 << 4;
const CLASS_POLICY_EXCEPTION_LAYOUT_EXPLICIT: u64 = 1 << 5;
const CLASS_POLICY_DEFINITION_FINISHING: u64 = 1 << 6;
const CLASS_POLICY_RUNTIME_RETIRING: u64 = 1 << 7;
const CLASS_POLICY_INSTANCE_SHAPE_SHIFT: u32 = 8;
const CLASS_POLICY_INSTANCE_SHAPE_MASK: u64 =
    (u16::MAX as u64) << CLASS_POLICY_INSTANCE_SHAPE_SHIFT;
const CLASS_POLICY_EXCEPTION_LAYOUT_SHIFT: u32 = 24;
const CLASS_POLICY_EXCEPTION_LAYOUT_MASK: u64 =
    (u8::MAX as u64) << CLASS_POLICY_EXCEPTION_LAYOUT_SHIFT;
const CLASS_POLICY_INSTANCE_KIND_SHIFT: u32 = molt_codegen_abi::CLASS_POLICY_INSTANCE_KIND_SHIFT;
const CLASS_POLICY_INSTANCE_KIND_MASK: u64 = (u32::MAX as u64) << CLASS_POLICY_INSTANCE_KIND_SHIFT;
const CLASS_POLICY_WORD_OFFSET: usize = molt_codegen_abi::CLASS_POLICY_WORD_OFFSET as usize;

#[inline]
unsafe fn class_policy_word<'a>(class_ptr: *mut u8) -> &'a MoltAuxWord {
    // TYPE_ID_TYPE payloads reserve this naturally aligned word exclusively
    // for monotonic class policy. Atomic publication keeps this boundary valid
    // when type reads become GIL-free; policy never pollutes the hot RC/GC word.
    unsafe { &*(class_ptr.add(CLASS_POLICY_WORD_OFFSET) as *const MoltAuxWord) }
}

pub(crate) use molt_runtime_core::{
    ObjectShapeId, ObjectShapeLifecycleFamily, ObjectShapeResourceSlot, object_shape_is_task,
    object_shape_lifecycle_family, object_shape_resource_slot,
};

#[inline]
pub(crate) unsafe fn class_instance_shape_id(class_ptr: *mut u8) -> ObjectShapeId {
    let word = unsafe { class_policy_word(class_ptr).load(AtomicOrdering::Acquire) };
    let encoded =
        ((word & CLASS_POLICY_INSTANCE_SHAPE_MASK) >> CLASS_POLICY_INSTANCE_SHAPE_SHIFT) as u16;
    ObjectShapeId::from_u16(encoded).expect("corrupt class instance-shape policy")
}

/// Install the payload shape owned by instances of a runtime-created class.
/// The shape is immutable once selected; a conflicting second writer is an
/// invariant violation rather than a compatibility lane.
pub(crate) unsafe fn class_set_instance_shape_id(class_ptr: *mut u8, shape: ObjectShapeId) -> bool {
    if class_ptr.is_null() || unsafe { object_type_id(class_ptr) } != TYPE_ID_TYPE {
        return false;
    }
    let encoded = (shape as u64) << CLASS_POLICY_INSTANCE_SHAPE_SHIFT;
    unsafe {
        class_policy_word(class_ptr)
            .try_update(AtomicOrdering::AcqRel, AtomicOrdering::Acquire, |word| {
                let current = word & CLASS_POLICY_INSTANCE_SHAPE_MASK;
                (current == 0 || current == encoded).then_some(
                    (word & !CLASS_POLICY_INSTANCE_SHAPE_MASK)
                        | encoded
                        | CLASS_POLICY_INSTANCE_SHAPE_EXPLICIT,
                )
            })
            .is_ok()
    }
}

pub(crate) unsafe fn class_can_inherit_instance_shape_id(
    class_ptr: *mut u8,
    inherited: ObjectShapeId,
) -> bool {
    let word = unsafe { class_policy_word(class_ptr).load(AtomicOrdering::Acquire) };
    let current =
        ((word & CLASS_POLICY_INSTANCE_SHAPE_MASK) >> CLASS_POLICY_INSTANCE_SHAPE_SHIFT) as u16;
    if inherited == ObjectShapeId::Plain {
        current == 0 || word & CLASS_POLICY_INSTANCE_SHAPE_EXPLICIT != 0
    } else {
        current == 0 || current == inherited as u16
    }
}

pub(crate) unsafe fn class_inherit_instance_shape_id(
    class_ptr: *mut u8,
    inherited: ObjectShapeId,
) -> bool {
    let encoded = (inherited as u64) << CLASS_POLICY_INSTANCE_SHAPE_SHIFT;
    unsafe {
        class_policy_word(class_ptr)
            .try_update(AtomicOrdering::AcqRel, AtomicOrdering::Acquire, |word| {
                let current = word & CLASS_POLICY_INSTANCE_SHAPE_MASK;
                let explicit = word & CLASS_POLICY_INSTANCE_SHAPE_EXPLICIT != 0;
                if inherited == ObjectShapeId::Plain {
                    return (current == 0 || explicit).then_some(word);
                }
                (current == 0 || current == encoded)
                    .then_some((word & !CLASS_POLICY_INSTANCE_SHAPE_MASK) | encoded)
            })
            .is_ok()
    }
}

/// Immutable builtin-exception physical root carried by the class itself.
/// This byte is read on every exception allocation, so it lives in the atomic
/// class policy word rather than a name lookup or side registry.
#[inline]
pub(crate) unsafe fn class_exception_layout_root(
    class_ptr: *mut u8,
) -> molt_obj_model::ExceptionLayoutRoot {
    let word = unsafe { class_policy_word(class_ptr).load(AtomicOrdering::Acquire) };
    let encoded =
        ((word & CLASS_POLICY_EXCEPTION_LAYOUT_MASK) >> CLASS_POLICY_EXCEPTION_LAYOUT_SHIFT) as u8;
    molt_obj_model::ExceptionLayoutRoot::from_u8(encoded)
        .expect("corrupt class exception-layout policy")
}

/// Seed a concrete builtin root before base/MRO publication. A conflicting
/// writer is an invariant violation; aliases share the already-seeded class.
pub(crate) unsafe fn class_set_exception_layout_root(
    class_ptr: *mut u8,
    root: molt_obj_model::ExceptionLayoutRoot,
) -> bool {
    if root == molt_obj_model::ExceptionLayoutRoot::Base
        || class_ptr.is_null()
        || unsafe { object_type_id(class_ptr) } != TYPE_ID_TYPE
    {
        return false;
    }
    let encoded = (root as u64) << CLASS_POLICY_EXCEPTION_LAYOUT_SHIFT;
    unsafe {
        class_policy_word(class_ptr)
            .try_update(AtomicOrdering::AcqRel, AtomicOrdering::Acquire, |word| {
                let current = word & CLASS_POLICY_EXCEPTION_LAYOUT_MASK;
                (current == 0 || current == encoded).then_some(
                    (word & !CLASS_POLICY_EXCEPTION_LAYOUT_MASK)
                        | encoded
                        | CLASS_POLICY_EXCEPTION_LAYOUT_EXPLICIT,
                )
            })
            .is_ok()
    }
}

pub(crate) unsafe fn class_can_inherit_exception_layout_root(
    class_ptr: *mut u8,
    inherited: molt_obj_model::ExceptionLayoutRoot,
) -> bool {
    let word = unsafe { class_policy_word(class_ptr).load(AtomicOrdering::Acquire) };
    let current = word & CLASS_POLICY_EXCEPTION_LAYOUT_MASK;
    let encoded = (inherited as u64) << CLASS_POLICY_EXCEPTION_LAYOUT_SHIFT;
    if inherited == molt_obj_model::ExceptionLayoutRoot::Base {
        current == 0 || word & CLASS_POLICY_EXCEPTION_LAYOUT_EXPLICIT != 0
    } else {
        current == 0 || current == encoded
    }
}

pub(crate) unsafe fn class_inherit_exception_layout_root(
    class_ptr: *mut u8,
    inherited: molt_obj_model::ExceptionLayoutRoot,
) -> bool {
    let encoded = (inherited as u64) << CLASS_POLICY_EXCEPTION_LAYOUT_SHIFT;
    unsafe {
        class_policy_word(class_ptr)
            .try_update(AtomicOrdering::AcqRel, AtomicOrdering::Acquire, |word| {
                let current = word & CLASS_POLICY_EXCEPTION_LAYOUT_MASK;
                let explicit = word & CLASS_POLICY_EXCEPTION_LAYOUT_EXPLICIT != 0;
                if inherited == molt_obj_model::ExceptionLayoutRoot::Base {
                    return (current == 0 || explicit).then_some(if explicit {
                        word
                    } else {
                        word & !CLASS_POLICY_EXCEPTION_LAYOUT_MASK
                    });
                }
                (current == 0 || current == encoded)
                    .then_some((word & !CLASS_POLICY_EXCEPTION_LAYOUT_MASK) | encoded)
            })
            .is_ok()
    }
}

#[inline]
unsafe fn class_add_policy(class_ptr: *mut u8, policy: u64) {
    unsafe {
        class_policy_word(class_ptr).fetch_or(policy, AtomicOrdering::AcqRel);
    }
}

#[inline]
unsafe fn class_has_policy(class_ptr: *mut u8, policy: u64) -> bool {
    unsafe { class_policy_word(class_ptr).load(AtomicOrdering::Acquire) & policy != 0 }
}

struct ClassDefinitionFinishGuard<'a> {
    policy: &'a MoltAuxWord,
    active: bool,
}

impl<'a> ClassDefinitionFinishGuard<'a> {
    fn begin(policy: &'a MoltAuxWord) -> Self {
        policy.fetch_or(CLASS_POLICY_DEFINITION_FINISHING, AtomicOrdering::AcqRel);
        Self {
            policy,
            active: true,
        }
    }

    fn complete(mut self) {
        // Publish success and retire in-progress state in one transition. The
        // typed word preserves unrelated policy bits on both native and WASM.
        let _ = self
            .policy
            .try_update(AtomicOrdering::AcqRel, AtomicOrdering::Acquire, |word| {
                Some((word | CLASS_POLICY_DEFINITION_FINISHED) & !CLASS_POLICY_DEFINITION_FINISHING)
            });
        self.active = false;
    }
}

impl Drop for ClassDefinitionFinishGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ =
                self.policy
                    .try_update(AtomicOrdering::AcqRel, AtomicOrdering::Acquire, |word| {
                        Some(word & !CLASS_POLICY_DEFINITION_FINISHING)
                    });
        }
    }
}

#[inline]
pub(crate) unsafe fn class_instance_type_id(class_ptr: *mut u8) -> u32 {
    let word = unsafe { class_policy_word(class_ptr).load(AtomicOrdering::Acquire) };
    let encoded = (word & CLASS_POLICY_INSTANCE_KIND_MASK) >> CLASS_POLICY_INSTANCE_KIND_SHIFT;
    if encoded == 0 {
        TYPE_ID_OBJECT
    } else {
        encoded as u32
    }
}

/// Whether this heap kind permits the shared Python class/slot/dict layout.
/// Allocation uses this generated policy. Live-object consumers must additionally
/// admit the immutable payload shape through `object_has_class_shape`.
#[inline]
pub(crate) fn heap_kind_has_class_shape(type_id: u32) -> bool {
    heap_shape_policy(type_id) == Some(HeapShapePolicy::Class)
}

/// Admit shared fields only when the immutable physical shape reserves them.
/// Logical class membership cannot turn a native payload word into a dictionary.
/// Native classes with real reserved tails remain admitted by generated policy.
/// Always inlined: cycle-collector traversal asks it once per visited list
/// and instance, and an outlined copy cost bench_gc_pressure 3.9%
/// instructions (2026-11-14).
#[inline(always)]
pub(crate) unsafe fn object_has_class_shape(ptr: *mut u8) -> bool {
    unsafe {
        heap_kind_has_class_shape(object_type_id(ptr)) && object_shape_id(ptr).has_class_fields()
    }
}

pub(crate) unsafe fn class_set_instance_type_id(class_ptr: *mut u8, type_id: u32) -> bool {
    if !heap_kind_has_class_shape(type_id)
        && native_instance::NativePayload::from_type_id(type_id).is_none()
    {
        return false;
    }
    let encoded = (type_id as u64) << CLASS_POLICY_INSTANCE_KIND_SHIFT;
    unsafe {
        class_policy_word(class_ptr)
            .try_update(AtomicOrdering::AcqRel, AtomicOrdering::Acquire, |word| {
                let current = word & CLASS_POLICY_INSTANCE_KIND_MASK;
                (current == 0 || current == encoded).then_some(
                    (word & !CLASS_POLICY_INSTANCE_KIND_MASK)
                        | encoded
                        | CLASS_POLICY_INSTANCE_KIND_EXPLICIT,
                )
            })
            .is_ok()
    }
}

pub(crate) unsafe fn class_inherit_instance_type_id(
    class_ptr: *mut u8,
    inherited_type_id: u32,
) -> bool {
    if !heap_kind_has_class_shape(inherited_type_id)
        && native_instance::NativePayload::from_type_id(inherited_type_id).is_none()
    {
        return false;
    }
    let inherited = (inherited_type_id as u64) << CLASS_POLICY_INSTANCE_KIND_SHIFT;
    unsafe {
        class_policy_word(class_ptr)
            .try_update(AtomicOrdering::AcqRel, AtomicOrdering::Acquire, |word| {
                let current = word & CLASS_POLICY_INSTANCE_KIND_MASK;
                let explicit = word & CLASS_POLICY_INSTANCE_KIND_EXPLICIT != 0;
                let current_type_id = if current == 0 {
                    TYPE_ID_OBJECT
                } else {
                    (current >> CLASS_POLICY_INSTANCE_KIND_SHIFT) as u32
                };
                if inherited_type_id == TYPE_ID_OBJECT {
                    return (current_type_id == TYPE_ID_OBJECT || explicit).then_some(word);
                }
                (current_type_id == TYPE_ID_OBJECT || current == inherited)
                    .then_some((word & !CLASS_POLICY_INSTANCE_KIND_MASK) | inherited)
            })
            .is_ok()
    }
}

pub(crate) unsafe fn class_can_inherit_instance_type_id(
    class_ptr: *mut u8,
    inherited_type_id: u32,
) -> bool {
    let word = unsafe { class_policy_word(class_ptr).load(AtomicOrdering::Acquire) };
    let current = word & CLASS_POLICY_INSTANCE_KIND_MASK;
    let current_type_id = if current == 0 {
        TYPE_ID_OBJECT
    } else {
        (current >> CLASS_POLICY_INSTANCE_KIND_SHIFT) as u32
    };
    if inherited_type_id == TYPE_ID_OBJECT {
        current_type_id == TYPE_ID_OBJECT || word & CLASS_POLICY_INSTANCE_KIND_EXPLICIT != 0
    } else {
        current_type_id == TYPE_ID_OBJECT || current_type_id == inherited_type_id
    }
}

pub(crate) unsafe fn class_set_not_base(_py: &PyToken<'_>, class_ptr: *mut u8) -> bool {
    crate::gil_assert();
    if class_ptr.is_null() || unsafe { object_type_id(class_ptr) } != TYPE_ID_TYPE {
        return false;
    }
    unsafe {
        class_add_policy(class_ptr, CLASS_POLICY_NOT_BASE);
    }
    true
}

pub(crate) unsafe fn class_is_not_base(_py: &PyToken<'_>, class_ptr: *mut u8) -> bool {
    crate::gil_assert();
    if class_ptr.is_null() || unsafe { object_type_id(class_ptr) } != TYPE_ID_TYPE {
        return false;
    }
    unsafe { class_has_policy(class_ptr, CLASS_POLICY_NOT_BASE) }
}

pub(crate) unsafe fn class_set_immutable(_py: &PyToken<'_>, class_ptr: *mut u8) -> bool {
    crate::gil_assert();
    if class_ptr.is_null() || unsafe { object_type_id(class_ptr) } != TYPE_ID_TYPE {
        return false;
    }
    unsafe {
        class_add_policy(class_ptr, CLASS_POLICY_IMMUTABLE);
    }
    true
}

pub(crate) unsafe fn class_is_immutable(_py: &PyToken<'_>, class_ptr: *mut u8) -> bool {
    crate::gil_assert();
    if class_ptr.is_null() || unsafe { object_type_id(class_ptr) } != TYPE_ID_TYPE {
        return false;
    }
    unsafe { class_has_policy(class_ptr, CLASS_POLICY_IMMUTABLE) }
}

/// Close new weak-reference admission for a runtime-owned canonical class.
/// This is not object death: shutdown callbacks may still read and retain the
/// pinned class until the shared retirement transaction detaches its identity.
pub(crate) unsafe fn class_begin_runtime_retirement(class_ptr: *mut u8) {
    crate::gil_assert();
    unsafe { class_add_policy(class_ptr, CLASS_POLICY_RUNTIME_RETIRING) };
}

pub(crate) unsafe fn class_is_runtime_retiring(class_ptr: *mut u8) -> bool {
    unsafe { class_has_policy(class_ptr, CLASS_POLICY_RUNTIME_RETIRING) }
}

pub(crate) unsafe fn class_definition_is_finished(class_ptr: *mut u8) -> bool {
    unsafe { class_has_policy(class_ptr, CLASS_POLICY_DEFINITION_FINISHED) }
}

// ---------------------------------------------------------------------------
// Header aux authority
// ---------------------------------------------------------------------------

pub(crate) const HEADER_AUX_KIND_NONE: u16 = molt_codegen_abi::HEADER_AUX_KIND_NONE;
pub(crate) const HEADER_AUX_KIND_CLASS_INLINE: u16 = molt_codegen_abi::HEADER_AUX_KIND_CLASS_INLINE;
pub(crate) const HEADER_AUX_KIND_STATE_INLINE: u16 = molt_codegen_abi::HEADER_AUX_KIND_STATE_INLINE;
pub(crate) const HEADER_AUX_KIND_SIDECAR: u16 = molt_codegen_abi::HEADER_AUX_KIND_SIDECAR;

#[inline]
const fn header_aux_storage_bytes(kind: u16) -> usize {
    if kind == HEADER_AUX_KIND_SIDECAR {
        aux_sidecar_size()
    } else {
        0
    }
}
pub(crate) const HEADER_CLASS_WORD_BORROWED: u64 = molt_codegen_abi::HEADER_CLASS_WORD_BORROWED;
pub(crate) const HEADER_CLASS_WORD_TAG_MASK: u64 = molt_codegen_abi::HEADER_CLASS_WORD_TAG_MASK;
pub(crate) const HEADER_CLASS_WORD_BITS_MASK: u64 = molt_codegen_abi::HEADER_CLASS_WORD_BITS_MASK;

#[derive(Clone, Copy, Debug)]
struct ObjectAuxSnapshot {
    kind: u16,
    word: u64,
}

/// Representation selected before GC tracking/publication. Constructors use
/// this when their future class/state/poll needs are known at allocation time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjectAuxPreselection {
    Default,
    ClassInline,
    StateInline,
    Sidecar,
}

#[inline]
unsafe fn header_aux_snapshot(header: *const MoltHeader) -> ObjectAuxSnapshot {
    unsafe {
        let kind = (*header).aux_kind;
        debug_assert!(matches!(
            kind,
            HEADER_AUX_KIND_NONE
                | HEADER_AUX_KIND_CLASS_INLINE
                | HEADER_AUX_KIND_STATE_INLINE
                | HEADER_AUX_KIND_SIDECAR
        ));
        ObjectAuxSnapshot {
            kind,
            word: (*header).aux.load(AtomicOrdering::Acquire),
        }
    }
}

#[inline]
unsafe fn object_aux_snapshot(data_ptr: *mut u8) -> ObjectAuxSnapshot {
    unsafe { header_aux_snapshot(header_from_obj_ptr(data_ptr)) }
}

#[inline]
unsafe fn sidecar_from_snapshot(snapshot: ObjectAuxSnapshot) -> &'static MoltAuxSidecar {
    debug_assert_eq!(snapshot.kind, HEADER_AUX_KIND_SIDECAR);
    unsafe { aux_sidecar_from_word(snapshot.word) }
}

/// Select the initial aux representation before allocation and publication.
fn initial_aux_kind(type_id: u32, size_class: u16, preselection: ObjectAuxPreselection) -> u16 {
    if size_class == 0
        || preselection == ObjectAuxPreselection::Sidecar
        || (preselection == ObjectAuxPreselection::Default
            && matches!(type_id, TYPE_ID_GENERATOR | TYPE_ID_ASYNC_GENERATOR))
    {
        HEADER_AUX_KIND_SIDECAR
    } else if preselection == ObjectAuxPreselection::ClassInline {
        HEADER_AUX_KIND_CLASS_INLINE
    } else if preselection == ObjectAuxPreselection::StateInline
        || (preselection == ObjectAuxPreselection::Default
            && matches!(type_id, TYPE_ID_STRING | TYPE_ID_BYTES | TYPE_ID_BYTEARRAY))
    {
        HEADER_AUX_KIND_STATE_INLINE
    } else {
        HEADER_AUX_KIND_NONE
    }
}

/// Publish the selected representation into a still-private header.
unsafe fn write_header_aux(header: *mut MoltHeader, kind: u16, word: u64) {
    unsafe {
        std::ptr::write(
            std::ptr::addr_of_mut!((*header).aux),
            MoltAuxWord::new(word),
        );
        (*header).aux_kind = kind;
    }
}

/// Upgrade an unpublished object to stable sidecar storage while preserving
/// any inline class or state word. Published callers must never use this: a
/// kind/address transition after publication would be a torn two-word update.
///
/// # Safety
/// `data_ptr` must refer to a live object that has not been published to any
/// reader, registry, container, GC traversal, or foreign ABI view.
#[must_use]
pub(crate) unsafe fn object_init_sidecar_unpublished(data_ptr: *mut u8) -> bool {
    unsafe {
        let header = header_from_obj_ptr(data_ptr);
        let snapshot = header_aux_snapshot(header);
        if snapshot.kind == HEADER_AUX_KIND_SIDECAR {
            return true;
        }
        let (class_edge, state) = match snapshot.kind {
            HEADER_AUX_KIND_CLASS_INLINE => (snapshot.word, 0),
            HEADER_AUX_KIND_STATE_INLINE => (0, snapshot.word as i64),
            HEADER_AUX_KIND_NONE => (0, 0),
            _ => unreachable!("validated aux kind"),
        };
        let Some(word) = alloc_aux_sidecar(class_edge, state, 0) else {
            return false;
        };
        (*header).aux.store(word, AtomicOrdering::Release);
        (*header).aux_kind = HEADER_AUX_KIND_SIDECAR;
        true
    }
}

/// Derive the total allocation size from a stable header snapshot. Oversized
/// objects carry their exact immutable size in their sidecar.
#[inline]
fn total_size_from_header_fields(size_class: u16, aux_kind: u16, aux_word: u64) -> usize {
    let sc = size_class as usize;
    if sc != 0 && sc < SIZE_CLASS_TABLE.len() {
        SIZE_CLASS_TABLE[sc]
    } else if aux_kind == HEADER_AUX_KIND_SIDECAR && aux_word != 0 {
        unsafe { aux_sidecar_from_word(aux_word) }.extended_size()
    } else {
        // Class-shaped native frame storage derives its extent from the sealed
        // class. It does not carry an allocator size class.
        0
    }
}

#[inline]
pub(crate) fn total_size_from_header(header: &MoltHeader, _data_ptr: *mut u8) -> usize {
    let snapshot = unsafe { header_aux_snapshot(header) };
    total_size_from_header_fields(header.size_class, snapshot.kind, snapshot.word)
}

/// One object allocation: `head_bytes` of GC head (zero or
/// [`gc::GC_HEAD_BYTES`]), then the header and payload, whose rounded extent
/// is `object_size` and whose size class the header records. `alloc_size`
/// covers both, and the layout is the allocator's.
#[derive(Clone, Copy)]
struct ObjectAllocationPlan {
    alloc_size: usize,
    object_size: usize,
    head_bytes: usize,
    layout: Layout,
    size_class: u16,
}

#[inline]
pub(crate) fn checked_object_total_size(payload_size: usize) -> Option<usize> {
    payload_size.checked_add(std::mem::size_of::<MoltHeader>())
}

/// Heap and scoped boxed-word allocation have the same stride/extent contract.
pub(crate) fn boxed_object_total_size(py: &PyToken<'_>, payload_bits: u64) -> Option<usize> {
    let Some(payload) = crate::usize_from_bits(payload_bits) else {
        crate::record_memory_error_without_allocation(py);
        return None;
    };
    if payload % std::mem::size_of::<u64>() != 0 {
        crate::raise_exception::<()>(
            py,
            BuiltinExc::SystemError,
            "boxed allocation size must use u64 field stride",
        );
        return None;
    }
    checked_object_total_size(payload).or_else(|| {
        crate::record_memory_error_without_allocation(py);
        None
    })
}

/// Create owned boxed fields using caller-managed storage and the normal size
/// authority. Small objects reuse size classes; oversized objects own the same
/// exact-size sidecar as heap allocations. The allocator must return aligned,
/// writable storage valid until every returned owner has been released.
pub(crate) unsafe fn alloc_scoped_boxed_object(
    py: &PyToken<'_>,
    payload_bits: u64,
    allocate: impl FnOnce(usize) -> *mut u8,
) -> u64 {
    let Some(total_size) = boxed_object_total_size(py, payload_bits) else {
        return MoltObject::none().bits();
    };
    const GC_HEAD: bool = kind_reserves_gc_head(TYPE_ID_OBJECT);
    const GC_HEAD_FLAG: u32 = if GC_HEAD { HEADER_FLAG_GC_HEAD } else { 0 };
    let Some(plan) = object_allocation_plan(total_size, gc_head_bytes(GC_HEAD)) else {
        crate::record_memory_error_without_allocation(py);
        return MoltObject::none().bits();
    };
    let storage = allocate(plan.alloc_size);
    if storage.is_null() {
        crate::record_memory_error_without_allocation(py);
        return MoltObject::none().bits();
    }
    unsafe {
        std::ptr::write_bytes(storage, 0, plan.alloc_size);
        let header = storage.add(plan.head_bytes).cast::<MoltHeader>();
        (*header).type_id = TYPE_ID_OBJECT;
        MoltHeader::initialize_refcount_before_publication(header, 1);
        MoltHeader::initialize_flags_gc_unpublished(
            header,
            HEADER_FLAG_SCOPED | HEADER_FLAG_RAW_ALLOC | GC_HEAD_FLAG,
        );
        (*header).size_class = plan.size_class;
        let kind = initial_aux_kind(
            TYPE_ID_OBJECT,
            plan.size_class,
            ObjectAuxPreselection::Default,
        );
        let word = if kind == HEADER_AUX_KIND_SIDECAR {
            let Some(word) = alloc_aux_sidecar(0, 0, plan.extended_size()) else {
                crate::record_memory_error_without_allocation(py);
                return MoltObject::none().bits();
            };
            word
        } else {
            0
        };
        write_header_aux(header, kind, word);
        let data = header.cast::<u8>().add(std::mem::size_of::<MoltHeader>());
        gc::gc_track_if_cyclic(py, data, TYPE_ID_OBJECT);
        MoltObject::from_ptr(data).bits()
    }
}

#[inline]
fn object_allocation_plan(total_size: usize, head_bytes: usize) -> Option<ObjectAllocationPlan> {
    if total_size < std::mem::size_of::<MoltHeader>() {
        return None;
    }
    let size_class = size_class_for(total_size);
    let object_size = if size_class != 0 {
        SIZE_CLASS_TABLE.get(size_class as usize).copied()?
    } else {
        total_size
    };
    let alloc_size = object_size.checked_add(head_bytes)?;
    let layout = heap_storage_layout(object_size, head_bytes)?;
    Some(ObjectAllocationPlan {
        alloc_size,
        object_size,
        head_bytes,
        layout,
        size_class,
    })
}

impl ObjectAllocationPlan {
    fn extended_size(self) -> usize {
        if self.size_class == 0 {
            self.object_size
        } else {
            0
        }
    }
}

#[inline]
fn heap_storage_layout(object_size: usize, header_offset: usize) -> Option<Layout> {
    Layout::from_size_align(
        object_size.checked_add(header_offset)?,
        molt_codegen_abi::HEADER_ALLOC_ALIGN_BYTES,
    )
    .ok()
}

/// Get the poll function from stable sidecar storage.
#[inline]
pub(crate) fn object_poll_fn(data_ptr: *mut u8) -> u64 {
    let snapshot = unsafe { object_aux_snapshot(data_ptr) };
    if snapshot.kind != HEADER_AUX_KIND_SIDECAR {
        return 0;
    }
    unsafe { sidecar_from_snapshot(snapshot) }.poll_fn()
}

/// Read the immutable typed payload shape selected before publication.
///
/// Poll/task shapes live in the object's sidecar. Class-governed builtin
/// shapes live in the class policy word and are inherited with the class
/// layout. This is the only lifecycle dispatch authority for OBJECT payloads.
#[inline]
pub(crate) fn object_shape_id(data_ptr: *mut u8) -> ObjectShapeId {
    let snapshot = unsafe { object_aux_snapshot(data_ptr) };
    if snapshot.kind == HEADER_AUX_KIND_SIDECAR {
        let encoded = unsafe { sidecar_from_snapshot(snapshot) }.shape();
        if encoded != 0 {
            return ObjectShapeId::from_u16(encoded).expect("corrupt object shape id");
        }
    }
    let class_bits = unsafe { object_class_bits(data_ptr) };
    if class_bits == 0
        && unsafe { (*header_from_obj_ptr(data_ptr)).has_flag(HEADER_FLAG_RAW_ALLOC) }
    {
        return ObjectShapeId::BoxedFields;
    }
    obj_from_bits(class_bits)
        .as_ptr()
        .map(|class_ptr| unsafe { class_instance_shape_id(class_ptr) })
        .unwrap_or(ObjectShapeId::Plain)
}

/// Set a sidecar-owned payload shape before the object is published.
/// Conflicting initialization is rejected; published mutation is forbidden.
#[must_use]
pub(crate) unsafe fn object_init_shape_unpublished(
    data_ptr: *mut u8,
    shape: ObjectShapeId,
) -> bool {
    unsafe {
        if !object_init_sidecar_unpublished(data_ptr) {
            return false;
        }
        let sidecar = sidecar_from_snapshot(object_aux_snapshot(data_ptr));
        sidecar
            .shape
            .try_update(AtomicOrdering::AcqRel, AtomicOrdering::Acquire, |current| {
                (current == 0 || current == shape as u64).then_some(shape as u64)
            })
            .is_ok()
    }
}

/// Resolve a task constructor's code pointer to its immutable lifecycle shape.
/// This conversion runs once while the object is unpublished; lifecycle paths
/// dispatch only on the resulting compact ID.
pub(crate) fn task_shape_for_poll_fn(poll_fn: u64) -> ObjectShapeId {
    #[cfg(molt_net)]
    if let Some(shape) = net_task_shape_for_poll_fn(poll_fn) {
        return shape;
    }
    if poll_fn == crate::promise_poll_fn_addr() {
        ObjectShapeId::Promise
    } else if poll_fn == crate::async_sleep_poll_fn_addr() {
        ObjectShapeId::AsyncSleep
    } else if poll_fn == crate::asyncgen_poll_fn_addr() {
        ObjectShapeId::AsyncGeneratorFuture
    } else if poll_fn == crate::anext_default_poll_fn_addr() {
        ObjectShapeId::AnextDefault
    } else if poll_fn == contextlib_asyncgen_enter_poll_fn_addr() {
        ObjectShapeId::ContextlibAsyncgenEnter
    } else if poll_fn == contextlib_asyncgen_exit_poll_fn_addr() {
        ObjectShapeId::ContextlibAsyncgenExit
    } else if poll_fn == contextlib_async_exitstack_enter_context_poll_fn_addr() {
        ObjectShapeId::ContextlibAsyncExitstackEnter
    } else if poll_fn == contextlib_async_exitstack_exit_poll_fn_addr() {
        ObjectShapeId::ContextlibAsyncExitstackExit
    } else if poll_fn == thread_poll_fn_addr() {
        ObjectShapeId::ThreadTask
    } else if poll_fn == process_poll_fn_addr() {
        ObjectShapeId::ProcessTask
    } else {
        // Task construction owns capture storage even when no callable address
        // has been installed. Zero cannot turn that payload into class fields.
        ObjectShapeId::GenericTaskPayload
    }
}

/// Shapes of the futures that wait on the networking I/O driver; they exist
/// only with a networking provider (HF-487).
#[cfg(molt_net)]
fn net_task_shape_for_poll_fn(poll_fn: u64) -> Option<ObjectShapeId> {
    [
        (
            asyncio_fd_watcher_poll_fn_addr(),
            ObjectShapeId::AsyncioFdWatcher,
        ),
        (
            asyncio_server_accept_loop_poll_fn_addr(),
            ObjectShapeId::AsyncioServerAcceptLoop,
        ),
        (
            asyncio_socket_reader_read_poll_fn_addr(),
            ObjectShapeId::AsyncioSocketReaderRead,
        ),
        (
            asyncio_socket_reader_readline_poll_fn_addr(),
            ObjectShapeId::AsyncioSocketReaderReadline,
        ),
        (
            asyncio_stream_reader_read_poll_fn_addr(),
            ObjectShapeId::AsyncioStreamReaderRead,
        ),
        (
            asyncio_stream_reader_readline_poll_fn_addr(),
            ObjectShapeId::AsyncioStreamReaderReadline,
        ),
        (
            asyncio_stream_send_all_poll_fn_addr(),
            ObjectShapeId::AsyncioStreamSendAll,
        ),
        (
            asyncio_sock_recv_poll_fn_addr(),
            ObjectShapeId::AsyncioSockRecv,
        ),
        (
            asyncio_sock_connect_poll_fn_addr(),
            ObjectShapeId::AsyncioSockConnect,
        ),
        (
            asyncio_sock_accept_poll_fn_addr(),
            ObjectShapeId::AsyncioSockAccept,
        ),
        (
            asyncio_sock_recv_into_poll_fn_addr(),
            ObjectShapeId::AsyncioSockRecvInto,
        ),
        (
            asyncio_sock_sendall_poll_fn_addr(),
            ObjectShapeId::AsyncioSockSendAll,
        ),
        (
            asyncio_sock_recvfrom_poll_fn_addr(),
            ObjectShapeId::AsyncioSockRecvFrom,
        ),
        (
            asyncio_sock_recvfrom_into_poll_fn_addr(),
            ObjectShapeId::AsyncioSockRecvFromInto,
        ),
        (
            asyncio_sock_sendto_poll_fn_addr(),
            ObjectShapeId::AsyncioSockSendTo,
        ),
        (io_wait_poll_fn_addr(), ObjectShapeId::IoWait),
        (ws_wait_poll_fn_addr(), ObjectShapeId::WebsocketWait),
    ]
    .into_iter()
    .find(|(addr, _)| *addr == poll_fn)
    .map(|(_, shape)| shape)
}

/// Initialize a poll function before publication, selecting sidecar storage if
/// necessary.
///
/// # Safety
/// `data_ptr` must still satisfy `object_init_sidecar_unpublished`'s unpublished
/// object contract.
#[must_use]
pub(crate) unsafe fn object_init_poll_fn_unpublished(data_ptr: *mut u8, poll_fn: u64) -> bool {
    unsafe {
        if !object_init_sidecar_unpublished(data_ptr) {
            return false;
        }
        let sidecar = sidecar_from_snapshot(object_aux_snapshot(data_ptr));
        sidecar.poll_fn.store(poll_fn, AtomicOrdering::Release);
        true
    }
}

#[inline]
fn object_state_raw(data_ptr: *mut u8) -> i64 {
    let snapshot = unsafe { object_aux_snapshot(data_ptr) };
    match snapshot.kind {
        HEADER_AUX_KIND_STATE_INLINE => snapshot.word as i64,
        HEADER_AUX_KIND_SIDECAR => unsafe { sidecar_from_snapshot(snapshot) }.state(),
        _ => 0,
    }
}

#[inline]
/// Read non-class state. Class and state coexist in separate sidecar lanes.
pub(crate) fn object_state(data_ptr: *mut u8) -> i64 {
    object_state_raw(data_ptr)
}

/// Initialize state before publication, selecting inline or sidecar storage
/// while it is still safe to choose the object's immutable representation.
///
/// # Safety
/// `data_ptr` must not yet be published to any reader.
#[must_use]
pub(crate) unsafe fn object_init_state_unpublished(data_ptr: *mut u8, state: i64) -> bool {
    unsafe {
        let header = header_from_obj_ptr(data_ptr);
        let snapshot = header_aux_snapshot(header);
        match snapshot.kind {
            HEADER_AUX_KIND_NONE => {
                (*header).aux.store(state as u64, AtomicOrdering::Release);
                (*header).aux_kind = HEADER_AUX_KIND_STATE_INLINE;
            }
            HEADER_AUX_KIND_STATE_INLINE => {
                (*header).aux.store(state as u64, AtomicOrdering::Release);
            }
            HEADER_AUX_KIND_CLASS_INLINE => {
                if !object_init_sidecar_unpublished(data_ptr) {
                    return false;
                }
                sidecar_from_snapshot(object_aux_snapshot(data_ptr))
                    .state
                    .store(state as u64, AtomicOrdering::Release);
            }
            HEADER_AUX_KIND_SIDECAR => {
                sidecar_from_snapshot(snapshot)
                    .state
                    .store(state as u64, AtomicOrdering::Release);
            }
            _ => unreachable!("validated aux kind"),
        }
        true
    }
}

/// Mutate state without changing the published aux kind/address.
pub(crate) fn object_set_state(data_ptr: *mut u8, state: i64) {
    let snapshot = unsafe { object_aux_snapshot(data_ptr) };
    match snapshot.kind {
        HEADER_AUX_KIND_STATE_INLINE => unsafe {
            (*header_from_obj_ptr(data_ptr))
                .aux
                .store(state as u64, AtomicOrdering::Release);
        },
        HEADER_AUX_KIND_SIDECAR => unsafe {
            sidecar_from_snapshot(snapshot)
                .state
                .store(state as u64, AtomicOrdering::Release);
        },
        _ => panic!("published object state requires preselected state or sidecar aux storage"),
    }
}

/// Atomically OR `bits` into the state lane without changing the published
/// aux kind/address, and return the previous state. A word of monotone flags
/// uses this, not a load and a store: under free-threaded execution two
/// writers that each load and then store can lose one writer's bit.
pub(crate) fn object_state_fetch_or(data_ptr: *mut u8, bits: i64) -> i64 {
    let snapshot = unsafe { object_aux_snapshot(data_ptr) };
    match snapshot.kind {
        HEADER_AUX_KIND_STATE_INLINE => unsafe {
            (*header_from_obj_ptr(data_ptr))
                .aux
                .fetch_or(bits as u64, AtomicOrdering::AcqRel) as i64
        },
        HEADER_AUX_KIND_SIDECAR => unsafe {
            sidecar_from_snapshot(snapshot)
                .state
                .fetch_or(bits as u64, AtomicOrdering::AcqRel) as i64
        },
        _ => panic!("published object state requires preselected state or sidecar aux storage"),
    }
}

// ---------------------------------------------------------------------------
// C API wrappers for aux state access (used by the native JIT backend). The
// helper preserves one ABI across inline-state and stable-sidecar objects.
// ---------------------------------------------------------------------------

/// Read the generator/coroutine state for the object at `data_ptr`.
/// Returns the state value (0 if the selected aux representation has no state lane).
pub(crate) fn molt_obj_get_state_attached_body(
    _py: &crate::PyToken<'_>,
    data_ptr_bits: u64,
) -> i64 {
    let Some(data_ptr) = crate::provenance::abi::mut_ptr::<u8>(data_ptr_bits) else {
        return 0;
    };
    if data_ptr.is_null() {
        return 0;
    }
    let state = object_state(data_ptr);
    if trace_object_state() {
        eprintln!(
            "molt object_state get ptr=0x{:x} state={}",
            data_ptr as usize, state
        );
    }
    state
}

/// Write the generator/coroutine state for the object at `data_ptr`.
pub(crate) fn molt_obj_set_state_attached_body(
    _py: &crate::PyToken<'_>,
    data_ptr_bits: u64,
    state: i64,
) {
    let Some(data_ptr) = crate::provenance::abi::mut_ptr::<u8>(data_ptr_bits) else {
        return;
    };
    if data_ptr.is_null() {
        return;
    }
    if trace_object_state() {
        eprintln!(
            "molt object_state set ptr=0x{:x} state={}",
            data_ptr as usize, state
        );
    }
    object_set_state(data_ptr, state);
}

/// Realize an owned instance in caller-managed storage when its sealed physical
/// layout and stable class lifetime permit it; otherwise use the normal
/// heap constructor and its class admission/diagnostics before touching storage.
/// The class edge is owned and ordinary RC performs terminal edge destruction;
/// SCOPED keeps the storage out of the global allocator's free/accounting path.
/// Heap and frame instances share empty-field and sealed-layout authorities.
///
/// This unsafe runtime API is independent of compiler IR. Class admission cannot
/// prove the lifetime of caller storage or of references stored by the caller.
///
/// # Safety
/// `storage` must identify 8-byte-aligned exclusively writable storage of at
/// least `gc::GC_HEAD_BYTES + MoltHeader::SIZE + payload_size_bytes` bytes: the
/// instance is cycle-capable, so its GC head precedes its header. The caller must keep it
/// valid until every owner, including cyclic/internal owners, has been released
/// and terminal cleanup has completed. Neither returning a boxed reference nor
/// dropping only the caller's initial reference establishes that condition.
pub(crate) unsafe fn molt_object_init_stack_attached_body(
    _py: &crate::PyToken<'_>,
    storage: *mut u8,
    cls_bits: u64,
    payload_size_bytes: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if storage.is_null() {
            return MoltObject::none().bits();
        }
        let cls_ptr = match obj_from_bits(cls_bits).as_ptr() {
            Some(p) => p,
            None => return crate::molt_object_new_bound_attached_body(_py, cls_bits),
        };
        unsafe {
            if object_type_id(cls_ptr) != TYPE_ID_TYPE {
                return crate::molt_object_new_bound_attached_body(_py, cls_bits);
            }
            let Some(payload) = crate::usize_from_bits(payload_size_bytes) else {
                return MoltObject::none().bits();
            };
            if class_finish_definition(_py, cls_ptr).is_err() {
                return MoltObject::none().bits();
            }
            if class_instance_type_id(cls_ptr) != TYPE_ID_OBJECT
                || class_instance_shape_id(cls_ptr) != ObjectShapeId::Plain
                || layout::class_cached_layout_size(cls_ptr) != Some(payload)
                || !class_has_stable_nonfinalizing_mro(_py, cls_ptr)
            {
                return crate::molt_object_new_bound_attached_body(_py, cls_bits);
            }
            const _: () = assert!(kind_reserves_gc_head(TYPE_ID_OBJECT));
            let Some(total) =
                (gc::GC_HEAD_BYTES + std::mem::size_of::<MoltHeader>()).checked_add(payload)
            else {
                return MoltObject::none().bits();
            };
            std::ptr::write_bytes(storage, 0, total);
            let header = storage.add(gc::GC_HEAD_BYTES) as *mut MoltHeader;
            (*header).type_id = class_instance_type_id(cls_ptr);
            MoltHeader::initialize_refcount_before_publication(header, 1);
            MoltHeader::initialize_flags_gc_unpublished(
                header,
                HEADER_FLAG_SCOPED | HEADER_FLAG_GC_HEAD,
            );
            (*header).size_class = 0;
            (*header).aux_kind = HEADER_AUX_KIND_CLASS_INLINE;
            std::ptr::write(std::ptr::addr_of_mut!((*header).aux), MoltAuxWord::new(0));
            let data_ptr = header.cast::<u8>().add(std::mem::size_of::<MoltHeader>());
            assert!(object_init_class_edge_unpublished(
                _py,
                data_ptr,
                cls_bits,
                ClassEdgeOwnership::Owned
            ));
            gc::gc_track_if_cyclic(_py, data_ptr, (*header).type_id);
            if field_storage::initialize_fields(_py, data_ptr, cls_ptr, payload).is_err() {
                dec_ref_ptr(_py, data_ptr);
                return MoltObject::none().bits();
            }
            gc::gc_publish_initialized(_py, data_ptr);
            MoltObject::from_ptr(data_ptr).bits()
        }
    })
}

#[inline(always)]
pub(crate) fn obj_from_bits(bits: u64) -> MoltObject {
    MoltObject::from_bits(bits)
}

#[inline(always)]
pub(crate) fn inc_ref_bits(_py: &PyToken<'_>, bits: u64) {
    let obj = obj_from_bits(bits);
    if let Some(ptr) = obj.as_ptr() {
        unsafe { inc_ref_ptr(_py, ptr) };
    }
}

#[inline(always)]
pub(crate) fn dec_ref_bits(_py: &PyToken<'_>, bits: u64) {
    let obj = obj_from_bits(bits);
    if let Some(ptr) = obj.as_ptr() {
        unsafe { dec_ref_ptr(_py, ptr) };
    }
}

/// Consume the canonical pool's exclusive physical-lifetime ownership, after
/// all ordinary runtime edges and callbacks have drained. This is deliberately
/// private to the object subsystem; a dictionary/cache owns only an edge.
fn release_shutdown_owned_bits(_py: &PyToken<'_>, bits: u64) {
    let obj = obj_from_bits(bits);
    let Some(ptr) = obj.as_ptr() else {
        return;
    };
    unsafe {
        let header_ptr = ptr.sub(std::mem::size_of::<MoltHeader>()) as *mut MoltHeader;
        if (*header_ptr).has_flag(HEADER_FLAG_HAS_ABI_VIEW) {
            molt_cpython_abi::bridge::GLOBAL_BRIDGE.prepare_runtime_immortal_for_shutdown(bits);
        }
        (*header_ptr).make_mortal_for_shutdown();
        (*header_ptr).fetch_and_flags(!(HEADER_FLAG_IMMORTAL | HEADER_FLAG_INTERNED));
    }
    dec_ref_bits(_py, bits);
}

pub(crate) fn init_atomic_bits(
    py: &PyToken<'_>,
    slot: &AtomicU64,
    init: impl FnOnce() -> u64,
) -> u64 {
    molt_runtime_core::cached_handle::get_or_init(slot, init, |bits| dec_ref_bits(py, bits))
}

pub(crate) fn pending_bits_i64() -> i64 {
    MoltObject::pending().bits() as i64
}

/// Whether every allocation of `type_id` reserves a GC head: each kind that
/// the collector can track, and the scalar list representations, which promote
/// in place to a tracked list. A native subtype instance (`str`, `bytes` and
/// the other `NativeSubtype` kinds with class fields) reserves one at its
/// subtype allocation instead, so plain instances of those kinds pay nothing.
#[inline(always)]
pub(crate) const fn kind_reserves_gc_head(type_id: u32) -> bool {
    match heap_track_projection(type_id) {
        Some(
            HeapTrackProjection::Always
            | HeapTrackProjection::CodeDynamic
            | HeapTrackProjection::DictDynamic
            | HeapTrackProjection::ForeignDynamic
            | HeapTrackProjection::TupleDynamic,
        ) => true,
        Some(HeapTrackProjection::Never) => {
            matches!(type_id, TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL)
        }
        Some(HeapTrackProjection::NativeSubtype) | None => false,
    }
}

/// Bytes an allocation reserves before its header.
#[inline(always)]
const fn gc_head_bytes(gc_head: bool) -> usize {
    if gc_head { gc::GC_HEAD_BYTES } else { 0 }
}

/// Bytes an allocation with these header flags reserves before its header.
#[inline(always)]
pub(crate) const fn gc_head_bytes_for_flags(flags: u32) -> usize {
    gc_head_bytes(flags & HEADER_FLAG_GC_HEAD != 0)
}

/// What a fixed-size allocation was for, as the fatal diagnostic names it
/// (verified-subset contract, "Allocation failure"). A container's size is
/// its item count; every other kind's is its payload in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AllocationKind {
    Instance,
    Tuple,
    List,
    Dict,
    Slice,
    Str,
    Bytes,
    Int,
}

impl AllocationKind {
    const fn noun(self) -> &'static str {
        match self {
            Self::Instance => "an instance",
            Self::Tuple => "a tuple",
            Self::List => "a list",
            Self::Dict => "a dict",
            Self::Slice => "a slice",
            Self::Str => "a str",
            Self::Bytes => "a bytes object",
            Self::Int => "an int",
        }
    }

    const fn unit(self) -> &'static str {
        match self {
            Self::Tuple | Self::List | Self::Dict | Self::Slice => "items",
            Self::Instance | Self::Str | Self::Bytes | Self::Int => "bytes",
        }
    }
}

/// The one diagnostic a failed fixed-size allocation prints. Formatting it
/// allocates nothing.
pub(crate) struct FatalAllocation {
    pub(crate) kind: AllocationKind,
    pub(crate) size: usize,
}

impl std::fmt::Display for FatalAllocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "molt: fatal error: out of memory allocating {} of {} {}",
            self.kind.noun(),
            self.size,
            self.kind.unit()
        )
    }
}

/// A fixed-size allocation failed: its size was known when the program was
/// compiled, so the program has no exception edge for it. End the process
/// with one diagnostic naming the kind and size (verified-subset contract,
/// "Allocation failure"). It runs no Python code and unwinds nothing.
#[cold]
#[inline(never)]
pub(crate) fn fatal_allocation_failure(kind: AllocationKind, size: usize) -> ! {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr(), "{}", FatalAllocation { kind, size });
    std::process::abort()
}

#[cfg(test)]
mod fatal_allocation_tests {
    use super::{AllocationKind, FatalAllocation};

    #[test]
    fn the_diagnostic_names_the_kind_and_its_size_unit() {
        let line = |kind, size| FatalAllocation { kind, size }.to_string();
        assert_eq!(
            line(AllocationKind::Tuple, 2),
            "molt: fatal error: out of memory allocating a tuple of 2 items"
        );
        assert_eq!(
            line(AllocationKind::Instance, 48),
            "molt: fatal error: out of memory allocating an instance of 48 bytes"
        );
        assert_eq!(
            line(AllocationKind::Str, 5),
            "molt: fatal error: out of memory allocating a str of 5 bytes"
        );
    }
}

pub(crate) fn alloc_object_zeroed_with_aux(
    _py: &PyToken<'_>,
    total_size: usize,
    type_id: u32,
    aux: ObjectAuxPreselection,
) -> *mut u8 {
    let gc_head = kind_reserves_gc_head(type_id);
    alloc_object_zeroed_with_aux_policy(_py, total_size, type_id, aux, false, gc_head)
}

pub(crate) fn alloc_object_zeroed_unpublished_with_aux(
    _py: &PyToken<'_>,
    total_size: usize,
    type_id: u32,
    aux: ObjectAuxPreselection,
) -> *mut u8 {
    let gc_head = kind_reserves_gc_head(type_id);
    alloc_object_zeroed_with_aux_policy(_py, total_size, type_id, aux, true, gc_head)
}

/// An unpublished native subtype instance: its class fields let the collector
/// track it, so it reserves a GC head whatever its kind.
pub(crate) fn alloc_native_subtype_unpublished_with_aux(
    _py: &PyToken<'_>,
    total_size: usize,
    type_id: u32,
    aux: ObjectAuxPreselection,
) -> *mut u8 {
    alloc_object_zeroed_with_aux_policy(_py, total_size, type_id, aux, true, true)
}

fn alloc_object_zeroed_with_aux_policy(
    _py: &PyToken<'_>,
    total_size: usize,
    type_id: u32,
    aux: ObjectAuxPreselection,
    unpublished: bool,
    gc_head: bool,
) -> *mut u8 {
    crate::gil_assert();
    let Some(plan) = object_allocation_plan(total_size, gc_head_bytes(gc_head)) else {
        if debug_oom() {
            eprintln!(
                "molt OOM alloc_object_zeroed type_id={} invalid total_size={}",
                type_id, total_size
            );
        }
        crate::record_memory_error_without_allocation(_py);
        return std::ptr::null_mut();
    };
    let aux_kind = initial_aux_kind(type_id, plan.size_class, aux);
    let prefix_bytes = header_aux_storage_bytes(aux_kind);
    let header_offset = plan.head_bytes + prefix_bytes;
    let layout = if prefix_bytes == 0 {
        plan.layout
    } else {
        let Some(combined) = heap_storage_layout(plan.object_size, header_offset) else {
            crate::record_memory_error_without_allocation(_py);
            return std::ptr::null_mut();
        };
        combined
    };
    if crate::resource::charge_allocation(layout.size()).is_err() {
        crate::record_memory_error_without_allocation(_py);
        return std::ptr::null_mut();
    }
    unsafe {
        let ptr = {
            #[cfg(all(
                test,
                feature = "l7-attestation-probe",
                not(target_arch = "wasm32"),
                not(miri)
            ))]
            let _scope = (prefix_bytes != 0).then(|| {
                crate::attestation_probe::AllocationScopeGuard::enter(
                    crate::attestation_probe::AllocationScope::SidecarObjectAllocate,
                )
            });
            std::alloc::alloc_zeroed(layout)
        };
        let Some(storage) = std::ptr::NonNull::new(ptr) else {
            crate::resource::release_allocation(layout.size());
            if debug_oom() {
                eprintln!(
                    "molt OOM alloc_object_zeroed type_id={} total_size={}",
                    type_id, total_size
                );
            }
            crate::record_memory_error_without_allocation(_py);
            return std::ptr::null_mut();
        };
        // The zeroed GC head, when reserved, still directly precedes the header.
        let header = ptr.add(header_offset).cast::<MoltHeader>();
        let head_flag = if gc_head { HEADER_FLAG_GC_HEAD } else { 0 };
        (*header).type_id = type_id;
        MoltHeader::initialize_refcount_before_publication(header, 1);
        if unpublished {
            MoltHeader::initialize_flags_gc_unpublished(header, head_flag);
        } else {
            MoltHeader::initialize_flags_before_publication(header, head_flag);
        }
        (*header).size_class = plan.size_class;
        let aux_word = if prefix_bytes == 0 {
            0
        } else {
            init_prefix_sidecar(storage.cast(), plan.extended_size())
        };
        write_header_aux(header, aux_kind, aux_word);
        if crate::profile_enabled(_py) {
            record_allocation_profile(_py, header, type_id, layout.size());
        }
        let data_ptr = header.cast::<u8>().add(std::mem::size_of::<MoltHeader>());
        // Only a head-bearing allocation can be a member; a kind without a
        // head never tracks, and an exact `object()` has none.
        if gc_head {
            gc::gc_track_if_cyclic(_py, data_ptr, type_id);
        }
        data_ptr
    }
}

pub(crate) fn alloc_object(_py: &PyToken<'_>, total_size: usize, type_id: u32) -> *mut u8 {
    alloc_object_with_aux(_py, total_size, type_id, ObjectAuxPreselection::Default)
}

pub(crate) fn alloc_object_with_aux(
    _py: &PyToken<'_>,
    total_size: usize,
    type_id: u32,
    aux: ObjectAuxPreselection,
) -> *mut u8 {
    if debug_alloc_object()
        && debug_alloc_object_type()
            .map(|filter| filter == type_id)
            .unwrap_or(true)
    {
        eprintln!(
            "molt debug alloc_object type_id={} total_size={} gil_held={}",
            type_id,
            total_size,
            crate::gil_held()
        );
    }
    if debug_alloc_list_builder() && type_id == TYPE_ID_LIST_BUILDER {
        let expected = std::mem::size_of::<MoltHeader>()
            + std::mem::size_of::<*mut crate::object::molt_vec::MoltVec<u64>>();
        eprintln!(
            "molt debug alloc_list_builder: total_size={} expected={}",
            total_size, expected
        );
    }
    // Ordinary and explicitly zeroed allocations have the same payload and
    // failure contract; publication policy is their only semantic variation.
    alloc_object_zeroed_with_aux(_py, total_size, type_id, aux)
}

#[inline(always)]
pub(crate) unsafe fn header_from_obj_ptr(ptr: *mut u8) -> *mut MoltHeader {
    unsafe { ptr.sub(std::mem::size_of::<MoltHeader>()) as *mut MoltHeader }
}

// On wasm32 profile_hit is a guaranteed no-op, so inline this function to let
// the compiler eliminate the entire match body during dead-code elimination.
#[cfg_attr(target_arch = "wasm32", inline(always))]
fn profile_alloc_type(_py: &PyToken<'_>, type_id: u32) {
    match heap_metrics_policy(type_id) {
        Some(HeapMetricsPolicy::Object) => profile_hit(_py, &ALLOC_OBJECT_COUNT),
        Some(HeapMetricsPolicy::Exception) => profile_hit(_py, &ALLOC_EXCEPTION_COUNT),
        Some(HeapMetricsPolicy::Dict) => profile_hit(_py, &ALLOC_DICT_COUNT),
        Some(HeapMetricsPolicy::Tuple) => profile_hit(_py, &ALLOC_TUPLE_COUNT),
        Some(HeapMetricsPolicy::String) => profile_hit(_py, &ALLOC_STRING_COUNT),
        Some(HeapMetricsPolicy::Callargs) => profile_hit(_py, &ALLOC_CALLARGS_COUNT),
        _ => {}
    }
}

#[cfg_attr(target_arch = "wasm32", inline(always))]
fn profile_alloc_aux_kind(_py: &PyToken<'_>, aux_kind: u16) {
    match aux_kind {
        HEADER_AUX_KIND_CLASS_INLINE => profile_hit(_py, &AUX_CLASS_INLINE_COUNT),
        HEADER_AUX_KIND_STATE_INLINE => profile_hit(_py, &AUX_STATE_INLINE_COUNT),
        _ => {}
    }
}

#[cfg_attr(target_arch = "wasm32", inline(always))]
fn profile_alloc_type_bytes(_py: &PyToken<'_>, type_id: u32, total_size: usize) {
    let bytes = total_size as u64;
    match heap_metrics_policy(type_id) {
        Some(HeapMetricsPolicy::Dict) => profile_hit_bytes(_py, &ALLOC_BYTES_DICT, bytes),
        Some(HeapMetricsPolicy::Exception) => profile_hit_bytes(_py, &ALLOC_BYTES_EXCEPTION, bytes),
        Some(HeapMetricsPolicy::Tuple) => profile_hit_bytes(_py, &ALLOC_BYTES_TUPLE, bytes),
        Some(HeapMetricsPolicy::String) => profile_hit_bytes(_py, &ALLOC_BYTES_STRING, bytes),
        Some(HeapMetricsPolicy::List) => profile_hit_bytes(_py, &ALLOC_BYTES_LIST, bytes),
        _ => {}
    }
}

/// Per-type dealloc counter dispatch (RC drop-insertion substrate, design 20).
/// Mirrors [`profile_alloc_type`]: called from the `dec_ref_ptr` zero-transition
/// so a leak in the `live = alloc - dealloc` gauge can be attributed to a
/// concrete object family.
#[cfg_attr(target_arch = "wasm32", inline(always))]
fn profile_dealloc_type(_py: &PyToken<'_>, type_id: u32, total_size: u64) {
    match heap_metrics_policy(type_id) {
        Some(HeapMetricsPolicy::Object) => profile_hit(_py, &DEALLOC_OBJECT_COUNT),
        Some(HeapMetricsPolicy::Bigint) => profile_hit(_py, &DEALLOC_BIGINT_COUNT),
        Some(HeapMetricsPolicy::String) => profile_hit(_py, &DEALLOC_STRING_COUNT),
        Some(HeapMetricsPolicy::Dict) => profile_hit(_py, &DEALLOC_DICT_COUNT),
        Some(HeapMetricsPolicy::Tuple) => profile_hit(_py, &DEALLOC_TUPLE_COUNT),
        Some(HeapMetricsPolicy::Exception) => {
            profile_hit(_py, &DEALLOC_EXCEPTION_COUNT);
            profile_hit_bytes(_py, &DEALLOC_BYTES_EXCEPTION, total_size);
        }
        _ => {}
    }
}

#[inline(always)]
pub(crate) unsafe fn object_type_id(ptr: *mut u8) -> u32 {
    unsafe { (*header_from_obj_ptr(ptr)).type_id }
}

pub(crate) unsafe fn object_payload_size(ptr: *mut u8) -> usize {
    unsafe {
        let header = &*header_from_obj_ptr(ptr);
        let total = total_size_from_header(header, ptr);
        if total == 0 && header.has_flag(HEADER_FLAG_SCOPED) {
            let snapshot = header_aux_snapshot(header);
            if snapshot.kind == HEADER_AUX_KIND_CLASS_INLINE
                && let Some(class) =
                    obj_from_bits(object_class_bits_from_word(snapshot.word)).as_ptr()
                && object_type_id(class) == TYPE_ID_TYPE
            {
                // Stack construction admits exactly the sealed class extent.
                // No allocator size-class exists for these scoped payloads.
                return layout::class_cached_layout_size(class)
                    .expect("stack instance requires sealed layout extent");
            }
        }
        total.saturating_sub(std::mem::size_of::<MoltHeader>())
    }
}

pub(crate) unsafe fn instance_dict_bits_ptr(ptr: *mut u8) -> *mut u64 {
    unsafe {
        match object_type_id(ptr) {
            TYPE_ID_TYPE => return class_storage::class_generic_dict_bits_ptr(ptr),
            TYPE_ID_FUNCTION => return layout::function_dict_bits_ptr(ptr),
            TYPE_ID_EXCEPTION => return crate::builtins::exceptions::exception_dict_bits_ptr(ptr),
            TYPE_ID_FILE_HANDLE => {
                // Exact and extended IO objects share this one dictionary owner.
                // The shared native field extent reserves a tail word, but IO
                // never publishes or traces a second dictionary in that word.
                let handle = file_handle_ptr(ptr);
                return if handle.is_null() {
                    std::ptr::null_mut()
                } else {
                    &raw mut (*handle).dict_bits
                };
            }
            _ => {}
        }
        if native_instance::has_fields(ptr) {
            let size = native_instance::field_payload_size(ptr);
            return if size < std::mem::size_of::<u64>() {
                std::ptr::null_mut()
            } else {
                native_instance::field_base(ptr)
                    .add(size - std::mem::size_of::<u64>())
                    .cast()
            };
        }
        // The physical kind admits class layout only when its immutable
        // subshape does too. Native payloads may own their final word; logical
        // class membership must never reinterpret that storage as __dict__.
        if !object_has_class_shape(ptr) || object_class_bits(ptr) == 0 {
            return std::ptr::null_mut();
        }
        let payload = object_payload_size(ptr);
        if payload < std::mem::size_of::<u64>() {
            return std::ptr::null_mut();
        }
        ptr.add(payload - std::mem::size_of::<u64>()) as *mut u64
    }
}

pub(crate) unsafe fn instance_dict_bits(ptr: *mut u8) -> u64 {
    unsafe {
        let slot = instance_dict_bits_ptr(ptr);
        if slot.is_null() {
            return 0;
        }
        let bits = *slot;
        if obj_from_bits(bits).is_none() {
            0
        } else {
            bits
        }
    }
}

/// Store an already-owned dictionary edge without retaining or releasing it.
///
/// # Safety
/// The instance must have an admitted dictionary slot. Class-shaped allocations
/// require their class edge even while unpublished; raw payloads have no slot.
/// The caller owns incoming custody and retirement of the previous edge.
pub(crate) unsafe fn instance_set_dict_bits(_py: &PyToken<'_>, ptr: *mut u8, bits: u64) {
    unsafe {
        crate::gil_assert();
        let slot = instance_dict_bits_ptr(ptr);
        assert!(
            !slot.is_null(),
            "dictionary store requires an admitted instance slot"
        );
        *slot = bits;
        // A dictionary owns inferred attributes after materialization. The
        // sticky instance-dictionary bit sends every compiled field access to
        // the runtime accessors, which resolve dictionary backing versus
        // genuine declared slots (`molt_codegen_abi::field_slot`).
        if bits != 0 {
            let flags = if object_type_id(ptr) == TYPE_ID_OBJECT {
                HEADER_FLAG_HAS_PTRS | HEADER_FLAG_HAS_INSTANCE_DICT
            } else {
                HEADER_FLAG_HAS_PTRS
            };
            (*header_from_obj_ptr(ptr)).fetch_or_flags(flags);
        }
    }
}

unsafe fn object_class_bits_from_word(word: u64) -> u64 {
    let bits = word & HEADER_CLASS_WORD_BITS_MASK;
    if bits == 0 {
        return 0;
    }
    let Some(class_ptr) = obj_from_bits(bits).as_ptr() else {
        return 0;
    };
    if unsafe { object_type_id(class_ptr) } != TYPE_ID_TYPE {
        return 0;
    }
    bits
}

#[inline]
unsafe fn object_class_word(ptr: *mut u8) -> u64 {
    let snapshot = unsafe { object_aux_snapshot(ptr) };
    match snapshot.kind {
        HEADER_AUX_KIND_CLASS_INLINE => snapshot.word,
        HEADER_AUX_KIND_SIDECAR => unsafe { sidecar_from_snapshot(snapshot) }.class_edge(),
        _ => 0,
    }
}

#[inline]
#[cfg(test)]
pub(crate) unsafe fn object_has_class_edge(ptr: *mut u8) -> bool {
    unsafe { object_class_word(ptr) & HEADER_CLASS_WORD_BITS_MASK != 0 }
}

/// Whether the object carries neither a class edge nor a sidecar. Its owned
/// edges are then its kind's payload alone: native fields, class-shaped values
/// and the instance dictionary slot all need a class, and frame context needs a
/// sidecar. One aux read answers it, so a traversal of an exact builtin
/// container skips every class and shape resolution.
#[inline(always)]
pub(crate) unsafe fn object_has_bare_payload(ptr: *mut u8) -> bool {
    let snapshot = unsafe { object_aux_snapshot(ptr) };
    match snapshot.kind {
        HEADER_AUX_KIND_CLASS_INLINE => snapshot.word & HEADER_CLASS_WORD_BITS_MASK == 0,
        HEADER_AUX_KIND_SIDECAR => false,
        _ => true,
    }
}

#[inline]
pub(crate) unsafe fn object_class_edge_is_borrowed(ptr: *mut u8) -> bool {
    let word = unsafe { object_class_word(ptr) };
    word & HEADER_CLASS_WORD_BITS_MASK != 0 && word & HEADER_CLASS_WORD_BORROWED != 0
}

/// Return the object's validated class handle.
///
/// # Safety
/// `ptr` must identify a live object and the caller must hold the GIL. The GIL
/// is currently the lifetime guard that prevents a published replacement from
/// retiring the loaded class edge before its type header is validated.
pub(crate) unsafe fn object_class_bits(ptr: *mut u8) -> u64 {
    crate::gil_assert();
    unsafe { object_class_bits_from_word(object_class_word(ptr)) }
}

#[inline]
pub(crate) unsafe fn object_is_exact_builtin_dict(_py: &PyToken<'_>, ptr: *mut u8) -> bool {
    if unsafe { object_type_id(ptr) } != TYPE_ID_DICT {
        return false;
    }
    let class_bits = unsafe { object_class_bits(ptr) };
    class_bits == 0
        || builtin_classes_if_initialized(_py).is_some_and(|builtins| class_bits == builtins.dict)
}

/// `type(obj) is list`, for any of the list storage representations: no
/// subclass, so no override of an item protocol.
#[inline]
pub(crate) unsafe fn object_is_exact_builtin_list(_py: &PyToken<'_>, ptr: *mut u8) -> bool {
    if !matches!(
        unsafe { object_type_id(ptr) },
        TYPE_ID_LIST | TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL
    ) {
        return false;
    }
    let class_bits = unsafe { object_class_bits(ptr) };
    class_bits == 0
        || builtin_classes_if_initialized(_py).is_some_and(|builtins| class_bits == builtins.list)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClassEdgeOwnership {
    Owned,
    Borrowed,
}

#[inline]
fn class_word(bits: u64, ownership: ClassEdgeOwnership) -> u64 {
    debug_assert_eq!(bits & HEADER_CLASS_WORD_TAG_MASK, 0);
    if bits == 0 {
        0
    } else {
        bits | (u64::from(ownership == ClassEdgeOwnership::Borrowed) * HEADER_CLASS_WORD_BORROWED)
    }
}

#[inline]
unsafe fn validated_class_edge_bits(bits: u64) -> Option<u64> {
    if bits == 0 || obj_from_bits(bits).is_none() {
        return Some(0);
    }
    let class_ptr = obj_from_bits(bits).as_ptr()?;
    (unsafe { object_type_id(class_ptr) } == TYPE_ID_TYPE).then_some(bits)
}

#[inline]
unsafe fn class_edge_target(
    ptr: *mut u8,
    snapshot: ObjectAuxSnapshot,
) -> Option<&'static MoltAuxWord> {
    unsafe {
        match snapshot.kind {
            HEADER_AUX_KIND_CLASS_INLINE => Some(&(*header_from_obj_ptr(ptr)).aux),
            HEADER_AUX_KIND_SIDECAR => Some(&sidecar_from_snapshot(snapshot).class_edge),
            HEADER_AUX_KIND_NONE | HEADER_AUX_KIND_STATE_INLINE => None,
            _ => unreachable!("validated aux kind"),
        }
    }
}

/// The class edge an admitted replacement publishes, or `None` when the
/// object refuses `bits`. A caller with fallible preparation asks first, so a
/// refusal leaves the object unchanged.
unsafe fn admitted_class_edge(_py: &PyToken<'_>, ptr: *mut u8, bits: u64) -> Option<u64> {
    crate::gil_assert();
    let flags = unsafe { (*header_from_obj_ptr(ptr)).load_synchronized_flags() };
    if flags & HEADER_FLAG_DEALLOCATING != 0 {
        return None;
    }
    let new_bits = unsafe { validated_class_edge_bits(bits) }?;
    if !unsafe { native_instance::class_edge_fits(ptr, new_bits) } {
        return None;
    }
    if flags & HEADER_FLAG_SCOPED != 0
        && !obj_from_bits(new_bits)
            .as_ptr()
            .is_some_and(|class| unsafe { class_has_stable_nonfinalizing_mro(_py, class) })
    {
        return None;
    }
    let snapshot = unsafe { object_aux_snapshot(ptr) };
    unsafe { class_edge_target(ptr, snapshot) }?;
    Some(new_bits)
}

/// Whether `object_replace_class_edge` would publish `bits` on `ptr`.
pub(crate) unsafe fn object_admits_class_edge(_py: &PyToken<'_>, ptr: *mut u8, bits: u64) -> bool {
    unsafe { admitted_class_edge(_py, ptr, bits).is_some() }
}

unsafe fn replace_published_class_edge(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    bits: u64,
    ownership: ClassEdgeOwnership,
) -> bool {
    let Some(new_bits) = (unsafe { admitted_class_edge(_py, ptr, bits) }) else {
        return false;
    };
    let snapshot = unsafe { object_aux_snapshot(ptr) };
    let Some(target) = (unsafe { class_edge_target(ptr, snapshot) }) else {
        return false;
    };

    let new_owned = new_bits != 0 && ownership == ClassEdgeOwnership::Owned;
    let new_word = class_word(new_bits, ownership);
    let mut old_word = target.load(AtomicOrdering::Acquire);
    loop {
        if old_word == new_word {
            return true;
        }
        if new_owned {
            inc_ref_bits(_py, new_bits);
        }
        match target.compare_exchange(
            old_word,
            new_word,
            AtomicOrdering::AcqRel,
            AtomicOrdering::Acquire,
        ) {
            Ok(_) => {
                let old_bits = unsafe { object_class_bits_from_word(old_word) };
                let old_owned = old_bits != 0 && old_word & HEADER_CLASS_WORD_BORROWED == 0;
                if old_owned {
                    dec_ref_bits(_py, old_bits);
                }
                return true;
            }
            Err(observed) => {
                if new_owned {
                    dec_ref_bits(_py, new_bits);
                }
                old_word = observed;
            }
        }
    }
}

/// Establish a class edge in an already-selected CLASS_INLINE or SIDECAR lane
/// while the object is still unpublished. Constructors must select the lane at
/// allocation and use this, not the published replacement API.
///
/// # Safety
/// `ptr` must not yet be visible to any reader or external registry.
#[must_use]
pub(crate) unsafe fn object_init_class_edge_unpublished(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    bits: u64,
    ownership: ClassEdgeOwnership,
) -> bool {
    crate::gil_assert();
    let Some(new_bits) = (unsafe { validated_class_edge_bits(bits) }) else {
        return false;
    };
    if !unsafe { native_instance::class_edge_fits(ptr, new_bits) } {
        return false;
    }
    let snapshot = unsafe { object_aux_snapshot(ptr) };
    let Some(target) = (unsafe { class_edge_target(ptr, snapshot) }) else {
        return false;
    };
    if target.load(AtomicOrdering::Acquire) != 0 {
        return false;
    }
    if new_bits != 0 && ownership == ClassEdgeOwnership::Owned {
        inc_ref_bits(_py, new_bits);
    }
    // Fresh-object initialization has exclusive ownership. A single release
    // publication is sufficient and avoids the redundant load/CAS loop paid by
    // the genuinely concurrent published replacement path.
    target.store(class_word(new_bits, ownership), AtomicOrdering::Release);
    true
}

/// Clear a class edge during exclusive unpublished rollback and discharge its
/// owned reference exactly once. This is deliberately separate from fresh
/// initialization so the latter can retain its empty-lane invariant.
///
/// # Safety
/// `ptr` must not be visible to any reader or external registry.
#[must_use]
pub(crate) unsafe fn object_clear_class_edge_unpublished(_py: &PyToken<'_>, ptr: *mut u8) -> bool {
    crate::gil_assert();
    let snapshot = unsafe { object_aux_snapshot(ptr) };
    let Some(target) = (unsafe { class_edge_target(ptr, snapshot) }) else {
        return false;
    };
    let old_word = target.swap(0, AtomicOrdering::AcqRel);
    let old_bits = unsafe { object_class_bits_from_word(old_word) };
    if old_bits != 0 && old_word & HEADER_CLASS_WORD_BORROWED == 0 {
        dec_ref_bits(_py, old_bits);
    }
    true
}

/// Atomically publish the common class lane empty and transfer its owned edge
/// to terminal lifecycle custody. Borrowed class identities are simply
/// cleared. The caller releases the returned edge only after every other
/// inline, backing, ABI, and side-registry source is empty.
pub(crate) unsafe fn object_detach_class_edge(ptr: *mut u8) -> u64 {
    let snapshot = unsafe { object_aux_snapshot(ptr) };
    let Some(target) = (unsafe { class_edge_target(ptr, snapshot) }) else {
        return 0;
    };
    let old_word = target.swap(0, AtomicOrdering::AcqRel);
    if old_word & HEADER_CLASS_WORD_BORROWED != 0 {
        0
    } else {
        unsafe { object_class_bits_from_word(old_word) }
    }
}

/// Replace an existing published class lane without changing aux kind/address.
pub(crate) unsafe fn object_replace_class_edge(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    bits: u64,
    ownership: ClassEdgeOwnership,
) -> bool {
    unsafe { replace_published_class_edge(_py, ptr, bits, ownership) }
}

#[inline]
unsafe fn class_header_declares_finalizer(class_ptr: *mut u8) -> bool {
    unsafe {
        object_type_id(class_ptr) == TYPE_ID_TYPE
            && ((*header_from_obj_ptr(class_ptr)).load_metadata_flags()
                & HEADER_FLAG_CLASS_DECLARES_FINALIZER)
                != 0
    }
}

/// Physical layout sealing does not freeze Python behavior. Scoped instances
/// require the absence of a finalizer to survive later calls and class mutation:
/// every MRO member must be immutable and nonfinalizing. Constructor admission
/// and published class replacement share this lifetime requirement.
unsafe fn class_has_stable_nonfinalizing_mro(_py: &PyToken<'_>, class_ptr: *mut u8) -> bool {
    unsafe {
        if object_type_id(class_ptr) != TYPE_ID_TYPE || !class_definition_is_finished(class_ptr) {
            return false;
        }
        let class_bits = MoltObject::from_ptr(class_ptr).bits();
        let mro = crate::class_mro_view(_py, class_ptr);
        mro.first() == Some(&class_bits)
            && mro.iter().copied().all(|bits| {
                obj_from_bits(bits).as_ptr().is_some_and(|member| {
                    object_type_id(member) == TYPE_ID_TYPE
                        && class_is_immutable(_py, member)
                        && !class_header_declares_finalizer(member)
                })
            })
    }
}

/// Finalizer eligibility is a projection of current MRO declaration facts. A
/// sealed class answers from its lifecycle plan, which every declaration and
/// hierarchy change recomputes for the class and its descendants
/// (`lifecycle_plan`); a class without a plan answers from the MRO walk the
/// plan itself uses. Neither allocates nor runs Python.
pub(crate) unsafe fn object_has_finalizer(_py: &PyToken<'_>, ptr: *mut u8) -> bool {
    unsafe {
        if object_type_id(ptr) == TYPE_ID_ASYNC_GENERATOR {
            return crate::async_rt::generators::asyncgen_needs_finalizer(ptr);
        }
        if object_type_id(ptr) == TYPE_ID_GENERATOR {
            return crate::async_rt::generators::generator_needs_finalizer(ptr);
        }
        let Some(class_ptr) = obj_from_bits(object_class_bits(ptr)).as_ptr() else {
            return false;
        };
        if object_type_id(class_ptr) != TYPE_ID_TYPE {
            return false;
        }
        let plan = lifecycle_plan::plan(class_ptr);
        if plan.is_present() {
            plan.has_finalizer()
        } else {
            lifecycle_plan::mro_declares_finalizer(class_ptr)
        }
    }
}

unsafe fn class_lookup_raw_dict_attr(
    _py: &PyToken<'_>,
    class_ptr: *mut u8,
    attr_bits: u64,
) -> Result<Option<u64>, ()> {
    unsafe {
        if object_type_id(class_ptr) != TYPE_ID_TYPE {
            return Ok(None);
        }
        let Some(dict_ptr) = obj_from_bits(layout::class_dict_bits(class_ptr)).as_ptr() else {
            return Ok(None);
        };
        if object_type_id(dict_ptr) != TYPE_ID_DICT {
            return Ok(None);
        }
        crate::dict_get_in_place(_py, dict_ptr, attr_bits)
    }
}

unsafe fn class_lookup_raw_mro_dict_attr(
    _py: &PyToken<'_>,
    class_ptr: *mut u8,
    attr_bits: u64,
) -> Result<Option<u64>, ()> {
    unsafe {
        if let Some(mro) = crate::class_mro_pinned(_py, class_ptr) {
            for class_bits in mro.iter().copied() {
                let Some(candidate) = obj_from_bits(class_bits).as_ptr() else {
                    continue;
                };
                if let Some(bits) = class_lookup_raw_dict_attr(_py, candidate, attr_bits)? {
                    return Ok(Some(bits));
                }
            }
            return Ok(None);
        }
        class_lookup_raw_dict_attr(_py, class_ptr, attr_bits)
    }
}

pub(crate) unsafe fn class_refresh_declared_finalizer_flag(_py: &PyToken<'_>, class_ptr: *mut u8) {
    unsafe {
        crate::gil_assert();
        if object_type_id(class_ptr) != TYPE_ID_TYPE {
            return;
        }
        // Exact namespace lookup allocates no key and cannot invoke equality
        // or descriptor callbacks between dictionary and metadata publication.
        let has_finalizer = obj_from_bits(layout::class_dict_bits(class_ptr))
            .as_ptr()
            .is_some_and(|dict| {
                crate::object::ops::dict_get_str_bytes_borrowed(_py, dict, b"__del__").is_some()
            });

        let header = header_from_obj_ptr(class_ptr);
        let previous = if has_finalizer {
            (*header).fetch_or_flags(HEADER_FLAG_CLASS_DECLARES_FINALIZER)
        } else {
            (*header).fetch_and_flags(!HEADER_FLAG_CLASS_DECLARES_FINALIZER)
        };
        // The declaration is a lifecycle-plan input of this class and every
        // descendant; keep their plans current even before a version bump.
        if ((previous & HEADER_FLAG_CLASS_DECLARES_FINALIZER) != 0) != has_finalizer {
            lifecycle_plan::refresh_family(class_ptr);
        }
    }
}

/// Bytes at the end of every instance payload that are owned by runtime
/// backing, never by user-visible physical fields.
pub(crate) unsafe fn class_reserved_layout_tail(_py: &PyToken<'_>, class_ptr: *mut u8) -> usize {
    if unsafe { class_instance_shape_id(class_ptr) } == ObjectShapeId::DictSubclass {
        layout::DICT_SUBCLASS_RESERVED_TAIL
    } else {
        std::mem::size_of::<u64>()
    }
}

/// Bytes at the start of every instance payload owned by its inherited native
/// representation. Declared fields begin at or after this boundary.
#[inline]
pub(crate) unsafe fn class_reserved_layout_prefix(class_ptr: *mut u8) -> usize {
    layout::class_native_prefix_size_for_type_id(unsafe { class_instance_type_id(class_ptr) })
}

pub(crate) unsafe fn validate_class_field_offsets(
    _py: &PyToken<'_>,
    offsets_ptr: *mut u8,
    field_start: usize,
    field_extent: usize,
) -> Result<(), ()> {
    unsafe {
        for (index, row) in crate::dict_live_entries(offsets_ptr).enumerate() {
            let pair = [row.key, row.value];
            let key_is_exact_string = obj_from_bits(pair[0]).as_ptr().is_some_and(|key| {
                object_type_id(key) == TYPE_ID_STRING
                    && (object_class_bits(key) == 0
                        || crate::builtin_classes_if_initialized(_py)
                            .is_some_and(|classes| object_class_bits(key) == classes.str))
            });
            if !key_is_exact_string {
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::TypeError,
                    "class field-offset keys must be exact strings",
                );
                return Err(());
            }
            let Some(offset) = obj_from_bits(pair[1]).as_int() else {
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::TypeError,
                    "class field offsets must be exact integers",
                );
                return Err(());
            };
            let Ok(offset) = usize::try_from(offset) else {
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::ValueError,
                    "class field offsets must be nonnegative",
                );
                return Err(());
            };
            if offset % std::mem::size_of::<u64>() != 0 {
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::ValueError,
                    "class field offsets must be u64-aligned",
                );
                return Err(());
            }
            if offset < field_start {
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::ValueError,
                    "class field offset overlaps the native instance prefix",
                );
                return Err(());
            }
            if crate::dict_live_entries(offsets_ptr)
                .take(index)
                .any(|prior| obj_from_bits(prior.value).as_int() == Some(offset as i64))
            {
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::ValueError,
                    "distinct class fields cannot share a physical offset",
                );
                return Err(());
            }
            if offset
                .checked_add(std::mem::size_of::<u64>())
                .is_none_or(|end| end > field_extent)
            {
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::ValueError,
                    "class field offset overlaps reserved layout storage",
                );
                return Err(());
            }
        }
        Ok(())
    }
}

/// Seal a class object after bulk definition has materialized its namespace,
/// bases/MRO, and layout metadata.
///
/// Dynamic class attribute mutation still refreshes its own derived facts at the
/// mutation point. Bulk class construction can bypass those setters with raw
/// namespace copies, so every creation path routes through this single seal
/// before instances may be allocated from the class.
pub(crate) unsafe fn class_finish_definition(
    _py: &PyToken<'_>,
    class_ptr: *mut u8,
) -> Result<(), ()> {
    unsafe {
        // Consuming an already sealed layout performs no fallible preparation
        // and must leave an unrelated incoming exception alone.
        if class_definition_is_finished(class_ptr) {
            assert!(
                layout::class_cached_layout_size(class_ptr).is_some(),
                "finished class requires validated cached layout"
            );
            assert_ne!(
                layout::class_field_layout_bits(class_ptr),
                0,
                "finished class requires concrete physical storage"
            );
            return Ok(());
        }
        if crate::exception_pending(_py) {
            return Err(());
        }
        if class_has_policy(class_ptr, CLASS_POLICY_DEFINITION_FINISHING) {
            crate::raise_exception::<()>(
                _py,
                BuiltinExc::RuntimeError,
                "recursive class layout sealing",
            );
            return Err(());
        }
        let finish_guard = ClassDefinitionFinishGuard::begin(class_policy_word(class_ptr));
        // A finished class may be consumed by callback-free GC traversal, so
        // every physical-layout ancestor must already own its concrete record. Seal
        // bases in root-to-leaf order before reading them during this class's
        // construction transaction.
        let ancestors = crate::class_mro_view(_py, class_ptr);
        for ancestor_bits in ancestors.iter().copied().skip(1).rev() {
            let Some(ancestor) = obj_from_bits(ancestor_bits).as_ptr() else {
                continue;
            };
            if ancestor == class_ptr || object_type_id(ancestor) != TYPE_ID_TYPE {
                continue;
            }
            if !class_definition_is_finished(ancestor)
                && class_finish_definition(_py, ancestor).is_err()
            {
                return Err(());
            }
        }
        if !crate::builtins::attr::capture_class_slot_declaration_for_seal(_py, class_ptr)
            || crate::exception_pending(_py)
        {
            return Err(());
        }
        class_refresh_declared_finalizer_flag(_py, class_ptr);
        if crate::exception_pending(_py)
            || !class_storage::class_capture_creation_doc(_py, class_ptr)
        {
            return Err(());
        }
        // All allocation and validation precedes this GIL-held publication.
        // The record is the sole physical authority; its map and size are
        // projections validated together before the finished flag is visible.
        let mut prepared = class_layout::prepare(_py, class_ptr)?;
        prepared.publish(_py, class_ptr);
        finish_guard.complete();
        let class_bits = MoltObject::from_ptr(class_ptr).bits();
        let identity = builtin_classes_if_initialized(_py)
            .map(|classes| lifecycle_plan::ClassIdentity {
                root_object: classes.object == class_bits,
                poll_adapter: classes.is_poll_adapter_class(class_bits),
            })
            .unwrap_or_default();
        lifecycle_plan::publish_sealed(class_ptr, identity);
        // Old namespace/map contents may release callback-capable values only
        // after every descriptor, row, size and finished policy is coherent.
        drop(prepared);
        Ok(())
    }
}

pub(crate) unsafe fn object_mark_has_ptrs(_py: &PyToken<'_>, ptr: *mut u8) {
    unsafe {
        crate::gil_assert();
        (*header_from_obj_ptr(ptr)).fetch_or_flags(HEADER_FLAG_HAS_PTRS);
    }
}

#[inline(always)]
pub(crate) unsafe fn string_len(ptr: *mut u8) -> usize {
    unsafe { layout::InlineBytesStorage::len(ptr) }
}

#[inline(always)]
pub(crate) unsafe fn string_bytes(ptr: *mut u8) -> *const u8 {
    unsafe { layout::InlineBytesStorage::data(ptr) }
}

#[inline(always)]
pub(crate) unsafe fn bytes_len(ptr: *mut u8) -> usize {
    unsafe {
        if object_type_id(ptr) == TYPE_ID_BYTEARRAY {
            return bytearray_len(ptr);
        }
        string_len(ptr)
    }
}

pub(crate) unsafe fn bytes_data(ptr: *mut u8) -> *const u8 {
    unsafe {
        if object_type_id(ptr) == TYPE_ID_BYTEARRAY {
            return bytearray_data(ptr);
        }
        string_bytes(ptr)
    }
}

pub(crate) unsafe fn memoryview_ptr(ptr: *mut u8) -> *mut MemoryView {
    ptr as *mut MemoryView
}

pub(crate) unsafe fn memoryview_owner_bits(ptr: *mut u8) -> u64 {
    unsafe { (*memoryview_ptr(ptr)).owner_bits }
}

pub(crate) unsafe fn memoryview_base_bits(ptr: *mut u8) -> u64 {
    unsafe { (*memoryview_ptr(ptr)).base_bits }
}

pub(crate) unsafe fn memoryview_data(ptr: *mut u8) -> *mut u8 {
    unsafe { (*memoryview_ptr(ptr)).data }
}

pub(crate) unsafe fn memoryview_offset(ptr: *mut u8) -> isize {
    unsafe { (*memoryview_ptr(ptr)).offset }
}

pub(crate) unsafe fn memoryview_len(ptr: *mut u8) -> usize {
    unsafe { (*memoryview_ptr(ptr)).len }
}

pub(crate) unsafe fn memoryview_itemsize(ptr: *mut u8) -> usize {
    unsafe { (*memoryview_ptr(ptr)).itemsize }
}

pub(crate) unsafe fn memoryview_stride(ptr: *mut u8) -> isize {
    unsafe { (*memoryview_ptr(ptr)).stride }
}

pub(crate) unsafe fn memoryview_readonly(ptr: *mut u8) -> bool {
    unsafe { (*memoryview_ptr(ptr)).readonly != 0 }
}

pub(crate) unsafe fn memoryview_ndim(ptr: *mut u8) -> usize {
    unsafe { (*memoryview_ptr(ptr)).ndim as usize }
}

pub(crate) unsafe fn memoryview_released(ptr: *mut u8) -> bool {
    unsafe {
        let view = &*memoryview_ptr(ptr);
        if view.released != 0 {
            return true;
        }
        match view.kind.scope() {
            MemoryViewScope::Expired => true,
            MemoryViewScope::Derived => {
                // The strong anchor edge is detached only together with released.
                let root = obj_from_bits(view.owner_bits)
                    .as_ptr()
                    .expect("callback root");
                (*memoryview_ptr(root)).kind.scope() == MemoryViewScope::Expired
            }
            MemoryViewScope::Independent | MemoryViewScope::Root => false,
        }
    }
}

pub(crate) unsafe fn memoryview_format_bits(ptr: *mut u8) -> u64 {
    unsafe { (*memoryview_ptr(ptr)).format_bits }
}

pub(crate) unsafe fn memoryview_shape_ptr(
    ptr: *mut u8,
) -> *mut crate::object::molt_vec::MoltVec<isize> {
    unsafe { (*memoryview_ptr(ptr)).shape_ptr }
}

pub(crate) unsafe fn memoryview_strides_ptr(
    ptr: *mut u8,
) -> *mut crate::object::molt_vec::MoltVec<isize> {
    unsafe { (*memoryview_ptr(ptr)).strides_ptr }
}

pub(crate) unsafe fn memoryview_shape(ptr: *mut u8) -> Option<&'static [isize]> {
    unsafe {
        let shape_ptr = memoryview_shape_ptr(ptr);
        if shape_ptr.is_null() {
            return None;
        }
        Some(&*shape_ptr)
    }
}

pub(crate) unsafe fn memoryview_strides(ptr: *mut u8) -> Option<&'static [isize]> {
    unsafe {
        let strides_ptr = memoryview_strides_ptr(ptr);
        if strides_ptr.is_null() {
            return None;
        }
        Some(&*strides_ptr)
    }
}

pub(crate) unsafe fn buffer2d_ptr(ptr: *mut u8) -> *mut Buffer2D {
    ptr.cast::<Buffer2D>()
}

/// Boxed `GlobIterState` pointer stored at payload offset 0 of a
/// `TYPE_ID_GLOB_ITER` object payload pointer.
pub(crate) unsafe fn glob_iter_state_ptr(
    ptr: *mut u8,
) -> *mut crate::builtins::io_path_utils::GlobIterState {
    unsafe { *(ptr as *const *mut crate::builtins::io_path_utils::GlobIterState) }
}

pub(crate) unsafe fn file_handle_ptr(ptr: *mut u8) -> *mut MoltFileHandle {
    unsafe { *(ptr as *const *mut MoltFileHandle) }
}

pub(crate) fn maybe_ptr_from_bits(bits: u64) -> Option<*mut u8> {
    let obj = obj_from_bits(bits);
    obj.as_ptr()
}

#[inline(always)]
pub(crate) fn ptr_from_bits(bits: u64) -> *mut u8 {
    let obj = obj_from_bits(bits);
    if obj.is_ptr() {
        return obj.as_ptr().unwrap_or(std::ptr::null_mut());
    }
    if let Some(addr) = obj.as_int()
        && addr >= 0
        && let Some(ptr) = resolve_opaque_ptr(addr as u64)
    {
        return ptr;
    }
    resolve_ptr(bits).unwrap_or(std::ptr::null_mut())
}

#[inline(always)]
pub(crate) fn bits_from_ptr(ptr: *mut u8) -> u64 {
    MoltObject::from_ptr(ptr).bits()
}

/// # Safety
/// Dereferences raw pointer to increment ref count.
pub(crate) unsafe fn molt_inc_ref_attached_body(_py: &crate::PyToken<'_>, ptr: *mut u8) {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            inc_ref_ptr(_py, ptr);
        })
    }
}

/// # Safety
/// Dereferences raw pointer to decrement ref count. Frees memory if count reaches 0.
pub(crate) unsafe fn molt_dec_ref_attached_body(_py: &crate::PyToken<'_>, ptr: *mut u8) {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            dec_ref_ptr(_py, ptr);
        })
    }
}

/// The retain edge every runtime `inc_ref_*` call site inlines. Rejected
/// headers, C-view bridge retains and diagnostics are outlined.
#[inline(always)]
pub(crate) unsafe fn inc_ref_ptr(_py: &PyToken<'_>, ptr: *mut u8) {
    unsafe {
        crate::gil_assert();
        if ptr.is_null() {
            return;
        }
        let header_ptr = ptr.sub(std::mem::size_of::<MoltHeader>()) as *mut MoltHeader;
        let type_id = (*header_ptr).type_id;
        // Type-id validity is a MEMORY-SAFETY boundary, not a debug concern: a
        // header whose `type_id` is out of the valid heap range means `ptr` does
        // not point at a live molt object (use-after-free, wild pointer, or
        // corrupted header). Touching its `flags`/`ref_count` below — and later
        // routing it through the dealloc switch keyed on `type_id` — would be UB.
        // Fail closed in ALL profiles via the single canonical validator
        // (`is_valid_heap_type_id`), never a stripped `debug_assert!` with a
        // duplicate looser range that drifts from the authority.
        if !is_valid_heap_type_id(type_id) {
            fatal_invalid_inc_ref_header(ptr, type_id);
        }
        let header_flags = (*header_ptr).load_synchronized_flags();
        if header_flags & HEADER_FLAG_IMMORTAL != 0 {
            return;
        }
        if header_flags & HEADER_FLAG_DEALLOCATING != 0 {
            fatal_inc_ref_after_terminal_death();
        }
        let trace = rc_transition_trace_enabled();
        if trace {
            trace_inc_ref_before(header_ptr, ptr, type_id);
        }
        let previous = (*header_ptr).retain_owned_mirrored(
            MoltObject::from_ptr(ptr).bits(),
            1,
            "inc_ref_ptr",
            header_flags,
        );
        if trace {
            trace_inc_ref_after(header_ptr, ptr, previous);
        }
    }
}

#[cold]
#[inline(never)]
fn fatal_invalid_inc_ref_header(ptr: *mut u8, type_id: u32) -> ! {
    eprintln!(
        "molt fatal: invalid object header in inc_ref ptr=0x{:x} type_id={} \
         (use-after-free or corrupted header)",
        ptr as usize, type_id
    );
    std::process::abort()
}

#[cold]
#[inline(never)]
fn fatal_inc_ref_after_terminal_death() -> ! {
    eprintln!("molt fatal: owned INCREF attempted after terminal death");
    std::process::abort()
}

/// Pre-retain `inc_ref_ptr` diagnostics, reached only when
/// `rc_transition_trace_enabled()`; every knob still applies its own filter.
#[cold]
#[inline(never)]
unsafe fn trace_inc_ref_before(header_ptr: *mut MoltHeader, ptr: *mut u8, type_id: u32) {
    unsafe {
        // Debug: trace bigint refcount increments
        if type_id == TYPE_ID_BIGINT && debug_bigint_rc() {
            let old = (*header_ptr).owned_ref_count_snapshot();
            eprintln!(
                "BIGINT_RC_INC ptr=0x{:x} count={} → {}",
                ptr as usize,
                old,
                old + 1
            );
        }
        if type_id == TYPE_ID_EXCEPTION && trace_exception_rc() {
            let old = (*header_ptr).owned_ref_count_snapshot();
            eprintln!("EXC_RC_INC ptr=0x{:x} {}→{}", ptr as usize, old, old + 1);
        }
        if trace_rc_type_filter() == Some(type_id) {
            let old = (*header_ptr).owned_ref_count_snapshot();
            eprintln!(
                "MOLT_RC_INC type={} ptr=0x{:x} {}→{}",
                type_id,
                ptr as usize,
                old,
                old + 1
            );
        }
    }
}

/// Post-retain `inc_ref_ptr` diagnostics; `previous` is the pre-retain count.
#[cold]
#[inline(never)]
unsafe fn trace_inc_ref_after(header_ptr: *mut MoltHeader, ptr: *mut u8, previous: u32) {
    unsafe {
        let new_count = previous + 1;
        if debug_rc_object() {
            let header = &*header_ptr;
            if header.type_id == TYPE_ID_OBJECT && object_class_edge_is_borrowed(ptr) {
                eprintln!("molt rc inc ptr=0x{:x} count={}", ptr as usize, new_count);
            }
        }
        if debug_file_rc() {
            let header = &*header_ptr;
            if header.type_id == TYPE_ID_FILE_HANDLE {
                eprintln!(
                    "molt file rc inc ptr=0x{:x} count={}",
                    ptr as usize, new_count
                );
            }
        }
    }
}

/// Batched increment: apply one checked typed transition for `count` retained
/// references instead of repeating the single-reference validation path.
///
/// # Safety
/// Dereferences raw pointer to increment ref count.
pub(crate) unsafe fn inc_ref_n_ptr(_py: &PyToken<'_>, ptr: *mut u8, count: usize) {
    unsafe {
        crate::gil_assert();
        if ptr.is_null() || count == 0 {
            return;
        }
        let header_ptr = ptr.sub(std::mem::size_of::<MoltHeader>()) as *mut MoltHeader;
        // Type-id validity is a MEMORY-SAFETY boundary (mirror `inc_ref_ptr`):
        // a corrupted/freed header must not have its `flags`/`ref_count` touched.
        let type_id = (*header_ptr).type_id;
        if !is_valid_heap_type_id(type_id) {
            eprintln!(
                "molt fatal: invalid object header in inc_ref_n ptr=0x{:x} type_id={} \
                 (use-after-free or corrupted header)",
                ptr as usize, type_id
            );
            std::process::abort();
        }
        let header_flags = (*header_ptr).load_synchronized_flags();
        if header_flags & HEADER_FLAG_IMMORTAL != 0 {
            return;
        }
        if header_flags & HEADER_FLAG_DEALLOCATING != 0 {
            eprintln!("molt fatal: owned batched INCREF attempted after terminal death");
            std::process::abort();
        }
        let previous = (*header_ptr).retain_owned_mirrored(
            MoltObject::from_ptr(ptr).bits(),
            count,
            "inc_ref_n_ptr",
            header_flags,
        );
        let new_count = previous as usize + count;
        if trace_rc_type_filter() == Some(type_id) {
            eprintln!(
                "MOLT_RC_INC_N type={} ptr=0x{:x} {}→{} by={}",
                type_id, ptr as usize, previous, new_count, count
            );
        }
        if debug_rc_object() {
            let header = &*header_ptr;
            if header.type_id == TYPE_ID_OBJECT && object_class_edge_is_borrowed(ptr) {
                eprintln!(
                    "molt rc inc_n ptr=0x{:x} count={} by={}",
                    ptr as usize, new_count, count
                );
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static FINALIZER_WINDOW_TEST_HOOK: std::cell::Cell<Option<fn(u64)>> = const {
        std::cell::Cell::new(None)
    };
    static FINALIZER_RESOURCE_TEST_HOOK: std::cell::Cell<Option<(FinalizerResourceStage, FinalizerResourceTestHook)>> = const {
        std::cell::Cell::new(None)
    };
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FinalizerResourceStage {
    RawRetained,
    BoundOwned,
}

#[cfg(test)]
type FinalizerResourceTestHook = for<'py> fn(&PyToken<'py>, FinalizerResourceStage, u64, u64);

#[cfg(test)]
fn run_finalizer_resource_test_hook(
    py: &PyToken<'_>,
    stage: FinalizerResourceStage,
    raw_bits: u64,
    bound_bits: u64,
) {
    FINALIZER_RESOURCE_TEST_HOOK.with(|slot| {
        if let Some((target, hook)) = slot.get()
            && target == stage
        {
            slot.set(None);
            hook(py, stage, raw_bits, bound_bits);
        }
    });
}

/// Run the object's `__del__` finalizer INSIDE an already-open revival window.
///
/// CONTRACT: the caller (`dec_ref_ptr`) has already opened the revival window —
/// the object is live at rc≥1 across this whole call — and owns the single
/// closing `dec_ref` + resurrection check that follows. This function therefore
/// does NOT touch the refcount itself; it only runs `__del__` (under the
/// CPython-faithful exception save/clear/restore + synthetic-handler-frame
/// dance) and sets `HEADER_FLAG_FINALIZER_RAN` so the finalizer is run at most
/// once per object lifetime. Objects with no finalizer (or whose finalizer
/// already ran) return immediately without side effects. The caller checks
/// resurrection before committing death and clearing ordinary instance weakrefs.
/// Generator weakrefs have already been cleared, following `gen_dealloc`.
unsafe fn run_object_finalizer_in_revival_window(py: &PyToken<'_>, ptr: *mut u8) {
    let header_ptr = unsafe { header_from_obj_ptr(ptr) };
    let obj_bits = MoltObject::from_ptr(ptr).bits();
    if !unsafe { object_has_finalizer(py, ptr) } {
        return;
    }
    if (unsafe { (*header_ptr).load_synchronized_flags() } & HEADER_FLAG_FINALIZER_RAN) != 0 {
        return;
    }
    if unsafe { object_type_id(ptr) } == TYPE_ID_ASYNC_GENERATOR {
        unsafe {
            (*header_ptr).fetch_or_flags(HEADER_FLAG_FINALIZER_RAN);
            asyncgen_call_finalizer(py, ptr);
        }
        return;
    }
    if unsafe { object_type_id(ptr) } == TYPE_ID_GENERATOR {
        unsafe {
            (*header_ptr).fetch_or_flags(HEADER_FLAG_FINALIZER_RAN);
            crate::async_rt::generators::generator_call_finalizer(py, ptr);
        }
        return;
    }
    #[cfg(test)]
    FINALIZER_WINDOW_TEST_HOOK.with(|slot| {
        if let Some(hook) = slot.replace(None) {
            hook(MoltObject::from_ptr(ptr).bits());
        }
    });
    let class_bits = unsafe { object_class_bits(ptr) };
    if class_bits == 0 || obj_from_bits(class_bits).is_none() {
        return;
    }
    // Runtime builtin exclusions are identities, never user-controlled names.
    // An ordinary class or metaclass named frame/traceback remains eligible.
    let builtins = crate::builtin_classes(py);
    if class_bits == builtins.traceback || class_bits == builtins.frame {
        return;
    }
    // CPython `PyObject_CallFinalizer` runs the complete finalizer operation with
    // a CLEAN exception state: `_PyErr_GetRaisedException` FETCHES (saves AND
    // clears) any in-flight exception before `tp_finalize`, then
    // `_PyErr_SetRaisedException` restores it afterward. The detach must precede
    // even `__del__` key acquisition and MRO lookup: dictionary hashing treats an
    // already-pending exception as a failed probe, which otherwise suppresses
    // finalization during failed type construction before the callable is found.
    // The fetch-and-clear is load-bearing: when an exception is
    // unwinding the frame (a frame-local whose last reference dies on a `raise`
    // with no local handler), CPython still runs `__del__` during that unwind — it
    // does NOT skip the finalizer because an exception is pending. molt previously
    // SAVED the surrounding exception (below) but never cleared it, so the
    // `!exception_pending` gate guarding the `__del__` call — whose real purpose is
    // to detect a binding-time raise from `descriptor_bind` — wrongly suppressed
    // `__del__` on EVERY exception-unwind path (`resurrect_during_exception_unwind`:
    // the finalizer-aware DecRef is correctly placed and runs, but `__del__` never
    // fired → a dropped finalizer == leak, `box_len 0` vs CPython `1`). Mirror
    // CPython exactly: capture the in-flight exception, keep it alive across the
    // clear, then CLEAR so the binding + call run clean. It is restored after the
    // finalizer (the unraisable-write + restore block below).
    // Run `__del__` binding/call under a SYNTHETIC exception-handler frame so an
    // uncaught raise inside it is recorded VALUE-BASED and swallowed below,
    // instead of killing the process. ROOT CAUSE of #65 (definitively measured):
    // when a raise reaches `molt_raise` with `exception_handler_active()` false
    // (the `EXCEPTION_HANDLER_DEPTH` zero), molt's uncaught-exception terminator runs
    // `std::process::exit(1)` (exceptions.rs). It is NOT a "native unwind" (that
    // misdiagnosis drove the now-reverted deferral apparatus) — it is a hard
    // process exit, which is why `catch_unwind` caught nothing and a baseline
    // change did nothing (the baseline does not gate the terminator; an empty
    // handler stack does). A finalizer runs at an empty handler stack unless a
    // surrounding `try:` happens to leave a frame on it — that is the observed
    // composition dependence. Pushing exactly one handler frame here makes
    // `molt_raise` take the value-based path, `call_callable0` return, and the
    // swallow run in EVERY context — CPython's implicit "ignore exceptions during
    // finalization" boundary, in runtime form. This mirrors the compiled
    // try-frame (`molt_exception_push`/`molt_exception_pop`); no `catch_unwind`, no
    // backend landing pad, no deferral, and `__del__` still runs INLINE at the
    // rc→0 point so finalization stays CPython-prompt.
    // The finalizer may replace/delete its own class attribute. Retain the raw
    // callable across the call and post-failure policy repr/context reporting.
    let raw_del_context_bits = std::cell::Cell::new(0_u64);
    let raw_del_owner = std::cell::RefCell::new(None::<crate::PtrDropGuard<'_>>);
    crate::builtins::exceptions::run_unraisable_with_policy(
        py,
        || {
            let raw_del_bits = raw_del_context_bits.get();
            if crate::object::ops_sys::runtime_target_minor(py) >= 14 {
                let rendered =
                    crate::builtins::exceptions::unraisable_context_repr(py, raw_del_bits);
                (
                    MoltObject::none().bits(),
                    Some(format!(
                        "Exception ignored while calling deallocator {rendered}"
                    )),
                )
            } else {
                (raw_del_bits, None)
            }
        },
        || {
            let Some(del_name_bits) = crate::NameId::DunderDel.owned_bits(py) else {
                return;
            };
            let _del_name_owner = obj_from_bits(del_name_bits)
                .as_ptr()
                .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
            let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
                return;
            };
            let raw_del_bits =
                match unsafe { class_lookup_raw_mro_dict_attr(py, class_ptr, del_name_bits) } {
                    Ok(Some(bits)) => bits,
                    Ok(None) | Err(()) => return,
                };
            inc_ref_bits(py, raw_del_bits);
            drop(
                raw_del_owner.replace(
                    obj_from_bits(raw_del_bits)
                        .as_ptr()
                        .map(|__ptr| crate::PtrDropGuard::new(py, __ptr)),
                ),
            );
            raw_del_context_bits.set(raw_del_bits);
            unsafe {
                (*header_ptr).fetch_or_flags(HEADER_FLAG_FINALIZER_RAN);
            }
            #[cfg(test)]
            run_finalizer_resource_test_hook(
                py,
                FinalizerResourceStage::RawRetained,
                raw_del_bits,
                0,
            );
            let _exception_scope = crate::builtins::exceptions::ExceptionStackScope::push(py);
            let del_bits = match unsafe {
                crate::builtins::attr::descriptor_bind(
                    py,
                    raw_del_bits,
                    Some(MoltObject::from_ptr(class_ptr).bits()),
                    Some(obj_bits),
                )
            } {
                Ok(Some(bits)) => bits,
                Ok(None) | Err(()) => return,
            };
            let _del_owner = (del_bits != 0)
                .then(|| obj_from_bits(del_bits).as_ptr())
                .flatten()
                .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
            #[cfg(test)]
            run_finalizer_resource_test_hook(
                py,
                FinalizerResourceStage::BoundOwned,
                raw_del_bits,
                del_bits,
            );
            if del_bits != 0 && !crate::exception_pending(py) {
                let result_bits = unsafe { crate::call_callable0(py, del_bits) };
                let _result_owner = (!obj_from_bits(result_bits).is_none())
                    .then(|| obj_from_bits(result_bits).as_ptr())
                    .flatten()
                    .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
            }
        },
    );
    // CPython `PyObject_CallFinalizer` tail: an exception raised DURING the
    // finalizer (`__del__` itself, or the `descriptor_bind` above) is ignored —
    // `PyErr_WriteUnraisable` writes it to stderr and clears it — and only THEN is
    // any saved surrounding exception restored (`_PyErr_SetRaisedException`). The
    // prior exception was fetched-and-cleared before the finalizer ran, so any
    // pending exception here is unambiguously the finalizer's own raise: write it
    // unraisable and clear, regardless of whether a surrounding exception existed.
    // `__del__` ran under the synthetic handler frame above, so `molt_raise`
    // recorded the raise value-based rather than running the uncaught-exception
    // process-exit terminator (#65) — this branch is reachable.
    // The caller retains the revival pin until its resurrection verdict. On
    // committed death the same storage stays pinned across weakref callbacks;
    // those callbacks cannot upgrade a referent whose death has committed.
}

/// Cyclic-collector finalizer: run `__del__` once without the acyclic rc=0
/// resurrection verdict. Cyclic resurrection is detected by the collector's
/// second reachability partition after finalizers run.
///
/// # Safety
/// `ptr` is a live unreachable object and the GIL is held.
pub(crate) unsafe fn maybe_run_object_finalizer_for_cycle(py: &PyToken<'_>, ptr: *mut u8) {
    unsafe { run_object_finalizer_in_revival_window(py, ptr) };
}

unsafe fn drop_detached_tracked_vec<T>(vec_ptr: *mut crate::object::molt_vec::MoltVec<T>) {
    if !vec_ptr.is_null() {
        drop(unsafe { backing::tracked_vec_box_from_raw(vec_ptr) });
    }
}

unsafe fn drop_detached_linear_builder_vec(ptr: *mut u8) {
    unsafe {
        let slot = ptr as *mut *mut crate::object::molt_vec::MoltVec<u64>;
        let vec_ptr = slot.replace(std::ptr::null_mut());
        if vec_ptr.is_null() {
            return;
        }
        drop(backing::tracked_vec_box_from_raw(vec_ptr));
    }
}

#[inline]
fn terminal_resource_drop_no_unwind(drop_resources: impl FnOnce()) {
    #[cfg(panic = "unwind")]
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(drop_resources)).is_err() {
        std::process::abort();
    }
    #[cfg(not(panic = "unwind"))]
    drop_resources();
}

/// The leak-gauge and per-type counters of one terminal free, reached only
/// when profiling is on: the free path tests the switch once, not per counter.
#[cold]
#[inline(never)]
fn record_terminal_deallocation(py: &PyToken<'_>, type_id: u32, bytes: u64) {
    profile_hit(py, &DEALLOC_COUNT);
    profile_hit_bytes(py, &DEALLOC_BYTES_TOTAL, bytes);
    profile_dealloc_type(py, type_id, bytes);
}

/// The counters of one object allocation, reached only when profiling is on:
/// the allocation path tests the switch once, not per counter.
#[cold]
#[inline(never)]
fn record_allocation_profile(
    py: &PyToken<'_>,
    header: *mut MoltHeader,
    type_id: u32,
    alloc_size: usize,
) {
    let aux_kind = unsafe { header_aux_snapshot(header) }.kind;
    profile_hit(py, &ALLOC_COUNT);
    profile_hit_bytes(py, &ALLOC_BYTES_TOTAL, alloc_size as u64);
    profile_alloc_aux_kind(py, aux_kind);
    profile_alloc_type(py, type_id);
    profile_alloc_type_bytes(py, type_id, alloc_size);
}

/// The boxed allocation shape owns all words, including the payload tail. No
/// named field table or trailing instance-dictionary word exists in this shape.
unsafe fn boxed_payload_field_slots(ptr: *mut u8) -> impl Iterator<Item = *mut u64> {
    let words = unsafe { object_payload_size(ptr) } / std::mem::size_of::<u64>();
    (0..words).map(move |index| unsafe { ptr.cast::<u64>().add(index) })
}

/// Typed projection of the payload edges layered under OBJECT/WEAKREF.
/// Common class, inline-field, and instance-dict edges are owned by the heap
/// lifecycle dispatcher; this function enumerates only the selected subshape.
pub(crate) unsafe fn object_shape_visit_owned_edges(
    py: &PyToken<'_>,
    ptr: *mut u8,
    mut visit: impl FnMut(u64),
) {
    let shape = object_shape_id(ptr);
    if object_shape_is_task(shape) {
        let slots = unsafe { object_payload_size(ptr) } / std::mem::size_of::<u64>();
        let first_python_slot = usize::from(!matches!(
            object_shape_resource_slot(shape),
            ObjectShapeResourceSlot::None
        ));
        for index in first_python_slot..slots {
            visit(unsafe { *(ptr as *const u64).add(index) });
        }
        crate::async_rt::scheduler::task_visit_owned_edges(py, ptr, &mut visit);
        return;
    }
    unsafe {
        match object_shape_lifecycle_family(shape) {
            ObjectShapeLifecycleFamily::Plain => {}
            ObjectShapeLifecycleFamily::BoxedFields => {
                for slot in boxed_payload_field_slots(ptr) {
                    visit(*slot);
                }
            }
            ObjectShapeLifecycleFamily::DictSubclass => {
                if let Some(slot) = layout::dict_subclass_storage_slot(ptr) {
                    visit(*slot);
                }
            }
            ObjectShapeLifecycleFamily::Operator => {
                crate::builtins::operator::operator_visit_owned_edges(shape, ptr, visit);
            }
            ObjectShapeLifecycleFamily::Functools => {
                crate::builtins::functools::functools_visit_owned_edges(shape, ptr, visit);
            }
            ObjectShapeLifecycleFamily::Contextvars => {
                crate::builtins::contextvars::contextvars_visit_owned_edges(shape, ptr, visit);
            }
            ObjectShapeLifecycleFamily::Types => {
                crate::builtins::types::types_visit_owned_edges(shape, ptr, visit);
            }
            ObjectShapeLifecycleFamily::Itertools => {
                #[cfg(feature = "stdlib_itertools")]
                molt_runtime_itertools::itertools::itertools_visit_owned_edges(
                    shape as u16,
                    ptr,
                    visit,
                );
                #[cfg(not(feature = "stdlib_itertools"))]
                crate::builtins::itertools::itertools_visit_owned_edges(shape as u16, ptr, visit);
            }
            ObjectShapeLifecycleFamily::Task => {
                unreachable!("task family bypassed task projection")
            }
        }
    }
}

/// Idempotently detach and release every mutable edge owned by an OBJECT
/// subshape. State is published empty before any DECREF can re-enter it.
pub(crate) unsafe fn object_shape_clear_cycle_edges(
    py: &PyToken<'_>,
    ptr: *mut u8,
    detached_sink: &mut heap_lifecycle::DetachedEdgeSink,
) {
    let shape = object_shape_id(ptr);
    if object_shape_is_task(shape) {
        let slots = unsafe { object_payload_size(ptr) } / std::mem::size_of::<u64>();
        let none = MoltObject::none().bits();
        let resource_slot = object_shape_resource_slot(shape);
        // Only an I/O-driver future owns a socket or websocket slot, and such
        // futures exist only with a networking provider.
        #[cfg(not(molt_net))]
        assert!(
            resource_slot == ObjectShapeResourceSlot::None,
            "I/O wait futures require a networking provider"
        );
        #[cfg(molt_net)]
        let detached_resource = match resource_slot {
            ObjectShapeResourceSlot::IoSocket => io_wait_detach_resource(ptr),
            ObjectShapeResourceSlot::Websocket => ws_wait_detach_resource(ptr),
            ObjectShapeResourceSlot::None => none,
        };
        let first_python_slot = usize::from(resource_slot != ObjectShapeResourceSlot::None);
        for index in first_python_slot..slots {
            let bits = unsafe { (ptr as *mut u64).add(index).replace(none) };
            detached_sink.detach_if_heap(bits);
        }
        crate::async_rt::scheduler::task_detach_owned_edges(py, ptr, detached_sink);
        #[cfg(molt_net)]
        match resource_slot {
            ObjectShapeResourceSlot::IoSocket => detached_sink.detach_resource(
                heap_lifecycle::DetachedResource::IoSocket(detached_resource),
            ),
            ObjectShapeResourceSlot::Websocket => detached_sink.detach_resource(
                heap_lifecycle::DetachedResource::Websocket(detached_resource),
            ),
            ObjectShapeResourceSlot::None => {}
        }
        return;
    }
    unsafe {
        match object_shape_lifecycle_family(shape) {
            ObjectShapeLifecycleFamily::Plain => {}
            ObjectShapeLifecycleFamily::BoxedFields => {
                for slot in boxed_payload_field_slots(ptr) {
                    detached_sink.detach_if_heap(slot.replace(MoltObject::none().bits()));
                }
            }
            ObjectShapeLifecycleFamily::DictSubclass => {
                if let Some(slot) = layout::dict_subclass_storage_slot(ptr) {
                    detached_sink.detach_if_heap(slot.replace(0));
                }
            }
            ObjectShapeLifecycleFamily::Operator => {
                crate::builtins::operator::operator_detach_owned_edges(shape, ptr, |bits| {
                    detached_sink.detach_if_heap(bits)
                });
            }
            ObjectShapeLifecycleFamily::Functools => {
                crate::builtins::functools::functools_detach_owned_edges(shape, ptr, |bits| {
                    detached_sink.detach_if_heap(bits)
                });
            }
            ObjectShapeLifecycleFamily::Contextvars => {
                crate::builtins::contextvars::contextvars_clear_cycle_edges(
                    shape,
                    ptr,
                    detached_sink,
                );
            }
            ObjectShapeLifecycleFamily::Types => {
                crate::builtins::types::types_detach_owned_edges(shape, ptr, |bits| {
                    detached_sink.detach_if_heap(bits)
                });
            }
            ObjectShapeLifecycleFamily::Itertools => {
                #[cfg(feature = "stdlib_itertools")]
                molt_runtime_itertools::itertools::itertools_detach_owned_edges(
                    shape as u16,
                    ptr,
                    |bits| detached_sink.detach_if_heap(bits),
                );
                #[cfg(not(feature = "stdlib_itertools"))]
                crate::builtins::itertools::itertools_detach_owned_edges(
                    shape as u16,
                    ptr,
                    |bits| detached_sink.detach_if_heap(bits),
                );
            }
            ObjectShapeLifecycleFamily::Task => unreachable!("task family bypassed task clear"),
        }
        match object_shape_lifecycle_family(shape) {
            ObjectShapeLifecycleFamily::Functools => {
                detached_sink.detach_resource(heap_lifecycle::DetachedResource::Functools(
                    crate::builtins::functools::functools_detach_typed_resources(shape, ptr),
                ))
            }
            ObjectShapeLifecycleFamily::Itertools => {
                #[cfg(feature = "stdlib_itertools")]
                detached_sink.detach_resource(heap_lifecycle::DetachedResource::Itertools(
                    molt_runtime_itertools::itertools::itertools_detach_typed_resources(
                        shape as u16,
                        ptr,
                    ),
                ));
                #[cfg(not(feature = "stdlib_itertools"))]
                detached_sink.detach_resource(heap_lifecycle::DetachedResource::Itertools(
                    crate::builtins::itertools::itertools_detach_typed_resources(shape as u16, ptr),
                ));
            }
            _ => {}
        }
    }
}

/// # Safety
/// Dereferences raw pointer to decrement ref count. Frees memory if count reaches 0.
#[inline(always)]
pub(crate) unsafe fn dec_ref_ptr(py: &PyToken<'_>, ptr: *mut u8) {
    unsafe { dec_ref_ptr_with_validated_type_id(py, ptr, None) }
}

/// Terminal release entry for a caller that already validated the header while
/// holding the same GIL token. This preserves rich bits/frame diagnostics at
/// the object ABI without paying a second header load and range branch on every
/// generated `DecRef`.
#[inline(always)]
pub(crate) unsafe fn dec_ref_ptr_validated(py: &PyToken<'_>, ptr: *mut u8, type_id: u32) {
    debug_assert!(is_valid_heap_type_id(type_id));
    unsafe { dec_ref_ptr_with_validated_type_id(py, ptr, Some(type_id)) }
}

/// The release edge every runtime `dec_ref_*` call site inlines. Rejected
/// headers, C-view bridge releases, diagnostics and the rc->0 transaction are
/// outlined, so each call site carries only the ordinary owner release.
#[inline(always)]
unsafe fn dec_ref_ptr_with_validated_type_id(
    py: &PyToken<'_>,
    mut ptr: *mut u8,
    mut validated_type_id: Option<u32>,
) {
    unsafe {
        crate::gil_assert();
        loop {
            if ptr.is_null() {
                return;
            }
            let header_ptr = ptr.sub(std::mem::size_of::<MoltHeader>()) as *mut MoltHeader;
            let type_id = validated_type_id.unwrap_or_else(|| (*header_ptr).type_id);
            // Type-id validity is a MEMORY-SAFETY boundary (see `inc_ref_ptr`). This
            // `type_id` drives the dealloc switch below (reading type-specific inner
            // pointers and freeing the backing memory), so an out-of-range value —
            // use-after-free, wild pointer, or corrupted header — would corrupt
            // unrelated memory. Fail closed in ALL profiles via the single canonical
            // validator before reading any other header field. `molt_dec_ref_obj`
            // already guards the bits-based entry; this closes the ptr-based hot path
            // it short-circuits past, so both DecRef entry points share one authority.
            if validated_type_id.is_none() && !is_valid_heap_type_id(type_id) {
                fatal_invalid_dec_ref_header(ptr, type_id);
            }
            let header_flags = (*header_ptr).load_synchronized_flags();
            let header_size_class = (*header_ptr).size_class;
            let header_aux = header_aux_snapshot(header_ptr);
            if (header_flags & HEADER_FLAG_IMMORTAL) != 0 {
                return;
            }
            // A zero refcount at dec_ref entry is an ownership invariant violation.
            // Do not make dec_ref idempotent: a stale post-free pointer may already
            // alias allocator metadata or a different object, so continuing would
            // corrupt unrelated runtime state.
            let (prev, should_finalize) = if header_flags & HEADER_FLAG_HAS_ABI_VIEW != 0 {
                release_abi_view_owner(ptr, header_ptr)
            } else {
                let release = (*header_ptr).release_owned("dec_ref_ptr");
                (release.previous(), release.reached_zero())
            };
            if rc_transition_trace_enabled() {
                trace_dec_ref_transition(ptr, type_id, prev);
            }
            if should_finalize {
                let next_tee_link = dec_ref_ptr_terminal(
                    py,
                    ptr,
                    type_id,
                    header_flags,
                    header_size_class,
                    header_aux,
                );
                if let Some(next) = next_tee_link {
                    // Terminal retirement transferred this sole edge before
                    // releasing children. A shared or C-rooted successor simply
                    // consumes the edge through its normal refcount transaction.
                    ptr = obj_from_bits(next).as_ptr().expect("owned tee block link");
                    validated_type_id = None;
                    continue;
                }
            }
            break;
        }
    }
}

/// Canonical C-view owner release for `dec_ref_ptr`. Views are rare, so the
/// bridge transaction stays out of every inlined release edge.
#[inline(never)]
unsafe fn release_abi_view_owner(ptr: *mut u8, header_ptr: *mut MoltHeader) -> (u32, bool) {
    unsafe {
        let bits = MoltObject::from_ptr(ptr).bits();
        // A collector pin prevents terminal destruction. It is discounted
        // only by effective_gc_refcount, never by physical owner release.
        let transition = molt_cpython_abi::bridge::GLOBAL_BRIDGE
            .transition_runtime_owner_release(
                bits,
                0,
                || (*header_ptr).release_owned("dec_ref_ptr").previous(),
                || (*header_ptr).restore_stable_view_hold(),
            )
            .unwrap_or_else(|| {
                eprintln!("molt fatal: canonical ABI view disappeared during owner release");
                std::process::abort();
            });
        (transition.previous(), transition.should_finalize())
    }
}

/// `dec_ref_ptr` per-transition diagnostics, reached only when
/// `rc_transition_trace_enabled()`; every knob still applies its own filter.
#[cold]
#[inline(never)]
unsafe fn trace_dec_ref_transition(ptr: *mut u8, type_id: u32, prev: u32) {
    unsafe {
        if type_id == TYPE_ID_EXCEPTION && trace_exception_rc() {
            eprintln!("EXC_RC_DEC ptr=0x{:x} {}→{}", ptr as usize, prev, prev - 1);
        }
        if trace_rc_type_filter() == Some(type_id) {
            eprintln!(
                "MOLT_RC_DEC type={} ptr=0x{:x} {}→{}",
                type_id,
                ptr as usize,
                prev,
                prev.saturating_sub(1)
            );
        }
        if type_id == TYPE_ID_OBJECT && debug_object_rc() {
            if prev == 1 {
                eprintln!("[OBJECT DEC→0 FREE] ptr=0x{:x}", ptr as usize);
            } else {
                eprintln!(
                    "[OBJECT DEC {}→{}] ptr=0x{:x}",
                    prev,
                    prev.saturating_sub(1),
                    ptr as usize
                );
            }
        }
        // Debug: trace bigint refcount decrements
        if type_id == TYPE_ID_BIGINT && debug_bigint_rc() {
            eprintln!(
                "BIGINT_RC_DEC ptr=0x{:x} count={} → {}",
                ptr as usize,
                prev,
                prev.saturating_sub(1)
            );
            if prev == 1 {
                eprintln!("  BIGINT FREED at ptr=0x{:x}", ptr as usize);
            }
        }
        if debug_file_rc() && type_id == TYPE_ID_FILE_HANDLE {
            eprintln!(
                "molt file rc dec ptr=0x{:x} count={}",
                ptr as usize,
                prev.saturating_sub(1)
            );
        }
        if debug_rc_object() && type_id == TYPE_ID_OBJECT && object_class_edge_is_borrowed(ptr) {
            eprintln!(
                "molt rc dec ptr=0x{:x} count={}",
                ptr as usize,
                prev.saturating_sub(1)
            );
        }
    }
}

#[cold]
#[inline(never)]
fn fatal_invalid_dec_ref_header(ptr: *mut u8, type_id: u32) -> ! {
    eprintln!(
        "molt fatal: invalid object header in dec_ref ptr=0x{:x} type_id={} \
         (use-after-free or corrupted header)",
        ptr as usize, type_id
    );
    if runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_INVALID_DECREF) {
        eprintln!(
            "molt invalid dec_ref backtrace:\n{}",
            std::backtrace::Backtrace::force_capture()
        );
    }
    std::process::abort()
}

/// The rc->0 transaction of `dec_ref_ptr`: the finalizer and weakref revival
/// window, terminal edge detach, typed resource teardown and physical free. It
/// stays out of line so the release edge inlined at every runtime `dec_ref_*`
/// call site does not carry a private copy of this lifecycle. The `header_*`
/// arguments are the caller's pre-release header snapshot.
#[inline(never)]
unsafe fn dec_ref_ptr_terminal(
    py: &PyToken<'_>,
    ptr: *mut u8,
    type_id: u32,
    header_flags: u32,
    header_size_class: u16,
    header_aux: ObjectAuxSnapshot,
) -> Option<u64> {
    unsafe {
        if type_id == TYPE_ID_OBJECT
            && free_plain_leaf(py, ptr, header_flags, header_size_class, header_aux)
        {
            return None;
        }
        bounded_release::release(
            py,
            bounded_release::TerminalRelease {
                ptr: std::ptr::NonNull::new(ptr).expect("terminal object"),
                type_id,
                header_flags,
                header_size_class,
                header_aux,
            },
        )
    }
}

/// Free a plain instance whose death nothing can observe, without the
/// bounded-release frame (call_anatomy.md 4.5, "Implementation (object
/// lifecycle)", step 3). The snapshot must show no weak reference, C view,
/// scheduler retain, scoped storage or pointer field (field-slot invariant 4:
/// while `HAS_PTRS` is clear every field holds an immediate or the immortal
/// missing word, and there is no dictionary), an owned inline class edge, and
/// a class plan for plain instances with no finalizer anywhere in the MRO.
/// Such a release runs no Python code and releases no child, so it equals
/// entering the frame and running the body whenever the frame would run it
/// now. Returns false, having done nothing, for every other object.
#[inline(always)]
unsafe fn free_plain_leaf(
    py: &PyToken<'_>,
    ptr: *mut u8,
    header_flags: u32,
    header_size_class: u16,
    header_aux: ObjectAuxSnapshot,
) -> bool {
    // Compiled inline frees test the same flags.
    const OBSERVED: u32 = molt_codegen_abi::object_lifecycle::OBSERVED_DEATH_FLAGS;
    unsafe {
        if header_flags & OBSERVED != 0
            || header_aux.kind != HEADER_AUX_KIND_CLASS_INLINE
            || header_aux.word & HEADER_CLASS_WORD_BORROWED != 0
        {
            return false;
        }
        let class_bits = object_class_bits_from_word(header_aux.word);
        let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            return false;
        };
        if !lifecycle_plan::plan(class_ptr).frees_trivially()
            || !bounded_release::runs_now(py)
            || debug_dec_ref_zero()
        {
            return false;
        }
        // Only an accounted allocation has GC state to retire.
        if header_flags & HEADER_FLAG_GC_ACCOUNTED != 0 {
            gc::gc_untrack(py, ptr, TYPE_ID_OBJECT, gc::GcUntrackReason::Deallocation);
        }
        #[cfg(debug_assertions)]
        molt_obj_model::release_ptr(ptr);
        let total_size =
            total_size_from_header_fields(header_size_class, header_aux.kind, header_aux.word);
        let allocation = total_size + gc_head_bytes_for_flags(header_flags);
        crate::resource::release_allocation(allocation);
        let header_ptr = header_from_obj_ptr(ptr);
        let layout = std::alloc::Layout::from_size_align(allocation, 8)
            .unwrap_or_else(|_| std::process::abort());
        std::alloc::dealloc(
            header_ptr
                .cast::<u8>()
                .sub(gc_head_bytes_for_flags(header_flags)),
            layout,
        );
        if crate::profile_enabled(py) {
            record_terminal_deallocation(py, TYPE_ID_OBJECT, allocation as u64);
        }
        dec_ref_bits(py, class_bits);
        true
    }
}

/// Resume terminal custody without a second reference-count transition.
#[inline(never)]
unsafe fn dec_ref_ptr_terminal_body(
    py: &PyToken<'_>,
    ptr: *mut u8,
    type_id: u32,
    header_flags: u32,
    header_size_class: u16,
    header_aux: ObjectAuxSnapshot,
) -> Option<u64> {
    unsafe {
        let header_ptr = ptr.sub(std::mem::size_of::<MoltHeader>()) as *mut MoltHeader;
        if type_id == TYPE_ID_EXCEPTION && trace_exception_rc() {
            eprintln!("EXC_RC_FREE ptr=0x{:x} (rc hit 0, freeing)", ptr as usize);
        }
        // RC drop-insertion substrate (design 20): the rc=1→0 transition,
        // past the caller's immortal and ABI-view early returns. This is NOT yet a
        // confirmed deallocation: the finalize + weakref-clear revival window
        // below may run a `__del__` OR a weakref callback that RESURRECTS the
        // object (re-incrementing its refcount), in which case `dec_ref_ptr`
        // returns WITHOUT freeing. Counting the dealloc here would over-count
        // destructions and make `live = alloc - dealloc` UNDER-count live
        // objects — an unsound leak gauge under resurrection (phantom "no
        // leak"). So the dealloc counters are bumped only AFTER the revival
        // window's single resurrection check passes (see below); the byte
        // total is the one value that must be read from the header BEFORE the
        // window runs. Aux kind/address are immutable after publication and
        // oversized exact size is immutable inside the sidecar.
        let object_bytes =
            total_size_from_header_fields(header_size_class, header_aux.kind, header_aux.word);
        let dealloc_bytes = object_bytes
            .saturating_add(gc_head_bytes_for_flags(header_flags))
            .saturating_add(header_aux_storage_bytes(header_aux.kind))
            as u64;
        if debug_dec_ref_zero() {
            eprintln!(
                "molt dec_ref_zero ptr=0x{:x} type_id={}",
                ptr as usize, type_id
            );
            if type_id == TYPE_ID_CODE {
                let filename_bits = code_filename_bits(ptr);
                let name_bits = code_name_bits(ptr);
                let varnames_bits = code_varnames_bits(ptr);
                let names_bits = code_names_bits(ptr);
                let filename = crate::string_obj_to_owned(obj_from_bits(filename_bits))
                    .unwrap_or_else(|| "<non-str>".to_string());
                let name = crate::string_obj_to_owned(obj_from_bits(name_bits))
                    .unwrap_or_else(|| "<non-str>".to_string());
                let varnames_ptr = obj_from_bits(varnames_bits)
                    .as_ptr()
                    .map(|p| p as usize)
                    .unwrap_or(0);
                let names_ptr = obj_from_bits(names_bits)
                    .as_ptr()
                    .map(|p| p as usize)
                    .unwrap_or(0);
                eprintln!(
                    "molt dec_ref_zero code name={} file={} varnames=0x{:x} names=0x{:x}",
                    name, filename, varnames_ptr, names_ptr
                );
            } else if type_id == TYPE_ID_TUPLE {
                let vec_ptr = crate::object::seq_access::backing_identity(ptr);
                eprintln!(
                    "molt dec_ref_zero tuple ptr=0x{:x} vec=0x{:x}",
                    ptr as usize, vec_ptr
                );
            }
        }
        if type_id == TYPE_ID_FUNCTION && {
            runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_DECREF_ZERO_FUNCTION)
        } {
            // Debug-only: cached builtin function objects must not be freed while still cached.
            // When they do hit zero, capture a backtrace to identify the incorrect owner.
            let freed_fn_ptr = crate::function_fn_ptr(ptr);
            let obj_init_subclass_ptr = fn_key!(molt_object_init_subclass);
            let type_init_ptr = fn_key!(molt_type_init);
            if freed_fn_ptr == obj_init_subclass_ptr || freed_fn_ptr == type_init_ptr {
                let bt = std::backtrace::Backtrace::force_capture();
                eprintln!(
                    "molt dec_ref_zero function ptr=0x{:x} obj_init_subclass=0x{:x} type_init=0x{:x}\n{bt}",
                    freed_fn_ptr, obj_init_subclass_ptr, type_init_ptr,
                );
            }
        }
        if type_id == TYPE_ID_FUNCTION && trace_decref_zero_function_all() {
            // Debug-only: when chasing refcount bugs, print which function is being freed.
            let freed_fn_ptr = crate::function_fn_ptr(ptr);
            let name_bits = crate::function_name_bits(py, ptr);
            let name = crate::string_obj_to_owned(crate::obj_from_bits(name_bits))
                .unwrap_or_else(|| "<function>".to_string());
            let bt = std::backtrace::Backtrace::force_capture();
            eprintln!(
                "molt dec_ref_zero function name={} fn_ptr=0x{:x} obj_ptr=0x{:x}\n{bt}",
                name, freed_fn_ptr, ptr as usize,
            );
        }
        // Pin storage throughout callback-capable finalization. Ordinary
        // instances run __del__ before weakrefs and keep those weakrefs on
        // resurrection; generators clear old Python weakrefs before their
        // finalizer, as CPython gen_dealloc does. Internal observations retire
        // only after the resurrection verdict. Committed-dead referents cannot
        // be upgraded while weakref callbacks run. Nonparticipating objects
        // skip both the revival pin and weakref registry access.
        let needs_revival_window =
            (header_flags & HEADER_FLAG_HAS_WEAKREF) != 0 || object_has_finalizer(py, ptr);
        if needs_revival_window {
            let mut has_abi_view = (header_flags & HEADER_FLAG_HAS_ABI_VIEW) != 0;
            let view_bits = MoltObject::from_ptr(ptr).bits();
            if has_abi_view {
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.begin_finalization(view_bits);
            }
            // Open the revival window: the object is now live at rc≥1 so no
            // Python code below can observe (or free) it at rc=0. Use the raw
            // header increment (not `inc_ref_ptr`, which short-circuits on
            // IMMORTAL — already excluded above — and carries debug tracing);
            // the matching closes below are the authoritative resurrection
            // checks.
            let mut revival_window = (*header_ptr).open_revival_window(has_abi_view);
            let mut window_baseline = revival_window.baseline();
            if matches!(type_id, TYPE_ID_GENERATOR | TYPE_ID_ASYNC_GENERATOR) {
                // CPython gen_dealloc differs from subtype_dealloc: old
                // weakrefs die before close()/the async-generator hook, even
                // if that finalizer resurrects the generator. Keep internal
                // lifetime observations until the later death verdict.
                weakref::clear_python_weakrefs_for_ptr(py, ptr);
            }
            // `__del__` runs INLINE at this rc→0 point, exactly as CPython
            // finalizes at Py_DECREF→0 (prompt timing: `del x; print()` runs
            // `__del__` before `print`), under a synthetic exception-handler
            // frame so an uncaught raise inside it is swallowed (written
            // unraisable) rather than killing the process — see
            // `run_object_finalizer_in_revival_window` for the #65 root cause and the
            // run-once (`FINALIZER_RAN`) semantics. Non-finalizer objects that
            // only reach here for the weakref clear return immediately from it.
            run_object_finalizer_in_revival_window(py, ptr);
            // Arbitrary finalizer code may be the first path to publish a
            // canonical C view. That publication adds the stable runtime
            // view hold and starts in RuntimeOwned bridge state. Reconcile
            // it into this already-open finalization transaction before
            // comparing against the revival baseline, otherwise the view
            // hold itself is mistaken for Python resurrection and leaks the
            // object in RuntimeOwned state.
            if !has_abi_view && (*header_ptr).has_flag(HEADER_FLAG_HAS_ABI_VIEW) {
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.begin_finalization_for_new_view(view_bits);
                has_abi_view = true;
                window_baseline = revival_window.record_stable_view_hold().unwrap_or_else(
                    |baseline| {
                        eprintln!(
                            "molt fatal: invalid finalizer ABI-view baseline promotion ({baseline})"
                        );
                        std::process::abort();
                    },
                );
            }
            // After `__del__`, the only live reference should be this window's.
            // If `__del__` RESURRECTED the object (stashed `self`), the count
            // is now > 1: CPython aborts dealloc here WITHOUT clearing weakrefs
            // (a resurrected object keeps its weakrefs, and their callbacks do
            // NOT fire — `resurrect_with_weakref`/`resurrect_then_final_drop`).
            // Drop the window ref and return; the object stays alive at rc≥1
            // and a later final drop re-enters (FINALIZER_RAN already set, so
            // `__del__` never re-runs; the weakrefs are cleared on that real
            // death). The mid-window dec/check runs NO Python code, so the
            // object is never observable at rc=0.
            if (*header_ptr).ref_count_snapshot() > window_baseline {
                (*header_ptr).close_revival_window(revival_window);
                if has_abi_view {
                    molt_cpython_abi::bridge::GLOBAL_BRIDGE.finish_finalization(view_bits, true);
                }
                return None;
            }
            if has_abi_view && molt_cpython_abi::bridge::GLOBAL_BRIDGE.has_direct_c_refs(view_bits)
            {
                (*header_ptr).close_revival_window(revival_window);
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.finish_finalization(view_bits, false);
                return None;
            }
            // `__del__` did not resurrect: death is now committed. Publish
            // DEALLOCATING before weakref clearing so callbacks cannot create
            // fresh weakrefs or synthesize a runtime owner from stale bits.
            (*header_ptr).fetch_or_flags(HEADER_FLAG_DEALLOCATING);
            gc::gc_untrack(py, ptr, type_id, gc::GcUntrackReason::Deallocation);
            // Detach weakrefs and invoke callbacks after the death verdict.
            // The referent remains allocated only as an internal pin; checked
            // retain/view publication rejects every attempt to reopen it.
            weakref_clear_for_ptr(py, ptr);
            if has_abi_view {
                if (*header_ptr).ref_count_snapshot() != window_baseline
                    || molt_cpython_abi::bridge::GLOBAL_BRIDGE.has_direct_c_refs(view_bits)
                {
                    eprintln!("molt fatal: weakref callback reopened committed-dead object");
                    std::process::abort();
                }
                (*header_ptr).close_revival_window(revival_window);
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.finish_finalization(view_bits, false);
            } else {
                let prev_window = (*header_ptr).close_revival_window(revival_window);
                if prev_window != 1 {
                    eprintln!("molt fatal: weakref callback reopened committed-dead object");
                    std::process::abort();
                }
            }
            // DEFENSE-IN-DEPTH (P2): the revival window above ran arbitrary
            // Python (`__del__` and/or weakref callbacks) against this object's
            // LIVE storage. The dealloc switch below is keyed on `type_id`,
            // which was cached at function entry BEFORE that window; it selects
            // type-specific inner-pointer offsets and the backing-memory free.
            // In molt's subset nothing can legitimately retag a live object's
            // `type_id` (no ctypes header writes, no `__class__` reassignment
            // that changes the runtime type tag), so this MUST still hold. If a
            // finalizer/callback corrupted the header, re-reading proves it here
            // and aborts BEFORE we free with a mismatched layout (a silent
            // wrong-layout free is memory corruption, not a recoverable error).
            let type_id_after_window = (*header_ptr).type_id;
            if type_id_after_window != type_id {
                eprintln!(
                    "molt fatal: object type_id changed across finalize/weakref \
                     window ptr=0x{:x} before={} after={} (header corrupted by a \
                     finalizer or weakref callback)",
                    ptr as usize, type_id, type_id_after_window
                );
                std::process::abort();
            }
        }
        if type_id == TYPE_ID_EXCEPTION
            && crate::builtins::exceptions::memory_error::try_recycle(py, ptr)
        {
            return None;
        }
        // Module m_free is a terminal callback, after the resurrection verdict
        // and before the canonical C identity/state disappear. Checked retains
        // reject reopening the committed-dead object, as for weakref callbacks;
        // metadata reads borrow the still-live internal view instead.
        let module_registry_edge = if type_id == TYPE_ID_MODULE {
            (*header_ptr).fetch_or_flags(HEADER_FLAG_DEALLOCATING);
            gc::gc_untrack(py, ptr, type_id, gc::GcUntrackReason::Deallocation);
            crate::c_api::c_api_module_prepare_terminal(py, ptr)
        } else {
            None
        };
        // Arbitrary finalizer/weakref code may have published side state
        // after the entry snapshot. Reload only after the resurrection
        // verdict, then close every terminal sidecar from this authority.
        let terminal_flags = (*header_ptr).load_synchronized_flags();
        if (terminal_flags & HEADER_FLAG_HAS_ABI_VIEW) != 0 {
            // Consume the stable view hold only after every resurrection
            // opportunity has closed.
            (*header_ptr).retire_stable_view_hold();
        }
        // Past the resurrection check: the object is now actually being
        // destroyed. Commit the leak-gauge counters so DEALLOC_COUNT means
        // "objects truly freed", keeping `live = alloc - dealloc` exact
        // (resurrected objects are correctly NOT counted as dealloc'd until
        // their real final drop). `type_id` is the cached entry value; the
        // byte total was snapshotted before the window ran.
        if (terminal_flags & HEADER_FLAG_DEALLOCATING) == 0 {
            (*header_ptr).fetch_or_flags(HEADER_FLAG_DEALLOCATING);
            gc::gc_untrack(py, ptr, type_id, gc::GcUntrackReason::Deallocation);
        }
        // Remove tuple identity before child retirement, but keep its
        // packed projection and projection-owned C references alive until
        // every inline runtime item edge has been released in the tuple
        // type arm. This is the tuple analogue of exception field detach:
        // no reentrant lookup sees a terminal tuple and no child view loses
        // both ownership domains out of order.
        // Remove every canonical bridge identity before detaching any
        // runtime source. The returned guard owns all projection C edges
        // and is released only after the complete source-empty barrier.
        let retired_runtime_view = if (terminal_flags & HEADER_FLAG_HAS_ABI_VIEW) != 0 {
            Some(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE
                    .retire_runtime_object_deferred(MoltObject::from_ptr(ptr).bits())
                    .unwrap_or_else(|| std::process::abort()),
            )
        } else {
            None
        };
        // An object with no side owner whose payload detaches nothing, or
        // only a fixed set of edges (a container's items or rows, a plain
        // instance's fields and dictionary, an exception's slots, a
        // call-argument builder, a bound method), retires without the edge
        // sink or the detach walk: the edges are released in place and the
        // backing store is freed below. Its class, if any, is released after
        // the free, as CPython's subtype_dealloc drops the type. Every other
        // object takes the full transaction.
        let retirement = if module_registry_edge.is_some() || retired_runtime_view.is_some() {
            heap_lifecycle::TerminalRetirement::Detach
        } else {
            heap_lifecycle::terminal_retirement(ptr, terminal_flags, header_aux.kind)
        };
        let class_edge = match retirement {
            heap_lifecycle::TerminalRetirement::ClassEdgeOnly => object_detach_class_edge(ptr),
            heap_lifecycle::TerminalRetirement::ReleaseInPlace => {
                heap_lifecycle::release_owned_in_place(py, ptr);
                object_detach_class_edge(ptr)
            }
            heap_lifecycle::TerminalRetirement::Detach => 0,
        };
        let mut next_tee_link = None;
        if retirement == heap_lifecycle::TerminalRetirement::Detach {
            // A committed-dead tee block (a class shape, so it always
            // detaches) cannot be revived or mutated. Transfer its successor
            // to the caller's local owner before ordinary detach, then finish
            // every normal edge/resource/free transaction here. The caller
            // iterates that successor, bounding stack use even when every link
            // has an ABI view. GC and value finalizers see the suffix rooted
            // by this retained physical owner throughout retirement.
            if type_id == TYPE_ID_OBJECT && object_shape_id(ptr) == ObjectShapeId::ItertoolsTeeBlock
            {
                let block = ptr.cast::<molt_codegen_abi::tee_step::TeeBlock>();
                let next = std::mem::replace(&mut (*block).next_bits, 0);
                next_tee_link = (next != 0).then_some(next);
            }
            let mut terminal_edges = heap_lifecycle::DetachedEdgeSink::terminal();
            heap_lifecycle::detach_terminal_owned_edges(py, ptr, &mut terminal_edges);
            if let Some(bits) = module_registry_edge {
                terminal_edges.detach_if_heap(bits);
            }
            if let Some(view) = retired_runtime_view {
                terminal_edges.detach_resource(heap_lifecycle::DetachedResource::RuntimeView(view));
            }
            terminal_edges.release_all(py);
        }
        let total_size =
            total_size_from_header_fields(header_size_class, header_aux.kind, header_aux.word);
        terminal_resource_drop_no_unwind(|| {
            match heap_drop_policy(type_id) {
                Some(HeapDropPolicy::String) => utf8_cache_forget(py, ptr),
                Some(HeapDropPolicy::Type) => {
                    bump_type_version();
                }
                Some(HeapDropPolicy::ListInt) => {
                    let storage = layout::list_int_storage_ptr(ptr);
                    if !storage.is_null() {
                        drop(backing::tracked_vec_box_from_raw(storage));
                    }
                }
                Some(HeapDropPolicy::ListBool) => {
                    let storage = layout::list_bool_storage_ptr(ptr);
                    if !storage.is_null() {
                        drop(backing::tracked_vec_box_from_raw(storage));
                    }
                }
                Some(HeapDropPolicy::List) => drop_detached_tracked_vec(seq_vec_ptr(ptr)),
                Some(HeapDropPolicy::Dict) => {
                    crate::builtins::namespace_slots::release(ptr);
                    drop_detached_tracked_vec(dict_entries_ptr(ptr));
                    drop_detached_tracked_vec(dict_table_ptr(ptr));
                }
                Some(HeapDropPolicy::ListBuilder) => {
                    drop_detached_linear_builder_vec(ptr);
                }
                Some(HeapDropPolicy::Bytearray) => {
                    drop_detached_tracked_vec(bytearray_vec_ptr(ptr))
                }
                Some(HeapDropPolicy::Set | HeapDropPolicy::Frozenset) => {
                    drop_detached_tracked_vec(set_entries_ptr(ptr));
                    drop_detached_tracked_vec(set_table_ptr(ptr));
                }
                Some(HeapDropPolicy::Memoryview) => {
                    drop_detached_tracked_vec(memoryview_shape_ptr(ptr));
                    drop_detached_tracked_vec(memoryview_strides_ptr(ptr));
                }

                Some(HeapDropPolicy::Map) => drop_detached_tracked_vec(map_iters_ptr(ptr)),
                Some(HeapDropPolicy::WeakContainer) => {
                    weak_container::weakcontainer_drop_detached_state(ptr)
                }
                Some(HeapDropPolicy::Zip) => drop_detached_tracked_vec(zip_iters_ptr(ptr)),
                Some(HeapDropPolicy::Buffer2d) => {
                    let buffer = buffer2d_ptr(ptr);
                    if !buffer.is_null() {
                        std::ptr::drop_in_place(buffer);
                    }
                }
                Some(HeapDropPolicy::GlobIter) => {
                    let state = glob_iter_state_ptr(ptr);
                    if !state.is_null() {
                        drop(Box::from_raw(state));
                    }
                }
                Some(HeapDropPolicy::Bigint) => std::ptr::drop_in_place(ptr as *mut BigInt),
                Some(
                    HeapDropPolicy::None
                    | HeapDropPolicy::NativeHandle
                    | HeapDropPolicy::Foreign
                    | HeapDropPolicy::FileHandle
                    | HeapDropPolicy::ObjectShape
                    | HeapDropPolicy::Callargs
                    | HeapDropPolicy::Tuple
                    | HeapDropPolicy::Range
                    | HeapDropPolicy::Slice
                    | HeapDropPolicy::Code
                    | HeapDropPolicy::Cell
                    | HeapDropPolicy::Function
                    | HeapDropPolicy::Module
                    | HeapDropPolicy::BoundMethod
                    | HeapDropPolicy::Property
                    | HeapDropPolicy::Super
                    | HeapDropPolicy::Classmethod
                    | HeapDropPolicy::Staticmethod
                    | HeapDropPolicy::NativeDescriptor
                    | HeapDropPolicy::GenericAlias
                    | HeapDropPolicy::Union
                    | HeapDropPolicy::DictView
                    | HeapDropPolicy::TracebackPayload
                    | HeapDropPolicy::Exception
                    | HeapDropPolicy::ContextManager
                    | HeapDropPolicy::Enumerate
                    | HeapDropPolicy::Filter
                    | HeapDropPolicy::Iter
                    | HeapDropPolicy::Reversed
                    | HeapDropPolicy::Generator
                    | HeapDropPolicy::AsyncGenerator
                    | HeapDropPolicy::CallIter,
                ) => {}
                None => {
                    eprintln!("molt fatal: unknown heap type id {type_id} reached deallocation");
                    std::process::abort();
                }
            }
            // Only `MoltObject::from_ptr`'s debug membership registers a heap
            // object (opaque handles box Rust state and release through their
            // owners), so a release build's free makes no registry call
            // (HF-878).
            #[cfg(debug_assertions)]
            molt_obj_model::release_ptr(ptr);
            // Arena chunks account their own bytes; frame storage is not a
            // heap allocation. Both still retire all typed owned edges.
            // A sidecar prefix, if present, precedes the GC head and header.
            let placement = if header_aux.kind == HEADER_AUX_KIND_SIDECAR {
                retire_aux_sidecar(header_aux.word)
            } else {
                SidecarPlacement::Separate
            };
            if (header_flags & HEADER_FLAG_SCOPED) == 0 {
                let header_offset =
                    gc_head_bytes_for_flags(header_flags) + placement.prefix_bytes();
                let layout = heap_storage_layout(total_size, header_offset)
                    .unwrap_or_else(|| std::process::abort());
                crate::resource::release_allocation(layout.size());
                if total_size != 0 {
                    std::alloc::dealloc(header_ptr.cast::<u8>().sub(header_offset), layout);
                }
            }
        });
        if (header_flags & HEADER_FLAG_SCOPED) == 0 && crate::profile_enabled(py) {
            record_terminal_deallocation(py, type_id, dealloc_bytes);
        }
        if class_edge != 0 {
            dec_ref_bits(py, class_edge);
        }
        next_tee_link
    }
}

include!("../attached_exports_generated/object/mod.rs");

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::object::{
        ClassEdgeOwnership, HEADER_AUX_KIND_CLASS_INLINE, HEADER_AUX_KIND_SIDECAR,
        HEADER_AUX_KIND_STATE_INLINE, ObjectAuxPreselection, TYPE_ID_GENERATOR, TYPE_ID_OBJECT,
        TYPE_ID_STRING, alloc_object, alloc_object_with_aux, dec_ref_bits, object_class_bits,
        object_has_class_edge, object_has_finalizer, object_init_class_edge_unpublished,
        object_init_poll_fn_unpublished, object_init_sidecar_unpublished,
        object_init_state_unpublished, object_poll_fn, object_replace_class_edge, object_set_state,
        object_state, total_size_from_header,
    };
    use crate::resource::{LimitedTracker, ResourceLimits, UnlimitedTracker, set_tracker};

    static FINALIZER_VIEW_PTR: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn class_definition_success_preserves_policy_and_retires_attempt_state() {
        use super::{
            CLASS_POLICY_DEFINITION_FINISHED, CLASS_POLICY_DEFINITION_FINISHING,
            ClassDefinitionFinishGuard, MoltAuxWord,
        };

        let retained = !(CLASS_POLICY_DEFINITION_FINISHED | CLASS_POLICY_DEFINITION_FINISHING);
        let policy = MoltAuxWord::new(retained);
        let guard = ClassDefinitionFinishGuard::begin(&policy);
        assert_eq!(
            policy.load(Ordering::Acquire),
            retained | CLASS_POLICY_DEFINITION_FINISHING
        );
        guard.complete();
        assert_eq!(
            policy.load(Ordering::Acquire),
            retained | CLASS_POLICY_DEFINITION_FINISHED
        );
    }

    #[test]
    fn class_definition_failure_preserves_new_policy_and_allows_retry() {
        use super::{
            CLASS_POLICY_DEFINITION_FINISHED, CLASS_POLICY_DEFINITION_FINISHING,
            CLASS_POLICY_IMMUTABLE, CLASS_POLICY_NOT_BASE, ClassDefinitionFinishGuard, MoltAuxWord,
        };

        let policy = MoltAuxWord::new(CLASS_POLICY_NOT_BASE);
        {
            let _guard = ClassDefinitionFinishGuard::begin(&policy);
            policy.fetch_or(CLASS_POLICY_IMMUTABLE, Ordering::AcqRel);
        }
        let retained = CLASS_POLICY_NOT_BASE | CLASS_POLICY_IMMUTABLE;
        assert_eq!(policy.load(Ordering::Acquire), retained);
        let retry = ClassDefinitionFinishGuard::begin(&policy);
        assert_eq!(
            policy.load(Ordering::Acquire),
            retained | CLASS_POLICY_DEFINITION_FINISHING
        );
        retry.complete();
        assert_eq!(
            policy.load(Ordering::Acquire),
            retained | CLASS_POLICY_DEFINITION_FINISHED
        );
    }

    fn publish_borrowed_abi_view(bits: u64) {
        let ptr = unsafe { molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(bits) };
        assert!(!ptr.is_null());
        FINALIZER_VIEW_PTR.store(ptr.addr(), Ordering::SeqCst);
    }

    fn publish_direct_abi_view(bits: u64) {
        publish_borrowed_abi_view(bits);
        let ptr = core::ptr::with_exposed_provenance_mut::<molt_cpython_abi::abi_types::PyObject>(
            FINALIZER_VIEW_PTR.load(Ordering::SeqCst),
        );
        unsafe { molt_cpython_abi::api::refcount::Py_INCREF(ptr) };
    }

    fn with_builtin_object_finalizer_flag<R>(
        py: &crate::PyToken<'_>,
        run: impl FnOnce(u64) -> R,
    ) -> R {
        let object_bits = crate::molt_object_new_attached_body(py);
        crate::with_attached_entry_nopanic!(py, _py, {
            let class_ptr = crate::obj_from_bits(crate::builtin_classes(_py).object)
                .as_ptr()
                .expect("builtin object class");
            let class_header = unsafe { super::header_from_obj_ptr(class_ptr) };
            let old_flags = unsafe { (*class_header).load_metadata_flags() };
            unsafe {
                (*class_header).fetch_or_flags(super::HEADER_FLAG_CLASS_DECLARES_FINALIZER);
                // A raw declaration write bypasses the refresh authority.
                super::lifecycle_plan::refresh_family(class_ptr);
            }
            let result = run(object_bits);
            unsafe {
                (*class_header).store_flags(old_flags);
                super::lifecycle_plan::refresh_family(class_ptr);
            }
            result
        })
    }

    #[test]
    fn finalizer_first_borrowed_abi_view_is_reconciled_and_retired() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        FINALIZER_VIEW_PTR.store(0, Ordering::SeqCst);
        with_builtin_object_finalizer_flag(py, |object_bits| {
            super::FINALIZER_WINDOW_TEST_HOOK
                .with(|slot| slot.set(Some(publish_borrowed_abi_view)));
            crate::with_gil_entry_nopanic!(_py, {
                dec_ref_bits(_py, object_bits);
            });
            let ptr = core::ptr::with_exposed_provenance_mut::<molt_cpython_abi::abi_types::PyObject>(
                FINALIZER_VIEW_PTR.load(Ordering::SeqCst),
            );
            assert!(matches!(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.release_pyobj(ptr),
                molt_cpython_abi::bridge::PyObjRelease::Untracked
            ));
        });
    }

    #[test]
    fn finalizer_first_direct_c_view_roots_until_c_decref() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        FINALIZER_VIEW_PTR.store(0, Ordering::SeqCst);
        with_builtin_object_finalizer_flag(py, |object_bits| {
            super::FINALIZER_WINDOW_TEST_HOOK.with(|slot| slot.set(Some(publish_direct_abi_view)));
            crate::with_gil_entry_nopanic!(_py, {
                dec_ref_bits(_py, object_bits);
            });
            assert!(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.has_direct_c_refs(object_bits),
                "direct C reference created by finalizer must root the runtime object"
            );
            let ptr = core::ptr::with_exposed_provenance_mut::<molt_cpython_abi::abi_types::PyObject>(
                FINALIZER_VIEW_PTR.load(Ordering::SeqCst),
            );
            unsafe { molt_cpython_abi::api::refcount::Py_DECREF(ptr) };
            assert!(matches!(
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.release_pyobj(ptr),
                molt_cpython_abi::bridge::PyObjRelease::Untracked
            ));
        });
    }

    #[test]
    fn object_allocator_rejects_impossible_layout_without_panicking() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = alloc_object(_py, usize::MAX, TYPE_ID_OBJECT);
            assert!(
                ptr.is_null(),
                "impossible object layout must fail closed instead of panicking"
            );
            assert!(crate::exception_pending(_py));
        });
    }

    #[test]
    fn scoped_allocation_distinguishes_invalid_stride_from_failed_extent_and_storage() {
        use molt_cpython_abi::api::{errors, refcount};
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        assert!(crate::cpython_abi_hooks::register_cpython_hooks());
        crate::with_gil_entry_nopanic!(py, {
            let called = std::cell::Cell::new(false);
            let invalid = unsafe {
                super::alloc_scoped_boxed_object(py, 1, |_| {
                    called.set(true);
                    std::ptr::null_mut()
                })
            };
            let _unexpected = unsafe {
                molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), invalid)
            };
            assert!(crate::obj_from_bits(invalid).is_none());
            assert!(
                !called.get(),
                "stride validation must precede storage admission"
            );
            unsafe {
                assert_eq!(
                    errors::PyErr_Occurred(),
                    (&raw mut molt_cpython_abi::abi_types::PyExc_SystemError).cast()
                );
                let selected =
                    refcount::OwnedPyObject::from_owned(errors::PyErr_GetRaisedException());
                assert!(!selected.as_ptr().is_null());
            }
            for payload in [u64::MAX - 7, 8] {
                called.set(false);
                let failed = unsafe {
                    super::alloc_scoped_boxed_object(py, payload, |_| {
                        called.set(true);
                        std::ptr::null_mut()
                    })
                };
                let _unexpected = unsafe {
                    molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), failed)
                };
                assert!(crate::obj_from_bits(failed).is_none());
                assert_eq!(
                    called.get(),
                    payload == 8,
                    "only a representable extent reaches its allocator"
                );
                unsafe {
                    assert_eq!(
                        errors::PyErr_Occurred(),
                        (&raw mut molt_cpython_abi::abi_types::PyExc_MemoryError).cast()
                    );
                    errors::PyErr_Clear();
                }
            }
        });
    }

    const OBJECT_HEAD: usize = super::gc_head_bytes(super::kind_reserves_gc_head(TYPE_ID_OBJECT));

    #[test]
    fn denied_object_allocation_does_not_poison_tracker_state() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let small_total = std::mem::size_of::<super::MoltHeader>();
            let small_plan = super::object_allocation_plan(small_total, OBJECT_HEAD)
                .expect("valid header-sized object");
            let large_total = small_plan.alloc_size + 1;
            let large_plan = super::object_allocation_plan(large_total, OBJECT_HEAD)
                .expect("valid larger object");
            assert!(large_plan.alloc_size > small_plan.alloc_size);

            set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                max_memory: Some(small_plan.alloc_size),
                ..Default::default()
            })));
            let _reset = crate::test_support::restore_unlimited_tracker_on_drop();

            let denied = alloc_object(_py, large_total, TYPE_ID_OBJECT);
            assert!(denied.is_null());
            assert!(crate::exception_pending(_py));

            let allowed = alloc_object(_py, small_total, TYPE_ID_OBJECT);
            assert!(
                !allowed.is_null(),
                "denied allocation must not leave a phantom resource charge"
            );
            dec_ref_bits(_py, crate::MoltObject::from_ptr(allowed).bits());
        });
    }

    #[test]
    fn denied_sidecar_object_leaves_no_allocation_charge() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let total = std::mem::size_of::<super::MoltHeader>();
            let plan = super::object_allocation_plan(total, OBJECT_HEAD)
                .expect("valid header-sized object");
            set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                max_memory: Some(plan.alloc_size),
                ..Default::default()
            })));
            let _reset = crate::test_support::restore_unlimited_tracker_on_drop();

            let denied = alloc_object(_py, total, TYPE_ID_GENERATOR);
            assert!(
                denied.is_null(),
                "the allocation must reserve bytes for both object and sidecar"
            );
            assert!(crate::exception_pending(_py));

            let allowed = alloc_object(_py, total, TYPE_ID_OBJECT);
            assert!(
                !allowed.is_null(),
                "failed combined admission must leave no resource charge"
            );
            dec_ref_bits(_py, crate::MoltObject::from_ptr(allowed).bits());
        });
    }

    #[test]
    fn nonclass_state_never_impersonates_a_class_pointer() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = crate::alloc_string(_py, b"state-discriminator");
            assert!(!ptr.is_null());
            let pointer_shaped_hash = crate::builtin_classes(_py).str;
            object_set_state(ptr, pointer_shaped_hash as i64);
            assert!(!unsafe { object_has_class_edge(ptr) });
            assert_eq!(unsafe { object_class_bits(ptr) }, 0);
            dec_ref_bits(_py, crate::MoltObject::from_ptr(ptr).bits());
        });
    }

    #[test]
    fn common_class_edge_stays_inline() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = alloc_object_with_aux(
                _py,
                std::mem::size_of::<super::MoltHeader>(),
                TYPE_ID_OBJECT,
                ObjectAuxPreselection::ClassInline,
            );
            assert!(!ptr.is_null());
            let class_bits = crate::builtin_classes(_py).object;
            assert!(unsafe {
                object_init_class_edge_unpublished(
                    _py,
                    ptr,
                    class_bits,
                    ClassEdgeOwnership::Borrowed,
                )
            });
            let header = unsafe { &*super::header_from_obj_ptr(ptr) };
            assert_eq!(header.aux_kind, HEADER_AUX_KIND_CLASS_INLINE);
            assert_eq!(unsafe { object_class_bits(ptr) }, class_bits);
            dec_ref_bits(_py, crate::MoltObject::from_ptr(ptr).bits());
        });
    }

    #[test]
    fn fresh_and_published_class_edges_balance_owned_and_borrowed_refs() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let name_ptr = crate::alloc_string(_py, b"AuxOwnershipClass");
            assert!(!name_ptr.is_null());
            let name_bits = crate::MoltObject::from_ptr(name_ptr).bits();
            let class_ptr = crate::alloc_class_obj(_py, name_bits);
            dec_ref_bits(_py, name_bits);
            assert!(!class_ptr.is_null());
            let class_bits = crate::MoltObject::from_ptr(class_ptr).bits();
            let initial = unsafe { (*super::header_from_obj_ptr(class_ptr)).ref_count_snapshot() };

            let owned_ptr = alloc_object_with_aux(
                _py,
                std::mem::size_of::<super::MoltHeader>(),
                TYPE_ID_OBJECT,
                ObjectAuxPreselection::ClassInline,
            );
            assert!(!owned_ptr.is_null());
            assert!(unsafe {
                object_init_class_edge_unpublished(
                    _py,
                    owned_ptr,
                    class_bits,
                    ClassEdgeOwnership::Owned,
                )
            });
            assert_eq!(
                unsafe { (*super::header_from_obj_ptr(class_ptr)).ref_count_snapshot() },
                initial + 1
            );
            assert!(!unsafe {
                object_init_class_edge_unpublished(
                    _py,
                    owned_ptr,
                    class_bits,
                    ClassEdgeOwnership::Borrowed,
                )
            });
            assert!(unsafe {
                object_replace_class_edge(_py, owned_ptr, class_bits, ClassEdgeOwnership::Borrowed)
            });
            assert_eq!(
                unsafe { (*super::header_from_obj_ptr(class_ptr)).ref_count_snapshot() },
                initial
            );
            assert!(unsafe {
                object_replace_class_edge(_py, owned_ptr, class_bits, ClassEdgeOwnership::Owned)
            });
            assert_eq!(
                unsafe { (*super::header_from_obj_ptr(class_ptr)).ref_count_snapshot() },
                initial + 1
            );
            assert!(unsafe {
                object_replace_class_edge(_py, owned_ptr, 0, ClassEdgeOwnership::Owned)
            });
            assert_eq!(
                unsafe { (*super::header_from_obj_ptr(class_ptr)).ref_count_snapshot() },
                initial
            );
            dec_ref_bits(_py, crate::MoltObject::from_ptr(owned_ptr).bits());

            let borrowed_ptr = alloc_object_with_aux(
                _py,
                std::mem::size_of::<super::MoltHeader>(),
                TYPE_ID_OBJECT,
                ObjectAuxPreselection::ClassInline,
            );
            assert!(!borrowed_ptr.is_null());
            assert!(unsafe {
                object_init_class_edge_unpublished(
                    _py,
                    borrowed_ptr,
                    class_bits,
                    ClassEdgeOwnership::Borrowed,
                )
            });
            assert_eq!(
                unsafe { (*super::header_from_obj_ptr(class_ptr)).ref_count_snapshot() },
                initial
            );
            assert!(unsafe {
                object_replace_class_edge(_py, borrowed_ptr, 0, ClassEdgeOwnership::Owned)
            });
            dec_ref_bits(_py, crate::MoltObject::from_ptr(borrowed_ptr).bits());
            dec_ref_bits(_py, class_bits);
        });
    }

    #[test]
    fn bare_object_constructor_owns_class_edge_and_rejects_immutable_reassignment() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        let fixture_execution = crate::concurrency::RuntimeExecutionGuard::enter();
        let py = fixture_execution.token();

        let obj_bits = crate::molt_object_new_attached_body(py);
        let (class_bits, initial_class_rc) = crate::with_gil_entry_nopanic!(_py, {
            let obj_ptr = crate::obj_from_bits(obj_bits)
                .as_ptr()
                .expect("bare object allocation");
            let header = unsafe { &*super::header_from_obj_ptr(obj_ptr) };
            assert_eq!(header.aux_kind, HEADER_AUX_KIND_CLASS_INLINE);
            assert!(
                header.gc_is_published(),
                "completed bare-object construction must be visible to cycle collection"
            );
            assert_eq!(
                unsafe { object_class_bits(obj_ptr) },
                crate::builtin_classes(_py).object
            );

            let name_ptr = crate::alloc_string(_py, b"ReplacementClass");
            assert!(!name_ptr.is_null());
            let name_bits = crate::MoltObject::from_ptr(name_ptr).bits();
            let class_ptr = crate::alloc_class_obj(_py, name_bits);
            dec_ref_bits(_py, name_bits);
            assert!(!class_ptr.is_null());
            let allocated_class_rc =
                unsafe { (*super::header_from_obj_ptr(class_ptr)).ref_count_snapshot() };
            unsafe { super::class_finish_definition(_py, class_ptr) }
                .expect("seal replacement class before measuring assignment ownership");
            assert!(unsafe { super::class_definition_is_finished(class_ptr) });
            let dict_name = crate::dynamic_attr_name_bits(_py, b"__dict__")
                .expect("instance dictionary descriptor name");
            let namespace = crate::obj_from_bits(unsafe { crate::class_dict_bits(class_ptr) })
                .as_ptr()
                .expect("replacement class namespace");
            let descriptor = unsafe { crate::dict_get_in_place(_py, namespace, dict_name) }
                .expect("namespace lookup succeeded")
                .expect("sealed class owns an instance dictionary descriptor");
            let descriptor_ptr = crate::obj_from_bits(descriptor).as_ptr().unwrap();
            assert_eq!(
                unsafe { super::layout::native_descriptor_flavor(descriptor_ptr) },
                Some(super::layout::NativeDescriptorFlavor::InstanceDictionary),
            );
            // CPython 3.15 shares one getset per capability, declared on
            // `object` (`__objclass__` is object); earlier targets give each
            // heap class its own, which owns the class.
            let shared = crate::object::ops_sys::runtime_target_at_least(_py, 3, 15);
            let descriptor_owner = if shared {
                crate::builtin_classes(_py).object
            } else {
                crate::MoltObject::from_ptr(class_ptr).bits()
            };
            assert_eq!(
                unsafe { super::layout::native_descriptor_owner_bits(descriptor_ptr) },
                descriptor_owner,
            );
            dec_ref_bits(_py, dict_name);
            // CPython's add_weak rule: a heap class over `object` without
            // __slots__ also gets a __weakref__ getset, which owns the class too.
            let weakref_name = crate::dynamic_attr_name_bits(_py, b"__weakref__")
                .expect("weakref descriptor name");
            let weakref = unsafe { crate::dict_get_in_place(_py, namespace, weakref_name) }
                .expect("namespace lookup succeeded")
                .expect("sealed class owns a __weakref__ descriptor");
            let weakref_ptr = crate::obj_from_bits(weakref).as_ptr().unwrap();
            assert_eq!(
                unsafe { super::layout::native_descriptor_flavor(weakref_ptr) },
                Some(super::layout::NativeDescriptorFlavor::InstanceWeakref),
            );
            assert_eq!(
                unsafe { super::layout::native_descriptor_owner_bits(weakref_ptr) },
                descriptor_owner,
            );
            dec_ref_bits(_py, weakref_name);
            assert!(!crate::exception_pending(_py));
            assert_eq!(
                unsafe { (*super::header_from_obj_ptr(class_ptr)).ref_count_snapshot() },
                allocated_class_rc + if shared { 0 } else { 2 },
                "sealing publishes both descriptors' class owners before the baseline"
            );
            (crate::MoltObject::from_ptr(class_ptr).bits(), unsafe {
                (*super::header_from_obj_ptr(class_ptr)).ref_count_snapshot()
            })
        });

        let obj_ptr = crate::obj_from_bits(obj_bits)
            .as_ptr()
            .expect("bare object allocation");
        let result = unsafe {
            crate::molt_object_set_class_attached_body(
                py,
                crate::provenance::abi::expose_address(obj_ptr),
                class_bits,
            )
        };
        assert_eq!(result, crate::MoltObject::none().bits());

        crate::with_gil_entry_nopanic!(_py, {
            assert!(crate::exception_pending(_py));
            let exception = crate::molt_exception_last_attached_body(_py);
            assert!(crate::builtins::exceptions::exception_matches_kind(
                _py,
                exception,
                crate::BuiltinExc::TypeError,
            ));
            assert_eq!(
                unsafe { object_class_bits(obj_ptr) },
                crate::builtin_classes(_py).object,
                "immutable object reassignment must preserve the original class edge"
            );
            let class_rc = unsafe {
                (*super::header_from_obj_ptr(
                    crate::obj_from_bits(class_bits)
                        .as_ptr()
                        .expect("replacement class"),
                ))
                .ref_count_snapshot()
            };
            assert_eq!(
                class_rc, initial_class_rc,
                "rejected replacement must not acquire the candidate class edge"
            );
            crate::molt_exception_clear_attached_body(_py);
            dec_ref_bits(_py, exception);
            dec_ref_bits(_py, obj_bits);
            assert_eq!(
                unsafe {
                    (*super::header_from_obj_ptr(
                        crate::obj_from_bits(class_bits)
                            .as_ptr()
                            .expect("replacement class"),
                    ))
                    .ref_count_snapshot()
                },
                initial_class_rc,
                "object teardown must leave the rejected candidate class untouched"
            );
            let class_ptr = crate::obj_from_bits(class_bits).as_ptr().unwrap();
            unsafe { super::heap_lifecycle::clear_cycle_edges(_py, class_ptr) };
            // The 3.15 shared getsets own `object`, not this class.
            let descriptor_owned = if crate::object::ops_sys::runtime_target_at_least(_py, 3, 15) {
                0
            } else {
                2
            };
            assert_eq!(
                unsafe { (*super::header_from_obj_ptr(class_ptr)).ref_count_snapshot() },
                initial_class_rc - descriptor_owned,
                "fixture teardown releases every descriptor-owned class reference"
            );
            dec_ref_bits(_py, class_bits);
            assert!(!crate::exception_pending(_py));
        });
    }

    #[test]
    fn common_state_stays_inline() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = crate::alloc_string(_py, b"inline-state");
            assert!(!ptr.is_null());
            object_set_state(ptr, 41);
            let header = unsafe { &*super::header_from_obj_ptr(ptr) };
            assert_eq!(header.aux_kind, HEADER_AUX_KIND_STATE_INLINE);
            assert_eq!(object_state(ptr), 41);
            dec_ref_bits(_py, crate::MoltObject::from_ptr(ptr).bits());
        });
    }

    #[test]
    fn denied_sidecar_upgrade_preserves_inline_state_and_representation() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = crate::alloc_string(_py, b"preserve-inline-state");
            assert!(!ptr.is_null());
            object_set_state(ptr, 73);
            set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                max_memory: Some(0),
                ..Default::default()
            })));
            let upgraded = unsafe { object_init_sidecar_unpublished(ptr) };
            set_tracker(Box::new(UnlimitedTracker));

            assert!(!upgraded);
            let header = unsafe { &*super::header_from_obj_ptr(ptr) };
            assert_eq!(header.aux_kind, HEADER_AUX_KIND_STATE_INLINE);
            assert_eq!(object_state(ptr), 73);
            dec_ref_bits(_py, crate::MoltObject::from_ptr(ptr).bits());
        });
    }

    #[test]
    fn class_state_and_poll_share_one_stable_sidecar() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let ptr = alloc_object_with_aux(
                _py,
                std::mem::size_of::<super::MoltHeader>(),
                TYPE_ID_OBJECT,
                ObjectAuxPreselection::Sidecar,
            );
            assert!(!ptr.is_null());
            let class_bits = crate::builtin_classes(_py).object;
            assert!(unsafe {
                object_init_class_edge_unpublished(
                    _py,
                    ptr,
                    class_bits,
                    ClassEdgeOwnership::Borrowed,
                )
            });
            assert!(unsafe { object_init_state_unpublished(ptr, 73) });
            assert!(unsafe { object_init_poll_fn_unpublished(ptr, 0x1234) });
            let header = unsafe { &*super::header_from_obj_ptr(ptr) };
            let sidecar_addr = header.aux.load(std::sync::atomic::Ordering::Acquire);
            assert_eq!(header.aux_kind, HEADER_AUX_KIND_SIDECAR);
            assert_eq!(unsafe { object_class_bits(ptr) }, class_bits);
            assert_eq!(object_state(ptr), 73);
            assert_eq!(object_poll_fn(ptr), 0x1234);
            assert_eq!(
                header.aux.load(std::sync::atomic::Ordering::Acquire),
                sidecar_addr,
                "published sidecar address must never move"
            );
            dec_ref_bits(_py, crate::MoltObject::from_ptr(ptr).bits());
        });
    }

    #[test]
    fn non_object_heap_kind_derives_finalizer_policy_from_common_class_edge() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let class_bits = crate::builtin_classes(_py).str;
            let class_ptr = crate::obj_from_bits(class_bits)
                .as_ptr()
                .expect("builtin str class");
            let class_header = unsafe { super::header_from_obj_ptr(class_ptr) };
            let old_flags = unsafe { (*class_header).load_metadata_flags() };
            let _restore =
                std::mem::DropGuard::new((class_header, old_flags), |(header, flags)| unsafe {
                    (*header).store_flags(flags);
                    super::lifecycle_plan::refresh_family(class_ptr);
                });
            unsafe {
                (*class_header).fetch_or_flags(super::HEADER_FLAG_CLASS_DECLARES_FINALIZER);
                // A raw declaration write bypasses the refresh authority.
                super::lifecycle_plan::refresh_family(class_ptr);
            }

            let ptr = alloc_object_with_aux(
                _py,
                super::layout::StringStorage::object_size(0).unwrap(),
                TYPE_ID_STRING,
                ObjectAuxPreselection::Sidecar,
            );
            assert!(!ptr.is_null());
            unsafe { super::layout::InlineBytesStorage::set_len(ptr, 0) };
            assert!(unsafe {
                object_init_class_edge_unpublished(
                    _py,
                    ptr,
                    class_bits,
                    ClassEdgeOwnership::Borrowed,
                )
            });
            assert!(unsafe { object_has_finalizer(_py, ptr) });

            unsafe {
                (*class_header).store_flags(old_flags);
                super::lifecycle_plan::refresh_family(class_ptr);
            }
            dec_ref_bits(_py, crate::MoltObject::from_ptr(ptr).bits());
        });
    }

    #[test]
    fn oversized_allocation_uses_immutable_sidecar_size() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let total = super::SIZE_CLASS_TABLE
                .last()
                .copied()
                .expect("size classes")
                + 8;
            let ptr = alloc_object(_py, total, TYPE_ID_OBJECT);
            assert!(!ptr.is_null());
            let header = unsafe { &*super::header_from_obj_ptr(ptr) };
            assert_eq!(header.size_class, 0);
            assert_eq!(header.aux_kind, HEADER_AUX_KIND_SIDECAR);
            assert_eq!(total_size_from_header(header, ptr), total);
            dec_ref_bits(_py, crate::MoltObject::from_ptr(ptr).bits());
        });
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
    #[test]
    fn disjoint_flag_publishers_preserve_both_bits() {
        use std::sync::{Arc, Barrier};

        let flags = Arc::new(super::MoltFlags::new(0));
        let barrier = Arc::new(Barrier::new(3));
        let mut workers = Vec::new();
        for bit in [
            super::HEADER_FLAG_CANCEL_PENDING,
            super::HEADER_FLAG_TASK_WAKE_PENDING,
        ] {
            let flags = Arc::clone(&flags);
            let barrier = Arc::clone(&barrier);
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                flags.fetch_or(bit, std::sync::atomic::Ordering::AcqRel);
            }));
        }
        barrier.wait();
        for worker in workers {
            worker.join().expect("flag publisher must complete");
        }
        assert_eq!(
            flags.load(std::sync::atomic::Ordering::Acquire)
                & (super::HEADER_FLAG_CANCEL_PENDING | super::HEADER_FLAG_TASK_WAKE_PENDING),
            super::HEADER_FLAG_CANCEL_PENDING | super::HEADER_FLAG_TASK_WAKE_PENDING
        );
    }

    #[test]
    fn coherent_flag_transition_preserves_sibling_bits() {
        let mut header = std::mem::MaybeUninit::<super::MoltHeader>::zeroed();
        let header = header.as_mut_ptr();
        unsafe {
            super::MoltHeader::initialize_refcount_before_publication(header, 1);
            super::MoltHeader::initialize_flags_before_publication(
                header,
                super::HEADER_FLAG_TASK_QUEUED | super::HEADER_FLAG_CANCEL_PENDING,
            );
            (*header).update_flags(
                super::HEADER_FLAG_TASK_RUNNING,
                super::HEADER_FLAG_TASK_QUEUED,
            );
            assert_eq!(
                (*header).load_synchronized_flags()
                    & (super::HEADER_FLAG_TASK_QUEUED
                        | super::HEADER_FLAG_TASK_RUNNING
                        | super::HEADER_FLAG_CANCEL_PENDING),
                super::HEADER_FLAG_TASK_RUNNING | super::HEADER_FLAG_CANCEL_PENDING
            );
        }
    }

    #[test]
    fn flag_ordering_classes_separate_metadata_from_synchronization() {
        assert!(!super::flag_transition_is_synchronized(
            super::HEADER_FLAG_IMMORTAL
                | super::HEADER_FLAG_HAS_PTRS
                | super::HEADER_FLAG_CONTAINS_REFS
        ));
        assert!(super::flag_transition_is_synchronized(
            super::HEADER_FLAG_TASK_DONE
        ));
        assert!(super::flag_transition_is_synchronized(
            super::HEADER_FLAG_DEALLOCATING | super::HEADER_FLAG_IMMORTAL
        ));
        assert!(!super::flag_transition_is_synchronized(0));
    }

    #[test]
    fn gc_publication_has_no_intermediate_visible_state() {
        let mut header = std::mem::MaybeUninit::<super::MoltHeader>::zeroed();
        let header = header.as_mut_ptr();
        unsafe {
            super::MoltHeader::initialize_refcount_before_publication(header, 1);
            super::MoltHeader::initialize_flags_gc_unpublished(
                header,
                super::HEADER_FLAG_CONTAINS_REFS,
            );
            assert!(!(*header).gc_is_published());
            assert!((*header).has_flag(super::HEADER_FLAG_CONTAINS_REFS));
            (*header).gc_publish_initialized();
            assert!((*header).gc_is_published());
            assert!((*header).has_flag(super::HEADER_FLAG_CONTAINS_REFS));
        }
    }

    fn refcount_header(count: u32, flags: u32) -> super::MoltHeader {
        let header = super::MoltHeader {
            type_id: 0,
            ref_count: molt_codegen_abi::MoltRefCount::new(count),
            flags: molt_codegen_abi::MoltFlags::new(0),
            size_class: 0,
            aux_kind: 0,
            aux: super::MoltAuxWord::new(0),
        };
        header.fetch_or_flags(flags);
        header
    }

    #[test]
    fn typed_refcount_transitions_cover_owned_live_gc_immortal_and_revival_states() {
        let owned = refcount_header(1, 0);
        assert_eq!(owned.retain_owned(0, "empty batch"), 1);
        assert_eq!(owned.retain_owned(3, "test batch"), 1);
        assert_eq!(owned.ref_count_snapshot(), 4);
        let release = owned.release_owned("test release");
        assert_eq!(release.previous(), 4);
        assert!(!release.reached_zero());
        assert_eq!(owned.ref_count_snapshot(), 3);

        let live = refcount_header(1, 0);
        assert!(live.try_retain_live());
        assert_eq!(live.ref_count_snapshot(), 2);
        assert!(!refcount_header(0, 0).try_retain_live());
        assert!(
            !refcount_header(
                molt_codegen_abi::IMMORTAL_REFCOUNT,
                super::HEADER_FLAG_IMMORTAL,
            )
            .try_retain_live()
        );
        assert!(!refcount_header(1, super::HEADER_FLAG_DEALLOCATING).try_retain_live());

        let gc = refcount_header(1, 0);
        gc.pin_for_gc(0); // No ABI view: this synthetic header needs no identity.
        assert_eq!(gc.ref_count_snapshot(), 2);
        assert!(gc.has_flag(super::HEADER_FLAG_GC_PINNED));

        let ordinary_revival = refcount_header(0, 0);
        let ordinary_window = ordinary_revival.open_revival_window(false);
        assert!(ordinary_revival.has_flag(super::HEADER_FLAG_REVIVAL_WINDOW));
        assert!(!ordinary_revival.try_retain_live());
        assert_eq!(ordinary_window.baseline(), 1);
        assert_eq!(ordinary_revival.close_revival_window(ordinary_window), 1);
        assert!(!ordinary_revival.has_flag(super::HEADER_FLAG_REVIVAL_WINDOW));
        assert_eq!(ordinary_revival.ref_count_snapshot(), 0);

        let view_revival = refcount_header(1, 0);
        let view_window = view_revival.open_revival_window(true);
        assert!(view_revival.has_flag(super::HEADER_FLAG_REVIVAL_WINDOW));
        assert!(!view_revival.try_retain_live());
        assert_eq!(view_window.baseline(), 2);
        assert_eq!(view_revival.close_revival_window(view_window), 2);
        assert!(!view_revival.has_flag(super::HEADER_FLAG_REVIVAL_WINDOW));
        assert_eq!(view_revival.ref_count_snapshot(), 1);
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "free-threaded"))]
    #[test]
    fn concurrent_refcount_roundtrips_preserve_the_baseline_owner() {
        use std::sync::{Arc, Barrier};

        const THREADS: usize = 4;
        const ITERATIONS: usize = 4_096;
        let refcount = Arc::new(molt_codegen_abi::MoltRefCount::new(1));
        let start = Arc::new(Barrier::new(THREADS));
        let mut workers = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let refcount = Arc::clone(&refcount);
            let start = Arc::clone(&start);
            workers.push(std::thread::spawn(move || {
                start.wait();
                for _ in 0..ITERATIONS {
                    refcount
                        .retain_owned(1, || false)
                        .expect("baseline owner keeps storage live");
                    assert!(
                        refcount
                            .release_owned()
                            .expect("worker release keeps storage live")
                            .previous()
                            > 1
                    );
                }
            }));
        }
        for worker in workers {
            worker.join().expect("refcount worker panicked");
        }
        assert_eq!(refcount.snapshot_acquire(), 1);
    }
}
