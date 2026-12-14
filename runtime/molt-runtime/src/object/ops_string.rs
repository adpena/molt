//! String operations — extracted from ops.rs for tree-shaking.
//!
//! Each `pub extern "C" fn molt_string_*` / `molt_str_*` is a separate
//! linker symbol so that `wasm-ld --gc-sections` can drop unused entries.

use crate::BuiltinExc;
use crate::*;
use molt_obj_model::MoltObject;
use molt_obj_model::unicode::CaseOperation;
#[cfg(test)]
pub(crate) use ops_string_predicates::molt_string_isspace_attached_body;

use super::ops::{
    bytes_ascii_capitalize, bytes_ascii_swapcase, bytes_ascii_title, format_with_spec,
    parse_codec_arg, parse_format_spec, simd_has_any_ascii_lower, simd_has_any_ascii_upper,
    simd_is_all_ascii_alnum, simd_is_all_ascii_alpha, simd_is_all_ascii_digit,
    simd_is_all_ascii_printable, simd_is_all_ascii_text_whitespace, slice_bounds_from_args,
    slice_match, unicode_data,
};

#[path = "ops_string_predicates.rs"]
mod ops_string_predicates;
pub(crate) use ops_string_predicates::is_identifier_bytes;
pub(crate) use ops_string_predicates::molt_string_isidentifier_attached_body;
pub use {
    ops_string_predicates::molt_string_isalnum, ops_string_predicates::molt_string_isalpha,
    ops_string_predicates::molt_string_isascii, ops_string_predicates::molt_string_isdecimal,
    ops_string_predicates::molt_string_isdigit, ops_string_predicates::molt_string_isidentifier,
    ops_string_predicates::molt_string_islower, ops_string_predicates::molt_string_isnumeric,
    ops_string_predicates::molt_string_isprintable, ops_string_predicates::molt_string_isspace,
    ops_string_predicates::molt_string_istitle, ops_string_predicates::molt_string_isupper,
};

/// Require the strict UTF-8 view used by C-facing names. Python text storage
/// itself remains lossless; only these named export boundaries reject surrogates.
pub(crate) fn require_strict_utf8(py: &PyToken<'_>, bits: u64) -> bool {
    let Some(ptr) = obj_from_bits(bits)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
    else {
        raise_exception::<()>(py, BuiltinExc::TypeError, "expected str for UTF-8 export");
        return false;
    };
    let value = unsafe { std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)) };
    if std::str::from_utf8(value).is_ok() {
        return true;
    }
    let mut points = molt_obj_model::text_storage::code_points(value)
        .enumerate()
        .peekable();
    while let Some((start, code)) = points.next() {
        if (0xd800..=0xdfff).contains(&code) {
            let mut end = start + 1;
            while points
                .peek()
                .is_some_and(|(_, code)| (0xd800..=0xdfff).contains(code))
            {
                points.next();
                end += 1;
            }
            raise_unicode_encode_error::<()>(
                py,
                "utf-8",
                bits,
                start,
                end,
                "surrogates not allowed",
            );
            return false;
        }
    }
    raise_exception::<()>(
        py,
        BuiltinExc::SystemError,
        "invalid internal Python string storage",
    );
    false
}

/// Admit a str descriptor without invoking conversion or any user protocol.
///
/// TYPE_ID_STRING also covers str subclasses. The pointer is borrowed from
/// the receiver, which the caller must keep live through the GIL entry.
pub(super) fn validate_string_receiver(
    py: &PyToken<'_>,
    hay_bits: u64,
    method: NameId,
) -> Option<*mut u8> {
    let hay = obj_from_bits(hay_bits);
    if let Some(ptr) = hay.as_ptr()
        && unsafe { object_type_id(ptr) } == TYPE_ID_STRING
    {
        return Some(ptr);
    }
    raise_exception::<()>(
        py,
        BuiltinExc::TypeError,
        &format!(
            "descriptor '{}' for 'str' objects doesn't apply to a '{}' object",
            method.as_str(),
            class_name_for_error(type_of_bits(py, hay_bits))
        ),
    );
    None
}

#[path = "ops_string_affix.rs"]
mod ops_string_affix;
pub(crate) use ops_string_affix::molt_string_strip_attached_body;
use ops_string_affix::{ascii_lower_into, ascii_upper_into};
pub use {
    ops_string_affix::molt_string_center, ops_string_affix::molt_string_expandtabs,
    ops_string_affix::molt_string_ljust, ops_string_affix::molt_string_lstrip,
    ops_string_affix::molt_string_maketrans, ops_string_affix::molt_string_removeprefix,
    ops_string_affix::molt_string_removesuffix, ops_string_affix::molt_string_rjust,
    ops_string_affix::molt_string_rstrip, ops_string_affix::molt_string_strip,
    ops_string_affix::molt_string_translate, ops_string_affix::molt_string_zfill,
};

pub(crate) fn molt_string_find_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // ASCII fast path: skip all char-to-byte conversion overhead when both
        // haystack and needle are pure ASCII (byte index == char index).
        if let Some(hay_ptr) = obj_from_bits(hay_bits).as_ptr() {
            unsafe {
                if object_type_id(hay_ptr) == TYPE_ID_STRING {
                    let hay_len = string_len(hay_ptr);
                    let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), hay_len);
                    if hay_bytes.is_ascii()
                        && let Some(needle_ptr) = obj_from_bits(needle_bits).as_ptr()
                        && object_type_id(needle_ptr) == TYPE_ID_STRING
                    {
                        let needle_bytes = std::slice::from_raw_parts(
                            string_bytes(needle_ptr),
                            string_len(needle_ptr),
                        );
                        if needle_bytes.is_ascii() {
                            let idx = bytes_find_impl(hay_bytes, needle_bytes);
                            return MoltObject::from_int(idx).bits();
                        }
                    }
                }
            }
        }
        let none_bits = MoltObject::none().bits();
        let false_bits = MoltObject::from_bool(false).bits();
        molt_string_find_slice_attached_body(
            _py,
            hay_bits,
            needle_bits,
            none_bits,
            none_bits,
            false_bits,
            false_bits,
        )
    })
}

pub(crate) fn molt_string_rfind_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // ASCII fast path: skip all char-to-byte conversion overhead.
        if let Some(hay_ptr) = obj_from_bits(hay_bits).as_ptr() {
            unsafe {
                if object_type_id(hay_ptr) == TYPE_ID_STRING {
                    let hay_len = string_len(hay_ptr);
                    let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), hay_len);
                    if hay_bytes.is_ascii()
                        && let Some(needle_ptr) = obj_from_bits(needle_bits).as_ptr()
                        && object_type_id(needle_ptr) == TYPE_ID_STRING
                    {
                        let needle_bytes = std::slice::from_raw_parts(
                            string_bytes(needle_ptr),
                            string_len(needle_ptr),
                        );
                        if needle_bytes.is_ascii() {
                            let idx = bytes_rfind_impl(hay_bytes, needle_bytes);
                            return MoltObject::from_int(idx).bits();
                        }
                    }
                }
            }
        }
        let none_bits = MoltObject::none().bits();
        let false_bits = MoltObject::from_bool(false).bits();
        molt_string_rfind_slice_attached_body(
            _py,
            hay_bits,
            needle_bits,
            none_bits,
            none_bits,
            false_bits,
            false_bits,
        )
    })
}

