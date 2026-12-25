//! The conversion functions of the `_codecs` module (Modules/_codecsmodule.c).
//! Every one returns `(object, length consumed)`.

use crate::builtins::codec_registry::{name_argument, text_object};
use crate::builtins::exceptions::ExceptionValue;
use crate::object::buffer_exports::ScopedBuffer;
use crate::object::ops_encoding::{
    DecodeTextError, EncodeError, EncodingKind, Endian, encode_text_kind, encode_utf7,
    native_endian,
};
use crate::object::text_codec::{
    self as text_codec, Decoder, Encoder, Errors, Pending, RawUnicodeEscape, UnicodeEscape, Utf7,
    Utf8, Utf16, Utf32,
};
use crate::*;
use molt_obj_model::text_storage::code_points;
use molt_stdlib_text::codec_registry::PYTHON_ENCODING_ALIASES;

pub(crate) fn molt_encodings_aliases_map_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let mut pairs = Vec::with_capacity(PYTHON_ENCODING_ALIASES.len() * 2);
        for entry in PYTHON_ENCODING_ALIASES {
            let alias_ptr = alloc_string(_py, entry.alias.as_bytes());
            if alias_ptr.is_null() {
                return MoltObject::none().bits();
            }
            let canonical_ptr = alloc_string(_py, entry.module.as_bytes());
            if canonical_ptr.is_null() {
                return MoltObject::none().bits();
            }
            pairs.push(MoltObject::from_ptr(alias_ptr).bits());
            pairs.push(MoltObject::from_ptr(canonical_ptr).bits());
        }
        let dict_ptr = alloc_dict_with_pairs(_py, &pairs);
        if dict_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(dict_ptr).bits()
    })
}

/// The `(object, length)` pair that every codec function returns.
pub(super) fn codec_result(py: &PyToken<'_>, result_bits: u64, consumed: usize) -> u64 {
    let result = ExceptionValue::adopt(py, result_bits);
    let count_bits = crate::builtins::numbers::int_bits_from_i64(py, consumed as i64);
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    let count = ExceptionValue::adopt(py, count_bits);
    let tuple = alloc_tuple(py, &[result.bits(), count.bits()]);
    if tuple.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(tuple).bits()
}

pub(super) fn bytes_result(py: &PyToken<'_>, bytes: &[u8], consumed: usize) -> u64 {
    let ptr = alloc_bytes(py, bytes);
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    codec_result(py, MoltObject::from_ptr(ptr).bits(), consumed)
}

pub(super) fn text_result(py: &PyToken<'_>, text: &[u8], consumed: usize) -> u64 {
    match text_object(py, text) {
        Ok(text) => codec_result(py, text.into_bits(), consumed),
        Err(Pending) => MoltObject::none().bits(),
    }
}

/// The optional `errors` argument, second in every conversion function.
pub(super) fn errors_argument(
    py: &PyToken<'_>,
    function: NameId,
    bits: u64,
) -> Result<Option<String>, Pending> {
    if obj_from_bits(bits).is_none() {
        return Ok(None);
    }
    let label = format!("{}() argument 2", function.as_str());
    name_argument(py, bits, &label, "str or None").map(Some)
}

fn errors_or_strict(errors: Option<&str>) -> &str {
    errors.unwrap_or("strict")
}

fn buffer<'a, 'py>(py: &'a PyToken<'py>, object: u64) -> Result<ScopedBuffer<'a, 'py>, Pending> {
    ScopedBuffer::simple(py, object).map_err(|error| {
        let found = type_name(py, obj_from_bits(object));
        error.raise(
            py,
            &format!("a bytes-like object is required, not '{found}'"),
        );
        Pending
    })
}

