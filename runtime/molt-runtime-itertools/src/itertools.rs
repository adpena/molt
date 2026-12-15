use std::sync::atomic::{AtomicU64, Ordering};

use crate::bridge::{
    self, alloc_instance_for_class, alloc_itertools_class, alloc_list, alloc_tuple,
    bridge_call_bind, bridge_callargs_expand_star, bridge_callargs_new, bridge_molt_add,
    bridge_molt_eq, call_callable1, call_callable2, dec_ref_bits, exception_pending, inc_ref_bits,
    index_i64_from_obj, is_truthy, missing_bits, molt_iter_bridge as molt_iter, object_type_id,
    raise_exception, raise_not_iterable, seq_read_item_gil_borrowed, seq_read_item_owned,
    seq_read_len, seq_snapshot, tuple_from_iter_bits,
};
use molt_codegen_abi::{TEE_BLOCK_CAPACITY, TeeBlock, TeeCursor, TeePullState};
use molt_runtime_core::ObjectShapeId;
use molt_runtime_core::RuntimeCallableRef;
use molt_runtime_core::prelude::*;
use molt_runtime_core::result_cache::ResultCacheKind;
include!("public_types_generated.rs");

// The itertools class/sentinel slots must live in the runtime's
// per-interpreter `RuntimeState`, NOT in process-global `static AtomicU64`s.
// Process-global statics leak object handles across interpreter teardown
// (and would alias across subinterpreters/isolates): a class object cached by
// the first interpreter would still be referenced after that interpreter's
// heap is torn down. Both the in-tree and satellite profiles compile this same
// source and keep the slot box in the runtime's extension-state registry.
macro_rules! define_itertools_runtime_state {
    (@unit $field:ident) => {
        ()
    };
    ($($field:ident),+ $(,)?) => {
        const ITERTOOLS_RUNTIME_SLOT_COUNT: usize = <[()]>::len(&[
            $(define_itertools_runtime_state!(@unit $field)),+
        ]);

        pub(crate) struct ItertoolsRuntimeState {
            $(pub(crate) $field: AtomicU64,)+
        }

        impl ItertoolsRuntimeState {
            pub(crate) fn new() -> Self {
                Self {
                    $($field: AtomicU64::new(0),)+
                }
            }

            fn slots(&self) -> Vec<&AtomicU64> {
                let mut slots = Vec::with_capacity(ITERTOOLS_RUNTIME_SLOT_COUNT);
                $(slots.push(&self.$field);)+
                slots
            }
        }
    };
}

define_itertools_runtime_state! {
    chain_class,
    islice_class,
    repeat_class,
    count_class,
    cycle_class,
    accumulate_class,
    batched_class,
    combinations_class,
    combinations_with_replacement_class,
    compress_class,
    dropwhile_class,
    filterfalse_class,
    pairwise_class,
    groupby_class,
    groupby_iter_class,
    product_class,
    permutations_class,
    starmap_class,
    takewhile_class,
    tee_iter_class,
    tee_block_class,
    zip_longest_class,
}

impl ItertoolsRuntimeState {
    /// Release every cached object handle and reset the slots to 0. Invoked by
    /// the runtime's extension-state teardown (which holds the GIL) on every
    /// interpreter shutdown — the byte-for-byte analogue of the in-tree
    /// `clear_atomic_slots` (swap-to-0 + interned-aware release).
    fn clear(&self, py: &PyToken) {
        for slot in self.slots() {
            let bits = slot.swap(0, Ordering::AcqRel);
            if bits != 0 {
                unsafe { bridge::release_runtime_slot_bits(py, bits) };
            }
        }
    }
}

unsafe extern "C" fn itertools_runtime_state_init() -> *mut u8 {
    Box::into_raw(Box::new(ItertoolsRuntimeState::new())) as *mut u8
}

unsafe extern "C" fn itertools_runtime_state_clear(__context: u64, ptr: *mut u8) {
    let _py = unsafe { molt_runtime_core::PyToken::from_attached_context(__context) };

    if ptr.is_null() {
        return;
    }
    unsafe {
        (*(ptr as *const ItertoolsRuntimeState)).clear(_py);
    }
}

unsafe extern "C" fn itertools_runtime_state_drop(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        drop(Box::from_raw(ptr as *mut ItertoolsRuntimeState));
    }
}

fn itertools_state(_py: &PyToken) -> &'static ItertoolsRuntimeState {
    let ptr = bridge::runtime_state_get_or_init(
        _py,
        b"molt-runtime-itertools/object-slots/v2",
        itertools_runtime_state_init,
        itertools_runtime_state_clear,
        itertools_runtime_state_drop,
    );
    assert!(
        !ptr.is_null(),
        "molt itertools runtime state initialization failed"
    );
    unsafe { &*(ptr as *const ItertoolsRuntimeState) }
}

/// Helper: init-once pattern for AtomicU64 slots.
fn init_atomic_bits(_py: &PyToken, slot: &AtomicU64, f: impl FnOnce() -> u64) -> u64 {
    molt_runtime_core::cached_handle::get_or_init(slot, f, |bits| dec_ref_bits(_py, bits))
}

fn itertools_class(
    _py: &PyToken,
    slot: &AtomicU64,
    name: &str,
    layout_size: i64,
    next_fn: RuntimeCallableRef,
    shape: ObjectShapeId,
    constructor: Option<(RuntimeCallableRef, u64, &[u64])>,
) -> u64 {
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    let bits = init_atomic_bits(_py, slot, || {
        let class = alloc_itertools_class(
            _py,
            name,
            layout_size,
            shape,
            Some((
                molt_runtime_core::runtime_callable_ref!(molt_itertools_iter_self),
                next_fn,
            )),
            constructor,
        );
        // The cache's only failure value is zero. The runtime's Python-facing
        // None sentinel must never become a successful cached declaration.
        if obj_from_bits(class).as_ptr().is_none() {
            0
        } else {
            class
        }
    });
    if bits == 0 {
        MoltObject::none().bits()
    } else {
        bits
    }
}

pub fn molt_itertools_iter_self_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        inc_ref_bits(_py, self_bits);
        self_bits
    })
}

unsafe fn chain_iterables_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn chain_current_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn chain_set_iterables_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn chain_set_current_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn islice_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn islice_stop(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn islice_step(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(2 * std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn islice_idx(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(3 * std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn islice_next_idx(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(4 * std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn islice_has_stop(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(5 * std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn islice_set_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn islice_set_stop(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn islice_set_step(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(2 * std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn islice_set_idx(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(3 * std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn islice_set_next_idx(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(4 * std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn islice_set_has_stop(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(5 * std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

#[inline]
fn islice_advance_idx(idx: i64) -> i64 {
    idx.saturating_add(1)
}

#[inline]
fn islice_advance_next_idx(next_idx: i64, step: i64) -> i64 {
    next_idx.saturating_add(step)
}

unsafe fn repeat_obj_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn repeat_times(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn repeat_set_obj_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn repeat_set_times(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn count_current_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn count_step_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn count_set_current_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn count_set_step_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn cycle_saved_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CyclePhase {
    Saving,
    RestoredSource,
    Replaying(usize),
}

#[inline]
unsafe fn cycle_phase(ptr: *mut u8) -> CyclePhase {
    match unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const i64) } {
        -1 => CyclePhase::Saving,
        -2 => CyclePhase::RestoredSource,
        index if index >= 0 => CyclePhase::Replaying(index as usize),
        _ => unreachable!("invalid cycle phase"),
    }
}

unsafe fn cycle_set_saved_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

#[inline]
unsafe fn cycle_set_phase(ptr: *mut u8, phase: CyclePhase) {
    let value = match phase {
        CyclePhase::Saving => -1,
        CyclePhase::RestoredSource => -2,
        CyclePhase::Replaying(index) => {
            i64::try_from(index).expect("cycle index fits its native word")
        }
    };
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut i64) = value;
    }
}

unsafe fn accumulate_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn accumulate_func_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn accumulate_total_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(2 * std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn accumulate_initial_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(3 * std::mem::size_of::<u64>()) as *const u64) }
}

// Presence is separate from value bits: +0.0 has raw bits zero.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
enum AccumulatePhase {
    AwaitingFirst = 0,
    InitialPending = 1,
    TotalReady = 2,
}

unsafe fn accumulate_phase(ptr: *mut u8) -> AccumulatePhase {
    match unsafe { *(ptr.add(4 * std::mem::size_of::<u64>()) as *const i64) } {
        0 => AccumulatePhase::AwaitingFirst,
        1 => AccumulatePhase::InitialPending,
        2 => AccumulatePhase::TotalReady,
        _ => unreachable!("invalid accumulate phase"),
    }
}

unsafe fn accumulate_set_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn accumulate_set_func_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn accumulate_set_total_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(2 * std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn accumulate_set_initial_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(3 * std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn accumulate_set_phase(ptr: *mut u8, val: AccumulatePhase) {
    unsafe {
        *(ptr.add(4 * std::mem::size_of::<u64>()) as *mut i64) = val as i64;
    }
}

unsafe fn batched_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn batched_n(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn batched_strict(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(2 * std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn batched_done(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(3 * std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn batched_set_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn batched_set_n(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn batched_set_strict(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(2 * std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn batched_set_done(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(3 * std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn combinations_data_ptr(ptr: *mut u8) -> *mut CombinationsData {
    unsafe { *(ptr as *const *mut CombinationsData) }
}

unsafe fn combinations_set_data_ptr(ptr: *mut u8, data: *mut CombinationsData) {
    unsafe {
        *(ptr as *mut *mut CombinationsData) = data;
    }
}

unsafe fn combinations_with_replacement_data_ptr(
    ptr: *mut u8,
) -> *mut CombinationsWithReplacementData {
    unsafe { *(ptr as *const *mut CombinationsWithReplacementData) }
}

unsafe fn combinations_with_replacement_set_data_ptr(
    ptr: *mut u8,
    data: *mut CombinationsWithReplacementData,
) {
    unsafe {
        *(ptr as *mut *mut CombinationsWithReplacementData) = data;
    }
}

unsafe fn product_data_ptr(ptr: *mut u8) -> *mut ProductData {
    unsafe { *(ptr as *const *mut ProductData) }
}

unsafe fn product_set_data_ptr(ptr: *mut u8, data: *mut ProductData) {
    unsafe {
        *(ptr as *mut *mut ProductData) = data;
    }
}

unsafe fn permutations_data_ptr(ptr: *mut u8) -> *mut PermutationsData {
    unsafe { *(ptr as *const *mut PermutationsData) }
}

unsafe fn permutations_set_data_ptr(ptr: *mut u8, data: *mut PermutationsData) {
    unsafe {
        *(ptr as *mut *mut PermutationsData) = data;
    }
}

unsafe fn compress_data_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn compress_selectors_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn compress_set_data_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn compress_set_selectors_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn dropwhile_predicate_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn dropwhile_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn dropwhile_dropping(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(2 * std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn dropwhile_set_predicate_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn dropwhile_set_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn dropwhile_set_dropping(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(2 * std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn filterfalse_predicate_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn filterfalse_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn filterfalse_set_predicate_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn filterfalse_set_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn pairwise_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn pairwise_prev_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn pairwise_started(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(2 * std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn pairwise_set_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn pairwise_set_prev_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn pairwise_set_started(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(2 * std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

/// The result tuple slot (rule F, HF-1210).
unsafe fn pairwise_result_slot(ptr: *mut u8) -> *mut u64 {
    unsafe { ptr.add(3 * std::mem::size_of::<u64>()) as *mut u64 }
}

unsafe fn groupby_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn groupby_keyfunc_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn groupby_tgt_key_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(2 * std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn groupby_curr_key_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(3 * std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn groupby_curr_val_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(4 * std::mem::size_of::<u64>()) as *const u64) }
}

// Presence never depends on a Python value or borrowed singleton. The seventh
// native word is the non-owning active-grouper identity, like CPython's
// currgrouper. Shared class backing follows it; only comparison may read it.
const GROUPBY_HAS_TARGET: i64 = 1;
const GROUPBY_HAS_CURRENT: i64 = 2;
const GROUPBY_EXHAUSTED: i64 = 4;

unsafe fn groupby_active_grouper(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(6 * std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn groupby_set_active_grouper(ptr: *mut u8, bits: u64) {
    unsafe { *(ptr.add(6 * std::mem::size_of::<u64>()) as *mut u64) = bits };
}

unsafe fn groupby_state(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(5 * std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn groupby_set_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn groupby_set_keyfunc_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn groupby_set_tgt_key_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(2 * std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn groupby_set_curr_key_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(3 * std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn groupby_set_curr_val_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(4 * std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn groupby_set_state(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(5 * std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn groupby_iter_parent_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn groupby_iter_target_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn groupby_iter_set_parent_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn groupby_iter_set_target_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn starmap_func_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn starmap_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn starmap_set_func_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn starmap_set_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn takewhile_predicate_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr as *const u64) }
}

unsafe fn takewhile_iter_bits(ptr: *mut u8) -> u64 {
    unsafe { *(ptr.add(std::mem::size_of::<u64>()) as *const u64) }
}

unsafe fn takewhile_done(ptr: *mut u8) -> i64 {
    unsafe { *(ptr.add(2 * std::mem::size_of::<u64>()) as *const i64) }
}

unsafe fn takewhile_set_predicate_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr as *mut u64) = bits;
    }
}

unsafe fn takewhile_set_iter_bits(ptr: *mut u8, bits: u64) {
    unsafe {
        *(ptr.add(std::mem::size_of::<u64>()) as *mut u64) = bits;
    }
}

unsafe fn takewhile_set_done(ptr: *mut u8, val: i64) {
    unsafe {
        *(ptr.add(2 * std::mem::size_of::<u64>()) as *mut i64) = val;
    }
}

unsafe fn zip_longest_data_ptr(ptr: *mut u8) -> *mut ZipLongestData {
    unsafe { *(ptr as *const *mut ZipLongestData) }
}

unsafe fn zip_longest_set_data_ptr(ptr: *mut u8, data: *mut ZipLongestData) {
    unsafe {
        *(ptr as *mut *mut ZipLongestData) = data;
    }
}

struct CombinationsData {
    pool_bits: u64,
    indices: Vec<usize>,
    n: usize,
    r: usize,
    row_buf: Vec<u64>,
    first: bool,
    done: bool,
    /// The result tuple (rule S, HF-1210).
    result_bits: u64,
}

struct CombinationsWithReplacementData {
    pool_bits: u64,
    indices: Vec<usize>,
    n: usize,
    r: usize,
    row_buf: Vec<u64>,
    first: bool,
    done: bool,
    /// The result tuple (rule S, HF-1210).
    result_bits: u64,
}

struct ProductData {
    pools_bits: Vec<u64>,
    indices: Vec<usize>,
    row_buf: Vec<u64>,
    first: bool,
    done: bool,
    /// The result tuple (rule S, HF-1210).
    result_bits: u64,
}

struct PermutationsData {
    pool_bits: u64,
    indices: Vec<usize>,
    cycles: Vec<usize>,
    n: usize,
    r: usize,
    row_buf: Vec<u64>,
    first: bool,
    done: bool,
    /// The result tuple (rule S, HF-1210).
    result_bits: u64,
}

struct ZipLongestData {
    iter_bits: Vec<u64>,
    active: usize,
    fillvalue_bits: u64,
    /// The result tuple (rule F, HF-1210).
    result_bits: u64,
}

fn chain_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.chain_class,
        "",
        24,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_chain_next),
        ObjectShapeId::ItertoolsChain,
        None,
    )
}

fn islice_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.islice_class,
        "",
        56,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_islice_next),
        ObjectShapeId::ItertoolsIslice,
        None,
    )
}

fn repeat_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.repeat_class,
        "",
        24,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_repeat_next),
        ObjectShapeId::ItertoolsRepeat,
        None,
    )
}

fn count_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.count_class,
        "",
        24,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_count_next),
        ObjectShapeId::ItertoolsCount,
        None,
    )
}

fn cycle_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.cycle_class,
        "",
        24,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_cycle_next),
        ObjectShapeId::ItertoolsCycle,
        None,
    )
}

fn accumulate_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.accumulate_class,
        "",
        48,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_accumulate_next),
        ObjectShapeId::ItertoolsAccumulate,
        None,
    )
}

fn batched_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.batched_class,
        "",
        40,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_batched_next),
        ObjectShapeId::ItertoolsBatched,
        None,
    )
}

fn combinations_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.combinations_class,
        "",
        16,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_combinations_next),
        ObjectShapeId::ItertoolsCombinations,
        None,
    )
}

fn combinations_with_replacement_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.combinations_with_replacement_class,
        "",
        16,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_combinations_with_replacement_next),
        ObjectShapeId::ItertoolsCombinationsWithReplacement,
        None,
    )
}

fn compress_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.compress_class,
        "",
        24,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_compress_next),
        ObjectShapeId::ItertoolsCompress,
        None,
    )
}

fn dropwhile_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.dropwhile_class,
        "",
        32,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_dropwhile_next),
        ObjectShapeId::ItertoolsDropwhile,
        None,
    )
}

fn filterfalse_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.filterfalse_class,
        "",
        24,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_filterfalse_next),
        ObjectShapeId::ItertoolsFilterfalse,
        None,
    )
}