pub(crate) fn molt_string_index_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let none_bits = MoltObject::none().bits();
        let false_bits = MoltObject::from_bool(false).bits();
        molt_string_index_slice_attached_body(
            _py,
            hay_bits,
            needle_bits,
            none_bits,
            none_bits,
            false_bits,
            false_bits,
        )
    })
}

pub(crate) fn molt_string_rindex_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let none_bits = MoltObject::none().bits();
        let false_bits = MoltObject::from_bool(false).bits();
        molt_string_rindex_slice_attached_body(
            _py,
            hay_bits,
            needle_bits,
            none_bits,
            none_bits,
            false_bits,
            false_bits,
        )
    })
}

// ── 4-arg method-dispatch wrappers ──────────────────────────────────
// These accept (self, sub, start=None, end=None) and convert the None
// sentinel into has_start/has_end bools before delegating to the 6-arg
// _slice functions.  Used by dynamic method resolution with __defaults__
// tuples; the backends continue to call the _slice variants directly.

/// str.find(sub, start=None, end=None) — method dispatch entry point.
pub(crate) fn molt_string_find_method_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
) -> u64 {
    let has_start = obj_from_bits(start_bits).is_none() as u64 ^ 1;
    let has_end = obj_from_bits(end_bits).is_none() as u64 ^ 1;
    let start = if has_start != 0 {
        start_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    let end = if has_end != 0 {
        end_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    molt_string_find_slice_attached_body(
        _py,
        hay_bits,
        needle_bits,
        start,
        end,
        MoltObject::from_int(has_start as i64).bits(),
        MoltObject::from_int(has_end as i64).bits(),
    )
}

/// str.rfind(sub, start=None, end=None)
pub(crate) fn molt_string_rfind_method_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
) -> u64 {
    let has_start = obj_from_bits(start_bits).is_none() as u64 ^ 1;
    let has_end = obj_from_bits(end_bits).is_none() as u64 ^ 1;
    let start = if has_start != 0 {
        start_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    let end = if has_end != 0 {
        end_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    molt_string_rfind_slice_attached_body(
        _py,
        hay_bits,
        needle_bits,
        start,
        end,
        MoltObject::from_int(has_start as i64).bits(),
        MoltObject::from_int(has_end as i64).bits(),
    )
}

/// str.index(sub, start=None, end=None)
pub(crate) fn molt_string_index_method_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
) -> u64 {
    let has_start = obj_from_bits(start_bits).is_none() as u64 ^ 1;
    let has_end = obj_from_bits(end_bits).is_none() as u64 ^ 1;
    let start = if has_start != 0 {
        start_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    let end = if has_end != 0 {
        end_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    molt_string_index_slice_attached_body(
        _py,
        hay_bits,
        needle_bits,
        start,
        end,
        MoltObject::from_int(has_start as i64).bits(),
        MoltObject::from_int(has_end as i64).bits(),
    )
}

/// str.rindex(sub, start=None, end=None)
pub(crate) fn molt_string_rindex_method_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
) -> u64 {
    let has_start = obj_from_bits(start_bits).is_none() as u64 ^ 1;
    let has_end = obj_from_bits(end_bits).is_none() as u64 ^ 1;
    let start = if has_start != 0 {
        start_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    let end = if has_end != 0 {
        end_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    molt_string_rindex_slice_attached_body(
        _py,
        hay_bits,
        needle_bits,
        start,
        end,
        MoltObject::from_int(has_start as i64).bits(),
        MoltObject::from_int(has_end as i64).bits(),
    )
}

/// str.count(sub, start=None, end=None)
pub(crate) fn molt_string_count_method_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
) -> u64 {
    let has_start = obj_from_bits(start_bits).is_none() as u64 ^ 1;
    let has_end = obj_from_bits(end_bits).is_none() as u64 ^ 1;
    let start = if has_start != 0 {
        start_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    let end = if has_end != 0 {
        end_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    molt_string_count_slice_attached_body(
        _py,
        hay_bits,
        needle_bits,
        start,
        end,
        MoltObject::from_int(has_start as i64).bits(),
        MoltObject::from_int(has_end as i64).bits(),
    )
}

/// str.startswith(prefix, start=None, end=None)
pub(crate) fn molt_string_startswith_method_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
) -> u64 {
    let has_start = obj_from_bits(start_bits).is_none() as u64 ^ 1;
    let has_end = obj_from_bits(end_bits).is_none() as u64 ^ 1;
    let start = if has_start != 0 {
        start_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    let end = if has_end != 0 {
        end_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    molt_string_startswith_slice_attached_body(
        _py,
        hay_bits,
        needle_bits,
        start,
        end,
        MoltObject::from_int(has_start as i64).bits(),
        MoltObject::from_int(has_end as i64).bits(),
    )
}

/// str.endswith(suffix, start=None, end=None)
pub(crate) fn molt_string_endswith_method_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
) -> u64 {
    let has_start = obj_from_bits(start_bits).is_none() as u64 ^ 1;
    let has_end = obj_from_bits(end_bits).is_none() as u64 ^ 1;
    let start = if has_start != 0 {
        start_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    let end = if has_end != 0 {
        end_bits
    } else {
        MoltObject::from_int(0).bits()
    };
    molt_string_endswith_slice_attached_body(
        _py,
        hay_bits,
        needle_bits,
        start,
        end,
        MoltObject::from_int(has_start as i64).bits(),
        MoltObject::from_int(has_end as i64).bits(),
    )
}

pub(crate) fn molt_string_find_slice_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
    has_start_bits: u64,
    has_end_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let needle = obj_from_bits(needle_bits);
        let has_start = to_i64(obj_from_bits(has_start_bits)).unwrap_or(0) != 0;
        let has_end = to_i64(obj_from_bits(has_end_bits)).unwrap_or(0) != 0;
        if let Some(hay_ptr) = hay.as_ptr() {
            unsafe {
                if object_type_id(hay_ptr) != TYPE_ID_STRING {
                    return MoltObject::none().bits();
                }
                let needle_ptr = match needle.as_ptr() {
                    Some(ptr) => ptr,
                    None => {
                        let msg = str_sub_arg_type_msg(_py, NameId::Find, needle);
                        return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                    }
                };
                if object_type_id(needle_ptr) != TYPE_ID_STRING {
                    let msg = str_sub_arg_type_msg(_py, NameId::Find, needle);
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
                let hay_len = string_len(hay_ptr);
                let needle_len = string_len(needle_ptr);
                let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), hay_len);
                let needle_bytes = std::slice::from_raw_parts(string_bytes(needle_ptr), needle_len);
                // Compute is_ascii() ONCE to avoid redundant full-buffer scans.
                let hay_is_ascii = hay_bytes.is_ascii();
                let total_chars = if hay_is_ascii {
                    hay_bytes.len() as i64
                } else {
                    utf8_codepoint_count_cached(_py, hay_bytes, Some(hay_ptr as usize))
                };
                let (start, end, start_raw) = slice_bounds_from_args(
                    _py,
                    start_bits,
                    end_bits,
                    has_start,
                    has_end,
                    total_chars,
                );
                if end < start {
                    return MoltObject::from_int(-1).bits();
                }
                if needle_bytes.is_empty() {
                    if start_raw > total_chars {
                        return MoltObject::from_int(-1).bits();
                    }
                    return MoltObject::from_int(start).bits();
                }
                if hay_is_ascii {
                    // ASCII fast path: byte index == char index, skip all
                    // utf8_char_to_byte_index_cached calls.
                    let start_byte = (start as usize).min(hay_bytes.len());
                    let end_byte = (end as usize).min(hay_bytes.len());
                    let slice = &hay_bytes[start_byte..end_byte];
                    let idx = bytes_find_impl(slice, needle_bytes);
                    if idx < 0 {
                        return MoltObject::from_int(-1).bits();
                    }
                    return MoltObject::from_int(start + idx).bits();
                }
                let start_byte =
                    utf8_char_to_byte_index_cached(_py, hay_bytes, start, Some(hay_ptr as usize));
                let end_byte =
                    utf8_char_to_byte_index_cached(_py, hay_bytes, end, Some(hay_ptr as usize))
                        .min(hay_bytes.len());
                let slice = &hay_bytes[start_byte..end_byte];
                let idx = bytes_find_impl(slice, needle_bytes);
                if idx < 0 {
                    return MoltObject::from_int(-1).bits();
                }
                let byte_idx = start_byte + idx as usize;
                let char_idx = utf8_byte_to_char_index_cached(
                    _py,
                    hay_bytes,
                    byte_idx,
                    Some(hay_ptr as usize),
                );
                MoltObject::from_int(char_idx).bits()
            }
        } else {
            MoltObject::none().bits()
        }
    })
}

pub(crate) fn molt_string_rfind_slice_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
    has_start_bits: u64,
    has_end_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let needle = obj_from_bits(needle_bits);
        let has_start = to_i64(obj_from_bits(has_start_bits)).unwrap_or(0) != 0;
        let has_end = to_i64(obj_from_bits(has_end_bits)).unwrap_or(0) != 0;
        if let Some(hay_ptr) = hay.as_ptr() {
            unsafe {
                if object_type_id(hay_ptr) != TYPE_ID_STRING {
                    return MoltObject::none().bits();
                }
                let needle_ptr = match needle.as_ptr() {
                    Some(ptr) => ptr,
                    None => {
                        let msg = str_sub_arg_type_msg(_py, NameId::Rfind, needle);
                        return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                    }
                };
                if object_type_id(needle_ptr) != TYPE_ID_STRING {
                    let msg = str_sub_arg_type_msg(_py, NameId::Rfind, needle);
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
                let hay_len = string_len(hay_ptr);
                let needle_len = string_len(needle_ptr);
                let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), hay_len);
                let needle_bytes = std::slice::from_raw_parts(string_bytes(needle_ptr), needle_len);
                // Compute is_ascii() ONCE to avoid redundant full-buffer scans.
                let hay_is_ascii = hay_bytes.is_ascii();
                let total_chars = if hay_is_ascii {
                    hay_bytes.len() as i64
                } else {
                    utf8_codepoint_count_cached(_py, hay_bytes, Some(hay_ptr as usize))
                };
                let (start, end, start_raw) = slice_bounds_from_args(
                    _py,
                    start_bits,
                    end_bits,
                    has_start,
                    has_end,
                    total_chars,
                );
                if end < start {
                    return MoltObject::from_int(-1).bits();
                }
                if needle_bytes.is_empty() {
                    if start_raw > total_chars {
                        return MoltObject::from_int(-1).bits();
                    }
                    return MoltObject::from_int(end).bits();
                }
                if hay_is_ascii {
                    // ASCII fast path: byte index == char index.
                    let start_byte = (start as usize).min(hay_bytes.len());
                    let end_byte = (end as usize).min(hay_bytes.len());
                    let slice = &hay_bytes[start_byte..end_byte];
                    let idx = bytes_rfind_impl(slice, needle_bytes);
                    if idx < 0 {
                        return MoltObject::from_int(-1).bits();
                    }
                    return MoltObject::from_int(start + idx).bits();
                }
                let start_byte =
                    utf8_char_to_byte_index_cached(_py, hay_bytes, start, Some(hay_ptr as usize));
                let end_byte =
                    utf8_char_to_byte_index_cached(_py, hay_bytes, end, Some(hay_ptr as usize))
                        .min(hay_bytes.len());
                let slice = &hay_bytes[start_byte..end_byte];
                let idx = bytes_rfind_impl(slice, needle_bytes);
                if idx < 0 {
                    return MoltObject::from_int(-1).bits();
                }
                let byte_idx = start_byte + idx as usize;
                let char_idx = utf8_byte_to_char_index_cached(
                    _py,
                    hay_bytes,
                    byte_idx,
                    Some(hay_ptr as usize),
                );
                MoltObject::from_int(char_idx).bits()
            }
        } else {
            MoltObject::none().bits()
        }
    })
}