/// Bytes of a buffer, or the UTF-8 form of a string that has one.
fn with_text_or_buffer<T>(
    py: &PyToken<'_>,
    object: u64,
    read: impl FnOnce(&[u8]) -> Result<T, Pending>,
) -> Result<T, Pending> {
    let mut read = Some(read);
    let text = unsafe {
        crate::object::ops_format::with_string_bytes(obj_from_bits(object), |text| {
            encode_text_kind(text, EncodingKind::Utf8, None)
        })
    };
    let read = read.take().expect("the reader runs once");
    match text {
        Some(Ok(text)) => read(&text),
        Some(Err(error)) => {
            error.raise::<()>(py, object);
            Err(Pending)
        }
        None => read(buffer(py, object)?.as_slice()),
    }
}

fn truth(py: &PyToken<'_>, bits: u64) -> Result<bool, Pending> {
    crate::object::ops::truth_value(py, obj_from_bits(bits)).map_err(|()| Pending)
}

fn byte_order(py: &PyToken<'_>, bits: u64) -> Result<i32, Pending> {
    crate::builtins::numbers::index_c_int_from_obj(py, bits).ok_or(Pending)
}

fn or_none(result: Result<u64, Pending>) -> u64 {
    result.unwrap_or_else(|Pending| MoltObject::none().bits())
}

/// Run one stateful decoder. Without `last`, its incomplete tail stays with
/// the caller.
fn decode_with<D: Decoder>(
    py: &PyToken<'_>,
    decoder: &mut D,
    errors: Option<&str>,
    input: &[u8],
    at: usize,
    last: bool,
) -> Result<(Vec<u8>, usize), Pending> {
    let errors = Errors::python(py, errors_or_strict(errors), None);
    text_codec::decode(decoder, errors, input, at, last).map_err(|error| {
        error.raise::<()>(py, input);
        Pending
    })
}

fn decode_buffer(
    py: &PyToken<'_>,
    function: NameId,
    data: u64,
    errors: u64,
    last: u64,
    mut decoder: impl Decoder,
) -> u64 {
    or_none((|| {
        let input = buffer(py, data)?;
        let errors = errors_argument(py, function, errors)?;
        let last = truth(py, last)?;
        let (text, consumed) = decode_with(
            py,
            &mut decoder,
            errors.as_deref(),
            input.as_slice(),
            0,
            last,
        )?;
        Ok(text_result(py, &text, consumed))
    })())
}

/// The byte order and start of marked input. `order` is the caller's request
/// and the answer keeps it when the input has no mark.
fn marked_order(order: i32, mark: Option<(Endian, usize)>) -> (Endian, usize, i32) {
    match (order, mark) {
        (0, Some((Endian::Little, width))) => (Endian::Little, width, -1),
        (0, Some((Endian::Big, width))) => (Endian::Big, width, 1),
        (0, None) => (native_endian(), 0, 0),
        (..0, _) => (Endian::Little, 0, order),
        (_, _) => (Endian::Big, 0, order),
    }
}

struct Marked {
    function: NameId,
    data: u64,
    errors: u64,
    byteorder: Option<u64>,
    last: u64,
}

fn decode_marked<D: Decoder>(
    py: &PyToken<'_>,
    call: Marked,
    mark: fn(&[u8]) -> Option<(Endian, usize)>,
    decoder: fn(Endian) -> D,
) -> u64 {
    or_none((|| {
        let input = buffer(py, call.data)?;
        let errors = errors_argument(py, call.function, call.errors)?;
        let order = call.byteorder.map_or(Ok(0), |bits| byte_order(py, bits))?;
        let last = truth(py, call.last)?;
        let bytes = input.as_slice();
        let (endian, at, order) = marked_order(order, mark(bytes));
        let (text, consumed) =
            decode_with(py, &mut decoder(endian), errors.as_deref(), bytes, at, last)?;
        if call.byteorder.is_none() {
            return Ok(text_result(py, &text, consumed));
        }
        let text = text_object(py, &text)?;
        let consumed = ExceptionValue::adopt(
            py,
            crate::builtins::numbers::int_bits_from_i64(py, consumed as i64),
        );
        let order = MoltObject::from_int(i64::from(order)).bits();
        let tuple = alloc_tuple(py, &[text.bits(), consumed.bits(), order]);
        if tuple.is_null() {
            return Err(Pending);
        }
        Ok(MoltObject::from_ptr(tuple).bits())
    })())
}

