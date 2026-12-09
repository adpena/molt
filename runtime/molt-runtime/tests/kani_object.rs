//! Kani bounded-verification harnesses for the Molt object model.
//!
//! These harnesses exercise the shared header flags, type-ID uniqueness,
//! and the range length model. The runtime checks
//! every field of its actual header against the generated ABI at compilation.
//! Refcount transitions are proved in `molt-obj-model/tests/kani_refcount.rs`.
//!
//! Run with: `cd runtime/molt-runtime && cargo kani --tests`

#[cfg(kani)]
mod object_proofs {
    use molt_codegen_abi::{
        ALL_HEAP_TYPE_IDS, HEADER_AUX_KIND_CLASS_INLINE, HEADER_AUX_KIND_NONE,
        HEADER_AUX_KIND_SIDECAR, HEADER_AUX_KIND_STATE_INLINE, HEADER_CLASS_WORD_BITS_MASK,
        HEADER_CLASS_WORD_BORROWED, HEADER_CLASS_WORD_TAG_MASK, HEADER_FLAG_CANCEL_PENDING,
        HEADER_FLAG_FINALIZER_RAN, HEADER_FLAG_GC_UNPUBLISHED, HEADER_FLAG_IMMORTAL,
        HEADER_FLAG_TASK_DONE, HEADER_FLAG_TASK_QUEUED, HEADER_FLAG_TASK_RUNNING, MoltFlags,
    };
    use std::sync::atomic::Ordering;

    const ALL_AUX_KINDS: [u16; 4] = [
        HEADER_AUX_KIND_NONE,
        HEADER_AUX_KIND_CLASS_INLINE,
        HEADER_AUX_KIND_STATE_INLINE,
        HEADER_AUX_KIND_SIDECAR,
    ];

    // ---------------------------------------------------------------
    // Mirror of range_len_i64 from object/layout.rs.
    // ---------------------------------------------------------------
    fn range_len_i64(start: i64, stop: i64, step: i64) -> i64 {
        if step == 0 {
            return 0;
        }
        if step > 0 {
            if start >= stop {
                return 0;
            }
            let span = stop - start - 1;
            return 1 + span / step;
        }
        if start <= stop {
            return 0;
        }
        let step_abs = -step;
        let span = start - stop - 1;
        1 + span / step_abs
    }

    // ===============================================================
    // 2. TYPE ID UNIQUENESS
    // ===============================================================

    /// No two type IDs in the ALL_HEAP_TYPE_IDS table share the same value.
    /// We verify this by checking all pairs (bounded loop, N=49).
    #[kani::proof]
    #[kani::unwind(50)]
    fn type_ids_are_unique() {
        let n = ALL_HEAP_TYPE_IDS.len();
        let mut i = 0;
        while i < n {
            let mut j = i + 1;
            while j < n {
                assert!(
                    ALL_HEAP_TYPE_IDS[i] != ALL_HEAP_TYPE_IDS[j],
                    "duplicate type ID found"
                );
                j += 1;
            }
            i += 1;
        }
    }

    // ===============================================================
    // 3. HEADER FLAG BIT INDEPENDENCE
    // ===============================================================

    /// The aux discriminator values are unique and the borrowed class-word tag
    /// cannot leak into the aligned class handle recovered by the runtime.
    #[kani::proof]
    #[kani::unwind(5)]
    fn aux_kinds_and_class_word_tags_are_disjoint() {
        let mut i = 0;
        while i < ALL_AUX_KINDS.len() {
            let mut j = i + 1;
            while j < ALL_AUX_KINDS.len() {
                assert_ne!(ALL_AUX_KINDS[i], ALL_AUX_KINDS[j]);
                j += 1;
            }
            i += 1;
        }
        assert_eq!(
            HEADER_CLASS_WORD_BORROWED & HEADER_CLASS_WORD_TAG_MASK,
            HEADER_CLASS_WORD_BORROWED
        );
        assert_eq!(HEADER_CLASS_WORD_BITS_MASK & HEADER_CLASS_WORD_TAG_MASK, 0);
    }

    /// Setting the IMMORTAL flag does not disturb any other flag bits.
    #[kani::proof]
    #[kani::unwind(1)]
    fn immortal_flag_preserves_other_bits() {
        let flags: u32 = kani::any();
        // Assume IMMORTAL is not already set.
        kani::assume(flags & HEADER_FLAG_IMMORTAL == 0);

        let new_flags = flags | HEADER_FLAG_IMMORTAL;
        // IMMORTAL is now set.
        assert_ne!(new_flags & HEADER_FLAG_IMMORTAL, 0);
        // All other bits are unchanged.
        assert_eq!(new_flags & !HEADER_FLAG_IMMORTAL, flags);
    }

    /// Atomic disjoint-bit publication cannot clobber a sibling bit.
    #[kani::proof]
    #[kani::unwind(1)]
    fn atomic_fetch_or_preserves_disjoint_bits() {
        let initial: u32 = kani::any();
        let flags = MoltFlags::new(initial);
        let previous = flags.fetch_or(HEADER_FLAG_TASK_DONE, Ordering::AcqRel);
        assert_eq!(previous, initial);
        assert_eq!(
            flags.load(Ordering::Acquire),
            initial | HEADER_FLAG_TASK_DONE
        );
    }

    /// Atomic consume clears only the selected bit and returns the old state.
    #[kani::proof]
    #[kani::unwind(1)]
    fn atomic_fetch_and_consumes_one_flag() {
        let initial: u32 = kani::any();
        let flags = MoltFlags::new(initial);
        let previous = flags.fetch_and(!HEADER_FLAG_CANCEL_PENDING, Ordering::AcqRel);
        assert_eq!(previous, initial);
        assert_eq!(
            flags.load(Ordering::Acquire),
            initial & !HEADER_FLAG_CANCEL_PENDING
        );
    }

