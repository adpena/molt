#[cfg(test)]
pub(crate) use specialized_list::molt_list_int_getitem_raw_checked_attached_body;
// Re-export iter impl functions for backward compatibility with crate::object::ops::* paths
use crate::BuiltinExc;
use crate::object::{ClassEdgeOwnership, object_replace_class_edge};
use crate::runtime_flags::{self, RuntimeFlag};

#[cfg(test)]
mod profile_epoch_tests;
#[cfg(test)]
mod sequence_protocol_tests;
#[cfg(test)]
mod unpack_transaction_tests;

pub(crate) use crate::object::ops_iter::{
    enumerate_new_impl, filter_new_impl, map_new_impl, reversed_new_impl, zip_new_impl,
};

// Re-export compare functions for backward compatibility with crate::object::ops::* paths
pub(crate) use crate::object::ops_compare::{CompareOutcome, compare_objects};

// Re-export format functions for backward compatibility with crate::object::ops::* paths
pub(crate) use crate::object::ops_format::{
    FormatSpec, decode_value_list, format_obj, format_obj_str, format_with_spec, parse_format_spec,
    string_obj_to_owned,
};

// Re-export hash functions for backward compatibility with crate::object::ops::* paths
pub(crate) use crate::object::ops_hash::{
    HashContext, HashSecret, ensure_hashable, fatal_hash_seed, hash_bits, hash_bits_signed,
    hash_int, hash_slice_bits, hash_string_bytes,
};

// Re-export encoding functions for backward compatibility with crate::object::ops::* paths
pub(crate) use crate::object::ops_encoding::{
    DecodeTextError, EncodeError, decode_bytes_text, encode_string_with_errors, encoding_kind_name,
    is_surrogate, normalize_encoding, unicode_escape,
};

mod ascii_bytes;
mod dict_set_tables;
mod equality;
mod fast_compare;
mod specialized_list;
mod subscript;

#[cfg(target_os = "windows")]
pub use super::ops_sys::molt_set_argv_utf16;
pub(crate) use super::ops_sys::parse_codec_arg;
pub(crate) use ascii_bytes::{
    bytes_ascii_capitalize, bytes_ascii_lower, bytes_ascii_swapcase, bytes_ascii_title,
    bytes_ascii_upper, simd_has_any_ascii_lower, simd_has_any_ascii_upper, simd_is_all_ascii_alnum,
    simd_is_all_ascii_alpha, simd_is_all_ascii_digit, simd_is_all_ascii_printable,
    simd_is_all_ascii_text_whitespace, simd_is_all_ascii_whitespace,
};
#[cfg(test)]
pub(crate) use dict_set_tables::names_with_separate_slots;
pub(crate) use dict_set_tables::{
    DICT_STRING_BINDING_LIMIT, DetachedDictReferences, DictAllocationFailure, ExactStringLookup,
    checked_set_table_capacity, dict_bind_string_entries, dict_clear_deferred, dict_clear_in_place,
    dict_clear_in_place_shutdown, dict_clear_method, dict_clone_into_empty, dict_copy_method,
    dict_del_deferred, dict_del_if_value_deferred, dict_del_in_place, dict_del_with_hash_deferred,
    dict_detach_contents, dict_exact_string_lookup, dict_fill_fresh_string_keys, dict_find_entry,
    dict_find_entry_kv_with_hash, dict_find_entry_with_hash, dict_fromkeys_method,
    dict_get_i64_in_place, dict_get_in_place, dict_get_method, dict_get_str_borrowed,
    dict_get_str_bytes_borrowed, dict_get_with_hash_in_place, dict_inc_with_hash_in_place,
    dict_increment_exact_statement, dict_items_method, dict_key_hash, dict_keys_method,
    dict_layout_epoch, dict_literal_capacity, dict_physical_string_row, dict_popitem_method,
    dict_presize_capacity, dict_publish_staged, dict_remove_dead_weakref,
    dict_remove_identity_with_hash_deferred, dict_remove_last, dict_replace_if_same,
    dict_replace_row, dict_require_writable, dict_reserve_merge, dict_set_deferred,
    dict_set_in_place, dict_set_in_place_with_allocation, dict_set_inline_int_in_place,
    dict_set_with_hash_deferred, dict_set_with_hash_in_place, dict_setdefault_in_place,
    dict_setdefault_method, dict_setdefault_with_hash_in_place, dict_update_method,
    dict_update_set_via_store, dict_usable_capacity, dict_values_method, exact_string_bytes,
    populate_dict_fromkeys, set_add_in_place, set_add_with_hash_in_place, set_clear_in_place,
    set_copy_into_empty, set_del_in_place, set_del_with_hash_in_place, set_find_entry,
    set_find_entry_in_place_with_hash, set_pin_next, set_pop_owned, set_publish_staged,
};
pub(super) use dict_set_tables::{concat_bytes_like, fill_repeated_bytes, simd_bytes_eq};
pub(super) use equality::{
    call_binary_dunder, call_inplace_dunder, call_numeric_dunder, call_numeric_dunder_sides,
    call_sequence_dunder, eq_bool_from_bits,
};
pub(crate) use subscript::{index_impl, value_supports_mp_subscript};
pub(crate) use subscript::{
    molt_contains_builtin, molt_contains_builtin_attached_body, molt_delitem_builtin_attached_body,
    molt_delitem_builtin_method, molt_getitem_builtin, molt_getitem_builtin_attached_body,
    molt_sequence_item_builtin, molt_setitem_builtin_attached_body, molt_setitem_builtin_method,
};
pub use {
    super::ops_sys::molt_chr, super::ops_sys::molt_ellipsis, super::ops_sys::molt_gc_callbacks,
    super::ops_sys::molt_gc_collect, super::ops_sys::molt_gc_disable,
    super::ops_sys::molt_gc_enable, super::ops_sys::molt_gc_freeze,
    super::ops_sys::molt_gc_garbage, super::ops_sys::molt_gc_get_count,
    super::ops_sys::molt_gc_get_debug, super::ops_sys::molt_gc_get_freeze_count,
    super::ops_sys::molt_gc_get_objects, super::ops_sys::molt_gc_get_referents,
    super::ops_sys::molt_gc_get_referrers, super::ops_sys::molt_gc_get_stats,
    super::ops_sys::molt_gc_get_threshold, super::ops_sys::molt_gc_is_finalized,
    super::ops_sys::molt_gc_is_tracked, super::ops_sys::molt_gc_isenabled,
    super::ops_sys::molt_gc_set_debug, super::ops_sys::molt_gc_set_threshold,
    super::ops_sys::molt_gc_unfreeze, super::ops_sys::molt_getargv,
    super::ops_sys::molt_getrecursionlimit, super::ops_sys::molt_hash_builtin,
    super::ops_sys::molt_id, super::ops_sys::molt_int_from_bytes,
    super::ops_sys::molt_int_to_bytes, super::ops_sys::molt_len, super::ops_sys::molt_len_dict,
    super::ops_sys::molt_len_list, super::ops_sys::molt_len_set, super::ops_sys::molt_len_str,
    super::ops_sys::molt_len_tuple, super::ops_sys::molt_missing,
    super::ops_sys::molt_not_implemented, super::ops_sys::molt_object_hash,
    super::ops_sys::molt_ord, super::ops_sys::molt_pending,
    super::ops_sys::molt_raise_recursion_error, super::ops_sys::molt_set_argv,
    super::ops_sys::molt_setrecursionlimit, super::ops_sys::molt_sys_abiflags,
    super::ops_sys::molt_sys_api_version, super::ops_sys::molt_sys_executable,
    super::ops_sys::molt_sys_flags_payload, super::ops_sys::molt_sys_hexversion,
    super::ops_sys::molt_sys_implementation, super::ops_sys::molt_sys_set_version_info,
    super::ops_sys::molt_sys_version, super::ops_sys::molt_sys_version_info,
    super::ops_sys::molt_time_altzone, super::ops_sys::molt_time_asctime,
    super::ops_sys::molt_time_daylight, super::ops_sys::molt_time_get_clock_info,
    super::ops_sys::molt_time_gmtime, super::ops_sys::molt_time_localtime,
    super::ops_sys::molt_time_mktime, super::ops_sys::molt_time_monotonic,
    super::ops_sys::molt_time_monotonic_ns, super::ops_sys::molt_time_perf_counter,
    super::ops_sys::molt_time_perf_counter_ns, super::ops_sys::molt_time_process_time,
    super::ops_sys::molt_time_process_time_ns, super::ops_sys::molt_time_sleep,
    super::ops_sys::molt_time_strftime, super::ops_sys::molt_time_time,
    super::ops_sys::molt_time_time_ns, super::ops_sys::molt_time_timegm,
    super::ops_sys::molt_time_timezone, super::ops_sys::molt_time_tzname,
    super::ops_sys::molt_traceback_exception_chain_payload,
    super::ops_sys::molt_traceback_extract_tb, super::ops_sys::molt_traceback_format_exc,
    super::ops_sys::molt_traceback_format_exception,
    super::ops_sys::molt_traceback_format_exception_only,
    super::ops_sys::molt_traceback_format_stack, super::ops_sys::molt_traceback_format_tb,
    super::ops_sys::molt_traceback_payload,
};
pub(crate) use {
    super::ops_sys::molt_hash_builtin_attached_body, super::ops_sys::molt_id_attached_body,
    super::ops_sys::molt_len_attached_body, super::ops_sys::molt_not_implemented_attached_body,
    super::ops_sys::molt_sys_abiflags_attached_body,
    super::ops_sys::molt_sys_api_version_attached_body,
    super::ops_sys::molt_sys_hexversion_attached_body,
    super::ops_sys::molt_sys_version_attached_body,
};

#[cfg(any(test, feature = "stdlib_path"))]
pub(crate) use super::ops_sys::molt_object_hash_attached_body;
pub use {
    dict_set_tables::molt_string_split_sep_dict_inc, dict_set_tables::molt_string_split_ws_dict_inc,
};
pub use {fast_compare::molt_compare_int_fast, fast_compare::molt_string_eq_fast};
pub use {
    specialized_list::molt_list_bool_getitem, specialized_list::molt_list_bool_setitem,
    specialized_list::molt_list_fill_new, specialized_list::molt_list_getitem_int_fast,
    specialized_list::molt_list_getitem_raw_idx, specialized_list::molt_list_getitem_unchecked,
    specialized_list::molt_list_int_data, specialized_list::molt_list_int_getitem,
    specialized_list::molt_list_int_getitem_raw,
    specialized_list::molt_list_int_getitem_raw_checked,
    specialized_list::molt_list_int_getitem_truthy, specialized_list::molt_list_int_len,
    specialized_list::molt_list_int_len_raw, specialized_list::molt_list_int_new,
    specialized_list::molt_list_int_setitem,
};
pub(crate) use {
    specialized_list::molt_list_bool_setitem_attached_body,
    specialized_list::molt_list_int_setitem_attached_body,
};
pub use {
    subscript::molt_contains, subscript::molt_del_index, subscript::molt_delitem_method,
    subscript::molt_getitem_method, subscript::molt_getitem_unchecked, subscript::molt_index,
    subscript::molt_list_contains, subscript::molt_ord_at, subscript::molt_setitem_method,
    subscript::molt_store_index, subscript::molt_str_contains,
};
pub(crate) use {
    subscript::molt_contains_attached_body, subscript::molt_del_index_attached_body,
    subscript::molt_delitem_method_attached_body, subscript::molt_getitem_method_attached_body,
    subscript::molt_index_attached_body, subscript::molt_setitem_method_attached_body,
    subscript::molt_store_index_attached_body,
};

use crate::object::layout::{range_start_bits, range_step_bits, range_stop_bits};
use crate::object::ops_bytes::{
    BytesCtorKind, bytes_ascii_space, bytes_item_to_u8, collect_bytearray_assign_bytes,
};
use crate::*;
use memchr::memmem;
use molt_obj_model::MoltObject;
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{Signed, Zero};
use std::borrow::Cow;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::sync::{Mutex, OnceLock};

use super::ops_string::utf8_char_to_byte_index_cached;
use super::ops_sys::runtime_target_minor;
use crate::runtime_profile_schema_generated::{
    PROFILE_EPOCH_KIND, PROFILE_EPOCH_SCHEMA_VERSION, RuntimeProfileMetricSemantic,
    RuntimeProfileSnapshot, runtime_profile_epoch_memory_payload, runtime_profile_memory_payload,
    runtime_profile_metric_semantic,
};

#[inline]
/// Borrow the current interpreter's pinned Unicode facts once per operation.
pub(crate) fn unicode_data(py: &PyToken<'_>) -> &'static molt_obj_model::unicode::UnicodeData {
    molt_obj_model::unicode::UnicodeData::for_version(super::ops_sys::runtime_target_version(py))
        .expect("unsupported target Python Unicode facts")
}

pub(crate) fn unicode_data_for_bytes(
    py: &PyToken<'_>,
    bytes: &[u8],
) -> &'static molt_obj_model::unicode::UnicodeData {
    if bytes.is_ascii() {
        molt_obj_model::unicode::UnicodeData::ascii()
    } else {
        unicode_data(py)
    }
}

pub(crate) fn slice_bounds_from_args(
    _py: &PyToken<'_>,
    start_bits: u64,
    end_bits: u64,
    has_start: bool,
    has_end: bool,
    len: i64,
) -> (i64, i64, i64) {
    let msg = || crate::object::ops_sys::EvalSliceIndexError(_py);
    let start_obj = if has_start {
        Some(obj_from_bits(start_bits))
    } else {
        None
    };
    let end_obj = if has_end {
        Some(obj_from_bits(end_bits))
    } else {
        None
    };
    let mut start = if let Some(obj) = start_obj {
        if obj.is_none() {
            0
        } else {
            index_i64_from_obj(_py, start_bits, msg())
        }
    } else {
        0
    };
    let mut end = if let Some(obj) = end_obj {
        if obj.is_none() {
            len
        } else {
            index_i64_from_obj(_py, end_bits, msg())
        }
    } else {
        len
    };
    if start < 0 {
        start += len;
    }
    if end < 0 {
        end += len;
    }
    let start_raw = start;
    if start < 0 {
        start = 0;
    }
    if end < 0 {
        end = 0;
    }
    if start > len {
        start = len;
    }
    if end > len {
        end = len;
    }
    (start, end, start_raw)
}

