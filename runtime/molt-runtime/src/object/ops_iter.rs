//! Iterator and range operations — extracted from ops.rs for tree-shaking.
//!
//! Each `pub extern "C" fn molt_iter_*` / `molt_range_*` / `molt_enumerate_*`
//! etc. is a separate linker symbol so that `wasm-ld --gc-sections` can drop
//! unused entries.

use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::object::iterable::{IterationExhaustion, SpecialIterationKind, SpecialIterationStep};
use crate::object::memoryview::memoryview_prepare_iter;
use crate::object::molt_vec::MoltVec;
use crate::object::seq_access::{initial_result_cache, result_step_target};
use crate::object::{
    ObjectAuxPreselection, dec_ref_ptr, inc_ref_ptr, object_init_task_unpublished,
};
use crate::runtime_flags::{self, RuntimeFlag};
use crate::*;
use molt_codegen_abi::{
    AnextDefaultPayload, AnextDefaultPhase, CallIterPayload, DictionaryViewKind, EnumeratePayload,
    FilterPayload, HashIteratorState, ITER_EXHAUSTED, ITER_PAYLOAD_BYTES, MapPayload,
    WeakIteratorPhase, WeakIteratorState, WeakOrderCursor, ZipPayload,
};
use molt_obj_model::MoltObject;
use molt_runtime_core::result_cache::ResultCacheKind;
use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};

use super::layout::{iter_pair_slot, iter_set_target_bits};
use super::ops::{
    alloc_range_from_bigints, dict_read_backing_bits, eq_bool_from_bits, list_from_iter_bits,
    range_components_bigint, range_components_i64, range_index_for_candidate, range_len_bigint,
    range_len_i128, range_lookup_candidate, range_value_at_index_i64,
};

pub(crate) fn molt_range_new_attached_body(
    _py: &crate::PyToken<'_>,
    start_bits: u64,
    stop_bits: u64,
    step_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // Inline-int bounds, the common call, are already canonical ints:
        // no conversion and no error text unless the step is zero.
        if let Some(step) = inline_int_bounds(start_bits, stop_bits, step_bits) {
            if step == 0 {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "range() arg 3 must not be zero",
                );
            }
            let ptr = alloc_range(_py, start_bits, stop_bits, step_bits);
            return if ptr.is_null() {
                MoltObject::none().bits()
            } else {
                MoltObject::from_ptr(ptr).bits()
            };
        }
        // Every producer converts the bounds with `operator.index` first
        // (the catalog row's `"index"` conversion), so each one is an exact
        // int, inline or big. No bool, subclass or `__index__` object
        // reaches here.
        let bound = |bits: u64, operand: &'static str| match obj_from_bits(bits).as_int() {
            Some(value) => BigInt::from(value),
            None => match bigint_ptr_from_bits(bits) {
                Some(ptr) => unsafe { bigint_ref(ptr) }.clone(),
                None => fatal_range_operand_contract(operand),
            },
        };
        let (start, stop, step) = (
            bound(start_bits, "start"),
            bound(stop_bits, "stop"),
            bound(step_bits, "step"),
        );
        if step.is_zero() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::ValueError,
                "range() arg 3 must not be zero",
            );
        }
        alloc_range_from_bigints(_py, start, stop, step)
    })
}

/// A `range_new` operand that is not an exact int: a producer skipped the
/// catalog row's `operator.index` conversion. No Python program can reach
/// this, so it is an internal contract failure, not a `TypeError`.
#[cold]
#[inline(never)]
fn fatal_range_operand_contract(operand: &str) -> ! {
    eprintln!(
        "molt fatal: molt_range_new received a {operand} operand that is not an exact int; \
         its producer must convert it with operator.index"
    );
    std::process::abort()
}

/// The step of a `range` whose three bounds are all inline ints, else None.
#[inline]
fn inline_int_bounds(start_bits: u64, stop_bits: u64, step_bits: u64) -> Option<i64> {
    obj_from_bits(start_bits).as_int()?;
    obj_from_bits(stop_bits).as_int()?;
    obj_from_bits(step_bits).as_int()
}

pub(crate) fn molt_list_from_range_attached_body(
    _py: &crate::PyToken<'_>,
    start_bits: u64,
    stop_bits: u64,
    step_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // Inline-int bounds: every value is an inline int, so the list is
        // compact int storage filled in place, with no range object, no
        // boxing and no temporary vector. `start + i * step` stays between
        // the bounds, which fit the inline window, so it cannot overflow.
        if let Some(step) = inline_int_bounds(start_bits, stop_bits, step_bits) {
            if step == 0 {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "range() arg 3 must not be zero",
                );
            }
            let start = obj_from_bits(start_bits).as_int_unchecked();
            let stop = obj_from_bits(stop_bits).as_int_unchecked();
            let len = range_len_i128(start, stop, step).max(0) as usize;
            return match crate::object::builders::alloc_list_int_from_raw_iter(_py, len, |index| {
                start + index as i64 * step
            }) {
                Ok(ptr) => MoltObject::from_ptr(ptr).bits(),
                Err(bits) => bits,
            };
        }
        let range_bits = molt_range_new_attached_body(_py, start_bits, stop_bits, step_bits);
        if obj_from_bits(range_bits).is_none() {
            return MoltObject::none().bits();
        }
        let Some(range_ptr) = obj_from_bits(range_bits).as_ptr() else {
            dec_ref_bits(_py, range_bits);
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(range_ptr) != TYPE_ID_RANGE {
                dec_ref_bits(_py, range_bits);
                return MoltObject::none().bits();
            }
            if let Some((start, stop, step)) = range_components_i64(range_ptr) {
                let len = range_len_i128(start, stop, step);
                if len <= 0 {
                    dec_ref_bits(_py, range_bits);
                    let list_ptr = alloc_list(_py, &[]);
                    return if list_ptr.is_null() {
                        MoltObject::none().bits()
                    } else {
                        MoltObject::from_ptr(list_ptr).bits()
                    };
                }
                if len <= usize::MAX as i128 {
                    let len_usize = len as usize;
                    let mut out = Vec::with_capacity(len_usize);
                    let mut cur = start;
                    for idx in 0..len_usize {
                        // Full-range boxing: a range value outside the inline
                        // window is a heap int, which `from_int` would truncate.
                        out.push(int_bits_from_i64(_py, cur));
                        if idx + 1 < len_usize {
                            let Some(next) = cur.checked_add(step) else {
                                for &bits in &out {
                                    dec_ref_bits(_py, bits);
                                }
                                let out_bits = list_from_iter_bits(_py, range_bits)
                                    .unwrap_or_else(|| MoltObject::none().bits());
                                dec_ref_bits(_py, range_bits);
                                return out_bits;
                            };
                            cur = next;
                        }
                    }
                    dec_ref_bits(_py, range_bits);
                    let list_ptr = alloc_list(_py, out.as_slice());
                    for &bits in &out {
                        dec_ref_bits(_py, bits);
                    }
                    return if list_ptr.is_null() {
                        MoltObject::none().bits()
                    } else {
                        MoltObject::from_ptr(list_ptr).bits()
                    };
                }
            }
            let out_bits =
                list_from_iter_bits(_py, range_bits).unwrap_or_else(|| MoltObject::none().bits());
            dec_ref_bits(_py, range_bits);
            out_bits
        }
    })
}

pub(crate) fn molt_range_count_attached_body(
    _py: &crate::PyToken<'_>,
    range_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let range_obj = obj_from_bits(range_bits);
        let Some(range_ptr) = range_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "count() argument must be range",
            );
        };
        unsafe {
            if object_type_id(range_ptr) != TYPE_ID_RANGE {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "count() argument must be range",
                );
            }
        }

        if let Some((start, stop, step)) = range_components_bigint(range_ptr)
            && let Some(candidate) = range_lookup_candidate(_py, val_bits)
        {
            let hit = range_index_for_candidate(&start, &stop, &step, &candidate).is_some();
            return MoltObject::from_int(if hit { 1 } else { 0 }).bits();
        }

        if let Some((start, stop, step)) = range_components_i64(range_ptr) {
            let len = range_len_i128(start, stop, step);
            if len <= 0 {
                return MoltObject::from_int(0).bits();
            }
            let mut count = BigInt::from(0);
            let mut idx = 0i128;
            while idx < len {
                let Some(value) = range_value_at_index_i64(start, stop, step, idx) else {
                    break;
                };
                // Box the candidate element at full range; a range whose values
                // exceed the inline window (e.g. range(2**60, 2**60 + 3)) would
                // otherwise be compared as a truncated element. `int_bits_from_i64`
                // may return a heap BigInt, so release it after the comparison.
                let elem_bits = int_bits_from_i64(_py, value);
                let eq_opt = unsafe { eq_bool_from_bits(_py, elem_bits, val_bits) };
                dec_ref_bits(_py, elem_bits);
                let Some(eq) = eq_opt else {
                    return MoltObject::none().bits();
                };
                if eq {
                    count += 1;
                }
                idx += 1;
            }
            if let Some(i) = count.to_i64() {
                return int_bits_from_i64(_py, i);
            }
            return int_bits_from_bigint(_py, count);
        }
        MoltObject::from_int(0).bits()
    })
}

pub(crate) fn molt_range_index_attached_body(
    _py: &crate::PyToken<'_>,
    range_bits: u64,
    val_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let range_obj = obj_from_bits(range_bits);
        let Some(range_ptr) = range_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "index() argument must be range",
            );
        };
        unsafe {
            if object_type_id(range_ptr) != TYPE_ID_RANGE {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "index() argument must be range",
                );
            }
        }

        if let Some((start, stop, step)) = range_components_bigint(range_ptr)
            && let Some(candidate) = range_lookup_candidate(_py, val_bits)
        {
            if let Some(idx) = range_index_for_candidate(&start, &stop, &step, &candidate) {
                if let Some(i) = idx.to_i64() {
                    // Full-range boxing — a large range index (e.g.
                    // range(2**62).index(2**61)) exceeds the inline window and
                    // would be silently truncated by `from_int`.
                    return int_bits_from_i64(_py, i);
                }
                return int_bits_from_bigint(_py, idx);
            }
            return raise_exception::<_>(
                _py,
                BuiltinExc::ValueError,
                "sequence.index(x): x not in sequence",
            );
        }

        if let Some((start, stop, step)) = range_components_i64(range_ptr) {
            let len = range_len_i128(start, stop, step);
            let mut idx = 0i128;
            while idx < len {
                let Some(value) = range_value_at_index_i64(start, stop, step, idx) else {
                    break;
                };
                // Full-range boxing, as `range.count` boxes its candidates.
                let elem_bits = int_bits_from_i64(_py, value);
                let eq_opt = unsafe { eq_bool_from_bits(_py, elem_bits, val_bits) };
                dec_ref_bits(_py, elem_bits);
                let Some(eq) = eq_opt else {
                    return MoltObject::none().bits();
                };
                if eq {
                    if let Ok(i) = i64::try_from(idx) {
                        return int_bits_from_i64(_py, i);
                    }
                    return int_bits_from_bigint(_py, BigInt::from(idx));
                }
                idx += 1;
            }
        }
        raise_exception::<_>(
            _py,
            BuiltinExc::ValueError,
            "sequence.index(x): x not in sequence",
        )
    })
}

pub(crate) fn molt_enumerate_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    iter_bits: u64,
    start_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let missing = missing_bits(_py);
        let has_start = start_bits != missing;
        let start = if has_start {
            start_bits
        } else {
            MoltObject::from_int(0).bits()
        };
        let has_start_bits = MoltObject::from_bool(has_start).bits();
        molt_enumerate_attached_body(_py, iter_bits, start, has_start_bits)
    })
}

pub(crate) fn molt_next_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    iter_bits: u64,
    default_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        use crate::object::iterable::{IterationExhaustion, SpecialIterationStep};
        let has_default = default_bits != missing_bits(_py);
        let exhaustion = if has_default {
            IterationExhaustion::Normalize
        } else {
            IterationExhaustion::PreserveException
        };
        match iteration_step(_py, iter_bits, exhaustion) {
            Ok(SpecialIterationStep::Item(value)) => value,
            Ok(SpecialIterationStep::Exhausted(value)) => {
                let result = if has_default {
                    inc_ref_bits(_py, default_bits);
                    default_bits
                } else {
                    unsafe {
                        crate::async_rt::generators::raise_stop_iteration_from_value(_py, value)
                    }
                };
                dec_ref_bits(_py, value);
                result
            }
            Ok(SpecialIterationStep::Missing) => {
                let msg = format!(
                    "'{}' object is not an iterator",
                    object_type_name(_py, TypeNameForm::TpName200, iter_bits)
                );
                raise_exception::<_>(_py, BuiltinExc::TypeError, &msg)
            }
            Err(()) => MoltObject::none().bits(),
        }
    })
}

pub(crate) fn map_arity_error(py: &PyToken<'_>) -> u64 {
    raise_exception(
        py,
        BuiltinExc::TypeError,
        "map() must have at least two arguments.",
    )
}

pub(crate) unsafe fn map_new_impl(
    _py: &PyToken<'_>,
    func_bits: u64,
    iterables: &[u64],
    strict: bool,
) -> u64 {
    unsafe {
        if iterables.is_empty() {
            return map_arity_error(_py);
        }
        let mut iters = Vec::with_capacity(iterables.len());
        for &iterable_bits in iterables.iter() {
            let iter_bits = molt_iter_attached_body(_py, iterable_bits);
            if obj_from_bits(iter_bits).is_none() {
                // Each previous acquisition owns a reference, even though the
                // aggregate iterator has not been allocated yet.
                for prior in iters.into_iter().rev() {
                    dec_ref_bits(_py, prior);
                }
                return raise_not_iterable(_py, iterable_bits);
            }
            iters.push(iter_bits);
        }
        // Stage the fallible backing before allocating the aggregate object.
        // Until payload publication, `iters` owns every acquired reference.
        let Some(iters_ptr) =
            crate::object::backing::tracked_vec_box_from_slice(iters.as_slice(), iters.len())
        else {
            crate::record_memory_error_without_allocation(_py);
            for iter_bits in iters.into_iter().rev() {
                dec_ref_bits(_py, iter_bits);
            }
            return MoltObject::none().bits();
        };
        let total =
            std::mem::size_of::<MoltHeader>() + std::mem::size_of::<MapPayload<MoltVec<u64>>>();
        let map_ptr = alloc_object(_py, total, TYPE_ID_MAP);
        if map_ptr.is_null() {
            // Dropping u64 backing releases its tracked charge, not its Python
            // references. Retire those once through their current owner below.
            drop(crate::object::backing::tracked_vec_box_from_raw(iters_ptr));
            for iter_bits in iters.into_iter().rev() {
                dec_ref_bits(_py, iter_bits);
            }
            return MoltObject::none().bits();
        }
        map_ptr
            .cast::<MapPayload<MoltVec<u64>>>()
            .write(MapPayload {
                function: func_bits,
                iterators: iters_ptr,
                strict: MoltObject::from_bool(strict).bits(),
                pair: std::ptr::null_mut(),
            });
        inc_ref_bits(_py, func_bits);
        MoltObject::from_ptr(map_ptr).bits()
    }
}

pub(crate) fn molt_map_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    func_bits: u64,
    iterables_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let iterables_obj = obj_from_bits(iterables_bits);
        let Some(iterables_ptr) = iterables_obj.as_ptr() else {
            let single = [iterables_bits];
            return unsafe { map_new_impl(_py, func_bits, &single, false) };
        };
        unsafe {
            if object_type_id(iterables_ptr) == TYPE_ID_TUPLE {
                let Some(iterables) = crate::object::seq_access::snapshot(
                    _py,
                    iterables_ptr,
                    "map iterable snapshot allocation failed",
                ) else {
                    return MoltObject::none().bits();
                };
                return map_new_impl(_py, func_bits, &iterables, false);
            }
            let single = [iterables_bits];
            map_new_impl(_py, func_bits, &single, false)
        }
    })
}

pub(crate) unsafe fn filter_new_impl(_py: &PyToken<'_>, func_bits: u64, iterable_bits: u64) -> u64 {
    unsafe {
        let iter_bits = molt_iter_attached_body(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            return raise_not_iterable(_py, iterable_bits);
        }
        let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<FilterPayload>();
        let filter_ptr = alloc_object(_py, total, TYPE_ID_FILTER);
        if filter_ptr.is_null() {
            dec_ref_bits(_py, iter_bits);
            return MoltObject::none().bits();
        }
        filter_ptr.cast::<FilterPayload>().write(FilterPayload {
            function: func_bits,
            iterator: iter_bits,
        });
        inc_ref_bits(_py, func_bits);
        MoltObject::from_ptr(filter_ptr).bits()
    }
}

pub(crate) fn molt_filter_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    func_bits: u64,
    iterable_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe { filter_new_impl(_py, func_bits, iterable_bits) }
    })
}

/// A rule F kind's constructor cache, or null with an exception pending.
fn initial_rule_f_cache(py: &PyToken<'_>, kind: ResultCacheKind, len: usize) -> *mut u8 {
    initial_result_cache(py, kind, len)
        .ok()
        .and_then(|bits| obj_from_bits(bits).as_ptr())
        .unwrap_or(std::ptr::null_mut())
}

pub(crate) unsafe fn zip_new_impl(_py: &PyToken<'_>, iterables: &[u64], strict: bool) -> u64 {
    unsafe {
        let strict_bits = MoltObject::from_bool(strict).bits();
        let mut iters = Vec::with_capacity(iterables.len());
        for &iterable_bits in iterables.iter() {
            let iter_bits = molt_iter_attached_body(_py, iterable_bits);
            if obj_from_bits(iter_bits).is_none() {
                // Each previous acquisition owns a reference, even though the
                // aggregate iterator has not been allocated yet.
                for prior in iters.into_iter().rev() {
                    dec_ref_bits(_py, prior);
                }
                return raise_not_iterable(_py, iterable_bits);
            }
            iters.push(iter_bits);
        }
        // Stage the fallible backing before allocating the aggregate object.
        // Until payload publication, `iters` owns every acquired reference.
        let Some(iters_ptr) =
            crate::object::backing::tracked_vec_box_from_slice(iters.as_slice(), iters.len())
        else {
            crate::record_memory_error_without_allocation(_py);
            for iter_bits in iters.into_iter().rev() {
                dec_ref_bits(_py, iter_bits);
            }
            return MoltObject::none().bits();
        };
        let result = initial_rule_f_cache(_py, ResultCacheKind::Zip, iters.len());
        if result.is_null() {
            for &bits in (&*iters_ptr).iter().rev() {
                dec_ref_bits(_py, bits);
            }
            drop(crate::object::backing::tracked_vec_box_from_raw(iters_ptr));
            return MoltObject::none().bits();
        }
        let total =
            std::mem::size_of::<MoltHeader>() + std::mem::size_of::<ZipPayload<MoltVec<u64>>>();
        let zip_ptr = alloc_object(_py, total, TYPE_ID_ZIP);
        if zip_ptr.is_null() {
            for &bits in (&*iters_ptr).iter().rev() {
                dec_ref_bits(_py, bits);
            }
            drop(crate::object::backing::tracked_vec_box_from_raw(iters_ptr));
            dec_ref_ptr(_py, result);
            return MoltObject::none().bits();
        }
        zip_ptr
            .cast::<ZipPayload<MoltVec<u64>>>()
            .write(ZipPayload {
                iterators: iters_ptr,
                strict: strict_bits,
                result: MoltObject::from_ptr(result).bits(),
            });
        super::gc::gc_publish_initialized(_py, zip_ptr);
        MoltObject::from_ptr(zip_ptr).bits()
    }
}

pub(crate) fn molt_zip_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    iterables_bits: u64,
    strict_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let strict = is_truthy(_py, obj_from_bits(strict_bits));
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let _strict_bits = MoltObject::from_bool(strict).bits();
        let iterables_obj = obj_from_bits(iterables_bits);
        let Some(iterables_ptr) = iterables_obj.as_ptr() else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "zip expects an iterable of iterables",
            );
        };
        unsafe {
            let tid = object_type_id(iterables_ptr);
            if tid != TYPE_ID_TUPLE && tid != TYPE_ID_LIST {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "zip expects an iterable of iterables",
                );
            }
            let Some(iterables) = crate::object::seq_access::snapshot(
                _py,
                iterables_ptr,
                "zip iterable snapshot allocation failed",
            ) else {
                return MoltObject::none().bits();
            };
            zip_new_impl(_py, &iterables, strict)
        }
    })
}