pub(crate) fn molt_string_index_slice_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
    has_start_bits: u64,
    has_end_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // Validate the needle HERE so a non-str needle yields the "index()"-named
        // TypeError; index delegates to find_slice, whose own check would
        // otherwise report "find" (the message differs by method on 3.13+).
        let needle = obj_from_bits(needle_bits);
        let needle_is_str = needle
            .as_ptr()
            .is_some_and(|p| unsafe { object_type_id(p) == TYPE_ID_STRING });
        if !needle_is_str {
            let msg = str_sub_arg_type_msg(_py, NameId::Index, needle);
            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
        }
        let out_bits = molt_string_find_slice_attached_body(
            _py,
            hay_bits,
            needle_bits,
            start_bits,
            end_bits,
            has_start_bits,
            has_end_bits,
        );
        match to_i64(obj_from_bits(out_bits)) {
            Some(idx) if idx >= 0 => out_bits,
            Some(_) => raise_exception::<_>(_py, BuiltinExc::ValueError, "substring not found"),
            None => out_bits,
        }
    })
}

pub(crate) fn molt_string_rindex_slice_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
    has_start_bits: u64,
    has_end_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // Validate the needle HERE so a non-str needle yields the "rindex()"-named
        // TypeError; rindex delegates to rfind_slice, whose own check would
        // otherwise report "rfind" (the message differs by method on 3.13+).
        let needle = obj_from_bits(needle_bits);
        let needle_is_str = needle
            .as_ptr()
            .is_some_and(|p| unsafe { object_type_id(p) == TYPE_ID_STRING });
        if !needle_is_str {
            let msg = str_sub_arg_type_msg(_py, NameId::Rindex, needle);
            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
        }
        let out_bits = molt_string_rfind_slice_attached_body(
            _py,
            hay_bits,
            needle_bits,
            start_bits,
            end_bits,
            has_start_bits,
            has_end_bits,
        );
        match to_i64(obj_from_bits(out_bits)) {
            Some(idx) if idx >= 0 => out_bits,
            Some(_) => raise_exception::<_>(_py, BuiltinExc::ValueError, "substring not found"),
            None => out_bits,
        }
    })
}