pub(crate) fn slice_match(
    slice: &[u8],
    needle: &[u8],
    start_raw: i64,
    total: i64,
    suffix: bool,
) -> bool {
    if needle.is_empty() {
        return start_raw <= total;
    }
    if suffix {
        slice.ends_with(needle)
    } else {
        slice.starts_with(needle)
    }
}

pub(super) fn range_components_bigint(ptr: *mut u8) -> Option<(BigInt, BigInt, BigInt)> {
    unsafe {
        let start_obj = obj_from_bits(range_start_bits(ptr));
        let stop_obj = obj_from_bits(range_stop_bits(ptr));
        let step_obj = obj_from_bits(range_step_bits(ptr));
        let start = to_bigint(start_obj)?;
        let stop = to_bigint(stop_obj)?;
        let step = to_bigint(step_obj)?;
        Some((start, stop, step))
    }
}

pub(super) fn range_components_i64(ptr: *mut u8) -> Option<(i64, i64, i64)> {
    unsafe {
        let start = to_i64(obj_from_bits(range_start_bits(ptr)))?;
        let stop = to_i64(obj_from_bits(range_stop_bits(ptr)))?;
        let step = to_i64(obj_from_bits(range_step_bits(ptr)))?;
        if step == 0 {
            return None;
        }
        Some((start, stop, step))
    }
}

pub(super) fn range_len_i128(start: i64, stop: i64, step: i64) -> i128 {
    if step == 0 {
        return 0;
    }
    let start_i = start as i128;
    let stop_i = stop as i128;
    let step_i = step as i128;
    if step_i > 0 {
        if start_i >= stop_i {
            return 0;
        }
        let span = stop_i - start_i - 1;
        return 1 + span / step_i;
    }
    if start_i <= stop_i {
        return 0;
    }
    let step_abs = -step_i;
    let span = start_i - stop_i - 1;
    1 + span / step_abs
}

pub(super) fn range_value_at_index_i64(start: i64, stop: i64, step: i64, idx: i128) -> Option<i64> {
    if idx < 0 {
        return None;
    }
    let step_i = step as i128;
    let val = (start as i128).checked_add(step_i.checked_mul(idx)?)?;
    if step_i > 0 {
        if val >= stop as i128 {
            return None;
        }
    } else if step_i < 0 {
        if val <= stop as i128 {
            return None;
        }
    } else {
        return None;
    }
    i64::try_from(val).ok()
}

pub(super) fn range_index_for_candidate(
    start: &BigInt,
    stop: &BigInt,
    step: &BigInt,
    val: &BigInt,
) -> Option<BigInt> {
    if step.is_zero() {
        return None;
    }
    let in_range = if step.is_positive() {
        val >= start && val < stop
    } else {
        val <= start && val > stop
    };
    if !in_range {
        return None;
    }
    let offset = val - start;
    let step_abs = if step.is_negative() {
        -step
    } else {
        step.clone()
    };
    if !offset.mod_floor(&step_abs).is_zero() {
        return None;
    }
    Some(offset / step)
}

pub(super) fn range_lookup_candidate(_py: &PyToken<'_>, val_bits: u64) -> Option<BigInt> {
    let val = obj_from_bits(val_bits);
    // Range lookup shortcuts must not suppress a subtype's rich equality.
    if val
        .as_ptr()
        .is_some_and(|ptr| unsafe { !crate::object::iterable::builtin_receiver(_py, ptr) })
    {
        return None;
    }
    if let Some(f) = as_float_extended(val) {
        if !f.is_finite() || f.fract() != 0.0 {
            return None;
        }
        return Some(bigint_from_f64_trunc(f));
    }
    let type_err = format!(
        "'{}' object cannot be interpreted as an integer",
        type_name(_py, val)
    );
    let candidate = index_bigint_from_obj(_py, val_bits, &type_err);
    if candidate.is_none() && exception_pending(_py) {
        molt_exception_clear_attached_body(_py);
    }
    candidate
}

#[inline]
fn debug_index_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_INDEX)
}

#[inline]
fn debug_index_list_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_INDEX_LIST)
}

#[inline]
fn debug_store_index_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_STORE_INDEX)
}

#[inline]
fn debug_subscript_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_SUBSCRIPT)
}

pub(super) fn range_len_bigint(start: &BigInt, stop: &BigInt, step: &BigInt) -> BigInt {
    if step.is_zero() {
        return BigInt::from(0);
    }
    if step.is_positive() {
        if start >= stop {
            return BigInt::from(0);
        }
        let span = stop - start - 1;
        return BigInt::from(1) + span / step;
    }
    if start <= stop {
        return BigInt::from(0);
    }
    let step_abs = -step;
    let span = start - stop - 1;
    BigInt::from(1) + span / step_abs
}

pub(super) fn alloc_range_from_bigints(
    _py: &PyToken<'_>,
    start: BigInt,
    stop: BigInt,
    step: BigInt,
) -> u64 {
    use molt_runtime_core::OwnedRuntimeValue;
    // SAFETY: each conversion returns a fresh owned value (or the immediate
    // failure sentinel), transferred exactly once into its runtime owner.
    let start = unsafe {
        OwnedRuntimeValue::from_owned_bits(_py.core_token(), int_bits_from_bigint(_py, start))
    };
    if obj_from_bits(start.bits()).is_none() {
        return MoltObject::none().bits();
    }
    let stop = unsafe {
        OwnedRuntimeValue::from_owned_bits(_py.core_token(), int_bits_from_bigint(_py, stop))
    };
    if obj_from_bits(stop.bits()).is_none() {
        return MoltObject::none().bits();
    }
    let step = unsafe {
        OwnedRuntimeValue::from_owned_bits(_py.core_token(), int_bits_from_bigint(_py, step))
    };
    if obj_from_bits(step.bits()).is_none() {
        return MoltObject::none().bits();
    }
    let ptr = alloc_range(_py, start.bits(), stop.bits(), step.bits());
    if ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

// ---------------------------------------------------------------------------
// Heap-allocated NaN floats
// ---------------------------------------------------------------------------
//
// All non-NaN floats are stored inline in the NaN-box (zero overhead).
// NaN floats are heap-allocated as TYPE_ID_FLOAT pointer-tagged objects so
// that each `float('nan')` call produces a unique pointer address, making
// bit-equality correct for identity checks (`nan is nan` → True,
// `float('nan') is float('nan')` → False).
//
/// Allocate a heap float and return its NaN-boxed bits (pointer-tagged).
///
/// # Safety
/// Caller must hold the GIL.
pub(crate) fn molt_alloc_heap_float_attached_body(_py: &crate::PyToken<'_>, value: f64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { alloc_heap_float(_py, value) })
}

/// Internal helper: allocate a heap float, returning NaN-boxed pointer bits.
pub(crate) fn alloc_heap_float(_py: &PyToken<'_>, value: f64) -> u64 {
    let header_size = std::mem::size_of::<MoltHeader>();
    let total = header_size + std::mem::size_of::<f64>();
    let ptr = alloc_object(_py, total, TYPE_ID_FLOAT);
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    unsafe {
        *(ptr as *mut f64) = value;
    }
    MoltObject::from_ptr(ptr).bits()
}

/// Extract the f64 value from a heap float pointer (TYPE_ID_FLOAT).
///
/// # Safety
/// `ptr` must be a valid pointer to the payload of a TYPE_ID_FLOAT object.
#[inline(always)]
pub(crate) unsafe fn heap_float_value(ptr: *mut u8) -> f64 {
    unsafe { *(ptr as *const f64) }
}

/// The boxed word for a float, keeping its bits (runtime spec 2.1.1, HF-833):
/// `float_inline_word`, else a heap float for a NaN whose tag field is set.
#[inline(always)]
pub(crate) fn float_result_bits(_py: &PyToken<'_>, value: f64) -> u64 {
    match molt_codegen_abi::float_inline_word(value) {
        Some(word) => word,
        None => heap_nan_float_bits(_py, value),
    }
}

/// The heap float for a NaN with a set tag field. Cold and out of line, so
/// inlining the allocator does not make every float result save callee-saved
/// registers on its hot path (measured: +0.27% instructions on LLVM
/// mandelbrot, d8/d9 saved in each float slot).
#[cold]
#[inline(never)]
fn heap_nan_float_bits(_py: &PyToken<'_>, value: f64) -> u64 {
    alloc_heap_float(_py, value)
}

/// Float storage recognition, including inherited tagged scalar payloads.
/// This is not exact-builtin identity or permission to skip subtype protocols.
#[inline(always)]
pub(crate) fn is_float_extended(obj: MoltObject) -> bool {
    as_float_extended(obj).is_some()
}

/// Read a float carrier or one sealed Float intrinsic word. Only native float
/// carriers may occur inside that word; do not recursively unwrap arbitrary
/// objects. In particular, an Int intrinsic or ordinary word zero is not float
/// storage even when its bits happen to look like a float.
#[inline(always)]
pub(crate) fn as_float_extended(obj: MoltObject) -> Option<f64> {
    if let Some(value) = obj.as_float() {
        return Some(value);
    }
    let value =
        super::class_layout::scalar_value_bits(obj, super::class_layout::ScalarValueKind::Float)
            .map(obj_from_bits)
            .unwrap_or(obj);
    if let Some(value) = value.as_float() {
        return Some(value);
    }
    let ptr = value.as_ptr()?;
    (unsafe { object_type_id(ptr) } == TYPE_ID_FLOAT).then(|| unsafe { heap_float_value(ptr) })
}

// --- NaN-boxed ops ---

pub(crate) fn runtime_profile_payload(
    _py: &PyToken<'_>,
    emit_leak_warning: bool,
) -> serde_json::Value {
    let call_dispatch = CALL_DISPATCH_COUNT.load(AtomicOrdering::Relaxed);
    let cache_hit = STRING_COUNT_CACHE_HIT_COUNT.load(AtomicOrdering::Relaxed);
    let cache_miss = STRING_COUNT_CACHE_MISS_COUNT.load(AtomicOrdering::Relaxed);
    let struct_stores = STRUCT_FIELD_STORE_COUNT.load(AtomicOrdering::Relaxed);
    let attr_lookups = ATTR_LOOKUP_COUNT.load(AtomicOrdering::Relaxed);
    let handle_resolves = HANDLE_RESOLVE_COUNT.load(AtomicOrdering::Relaxed);
    let layout_guard = LAYOUT_GUARD_COUNT.load(AtomicOrdering::Relaxed);
    let layout_guard_fail = LAYOUT_GUARD_FAIL.load(AtomicOrdering::Relaxed);
    let allocs = ALLOC_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_objects = ALLOC_OBJECT_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_exceptions = ALLOC_EXCEPTION_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_dicts = ALLOC_DICT_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_tuples = ALLOC_TUPLE_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_strings = ALLOC_STRING_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_callargs = ALLOC_CALLARGS_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_bytes_callargs = ALLOC_BYTES_CALLARGS.load(AtomicOrdering::Relaxed);
    let tb_builds = TRACEBACK_BUILD_COUNT.load(AtomicOrdering::Relaxed);
    let tb_frames = TRACEBACK_BUILD_FRAMES.load(AtomicOrdering::Relaxed);
    let async_polls = ASYNC_POLL_COUNT.load(AtomicOrdering::Relaxed);
    let async_pending = ASYNC_PENDING_COUNT.load(AtomicOrdering::Relaxed);
    let async_wakeups = ASYNC_WAKEUP_COUNT.load(AtomicOrdering::Relaxed);
    let async_sleep_reg = ASYNC_SLEEP_REGISTER_COUNT.load(AtomicOrdering::Relaxed);
    let call_bind_ic_hit = CALL_BIND_IC_HIT_COUNT.load(AtomicOrdering::Relaxed);
    let call_bind_ic_miss = CALL_BIND_IC_MISS_COUNT.load(AtomicOrdering::Relaxed);
    let call_indirect_noncallable_deopt =
        CALL_INDIRECT_NONCALLABLE_DEOPT_COUNT.load(AtomicOrdering::Relaxed);
    let invoke_ffi_bridge_capability_denied =
        INVOKE_FFI_BRIDGE_CAPABILITY_DENIED_COUNT.load(AtomicOrdering::Relaxed);
    let guard_dict_shape_layout_mismatch_deopt =
        GUARD_DICT_SHAPE_LAYOUT_MISMATCH_DEOPT_COUNT.load(AtomicOrdering::Relaxed);
    let guard_dict_shape_layout_fail_null_obj =
        GUARD_DICT_SHAPE_LAYOUT_FAIL_NULL_OBJ_COUNT.load(AtomicOrdering::Relaxed);
    let guard_dict_shape_layout_fail_non_object =
        GUARD_DICT_SHAPE_LAYOUT_FAIL_NON_OBJECT_COUNT.load(AtomicOrdering::Relaxed);
    let guard_dict_shape_layout_fail_class_mismatch =
        GUARD_DICT_SHAPE_LAYOUT_FAIL_CLASS_MISMATCH_COUNT.load(AtomicOrdering::Relaxed);
    let guard_dict_shape_layout_fail_non_type_class =
        GUARD_DICT_SHAPE_LAYOUT_FAIL_NON_TYPE_CLASS_COUNT.load(AtomicOrdering::Relaxed);
    let guard_dict_shape_layout_fail_expected_version_invalid =
        GUARD_DICT_SHAPE_LAYOUT_FAIL_EXPECTED_VERSION_INVALID_COUNT.load(AtomicOrdering::Relaxed);
    let guard_dict_shape_layout_fail_version_mismatch =
        GUARD_DICT_SHAPE_LAYOUT_FAIL_VERSION_MISMATCH_COUNT.load(AtomicOrdering::Relaxed);
    let attr_site_name_hit = ATTR_SITE_NAME_CACHE_HIT_COUNT.load(AtomicOrdering::Relaxed);
    let attr_site_name_miss = ATTR_SITE_NAME_CACHE_MISS_COUNT.load(AtomicOrdering::Relaxed);
    let dict_str_int_prehash_hit = DICT_STR_INT_PREHASH_HIT_COUNT.load(AtomicOrdering::Relaxed);
    let dict_str_int_prehash_miss = DICT_STR_INT_PREHASH_MISS_COUNT.load(AtomicOrdering::Relaxed);
    let dict_str_int_prehash_deopt = DICT_STR_INT_PREHASH_DEOPT_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_bytes_total = ALLOC_BYTES_TOTAL.load(AtomicOrdering::Relaxed);
    let alloc_bytes_string = ALLOC_BYTES_STRING.load(AtomicOrdering::Relaxed);
    let alloc_bytes_dict = ALLOC_BYTES_DICT.load(AtomicOrdering::Relaxed);
    let alloc_bytes_tuple = ALLOC_BYTES_TUPLE.load(AtomicOrdering::Relaxed);
    let alloc_bytes_list = ALLOC_BYTES_LIST.load(AtomicOrdering::Relaxed);
    let alloc_bytes_exception = ALLOC_BYTES_EXCEPTION.load(AtomicOrdering::Relaxed);
    let aux_class_inline = AUX_CLASS_INLINE_COUNT.load(AtomicOrdering::Relaxed);
    let aux_state_inline = AUX_STATE_INLINE_COUNT.load(AtomicOrdering::Relaxed);
    let aux_sidecar_alloc = AUX_SIDECAR_COUNT.load(AtomicOrdering::Relaxed);
    let aux_sidecar_free = AUX_SIDECAR_FREE_COUNT.load(AtomicOrdering::Relaxed);
    let aux_sidecar_alloc_failure = AUX_SIDECAR_ALLOC_FAILURE_COUNT.load(AtomicOrdering::Relaxed);
    let aux_sidecar_alloc_bytes = AUX_SIDECAR_BYTES.load(AtomicOrdering::Relaxed);
    let aux_sidecar_free_bytes = AUX_SIDECAR_FREE_BYTES.load(AtomicOrdering::Relaxed);
    let gc_track = GC_TRACK_COUNT.load(AtomicOrdering::Relaxed);
    let gc_untrack = GC_UNTRACK_COUNT.load(AtomicOrdering::Relaxed);
    let gc_registry_lock_contention =
        GC_REGISTRY_LOCK_CONTENTION_COUNT.load(AtomicOrdering::Relaxed);
    let gc_registry_lock_wait_ns = GC_REGISTRY_LOCK_WAIT_NS.load(AtomicOrdering::Relaxed);
    let gc_tracked_high_water = GC_TRACKED_HIGH_WATER.load(AtomicOrdering::Relaxed);
    let execution_drop = crate::concurrency::execution::execution_drop_panic_diagnostics();
    // RC drop-insertion substrate (design 20): the leak gauge.
    let deallocs = DEALLOC_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_bytes_total = DEALLOC_BYTES_TOTAL.load(AtomicOrdering::Relaxed);
    let dealloc_objects = DEALLOC_OBJECT_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_bigints = DEALLOC_BIGINT_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_strings = DEALLOC_STRING_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_dicts = DEALLOC_DICT_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_tuples = DEALLOC_TUPLE_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_exceptions = DEALLOC_EXCEPTION_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_bytes_exception = DEALLOC_BYTES_EXCEPTION.load(AtomicOrdering::Relaxed);
    let memory_snapshot = process_memory_snapshot();
    // RC drop-insertion substrate (design 20): the leak report. `live` is the
    // count of objects whose final dec-ref never fired by process exit — the
    // immortal bootstrap roots (module dict, builtin types) legitimately survive
    // (`EXPECTED_LIVE_OBJECTS`), so a healthy program reports `live ≈
    // EXPECTED_LIVE_OBJECTS` and a leaking one reports far more.
    let live_objects = allocs.saturating_sub(deallocs);
    let live_bytes = alloc_bytes_total.saturating_sub(dealloc_bytes_total);
    let live_exceptions = alloc_exceptions.saturating_sub(dealloc_exceptions);
    let live_bytes_exception = alloc_bytes_exception.saturating_sub(dealloc_bytes_exception);
    let aux_sidecar_live = aux_sidecar_alloc.saturating_sub(aux_sidecar_free);
    let aux_sidecar_live_bytes = aux_sidecar_alloc_bytes.saturating_sub(aux_sidecar_free_bytes);
    let gc_tracked_live = GC_TRACKED_LIVE.load(AtomicOrdering::Relaxed);
    if emit_leak_warning && live_objects > crate::EXPECTED_LIVE_OBJECTS {
        crate::diagnostics::emit_line(&format!(
            "[MOLT_PROFILE] LEAK WARNING: {} objects not freed at process exit (expected_live={})",
            live_objects.saturating_sub(crate::EXPECTED_LIVE_OBJECTS),
            crate::EXPECTED_LIVE_OBJECTS,
        ));
    }
    RuntimeProfileSnapshot {
        call_dispatch,
        string_count_cache_hit: cache_hit,
        string_count_cache_miss: cache_miss,
        struct_field_store: struct_stores,
        attr_lookup: attr_lookups,
        handle_resolve: handle_resolves,
        layout_guard,
        layout_guard_fail,
        alloc_count: allocs,
        alloc_object: alloc_objects,
        alloc_exception: alloc_exceptions,
        alloc_dict: alloc_dicts,
        alloc_tuple: alloc_tuples,
        alloc_string: alloc_strings,
        alloc_callargs,
        alloc_bytes_callargs,
        tb_builds,
        tb_frames,
        async_polls,
        async_pending,
        async_wakeups,
        async_sleep_register: async_sleep_reg,
        alloc_bytes_total,
        alloc_bytes_string,
        alloc_bytes_dict,
        alloc_bytes_tuple,
        alloc_bytes_list,
        alloc_bytes_exception,
        dealloc_count: deallocs,
        dealloc_bytes_total,
        dealloc_object: dealloc_objects,
        dealloc_bigint: dealloc_bigints,
        dealloc_string: dealloc_strings,
        dealloc_dict: dealloc_dicts,
        dealloc_tuple: dealloc_tuples,
        dealloc_exception: dealloc_exceptions,
        dealloc_bytes_exception,
        live_objects,
        live_bytes,
        live_exception: live_exceptions,
        live_bytes_exception,
        expected_live: crate::EXPECTED_LIVE_OBJECTS,
        aux_class_inline_count: aux_class_inline,
        aux_state_inline_count: aux_state_inline,
        aux_sidecar_alloc_count: aux_sidecar_alloc,
        aux_sidecar_free_count: aux_sidecar_free,
        aux_sidecar_live_count: aux_sidecar_live,
        aux_sidecar_alloc_failure_count: aux_sidecar_alloc_failure,
        aux_sidecar_alloc_bytes,
        aux_sidecar_free_bytes,
        aux_sidecar_live_bytes,
        gc_track_count: gc_track,
        gc_untrack_count: gc_untrack,
        gc_tracked_live,
        gc_tracked_high_water,
        gc_registry_lock_contention_count: gc_registry_lock_contention,
        gc_registry_lock_wait_ns,
        gc_snapshot_alloc_failure_count: GC_SNAPSHOT_ALLOC_FAILURE_COUNT
            .load(AtomicOrdering::Relaxed),
        drop_panic_count: execution_drop.total,
        drop_cleanup_panic_count: execution_drop.cleanup,
        drop_detach_panic_count: execution_drop.detach,
        drop_release_panic_count: execution_drop.release,
        shutdown_drop_cext_panic_count: execution_drop.shutdown_cext,
        shutdown_drop_depth_panic_count: execution_drop.shutdown_depth,
        call_bind_ic_hit,
        call_bind_ic_miss,
        attr_site_name_hit,
        attr_site_name_miss,
        dict_str_int_prehash_hit,
        dict_str_int_prehash_miss,
        dict_str_int_prehash_deopt,
        call_indirect_noncallable: call_indirect_noncallable_deopt,
        invoke_ffi_bridge_capability_denied,
        guard_dict_shape_layout_mismatch: guard_dict_shape_layout_mismatch_deopt,
        guard_dict_shape_layout_fail_null_obj,
        guard_dict_shape_layout_fail_non_object,
        guard_dict_shape_layout_fail_class_mismatch,
        guard_dict_shape_layout_fail_non_type_class,
        guard_dict_shape_layout_fail_expected_version_invalid,
        guard_dict_shape_layout_fail_version_mismatch,
    }
    .into_process_payload(runtime_profile_memory_payload(
        memory_snapshot.source,
        memory_snapshot.available_flag(),
        memory_snapshot.current_rss_bytes,
        memory_snapshot.peak_rss_bytes,
    ))
}

pub(crate) fn profile_dump_with_gil(_py: &PyToken<'_>) {
    if !profile_enabled(_py) {
        return;
    }
    let payload = runtime_profile_payload(_py, true);
    crate::diagnostics::emit_line(&format!("molt_profile_json {}", payload));
    maybe_emit_runtime_feedback_file(_py, &payload);
}

pub(crate) fn molt_profile_dump_attached_body(_py: &crate::PyToken<'_>) {
    crate::with_attached_entry_nopanic!(_py, _py, {
        profile_dump_with_gil(_py);
    })
}

struct RuntimeProfileEpochBaseline {
    generation: u64,
    label: String,
    payload: serde_json::Value,
}

#[derive(Default)]
struct RuntimeProfileEpochState {
    generation: u64,
    active: Option<RuntimeProfileEpochBaseline>,
}

static RUNTIME_PROFILE_EPOCH: OnceLock<Mutex<RuntimeProfileEpochState>> = OnceLock::new();

fn runtime_profile_epoch_state() -> &'static Mutex<RuntimeProfileEpochState> {
    RUNTIME_PROFILE_EPOCH.get_or_init(|| Mutex::new(RuntimeProfileEpochState::default()))
}