pub(crate) fn molt_reversed_builtin_attached_body(_py: &crate::PyToken<'_>, seq_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { unsafe { reversed_new_impl(_py, seq_bits) } })
}

pub(crate) unsafe fn reversed_new_impl(_py: &PyToken<'_>, seq_bits: u64) -> u64 {
    unsafe { reversed_impl(_py, seq_bits, false) }
}

pub(crate) extern "C" fn builtin_reversed_slot(__context: u64, seq_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        unsafe { reversed_impl(py, seq_bits, true) }
    })
}

fn raise_not_reversible(py: &PyToken<'_>, value: u64) -> u64 {
    let name = object_type_name(py, TypeNameForm::TpName200, value);
    let msg = format!("'{name}' object is not reversible");
    raise_exception::<_>(py, BuiltinExc::TypeError, &msg)
}

/// `type(value).__reversed__(value)`. None when the type has no such method.
/// A type that sets the name to None refuses, as CPython's does.
unsafe fn call_reversed_method(py: &PyToken<'_>, value: u64) -> Option<u64> {
    let name = crate::NameId::DunderReversed;
    let method = match unsafe { crate::builtins::attr::lookup_special_method(py, value, name) }
        .into_result()
    {
        Ok(method) => method?,
        Err(()) => return Some(MoltObject::none().bits()),
    };
    if obj_from_bits(method).is_none() {
        return Some(raise_not_reversible(py, value));
    }
    let result = unsafe { call_callable0(py, method) };
    dec_ref_bits(py, method);
    Some(result)
}

unsafe fn reversed_impl(_py: &PyToken<'_>, seq_bits: u64, builtin_only: bool) -> u64 {
    unsafe {
        let obj = obj_from_bits(seq_bits);
        if let Some(ptr) = obj.as_ptr() {
            // Only an exact builtin receiver is reversed on its own payload.
            let own_payload = builtin_only || crate::object::iterable::builtin_receiver(_py, ptr);
            if !own_payload && let Some(result) = call_reversed_method(_py, seq_bits) {
                return result;
            }
            let type_id = object_type_id(ptr);
            if type_id == TYPE_ID_RANGE {
                let Some((start, stop, step)) = range_components_bigint(ptr) else {
                    return MoltObject::none().bits();
                };
                if step.is_zero() {
                    return MoltObject::none().bits();
                }
                let len = range_len_bigint(&start, &stop, &step);
                let rev_bits = if len.is_zero() {
                    alloc_range_from_bigints(_py, start.clone(), start.clone(), BigInt::from(1))
                } else {
                    let last = &start + &step * (&len - 1);
                    let rev_start = last;
                    let rev_stop = &start - &step;
                    let rev_step = -step;
                    alloc_range_from_bigints(_py, rev_start, rev_stop, rev_step)
                };
                if obj_from_bits(rev_bits).is_none() {
                    return MoltObject::none().bits();
                }
                let iter_bits = molt_iter_attached_body(_py, rev_bits);
                dec_ref_bits(_py, rev_bits);
                return iter_bits;
            }
            if let Some(iterator) = try_hash_iterator(_py, seq_bits, IterDirection::Reverse) {
                return iterator;
            }
            let native_list = crate::object::list_storage::native_list(seq_bits).is_some();
            if native_list
                || type_id == TYPE_ID_LIST
                || type_id == TYPE_ID_LIST_INT
                || type_id == TYPE_ID_LIST_BOOL
                || type_id == TYPE_ID_TUPLE
                || type_id == TYPE_ID_STRING
                || type_id == TYPE_ID_BYTES
                || type_id == TYPE_ID_BYTEARRAY
            {
                let idx = if native_list {
                    let Some(len) =
                        crate::object::list_storage::ListStorage::from_bits(_py, seq_bits)
                            .and_then(|list| list.len())
                    else {
                        return MoltObject::none().bits();
                    };
                    len
                } else if type_id == TYPE_ID_STRING {
                    string_len(ptr)
                } else if type_id == TYPE_ID_BYTES || type_id == TYPE_ID_BYTEARRAY {
                    bytes_len(ptr)
                } else if type_id == TYPE_ID_LIST
                    || type_id == TYPE_ID_LIST_INT
                    || type_id == TYPE_ID_LIST_BOOL
                {
                    list_len(ptr)
                } else {
                    tuple_len(ptr)
                };
                let total = std::mem::size_of::<MoltHeader>() + ITER_PAYLOAD_BYTES;
                let rev_ptr = super::alloc_object_zeroed_unpublished_with_aux(
                    _py,
                    total,
                    TYPE_ID_REVERSED,
                    ObjectAuxPreselection::ClassInline,
                );
                if rev_ptr.is_null() {
                    return MoltObject::none().bits();
                }
                inc_ref_bits(_py, seq_bits);
                iter_set_target_bits(rev_ptr, seq_bits);
                iter_set_index(rev_ptr, idx);
                if !publish_native_iterator(_py, rev_ptr) {
                    return MoltObject::none().bits();
                }
                return MoltObject::from_ptr(rev_ptr).bits();
            }
            if own_payload && let Some(result) = call_reversed_method(_py, seq_bits) {
                return result;
            }
        }
        raise_not_reversible(_py, seq_bits)
    }
}

pub(crate) fn molt_anext_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    iter_bits: u64,
    default_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let missing = missing_bits(_py);
        if default_bits == missing {
            return molt_anext_attached_body(_py, iter_bits);
        }
        // __anext__ is a call-time operation; its failures are never exhaustion
        // of the returned awaitable, even when a default was supplied.
        let awaitable = molt_anext_attached_body(_py, iter_bits);
        if exception_pending(_py) {
            dec_ref_bits(_py, awaitable);
            return MoltObject::none().bits();
        }
        let total = std::mem::size_of::<MoltHeader>() + AnextDefaultPayload::BYTES;
        let obj_ptr = crate::object::alloc_object_zeroed_unpublished_with_aux(
            _py,
            total,
            TYPE_ID_OBJECT,
            ObjectAuxPreselection::Sidecar,
        );
        if obj_ptr.is_null() {
            dec_ref_bits(_py, awaitable);
            return MoltObject::none().bits();
        }
        let obj_bits = MoltObject::from_ptr(obj_ptr).bits();
        unsafe {
            (*header_from_obj_ptr(obj_ptr)).fetch_or_flags(crate::object::HEADER_FLAG_RAW_ALLOC);
            const _: () = assert!(AnextDefaultPhase::Initial.word() == 0);
            object_init_task_unpublished(
                obj_ptr,
                anext_default_poll_fn_addr(),
                crate::object::task_shape_for_poll_fn(anext_default_poll_fn_addr()),
            );
            inc_ref_bits(_py, default_bits);
            obj_ptr
                .cast::<AnextDefaultPayload>()
                .write(AnextDefaultPayload {
                    raw_awaitable: awaitable,
                    default_value: default_bits,
                    awaitable: MoltObject::none().bits(),
                });
            crate::object::gc::gc_publish_initialized(_py, obj_ptr);
        }
        obj_bits
    })
}

pub(crate) fn molt_enumerate_attached_body(
    _py: &crate::PyToken<'_>,
    iterable_bits: u64,
    start_bits: u64,
    has_start_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let has_start = is_truthy(_py, obj_from_bits(has_start_bits));
        let start_opt = if has_start { Some(start_bits) } else { None };
        unsafe { enumerate_new_impl(_py, iterable_bits, start_opt) }
    })
}

pub(crate) unsafe fn enumerate_new_impl(
    _py: &PyToken<'_>,
    iterable_bits: u64,
    start_opt: Option<u64>,
) -> u64 {
    // CPython enum_new_impl (Objects/enumobject.c): start goes through
    // PyNumber_Index before PyObject_GetIter, so an invalid start never runs
    // the iterable's __iter__. Both values are owned from here; every exit
    // either stores them in the payload or releases them.
    unsafe {
        let index_bits = match start_opt {
            Some(start_bits) => match crate::builtins::numbers::number_index(_py, start_bits) {
                Some(index_bits) => index_bits,
                None => return MoltObject::none().bits(),
            },
            None => MoltObject::from_int(0).bits(),
        };
        let iter_bits = molt_iter_attached_body(_py, iterable_bits);
        if obj_from_bits(iter_bits).is_none() {
            dec_ref_bits(_py, index_bits);
            return raise_not_iterable(_py, iterable_bits);
        }
        let result = initial_rule_f_cache(_py, ResultCacheKind::Enumerate, 2);
        if result.is_null() {
            dec_ref_bits(_py, iter_bits);
            dec_ref_bits(_py, index_bits);
            return MoltObject::none().bits();
        }
        let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<EnumeratePayload>();
        let enum_ptr = alloc_object(_py, total, TYPE_ID_ENUMERATE);
        if enum_ptr.is_null() {
            dec_ref_ptr(_py, result);
            dec_ref_bits(_py, iter_bits);
            dec_ref_bits(_py, index_bits);
            return MoltObject::none().bits();
        }
        enum_ptr.cast::<EnumeratePayload>().write(EnumeratePayload {
            iterator: iter_bits,
            index: index_bits,
            item: result,
            pair: std::ptr::null_mut(),
        });
        MoltObject::from_ptr(enum_ptr).bits()
    }
}

#[inline]
fn trace_iter_arg_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_ITER_ARG)
}

pub(crate) fn molt_iter_attached_body(_py: &crate::PyToken<'_>, iter_bits: u64) -> u64 {
    iter_impl(_py, iter_bits, false)
}

/// Unary descriptor ABI; the public next builtin owns result and exception transfer.
pub(crate) extern "C" fn builtin_next_slot(__context: u64, iter_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        molt_next_builtin_attached_body(py, iter_bits, missing_bits(py))
    })
}

pub(crate) extern "C" fn builtin_iter_slot(__context: u64, iter_bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    iter_impl(__attached_py, iter_bits, true)
}

fn iter_impl(py: &PyToken<'_>, iter_bits: u64, builtin_only: bool) -> u64 {
    crate::with_attached_entry_nopanic!(py, _py, {
        if trace_iter_arg_enabled() {
            let (frame_name, frame_line) = match crate::builtins::frames::frame_stack_top_entry() {
                Some(frame) if maybe_ptr_from_bits(frame.code_bits).is_some() => {
                    let code_ptr = maybe_ptr_from_bits(frame.code_bits).unwrap();
                    let name_bits = unsafe { code_name_bits(code_ptr) };
                    let name = string_obj_to_owned(obj_from_bits(name_bits))
                        .unwrap_or_else(|| "<code>".to_string());
                    (name, frame.source_line())
                }
                _ => ("<no-frame>".to_string(), -1),
            };
            eprintln!(
                "[molt iter arg] frame={} line={} type={} bits=0x{:x}",
                frame_name,
                frame_line,
                object_type_name(_py, TypeNameForm::TpName, iter_bits),
                iter_bits
            );
        }
        if let Some(ptr) = maybe_ptr_from_bits(iter_bits) {
            unsafe {
                let type_id = object_type_id(ptr);
                if builtin_only || crate::object::iterable::builtin_receiver(_py, ptr) {
                    if let Some(iterator) =
                        try_hash_iterator(_py, iter_bits, IterDirection::Forward)
                    {
                        return iterator;
                    }
                    if type_id == TYPE_ID_GENERATOR {
                        inc_ref_bits(_py, iter_bits);
                        return iter_bits;
                    }
                    if type_id == TYPE_ID_ENUMERATE {
                        inc_ref_bits(_py, iter_bits);
                        return iter_bits;
                    }
                    if type_id == TYPE_ID_ITER {
                        inc_ref_bits(_py, iter_bits);
                        return iter_bits;
                    }
                    if type_id == TYPE_ID_CALL_ITER
                        || type_id == TYPE_ID_REVERSED
                        || type_id == TYPE_ID_ZIP
                        || type_id == TYPE_ID_MAP
                        || type_id == TYPE_ID_FILTER
                        || type_id == TYPE_ID_GLOB_ITER
                    {
                        inc_ref_bits(_py, iter_bits);
                        return iter_bits;
                    }
                    if type_id == TYPE_ID_LIST
                        || type_id == TYPE_ID_LIST_INT
                        || type_id == TYPE_ID_LIST_BOOL
                        || type_id == TYPE_ID_TUPLE
                        || (builtin_only
                            && (crate::object::tuple_storage::native_tuple(iter_bits).is_some()
                                || crate::object::list_storage::native_list(iter_bits).is_some()))
                        || type_id == TYPE_ID_STRING
                        || type_id == TYPE_ID_BYTES
                        || type_id == TYPE_ID_BYTEARRAY
                        || type_id == TYPE_ID_RANGE
                        || type_id == TYPE_ID_MEMORYVIEW
                        || type_id == TYPE_ID_GENERIC_ALIAS
                    {
                        if type_id == TYPE_ID_MEMORYVIEW
                            && memoryview_prepare_iter(_py, ptr).is_none()
                        {
                            return MoltObject::none().bits();
                        }
                        let total = std::mem::size_of::<MoltHeader>() + ITER_PAYLOAD_BYTES;
                        let iter_ptr = super::alloc_object_zeroed_unpublished_with_aux(
                            _py,
                            total,
                            TYPE_ID_ITER,
                            ObjectAuxPreselection::ClassInline,
                        );
                        if iter_ptr.is_null() {
                            return MoltObject::none().bits();
                        }
                        inc_ref_bits(_py, iter_bits);
                        iter_set_target_bits(iter_ptr, iter_bits);
                        iter_set_index(iter_ptr, 0);
                        iter_set_cached_tuple(iter_ptr, std::ptr::null_mut());
                        if !publish_native_iterator(_py, iter_ptr) {
                            return MoltObject::none().bits();
                        }
                        return MoltObject::from_ptr(iter_ptr).bits();
                    }
                }
                use crate::builtins::attr::{DescriptorCallPolicy, SlotMethod, lookup_slot_method};
                let name = crate::NameId::DunderIter;
                let policy = DescriptorCallPolicy::of_slot(name);
                let declared = if builtin_only {
                    SlotMethod::Undeclared
                } else {
                    match lookup_slot_method(_py, iter_bits, name, policy) {
                        Ok(method) => method,
                        Err(()) => return MoltObject::none().bits(),
                    }
                };
                if let SlotMethod::Found(call_bits) = declared {
                    let res = call_callable0(_py, call_bits);
                    dec_ref_bits(_py, call_bits);
                    if exception_pending(_py) {
                        dec_ref_bits(_py, res);
                        return MoltObject::none().bits();
                    }
                    if !match is_iterator_bits(_py, res) {
                        Ok(valid) => valid,
                        Err(()) => {
                            dec_ref_bits(_py, res);
                            return MoltObject::none().bits();
                        }
                    } {
                        let msg = crate::builtins::classes::slot_result_type_error(
                            _py,
                            molt_cpython_abi::slot_result::SlotResult::Iter,
                            iter_bits,
                            res,
                        );
                        dec_ref_bits(_py, res);
                        return crate::builtins::exceptions::raise_exception_bytes::<_>(
                            _py,
                            BuiltinExc::TypeError,
                            &msg,
                        );
                    }
                    return res;
                }
                if !builtin_only
                    && match reads_as_sequence(
                        _py,
                        iter_bits,
                        matches!(declared, SlotMethod::Absent),
                    ) {
                        Ok(present) => present,
                        Err(()) => return MoltObject::none().bits(),
                    }
                {
                    let total = std::mem::size_of::<MoltHeader>() + ITER_PAYLOAD_BYTES;
                    let iter_ptr = super::alloc_object_zeroed_unpublished_with_aux(
                        _py,
                        total,
                        TYPE_ID_ITER,
                        ObjectAuxPreselection::ClassInline,
                    );
                    if iter_ptr.is_null() {
                        return MoltObject::none().bits();
                    }
                    inc_ref_bits(_py, iter_bits);
                    iter_set_target_bits(iter_ptr, iter_bits);
                    iter_set_index(iter_ptr, 0);
                    iter_set_cached_tuple(iter_ptr, std::ptr::null_mut());
                    if !publish_native_iterator(_py, iter_ptr) {
                        return MoltObject::none().bits();
                    }
                    return MoltObject::from_ptr(iter_ptr).bits();
                }
            }
        }
        MoltObject::none().bits()
    })
}

/// Whether an object that gave no iterator is read by index. `slot_tp_iter`
/// takes any `__getitem__` that binds when the class has an `__iter__` that is
/// absent on the object. A class without `__iter__` needs the sequence slot.
fn reads_as_sequence(py: &PyToken<'_>, receiver: u64, iter_absent: bool) -> Result<bool, ()> {
    if iter_absent {
        let method = unsafe {
            crate::builtins::attr::lookup_special_method(py, receiver, crate::NameId::DunderGetitem)
        };
        return Ok(match method.into_result() {
            Ok(Some(method)) => {
                dec_ref_bits(py, method);
                // `PySeqIter_New` refuses a dict subclass.
                if crate::object::ops::sequence_check_bits(py, receiver) == 0 {
                    raise_exception::<()>(
                        py,
                        BuiltinExc::SystemError,
                        "bad argument to internal function",
                    );
                    return Err(());
                }
                true
            }
            Ok(None) => false,
            Err(()) => {
                crate::clear_exception(py);
                false
            }
        });
    }
    let sequence = crate::object::ops::sequence_check_bits(py, receiver) != 0;
    if exception_pending(py) {
        return Err(());
    }
    Ok(sequence)
}

pub(super) fn iter_checked(_py: &PyToken<'_>, iter_bits: u64) -> u64 {
    let res = molt_iter_attached_body(_py, iter_bits);
    if obj_from_bits(res).is_none() {
        if exception_pending(_py) {
            return res;
        }
        if runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_ITER) {
            let iter_obj = obj_from_bits(iter_bits);
            eprintln!(
                "molt_iter_checked: non-iterable type={} bits=0x{:x}",
                object_type_name(_py, TypeNameForm::TpName, iter_obj.bits()),
                iter_bits
            );
        }
        return raise_not_iterable(_py, iter_bits);
    }
    res
}

pub(crate) fn molt_iter_checked_attached_body(_py: &crate::PyToken<'_>, iter_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { iter_checked(_py, iter_bits) })
}

/// Publish exhaustion before retiring either owned field. Finalizers may
/// recursively advance this iterator, so callable retirement is the gate.
unsafe fn call_iter_finish(py: &PyToken<'_>, ptr: *mut u8) {
    let none = MoltObject::none().bits();
    let payload = ptr.cast::<CallIterPayload>();
    let callable = unsafe { std::ptr::replace(&raw mut (*payload).callable, none) };
    dec_ref_bits(py, callable);
    let sentinel = unsafe { std::ptr::replace(&raw mut (*payload).sentinel, none) };
    dec_ref_bits(py, sentinel);
}
pub(super) fn iter_sentinel(_py: &PyToken<'_>, callable_bits: u64, sentinel_bits: u64) -> u64 {
    let callable_ok = is_truthy(
        _py,
        obj_from_bits(molt_is_callable_attached_body(_py, callable_bits)),
    );
    if !callable_ok {
        return raise_exception::<_>(_py, BuiltinExc::TypeError, "iter(v, w): v must be callable");
    }
    call_iter_new(_py, callable_bits, sentinel_bits)
}

pub(crate) fn call_iter_new(_py: &PyToken<'_>, callable_bits: u64, sentinel_bits: u64) -> u64 {
    let total = std::mem::size_of::<MoltHeader>() + std::mem::size_of::<CallIterPayload>();
    let iter_ptr = alloc_object(_py, total, TYPE_ID_CALL_ITER);
    if iter_ptr.is_null() {
        return MoltObject::none().bits();
    }
    unsafe {
        iter_ptr.cast::<CallIterPayload>().write(CallIterPayload {
            callable: callable_bits,
            sentinel: sentinel_bits,
            pair: std::ptr::null_mut(),
        });
    }
    inc_ref_bits(_py, callable_bits);
    inc_ref_bits(_py, sentinel_bits);
    MoltObject::from_ptr(iter_ptr).bits()
}

pub(crate) fn molt_iter_sentinel_attached_body(
    _py: &crate::PyToken<'_>,
    callable_bits: u64,
    sentinel_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        iter_sentinel(_py, callable_bits, sentinel_bits)
    })
}