/// Report the first invalid escape once, after the conversion.
fn warn_invalid_escape(py: &PyToken<'_>, invalid: Option<u32>, bytes: bool) -> Result<(), Pending> {
    let Some(point) = invalid else {
        return Ok(());
    };
    let (kind, escape) = if point > 0xff {
        ("octal ", format!("\\{point:o}"))
    } else {
        (
            "",
            format!("\\{}", char::from_u32(point).unwrap_or('\u{fffd}')),
        )
    };
    let message = if crate::object::ops_sys::runtime_target_at_least(py, 3, 14) {
        let prefix = if bytes { "b" } else { "" };
        let article = if point > 0xff {
            "an invalid octal"
        } else {
            "an invalid"
        };
        format!(
            "{prefix}\"{escape}\" is {article} escape sequence. Such sequences will not work in the future. "
        )
    } else {
        format!("invalid {kind}escape sequence '{escape}'")
    };
    if crate::builtins::warnings_ext::emit_deprecation_warning(py, &message) {
        Ok(())
    } else {
        Err(Pending)
    }
}

fn decode_unicode_escape(
    py: &PyToken<'_>,
    errors: Option<&str>,
    input: &[u8],
    last: bool,
) -> Result<(Vec<u8>, usize), Pending> {
    let mut decoder = UnicodeEscape::default();
    let result = decode_with(py, &mut decoder, errors, input, 0, last)?;
    warn_invalid_escape(py, decoder.invalid, false)?;
    Ok(result)
}

/// Decode a whole buffer with one of the runtime's own codecs.
pub(crate) fn decode_bytes(
    py: &PyToken<'_>,
    kind: EncodingKind,
    errors: Option<&str>,
    input: &[u8],
) -> Result<Vec<u8>, Pending> {
    if kind == EncodingKind::UnicodeEscape {
        return decode_unicode_escape(py, errors, input, true).map(|(text, _)| text);
    }
    let errors = || Errors::python(py, errors_or_strict(errors), None);
    text_codec::decode_kind(kind, errors, input)
        .map(|(text, _)| text)
        .map_err(|error: DecodeTextError| {
            error.raise::<()>(py, input);
            Pending
        })
}

/// Encode the string `object` with one of the runtime's own codecs.
/// `not_text` raises for an object of another type.
fn encode_string<T>(
    py: &PyToken<'_>,
    object: u64,
    function: NameId,
    encode: impl FnOnce(&[u8]) -> Result<T, EncodeError>,
) -> Result<T, Pending> {
    let result =
        unsafe { crate::object::ops_format::with_string_bytes(obj_from_bits(object), encode) };
    match result {
        Some(Ok(result)) => Ok(result),
        Some(Err(error)) => {
            error.raise::<()>(py, object);
            Err(Pending)
        }
        None => {
            let found = class_name_for_error(type_of_bits(py, object));
            let name = function.as_str();
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                &format!("{name}() argument 1 must be str, not {found}"),
            );
            Err(Pending)
        }
    }
}

pub(crate) fn encode_text(
    py: &PyToken<'_>,
    object: u64,
    kind: EncodingKind,
    errors: Option<&str>,
    text: &[u8],
) -> Result<Vec<u8>, EncodeError> {
    let errors = || Errors::python(py, errors_or_strict(errors), Some(object));
    text_codec::encode_kind(kind, errors, text)
}