pub(crate) fn profile_epoch_clear() {
    if let Some(state) = RUNTIME_PROFILE_EPOCH.get() {
        drop(
            state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .active
                .take(),
        );
    }
}

fn runtime_profile_is_gauge(section: &str, metric: &str) -> bool {
    runtime_profile_metric_semantic(section, metric) == Some(RuntimeProfileMetricSemantic::Gauge)
}

fn runtime_profile_metric(payload: &serde_json::Value, section: &str, metric: &str) -> Option<u64> {
    payload
        .get(section)
        .and_then(|value| value.get(metric))
        .and_then(serde_json::Value::as_u64)
}

fn runtime_profile_set_settled_memory_snapshot(payload: &mut serde_json::Value) {
    if let Some(memory) = payload.get_mut("memory") {
        let snapshot = process_memory_snapshot();
        *memory = runtime_profile_memory_payload(
            snapshot.source,
            snapshot.available_flag(),
            snapshot.current_rss_bytes,
            snapshot.peak_rss_bytes,
        );
    }
}

fn runtime_profile_signed_delta(end: u64, start: u64) -> i64 {
    if end >= start {
        i64::try_from(end - start).unwrap_or(i64::MAX)
    } else {
        -i64::try_from(start - end).unwrap_or(i64::MAX)
    }
}

fn runtime_profile_epoch_delta_payload(
    baseline: &RuntimeProfileEpochBaseline,
    end: &serde_json::Value,
) -> Result<serde_json::Value, &'static str> {
    let mut counter_sections = serde_json::Map::new();
    let mut counter_regression_sections = serde_json::Map::new();
    let mut gauge_sections = serde_json::Map::new();
    let Some(end_sections) = end.as_object() else {
        return Err("runtime profile payload must be an object");
    };
    // Discover metric sections from the canonical process profile itself. New
    // numeric counter families are therefore included automatically instead of
    // requiring a second section allowlist to remain in sync.
    for (section, end_section) in end_sections {
        if section == "memory" {
            continue;
        }
        let Some(end_metrics) = end_section.as_object() else {
            continue;
        };
        let mut counters = serde_json::Map::new();
        let mut counter_regressions = serde_json::Map::new();
        let mut gauges = serde_json::Map::new();
        for (metric, end_value) in end_metrics {
            let Some(end_value) = end_value.as_u64() else {
                continue;
            };
            let Some(start_value) = runtime_profile_metric(&baseline.payload, section, metric)
            else {
                return Err("runtime profile baseline is missing a canonical counter");
            };
            if runtime_profile_is_gauge(section, metric) {
                gauges.insert(
                    metric.clone(),
                    serde_json::json!({
                        "start": start_value,
                        "end": end_value,
                        "delta": runtime_profile_signed_delta(end_value, start_value),
                    }),
                );
            } else {
                if end_value < start_value {
                    counter_regressions.insert(
                        metric.clone(),
                        serde_json::json!({
                            "start": start_value,
                            "end": end_value,
                        }),
                    );
                    counters.insert(metric.clone(), serde_json::Value::Null);
                } else {
                    counters.insert(
                        metric.clone(),
                        serde_json::Value::from(end_value - start_value),
                    );
                }
            }
        }
        if !counters.is_empty() {
            counter_sections.insert(section.clone(), serde_json::Value::Object(counters));
        }
        if !counter_regressions.is_empty() {
            counter_regression_sections.insert(
                section.clone(),
                serde_json::Value::Object(counter_regressions),
            );
        }
        if !gauges.is_empty() {
            gauge_sections.insert(section.clone(), serde_json::Value::Object(gauges));
        }
    }

    let Some(memory_start) = baseline.payload.get("memory").cloned() else {
        return Err("runtime profile baseline is missing memory telemetry");
    };
    let Some(memory_end) = end.get("memory").cloned() else {
        return Err("runtime profile end snapshot is missing memory telemetry");
    };
    let rss_delta = match (
        runtime_profile_metric(&baseline.payload, "memory", "current_rss_bytes"),
        runtime_profile_metric(end, "memory", "current_rss_bytes"),
    ) {
        (Some(start), Some(end)) => Some(runtime_profile_signed_delta(end, start)),
        _ => None,
    };
    let claimable = counter_regression_sections.is_empty();
    Ok(serde_json::json!({
        "schema_version": PROFILE_EPOCH_SCHEMA_VERSION,
        "kind": PROFILE_EPOCH_KIND,
        "generation": baseline.generation,
        "label": baseline.label.as_str(),
        "claimable": claimable,
        "delta": serde_json::Value::Object(counter_sections),
        "counter_regressions": serde_json::Value::Object(counter_regression_sections),
        "gauges": serde_json::Value::Object(gauge_sections),
        "memory": runtime_profile_epoch_memory_payload(memory_start, memory_end, rss_delta),
    }))
}

