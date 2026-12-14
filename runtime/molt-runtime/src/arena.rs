use crate::{MoltObject, usize_from_bits};
use molt_codegen_abi::HEADER_ALLOC_ALIGN_BYTES;
use std::alloc::Layout;

fn release_tracked_bytes(size: usize) {
    crate::resource::release_allocation(size);
}

// ---------------------------------------------------------------------------
// ScopeArena — per-scope bump allocator for NoEscape values
// ---------------------------------------------------------------------------
//
// Caller-managed region storage. Object RC/GC releases owned edges before the
// caller reclaims storage. Compiler placement requires a proved scope-lifetime
// contract; an IR boolean cannot authorize it. Reset retains the first chunk
// and releases any additional chunks, so its cost is proportional to chunk count.

const SCOPE_ARENA_CHUNK_SIZE: usize = 4096;
/// Arena backing with the generated heap alignment.
///
/// Backed by `std::alloc::alloc_zeroed` rather than `Vec<u8>` because the
/// Vec allocator only guarantees `align_of::<u8>() == 1`, while
/// `MoltHeader` requires ≥ 4-byte alignment for its `u32`/`AtomicU32`
/// fields and the bump allocator promises aligned object storage.
///
/// `Drop` releases the chunk via `std::alloc::dealloc` with the same
/// `Layout` used to allocate it.
struct ArenaChunk {
    ptr: *mut u8,
    capacity: usize,
}

impl ArenaChunk {
    fn try_new(capacity: usize) -> Option<Self> {
        let layout = Layout::from_size_align(capacity, HEADER_ALLOC_ALIGN_BYTES).ok()?;
        if crate::resource::charge_allocation(capacity).is_err() {
            return None;
        }
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            release_tracked_bytes(capacity);
            return None;
        }
        Some(Self { ptr, capacity })
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr
    }
}

impl Drop for ArenaChunk {
    fn drop(&mut self) {
        let layout = Layout::from_size_align(self.capacity, HEADER_ALLOC_ALIGN_BYTES)
            .expect("arena chunk layout must be valid");
        release_tracked_bytes(self.capacity);
        // SAFETY: `ptr` was returned by `alloc_zeroed` with this exact
        // `layout` and has not been freed.
        unsafe {
            std::alloc::dealloc(self.ptr, layout);
        }
    }
}

// SAFETY: `ArenaChunk` owns its allocation and exposes no shared
// references; sending it across threads is sound.  `ScopeArena` itself
// is not Sync (it has interior mutation), but Send lets the arena be
// transferred to a worker thread for scope execution.
unsafe impl Send for ArenaChunk {}

/// Per-scope bump allocator for NoEscape values.
///
/// All allocations use the generated heap alignment. Reclamation costs
/// O(chunks), not O(objects). All object owners and sidecars must already be
/// released before reset/drop. The first chunk is reused across resets.
pub struct ScopeArena {
    /// Backing storage. Each entry is an aligned heap-allocated chunk.
    chunks: Vec<ArenaChunk>,
    /// Next free byte in the current (last) chunk.
    current: *mut u8,
    /// Bytes remaining in the current chunk.
    remaining: usize,
}

impl ScopeArena {
    pub fn new() -> Option<Self> {
        let mut chunk = ArenaChunk::try_new(SCOPE_ARENA_CHUNK_SIZE)?;
        let ptr = chunk.as_mut_ptr();
        Some(Self {
            chunks: vec![chunk],
            current: ptr,
            remaining: SCOPE_ARENA_CHUNK_SIZE,
        })
    }

    /// Bump-allocate `size` bytes with the generated heap alignment.
    ///
    /// Returns null for zero/overflowing size, resource denial, or allocation failure.
    #[inline]
    pub fn alloc(&mut self, size: usize) -> *mut u8 {
        if size == 0 {
            return std::ptr::null_mut();
        }
        let Some(aligned_size) = size
            .checked_add(HEADER_ALLOC_ALIGN_BYTES - 1)
            .map(|val| val & !(HEADER_ALLOC_ALIGN_BYTES - 1))
        else {
            return std::ptr::null_mut();
        };
        if aligned_size <= self.remaining {
            let ptr = self.current;
            // SAFETY: `current` points into the active chunk's allocation
            // and `aligned_size <= remaining` keeps us inside it.
            self.current = unsafe { self.current.add(aligned_size) };
            self.remaining -= aligned_size;
            ptr
        } else {
            self.alloc_slow(aligned_size)
        }
    }

