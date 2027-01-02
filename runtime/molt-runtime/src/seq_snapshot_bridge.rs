//! FFI bridge for object-owned sequence access.
//!
//! Storage synchronization, pinning, and snapshots live in
//! `object::seq_access`; this module only translates those contracts to the
//! satellite C ABI and resource-accounted exported buffers.

use crate::*;

#[unsafe(no_mangle)]
pub extern "C" fn molt_seq_read_len(ptr: *mut u8) -> usize {
    unsafe { crate::object::seq_access::len(ptr) }
}

/// Return one GIL-borrowed handle. The caller must keep the sequence alive and
/// consume the result before releasing the runtime GIL.
#[unsafe(no_mangle)]
pub extern "C" fn molt_seq_read_item_gil_borrowed(
    ptr: *mut u8,
    index: usize,
    out: *mut u64,
) -> i32 {
    unsafe { crate::object::seq_access::read_item_gil_borrowed(ptr, index, out) }
}

/// Return one owned handle. A successful result must be released with
/// `molt_dec_ref_obj` by the caller.
pub(crate) fn molt_seq_read_item_owned_attached_body(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    index: usize,
    out: *mut u64,
) -> i32 {
    crate::object::seq_access::read_item_owned(_py, ptr, index, out)
}

/// Export the canonical pinned sequence snapshot for every satellite runtime
/// crate. This symbol is intentionally feature-independent: Tk, itertools,
/// and future consumers must not acquire link custody from one another's
/// optional feature bridge.
pub(crate) fn molt_seq_snapshot_attached_body(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    out_ptr: *mut *const u64,
    out_len: *mut usize,
) -> i32 {
    {
        let py = unsafe { crate::PyToken::from_attached_context(_py.attached_context()) };
        unsafe { export(py, ptr, out_ptr, out_len) }
    }
}

/// Export a stable, resource-accounted snapshot. The caller owns one reference
/// to every returned handle and releases the buffer through the bridge
/// allocator after releasing those references.
pub(crate) unsafe fn export(
    py: &PyToken<'_>,
    ptr: *mut u8,
    out_ptr: *mut *const u64,
    out_len: *mut usize,
) -> i32 {
    if ptr.is_null() || out_ptr.is_null() || out_len.is_null() {
        return 0;
    }
    unsafe {
        crate::object::seq_access::with_borrowed(ptr, |values| {
            export_handles(py, values, out_ptr, out_len)
        })
    }
}

/// Export the items that a tuple stores. A subclass counts, from Python or from a
/// C extension, and its `__iter__` does not run (`PyTuple_Check`). The status is
/// one for a tuple, zero for another object and -1 with a pending exception.
pub(crate) unsafe fn export_tuple(
    py: &PyToken<'_>,
    bits: u64,
    out_ptr: *mut *const u64,
    out_len: *mut usize,
) -> i32 {
    let Some(tuple) = crate::object::tuple_storage::TupleStorage::from_bits(py, bits) else {
        return 0;
    };
    if let Some(ptr) = tuple.managed() {
        return match unsafe { export(py, ptr, out_ptr, out_len) } {
            0 => -1,
            _ => 1,
        };
    }
    let Some(len) = tuple.len() else { return -1 };
    let mut items = molt_runtime_core::RuntimeValueCollection::with_capacity(py.core_token(), len);
    for index in 0..len {
        let Some(item) = tuple.item(index) else {
            return -1;
        };
        items.push(unsafe {
            molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), item)
        });
    }
    if unsafe { export_handles(py, items.as_bits_slice(), out_ptr, out_len) } == 0 {
        return -1;
    }
    1
}

/// Export pinned dictionary key/value pairs in insertion order. An empty
/// dictionary succeeds; allocation failure leaves a pending exception.
pub(crate) fn molt_dict_snapshot_attached_body(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    out_ptr: *mut *const u64,
    out_len: *mut usize,
) -> i32 {
    {
        let py = unsafe { crate::PyToken::from_attached_context(_py.attached_context()) };
        unsafe { export_dict(py, ptr, out_ptr, out_len) }
    }
}

