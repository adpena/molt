//! String encoding and decoding — extracted from ops.rs for maintainability.

use crate::BuiltinExc;
use crate::object::text_codec::{decode_kind_host, encode_kind_host};
pub(crate) use molt_stdlib_text::codec_errors::DecodeFailure;
pub(crate) use molt_stdlib_text::codec_registry::{
    CodecRuntimeClass, EncodingKind, normalize_encoding,
};
use std::borrow::Cow;

#[derive(Debug)]
pub(crate) enum EncodeError {
    UnknownEncoding(String),
    UnknownErrorHandler(String),
    InvalidSequence {
        encoding: &'static str,
        span: DecodeErrorSpan,
        initial: Option<DecodeErrorSpan>,
    },
    /// A handler or a mapping raised. The exception is pending.
    Raised,
}

impl EncodeError {
    /// Every text-encoding consumer publishes the scanner's original span.
    pub(crate) fn raise<T: crate::builtins::exceptions::ExceptionSentinel>(
        self,
        py: &crate::PyToken<'_>,
        object_bits: u64,
    ) -> T {
        match self {
            Self::UnknownEncoding(name) => crate::raise_exception(
                py,
                BuiltinExc::LookupError,
                &format!("unknown encoding: {name}"),
            ),
            Self::UnknownErrorHandler(name) => crate::raise_exception(
                py,
                BuiltinExc::LookupError,
                &format!("unknown error handler name '{name:.400}'"),
            ),
            Self::InvalidSequence {
                encoding,
                span,
                initial,
            } => crate::raise_unicode_encode_error(
                py,
                encoding,
                object_bits,
                span.place(),
                initial.map(DecodeErrorSpan::place),
            ),
            Self::Raised => T::exception_sentinel(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Endian {
    Little,
    Big,
}

// Python/codecs.c accepts a narrower set of labels here than normal codec lookup.
// The callback consumes exactly one surrogate, without BOM processing.
#[derive(Clone, Copy)]
pub(crate) enum SurrogateEncoding {
    Utf8,
    Utf16(Endian),
    Utf32(Endian),
}
impl SurrogateEncoding {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        if name == "cp65001" {
            return Some(Self::Utf8);
        }
        let lower = name.to_ascii_lowercase();
        let tail = lower.strip_prefix("utf")?;
        let tail = tail.strip_prefix(['-', '_']).unwrap_or(tail);
        if tail == "8" {
            return Some(Self::Utf8);
        }
        let (size, suffix) = tail.split_at_checked(2)?;
        let endian = match suffix {
            "" => native_endian(),
            "le" | "-le" | "_le" => Endian::Little,
            "be" | "-be" | "_be" => Endian::Big,
            _ => return None,
        };
        match size {
            "16" => Some(Self::Utf16(endian)),
            "32" => Some(Self::Utf32(endian)),
            _ => None,
        }
    }
    pub(crate) fn encode(self, out: &mut Vec<u8>, point: u32) -> Option<()> {
        if !is_surrogate(point) {
            return None;
        }
        match self {
            Self::Utf8 => molt_obj_model::text_storage::push_code_point(out, point),
            Self::Utf16(endian) => push_u16(out, point as u16, endian),
            Self::Utf32(endian) => push_u32(out, point, endian),
        }
        Some(())
    }
    pub(crate) fn decode(self, bytes: &[u8]) -> Option<(u32, usize)> {
        let (point, width) = match self {
            Self::Utf8 => {
                let [0xed, b @ 0xa0..=0xbf, c @ 0x80..=0xbf, ..] = bytes else {
                    return None;
                };
                (
                    0xd000 | (u32::from(*b & 0x3f) << 6) | u32::from(*c & 0x3f),
                    3,
                )
            }
            Self::Utf16(endian) => (u32::from(read_u16(bytes.get(..2)?, 0, endian)), 2),
            Self::Utf32(endian) => (read_u32(bytes.get(..4)?, 0, endian), 4),
        };
        is_surrogate(point).then_some((point, width))
    }
}

pub(crate) fn native_endian() -> Endian {
    if cfg!(target_endian = "big") {
        Endian::Big
    } else {
        Endian::Little
    }
}

pub(crate) fn push_u16(out: &mut Vec<u8>, val: u16, endian: Endian) {
    match endian {
        Endian::Little => out.extend_from_slice(&val.to_le_bytes()),
        Endian::Big => out.extend_from_slice(&val.to_be_bytes()),
    }
}

pub(crate) fn push_u32(out: &mut Vec<u8>, val: u32, endian: Endian) {
    match endian {
        Endian::Little => out.extend_from_slice(&val.to_le_bytes()),
        Endian::Big => out.extend_from_slice(&val.to_be_bytes()),
    }
}

pub(crate) fn is_surrogate(code: u32) -> bool {
    (0xD800..=0xDFFF).contains(&code)
}

pub(crate) fn unicode_escape_codepoint(code: u32) -> String {
    if code <= 0xFF {
        format!("\\x{code:02x}")
    } else if code <= 0xFFFF {
        format!("\\u{code:04x}")
    } else {
        format!("\\U{code:08x}")
    }
}

pub(crate) fn unicode_name_escape(code: u32) -> String {
    if let Some(ch) = char::from_u32(code)
        && let Some(name) = unicode_names2::name(ch)
    {
        return format!("\\N{{{name}}}");
    }
    unicode_escape_codepoint(code)
}

pub(crate) fn unicode_escape(ch: char) -> String {
    unicode_escape_codepoint(ch as u32)
}

pub(crate) fn push_hex_escape(out: &mut Vec<u8>, prefix: u8, code: u32, width: usize) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(b'\\');
    out.push(prefix);
    for shift in (0..width).rev() {
        let nibble = ((code >> (shift * 4)) & 0x0f) as usize;
        out.push(HEX[nibble]);
    }
}

fn xmlcharref_bytes(code: u32, buf: &mut [u8; 16]) -> &[u8] {
    buf[0] = b'&';
    buf[1] = b'#';
    let mut digits = [0u8; 10];
    let mut idx = digits.len();
    let mut value = code;
    loop {
        idx = idx.saturating_sub(1);
        digits[idx] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let digits_len = digits.len() - idx;
    buf[2..2 + digits_len].copy_from_slice(&digits[idx..]);
    buf[2 + digits_len] = b';';
    &buf[..2 + digits_len + 1]
}

pub(crate) fn push_xmlcharref_ascii(out: &mut Vec<u8>, code: u32) {
    let mut buf = [0u8; 16];
    let bytes = xmlcharref_bytes(code, &mut buf);
    out.extend_from_slice(bytes);
}

/// RFC 2152 with the CPython direct set. While shifted, at most four
/// bits remain after emitting each UTF-16 unit. Lone surrogates are units.
pub(crate) fn encode_utf7(bytes: &[u8]) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(bytes.len());
    let mut points = molt_obj_model::text_storage::code_points(bytes).peekable();
    let direct = |cp: u32| matches!(cp, 9 | 10 | 13 | 32..=42 | 44..=91 | 93..=125);
    while let Some(mut cp) = points.next() {
        if direct(cp) {
            out.push(cp as u8);
            continue;
        }
        out.push(b'+');
        if cp == u32::from(b'+') {
            out.push(b'-');
            continue;
        }
        let (mut pending, mut bits) = (0_u32, 0);
        loop {
            let mut emit = |unit: u32| {
                pending = (pending << 16) | unit;
                bits += 16;
                while bits >= 6 {
                    bits -= 6;
                    out.push(ALPHABET[((pending >> bits) & 63) as usize]);
                }
            };
            if cp < 0x10000 {
                emit(cp);
            } else {
                let scalar = cp - 0x10000;
                emit(0xd800 | (scalar >> 10));
                emit(0xdc00 | (scalar & 1023));
            }
            match points.next_if(|next| !direct(*next)) {
                Some(next) => cp = next,
                None => break,
            }
        }
        if bits != 0 {
            out.push(ALPHABET[((pending << (6 - bits)) & 63) as usize]);
        }
        if points.peek().is_none_or(|&next| {
            let b = next as u8;
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-')
        }) {
            out.push(b'-');
        }
    }
    out
}

pub(crate) fn encode_string_with_errors(
    bytes: &[u8],
    encoding: &str,
    errors: Option<&str>,
) -> Result<Vec<u8>, EncodeError> {
    let Some(kind) = normalize_encoding(encoding) else {
        return Err(EncodeError::UnknownEncoding(encoding.to_string()));
    };
    encode_text_kind(bytes, kind, errors).map(Cow::into_owned)
}

pub(crate) fn encode_text_kind<'b>(
    bytes: &'b [u8],
    kind: EncodingKind,
    errors: Option<&str>,
) -> Result<Cow<'b, [u8]>, EncodeError> {
    encode_kind_host(kind, errors.unwrap_or("strict"), bytes)
}