/// The function that the codec module of `kind` calls to encode.
fn encode_function(kind: EncodingKind) -> NameId {
    use molt_stdlib_text::codec_registry::CodecRuntimeClass as Class;
    match kind.runtime_class() {
        Class::Utf8 | Class::Utf8Sig => NameId::Utf8Encode,
        Class::Charmap => NameId::CharmapEncode,
        Class::Latin1 => NameId::Latin1Encode,
        Class::Ascii => NameId::AsciiEncode,
        Class::UnicodeEscape => NameId::UnicodeEscapeEncode,
        Class::Utf16 => NameId::Utf16Encode,
        Class::Utf16LE => NameId::Utf16LeEncode,
        Class::Utf16BE => NameId::Utf16BeEncode,
        Class::Utf32 => NameId::Utf32Encode,
        Class::Utf32LE => NameId::Utf32LeEncode,
        Class::Utf32BE => NameId::Utf32BeEncode,
    }
}

/// `codecs.encode` for one of the runtime's own codecs.
pub(super) fn encode_object(
    py: &PyToken<'_>,
    object: u64,
    kind: EncodingKind,
    errors: Option<&str>,
) -> Result<u64, Pending> {
    let bytes = encode_string(py, object, encode_function(kind), |text| {
        encode_text(py, object, kind, errors, text)
    })?;
    let ptr = alloc_bytes(py, &bytes);
    if ptr.is_null() {
        return Err(Pending);
    }
    Ok(MoltObject::from_ptr(ptr).bits())
}

/// `codecs.decode` for one of the runtime's own codecs.
pub(super) fn decode_object(
    py: &PyToken<'_>,
    object: u64,
    kind: EncodingKind,
    errors: Option<&str>,
) -> Result<u64, Pending> {
    let text = if kind == EncodingKind::UnicodeEscape {
        with_text_or_buffer(py, object, |input| decode_bytes(py, kind, errors, input))?
    } else {
        decode_bytes(py, kind, errors, buffer(py, object)?.as_slice())?
    };
    text_object(py, &text).map(ExceptionValue::into_bits)
}

fn encode_function_result(
    py: &PyToken<'_>,
    function: NameId,
    object: u64,
    errors: u64,
    encode: impl FnOnce(&[u8], Option<&str>) -> Result<Vec<u8>, EncodeError>,
) -> u64 {
    or_none((|| {
        // Clinic reads the arguments in order, so the string is first.
        encode_string(py, object, function, |_| Ok(()))?;
        let errors = errors_argument(py, function, errors)?;
        let (bytes, consumed) = encode_string(py, object, function, |text| {
            Ok((encode(text, errors.as_deref())?, code_points(text).count()))
        })?;
        Ok(bytes_result(py, &bytes, consumed))
    })())
}

fn encode_with_kind(
    py: &PyToken<'_>,
    function: NameId,
    object: u64,
    errors: u64,
    kind: EncodingKind,
) -> u64 {
    encode_function_result(py, function, object, errors, |text, errors| {
        encode_text(py, object, kind, errors, text)
    })
}

/// A negative, zero or positive byte order selects little, marked or big.
fn encode_with_order(
    py: &PyToken<'_>,
    function: NameId,
    object: u64,
    errors: u64,
    byteorder: u64,
    [little, marked, big]: [EncodingKind; 3],
) -> u64 {
    or_none((|| {
        encode_string(py, object, function, |_| Ok(()))?;
        errors_argument(py, function, errors)?;
        let kind = match byte_order(py, byteorder)? {
            ..0 => little,
            0 => marked,
            1.. => big,
        };
        Ok(encode_with_kind(py, function, object, errors, kind))
    })())
}

/// Encode with any encoder: the character map functions use it.
pub(super) fn encode_mapped(
    py: &PyToken<'_>,
    object: u64,
    errors: Option<&str>,
    encoder: &mut impl Encoder,
) -> Result<(Vec<u8>, usize), Pending> {
    encode_string(py, object, NameId::CharmapEncode, |text| {
        let errors = Errors::python(py, errors_or_strict(errors), Some(object));
        let bytes = text_codec::encode(encoder, errors, text)?;
        Ok((bytes, code_points(text).count()))
    })
}

pub(crate) fn molt_codecs_utf_8_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_with_kind(
            py,
            NameId::Utf8Encode,
            obj_bits,
            errors_bits,
            EncodingKind::Utf8,
        )
    })
}

