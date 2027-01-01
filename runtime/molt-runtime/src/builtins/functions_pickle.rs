use molt_obj_model::MoltObject;
use std::collections::HashMap;

use crate::{
    TYPE_ID_DICT, TYPE_ID_LIST, TYPE_ID_STRING, TYPE_ID_TUPLE, alloc_dict_with_pairs,
    alloc_list_with_capacity, alloc_string, alloc_tuple, builtin_classes, bytes_like_slice,
    call_callable0, call_callable1, call_callable2, call_callable3, dec_ref_bits,
    dict_get_in_place, exception_pending, format_obj, inc_ref_bits, is_truthy,
    molt_is_callable_attached_body, molt_iter_attached_body, obj_from_bits, object_class_bits,
    object_type_id, raise_exception, string_obj_to_owned, to_i64, type_of_bits,
};

fn alloc_string_bits(_py: &crate::PyToken<'_>, value: &str) -> Option<u64> {
    let ptr = alloc_string(_py, value.as_bytes());
    if ptr.is_null() {
        None
    } else {
        Some(MoltObject::from_ptr(ptr).bits())
    }
}

#[derive(Clone, Copy, Debug)]
enum PickleGlobal {
    CodecsEncode,
    Bytearray,
    Slice,
    Set,
    FrozenSet,
    List,
    Tuple,
    Dict,
}

/// Native pickle failures use the canonical module-owned hierarchy. Callback
/// failures remain pending and never pass through this constructor.
#[derive(Clone, Copy)]
pub(crate) enum PickleError {
    Pickling,
    Unpickling,
}

impl PickleError {
    fn raise(self, py: &crate::PyToken<'_>, message: &str) -> u64 {
        let kind = match self {
            Self::Pickling => crate::BuiltinExc::PicklingError,
            Self::Unpickling => crate::BuiltinExc::UnpicklingError,
        };
        raise_exception::<u64>(py, kind, message)
    }
}

fn pickle_decode_latin1(input: &[u8]) -> String {
    input.iter().map(|&b| char::from(b)).collect()
}

fn pickle_parse_string_literal(text: &str) -> Result<String, &'static str> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 2 {
        return Err("pickle.loads: invalid string literal");
    }
    let quote = chars[0];
    if (quote != '\'' && quote != '"') || chars[chars.len() - 1] != quote {
        return Err("pickle.loads: invalid string literal");
    }
    let mut out = String::new();
    let mut idx = 1usize;
    let end = chars.len() - 1;
    while idx < end {
        let ch = chars[idx];
        if ch != '\\' {
            out.push(ch);
            idx += 1;
            continue;
        }
        idx += 1;
        if idx >= end {
            return Err("pickle.loads: invalid escape sequence");
        }
        let esc = chars[idx];
        idx += 1;
        match esc {
            'a' => out.push('\u{0007}'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000c}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\u{000b}'),
            '\\' | '\'' | '"' => out.push(esc),
            'x' => {
                if idx + 2 > end {
                    return Err("pickle.loads: invalid hex escape");
                }
                let hex_text: String = chars[idx..idx + 2].iter().collect();
                let Ok(value) = u32::from_str_radix(&hex_text, 16) else {
                    return Err("pickle.loads: invalid hex escape");
                };
                let Some(decoded) = char::from_u32(value) else {
                    return Err("pickle.loads: invalid hex escape");
                };
                out.push(decoded);
                idx += 2;
            }
            'u' => {
                if idx + 4 > end {
                    return Err("pickle.loads: invalid unicode escape");
                }
                let hex_text: String = chars[idx..idx + 4].iter().collect();
                let Ok(value) = u32::from_str_radix(&hex_text, 16) else {
                    return Err("pickle.loads: invalid unicode escape");
                };
                let Some(decoded) = char::from_u32(value) else {
                    return Err("pickle.loads: invalid unicode escape");
                };
                out.push(decoded);
                idx += 4;
            }
            'U' => {
                if idx + 8 > end {
                    return Err("pickle.loads: invalid unicode escape");
                }
                let hex_text: String = chars[idx..idx + 8].iter().collect();
                let Ok(value) = u32::from_str_radix(&hex_text, 16) else {
                    return Err("pickle.loads: invalid unicode escape");
                };
                let Some(decoded) = char::from_u32(value) else {
                    return Err("pickle.loads: invalid unicode escape");
                };
                out.push(decoded);
                idx += 8;
            }
            '0'..='7' => {
                let mut octal = String::new();
                octal.push(esc);
                let limit = (idx + 2).min(end);
                while idx < limit && matches!(chars[idx], '0'..='7') {
                    octal.push(chars[idx]);
                    idx += 1;
                }
                let Ok(value) = u32::from_str_radix(&octal, 8) else {
                    return Err("pickle.loads: invalid escape sequence");
                };
                let Some(decoded) = char::from_u32(value) else {
                    return Err("pickle.loads: invalid escape sequence");
                };
                out.push(decoded);
            }
            _ => return Err("pickle.loads: invalid escape sequence"),
        }
    }
    Ok(out)
}