pub(crate) fn molt_aiter_attached_body(_py: &crate::PyToken<'_>, obj_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            let Some(method) = (match crate::builtins::attr::lookup_async_special_method(
                _py,
                obj_bits,
                crate::NameId::DunderAiter,
            )
            .into_result()
            {
                Ok(value) => value,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                let msg = format!(
                    "'{}' object is not an async iterable",
                    object_type_name(_py, TypeNameForm::TpName200, obj_bits)
                );
                return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
            };
            let iterator = call_callable0(_py, method);
            dec_ref_bits(_py, method);
            if exception_pending(_py) {
                dec_ref_bits(_py, iterator);
                return MoltObject::none().bits();
            }
            // Admission observes the type slot without binding its descriptor.
            // __anext__ is looked up only when the next operation executes.
            let valid = match crate::builtins::attr::has_special_method(
                _py,
                iterator,
                crate::NameId::DunderAnext,
            ) {
                Ok(valid) => valid,
                Err(()) => {
                    dec_ref_bits(_py, iterator);
                    return MoltObject::none().bits();
                }
            };
            if !valid {
                let msg = if crate::object::ops_sys::runtime_target_at_least(_py, 3, 15) {
                    format!(
                        "{}.__aiter__() must return an async iterator, not {}",
                        object_type_name(_py, TypeNameForm::FullName, obj_bits),
                        object_type_name(_py, TypeNameForm::FullName, iterator)
                    )
                } else {
                    format!(
                        "aiter() returned not an async iterator of type '{}'",
                        object_type_name(_py, TypeNameForm::TpName100, iterator)
                    )
                };
                dec_ref_bits(_py, iterator);
                return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
            }
            iterator
        }
    })
}

/// Build or reuse a 2-tuple from a cached slot.
///
/// When the cached tuple exists and its refcount is exactly 1 (exclusively
/// owned by the cache slot), the elements are mutated in place — zero heap
/// allocations.  Otherwise a fresh tuple is allocated and stored in the
/// cache slot for next time.
///
/// `slot_ptr` — pointer to the cache slot (`*mut *mut u8`) that stores the
///              cached tuple's data pointer.  May be null on first call.
/// `elem0`    — the element to place at index 0.
/// `elem1`    — the element to place at index 1.
/// `owns_elem0` — if true the caller holds a NEW reference to `elem0` that
///                should be consumed (the helper will dec-ref it after the
///                tuple inc-refs it).  Same semantics applies to `owns_elem1`.
///
/// Returns an owning reference (refcount bumped by +1 vs. the cache).
///
/// # Safety
/// `slot_ptr` must point to a writable `*mut u8` slot whose lifetime
/// extends until the next `cached_pair_return` call (or object dealloc).
#[inline]
unsafe fn cached_pair_return(
    _py: &PyToken<'_>,
    slot_ptr: *mut *mut u8,
    elem0: u64,
    elem1: u64,
    owns_elem0: bool,
    owns_elem1: bool,
) -> u64 {
    unsafe {
        let cached = *slot_ptr;

        if let Some(mut result) =
            crate::object::seq_access::TupleCacheMutation::claim(_py, cached, 2)
        {
            let old0 = result.replace_borrowed(0, elem0);
            let old1 = result.replace_borrowed(1, elem1);
            dec_ref_bits(_py, old0);
            dec_ref_bits(_py, old1);
            if owns_elem0 {
                dec_ref_bits(_py, elem0);
            }
            if owns_elem1 {
                dec_ref_bits(_py, elem1);
            }
            return result.into_bits();
        }
        // Shared or ABI-observed tuples cannot be mutated. Keep the old
        // owner alive until the replacement owns its inputs and is visible.

        // Allocate a fresh tuple and cache it.
        let tuple_ptr = alloc_tuple(_py, &[elem0, elem1]);
        if tuple_ptr.is_null() {
            if owns_elem0 {
                dec_ref_bits(_py, elem0);
            }
            if owns_elem1 {
                dec_ref_bits(_py, elem1);
            }
            return MoltObject::none().bits();
        }
        // Publish both owners before any callback-bearing release. Never
        // access slot_ptr afterward: a callback may install a newer cache.
        inc_ref_ptr(_py, tuple_ptr);
        let previous = std::ptr::replace(slot_ptr, tuple_ptr);
        if !previous.is_null() {
            dec_ref_ptr(_py, previous);
        }
        if owns_elem0 {
            dec_ref_bits(_py, elem0);
        }
        if owns_elem1 {
            dec_ref_bits(_py, elem1);
        }
        // Return with the original refcount=1 as the caller's owning ref.
        MoltObject::from_ptr(tuple_ptr).bits()
    }
}

/// Release the iterator's sole cache owner and every Python edge reachable
/// through it. Terminal and exceptional control flow must pass through this
/// authority before propagating outward; normal value production instead goes
/// through `cached_pair_return`, which replaces the prior pair transactionally.
unsafe fn cached_pair_clear(_py: &PyToken<'_>, slot_ptr: *mut *mut u8) {
    unsafe {
        let cached = std::ptr::replace(slot_ptr, std::ptr::null_mut());
        if !cached.is_null() {
            dec_ref_ptr(_py, cached);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HashIteratorKind {
    Set,
    Forward(DictionaryViewKind),
    Reverse(DictionaryViewKind),
}

impl HashIteratorKind {
    fn is_reverse(self) -> bool {
        matches!(self, Self::Reverse(_))
    }

    /// The result tuple an items iterator reuses, as `dictiter_new` creates it.
    #[inline]
    fn result_cache(self) -> Option<ResultCacheKind> {
        match self {
            Self::Forward(DictionaryViewKind::Items) => Some(ResultCacheKind::DictItems),
            Self::Reverse(DictionaryViewKind::Items) => Some(ResultCacheKind::DictItemsReversed),
            _ => None,
        }
    }

    #[inline]
    fn projection(self) -> DictionaryViewKind {
        match self {
            Self::Set => DictionaryViewKind::Keys,
            Self::Forward(projection) | Self::Reverse(projection) => projection,
        }
    }
}

/// Canonical class edges identify both the public type and the specialized
/// physical tail, including after exhaustion has released the target.
#[inline(always)]
unsafe fn hash_iterator_kind(py: &PyToken<'_>, ptr: *mut u8) -> Option<HashIteratorKind> {
    use DictionaryViewKind::{Items, Keys, Values};
    unsafe {
        let class = object_class_bits(ptr);
        let b = builtin_classes(py);
        if object_type_id(ptr) == TYPE_ID_ITER {
            if class == b.dict_keyiterator {
                Some(HashIteratorKind::Forward(Keys))
            } else if class == b.dict_valueiterator {
                Some(HashIteratorKind::Forward(Values))
            } else if class == b.dict_itemiterator {
                Some(HashIteratorKind::Forward(Items))
            } else if class == b.set_iterator {
                Some(HashIteratorKind::Set)
            } else {
                None
            }
        } else if object_type_id(ptr) == TYPE_ID_REVERSED {
            if class == b.dict_reversekeyiterator {
                Some(HashIteratorKind::Reverse(Keys))
            } else if class == b.dict_reversevalueiterator {
                Some(HashIteratorKind::Reverse(Values))
            } else if class == b.dict_reverseitemiterator {
                Some(HashIteratorKind::Reverse(Items))
            } else {
                None
            }
        } else {
            None
        }
    }
}

enum IterDirection {
    Forward,
    Reverse,
}

enum HashIteratorTarget {
    Set(*mut u8),
    Dictionary(*mut u8, DictionaryViewKind),
}

impl HashIteratorTarget {
    // The same projection supplies both the iterator class and the storage it walks.
    unsafe fn resolve(target: *mut u8) -> Option<Self> {
        use DictionaryViewKind::{Items, Keys, Values};
        unsafe {
            let projection = match object_type_id(target) {
                id if crate::is_dict_storage_type(id) => {
                    return Some(Self::Dictionary(target, Keys));
                }
                TYPE_ID_SET | TYPE_ID_FROZENSET => return Some(Self::Set(target)),
                TYPE_ID_DICT_KEYS_VIEW => Keys,
                TYPE_ID_DICT_VALUES_VIEW => Values,
                TYPE_ID_DICT_ITEMS_VIEW => Items,
                _ => return None,
            };
            let storage = obj_from_bits(dict_view_dict_bits(target)).as_ptr()?;
            Some(Self::Dictionary(storage, projection))
        }
    }

    fn storage(&self) -> *mut u8 {
        match self {
            Self::Dictionary(ptr, _) | Self::Set(ptr) => *ptr,
        }
    }
}

unsafe fn try_hash_iterator(py: &PyToken<'_>, bits: u64, direction: IterDirection) -> Option<u64> {
    unsafe {
        let target_bits = match dict_read_backing_bits(py, bits) {
            Ok(storage) => storage.unwrap_or(bits),
            Err(()) => return Some(MoltObject::none().bits()),
        };
        let target = HashIteratorTarget::resolve(obj_from_bits(target_bits).as_ptr()?)?;
        let kind = match (&target, direction) {
            (HashIteratorTarget::Set(_), IterDirection::Reverse) => return None,
            (HashIteratorTarget::Set(_), IterDirection::Forward) => HashIteratorKind::Set,
            (HashIteratorTarget::Dictionary(_, view), IterDirection::Forward) => {
                HashIteratorKind::Forward(*view)
            }
            (HashIteratorTarget::Dictionary(_, view), IterDirection::Reverse) => {
                HashIteratorKind::Reverse(*view)
            }
        };
        Some(alloc_hash_iterator(py, target_bits, target.storage(), kind))
    }
}

unsafe fn alloc_hash_iterator(
    py: &PyToken<'_>,
    target_bits: u64,
    storage: *mut u8,
    kind: HashIteratorKind,
) -> u64 {
    use DictionaryViewKind::{Items, Keys, Values};
    unsafe {
        let reverse = kind.is_reverse();
        let expected = if kind == HashIteratorKind::Set {
            set_len(storage)
        } else {
            dict_len(storage)
        };
        let b = builtin_classes(py);
        let class = match kind {
            HashIteratorKind::Reverse(Keys) => b.dict_reversekeyiterator,
            HashIteratorKind::Reverse(Values) => b.dict_reversevalueiterator,
            HashIteratorKind::Reverse(Items) => b.dict_reverseitemiterator,
            HashIteratorKind::Forward(Keys) => b.dict_keyiterator,
            HashIteratorKind::Forward(Values) => b.dict_valueiterator,
            HashIteratorKind::Forward(Items) => b.dict_itemiterator,
            HashIteratorKind::Set => b.set_iterator,
        };
        let total = std::mem::size_of::<MoltHeader>() + HashIteratorState::payload_size();
        let ptr = super::alloc_object_zeroed_unpublished_with_aux(
            py,
            total,
            if reverse {
                TYPE_ID_REVERSED
            } else {
                TYPE_ID_ITER
            },
            ObjectAuxPreselection::ClassInline,
        );
        if ptr.is_null() {
            return MoltObject::none().bits();
        }
        inc_ref_bits(py, target_bits);
        super::layout::iter_set_target_bits(ptr, target_bits);
        iter_set_index(
            ptr,
            if reverse {
                dict_entries(storage).len()
            } else {
                0
            },
        );
        HashIteratorState::at_payload(ptr).write(HashIteratorState::new(expected));
        if let Some(cache) = kind.result_cache() {
            let result = initial_rule_f_cache(py, cache, 2);
            if result.is_null() {
                dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
                return MoltObject::none().bits();
            }
            iter_set_cached_tuple(ptr, result);
        }
        if !super::object_init_class_edge_unpublished(
            py,
            ptr,
            class,
            super::ClassEdgeOwnership::Owned,
        ) {
            dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
            return raise_exception(
                py,
                BuiltinExc::SystemError,
                "hash iterator class publication failed",
            );
        }
        super::gc::gc_publish_initialized(py, ptr);
        MoltObject::from_ptr(ptr).bits()
    }
}

unsafe fn hash_iterator_finish(py: &PyToken<'_>, ptr: *mut u8) {
    unsafe {
        let target = super::layout::iter_take_target_bits(ptr);
        iter_set_index(ptr, ITER_EXHAUSTED);
        (*HashIteratorState::at_payload(ptr)).remaining = 0;
        // Only terminal retirement can release the last owner of these edges.
        // Its finalizers must not replace the original keys-changed error (or
        // manufacture an error when ordinary exhaustion entered cleanly).
        // An items iterator keeps its result tuple until deallocation (rule F).
        molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, target));
    }
}

struct HashIteratorRow<'a, 'py> {
    py: &'a PyToken<'py>,
    key: u64,
    value: u64,
}
impl Drop for HashIteratorRow<'_, '_> {
    fn drop(&mut self) {
        dec_ref_bits(self.py, self.key);
        dec_ref_bits(self.py, self.value);
    }
}
impl HashIteratorRow<'_, '_> {
    /// `items_cache` is an items iterator's result cache. As CPython's
    /// `dictiter_iternextitem` and `dictreviter_iternext` do, the step reuses
    /// it when only the iterator holds it, so an unpacking loop allocates no
    /// tuple per item.
    fn value(
        mut self,
        projection: DictionaryViewKind,
        items_cache: Option<(ResultCacheKind, *mut u8)>,
    ) -> u64 {
        if projection == DictionaryViewKind::Items
            && let Some((cache, cached)) = items_cache
        {
            let py = self.py;
            let Some(mut result) = (unsafe { result_step_target(py, cache, cached, 2) }) else {
                molt_cpython_abi::api::errors::with_preserved_error(|| drop(self));
                return MoltObject::none().bits();
            };
            let old_key = result.replace_owned(0, std::mem::take(&mut self.key));
            let old_value = result.replace_owned(1, std::mem::take(&mut self.value));
            dec_ref_bits(py, old_key);
            dec_ref_bits(py, old_value);
            return result.into_bits();
        }
        if projection == DictionaryViewKind::Items {
            let tuple = alloc_tuple(self.py, &[self.key, self.value]);
            if tuple.is_null() {
                // Allocation may have run callbacks that removed the dict's
                // owners. Retire our pinned row without replacing that error.
                molt_cpython_abi::api::errors::with_preserved_error(|| drop(self));
                MoltObject::none().bits()
            } else {
                MoltObject::from_ptr(tuple).bits()
            }
        } else if projection == DictionaryViewKind::Values {
            std::mem::take(&mut self.value)
        } else {
            std::mem::take(&mut self.key)
        }
    }
}

/// CPython commits position and remaining count before result allocation or
/// cached-result edge destruction. Size errors stay attached and sticky;
/// key-count failure and exhaustion release the target permanently.
unsafe fn hash_iterator_step<'a, 'py>(
    py: &'a PyToken<'py>,
    ptr: *mut u8,
    kind: HashIteratorKind,
) -> Result<Option<HashIteratorRow<'a, 'py>>, ()> {
    unsafe {
        let Some(target) = obj_from_bits(iter_target_bits(ptr)).as_ptr() else {
            return Ok(None);
        };
        let Some(target) = HashIteratorTarget::resolve(target) else {
            return Ok(None);
        };
        let storage = target.storage();
        let set = kind == HashIteratorKind::Set;
        let reverse = kind.is_reverse();
        let len = if set {
            set_len(storage)
        } else {
            dict_len(storage)
        };
        let state = HashIteratorState::at_payload(ptr);
        if !(*state).observe_size(len) {
            raise_exception::<()>(
                py,
                BuiltinExc::RuntimeError,
                if set {
                    "Set changed size during iteration"
                } else {
                    "dictionary changed size during iteration"
                },
            );
            return Err(());
        }
        let mut cursor = iter_index(ptr);
        let selected = if set {
            set_next_entry(storage, &mut cursor).map(|row| (row.key, 0))
        } else if reverse {
            // Same-size mutation can replace the backing with a shorter row
            // array. CPython 3.15 exhausts the reverse iterator in this case.
            let entries = dict_entries(storage);
            if cursor > entries.len() {
                if super::ops_sys::runtime_target_at_least(py, 3, 15) {
                    hash_iterator_finish(py, ptr);
                    return Ok(None);
                }
                cursor = entries.len();
            }
            let mut selected = None;
            while cursor > 0 {
                cursor -= 1;
                let row = entries[cursor];
                if row.hash.is_some() {
                    selected = Some((row.key, row.value));
                    break;
                }
            }
            selected
        } else {
            dict_next_entry(storage, &mut cursor).map(|row| (row.key, row.value))
        };
        let Some((key, value)) = selected else {
            hash_iterator_finish(py, ptr);
            return Ok(None);
        };
        let remaining = (*state).remaining;
        if !set
            && remaining == 0
            && (!reverse || super::ops_sys::runtime_target_at_least(py, 3, 15))
        {
            raise_exception::<()>(
                py,
                BuiltinExc::RuntimeError,
                "dictionary keys changed during iteration",
            );
            hash_iterator_finish(py, ptr);
            return Err(());
        }
        inc_ref_bits(py, key);
        inc_ref_bits(py, value);
        iter_set_index(ptr, cursor);
        (*state).remaining = remaining - 1;
        Ok(Some(HashIteratorRow { py, key, value }))
    }
}

/// Publish initialized iterator storage and eagerly pin constant-work classes.
/// String class classification is deferred until observation or source retirement.
unsafe fn publish_native_iterator(py: &PyToken<'_>, ptr: *mut u8) -> bool {
    unsafe {
        if object_type_id(ptr) == TYPE_ID_ITER
            && obj_from_bits(iter_target_bits(ptr))
                .as_ptr()
                .is_some_and(|target| object_type_id(target) == TYPE_ID_STRING)
        {
            // The ClassInline word is initialized zero. A short prefix read
            // must not classify all source bytes; type observation or live
            // source retirement will fill this lane through the shared owner.
            // Establish class anchors now, so later GC clear cannot allocate.
            let _ = builtin_classes(py);
            super::gc::gc_publish_initialized(py, ptr);
            return true;
        }
        let class = crate::builtins::type_ops::type_of_bits(py, MoltObject::from_ptr(ptr).bits());
        if !super::object_init_class_edge_unpublished(
            py,
            ptr,
            class,
            super::ClassEdgeOwnership::Owned,
        ) {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "native iterator class publication failed",
            );
            dec_ref_bits(py, MoltObject::from_ptr(ptr).bits());
            return false;
        }
        super::gc::gc_publish_initialized(py, ptr);
        true
    }
}

/// Resolve the sole deferred native class while its immutable source is live.
/// ClassInline was selected and zero-initialized by construction, and class
/// anchors already exist. Publication cannot allocate or invoke Python. A live
/// type query and source retirement use this same owner; terminal destruction
/// deliberately never calls it, keeping prefix-only iteration/drop scan-free.
pub(crate) unsafe fn resolve_deferred_iterator_class(py: &PyToken<'_>, ptr: *mut u8) -> u64 {
    unsafe {
        debug_assert_eq!(object_type_id(ptr), TYPE_ID_ITER);
        let existing = object_class_bits(ptr);
        if existing != 0 {
            return existing;
        }
        let Some(target) = obj_from_bits(iter_target_bits(ptr)).as_ptr() else {
            return 0;
        };
        if object_type_id(target) != TYPE_ID_STRING {
            return 0;
        }
        let builtins = builtin_classes(py);
        let class = if super::layout::StringStorage::is_ascii(target) {
            builtins.str_ascii_iterator
        } else {
            builtins.str_iterator
        };
        // The only deferred producer preselects this stable class lane. A
        // missing lane or committed-dead receiver violates that internal proof.
        assert!(super::object_replace_class_edge(
            py,
            ptr,
            class,
            super::ClassEdgeOwnership::Owned
        ));
        class
    }
}

/// `iter(alias)` again, or `iter(())` after the one item.
pub(crate) extern "C" fn generic_alias_iterator_reduce(context: u64, bits: u64) -> u64 {
    let py = unsafe { crate::PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let target = obj_from_bits(bits)
            .as_ptr()
            .map_or(MoltObject::none().bits(), |ptr| unsafe {
                iter_target_bits(ptr)
            });
        let empty;
        let source = if obj_from_bits(target).is_none() {
            let ptr = alloc_tuple(py, &[]);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            empty = unsafe {
                molt_runtime_core::ProtectedRuntimeValue::from_owned_bits(
                    py.core_token(),
                    MoltObject::from_ptr(ptr).bits(),
                )
            };
            empty.bits()
        } else {
            target
        };
        crate::builtins::functions::native_callable::builtin_call_reduction(
            py,
            crate::NameId::Iter,
            &[source],
        )
    })
}