fn pairwise_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.pairwise_class,
        "",
        40,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_pairwise_next),
        ObjectShapeId::ItertoolsPairwise,
        None,
    )
}

fn groupby_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.groupby_class,
        "",
        64, // seven native words, then the shared class dictionary tail
        molt_runtime_core::runtime_callable_ref!(molt_itertools_groupby_next),
        ObjectShapeId::ItertoolsGroupby,
        None,
    )
}

fn groupby_iter_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.groupby_iter_class,
        "groupby_iterator",
        24,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_groupby_iter_next),
        ObjectShapeId::ItertoolsGroupbyIter,
        None,
    )
}

fn product_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.product_class,
        "",
        16,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_product_next),
        ObjectShapeId::ItertoolsProduct,
        None,
    )
}

fn permutations_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.permutations_class,
        "",
        16,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_permutations_next),
        ObjectShapeId::ItertoolsPermutations,
        None,
    )
}

fn starmap_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.starmap_class,
        "",
        24,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_starmap_next),
        ObjectShapeId::ItertoolsStarmap,
        None,
    )
}

fn takewhile_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.takewhile_class,
        "",
        32,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_takewhile_next),
        ObjectShapeId::ItertoolsTakewhile,
        None,
    )
}

fn tee_iter_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.tee_iter_class,
        "_tee",
        std::mem::size_of::<TeeCursor>() as i64,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_tee_next),
        ObjectShapeId::ItertoolsTee,
        Some((
            molt_runtime_core::runtime_callable_ref!(molt_itertools_tee_new),
            2,
            &[],
        )),
    )
}

fn tee_block_class(py: &PyToken) -> u64 {
    let state = itertools_state(py);
    let bits = init_atomic_bits(py, &state.tee_block_class, || {
        let class = alloc_itertools_class(
            py,
            "_tee_dataobject",
            std::mem::size_of::<TeeBlock>() as i64,
            ObjectShapeId::ItertoolsTeeBlock,
            None,
            None,
        );
        if obj_from_bits(class).as_ptr().is_none() {
            0
        } else {
            class
        }
    });
    if bits == 0 {
        MoltObject::none().bits()
    } else {
        bits
    }
}

fn tee_new_block<'py>(py: &'py PyToken, iterator: u64) -> Option<OwnedRuntimeValue<'py>> {
    let class = tee_block_class(py);
    if exception_pending(py) {
        return None;
    }
    let bits = alloc_instance_for_class(py, class);
    let ptr = obj_from_bits(bits).as_ptr()?;
    let iterator = OwnedRuntimeValue::retain(py, iterator);
    unsafe {
        ptr.cast::<TeeBlock>()
            .write(TeeBlock::new(iterator.into_bits()))
    };
    Some(unsafe { OwnedRuntimeValue::from_owned_bits(py, bits) })
}

fn tee_new_cursor<'py>(
    py: &'py PyToken,
    class: u64,
    block: u64,
    index: u64,
) -> Option<OwnedRuntimeValue<'py>> {
    let bits = alloc_instance_for_class(py, class);
    let ptr = obj_from_bits(bits).as_ptr()?;
    let block = OwnedRuntimeValue::retain(py, block);
    unsafe {
        ptr.cast::<TeeCursor>().write(TeeCursor {
            block_bits: block.into_bits(),
            index,
        })
    };
    Some(unsafe { OwnedRuntimeValue::from_owned_bits(py, bits) })
}

fn zip_longest_class(_py: &PyToken) -> u64 {
    let state = itertools_state(_py);
    itertools_class(
        _py,
        &state.zip_longest_class,
        "",
        16,
        molt_runtime_core::runtime_callable_ref!(molt_itertools_zip_longest_next),
        ObjectShapeId::ItertoolsZipLongest,
        None,
    )
}

pub fn molt_itertools_chain_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterables_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, chain_class(_py)) {
            return MoltObject::none().bits();
        }
        let iter_bits = molt_iter(_py, iterables_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterables_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            chain_set_iterables_bits(inst_ptr, iter_bits);
            chain_set_current_bits(inst_ptr, 0);
        }
        inst_bits
    })
}

pub fn molt_itertools_chain_from_iterable_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterables_bits: u64,
) -> u64 {
    molt_itertools_chain_new_attached_body(_py, class_bits, iterables_bits)
}

pub fn molt_itertools_chain_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let source = unsafe { chain_iterables_bits(self_ptr) };
        if source == 0 || obj_from_bits(source).is_none() {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let iterables = OwnedRuntimeValue::retain(_py, source);
        loop {
            let current_bits = unsafe { chain_current_bits(self_ptr) };
            if current_bits == 0 || obj_from_bits(current_bits).is_none() {
                let iterable = match iter_next_owned(_py, &iterables) {
                    Ok(Some(value)) => value,
                    Ok(None) => {
                        if unsafe { chain_iterables_bits(self_ptr) } == source {
                            unsafe {
                                chain_set_iterables_bits(self_ptr, 0);
                            }
                            dec_ref_bits(_py, source);
                        }
                        return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
                    }
                    Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
                };
                let next_bits = molt_iter(_py, iterable.bits());
                let next = unsafe { OwnedRuntimeValue::from_owned_bits(_py, next_bits) };
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
                if obj_from_bits(next.bits()).is_none() {
                    return raise_not_iterable(_py, iterable.bits());
                }
                let displaced = unsafe { chain_current_bits(self_ptr) };
                unsafe { chain_set_current_bits(self_ptr, next.into_bits()) };
                drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, displaced) });
                continue;
            }
            let current = OwnedRuntimeValue::retain(_py, current_bits);
            match iter_next_owned(_py, &current) {
                Ok(Some(value)) => return value.into_bits(),
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
                Ok(None) => {
                    // Only retire the edge that this advance exhausted. A
                    // reentrant callback may already have replaced it.
                    if unsafe { chain_current_bits(self_ptr) } == current_bits {
                        unsafe { chain_set_current_bits(self_ptr, 0) };
                        drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, current_bits) });
                    }
                }
            }
        }
    })
}

pub fn molt_itertools_islice_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterable_bits: u64,
    start_bits: u64,
    stop_bits: u64,
    step_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, islice_class(_py)) {
            return MoltObject::none().bits();
        }
        let missing = missing_bits(_py);
        if missing == 0 || exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let stop_only = stop_bits == missing;
        let start_obj = obj_from_bits(start_bits);
        let stop_obj = obj_from_bits(stop_bits);
        let step_obj = obj_from_bits(step_bits);

        let step = if step_bits == missing || step_obj.is_none() {
            1
        } else {
            let val = index_i64_from_obj(
                _py,
                step_bits,
                "Step for islice() must be a positive integer or None.",
            );
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            val
        };
        if step <= 0 {
            return raise_exception::<_>(
                _py,
                BuiltinExc::ValueError,
                "Step for islice() must be a positive integer or None.",
            );
        }

        let mut start = 0i64;
        let mut stop = 0i64;
        let has_stop: bool;
        if stop_only {
            if start_obj.is_none() {
                has_stop = false;
            } else {
                let val = index_i64_from_obj(
                    _py,
                    start_bits,
                    "Stop argument for islice() must be None or an integer: 0 <= x <= sys.maxsize.",
                );
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
                if val < 0 {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::ValueError,
                        "Stop argument for islice() must be None or an integer: 0 <= x <= sys.maxsize.",
                    );
                }
                stop = val;
                has_stop = true;
            }
        } else {
            if !start_obj.is_none() {
                let val = index_i64_from_obj(
                    _py,
                    start_bits,
                    "Indices for islice() must be None or an integer: 0 <= x <= sys.maxsize.",
                );
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
                if val < 0 {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::ValueError,
                        "Indices for islice() must be None or an integer: 0 <= x <= sys.maxsize.",
                    );
                }
                start = val;
            }
            if stop_obj.is_none() {
                has_stop = false;
            } else {
                let val = index_i64_from_obj(
                    _py,
                    stop_bits,
                    "Indices for islice() must be None or an integer: 0 <= x <= sys.maxsize.",
                );
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
                if val < 0 {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::ValueError,
                        "Indices for islice() must be None or an integer: 0 <= x <= sys.maxsize.",
                    );
                }
                stop = val;
                has_stop = true;
            }
        }
        let iter_bits = molt_iter(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterable_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            islice_set_iter_bits(inst_ptr, iter_bits);
            islice_set_stop(inst_ptr, stop);
            islice_set_step(inst_ptr, step);
            islice_set_idx(inst_ptr, 0);
            islice_set_next_idx(inst_ptr, start);
            islice_set_has_stop(inst_ptr, if has_stop { 1 } else { 0 });
        }
        inst_bits
    })
}

pub fn molt_itertools_islice_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let iter_bits = unsafe { islice_iter_bits(self_ptr) };
        if iter_bits == 0 || obj_from_bits(iter_bits).is_none() {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let iterator = OwnedRuntimeValue::retain(_py, iter_bits);
        let stop = unsafe { islice_stop(self_ptr) };
        let step = unsafe { islice_step(self_ptr) };
        let has_stop = unsafe { islice_has_stop(self_ptr) } != 0;
        let mut idx = unsafe { islice_idx(self_ptr) };
        let mut next_idx = unsafe { islice_next_idx(self_ptr) };
        if has_stop && next_idx >= stop {
            unsafe {
                islice_set_iter_bits(self_ptr, 0);
            }
            dec_ref_bits(_py, iter_bits);
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        loop {
            if has_stop && idx >= stop {
                unsafe {
                    islice_set_iter_bits(self_ptr, 0);
                }
                dec_ref_bits(_py, iter_bits);
                return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
            }
            let value = match iter_next_owned(_py, &iterator) {
                Ok(Some(value)) => value,
                Ok(None) => {
                    if unsafe { islice_iter_bits(self_ptr) } == iter_bits {
                        unsafe {
                            islice_set_iter_bits(self_ptr, 0);
                        }
                        dec_ref_bits(_py, iter_bits);
                    }
                    return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
                }
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
            };
            let selected = idx == next_idx;
            idx = islice_advance_idx(idx);
            if selected {
                // Match CPython's bounded counters without signed overflow.
                next_idx = islice_advance_next_idx(next_idx, step);
            }
            unsafe {
                islice_set_idx(self_ptr, idx);
                islice_set_next_idx(self_ptr, next_idx);
            }
            if selected {
                return value.into_bits();
            }
            // A skipped value can run a destructor; publish consumption first.
            drop(value);
            idx = unsafe { islice_idx(self_ptr) };
            next_idx = unsafe { islice_next_idx(self_ptr) };
        }
    })
}