pub(crate) fn molt_codecs_latin_1_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_with_kind(
            py,
            NameId::Latin1Encode,
            obj_bits,
            errors_bits,
            EncodingKind::Latin1,
        )
    })
}

pub(crate) fn molt_codecs_ascii_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_with_kind(
            py,
            NameId::AsciiEncode,
            obj_bits,
            errors_bits,
            EncodingKind::Ascii,
        )
    })
}

pub(crate) fn molt_codecs_unicode_escape_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_with_kind(
            py,
            NameId::UnicodeEscapeEncode,
            obj_bits,
            errors_bits,
            EncodingKind::UnicodeEscape,
        )
    })
}

pub(crate) fn molt_codecs_utf_16_le_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_with_kind(
            py,
            NameId::Utf16LeEncode,
            obj_bits,
            errors_bits,
            EncodingKind::Utf16LE,
        )
    })
}

pub(crate) fn molt_codecs_utf_16_be_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_with_kind(
            py,
            NameId::Utf16BeEncode,
            obj_bits,
            errors_bits,
            EncodingKind::Utf16BE,
        )
    })
}

pub(crate) fn molt_codecs_utf_32_le_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_with_kind(
            py,
            NameId::Utf32LeEncode,
            obj_bits,
            errors_bits,
            EncodingKind::Utf32LE,
        )
    })
}

pub(crate) fn molt_codecs_utf_32_be_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_with_kind(
            py,
            NameId::Utf32BeEncode,
            obj_bits,
            errors_bits,
            EncodingKind::Utf32BE,
        )
    })
}

pub(crate) fn molt_codecs_utf_7_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_function_result(py, NameId::Utf7Encode, obj_bits, errors_bits, |text, _| {
            Ok(encode_utf7(text))
        })
    })
}

pub(crate) fn molt_codecs_raw_unicode_escape_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_function_result(
            py,
            NameId::RawUnicodeEscapeEncode,
            obj_bits,
            errors_bits,
            |text, _| Ok(text_codec::encode_raw_unicode_escape(text)),
        )
    })
}

pub(crate) fn molt_codecs_utf_16_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
    byteorder_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_with_order(
            py,
            NameId::Utf16Encode,
            obj_bits,
            errors_bits,
            byteorder_bits,
            [
                EncodingKind::Utf16LE,
                EncodingKind::Utf16,
                EncodingKind::Utf16BE,
            ],
        )
    })
}

pub(crate) fn molt_codecs_utf_32_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    errors_bits: u64,
    byteorder_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        encode_with_order(
            py,
            NameId::Utf32Encode,
            obj_bits,
            errors_bits,
            byteorder_bits,
            [
                EncodingKind::Utf32LE,
                EncodingKind::Utf32,
                EncodingKind::Utf32BE,
            ],
        )
    })
}

pub(crate) fn molt_codecs_utf_7_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_buffer(
            py,
            NameId::Utf7Decode,
            data_bits,
            errors_bits,
            final_bits,
            Utf7,
        )
    })
}

pub(crate) fn molt_codecs_utf_8_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_buffer(
            py,
            NameId::Utf8Decode,
            data_bits,
            errors_bits,
            final_bits,
            Utf8,
        )
    })
}

pub(crate) fn molt_codecs_utf_16_le_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_buffer(
            py,
            NameId::Utf16LeDecode,
            data_bits,
            errors_bits,
            final_bits,
            Utf16(Endian::Little),
        )
    })
}

pub(crate) fn molt_codecs_utf_16_be_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_buffer(
            py,
            NameId::Utf16BeDecode,
            data_bits,
            errors_bits,
            final_bits,
            Utf16(Endian::Big),
        )
    })
}

pub(crate) fn molt_codecs_utf_32_le_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_buffer(
            py,
            NameId::Utf32LeDecode,
            data_bits,
            errors_bits,
            final_bits,
            Utf32(Endian::Little),
        )
    })
}