pub(crate) unsafe fn export_dict(
    py: &PyToken<'_>,
    ptr: *mut u8,
    out_ptr: *mut *const u64,
    out_len: *mut usize,
) -> i32 {
    if ptr.is_null() || out_ptr.is_null() || out_len.is_null() {
        return 0;
    }
    unsafe {
        *out_ptr = std::ptr::null();
        *out_len = 0;
    }
    let Some(snapshot) = (unsafe {
        crate::object::ops_dict::dict_snapshot(
            py,
            ptr,
            crate::object::ops_dict::DictSnapshotKind::Entries,
        )
    }) else {
        return 0;
    };
    unsafe { export_handles(py, &snapshot, out_ptr, out_len) }
}

unsafe fn export_handles(
    py: &PyToken<'_>,
    values: &[u64],
    out_ptr: *mut *const u64,
    out_len: *mut usize,
) -> i32 {
    let exported =
        unsafe { crate::resource::bridge_buffer::export_u64_slice(values, out_ptr, out_len) };
    if exported == 0 {
        unsafe {
            *out_ptr = std::ptr::null();
            *out_len = 0;
        }
        return crate::abi_return::fail_memory::<crate::abi_return::FailureStatus>(py);
    }
    for &bits in values {
        inc_ref_bits(py, bits);
    }
    exported
}

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/attached_exports_generated/seq_snapshot_bridge.rs"
));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};

    fn owners(bits: u64) -> u32 {
        unsafe {
            (*header_from_obj_ptr(obj_from_bits(bits).as_ptr().unwrap())).ref_count_snapshot()
        }
    }

    #[test]
    fn sequence_bridge_empty_failure_and_owned_success_have_distinct_statuses() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        assert!(crate::cpython_abi_hooks::register_cpython_hooks());
        crate::with_gil_entry_nopanic!(py, {
            let value_ptr = alloc_list(py, &[]);
            assert!(!value_ptr.is_null());
            let value = MoltObject::from_ptr(value_ptr).bits();
            // Exercise both the mutable-list and immutable-tuple access paths.
            for tuple in [false, true] {
                let empty = if tuple {
                    alloc_tuple(py, &[])
                } else {
                    alloc_list(py, &[])
                };
                assert!(!empty.is_null());
                let mut ptr = std::ptr::dangling();
                let mut len = 99;
                let reset = crate::test_support::restore_unlimited_tracker_on_drop();
                set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                    max_allocations: Some(0),
                    ..ResourceLimits::default()
                })));
                let result = molt_seq_snapshot_attached_body(py, empty, &mut ptr, &mut len);
                drop(reset);
                assert_eq!(result, 1, "empty export does not allocate");
                assert!(ptr.is_null());
                assert_eq!(len, 0);
                assert!(!exception_pending(py));
                dec_ref_bits(py, MoltObject::from_ptr(empty).bits());

                let expected = [value, value];
                let sequence = if tuple {
                    alloc_tuple(py, &expected)
                } else {
                    alloc_list(py, &expected)
                };
                assert!(!sequence.is_null());
                assert_eq!(owners(value), 3);
                let reset = crate::test_support::restore_unlimited_tracker_on_drop();
                set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                    max_allocations: Some(0),
                    ..ResourceLimits::default()
                })));
                ptr = std::ptr::dangling();
                len = 99;
                let result = molt_seq_snapshot_attached_body(py, sequence, &mut ptr, &mut len);
                assert_eq!(result, 0);
                assert!(ptr.is_null());
                assert_eq!(len, 0);
                assert_eq!(owners(value), 3, "failed export must not retain handles");
                crate::test_support::assert_and_clear_emergency_memory_error(py);
                #[cfg(feature = "stdlib_math")]
                {
                    // The satellite must preserve failure as a distinct value,
                    // never reinterpret it as an empty sequence or guard miss.
                    assert!(
                        unsafe {
                            molt_runtime_math::bridge::seq_snapshot(py.core_token(), sequence)
                        }
                        .is_none()
                    );
                    crate::test_support::assert_and_clear_emergency_memory_error(py);
                    type Reduction = fn(&molt_runtime_core::PyToken, u64) -> u64;
                    let reductions: [(&str, Reduction); 8] = [
                        ("mean", |py, data| {
                            crate::molt_statistics_mean_attached_body(py, data)
                        }),
                        ("variance", |py, data| {
                            crate::molt_statistics_variance_attached_body(
                                py,
                                data,
                                MoltObject::none().bits(),
                            )
                        }),
                        ("stdev", |py, data| {
                            crate::molt_statistics_stdev_attached_body(
                                py,
                                data,
                                MoltObject::none().bits(),
                            )
                        }),
                        ("quantiles", |py, data| {
                            crate::molt_statistics_quantiles_attached_body(
                                py,
                                data,
                                MoltObject::from_int(4).bits(),
                                MoltObject::from_bool(false).bits(),
                            )
                        }),
                        ("harmonic_mean", |py, data| {
                            crate::molt_statistics_harmonic_mean_attached_body(py, data)
                        }),
                        ("median", |py, data| {
                            crate::molt_statistics_median_attached_body(py, data)
                        }),
                        ("median_low", |py, data| {
                            crate::molt_statistics_median_low_attached_body(py, data)
                        }),
                        ("median_high", |py, data| {
                            crate::molt_statistics_median_high_attached_body(py, data)
                        }),
                    ];
                    for (name, reduce) in reductions {
                        let result = reduce(py.core_token(), MoltObject::from_ptr(sequence).bits());
                        assert_eq!(
                            result,
                            MoltObject::none().bits(),
                            "{name} must return the error sentinel, not NotImplemented or a numeric result"
                        );
                        crate::test_support::assert_and_clear_emergency_memory_error(py);
                        assert_eq!(owners(value), 3, "{name} must release temporary ownership");
                    }
                }
                drop(reset);

                assert_eq!(
                    molt_seq_snapshot_attached_body(py, sequence, &mut ptr, &mut len),
                    1
                );
                let snapshot = unsafe {
                    molt_runtime_core::bridge_owned_handle_snapshot(py.core_token(), ptr, len)
                };
                assert_eq!(&*snapshot, &expected);
                assert_eq!(owners(value), 5);
                dec_ref_bits(py, MoltObject::from_ptr(sequence).bits());
                assert_eq!(owners(value), 3);
                assert_eq!(&*snapshot, &expected);
                drop(snapshot);
                assert_eq!(owners(value), 1);
                assert!(!exception_pending(py));
            }
            dec_ref_bits(py, value);
        });
    }

    #[test]
    fn sequence_snapshot_keeps_string_alive_after_source_list_clear() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        assert!(crate::cpython_abi_hooks::register_cpython_hooks());
        crate::with_gil_entry_nopanic!(py, {
            let payload = b"snapshot-owned dynamic string\0\xed\xa0\x80";
            let value_ptr = alloc_string(py, payload);
            assert!(!value_ptr.is_null());
            let value = MoltObject::from_ptr(value_ptr).bits();
            let list_ptr = alloc_list(py, &[value]);
            assert!(!list_ptr.is_null());
            let list = MoltObject::from_ptr(list_ptr).bits();
            dec_ref_bits(py, value);
            assert_eq!(owners(value), 1, "only the source list owns the string");

            let mut ptr = std::ptr::null();
            let mut len = 0;
            assert_eq!(
                molt_seq_snapshot_attached_body(py, list_ptr, &mut ptr, &mut len),
                1
            );
            let snapshot = unsafe {
                molt_runtime_core::bridge_owned_handle_snapshot(py.core_token(), ptr, len)
            };
            assert_eq!(&*snapshot, &[value]);
            assert_eq!(owners(value), 2, "snapshot must retain before any callback");
            crate::molt_list_clear_attached_body(py, list);
            assert!(!exception_pending(py));
            assert_eq!(
                owners(value),
                1,
                "snapshot survives destructive source mutation"
            );
            // SAFETY: the existing snapshot is the sole live string owner and
            // this immediate read remains under current-thread runtime custody.
            assert_eq!(
                unsafe { molt_runtime_core::rt_string_as_bytes(py.core_token(), snapshot[0]) },
                Some(payload.as_slice())
            );

            let output_ptr = alloc_tuple(py, &snapshot);
            assert!(!output_ptr.is_null());
            assert_eq!(
                owners(value),
                2,
                "output container adopts before pins retire"
            );
            drop(snapshot);
            assert_eq!(owners(value), 1, "the output owns exactly one reference");
            dec_ref_bits(py, MoltObject::from_ptr(output_ptr).bits());
            dec_ref_bits(py, list);
            assert!(!exception_pending(py));
        });
    }

    #[test]
    fn dictionary_bridge_snapshot_pins_sparse_order_until_consumer_release() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let value_ptr = alloc_list(py, &[]);
            assert!(!value_ptr.is_null());
            let value = MoltObject::from_ptr(value_ptr).bits();
            let keys = [1, 2, 3, 4].map(|key| MoltObject::from_int(key).bits());
            let dict = alloc_dict_with_pairs(py, &[keys[0], value, keys[1], value, keys[2], value]);
            assert!(!dict.is_null());
            unsafe {
                assert_eq!(dict_del_in_place(py, dict, keys[1]), Ok(true));
                assert!(dict_set_in_place(py, dict, keys[3], value));
            }
            assert!(!exception_pending(py));
            assert_eq!(owners(value), 4);
            let mut ptr = std::ptr::null();
            let mut len = 0;
            assert_eq!(
                molt_dict_snapshot_attached_body(py, dict, &mut ptr, &mut len),
                1
            );
            let snapshot = unsafe {
                molt_runtime_core::bridge_owned_handle_snapshot(py.core_token(), ptr, len)
            };
            // This literal order distinguishes occupied rows from dense indexing
            // or table-bucket order. The same owner used by satellites releases it.
            assert_eq!(
                &*snapshot,
                &[keys[0], value, keys[2], value, keys[3], value]
            );
            assert_eq!(owners(value), 7);
            dec_ref_bits(py, MoltObject::from_ptr(dict).bits());
            assert_eq!(owners(value), 4);
            assert_eq!(snapshot[3], value);
            drop(snapshot);
            assert_eq!(owners(value), 1);
            dec_ref_bits(py, value);
            assert!(!exception_pending(py));
        });
    }

    #[test]
    fn dictionary_bridge_empty_success_and_both_allocation_failures_are_distinct() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        assert!(crate::cpython_abi_hooks::register_cpython_hooks());
        crate::with_gil_entry_nopanic!(py, {
            let dict = alloc_dict_with_pairs(py, &[]);
            assert!(!dict.is_null());
            let mut ptr = std::ptr::dangling();
            let mut len = 99;
            assert_eq!(
                molt_dict_snapshot_attached_body(py, dict, &mut ptr, &mut len),
                1
            );
            assert!(ptr.is_null());
            assert_eq!(len, 0);
            assert!(!exception_pending(py));
            let value_ptr = alloc_list(py, &[]);
            assert!(!value_ptr.is_null());
            let value = MoltObject::from_ptr(value_ptr).bits();
            unsafe {
                assert!(dict_set_in_place(
                    py,
                    dict,
                    MoltObject::from_int(7).bits(),
                    value
                ));
            }
            assert_eq!(owners(value), 2);
            // Zero denies the canonical snapshot reservation; one admits it
            // but denies the independent exported-buffer reservation.
            for admitted_allocations in [0, 1] {
                let reset = crate::test_support::restore_unlimited_tracker_on_drop();
                set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                    max_allocations: Some(admitted_allocations),
                    ..ResourceLimits::default()
                })));
                ptr = std::ptr::dangling();
                len = 99;
                let result = molt_dict_snapshot_attached_body(py, dict, &mut ptr, &mut len);
                assert_eq!(result, 0);
                assert!(ptr.is_null());
                assert_eq!(len, 0);
                assert_eq!(owners(value), 2);
                assert_eq!(unsafe { dict_len(dict) }, 1);
                crate::test_support::assert_and_clear_emergency_memory_error(py);
                drop(reset);
            }
            dec_ref_bits(py, MoltObject::from_ptr(dict).bits());
            dec_ref_bits(py, value);
        });
    }
}