fn itertools_repeat_impl(_py: &PyToken, class_bits: u64, obj_bits: u64, times_bits: u64) -> u64 {
    if !bridge::validate_constructor_class(_py, class_bits, repeat_class(_py)) {
        return MoltObject::none().bits();
    }
    let times = if times_bits == missing_bits(_py) {
        -1
    } else {
        // Explicit None and every supplied count pass through __index__ once.
        let val = index_i64_from_obj(_py, times_bits, "repeat() arg 2 must be int");
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        val.max(0)
    };
    let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
        return MoltObject::none().bits();
    };
    let inst_bits = alloc_instance_for_class(_py, class_bits);
    if obj_from_bits(inst_bits).is_none() {
        return MoltObject::none().bits();
    }
    let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
    unsafe {
        repeat_set_obj_bits(inst_ptr, obj_bits);
        repeat_set_times(inst_ptr, times);
    }
    inc_ref_bits(_py, obj_bits);
    inst_bits
}

pub fn molt_itertools_repeat_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    obj_bits: u64,
    times_bits: u64,
) -> u64 {
    with_attached_entry!(
        _py,
        _py,
        itertools_repeat_impl(_py, class_bits, obj_bits, times_bits)
    )
}

pub fn molt_itertools_repeat_repr_attached_body(
    _py: &molt_runtime_core::PyToken,
    instance: u64,
) -> u64 {
    with_attached_entry!(_py, py, {
        let pointer = obj_from_bits(instance).as_ptr().unwrap();
        bridge::constructor_repr(
            py,
            instance,
            unsafe { repeat_obj_bits(pointer) },
            MoltObject::from_int(unsafe { repeat_times(pointer) }).bits(),
        )
    })
}

pub fn molt_itertools_count_repr_attached_body(
    _py: &molt_runtime_core::PyToken,
    instance: u64,
) -> u64 {
    with_attached_entry!(_py, py, {
        let pointer = obj_from_bits(instance).as_ptr().unwrap();
        bridge::constructor_repr(
            py,
            instance,
            unsafe { count_current_bits(pointer) },
            unsafe { count_step_bits(pointer) },
        )
    })
}

pub fn molt_itertools_repeat_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let obj_bits = unsafe { repeat_obj_bits(self_ptr) };
        let times = unsafe { repeat_times(self_ptr) };
        if times == 0 {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        if times > 0 {
            unsafe { repeat_set_times(self_ptr, times - 1) };
        }
        inc_ref_bits(_py, obj_bits);
        obj_bits
    })
}

pub fn molt_itertools_count_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    start_bits: u64,
    step_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, count_class(_py)) {
            return MoltObject::none().bits();
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            count_set_current_bits(inst_ptr, start_bits);
            count_set_step_bits(inst_ptr, step_bits);
        }
        inc_ref_bits(_py, start_bits);
        inc_ref_bits(_py, step_bits);
        inst_bits
    })
}

pub fn molt_itertools_count_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let current_bits = unsafe { count_current_bits(self_ptr) };
        let step_bits = unsafe { count_step_bits(self_ptr) };
        inc_ref_bits(_py, current_bits);
        let next_bits = bridge_molt_add(_py, current_bits, step_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        dec_ref_bits(_py, current_bits);
        unsafe {
            count_set_current_bits(self_ptr, next_bits);
        }
        current_bits
    })
}

pub fn molt_itertools_cycle_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterable_bits: u64,
) -> u64 {
    with_attached_entry!(_py, py, {
        if !bridge::validate_constructor_class(py, class_bits, cycle_class(py)) {
            return MoltObject::none().bits();
        }
        let iterator = molt_iter(py, iterable_bits);
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        if obj_from_bits(iterator).is_none() {
            return raise_not_iterable(py, iterable_bits);
        }
        let iterator = unsafe { OwnedRuntimeValue::from_owned_bits(py, iterator) };
        let saved = alloc_list(py, &[]);
        if saved.is_null() {
            return MoltObject::none().bits();
        }
        let saved =
            unsafe { OwnedRuntimeValue::from_owned_bits(py, MoltObject::from_ptr(saved).bits()) };
        let Some(payload) = reduction_tuple(py, &[iterator.bits(), saved.bits()]) else {
            return MoltObject::none().bits();
        };
        let instance = alloc_instance_for_class(py, class_bits);
        let Some(pointer) = obj_from_bits(instance).as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            cycle_set_saved_bits(pointer, payload.into_bits());
            cycle_set_phase(pointer, CyclePhase::Saving);
        }
        instance
    })
}

fn reduction_tuple<'py>(py: &'py PyToken, items: &[u64]) -> Option<OwnedRuntimeValue<'py>> {
    let pointer = alloc_tuple(py, items);
    (!pointer.is_null()).then(|| unsafe {
        OwnedRuntimeValue::from_owned_bits(py, MoltObject::from_ptr(pointer).bits())
    })
}

// Cycle's existing owned edge carries (source iterator, saved list). Its typed
// phase owns source consumption versus replay. The lifecycle still owns one
// ordinary Python edge and needs no second resource representation.
fn cycle_payload<'py>(
    py: &'py PyToken,
    pointer: *mut u8,
) -> Option<(OwnedRuntimeValue<'py>, OwnedRuntimeValue<'py>)> {
    let payload = unsafe { cycle_saved_bits(pointer) };
    let pointer = obj_from_bits(payload).as_ptr()?;
    let values = unsafe { seq_snapshot(py, pointer) };
    if values.len() != 2 {
        raise_exception::<u64>(py, BuiltinExc::SystemError, "invalid cycle payload");
        return None;
    }
    Some((
        OwnedRuntimeValue::retain(py, values[0]),
        OwnedRuntimeValue::retain(py, values[1]),
    ))
}

pub fn molt_itertools_cycle_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    instance: u64,
) -> u64 {
    with_attached_entry!(_py, py, {
        let pointer = obj_from_bits(instance).as_ptr().unwrap();
        let Some((source, saved)) = cycle_payload(py, pointer) else {
            return MoltObject::none().bits();
        };
        if !obj_from_bits(source.bits()).is_none() {
            match iter_next_owned(py, &source) {
                Ok(Some(value)) => {
                    if unsafe { cycle_phase(pointer) } == CyclePhase::Saving {
                        let result = unsafe {
                            molt_runtime_core::ffi::molt_list_append(
                                py.attached_context(),
                                saved.bits(),
                                value.bits(),
                            )
                        };
                        dec_ref_bits(py, result);
                        if exception_pending(py) {
                            return MoltObject::none().bits();
                        }
                    }
                    return value.into_bits();
                }
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
                Ok(None) => {
                    let Some(payload) =
                        reduction_tuple(py, &[MoltObject::none().bits(), saved.bits()])
                    else {
                        return MoltObject::none().bits();
                    };
                    let old = unsafe { cycle_saved_bits(pointer) };
                    unsafe {
                        cycle_set_saved_bits(pointer, payload.into_bits());
                        cycle_set_phase(pointer, CyclePhase::Replaying(0));
                    }
                    dec_ref_bits(py, old);
                }
            }
        }
        let saved_ptr = obj_from_bits(saved.bits()).as_ptr().unwrap();
        let length = unsafe { seq_read_len(saved_ptr) };
        if length == 0 {
            return raise_exception::<u64>(py, BuiltinExc::StopIteration, "");
        }
        let CyclePhase::Replaying(index) = (unsafe { cycle_phase(pointer) }) else {
            unreachable!("a cycle without a source is replaying");
        };
        let index = index % length;
        let Some(value) = (unsafe { seq_read_item_owned(py, saved_ptr, index) }) else {
            return MoltObject::none().bits();
        };
        unsafe {
            cycle_set_phase(pointer, CyclePhase::Replaying((index + 1) % length));
        }
        value
    })
}

pub fn molt_itertools_accumulate_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterable_bits: u64,
    func_bits: u64,
    initial_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, accumulate_class(_py)) {
            return MoltObject::none().bits();
        }
        let missing = missing_bits(_py);
        if missing == 0 || exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let has_initial = initial_bits != missing && !obj_from_bits(initial_bits).is_none();
        let iter_bits = molt_iter(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterable_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            accumulate_set_iter_bits(inst_ptr, iter_bits);
            accumulate_set_func_bits(inst_ptr, func_bits);
            accumulate_set_total_bits(inst_ptr, 0);
            accumulate_set_initial_bits(inst_ptr, if has_initial { initial_bits } else { 0 });
            accumulate_set_phase(
                inst_ptr,
                if has_initial {
                    AccumulatePhase::InitialPending
                } else {
                    AccumulatePhase::AwaitingFirst
                },
            );
        }
        if func_bits != 0 && !obj_from_bits(func_bits).is_none() {
            inc_ref_bits(_py, func_bits);
        }
        if has_initial {
            inc_ref_bits(_py, initial_bits);
        }
        inst_bits
    })
}

pub fn molt_itertools_accumulate_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        if unsafe { accumulate_phase(self_ptr) } == AccumulatePhase::InitialPending {
            let initial = unsafe { accumulate_initial_bits(self_ptr) };
            // Move the field owner before yielding; never store the marker.
            unsafe {
                accumulate_set_initial_bits(self_ptr, 0);
                accumulate_set_total_bits(self_ptr, initial);
                accumulate_set_phase(self_ptr, AccumulatePhase::TotalReady);
            }
            inc_ref_bits(_py, initial);
            return initial;
        }
        let iter_bits = unsafe { accumulate_iter_bits(self_ptr) };
        let iterator = OwnedRuntimeValue::retain(_py, iter_bits);
        let value = match iter_next_owned(_py, &iterator) {
            Ok(Some(value)) => value,
            Ok(None) => return raise_exception::<u64>(_py, BuiltinExc::StopIteration, ""),
            Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
        };
        // Read the phase after input callbacks: a reentrant next may have
        // installed the first total while this input was being produced.
        if unsafe { accumulate_phase(self_ptr) } == AccumulatePhase::AwaitingFirst {
            let result = value.bits();
            unsafe {
                accumulate_set_total_bits(self_ptr, value.into_bits());
                accumulate_set_phase(self_ptr, AccumulatePhase::TotalReady);
            }
            inc_ref_bits(_py, result);
            return result;
        }
        let total = OwnedRuntimeValue::retain(_py, unsafe { accumulate_total_bits(self_ptr) });
        let func_bits = unsafe { accumulate_func_bits(self_ptr) };
        let next_bits = if func_bits == 0 || obj_from_bits(func_bits).is_none() {
            bridge_molt_add(_py, total.bits(), value.bits())
        } else {
            call_callable2(_py, func_bits, total.bits(), value.bits())
        };
        let next = unsafe { OwnedRuntimeValue::from_owned_bits(_py, next_bits) };
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let displaced = unsafe { accumulate_total_bits(self_ptr) };
        inc_ref_bits(_py, next.bits()); // Caller survives release-time reentry.
        unsafe { accumulate_set_total_bits(self_ptr, next.into_bits()) };
        // Publish before any operand or displaced total can run a destructor.
        drop(value);
        drop(total);
        drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, displaced) });
        next_bits
    })
}

pub fn molt_itertools_batched_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterable_bits: u64,
    n_bits: u64,
    strict_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, batched_class(_py)) {
            return MoltObject::none().bits();
        }
        let n = index_i64_from_obj(_py, n_bits, "n must be an integer");
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if n < 1 {
            return raise_exception::<u64>(_py, BuiltinExc::ValueError, "n must be at least one");
        }
        let iter_bits = molt_iter(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterable_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let strict = strict_bits != 0
            && !obj_from_bits(strict_bits).is_none()
            && is_truthy(_py, obj_from_bits(strict_bits));
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            batched_set_iter_bits(inst_ptr, iter_bits);
            batched_set_n(inst_ptr, n);
            batched_set_strict(inst_ptr, if strict { 1 } else { 0 });
            batched_set_done(inst_ptr, 0);
        }
        inst_bits
    })
}

pub fn molt_itertools_batched_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        if unsafe { batched_done(self_ptr) } != 0 {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let iter_bits = unsafe { batched_iter_bits(self_ptr) };
        if iter_bits == 0 || obj_from_bits(iter_bits).is_none() {
            unsafe { batched_set_done(self_ptr, 1) };
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        // A nested next can retire the field while this batch still advances.
        let iterator = OwnedRuntimeValue::retain(_py, iter_bits);
        let n = unsafe { batched_n(self_ptr) } as usize;
        let strict = unsafe { batched_strict(self_ptr) } != 0;
        let mut chunk = molt_runtime_core::RuntimeValueCollection::with_capacity(_py, n);
        for _ in 0..n {
            match iter_next_owned(_py, &iterator) {
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
                Ok(Some(value)) => chunk.push(value),
                Ok(None) => {
                    let displaced = unsafe { batched_iter_bits(self_ptr) };
                    unsafe {
                        batched_set_done(self_ptr, 1);
                        batched_set_iter_bits(self_ptr, 0);
                    }
                    drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, displaced) });
                    if chunk.is_empty() {
                        return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
                    }
                    if strict {
                        return raise_exception::<u64>(
                            _py,
                            BuiltinExc::ValueError,
                            "batched(): incomplete batch",
                        );
                    }
                    break;
                }
            }
        }
        let tuple_ptr = alloc_tuple(_py, chunk.as_bits_slice());
        if tuple_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(tuple_ptr).bits()
    })
}