pub(crate) extern "C" fn list_iterator_length_hint(__context: u64, bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(ptr) = obj_from_bits(bits).as_ptr() else {
            return raise_exception(py, BuiltinExc::TypeError, "list iterator required");
        };
        unsafe {
            let b = builtin_classes(py);
            let class = object_class_bits(ptr);
            let reverse = class == b.list_reverseiterator;
            if !reverse && class != b.list_iterator {
                return raise_exception(py, BuiltinExc::TypeError, "list iterator required");
            }
            let target = iter_target_bits(ptr);
            let index = iter_index(ptr);
            let Some(list) = crate::object::list_storage::ListStorage::from_bits(py, target) else {
                return MoltObject::from_int(0).bits();
            };
            let Some(len) = list.len() else {
                return MoltObject::none().bits();
            };
            let remaining = if reverse {
                if index <= len { index } else { 0 }
            } else {
                len.saturating_sub(index)
            };
            int_bits_from_i64(py, remaining as i64)
        }
    })
}

pub(crate) extern "C" fn hash_iterator_length_hint(__context: u64, bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(ptr) = obj_from_bits(bits).as_ptr() else {
            return raise_exception(py, BuiltinExc::TypeError, "hash iterator required");
        };
        unsafe {
            let Some(kind) = hash_iterator_kind(py, ptr) else {
                return raise_exception(py, BuiltinExc::TypeError, "hash iterator required");
            };
            let remaining = if let Some(target) = obj_from_bits(iter_target_bits(ptr))
                .as_ptr()
                .and_then(|target| HashIteratorTarget::resolve(target))
                .map(|target| target.storage())
            {
                let len = if kind == HashIteratorKind::Set {
                    set_len(target)
                } else {
                    dict_len(target)
                };
                let state = &*HashIteratorState::at_payload(ptr);
                if state.matches_size(len) {
                    state.remaining
                } else {
                    0
                }
            } else {
                0
            };
            if kind == HashIteratorKind::Set {
                int_bits_from_i64(py, remaining as i64)
            } else {
                int_bits_from_i128(py, remaining as usize as i128)
            }
        }
    })
}

/// Retire the target before releasing any edge that can reenter the iterator.
unsafe fn iter_finish(py: &PyToken<'_>, iter_ptr: *mut u8) {
    unsafe {
        resolve_deferred_iterator_class(py, iter_ptr);
        let target = super::layout::iter_take_target_bits(iter_ptr);
        iter_set_index(iter_ptr, ITER_EXHAUSTED);
        cached_pair_clear(py, iter_pair_slot(iter_ptr));
        dec_ref_bits(py, target);
    }
}

unsafe fn weak_container_iter_advance(
    _py: &PyToken<'_>,
    iter_ptr: *mut u8,
    state_ptr: *mut u8,
) -> Result<Option<u64>, ()> {
    let state = unsafe { WeakIteratorState::at_payload(iter_ptr) };
    let cursor = WeakOrderCursor::decode(unsafe { iter_index(iter_ptr) }).ok_or_else(|| {
        raise_exception::<()>(_py, BuiltinExc::SystemError, "invalid weak iterator cursor")
    })?;
    let version = match unsafe { (*state).phase() } {
        WeakIteratorPhase::Finished => return Ok(None),
        WeakIteratorPhase::Active(version) => version,
        WeakIteratorPhase::Unstarted => {
            let started =
                match crate::object::weak_container::weakcontainer_iter_begin(_py, state_ptr) {
                    Ok(Some(started)) => started,
                    Ok(None) => {
                        unsafe { (*state).finish() };
                        return Ok(None);
                    }
                    Err(_) => return Err(()),
                };
            unsafe { (*state).start(started) };
            started
        }
    };
    let projection = unsafe { (*state).projection };
    match crate::object::weak_container::weakcontainer_iter_next_value(
        _py, state_ptr, cursor, version, projection,
    ) {
        Ok(Some((next, value))) => {
            unsafe { iter_set_index(iter_ptr, next.encode()) };
            Ok(Some(value))
        }
        terminal => {
            // Pending-entry cleanup may invoke finalizers that advance this
            // iterator again. Publish termination before those callbacks and
            // pin the state: a reentrant next can release the iterator's target
            // through iter_finish while the outer cleanup still drains it.
            inc_ref_bits(_py, MoltObject::from_ptr(state_ptr).bits());
            let state_guard = PtrDropGuard::new(_py, state_ptr);
            unsafe { (*state).finish() };
            crate::object::weak_container::weakcontainer_iter_finish(_py, state_ptr);
            drop(state_guard);
            if terminal.is_err() || exception_pending(_py) {
                Err(())
            } else {
                Ok(None)
            }
        }
    }
}

type IterationResult = Result<SpecialIterationStep, ()>;

#[inline]
fn exhausted() -> IterationResult {
    Ok(SpecialIterationStep::Exhausted(MoltObject::none().bits()))
}

fn not_an_iterator(py: &PyToken<'_>) -> IterationResult {
    raise_exception::<()>(py, BuiltinExc::TypeError, "object is not an iterator");
    Err(())
}

/// A failure that left no exception still has to report one.
fn invalid_iterator_state(py: &PyToken<'_>) -> IterationResult {
    if !exception_pending(py) {
        raise_exception::<()>(
            py,
            BuiltinExc::SystemError,
            "iterator target state is invalid",
        );
    }
    Err(())
}

/// One native iterator advance: the runtime's `tp_iternext` (CPython
/// `Objects/abstract.c` `PyIter_Next`; `FOR_ITER` calls the slot directly).
/// Runtime iterator kinds dispatch on their heap type id. Native classes
/// dispatch on the native next word of their exact class, which a Python
/// subclass never inherits, so its `__next__` override always runs. None means
/// the receiver has no native advance and uses the `__next__` protocol. A
/// native step is never `Missing`; items and exhaustion payloads each own one
/// reference, and `Err` means an exception is pending. No step builds a
/// `(value, done)` pair: that ABI is a projection (`molt_iter_next`).
#[inline(always)]
fn native_step(
    py: &PyToken<'_>,
    iter_bits: u64,
    exhaustion: IterationExhaustion,
) -> Option<IterationResult> {
    let ptr = maybe_ptr_from_bits(iter_bits)?;
    // Exact sequence storage has no Python slot call. Keep its scalar advance
    // free of an exception-stack transaction, as the unboxed fast path was.
    if unsafe { object_type_id(ptr) == TYPE_ID_ITER && iterates_sequence_target(ptr) } {
        return Some(unsafe { sequence_iterator_next(py, ptr) });
    }
    // Proved hash storage has the same direct typed-step contract: no Python
    // slot and no StopIteration to reinterpret. Allocation and terminal edge
    // retirement retain their local error custody in the shared hash owner.
    if unsafe { matches!(object_type_id(ptr), TYPE_ID_ITER | TYPE_ID_REVERSED) }
        && let Some(kind) = unsafe { hash_iterator_kind(py, ptr) }
    {
        return Some(unsafe { hash_iterator_next(py, ptr, kind) });
    }
    let frame = crate::builtins::exceptions::ExceptionStackScope::push(py);
    let result = (|| unsafe {
        Some(match object_type_id(ptr) {
            TYPE_ID_ITER => sequence_iterator_next(py, ptr),
            TYPE_ID_ENUMERATE => enumerate_next(py, ptr, exhaustion),
            TYPE_ID_ZIP => zip_next(py, ptr, exhaustion),
            TYPE_ID_MAP => map_next(py, ptr, exhaustion),
            TYPE_ID_FILTER => filter_next(py, ptr, exhaustion),
            TYPE_ID_REVERSED => reversed_next(py, ptr),
            TYPE_ID_CALL_ITER => call_iter_next(py, ptr),
            // Send owns completion, including terminal binding release.
            TYPE_ID_GENERATOR => generator_next_step(py, ptr),
            TYPE_ID_GLOB_ITER => glob_iter_next(py, ptr),
            _ => {
                let class = obj_from_bits(object_class_bits(ptr)).as_ptr()?;
                let next = crate::object::layout::class_native_next(class)?;
                class_native_next_step(py, next, iter_bits)
            }
        })
    })();
    if exception_pending(py) {
        if let Some(Ok(
            SpecialIterationStep::Item(value) | SpecialIterationStep::Exhausted(value),
        )) = result
        {
            dec_ref_bits(py, value);
        }
        return Some(crate::object::iterable::finish_iteration_error(
            py,
            SpecialIterationKind::Next,
            exhaustion,
            frame,
        ));
    }
    drop(frame);
    result
}

/// The common sequence targets of a TYPE_ID_ITER, none a hash iterator's.
#[inline]
unsafe fn iterates_sequence_target(ptr: *mut u8) -> bool {
    unsafe {
        obj_from_bits(iter_target_bits(ptr))
            .as_ptr()
            .is_some_and(|target| {
                matches!(
                    object_type_id(target),
                    TYPE_ID_LIST
                        | TYPE_ID_TUPLE
                        | TYPE_ID_RANGE
                        | TYPE_ID_LIST_INT
                        | TYPE_ID_LIST_BOOL
                        | TYPE_ID_STRING
                        | TYPE_ID_BYTES
                        | TYPE_ID_BYTEARRAY
                )
            })
    }
}

/// Call an exact native class's advance. A raised StopIteration is
/// exhaustion and keeps its value, as when `tp_iternext` leaves it set.
fn class_native_next_step(
    py: &PyToken<'_>,
    next: crate::object::layout::NativeNextFn,
    iter_bits: u64,
) -> IterationResult {
    let value = {
        let _baseline = crate::call::ExceptionBaselineGuard::new();
        unsafe { next(py.attached_context(), iter_bits) }
    };
    // The shared advance transaction owns exact exception preservation versus
    // normalized loop exhaustion, including a native callback's StopIteration.
    if exception_pending(py) {
        dec_ref_bits(py, value);
        Err(())
    } else {
        Ok(SpecialIterationStep::Item(value))
    }
}

/// A generator's `tp_iternext` (CPython's `gen_iternext`): its typed resume
/// step, with no `(value, done)` tuple.
#[inline]
unsafe fn generator_next_step(py: &PyToken<'_>, ptr: *mut u8) -> IterationResult {
    use crate::async_rt::generators::{GeneratorStep, generator_send_step};
    match unsafe { generator_send_step(py, ptr, MoltObject::none().bits()) } {
        Ok(GeneratorStep::Yielded(value)) => Ok(SpecialIterationStep::Item(value)),
        Ok(GeneratorStep::Returned(value)) => Ok(SpecialIterationStep::Exhausted(value)),
        Ok(GeneratorStep::Pending) => {
            // Only an async generator's own operations drive an awaiting body.
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "generator awaited outside its async generator",
            );
            Err(())
        }
        Err(()) => Err(()),
    }
}

#[inline(always)]
unsafe fn hash_iterator_next(
    py: &PyToken<'_>,
    ptr: *mut u8,
    kind: HashIteratorKind,
) -> IterationResult {
    unsafe {
        match hash_iterator_step(py, ptr, kind) {
            Err(()) => Err(()),
            Ok(None) if exception_pending(py) => Err(()),
            Ok(None) => exhausted(),
            Ok(Some(row)) => {
                // An items iterator's cached tuple slot holds its result tuple
                // (`pair_cache_slot` yields it to no one else).
                let items_cache = kind
                    .result_cache()
                    .map(|cache| (cache, super::layout::iter_cached_tuple(ptr)));
                let value = row.value(kind.projection(), items_cache);
                if exception_pending(py) {
                    molt_cpython_abi::api::errors::with_preserved_error(|| {
                        dec_ref_bits(py, value);
                    });
                    Err(())
                } else {
                    Ok(SpecialIterationStep::Item(value))
                }
            }
        }
    }
}

unsafe fn glob_iter_next(py: &PyToken<'_>, ptr: *mut u8) -> IterationResult {
    // Lazy glob iterator: advance the native streaming state by one path.
    let value = unsafe { crate::builtins::io_path_utils::glob_iter_next_value(py, ptr) };
    if exception_pending(py) {
        dec_ref_bits(py, value);
        return Err(());
    }
    // Paths are always str/bytes, so None marks only the end of the stream.
    if obj_from_bits(value).is_none() {
        return exhausted();
    }
    Ok(SpecialIterationStep::Item(value))
}

/// The `(idx, val)` result tuple cache of an enumerate object.
#[inline]
unsafe fn enumerate_pair_slot(ptr: *mut u8) -> *mut *mut u8 {
    unsafe { &raw mut (*ptr.cast::<EnumeratePayload>()).item }
}

/// One enumerate step, as CPython's `enum_next`: the inner item, then the
/// counter advance. `Ok(Ok((idx, val)))` owns both; `Ok(Err(payload))` is
/// exhaustion with its owned payload. Exhaustion and errors keep the result
/// cache, as rule F does. The tuple projection (`enumerate_next`) and the
/// fused pair step (`molt_iter_next_unpack2`) share it.
unsafe fn enumerate_advance(
    py: &PyToken<'_>,
    ptr: *mut u8,
    exhaustion: IterationExhaustion,
) -> Result<Result<(u64, u64), u64>, ()> {
    unsafe {
        let value = match iteration_step(py, enumerate_target_bits(ptr), exhaustion) {
            Ok(SpecialIterationStep::Item(value)) => value,
            // CPython leaves the inner StopIteration set, so its value
            // reaches `yield from enumerate(gen)`.
            Ok(SpecialIterationStep::Exhausted(payload)) => return Ok(Err(payload)),
            Ok(SpecialIterationStep::Missing) => {
                let _ = not_an_iterator(py);
                return Err(());
            }
            Err(()) => return Err(()),
        };
        let idx_bits = enumerate_index_bits(ptr);
        // The counter is an int; molt_add owns the BigInt promotion.
        let next_bits = match to_i64(obj_from_bits(idx_bits)).and_then(|i| i.checked_add(1)) {
            Some(next) => int_bits_from_i64(py, next),
            None => molt_add_attached_body(py, idx_bits, MoltObject::from_int(1).bits()),
        };
        if obj_from_bits(next_bits).is_none() {
            molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, value));
            return Err(());
        }
        // The counter's reference moves to the caller with its index.
        enumerate_set_index_bits(ptr, next_bits);
        Ok(Ok((idx_bits, value)))
    }
}

unsafe fn enumerate_next(
    py: &PyToken<'_>,
    ptr: *mut u8,
    exhaustion: IterationExhaustion,
) -> IterationResult {
    unsafe {
        let (idx_bits, value) = match enumerate_advance(py, ptr, exhaustion)? {
            Ok(pair) => pair,
            Err(payload) => return Ok(SpecialIterationStep::Exhausted(payload)),
        };
        let Some(mut result) =
            result_step_target(py, ResultCacheKind::Enumerate, *enumerate_pair_slot(ptr), 2)
        else {
            molt_cpython_abi::api::errors::with_preserved_error(|| {
                dec_ref_bits(py, idx_bits);
                dec_ref_bits(py, value);
            });
            return Err(());
        };
        // As enum_next: publish both items, then release the old ones.
        let old_index = result.replace_owned(0, idx_bits);
        let old_value = result.replace_owned(1, value);
        dec_ref_bits(py, old_index);
        dec_ref_bits(py, old_value);
        Ok(SpecialIterationStep::Item(result.into_bits()))
    }
}

unsafe fn call_iter_next(py: &PyToken<'_>, ptr: *mut u8) -> IterationResult {
    unsafe {
        let call_bits = call_iter_callable_bits(ptr);
        if obj_from_bits(call_bits).is_none() {
            return exhausted();
        }
        inc_ref_bits(py, call_bits);
        let val_bits = call_callable0(py, call_bits);
        dec_ref_bits(py, call_bits);
        if exception_pending(py) {
            dec_ref_bits(py, val_bits);
            let exception = molt_exception_last_pending_attached_body(py);
            let stop = crate::builtins::exceptions::exception_matches_kind(
                py,
                exception,
                crate::BuiltinExc::StopIteration,
            );
            if stop {
                clear_exception(py);
                call_iter_finish(py, ptr);
            }
            dec_ref_bits(py, exception);
            return if stop { exhausted() } else { Err(()) };
        }
        // The callable can recursively exhaust this same iterator.
        // Reload its sentinel only after that call has completed.
        if obj_from_bits(call_iter_callable_bits(ptr)).is_none() {
            dec_ref_bits(py, val_bits);
            return exhausted();
        }
        let sentinel_bits = call_iter_sentinel_bits(ptr);
        inc_ref_bits(py, sentinel_bits);
        let outcome = crate::object::ops_compare::compare_object_eq_bool(
            py,
            obj_from_bits(sentinel_bits),
            obj_from_bits(val_bits),
        );
        dec_ref_bits(py, sentinel_bits);
        match outcome {
            crate::object::ops_compare::CompareBoolOutcome::True => {
                call_iter_finish(py, ptr);
                dec_ref_bits(py, val_bits);
                exhausted()
            }
            crate::object::ops_compare::CompareBoolOutcome::Error => {
                dec_ref_bits(py, val_bits);
                Err(())
            }
            crate::object::ops_compare::CompareBoolOutcome::False
            | crate::object::ops_compare::CompareBoolOutcome::NotComparable => {
                Ok(SpecialIterationStep::Item(val_bits))
            }
        }
    }
}

/// Owned values gathered from parallel inputs; short rows stay on the stack.
struct OwnedRow<'a, 'py> {
    py: &'a PyToken<'py>,
    inline: [u64; 4],
    spilled: Vec<u64>,
    len: usize,
}

impl<'a, 'py> OwnedRow<'a, 'py> {
    fn new(py: &'a PyToken<'py>, capacity: usize) -> Self {
        Self {
            py,
            inline: [0; 4],
            spilled: if capacity > 4 {
                Vec::with_capacity(capacity)
            } else {
                Vec::new()
            },
            len: 0,
        }
    }

    fn push(&mut self, value: u64) {
        if self.spilled.capacity() == 0 {
            self.inline[self.len] = value;
        } else {
            self.spilled.push(value);
        }
        self.len += 1;
    }

    fn as_slice(&self) -> &[u64] {
        if self.spilled.capacity() == 0 {
            &self.inline[..self.len]
        } else {
            &self.spilled
        }
    }
}

impl Drop for OwnedRow<'_, '_> {
    fn drop(&mut self) {
        // CPython's map_next releases its argument stack in order, on success
        // and on a failed input alike.
        for &value in self.as_slice() {
            dec_ref_bits(self.py, value);
        }
    }
}

unsafe fn map_next(
    py: &PyToken<'_>,
    ptr: *mut u8,
    exhaustion: IterationExhaustion,
) -> IterationResult {
    unsafe {
        let func_bits = map_func_bits(ptr);
        let iters_ptr = map_iters_ptr(ptr);
        let count = if iters_ptr.is_null() {
            0
        } else {
            (*iters_ptr).len()
        };
        if count == 0 {
            return exhausted();
        }
        let mut inputs = OwnedRow::new(py, count);
        let strict = super::layout::map_strict_bits(ptr) == MoltObject::from_bool(true).bits();
        if let Err(stop) = step_inputs(
            py,
            &*iters_ptr,
            step_policy(strict, exhaustion),
            |_, value| inputs.push(value),
        ) {
            // CPython's map_next checks the other inputs of a strict map, then
            // releases the items it already took.
            return step_stopped(py, "map", iters_ptr, strict, stop);
        }
        // Positional calls bind defaults (e.g. def f(x, y=...)) only when the
        // callee needs it, as CPython's map_next vectorcalls its function.
        let res_bits = match *inputs.as_slice() {
            [a] => call_callable1(py, func_bits, a),
            [a, b] => call_callable2(py, func_bits, a, b),
            [a, b, c] => call_callable3(py, func_bits, a, b, c),
            ref args => crate::call::bind::call_bind_borrowed(py, func_bits, None, args, &[], &[]),
        };
        drop(inputs);
        if exception_pending(py) {
            dec_ref_bits(py, res_bits);
            return Err(());
        }
        Ok(SpecialIterationStep::Item(res_bits))
    }
}

unsafe fn filter_next(
    py: &PyToken<'_>,
    ptr: *mut u8,
    exhaustion: IterationExhaustion,
) -> IterationResult {
    unsafe {
        let func_bits = filter_func_bits(ptr);
        let iter_bits = filter_iter_bits(ptr);
        loop {
            let value = match iteration_step(py, iter_bits, exhaustion)? {
                SpecialIterationStep::Item(value) => value,
                // CPython filter_next leaves the input's StopIteration set.
                SpecialIterationStep::Exhausted(payload) => {
                    return Ok(SpecialIterationStep::Exhausted(payload));
                }
                SpecialIterationStep::Missing => return not_an_iterator(py),
            };
            let keep = if obj_from_bits(func_bits).is_none() {
                is_truthy(py, obj_from_bits(value))
            } else {
                let pred_bits = call_callable1(py, func_bits, value);
                let keep = !exception_pending(py) && is_truthy(py, obj_from_bits(pred_bits));
                dec_ref_bits(py, pred_bits);
                keep
            };
            // The predicate, or the item's own __bool__, may have raised.
            if exception_pending(py) {
                dec_ref_bits(py, value);
                return Err(());
            }
            if keep {
                return Ok(SpecialIterationStep::Item(value));
            }
            dec_ref_bits(py, value);
        }
    }
}