pub(crate) fn molt_string_startswith_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let needle = obj_from_bits(needle_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::from_bool(false).bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::from_bool(false).bits();
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            // Single-prefix fast path (most common case)
            if let Some(needle_ptr) = needle.as_ptr() {
                let needle_type = object_type_id(needle_ptr);
                if needle_type == TYPE_ID_STRING {
                    let needle_bytes = std::slice::from_raw_parts(
                        string_bytes(needle_ptr),
                        string_len(needle_ptr),
                    );
                    return MoltObject::from_bool(hay_bytes.starts_with(needle_bytes)).bits();
                }
            }
            // Tuple or non-str needle: delegate to the slice path, the single
            // source of truth for tuple-element validation (CPython raises
            // "tuple for startswith must only contain str, not <type>" on any
            // non-str element) and the non-str-needle TypeError. The fast loop
            // this replaced silently skipped non-str tuple elements, so
            // `"hi".startswith(("x", 1))` returned False instead of raising.
            let none_bits = MoltObject::none().bits();
            let false_bits = MoltObject::from_bool(false).bits();
            molt_string_startswith_slice_attached_body(
                _py,
                hay_bits,
                needle_bits,
                none_bits,
                none_bits,
                false_bits,
                false_bits,
            )
        }
    })
}

pub(crate) fn molt_string_endswith_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let needle = obj_from_bits(needle_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::from_bool(false).bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::from_bool(false).bits();
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            if let Some(needle_ptr) = needle.as_ptr() {
                let needle_type = object_type_id(needle_ptr);
                if needle_type == TYPE_ID_STRING {
                    let needle_bytes = std::slice::from_raw_parts(
                        string_bytes(needle_ptr),
                        string_len(needle_ptr),
                    );
                    return MoltObject::from_bool(hay_bytes.ends_with(needle_bytes)).bits();
                }
            }
            // Tuple or non-str needle: delegate to the slice path, the single
            // source of truth for tuple-element validation (CPython raises
            // "tuple for endswith must only contain str, not <type>" on any
            // non-str element) and the non-str-needle TypeError. The fast loop
            // this replaced silently skipped non-str tuple elements, so
            // `"hi".endswith(("x", 1))` returned False instead of raising.
            let none_bits = MoltObject::none().bits();
            let false_bits = MoltObject::from_bool(false).bits();
            molt_string_endswith_slice_attached_body(
                _py,
                hay_bits,
                needle_bits,
                none_bits,
                none_bits,
                false_bits,
                false_bits,
            )
        }
    })
}

pub(crate) fn molt_string_startswith_slice_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
    has_start_bits: u64,
    has_end_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let needle = obj_from_bits(needle_bits);
        let has_start = to_i64(obj_from_bits(has_start_bits)).unwrap_or(0) != 0;
        let has_end = to_i64(obj_from_bits(has_end_bits)).unwrap_or(0) != 0;
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            // Compute is_ascii() ONCE to avoid redundant full-buffer scans.
            let hay_is_ascii = hay_bytes.is_ascii();
            let total_chars = if hay_is_ascii {
                hay_bytes.len() as i64
            } else {
                utf8_codepoint_count_cached(_py, hay_bytes, Some(hay_ptr as usize))
            };
            let (start, end, start_raw) =
                slice_bounds_from_args(_py, start_bits, end_bits, has_start, has_end, total_chars);
            if end < start {
                return MoltObject::from_bool(false).bits();
            }
            let (start_byte, end_byte) = if hay_is_ascii {
                (
                    (start as usize).min(hay_bytes.len()),
                    (end as usize).min(hay_bytes.len()),
                )
            } else {
                (
                    utf8_char_to_byte_index_cached(_py, hay_bytes, start, Some(hay_ptr as usize)),
                    utf8_char_to_byte_index_cached(_py, hay_bytes, end, Some(hay_ptr as usize))
                        .min(hay_bytes.len()),
                )
            };
            let slice = &hay_bytes[start_byte..end_byte];
            if let Some(needle_ptr) = needle.as_ptr() {
                let needle_type = object_type_id(needle_ptr);
                if needle_type == TYPE_ID_STRING {
                    let needle_bytes = std::slice::from_raw_parts(
                        string_bytes(needle_ptr),
                        string_len(needle_ptr),
                    );
                    let ok = slice_match(slice, needle_bytes, start_raw, total_chars, false);
                    return MoltObject::from_bool(ok).bits();
                }
                if needle_type == TYPE_ID_TUPLE {
                    let len = crate::object::seq_access::len(needle_ptr);
                    if len == 0 {
                        return MoltObject::from_bool(false).bits();
                    }
                    for idx in 0..len {
                        let Some(elem_bits) = crate::object::seq_access::item(needle_ptr, idx)
                        else {
                            return MoltObject::from_bool(false).bits();
                        };
                        let elem = obj_from_bits(elem_bits);
                        let elem_ptr = match elem.as_ptr() {
                            Some(ptr) => ptr,
                            None => {
                                let msg = format!(
                                    "tuple for startswith must only contain str, not {}",
                                    type_name(_py, elem)
                                );
                                return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                            }
                        };
                        if object_type_id(elem_ptr) != TYPE_ID_STRING {
                            let msg = format!(
                                "tuple for startswith must only contain str, not {}",
                                type_name(_py, elem)
                            );
                            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                        }
                        let needle_bytes = std::slice::from_raw_parts(
                            string_bytes(elem_ptr),
                            string_len(elem_ptr),
                        );
                        if slice_match(slice, needle_bytes, start_raw, total_chars, false) {
                            return MoltObject::from_bool(true).bits();
                        }
                    }
                    return MoltObject::from_bool(false).bits();
                }
            }
            let msg = format!(
                "startswith first arg must be str or a tuple of str, not {}",
                type_name(_py, needle)
            );
            raise_exception::<_>(_py, BuiltinExc::TypeError, &msg)
        }
    })
}