fn pickle_parse_int_bits(_py: &crate::PyToken<'_>, text: &str) -> Result<u64, u64> {
    if let Ok(value) = text.parse::<i64>() {
        return Ok(MoltObject::from_int(value).bits());
    }
    let Some(text_bits) = alloc_string_bits(_py, text) else {
        return Err(MoltObject::none().bits());
    };
    let out_bits = unsafe { call_callable1(_py, builtin_classes(_py).int, text_bits) };
    dec_ref_bits(_py, text_bits);
    if exception_pending(_py) {
        Err(MoltObject::none().bits())
    } else {
        Ok(out_bits)
    }
}

fn pickle_parse_long_line_bits(_py: &crate::PyToken<'_>, text: &str) -> Result<u64, u64> {
    let trimmed = text.trim_end_matches(['L', 'l']);
    let Some(text_bits) = alloc_string_bits(_py, trimmed) else {
        return Err(MoltObject::none().bits());
    };
    let out_bits = unsafe { call_callable1(_py, builtin_classes(_py).int, text_bits) };
    dec_ref_bits(_py, text_bits);
    if exception_pending(_py) {
        Err(MoltObject::none().bits())
    } else {
        Ok(out_bits)
    }
}

fn pickle_parse_float_bits(_py: &crate::PyToken<'_>, text: &str) -> Result<u64, u64> {
    let Some(text_bits) = alloc_string_bits(_py, text) else {
        return Err(MoltObject::none().bits());
    };
    let out_bits = unsafe { call_callable1(_py, builtin_classes(_py).float, text_bits) };
    dec_ref_bits(_py, text_bits);
    if exception_pending(_py) {
        Err(MoltObject::none().bits())
    } else {
        Ok(out_bits)
    }
}

impl PickleGlobal {
    fn wire_parts(self) -> (&'static str, crate::NameId) {
        use crate::NameId;
        let name = match self {
            Self::CodecsEncode => return ("_codecs", NameId::Encode),
            Self::Bytearray => NameId::Bytearray,
            Self::Slice => NameId::Slice,
            Self::Set => NameId::Set,
            Self::FrozenSet => NameId::Frozenset,
            Self::List => NameId::List,
            Self::Tuple => NameId::Tuple,
            Self::Dict => NameId::Dict,
        };
        (NameId::Builtins.as_str(), name)
    }
}

fn pickle_resolve_global(module: &str, name: &str) -> Option<PickleGlobal> {
    use crate::NameId;
    let name = name.as_bytes();
    match module {
        "_codecs" => {
            (name == NameId::Encode.as_c_str().to_bytes()).then_some(PickleGlobal::CodecsEncode)
        }
        "builtins" | "__builtin__" => match NameId::from_bytes(name)? {
            NameId::Bytearray => Some(PickleGlobal::Bytearray),
            NameId::Slice => Some(PickleGlobal::Slice),
            NameId::Set => Some(PickleGlobal::Set),
            NameId::Frozenset => Some(PickleGlobal::FrozenSet),
            NameId::List => Some(PickleGlobal::List),
            NameId::Tuple => Some(PickleGlobal::Tuple),
            NameId::Dict => Some(PickleGlobal::Dict),
            _ => None,
        },
        _ => None,
    }
}

fn pickle_global_callable_bits(_py: &crate::PyToken<'_>, global: PickleGlobal) -> Result<u64, u64> {
    match global {
        PickleGlobal::CodecsEncode => Err(PickleError::Unpickling.raise(
            _py,
            "pickle.loads: _codecs.encode cannot be materialized as a standalone callable",
        )),
        PickleGlobal::Bytearray => Ok(builtin_classes(_py).bytearray),
        PickleGlobal::Slice => Ok(builtin_classes(_py).slice),
        PickleGlobal::Set => Ok(builtin_classes(_py).set),
        PickleGlobal::FrozenSet => Ok(builtin_classes(_py).frozenset),
        PickleGlobal::List => Ok(builtin_classes(_py).list),
        PickleGlobal::Tuple => Ok(builtin_classes(_py).tuple),
        PickleGlobal::Dict => Ok(builtin_classes(_py).dict),
    }
}

fn pickle_call_with_args(_py: &crate::PyToken<'_>, callable_bits: u64, args: &[u64]) -> u64 {
    match args.len() {
        0 => unsafe { call_callable0(_py, callable_bits) },
        1 => unsafe { call_callable1(_py, callable_bits, args[0]) },
        2 => unsafe { call_callable2(_py, callable_bits, args[0], args[1]) },
        3 => unsafe { call_callable3(_py, callable_bits, args[0], args[1], args[2]) },
        _ => {
            let builder_bits = crate::molt_callargs_new_attached_body(_py, args.len() as u64, 0);
            for &arg_bits in args {
                let _ = unsafe {
                    crate::molt_callargs_push_pos_attached_body(_py, builder_bits, arg_bits)
                };
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
            }
            crate::molt_call_bind_attached_body(_py, callable_bits, builder_bits)
        }
    }
}