unsafe fn zip_next(
    py: &PyToken<'_>,
    ptr: *mut u8,
    exhaustion: IterationExhaustion,
) -> IterationResult {
    unsafe {
        let iters_ptr = zip_iters_ptr(ptr);
        if iters_ptr.is_null() || (&*iters_ptr).is_empty() {
            return exhausted();
        }
        let iters = &*iters_ptr;
        let strict = zip_strict_bits(ptr) == MoltObject::from_bool(true).bits();
        let cached = obj_from_bits(super::layout::zip_result_bits(ptr))
            .as_ptr()
            .unwrap_or(std::ptr::null_mut());
        let Some(mut result) = result_step_target(py, ResultCacheKind::Zip, cached, iters.len())
        else {
            return Err(());
        };
        match step_inputs(
            py,
            iters,
            step_policy(strict, exhaustion),
            |index, value| {
                let old = result.replace_owned(index, value);
                dec_ref_bits(py, old);
            },
        ) {
            Ok(()) => Ok(SpecialIterationStep::Item(result.into_bits())),
            Err(stop) => {
                drop(result);
                step_stopped(py, "zip", iters_ptr, strict, stop)
            }
        }
    }
}

/// Why a step of a zip or a map stopped before every input yielded.
enum StepStop {
    /// Input `index` ran out with its owned exhaustion payload.
    Exhausted { index: usize, payload: u64 },
    /// An input is not an iterator.
    Missing,
    /// An input raised; the exception is pending.
    Raised,
}

#[inline]
fn step_policy(strict: bool, exhaustion: IterationExhaustion) -> IterationExhaustion {
    if strict {
        IterationExhaustion::Normalize
    } else {
        exhaustion
    }
}

/// Step each input once, in order, handing each owned item to `put`. `map_next`,
/// the tuple projection (`zip_next`) and the fused pair step share it; each
/// releases its partial items and then reports the stop through `step_stopped`.
unsafe fn step_inputs(
    py: &PyToken<'_>,
    iters: &[u64],
    policy: IterationExhaustion,
    mut put: impl FnMut(usize, u64),
) -> Result<(), StepStop> {
    for (index, &iterator) in iters.iter().enumerate() {
        match iteration_step(py, iterator, policy) {
            Ok(SpecialIterationStep::Item(value)) => put(index, value),
            Ok(SpecialIterationStep::Exhausted(payload)) => {
                return Err(StepStop::Exhausted { index, payload });
            }
            Ok(SpecialIterationStep::Missing) => return Err(StepStop::Missing),
            Err(()) => return Err(StepStop::Raised),
        }
    }
    Ok(())
}

/// The outcome of a step that `stop` ended, as CPython's `zip_next` and `map_next`.
unsafe fn step_stopped(
    py: &PyToken<'_>,
    function: &str,
    iters_ptr: *mut crate::object::molt_vec::MoltVec<u64>,
    strict: bool,
    stop: StepStop,
) -> IterationResult {
    match stop {
        StepStop::Exhausted { index, payload } => {
            if exception_pending(py) {
                molt_cpython_abi::api::errors::with_preserved_error(|| {
                    dec_ref_bits(py, payload);
                });
                return Err(());
            }
            if strict {
                molt_cpython_abi::api::errors::with_preserved_error(|| {
                    dec_ref_bits(py, payload);
                });
                unsafe { strict_mismatch(py, function, iters_ptr, index) }
            } else {
                Ok(SpecialIterationStep::Exhausted(payload))
            }
        }
        StepStop::Missing => not_an_iterator(py),
        StepStop::Raised => Err(()),
    }
}

/// CPython's strict check: input `index` ran out first. A later input that
/// still yields is "longer"; an earlier one that yielded makes this "shorter".
unsafe fn strict_mismatch(
    py: &PyToken<'_>,
    function: &str,
    iters_ptr: *mut crate::object::molt_vec::MoltVec<u64>,
    index: usize,
) -> IterationResult {
    let preceding = |last: usize| -> String {
        if last <= 1 {
            "argument 1".to_string()
        } else {
            format!("arguments 1-{last}")
        }
    };
    if index > 0 {
        let msg = format!(
            "{function}() argument {} is shorter than {}",
            index + 1,
            preceding(index)
        );
        raise_exception::<()>(py, BuiltinExc::ValueError, &msg);
        return Err(());
    }
    let count = unsafe { (*iters_ptr).len() };
    for other in 1..count {
        match iteration_step(
            py,
            unsafe { (&*iters_ptr)[other] },
            IterationExhaustion::Normalize,
        )? {
            SpecialIterationStep::Item(value) => {
                dec_ref_bits(py, value);
                let msg = format!(
                    "{function}() argument {} is longer than {}",
                    other + 1,
                    preceding(other)
                );
                raise_exception::<()>(py, BuiltinExc::ValueError, &msg);
                return Err(());
            }
            SpecialIterationStep::Exhausted(payload) => dec_ref_bits(py, payload),
            SpecialIterationStep::Missing => return not_an_iterator(py),
        }
    }
    exhausted()
}

/// The next owned value of a reverse sequence iterator and its new cursor.
unsafe fn reversed_target_next(
    py: &PyToken<'_>,
    ptr: *mut u8,
    target_bits: u64,
    target_ptr: *mut u8,
    idx: usize,
) -> Result<Option<(usize, u64)>, ()> {
    unsafe {
        let target_type = object_type_id(target_ptr);
        if target_type == TYPE_ID_FOREIGN
            && crate::object::list_storage::native_list(target_bits).is_some()
        {
            let list =
                crate::object::list_storage::ListStorage::from_bits(py, target_bits).ok_or(())?;
            let len = list.len().ok_or(())?;
            if idx == 0 || idx > len {
                return Ok(None);
            }
            let item = list.item(idx - 1).ok_or(())?;
            return Ok(Some((idx - 1, item.into_bits())));
        }
        match target_type {
            TYPE_ID_LIST | TYPE_ID_TUPLE => {
                let len = crate::object::seq_access::len(target_ptr);
                let idx = if idx > len { 0 } else { idx };
                if idx == 0 {
                    return Ok(None);
                }
                Ok(crate::object::seq_access::pin_item(py, target_ptr, idx - 1)
                    .map(|item| (idx - 1, item.into_bits())))
            }
            TYPE_ID_LIST_INT => {
                let elems = crate::object::layout::list_int_vec_ref(target_ptr);
                let idx = if idx > elems.len() { 0 } else { idx };
                Ok((idx != 0).then(|| (idx - 1, MoltObject::from_int(elems[idx - 1]).bits())))
            }
            TYPE_ID_LIST_BOOL => {
                let elems = crate::object::layout::list_bool_vec_ref(target_ptr);
                let idx = if idx > elems.len() { 0 } else { idx };
                Ok(
                    (idx != 0)
                        .then(|| (idx - 1, MoltObject::from_bool(elems[idx - 1] != 0).bits())),
                )
            }
            TYPE_ID_RANGE => {
                let (start, stop, step) = range_components_bigint(target_ptr).ok_or(())?;
                let len = range_len_bigint(&start, &stop, &step);
                let idx = idx.min(len.to_usize().unwrap_or(idx));
                if idx == 0 {
                    return Ok(None);
                }
                let value = start + step * BigInt::from((idx - 1) as u64);
                let bits = int_bits_from_bigint(py, value);
                if obj_from_bits(bits).is_none() {
                    return Err(());
                }
                Ok(Some((idx - 1, bits)))
            }
            TYPE_ID_STRING => {
                let bytes =
                    std::slice::from_raw_parts(string_bytes(target_ptr), string_len(target_ptr));
                let idx = idx.min(bytes.len());
                if idx == 0 {
                    return Ok(None);
                }
                let (next_idx, code) = molt_obj_model::text_storage::step(bytes, idx, true)
                    .expect("nonempty Python string prefix");
                let out_ptr = super::builders::alloc_character(py, code);
                if out_ptr.is_null() {
                    // CPython reversed_next retires its sequence on retrieval
                    // failure without clearing MemoryError.
                    iter_set_index(ptr, 0);
                    super::layout::iter_set_target_bits(ptr, MoltObject::none().bits());
                    dec_ref_bits(py, target_bits);
                    return Err(());
                }
                Ok(Some((next_idx, MoltObject::from_ptr(out_ptr).bits())))
            }
            TYPE_ID_BYTES | TYPE_ID_BYTEARRAY => {
                let bytes =
                    std::slice::from_raw_parts(bytes_data(target_ptr), bytes_len(target_ptr));
                let idx = idx.min(bytes.len());
                Ok((idx != 0)
                    .then(|| (idx - 1, MoltObject::from_int(bytes[idx - 1] as i64).bits())))
            }
            _ => Ok(None),
        }
    }
}

unsafe fn reversed_next(py: &PyToken<'_>, ptr: *mut u8) -> IterationResult {
    unsafe {
        let target_bits = iter_target_bits(ptr);
        let target_ptr = obj_from_bits(target_bits).as_ptr();
        let next = match target_ptr {
            Some(target_ptr) => {
                match reversed_target_next(py, ptr, target_bits, target_ptr, iter_index(ptr)) {
                    Ok(next) => next,
                    Err(()) => return invalid_iterator_state(py),
                }
            }
            None => None,
        };
        if let Some((next_idx, value)) = next {
            iter_set_index(ptr, next_idx);
            return Ok(SpecialIterationStep::Item(value));
        }
        iter_set_index(ptr, 0);
        if object_class_bits(ptr) == builtin_classes(py).list_reverseiterator
            || target_ptr.is_some_and(|target| object_type_id(target) == TYPE_ID_STRING)
        {
            super::layout::iter_set_target_bits(ptr, MoltObject::none().bits());
            dec_ref_bits(py, target_bits);
        }
        exhausted()
    }
}

/// Exhaust a sequence iterator: retire its target, then report the end.
unsafe fn sequence_iterator_finish(py: &PyToken<'_>, ptr: *mut u8) -> IterationResult {
    unsafe { iter_finish(py, ptr) };
    exhausted()
}

#[inline]
unsafe fn sequence_iterator_next(py: &PyToken<'_>, ptr: *mut u8) -> IterationResult {
    unsafe {
        let target_bits = iter_target_bits(ptr);
        let idx = iter_index(ptr);
        // Exhaustion released the target.
        let Some(target_ptr) = obj_from_bits(target_bits).as_ptr() else {
            return exhausted();
        };
        match object_type_id(target_ptr) {
            // A list mutation between steps may resize its backing, so no
            // backing reference survives the step.
            TYPE_ID_LIST => {
                let len = crate::object::seq_access::len(target_ptr);
                let item = if idx == ITER_EXHAUSTED || idx >= len {
                    None
                } else {
                    crate::object::seq_access::pin_item(py, target_ptr, idx)
                };
                let Some(item) = item else {
                    return sequence_iterator_finish(py, ptr);
                };
                iter_set_index(ptr, idx + 1);
                Ok(SpecialIterationStep::Item(item.into_bits()))
            }
            // One item, the starred alias. The step that gives it ends the
            // iterator, as CPython's `ga_iternext` drops its alias.
            TYPE_ID_GENERIC_ALIAS => {
                let starred = crate::object::builders::alloc_unpacked_alias(py, target_ptr);
                if starred.is_null() {
                    return Err(());
                }
                iter_finish(py, ptr);
                Ok(SpecialIterationStep::Item(
                    MoltObject::from_ptr(starred).bits(),
                ))
            }
            TYPE_ID_TUPLE => {
                let len = crate::object::seq_access::len(target_ptr);
                let item = if idx == ITER_EXHAUSTED || idx >= len {
                    None
                } else {
                    crate::object::seq_access::item(target_ptr, idx)
                };
                let Some(value) = item else {
                    return sequence_iterator_finish(py, ptr);
                };
                inc_ref_bits(py, value);
                iter_set_index(ptr, idx + 1);
                Ok(SpecialIterationStep::Item(value))
            }
            TYPE_ID_RANGE => {
                if idx == ITER_EXHAUSTED {
                    return sequence_iterator_finish(py, ptr);
                }
                if let Some((start, stop, step)) = range_components_i64(target_ptr) {
                    let Some(value) = range_value_at_index_i64(start, stop, step, idx as i128)
                    else {
                        return sequence_iterator_finish(py, ptr);
                    };
                    // Owned: a value outside the inline window is a heap int,
                    // which `from_int` would truncate.
                    let value = int_bits_from_i64(py, value);
                    iter_set_index(ptr, idx.checked_add(1).unwrap_or(ITER_EXHAUSTED));
                    return Ok(SpecialIterationStep::Item(value));
                }
                let Some((start, stop, step)) = range_components_bigint(target_ptr) else {
                    return invalid_iterator_state(py);
                };
                if step.is_zero() {
                    return sequence_iterator_finish(py, ptr);
                }
                let idx_big = BigInt::from(idx as u64);
                if idx_big >= range_len_bigint(&start, &stop, &step) {
                    return sequence_iterator_finish(py, ptr);
                }
                let value = int_bits_from_bigint(py, start + step * idx_big);
                if obj_from_bits(value).is_none() {
                    return Err(());
                }
                iter_set_index(ptr, idx.checked_add(1).unwrap_or(ITER_EXHAUSTED));
                Ok(SpecialIterationStep::Item(value))
            }
            // Raw scalar storage: box on read, no reference to transfer.
            TYPE_ID_LIST_INT => {
                let elems = crate::object::layout::list_int_vec_ref(target_ptr);
                if idx == ITER_EXHAUSTED || idx >= elems.len() {
                    return sequence_iterator_finish(py, ptr);
                }
                let value = MoltObject::from_int(elems[idx]).bits();
                iter_set_index(ptr, idx + 1);
                Ok(SpecialIterationStep::Item(value))
            }
            TYPE_ID_LIST_BOOL => {
                let elems = crate::object::layout::list_bool_vec_ref(target_ptr);
                if idx == ITER_EXHAUSTED || idx >= elems.len() {
                    return sequence_iterator_finish(py, ptr);
                }
                let value = MoltObject::from_bool(elems[idx] != 0).bits();
                iter_set_index(ptr, idx + 1);
                Ok(SpecialIterationStep::Item(value))
            }
            TYPE_ID_STRING => {
                let bytes =
                    std::slice::from_raw_parts(string_bytes(target_ptr), string_len(target_ptr));
                if idx >= bytes.len() {
                    return sequence_iterator_finish(py, ptr);
                }
                let (next_idx, code) = molt_obj_model::text_storage::step(bytes, idx, false)
                    .expect("nonempty Python string suffix");
                // CPython unicodeiter_next consumes the code point before
                // allocating its one-character result, even on failure.
                iter_set_index(ptr, next_idx);
                let out_ptr = super::builders::alloc_character(py, code);
                if out_ptr.is_null() {
                    return Err(());
                }
                Ok(SpecialIterationStep::Item(
                    MoltObject::from_ptr(out_ptr).bits(),
                ))
            }
            TYPE_ID_BYTES | TYPE_ID_BYTEARRAY => {
                let bytes =
                    std::slice::from_raw_parts(bytes_data(target_ptr), bytes_len(target_ptr));
                if idx >= bytes.len() {
                    return sequence_iterator_finish(py, ptr);
                }
                let value = MoltObject::from_int(bytes[idx] as i64).bits();
                iter_set_index(ptr, idx + 1);
                Ok(SpecialIterationStep::Item(value))
            }
            TYPE_ID_MEMORYVIEW => {
                // Shape is immutable. Exhaustion precedes released/unsupported
                // element checks, matching memoryiter_next even after callbacks.
                let len = memoryview_shape(target_ptr)
                    .unwrap_or(&[])
                    .first()
                    .copied()
                    .unwrap_or(0);
                if idx >= len as usize {
                    return sequence_iterator_finish(py, ptr);
                }
                if memoryview_released(target_ptr) {
                    raise_released_memoryview::<()>(py);
                    return Err(());
                }
                iter_set_index(ptr, idx + 1);
                let value = crate::object::ops::molt_getitem_builtin_attached_body(
                    py,
                    target_bits,
                    MoltObject::from_int(idx as i64).bits(),
                );
                if exception_pending(py) {
                    dec_ref_bits(py, value);
                    return Err(());
                }
                Ok(SpecialIterationStep::Item(value))
            }
            TYPE_ID_WEAK_CONTAINER_STATE => {
                match weak_container_iter_advance(py, ptr, target_ptr) {
                    Ok(Some(value)) => Ok(SpecialIterationStep::Item(value)),
                    Ok(None) => sequence_iterator_finish(py, ptr),
                    Err(()) => Err(()),
                }
            }
            TYPE_ID_FOREIGN if crate::object::list_storage::native_list(target_bits).is_some() => {
                let Some(list) =
                    crate::object::list_storage::ListStorage::from_bits(py, target_bits)
                else {
                    return invalid_iterator_state(py);
                };
                let Some(len) = list.len() else {
                    return invalid_iterator_state(py);
                };
                if idx >= len {
                    return sequence_iterator_finish(py, ptr);
                }
                let Some(item) = list.item(idx) else {
                    return invalid_iterator_state(py);
                };
                iter_set_index(ptr, idx + 1);
                Ok(SpecialIterationStep::Item(item.into_bits()))
            }
            TYPE_ID_FOREIGN
                if crate::object::tuple_storage::native_tuple(target_bits).is_some() =>
            {
                let Some(tuple) =
                    crate::object::tuple_storage::TupleStorage::from_bits(py, target_bits)
                else {
                    return invalid_iterator_state(py);
                };
                let Some(len) = tuple.len() else {
                    return invalid_iterator_state(py);
                };
                if idx >= len {
                    return sequence_iterator_finish(py, ptr);
                }
                let Some(value) = tuple.item(idx) else {
                    return invalid_iterator_state(py);
                };
                iter_set_index(ptr, idx + 1);
                Ok(SpecialIterationStep::Item(value))
            }
            // Dict views iterate through hash iterators; a sequence iterator
            // over one has nothing to yield.
            TYPE_ID_DICT_KEYS_VIEW | TYPE_ID_DICT_VALUES_VIEW | TYPE_ID_DICT_ITEMS_VIEW => {
                sequence_iterator_finish(py, ptr)
            }
            // The old sequence protocol: __getitem__ until IndexError.
            _ => {
                let index_bits = MoltObject::from_int(idx as i64).bits();
                match crate::object::iterable::special_iteration_step(
                    py,
                    target_bits,
                    SpecialIterationKind::SequenceItem(index_bits),
                    IterationExhaustion::Normalize,
                ) {
                    Ok(SpecialIterationStep::Item(value)) => {
                        iter_set_index(ptr, idx + 1);
                        Ok(SpecialIterationStep::Item(value))
                    }
                    Ok(SpecialIterationStep::Exhausted(payload)) => {
                        iter_finish(py, ptr);
                        Ok(SpecialIterationStep::Exhausted(payload))
                    }
                    Ok(SpecialIterationStep::Missing) => {
                        let message = format!(
                            "'{}' object is not subscriptable",
                            object_type_name(py, TypeNameForm::TpName200, target_bits)
                        );
                        raise_exception::<()>(py, BuiltinExc::TypeError, &message);
                        Err(())
                    }
                    Err(()) => Err(()),
                }
            }
        }
    }
}

/// The pair cache an iterator kind owns for the `(value, done)` projection.
unsafe fn pair_cache_slot(py: &PyToken<'_>, ptr: *mut u8) -> Option<*mut *mut u8> {
    unsafe {
        match object_type_id(ptr) {
            // A forward dict items iterator's slot caches its item tuple, which
            // the `(value, done)` wrapper holds; one slot cannot cache both.
            TYPE_ID_ITER
                if hash_iterator_kind(py, ptr)
                    == Some(HashIteratorKind::Forward(DictionaryViewKind::Items)) =>
            {
                None
            }
            TYPE_ID_ITER => Some(iter_pair_slot(ptr)),
            TYPE_ID_ENUMERATE => Some(&raw mut (*ptr.cast::<EnumeratePayload>()).pair),
            TYPE_ID_CALL_ITER => Some(&raw mut (*ptr.cast::<CallIterPayload>()).pair),
            TYPE_ID_MAP => Some(&raw mut (*ptr.cast::<MapPayload<MoltVec<u64>>>()).pair),
            _ => None,
        }
    }
}

