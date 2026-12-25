//! The error-handler callables and the character map codec.

use crate::BuiltinExc;
use crate::builtins::codecs::{bytes_result, encode_mapped, errors_argument, text_result};
use crate::object::text_codec::{
    self as text_codec, Decoder, Encoder, Errors, Handler, Mapping, Pending, StringTable,
};
use crate::*;

mod callback;

pub(crate) fn molt_codecs_strict_errors_attached_body(
    _py: &crate::PyToken<'_>,
    exc_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        callback::apply(_py, exc_bits, Handler::Strict)
    })
}

pub(crate) fn molt_codecs_ignore_errors_attached_body(
    _py: &crate::PyToken<'_>,
    exc_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        callback::apply(_py, exc_bits, Handler::Ignore)
    })
}

pub(crate) fn molt_codecs_replace_errors_attached_body(
    _py: &crate::PyToken<'_>,
    exc_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        callback::apply(_py, exc_bits, Handler::Replace)
    })
}

pub(crate) fn molt_codecs_xmlcharrefreplace_errors_attached_body(
    _py: &crate::PyToken<'_>,
    exc_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        callback::apply(_py, exc_bits, Handler::Xmlcharrefreplace)
    })
}

pub(crate) fn molt_codecs_backslashreplace_errors_attached_body(
    _py: &crate::PyToken<'_>,
    exc_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        callback::apply(_py, exc_bits, Handler::Backslashreplace)
    })
}

pub(crate) fn molt_codecs_namereplace_errors_attached_body(
    _py: &crate::PyToken<'_>,
    exc_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        callback::apply(_py, exc_bits, Handler::Namereplace)
    })
}

pub(crate) fn molt_codecs_surrogateescape_errors_attached_body(
    _py: &crate::PyToken<'_>,
    exc_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        callback::apply(_py, exc_bits, Handler::Surrogateescape)
    })
}

pub(crate) fn molt_codecs_surrogatepass_errors_attached_body(
    _py: &crate::PyToken<'_>,
    exc_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        callback::apply(_py, exc_bits, Handler::Surrogatepass)
    })
}

#[cfg(test)]
mod error_handler_tests {
    use super::*;
    use crate::builtins::codec_registry::{
        molt_codecs_lookup_error_attached_body, molt_codecs_register_error_attached_body,
        molt_codecs_unregister_error_attached_body,
    };

