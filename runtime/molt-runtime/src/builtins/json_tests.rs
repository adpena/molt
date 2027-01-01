use super::*;
use crate::BuiltinExc;

/// One call of the encoder as `json.dumps(value, skipkeys=..., ...)` makes it.
fn dumps(
    py: &PyToken<'_>,
    value: u64,
    [skipkeys, allow_nan, sort_keys]: [bool; 3],
    indent: u64,
    default: u64,
) -> u64 {
    let none = MoltObject::none().bits();
    let [item, key] =
        [b", ", b": "].map(|text| MoltObject::from_ptr(alloc_string(py, text)).bits());
    let encoder = crate::builtins::functions::alloc_runtime_function_obj(
        py,
        crate::builtins::functions::RuntimeCallableRef {
            key: fn_key!(molt_json_encode_basestring_ascii_obj),
            target: crate::molt_json_encode_basestring_ascii_obj as *const (),
        },
        1,
    );
    let encoder = MoltObject::from_ptr(encoder).bits();
    let result = molt_json_iterencode_attached_body(
        py,
        value,
        MoltObject::from_int(0).bits(),
        none,
        default,
        encoder,
        indent,
        key,
        item,
        MoltObject::from_bool(sort_keys).bits(),
        MoltObject::from_bool(skipkeys).bits(),
        MoltObject::from_bool(allow_nan).bits(),
    );
    for bits in [encoder, key, item] {
        dec_ref_bits(py, bits);
    }
    let Some(tuple) = obj_from_bits(result).as_ptr() else {
        return result;
    };
    let text =
        unsafe { crate::object::seq_access::with_immutable_tuple_slice(tuple, |parts| parts[0]) }
            .expect("the encoder gives a tuple");
    inc_ref_bits(py, text);
    dec_ref_bits(py, result);
    text
}

fn float_token(value: f64, allow_nan: bool) -> Option<String> {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let none = MoltObject::none().bits();
        let value = MoltObject::from_float(value).bits();
        let result = dumps(py, value, [false, allow_nan, false], none, none);
        let text = string_obj_to_owned(obj_from_bits(result));
        assert_eq!(text.is_none(), exception_pending(py));
        crate::clear_exception(py);
        dec_ref_bits(py, result);
        text
    })
}

#[test]
fn json_finite_float_tokens_use_canonical_cpython_repr() {
    let cases = [
        (1e16, "1e+16"),
        (1e-5, "1e-05"),
        (1e100, "1e+100"),
        (5e-324, "5e-324"),
        (137839762462415.62, "137839762462415.62"),
        (-0.0, "-0.0"),
    ];
    for (value, expected) in cases {
        assert_eq!(float_token(value, true).as_deref(), Some(expected));
    }
}

#[test]
fn json_nonfinite_policy_remains_json_specific() {
    for (value, expected) in [
        (f64::NAN, "NaN"),
        (f64::INFINITY, "Infinity"),
        (f64::NEG_INFINITY, "-Infinity"),
    ] {
        assert_eq!(float_token(value, true).as_deref(), Some(expected));
        assert_eq!(float_token(value, false), None);
    }
}

#[cfg(test)]
mod dict_order_tests {
    use super::*;
    use crate::builtins::functions::alloc_runtime_function_obj;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    static EQ: AtomicBool = AtomicBool::new(false);
    static LT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static BOOL_CALLS: AtomicUsize = AtomicUsize::new(0);
    static DEFAULT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static RESULT: AtomicU64 = AtomicU64::new(0);
    static FAILURE: AtomicU64 = AtomicU64::new(0);
    static CLEAR_DICT: AtomicU64 = AtomicU64::new(0);
    static PINNED_VALUE: AtomicU64 = AtomicU64::new(0);
    static PINNED_REFS: AtomicUsize = AtomicUsize::new(0);

    fn reset() {
        EQ.store(false, Ordering::SeqCst);
        LT_CALLS.store(0, Ordering::SeqCst);
        BOOL_CALLS.store(0, Ordering::SeqCst);
        DEFAULT_CALLS.store(0, Ordering::SeqCst);
        RESULT.store(0, Ordering::SeqCst);
        FAILURE.store(0, Ordering::SeqCst);
        CLEAR_DICT.store(0, Ordering::SeqCst);
        PINNED_VALUE.store(0, Ordering::SeqCst);
        PINNED_REFS.store(0, Ordering::SeqCst);
    }

    fn refs(bits: u64) -> u32 {
        let pointer = obj_from_bits(bits).as_ptr().expect("heap fixture value");
        unsafe { (*header_from_obj_ptr(pointer)).ref_count_snapshot() }
    }