/// Reset the process-wide measurement epoch to a fresh baseline without
/// mutating the monotonic lifetime counters used by leak diagnostics.
pub(crate) fn molt_profile_epoch_reset_attached_body(
    _py: &crate::PyToken<'_>,
    label_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if !profile_enabled(_py) {
            return MoltObject::from_bool(false).bits();
        }
        let Some(label) = string_obj_to_owned(obj_from_bits(label_bits)) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "profile epoch label must be str",
            );
        };
        // Serialize the full reset transaction, not just slot replacement.
        // This makes the sole process-wide epoch deterministic under a future
        // free-threaded caller: reset cannot race dump or publish an older
        // snapshot after a newer reset.
        let mut state = runtime_profile_epoch_state()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(generation) = state.generation.checked_add(1) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "profile epoch generation exhausted",
            );
        };
        // Drop any abandoned epoch before measuring the new baseline. This
        // makes reset a real reset and prevents stale profiler storage from
        // contaminating the new RSS floor.
        drop(state.active.take());
        state.generation = generation;
        let mut payload = runtime_profile_payload(_py, false);
        // The label and baseline map are measurement infrastructure. Settle
        // them before recording the RSS floor so they do not appear as work.
        runtime_profile_set_settled_memory_snapshot(&mut payload);
        let baseline = RuntimeProfileEpochBaseline {
            generation,
            label,
            payload,
        };
        state.active = Some(baseline);
        MoltObject::from_bool(true).bits()
    })
}

/// End and consume the active measurement epoch, emitting a delta schema on
/// the diagnostics channel. Snapshotting precedes JSON construction, so the
/// reporting path cannot contaminate the measured Molt allocation counters.
pub(crate) fn molt_profile_epoch_dump_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if !profile_enabled(_py) {
            return MoltObject::from_bool(false).bits();
        }
        // Snapshot and consume are one transaction. In particular, a reset
        // cannot replace the baseline between the end snapshot and the take.
        let mut state = runtime_profile_epoch_state()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let end = runtime_profile_payload(_py, false);
        let Some(baseline) = state.active.take() else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "profile epoch is not active",
            );
        };
        drop(state);
        let payload = match runtime_profile_epoch_delta_payload(&baseline, &end) {
            Ok(payload) => payload,
            Err(message) => return raise_exception::<u64>(_py, BuiltinExc::RuntimeError, message),
        };
        crate::diagnostics::emit_line(&format!("molt_profile_epoch_json {payload}"));
        MoltObject::from_bool(true).bits()
    })
}

/// RC drop-insertion substrate (design 20): the `MOLT_ASSERT_NO_LEAK` gate.
///
/// When `MOLT_ASSERT_NO_LEAK` is set, the alloc/dealloc counters are
/// force-enabled (see `metrics::profile_env_enabled`). At process exit — BEFORE
/// the immortal roots are torn down — this asserts that no more than
/// `EXPECTED_LIVE_OBJECTS` objects survived. A per-iteration leak grows `live`
/// without bound, so it fails decisively; a healthy program reports `live` at or
/// near the immortal-bootstrap floor. On failure it prints the per-type
/// breakdown and aborts with a non-zero exit (`process::exit(137)` to mirror the
/// `safe_run.py` RSS-cap convention the harness keys on).
pub(crate) fn assert_no_leak_at_exit(_py: &PyToken<'_>) {
    if !crate::leak_assertion_enabled() {
        return;
    }
    // Pre-teardown RUNAWAY / peak-working-set guard. Runs BEFORE teardown, while
    // the program's full live working set is still resident, so `live` here is a
    // reachable high-water-mark (NOT a leak — teardown reclaims every reachable
    // ACYCLIC graph, including user __main__ globals via modules_clear_runtime_state).
    // This is a coarse OOM/runaway canary at EXPECTED_LIVE_OBJECTS. Genuine leak
    // detection is the SEPARATE post-teardown gauge `assert_no_true_leak_post_teardown`.
    let allocs = ALLOC_COUNT.load(AtomicOrdering::Relaxed);
    let deallocs = DEALLOC_COUNT.load(AtomicOrdering::Relaxed);
    let live = allocs.saturating_sub(deallocs);
    if live <= crate::EXPECTED_LIVE_OBJECTS {
        return;
    }
    emit_leak_breakdown(
        RuntimeFlag::MOLT_ASSERT_NO_LEAK.name(),
        live,
        crate::EXPECTED_LIVE_OBJECTS,
        allocs,
        deallocs,
    );
    std::process::exit(137);
}

/// Post-teardown TRUE-LEAK gauge (ownership_lattice_phase0.md §2.4).
///
/// Runs AFTER `runtime_teardown_for_process_exit` has reclaimed every reachable
/// acyclic graph — including user `__main__` globals via
/// `modules_clear_runtime_state` — so the only survivors now are the immortal
/// heap floor plus surviving owners. Shared teardown runs cyclic collection
/// before retiring module roots; a failed collection is reported separately.
/// In exact mode (`MOLT_LEAK_TOLERANCE` set) we gate `live <= floor + tolerance`,
/// catching residual cycles or other leaks that the coarse pre-teardown
/// ceiling cannot identify. No-op in the default profile (which relies on
/// the pre-teardown runaway ceiling); this never changes default-profile behavior.
pub(crate) fn assert_no_true_leak_post_teardown(_py: &PyToken<'_>) {
    if !crate::leak_assertion_enabled() {
        return;
    }
    let (floor, tol) = match (
        crate::state::metrics::live_floor(),
        crate::state::metrics::leak_exact_tolerance(),
    ) {
        (Some(floor), Some(tol)) => (floor, tol),
        _ => return,
    };
    let allocs = ALLOC_COUNT.load(AtomicOrdering::Relaxed);
    let deallocs = DEALLOC_COUNT.load(AtomicOrdering::Relaxed);
    let live = allocs.saturating_sub(deallocs);
    let limit = floor.saturating_add(tol);
    if live <= limit {
        return;
    }
    emit_leak_breakdown("MOLT_ASSERT_NO_TRUE_LEAK", live, limit, allocs, deallocs);
    std::process::exit(137);
}

/// Shared per-type leak diagnostic emission — one authority for both the
/// pre-teardown runaway ceiling and the post-teardown true-leak gauge, so the two
/// gates never drift in their reporting format.
fn emit_leak_breakdown(label: &str, live: u64, limit: u64, allocs: u64, deallocs: u64) {
    let dealloc_objects = DEALLOC_OBJECT_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_bigints = DEALLOC_BIGINT_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_strings = DEALLOC_STRING_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_dicts = DEALLOC_DICT_COUNT.load(AtomicOrdering::Relaxed);
    let dealloc_tuples = DEALLOC_TUPLE_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_objects = ALLOC_OBJECT_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_strings = ALLOC_STRING_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_dicts = ALLOC_DICT_COUNT.load(AtomicOrdering::Relaxed);
    let alloc_tuples = ALLOC_TUPLE_COUNT.load(AtomicOrdering::Relaxed);
    crate::diagnostics::emit_line(&format!(
        "[{}] FAIL: live_objects={} exceeds limit={} (floor={:?} alloc={} dealloc={})",
        label,
        live,
        limit,
        crate::state::metrics::live_floor(),
        allocs,
        deallocs,
    ));
    crate::diagnostics::emit_line(&format!(
        "[{}] per-type (alloc/dealloc/live): \
         object={}/{}/{} string={}/{}/{} dict={}/{}/{} tuple={}/{}/{} bigint=?/{}/?",
        label,
        alloc_objects,
        dealloc_objects,
        alloc_objects.saturating_sub(dealloc_objects),
        alloc_strings,
        dealloc_strings,
        alloc_strings.saturating_sub(dealloc_strings),
        alloc_dicts,
        dealloc_dicts,
        alloc_dicts.saturating_sub(dealloc_dicts),
        alloc_tuples,
        dealloc_tuples,
        alloc_tuples.saturating_sub(dealloc_tuples),
        dealloc_bigints,
    ));
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
}

// ---------------------------------------------------------------------------
// SIMD-accelerated sequence element identity comparison
// Batch-compare NaN-boxed u64 arrays to quickly find first mismatch index.
// ---------------------------------------------------------------------------

/// Compare two u64 slices for element-wise bitwise equality using SIMD.
/// Returns the index of the first mismatch, or `len` if all elements match.
/// This is an identity check (bits ==), not rich semantic equality.
pub(super) fn simd_find_first_mismatch(lhs: &[u64], rhs: &[u64]) -> usize {
    let len = lhs.len().min(rhs.len());
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            return unsafe { find_first_mismatch_avx2(lhs, rhs, len) };
        }
        if std::arch::is_x86_feature_detected!("sse2") {
            return unsafe { find_first_mismatch_sse2(lhs, rhs, len) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            return unsafe { find_first_mismatch_neon(lhs, rhs, len) };
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        return unsafe { find_first_mismatch_wasm32(lhs, rhs, len) };
    }
    find_first_mismatch_scalar(lhs, rhs, len)
}

#[cfg(target_arch = "wasm32")]
unsafe fn find_first_mismatch_wasm32(lhs: &[u64], rhs: &[u64], len: usize) -> usize {
    unsafe {
        use std::arch::wasm32::*;
        let mut i = 0usize;
        while i + 2 <= len {
            let l_vec = v128_load(lhs.as_ptr().add(i) as *const v128);
            let r_vec = v128_load(rhs.as_ptr().add(i) as *const v128);
            let cmp = u8x16_eq(l_vec, r_vec);
            if u8x16_bitmask(cmp) != 0xFFFF {
                if lhs[i] != rhs[i] {
                    return i;
                }
                return i + 1;
            }
            i += 2;
        }
        for j in i..len {
            if lhs[j] != rhs[j] {
                return j;
            }
        }
        len
    }
}

fn find_first_mismatch_scalar(lhs: &[u64], rhs: &[u64], len: usize) -> usize {
    for i in 0..len {
        if lhs[i] != rhs[i] {
            return i;
        }
    }
    len
}

#[cfg(target_arch = "x86_64")]
unsafe fn find_first_mismatch_sse2(lhs: &[u64], rhs: &[u64], len: usize) -> usize {
    unsafe {
        use std::arch::x86_64::*;
        let mut i = 0usize;
        // Process 2 u64s (128 bits) per iteration
        while i + 2 <= len {
            let l_vec = _mm_loadu_si128(lhs.as_ptr().add(i) as *const __m128i);
            let r_vec = _mm_loadu_si128(rhs.as_ptr().add(i) as *const __m128i);
            let cmp = _mm_cmpeq_epi8(l_vec, r_vec);
            let mask = _mm_movemask_epi8(cmp);
            if mask != 0xFFFF {
                // Mismatch in this 128-bit block — find which u64
                if lhs[i] != rhs[i] {
                    return i;
                }
                return i + 1;
            }
            i += 2;
        }
        // Remainder
        for j in i..len {
            if lhs[j] != rhs[j] {
                return j;
            }
        }
        len
    }
}

#[cfg(target_arch = "x86_64")]
unsafe fn find_first_mismatch_avx2(lhs: &[u64], rhs: &[u64], len: usize) -> usize {
    unsafe {
        use std::arch::x86_64::*;
        let mut i = 0usize;
        // Process 4 u64s (256 bits) per iteration
        while i + 4 <= len {
            let l_vec = _mm256_loadu_si256(lhs.as_ptr().add(i) as *const __m256i);
            let r_vec = _mm256_loadu_si256(rhs.as_ptr().add(i) as *const __m256i);
            let cmp = _mm256_cmpeq_epi64(l_vec, r_vec);
            let mask = _mm256_movemask_epi8(cmp);
            if mask != -1i32 {
                // Mismatch in this 256-bit block — find which u64
                for j in 0..4 {
                    if lhs[i + j] != rhs[i + j] {
                        return i + j;
                    }
                }
            }
            i += 4;
        }
        // Remainder with SSE2
        while i + 2 <= len {
            let l_vec = _mm_loadu_si128(lhs.as_ptr().add(i) as *const __m128i);
            let r_vec = _mm_loadu_si128(rhs.as_ptr().add(i) as *const __m128i);
            let cmp = _mm_cmpeq_epi8(l_vec, r_vec);
            let mask = _mm_movemask_epi8(cmp);
            if mask != 0xFFFF {
                if lhs[i] != rhs[i] {
                    return i;
                }
                return i + 1;
            }
            i += 2;
        }
        for j in i..len {
            if lhs[j] != rhs[j] {
                return j;
            }
        }
        len
    }
}

#[cfg(target_arch = "aarch64")]
unsafe fn find_first_mismatch_neon(lhs: &[u64], rhs: &[u64], len: usize) -> usize {
    unsafe {
        use std::arch::aarch64::*;
        let mut i = 0usize;
        // Process 2 u64s (128 bits) per iteration
        while i + 2 <= len {
            let l_vec = vld1q_u64(lhs.as_ptr().add(i));
            let r_vec = vld1q_u64(rhs.as_ptr().add(i));
            let cmp = vceqq_u64(l_vec, r_vec);
            // Both lanes must be all-ones (0xFFFFFFFFFFFFFFFF) for equality
            let lane0 = vgetq_lane_u64(cmp, 0);
            let lane1 = vgetq_lane_u64(cmp, 1);
            if lane0 != u64::MAX {
                return i;
            }
            if lane1 != u64::MAX {
                return i + 1;
            }
            i += 2;
        }
        for j in i..len {
            if lhs[j] != rhs[j] {
                return j;
            }
        }
        len
    }
}

// Re-export slice indexing helpers from ops_sys (authoritative copy).
pub(super) use super::ops_sys::slice_error;
use super::ops_sys::{collect_iterable_values, normalize_slice_indices, slice_positions};

/// Sequence admission is a type-slot question, never an instance attribute
/// lookup. Dictionaries (including subclasses) are excluded by Python's
/// sequence protocol even when they define __getitem__.
pub(crate) fn sequence_check_bits(py: &PyToken<'_>, bits: u64) -> std::os::raw::c_int {
    unsafe {
        if let Some(ptr) = obj_from_bits(bits).as_ptr()
            && object_type_id(ptr) == crate::TYPE_ID_FOREIGN
        {
            let address = crate::object::foreign::foreign_ptr_from_obj(ptr);
            return molt_cpython_abi::api::abstract_sequence::PySequence_Check(
                core::ptr::with_exposed_provenance_mut(address),
            );
        }
        let class = type_of_bits(py, bits);
        if crate::object::class_layout::is_real_subtype(py, class, builtin_classes(py).dict) {
            return 0;
        }
        i32::from(crate::object::sequence_index::sequence_read_slot(py, bits).is_some())
    }
}