pub(crate) fn read_u16(bytes: &[u8], idx: usize, endian: Endian) -> u16 {
    match endian {
        Endian::Little => u16::from_le_bytes([bytes[idx], bytes[idx + 1]]),
        Endian::Big => u16::from_be_bytes([bytes[idx], bytes[idx + 1]]),
    }
}

pub(crate) fn read_u32(bytes: &[u8], idx: usize, endian: Endian) -> u32 {
    match endian {
        Endian::Little => {
            u32::from_le_bytes([bytes[idx], bytes[idx + 1], bytes[idx + 2], bytes[idx + 3]])
        }
        Endian::Big => {
            u32::from_be_bytes([bytes[idx], bytes[idx + 1], bytes[idx + 2], bytes[idx + 3]])
        }
    }
}

/// The first handler-created UnicodeDecodeError keeps these arguments even
/// when a later failure updates its public start/end/reason attributes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DecodeErrorSpan {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) reason: &'static str,
}

#[derive(Debug)]
pub(crate) enum DecodeTextError {
    UnknownEncoding(String),
    UnknownErrorHandler(String),
    Failure(DecodeFailure, String, usize, Option<DecodeErrorSpan>),
    /// A handler or a mapping raised. The exception is pending.
    Raised,
}

impl DecodeErrorSpan {
    pub(crate) const fn place(self) -> (usize, usize, &'static str) {
        (self.start, self.end, self.reason)
    }
}