/// Project one iteration step onto the `(value, done)` pair ABI. A kind that
/// owns a pair cache reuses it while the previous pair is unshared.
unsafe fn pair_from_step(py: &PyToken<'_>, iter_bits: u64, step: IterationResult) -> u64 {
    unsafe {
        let cache = maybe_ptr_from_bits(iter_bits).and_then(|ptr| pair_cache_slot(py, ptr));
        match step {
            Ok(SpecialIterationStep::Item(value)) => {
                let done = MoltObject::from_bool(false).bits();
                if let Some(slot) = cache {
                    return cached_pair_return(py, slot, value, done, true, false);
                }
                let tuple = alloc_tuple(py, &[value, done]);
                dec_ref_bits(py, value);
                if tuple.is_null() {
                    MoltObject::none().bits()
                } else {
                    MoltObject::from_ptr(tuple).bits()
                }
            }
            Ok(SpecialIterationStep::Exhausted(payload)) => {
                if let Some(slot) = cache {
                    cached_pair_clear(py, slot);
                }
                let result = generator_done_tuple(py, payload);
                dec_ref_bits(py, payload);
                result
            }
            Ok(SpecialIterationStep::Missing) => {
                let msg = format!(
                    "'{}' object is not an iterator",
                    object_type_name(py, TypeNameForm::TpName200, iter_bits)
                );
                raise_exception::<_>(py, BuiltinExc::TypeError, &msg)
            }
            Err(()) => {
                if let Some(slot) = cache {
                    cached_pair_clear(py, slot);
                }
                MoltObject::none().bits()
            }
        }
    }
}

/// The `(value, done)` pair ABI: every kind, generators included, projects
/// the one iteration step.
pub(crate) fn molt_iter_next_attached_body(_py: &crate::PyToken<'_>, iter_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            pair_from_step(
                _py,
                iter_bits,
                iteration_step(_py, iter_bits, IterationExhaustion::Normalize),
            )
        }
    })
}

/// The one iterator advance: the native step when the receiver has one, else
/// the Python `__next__` protocol. Items and exhaustion payloads transfer
/// ownership; `Missing` means the receiver is not an iterator.
pub(crate) fn iteration_step(
    py: &PyToken<'_>,
    iter_bits: u64,
    exhaustion: IterationExhaustion,
) -> IterationResult {
    advance(py, iter_bits, exhaustion)
}

/// The body of `iteration_step`, inlined into the compiled loop's entry so
/// its native dispatch runs without a call or a returned-enum round trip.
#[inline(always)]
fn advance(py: &PyToken<'_>, iter_bits: u64, exhaustion: IterationExhaustion) -> IterationResult {
    native_step(py, iter_bits, exhaustion).unwrap_or_else(|| {
        crate::object::iterable::special_iteration_step(
            py,
            iter_bits,
            SpecialIterationKind::Next,
            exhaustion,
        )
    })
}

/// Advance an iterator without allocating a `(value, done)` tuple.
///
/// Returns `false`-bits and writes the next owned value to `*value_out` when
/// one is available, `true`-bits when the iterator is exhausted, and `None`
/// bits when an exception is pending; the last two write `None`. The entry
/// writes `*value_out` as its last action, after any Python code the step
/// ran, so a caller may pass scratch storage that nested compiled code reuses
/// (the WASM call spill region).
///
/// # Safety
///
/// `value_out_bits` must encode writable storage for one `u64`.
pub(crate) unsafe fn molt_iter_next_unboxed_attached_body(
    _py: &crate::PyToken<'_>,
    iter_bits: u64,
    value_out_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(value_out) = crate::provenance::abi::mut_ptr::<u64>(value_out_bits) else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "iterator output address exceeds the active address space",
            );
        };
        if value_out.is_null() {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "iterator output pointer is null",
            );
        }
        let (done, value) = iter_next_unboxed_step(_py, iter_bits);
        // SAFETY: the caller supplies writable storage for one word.
        unsafe {
            *value_out = value;
        }
        done
    })
}

/// One `molt_iter_next_unboxed` step: `(done, value)`, where `value` is the
/// next owned value when `done` is `false`-bits and `None` otherwise.
#[inline(always)]
fn iter_next_unboxed_step(py: &PyToken<'_>, iter_bits: u64) -> (u64, u64) {
    let no_value = MoltObject::none().bits();
    match advance(py, iter_bits, IterationExhaustion::Normalize) {
        Ok(SpecialIterationStep::Item(value)) => (MoltObject::from_bool(false).bits(), value),
        Ok(SpecialIterationStep::Exhausted(payload)) => {
            dec_ref_bits(py, payload);
            (MoltObject::from_bool(true).bits(), no_value)
        }
        Ok(SpecialIterationStep::Missing) => (
            raise_exception::<_>(py, BuiltinExc::TypeError, "object is not an iterator"),
            no_value,
        ),
        Err(()) => (no_value, no_value),
    }
}

/// One iterator step and a two-target unpack of its item, for a loop whose
/// item no Python code can observe (TIR pass `pair_unpack`).
///
/// Returns `false`-bits and writes two owned values to `out[0]` and `out[1]`
/// when the step yields, `true`-bits when the iterator is exhausted, and `None`
/// bits when an exception is pending; the last two write `None` to both words.
/// The entry writes the words as its last action, after any Python code ran, as
/// `molt_iter_next_unboxed` does.
///
/// # Safety
///
/// `out_bits` must encode writable storage for two `u64` words.
pub(crate) unsafe fn molt_iter_next_unpack2_attached_body(
    _py: &crate::PyToken<'_>,
    iter_bits: u64,
    out_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(out) = crate::provenance::abi::mut_ptr::<u64>(out_bits)
            .filter(|out| !out.is_null())
            .and_then(|out| unsafe { crate::provenance::abi::slice_mut(out, 2) })
        else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "iterator pair output pointer is invalid",
            );
        };
        let none = MoltObject::none().bits();
        let (done, first, second) = match iter_next_pair(_py, iter_bits) {
            Ok(Some((first, second))) => (MoltObject::from_bool(false).bits(), first, second),
            Ok(None) => (MoltObject::from_bool(true).bits(), none, none),
            Err(()) => (none, none, none),
        };
        out[0] = first;
        out[1] = second;
        done
    })
}

/// One `molt_iter_next_unpack2` step: `Ok(Some(pair))` owns both values,
/// `Ok(None)` is exhaustion, `Err` leaves an exception pending.
///
/// Kinds whose step already holds the two parts hand them over without a tuple:
/// a dict items iterator's row, an enumerate counter and item, a two-input
/// zip's items. Every other item is one ordinary step, then `UNPACK_SEQUENCE`:
/// the step's `StopIteration` is exhaustion, the unpack's errors never are.
fn iter_next_pair(py: &PyToken<'_>, iter_bits: u64) -> Result<Option<(u64, u64)>, ()> {
    if let Some(ptr) = maybe_ptr_from_bits(iter_bits) {
        unsafe {
            let type_id = object_type_id(ptr);
            if matches!(type_id, TYPE_ID_ITER | TYPE_ID_REVERSED)
                && let Some(kind) = hash_iterator_kind(py, ptr)
                && kind.projection() == DictionaryViewKind::Items
            {
                return match hash_iterator_step(py, ptr, kind)? {
                    None if exception_pending(py) => Err(()),
                    None => Ok(None),
                    Some(mut row) => {
                        let pair = (std::mem::take(&mut row.key), std::mem::take(&mut row.value));
                        let cached = super::layout::iter_cached_tuple(ptr);
                        Ok(Some(retain_in_result_cache(py, cached, pair)))
                    }
                };
            }
            if type_id == TYPE_ID_ENUMERATE {
                return native_pair_step(py, || {
                    Ok(
                        match enumerate_advance(py, ptr, IterationExhaustion::Normalize)? {
                            Ok(pair) => {
                                Ok(retain_in_result_cache(py, *enumerate_pair_slot(ptr), pair))
                            }
                            Err(payload) => Err(payload),
                        },
                    )
                });
            }
            if type_id == TYPE_ID_ZIP {
                let iters_ptr = zip_iters_ptr(ptr);
                if !iters_ptr.is_null() && (&*iters_ptr).len() == 2 {
                    return native_pair_step(py, || zip_pair_advance(py, ptr, iters_ptr));
                }
            }
        }
    }
    match advance(py, iter_bits, IterationExhaustion::Normalize) {
        Ok(SpecialIterationStep::Item(item)) => {
            let mut out = [MoltObject::none().bits(); 2];
            let unpacked = unsafe { super::ops::unpack_sequence_into(py, item, &mut out) };
            if unpacked {
                dec_ref_bits(py, item);
                Ok(Some((out[0], out[1])))
            } else {
                molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, item));
                Err(())
            }
        }
        Ok(SpecialIterationStep::Exhausted(payload)) => {
            dec_ref_bits(py, payload);
            Ok(None)
        }
        Ok(SpecialIterationStep::Missing) => {
            raise_exception::<u64>(py, BuiltinExc::TypeError, "object is not an iterator");
            Err(())
        }
        Err(()) => Err(()),
    }
}

/// A native pair step under `native_step`'s exception-stack transaction: a
/// pending `StopIteration` is exhaustion, any other pending exception is the
/// error.
fn native_pair_step(
    py: &PyToken<'_>,
    step: impl FnOnce() -> Result<Result<(u64, u64), u64>, ()>,
) -> Result<Option<(u64, u64)>, ()> {
    let frame = crate::builtins::exceptions::ExceptionStackScope::push(py);
    let result = step();
    if exception_pending(py) {
        molt_cpython_abi::api::errors::with_preserved_error(|| match result {
            Ok(Ok((first, second))) => {
                dec_ref_bits(py, first);
                dec_ref_bits(py, second);
            }
            Ok(Err(payload)) => dec_ref_bits(py, payload),
            Err(()) => {}
        });
        return match crate::object::iterable::finish_iteration_error(
            py,
            SpecialIterationKind::Next,
            IterationExhaustion::Normalize,
            frame,
        ) {
            Ok(SpecialIterationStep::Item(value) | SpecialIterationStep::Exhausted(value)) => {
                dec_ref_bits(py, value);
                Ok(None)
            }
            Ok(SpecialIterationStep::Missing) => Ok(None),
            Err(()) => Err(()),
        };
    }
    drop(frame);
    match result {
        Ok(Ok(pair)) => Ok(Some(pair)),
        Ok(Err(payload)) => {
            dec_ref_bits(py, payload);
            Ok(None)
        }
        Err(()) => Err(()),
    }
}

/// Keep a fused step's two values in an iterator's rule F result cache until
/// its next step, as the tuple step does (`dictiter_iternextitem`,
/// `enum_next`): an exclusive cache takes a reference to each and retires its
/// previous items. A cache another owner holds keeps its items: CPython then
/// fills a fresh tuple that it does not keep, and unpacking releases it.
unsafe fn retain_in_result_cache(
    py: &PyToken<'_>,
    cached: *mut u8,
    pair: (u64, u64),
) -> (u64, u64) {
    unsafe {
        if let Some([old_first, old_second]) =
            crate::object::seq_access::refill_result_cache(py, cached, 2, 0, [pair.0, pair.1])
        {
            dec_ref_bits(py, old_first);
            dec_ref_bits(py, old_second);
        }
        pair
    }
}

/// A two-input zip step without a new result tuple.
unsafe fn zip_pair_advance(
    py: &PyToken<'_>,
    ptr: *mut u8,
    iters_ptr: *mut crate::object::molt_vec::MoltVec<u64>,
) -> Result<Result<(u64, u64), u64>, ()> {
    unsafe {
        let strict = zip_strict_bits(ptr) == MoltObject::from_bool(true).bits();
        let mut items = [MoltObject::none().bits(); 2];
        let policy = step_policy(strict, IterationExhaustion::Normalize);
        // As CPython's zip_next, an exclusive result tuple keeps each item until
        // the next step, including the items a stopped step already took.
        let cached = obj_from_bits(super::layout::zip_result_bits(ptr))
            .as_ptr()
            .unwrap_or(std::ptr::null_mut());
        let stepped = step_inputs(py, &*iters_ptr, policy, |index, value| {
            items[index] = value;
            if !cached.is_null()
                && let Some([old]) =
                    crate::object::seq_access::refill_result_cache(py, cached, 2, index, [value])
            {
                dec_ref_bits(py, old);
            }
        });
        match stepped {
            Ok(()) => Ok(Ok((items[0], items[1]))),
            Err(stop) => {
                molt_cpython_abi::api::errors::with_preserved_error(|| {
                    for item in items {
                        dec_ref_bits(py, item);
                    }
                });
                // A stopped zip step is exhaustion or an error, never an item.
                match step_stopped(py, "zip", iters_ptr, strict, stop)? {
                    SpecialIterationStep::Exhausted(payload) => Ok(Err(payload)),
                    SpecialIterationStep::Item(value) => {
                        dec_ref_bits(py, value);
                        invalid_iterator_state(py).map(|_| Err(MoltObject::none().bits()))
                    }
                    SpecialIterationStep::Missing => {
                        invalid_iterator_state(py).map(|_| Err(MoltObject::none().bits()))
                    }
                }
            }
        }
    }
}

pub(crate) fn molt_anext_attached_body(_py: &crate::PyToken<'_>, obj_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            let Some(method) = (match crate::builtins::attr::lookup_async_special_method(
                _py,
                obj_bits,
                crate::NameId::DunderAnext,
            )
            .into_result()
            {
                Ok(value) => value,
                Err(()) => return MoltObject::none().bits(),
            }) else {
                let msg = format!(
                    "'{}' object is not an async iterator",
                    object_type_name(_py, TypeNameForm::TpName200, obj_bits)
                );
                return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
            };
            let result = call_callable0(_py, method);
            dec_ref_bits(_py, method);
            result
        }
    })
}

#[cfg(test)]
#[path = "ops_iter_generic_tests.rs"]
mod generic_tests;

#[cfg(test)]
#[path = "ops_iter_string_tests.rs"]
mod string_tests;

include!("../attached_exports_generated/object/ops_iter.rs");

#[cfg(test)]
mod tests {
    use super::{
        cached_pair_return, molt_iter_attached_body, molt_iter_next_unboxed_attached_body,
    };
    use crate::object::HEADER_FLAG_CONTAINS_REFS;
    use crate::{
        MoltObject, alloc_dict_with_pairs, alloc_string, dec_ref_bits, header_from_obj_ptr,
        molt_dict_items_attached_body, molt_reversed_builtin_attached_body,
        molt_unpack_sequence_attached_body,
    };

    unsafe fn refcount(bits: u64) -> u32 {
        let ptr = MoltObject::from_bits(bits).as_ptr().expect("heap object");
        unsafe { (*header_from_obj_ptr(ptr)).ref_count_snapshot() }
    }

    unsafe fn iterator_test_instance(py: &crate::PyToken<'_>, class: u64) -> u64 {
        let class_ptr = MoltObject::from_bits(class)
            .as_ptr()
            .expect("fixture class");
        // Iterator ownership tests need a published instance of the actual
        // class layout, not a raw zero-byte allocation with a class annotation.
        let bits = unsafe { crate::alloc_instance_for_class(py, class_ptr) };
        assert!(
            !crate::exception_pending(py),
            "fixture instance construction failed"
        );
        let ptr = MoltObject::from_bits(bits)
            .as_ptr()
            .expect("fixture instance");
        assert!(unsafe { (*header_from_obj_ptr(ptr)).gc_is_published() });
        bits
    }

    unsafe fn hash_test_next(iter: u64) -> (bool, u64) {
        let mut value = MoltObject::none().bits();
        let done = unsafe {
            {
                crate::with_gil_entry_nopanic!(__host_py, {
                    crate::molt_iter_next_unboxed_attached_body(
                        __host_py,
                        iter,
                        (&raw mut value) as usize as u64,
                    )
                })
            }
        };
        (MoltObject::from_bits(done).as_bool() == Some(true), value)
    }