fn pickle_encode_text(_py: &crate::PyToken<'_>, text: &str, encoding: &str) -> Result<u64, u64> {
    let normalized = encoding.to_ascii_lowercase();
    let bytes: Vec<u8> = match normalized.as_str() {
        "utf-8" | "utf8" => text.as_bytes().to_vec(),
        "latin1" | "latin-1" => {
            let mut out: Vec<u8> = Vec::with_capacity(text.chars().count());
            for ch in text.chars() {
                let code = ch as u32;
                if code > 0xff {
                    return Err(PickleError::Unpickling.raise(
                        _py,
                        "pickle.loads: latin1 encoding failed for _codecs.encode payload",
                    ));
                }
                out.push(code as u8);
            }
            out
        }
        "ascii" => {
            let mut out: Vec<u8> = Vec::with_capacity(text.chars().count());
            for ch in text.chars() {
                let code = ch as u32;
                if code > 0x7f {
                    return Err(PickleError::Unpickling.raise(
                        _py,
                        "pickle.loads: ascii encoding failed for _codecs.encode payload",
                    ));
                }
                out.push(code as u8);
            }
            out
        }
        _ => {
            let message = format!(
                "pickle.loads: unsupported encoding {:?} for _codecs.encode",
                encoding
            );
            return Err(PickleError::Unpickling.raise(_py, &message));
        }
    };
    let out_ptr = crate::alloc_bytes(_py, &bytes);
    if out_ptr.is_null() {
        Err(MoltObject::none().bits())
    } else {
        Ok(MoltObject::from_ptr(out_ptr).bits())
    }
}

mod protocol01;
pub(crate) use protocol01::molt_pickle_dumps_protocol01_attached_body;
pub use {protocol01::molt_pickle_dumps_protocol01, protocol01::molt_pickle_loads_protocol01};
mod binary;
#[cfg(test)]
pub(crate) use binary::pickle_apply_build;
pub(crate) use binary::pickle_resolve_global_bits;
pub(crate) use binary::{pickle_vm_append_items, pickle_vm_setitems};
pub use {
    binary::molt_multiprocessing_codec_dumps, binary::molt_multiprocessing_codec_loads,
    binary::molt_pickle_dumps_core, binary::molt_pickle_loads_core,
};

/// A string-valued reducer names an existing global. Validate object identity
/// before either wire encoder emits that reference.
fn pickle_reduced_global_module(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    global_name: &str,
) -> Result<(u64, String), u64> {
    let none = MoltObject::none().bits();
    if global_name.split('.').any(|part| part == "<locals>") {
        return Err(PickleError::Pickling.raise(_py, "Can't pickle local object"));
    }
    let module_bits =
        match binary::pickle_attr_optional(_py, obj_bits, crate::NameId::DunderModule)? {
            Some(bits) if bits != none => bits,
            _ => alloc_string_bits(_py, crate::NameId::DunderMain.as_str()).ok_or(none)?,
        };
    let Some(module_name) = string_obj_to_owned(obj_from_bits(module_bits)) else {
        dec_ref_bits(_py, module_bits);
        return Err(PickleError::Pickling.raise(_py, "__reduce__ must return a string or tuple"));
    };
    let resolved_bits = match binary::pickle_resolve_qualified_global_bits(
        _py,
        module_name.as_str(),
        global_name,
    ) {
        Ok(bits) => bits,
        Err(err_bits) => {
            dec_ref_bits(_py, module_bits);
            return Err(pickle_global_lookup_error(
                _py,
                err_bits,
                &module_name,
                global_name,
            ));
        }
    };
    let matches = resolved_bits == obj_bits;
    if !obj_from_bits(resolved_bits).is_none() {
        dec_ref_bits(_py, resolved_bits);
    }
    if !matches {
        dec_ref_bits(_py, module_bits);
        let Some(repr) = crate::object::ops_convert::repr_text(_py, obj_bits) else {
            return Err(MoltObject::none().bits());
        };
        let msg = format!(
            "Can't pickle {repr}: it's not the same object as {}.{}",
            module_name, global_name
        );
        return Err(PickleError::Pickling.raise(_py, &msg));
    }
    Ok((module_bits, module_name))
}

fn pickle_global_lookup_error(
    py: &crate::PyToken<'_>,
    fallback: u64,
    module: &str,
    name: &str,
) -> u64 {
    use crate::BuiltinExc;
    use crate::builtins::exceptions::{chain_exception_context, exception_matches_kind};

    let previous = crate::molt_exception_last_pending_attached_body(py);
    let _previous_owner =
        unsafe { molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), previous) };
    if ![
        BuiltinExc::AttributeError,
        BuiltinExc::ImportError,
        BuiltinExc::ValueError,
    ]
    .into_iter()
    .any(|kind| exception_matches_kind(py, previous, kind))
    {
        return fallback;
    }
    crate::molt_exception_clear_attached_body(py);
    let error = PickleError::Pickling.raise(py, &format!("Can't pickle object at {module}.{name}"));
    let selected = crate::molt_exception_last_pending_attached_body(py);
    if !obj_from_bits(selected).is_none() {
        chain_exception_context(py, selected, previous);
        dec_ref_bits(py, selected);
    }
    error
}
