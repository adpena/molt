//! product, permutations, combinations and combinations_with_replacement.
//!
//! Each holds its input pool and an index state behind a boxed payload, and
//! yields rows through the rule S result tuple (`ResultCacheKind::policy` is
//! `StateTuple`). The module owns the four kinds: payloads, classes,
//! constructors and steps. The shape-wide visit and detach tables and the
//! reduction recipes in the parent read the payloads.

use super::*;
use crate::bridge::{seq_read_item_gil_borrowed, tuple_from_iter_bits};

pub(super) unsafe fn combinations_data_ptr(ptr: *mut u8) -> *mut CombinationsData {
    unsafe { *(ptr as *const *mut CombinationsData) }
}

pub(super) unsafe fn combinations_set_data_ptr(ptr: *mut u8, data: *mut CombinationsData) {
    unsafe {
        *(ptr as *mut *mut CombinationsData) = data;
    }
}

pub(super) unsafe fn combinations_with_replacement_data_ptr(
    ptr: *mut u8,
) -> *mut CombinationsWithReplacementData {
    unsafe { *(ptr as *const *mut CombinationsWithReplacementData) }
}

pub(super) unsafe fn combinations_with_replacement_set_data_ptr(
    ptr: *mut u8,
    data: *mut CombinationsWithReplacementData,
) {
    unsafe {
        *(ptr as *mut *mut CombinationsWithReplacementData) = data;
    }
}

pub(super) unsafe fn product_data_ptr(ptr: *mut u8) -> *mut ProductData {
    unsafe { *(ptr as *const *mut ProductData) }
}

pub(super) unsafe fn product_set_data_ptr(ptr: *mut u8, data: *mut ProductData) {
    unsafe {
        *(ptr as *mut *mut ProductData) = data;
    }
}

pub(super) unsafe fn permutations_data_ptr(ptr: *mut u8) -> *mut PermutationsData {
    unsafe { *(ptr as *const *mut PermutationsData) }
}

pub(super) unsafe fn permutations_set_data_ptr(ptr: *mut u8, data: *mut PermutationsData) {
    unsafe {
        *(ptr as *mut *mut PermutationsData) = data;
    }
}

pub(super) struct CombinationsData {
    pub(super) pool_bits: u64,
    pub(super) indices: Vec<usize>,
    pub(super) n: usize,
    pub(super) r: usize,
    pub(super) row_buf: Vec<u64>,
    pub(super) first: bool,
    pub(super) done: bool,
    /// The result tuple (rule S, HF-1210).
    pub(super) result_bits: u64,
}

pub(super) struct CombinationsWithReplacementData {
    pub(super) pool_bits: u64,
    pub(super) indices: Vec<usize>,
    pub(super) n: usize,
    pub(super) r: usize,
    pub(super) row_buf: Vec<u64>,
    pub(super) first: bool,
    pub(super) done: bool,
    /// The result tuple (rule S, HF-1210).
    pub(super) result_bits: u64,
}

pub(super) struct ProductData {
    pub(super) pools_bits: Vec<u64>,
    pub(super) indices: Vec<usize>,
    pub(super) row_buf: Vec<u64>,
    pub(super) first: bool,
    pub(super) done: bool,
    /// The result tuple (rule S, HF-1210).
    pub(super) result_bits: u64,
}

pub(super) struct PermutationsData {
    pub(super) pool_bits: u64,
    pub(super) indices: Vec<usize>,
    pub(super) cycles: Vec<usize>,
    pub(super) n: usize,
    pub(super) r: usize,
    pub(super) row_buf: Vec<u64>,
    pub(super) first: bool,
    pub(super) done: bool,
    /// The result tuple (rule S, HF-1210).
    pub(super) result_bits: u64,
}

pub(super) fn combinations_class(_py: &PyToken) -> u64 {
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

pub(super) fn combinations_with_replacement_class(_py: &PyToken) -> u64 {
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

pub(super) fn product_class(_py: &PyToken) -> u64 {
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

pub(super) fn permutations_class(_py: &PyToken) -> u64 {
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

include!("../attached_exports_generated/itertools/combinatorics.rs");