    fn install(py: &PyToken<'_>, class: u64, name: &[u8], target: *const (), arity: u64) {
        let name = dynamic_attr_name_bits(py, name).unwrap();
        let function = MoltObject::from_ptr(alloc_runtime_function_obj(
            py,
            crate::test_callable_ref(target),
            arity,
        ))
        .bits();
        let result = molt_set_attr_name_attached_body(py, class, name, function);
        for bits in [result, function, name] {
            dec_ref_bits(py, bits);
        }
        assert!(!exception_pending(py));
    }

    fn subclass(py: &PyToken<'_>, base: u64) -> u64 {
        let name = dynamic_attr_name_bits(py, b"JsonOrderProbe").unwrap();
        let class = molt_class_new_attached_body(py, name);
        dec_ref_bits(py, name);
        let result = molt_class_set_base_attached_body(py, class, base);
        dec_ref_bits(py, result);
        unsafe {
            crate::object::class_finish_definition(py, obj_from_bits(class).as_ptr().unwrap())
        }
        .expect("fixture subclass");
        class
    }

    extern "C" fn equality(__context: u64, _left: u64, _right: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        MoltObject::from_bool(EQ.load(Ordering::SeqCst)).bits()
    }
    extern "C" fn identity_hash(__context: u64, value: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        crate::molt_id_attached_body(__py, value)
    }
    extern "C" fn comparison(__context: u64, _left: u64, _right: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            LT_CALLS.fetch_add(1, Ordering::SeqCst);
            let result = RESULT.load(Ordering::SeqCst);
            inc_ref_bits(py, result);
            result
        }
    }
    extern "C" fn truth(__context: u64, _self: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            BOOL_CALLS.fetch_add(1, Ordering::SeqCst);
            let dict = CLEAR_DICT.swap(0, Ordering::SeqCst);
            if dict != 0 {
                dec_ref_bits(py, crate::molt_dict_clear_attached_body(py, dict));
                PINNED_REFS.store(
                    refs(PINNED_VALUE.load(Ordering::SeqCst)) as usize,
                    Ordering::SeqCst,
                );
            }
            let error = FAILURE.load(Ordering::SeqCst);
            if error != 0 {
                return crate::molt_raise_attached_body(py, error);
            }
            MoltObject::from_bool(false).bits()
        }
    }

    extern "C" fn default_failure(__context: u64, _object: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        DEFAULT_CALLS.fetch_add(1, Ordering::SeqCst);
        crate::molt_raise_attached_body(__py, FAILURE.load(Ordering::SeqCst))
    }

    fn extended(py: &PyToken<'_>, dict: u64, skip: bool, sort: bool) -> u64 {
        let none = MoltObject::none().bits();
        dumps(py, dict, [skip, true, sort], none, none)
    }

    fn assert_error(py: &PyToken<'_>, result: u64, name: crate::BuiltinExc) {
        assert!(obj_from_bits(result).is_none());
        assert!(exception_pending(py));
        let error = molt_exception_last_attached_body(py);
        assert!(crate::builtins::exceptions::exception_matches_kind(
            py, error, name
        ));
        crate::clear_exception(py);
        dec_ref_bits(py, error);
        dec_ref_bits(py, result);
    }

    #[test]
    fn original_numeric_items_sort_before_json_key_conversion() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let dict = MoltObject::from_ptr(alloc_dict_with_pairs(
                py,
                &[
                    MoltObject::from_int(10).bits(),
                    MoltObject::from_int(100).bits(),
                    MoltObject::from_int(2).bits(),
                    MoltObject::from_int(200).bits(),
                ],
            ))
            .bits();
            for (sort, text) in [
                (true, "{\"2\": 200, \"10\": 100}"),
                (false, "{\"10\": 100, \"2\": 200}"),
            ] {
                let result = extended(py, dict, false, sort);
                assert!(!exception_pending(py));
                assert_eq!(
                    string_obj_to_owned(obj_from_bits(result)).as_deref(),
                    Some(text)
                );
                dec_ref_bits(py, result);
            }
            dec_ref_bits(py, dict);
        });
    }

    #[test]
    fn mixed_original_keys_raise_before_skipkeys_and_release_snapshot_edges() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let tuple =
                MoltObject::from_ptr(alloc_tuple(py, &[MoltObject::from_int(0).bits()])).bits();
            let value = MoltObject::from_ptr(alloc_list(py, &[])).bits();
            let dict = MoltObject::from_ptr(alloc_dict_with_pairs(
                py,
                &[MoltObject::from_int(1).bits(), value, tuple, value],
            ))
            .bits();
            let before = (refs(tuple), refs(value));
            for skip in [false, true] {
                assert_error(
                    py,
                    extended(py, dict, skip, true),
                    crate::BuiltinExc::TypeError,
                );
                assert_eq!((refs(tuple), refs(value)), before);
            }
            let result = extended(py, dict, true, false);
            assert_eq!(
                string_obj_to_owned(obj_from_bits(result)).as_deref(),
                Some("{\"1\": []}")
            );
            for bits in [result, dict, value, tuple] {
                dec_ref_bits(py, bits);
            }
            assert!(!exception_pending(py));
        });
    }

    #[test]
    fn tuple_key_equality_reaches_value_comparison_before_key_filtering() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            reset();
            let class = subclass(py, builtin_classes(py).object);
            install(py, class, b"__eq__", equality as *const (), 2);
            install(py, class, b"__hash__", identity_hash as *const (), 1);
            install(py, class, b"__lt__", comparison as *const (), 2);
            let left = unsafe { call_callable0(py, class) };
            let right = unsafe { call_callable0(py, class) };
            let text = MoltObject::from_ptr(alloc_string(py, b"incomparable value")).bits();
            let dict = MoltObject::from_ptr(alloc_dict_with_pairs(
                py,
                &[left, MoltObject::from_int(1).bits(), right, text],
            ))
            .bits();
            assert_eq!(
                unsafe { dict_len(obj_from_bits(dict).as_ptr().unwrap()) },
                2
            );
            EQ.store(true, Ordering::SeqCst);
            assert_error(
                py,
                extended(py, dict, true, true),
                crate::BuiltinExc::TypeError,
            );
            assert_eq!(
                LT_CALLS.load(Ordering::SeqCst),
                0,
                "equal keys compare the original values instead"
            );
            reset();
            for bits in [dict, text, right, left, class] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn comparison_truth_callbacks_keep_snapshot_values_alive_after_dict_clear() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            reset();
            let class = subclass(py, builtin_classes(py).object);
            install(py, class, b"__eq__", equality as *const (), 2);
            install(py, class, b"__hash__", identity_hash as *const (), 1);
            install(py, class, b"__lt__", comparison as *const (), 2);
            let truth_class = subclass(py, builtin_classes(py).object);
            install(py, truth_class, b"__bool__", truth as *const (), 1);
            let result_object = unsafe { call_callable0(py, truth_class) };
            let left = unsafe { call_callable0(py, class) };
            let right = unsafe { call_callable0(py, class) };
            let value = MoltObject::from_ptr(alloc_list(py, &[])).bits();
            let dict = MoltObject::from_ptr(alloc_dict_with_pairs(
                py,
                &[left, value, right, MoltObject::none().bits()],
            ))
            .bits();
            assert!(!exception_pending(py));
            RESULT.store(result_object, Ordering::SeqCst);
            CLEAR_DICT.store(dict, Ordering::SeqCst);
            PINNED_VALUE.store(value, Ordering::SeqCst);
            let result = extended(py, dict, true, true);
            assert!(!exception_pending(py));
            assert_eq!(
                string_obj_to_owned(obj_from_bits(result)).as_deref(),
                Some("{}")
            );
            assert!(LT_CALLS.load(Ordering::SeqCst) > 0);
            assert!(BOOL_CALLS.load(Ordering::SeqCst) > 0);
            assert!(PINNED_REFS.load(Ordering::SeqCst) >= 2);
            assert_eq!(
                refs(value),
                1,
                "all snapshot/tuple edges retired after encoding"
            );
            assert_eq!(
                refs(result_object),
                1,
                "comparison result ownership retired"
            );
            reset();
            for bits in [
                result,
                dict,
                value,
                right,
                left,
                result_object,
                truth_class,
                class,
            ] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn truth_callback_exception_identity_and_owners_survive_failed_sort() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            reset();
            let class = subclass(py, builtin_classes(py).object);
            install(py, class, b"__eq__", equality as *const (), 2);
            install(py, class, b"__hash__", identity_hash as *const (), 1);
            install(py, class, b"__lt__", comparison as *const (), 2);
            let truth_class = subclass(py, builtin_classes(py).object);
            install(py, truth_class, b"__bool__", truth as *const (), 1);
            let result_object = unsafe { call_callable0(py, truth_class) };
            let left = unsafe { call_callable0(py, class) };
            let right = unsafe { call_callable0(py, class) };
            let value = MoltObject::from_ptr(alloc_list(py, &[])).bits();
            let dict =
                MoltObject::from_ptr(alloc_dict_with_pairs(py, &[left, value, right, value]))
                    .bits();
            let before = (refs(left), refs(right), refs(value));
            raise_exception::<()>(
                py,
                BuiltinExc::LookupError,
                "independent JSON truth failure",
            );
            let failure = molt_exception_last_attached_body(py);
            crate::clear_exception(py);
            FAILURE.store(failure, Ordering::SeqCst);
            RESULT.store(result_object, Ordering::SeqCst);
            let result = extended(py, dict, true, true);
            assert!(obj_from_bits(result).is_none() && exception_pending(py));
            let actual = molt_exception_last_attached_body(py);
            assert_eq!(actual, failure);
            crate::clear_exception(py);
            dec_ref_bits(py, actual);
            assert_eq!((refs(left), refs(right), refs(value)), before);
            assert_eq!(refs(result_object), 1);
            reset();
            for bits in [
                result,
                failure,
                dict,
                value,
                right,
                left,
                result_object,
                truth_class,
                class,
            ] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn stable_tuple_order_preserves_nan_unordered_runs() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let dict = MoltObject::from_ptr(alloc_dict_with_pairs(
                py,
                &[
                    MoltObject::from_float(f64::NAN).bits(),
                    MoltObject::from_int(0).bits(),
                    MoltObject::from_int(2).bits(),
                    MoltObject::from_int(2).bits(),
                    MoltObject::from_int(10).bits(),
                    MoltObject::from_int(10).bits(),
                ],
            ))
            .bits();
            let result = extended(py, dict, false, true);
            assert!(!exception_pending(py));
            assert_eq!(
                string_obj_to_owned(obj_from_bits(result)).as_deref(),
                Some("{\"NaN\": 0, \"2\": 2, \"10\": 10}")
            );
            dec_ref_bits(py, result);
            dec_ref_bits(py, dict);
        });
    }

    #[test]
    fn first_value_default_precedes_later_nonfinite_key_in_both_orders() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            reset();
            let class = subclass(py, builtin_classes(py).object);
            let object = unsafe { call_callable0(py, class) };
            let dict = MoltObject::from_ptr(alloc_dict_with_pairs(
                py,
                &[
                    MoltObject::from_float(1.0).bits(),
                    object,
                    MoltObject::from_float(f64::INFINITY).bits(),
                    MoltObject::from_int(0).bits(),
                ],
            ))
            .bits();
            let callback = MoltObject::from_ptr(alloc_runtime_function_obj(
                py,
                test_fn_ref!(default_failure),
                1,
            ))
            .bits();
            let before = refs(object);
            raise_exception::<()>(py, BuiltinExc::LookupError, "first JSON value marker");
            let failure = molt_exception_last_attached_body(py);
            crate::clear_exception(py);
            FAILURE.store(failure, Ordering::SeqCst);
            for sort in [false, true] {
                DEFAULT_CALLS.store(0, Ordering::SeqCst);
                let none = MoltObject::none().bits();
                let result = dumps(py, dict, [false, false, sort], none, callback);
                assert!(obj_from_bits(result).is_none() && exception_pending(py));
                let actual = molt_exception_last_attached_body(py);
                assert_eq!(
                    actual, failure,
                    "the first value's callback precedes the later Infinity key"
                );
                assert_eq!(DEFAULT_CALLS.load(Ordering::SeqCst), 1);
                crate::clear_exception(py);
                dec_ref_bits(py, actual);
                dec_ref_bits(py, result);
                assert_eq!(refs(object), before);
            }
            reset();
            for bits in [failure, callback, dict, object, class] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[test]
    fn all_skipped_indentation_follows_target_python_in_both_orders() {
        let transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let zero = MoltObject::from_int(0).bits();
            let one = MoltObject::from_int(1).bits();
            let two = MoltObject::from_int(2).bits();
            let left = MoltObject::from_ptr(alloc_tuple(py, &[zero])).bits();
            let right = MoltObject::from_ptr(alloc_tuple(py, &[two])).bits();
            let skipped =
                MoltObject::from_ptr(alloc_dict_with_pairs(py, &[left, zero, right, two])).bits();
            let empty = MoltObject::from_ptr(alloc_dict_with_pairs(py, &[])).bits();
            let mixed = MoltObject::from_ptr(alloc_dict_with_pairs(
                py,
                &[left, zero, one, one, right, two],
            ))
            .bits();
            let dashes = MoltObject::from_ptr(alloc_string(py, b"--")).bits();
            let none = MoltObject::none().bits();
            for minor in [12, 13, 14, 15] {
                // The C encoder of 3.12 takes an indent and never writes it.
                let indented = match minor {
                    12 => "{\"1\": 1}",
                    _ => "{\n--\"1\": 1\n}",
                };
                transaction.with_target_python_minor(py, minor, || {
                    for (dict, sort, expected) in [
                        (skipped, false, "{}"),
                        (skipped, true, "{}"),
                        (empty, false, "{}"),
                        (empty, true, "{}"),
                        (mixed, false, indented),
                    ] {
                        let result = dumps(py, dict, [true, true, sort], dashes, none);
                        assert!(!exception_pending(py));
                        assert_eq!(
                            string_obj_to_owned(obj_from_bits(result)).as_deref(),
                            Some(expected)
                        );
                        dec_ref_bits(py, result);
                    }
                });
            }
            for bits in [dashes, mixed, empty, skipped, right, left] {
                dec_ref_bits(py, bits);
            }
        });
    }
}