pub(crate) fn molt_string_endswith_slice_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
    has_start_bits: u64,
    has_end_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let needle = obj_from_bits(needle_bits);
        let has_start = to_i64(obj_from_bits(has_start_bits)).unwrap_or(0) != 0;
        let has_end = to_i64(obj_from_bits(has_end_bits)).unwrap_or(0) != 0;
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            // Compute is_ascii() ONCE to avoid redundant full-buffer scans.
            let hay_is_ascii = hay_bytes.is_ascii();
            let total_chars = if hay_is_ascii {
                hay_bytes.len() as i64
            } else {
                utf8_codepoint_count_cached(_py, hay_bytes, Some(hay_ptr as usize))
            };
            let (start, end, start_raw) =
                slice_bounds_from_args(_py, start_bits, end_bits, has_start, has_end, total_chars);
            if end < start {
                return MoltObject::from_bool(false).bits();
            }
            let (start_byte, end_byte) = if hay_is_ascii {
                (
                    (start as usize).min(hay_bytes.len()),
                    (end as usize).min(hay_bytes.len()),
                )
            } else {
                (
                    utf8_char_to_byte_index_cached(_py, hay_bytes, start, Some(hay_ptr as usize)),
                    utf8_char_to_byte_index_cached(_py, hay_bytes, end, Some(hay_ptr as usize))
                        .min(hay_bytes.len()),
                )
            };
            let slice = &hay_bytes[start_byte..end_byte];
            if let Some(needle_ptr) = needle.as_ptr() {
                let needle_type = object_type_id(needle_ptr);
                if needle_type == TYPE_ID_STRING {
                    let needle_bytes = std::slice::from_raw_parts(
                        string_bytes(needle_ptr),
                        string_len(needle_ptr),
                    );
                    let ok = slice_match(slice, needle_bytes, start_raw, total_chars, true);
                    return MoltObject::from_bool(ok).bits();
                }
                if needle_type == TYPE_ID_TUPLE {
                    let len = crate::object::seq_access::len(needle_ptr);
                    if len == 0 {
                        return MoltObject::from_bool(false).bits();
                    }
                    for idx in 0..len {
                        let Some(elem_bits) = crate::object::seq_access::item(needle_ptr, idx)
                        else {
                            return MoltObject::from_bool(false).bits();
                        };
                        let elem = obj_from_bits(elem_bits);
                        let elem_ptr = match elem.as_ptr() {
                            Some(ptr) => ptr,
                            None => {
                                let msg = format!(
                                    "tuple for endswith must only contain str, not {}",
                                    type_name(_py, elem)
                                );
                                return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                            }
                        };
                        if object_type_id(elem_ptr) != TYPE_ID_STRING {
                            let msg = format!(
                                "tuple for endswith must only contain str, not {}",
                                type_name(_py, elem)
                            );
                            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                        }
                        let needle_bytes = std::slice::from_raw_parts(
                            string_bytes(elem_ptr),
                            string_len(elem_ptr),
                        );
                        if slice_match(slice, needle_bytes, start_raw, total_chars, true) {
                            return MoltObject::from_bool(true).bits();
                        }
                    }
                    return MoltObject::from_bool(false).bits();
                }
            }
            let msg = format!(
                "endswith first arg must be str or a tuple of str, not {}",
                type_name(_py, needle)
            );
            raise_exception::<_>(_py, BuiltinExc::TypeError, &msg)
        }
    })
}

/// Argument-type TypeError message shared by the str substring methods
/// (count/find/index/rfind/rindex). CPython 3.13 prefixed the bare
/// "must be str, not <type>" form with "<method>() argument 1 "; 3.12 used the
/// bare form. Gated on the configured target version (default 3.12) so the
/// message matches the emulated CPython across 3.12/3.13/3.14 on every arch/OS.
fn str_sub_arg_type_msg(_py: &PyToken<'_>, method: NameId, needle: MoltObject) -> String {
    if crate::object::ops_sys::runtime_target_at_least(_py, 3, 13) {
        // CPython 3.13+ renders None as the value "None" rather than the type
        // name "NoneType" in this argument-type message; every other type uses
        // its name. (3.12's bare form keeps the type name "NoneType".)
        let rendered: String = if needle.is_none() {
            "None".to_string()
        } else {
            type_name(_py, needle).into_owned()
        };
        format!(
            "{}() argument 1 must be str, not {rendered}",
            method.as_str()
        )
    } else {
        format!("must be str, not {}", type_name(_py, needle))
    }
}

fn str_count_arg_type_msg(_py: &PyToken<'_>, needle: MoltObject) -> String {
    str_sub_arg_type_msg(_py, NameId::Count, needle)
}

pub(crate) fn molt_string_count_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let needle = obj_from_bits(needle_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let needle_ptr = match needle.as_ptr() {
                Some(ptr) => ptr,
                None => {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        &str_count_arg_type_msg(_py, needle),
                    );
                }
            };
            if object_type_id(needle_ptr) != TYPE_ID_STRING {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    &str_count_arg_type_msg(_py, needle),
                );
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            let needle_bytes =
                std::slice::from_raw_parts(string_bytes(needle_ptr), string_len(needle_ptr));
            let count = if needle_bytes.is_empty() {
                // For empty needle, count == len(str) + 1. Use len directly for ASCII.
                if hay_bytes.is_ascii() {
                    hay_bytes.len() as i64 + 1
                } else {
                    utf8_codepoint_count_cached(_py, hay_bytes, Some(hay_ptr as usize)) + 1
                }
            } else if let Some(cache) = utf8_count_cache_lookup(_py, hay_ptr as usize, needle_bytes)
            {
                cache.count
            } else {
                profile_hit(_py, &STRING_COUNT_CACHE_MISS_COUNT);
                let count = bytes_count_impl(hay_bytes, needle_bytes);
                utf8_count_cache_store(
                    _py,
                    hay_ptr as usize,
                    hay_bytes,
                    needle_bytes,
                    count,
                    Vec::new(),
                );
                count
            };
            MoltObject::from_int(count).bits()
        }
    })
}

pub(crate) fn molt_string_count_slice_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    start_bits: u64,
    end_bits: u64,
    has_start_bits: u64,
    has_end_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let needle = obj_from_bits(needle_bits);
        let has_start = to_i64(obj_from_bits(has_start_bits)).unwrap_or(0) != 0;
        let has_end = to_i64(obj_from_bits(has_end_bits)).unwrap_or(0) != 0;
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let needle_ptr = match needle.as_ptr() {
                Some(ptr) => ptr,
                None => {
                    let msg = format!("must be str, not {}", type_name(_py, needle));
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
            };
            if object_type_id(needle_ptr) != TYPE_ID_STRING {
                let msg = format!("must be str, not {}", type_name(_py, needle));
                return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            let needle_bytes =
                std::slice::from_raw_parts(string_bytes(needle_ptr), string_len(needle_ptr));
            // Compute is_ascii() ONCE to avoid redundant full-buffer scans.
            let hay_is_ascii = hay_bytes.is_ascii();
            let total_chars = if hay_is_ascii {
                hay_bytes.len() as i64
            } else {
                utf8_codepoint_count_cached(_py, hay_bytes, Some(hay_ptr as usize))
            };
            let (start, end, start_raw) =
                slice_bounds_from_args(_py, start_bits, end_bits, has_start, has_end, total_chars);
            if end < start {
                return MoltObject::from_int(0).bits();
            }
            if needle_bytes.is_empty() {
                if start_raw > total_chars {
                    return MoltObject::from_int(0).bits();
                }
                let count = end - start + 1;
                return MoltObject::from_int(count).bits();
            }
            let (start_byte, end_byte) = if hay_is_ascii {
                (
                    (start as usize).min(hay_bytes.len()),
                    (end as usize).min(hay_bytes.len()),
                )
            } else {
                (
                    utf8_char_to_byte_index_cached(_py, hay_bytes, start, Some(hay_ptr as usize)),
                    utf8_char_to_byte_index_cached(_py, hay_bytes, end, Some(hay_ptr as usize))
                        .min(hay_bytes.len()),
                )
            };
            if let Some(cache) = utf8_count_cache_lookup(_py, hay_ptr as usize, needle_bytes) {
                let cache =
                    utf8_count_cache_upgrade_prefix(_py, hay_ptr as usize, &cache, hay_bytes);
                let count = utf8_count_cache_count_slice(&cache, hay_bytes, start_byte, end_byte);
                return MoltObject::from_int(count).bits();
            }
            let slice = &hay_bytes[start_byte..end_byte];
            let count = bytes_count_impl(slice, needle_bytes);
            MoltObject::from_int(count).bits()
        }
    })
}