pub(crate) fn molt_codecs_utf_32_be_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_buffer(
            py,
            NameId::Utf32BeDecode,
            data_bits,
            errors_bits,
            final_bits,
            Utf32(Endian::Big),
        )
    })
}

pub(crate) fn molt_codecs_utf_16_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_marked(
            py,
            Marked {
                function: NameId::Utf16Decode,
                data: data_bits,
                errors: errors_bits,
                byteorder: None,
                last: final_bits,
            },
            text_codec::utf16_mark,
            Utf16,
        )
    })
}

pub(crate) fn molt_codecs_utf_16_ex_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    byteorder_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_marked(
            py,
            Marked {
                function: NameId::Utf16ExDecode,
                data: data_bits,
                errors: errors_bits,
                byteorder: Some(byteorder_bits),
                last: final_bits,
            },
            text_codec::utf16_mark,
            Utf16,
        )
    })
}

pub(crate) fn molt_codecs_utf_32_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_marked(
            py,
            Marked {
                function: NameId::Utf32Decode,
                data: data_bits,
                errors: errors_bits,
                byteorder: None,
                last: final_bits,
            },
            text_codec::utf32_mark,
            Utf32,
        )
    })
}

pub(crate) fn molt_codecs_utf_32_ex_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    byteorder_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_marked(
            py,
            Marked {
                function: NameId::Utf32ExDecode,
                data: data_bits,
                errors: errors_bits,
                byteorder: Some(byteorder_bits),
                last: final_bits,
            },
            text_codec::utf32_mark,
            Utf32,
        )
    })
}

pub(crate) fn molt_codecs_latin_1_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_buffer(
            py,
            NameId::Latin1Decode,
            data_bits,
            errors_bits,
            MoltObject::from_bool(true).bits(),
            text_codec::Latin1,
        )
    })
}

pub(crate) fn molt_codecs_ascii_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        decode_buffer(
            py,
            NameId::AsciiDecode,
            data_bits,
            errors_bits,
            MoltObject::from_bool(true).bits(),
            text_codec::Ascii,
        )
    })
}

pub(crate) fn molt_codecs_unicode_escape_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        or_none(with_text_or_buffer(py, data_bits, |input| {
            let errors = errors_argument(py, NameId::UnicodeEscapeDecode, errors_bits)?;
            let last = truth(py, final_bits)?;
            let (text, consumed) = decode_unicode_escape(py, errors.as_deref(), input, last)?;
            Ok(text_result(py, &text, consumed))
        }))
    })
}

pub(crate) fn molt_codecs_raw_unicode_escape_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
    final_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        or_none(with_text_or_buffer(py, data_bits, |input| {
            let errors = errors_argument(py, NameId::RawUnicodeEscapeDecode, errors_bits)?;
            let last = truth(py, final_bits)?;
            let (text, consumed) =
                decode_with(py, &mut RawUnicodeEscape, errors.as_deref(), input, 0, last)?;
            Ok(text_result(py, &text, consumed))
        }))
    })
}

pub(crate) fn molt_codecs_readbuffer_encode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        or_none(with_text_or_buffer(py, data_bits, |input| {
            errors_argument(py, NameId::ReadbufferEncode, errors_bits)?;
            Ok(bytes_result(py, input, input.len()))
        }))
    })
}