    #[cold]
    fn alloc_slow(&mut self, aligned_size: usize) -> *mut u8 {
        let chunk_cap = aligned_size.max(SCOPE_ARENA_CHUNK_SIZE);
        if self.chunks.try_reserve(1).is_err() {
            return std::ptr::null_mut();
        }
        let Some(mut chunk) = ArenaChunk::try_new(chunk_cap) else {
            return std::ptr::null_mut();
        };
        let ptr = chunk.as_mut_ptr();
        // SAFETY: `aligned_size <= chunk_cap` by construction above.
        self.current = unsafe { ptr.add(aligned_size) };
        self.remaining = chunk_cap - aligned_size;
        self.chunks.push(chunk);
        ptr
    }

    /// Reclaim all storage after object-owner release, in O(chunks).
    ///
    /// Keeps the first chunk allocated so the next scope entry avoids a
    /// fresh allocation for the common case.
    pub fn reset(&mut self) {
        self.chunks.truncate(1);
        if let Some(first) = self.chunks.first_mut() {
            self.current = first.as_mut_ptr();
            self.remaining = SCOPE_ARENA_CHUNK_SIZE;
        }
    }
}

// ---------------------------------------------------------------------------
// C ABI exports for compiler-emitted scope arena lifecycle
// ---------------------------------------------------------------------------

/// Create a new scope arena. Returns a heap-allocated pointer.
/// The caller must pair this with `molt_arena_free`.
pub(crate) fn molt_arena_new_attached_body(_py: &crate::PyToken<'_>) -> *mut ScopeArena {
    let Some(arena) = ScopeArena::new() else {
        return std::ptr::null_mut();
    };
    Box::into_raw(Box::new(arena))
}

/// Bump-allocate `size` bytes from the arena.
/// Returns a null pointer if `size` is zero or `arena` is null.
pub(crate) fn molt_arena_alloc_attached_body(
    _py: &crate::PyToken<'_>,
    arena: *mut ScopeArena,
    size: u64,
) -> *mut u8 {
    if arena.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: caller guarantees `arena` was returned by `molt_arena_new`
    // and has not been freed.
    let Some(size) = usize_from_bits(size) else {
        return std::ptr::null_mut();
    };
    let arena = unsafe { &mut *arena };
    arena.alloc(size)
}

/// Bump-allocate a `MoltObject` (header + payload) inside the arena and
/// return its NaN-boxed bits.
///
/// Mirrors the contract of [`molt_alloc`] (see `object/builders.rs`):
/// `size_bits` is the requested **payload** size in bytes; the header is
/// added on top. The returned `u64` is `MoltObject::from_ptr(obj_ptr).bits()`,
/// not a raw pointer — every consumer of the result (field stores, refcount
/// ops, etc.) expects fully NaN-boxed bits.
///
/// The header is initialized as `TYPE_ID_OBJECT` with refcount 1 and the
/// `HEADER_FLAG_SCOPED | HEADER_FLAG_RAW_ALLOC` flags set. Ordinary `dec_ref`
/// releases every captured owner and metadata sidecar, but not arena storage.
/// Every returned owner must be released before arena reset/free. Storage
/// lifetime does not replace Python object lifetime.
///
/// On null `arena` or arena OOM, returns `MoltObject::none().bits()`, again
/// matching `molt_alloc`'s failure semantics.
pub(crate) fn molt_arena_alloc_object_attached_body(
    _py: &crate::PyToken<'_>,
    arena: *mut ScopeArena,
    size_bits: u64,
) -> u64 {
    if arena.is_null() {
        return MoltObject::none().bits();
    }
    crate::with_attached_entry_nopanic!(_py, _py, {
        // SAFETY: the live arena provides aligned storage through the final
        // object DecRef. The shared allocator owns header/extent initialization.
        unsafe {
            crate::object::alloc_scoped_boxed_object(_py, size_bits, |size| {
                (&mut *arena).alloc(size)
            })
        }
    })
}