pub(crate) fn molt_string_join_attached_body(
    _py: &crate::PyToken<'_>,
    sep_bits: u64,
    items_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let sep = obj_from_bits(sep_bits);
        let sep_ptr = match sep.as_ptr() {
            Some(ptr) => ptr,
            None => return MoltObject::none().bits(),
        };
        unsafe {
            if object_type_id(sep_ptr) != TYPE_ID_STRING {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "join expects a str separator",
                );
            }
            let sep_bytes = std::slice::from_raw_parts(string_bytes(sep_ptr), string_len(sep_ptr));
            let Some(items) = crate::object::iterable::materialize_sequence(
                _py,
                items_bits,
                "can only join an iterable",
            ) else {
                return MoltObject::none().bits();
            };
            let items_ptr = obj_from_bits(items.bits()).as_ptr().unwrap();
            // An integer or bool list stores machine words, never a str.
            let items_type = object_type_id(items_ptr);
            if items_type == TYPE_ID_LIST_INT || items_type == TYPE_ID_LIST_BOOL {
                if list_len(items_ptr) == 0 {
                    let out = alloc_string(_py, &[]);
                    return if out.is_null() {
                        MoltObject::none().bits()
                    } else {
                        MoltObject::from_ptr(out).bits()
                    };
                }
                let found = if items_type == TYPE_ID_LIST_INT {
                    "int"
                } else {
                    "bool"
                };
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    &format!("sequence item 0: expected str instance, {found} found"),
                );
            }
            // Validation and copy run no item callback, so each reads the
            // items under one borrow of the sequence and takes no reference
            // to any item. The output is allocated between the two borrows;
            // the copy validates again and the join repeats if the sequence
            // changed in between.
            enum JoinScan {
                Sized {
                    count: usize,
                    total: usize,
                    all_same: bool,
                },
                Single(u64),
                NotStr {
                    index: usize,
                    item: u64,
                },
                TooLong,
            }
            let sep_len = sep_bytes.len();
            let as_str = |bits: u64| {
                obj_from_bits(bits)
                    .as_ptr()
                    .filter(|&ptr| object_type_id(ptr) == TYPE_ID_STRING)
            };
            loop {
                let scan = crate::object::seq_access::with_borrowed(items_ptr, |live| {
                    if let [only] = *live {
                        inc_ref_bits(_py, only);
                        return JoinScan::Single(only);
                    }
                    let first = live.first().copied().unwrap_or(0);
                    let mut total = 0usize;
                    let mut all_same = true;
                    for (index, &bits) in live.iter().enumerate() {
                        let Some(ptr) = as_str(bits) else {
                            inc_ref_bits(_py, bits);
                            return JoinScan::NotStr { index, item: bits };
                        };
                        let Some(next) = total
                            .checked_add(string_len(ptr))
                            .and_then(|n| n.checked_add(if index == 0 { 0 } else { sep_len }))
                            .filter(|&n| n <= isize::MAX as usize)
                        else {
                            return JoinScan::TooLong;
                        };
                        total = next;
                        all_same &= bits == first;
                    }
                    JoinScan::Sized {
                        count: live.len(),
                        total,
                        all_same,
                    }
                });
                let (count, total, all_same) = match scan {
                    JoinScan::Sized {
                        count,
                        total,
                        all_same,
                    } => (count, total, all_same),
                    JoinScan::Single(item) => {
                        if type_of_bits(_py, item) == builtin_classes(_py).str {
                            return item;
                        }
                        let Some(ptr) = as_str(item) else {
                            let message = format!(
                                "sequence item 0: expected str instance, {} found",
                                type_name(_py, obj_from_bits(item)),
                            );
                            dec_ref_bits(_py, item);
                            return raise_exception::<_>(_py, BuiltinExc::TypeError, &message);
                        };
                        // A str subclass joins to an exact str.
                        let out = alloc_string_nointern(
                            _py,
                            std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)),
                        );
                        dec_ref_bits(_py, item);
                        return if out.is_null() {
                            MoltObject::none().bits()
                        } else {
                            MoltObject::from_ptr(out).bits()
                        };
                    }
                    JoinScan::NotStr { index, item } => {
                        let message = format!(
                            "sequence item {index}: expected str instance, {} found",
                            type_name(_py, obj_from_bits(item)),
                        );
                        dec_ref_bits(_py, item);
                        return raise_exception::<_>(_py, BuiltinExc::TypeError, &message);
                    }
                    JoinScan::TooLong => {
                        return raise_exception(
                            _py,
                            BuiltinExc::OverflowError,
                            "join() result is too long",
                        );
                    }
                };
                let out_ptr = if total == 0 {
                    alloc_string(_py, &[])
                } else {
                    alloc_inline_bytes_with_len(_py, total, InlineBytesKind::String)
                };
                if out_ptr.is_null() {
                    return MoltObject::none().bits();
                }
                if total == 0 {
                    return MoltObject::from_ptr(out_ptr).bits();
                }
                let out = std::slice::from_raw_parts_mut(
                    super::layout::InlineBytesStorage::data(out_ptr),
                    total,
                );
                let copied = crate::object::seq_access::with_borrowed(items_ptr, |live| {
                    if live.len() != count {
                        return false;
                    }
                    if all_same && count > 1 {
                        // One item repeated: write `item`, then `sep item`
                        // once, then double that pattern to the end.
                        let first = live[0];
                        let Some(ptr) = as_str(first) else {
                            return false;
                        };
                        let item_len = string_len(ptr);
                        let pattern_len = sep_len + item_len;
                        if live.iter().any(|&bits| bits != first)
                            || item_len + pattern_len * (count - 1) != total
                        {
                            return false;
                        }
                        let item = std::slice::from_raw_parts(string_bytes(ptr), item_len);
                        out[..item_len].copy_from_slice(item);
                        let rest = &mut out[item_len..];
                        if rest.is_empty() {
                            return true;
                        }
                        rest[..sep_len].copy_from_slice(sep_bytes);
                        rest[sep_len..pattern_len].copy_from_slice(item);
                        let mut filled = pattern_len;
                        while filled < rest.len() {
                            let copy_len = (rest.len() - filled).min(filled);
                            rest.copy_within(..copy_len, filled);
                            filled += copy_len;
                        }
                        return true;
                    }
                    let mut cursor = 0usize;
                    for (index, &bits) in live.iter().enumerate() {
                        let Some(ptr) = as_str(bits) else {
                            return false;
                        };
                        let len = string_len(ptr);
                        let lead = if index == 0 { 0 } else { sep_len };
                        if total - cursor < lead + len {
                            return false;
                        }
                        out[cursor..cursor + lead].copy_from_slice(&sep_bytes[..lead]);
                        cursor += lead;
                        out[cursor..cursor + len]
                            .copy_from_slice(std::slice::from_raw_parts(string_bytes(ptr), len));
                        cursor += len;
                    }
                    cursor == total
                });
                let out_bits = MoltObject::from_ptr(out_ptr).bits();
                if copied {
                    return out_bits;
                }
                dec_ref_bits(_py, out_bits);
            }
        }
    })
}