impl DecodeTextError {
    /// Project decoder facts to Python's five-field error, keeping the exact
    /// input alive as immutable bytes. Scanner Range endpoints are inclusive;
    /// UnicodeDecodeError.end is exclusive. Success paths allocate nothing here.
    pub(crate) fn raise<T: crate::builtins::exceptions::ExceptionSentinel>(
        self,
        py: &crate::PyToken<'_>,
        input: &[u8],
    ) -> T {
        let (encoding, start, end, reason, input_start, initial_error) = match self {
            Self::UnknownEncoding(name) => {
                return crate::raise_exception(
                    py,
                    BuiltinExc::LookupError,
                    &format!("unknown encoding: {name}"),
                );
            }
            Self::Raised => return T::exception_sentinel(),
            Self::UnknownErrorHandler(name) => {
                // These registered handlers accept encoding errors only. Like
                // CPython, consult them only after an actual decoding failure.
                if matches!(name.as_str(), "xmlcharrefreplace" | "namereplace") {
                    return crate::raise_exception(
                        py,
                        BuiltinExc::TypeError,
                        "don't know how to handle UnicodeDecodeError in error callback",
                    );
                }
                return crate::raise_exception(
                    py,
                    BuiltinExc::LookupError,
                    &format!("unknown error handler name '{name:.400}'"),
                );
            }
            Self::Failure(
                DecodeFailure::Byte { pos, message, .. },
                encoding,
                input_start,
                initial_error,
            ) => (encoding, pos, pos + 1, message, input_start, initial_error),
            Self::Failure(
                DecodeFailure::Range {
                    start,
                    end,
                    message,
                },
                encoding,
                input_start,
                initial_error,
            ) => (
                encoding,
                start,
                end + 1,
                message,
                input_start,
                initial_error,
            ),
        };
        let object = crate::alloc_bytes(py, &input[input_start..]);
        if object.is_null() {
            return T::exception_sentinel();
        }
        let object_bits = crate::MoltObject::from_ptr(object).bits();
        let result = crate::raise_unicode_decode_error(
            py,
            &encoding,
            object_bits,
            start,
            end,
            reason,
            initial_error.map(|span| (span.start, span.end, span.reason)),
        );
        crate::dec_ref_bits(py, object_bits);
        result
    }
}