pub(crate) unsafe fn list_from_iter_bits(_py: &PyToken<'_>, other_bits: u64) -> Option<u64> {
    let list_ptr = alloc_list(_py, &[]);
    if list_ptr.is_null() {
        return None;
    }
    let list_bits = MoltObject::from_ptr(list_ptr).bits();
    let _ = molt_list_extend_attached_body(_py, list_bits, other_bits);
    if exception_pending(_py) {
        dec_ref_bits(_py, list_bits);
        return None;
    }
    Some(list_bits)
}

pub(crate) unsafe fn tuple_from_iter_bits(_py: &PyToken<'_>, other_bits: u64) -> Option<u64> {
    unsafe {
        let obj = obj_from_bits(other_bits);
        if let Some(ptr) = obj.as_ptr()
            && crate::object::iterable::builtin_receiver(_py, ptr)
        {
            let type_id = object_type_id(ptr);
            if type_id == TYPE_ID_TUPLE {
                inc_ref_bits(_py, other_bits);
                return Some(other_bits);
            }
            if type_id == TYPE_ID_LIST {
                let tuple_bits = molt_tuple_from_list_attached_body(_py, other_bits);
                if obj_from_bits(tuple_bits).is_none() {
                    return None;
                }
                return Some(tuple_bits);
            }
        }
        let policy = crate::object::iterable::tuple_length_hint_policy(_py);
        let values = crate::object::iterable::collect(_py, other_bits, policy)?;
        let tuple = alloc_tuple(_py, &values);
        for value in values {
            dec_ref_bits(_py, value);
        }
        if tuple.is_null() {
            None
        } else {
            Some(MoltObject::from_ptr(tuple).bits())
        }
    }
}

pub(crate) unsafe fn frozenset_from_iter_bits(py: &PyToken<'_>, source: u64) -> Option<u64> {
    unsafe {
        if type_of_bits(py, source) == builtin_classes(py).frozenset {
            inc_ref_bits(py, source);
            return Some(source);
        }
        let bits = molt_frozenset_new_attached_body(py, 0);
        let ptr = obj_from_bits(bits).as_ptr()?;
        if super::ops_set::set_update_iterable(py, ptr, source, HashContext::SetElement).is_err() {
            dec_ref_bits(py, bits);
            return None;
        }
        Some(bits)
    }
}

pub(crate) fn molt_inc_ref_obj_attached_body(_py: &crate::PyToken<'_>, bits: u64) {
    // Fast path: skip GIL for non-pointer values (ints, floats, bools, none).
    let obj = obj_from_bits(bits);
    let Some(ptr) = obj.as_ptr() else {
        return;
    };
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe { crate::object::inc_ref_ptr(_py, ptr) };
    })
}

/// Explicitly protected cleanup preserves both the runtime and
/// native pending-error channels through their existing shared transaction.
pub(crate) fn __molt_runtime_release_protected_value_attached_body(
    _py: &crate::PyToken<'_>,
    bits: u64,
) {
    if !obj_from_bits(bits).is_ptr() {
        return;
    }
    crate::with_attached_entry_nopanic!(_py, _py, {
        molt_cpython_abi::api::errors::with_preserved_error(|| {
            molt_dec_ref_obj_attached_body(_py, bits)
        });
    })
}

pub(crate) fn molt_dec_ref_obj_attached_body(_py: &crate::PyToken<'_>, bits: u64) {
    // Fast path: skip GIL for non-pointer values (ints, floats, bools, none).
    let obj = obj_from_bits(bits);
    if !obj.is_ptr() {
        return;
    }
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Some(ptr) = obj.as_ptr() {
            unsafe {
                let header_ptr = header_from_obj_ptr(ptr);
                let type_id = (*header_ptr).type_id;
                if !crate::object::is_valid_heap_type_id(type_id) {
                    if let Some((file, line, frame, col, end_col)) =
                        crate::builtins::frames::frame_stack_top_info(_py)
                    {
                        eprintln!(
                            "molt fatal: invalid object header before dec_ref \
                             ptr=0x{:x} bits=0x{:x} type_id={} frame={} file={} line={} col={} end_col={}",
                            ptr as usize, bits, type_id, frame, file, line, col, end_col
                        );
                    } else {
                        eprintln!(
                            "molt fatal: invalid object header before dec_ref ptr=0x{:x} bits=0x{:x} type_id={}",
                            ptr as usize, bits, type_id
                        );
                    }
                    crate::object::stop_invalid_decref();
                }
                crate::object::dec_ref_ptr_validated(_py, ptr, type_id);
            };
        }
    })
}

/// Batched `inc_ref`: apply one checked typed transition for `count` retained
/// references. Returns the input bits unchanged (convenience for chaining).
pub(crate) fn molt_inc_ref_n_attached_body(_py: &crate::PyToken<'_>, bits: u64, count: u32) -> u64 {
    let Some(ptr) = obj_from_bits(bits).as_ptr() else {
        return bits;
    };
    if count == 0 {
        return bits;
    }
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe { crate::object::inc_ref_n_ptr(_py, ptr, count as usize) };
    });
    bits
}

/// Batched `dec_ref`: apply the typed release transition `count` times. Each
/// release is separate because any one of them may cross the terminal edge.
pub(crate) fn molt_dec_ref_n_attached_body(_py: &crate::PyToken<'_>, bits: u64, count: u32) {
    let Some(ptr) = obj_from_bits(bits).as_ptr() else {
        return;
    };
    if count == 0 {
        return;
    }
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            let header_ptr = header_from_obj_ptr(ptr);
            let type_id = (*header_ptr).type_id;
            if !crate::object::is_valid_heap_type_id(type_id) {
                eprintln!(
                    "molt fatal: invalid object header before batched dec_ref ptr=0x{:x} bits=0x{:x} type_id={}",
                    ptr as usize, bits, type_id
                );
                std::process::abort();
            }
            for _ in 0..count {
                crate::object::dec_ref_ptr_validated(_py, ptr, type_id);
            }
        }
    })
}

fn unpack_too_many_message(_py: &PyToken<'_>, expected: usize, actual: usize) -> String {
    if crate::object::ops_sys::runtime_target_at_least(_py, 3, 14) {
        format!(
            "too many values to unpack (expected {}, got {})",
            expected, actual
        )
    } else {
        format!("too many values to unpack (expected {})", expected)
    }
}

/// A class with an `__iter__` that is absent on the object keeps the text of
/// `iter`. None when the look at the class raised.
fn unpack_non_iterable_message(_py: &PyToken<'_>, seq_bits: u64) -> Option<String> {
    let name =
        crate::builtins::classes::c_message_name(class_name_for_error(type_of_bits(_py, seq_bits)));
    let iter = crate::NameId::DunderIter;
    let declared = unsafe { crate::builtins::attr::has_special_method(_py, seq_bits, iter) };
    Some(if declared.ok()? {
        format!("'{name}' object is not iterable")
    } else {
        format!("cannot unpack non-iterable {name} object")
    })
}

fn raise_unpack_non_iterable(py: &PyToken<'_>, seq_bits: u64) {
    if let Some(message) = unpack_non_iterable_message(py, seq_bits) {
        raise_exception::<u64>(py, BuiltinExc::TypeError, &message);
    }
}

/// Outlined transactional sequence-unpacking authority. It initializes every
/// output to `None`, validates exact arity, and publishes one independent owned
/// reference per output only on success. Every failure rolls back all published
/// references and leaves the entire output range as `None`.
///
/// Returns 0 on success. Errors are raised through the normal exception-pending
/// mechanism and return `MoltObject::none().bits()`.
///
/// # Safety
///
/// A nonzero `output_ptr_bits` must encode writable storage for at least
/// `expected_count` `u64` elements. A null pointer with a nonzero count is the
/// allocation-failure signal used by pointer-width backends and raises
/// `MemoryError` before any source iteration.
pub(crate) unsafe fn molt_unpack_sequence_attached_body(
    _py: &crate::PyToken<'_>,
    seq_bits: u64,
    expected_count: u64,
    output_ptr_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Ok(expected) = usize::try_from(expected_count) else {
            crate::record_memory_error_without_allocation(_py);
            return MoltObject::none().bits();
        };
        let output_ptr = if expected == 0 {
            std::ptr::null_mut()
        } else {
            let Some(output_ptr) = crate::provenance::abi::mut_ptr::<u64>(output_ptr_bits) else {
                crate::record_memory_error_without_allocation(_py);
                return MoltObject::none().bits();
            };
            output_ptr
        };
        if expected != 0 && output_ptr.is_null() {
            crate::record_memory_error_without_allocation(_py);
            return MoltObject::none().bits();
        }
        let Some(out_slice) =
            (unsafe { crate::provenance::abi::slice_mut(output_ptr, expected_count) })
        else {
            crate::record_memory_error_without_allocation(_py);
            return MoltObject::none().bits();
        };
        let no_value = MoltObject::none().bits();
        out_slice.fill(no_value);
        if exception_pending(_py) {
            return no_value;
        }
        if unsafe { unpack_sequence_into(_py, seq_bits, out_slice) } {
            0u64
        } else {
            no_value
        }
    })
}

/// `UNPACK_SEQUENCE` into `out`, whose words are all `None` on entry: one owned
/// reference per word and `true` on success; on failure an exception is pending,
/// every word is `None` again, and the result is `false`. Shared by
/// `molt_unpack_sequence` and the fused pair step (`molt_iter_next_unpack2`).
///
/// # Safety
///
/// `seq_bits` is a live value the caller holds.
pub(crate) unsafe fn unpack_sequence_into(
    py: &PyToken<'_>,
    seq_bits: u64,
    out_slice: &mut [u64],
) -> bool {
    let expected = out_slice.len();
    let no_value = MoltObject::none().bits();
    let obj = obj_from_bits(seq_bits);
    let Some(ptr) = obj.as_ptr() else {
        raise_unpack_non_iterable(py, seq_bits);
        return false;
    };
    unsafe {
        let type_id = object_type_id(ptr);
        if type_id == TYPE_ID_LIST_BOOL {
            let elems = crate::object::layout::list_bool_vec_ref(ptr);
            let actual = elems.len();
            if actual < expected {
                let msg = format!(
                    "not enough values to unpack (expected {}, got {})",
                    expected, actual
                );
                raise_exception::<u64>(py, BuiltinExc::ValueError, &msg);
                return false;
            }
            if actual > expected {
                let msg = unpack_too_many_message(py, expected, actual);
                raise_exception::<u64>(py, BuiltinExc::ValueError, &msg);
                return false;
            }
            for (i, &raw) in elems.iter().enumerate().take(expected) {
                out_slice[i] = MoltObject::from_bool(raw != 0).bits();
            }
        } else if matches!(type_id, TYPE_ID_LIST | TYPE_ID_TUPLE)
            && crate::object::iterable::builtin_receiver(py, ptr)
        {
            // Exact built-in sequences need no temporary snapshot. The
            // scoped read authority holds the list mutation lock (or a
            // zero-lock immutable tuple view), validates arity, and mints
            // each output owner before releasing that view. This removes
            // the former O(n) allocation and its duplicate retain/release
            // traffic while remaining free-threaded safe.
            let actual = crate::object::seq_access::with_borrowed(ptr, |elems| {
                let actual = elems.len();
                if actual == expected {
                    for (slot, &bits) in out_slice.iter_mut().zip(elems.iter()) {
                        inc_ref_bits(py, bits);
                        *slot = bits;
                    }
                }
                actual
            });
            if actual < expected {
                let msg = format!(
                    "not enough values to unpack (expected {}, got {})",
                    expected, actual
                );
                raise_exception::<u64>(py, BuiltinExc::ValueError, &msg);
                return false;
            }
            if actual > expected {
                let msg = unpack_too_many_message(py, expected, actual);
                raise_exception::<u64>(py, BuiltinExc::ValueError, &msg);
                return false;
            }
        } else {
            // Generic iterable: materialize via iter/next.
            let iter_bits = molt_iter_attached_body(py, seq_bits);
            if obj_from_bits(iter_bits).is_none() {
                if exception_pending(py) {
                    return false;
                }
                raise_unpack_non_iterable(py, seq_bits);
                return false;
            }
            let mut count = 0usize;
            loop {
                let mut value_bits = no_value;
                let done_bits = crate::molt_iter_next_unboxed_attached_body(
                    py,
                    iter_bits,
                    crate::provenance::abi::expose_address(&raw mut value_bits),
                );
                if exception_pending(py) {
                    for slot in out_slice.iter_mut().take(count) {
                        dec_ref_bits(py, *slot);
                        *slot = no_value;
                    }
                    dec_ref_bits(py, iter_bits);
                    return false;
                }
                if is_truthy(py, obj_from_bits(done_bits)) {
                    break;
                }
                if count == expected {
                    dec_ref_bits(py, value_bits);
                    for slot in out_slice.iter_mut() {
                        dec_ref_bits(py, *slot);
                        *slot = no_value;
                    }
                    dec_ref_bits(py, iter_bits);
                    let msg = format!("too many values to unpack (expected {})", expected);
                    raise_exception::<u64>(py, BuiltinExc::ValueError, &msg);
                    return false;
                }
                out_slice[count] = value_bits;
                count += 1;
            }
            dec_ref_bits(py, iter_bits);
            if count < expected {
                let msg = format!(
                    "not enough values to unpack (expected {}, got {})",
                    expected, count
                );
                raise_exception::<u64>(py, BuiltinExc::ValueError, &msg);
                for slot in out_slice.iter_mut().take(count) {
                    dec_ref_bits(py, *slot);
                    *slot = no_value;
                }
                return false;
            }
        }
    }
    true
}

/// `UNPACK_EX`: the starred-target unpack (`a, *b, c = seq`). The output has
/// `before + 1 + after` words: `before` items, a new list holding the middle,
/// then `after` items. It follows the same transaction as
/// [`molt_unpack_sequence_attached_body`]: on success every word is owned; on
/// failure an exception is pending and every word is `None`.
///
/// Returns 0 on success, `None` bits on failure.
///
/// # Safety
///
/// `output_ptr_bits` must encode writable storage for `before + 1 + after`
/// `u64` words.
pub(crate) unsafe fn molt_unpack_star_attached_body(
    _py: &crate::PyToken<'_>,
    seq_bits: u64,
    before: u64,
    after: u64,
    output_ptr_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let no_value = MoltObject::none().bits();
        let (Ok(before), Ok(after)) = (usize::try_from(before), usize::try_from(after)) else {
            crate::record_memory_error_without_allocation(py);
            return no_value;
        };
        let Some(total) = before.checked_add(after).and_then(|n| n.checked_add(1)) else {
            crate::record_memory_error_without_allocation(py);
            return no_value;
        };
        let Some(output_ptr) = crate::provenance::abi::mut_ptr::<u64>(output_ptr_bits) else {
            crate::record_memory_error_without_allocation(py);
            return no_value;
        };
        let Some(out) = (unsafe { crate::provenance::abi::slice_mut(output_ptr, total as u64) })
        else {
            crate::record_memory_error_without_allocation(py);
            return no_value;
        };
        out.fill(no_value);
        if exception_pending(py) {
            return no_value;
        }
        if unsafe { unpack_star_into(py, seq_bits, before, after, out) } {
            0
        } else {
            for slot in out.iter_mut() {
                if *slot != no_value {
                    dec_ref_bits(py, *slot);
                }
                *slot = no_value;
            }
            no_value
        }
    })
}