    #[test]
    fn charmap_result_tuple_is_the_only_payload_owner() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            // Spaces prevent string interning; the bytes payload is nonempty.
            let payload = b"charmap result ownership";
            for tuple in [
                text_result(py, payload, payload.len()),
                bytes_result(py, payload, payload.len()),
            ] {
                // This oracle measures tuple ownership, so inspect its immutable
                // storage without creating another element owner.
                let values = unsafe {
                    crate::object::seq_access::with_immutable_tuple_slice(
                        obj_from_bits(tuple).as_ptr().unwrap(),
                        |values| [values[0], values[1]],
                    )
                }
                .unwrap();
                assert_eq!(values.len(), 2);
                assert_eq!(to_i64(obj_from_bits(values[1])), Some(payload.len() as i64));
                let child = values[0];
                let ptr = obj_from_bits(child).as_ptr().unwrap();
                assert_eq!(
                    unsafe { (*header_from_obj_ptr(ptr)).ref_count_snapshot() },
                    1
                );
                inc_ref_bits(py, child);
                dec_ref_bits(py, tuple);
                assert_eq!(
                    unsafe { (*header_from_obj_ptr(ptr)).ref_count_snapshot() },
                    1,
                    "retiring the tuple must leave only the independently held payload"
                );
                dec_ref_bits(py, child);
            }
            assert!(!exception_pending(py));
        });
    }

    extern "C" fn test_error_handler(__context: u64, _error_bits: u64) -> i64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        MoltObject::none().bits() as i64
    }

    #[test]
    fn error_handler_registry_is_runtime_wide_and_owns_exactly_one_reference() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        let (handler_bits, handler_address, baseline) = crate::with_gil_entry_nopanic!(_py, {
            let handler_ptr = crate::builtins::functions::alloc_runtime_function_obj(
                _py,
                test_fn_ref!(test_error_handler),
                1,
            );
            let handler_bits = MoltObject::from_ptr(handler_ptr).bits();
            let name_ptr = alloc_string(_py, b"molt-test-runtime-wide-handler");
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            let baseline =
                unsafe { (*crate::header_from_obj_ptr(handler_ptr)).ref_count_snapshot() };
            assert_eq!(
                molt_codecs_register_error_attached_body(_py, name_bits, handler_bits),
                MoltObject::none().bits()
            );
            assert_eq!(
                unsafe { (*crate::header_from_obj_ptr(handler_ptr)).ref_count_snapshot() },
                baseline + 1
            );
            let looked_up = molt_codecs_lookup_error_attached_body(_py, name_bits);
            assert_eq!(looked_up, handler_bits);
            assert_eq!(
                unsafe { (*crate::header_from_obj_ptr(handler_ptr)).ref_count_snapshot() },
                baseline + 2,
                "lookup must return a new owned reference"
            );
            dec_ref_bits(_py, looked_up);
            dec_ref_bits(_py, name_bits);
            (handler_bits, handler_ptr as usize, baseline)
        });

        #[cfg(not(target_arch = "wasm32"))]
        {
            let origin = crate::with_gil_entry_nopanic!(py, {
                crate::state::runtime_state::RuntimeWorkerOrigin::new(runtime_state(py))
            });
            let worker = std::thread::spawn(move || {
                crate::state::run_runtime_worker(origin, || {
                    crate::with_gil_entry_nopanic!(_py, {
                        let name_ptr = alloc_string(_py, b"molt-test-runtime-wide-handler");
                        let name_bits = MoltObject::from_ptr(name_ptr).bits();
                        let looked_up = molt_codecs_lookup_error_attached_body(_py, name_bits);
                        assert_eq!(looked_up, handler_bits);
                        dec_ref_bits(_py, looked_up);
                        dec_ref_bits(_py, name_bits);
                    });
                });
            });
            worker.join().unwrap();
        }

        crate::with_gil_entry_nopanic!(_py, {
            let name_ptr = alloc_string(_py, b"molt-test-runtime-wide-handler");
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            assert_eq!(
                molt_codecs_unregister_error_attached_body(_py, name_bits),
                MoltObject::from_bool(true).bits()
            );
            dec_ref_bits(_py, name_bits);
            assert_eq!(
                unsafe {
                    (*crate::header_from_obj_ptr(handler_address as *mut u8)).ref_count_snapshot()
                },
                baseline,
                "registry removal must release exactly its one owned reference"
            );
            dec_ref_bits(_py, handler_bits);
        });
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// charmap_build / charmap_decode / charmap_encode / make_identity_dict
// ─────────────────────────────────────────────────────────────────────────────

use crate::object::heap_kinds_generated::TYPE_ID_ENCODING_MAP;

/// The compact representation reserves byte zero for U+0000. Each remaining
/// entry packs a BMP key and the last byte decoding to it, in key order.
struct EncodingMap {
    len: usize,
    entries: [u32; 255],
}

impl EncodingMap {
    fn lookup(&self, code: u32) -> Option<u8> {
        if code == 0 {
            return Some(0);
        }
        let entries = &self.entries[..self.len];
        let index = entries
            .binary_search_by_key(&code, |entry| entry >> 8)
            .ok()?;
        Some(entries[index] as u8)
    }
}

pub(crate) fn molt_codecs_charmap_build_attached_body(
    _py: &crate::PyToken<'_>,
    table_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let table_obj = obj_from_bits(table_bits);
        let Some(table) = string_obj_to_owned(table_obj) else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                &format!(
                    "charmap_build() argument must be str, not {}",
                    class_name_for_error(type_of_bits(_py, table_bits))
                ),
            );
        };
        // CPython considers at most the single-byte domain. Tables without
        // a unique initial NUL, or containing non-BMP scalars, use a dict.
        let table: Vec<_> = table.chars().take(256).collect();
        if table.is_empty() {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "bad argument type for built-in operation",
            );
        }
        if table[0] == '\0'
            && table[1..]
                .iter()
                .all(|&ch| ('\u{1}'..='\u{ffff}').contains(&ch))
        {
            let mut entries = [0_u32; 255];
            let mut len = 0;
            for (idx, &ch) in table.iter().enumerate().skip(1) {
                if ch == '\u{fffe}' {
                    continue;
                }
                let entry = (ch as u32) << 8 | idx as u32;
                match entries[..len].binary_search_by_key(&(ch as u32), |e| e >> 8) {
                    Ok(i) => entries[i] = entry,
                    Err(i) => {
                        entries.copy_within(i..len, i + 1);
                        entries[i] = entry;
                        len += 1;
                    }
                }
            }
            let total = size_of::<crate::MoltHeader>() + size_of::<EncodingMap>();
            let ptr = crate::alloc_object(_py, total, TYPE_ID_ENCODING_MAP);
            if ptr.is_null() {
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
            // The heap descriptor declares an edge-free inline payload.
            unsafe {
                ptr.cast::<EncodingMap>()
                    .write(EncodingMap { len, entries })
            };
            return MoltObject::from_ptr(ptr).bits();
        }
        let mut flat_pairs = Vec::with_capacity(table.len() * 2);
        for (i, ch) in table.into_iter().enumerate() {
            flat_pairs.push(MoltObject::from_int(ch as i64).bits());
            flat_pairs.push(MoltObject::from_int(i as i64).bits());
        }
        let dict_ptr = crate::alloc_dict_with_pairs(_py, &flat_pairs);
        if dict_ptr.is_null() {
            return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
        }
        MoltObject::from_ptr(dict_ptr).bits()
    })
}