pub fn molt_itertools_compress_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    data_bits: u64,
    selectors_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, compress_class(_py)) {
            return MoltObject::none().bits();
        }
        let data_iter_bits = molt_iter(_py, data_bits);
        if obj_from_bits(data_iter_bits).is_none() {
            return raise_not_iterable(_py, data_bits);
        }
        let selectors_iter_bits = molt_iter(_py, selectors_bits);
        if obj_from_bits(selectors_iter_bits).is_none() {
            dec_ref_bits(_py, data_iter_bits);
            return raise_not_iterable(_py, selectors_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            dec_ref_bits(_py, data_iter_bits);
            dec_ref_bits(_py, selectors_iter_bits);
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, data_iter_bits);
            dec_ref_bits(_py, selectors_iter_bits);
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            compress_set_data_iter_bits(inst_ptr, data_iter_bits);
            compress_set_selectors_iter_bits(inst_ptr, selectors_iter_bits);
        }
        inst_bits
    })
}

pub fn molt_itertools_compress_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let data_iter_bits = unsafe { compress_data_iter_bits(self_ptr) };
        let selectors_iter_bits = unsafe { compress_selectors_iter_bits(self_ptr) };
        let data_iterator = OwnedRuntimeValue::retain(_py, data_iter_bits);
        let selectors_iterator = OwnedRuntimeValue::retain(_py, selectors_iter_bits);
        loop {
            let value = match iter_next_owned(_py, &data_iterator) {
                Ok(Some(value)) => value,
                Ok(None) => return raise_exception::<u64>(_py, BuiltinExc::StopIteration, ""),
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
            };
            let selector = match iter_next_owned(_py, &selectors_iterator) {
                Ok(Some(value)) => value,
                Ok(None) => return raise_exception::<u64>(_py, BuiltinExc::StopIteration, ""),
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
            };
            let selected = is_truthy(_py, obj_from_bits(selector.bits()));
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            if selected {
                return value.into_bits();
            }
        }
    })
}

pub fn molt_itertools_dropwhile_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    predicate_bits: u64,
    iterable_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, dropwhile_class(_py)) {
            return MoltObject::none().bits();
        }
        let iter_bits = molt_iter(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterable_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            dropwhile_set_predicate_bits(inst_ptr, predicate_bits);
            dropwhile_set_iter_bits(inst_ptr, iter_bits);
            dropwhile_set_dropping(inst_ptr, 1);
        }
        if predicate_bits != 0 && !obj_from_bits(predicate_bits).is_none() {
            inc_ref_bits(_py, predicate_bits);
        }
        inst_bits
    })
}

pub fn molt_itertools_dropwhile_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let iter_bits = unsafe { dropwhile_iter_bits(self_ptr) };
        let iterator = OwnedRuntimeValue::retain(_py, iter_bits);
        loop {
            let value = match iter_next_owned(_py, &iterator) {
                Ok(Some(value)) => value,
                Ok(None) => return raise_exception::<u64>(_py, BuiltinExc::StopIteration, ""),
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
            };
            if unsafe { dropwhile_dropping(self_ptr) } == 0 {
                return value.into_bits();
            }
            let predicate =
                OwnedRuntimeValue::retain(_py, unsafe { dropwhile_predicate_bits(self_ptr) });
            let pred_bits = call_callable1(_py, predicate.bits(), value.bits());
            let pred = unsafe { OwnedRuntimeValue::from_owned_bits(_py, pred_bits) };
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            let dropping = is_truthy(_py, obj_from_bits(pred.bits()));
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            if dropping {
                continue;
            }
            let displaced = unsafe { dropwhile_predicate_bits(self_ptr) };
            unsafe {
                dropwhile_set_dropping(self_ptr, 0);
                dropwhile_set_predicate_bits(self_ptr, 0);
            }
            drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, displaced) });
            return value.into_bits();
        }
    })
}

pub fn molt_itertools_filterfalse_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    predicate_bits: u64,
    iterable_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, filterfalse_class(_py)) {
            return MoltObject::none().bits();
        }
        let iter_bits = molt_iter(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterable_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            filterfalse_set_predicate_bits(inst_ptr, predicate_bits);
            filterfalse_set_iter_bits(inst_ptr, iter_bits);
        }
        if predicate_bits != 0 && !obj_from_bits(predicate_bits).is_none() {
            inc_ref_bits(_py, predicate_bits);
        }
        inst_bits
    })
}

pub fn molt_itertools_filterfalse_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let predicate_bits = unsafe { filterfalse_predicate_bits(self_ptr) };
        let iter_bits = unsafe { filterfalse_iter_bits(self_ptr) };
        let iterator = OwnedRuntimeValue::retain(_py, iter_bits);
        let use_identity = predicate_bits == 0 || obj_from_bits(predicate_bits).is_none();
        loop {
            let value = match iter_next_owned(_py, &iterator) {
                Ok(Some(value)) => value,
                Ok(None) => return raise_exception::<u64>(_py, BuiltinExc::StopIteration, ""),
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
            };
            let predicate = if use_identity {
                OwnedRuntimeValue::retain(_py, value.bits())
            } else {
                let result = call_callable1(_py, predicate_bits, value.bits());
                unsafe { OwnedRuntimeValue::from_owned_bits(_py, result) }
            };
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            let truthy = is_truthy(_py, obj_from_bits(predicate.bits()));
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            if !truthy {
                return value.into_bits();
            }
        }
    })
}

pub fn molt_itertools_pairwise_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterable_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, pairwise_class(_py)) {
            return MoltObject::none().bits();
        }
        let iter_bits = molt_iter(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterable_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        };
        // pairwise_new_impl: the result tuple exists from construction.
        let result = bridge::result_cache_initial(_py, ResultCacheKind::Pairwise, 2);
        if obj_from_bits(result).is_none() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, result);
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            pairwise_set_iter_bits(inst_ptr, iter_bits);
            pairwise_set_prev_bits(inst_ptr, 0);
            pairwise_set_started(inst_ptr, 0);
            *pairwise_result_slot(inst_ptr) = result;
        }
        inst_bits
    })
}

/// A rule S step's result (HF-1210): the kind's cached tuple, or its copy
/// when another owner holds it, filled with the borrowed `row`. The pool
/// holds every displaced item, so no release here can run a finalizer.
unsafe fn state_tuple_result(
    _py: &molt_runtime_core::PyToken,
    kind: ResultCacheKind,
    slot: *mut u64,
    row: &[u64],
) -> u64 {
    let result = unsafe { bridge::result_cache_step(_py, kind, slot, row.len()) };
    if obj_from_bits(result).is_none() {
        return result;
    }
    for (index, &item) in row.iter().enumerate() {
        inc_ref_bits(_py, item);
        let old = unsafe { bridge::result_cache_store(_py, result, index, item) };
        dec_ref_bits(_py, old);
    }
    result
}

/// Release pairwise's iterator, and its previous item when `clear_old`, in
/// pairwise_next's order: `it` first, then `old`.
unsafe fn pairwise_clear(_py: &molt_runtime_core::PyToken, self_ptr: *mut u8, clear_old: bool) {
    unsafe {
        let iterator = pairwise_iter_bits(self_ptr);
        pairwise_set_iter_bits(self_ptr, MoltObject::none().bits());
        drop(OwnedRuntimeValue::from_owned_bits(_py, iterator));
        if clear_old && pairwise_started(self_ptr) != 0 {
            let old = pairwise_prev_bits(self_ptr);
            pairwise_set_prev_bits(self_ptr, 0);
            pairwise_set_started(self_ptr, 0);
            drop(OwnedRuntimeValue::from_owned_bits(_py, old));
        }
    }
}

/// pairwise_next, Modules/itertoolsmodule.c:347. An absent iterator (None)
/// is CPython's NULL `it`: exhaustion and errors release it, and every later
/// step stops at once.
pub fn molt_itertools_pairwise_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let iter_bits = unsafe { pairwise_iter_bits(self_ptr) };
        if obj_from_bits(iter_bits).is_none() {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        if unsafe { pairwise_started(self_ptr) } == 0 {
            let iterator = OwnedRuntimeValue::retain(_py, iter_bits);
            let first = iter_next_owned(_py, &iterator);
            drop(iterator);
            match first {
                Ok(Some(first)) => unsafe {
                    // A reentrant step may have started pairwise meanwhile.
                    let displaced =
                        (pairwise_started(self_ptr) != 0).then(|| pairwise_prev_bits(self_ptr));
                    pairwise_set_prev_bits(self_ptr, first.into_bits());
                    pairwise_set_started(self_ptr, 1);
                    if let Some(displaced) = displaced {
                        drop(OwnedRuntimeValue::from_owned_bits(_py, displaced));
                    }
                },
                Ok(None) => {
                    unsafe { pairwise_clear(_py, self_ptr, false) };
                    return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
                }
                Err(molt_runtime_core::ErrorIndicatorSet) => {
                    unsafe { pairwise_clear(_py, self_ptr, false) };
                    return MoltObject::none().bits();
                }
            }
            // The first item's iteration may have reentered and stopped us.
            if obj_from_bits(unsafe { pairwise_iter_bits(self_ptr) }).is_none() {
                unsafe { pairwise_clear(_py, self_ptr, true) };
                return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
            }
        }
        let old = OwnedRuntimeValue::retain(_py, unsafe { pairwise_prev_bits(self_ptr) });
        let iterator = OwnedRuntimeValue::retain(_py, unsafe { pairwise_iter_bits(self_ptr) });
        let next = iter_next_owned(_py, &iterator);
        drop(iterator);
        let new = match next {
            Ok(Some(value)) => value,
            Ok(None) => {
                unsafe { pairwise_clear(_py, self_ptr, true) };
                drop(old);
                return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
            }
            Err(molt_runtime_core::ErrorIndicatorSet) => {
                unsafe { pairwise_clear(_py, self_ptr, true) };
                drop(old);
                return MoltObject::none().bits();
            }
        };
        // Rule F: fill the result tuple when only pairwise holds it, else a
        // fresh tuple; publish both items, then release the last ones.
        let result = unsafe {
            bridge::result_cache_step(
                _py,
                ResultCacheKind::Pairwise,
                pairwise_result_slot(self_ptr),
                2,
            )
        };
        if obj_from_bits(result).is_none() {
            return MoltObject::none().bits();
        }
        let last_old = unsafe {
            bridge::result_cache_store(
                _py,
                result,
                0,
                OwnedRuntimeValue::retain(_py, old.bits()).into_bits(),
            )
        };
        let last_new = unsafe {
            bridge::result_cache_store(
                _py,
                result,
                1,
                OwnedRuntimeValue::retain(_py, new.bits()).into_bits(),
            )
        };
        drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, last_old) });
        drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, last_new) });
        let displaced = unsafe { pairwise_prev_bits(self_ptr) };
        unsafe { pairwise_set_prev_bits(self_ptr, new.into_bits()) };
        drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, displaced) });
        drop(old);
        result
    })
}

pub fn molt_itertools_product_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterables_bits: u64,
    repeat_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, product_class(_py)) {
            return MoltObject::none().bits();
        }
        let repeat = index_i64_from_obj(_py, repeat_bits, "repeat argument must be an integer");
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if repeat < 0 {
            return raise_exception::<_>(
                _py,
                BuiltinExc::ValueError,
                "repeat argument cannot be negative",
            );
        }
        let mut pools_bits: Vec<u64> = Vec::new();
        let mut done = false;
        if repeat > 0 {
            let Some(iterables_ptr) = obj_from_bits(iterables_bits).as_ptr() else {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "product expects a tuple");
            };
            if unsafe { object_type_id(iterables_ptr) } != TYPE_ID_TUPLE {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "product expects a tuple");
            }
            let iterables = unsafe { seq_snapshot(_py, iterables_ptr) };
            let mut base_pools: Vec<u64> = Vec::with_capacity(iterables.len());
            for &iterable_bits in iterables.iter() {
                let Some(tuple_bits) = tuple_from_iter_bits(_py, iterable_bits) else {
                    for bits in base_pools.iter().copied() {
                        dec_ref_bits(_py, bits);
                    }
                    return MoltObject::none().bits();
                };
                if !done {
                    let tuple_ptr = obj_from_bits(tuple_bits).as_ptr().unwrap();
                    if unsafe { seq_read_len(tuple_ptr) } == 0 {
                        done = true;
                    }
                }
                base_pools.push(tuple_bits);
            }
            pools_bits.reserve(base_pools.len() * repeat as usize);
            for _ in 0..repeat {
                for &bits in base_pools.iter() {
                    inc_ref_bits(_py, bits);
                    pools_bits.push(bits);
                }
            }
            for bits in base_pools.into_iter() {
                dec_ref_bits(_py, bits);
            }
        }
        let indices = vec![0usize; pools_bits.len()];
        let row_buf = Vec::with_capacity(pools_bits.len());
        let data = Box::new(ProductData {
            pools_bits,
            indices,
            row_buf,
            first: true,
            done,
            // Rule S creates the cache at the first step, so this allocates nothing.
            result_bits: bridge::result_cache_initial(_py, ResultCacheKind::Product, 0),
        });
        let data_ptr = Box::into_raw(data);
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            unsafe {
                for bits in (*data_ptr).pools_bits.iter().copied() {
                    dec_ref_bits(_py, bits);
                }
                drop(Box::from_raw(data_ptr));
            }
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            unsafe {
                for bits in (*data_ptr).pools_bits.iter().copied() {
                    dec_ref_bits(_py, bits);
                }
                drop(Box::from_raw(data_ptr));
            }
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe { product_set_data_ptr(inst_ptr, data_ptr) };
        inst_bits
    })
}