pub(crate) fn decode_bytes_text(
    encoding: &str,
    errors: &str,
    bytes: &[u8],
) -> Result<(Vec<u8>, String), DecodeTextError> {
    let Some(kind) = normalize_encoding(encoding) else {
        return Err(DecodeTextError::UnknownEncoding(encoding.to_string()));
    };
    decode_kind_host(kind, errors, bytes).map(|(text, label)| (text, label.to_owned()))
}

#[cfg(test)]
mod encode_tests {
    use super::*;

    #[test]
    fn named_codecs_work_without_the_public_unicodedata_surface() {
        // CPython 3.12.15, 3.13.16, 3.14.8 and 3.15.0 agree on these bytes.
        // No public unicodedata export or optional feature participates here.
        assert_eq!(
            encode_string_with_errors("\u{20ac}\u{378}".as_bytes(), "ascii", Some("namereplace"))
                .unwrap(),
            br"\N{EURO SIGN}\u0378",
        );
        assert_eq!(
            decode_bytes_text("unicode_escape", "strict", br"\N{LATIN CAPITAL LETTER A}")
                .unwrap()
                .0,
            b"A",
        );
    }

    #[test]
    fn utf16_utf32_handlers_resume_at_the_consumed_byte() {
        // CPython v3.12.13 Python/codecs.c: surrogatepass consumes one
        // complete surrogate unit; surrogateescape consumes only non-ASCII
        // bytes from the start of the reported error. Neither swallows a tail.
        type Success<'a> = (&'a str, &'a str, &'a [u8], &'a [u8]);
        let successes: &[Success<'_>] = &[
            ("utf-16-le", "surrogatepass", b"\x00\xd8", b"\xed\xa0\x80"),
            ("utf-16-be", "surrogatepass", b"\xdc\x00", b"\xed\xb0\x80"),
            (
                "utf-32-le",
                "surrogatepass",
                b"\x00\xd8\x00\x00",
                b"\xed\xa0\x80",
            ),
            (
                "utf-32-be",
                "surrogatepass",
                b"\x00\x00\xdc\x00",
                b"\xed\xb0\x80",
            ),
            (
                "utf-16-be",
                "surrogateescape",
                b"\xdc\x00A",
                b"\xed\xb3\x9cA",
            ),
            (
                "utf-16-be",
                "surrogateescape",
                b"\xdc\x80",
                b"\xed\xb3\x9c\xed\xb2\x80",
            ),
            (
                "utf-32-le",
                "surrogateescape",
                b"\xff\xff\xff\xff",
                b"\xed\xb3\xbf\xed\xb3\xbf\xed\xb3\xbf\xed\xb3\xbf",
            ),
            ("utf-16-le", "replace", b"\x00\xd8\xff", b"\xef\xbf\xbd"),
            ("utf-16-le", "ignore", b"\x00\xd8\xff", b""),
            (
                "utf-16-le",
                "backslashreplace",
                b"\x00\xd8\xff",
                b"\\x00\\xd8\\xff",
            ),
        ];
        for &(encoding, errors, input, expected) in successes {
            assert_eq!(
                decode_bytes_text(encoding, errors, input).unwrap().0,
                expected,
                "{encoding}/{errors}: {input:?}"
            );
        }
        type Failure<'a> = (&'a str, &'a str, &'a [u8], &'a str, usize, usize, &'a str);
        let failures: &[Failure<'_>] = &[
            (
                "utf-16",
                "surrogatepass",
                b"\xff\xfe\x00\xd8\xff",
                "utf-16-le",
                4,
                5,
                "truncated data",
            ),
            (
                "utf-16",
                "surrogatepass",
                b"\xfe\xff\xdc\x00\xff",
                "utf-16-be",
                4,
                5,
                "truncated data",
            ),
            (
                "utf-32",
                "surrogatepass",
                b"\xff\xfe\x00\x00\x00\xd8\x00\x00\xff",
                "utf-32-le",
                8,
                9,
                "truncated data",
            ),
            (
                "utf-32",
                "surrogatepass",
                b"\x00\x00\xfe\xff\x00\x00\xdc\x00\xff",
                "utf-32-be",
                8,
                9,
                "truncated data",
            ),
            (
                "utf-16-le",
                "surrogateescape",
                b"\x00\xdc",
                "utf-16-le",
                0,
                2,
                "illegal encoding",
            ),
            (
                "utf-16-le",
                "surrogateescape",
                b"\x80\xd8A",
                "utf-16-le",
                2,
                3,
                "truncated data",
            ),
            (
                "utf-32-le",
                "surrogateescape",
                b"\x80\x00\x11\x00",
                "utf-32-le",
                1,
                4,
                "truncated data",
            ),
        ];
        for &(encoding, errors, input, label, start, end, reason) in failures {
            let DecodeTextError::Failure(failure, actual_label, input_start, _) =
                decode_bytes_text(encoding, errors, input).unwrap_err()
            else {
                panic!("expected a decode failure")
            };
            let actual = match failure {
                DecodeFailure::Byte { pos, message, .. } => (pos, pos + 1, message),
                DecodeFailure::Range {
                    start,
                    end,
                    message,
                } => (start, end + 1, message),
            };
            assert_eq!(
                (actual_label.as_str(), input_start, actual),
                (label, 0, (start, end, reason)),
                "{encoding}/{errors}: {input:?}"
            );
        }
    }

    fn decode_utf8_incremental(
        input: &[u8],
        errors: &str,
        last: bool,
    ) -> Result<(Vec<u8>, usize), DecodeTextError> {
        let mut decoder = crate::object::text_codec::Utf8;
        crate::object::text_codec::decode_host(&mut decoder, errors, input, last)
    }

    #[test]
    fn utf8_failure_facts_and_consumption_match_cpython() {
        // Pinned CPython3.12 stringlib/codecs.h + unicode_decode_utf8:
        // each expected span excludes the first bad continuation byte.
        type Case<'a> = (&'a [u8], usize, usize, &'a str);
        let cases: &[Case<'_>] = &[
            (b"a\x80z", 1, 2, "invalid start byte"),
            (b"a\xc0\x80z", 1, 2, "invalid start byte"),
            (b"a\xc1\xbfz", 1, 2, "invalid start byte"),
            (b"a\xf5\x80z", 1, 2, "invalid start byte"),
            (b"a\xc2z", 1, 2, "invalid continuation byte"),
            (b"a\xe1\x80z", 1, 3, "invalid continuation byte"),
            (b"a\xf1\x80\x80z", 1, 4, "invalid continuation byte"),
            (b"a\xe0\x9f\x80z", 1, 2, "invalid continuation byte"),
            (b"a\xed\xa0\x80z", 1, 2, "invalid continuation byte"),
            (b"a\xf0\x8f\x80\x80z", 1, 2, "invalid continuation byte"),
            (b"a\xf4\x90\x80\x80z", 1, 2, "invalid continuation byte"),
            (b"a\xc2", 1, 2, "unexpected end of data"),
            (b"a\xe1\x80", 1, 3, "unexpected end of data"),
            (b"a\xf1\x80\x80", 1, 4, "unexpected end of data"),
            (b"a\xed\xa0", 1, 2, "invalid continuation byte"),
        ];
        for &(input, start, end, reason) in cases {
            let failure = decode_utf8_incremental(input, "strict", true).unwrap_err();
            let DecodeTextError::Failure(failure, ..) = failure else {
                panic!("unexpected failure: {failure:?}");
            };
            let actual = match failure {
                DecodeFailure::Byte { pos, message, .. } => (pos, pos + 1, message),
                DecodeFailure::Range {
                    start,
                    end,
                    message,
                } => (start, end + 1, message),
            };
            assert_eq!(actual, (start, end, reason), "input={input:?}");
        }
        for errors in [
            "strict",
            "replace",
            "ignore",
            "backslashreplace",
            "surrogateescape",
            "surrogatepass",
        ] {
            for input in [
                b"a\xc2".as_slice(),
                b"a\xe1\x80",
                b"a\xf1\x80\x80",
                b"a\xed\xa0",
            ] {
                assert_eq!(
                    decode_utf8_incremental(input, errors, false).unwrap(),
                    (b"a".to_vec(), 1)
                );
            }
        }
        assert_eq!(
            decode_utf8_incremental(b"a\xff\xe1\x80", "replace", false).unwrap(),
            ("a�".as_bytes().to_vec(), 2)
        );
        assert_eq!(
            decode_utf8_incremental(b"a\xe1\x80z", "replace", false).unwrap(),
            ("a�z".as_bytes().to_vec(), 4)
        );
        assert!(decode_utf8_incremental(b"a\xff", "strict", false).is_err());
        assert_eq!(
            decode_utf8_incremental(b"a\xed\xa0\x80", "surrogatepass", true).unwrap(),
            (b"a\xed\xa0\x80".to_vec(), 4)
        );
    }

    #[test]
    fn decoder_failures_publish_typed_input_and_exclusive_spans() {
        use crate::*;
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::concurrency::gil::with_gil(|py| {
            let py = &py;
            // CPython3.12 Objects/unicodeobject.c make_decode_exception and
            // UTF16/32/unicodeescape scanners: original bytes, exclusive end.
            type Span<'a> = (usize, usize, &'a str);
            type Case<'a> = (&'a [u8], &'a str, &'a str, Span<'a>, Option<Span<'a>>);
            let cases: &[Case<'_>] = &[
                (
                    b"a\xffz",
                    "utf-8",
                    "strict",
                    (1, 2, "invalid start byte"),
                    None,
                ),
                (
                    b"\xef\xbb\xbfa\xffz",
                    "utf-8-sig",
                    "strict",
                    (1, 2, "invalid start byte"),
                    None,
                ),
                (
                    b"a\xffz",
                    "ascii",
                    "strict",
                    (1, 2, "ordinal not in range(128)"),
                    None,
                ),
                (
                    b"A\x00\x00\xd8",
                    "utf-16-le",
                    "strict",
                    (2, 4, "unexpected end of data"),
                    None,
                ),
                (
                    b"\x00\x00\x11\x00",
                    "utf-32-le",
                    "strict",
                    (0, 4, "code point not in range(0x110000)"),
                    None,
                ),
                (
                    b"\\x1",
                    "unicode_escape",
                    "strict",
                    (0, 3, "truncated \\xXX escape"),
                    None,
                ),
                // make_decode_exception reuses the first exception's args;
                // the latest attributes still describe the fatal byte span.
                (
                    b"\xed\xa0\x80\xff",
                    "utf-8",
                    "surrogatepass",
                    (3, 4, "invalid start byte"),
                    Some((0, 1, "invalid continuation byte")),
                ),
                (
                    b"\x00\xd8\xff",
                    "utf-16-le",
                    "surrogatepass",
                    (2, 3, "truncated data"),
                    Some((0, 3, "unexpected end of data")),
                ),
                (
                    b"\x00\xd8\x00\x00\xff",
                    "utf-32-le",
                    "surrogatepass",
                    (4, 5, "truncated data"),
                    Some((
                        0,
                        4,
                        "code point in surrogate code point range(0xd800, 0xe000)",
                    )),
                ),
                (
                    b"\xdc\x80A",
                    "utf-16-be",
                    "surrogateescape",
                    (2, 3, "truncated data"),
                    Some((0, 2, "illegal encoding")),
                ),
                (
                    b"\x80\x00\x11\x00",
                    "utf-32-le",
                    "surrogateescape",
                    (1, 4, "truncated data"),
                    Some((0, 4, "code point not in range(0x110000)")),
                ),
            ];
            for &(input, encoding, errors, latest, initial) in cases {
                let (start, end, reason) = initial.unwrap_or(latest);
                let failure = decode_bytes_text(encoding, errors, input).unwrap_err();
                let _: u64 = failure.raise(py, input);
                let error = molt_exception_last_pending_attached_body(py);
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py,
                    error,
                    crate::BuiltinExc::UnicodeDecodeError
                ));
                let ptr = obj_from_bits(error).as_ptr().unwrap();
                let args = unsafe { crate::builtins::exceptions::exception_args_bits(ptr) };
                let args = unsafe {
                    crate::object::seq_access::pin_tuple(py, obj_from_bits(args).as_ptr().unwrap())
                }
                .unwrap();
                assert_eq!(args.len(), 5);
                let label = if encoding == "unicode_escape" {
                    "unicodeescape"
                } else if encoding == "utf-8-sig" {
                    "utf-8"
                } else {
                    encoding
                };
                assert_eq!(
                    string_obj_to_owned(obj_from_bits(args[0])).as_deref(),
                    Some(label)
                );
                let object = obj_from_bits(args[1]).as_ptr().unwrap();
                assert_eq!(unsafe { object_type_id(object) }, TYPE_ID_BYTES);
                assert_eq!(
                    unsafe { bytes_like_slice(object) }.unwrap(),
                    if encoding == "utf-8-sig" {
                        &input[3..]
                    } else {
                        input
                    }
                );
                assert_eq!(to_i64(obj_from_bits(args[2])), Some(start as i64));
                assert_eq!(to_i64(obj_from_bits(args[3])), Some(end as i64));
                assert_eq!(
                    string_obj_to_owned(obj_from_bits(args[4])).as_deref(),
                    Some(reason)
                );
                use molt_obj_model::ExceptionTypedField;
                let [latest_start, latest_end, latest_reason] = [
                    ExceptionTypedField::UnicodeStart,
                    ExceptionTypedField::UnicodeEnd,
                    ExceptionTypedField::UnicodeReason,
                ]
                .map(|field| {
                    crate::builtins::exceptions::exception_typed_field_get(py, ptr, field)
                        .unwrap()
                        .unwrap()
                });
                assert_eq!(to_i64(obj_from_bits(latest_start)), Some(latest.0 as i64));
                assert_eq!(to_i64(obj_from_bits(latest_end)), Some(latest.1 as i64));
                assert_eq!(
                    string_obj_to_owned(obj_from_bits(latest_reason)).as_deref(),
                    Some(latest.2)
                );
                for bits in [latest_start, latest_end, latest_reason] {
                    dec_ref_bits(py, bits);
                }
                drop(args);
                molt_exception_clear_attached_body(py);
                dec_ref_bits(py, error);
                assert!(!exception_pending(py));
            }
            assert!(decode_bytes_text("ascii", "unknown-but-unused", b"valid").is_ok());
            let _: u64 = decode_bytes_text("ascii", "missing-handler", b"\xff")
                .unwrap_err()
                .raise(py, b"\xff");
            let error = molt_exception_last_pending_attached_body(py);
            assert!(crate::builtins::exceptions::exception_matches_kind(
                py,
                error,
                crate::BuiltinExc::LookupError
            ));
            molt_exception_clear_attached_body(py);
            dec_ref_bits(py, error);
        });
    }

    #[test]
    fn encoding_failure_spans_follow_each_cpython_scanner() {
        // CPython Objects/unicodeobject.c unicode_encode_ucs1,
        // charmap_encoding_error, _PyUnicode_EncodeUTF16/32 and
        // Objects/stringlib/codecs.h utf8_encode: code-point offsets, not bytes.
        type EncodingFailureCase<'a> = (&'a [u32], &'a str, &'a str, usize, usize, &'a str);
        let cases: &[EncodingFailureCase<'_>] = &[
            (&[97, 0xe9, 0x20ac, 122], "ascii", "strict", 1, 3, "ascii"),
            (
                &[0xe9, 97, 0x20ac, 0x10000, 122],
                "latin-1",
                "strict",
                2,
                4,
                "latin-1",
            ),
            (
                &[97, 0x20ac, 0x416, 0x10000, 122],
                "cp1252",
                "strict",
                2,
                4,
                "charmap",
            ),
            (&[97, 0xd800, 0xd801, 122], "utf-8", "strict", 1, 3, "utf-8"),
            (
                &[97, 0xd800, 0xd801, 122],
                "utf-8-sig",
                "strict",
                1,
                3,
                "utf-8",
            ),
            (
                &[97, 0xd800, 0xd801, 122],
                "utf-16-le",
                "strict",
                1,
                2,
                "utf-16-le",
            ),
            (
                &[97, 0xd800, 0xd801, 122],
                "utf-32-be",
                "strict",
                1,
                2,
                "utf-32-be",
            ),
            (
                &[97, 0xdc80, 0xd800, 0xdc81, 122],
                "ascii",
                "surrogateescape",
                2,
                4,
                "ascii",
            ),
            (
                &[97, 0xdc80, 0xd800, 0xdc81, 122],
                "latin-1",
                "surrogateescape",
                2,
                4,
                "latin-1",
            ),
            (
                &[97, 0xdc80, 0xd800, 0xdc81, 122],
                "cp1252",
                "surrogateescape",
                1,
                4,
                "charmap",
            ),
            (
                &[97, 0xdc80, 0xd800, 0xdc81, 122],
                "utf-8",
                "surrogateescape",
                2,
                4,
                "utf-8",
            ),
            (
                &[97, 0xdc80, 0xdcff, 122],
                "utf-16-be",
                "surrogateescape",
                1,
                2,
                "utf-16-be",
            ),
            (
                &[97, 0xdc80, 0xdcff, 122],
                "utf-32-le",
                "surrogateescape",
                1,
                2,
                "utf-32-le",
            ),
            (
                &[97, 0xe9, 120, 0x20ac, 122],
                "ascii",
                "surrogatepass",
                1,
                2,
                "ascii",
            ),
        ];
        for &(points, codec, policy, expected_start, expected_end, label) in cases {
            let mut bytes = Vec::new();
            for &point in points {
                molt_obj_model::text_storage::push_code_point(&mut bytes, point);
            }
            let EncodeError::InvalidSequence {
                encoding,
                span: DecodeErrorSpan { start, end, reason },
                ..
            } = encode_string_with_errors(&bytes, codec, Some(policy)).unwrap_err()
            else {
                panic!("{codec}/{policy}: expected UnicodeEncodeError");
            };
            assert_eq!(
                (encoding, start, end),
                (label, expected_start, expected_end),
                "{codec}/{policy}"
            );
            let expected_reason = match label {
                "ascii" => "ordinal not in range(128)",
                "latin-1" => "ordinal not in range(256)",
                "charmap" => "character maps to <undefined>",
                _ => "surrogates not allowed",
            };
            assert_eq!(reason, expected_reason);
        }
    }

    #[test]
    fn encoding_builtin_handlers_preserve_bytes_and_lookup_is_lazy() {
        let input = b"a\xed\xa0\x80\xed\xa0\x81z"; // a, D800, D801, z
        for (codec, expected) in [
            ("utf-16-le", &b"a\0?\0?\0z\0"[..]),
            ("utf-16-be", &b"\0a\0?\0?\0z"[..]),
            ("utf-32-le", &b"a\0\0\0?\0\0\0?\0\0\0z\0\0\0"[..]),
            ("utf-32-be", &b"\0\0\0a\0\0\0?\0\0\0?\0\0\0z"[..]),
        ] {
            assert_eq!(
                encode_string_with_errors(input, codec, Some("replace")).unwrap(),
                expected
            );
        }
        for codec in ["ascii", "latin-1", "cp1252", "utf-8"] {
            assert_eq!(
                encode_string_with_errors(
                    b"a\xed\xb2\x80\xed\xb3\xbfz",
                    codec,
                    Some("surrogateescape")
                )
                .unwrap(),
                b"a\x80\xffz"
            );
            assert!(encode_string_with_errors(b"valid", codec, Some("missing-handler")).is_ok());
            assert!(
                matches!(encode_string_with_errors(input, codec, Some("missing-handler")), Err(EncodeError::UnknownErrorHandler(name)) if name == "missing-handler")
            );
        }
        assert_eq!(
            encode_string_with_errors(input, "utf-16-le", Some("surrogatepass")).unwrap(),
            b"a\0\0\xd8\x01\xd8z\0"
        );
        assert_eq!(
            encode_string_with_errors(input, "utf-32-be", Some("surrogatepass")).unwrap(),
            b"\0\0\0a\0\0\xd8\0\0\0\xd8\x01\0\0\0z"
        );
    }
}