impl Encoder for &EncodingMap {
    const BUILT_IN: &'static [Handler] = text_codec::CHARMAP_BUILT_IN;
    fn label(&self) -> &'static str {
        "charmap"
    }
    fn reason(&self) -> &'static str {
        text_codec::UNDEFINED
    }
    fn put(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
        let byte = self.lookup(point);
        out.extend(byte);
        Ok(byte.is_some())
    }
}

pub(crate) fn molt_codecs_charmap_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    mapping_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        fn run(
            py: &PyToken<'_>,
            input: &[u8],
            errors: Option<&str>,
            mut decoder: impl Decoder,
        ) -> u64 {
            let errors = Errors::python(py, errors.unwrap_or("strict"), None);
            match text_codec::decode(&mut decoder, errors, input, 0, true) {
                Ok((text, consumed)) => text_result(py, &text, consumed),
                Err(error) => error.raise(py, input),
            }
        }
        // The mapping runs Python, which can change the caller's buffer.
        let input = match crate::object::buffer_exports::ScopedBuffer::simple(py, data_bits) {
            Ok(input) => input.as_slice().to_vec(),
            Err(error) => {
                let found = type_name(py, obj_from_bits(data_bits));
                return error.raise(
                    py,
                    &format!("a bytes-like object is required, not '{found}'"),
                );
            }
        };
        let Ok(errors) = errors_argument(py, NameId::CharmapDecode, errors_bits) else {
            return MoltObject::none().bits();
        };
        let errors = errors.as_deref();
        let mapping = obj_from_bits(mapping_bits);
        if mapping.is_none() {
            return run(py, &input, errors, text_codec::Latin1);
        }
        let table = unsafe {
            crate::object::ops_format::with_string_bytes(mapping, |text| {
                StringTable(
                    molt_obj_model::text_storage::code_points(text)
                        .take(256)
                        .collect(),
                )
            })
        };
        match table {
            Some(table) => run(py, &input, errors, table),
            None => {
                let bits = mapping_bits;
                run(py, &input, errors, Mapping { py, bits })
            }
        }
    })
}

pub(crate) fn molt_codecs_charmap_encode_attached_body(
    _py: &crate::PyToken<'_>,
    text_bits: u64,
    errors_bits: u64,
    mapping_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Ok(errors) = errors_argument(py, NameId::CharmapEncode, errors_bits) else {
            return MoltObject::none().bits();
        };
        let errors = errors.as_deref();
        let mapping = obj_from_bits(mapping_bits);
        let compact = mapping
            .as_ptr()
            .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_ENCODING_MAP });
        let result = if mapping.is_none() {
            encode_mapped(py, text_bits, errors, &mut text_codec::Latin1)
        } else if let Some(ptr) = compact {
            // The caller's argument keeps the immutable map alive.
            let mut map = unsafe { &*ptr.cast::<EncodingMap>() };
            encode_mapped(py, text_bits, errors, &mut map)
        } else {
            let bits = mapping_bits;
            encode_mapped(py, text_bits, errors, &mut Mapping { py, bits })
        };
        match result {
            Ok((bytes, consumed)) => bytes_result(py, &bytes, consumed),
            Err(Pending) => MoltObject::none().bits(),
        }
    })
}