pub fn molt_itertools_product_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let data_ptr = unsafe { product_data_ptr(self_ptr) };
        if data_ptr.is_null() {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let data = unsafe { &mut *data_ptr };
        if data.done {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        if data.first {
            data.first = false;
        } else if data.pools_bits.is_empty() {
            data.done = true;
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        } else {
            let mut advanced = false;
            for idx in (0..data.indices.len()).rev() {
                let pool_bits = data.pools_bits[idx];
                let pool_ptr = obj_from_bits(pool_bits).as_ptr().unwrap();
                let pool_len = unsafe { seq_read_len(pool_ptr) };
                if data.indices[idx] + 1 < pool_len {
                    data.indices[idx] += 1;
                    for j in idx + 1..data.indices.len() {
                        data.indices[j] = 0;
                    }
                    advanced = true;
                    break;
                }
            }
            if !advanced {
                data.done = true;
                return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
            }
        }
        if data.pools_bits.is_empty() {
            data.done = true;
            let tuple_ptr = alloc_tuple(_py, &[]);
            if tuple_ptr.is_null() {
                return MoltObject::none().bits();
            }
            return MoltObject::from_ptr(tuple_ptr).bits();
        }
        data.row_buf.clear();
        for (idx, &pool_bits) in data.pools_bits.iter().enumerate() {
            let pool_ptr = obj_from_bits(pool_bits).as_ptr().unwrap();
            let Some(item_bits) =
                (unsafe { seq_read_item_gil_borrowed(pool_ptr, data.indices[idx]) })
            else {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "product pool changed",
                );
            };
            data.row_buf.push(item_bits);
        }
        unsafe {
            state_tuple_result(
                _py,
                ResultCacheKind::Product,
                &raw mut data.result_bits,
                &data.row_buf,
            )
        }
    })
}

pub fn molt_itertools_permutations_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterable_bits: u64,
    r_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, permutations_class(_py)) {
            return MoltObject::none().bits();
        }
        let Some(pool_bits) = tuple_from_iter_bits(_py, iterable_bits) else {
            return MoltObject::none().bits();
        };
        let pool_ptr = obj_from_bits(pool_bits).as_ptr().unwrap();
        let n = unsafe { seq_read_len(pool_ptr) };
        let r = if obj_from_bits(r_bits).is_none() {
            n as i64
        } else {
            let val = index_i64_from_obj(_py, r_bits, "r must be an integer");
            if exception_pending(_py) {
                dec_ref_bits(_py, pool_bits);
                return MoltObject::none().bits();
            }
            val
        };
        if r < 0 {
            dec_ref_bits(_py, pool_bits);
            return raise_exception::<_>(_py, BuiltinExc::ValueError, "r must be non-negative");
        }
        let r_usize = r as usize;
        let done = r_usize > n;
        let indices = if done || r_usize == 0 {
            Vec::new()
        } else {
            (0..n).collect()
        };
        let cycles = if done || r_usize == 0 {
            Vec::new()
        } else {
            (0..r_usize).map(|i| n - i).collect()
        };
        let data = Box::new(PermutationsData {
            pool_bits,
            indices,
            cycles,
            n,
            r: r_usize,
            row_buf: Vec::with_capacity(r_usize),
            first: true,
            done,
            // Rule S creates the cache at the first step, so this allocates nothing.
            result_bits: bridge::result_cache_initial(_py, ResultCacheKind::Permutations, 0),
        });
        let data_ptr = Box::into_raw(data);
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            unsafe {
                dec_ref_bits(_py, (*data_ptr).pool_bits);
                drop(Box::from_raw(data_ptr));
            }
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            unsafe {
                dec_ref_bits(_py, (*data_ptr).pool_bits);
                drop(Box::from_raw(data_ptr));
            }
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe { permutations_set_data_ptr(inst_ptr, data_ptr) };
        inst_bits
    })
}

pub fn molt_itertools_permutations_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let data_ptr = unsafe { permutations_data_ptr(self_ptr) };
        if data_ptr.is_null() {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let data = unsafe { &mut *data_ptr };
        if data.done {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        if data.first {
            data.first = false;
        } else if data.r == 0 {
            data.done = true;
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        } else {
            let mut advanced = false;
            for idx in (0..data.r).rev() {
                if data.cycles[idx] > 1 {
                    data.cycles[idx] -= 1;
                    let swap_idx = data.n - data.cycles[idx];
                    data.indices.swap(idx, swap_idx);
                    advanced = true;
                    break;
                }
                data.cycles[idx] = data.n - idx;
                data.indices[idx..].rotate_left(1);
            }
            if !advanced {
                data.done = true;
                return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
            }
        }
        if data.r == 0 {
            data.done = true;
            let tuple_ptr = alloc_tuple(_py, &[]);
            if tuple_ptr.is_null() {
                return MoltObject::none().bits();
            }
            return MoltObject::from_ptr(tuple_ptr).bits();
        }
        let pool_ptr = obj_from_bits(data.pool_bits).as_ptr().unwrap();
        data.row_buf.clear();
        for &pool_idx in data.indices.iter().take(data.r) {
            let Some(item_bits) = (unsafe { seq_read_item_gil_borrowed(pool_ptr, pool_idx) })
            else {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "permutations pool changed",
                );
            };
            data.row_buf.push(item_bits);
        }
        unsafe {
            state_tuple_result(
                _py,
                ResultCacheKind::Permutations,
                &raw mut data.result_bits,
                &data.row_buf,
            )
        }
    })
}

pub fn molt_itertools_combinations_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterable_bits: u64,
    r_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, combinations_class(_py)) {
            return MoltObject::none().bits();
        }
        let Some(pool_bits) = tuple_from_iter_bits(_py, iterable_bits) else {
            return MoltObject::none().bits();
        };
        let pool_ptr = obj_from_bits(pool_bits).as_ptr().unwrap();
        let n = unsafe { seq_read_len(pool_ptr) };
        let r = index_i64_from_obj(_py, r_bits, "r must be an integer");
        if exception_pending(_py) {
            dec_ref_bits(_py, pool_bits);
            return MoltObject::none().bits();
        }
        if r < 0 {
            dec_ref_bits(_py, pool_bits);
            return raise_exception::<_>(_py, BuiltinExc::ValueError, "r must be non-negative");
        }
        let r_usize = r as usize;
        let done = r_usize > n;
        let indices = if done || r_usize == 0 {
            Vec::new()
        } else {
            (0..r_usize).collect()
        };
        let data = Box::new(CombinationsData {
            pool_bits,
            indices,
            n,
            r: r_usize,
            row_buf: Vec::with_capacity(r_usize),
            first: true,
            done,
            // Rule S creates the cache at the first step, so this allocates nothing.
            result_bits: bridge::result_cache_initial(_py, ResultCacheKind::Combinations, 0),
        });
        let data_ptr = Box::into_raw(data);
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            unsafe {
                dec_ref_bits(_py, (*data_ptr).pool_bits);
                drop(Box::from_raw(data_ptr));
            }
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            unsafe {
                dec_ref_bits(_py, (*data_ptr).pool_bits);
                drop(Box::from_raw(data_ptr));
            }
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe { combinations_set_data_ptr(inst_ptr, data_ptr) };
        inst_bits
    })
}

pub fn molt_itertools_combinations_with_replacement_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterable_bits: u64,
    r_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(
            _py,
            class_bits,
            combinations_with_replacement_class(_py),
        ) {
            return MoltObject::none().bits();
        }
        let Some(pool_bits) = tuple_from_iter_bits(_py, iterable_bits) else {
            return MoltObject::none().bits();
        };
        let pool_ptr = obj_from_bits(pool_bits).as_ptr().unwrap();
        let n = unsafe { seq_read_len(pool_ptr) };
        let r = index_i64_from_obj(_py, r_bits, "r must be an integer");
        if exception_pending(_py) {
            dec_ref_bits(_py, pool_bits);
            return MoltObject::none().bits();
        }
        if r < 0 {
            dec_ref_bits(_py, pool_bits);
            return raise_exception::<_>(_py, BuiltinExc::ValueError, "r must be non-negative");
        }
        let r_usize = r as usize;
        let done = n == 0 && r_usize > 0;
        let indices = if done || r_usize == 0 {
            Vec::new()
        } else {
            vec![0; r_usize]
        };
        let data = Box::new(CombinationsWithReplacementData {
            pool_bits,
            indices,
            n,
            r: r_usize,
            row_buf: Vec::with_capacity(r_usize),
            first: true,
            done,
            // Rule S creates the cache at the first step, so this allocates nothing.
            result_bits: bridge::result_cache_initial(
                _py,
                ResultCacheKind::CombinationsWithReplacement,
                0,
            ),
        });
        let data_ptr = Box::into_raw(data);
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            unsafe {
                dec_ref_bits(_py, (*data_ptr).pool_bits);
                drop(Box::from_raw(data_ptr));
            }
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            unsafe {
                dec_ref_bits(_py, (*data_ptr).pool_bits);
                drop(Box::from_raw(data_ptr));
            }
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe { combinations_with_replacement_set_data_ptr(inst_ptr, data_ptr) };
        inst_bits
    })
}

pub fn molt_itertools_combinations_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let data_ptr = unsafe { combinations_data_ptr(self_ptr) };
        if data_ptr.is_null() {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let data = unsafe { &mut *data_ptr };
        if data.done {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        if data.first {
            data.first = false;
        } else if data.r == 0 {
            data.done = true;
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        } else {
            let mut pivot = None;
            for idx in (0..data.r).rev() {
                if data.indices[idx] != idx + data.n - data.r {
                    pivot = Some(idx);
                    break;
                }
            }
            let Some(pivot_idx) = pivot else {
                data.done = true;
                return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
            };
            data.indices[pivot_idx] += 1;
            for idx in pivot_idx + 1..data.r {
                data.indices[idx] = data.indices[idx - 1] + 1;
            }
        }
        if data.r == 0 {
            data.done = true;
            let tuple_ptr = alloc_tuple(_py, &[]);
            if tuple_ptr.is_null() {
                return MoltObject::none().bits();
            }
            return MoltObject::from_ptr(tuple_ptr).bits();
        }
        let pool_ptr = obj_from_bits(data.pool_bits).as_ptr().unwrap();
        let pool = unsafe { seq_snapshot(_py, pool_ptr) };
        data.row_buf.clear();
        for &idx in data.indices.iter() {
            data.row_buf.push(pool[idx]);
        }
        unsafe {
            state_tuple_result(
                _py,
                ResultCacheKind::Combinations,
                &raw mut data.result_bits,
                &data.row_buf,
            )
        }
    })
}

pub fn molt_itertools_combinations_with_replacement_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let data_ptr = unsafe { combinations_with_replacement_data_ptr(self_ptr) };
        if data_ptr.is_null() {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let data = unsafe { &mut *data_ptr };
        if data.done {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        if data.first {
            data.first = false;
        } else if data.r == 0 {
            data.done = true;
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        } else {
            let mut pivot = None;
            for idx in (0..data.r).rev() {
                if data.indices[idx] != data.n - 1 {
                    pivot = Some(idx);
                    break;
                }
            }
            let Some(pivot_idx) = pivot else {
                data.done = true;
                return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
            };
            data.indices[pivot_idx] += 1;
            let fill = data.indices[pivot_idx];
            for idx in pivot_idx + 1..data.r {
                data.indices[idx] = fill;
            }
        }
        if data.r == 0 {
            data.done = true;
            let tuple_ptr = alloc_tuple(_py, &[]);
            if tuple_ptr.is_null() {
                return MoltObject::none().bits();
            }
            return MoltObject::from_ptr(tuple_ptr).bits();
        }
        let pool_ptr = obj_from_bits(data.pool_bits).as_ptr().unwrap();
        let pool = unsafe { seq_snapshot(_py, pool_ptr) };
        data.row_buf.clear();
        for &idx in data.indices.iter() {
            data.row_buf.push(pool[idx]);
        }
        unsafe {
            state_tuple_result(
                _py,
                ResultCacheKind::CombinationsWithReplacement,
                &raw mut data.result_bits,
                &data.row_buf,
            )
        }
    })
}

pub fn molt_itertools_groupby_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterable_bits: u64,
    key_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, groupby_class(_py)) {
            return MoltObject::none().bits();
        }
        let iter_bits = molt_iter(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterable_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            groupby_set_iter_bits(inst_ptr, iter_bits);
            groupby_set_keyfunc_bits(inst_ptr, key_bits);
            groupby_set_tgt_key_bits(inst_ptr, 0);
            groupby_set_curr_key_bits(inst_ptr, 0);
            groupby_set_curr_val_bits(inst_ptr, 0);
            groupby_set_state(inst_ptr, 0);
            groupby_set_active_grouper(inst_ptr, 0);
        }
        if key_bits != 0 && !obj_from_bits(key_bits).is_none() {
            inc_ref_bits(_py, key_bits);
        }
        inst_bits
    })
}