#[path = "ops_string_format.rs"]
pub(crate) mod ops_string_format;
pub(crate) use ops_string_format::molt_string_format_attached_body;
pub use {
    ops_string_format::molt_string_format, ops_string_format::molt_string_format_map,
    ops_string_format::molt_string_format_method,
};

#[path = "ops_string_utf8.rs"]
mod ops_string_utf8;
pub(crate) use ops_string_utf8::utf8_char_to_byte_index_cached;
use ops_string_utf8::{
    utf8_byte_to_char_index_cached, utf8_count_cache_count_slice, utf8_count_cache_lookup,
    utf8_count_cache_store, utf8_count_cache_upgrade_prefix,
};
pub(crate) use ops_string_utf8::{utf8_cache_forget, utf8_codepoint_count_cached, wtf8_step};

#[path = "ops_string_split.rs"]
mod ops_string_split;
pub(crate) use ops_string_split::{explicit_split_field_args, split_field_bounds_at_index};
pub use {
    ops_string_split::molt_string_partition, ops_string_split::molt_string_rpartition,
    ops_string_split::molt_string_rsplit, ops_string_split::molt_string_rsplit_max,
    ops_string_split::molt_string_split, ops_string_split::molt_string_split_field,
    ops_string_split::molt_string_split_field_eq,
    ops_string_split::molt_string_split_field_eq_at_bounds,
    ops_string_split::molt_string_split_field_len,
    ops_string_split::molt_string_split_field_ord_at_bounds,
    ops_string_split::molt_string_split_field_span, ops_string_split::molt_string_split_max,
    ops_string_split::molt_string_split_validate, ops_string_split::molt_string_splitlines,
};

pub(crate) fn molt_string_replace_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    needle_bits: u64,
    replacement_bits: u64,
    count_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let needle = obj_from_bits(needle_bits);
        let replacement = obj_from_bits(replacement_bits);
        let count_err = format!(
            "'{}' object cannot be interpreted as an integer",
            type_name(_py, obj_from_bits(count_bits))
        );
        let count = index_i64_from_obj(_py, count_bits, &count_err);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        if let Some(hay_ptr) = hay.as_ptr() {
            unsafe {
                if object_type_id(hay_ptr) != TYPE_ID_STRING {
                    return MoltObject::none().bits();
                }
                let needle_ptr = match needle.as_ptr() {
                    Some(ptr) => ptr,
                    None => {
                        let msg = format!(
                            "replace() argument 1 must be str, not {}",
                            type_name(_py, needle)
                        );
                        return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                    }
                };
                if object_type_id(needle_ptr) != TYPE_ID_STRING {
                    let msg = format!(
                        "replace() argument 1 must be str, not {}",
                        type_name(_py, needle)
                    );
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
                let repl_ptr = match replacement.as_ptr() {
                    Some(ptr) => ptr,
                    None => {
                        let msg = format!(
                            "replace() argument 2 must be str, not {}",
                            type_name(_py, replacement)
                        );
                        return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                    }
                };
                if object_type_id(repl_ptr) != TYPE_ID_STRING {
                    let msg = format!(
                        "replace() argument 2 must be str, not {}",
                        type_name(_py, replacement)
                    );
                    return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                }
                let hay_bytes =
                    std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
                let needle_bytes =
                    std::slice::from_raw_parts(string_bytes(needle_ptr), string_len(needle_ptr));
                let repl_bytes =
                    std::slice::from_raw_parts(string_bytes(repl_ptr), string_len(repl_ptr));
                let out = match replace_string_impl(
                    _py,
                    hay_ptr,
                    hay_bytes,
                    needle_bytes,
                    repl_bytes,
                    count,
                ) {
                    Some(out) => out,
                    None => return MoltObject::none().bits(),
                };
                let ptr = alloc_string(_py, &out);
                if ptr.is_null() {
                    return MoltObject::none().bits();
                }
                return MoltObject::from_ptr(ptr).bits();
            }
        }
        MoltObject::none().bits()
    })
}

/// The Python codec registry owns codecs outside the primitive table.
/// Lookup and execution can run Python. No storage borrow crosses either call.
fn registered_text_encode(
    py: &PyToken<'_>,
    input: u64,
    encoding: u64,
    errors: u64,
    unknown: crate::object::ops::EncodeError,
) -> u64 {
    use crate::builtins::exceptions::ExceptionValue;
    use crate::builtins::modules::{ModuleImportOutcome, module_import_attempt};
    let none = MoltObject::none().bits();
    // Loading the package installs its search function. A program can also
    // have registered a codec directly without an encodings package.
    let mut registry = None;
    for module in [NameId::Encodings, NameId::Codecs] {
        let Some(bits) = module.owned_bits(py) else {
            return none;
        };
        let name = ExceptionValue::adopt(py, bits);
        match module_import_attempt(name.bits()) {
            Ok(ModuleImportOutcome::Imported(bits)) => {
                let value = ExceptionValue::adopt(py, bits);
                if module == NameId::Codecs {
                    registry = Some(value);
                }
            }
            Ok(ModuleImportOutcome::Missing { .. }) => {}
            Err(error) => return error,
        }
    }
    let Some(registry) = registry else {
        return unknown.raise(py, input);
    };
    let Some(bits) = NameId::GetEncoder.owned_bits(py) else {
        return none;
    };
    let name = ExceptionValue::adopt(py, bits);
    let lookup = ExceptionValue::adopt(
        py,
        molt_getattr_builtin_attached_body(py, registry.bits(), name.bits(), missing_bits(py)),
    );
    if exception_pending(py) {
        return none;
    }
    let encoder = ExceptionValue::adopt(py, unsafe { call_callable1(py, lookup.bits(), encoding) });
    if exception_pending(py) {
        return none;
    }
    let result = ExceptionValue::adopt(py, unsafe {
        if errors == missing_bits(py) {
            call_callable1(py, encoder.bits(), input)
        } else {
            call_callable2(py, encoder.bits(), input, errors)
        }
    });
    if exception_pending(py) {
        return none;
    }
    let first = obj_from_bits(result.bits())
        .as_ptr()
        .and_then(|ptr| unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| match items {
                [value, _] => Some(*value),
                _ => None,
            })
            .flatten()
        });
    let Some(value) = first else {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            "encoder must return a tuple (object, integer)",
        );
    };
    if !obj_from_bits(value)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_BYTES })
    {
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            "encoder did not return a bytes object",
        );
    }
    ExceptionValue::pin(py, value).into_bits()
}