fn unpack_star_too_few(py: &PyToken<'_>, minimum: usize, got: usize) -> bool {
    let msg = format!("not enough values to unpack (expected at least {minimum}, got {got})");
    raise_exception::<u64>(py, BuiltinExc::ValueError, &msg);
    false
}

/// Fill `out` (all `None` on entry) for [`molt_unpack_star_attached_body`].
/// On failure it raises and returns `false`; the caller releases what it
/// published.
///
/// # Safety
///
/// `seq_bits` is a live value the caller holds.
unsafe fn unpack_star_into(
    py: &PyToken<'_>,
    seq_bits: u64,
    before: usize,
    after: usize,
    out: &mut [u64],
) -> bool {
    let minimum = before + after;
    let Some(ptr) = obj_from_bits(seq_bits).as_ptr() else {
        raise_unpack_non_iterable(py, seq_bits);
        return false;
    };
    unsafe {
        if matches!(object_type_id(ptr), TYPE_ID_LIST | TYPE_ID_TUPLE)
            && crate::object::iterable::builtin_receiver(py, ptr)
        {
            // An exact built-in sequence iterates with no callbacks, so one
            // borrowed read is observably the same as CPython's iteration.
            let owned = crate::object::seq_access::with_borrowed(ptr, |elems| {
                if elems.len() < minimum {
                    return Err(elems.len());
                }
                for &bits in elems {
                    inc_ref_bits(py, bits);
                }
                Ok(elems.to_vec())
            });
            let owned = match owned {
                Ok(owned) => owned,
                Err(len) => return unpack_star_too_few(py, minimum, len),
            };
            let middle_end = owned.len() - after;
            let list = alloc_list(py, &owned[before..middle_end]);
            for &bits in &owned[before..middle_end] {
                dec_ref_bits(py, bits);
            }
            if list.is_null() {
                for &bits in owned[..before].iter().chain(&owned[middle_end..]) {
                    dec_ref_bits(py, bits);
                }
                return false;
            }
            out[..before].copy_from_slice(&owned[..before]);
            out[before] = MoltObject::from_ptr(list).bits();
            out[before + 1..].copy_from_slice(&owned[middle_end..]);
            return true;
        }
        let iter_bits = molt_iter_attached_body(py, seq_bits);
        if obj_from_bits(iter_bits).is_none() {
            if !exception_pending(py) {
                raise_unpack_non_iterable(py, seq_bits);
            }
            return false;
        }
        for (index, slot) in out[..before].iter_mut().enumerate() {
            let mut value_bits = MoltObject::none().bits();
            let done_bits = crate::molt_iter_next_unboxed_attached_body(
                py,
                iter_bits,
                crate::provenance::abi::expose_address(&raw mut value_bits),
            );
            if exception_pending(py) {
                dec_ref_bits(py, iter_bits);
                return false;
            }
            if is_truthy(py, obj_from_bits(done_bits)) {
                dec_ref_bits(py, iter_bits);
                return unpack_star_too_few(py, minimum, index);
            }
            *slot = value_bits;
        }
        let rest = list_from_iter_bits(py, iter_bits);
        dec_ref_bits(py, iter_bits);
        let Some(list_bits) = rest else {
            return false;
        };
        out[before] = list_bits;
        let Some(list_ptr) = obj_from_bits(list_bits).as_ptr() else {
            return false;
        };
        let rest_len = crate::builtins::containers::list_len(list_ptr);
        if rest_len < after {
            return unpack_star_too_few(py, minimum, before + rest_len);
        }
        let last = MoltObject::from_int(-1).bits();
        for slot in out[before + 1..].iter_mut().rev() {
            let item = crate::object::ops_list::molt_list_pop_attached_body(py, list_bits, last);
            if exception_pending(py) {
                return false;
            }
            *slot = item;
        }
        true
    }
}

unsafe fn dict_subclass_storage_bits(py: &PyToken<'_>, ptr: *mut u8) -> Result<Option<u64>, ()> {
    unsafe {
        let Some(slot) = crate::object::layout::dict_subclass_storage_slot(ptr) else {
            return Ok(None);
        };
        let current = *slot;
        if current != 0 {
            if obj_from_bits(current)
                .as_ptr()
                .is_some_and(|dict| object_type_id(dict) == TYPE_ID_DICT)
            {
                return Ok(Some(current));
            }
            raise_exception::<()>(py, BuiltinExc::SystemError, "invalid dict subclass backing");
            return Err(());
        }
        let dictionary = alloc_dict_with_pairs(py, &[]);
        if dictionary.is_null() {
            return Err(());
        }
        let bits = MoltObject::from_ptr(dictionary).bits();
        *slot = bits;
        crate::object::object_mark_has_ptrs(py, ptr);
        Ok(Some(bits))
    }
}

/// Dictionary admission distinguishes a non-dictionary from failed lazy storage.
/// Returned backing bits are borrowed from the original receiver. Completion
/// depends on the actual storage operation, never an admitted prior exception.
/// Exact dictionaries retain their boxed identity without registering it again.
pub(crate) fn dict_read_backing_bits(py: &PyToken<'_>, bits: u64) -> Result<Option<u64>, ()> {
    if obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_FROZENDICT })
    {
        Ok(Some(bits))
    } else {
        dict_backing_bits(py, bits)
    }
}

pub(crate) fn dict_backing_bits(py: &PyToken<'_>, bits: u64) -> Result<Option<u64>, ()> {
    let Some(ptr) = obj_from_bits(bits).as_ptr() else {
        return Ok(None);
    };
    unsafe {
        match object_type_id(ptr) {
            TYPE_ID_DICT => Ok(Some(bits)),
            TYPE_ID_OBJECT => dict_subclass_storage_bits(py, ptr),
            _ => Ok(None),
        }
    }
}

pub(crate) fn class_break_cycles(_py: &PyToken<'_>, bits: u64) {
    crate::gil_assert();
    let Some(ptr) = obj_from_bits(bits).as_ptr() else {
        return;
    };
    unsafe {
        if object_type_id(ptr) != TYPE_ID_TYPE {
            return;
        }
        assert!(
            super::class_storage::class_runtime_contents_empty(ptr),
            "class identity detached before callback-bearing contents retired"
        );
        let mut retired = super::heap_lifecycle::DetachedEdgeSink::terminal_with_capacities(
            super::class_storage::ClassReferenceSlot::ALL.len(),
            1,
        );
        for bits in super::class_storage::detach_class_references(
            ptr,
            super::class_storage::ClassReferenceRelease::Terminal,
        ) {
            retired.detach_if_heap(bits);
        }
        assert!(
            object_replace_class_edge(_py, ptr, 0, ClassEdgeOwnership::Owned),
            "class metaclass edge could not retire"
        );
        if let Some(fields) =
            molt_cpython_abi::bridge::GLOBAL_BRIDGE.clear_type_view_cycle_edges(bits)
        {
            retired.detach_resource(super::heap_lifecycle::DetachedResource::TypeProjection(
                fields,
            ));
        }
        retired.release_all(_py);
    }
}

pub(crate) fn tuple_from_isize_slice(_py: &PyToken<'_>, values: &[isize]) -> u64 {
    let mut elems = Vec::with_capacity(values.len());
    for &val in values {
        elems.push(MoltObject::from_int(val as i64).bits());
    }
    let ptr = alloc_tuple(_py, &elems);
    if ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

/// CPython protocol diagnostics use raw type-name byte precision. Resolve the
/// name only on the error path, without publishing a managed C type projection.
pub(crate) fn protocol_type_name(py: &PyToken<'_>, bits: u64, precision: usize) -> String {
    if let Some(ptr) = obj_from_bits(bits)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) == crate::TYPE_ID_FOREIGN })
    {
        let native = std::ptr::with_exposed_provenance_mut(unsafe {
            crate::object::foreign::foreign_ptr_from_obj(ptr)
        });
        return unsafe {
            molt_cpython_abi::api::typeobj::object_type_name_with_precision(native, precision)
        };
    }
    let name = crate::object::ops_format::format_class_name_bytes(type_of_bits(py, bits));
    molt_cpython_abi::api::typeobj::native_name_bytes_with_precision(&name, precision)
}

/// The binding of `__len__` failed in a truth test. `slot_nb_bool` treats it
/// as optional. A class without `__bool__` uses its length slot, which does not.
fn length_absent_after_bool(py: &PyToken<'_>, bits: u64) -> Result<(), ()> {
    use crate::builtins::attr::{DescriptorCallPolicy, descriptor_hook_result, has_special_method};
    let has_bool = molt_cpython_abi::api::errors::with_preserved_error(|| unsafe {
        has_special_method(py, bits, crate::NameId::DunderBool)
    });
    if has_bool != Ok(true) {
        return Err(());
    }
    descriptor_hook_result(py, Err(()), DescriptorCallPolicy::Optional).map(|_| ())
}

fn truthy_from_special(_py: &PyToken<'_>, obj: MoltObject) -> Result<bool, ()> {
    unsafe {
        {
            let call_bits = crate::builtins::attr::lookup_special_method(
                _py,
                obj.bits(),
                crate::NameId::DunderBool,
            )
            .into_result()?;
            if let Some(call_bits) = call_bits {
                let mut method = Some(molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                    _py.core_token(),
                    call_bits,
                ));
                let minor = runtime_target_minor(_py);
                if minor >= 14 && obj_from_bits(call_bits).is_none() {
                    drop(method);
                    let name = protocol_type_name(_py, obj.bits(), 200);
                    let _ = raise_exception::<u64>(
                        _py,
                        BuiltinExc::TypeError,
                        &format!("'{name}' cannot be interpreted as a boolean"),
                    );
                    return Err(());
                }
                let res_bits = call_callable0(_py, call_bits);
                let result = molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                    _py.core_token(),
                    res_bits,
                );
                // 3.14 closes the no-args callable before validating its result.
                // Earlier slot_nb_bool retains it until after result retirement.
                if minor >= 14 {
                    drop(method.take());
                }
                let outcome = if exception_pending(_py) {
                    Err(())
                } else if let Some(value) = obj_from_bits(res_bits).as_bool() {
                    Ok(value)
                } else {
                    let msg = crate::builtins::classes::slot_result_type_error(
                        _py,
                        molt_cpython_abi::slot_result::SlotResult::Bool,
                        obj.bits(),
                        res_bits,
                    );
                    let _ = crate::builtins::exceptions::raise_exception_bytes::<u64>(
                        _py,
                        BuiltinExc::TypeError,
                        &msg,
                    );
                    Err(())
                };
                // A native result observes the selected validation error. On
                // 3.12/3.13 the callable observes it after that result retires.
                drop(result);
                drop(method);
                return outcome;
            }
        }
        {
            let call_bits = match crate::builtins::attr::lookup_special_method(
                _py,
                obj.bits(),
                crate::NameId::DunderLen,
            )
            .into_result()
            {
                Ok(call_bits) => call_bits,
                Err(()) => return length_absent_after_bool(_py, obj.bits()).map(|()| true),
            };
            if let Some(call_bits) = call_bits {
                let method = molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                    _py.core_token(),
                    call_bits,
                );
                let res_bits = call_callable0(_py, call_bits);
                let result = molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                    _py.core_token(),
                    res_bits,
                );
                drop(method);
                if exception_pending(_py) {
                    return Err(());
                }
                let length = crate::object::ops_sys::coerce_length_result(_py, result);
                return length.map(|length| length != 0).ok_or(());
            }
        }
        Ok(true)
    }
}

/// Read a genuine native truth slot's explicit completion. The public bool
/// runtime entry retains its established false failure sentinel; typed truth
/// consumers use this status before retiring their owned result.
pub(crate) unsafe fn native_truth_value(py: &PyToken<'_>, ptr: *mut u8) -> Result<bool, ()> {
    let native = core::ptr::with_exposed_provenance_mut(unsafe {
        crate::object::foreign::foreign_ptr_from_obj(ptr)
    });
    let truth = unsafe { molt_cpython_abi::api::object::PyObject_IsTrue(native) };
    if truth < 0 {
        crate::cpython_abi_hooks::propagate_native_failure(py, "object truth inquiry");
        Err(())
    } else {
        Ok(truth != 0)
    }
}

/// Runtime boolean ABI lowers failure to false; the pending error remains
/// owned by the canonical producer. Callers needing status use truth_value.
pub(crate) fn is_truthy(py: &PyToken<'_>, obj: MoltObject) -> bool {
    truth_value(py, obj).unwrap_or(false)
}