fn groupby_advance(_py: &PyToken, ptr: *mut u8, iterator: &OwnedRuntimeValue<'_>) -> bool {
    let keyfunc_bits = unsafe { groupby_keyfunc_bits(ptr) };
    let value = match iter_next_owned(_py, iterator) {
        Err(molt_runtime_core::ErrorIndicatorSet) => return false,
        Ok(Some(value)) => value,
        Ok(None) => {
            let old_key = unsafe { groupby_curr_key_bits(ptr) };
            let old_value = unsafe { groupby_curr_val_bits(ptr) };
            let state = unsafe { groupby_state(ptr) };
            unsafe {
                groupby_set_state(ptr, (state & !GROUPBY_HAS_CURRENT) | GROUPBY_EXHAUSTED);
                groupby_set_curr_key_bits(ptr, 0);
                groupby_set_curr_val_bits(ptr, 0);
            }
            drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, old_key) });
            drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, old_value) });
            return true;
        }
    };
    let key = if keyfunc_bits == 0 || obj_from_bits(keyfunc_bits).is_none() {
        OwnedRuntimeValue::retain(_py, value.bits())
    } else {
        let result = call_callable1(_py, keyfunc_bits, value.bits());
        unsafe { OwnedRuntimeValue::from_owned_bits(_py, result) }
    };
    if exception_pending(_py) {
        return false;
    }
    let old_key = unsafe { groupby_curr_key_bits(ptr) };
    let old_value = unsafe { groupby_curr_val_bits(ptr) };
    let state = unsafe { groupby_state(ptr) };
    unsafe {
        groupby_set_curr_key_bits(ptr, key.into_bits());
        groupby_set_curr_val_bits(ptr, value.into_bits());
        groupby_set_state(ptr, (state | GROUPBY_HAS_CURRENT) & !GROUPBY_EXHAUSTED);
    }
    drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, old_key) });
    drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, old_value) });
    true
}

pub fn molt_itertools_groupby_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        unsafe { groupby_set_active_grouper(self_ptr, 0) };
        let iterator = OwnedRuntimeValue::retain(_py, unsafe { groupby_iter_bits(self_ptr) });
        loop {
            let state = unsafe { groupby_state(self_ptr) };
            if state & GROUPBY_EXHAUSTED != 0 {
                return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
            }
            if state & GROUPBY_HAS_CURRENT != 0 {
                if state & GROUPBY_HAS_TARGET == 0 {
                    break;
                }
                let target =
                    OwnedRuntimeValue::retain(_py, unsafe { groupby_tgt_key_bits(self_ptr) });
                let current =
                    OwnedRuntimeValue::retain(_py, unsafe { groupby_curr_key_bits(self_ptr) });
                let result = bridge_molt_eq(_py, target.bits(), current.bits());
                let eq = unsafe { OwnedRuntimeValue::from_owned_bits(_py, result) };
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
                let same = is_truthy(_py, obj_from_bits(eq.bits()));
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
                // Comparison, truth conversion and operand finalizers can
                // consume the current pair. Only act on the surviving state.
                drop(eq);
                drop(current);
                drop(target);
                let state = unsafe { groupby_state(self_ptr) };
                if state & GROUPBY_EXHAUSTED != 0 {
                    return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
                }
                if state & GROUPBY_HAS_CURRENT == 0 {
                    continue;
                }
                if !same {
                    break;
                }
            }
            if !groupby_advance(_py, self_ptr, &iterator) {
                return MoltObject::none().bits();
            }
        }
        let key = OwnedRuntimeValue::retain(_py, unsafe { groupby_curr_key_bits(self_ptr) });
        let class_bits = groupby_iter_class(_py);
        if obj_from_bits(class_bits).as_ptr().is_none() {
            return MoltObject::none().bits();
        }
        let iter_bits = alloc_instance_for_class(_py, class_bits);
        let Some(iter_ptr) = obj_from_bits(iter_bits).as_ptr() else {
            return MoltObject::none().bits();
        };
        let iter = unsafe { OwnedRuntimeValue::from_owned_bits(_py, iter_bits) };
        inc_ref_bits(_py, self_bits);
        inc_ref_bits(_py, key.bits());
        unsafe {
            groupby_iter_set_parent_bits(iter_ptr, self_bits);
            groupby_iter_set_target_bits(iter_ptr, key.bits());
        }
        let pair_ptr = alloc_tuple(_py, &[key.bits(), iter.bits()]);
        if pair_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let displaced = unsafe { groupby_tgt_key_bits(self_ptr) };
        let state = unsafe { groupby_state(self_ptr) };
        unsafe {
            groupby_set_tgt_key_bits(self_ptr, key.into_bits());
            groupby_set_state(self_ptr, state | GROUPBY_HAS_TARGET);
            groupby_set_active_grouper(self_ptr, iter.bits());
        }
        drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, displaced) });
        MoltObject::from_ptr(pair_ptr).bits()
    })
}

pub fn molt_itertools_groupby_iter_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let parent_bits = unsafe { groupby_iter_parent_bits(self_ptr) };
        let Some(parent_ptr) = obj_from_bits(parent_bits).as_ptr() else {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        };
        if unsafe { groupby_active_grouper(parent_ptr) } != self_bits
            || unsafe { groupby_state(parent_ptr) } & GROUPBY_EXHAUSTED != 0
        {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let iterator = OwnedRuntimeValue::retain(_py, unsafe { groupby_iter_bits(parent_ptr) });
        if unsafe { groupby_state(parent_ptr) } & GROUPBY_HAS_CURRENT == 0
            && !groupby_advance(_py, parent_ptr, &iterator)
        {
            return MoltObject::none().bits();
        }
        let state = unsafe { groupby_state(parent_ptr) };
        if unsafe { groupby_active_grouper(parent_ptr) } != self_bits
            || state & GROUPBY_EXHAUSTED != 0
            || state & GROUPBY_HAS_CURRENT == 0
        {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let target = OwnedRuntimeValue::retain(_py, unsafe { groupby_iter_target_bits(self_ptr) });
        let current = OwnedRuntimeValue::retain(_py, unsafe { groupby_curr_key_bits(parent_ptr) });
        let result = bridge_molt_eq(_py, current.bits(), target.bits());
        let eq = unsafe { OwnedRuntimeValue::from_owned_bits(_py, result) };
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let same = is_truthy(_py, obj_from_bits(eq.bits()));
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        // No owned temporary may run a finalizer after this validation and
        // before transfer of the current value out of the parent.
        drop(eq);
        drop(current);
        drop(target);
        let state = unsafe { groupby_state(parent_ptr) };
        if !same
            || unsafe { groupby_active_grouper(parent_ptr) } != self_bits
            || state & GROUPBY_EXHAUSTED != 0
            || state & GROUPBY_HAS_CURRENT == 0
        {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let value = unsafe { groupby_curr_val_bits(parent_ptr) };
        let displaced_key = unsafe { groupby_curr_key_bits(parent_ptr) };
        let state = unsafe { groupby_state(parent_ptr) };
        unsafe {
            groupby_set_curr_val_bits(parent_ptr, 0);
            groupby_set_curr_key_bits(parent_ptr, 0);
            groupby_set_state(parent_ptr, state & !GROUPBY_HAS_CURRENT);
        }
        // Transfer the parent's value owner; do not prefetch the next item.
        drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, displaced_key) });
        value
    })
}

pub fn molt_itertools_starmap_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    func_bits: u64,
    iterable_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, starmap_class(_py)) {
            return MoltObject::none().bits();
        }
        let iter_bits = molt_iter(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterable_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            starmap_set_func_bits(inst_ptr, func_bits);
            starmap_set_iter_bits(inst_ptr, iter_bits);
        }
        if func_bits != 0 && !obj_from_bits(func_bits).is_none() {
            inc_ref_bits(_py, func_bits);
        }
        inst_bits
    })
}

pub fn molt_itertools_starmap_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let func_bits = unsafe { starmap_func_bits(self_ptr) };
        let iter_bits = unsafe { starmap_iter_bits(self_ptr) };
        let iterator = OwnedRuntimeValue::retain(_py, iter_bits);
        let args = match iter_next_owned(_py, &iterator) {
            Ok(Some(value)) => value,
            Ok(None) => return raise_exception::<u64>(_py, BuiltinExc::StopIteration, ""),
            Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
        };
        let builder_bits = bridge_callargs_new(_py, 0, 0);
        if obj_from_bits(builder_bits).is_none() {
            return MoltObject::none().bits();
        }
        let builder = unsafe { OwnedRuntimeValue::from_owned_bits(_py, builder_bits) };
        let result = bridge_callargs_expand_star(_py, builder.bits(), args.bits());
        let _expanded = unsafe { OwnedRuntimeValue::from_owned_bits(_py, result) };
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        // Call binding consumes the builder on every outcome.
        bridge_call_bind(_py, func_bits, builder.into_bits())
    })
}

pub fn molt_itertools_takewhile_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    predicate_bits: u64,
    iterable_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, takewhile_class(_py)) {
            return MoltObject::none().bits();
        }
        let iter_bits = molt_iter(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterable_bits);
        }
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe {
            takewhile_set_predicate_bits(inst_ptr, predicate_bits);
            takewhile_set_iter_bits(inst_ptr, iter_bits);
            takewhile_set_done(inst_ptr, 0);
        }
        if predicate_bits != 0 && !obj_from_bits(predicate_bits).is_none() {
            inc_ref_bits(_py, predicate_bits);
        }
        inst_bits
    })
}

pub fn molt_itertools_takewhile_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        if unsafe { takewhile_done(self_ptr) } != 0 {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let predicate =
            OwnedRuntimeValue::retain(_py, unsafe { takewhile_predicate_bits(self_ptr) });
        let iter_bits = unsafe { takewhile_iter_bits(self_ptr) };
        let iterator = OwnedRuntimeValue::retain(_py, iter_bits);
        let finish = || {
            let old_predicate = unsafe { takewhile_predicate_bits(self_ptr) };
            let old_iter = unsafe { takewhile_iter_bits(self_ptr) };
            unsafe {
                takewhile_set_done(self_ptr, 1);
                takewhile_set_predicate_bits(self_ptr, 0);
                takewhile_set_iter_bits(self_ptr, 0);
            }
            drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, old_predicate) });
            drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, old_iter) });
            raise_exception::<u64>(_py, BuiltinExc::StopIteration, "")
        };
        let value = match iter_next_owned(_py, &iterator) {
            Ok(Some(value)) => value,
            Ok(None) => return finish(),
            Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
        };
        let pred_bits = call_callable1(_py, predicate.bits(), value.bits());
        let pred = unsafe { OwnedRuntimeValue::from_owned_bits(_py, pred_bits) };
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let accepted = is_truthy(_py, obj_from_bits(pred.bits()));
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if !accepted {
            return finish();
        }
        value.into_bits()
    })
}

pub fn molt_itertools_zip_longest_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterables_bits: u64,
    fillvalue_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        if !bridge::validate_constructor_class(_py, class_bits, zip_longest_class(_py)) {
            return MoltObject::none().bits();
        }
        let Some(iterables_ptr) = obj_from_bits(iterables_bits).as_ptr() else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "zip_longest expects a tuple",
            );
        };
        if unsafe { object_type_id(iterables_ptr) } != TYPE_ID_TUPLE {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "zip_longest expects a tuple",
            );
        }
        let iterables = unsafe { seq_snapshot(_py, iterables_ptr) };
        let mut iter_bits_vec = Vec::with_capacity(iterables.len());
        for &iterable_bits in iterables.iter() {
            let iter_bits = molt_iter(_py, iterable_bits);
            if obj_from_bits(iter_bits).is_none() {
                for bits in iter_bits_vec.iter().copied() {
                    dec_ref_bits(_py, bits);
                }
                return raise_not_iterable(_py, iterable_bits);
            }
            iter_bits_vec.push(iter_bits);
        }
        // zip_longest_new: the result tuple exists from construction.
        let result_bits =
            bridge::result_cache_initial(_py, ResultCacheKind::ZipLongest, iter_bits_vec.len());
        if obj_from_bits(result_bits).is_none() {
            for bits in iter_bits_vec.iter().copied() {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        if fillvalue_bits != 0 && !obj_from_bits(fillvalue_bits).is_none() {
            inc_ref_bits(_py, fillvalue_bits);
        }
        let data = Box::new(ZipLongestData {
            active: iter_bits_vec.len(),
            iter_bits: iter_bits_vec,
            fillvalue_bits,
            result_bits,
        });
        let data_ptr = Box::into_raw(data);
        let Some(_class_ptr) = obj_from_bits(class_bits).as_ptr() else {
            unsafe {
                for bits in (*data_ptr).iter_bits.iter().copied() {
                    dec_ref_bits(_py, bits);
                }
                dec_ref_bits(_py, (*data_ptr).result_bits);
                if fillvalue_bits != 0 && !obj_from_bits(fillvalue_bits).is_none() {
                    dec_ref_bits(_py, fillvalue_bits);
                }
                drop(Box::from_raw(data_ptr));
            }
            return MoltObject::none().bits();
        };
        let inst_bits = alloc_instance_for_class(_py, class_bits);
        if obj_from_bits(inst_bits).is_none() {
            unsafe {
                for bits in (*data_ptr).iter_bits.iter().copied() {
                    dec_ref_bits(_py, bits);
                }
                dec_ref_bits(_py, (*data_ptr).result_bits);
                if fillvalue_bits != 0 && !obj_from_bits(fillvalue_bits).is_none() {
                    dec_ref_bits(_py, fillvalue_bits);
                }
                drop(Box::from_raw(data_ptr));
            }
            return MoltObject::none().bits();
        }
        let inst_ptr = obj_from_bits(inst_bits).as_ptr().unwrap();
        unsafe { zip_longest_set_data_ptr(inst_ptr, data_ptr) };
        inst_bits
    })
}