/// Build an identity dict mapping each integer in `range_bits` to itself.
/// Returns a dict.
pub(crate) fn molt_codecs_make_identity_dict_attached_body(
    _py: &crate::PyToken<'_>,
    range_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let range_obj = obj_from_bits(range_bits);
        let Some(items) = crate::decode_value_list(_py, range_obj) else {
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "argument must be iterable of ints",
            );
        };
        // flat pairs: [key, val, key, val, ...]
        let mut flat_pairs: Vec<u64> = Vec::with_capacity(items.len() * 2);
        for item_bits in items.iter() {
            flat_pairs.push(*item_bits);
            flat_pairs.push(*item_bits);
        }
        let dict_ptr = crate::alloc_dict_with_pairs(_py, &flat_pairs);
        if dict_ptr.is_null() {
            return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
        }
        MoltObject::from_ptr(dict_ptr).bits()
    })
}

#[cfg(test)]
mod identity_snapshot_tests {
    use super::*;
    use crate::builtins::functions::alloc_runtime_function_obj;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SOURCE: AtomicU64 = AtomicU64::new(0);
    static FIRST: AtomicU64 = AtomicU64::new(0);
    static LATER: AtomicU64 = AtomicU64::new(0);
    static HASH_CALLS: AtomicU64 = AtomicU64::new(0);

    fn owners(bits: u64) -> u32 {
        unsafe {
            (*crate::object::header_from_obj_ptr(obj_from_bits(bits).as_ptr().unwrap()))
                .ref_count_snapshot()
        }
    }

    extern "C" fn identity_key_hash(__context: u64, object: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let _py = __py;
            HASH_CALLS.fetch_add(1, Ordering::SeqCst);
            if object == FIRST.load(Ordering::SeqCst) {
                crate::molt_list_clear_attached_body(_py, SOURCE.load(Ordering::SeqCst));
                assert_eq!(
                    owners(LATER.load(Ordering::SeqCst)),
                    2,
                    "observer plus snapshot, before any later dictionary entry exists"
                );
                MoltObject::from_int(17).bits()
            } else {
                MoltObject::from_int(23).bits()
            }
        }
    }

    #[test]
    fn identity_dict_hash_callback_cannot_retire_later_input_handles() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let name = dynamic_attr_name_bits(py, b"IdentitySnapshotKey").unwrap();
            let class = crate::molt_class_new_attached_body(py, name);
            crate::molt_class_set_base_attached_body(py, class, crate::builtin_classes(py).object);
            let hash_name = dynamic_attr_name_bits(py, b"__hash__").unwrap();
            let hash = MoltObject::from_ptr(alloc_runtime_function_obj(
                py,
                test_fn_ref!(identity_key_hash),
                1,
            ))
            .bits();
            crate::molt_set_attr_name_attached_body(py, class, hash_name, hash);
            let class_ptr = obj_from_bits(class).as_ptr().unwrap();
            unsafe {
                crate::object::class_finish_definition(py, class_ptr).unwrap();
            }
            let first = unsafe { crate::alloc_instance_for_class(py, class_ptr) };
            let later = unsafe { crate::alloc_instance_for_class(py, class_ptr) };
            let source = MoltObject::from_ptr(crate::alloc_list(py, &[first, later])).bits();
            SOURCE.store(source, Ordering::SeqCst);
            FIRST.store(first, Ordering::SeqCst);
            LATER.store(later, Ordering::SeqCst);
            HASH_CALLS.store(0, Ordering::SeqCst);
            let result = molt_codecs_make_identity_dict_attached_body(py, source);
            assert!(!exception_pending(py));
            assert_eq!(HASH_CALLS.load(Ordering::SeqCst), 2);
            assert_eq!(
                unsafe { crate::dict_len(obj_from_bits(result).as_ptr().unwrap()) },
                2
            );
            assert_eq!(owners(later), 3, "observer plus dictionary key and value");
            dec_ref_bits(py, result);
            assert_eq!(owners(later), 1);
            for bits in [source, first, later] {
                dec_ref_bits(py, bits);
            }
            unsafe {
                crate::object::heap_lifecycle::clear_cycle_edges(py, class_ptr);
            }
            for bits in [class, name, hash_name, hash] {
                dec_ref_bits(py, bits);
            }
            assert!(!exception_pending(py));
        });
    }
}

include!("../attached_exports_generated/builtins/codecs_ext.rs");