/// Reclaim all bump storage after releasing its object owners and metadata.
/// This costs O(chunks); the arena remains valid for reuse.
pub(crate) fn molt_arena_reset_attached_body(_py: &crate::PyToken<'_>, arena: *mut ScopeArena) {
    if arena.is_null() {
        return;
    }
    // SAFETY: caller guarantees `arena` was returned by `molt_arena_new`
    // and has not been freed.
    let arena = unsafe { &mut *arena };
    arena.reset();
}

/// Free the arena and its backing storage after releasing every object owner.
/// After this call, `arena` is dangling and must not be used.
pub(crate) fn molt_arena_free_attached_body(_py: &crate::PyToken<'_>, arena: *mut ScopeArena) {
    if !arena.is_null() {
        // SAFETY: caller guarantees this was returned by `molt_arena_new`
        // and has not been freed yet.
        let _ = unsafe { Box::from_raw(arena) };
    }
}

include!("attached_exports_generated/arena.rs");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::HEADER_FLAG_SCOPED;
    use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};
    use crate::{MoltHeader, TYPE_ID_OBJECT};
    use std::mem::size_of;

    #[test]
    fn arena_alloc_object_returns_nan_boxed_pointer() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let arena = molt_arena_new_attached_body(_py);
            let bits = molt_arena_alloc_object_attached_body(_py, arena, 16);
            // Recover the underlying pointer from the NaN-boxed bits.
            let obj = MoltObject::from_bits(bits);
            let ptr = obj.as_ptr().expect("expected non-null heap pointer");
            unsafe {
                let header = crate::object::header_from_obj_ptr(ptr);
                assert_eq!((*header).type_id, TYPE_ID_OBJECT);
                assert_eq!(
                    (*header).owned_ref_count_snapshot(),
                    1,
                    "fresh arena alloc should have refcount 1"
                );
                assert_ne!(
                    (*header).load_metadata_flags() & HEADER_FLAG_SCOPED,
                    0,
                    "scoped storage must not enter global dealloc"
                );
            }
            crate::dec_ref_bits(_py, bits);
            molt_arena_free_attached_body(_py, arena);
        });
    }

    #[test]
    fn arena_alloc_object_handles_null_arena() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            // Null arena must return MoltObject::none().bits() rather than panic.
            let bits = molt_arena_alloc_object_attached_body(py, std::ptr::null_mut(), 16);
            assert_eq!(bits, MoltObject::none().bits());
        });
    }

    #[test]
    fn arena_boxed_extent_releases_tail_captures_before_scope_storage() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            for payload in [16, 131_072] {
                let arena = molt_arena_new_attached_body(_py);
                let bits = molt_arena_alloc_object_attached_body(_py, arena, payload);
                let ptr = MoltObject::from_bits(bits).as_ptr().unwrap();
                let child_ptr = crate::alloc_list(_py, &[]);
                assert!(!child_ptr.is_null());
                let child = MoltObject::from_ptr(child_ptr).bits();
                unsafe {
                    let child_header = crate::object::header_from_obj_ptr(child_ptr);
                    let owners = (*child_header).ref_count_snapshot();
                    let extent = crate::object::object_payload_size(ptr);
                    assert!(extent >= payload as usize);
                    let address = crate::provenance::abi::expose_address(ptr);
                    crate::molt_closure_store_attached_body(_py, address, 0, child);
                    crate::molt_closure_store_attached_body(
                        _py,
                        address,
                        (extent - size_of::<u64>()) as u64,
                        child,
                    );
                    crate::molt_object_publish_initialized_attached_body(_py, bits);
                    assert!(crate::object::gc::gc_is_tracked(ptr));
                    assert_eq!((*child_header).ref_count_snapshot(), owners + 2);
                    crate::dec_ref_bits(_py, bits);
                    assert!(!crate::object::gc::gc_is_tracked(ptr));
                    assert_eq!(
                        (*child_header).ref_count_snapshot(),
                        owners,
                        "terminal traversal includes the last boxed word"
                    );
                    crate::dec_ref_bits(_py, child);
                }
                molt_arena_reset_attached_body(_py, arena);
                molt_arena_free_attached_body(_py, arena);
                assert!(!crate::exception_pending(_py));
            }
        });
    }

    #[test]
    fn arena_boxed_self_cycle_uses_shared_collection_before_storage_reset() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let arena = molt_arena_new_attached_body(_py);
            let bits = molt_arena_alloc_object_attached_body(_py, arena, 8);
            let ptr = MoltObject::from_bits(bits).as_ptr().unwrap();
            unsafe {
                let address = crate::provenance::abi::expose_address(ptr);
                crate::molt_closure_store_attached_body(_py, address, 0, bits);
                crate::molt_object_publish_initialized_attached_body(_py, bits);
                crate::dec_ref_bits(_py, bits);
                assert!(crate::object::gc::gc_is_tracked(ptr));
                crate::object::gc::collect_cycles(_py);
                assert!(!crate::object::gc::gc_is_tracked(ptr));
                assert_eq!(
                    (*crate::object::header_from_obj_ptr(ptr)).ref_count_snapshot(),
                    0
                );
            }
            molt_arena_reset_attached_body(_py, arena);
            molt_arena_free_attached_body(_py, arena);
            assert!(!crate::exception_pending(_py));
        });
    }

    #[test]
    fn arena_object_death_does_not_release_chunk_allocation_budget() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            for (payload, chunks) in [(16, 1), (131_072, 2)] {
                set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                    max_allocations: Some(chunks),
                    ..Default::default()
                })));
                let _reset = crate::test_support::restore_unlimited_tracker_on_drop();
                let arena = molt_arena_new_attached_body(_py);
                assert!(!arena.is_null());
                let bits = molt_arena_alloc_object_attached_body(_py, arena, payload);
                assert!(MoltObject::from_bits(bits).as_ptr().is_some());
                crate::dec_ref_bits(_py, bits);
                assert!(crate::resource::with_tracker(|tracker| tracker.on_allocate(1)).is_err());
                molt_arena_free_attached_body(_py, arena);
                assert!(crate::resource::with_tracker(|tracker| tracker.on_allocate(1)).is_ok());
                crate::resource::with_tracker(|tracker| tracker.on_free(1));
            }
        });
    }

    #[test]
    fn arena_new_respects_resource_limit_without_aborting() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                max_memory: Some(SCOPE_ARENA_CHUNK_SIZE - 1),
                ..Default::default()
            })));
            let _reset = crate::test_support::restore_unlimited_tracker_on_drop();

            let arena = molt_arena_new_attached_body(py);
            assert!(
                arena.is_null(),
                "arena creation must fail closed when the first chunk exceeds the resource cap"
            );
        });
    }

    #[test]
    fn denied_arena_slow_chunk_does_not_poison_existing_chunk() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                max_memory: Some(SCOPE_ARENA_CHUNK_SIZE),
                ..Default::default()
            })));
            let _reset = crate::test_support::restore_unlimited_tracker_on_drop();

            let arena = molt_arena_new_attached_body(py);
            assert!(!arena.is_null());

            let denied =
                molt_arena_alloc_attached_body(py, arena, (SCOPE_ARENA_CHUNK_SIZE + 8) as u64);
            assert!(denied.is_null());

            let allowed = molt_arena_alloc_attached_body(py, arena, 8);
            assert!(
                !allowed.is_null(),
                "denied slow-path chunk allocation must leave the existing chunk usable"
            );
            molt_arena_free_attached_body(py, arena);
        });
    }

    #[test]
    fn arena_alloc_object_alignment_and_isolation() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let arena = molt_arena_new_attached_body(_py);
            let bits1 = molt_arena_alloc_object_attached_body(_py, arena, 32);
            let bits2 = molt_arena_alloc_object_attached_body(_py, arena, 32);
            let p1 = MoltObject::from_bits(bits1).as_ptr().unwrap() as usize;
            let p2 = MoltObject::from_bits(bits2).as_ptr().unwrap() as usize;
            assert_ne!(p1, p2, "consecutive arena allocs must not alias");
            assert_eq!(p1 % 8, 0, "arena obj ptr must be 8-byte aligned");
            assert_eq!(p2 % 8, 0, "arena obj ptr must be 8-byte aligned");
            // Header is 24 bytes, payload 32 bytes — consecutive object
            // pointers must be at least header + payload apart so the
            // memory regions cannot overlap.
            let distance = p1.abs_diff(p2);
            assert!(
                distance >= size_of::<MoltHeader>() + 32,
                "arena allocations must not overlap: distance={distance}"
            );
            crate::dec_ref_bits(_py, bits1);
            crate::dec_ref_bits(_py, bits2);
            molt_arena_free_attached_body(_py, arena);
        });
    }
}