/// zip_longest_next_lock_held, Modules/itertoolsmodule.c:3958. Each item
/// replaces its slot before the next input advances, and an error or the
/// last active input's exhaustion stops zip_longest for good.
pub fn molt_itertools_zip_longest_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, _py, {
        let self_ptr = obj_from_bits(self_bits).as_ptr().unwrap();
        let data_ptr = unsafe { zip_longest_data_ptr(self_ptr) };
        if data_ptr.is_null()
            || unsafe { (*data_ptr).iter_bits.is_empty() || (*data_ptr).active == 0 }
        {
            return raise_exception::<u64>(_py, BuiltinExc::StopIteration, "");
        }
        let width = unsafe { (*data_ptr).iter_bits.len() };
        let result = unsafe {
            bridge::result_cache_step(
                _py,
                ResultCacheKind::ZipLongest,
                &raw mut (*data_ptr).result_bits,
                width,
            )
        };
        if obj_from_bits(result).is_none() {
            return MoltObject::none().bits();
        }
        let result = unsafe { OwnedRuntimeValue::from_owned_bits(_py, result) };
        let fill = OwnedRuntimeValue::retain(_py, unsafe { (*data_ptr).fillvalue_bits });
        for index in 0..width {
            let iter_bits = unsafe { (&(*data_ptr).iter_bits)[index] };
            let item = if iter_bits == 0 {
                OwnedRuntimeValue::retain(_py, fill.bits())
            } else {
                let iterator = OwnedRuntimeValue::retain(_py, iter_bits);
                let next = iter_next_owned(_py, &iterator);
                drop(iterator);
                match next {
                    Ok(Some(value)) => value,
                    stopped => {
                        let failed = stopped.is_err();
                        unsafe { (*data_ptr).active -= 1 };
                        if failed || unsafe { (*data_ptr).active } == 0 {
                            unsafe { (*data_ptr).active = 0 };
                            drop(result);
                            return if failed {
                                MoltObject::none().bits()
                            } else {
                                raise_exception::<u64>(_py, BuiltinExc::StopIteration, "")
                            };
                        }
                        let current = unsafe { (&(*data_ptr).iter_bits)[index] };
                        if current != 0 {
                            unsafe { (&mut (*data_ptr).iter_bits)[index] = 0 };
                            drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, current) });
                        }
                        OwnedRuntimeValue::retain(_py, fill.bits())
                    }
                }
            };
            let old =
                unsafe { bridge::result_cache_store(_py, result.bits(), index, item.into_bits()) };
            drop(unsafe { OwnedRuntimeValue::from_owned_bits(_py, old) });
        }
        result.into_bits()
    })
}

pub fn molt_itertools_tee_attached_body(
    _py: &molt_runtime_core::PyToken,
    iterable_bits: u64,
    n_bits: u64,
) -> u64 {
    with_attached_entry!(_py, py, {
        let n = index_i64_from_obj(py, n_bits, "n must be an integer");
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        let Ok(n) = isize::try_from(n) else {
            return raise_exception::<u64>(
                py,
                BuiltinExc::OverflowError,
                "Python int too large to convert to C ssize_t",
            );
        };
        if n < 0 {
            return raise_exception::<u64>(py, BuiltinExc::ValueError, "n must be >= 0");
        }
        let mut readers = molt_runtime_core::RuntimeValueCollection::new(py);
        if readers.try_reserve_exact(n as usize).is_err() {
            return raise_exception::<u64>(py, BuiltinExc::MemoryError, "");
        }
        if n != 0 {
            // CPython gets the iterable's iterator, then constructs a tee from
            // that iterator. Both __iter__ calls and their exceptions matter.
            let iterator_bits = molt_iter(py, iterable_bits);
            if obj_from_bits(iterator_bits).is_none() {
                return raise_not_iterable(py, iterable_bits);
            }
            let iterator = unsafe { OwnedRuntimeValue::from_owned_bits(py, iterator_bits) };
            if exception_pending(py) {
                return MoltObject::none().bits();
            }
            let class = tee_iter_class(py);
            if exception_pending(py) {
                return MoltObject::none().bits();
            }
            let first_bits = molt_itertools_tee_new_attached_body(py, class, iterator.bits());
            let first = unsafe { OwnedRuntimeValue::from_owned_bits(py, first_bits) };
            if exception_pending(py) {
                return MoltObject::none().bits();
            }
            readers.push(first);
            for _ in 1..n {
                let copied_bits =
                    molt_itertools_tee_copy_attached_body(py, readers.as_bits_slice()[0]);
                let copied = unsafe { OwnedRuntimeValue::from_owned_bits(py, copied_bits) };
                if exception_pending(py) {
                    return MoltObject::none().bits();
                }
                readers.push(copied);
            }
        }
        let tuple = alloc_tuple(py, readers.as_bits_slice());
        if tuple.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(tuple).bits()
        }
    })
}