pub(crate) fn molt_string_encode_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let encoding = match parse_codec_arg(_py, encoding_bits, "encode", "encoding", "utf-8")
            {
                Some(val) => val,
                None => return MoltObject::none().bits(),
            };
            let errors = match parse_codec_arg(_py, errors_bits, "encode", "errors", "strict") {
                Some(val) => val,
                None => return MoltObject::none().bits(),
            };
            let bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            let out = match encode_string_with_errors(bytes, &encoding, Some(&errors)) {
                Ok(bytes) => bytes,
                Err(error @ crate::object::ops::EncodeError::UnknownEncoding(_)) => {
                    return registered_text_encode(
                        _py,
                        hay_bits,
                        encoding_bits,
                        errors_bits,
                        error,
                    );
                }
                Err(error) => return error.raise(_py, hay_bits),
            };
            let ptr = alloc_bytes(_py, &out);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_string_lower_attached_body(_py: &crate::PyToken<'_>, hay_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            // Single-pass ASCII check + already-lowercase detection.
            // If all bytes are ASCII and already lowercase, return the
            // input with an inc_ref instead of allocating a copy.
            let mut is_ascii = true;
            let mut already_lower = true;
            for &b in hay_bytes {
                if b >= 0x80 {
                    is_ascii = false;
                    break;
                }
                if b.is_ascii_uppercase() {
                    already_lower = false;
                }
            }
            if is_ascii {
                if already_lower {
                    inc_ref_bits(_py, hay_bits);
                    return hay_bits;
                }
                // Allocate string object directly, then write SIMD-lowered
                // bytes into the data buffer -- avoids intermediate Vec alloc.
                let ptr =
                    alloc_inline_bytes_with_len(_py, hay_bytes.len(), InlineBytesKind::String);
                if ptr.is_null() {
                    return MoltObject::none().bits();
                }
                let data_ptr = super::layout::InlineBytesStorage::data(ptr);
                let out = std::slice::from_raw_parts_mut(data_ptr, hay_bytes.len());
                ascii_lower_into(hay_bytes, out);
                return MoltObject::from_ptr(ptr).bits();
            }
            let lowered = unicode_data(_py).transform(hay_bytes, CaseOperation::Lower);
            let ptr = alloc_string_nointern(_py, &lowered);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_string_casefold_attached_body(_py: &crate::PyToken<'_>, hay_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            let folded = unicode_data(_py).transform(hay_bytes, CaseOperation::Fold);
            let ptr = alloc_string(_py, &folded);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_string_upper_attached_body(_py: &crate::PyToken<'_>, hay_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            // Single-pass ASCII check + already-uppercase detection.
            let mut is_ascii = true;
            let mut already_upper = true;
            for &b in hay_bytes {
                if b >= 0x80 {
                    is_ascii = false;
                    break;
                }
                if b.is_ascii_lowercase() {
                    already_upper = false;
                }
            }
            if is_ascii {
                if already_upper {
                    inc_ref_bits(_py, hay_bits);
                    return hay_bits;
                }
                // Allocate string object directly, then write SIMD-uppered
                // bytes into the data buffer -- avoids intermediate Vec alloc.
                let ptr =
                    alloc_inline_bytes_with_len(_py, hay_bytes.len(), InlineBytesKind::String);
                if ptr.is_null() {
                    return MoltObject::none().bits();
                }
                let data_ptr = super::layout::InlineBytesStorage::data(ptr);
                let out = std::slice::from_raw_parts_mut(data_ptr, hay_bytes.len());
                ascii_upper_into(hay_bytes, out);
                return MoltObject::from_ptr(ptr).bits();
            }
            let uppered = unicode_data(_py).transform(hay_bytes, CaseOperation::Upper);
            let ptr = alloc_string_nointern(_py, &uppered);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_string_swapcase_attached_body(_py: &crate::PyToken<'_>, hay_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            // SIMD fast path: pure-ASCII strings use bulk XOR bit-5 swapcase
            if hay_bytes.is_ascii() {
                let buf = bytes_ascii_swapcase(hay_bytes);
                let ptr = alloc_string(_py, &buf);
                if ptr.is_null() {
                    return MoltObject::none().bits();
                }
                return MoltObject::from_ptr(ptr).bits();
            }
            let out = crate::object::ops::unicode_data_for_bytes(_py, hay_bytes)
                .transform(hay_bytes, CaseOperation::Swapcase);
            let ptr = alloc_string(_py, &out);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_string_capitalize_attached_body(_py: &crate::PyToken<'_>, hay_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            // SIMD fast path: pure-ASCII capitalize uses bytes_ascii_capitalize
            if hay_bytes.is_ascii() {
                let buf = bytes_ascii_capitalize(hay_bytes);
                let ptr = alloc_string(_py, &buf);
                if ptr.is_null() {
                    return MoltObject::none().bits();
                }
                return MoltObject::from_ptr(ptr).bits();
            }
            let out = crate::object::ops::unicode_data_for_bytes(_py, hay_bytes)
                .transform(hay_bytes, CaseOperation::Capitalize);
            let ptr = alloc_string(_py, &out);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_string_title_attached_body(_py: &crate::PyToken<'_>, hay_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let hay = obj_from_bits(hay_bits);
        let Some(hay_ptr) = hay.as_ptr() else {
            return MoltObject::none().bits();
        };
        unsafe {
            if object_type_id(hay_ptr) != TYPE_ID_STRING {
                return MoltObject::none().bits();
            }
            let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
            // ASCII fast path: if all bytes < 0x80, use SIMD-accelerated bytes_ascii_title
            if hay_bytes.iter().all(|&b| b < 0x80) {
                let titled = bytes_ascii_title(hay_bytes);
                let ptr = alloc_string(_py, &titled);
                if ptr.is_null() {
                    return MoltObject::none().bits();
                }
                return MoltObject::from_ptr(ptr).bits();
            }
            let out = crate::object::ops::unicode_data_for_bytes(_py, hay_bytes)
                .transform(hay_bytes, CaseOperation::Title);
            let ptr = alloc_string(_py, &out);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

include!("../attached_exports_generated/object/ops_string.rs");