pub(crate) fn truth_value(_py: &PyToken<'_>, obj: MoltObject) -> Result<bool, ()> {
    if obj.is_none() {
        return Ok(false);
    }
    if let Some(b) = obj.as_bool() {
        return Ok(b);
    }
    if let Some(ptr) = obj.as_ptr()
        && !ptr.is_null()
    {
        unsafe {
            if object_type_id(ptr) == crate::TYPE_ID_FOREIGN {
                // Foreign wrappers have no managed class edge. Their native
                // type owns nb_bool / mp_length / sq_length through the same
                // ABI inquiry used when the object is observed directly in C.
                return native_truth_value(_py, ptr);
            }
            if !crate::object::iterable::builtin_receiver(_py, ptr) {
                return truthy_from_special(_py, obj);
            }
        }
    }
    if let Some(i) = to_i64(obj) {
        return Ok(i != 0);
    }
    if let Some(f) = as_float_extended(obj) {
        return Ok(f != 0.0);
    }
    if let Some(big) = to_bigint(obj) {
        return Ok(!big.is_zero());
    }
    if let Some(ptr) = obj.as_ptr() {
        if ptr.is_null() {
            return Ok(false);
        }
        unsafe {
            let type_id = object_type_id(ptr);
            if type_id == TYPE_ID_STRING {
                return Ok(string_len(ptr) > 0);
            }
            if type_id == TYPE_ID_BYTES {
                return Ok(bytes_len(ptr) > 0);
            }
            if type_id == TYPE_ID_COMPLEX {
                let value = complex_parts(ptr);
                return Ok(value.re != 0.0 || value.im != 0.0);
            }
            if type_id == TYPE_ID_BYTEARRAY {
                return Ok(bytes_len(ptr) > 0);
            }
            if matches!(type_id, TYPE_ID_LIST | TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL)
                && crate::object::iterable::builtin_receiver(_py, ptr)
            {
                return Ok(list_len(ptr) > 0);
            }
            if type_id == TYPE_ID_TUPLE {
                return Ok(tuple_len(ptr) > 0);
            }
            if is_dict_storage_type(type_id) {
                return Ok(dict_len(ptr) > 0);
            }
            if type_id == TYPE_ID_SET {
                return Ok(set_len(ptr) > 0);
            }
            if type_id == TYPE_ID_FROZENSET {
                return Ok(set_len(ptr) > 0);
            }
            if type_id == TYPE_ID_BUFFER2D {
                let buf_ptr = buffer2d_ptr(ptr);
                if buf_ptr.is_null() {
                    return Ok(false);
                }
                let buf = &*buf_ptr;
                return Ok(buf.rows.saturating_mul(buf.cols) > 0);
            }
            if type_id == TYPE_ID_DICT_KEYS_VIEW
                || type_id == TYPE_ID_DICT_VALUES_VIEW
                || type_id == TYPE_ID_DICT_ITEMS_VIEW
            {
                return Ok(dict_view_len(ptr) > 0);
            }
            if type_id == TYPE_ID_RANGE {
                let Some((start, stop, step)) = range_components_bigint(ptr) else {
                    return Ok(false);
                };
                let len = range_len_bigint(&start, &stop, &step);
                return Ok(!len.is_zero());
            }
            if type_id == TYPE_ID_ITER {
                return Ok(true);
            }
            if type_id == TYPE_ID_GENERATOR {
                return Ok(true);
            }
            if type_id == TYPE_ID_ASYNC_GENERATOR {
                return Ok(true);
            }
            if type_id == TYPE_ID_ENUMERATE {
                return Ok(true);
            }
            if type_id == TYPE_ID_CALL_ITER
                || type_id == TYPE_ID_REVERSED
                || type_id == TYPE_ID_ZIP
                || type_id == TYPE_ID_MAP
                || type_id == TYPE_ID_FILTER
            {
                return Ok(true);
            }
            if type_id == TYPE_ID_SLICE {
                return Ok(true);
            }
            if type_id == TYPE_ID_FILE_HANDLE {
                return Ok(true);
            }
            if crate::object::heap_kind_has_class_shape(type_id) {
                return truthy_from_special(_py, obj);
            }
            return Ok(true);
        }
    }
    Ok(false)
}

fn union_type_display_name(_py: &PyToken<'_>) -> &'static str {
    if runtime_target_minor(_py) >= 14 {
        "types.Union"
    } else {
        "types.UnionType"
    }
}

pub(crate) fn type_name(_py: &PyToken<'_>, obj: MoltObject) -> Cow<'static, str> {
    if obj.is_int() {
        return Cow::Borrowed("int");
    }
    if obj.is_float() {
        return Cow::Borrowed("float");
    }
    if obj.is_bool() {
        return Cow::Borrowed("bool");
    }
    if obj.is_none() {
        return Cow::Borrowed("NoneType");
    }
    if let Some(ptr) = obj.as_ptr() {
        unsafe {
            if !crate::object::iterable::builtin_receiver(_py, ptr) {
                return Cow::Owned(crate::builtins::classes::class_tp_name_text(
                    _py,
                    type_of_bits(_py, obj.bits()),
                ));
            }
            return match object_type_id(ptr) {
                TYPE_ID_FLOAT => Cow::Borrowed("float"),
                TYPE_ID_STRING => Cow::Borrowed("str"),
                TYPE_ID_BYTES => Cow::Borrowed("bytes"),
                TYPE_ID_BYTEARRAY => Cow::Borrowed("bytearray"),
                TYPE_ID_LIST | TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL => Cow::Borrowed("list"),
                TYPE_ID_TUPLE => Cow::Borrowed("tuple"),
                TYPE_ID_DICT => Cow::Borrowed("dict"),
                TYPE_ID_FROZENDICT => Cow::Borrowed(crate::builtins::classes::FROZENDICT_NAME),
                TYPE_ID_DICT_KEYS_VIEW => Cow::Borrowed("dict_keys"),
                TYPE_ID_DICT_VALUES_VIEW => Cow::Borrowed("dict_values"),
                TYPE_ID_DICT_ITEMS_VIEW => Cow::Borrowed("dict_items"),
                TYPE_ID_SET => Cow::Borrowed("set"),
                TYPE_ID_FROZENSET => Cow::Borrowed("frozenset"),
                TYPE_ID_BIGINT => Cow::Borrowed("int"),
                TYPE_ID_COMPLEX => Cow::Borrowed("complex"),
                TYPE_ID_RANGE => Cow::Borrowed("range"),
                TYPE_ID_SLICE => Cow::Borrowed("slice"),
                TYPE_ID_MEMORYVIEW => Cow::Borrowed("memoryview"),
                TYPE_ID_NOT_IMPLEMENTED => Cow::Borrowed("NotImplementedType"),
                TYPE_ID_ELLIPSIS => Cow::Borrowed("ellipsis"),
                TYPE_ID_EXCEPTION => Cow::Borrowed("Exception"),

                TYPE_ID_BUFFER2D => Cow::Borrowed("buffer2d"),
                TYPE_ID_FILE_HANDLE => Cow::Owned(crate::builtins::classes::class_tp_name_text(
                    _py,
                    type_of_bits(_py, obj.bits()),
                )),
                TYPE_ID_FUNCTION => Cow::Owned(crate::builtins::classes::class_tp_name_text(
                    _py,
                    type_of_bits(_py, obj.bits()),
                )),
                TYPE_ID_BOUND_METHOD => Cow::Borrowed("method"),
                TYPE_ID_CODE => Cow::Borrowed("code"),
                TYPE_ID_MODULE => Cow::Borrowed("module"),
                TYPE_ID_TYPE => Cow::Borrowed("type"),
                crate::TYPE_ID_LAZY_IMPORT => Cow::Borrowed("lazy_import"),
                TYPE_ID_GENERIC_ALIAS => Cow::Borrowed("types.GenericAlias"),
                TYPE_ID_UNION => Cow::Borrowed(union_type_display_name(_py)),
                TYPE_ID_GENERATOR => Cow::Borrowed("generator"),
                TYPE_ID_ASYNC_GENERATOR => Cow::Borrowed("async_generator"),
                TYPE_ID_ENUMERATE => Cow::Borrowed("enumerate"),
                TYPE_ID_ITER => Cow::Owned(crate::builtins::classes::class_tp_name_text(
                    _py,
                    type_of_bits(_py, obj.bits()),
                )),
                TYPE_ID_CALL_ITER => Cow::Borrowed("callable_iterator"),
                TYPE_ID_REVERSED => Cow::Owned(crate::builtins::classes::class_tp_name_text(
                    _py,
                    type_of_bits(_py, obj.bits()),
                )),
                TYPE_ID_ZIP => Cow::Borrowed("zip"),
                TYPE_ID_MAP => Cow::Borrowed("map"),
                TYPE_ID_FILTER => Cow::Borrowed("filter"),
                TYPE_ID_NATIVE_HANDLE => Cow::Borrowed("native_handle"),
                crate::TYPE_ID_FOREIGN => {
                    // Honest type name: the wrapped C object's `tp_name`.
                    let c_ptr = crate::object::foreign::foreign_ptr_from_obj(ptr);
                    let name_ptr = molt_cpython_abi::bridge::molt_foreign_type_name(c_ptr);
                    if name_ptr.is_null() {
                        Cow::Borrowed("foreign_object")
                    } else {
                        Cow::Owned(
                            std::ffi::CStr::from_ptr(name_ptr)
                                .to_string_lossy()
                                .into_owned(),
                        )
                    }
                }
                TYPE_ID_CLASSMETHOD => Cow::Borrowed("classmethod"),
                TYPE_ID_STATICMETHOD => Cow::Borrowed("staticmethod"),
                TYPE_ID_PROPERTY => Cow::Borrowed("property"),
                TYPE_ID_SUPER => Cow::Borrowed("super"),
                TYPE_ID_OBJECT => Cow::Owned(crate::builtins::classes::class_tp_name_text(
                    _py,
                    type_of_bits(_py, obj.bits()),
                )),
                _ => {
                    // For unknown type_ids (custom class instances that aren't
                    // TYPE_ID_OBJECT), try to resolve the class name via
                    // type_of_bits. Falls back to "object" if lookup fails.
                    let class_bits = type_of_bits(_py, obj.bits());
                    let name = crate::builtins::classes::class_tp_name_text(_py, class_bits);
                    if name != "<class>" {
                        Cow::Owned(name)
                    } else {
                        Cow::Borrowed("object")
                    }
                }
            };
        }
    }
    Cow::Borrowed("object")
}

/// Outlined class definition helper.  Replaces the multi-op inline sequence
/// (`class_new` + `class_set_base` + N x `set_attr_generic_obj` +
/// `class_apply_set_name` + `__init_subclass__` dispatch) with one
/// constructor that also owns its initial layout version.
///
/// # Safety
///
/// `bases_ptr_bits` must encode `nbases` entries when `nbases > 0`, and
/// `attrs_ptr_bits` must encode `nattrs * 2` entries when `nattrs > 0`.
unsafe fn install_guarded_class_namespace(
    _py: &PyToken<'_>,
    class_bits: u64,
    name_bits: u64,
    attrs: &[u64],
    layout_size: i64,
) -> bool {
    let Some(class_ptr) = obj_from_bits(class_bits).as_ptr() else {
        return false;
    };
    let dict_bits = unsafe { crate::class_dict_bits(class_ptr) };
    let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
        return false;
    };
    for pair in attrs.as_chunks::<2>().0 {
        if !unsafe { crate::dict_set_in_place(_py, dict_ptr, pair[0], pair[1]) } {
            return false;
        }
    }
    let size_obj = MoltObject::from_int(layout_size).bits();
    let layout_attr = crate::NameId::DunderMoltLayoutSize.bits(_py);
    let completed = unsafe { crate::dict_set_in_place(_py, dict_ptr, layout_attr, size_obj) };
    crate::dec_ref_bits(_py, size_obj);
    completed
        && unsafe {
            crate::builtins::types::class_finalize_namespace_metadata(_py, class_ptr, name_bits)
        }
}

/// Build and publish a class from raw base and namespace arrays.
///
/// # Safety
///
/// `bases_ptr_bits` must encode `nbases` entries when `nbases > 0`, and
/// `attrs_ptr_bits` must encode `nattrs * 2` entries when `nattrs > 0`.
#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) unsafe fn molt_guarded_class_def_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: u64,
    bases_ptr_bits: u64,
    nbases: u64,
    attrs_ptr_bits: u64,
    nattrs: u64,
    layout_size: i64,
    layout_version: i64,
    flags: u64,
) -> u64 {
    use crate::builtins::types::{
        molt_class_apply_set_name_attached_body, molt_class_new_attached_body,
        molt_class_set_base_attached_body,
    };
    use molt_obj_model::MoltObject;

    let none = MoltObject::none().bits();
    let Ok(nb) = usize::try_from(nbases) else {
        return crate::with_attached_entry_nopanic!(_py, _py, {
            {
                crate::record_memory_error_without_allocation(_py);
                MoltObject::none().bits()
            }
        });
    };
    let Ok(na) = usize::try_from(nattrs) else {
        return crate::with_attached_entry_nopanic!(_py, _py, {
            {
                crate::record_memory_error_without_allocation(_py);
                MoltObject::none().bits()
            }
        });
    };
    let Some(attr_slots) = na.checked_mul(2) else {
        return crate::with_attached_entry_nopanic!(_py, _py, {
            {
                crate::record_memory_error_without_allocation(_py);
                MoltObject::none().bits()
            }
        });
    };
    let bases_ptr = if nb == 0 {
        std::ptr::null()
    } else {
        let Some(ptr) = crate::provenance::abi::const_ptr::<u64>(bases_ptr_bits) else {
            return crate::with_attached_entry_nopanic!(_py, _py, {
                {
                    crate::record_memory_error_without_allocation(_py);
                    MoltObject::none().bits()
                }
            });
        };
        if ptr.is_null() {
            return crate::with_attached_entry_nopanic!(_py, _py, {
                raise_exception::<u64>(_py, BuiltinExc::RuntimeError, "class base pointer is null")
            });
        }
        ptr
    };
    let attrs_ptr = if attr_slots == 0 {
        std::ptr::null()
    } else {
        let Some(ptr) = crate::provenance::abi::const_ptr::<u64>(attrs_ptr_bits) else {
            return crate::with_attached_entry_nopanic!(_py, _py, {
                {
                    crate::record_memory_error_without_allocation(_py);
                    MoltObject::none().bits()
                }
            });
        };
        if ptr.is_null() {
            return crate::with_attached_entry_nopanic!(_py, _py, {
                raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "class attribute pointer is null",
                )
            });
        }
        ptr
    };
    let Some(bases) = (unsafe { crate::provenance::abi::slice(bases_ptr, nbases) }) else {
        return crate::with_attached_entry_nopanic!(_py, _py, {
            raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "class base range is invalid for the active target",
            )
        });
    };
    let attr_slots_bits =
        u64::try_from(attr_slots).expect("usize is no wider than Molt's u64 runtime ABI word");
    let Some(attrs) = (unsafe { crate::provenance::abi::slice(attrs_ptr, attr_slots_bits) }) else {
        return crate::with_attached_entry_nopanic!(_py, _py, {
            raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "class attribute range is invalid for the active target",
            )
        });
    };
    let bases_vec = bases.to_vec();
    let attrs_vec = attrs.to_vec();
    let debug_class_def = runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_CLASS_DEF);
    let class_bits = molt_class_new_attached_body(_py, name_bits);
    if class_bits == none {
        return class_bits;
    }
    let class_ptr = obj_from_bits(class_bits)
        .as_ptr()
        .expect("class allocator returns a class");
    let mut class_owner = crate::PtrDropGuard::new(_py, class_ptr);
    if (flags & 1) != 0 && nb > 0 {
        if nb == 1 {
            molt_class_set_base_attached_body(_py, class_bits, bases_vec[0]);
        } else {
            crate::with_attached_entry_nopanic!(_py, _py, {
                let tuple_ptr = crate::object::builders::alloc_tuple(_py, &bases_vec);
                if !tuple_ptr.is_null() {
                    let tuple_bits = MoltObject::from_ptr(tuple_ptr).bits();
                    molt_class_set_base_attached_body(_py, class_bits, tuple_bits);
                    crate::dec_ref_bits(_py, tuple_bits);
                }
            });
        }
    }

    let namespace_ok = crate::with_attached_entry_nopanic!(_py, _py, {
        !exception_pending(_py)
            && unsafe {
                install_guarded_class_namespace(_py, class_bits, name_bits, &attrs_vec, layout_size)
            }
    });
    if !namespace_ok {
        return MoltObject::none().bits();
    }

    let sealed = crate::with_attached_entry_nopanic!(_py, _py, {
        obj_from_bits(class_bits)
            .as_ptr()
            .is_some_and(|class_ptr| unsafe {
                crate::object::class_finish_definition(_py, class_ptr).is_ok()
            })
    });
    if !sealed {
        return none;
    }
    // Seal the compiler's version before exposing the class to Python.
    // A callback that writes this class or a base advances the version.
    // Publishing the initial floor afterwards could absorb that mutation.
    let version_initialized = crate::with_attached_entry_nopanic!(_py, _py, {
        if layout_version < 0 {
            let _ =
                raise_exception::<u64>(_py, BuiltinExc::TypeError, "layout version must be int");
            false
        } else {
            unsafe { crate::class_set_layout_version_bits(class_ptr, layout_version as u64) };
            crate::bump_type_version();
            !exception_pending(_py)
        }
    });
    if !version_initialized {
        return none;
    }
    if debug_class_def {
        eprintln!("molt class_def before apply_set_name");
    }
    molt_class_apply_set_name_attached_body(_py, class_bits);
    if crate::with_attached_entry_nopanic!(_py, _py, { exception_pending(_py) }) {
        return none;
    }
    if debug_class_def {
        eprintln!("molt class_def after apply_set_name");
    }

    if nb > 0 {
        let init_subclass_ok = crate::with_attached_entry_nopanic!(_py, _py, {
            if debug_class_def {
                let class_name = string_obj_to_owned(obj_from_bits(name_bits))
                    .unwrap_or_else(|| "<class>".to_string());
                eprintln!(
                    "molt class_def init_subclass name={} nbases={} nattrs={} flags={}",
                    class_name, nb, na, flags
                );
                for pair in attrs_vec.as_chunks::<2>().0 {
                    eprintln!(
                        "molt class_def attr key_type={} val_type={} val_bits=0x{:x}",
                        type_name(_py, obj_from_bits(pair[0])),
                        type_name(_py, obj_from_bits(pair[1])),
                        pair[1]
                    );
                }
            }
            if debug_class_def {
                eprintln!("molt class_def before init_subclass dispatch");
            }
            let ok = unsafe {
                crate::call::bind::dispatch_init_subclass_hooks(_py, class_bits, &[], &[])
            };
            if debug_class_def {
                eprintln!("molt class_def after init_subclass dispatch");
            }
            ok
        });
        if !init_subclass_ok {
            return MoltObject::none().bits();
        }
    }

    class_owner.release();
    class_bits
}