    #[test]
    fn sparse_dictionary_iterators_skip_holes_and_keep_their_type_after_release() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let int = |value| MoltObject::from_int(value).bits();
                let dict = alloc_dict_with_pairs(
                    py,
                    &[
                        int(0),
                        int(10),
                        int(1),
                        int(11),
                        int(2),
                        int(12),
                        int(3),
                        int(13),
                    ],
                );
                assert!(crate::object::ops::dict_del_in_place(py, dict, int(1)).unwrap());
                assert!(crate::object::ops::dict_del_in_place(py, dict, int(3)).unwrap());
                let bits = MoltObject::from_ptr(dict).bits();
                // Literal CPython insertion-order oracle. Values remain current
                // until selected; deletion never makes a hole into a live item.
                for reverse in [false, true] {
                    let iter = if reverse {
                        super::reversed_impl(py, bits, true)
                    } else {
                        molt_iter_attached_body(py, bits)
                    };
                    let original_type = crate::type_of_bits(py, iter);
                    assert_eq!(
                        super::hash_iterator_length_hint(py.attached_context(), iter),
                        int(2)
                    );
                    for expected in if reverse { [2, 0] } else { [0, 2] } {
                        let (done, value) = hash_test_next(iter);
                        assert!(!done);
                        assert_eq!(value, int(expected));
                        dec_ref_bits(py, value);
                    }
                    assert_eq!(
                        super::hash_iterator_length_hint(py.attached_context(), iter),
                        int(0)
                    );
                    assert!(hash_test_next(iter).0);
                    assert_eq!(crate::type_of_bits(py, iter), original_type);
                    assert!(
                        MoltObject::from_bits(crate::object::layout::iter_target_bits(
                            MoltObject::from_bits(iter).as_ptr().unwrap()
                        ))
                        .is_none()
                    );
                    assert!(hash_test_next(iter).0);
                    dec_ref_bits(py, iter);
                }
                dec_ref_bits(py, bits);
                assert!(!crate::exception_pending(py));
            }
        });
    }

    #[test]
    fn dictionary_iterator_size_failure_is_sticky_and_keys_failure_is_terminal() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let int = |value| MoltObject::from_int(value).bits();
                for size_change in [false, true] {
                    let dict = alloc_dict_with_pairs(
                        py,
                        &[int(0), int(10), int(1), int(11), int(2), int(12)],
                    );
                    let bits = MoltObject::from_ptr(dict).bits();
                    let iter = molt_iter_attached_body(py, bits);
                    assert_eq!(hash_test_next(iter), (false, int(0)));
                    assert!(crate::object::ops::dict_del_in_place(py, dict, int(0)).unwrap());
                    if size_change {
                        hash_test_next(iter);
                        assert!(crate::exception_pending(py));
                        crate::molt_exception_clear_attached_body(py);
                        assert!(crate::object::ops::dict_set_in_place(
                            py,
                            dict,
                            int(3),
                            int(13)
                        ));
                        hash_test_next(iter);
                        assert!(
                            crate::exception_pending(py),
                            "restoring the size does not clear the sticky error"
                        );
                        crate::molt_exception_clear_attached_body(py);
                        assert_eq!(
                            super::hash_iterator_length_hint(py.attached_context(), iter),
                            int(0)
                        );
                    } else {
                        assert!(crate::object::ops::dict_set_in_place(
                            py,
                            dict,
                            int(3),
                            int(13)
                        ));
                        assert_eq!(hash_test_next(iter), (false, int(1)));
                        assert_eq!(hash_test_next(iter), (false, int(2)));
                        hash_test_next(iter);
                        assert!(
                            crate::exception_pending(py),
                            "new key after the original remaining count raises"
                        );
                        crate::molt_exception_clear_attached_body(py);
                        assert!(
                            hash_test_next(iter).0,
                            "keys-changed failure permanently releases the target"
                        );
                        assert!(!crate::exception_pending(py));
                    }
                    dec_ref_bits(py, iter);
                    dec_ref_bits(py, bits);
                }
            }
        });
    }

    #[test]
    fn map_and_zip_construction_denial_releases_references_and_backing() {
        use crate::object::backing::{tracked_vec_box_from_raw, tracked_vec_box_with_capacity};
        use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};

        let _guard = crate::test_support::RuntimeTestTransaction::new();
        assert!(crate::cpython_abi_hooks::register_cpython_hooks());
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let tuple =
                    MoltObject::from_ptr(crate::alloc_tuple(py, &[MoltObject::from_int(1).bits()]))
                        .bits();
                let first = molt_iter_attached_body(py, tuple);
                let second = molt_iter_attached_body(py, tuple);
                let refs = [refcount(first), refcount(second)];
                let none = MoltObject::none().bits();
                for map in [true, false] {
                    // These already-created iterators return themselves from
                    // __iter__, so the denied allocations are constructor work.
                    // Deny each constructor allocation in turn: backing, zip
                    // result cache, aggregate object. A failed constructor must
                    // return all references and its entire admitted budget.
                    for allowed in 0..if map { 2 } else { 3 } {
                        let reset = crate::test_support::restore_unlimited_tracker_on_drop();
                        set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                            max_allocations: Some(allowed),
                            ..Default::default()
                        })));
                        let result = if map {
                            super::map_new_impl(py, none, &[first, second], false)
                        } else {
                            super::zip_new_impl(py, &[first, second], false)
                        };
                        assert_eq!(result, none);
                        crate::test_support::assert_and_clear_emergency_memory_error(py);
                        assert_eq!([refcount(first), refcount(second)], refs);
                        let mut probes = Vec::new();
                        for _ in 0..allowed {
                            probes.push(
                                tracked_vec_box_with_capacity::<u64>(0)
                                    .expect("returned allocation budget"),
                            );
                        }
                        assert!(tracked_vec_box_with_capacity::<u64>(0).is_none());
                        for probe in probes {
                            drop(tracked_vec_box_from_raw(probe));
                        }
                        drop(reset);
                    }
                    let result = if map {
                        super::map_new_impl(py, none, &[first, second], false)
                    } else {
                        super::zip_new_impl(py, &[first, second], false)
                    };
                    assert!(!crate::exception_pending(py));
                    assert!(MoltObject::from_bits(result).as_ptr().is_some());
                    assert_eq!(
                        [refcount(first), refcount(second)],
                        [refs[0] + 1, refs[1] + 1]
                    );
                    dec_ref_bits(py, result);
                    assert_eq!([refcount(first), refcount(second)], refs);
                }
                for bits in [first, second, tuple] {
                    dec_ref_bits(py, bits);
                }
            }
        });
    }

    #[test]
    fn dictionary_items_allocation_failure_consumes_the_selected_row() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for reverse in [false, true] {
                unsafe {
                    let int = |value| MoltObject::from_int(value).bits();
                    let dict = alloc_dict_with_pairs(
                        py,
                        &[int(0), int(10), int(1), int(11), int(2), int(12)],
                    );
                    let bits = MoltObject::from_ptr(dict).bits();
                    let view = molt_dict_items_attached_body(py, bits);
                    let iter = if reverse {
                        molt_reversed_builtin_attached_body(py, view)
                    } else {
                        molt_iter_attached_body(py, view)
                    };
                    // Keep the first row alive so the next step must allocate.
                    let (done, held) = hash_test_next(iter);
                    assert!(!done);
                    crate::resource::set_tracker(Box::new(crate::resource::LimitedTracker::new(
                        &crate::resource::ResourceLimits {
                            max_memory: Some(0),
                            ..Default::default()
                        },
                    )));
                    let (_, failed) = hash_test_next(iter);
                    crate::resource::set_tracker(Box::new(crate::resource::UnlimitedTracker));
                    assert!(crate::exception_pending(py));
                    let error = crate::molt_exception_last_pending_attached_body(py);
                    assert!(crate::builtins::exceptions::exception_matches_kind(
                        py,
                        error,
                        crate::BuiltinExc::MemoryError,
                    ));
                    crate::molt_exception_clear_attached_body(py);
                    dec_ref_bits(py, error);
                    dec_ref_bits(py, failed);
                    dec_ref_bits(py, held);
                    assert_eq!(
                        super::hash_iterator_length_hint(py.attached_context(), iter),
                        int(1)
                    );
                    let (done, pair) = hash_test_next(iter);
                    assert!(!done);
                    let tuple = MoltObject::from_bits(pair).as_ptr().unwrap();
                    assert_eq!(
                        crate::object::seq_access::with_immutable_tuple_slice(tuple, |items| items
                            .to_vec()),
                        Some(if reverse {
                            vec![int(0), int(10)]
                        } else {
                            vec![int(2), int(12)]
                        })
                    );
                    dec_ref_bits(py, pair);
                    assert!(hash_test_next(iter).0);
                    for value in [iter, view, bits] {
                        dec_ref_bits(py, value);
                    }
                    assert!(!crate::exception_pending(py));
                }
            }
        });
    }

    #[test]
    fn supported_cpython_reverse_and_set_remaining_counts_use_the_public_method() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let int = |value| MoltObject::from_int(value).bits();
                let dict = alloc_dict_with_pairs(py, &[]);
                for key in 0..5 {
                    assert!(crate::object::ops::dict_set_in_place(
                        py,
                        dict,
                        int(key),
                        int(key)
                    ));
                }
                for key in 0..4 {
                    assert!(crate::object::ops::dict_del_in_place(py, dict, int(key)).unwrap());
                }
                let bits = MoltObject::from_ptr(dict).bits();
                let reverse = super::reversed_impl(py, bits, true);
                assert_eq!(hash_test_next(reverse), (false, int(4)));
                assert!(crate::object::ops::dict_del_in_place(py, dict, int(4)).unwrap());
                assert!(crate::object::ops::dict_set_in_place(
                    py,
                    dict,
                    int(1),
                    int(1)
                ));
                let name = MoltObject::from_ptr(alloc_string(py, b"__length_hint__")).bits();
                if crate::object::ops_sys::runtime_target_at_least(py, 3, 15) {
                    assert_eq!(hash_test_next(reverse), (true, MoltObject::none().bits()));
                    assert!(!crate::exception_pending(py));
                    let method = crate::molt_get_attr_name_attached_body(py, reverse, name);
                    let hint = crate::call_callable0(py, method);
                    assert_eq!(hint, int(0));
                    assert_eq!(
                        crate::molt_operator_length_hint_attached_body(py, reverse, int(9)),
                        int(0)
                    );
                    dec_ref_bits(py, hint);
                    dec_ref_bits(py, method);
                } else {
                    // CPython 3.12.13/3.13.11/3.14.3 allow the additional reverse
                    // row and project the negative hint through PyLong_FromSize_t.
                    assert_eq!(hash_test_next(reverse), (false, int(1)));
                    let method = crate::molt_get_attr_name_attached_body(py, reverse, name);
                    let hint = crate::call_callable0(py, method);
                    assert_eq!(
                        crate::builtins::numbers::index_bigint_integral_bits(hint),
                        Some(num_bigint::BigInt::from(usize::MAX))
                    );
                    crate::molt_operator_length_hint_attached_body(py, reverse, int(0));
                    let error =
                        crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                    assert!(crate::builtins::exceptions::exception_matches_kind(
                        py,
                        error,
                        crate::BuiltinExc::OverflowError
                    ));
                    crate::molt_exception_clear_attached_body(py);
                    dec_ref_bits(py, error);
                    for value in [hint, method] {
                        dec_ref_bits(py, value);
                    }
                }
                dec_ref_bits(py, reverse);
                dec_ref_bits(py, bits);
                let set = crate::molt_set_new_attached_body(py, 0);
                crate::molt_set_add_attached_body(py, set, int(0));
                let iter = molt_iter_attached_body(py, set);
                assert_eq!(hash_test_next(iter), (false, int(0)));
                crate::molt_set_discard_attached_body(py, set, int(0));
                crate::molt_set_add_attached_body(py, set, int(1));
                assert_eq!(hash_test_next(iter), (false, int(1)));
                let method = crate::molt_get_attr_name_attached_body(py, iter, name);
                let hint = crate::call_callable0(py, method);
                assert_eq!(hint, int(-1), "set length hint uses signed Py_ssize_t");
                crate::molt_operator_length_hint_attached_body(py, iter, int(0));
                let error =
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py,
                    error,
                    crate::BuiltinExc::ValueError
                ));
                crate::molt_exception_clear_attached_body(py);
                dec_ref_bits(py, error);
                for value in [hint, method, iter, set, name] {
                    dec_ref_bits(py, value);
                }
                assert!(!crate::exception_pending(py));
            }
        });
    }

    #[test]
    fn sets_are_not_reversible() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let set = crate::molt_set_new_attached_body(py, 0);
                super::reversed_impl(py, set, true);
                assert!(crate::exception_pending(py));
                crate::molt_exception_clear_attached_body(py);
                dec_ref_bits(py, set);
            }
        });
    }

    static REENTRANT_WEAK_ITER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static REENTRANT_WEAK_STATE: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    static REENTRANT_WEAK_RESULT: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    extern "C" fn reenter_weak_iterator_on_value_drop(__context: u64, _self: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let _py = __py;
            use std::sync::atomic::Ordering::SeqCst;
            let iter = REENTRANT_WEAK_ITER.load(SeqCst);
            let state = REENTRANT_WEAK_STATE.load(SeqCst);
            let mut item = MoltObject::none().bits();
            let done = unsafe {
                molt_iter_next_unboxed_attached_body(_py, iter, (&raw mut item) as usize as u64)
            };
            dec_ref_bits(_py, item);
            let completed = MoltObject::from_bits(done).as_bool() == Some(true)
                && !crate::exception_pending(_py);
            // The reentrant completion has released the iterator's state edge.
            // The outer terminal transition must still pin it while draining.
            let len =
                crate::object::weak_container::molt_weakcontainer_len_attached_body(_py, state);
            let live =
                MoltObject::from_bits(len).as_int() == Some(0) && !crate::exception_pending(_py);
            dec_ref_bits(_py, len);
            REENTRANT_WEAK_RESULT.store(u64::from(completed) | (u64::from(live) << 1), SeqCst);
            MoltObject::none().bits()
        }
    }

    #[test]
    fn weak_iterator_completion_is_published_before_reentrant_pending_release() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            use std::sync::atomic::Ordering::SeqCst;
            unsafe {
                let key_name = MoltObject::from_ptr(alloc_string(_py, b"WeakIterKey")).bits();
                let value_name =
                    MoltObject::from_ptr(alloc_string(_py, b"WeakIterFinalizer")).bits();
                let key_class = crate::molt_class_new_attached_body(_py, key_name);
                let value_class = crate::molt_class_new_attached_body(_py, value_name);
                let finalizer_ptr = crate::builtins::functions::alloc_runtime_function_obj(
                    _py,
                    test_fn_ref!(reenter_weak_iterator_on_value_drop),
                    1,
                );
                assert!(!finalizer_ptr.is_null());
                let finalizer = MoltObject::from_ptr(finalizer_ptr).bits();
                let del_name = MoltObject::from_ptr(alloc_string(_py, b"__del__")).bits();
                crate::molt_set_attr_name_attached_body(_py, value_class, del_name, finalizer);
                let key = iterator_test_instance(_py, key_class);
                let value = iterator_test_instance(_py, value_class);
                let reference_class = crate::builtin_classes(_py).reference_type;
                let reference = crate::alloc_instance_for_class(
                    _py,
                    MoltObject::from_bits(reference_class).as_ptr().unwrap(),
                );
                assert_eq!(
                    crate::molt_weakref_register_attached_body(
                        _py,
                        reference,
                        key,
                        MoltObject::none().bits()
                    ),
                    MoltObject::from_bool(true).bits(),
                );
                let state = crate::object::weak_container::molt_weakcontainer_new_attached_body(
                    _py,
                    MoltObject::from_int(
                        crate::object::weak_container::WeakContainerKind::KeyDict as i64,
                    )
                    .bits(),
                );
                crate::object::weak_container::molt_weakcontainer_store_commit_attached_body(
                    _py,
                    state,
                    key,
                    value,
                    reference,
                    MoltObject::from_int(1).bits(),
                );
                let iter = crate::object::weak_container::molt_weakcontainer_iter_attached_body(
                    _py,
                    state,
                    MoltObject::from_int(molt_codegen_abi::WeakIteratorProjection::Keys as i64)
                        .bits(),
                );
                assert!(
                    !crate::exception_pending(_py),
                    "weak iterator fixture admission"
                );
                let mut item = MoltObject::none().bits();
                let first = molt_iter_next_unboxed_attached_body(
                    _py,
                    iter,
                    (&raw mut item) as usize as u64,
                );
                assert!(!crate::exception_pending(_py), "first weak iterator step");
                assert_eq!(MoltObject::from_bits(first).as_bool(), Some(false));
                dec_ref_bits(_py, item);
                // WeakKey callback removes this entry logically but defers its
                // owned value until the active iterator completes.
                crate::object::weak_container::molt_weakcontainer_dead_attached_body(
                    _py, state, reference,
                );
                dec_ref_bits(_py, value);
                assert!(!crate::exception_pending(_py));
                REENTRANT_WEAK_ITER.store(iter, SeqCst);
                REENTRANT_WEAK_STATE.store(state, SeqCst);
                REENTRANT_WEAK_RESULT.store(0, SeqCst);
                dec_ref_bits(_py, state);
                let done = molt_iter_next_unboxed_attached_body(
                    _py,
                    iter,
                    (&raw mut item) as usize as u64,
                );
                assert_eq!(MoltObject::from_bits(done).as_bool(), Some(true));
                assert_eq!(REENTRANT_WEAK_RESULT.load(SeqCst), 3);
                assert!(!crate::exception_pending(_py));
                REENTRANT_WEAK_ITER.store(0, SeqCst);
                REENTRANT_WEAK_STATE.store(0, SeqCst);
                for bits in [
                    iter,
                    reference,
                    key,
                    key_class,
                    value_class,
                    finalizer,
                    del_name,
                    key_name,
                    value_name,
                ] {
                    dec_ref_bits(_py, bits);
                }
            }
        });
    }

    #[test]
    fn exhaustion_retires_target_for_boxed_and_unboxed_iteration() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                for boxed in [false, true] {
                    for family in [
                        "list",
                        "list-int",
                        "list-bool",
                        "tuple",
                        "str",
                        "bytes",
                        "bytearray",
                        "range",
                        "range-finished",
                    ] {
                        let one = MoltObject::from_int(1).bits();
                        let target = match family {
                            "list" => MoltObject::from_ptr(crate::alloc_list(_py, &[one])).bits(),
                            "list-int" => MoltObject::from_ptr(
                                crate::object::builders::alloc_list_int_from_raw_slice(_py, &[1])
                                    .unwrap(),
                            )
                            .bits(),
                            "list-bool" => MoltObject::from_ptr(
                                crate::object::builders::alloc_list_bool_from_raw_slice(_py, &[1])
                                    .unwrap(),
                            )
                            .bits(),
                            "tuple" => MoltObject::from_ptr(crate::alloc_tuple(_py, &[one])).bits(),
                            "str" => MoltObject::from_ptr(crate::alloc_string(_py, b"a")).bits(),
                            "bytes" => MoltObject::from_ptr(crate::alloc_bytes(_py, b"a")).bits(),
                            "bytearray" => {
                                MoltObject::from_ptr(crate::alloc_bytearray(_py, b"a")).bits()
                            }
                            _ => super::molt_range_new_attached_body(
                                _py,
                                MoltObject::from_int(0).bits(),
                                one,
                                one,
                            ),
                        };
                        let before = refcount(target);
                        let immortal =
                            (*header_from_obj_ptr(MoltObject::from_bits(target).as_ptr().unwrap()))
                                .has_flag(crate::object::HEADER_FLAG_IMMORTAL);
                        let iter = molt_iter_attached_body(_py, target);
                        assert!(
                            !crate::exception_pending(_py),
                            "{family}: iterator admission"
                        );
                        assert_eq!(refcount(target), before + u32::from(!immortal), "{family}");
                        let iter_ptr = MoltObject::from_bits(iter).as_ptr().expect("iterator");
                        if family == "range-finished" {
                            super::iter_set_index(iter_ptr, super::ITER_EXHAUSTED);
                        }
                        for step in 0..3 {
                            let exhausted = step != 0 || family == "range-finished";
                            if boxed {
                                let pair = super::molt_iter_next_attached_body(_py, iter);
                                let pair_ptr = MoltObject::from_bits(pair).as_ptr().expect("pair");
                                let (_, done) =
                                    crate::object::seq_access::tuple_pair(pair_ptr).expect("pair");
                                assert_eq!(
                                    MoltObject::from_bits(done).as_bool(),
                                    Some(exhausted),
                                    "{family}"
                                );
                                dec_ref_bits(_py, pair);
                            } else {
                                let mut item = MoltObject::none().bits();
                                let done = molt_iter_next_unboxed_attached_body(
                                    _py,
                                    iter,
                                    (&raw mut item) as usize as u64,
                                );
                                assert_eq!(
                                    MoltObject::from_bits(done).as_bool(),
                                    Some(exhausted),
                                    "{family}"
                                );
                                if exhausted {
                                    assert!(MoltObject::from_bits(item).is_none());
                                }
                                dec_ref_bits(_py, item);
                            }
                            assert_eq!(
                                refcount(target),
                                before + u32::from(!immortal && !exhausted),
                                "{family}: exhaustion must release its target immediately"
                            );
                            // Even immortal targets must be retired; their
                            // saturated refcount cannot demonstrate this edge.
                            assert_eq!(
                                super::iter_target_bits(iter_ptr),
                                if exhausted {
                                    MoltObject::none().bits()
                                } else {
                                    target
                                },
                                "{family}: target ownership is published absent on exhaustion",
                            );
                            if exhausted {
                                assert_eq!(super::iter_index(iter_ptr), super::ITER_EXHAUSTED);
                                assert!((*super::iter_pair_slot(iter_ptr)).is_null());
                            }
                            assert!(
                                !crate::exception_pending(_py),
                                "{family}: iterator step {step}"
                            );
                            if step == 1 && family == "list" {
                                crate::molt_list_append_attached_body(
                                    _py,
                                    target,
                                    MoltObject::from_int(1).bits(),
                                );
                            }
                        }
                        dec_ref_bits(_py, iter);
                        dec_ref_bits(_py, target);
                    }
                }
            }
        });
    }

    #[test]
    fn dict_items_iterator_reuses_an_unshared_pair_and_spares_a_held_one() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let keys = [1, 2, 3].map(|i| MoltObject::from_int(i).bits());
                let dict = MoltObject::from_ptr(alloc_dict_with_pairs(
                    _py,
                    &[keys[0], keys[0], keys[1], keys[1], keys[2], keys[2]],
                ))
                .bits();
                let view = molt_dict_items_attached_body(_py, dict);
                let iter = molt_iter_attached_body(_py, view);
                dec_ref_bits(_py, view);
                let step = || {
                    let mut pair = MoltObject::none().bits();
                    let done = molt_iter_next_unboxed_attached_body(
                        _py,
                        iter,
                        (&raw mut pair) as usize as u64,
                    );
                    assert_eq!(MoltObject::from_bits(done).as_bool(), Some(false));
                    pair
                };
                let contents = |pair: u64| {
                    crate::object::seq_access::tuple_pair(
                        MoltObject::from_bits(pair).as_ptr().expect("pair"),
                    )
                    .expect("2-tuple")
                };
                let first = step();
                assert_eq!(contents(first), (keys[0], keys[0]));
                dec_ref_bits(_py, first);
                let second = step();
                assert_eq!(second, first, "the iterator alone held the pair: reuse it");
                assert_eq!(contents(second), (keys[1], keys[1]));
                let third = step();
                assert_ne!(third, second, "a held pair is never mutated");
                assert_eq!(contents(second), (keys[1], keys[1]));
                assert_eq!(contents(third), (keys[2], keys[2]));
                for bits in [second, third, iter, dict] {
                    dec_ref_bits(_py, bits);
                }
            }
        });
    }

    #[test]
    fn exhausted_dict_items_iterator_releases_view_and_keeps_its_result() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                for transport in ["boxed", "value-out", "pair-out"] {
                    let key = MoltObject::from_int(1).bits();
                    let class_name =
                        MoltObject::from_ptr(alloc_string(_py, b"IterOwnedValue")).bits();
                    let class = crate::molt_class_new_attached_body(_py, class_name);
                    let value = iterator_test_instance(_py, class);
                    let dict =
                        MoltObject::from_ptr(alloc_dict_with_pairs(_py, &[key, value])).bits();
                    assert_eq!(refcount(value), 2, "dict owns one value edge");

                    let view = molt_dict_items_attached_body(_py, dict);
                    let iter = molt_iter_attached_body(_py, view);
                    assert!(
                        !crate::exception_pending(_py),
                        "{transport}: iterator admission"
                    );
                    let iter_ptr = MoltObject::from_bits(iter).as_ptr().expect("iterator");
                    dec_ref_bits(_py, view);

                    for step in 0..3 {
                        let mut outputs = [MoltObject::none().bits(); 2];
                        let done = if transport == "pair-out" {
                            super::molt_iter_next_unpack2_attached_body(
                                _py,
                                iter,
                                outputs.as_mut_ptr() as usize as u64,
                            )
                        } else {
                            let mut pair = MoltObject::none().bits();
                            let mut wrapper = MoltObject::none().bits();
                            let done = if transport == "boxed" {
                                wrapper = super::molt_iter_next_attached_body(_py, iter);
                                assert!(!crate::exception_pending(_py), "boxed iterator step");
                                let wrapper_ptr =
                                    MoltObject::from_bits(wrapper).as_ptr().expect("wrapper");
                                let (borrowed_pair, done) =
                                    crate::object::seq_access::tuple_pair(wrapper_ptr)
                                        .expect("wrapper");
                                // Keep the wrapper owner while consuming this
                                // borrowed alias; do not invent an extra pair owner.
                                pair = borrowed_pair;
                                done
                            } else {
                                molt_iter_next_unboxed_attached_body(
                                    _py,
                                    iter,
                                    (&raw mut pair) as usize as u64,
                                )
                            };
                            assert!(!crate::exception_pending(_py), "{transport}: iterator step");
                            if MoltObject::from_bits(done).as_bool() == Some(false) {
                                assert_eq!(
                                    molt_unpack_sequence_attached_body(
                                        _py,
                                        pair,
                                        outputs.len() as u64,
                                        outputs.as_mut_ptr() as usize as u64,
                                    ),
                                    0,
                                );
                            }
                            if transport == "boxed" {
                                dec_ref_bits(_py, wrapper);
                            } else {
                                dec_ref_bits(_py, pair);
                            }
                            done
                        };
                        assert!(!crate::exception_pending(_py), "{transport}: step {step}");
                        assert_eq!(MoltObject::from_bits(done).as_bool(), Some(step != 0));
                        assert_eq!(
                            outputs,
                            if step == 0 {
                                [key, value]
                            } else {
                                [MoltObject::none().bits(); 2]
                            },
                            "{transport}: caller-owned output transport",
                        );
                        for output in outputs {
                            dec_ref_bits(_py, output);
                        }
                        if step != 0 {
                            assert_eq!(
                                super::iter_target_bits(iter_ptr),
                                MoltObject::none().bits()
                            );
                            assert_eq!(super::iter_index(iter_ptr), super::ITER_EXHAUSTED);
                            // Rule F: the result tuple keeps the last item until
                            // the iterator's teardown, as dictiter_iternextitem.
                            assert_eq!(
                                crate::object::seq_access::tuple_pair(*super::iter_pair_slot(
                                    iter_ptr
                                )),
                                Some((key, value)),
                                "{transport}: exhaustion keeps the result tuple",
                            );
                            assert_eq!(
                                refcount(dict),
                                1,
                                "{transport}: exhaustion releases the view before iterator teardown",
                            );
                            assert_eq!(
                                refcount(value),
                                3,
                                "{transport}: dictionary, result tuple and test owners remain",
                            );
                        }
                    }

                    dec_ref_bits(_py, iter);
                    dec_ref_bits(_py, dict);
                    assert_eq!(
                        refcount(value),
                        1,
                        "dict teardown releases the last yielded value"
                    );
                    dec_ref_bits(_py, value);
                    dec_ref_bits(_py, class);
                    dec_ref_bits(_py, class_name);
                }
            }
        });
    }

    static REENTRANT_PAIR_SLOT: std::sync::atomic::AtomicPtr<*mut u8> =
        std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
    static REENTRANT_PAIR_REPLACE: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    static REENTRANT_PAIR_CALLS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    extern "C" fn reenter_pair_cache_on_value_drop(__context: u64, _self: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let _py = __py;
            use std::sync::atomic::Ordering::SeqCst;
            unsafe {
                let slot = REENTRANT_PAIR_SLOT.load(SeqCst);
                assert!(!slot.is_null());
                REENTRANT_PAIR_CALLS.fetch_add(1, SeqCst);
                if REENTRANT_PAIR_REPLACE.load(SeqCst) {
                    let nested = cached_pair_return(
                        _py,
                        slot,
                        MoltObject::from_int(99).bits(),
                        MoltObject::from_bool(false).bits(),
                        false,
                        false,
                    );
                    dec_ref_bits(_py, nested);
                } else {
                    super::cached_pair_clear(_py, slot);
                }
            }
            MoltObject::none().bits()
        }
    }

    #[test]
    fn cached_pair_result_is_owned_before_reentrant_old_element_release() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            use std::sync::atomic::Ordering::SeqCst;
            unsafe {
                for (replace, abi_view) in
                    [(false, false), (true, false), (false, true), (true, true)]
                {
                    let name = MoltObject::from_ptr(alloc_string(_py, b"PairFinalizer")).bits();
                    let class = crate::molt_class_new_attached_body(_py, name);
                    let finalizer_ptr = crate::builtins::functions::alloc_runtime_function_obj(
                        _py,
                        test_fn_ref!(reenter_pair_cache_on_value_drop),
                        1,
                    );
                    assert!(!finalizer_ptr.is_null());
                    let finalizer = MoltObject::from_ptr(finalizer_ptr).bits();
                    let del_name = MoltObject::from_ptr(alloc_string(_py, b"__del__")).bits();
                    crate::molt_set_attr_name_attached_body(_py, class, del_name, finalizer);
                    let value = iterator_test_instance(_py, class);
                    let mut cached = std::ptr::null_mut();
                    let slot = &raw mut cached;
                    REENTRANT_PAIR_SLOT.store(slot, SeqCst);
                    REENTRANT_PAIR_REPLACE.store(replace, SeqCst);
                    REENTRANT_PAIR_CALLS.store(0, SeqCst);
                    let first = cached_pair_return(
                        _py,
                        slot,
                        value,
                        MoltObject::from_bool(false).bits(),
                        true,
                        false,
                    );
                    dec_ref_bits(_py, first);
                    if abi_view {
                        molt_cpython_abi::bridge::molt_cpython_abi_init();
                        crate::cpython_abi_hooks::register_cpython_hooks();
                        // The returned owner was dropped above. This identity
                        // is borrowed from the live cache, not a new item owner.
                        let cached_bits = MoltObject::from_ptr(cached).bits();
                        let borrowed = molt_cpython_abi::bridge::GLOBAL_BRIDGE
                            .handle_to_borrowed_pyobj(cached_bits);
                        assert!(!borrowed.is_null());
                        assert_eq!(refcount(first), 2, "cache plus stable ABI view owner");
                        assert!(
                            (*header_from_obj_ptr(cached))
                                .has_flag(crate::object::HEADER_FLAG_HAS_ABI_VIEW)
                        );
                        assert!(!molt_cpython_abi::bridge::GLOBAL_BRIDGE.has_direct_c_refs(first));
                    }
                    let next_value = MoltObject::from_int(2).bits();
                    let result = cached_pair_return(
                        _py,
                        slot,
                        next_value,
                        MoltObject::from_bool(false).bits(),
                        false,
                        false,
                    );
                    let result_ptr = MoltObject::from_bits(result).as_ptr().expect("owned pair");
                    assert_eq!(
                        REENTRANT_PAIR_CALLS.load(SeqCst),
                        1,
                        "old element finalizer must exercise the reentrant cache transition",
                    );
                    assert_eq!(
                        crate::object::seq_access::item(result_ptr, 0),
                        Some(next_value)
                    );
                    assert_eq!(
                        refcount(result),
                        1,
                        "nested next releases the old cache owner"
                    );
                    if replace {
                        assert!(!cached.is_null());
                        assert_ne!(cached, result_ptr);
                        assert_eq!(
                            crate::object::seq_access::item(cached, 0),
                            Some(MoltObject::from_int(99).bits()),
                        );
                    } else {
                        assert!(cached.is_null());
                    }
                    assert!(!crate::exception_pending(_py));
                    dec_ref_bits(_py, result);
                    super::cached_pair_clear(_py, slot);
                    REENTRANT_PAIR_SLOT.store(std::ptr::null_mut(), SeqCst);
                    for bits in [del_name, finalizer, class, name] {
                        dec_ref_bits(_py, bits);
                    }
                }
            }
        });
    }

    #[test]
    fn cached_pair_reuse_updates_contains_refs_flag() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let mut cached = std::ptr::null_mut();
                let slot = &mut cached as *mut *mut u8;

                let first = cached_pair_return(
                    _py,
                    slot,
                    MoltObject::from_int(1).bits(),
                    MoltObject::from_bool(false).bits(),
                    false,
                    false,
                );
                let first_ptr = MoltObject::from_bits(first).as_ptr().expect("tuple pair");
                assert_eq!(first_ptr, cached);
                let first_header = header_from_obj_ptr(first_ptr);
                assert_eq!(
                    (*first_header).load_metadata_flags() & HEADER_FLAG_CONTAINS_REFS,
                    0,
                    "primitive cached pair should not be marked as ref-containing",
                );
                dec_ref_bits(_py, first);

                let text_ptr = alloc_string(_py, b"owned value");
                assert!(!text_ptr.is_null());
                let text_bits = MoltObject::from_ptr(text_ptr).bits();
                let second = cached_pair_return(
                    _py,
                    slot,
                    text_bits,
                    MoltObject::from_bool(false).bits(),
                    false,
                    false,
                );
                let second_ptr = MoltObject::from_bits(second).as_ptr().expect("tuple pair");
                assert_eq!(second_ptr, cached, "cached tuple should be reused in place");
                let second_header = header_from_obj_ptr(second_ptr);
                assert_ne!(
                    (*second_header).load_metadata_flags() & HEADER_FLAG_CONTAINS_REFS,
                    0,
                    "cached pair mutated to hold heap refs must mark the tuple for element decref",
                );
                assert_eq!(
                    crate::object::seq_access::item(second_ptr, 0),
                    Some(text_bits)
                );
                dec_ref_bits(_py, second);

                let pair = (
                    MoltObject::from_int(3).bits(),
                    MoltObject::from_bool(true).bits(),
                );
                assert_eq!(super::retain_in_result_cache(_py, *slot, pair), pair);
                assert_eq!(cached, second_ptr);
                assert_eq!(crate::object::seq_access::tuple_pair(cached), Some(pair));
                assert_eq!(
                    (*second_header).load_metadata_flags() & HEADER_FLAG_CONTAINS_REFS,
                    0,
                    "refilling both slots must clear the last heap edge"
                );
                assert_eq!(refcount(text_bits), 1);
                super::cached_pair_clear(_py, slot);
                dec_ref_bits(_py, text_bits);
            }
        });
    }

    #[test]
    fn unboxed_enumerate_and_zip_refill_their_result_tuple_once_released() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let int = |value| MoltObject::from_int(value).bits();
                let list =
                    MoltObject::from_ptr(crate::alloc_list(_py, &[int(10), int(20), int(30)]))
                        .bits();
                let enumerate = super::molt_enumerate_attached_body(
                    _py,
                    list,
                    int(0),
                    MoltObject::from_bool(false).bits(),
                );
                let tuple =
                    MoltObject::from_ptr(crate::alloc_tuple(_py, &[int(1), int(2), int(3)])).bits();
                let zip_args = MoltObject::from_ptr(crate::alloc_tuple(_py, &[list, tuple])).bits();
                let zip = super::molt_zip_builtin_attached_body(
                    _py,
                    zip_args,
                    MoltObject::from_bool(false).bits(),
                );
                dec_ref_bits(_py, zip_args);
                assert!(!crate::exception_pending(_py));
                for (iterator, expected) in [
                    (enumerate, [(0, 10), (1, 20), (2, 30)]),
                    (zip, [(10, 1), (20, 2), (30, 3)]),
                ] {
                    // CPython's enum_next and zip_next reuse a result at
                    // refcount one; the unboxed loop holds no other owner.
                    let mut first = None;
                    for (left, right) in expected {
                        let mut item = MoltObject::none().bits();
                        let done = molt_iter_next_unboxed_attached_body(
                            _py,
                            iterator,
                            (&raw mut item) as usize as u64,
                        );
                        assert_eq!(MoltObject::from_bits(done).as_bool(), Some(false));
                        let ptr = MoltObject::from_bits(item).as_ptr().expect("result tuple");
                        let (a, b) = crate::object::seq_access::tuple_pair(ptr).expect("pair");
                        assert_eq!(MoltObject::from_bits(a).as_int(), Some(left));
                        assert_eq!(MoltObject::from_bits(b).as_int(), Some(right));
                        assert_eq!(
                            *first.get_or_insert(ptr),
                            ptr,
                            "released result is refilled"
                        );
                        dec_ref_bits(_py, item);
                    }
                    // A result the caller still holds is never mutated.
                    let mut item = MoltObject::none().bits();
                    let done = molt_iter_next_unboxed_attached_body(
                        _py,
                        iterator,
                        (&raw mut item) as usize as u64,
                    );
                    assert_eq!(MoltObject::from_bits(done).as_bool(), Some(true));
                    assert!(MoltObject::from_bits(item).is_none());
                    dec_ref_bits(_py, iterator);
                }
                let zip_args = MoltObject::from_ptr(crate::alloc_tuple(_py, &[list, list])).bits();
                let zip_again = super::molt_zip_builtin_attached_body(
                    _py,
                    zip_args,
                    MoltObject::from_bool(false).bits(),
                );
                dec_ref_bits(_py, zip_args);
                let mut held = MoltObject::none().bits();
                molt_iter_next_unboxed_attached_body(
                    _py,
                    zip_again,
                    (&raw mut held) as usize as u64,
                );
                let mut next = MoltObject::none().bits();
                molt_iter_next_unboxed_attached_body(
                    _py,
                    zip_again,
                    (&raw mut next) as usize as u64,
                );
                assert_ne!(held, next, "a shared result gets a fresh tuple");
                let (a, _) = crate::object::seq_access::tuple_pair(
                    MoltObject::from_bits(held).as_ptr().unwrap(),
                )
                .unwrap();
                assert_eq!(MoltObject::from_bits(a).as_int(), Some(10));
                for owned in [held, next, zip_again, tuple, list] {
                    dec_ref_bits(_py, owned);
                }
            }
        });
    }

    /// One `molt_iter_next_unpack2` step: `(done, [first, second])`.
    unsafe fn pair_step(py: &crate::PyToken<'_>, iter: u64) -> (Option<bool>, [u64; 2]) {
        let mut out = [MoltObject::from_int(7).bits(); 2];
        let done = unsafe {
            super::molt_iter_next_unpack2_attached_body(py, iter, out.as_mut_ptr() as usize as u64)
        };
        (MoltObject::from_bits(done).as_bool(), out)
    }

    /// Take the pending exception, check its kind and clear it.
    fn take_error(py: &crate::PyToken<'_>, kind: crate::BuiltinExc) {
        assert!(crate::exception_pending(py));
        let error = crate::molt_exception_last_pending_attached_body(py);
        assert!(crate::builtins::exceptions::exception_matches_kind(
            py, error, kind
        ));
        crate::molt_exception_clear_attached_body(py);
        dec_ref_bits(py, error);
    }

    #[test]
    fn pair_step_hands_over_parts_without_a_tuple_and_unpacks_any_other_item() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let int = |value| MoltObject::from_int(value).bits();
                let none = MoltObject::none().bits();
                let list = MoltObject::from_ptr(crate::alloc_list(_py, &[int(10), int(20)])).bits();
                let tuple = MoltObject::from_ptr(crate::alloc_tuple(_py, &[int(1), int(2)])).bits();

                // enumerate: the counter and the item. As CPython's enum_next, the
                // result cache keeps the last pair alive until the next step.
                let enumerate = super::molt_enumerate_attached_body(
                    _py,
                    list,
                    int(0),
                    MoltObject::from_bool(false).bits(),
                );
                let enumerate_ptr = MoltObject::from_bits(enumerate).as_ptr().unwrap();
                assert_eq!(pair_step(_py, enumerate), (Some(false), [int(0), int(10)]));
                assert_eq!(pair_step(_py, enumerate), (Some(false), [int(1), int(20)]));
                let cache = *super::enumerate_pair_slot(enumerate_ptr);
                assert_eq!(
                    crate::object::seq_access::tuple_pair(cache),
                    Some((int(1), int(20)))
                );
                assert_eq!(pair_step(_py, enumerate), (Some(true), [none, none]));
                dec_ref_bits(_py, enumerate);

                // A two-input zip: both items, kept by zip's own result tuple.
                let args = MoltObject::from_ptr(crate::alloc_tuple(_py, &[list, tuple])).bits();
                let zip = super::molt_zip_builtin_attached_body(
                    _py,
                    args,
                    MoltObject::from_bool(false).bits(),
                );
                dec_ref_bits(_py, args);
                let zip_ptr = MoltObject::from_bits(zip).as_ptr().unwrap();
                // zip owns its result tuple from construction, as CPython's
                // zip_new does; the pair step refills it in place.
                let cache = || {
                    let bits = crate::object::layout::zip_result_bits(zip_ptr);
                    let ptr = MoltObject::from_bits(bits).as_ptr().expect("zip result");
                    (bits, crate::object::seq_access::tuple_pair(ptr))
                };
                let (tuple_bits, _) = cache();
                assert_eq!(pair_step(_py, zip), (Some(false), [int(10), int(1)]));
                assert_eq!(pair_step(_py, zip), (Some(false), [int(20), int(2)]));
                assert_eq!(cache(), (tuple_bits, Some((int(20), int(2)))));
                assert_eq!(pair_step(_py, zip), (Some(true), [none, none]));
                dec_ref_bits(_py, zip);

                // A strict zip whose second input is longer raises, as zip_next does.
                let short = MoltObject::from_ptr(crate::alloc_list(_py, &[int(1)])).bits();
                let args = MoltObject::from_ptr(crate::alloc_tuple(_py, &[short, list])).bits();
                let strict = super::molt_zip_builtin_attached_body(
                    _py,
                    args,
                    MoltObject::from_bool(true).bits(),
                );
                dec_ref_bits(_py, args);
                assert_eq!(pair_step(_py, strict), (Some(false), [int(1), int(10)]));
                assert_eq!(pair_step(_py, strict), (None, [none, none]));
                take_error(_py, crate::BuiltinExc::ValueError);
                dec_ref_bits(_py, strict);

                // A three-input zip yields a 3-tuple: UNPACK_SEQUENCE refuses it.
                let args =
                    MoltObject::from_ptr(crate::alloc_tuple(_py, &[list, tuple, tuple])).bits();
                let zip3 = super::molt_zip_builtin_attached_body(
                    _py,
                    args,
                    MoltObject::from_bool(false).bits(),
                );
                dec_ref_bits(_py, args);
                assert_eq!(pair_step(_py, zip3), (None, [none, none]));
                take_error(_py, crate::BuiltinExc::ValueError);
                // The step advanced before the unpack failed, as FOR_ITER does.
                let (done, [a, b]) = pair_step(_py, zip3);
                assert_eq!(done, None);
                assert_eq!([a, b], [none, none]);
                take_error(_py, crate::BuiltinExc::ValueError);
                assert_eq!(pair_step(_py, zip3), (Some(true), [none, none]));
                dec_ref_bits(_py, zip3);

                // Any other item: a pair, a list, a string, then a non-iterable.
                let inner = MoltObject::from_ptr(crate::alloc_list(_py, &[int(3), int(4)])).bits();
                let text = MoltObject::from_ptr(alloc_string(_py, b"ab")).bits();
                let items =
                    MoltObject::from_ptr(crate::alloc_list(_py, &[tuple, inner, text, int(5)]))
                        .bits();
                let iter = molt_iter_attached_body(_py, items);
                assert_eq!(pair_step(_py, iter), (Some(false), [int(1), int(2)]));
                assert_eq!(pair_step(_py, iter), (Some(false), [int(3), int(4)]));
                let (done, [a, b]) = pair_step(_py, iter);
                assert_eq!(done, Some(false));
                assert_eq!(
                    crate::string_obj_to_owned(MoltObject::from_bits(a)).as_deref(),
                    Some("a")
                );
                assert_eq!(
                    crate::string_obj_to_owned(MoltObject::from_bits(b)).as_deref(),
                    Some("b")
                );
                dec_ref_bits(_py, a);
                dec_ref_bits(_py, b);
                assert_eq!(pair_step(_py, iter), (None, [none, none]));
                take_error(_py, crate::BuiltinExc::TypeError);
                assert_eq!(pair_step(_py, iter), (Some(true), [none, none]));
                for owned in [iter, items, text, inner, short, tuple, list] {
                    dec_ref_bits(_py, owned);
                }
            }
        });
    }
}