/// `PyBytes_DecodeEscape`. It has its own error protocol: the three simple
/// handlers, and no registry.
fn decode_escape(
    py: &PyToken<'_>,
    input: &[u8],
    errors: Option<&str>,
) -> Result<(Vec<u8>, Option<u32>), Pending> {
    let refuse = |message: &str| {
        raise_exception::<()>(py, BuiltinExc::ValueError, message);
        Err(Pending)
    };
    let mut out = Vec::with_capacity(input.len());
    let mut invalid = None;
    let mut at = 0;
    while let Some(&byte) = input.get(at) {
        at += 1;
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let Some(&escape) = input.get(at) else {
            return refuse("Trailing \\ in string");
        };
        at += 1;
        out.push(match escape {
            b'\n' => continue,
            b'\\' | b'\'' | b'"' => escape,
            b'b' => 0x08,
            b'f' => 0x0c,
            b't' => b'\t',
            b'n' => b'\n',
            b'r' => b'\r',
            b'v' => 0x0b,
            b'a' => 0x07,
            b'0'..=b'7' => {
                let mut value = u32::from(escape - b'0');
                for &digit in input[at..]
                    .iter()
                    .take(2)
                    .take_while(|byte| matches!(byte, b'0'..=b'7'))
                {
                    value = (value << 3) | u32::from(digit - b'0');
                    at += 1;
                }
                if value > 0xff {
                    invalid.get_or_insert(value);
                }
                value as u8
            }
            b'x' => {
                let digit = |at: usize| {
                    let byte = *input.get(at)?;
                    char::from(byte).to_digit(16)
                };
                match (digit(at), digit(at + 1)) {
                    (Some(high), Some(low)) => {
                        at += 2;
                        (high << 4 | low) as u8
                    }
                    (first, _) => {
                        let start = at - 2;
                        at += usize::from(first.is_some());
                        match errors_or_strict(errors) {
                            "strict" => {
                                return refuse(&format!("invalid \\x escape at position {start}"));
                            }
                            "replace" => b'?',
                            "ignore" => continue,
                            other => {
                                return refuse(&format!(
                                    "decoding error; unknown error handling code: {other:.400}"
                                ));
                            }
                        }
                    }
                }
            }
            other => {
                // The backslash stays, and the scan reads the character next.
                invalid.get_or_insert(u32::from(other));
                at -= 1;
                b'\\'
            }
        });
    }
    Ok((out, invalid))
}

pub(crate) fn molt_codecs_escape_decode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        or_none(with_text_or_buffer(py, data_bits, |input| {
            let errors = errors_argument(py, NameId::EscapeDecode, errors_bits)?;
            let (bytes, invalid) = decode_escape(py, input, errors.as_deref())?;
            warn_invalid_escape(py, invalid, true)?;
            Ok(bytes_result(py, &bytes, input.len()))
        }))
    })
}

pub(crate) fn molt_codecs_escape_encode_attached_body(
    _py: &crate::PyToken<'_>,
    data_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let data = obj_from_bits(data_bits);
        let input = data
            .as_ptr()
            .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_BYTES })
            .and_then(|ptr| unsafe { bytes_like_slice(ptr) });
        let Some(input) = input else {
            let found = class_name_for_error(type_of_bits(py, data_bits));
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                &format!("escape_encode() argument 1 must be bytes, not {found}"),
            );
        };
        if errors_argument(py, NameId::EscapeEncode, errors_bits).is_err() {
            return MoltObject::none().bits();
        }
        let mut out = Vec::with_capacity(input.len());
        for &byte in input {
            match byte {
                b'\'' | b'\\' => out.extend_from_slice(&[b'\\', byte]),
                b'\t' => out.extend_from_slice(b"\\t"),
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                0x20..=0x7e => out.push(byte),
                _ => crate::object::ops_encoding::push_hex_escape(&mut out, b'x', byte.into(), 2),
            }
        }
        bytes_result(py, &out, input.len())
    })
}

include!("../attached_exports_generated/builtins/codecs.rs");

#[cfg(test)]
mod result_count_tests {
    use super::*;