pub fn molt_itertools_tee_new_attached_body(
    _py: &molt_runtime_core::PyToken,
    _cls_bits: u64,
    iterable_bits: u64,
) -> u64 {
    with_attached_entry!(_py, py, {
        let iterator_bits = molt_iter(py, iterable_bits);
        if obj_from_bits(iterator_bits).is_none() {
            return raise_not_iterable(py, iterable_bits);
        }
        let iterator = unsafe { OwnedRuntimeValue::from_owned_bits(py, iterator_bits) };
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        let class = tee_iter_class(py);
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        let iterator_ptr = obj_from_bits(iterator.bits())
            .as_ptr()
            .expect("iterator object");
        if unsafe { bridge::object_class_bits(iterator_ptr) } == class {
            // Flatten tee-of-tee by copying its current block and offset.
            return molt_itertools_tee_copy_attached_body(py, iterator.bits());
        }
        let Some(block) = tee_new_block(py, iterator.bits()) else {
            return MoltObject::none().bits();
        };
        tee_new_cursor(py, class, block.bits(), 0)
            .map(OwnedRuntimeValue::into_bits)
            .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub fn molt_itertools_tee_copy_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, py, {
        let ptr = obj_from_bits(self_bits).as_ptr().expect("tee reader");
        let cursor = unsafe { ptr.cast::<TeeCursor>().read() };
        let class = tee_iter_class(py);
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        tee_new_cursor(py, class, cursor.block_bits, cursor.index)
            .map(OwnedRuntimeValue::into_bits)
            .unwrap_or_else(|| MoltObject::none().bits())
    })
}

pub fn molt_itertools_tee_next_attached_body(
    _py: &molt_runtime_core::PyToken,
    self_bits: u64,
) -> u64 {
    with_attached_entry!(_py, py, {
        let self_ptr = obj_from_bits(self_bits)
            .as_ptr()
            .expect("tee reader")
            .cast::<TeeCursor>();
        // Reload after retiring a block: value finalizers can advance this
        // cursor. CPython publishes the new block before retirement and resets
        // the offset afterward. Preserve that observable callback ordering.
        // No Rust reference into either payload crosses a Python callback.
        loop {
            let cursor = unsafe { self_ptr.read() };
            let Some(block_ptr) = obj_from_bits(cursor.block_bits).as_ptr() else {
                return raise_exception::<u64>(py, BuiltinExc::StopIteration, "");
            };
            let block_ptr = block_ptr.cast::<TeeBlock>();
            if cursor.index as usize == TEE_BLOCK_CAPACITY {
                let mut next = unsafe { (*block_ptr).next_bits };
                if next == 0 {
                    let Some(block) = tee_new_block(py, unsafe { (*block_ptr).iterator_bits })
                    else {
                        return MoltObject::none().bits();
                    };
                    next = block.into_bits();
                    unsafe { (*block_ptr).next_bits = next };
                }
                let next = OwnedRuntimeValue::retain(py, next);
                unsafe { (*self_ptr).block_bits = next.into_bits() };
                drop(unsafe { OwnedRuntimeValue::from_owned_bits(py, cursor.block_bits) });
                unsafe { (*self_ptr).index = 0 };
                continue;
            }
            let index = cursor.index as usize;
            if index < unsafe { (*block_ptr).len as usize } {
                let value = unsafe { (*block_ptr).values[index] };
                unsafe { (*self_ptr).index += 1 };
                return OwnedRuntimeValue::retain(py, value).into_bits();
            }
            if unsafe { (*block_ptr).running } != TeePullState::Idle {
                return raise_exception::<u64>(
                    py,
                    BuiltinExc::RuntimeError,
                    "cannot re-enter the tee iterator",
                );
            }
            // The stack owners remain visible to GC while user __next__ runs.
            // A callback can delete peers or collect cycles without retiring
            // the block or the iterator currently in use.
            let _block = OwnedRuntimeValue::retain(py, cursor.block_bits);
            let iterator = OwnedRuntimeValue::retain(py, unsafe { (*block_ptr).iterator_bits });
            unsafe { (*block_ptr).running = TeePullState::Pulling };
            let step = iter_next_owned(py, &iterator);
            unsafe { (*block_ptr).running = TeePullState::Idle };
            let value = match step {
                Err(molt_runtime_core::ErrorIndicatorSet) => return MoltObject::none().bits(),
                Ok(None) => return raise_exception::<u64>(py, BuiltinExc::StopIteration, ""),
                Ok(Some(value)) => value,
            };
            let result = OwnedRuntimeValue::retain(py, value.bits());
            unsafe {
                (*block_ptr).values[index] = value.into_bits();
                (*block_ptr).len += 1;
                (*self_ptr).index += 1;
            }
            return result.into_bits();
        }
    })
}

// CPython 3.12 Modules/itertoolsmodule.c is the independent recipe/state
// authority. These are projections of our actual iterator state, not saved
// constructor arguments or a replay of already-consumed user iterables.
#[path = "itertools/reduction.rs"]
mod reduction;
pub use reduction::{itertools_reduce, itertools_setstate};

/// Enumerate the Python edges owned by a typed itertools payload without
/// consulting global class caches.
///
/// # Safety
///
/// `shape_id` must identify the itertools layout allocated at `ptr`. `ptr`
/// must be non-null, properly aligned, and live for the entire call while the
/// caller holds the GIL. `visit` must not mutate or release that allocation.
pub unsafe fn itertools_visit_owned_edges(shape_id: u16, ptr: *mut u8, mut visit: impl FnMut(u64)) {
    let shape = ObjectShapeId::from_u16(shape_id).expect("invalid itertools shape id");
    unsafe {
        match shape {
            ObjectShapeId::ItertoolsChain => {
                visit(chain_iterables_bits(ptr));
                visit(chain_current_bits(ptr));
            }
            ObjectShapeId::ItertoolsIslice => visit(islice_iter_bits(ptr)),
            ObjectShapeId::ItertoolsRepeat => visit(repeat_obj_bits(ptr)),
            ObjectShapeId::ItertoolsCount => {
                visit(count_current_bits(ptr));
                visit(count_step_bits(ptr));
            }
            ObjectShapeId::ItertoolsCycle => visit(cycle_saved_bits(ptr)),
            ObjectShapeId::ItertoolsAccumulate => {
                visit(accumulate_iter_bits(ptr));
                visit(accumulate_func_bits(ptr));
                visit(accumulate_total_bits(ptr));
                visit(accumulate_initial_bits(ptr));
            }
            ObjectShapeId::ItertoolsBatched => visit(batched_iter_bits(ptr)),
            ObjectShapeId::ItertoolsCombinations => {
                let data = combinations_data_ptr(ptr);
                if !data.is_null() {
                    visit((*data).pool_bits);
                    visit((*data).result_bits);
                }
            }
            ObjectShapeId::ItertoolsCombinationsWithReplacement => {
                let data = combinations_with_replacement_data_ptr(ptr);
                if !data.is_null() {
                    visit((*data).pool_bits);
                    visit((*data).result_bits);
                }
            }
            ObjectShapeId::ItertoolsCompress => {
                visit(compress_data_iter_bits(ptr));
                visit(compress_selectors_iter_bits(ptr));
            }
            ObjectShapeId::ItertoolsDropwhile => {
                visit(dropwhile_predicate_bits(ptr));
                visit(dropwhile_iter_bits(ptr));
            }
            ObjectShapeId::ItertoolsFilterfalse => {
                visit(filterfalse_predicate_bits(ptr));
                visit(filterfalse_iter_bits(ptr));
            }
            ObjectShapeId::ItertoolsPairwise => {
                visit(pairwise_iter_bits(ptr));
                visit(pairwise_prev_bits(ptr));
                visit(*pairwise_result_slot(ptr));
            }
            ObjectShapeId::ItertoolsGroupby => {
                visit(groupby_iter_bits(ptr));
                visit(groupby_keyfunc_bits(ptr));
                visit(groupby_tgt_key_bits(ptr));
                visit(groupby_curr_key_bits(ptr));
                visit(groupby_curr_val_bits(ptr));
            }
            ObjectShapeId::ItertoolsGroupbyIter => {
                visit(groupby_iter_parent_bits(ptr));
                visit(groupby_iter_target_bits(ptr));
            }
            ObjectShapeId::ItertoolsProduct => {
                let data = product_data_ptr(ptr);
                if !data.is_null() {
                    for &bits in &(*data).pools_bits {
                        visit(bits);
                    }
                    visit((*data).result_bits);
                }
            }
            ObjectShapeId::ItertoolsPermutations => {
                let data = permutations_data_ptr(ptr);
                if !data.is_null() {
                    visit((*data).pool_bits);
                    visit((*data).result_bits);
                }
            }
            ObjectShapeId::ItertoolsStarmap => {
                visit(starmap_func_bits(ptr));
                visit(starmap_iter_bits(ptr));
            }
            ObjectShapeId::ItertoolsTakewhile => {
                visit(takewhile_predicate_bits(ptr));
                visit(takewhile_iter_bits(ptr));
            }
            ObjectShapeId::ItertoolsTee => visit((*ptr.cast::<TeeCursor>()).block_bits),
            ObjectShapeId::ItertoolsTeeBlock => {
                let block = &*ptr.cast::<TeeBlock>();
                visit(block.iterator_bits);
                for &bits in &block.values[..block.len as usize] {
                    visit(bits);
                }
                visit(block.next_bits);
            }
            ObjectShapeId::ItertoolsZipLongest => {
                let data = zip_longest_data_ptr(ptr);
                if !data.is_null() {
                    for &bits in &(*data).iter_bits {
                        visit(bits);
                    }
                    visit((*data).result_bits);
                    visit((*data).fillvalue_bits);
                }
            }
            _ => unreachable!("non-itertools object shape"),
        }
    }
}

/// Publish an empty typed payload and move every mutable cycle edge to the
/// caller's pre-reserved detach transaction. No Python destructor runs here.
///
/// # Safety
///
/// `shape_id` must identify the itertools layout allocated at `ptr`. `ptr`
/// must be non-null, properly aligned, live, and exclusively owned by the
/// lifecycle transaction while the caller holds the GIL. `detach` must not
/// invalidate the allocation before this function returns.
pub unsafe fn itertools_detach_owned_edges(
    shape_id: u16,
    ptr: *mut u8,
    mut detach: impl FnMut(u64),
) {
    let shape = ObjectShapeId::from_u16(shape_id).expect("invalid itertools shape id");
    let none = MoltObject::none().bits();
    unsafe {
        match shape {
            ObjectShapeId::ItertoolsChain => {
                let detached = [chain_iterables_bits(ptr), chain_current_bits(ptr)];
                chain_set_iterables_bits(ptr, none);
                chain_set_current_bits(ptr, none);
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsIslice => {
                let detached = islice_iter_bits(ptr);
                islice_set_iter_bits(ptr, none);
                detach(detached);
            }
            ObjectShapeId::ItertoolsRepeat => {
                let detached = repeat_obj_bits(ptr);
                repeat_set_obj_bits(ptr, none);
                detach(detached);
            }
            ObjectShapeId::ItertoolsCount => {
                let detached = [count_current_bits(ptr), count_step_bits(ptr)];
                count_set_current_bits(ptr, none);
                count_set_step_bits(ptr, none);
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsCycle => {
                let detached = cycle_saved_bits(ptr);
                cycle_set_saved_bits(ptr, none);
                detach(detached);
            }
            ObjectShapeId::ItertoolsAccumulate => {
                let detached = [
                    accumulate_iter_bits(ptr),
                    accumulate_func_bits(ptr),
                    accumulate_total_bits(ptr),
                    accumulate_initial_bits(ptr),
                ];
                accumulate_set_iter_bits(ptr, none);
                accumulate_set_func_bits(ptr, none);
                accumulate_set_total_bits(ptr, none);
                accumulate_set_initial_bits(ptr, none);
                accumulate_set_phase(ptr, AccumulatePhase::AwaitingFirst);
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsBatched => {
                let detached = batched_iter_bits(ptr);
                batched_set_iter_bits(ptr, none);
                detach(detached);
            }
            ObjectShapeId::ItertoolsCombinations => {
                let data = combinations_data_ptr(ptr);
                if !data.is_null() {
                    // Dealloc order: pool, result.
                    detach(std::mem::replace(&mut (*data).pool_bits, none));
                    detach(std::mem::replace(&mut (*data).result_bits, none));
                }
            }
            ObjectShapeId::ItertoolsCombinationsWithReplacement => {
                let data = combinations_with_replacement_data_ptr(ptr);
                if !data.is_null() {
                    // Dealloc order: pool, result.
                    detach(std::mem::replace(&mut (*data).pool_bits, none));
                    detach(std::mem::replace(&mut (*data).result_bits, none));
                }
            }
            ObjectShapeId::ItertoolsCompress => {
                let detached = [
                    compress_data_iter_bits(ptr),
                    compress_selectors_iter_bits(ptr),
                ];
                compress_set_data_iter_bits(ptr, none);
                compress_set_selectors_iter_bits(ptr, none);
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsDropwhile => {
                let detached = [dropwhile_predicate_bits(ptr), dropwhile_iter_bits(ptr)];
                dropwhile_set_predicate_bits(ptr, none);
                dropwhile_set_iter_bits(ptr, none);
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsFilterfalse => {
                let detached = [filterfalse_predicate_bits(ptr), filterfalse_iter_bits(ptr)];
                filterfalse_set_predicate_bits(ptr, none);
                filterfalse_set_iter_bits(ptr, none);
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsPairwise => {
                // pairwise_dealloc order: it, old, result.
                let detached = [
                    pairwise_iter_bits(ptr),
                    pairwise_prev_bits(ptr),
                    *pairwise_result_slot(ptr),
                ];
                pairwise_set_iter_bits(ptr, none);
                pairwise_set_prev_bits(ptr, none);
                *pairwise_result_slot(ptr) = none;
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsGroupby => {
                let detached = [
                    groupby_iter_bits(ptr),
                    groupby_keyfunc_bits(ptr),
                    groupby_tgt_key_bits(ptr),
                    groupby_curr_key_bits(ptr),
                    groupby_curr_val_bits(ptr),
                ];
                groupby_set_iter_bits(ptr, none);
                groupby_set_keyfunc_bits(ptr, none);
                groupby_set_tgt_key_bits(ptr, none);
                groupby_set_curr_key_bits(ptr, none);
                groupby_set_curr_val_bits(ptr, none);
                groupby_set_state(ptr, GROUPBY_EXHAUSTED);
                groupby_set_active_grouper(ptr, 0);
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsGroupbyIter => {
                let detached = [groupby_iter_parent_bits(ptr), groupby_iter_target_bits(ptr)];
                groupby_iter_set_parent_bits(ptr, none);
                groupby_iter_set_target_bits(ptr, none);
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsProduct => {
                let data = product_data_ptr(ptr);
                if !data.is_null() {
                    // product_dealloc order: pools, result.
                    let detached = std::mem::take(&mut (*data).pools_bits);
                    detached.into_iter().for_each(&mut detach);
                    detach(std::mem::replace(&mut (*data).result_bits, none));
                }
            }
            ObjectShapeId::ItertoolsPermutations => {
                let data = permutations_data_ptr(ptr);
                if !data.is_null() {
                    // Dealloc order: pool, result.
                    detach(std::mem::replace(&mut (*data).pool_bits, none));
                    detach(std::mem::replace(&mut (*data).result_bits, none));
                }
            }
            ObjectShapeId::ItertoolsStarmap => {
                let detached = [starmap_func_bits(ptr), starmap_iter_bits(ptr)];
                starmap_set_func_bits(ptr, none);
                starmap_set_iter_bits(ptr, none);
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsTakewhile => {
                let detached = [takewhile_predicate_bits(ptr), takewhile_iter_bits(ptr)];
                takewhile_set_predicate_bits(ptr, none);
                takewhile_set_iter_bits(ptr, none);
                detached.into_iter().for_each(&mut detach);
            }
            ObjectShapeId::ItertoolsTee => {
                let cursor = &mut *ptr.cast::<TeeCursor>();
                let block = std::mem::replace(&mut cursor.block_bits, 0);
                cursor.index = 0;
                detach(block);
            }
            ObjectShapeId::ItertoolsTeeBlock => {
                let block = &mut *ptr.cast::<TeeBlock>();
                let iterator = std::mem::replace(&mut block.iterator_bits, 0);
                let next = std::mem::replace(&mut block.next_bits, 0);
                let len = std::mem::replace(&mut block.len, 0) as usize;
                block.running = TeePullState::Idle;
                detach(iterator);
                for bits in &mut block.values[..len] {
                    detach(std::mem::replace(bits, 0));
                }
                detach(next);
            }
            ObjectShapeId::ItertoolsZipLongest => {
                let data = zip_longest_data_ptr(ptr);
                if !data.is_null() {
                    // zip_longest_dealloc order: iterators, result, fillvalue.
                    let iters = std::mem::take(&mut (*data).iter_bits);
                    let result = std::mem::replace(&mut (*data).result_bits, none);
                    let fill = std::mem::replace(&mut (*data).fillvalue_bits, none);
                    iters.into_iter().for_each(&mut detach);
                    detach(result);
                    detach(fill);
                }
            }
            _ => unreachable!("non-itertools object shape"),
        }
    }
}

pub struct DetachedItertoolsResource {
    pointer: *mut (),
    drop_fn: unsafe fn(*mut ()),
}

unsafe fn drop_detached_box<T>(pointer: *mut ()) {
    if !pointer.is_null() {
        unsafe { drop(Box::from_raw(pointer.cast::<T>())) };
    }
}

/// Detach the non-Python resource owned by a typed itertools payload.
///
/// # Safety
///
/// `shape_id` must identify the itertools layout allocated at `ptr`. `ptr`
/// must be non-null, properly aligned, live, and exclusively owned by the
/// lifecycle transaction while the caller holds the GIL. All Python edges
/// must already be detached. The returned resource must be released exactly
/// once with [`itertools_release_typed_resources`].
pub unsafe fn itertools_detach_typed_resources(
    shape_id: u16,
    ptr: *mut u8,
) -> DetachedItertoolsResource {
    let shape = ObjectShapeId::from_u16(shape_id).expect("invalid itertools shape id");
    unsafe {
        match shape {
            ObjectShapeId::ItertoolsCombinations => DetachedItertoolsResource {
                pointer: {
                    let data = combinations_data_ptr(ptr);
                    combinations_set_data_ptr(ptr, std::ptr::null_mut());
                    data.cast::<()>()
                },
                drop_fn: drop_detached_box::<CombinationsData>,
            },
            ObjectShapeId::ItertoolsCombinationsWithReplacement => DetachedItertoolsResource {
                pointer: {
                    let data = combinations_with_replacement_data_ptr(ptr);
                    combinations_with_replacement_set_data_ptr(ptr, std::ptr::null_mut());
                    data.cast::<()>()
                },
                drop_fn: drop_detached_box::<CombinationsWithReplacementData>,
            },
            ObjectShapeId::ItertoolsProduct => DetachedItertoolsResource {
                pointer: {
                    let data = product_data_ptr(ptr);
                    product_set_data_ptr(ptr, std::ptr::null_mut());
                    data.cast::<()>()
                },
                drop_fn: drop_detached_box::<ProductData>,
            },
            ObjectShapeId::ItertoolsPermutations => DetachedItertoolsResource {
                pointer: {
                    let data = permutations_data_ptr(ptr);
                    permutations_set_data_ptr(ptr, std::ptr::null_mut());
                    data.cast::<()>()
                },
                drop_fn: drop_detached_box::<PermutationsData>,
            },
            ObjectShapeId::ItertoolsZipLongest => DetachedItertoolsResource {
                pointer: {
                    let data = zip_longest_data_ptr(ptr);
                    zip_longest_set_data_ptr(ptr, std::ptr::null_mut());
                    data.cast::<()>()
                },
                drop_fn: drop_detached_box::<ZipLongestData>,
            },
            _ => DetachedItertoolsResource {
                pointer: std::ptr::null_mut(),
                drop_fn: drop_detached_box::<()>,
            },
        }
    }
}

pub fn itertools_release_typed_resources(resource: DetachedItertoolsResource) {
    unsafe { (resource.drop_fn)(resource.pointer) };
}

pub fn molt_itertools_batched_new_312_attached_body(
    _py: &molt_runtime_core::PyToken,
    class_bits: u64,
    iterable: u64,
    n: u64,
) -> u64 {
    molt_itertools_batched_new_attached_body(
        _py,
        class_bits,
        iterable,
        n,
        MoltObject::from_bool(false).bits(),
    )
}

include!("attached_exports_generated/itertools.rs");

#[cfg(test)]
mod tests {
    use super::{islice_advance_idx, islice_advance_next_idx};

    #[test]
    fn islice_idx_increment_saturates_at_i64_max() {
        assert_eq!(islice_advance_idx(i64::MAX - 1), i64::MAX);
        assert_eq!(islice_advance_idx(i64::MAX), i64::MAX);
    }

    #[test]
    fn islice_next_increment_saturates_instead_of_wrapping_negative() {
        let near_max = i64::MAX - 1;
        let step = 4;
        let wrapped = near_max.wrapping_add(step);
        assert!(
            wrapped < 0,
            "control check: wrapping add should go negative"
        );
        assert_eq!(islice_advance_next_idx(near_max, step), i64::MAX);
    }

    #[test]
    fn islice_next_increment_is_monotonic_near_upper_bound() {
        let mut next_idx = i64::MAX - 3;
        for _ in 0..8 {
            let previous = next_idx;
            next_idx = islice_advance_next_idx(next_idx, 2);
            assert!(
                next_idx >= previous,
                "next index must not decrease near i64::MAX"
            );
        }
        assert_eq!(next_idx, i64::MAX);
    }
}