/// The boxed namespace form of the same proved-layout class constructor.
/// The body dict stays authoritative; compiler layout attributes never leak
/// into an alias of locals(). Custom prepared mappings use their metaclass.
pub(crate) fn molt_class_def_namespace_attached_body(
    _py: &crate::PyToken<'_>,
    name: u64,
    bases: u64,
    namespace: u64,
    layout_attrs: u64,
    size: u64,
    version: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let tuple = |bits| {
            obj_from_bits(bits)
                .as_ptr()
                .filter(|ptr| unsafe { object_type_id(*ptr) == TYPE_ID_TUPLE })
        };
        let Some((bases, namespace, extra, size, version)) = tuple(bases).and_then(|bases| {
            let namespace = obj_from_bits(namespace)
                .as_ptr()
                .filter(|ptr| unsafe { object_type_id(*ptr) == TYPE_ID_DICT })?;
            let extra = tuple(layout_attrs)?;
            Some((
                bases,
                namespace,
                extra,
                to_i64(obj_from_bits(size))?,
                to_i64(obj_from_bits(version))?,
            ))
        }) else {
            return raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                "invalid proved class namespace transport",
            );
        };
        let bases = unsafe { crate::object::seq_access::pin_tuple(py, bases) }
            .expect("validated class base tuple");
        let extra = unsafe { crate::object::seq_access::pin_tuple(py, extra) }
            .expect("validated class layout tuple");
        if !extra.len().is_multiple_of(2) || size < 0 || version < 0 {
            return raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                "invalid proved class layout transport",
            );
        }
        let Some(capacity) = unsafe { dict_len(namespace) }
            .checked_mul(2)
            .and_then(|count| count.checked_add(extra.len()))
        else {
            crate::record_memory_error_without_allocation(py);
            return MoltObject::none().bits();
        };
        let mut attrs = Vec::new();
        if attrs.try_reserve_exact(capacity).is_err() {
            crate::record_memory_error_without_allocation(py);
            return MoltObject::none().bits();
        }
        // Pin the final namespace before any class allocation or hook can
        // mutate it. No backing borrow survives a Python callback.
        for row in unsafe { dict_entries(namespace) }
            .iter()
            .filter(|row| row.hash.is_some())
        {
            for bits in [row.key, row.value] {
                inc_ref_bits(py, bits);
                attrs.push(bits);
            }
        }
        for &bits in extra.iter() {
            inc_ref_bits(py, bits);
            attrs.push(bits);
        }
        let result = unsafe {
            molt_guarded_class_def_attached_body(
                py,
                name,
                crate::provenance::abi::expose_address(bases.as_ptr()),
                bases.len() as u64,
                crate::provenance::abi::expose_address(attrs.as_ptr()),
                (attrs.len() / 2) as u64,
                size,
                version,
                u64::from(!bases.is_empty()),
            )
        };
        crate::builtins::exceptions::with_saved_raised_exception(py, || {
            for bits in attrs {
                dec_ref_bits(py, bits);
            }
            true
        });
        result
    })
}

/// Build an f-string from interleaved literal and value parts in a single call.
///
/// The parts array contains `(is_literal, value)` pairs as consecutive u64s:
/// - If `is_literal` is truthy: `value` is already a string (use directly)
/// - If `is_literal` is falsy: `value` needs conversion via `str()`
///
/// This consolidates the multi-op f-string assembly (N const_str + N string_format
/// + tuple_new + string_join) into a single runtime call.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub(crate) fn molt_fstring_build_attached_body(
    _py: &crate::PyToken<'_>,
    parts_ptr: *const u64,
    n_parts: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(n) = crate::provenance::abi::address(n_parts) else {
            return {
                crate::record_memory_error_without_allocation(_py);
                crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
            };
        };
        if n == 0 {
            let ptr = alloc_string(_py, &[]);
            return if ptr.is_null() {
                MoltObject::none().bits()
            } else {
                MoltObject::from_ptr(ptr).bits()
            };
        }
        if parts_ptr.is_null() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::RuntimeError,
                "f-string parts pointer is null",
            );
        }
        let Some(pair_slots) = n.checked_mul(2) else {
            return {
                crate::record_memory_error_without_allocation(_py);
                crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
            };
        };
        let pair_slots_bits =
            u64::try_from(pair_slots).expect("usize is no wider than Molt's u64 runtime ABI word");
        let Some(raw_parts) =
            (unsafe { crate::provenance::abi::slice(parts_ptr, pair_slots_bits) })
        else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::RuntimeError,
                "f-string parts pointer is invalid",
            );
        };

        // One part per pair. An inline int value is formatted into stack
        // storage, so it allocates no intermediate str; any other value
        // converts via str(). Up to STACK_PARTS parts need no heap vector.
        #[derive(Clone, Copy)]
        enum Part {
            Borrowed(u64),
            Owned(u64),
            Digits { start: u16, len: u8 },
        }
        const STACK_PARTS: usize = 16;
        const INT_BYTES: usize = 24;
        const DIGIT_BYTES: usize = INT_BYTES * 8;
        let memory_error = || {
            crate::record_memory_error_without_allocation(_py);
            crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
        };
        let release = |parts: &[Part]| {
            for part in parts {
                if let Part::Owned(bits) = *part {
                    dec_ref_bits(_py, bits);
                }
            }
        };
        let string_ptr = |bits: u64| {
            obj_from_bits(bits)
                .as_ptr()
                .filter(|&ptr| unsafe { object_type_id(ptr) } == TYPE_ID_STRING)
        };
        let mut stack_parts = [Part::Borrowed(0); STACK_PARTS];
        let mut heap_parts: Vec<Part> = Vec::new();
        let parts: &mut [Part] = if n <= STACK_PARTS {
            &mut stack_parts[..n]
        } else {
            if heap_parts.try_reserve_exact(n).is_err() {
                return memory_error();
            }
            heap_parts.resize(n, Part::Borrowed(0));
            &mut heap_parts
        };
        let mut digits = [0u8; DIGIT_BYTES];
        let mut digits_used = 0usize;
        let mut total_len: usize = 0;

        for (index, pair) in raw_parts.as_chunks::<2>().0.iter().enumerate() {
            let value_bits = pair[1];
            let part = if pair[0] != 0 {
                // Literal: already a string, borrowed.
                Part::Borrowed(value_bits)
            } else if let Some(value) = obj_from_bits(value_bits)
                .as_int()
                .filter(|_| digits_used + INT_BYTES <= DIGIT_BYTES)
            {
                let mut buf = [0u8; INT_BYTES];
                let text = super::ops_convert::int_to_stack_str(value, &mut buf);
                digits[digits_used..digits_used + text.len()].copy_from_slice(text);
                let part = Part::Digits {
                    start: digits_used as u16,
                    len: text.len() as u8,
                };
                digits_used += text.len();
                part
            } else {
                let converted = molt_str_from_obj_attached_body(_py, value_bits);
                if obj_from_bits(converted).is_none() && exception_pending(_py) {
                    release(&parts[..index]);
                    return MoltObject::none().bits();
                }
                Part::Owned(converted)
            };
            let len = match part {
                Part::Digits { len, .. } => usize::from(len),
                Part::Borrowed(bits) | Part::Owned(bits) => {
                    string_ptr(bits).map_or(0, |ptr| unsafe { string_len(ptr) })
                }
            };
            let Some(next_len) = total_len.checked_add(len) else {
                crate::record_memory_error_without_allocation(_py);
                release(&parts[..index]);
                release(&[part]);
                return MoltObject::none().bits();
            };
            total_len = next_len;
            parts[index] = part;
        }

        // Single part: return it directly.
        if let [only] = *parts {
            return match only {
                Part::Borrowed(bits) => {
                    inc_ref_bits(_py, bits);
                    bits
                }
                Part::Owned(bits) => bits,
                Part::Digits { start, len } => {
                    let start = usize::from(start);
                    let ptr = alloc_string(_py, &digits[start..start + usize::from(len)]);
                    if ptr.is_null() {
                        MoltObject::none().bits()
                    } else {
                        MoltObject::from_ptr(ptr).bits()
                    }
                }
            };
        }

        // Allocate the result once and copy every part into it.
        let out_ptr = alloc_inline_bytes_with_len(_py, total_len, InlineBytesKind::String);
        if out_ptr.is_null() {
            release(parts);
            return MoltObject::none().bits();
        }
        unsafe {
            let out = std::slice::from_raw_parts_mut(
                super::layout::InlineBytesStorage::data(out_ptr),
                total_len,
            );
            let mut offset = 0;
            for part in parts.iter() {
                let bytes = match *part {
                    Part::Digits { start, len } => {
                        let start = usize::from(start);
                        &digits[start..start + usize::from(len)]
                    }
                    Part::Borrowed(bits) | Part::Owned(bits) => match string_ptr(bits) {
                        Some(ptr) => std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)),
                        None => &[],
                    },
                };
                out[offset..offset + bytes.len()].copy_from_slice(bytes);
                offset += bytes.len();
            }
        }
        release(parts);
        MoltObject::from_ptr(out_ptr).bits()
    })
}

/// Returns a list element WITHOUT incrementing the refcount.
/// The list holds the element alive. This mirrors CPython's
/// `PyList_GetItem()` borrowed-reference semantics.
pub(crate) fn molt_list_getitem_borrowed_attached_body(
    _py: &crate::PyToken<'_>,
    list_bits: u64,
    index_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(list_bits);
        let Some(ptr) = obj.as_ptr() else {
            return 0;
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_LIST {
                return 0;
            }
            let Some(idx) = index_i64_integral_bits(index_bits) else {
                return 0;
            };
            let len = list_len(ptr) as i64;
            let mut i = idx;
            if i < 0 {
                i += len;
            }
            if i < 0 || i >= len {
                return 0;
            }
            // Borrowed: do NOT inc_ref. The runtime GIL keeps the list and
            // element alive after the scoped backing read returns.
            crate::object::seq_access::item(ptr, i as usize).unwrap_or(0)
        }
    })
}

/// Returns a tuple element WITHOUT incrementing the refcount.
/// The tuple holds the element alive. This mirrors CPython's
/// `PyTuple_GetItem()` borrowed-reference semantics.
pub(crate) fn molt_tuple_getitem_borrowed_attached_body(
    _py: &crate::PyToken<'_>,
    tuple_bits: u64,
    index_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(tuple_bits);
        let Some(ptr) = obj.as_ptr() else {
            return 0;
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_TUPLE {
                return 0;
            }
            let Some(idx) = index_i64_integral_bits(index_bits) else {
                return 0;
            };
            let len = tuple_len(ptr) as i64;
            let mut i = idx;
            if i < 0 {
                i += len;
            }
            if i < 0 || i >= len {
                return 0;
            }
            // Borrowed: do NOT inc_ref.
            crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| {
                items.get(i as usize).copied().unwrap_or(0)
            })
            .unwrap_or(0)
        }
    })
}

include!("../attached_exports_generated/object/ops.rs");
