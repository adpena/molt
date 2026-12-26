//! Binary remainder uses the shared percent parser and ASCII numeric renderer.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ByteStorage {
    Bytes,
    Bytearray,
}

pub(super) fn storage_kind(bits: u64) -> Option<ByteStorage> {
    let ptr = obj_from_bits(bits).as_ptr()?;
    match unsafe { object_type_id(ptr) } {
        TYPE_ID_BYTES => Some(ByteStorage::Bytes),
        TYPE_ID_BYTEARRAY => Some(ByteStorage::Bytearray),
        TYPE_ID_FOREIGN => {
            let object = percent_native(bits)?;
            if unsafe { strings::PyBytes_Check(object) } != 0 {
                Some(ByteStorage::Bytes)
            } else if unsafe { strings::PyByteArray_Check(object) } != 0 {
                Some(ByteStorage::Bytearray)
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(in crate::object::ops_arith) fn format_receiver(
    py: &PyToken<'_>,
    receiver: u64,
    args: u64,
    bytearray: bool,
) -> u64 {
    let none = MoltObject::none().bits();
    let Some(ptr) = obj_from_bits(receiver).as_ptr() else {
        return crate::builtins::methods::not_implemented_bits(py);
    };
    let expected = if bytearray {
        TYPE_ID_BYTEARRAY
    } else {
        TYPE_ID_BYTES
    };
    if unsafe { object_type_id(ptr) } != expected {
        return crate::builtins::methods::not_implemented_bits(py);
    }
    // In-place writes to an exported bytearray remain visible to later fields.
    // The counted export prevents a callback from resizing the format storage.
    inc_ref_bits(py, receiver);
    let owner = PtrDropGuard::new(py, ptr);
    let result = if bytearray {
        let export =
            unsafe { crate::object::buffer_exports::ScopedBuffer::physical_byte_storage(py, ptr) };
        match export {
            Ok(export) => percent_format_impl(py, PercentSource::Bytearray(&export), args),
            Err(error) => return error.raise(py, "bytearray format buffer"),
        }
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(bytes_data(ptr), bytes_len(ptr)) };
        percent_format_impl(py, PercentSource::Bytes(bytes), args)
    };
    drop(owner);
    let Some(out) = result else {
        return none;
    };
    let data = match out.into_bytes_result(py) {
        Ok(data) => data,
        Err(error) => return error.raise(py),
    };
    let result = if bytearray {
        alloc_bytearray(py, &data)
    } else {
        alloc_bytes(py, &data)
    };
    if result.is_null() {
        none
    } else {
        MoltObject::from_ptr(result).bits()
    }
}

fn with_physical_bytes<T>(
    py: &PyToken<'_>,
    bits: u64,
    storage: ByteStorage,
    read: impl FnOnce(&[u8]) -> T,
) -> Option<T> {
    let ptr = obj_from_bits(bits).as_ptr()?;
    let Some(native) = percent_native(bits) else {
        let data = unsafe { std::slice::from_raw_parts(bytes_data(ptr), bytes_len(ptr)) };
        return Some(read(data));
    };
    let output = match storage {
        ByteStorage::Bytes => unsafe { typeobj::with_declaring_bytes(native, read) },
        ByteStorage::Bytearray => {
            let len = unsafe { strings::PyByteArray_Size(native) };
            let data = if len >= 0 {
                unsafe { strings::PyByteArray_AsString(native) }
            } else {
                std::ptr::null_mut()
            };
            if data.is_null() {
                None
            } else {
                Some(read(unsafe {
                    std::slice::from_raw_parts(data.cast(), len as usize)
                }))
            }
        }
    };
    if output.is_none() {
        percent_native_failed(py, "native percent-format byte storage");
    }
    output
}

fn copy_bytes(
    py: &PyToken<'_>,
    bits: u64,
    storage: ByteStorage,
    precision: Option<usize>,
) -> Option<Vec<u8>> {
    match with_physical_bytes(py, bits, storage, |data| {
        let mut output = Vec::new();
        let count = precision.unwrap_or(data.len()).min(data.len());
        crate::object::ops_format::append_format_bytes(&mut output, &data[..count])?;
        Ok::<_, crate::object::ops_format::FormatError>(output)
    })? {
        Ok(output) => Some(output),
        Err(error) => error.raise(py),
    }
}

fn bytes_conversion(
    py: &PyToken<'_>,
    value: u64,
    precision: Option<usize>,
    label: PercentArgLabel<'_>,
) -> Option<Vec<u8>> {
    if let Some(storage) = storage_kind(value) {
        return copy_bytes(py, value, storage, precision);
    }
    if let Some(method) = unsafe {
        crate::builtins::attr::lookup_special_method(py, value, crate::NameId::DunderBytes)
            .into_result()
    }
    .ok()?
    {
        let result = unsafe { call_callable0(py, method) };
        dec_ref_bits(py, method);
        let owner = obj_from_bits(result)
            .as_ptr()
            .map(|ptr| PtrDropGuard::new(py, ptr));
        if exception_pending(py) {
            return None;
        }
        if storage_kind(result) != Some(ByteStorage::Bytes) {
            let message = crate::builtins::classes::slot_result_type_error(
                py,
                molt_cpython_abi::slot_result::SlotResult::Bytes,
                value,
                result,
            );
            return percent_raise_bytes(py, BuiltinExc::TypeError, &[&message]);
        }
        let data = copy_bytes(py, result, ByteStorage::Bytes, precision);
        drop(owner);
        return data;
    }
    match crate::object::buffer_exports::supports_buffer(py, value) {
        Ok(true) => {
            return crate::object::ops_bytes::byte_buffer(py, value).map(|(bytes, _)| bytes);
        }
        Ok(false) => {}
        Err(error) => {
            error.raise(py, "percent format buffer admission");
            return None;
        }
    }
    let base = b"%b requires a bytes-like object, or an object that implements __bytes__, not ";
    if percent_modern(py) {
        let name = percent_qualified_type_name(py, value);
        return percent_raise_bytes(py, BuiltinExc::TypeError, &[&label.prefix(py), base, &name]);
    }
    let name = object_type_name(py, TypeNameForm::TpName100, value);
    percent_raise_bytes(
        py,
        BuiltinExc::TypeError,
        &[base, b"'", name.as_bytes(), b"'"],
    )
}

fn format_bytes(
    py: &PyToken<'_>,
    mut data: Vec<u8>,
    width: Option<usize>,
    precision: Option<usize>,
    flags: PercentFormatFlags,
) -> Option<FormatOutput> {
    if let Some(limit) = precision {
        data.truncate(limit);
    }
    let width = width.unwrap_or(0);
    if width > data.len() {
        let len = data.len();
        if data.try_reserve_exact(width - len).is_err() {
            return raise_exception(py, BuiltinExc::MemoryError, "");
        }
        data.resize(width, b' ');
        if !flags.left_adjust {
            data.rotate_right(width - len);
        }
    }
    Some(data.into())
}

pub(super) fn payload(
    py: &PyToken<'_>,
    value: u64,
    width: Option<usize>,
    precision: Option<usize>,
    flags: PercentFormatFlags,
    label: PercentArgLabel<'_>,
) -> Option<FormatOutput> {
    format_bytes(
        py,
        bytes_conversion(py, value, precision, label)?,
        width,
        precision,
        flags,
    )
}

pub(super) fn ascii(
    py: &PyToken<'_>,
    value: u64,
    width: Option<usize>,
    precision: Option<usize>,
    flags: PercentFormatFlags,
) -> Option<FormatOutput> {
    let rendered = molt_ascii_from_obj_attached_body(py, value);
    let text = match FormatOutput::OwnedString(rendered).into_bytes_result(py) {
        Ok(bytes) => bytes,
        Err(error) => return error.raise(py),
    };
    format_bytes(py, text, width, precision, flags)
}

pub(super) fn repr_key(py: &PyToken<'_>, key: &[u8]) -> Option<Vec<u8>> {
    let ptr = alloc_bytes(py, key);
    if ptr.is_null() {
        return None;
    }
    let owner = PtrDropGuard::new(py, ptr);
    let output = format_obj_output(py, MoltObject::from_ptr(ptr));
    let result = match output.into_bytes_result(py) {
        Ok(bytes) => Some(bytes),
        Err(error) => error.raise(py),
    };
    drop(owner);
    result
}

fn character_type_error(
    py: &PyToken<'_>,
    value: u64,
    label: PercentArgLabel<'_>,
    byte_sequence: Option<(ByteStorage, usize)>,
) -> Option<FormatOutput> {
    let base = b"%c requires an integer in range(256) or a single byte";
    let modern = percent_modern(py);
    let prefix = if modern { label.prefix(py) } else { Vec::new() };
    if crate::object::ops_sys::runtime_target_at_least(py, 3, 14)
        && let Some((kind, len)) = byte_sequence
    {
        let name = match kind {
            ByteStorage::Bytes => "bytes",
            ByteStorage::Bytearray => "bytearray",
        };
        let detail = format!(", not a {name} object of length {len}");
        return percent_raise_bytes(
            py,
            BuiltinExc::TypeError,
            &[&prefix, base, detail.as_bytes()],
        );
    }
    if modern {
        let name = percent_qualified_type_name(py, value);
        return percent_raise_bytes(
            py,
            BuiltinExc::TypeError,
            &[&prefix, base, b", not ", &name],
        );
    }
    percent_raise_bytes(py, BuiltinExc::TypeError, &[base])
}

pub(super) fn character(
    py: &PyToken<'_>,
    value: u64,
    width: Option<usize>,
    flags: PercentFormatFlags,
    label: PercentArgLabel<'_>,
) -> Option<FormatOutput> {
    if let Some(kind) = storage_kind(value) {
        let byte = with_physical_bytes(py, value, kind, |data| {
            <&[u8; 1]>::try_from(data)
                .map(|byte| byte[0])
                .map_err(|_| data.len())
        })?;
        return match byte {
            Ok(byte) => format_bytes(py, vec![byte], width, None, flags),
            Err(len) => character_type_error(py, value, label, Some((kind, len))),
        };
    }
    let Some(index) = crate::builtins::numbers::index_from_number_protocol(py, value) else {
        if exception_pending(py) {
            return None;
        }
        return character_type_error(py, value, label, None);
    };
    let index_owner = obj_from_bits(index)
        .as_ptr()
        .map(|ptr| PtrDropGuard::new(py, ptr));
    let byte = if crate::builtins::numbers::index_integral_payload_bits(index).is_some() {
        crate::builtins::numbers::index_i64_integral_bits(index)
            .and_then(|value| u8::try_from(value).ok())
    } else {
        crate::builtins::numbers::index_bigint_from_obj(py, index, "expected an integer")?.to_u8()
    };
    drop(index_owner);
    let Some(byte) = byte else {
        if percent_modern(py) {
            return percent_raise_bytes(
                py,
                BuiltinExc::OverflowError,
                &[&label.prefix(py), b"%c argument not in range(256)"],
            );
        }
        return raise_exception(py, BuiltinExc::OverflowError, "%c arg not in range(256)");
    };
    format_bytes(py, vec![byte], width, None, flags)
}

pub(super) fn unsupported(
    py: &PyToken<'_>,
    field_start: usize,
    offset: usize,
    byte: u8,
) -> Option<FormatOutput> {
    let message = if percent_modern(py) {
        if byte.is_ascii_alphabetic() {
            format!(
                "unsupported format %{} at position {field_start}",
                char::from(byte)
            )
        } else if byte == b'\'' {
            format!(
                "stray % at position {field_start} or unexpected format character \"'\" at position {offset}"
            )
        } else if (32..127).contains(&byte) {
            format!(
                "stray % at position {field_start} or unexpected format character '{}' at position {offset}",
                char::from(byte)
            )
        } else {
            format!(
                "stray % at position {field_start} or unexpected format character with code 0x{byte:02x} at position {offset}"
            )
        }
    } else {
        if !byte.is_ascii() {
            return raise_exception(
                py,
                BuiltinExc::OverflowError,
                "character argument not in range(0x110000)",
            );
        }
        format!(
            "unsupported format character '{}' (0x{byte:x}) at index {offset}",
            char::from(byte)
        )
    };
    raise_exception(py, BuiltinExc::ValueError, &message)
}