    /// A queued-to-running task transition publishes one coherent state word.
    #[kani::proof]
    #[kani::unwind(1)]
    fn atomic_compare_exchange_publishes_coherent_task_transition() {
        let siblings: u32 = kani::any();
        kani::assume(siblings & (HEADER_FLAG_TASK_QUEUED | HEADER_FLAG_TASK_RUNNING) == 0);
        let queued = siblings | HEADER_FLAG_TASK_QUEUED;
        let running = siblings | HEADER_FLAG_TASK_RUNNING;
        let flags = MoltFlags::new(queued);
        assert_eq!(
            flags.compare_exchange(queued, running, Ordering::AcqRel, Ordering::Acquire),
            Ok(queued)
        );
        assert_eq!(flags.load(Ordering::Acquire), running);
    }

    /// Collector visibility is enabled only by the Release publication clear.
    #[kani::proof]
    #[kani::unwind(1)]
    fn gc_publication_preserves_initialized_sibling_flags() {
        let siblings: u32 = kani::any();
        kani::assume(siblings & HEADER_FLAG_GC_UNPUBLISHED == 0);
        let flags = MoltFlags::new(siblings | HEADER_FLAG_GC_UNPUBLISHED);
        assert_ne!(
            flags.load(Ordering::Acquire) & HEADER_FLAG_GC_UNPUBLISHED,
            0
        );
        flags.fetch_and(!HEADER_FLAG_GC_UNPUBLISHED, Ordering::Release);
        let published = flags.load(Ordering::Acquire);
        assert_eq!(published & HEADER_FLAG_GC_UNPUBLISHED, 0);
        assert_eq!(published, siblings);
    }

    // ===============================================================
    // 5. range_len_i64 PROOFS
    // ===============================================================

    /// range_len_i64 returns 0 when step is 0.
    #[kani::proof]
    #[kani::unwind(1)]
    fn range_len_step_zero() {
        let start: i64 = kani::any();
        let stop: i64 = kani::any();
        assert_eq!(range_len_i64(start, stop, 0), 0);
    }

    /// range_len_i64 returns 0 when start >= stop and step > 0.
    #[kani::proof]
    #[kani::unwind(1)]
    fn range_len_empty_ascending() {
        let start: i64 = kani::any();
        let stop: i64 = kani::any();
        let step: i64 = kani::any();
        kani::assume(step > 0);
        kani::assume(start >= stop);
        assert_eq!(range_len_i64(start, stop, step), 0);
    }

    /// range_len_i64 returns 0 when start <= stop and step < 0.
    #[kani::proof]
    #[kani::unwind(1)]
    fn range_len_empty_descending() {
        let start: i64 = kani::any();
        let stop: i64 = kani::any();
        let step: i64 = kani::any();
        kani::assume(step < 0);
        kani::assume(start <= stop);
        assert_eq!(range_len_i64(start, stop, step), 0);
    }

    /// range_len_i64 is always non-negative.
    #[kani::proof]
    #[kani::unwind(1)]
    fn range_len_non_negative() {
        let start: i64 = kani::any();
        let stop: i64 = kani::any();
        let step: i64 = kani::any();
        // Bound the values to avoid overflow in intermediate arithmetic.
        kani::assume(start >= -1_000_000 && start <= 1_000_000);
        kani::assume(stop >= -1_000_000 && stop <= 1_000_000);
        kani::assume(step >= -1_000_000 && step <= 1_000_000);
        assert!(range_len_i64(start, stop, step) >= 0);
    }

    /// range(start, start+1, 1) has length 1.
    #[kani::proof]
    #[kani::unwind(1)]
    fn range_len_single_element() {
        let start: i64 = kani::any();
        kani::assume(start < i64::MAX); // avoid overflow on start+1
        assert_eq!(range_len_i64(start, start + 1, 1), 1);
    }

    /// range(start, start-1, -1) has length 1.
    #[kani::proof]
    #[kani::unwind(1)]
    fn range_len_single_element_descending() {
        let start: i64 = kani::any();
        kani::assume(start > i64::MIN); // avoid overflow on start-1
        assert_eq!(range_len_i64(start, start - 1, -1), 1);
    }

    /// range(0, n, 1) has length n for positive n.
    #[kani::proof]
    #[kani::unwind(1)]
    fn range_len_zero_to_n() {
        let n: i64 = kani::any();
        kani::assume(n > 0 && n <= 10_000);
        assert_eq!(range_len_i64(0, n, 1), n);
    }

    /// range(0, n, step) length equals ceil(n / step) for positive n, step.
    #[kani::proof]
    #[kani::unwind(1)]
    fn range_len_matches_ceil_div() {
        let n: i64 = kani::any();
        let step: i64 = kani::any();
        kani::assume(n > 0 && n <= 10_000);
        kani::assume(step > 0 && step <= 10_000);
        let expected = (n + step - 1) / step;
        assert_eq!(range_len_i64(0, n, step), expected);
    }

    // ===============================================================
    // 6. FINALIZER FLAG IDEMPOTENCY
    // ===============================================================

    /// Setting HEADER_FLAG_FINALIZER_RAN twice is idempotent.
    #[kani::proof]
    #[kani::unwind(1)]
    fn finalizer_flag_idempotent() {
        let flags: u32 = kani::any();
        let once = flags | HEADER_FLAG_FINALIZER_RAN;
        let twice = once | HEADER_FLAG_FINALIZER_RAN;
        assert_eq!(once, twice);
    }
}