    #[test]
    fn codec_result_count_preserves_full_native_extent() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            // No huge input allocation: prove the exact publication boundary
            // across the inline integer limit and at the native signed maximum.
            for count in [
                molt_codegen_abi::INT_MAX_INLINE,
                molt_codegen_abi::INT_MAX_INLINE + 1,
                i64::MAX,
            ] {
                let result = ExceptionValue::adopt(
                    py,
                    codec_result(py, MoltObject::none().bits(), count as usize),
                );
                assert!(!exception_pending(py));
                let elements = unsafe {
                    crate::object::seq_access::with_immutable_tuple_slice(
                        obj_from_bits(result.bits()).as_ptr().unwrap(),
                        |values| {
                            assert_eq!(values.len(), 2);
                            [values[0], values[1]]
                        },
                    )
                }
                .unwrap();
                assert_eq!(elements[0], MoltObject::none().bits());
                assert_eq!(to_i64(obj_from_bits(elements[1])), Some(count));
            }
        });
    }

    #[test]
    fn builtin_codec_count_uses_bytes_for_decode_and_codepoints_for_encode() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let encoding =
                ExceptionValue::adopt(py, MoltObject::from_ptr(alloc_string(py, b"utf-8")).bits());
            let errors = ExceptionValue::adopt(
                py,
                MoltObject::from_ptr(alloc_string(py, b"surrogatepass")).bits(),
            );
            // Three Python code points, including a surrogate, occupy six WTF-8 bytes.
            let bytes = b"a\xc3\xa9\xed\xa0\x80";
            let input =
                ExceptionValue::adopt(py, MoltObject::from_ptr(alloc_bytes(py, bytes)).bits());
            let text =
                ExceptionValue::adopt(py, MoltObject::from_ptr(alloc_string(py, bytes)).bits());
            for with_consumed in [false, true] {
                let last = MoltObject::from_bool(true).bits();
                let decoded = ExceptionValue::adopt(
                    py,
                    if with_consumed {
                        molt_codecs_utf_8_decode_attached_body(
                            py,
                            input.bits(),
                            errors.bits(),
                            last,
                        )
                    } else {
                        crate::builtins::codec_registry::molt_codecs_decode_attached_body(
                            py,
                            input.bits(),
                            encoding.bits(),
                            errors.bits(),
                        )
                    },
                );
                let encoded = ExceptionValue::adopt(
                    py,
                    if with_consumed {
                        molt_codecs_utf_8_encode_attached_body(py, text.bits(), errors.bits())
                    } else {
                        crate::builtins::codec_registry::molt_codecs_encode_attached_body(
                            py,
                            text.bits(),
                            encoding.bits(),
                            errors.bits(),
                        )
                    },
                );
                assert!(!exception_pending(py));
                unsafe {
                    if with_consumed {
                        let decoded_values = crate::object::seq_access::with_immutable_tuple_slice(
                            obj_from_bits(decoded.bits()).as_ptr().unwrap(),
                            |values| {
                                assert_eq!(values.len(), 2);
                                [values[0], values[1]]
                            },
                        )
                        .unwrap();
                        let encoded_values = crate::object::seq_access::with_immutable_tuple_slice(
                            obj_from_bits(encoded.bits()).as_ptr().unwrap(),
                            |values| {
                                assert_eq!(values.len(), 2);
                                [values[0], values[1]]
                            },
                        )
                        .unwrap();
                        assert_eq!(to_i64(obj_from_bits(decoded_values[1])), Some(6));
                        assert_eq!(to_i64(obj_from_bits(encoded_values[1])), Some(3));
                        let decoded_ptr = obj_from_bits(decoded_values[0]).as_ptr().unwrap();
                        assert_eq!(object_type_id(decoded_ptr), TYPE_ID_STRING);
                        assert_eq!(
                            std::slice::from_raw_parts(
                                string_bytes(decoded_ptr),
                                string_len(decoded_ptr)
                            ),
                            bytes
                        );
                        let encoded_ptr = obj_from_bits(encoded_values[0]).as_ptr().unwrap();
                        assert_eq!(
                            std::slice::from_raw_parts(
                                bytes_data(encoded_ptr),
                                bytes_len(encoded_ptr)
                            ),
                            bytes
                        );
                    } else {
                        assert_eq!(
                            object_type_id(obj_from_bits(decoded.bits()).as_ptr().unwrap()),
                            TYPE_ID_STRING
                        );
                        assert_eq!(
                            object_type_id(obj_from_bits(encoded.bits()).as_ptr().unwrap()),
                            TYPE_ID_BYTES
                        );
                    }
                }
            }
        });
    }
}
