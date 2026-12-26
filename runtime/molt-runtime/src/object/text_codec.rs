//! One scanner for each text codec and one error protocol for all of them.
//!
//! A scanner stops at the first input it cannot convert and reports the span.
//! The driver asks the error handler, applies its answer and resumes there
//! (Objects/unicodeobject.c, `unicode_decode_call_errorhandler_writer` and
//! `unicode_encode_call_errorhandler`). The eight built-in handlers are
//! `Handler`. Every other name comes from the codec registry and runs Python.

use crate::TypeNameForm;
use crate::builtins::exceptions::{
    ExceptionValue, FieldFault, exception_field_is_missing, exception_typed_field_raw_bits,
    record_exception_owned, refuse_unicode_field, take_pending_kind, unicode_decode_error,
    unicode_encode_error, update_unicode_error,
};
use crate::builtins::type_names::object_type_name;
use crate::object::buffer_exports::ScopedBuffer;
use crate::object::ops_encoding::{
    CodecRuntimeClass, DecodeErrorSpan, DecodeFailure, DecodeTextError, EncodeError, EncodingKind,
    Endian, SurrogateEncoding, is_surrogate, native_endian, push_hex_escape, push_u16, push_u32,
    push_xmlcharref_ascii, read_u16, read_u32, unicode_escape_codepoint, unicode_name_escape,
};
use crate::{BuiltinExc, MoltObject, PyToken, exception_pending, obj_from_bits, raise_exception};
use molt_obj_model::ExceptionTypedField as Field;
use molt_obj_model::text_storage::{
    CodePoints, code_points, push_backslash_bytes, push_code_point,
};
use molt_stdlib_text::charmap_codecs_generated::{
    SingleByteCharmap, encode_single_byte_charmap_byte, single_byte_charmap,
};
use std::borrow::Cow;

/// A Python exception is pending in the thread state.
#[derive(Debug)]
pub(crate) struct Pending;

/// Input that stays in place while a handler or a mapping runs Python: a buffer
/// with its export, or bytes that this call owns. Only such input reaches a
/// decoder that can call Python.
pub(crate) trait Held {
    fn held(&self) -> &[u8];
}

impl Held for ScopedBuffer<'_, '_> {
    fn held(&self) -> &[u8] {
        self.as_slice()
    }
}

impl Held for Vec<u8> {
    fn held(&self) -> &[u8] {
        self
    }
}

/// The input of a host caller, which has no Python to run.
struct Host<'b>(&'b [u8]);

impl Held for Host<'_> {
    fn held(&self) -> &[u8] {
        self.0
    }
}

/// Held input without its byte order mark.
pub(crate) struct Unmarked<'b, H>(pub(crate) &'b H, pub(crate) usize);

impl<H: Held> Held for Unmarked<'_, H> {
    fn held(&self) -> &[u8] {
        &self.0.held()[self.1..]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Handler {
    Strict,
    Ignore,
    Replace,
    Xmlcharrefreplace,
    Backslashreplace,
    Namereplace,
    Surrogatepass,
    Surrogateescape,
}

pub(crate) enum Replacement {
    Text(Vec<u8>),
    Bytes(Vec<u8>),
}

impl Handler {
    pub(crate) const ALL: [Self; 8] = [
        Self::Strict,
        Self::Ignore,
        Self::Replace,
        Self::Xmlcharrefreplace,
        Self::Backslashreplace,
        Self::Namereplace,
        Self::Surrogatepass,
        Self::Surrogateescape,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Ignore => "ignore",
            Self::Replace => "replace",
            Self::Xmlcharrefreplace => "xmlcharrefreplace",
            Self::Backslashreplace => "backslashreplace",
            Self::Namereplace => "namereplace",
            Self::Surrogatepass => "surrogatepass",
            Self::Surrogateescape => "surrogateescape",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|handler| handler.name() == name)
    }

    /// The text for undecodable bytes and the position to resume at.
    pub(crate) fn decode(
        self,
        input: &[u8],
        start: usize,
        mut end: usize,
        encoding: Option<SurrogateEncoding>,
    ) -> Option<(Vec<u8>, usize)> {
        let mut out = Vec::new();
        let part = &input[start..end.max(start)];
        match self {
            Self::Ignore => (),
            Self::Replace => push_code_point(&mut out, 0xfffd),
            Self::Backslashreplace => push_backslash_bytes(&mut out, part),
            Self::Surrogateescape => {
                end = start;
                for &byte in part.iter().take(4).take_while(|byte| **byte >= 0x80) {
                    push_code_point(&mut out, 0xdc00 + u32::from(byte));
                    end += 1;
                }
                if end == start {
                    return None;
                }
            }
            Self::Surrogatepass => {
                let (point, width) = encoding?.decode(&input[start..])?;
                push_code_point(&mut out, point);
                end = start + width;
            }
            Self::Strict | Self::Xmlcharrefreplace | Self::Namereplace => return None,
        }
        Some((out, end))
    }

    /// The replacement for unencodable or, with `translate`, unmapped points.
    pub(crate) fn encode(
        self,
        translate: bool,
        points: impl Iterator<Item = u32>,
        encoding: Option<SurrogateEncoding>,
    ) -> Option<Replacement> {
        let mut out = Vec::new();
        if self == Self::Surrogatepass && encoding.is_none() {
            return None;
        }
        for point in points {
            match self {
                Self::Ignore => break,
                Self::Replace if translate => push_code_point(&mut out, 0xfffd),
                Self::Replace => out.push(b'?'),
                Self::Backslashreplace => {
                    out.extend_from_slice(unicode_escape_codepoint(point).as_bytes());
                }
                Self::Xmlcharrefreplace => push_xmlcharref_ascii(&mut out, point),
                Self::Namereplace => out.extend_from_slice(unicode_name_escape(point).as_bytes()),
                Self::Surrogateescape if (0xdc80..=0xdcff).contains(&point) => {
                    out.push(point as u8);
                }
                Self::Surrogatepass => encoding?.encode(&mut out, point)?,
                Self::Strict | Self::Surrogateescape => return None,
            }
        }
        Some(match self {
            Self::Surrogateescape | Self::Surrogatepass => Replacement::Bytes(out),
            _ => Replacement::Text(out),
        })
    }
}

/// What converts the input that the codec refuses.
pub(crate) enum Errors<'a, 'py> {
    Named(Handler),
    /// A host caller has no Python to run, so an unknown name is an error.
    Unknown(&'a str),
    Registered(Registered<'a, 'py>),
    /// The program registered its own function under a built-in name. Each
    /// codec consults the registry only for the names it does not answer.
    Replaced(Handler, Registered<'a, 'py>),
}

impl<'a, 'py> Errors<'a, 'py> {
    fn host(name: &'a str) -> Self {
        Handler::named(name).map_or(Self::Unknown(name), Self::Named)
    }

    /// `object` is the string to encode. A decoder has none: it gives its
    /// handler a bytes copy of the input.
    pub(crate) fn python(py: &'a PyToken<'py>, name: &'a str, object: Option<u64>) -> Self {
        let registered = || Registered {
            py,
            name,
            object,
            callback: None,
            exception: None,
        };
        match Handler::named(name) {
            None => Self::Registered(registered()),
            Some(handler) if crate::builtins::codec_registry::replaces(py, handler) => {
                Self::Replaced(handler, registered())
            }
            Some(handler) => Self::Named(handler),
        }
    }

    /// A decoder answers its built-in names itself.
    fn for_decoder(self, built_in: &[Handler]) -> Self {
        match self {
            Self::Replaced(handler, _) if built_in.contains(&handler) => Self::Named(handler),
            errors => errors,
        }
    }
}

/// A handler from the registry with the one exception object of this call.
/// The lookup waits for the first error, so valid input accepts any name.
pub(crate) struct Registered<'a, 'py> {
    py: &'a PyToken<'py>,
    name: &'a str,
    object: Option<u64>,
    callback: Option<ExceptionValue<'a, 'py>>,
    exception: Option<ExceptionValue<'a, 'py>>,
}

impl<'a, 'py> Registered<'a, 'py> {
    fn publish(
        &mut self,
        label: &str,
        input: Option<&[u8]>,
        span: DecodeErrorSpan,
    ) -> Result<u64, Pending> {
        let py = self.py;
        if self.callback.is_none() {
            let bits = crate::builtins::codec_registry::error_handler(py, self.name)?;
            self.callback = Some(ExceptionValue::adopt(py, bits));
        }
        let place = (span.start, span.end, span.reason);
        if let Some(exception) = &self.exception {
            if !update_unicode_error(py, exception.bits(), place) {
                return Err(Pending);
            }
            return Ok(exception.bits());
        }
        let exception = match (self.object, input) {
            (Some(object), _) => unicode_encode_error(py, label, object, place),
            (None, input) => {
                let object = crate::alloc_bytes(py, input.unwrap_or_default());
                if object.is_null() {
                    return Err(Pending);
                }
                let object = ExceptionValue::adopt(py, MoltObject::from_ptr(object).bits());
                unicode_decode_error(py, label, object.bits(), place)
            }
        }
        .ok_or(Pending)?;
        Ok(self.exception.insert(exception).bits())
    }

    /// Call the handler and split its answer. `message` is the one text for
    /// every wrong shape.
    fn call(
        &self,
        exception: u64,
        message: &str,
        text_only: bool,
    ) -> Result<(ExceptionValue<'a, 'py>, isize), Pending> {
        let py = self.py;
        let callback = self.callback.as_ref().expect("a published error has one");
        let result = ExceptionValue::adopt(py, unsafe {
            crate::call_callable1(py, callback.bits(), exception)
        });
        if exception_pending(py) {
            return Err(Pending);
        }
        let parts = obj_from_bits(result.bits()).as_ptr().and_then(|ptr| {
            unsafe {
                crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| match items {
                    [value, position] => Some([
                        ExceptionValue::pin(py, *value),
                        ExceptionValue::pin(py, *position),
                    ]),
                    _ => None,
                })
            }
            .flatten()
        });
        let is_text = |value: &ExceptionValue<'_, '_>| {
            obj_from_bits(value.bits())
                .as_ptr()
                .is_some_and(|ptr| unsafe { crate::object_type_id(ptr) == crate::TYPE_ID_STRING })
        };
        let Some([value, position]) = parts.filter(|[value, _]| !text_only || is_text(value))
        else {
            raise_exception::<()>(py, BuiltinExc::TypeError, message);
            return Err(Pending);
        };
        let position = crate::builtins::numbers::index_ssize_from_obj(py, position.bits());
        if exception_pending(py) {
            return Err(Pending);
        }
        Ok((value, position as isize))
    }

    fn resume(&self, position: isize, len: usize) -> Result<usize, Pending> {
        let adjusted = if position < 0 {
            position.wrapping_add(len as isize)
        } else {
            position
        };
        if (0..=len as isize).contains(&adjusted) {
            return Ok(adjusted as usize);
        }
        raise_exception::<()>(
            self.py,
            BuiltinExc::IndexError,
            &format!("position {adjusted} from error handler out of bounds"),
        );
        Err(Pending)
    }

    fn decode(
        &mut self,
        label: &str,
        input: &mut Vec<u8>,
        span: DecodeErrorSpan,
        out: &mut Vec<u8>,
    ) -> Result<usize, Pending> {
        let py = self.py;
        let exception = self.publish(label, Some(input), span)?;
        let field = || unsafe {
            obj_from_bits(exception)
                .as_ptr()
                .and_then(|ptr| exception_typed_field_raw_bits(ptr, Field::UnicodeObject))
                .filter(|&bits| !exception_field_is_missing(bits))
        };
        let before = field().map(|bits| ExceptionValue::pin(py, bits));
        const MESSAGE: &str = "decoding error handler must return (str, int) tuple";
        let (text, position) = self.call(exception, MESSAGE, true)?;
        // A handler can give the decoder a new input.
        let after = field().map(|bits| ExceptionValue::pin(py, bits));
        let after = after.as_ref().map(ExceptionValue::bits);
        if after != before.as_ref().map(ExceptionValue::bits) {
            let replaced = after
                .and_then(|bits| obj_from_bits(bits).as_ptr())
                .filter(|&ptr| unsafe { crate::object_type_id(ptr) == crate::TYPE_ID_BYTES })
                .and_then(|ptr| unsafe { crate::bytes_like_slice(ptr) });
            let Some(replaced) = replaced else {
                let fault = after.map_or(FieldFault::Unset, |_| FieldFault::BytesRequired);
                refuse_unicode_field(py, "object", fault);
                return Err(Pending);
            };
            *input = replaced.to_vec();
        }
        let position = self.resume(position, input.len())?;
        unsafe {
            crate::object::ops_format::with_string_bytes(obj_from_bits(text.bits()), |text| {
                out.extend_from_slice(text);
            })
        };
        Ok(position)
    }

    fn encode(
        &mut self,
        label: &str,
        len: usize,
        span: DecodeErrorSpan,
    ) -> Result<(Replacement, usize), Pending> {
        const MESSAGE: &str = "encoding error handler must return (str/bytes, int) tuple";
        let exception = self.publish(label, None, span)?;
        let (value, position) = self.call(exception, MESSAGE, false)?;
        let object = obj_from_bits(value.bits());
        let replacement = unsafe {
            crate::object::ops_format::with_string_bytes(object, |text| {
                Replacement::Text(text.to_vec())
            })
            .or_else(|| {
                object
                    .as_ptr()
                    .filter(|&ptr| crate::object_type_id(ptr) == crate::TYPE_ID_BYTES)
                    .and_then(|ptr| crate::bytes_like_slice(ptr))
                    .map(|bytes| Replacement::Bytes(bytes.to_vec()))
            })
        };
        let Some(replacement) = replacement else {
            raise_exception::<()>(self.py, BuiltinExc::TypeError, MESSAGE);
            return Err(Pending);
        };
        Ok((replacement, self.resume(position, len)?))
    }

    /// The codec cannot encode the replacement. The call's own exception,
    /// with the current span, is the error.
    fn refuse(&mut self, label: &str, span: DecodeErrorSpan) -> Pending {
        if self.publish(label, None, span).is_ok()
            && let Some(exception) = self.exception.take()
        {
            record_exception_owned(self.py, crate::ptr_from_bits(exception.into_bits()));
        }
        Pending
    }
}

pub(crate) enum Scan {
    /// The scanner read up to here. Input after it waits for more data.
    Done(usize),
    Invalid(DecodeErrorSpan),
}

fn invalid(start: usize, end: usize, reason: &'static str) -> Scan {
    Scan::Invalid(DecodeErrorSpan { start, end, reason })
}

pub(crate) trait Decoder {
    /// The handlers that the CPython codec answers without the registry and
    /// without an exception object.
    const BUILT_IN: &'static [Handler] = &[];
    /// The scanner itself runs Python, so it reads a copy of the input.
    const RUNS_PYTHON: bool = false;
    fn label(&self) -> &'static str;
    /// Decode from `at`. Without `last`, an incomplete tail is not an error.
    fn scan(
        &mut self,
        input: &[u8],
        at: usize,
        last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending>;
}

/// Decode `input` from `at`. Returns the text and the end of the consumed input.
pub(crate) fn decode<D: Decoder>(
    py: &PyToken<'_>,
    decoder: &mut D,
    errors: &str,
    input: &impl Held,
    at: usize,
    last: bool,
) -> Result<(Vec<u8>, usize), DecodeTextError> {
    run(decoder, Errors::python(py, errors, None), input, at, last)
}

#[cfg(test)]
pub(crate) fn decode_host<D: Decoder>(
    decoder: &mut D,
    errors: &str,
    input: &[u8],
    last: bool,
) -> Result<(Vec<u8>, usize), DecodeTextError> {
    run(decoder, Errors::host(errors), &Host(input), 0, last)
}

fn run<D: Decoder>(
    decoder: &mut D,
    errors: Errors<'_, '_>,
    held: &impl Held,
    mut at: usize,
    last: bool,
) -> Result<(Vec<u8>, usize), DecodeTextError> {
    let mut errors = errors.for_decoder(D::BUILT_IN);
    let label = decoder.label();
    let encoding = SurrogateEncoding::parse(label);
    // Python can write into the caller's buffer, so no slice of it is alive
    // while Python runs. The first call moves the decoder to a copy.
    let mut copy = D::RUNS_PYTHON.then(|| held.held().to_vec());
    let mut out = Vec::with_capacity(held.held().len());
    // The first exception that a handler receives keeps its arguments.
    let mut initial = None;
    loop {
        let input = copy.as_deref().unwrap_or_else(|| held.held());
        let span = match decoder.scan(input, at, last, &mut out) {
            Ok(Scan::Done(end)) => return Ok((out, end)),
            Ok(Scan::Invalid(span)) => span,
            Err(Pending) => return Err(DecodeTextError::Raised),
        };
        at = match &mut errors {
            Errors::Unknown(name) => {
                return Err(DecodeTextError::UnknownErrorHandler((*name).to_owned()));
            }
            Errors::Named(handler @ (Handler::Xmlcharrefreplace | Handler::Namereplace)) => {
                return Err(DecodeTextError::UnknownErrorHandler(
                    handler.name().to_owned(),
                ));
            }
            Errors::Named(handler) => {
                let Some((text, end)) = handler.decode(input, span.start, span.end, encoding)
                else {
                    let failure = if span.end == span.start + 1 {
                        DecodeFailure::Byte {
                            pos: span.start,
                            byte: input[span.start],
                            message: span.reason,
                        }
                    } else {
                        DecodeFailure::Range {
                            start: span.start,
                            end: span.end - 1,
                            message: span.reason,
                        }
                    };
                    return Err(DecodeTextError::Failure(
                        failure,
                        label.to_owned(),
                        0,
                        initial,
                    ));
                };
                if !D::BUILT_IN.contains(handler) {
                    initial.get_or_insert(span);
                }
                out.extend_from_slice(&text);
                end
            }
            Errors::Registered(registered) | Errors::Replaced(_, registered) => {
                let input = copy.get_or_insert_with(|| held.held().to_vec());
                registered
                    .decode(label, input, span, &mut out)
                    .map_err(|Pending| DecodeTextError::Raised)?
            }
        };
    }
}

pub(crate) struct Utf8;

impl Decoder for Utf8 {
    const BUILT_IN: &'static [Handler] =
        &[Handler::Ignore, Handler::Replace, Handler::Surrogateescape];
    fn label(&self) -> &'static str {
        "utf-8"
    }
    fn scan(
        &mut self,
        input: &[u8],
        at: usize,
        last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        let tail = &input[at..];
        let valid = match std::str::from_utf8(tail) {
            Ok(_) => tail.len(),
            Err(error) => error.valid_up_to(),
        };
        out.extend_from_slice(&tail[..valid]);
        let at = at + valid;
        let Some(&first) = input.get(at) else {
            return Ok(Scan::Done(at));
        };
        let needed = match first {
            0xc2..=0xdf => 1,
            0xe0..=0xef => 2,
            0xf0..=0xf4 => 3,
            _ => return Ok(invalid(at, at + 1, "invalid start byte")),
        };
        // A surrogate prefix at the end of a non-final input waits for its
        // third byte, whatever the handler.
        if !last && matches!(input[at..], [0xed, 0xa0..=0xbf]) {
            return Ok(Scan::Done(at));
        }
        for offset in 1..=needed {
            let Some(&byte) = input.get(at + offset) else {
                return Ok(if last {
                    invalid(at, at + offset, "unexpected end of data")
                } else {
                    Scan::Done(at)
                });
            };
            // The span excludes the byte that breaks the sequence. The second
            // byte refuses overlong forms, surrogates and points past U+10FFFF.
            let low = match (offset, first) {
                (1, 0xe0) => 0xa0,
                (1, 0xf0) => 0x90,
                _ => 0x80,
            };
            let high = match (offset, first) {
                (1, 0xed) => 0x9f,
                (1, 0xf4) => 0x8f,
                _ => 0xbf,
            };
            if !(low..=high).contains(&byte) {
                return Ok(invalid(at, at + offset, "invalid continuation byte"));
            }
        }
        unreachable!("the UTF-8 validator and the scanner disagree")
    }
}

pub(crate) struct Ascii;

impl Decoder for Ascii {
    const BUILT_IN: &'static [Handler] =
        &[Handler::Ignore, Handler::Replace, Handler::Surrogateescape];
    fn label(&self) -> &'static str {
        "ascii"
    }
    fn scan(
        &mut self,
        input: &[u8],
        at: usize,
        _last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        let tail = &input[at..];
        let valid = tail
            .iter()
            .position(|byte| !byte.is_ascii())
            .unwrap_or(tail.len());
        out.extend_from_slice(&tail[..valid]);
        let at = at + valid;
        Ok(if at == input.len() {
            Scan::Done(at)
        } else {
            invalid(at, at + 1, "ordinal not in range(128)")
        })
    }
}

pub(crate) struct Latin1;

impl Decoder for Latin1 {
    fn label(&self) -> &'static str {
        "latin-1"
    }
    fn scan(
        &mut self,
        input: &[u8],
        at: usize,
        _last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        for &byte in &input[at..] {
            push_code_point(out, u32::from(byte));
        }
        Ok(Scan::Done(input.len()))
    }
}

pub(crate) const UNDEFINED: &str = "character maps to <undefined>";
pub(crate) const CHARMAP_BUILT_IN: &[Handler] = &[
    Handler::Strict,
    Handler::Ignore,
    Handler::Replace,
    Handler::Xmlcharrefreplace,
];

impl Decoder for &'static SingleByteCharmap {
    fn label(&self) -> &'static str {
        "charmap"
    }
    fn scan(
        &mut self,
        input: &[u8],
        at: usize,
        _last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        for (at, &byte) in input.iter().enumerate().skip(at) {
            let Some(point) = self.decode(byte) else {
                return Ok(invalid(at, at + 1, UNDEFINED));
            };
            push_code_point(out, point);
        }
        Ok(Scan::Done(input.len()))
    }
}

/// `invalid` is the first escape that CPython keeps as text but deprecates.
#[derive(Default)]
pub(crate) struct UnicodeEscape {
    pub(crate) invalid: Option<u32>,
}

impl Decoder for UnicodeEscape {
    fn label(&self) -> &'static str {
        "unicodeescape"
    }
    fn scan(
        &mut self,
        input: &[u8],
        mut at: usize,
        last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        use molt_obj_model::unicode_escape::{EscapeError, decode_escape};
        while let Some(&byte) = input.get(at) {
            if byte != b'\\' {
                push_code_point(out, u32::from(byte));
                at += 1;
                continue;
            }
            match decode_escape(input, at, unicode_names2::character) {
                Ok((length, point)) => {
                    if length == 1 {
                        self.invalid.get_or_insert(u32::from(input[at + 1]));
                    } else if length == 4
                        && let Some(point @ 0x100..) = point
                    {
                        // Only an octal escape above 0o377 has this length.
                        self.invalid.get_or_insert(point);
                    }
                    if let Some(point) = point {
                        push_code_point(out, point);
                    }
                    at += length;
                }
                Err(EscapeError::TrailingBackslash) if last => {
                    return Ok(invalid(at, at + 1, "\\ at end of string"));
                }
                Err(EscapeError::Invalid {
                    end,
                    message,
                    truncated,
                }) if last || !truncated => return Ok(invalid(at, end + 1, message)),
                Err(_) => return Ok(Scan::Done(at)),
            }
        }
        Ok(Scan::Done(at))
    }
}

pub(crate) struct RawUnicodeEscape;

impl Decoder for RawUnicodeEscape {
    fn label(&self) -> &'static str {
        "rawunicodeescape"
    }
    fn scan(
        &mut self,
        input: &[u8],
        mut at: usize,
        last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        while let Some(&byte) = input.get(at) {
            let (digits, message) = match input.get(at + 1) {
                None if byte == b'\\' && !last => return Ok(Scan::Done(at)),
                Some(b'u') if byte == b'\\' => (4, "truncated \\uXXXX escape"),
                Some(b'U') if byte == b'\\' => (8, "truncated \\UXXXXXXXX escape"),
                next => {
                    push_code_point(out, u32::from(byte));
                    at += 1;
                    // A backslash protects the next byte from a second look.
                    if let Some(&next) = next.filter(|_| byte == b'\\') {
                        push_code_point(out, u32::from(next));
                        at += 1;
                    }
                    continue;
                }
            };
            let mut point = 0;
            for index in at + 2..at + 2 + digits {
                let Some(&byte) = input.get(index) else {
                    return Ok(if last {
                        invalid(at, index, message)
                    } else {
                        Scan::Done(at)
                    });
                };
                let Some(digit) = char::from(byte).to_digit(16) else {
                    return Ok(invalid(at, index, message));
                };
                point = (point << 4) | digit;
            }
            if point > 0x10ffff {
                return Ok(invalid(at, at + 2 + digits, "\\Uxxxxxxxx out of range"));
            }
            push_code_point(out, point);
            at += 2 + digits;
        }
        Ok(Scan::Done(at))
    }
}

pub(crate) struct Utf7;

impl Decoder for Utf7 {
    fn label(&self) -> &'static str {
        "utf7"
    }
    fn scan(
        &mut self,
        input: &[u8],
        mut at: usize,
        last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        let sextet = |byte: u8| match byte {
            b'A'..=b'Z' => Some(u32::from(byte - b'A')),
            b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        };
        while let Some(&byte) = input.get(at) {
            if byte != b'+' {
                if !byte.is_ascii() {
                    return Ok(invalid(at, at + 1, "unexpected special character"));
                }
                out.push(byte);
                at += 1;
                continue;
            }
            let start = at;
            at += 1;
            match input.get(at) {
                Some(b'-') => {
                    out.push(b'+');
                    at += 1;
                    continue;
                }
                Some(&next) if sextet(next).is_none() => {
                    return Ok(invalid(start, at + 1, "ill-formed sequence"));
                }
                _ => {}
            }
            // A shifted section: UTF-16 units in base 64.
            let mark = out.len();
            let (mut pending, mut bits, mut high) = (0_u32, 0_u32, None::<u32>);
            while let Some(value) = input.get(at).and_then(|&byte| sextet(byte)) {
                at += 1;
                pending = (pending << 6) | value;
                bits += 6;
                if bits < 16 {
                    continue;
                }
                bits -= 16;
                let unit = pending >> bits;
                pending &= (1 << bits) - 1;
                if let Some(first) = high.take() {
                    if (0xdc00..=0xdfff).contains(&unit) {
                        push_code_point(
                            out,
                            0x10000_u32 + ((first - 0xd800) << 10) + unit - 0xdc00,
                        );
                        continue;
                    }
                    push_code_point(out, first);
                }
                if (0xd800..=0xdbff).contains(&unit) {
                    high = Some(unit);
                } else {
                    push_code_point(out, unit);
                }
            }
            let Some(&next) = input.get(at) else {
                if !last {
                    // The whole section waits for its end.
                    out.truncate(mark);
                    return Ok(Scan::Done(start));
                }
                if high.is_some() || bits >= 6 || pending != 0 {
                    return Ok(invalid(start, at, "unterminated shift sequence"));
                }
                break;
            };
            if bits >= 6 {
                return Ok(invalid(
                    start,
                    at + 1,
                    "partial character in shift sequence",
                ));
            }
            if pending != 0 {
                return Ok(invalid(
                    start,
                    at + 1,
                    "non-zero padding bits in shift sequence",
                ));
            }
            if let Some(high) = high
                && next.is_ascii()
            {
                push_code_point(out, high);
            }
            at += usize::from(next == b'-');
        }
        Ok(Scan::Done(at))
    }
}

pub(crate) struct Utf16(pub(crate) Endian);

impl Decoder for Utf16 {
    fn label(&self) -> &'static str {
        match self.0 {
            Endian::Little => "utf-16-le",
            Endian::Big => "utf-16-be",
        }
    }
    fn scan(
        &mut self,
        input: &[u8],
        mut at: usize,
        last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        while at < input.len() {
            let incomplete = |reason| {
                Ok(if last {
                    invalid(at, input.len(), reason)
                } else {
                    Scan::Done(at)
                })
            };
            if input.len() - at < 2 {
                return incomplete("truncated data");
            }
            let unit = u32::from(read_u16(input, at, self.0));
            match unit {
                0xd800..=0xdbff => {
                    if input.len() - at < 4 {
                        return incomplete("unexpected end of data");
                    }
                    let next = u32::from(read_u16(input, at + 2, self.0));
                    if !(0xdc00..=0xdfff).contains(&next) {
                        return Ok(invalid(at, at + 2, "illegal UTF-16 surrogate"));
                    }
                    push_code_point(out, 0x10000 + ((unit - 0xd800) << 10) + next - 0xdc00);
                    at += 4;
                }
                0xdc00..=0xdfff => return Ok(invalid(at, at + 2, "illegal encoding")),
                _ => {
                    push_code_point(out, unit);
                    at += 2;
                }
            }
        }
        Ok(Scan::Done(at))
    }
}

pub(crate) struct Utf32(pub(crate) Endian);

impl Decoder for Utf32 {
    fn label(&self) -> &'static str {
        match self.0 {
            Endian::Little => "utf-32-le",
            Endian::Big => "utf-32-be",
        }
    }
    fn scan(
        &mut self,
        input: &[u8],
        mut at: usize,
        last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        while at < input.len() {
            if input.len() - at < 4 {
                return Ok(if last {
                    invalid(at, input.len(), "truncated data")
                } else {
                    Scan::Done(at)
                });
            }
            let point = read_u32(input, at, self.0);
            if is_surrogate(point) {
                return Ok(invalid(
                    at,
                    at + 4,
                    "code point in surrogate code point range(0xd800, 0xe000)",
                ));
            }
            if point > 0x10ffff {
                return Ok(invalid(at, at + 4, "code point not in range(0x110000)"));
            }
            push_code_point(out, point);
            at += 4;
        }
        Ok(Scan::Done(at))
    }
}

pub(crate) trait Encoder {
    /// The handlers that the CPython codec answers without the registry. A
    /// built-in `surrogateescape` stops at the first code point of the run
    /// that does not hold an escaped byte.
    const BUILT_IN: &'static [Handler] = &[];
    fn label(&self) -> &'static str;
    fn reason(&self) -> &'static str;
    /// Encode one code point, or answer false when the codec has no form for it.
    fn put(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending>;
    /// Encode one code point of a handler's text.
    fn put_replacement(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
        self.put(out, point)
    }
    /// The error span covers the whole run of code points without a form.
    fn reports_runs(&self) -> bool {
        true
    }
    /// The length of a handler's bytes must be a multiple of this.
    fn unit(&self) -> usize {
        1
    }
}

/// Move `points` from code point `at` to `target` over the shorter way.
fn seek<'b>(input: &'b [u8], points: &mut CodePoints<'b>, at: usize, target: usize) {
    if let Some(ahead) = target.checked_sub(at) {
        if let Some(skip) = ahead.checked_sub(1) {
            points.nth(skip);
        }
        return;
    }
    let mut offset = input.len() - points.rest().len();
    for _ in target..at {
        offset -= 1;
        while input[offset] & 0xc0 == 0x80 {
            offset -= 1;
        }
    }
    *points = code_points(&input[offset..]);
}

/// Encode the text of the string `object`. Error positions count code points.
pub(crate) fn encode<E: Encoder>(
    py: &PyToken<'_>,
    encoder: &mut E,
    errors: &str,
    object: u64,
    input: &[u8],
) -> Result<Vec<u8>, EncodeError> {
    encode_run(encoder, Errors::python(py, errors, Some(object)), input)
}

fn encode_run<E: Encoder>(
    encoder: &mut E,
    mut errors: Errors<'_, '_>,
    input: &[u8],
) -> Result<Vec<u8>, EncodeError> {
    let raised = |Pending| EncodeError::Raised;
    let label = encoder.label();
    let encoding = SurrogateEncoding::parse(label);
    let mut out = Vec::with_capacity(input.len());
    let mut points = code_points(input);
    let mut at = 0;
    let mut len = None;
    // The first exception that a handler receives keeps its arguments.
    let mut initial = None;
    while let Some(point) = points.next() {
        if encoder.put(&mut out, point).map_err(raised)? {
            at += 1;
            continue;
        }
        let mut run = vec![point];
        if encoder.reports_runs() {
            let mut unused = Vec::new();
            let mut ahead = points.clone();
            while let Some(next) = ahead.next() {
                if encoder.put(&mut unused, next).map_err(raised)? {
                    break;
                }
                unused.clear();
                run.push(next);
                points = ahead.clone();
            }
        }
        let mut span = DecodeErrorSpan {
            start: at,
            end: at + run.len(),
            reason: encoder.reason(),
        };
        at = span.end;
        let mut refused = &run[..];
        // The handler of this run. A codec answers its built-in names itself,
        // whatever the program registered. For `surrogateescape` it writes the
        // escaped bytes at the start of the run, and the registry has the rest.
        let named = match errors {
            Errors::Named(handler) | Errors::Replaced(handler, _) => Some(handler),
            Errors::Registered(_) | Errors::Unknown(_) => None,
        };
        let mut inline = named.is_some_and(|handler| E::BUILT_IN.contains(&handler));
        if inline && named == Some(Handler::Surrogateescape) {
            while let [point @ 0xdc80..=0xdcff, rest @ ..] = refused {
                out.push(*point as u8);
                refused = rest;
                span.start += 1;
            }
            if refused.is_empty() {
                continue;
            }
            inline = false;
        }
        let mut call = match &mut errors {
            Errors::Unknown(name) => {
                return Err(EncodeError::UnknownErrorHandler((*name).to_owned()));
            }
            Errors::Named(_) => None,
            Errors::Replaced(..) if inline => None,
            Errors::Registered(registered) | Errors::Replaced(_, registered) => Some(registered),
        };
        let replacement = match (&mut call, named) {
            (Some(registered), _) => {
                let len = *len.get_or_insert_with(|| code_points(input).count());
                let (replacement, resume) = registered.encode(label, len, span).map_err(raised)?;
                seek(input, &mut points, at, resume);
                at = resume;
                Some(replacement)
            }
            (None, Some(handler)) => {
                if !inline {
                    initial.get_or_insert(span);
                }
                handler.encode(false, refused.iter().copied(), encoding)
            }
            (None, None) => unreachable!("a run without a call has a named handler"),
        };
        let accepted = match replacement {
            None => false,
            Some(Replacement::Bytes(bytes)) => {
                out.extend_from_slice(&bytes);
                bytes.len().is_multiple_of(encoder.unit())
            }
            Some(Replacement::Text(text)) => {
                let mut accepted = true;
                for point in code_points(&text) {
                    accepted = encoder.put_replacement(&mut out, point).map_err(raised)?;
                    if !accepted {
                        break;
                    }
                }
                accepted
            }
        };
        if !accepted {
            return Err(match call {
                Some(registered) => raised(registered.refuse(label, span)),
                None => EncodeError::InvalidSequence {
                    encoding: label,
                    span,
                    initial,
                },
            });
        }
    }
    Ok(out)
}

const SURROGATES: &str = "surrogates not allowed";

impl Encoder for Utf8 {
    const BUILT_IN: &'static [Handler] = &[
        Handler::Ignore,
        Handler::Replace,
        Handler::Surrogateescape,
        Handler::Surrogatepass,
        Handler::Backslashreplace,
        Handler::Xmlcharrefreplace,
    ];
    fn label(&self) -> &'static str {
        "utf-8"
    }
    fn reason(&self) -> &'static str {
        SURROGATES
    }
    fn put(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
        let valid = !is_surrogate(point);
        if valid {
            push_code_point(out, point);
        }
        Ok(valid)
    }
    fn put_replacement(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
        Ok(point < 0x80 && self.put(out, point)?)
    }
}

/// The codecs whose bytes are the first code points.
macro_rules! ordinal_encoder {
    ($codec:ty, $label:literal, $limit:literal, $reason:literal) => {
        impl Encoder for $codec {
            const BUILT_IN: &'static [Handler] = &[
                Handler::Strict,
                Handler::Ignore,
                Handler::Replace,
                Handler::Surrogateescape,
                Handler::Backslashreplace,
                Handler::Xmlcharrefreplace,
            ];
            fn label(&self) -> &'static str {
                $label
            }
            fn reason(&self) -> &'static str {
                $reason
            }
            fn put(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
                let valid = point < $limit;
                if valid {
                    out.push(point as u8);
                }
                Ok(valid)
            }
        }
    };
}
ordinal_encoder!(Ascii, "ascii", 0x80, "ordinal not in range(128)");
ordinal_encoder!(Latin1, "latin-1", 0x100, "ordinal not in range(256)");

impl Encoder for &'static SingleByteCharmap {
    const BUILT_IN: &'static [Handler] = CHARMAP_BUILT_IN;
    fn label(&self) -> &'static str {
        "charmap"
    }
    fn reason(&self) -> &'static str {
        UNDEFINED
    }
    fn put(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
        let byte = encode_single_byte_charmap_byte(self, point);
        out.extend(byte);
        Ok(byte.is_some())
    }
}

/// One encoder for the two fixed-order codecs and the marked one, whose
/// caller writes the byte order mark.
pub(crate) struct Utf16Encoder {
    pub(crate) endian: Endian,
    pub(crate) label: &'static str,
}

impl Encoder for Utf16Encoder {
    fn label(&self) -> &'static str {
        self.label
    }
    fn reason(&self) -> &'static str {
        SURROGATES
    }
    fn put(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
        match point {
            0xd800..=0xdfff => return Ok(false),
            0..=0xffff => push_u16(out, point as u16, self.endian),
            _ => {
                let value = point - 0x10000;
                push_u16(out, 0xd800 | (value >> 10) as u16, self.endian);
                push_u16(out, 0xdc00 | (value & 0x3ff) as u16, self.endian);
            }
        }
        Ok(true)
    }
    fn put_replacement(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
        Ok(point < 0x80 && self.put(out, point)?)
    }
    fn reports_runs(&self) -> bool {
        false
    }
    fn unit(&self) -> usize {
        2
    }
}

pub(crate) struct Utf32Encoder {
    pub(crate) endian: Endian,
    pub(crate) label: &'static str,
}

impl Encoder for Utf32Encoder {
    fn label(&self) -> &'static str {
        self.label
    }
    fn reason(&self) -> &'static str {
        SURROGATES
    }
    fn put(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
        let valid = !is_surrogate(point);
        if valid {
            push_u32(out, point, self.endian);
        }
        Ok(valid)
    }
    fn put_replacement(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
        Ok(point < 0x80 && self.put(out, point)?)
    }
    fn reports_runs(&self) -> bool {
        false
    }
    fn unit(&self) -> usize {
        4
    }
}

/// `unicode_escape` has a form for every code point.
fn encode_unicode_escape(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    for point in code_points(input) {
        match point {
            0x5c => out.extend_from_slice(b"\\\\"),
            0x09 => out.extend_from_slice(b"\\t"),
            0x0a => out.extend_from_slice(b"\\n"),
            0x0d => out.extend_from_slice(b"\\r"),
            0x20..=0x7e => out.push(point as u8),
            0..=0xff => push_hex_escape(&mut out, b'x', point, 2),
            _ => push_long_escape(&mut out, point),
        }
    }
    out
}

/// `raw_unicode_escape` writes the first 256 code points as they are.
pub(crate) fn encode_raw_unicode_escape(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    for point in code_points(input) {
        match point {
            0..=0xff => out.push(point as u8),
            _ => push_long_escape(&mut out, point),
        }
    }
    out
}

fn push_long_escape(out: &mut Vec<u8>, point: u32) {
    if point <= 0xffff {
        push_hex_escape(out, b'u', point, 4);
    } else {
        push_hex_escape(out, b'U', point, 8);
    }
}

/// A codec that a Python mapping defines (`PyUnicode_DecodeCharmap` and
/// `_PyUnicode_EncodeCharmap`). The mapping's own code can run for each item.
pub(crate) struct Mapping<'a, 'py> {
    pub(crate) py: &'a PyToken<'py>,
    pub(crate) bits: u64,
}

impl<'a, 'py> Mapping<'a, 'py> {
    /// The item for `key`. A LookupError and None both mean undefined.
    fn item(&self, key: u32) -> Result<Option<ExceptionValue<'a, 'py>>, Pending> {
        let key = MoltObject::from_int(i64::from(key)).bits();
        let item = ExceptionValue::adopt(
            self.py,
            crate::molt_getitem_builtin_attached_body(self.py, self.bits, key),
        );
        if exception_pending(self.py) {
            if !take_pending_kind(self.py, BuiltinExc::LookupError) {
                return Err(Pending);
            }
            return Ok(None);
        }
        Ok((!obj_from_bits(item.bits()).is_none()).then_some(item))
    }

    fn refuse<T>(&self, message: &str) -> Result<T, Pending> {
        raise_exception::<()>(self.py, BuiltinExc::TypeError, message);
        Err(Pending)
    }
}

impl Decoder for Mapping<'_, '_> {
    const RUNS_PYTHON: bool = true;
    fn label(&self) -> &'static str {
        "charmap"
    }
    fn scan(
        &mut self,
        input: &[u8],
        at: usize,
        _last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        const HOLE: u32 = 0xfffe;
        for (at, &byte) in input.iter().enumerate().skip(at) {
            let undefined = Ok(invalid(at, at + 1, UNDEFINED));
            let Some(item) = self.item(u32::from(byte))? else {
                return undefined;
            };
            let object = obj_from_bits(item.bits());
            let mark = out.len();
            let text = unsafe {
                crate::object::ops_format::with_string_bytes(object, |text| {
                    out.extend_from_slice(text);
                })
            };
            if text.is_some() {
                if code_points(&out[mark..]).eq([HOLE]) {
                    out.truncate(mark);
                    return undefined;
                }
                continue;
            }
            let Some(point) = crate::builtins::numbers::bounded_integral_bits(item.bits()) else {
                return self.refuse("character mapping must return integer, None or str");
            };
            match point.ok().and_then(|point| u32::try_from(point).ok()) {
                Some(HOLE) => return undefined,
                Some(point @ 0..=0x10ffff) => push_code_point(out, point),
                _ => return self.refuse("character mapping must be in range(0x110000)"),
            }
        }
        Ok(Scan::Done(input.len()))
    }
}

/// A decoding table in a string: byte N maps to code point N.
pub(crate) struct StringTable(pub(crate) Vec<u32>);

impl Decoder for StringTable {
    fn label(&self) -> &'static str {
        "charmap"
    }
    fn scan(
        &mut self,
        input: &[u8],
        at: usize,
        _last: bool,
        out: &mut Vec<u8>,
    ) -> Result<Scan, Pending> {
        for (at, &byte) in input.iter().enumerate().skip(at) {
            match self.0.get(usize::from(byte)) {
                None | Some(0xfffe) => return Ok(invalid(at, at + 1, UNDEFINED)),
                Some(&point) => push_code_point(out, point),
            }
        }
        Ok(Scan::Done(input.len()))
    }
}

impl Encoder for Mapping<'_, '_> {
    const BUILT_IN: &'static [Handler] = CHARMAP_BUILT_IN;
    fn label(&self) -> &'static str {
        "charmap"
    }
    fn reason(&self) -> &'static str {
        UNDEFINED
    }
    fn put(&mut self, out: &mut Vec<u8>, point: u32) -> Result<bool, Pending> {
        let Some(item) = self.item(point)? else {
            return Ok(false);
        };
        let object = obj_from_bits(item.bits());
        let bytes = object
            .as_ptr()
            .filter(|&ptr| unsafe { crate::object_type_id(ptr) == crate::TYPE_ID_BYTES })
            .and_then(|ptr| unsafe { crate::bytes_like_slice(ptr) });
        if let Some(bytes) = bytes {
            out.extend_from_slice(bytes);
            return Ok(true);
        }
        let Some(value) = crate::builtins::numbers::bounded_integral_bits(item.bits()) else {
            let name = object_type_name(self.py, TypeNameForm::TpName400, object.bits());
            return self.refuse(&format!(
                "character mapping must return integer, bytes or None, not {name:.400}"
            ));
        };
        let Some(byte) = value.ok().and_then(|value| u8::try_from(value).ok()) else {
            return self.refuse("character mapping must be in range(256)");
        };
        out.push(byte);
        Ok(true)
    }
}

/// The byte order and the length of the mark at the start of `input`.
pub(crate) fn utf16_mark(input: &[u8]) -> Option<(Endian, usize)> {
    match input {
        [0xff, 0xfe, ..] => Some((Endian::Little, 2)),
        [0xfe, 0xff, ..] => Some((Endian::Big, 2)),
        _ => None,
    }
}

pub(crate) fn utf32_mark(input: &[u8]) -> Option<(Endian, usize)> {
    match input {
        [0xff, 0xfe, 0, 0, ..] => Some((Endian::Little, 4)),
        [0, 0, 0xfe, 0xff, ..] => Some((Endian::Big, 4)),
        _ => None,
    }
}

/// Valid input of the codecs that share the ASCII bytes, or of UTF-8, is its
/// own storage form. The error handler is then never read, and the caller
/// makes the only copy.
fn unchanged(kind: EncodingKind, input: &[u8]) -> bool {
    match kind.runtime_class() {
        CodecRuntimeClass::Utf8 => std::str::from_utf8(input).is_ok(),
        CodecRuntimeClass::Ascii | CodecRuntimeClass::Latin1 | CodecRuntimeClass::Charmap => {
            input.is_ascii()
        }
        _ => false,
    }
}

/// Decode a whole input. Returns the text and the label of the codec that ran.
pub(crate) fn decode_kind<'b>(
    py: &PyToken<'_>,
    kind: EncodingKind,
    errors: &str,
    input: &'b impl Held,
) -> Result<(Cow<'b, [u8]>, &'static str), DecodeTextError> {
    decode_whole(kind, || Errors::python(py, errors, None), input)
}

/// `decode_kind` for a caller without Python: only the built-in handlers run.
pub(crate) fn decode_kind_host(
    kind: EncodingKind,
    errors: &str,
    input: &[u8],
) -> Result<(Vec<u8>, &'static str), DecodeTextError> {
    decode_whole(kind, || Errors::host(errors), &Host(input))
        .map(|(text, label)| (text.into_owned(), label))
}

fn decode_whole<'b, 'a, 'py: 'a>(
    kind: EncodingKind,
    errors: impl FnOnce() -> Errors<'a, 'py>,
    held: &'b impl Held,
) -> Result<(Cow<'b, [u8]>, &'static str), DecodeTextError> {
    fn whole<'b, D: Decoder>(
        mut decoder: D,
        errors: Errors<'_, '_>,
        input: &impl Held,
        at: usize,
    ) -> Result<(Cow<'b, [u8]>, &'static str), DecodeTextError> {
        let (text, _) = run(&mut decoder, errors, input, at, true)?;
        Ok((Cow::Owned(text), decoder.label()))
    }
    let input = held.held();
    if unchanged(kind, input) {
        let label = match kind.runtime_class() {
            CodecRuntimeClass::Utf8 => Decoder::label(&Utf8),
            CodecRuntimeClass::Ascii => Decoder::label(&Ascii),
            CodecRuntimeClass::Latin1 => Decoder::label(&Latin1),
            _ => "charmap",
        };
        return Ok((Cow::Borrowed(input), label));
    }
    let utf16 = utf16_mark(input).unwrap_or((native_endian(), 0));
    let utf32 = utf32_mark(input).unwrap_or((native_endian(), 0));
    let mark = 3 * usize::from(input.starts_with(b"\xef\xbb\xbf"));
    let errors = errors();
    match kind.runtime_class() {
        CodecRuntimeClass::Utf8 => whole(Utf8, errors, held, 0),
        CodecRuntimeClass::Utf8Sig => {
            whole(Utf8, errors, &Unmarked(held, mark), 0).map_err(|error| match error {
                DecodeTextError::Failure(failure, label, _, initial) => {
                    DecodeTextError::Failure(failure, label, mark, initial)
                }
                error => error,
            })
        }
        CodecRuntimeClass::Charmap => {
            let table = single_byte_charmap(kind).expect("a charmap codec has a table");
            whole(table, errors, held, 0)
        }
        CodecRuntimeClass::Ascii => whole(Ascii, errors, held, 0),
        CodecRuntimeClass::Latin1 => whole(Latin1, errors, held, 0),
        CodecRuntimeClass::UnicodeEscape => whole(UnicodeEscape::default(), errors, held, 0),
        CodecRuntimeClass::Utf16 => whole(Utf16(utf16.0), errors, held, utf16.1),
        CodecRuntimeClass::Utf16LE => whole(Utf16(Endian::Little), errors, held, 0),
        CodecRuntimeClass::Utf16BE => whole(Utf16(Endian::Big), errors, held, 0),
        CodecRuntimeClass::Utf32 => whole(Utf32(utf32.0), errors, held, utf32.1),
        CodecRuntimeClass::Utf32LE => whole(Utf32(Endian::Little), errors, held, 0),
        CodecRuntimeClass::Utf32BE => whole(Utf32(Endian::Big), errors, held, 0),
    }
}

/// Encode a whole string. `object` is that string for the error handler.
pub(crate) fn encode_kind<'b>(
    py: &PyToken<'_>,
    kind: EncodingKind,
    errors: &str,
    object: u64,
    input: &'b [u8],
) -> Result<Cow<'b, [u8]>, EncodeError> {
    encode_whole(kind, || Errors::python(py, errors, Some(object)), input)
}

/// `encode_kind` for a caller without Python: only the built-in handlers run.
pub(crate) fn encode_kind_host<'b>(
    kind: EncodingKind,
    errors: &str,
    input: &'b [u8],
) -> Result<Cow<'b, [u8]>, EncodeError> {
    encode_whole(kind, || Errors::host(errors), input)
}

fn encode_whole<'b, 'a, 'py: 'a>(
    kind: EncodingKind,
    errors: impl FnOnce() -> Errors<'a, 'py>,
    input: &'b [u8],
) -> Result<Cow<'b, [u8]>, EncodeError> {
    fn marked(
        encoder: &mut impl Encoder,
        errors: Errors<'_, '_>,
        input: &[u8],
    ) -> Result<Vec<u8>, EncodeError> {
        let mut out = Vec::new();
        let written = encoder.put(&mut out, 0xfeff);
        debug_assert!(matches!(written, Ok(true)));
        out.append(&mut encode_run(encoder, errors, input)?);
        Ok(out)
    }
    if unchanged(kind, input) {
        return Ok(Cow::Borrowed(input));
    }
    let label = kind.encode_error_label();
    let utf16 = |endian| Utf16Encoder { endian, label };
    let utf32 = |endian| Utf32Encoder { endian, label };
    let bytes = match kind.runtime_class() {
        CodecRuntimeClass::Utf8 => encode_run(&mut Utf8, errors(), input),
        CodecRuntimeClass::Utf8Sig => marked(&mut Utf8, errors(), input),
        CodecRuntimeClass::Charmap => {
            let mut table = single_byte_charmap(kind).expect("a charmap codec has a table");
            encode_run(&mut table, errors(), input)
        }
        CodecRuntimeClass::Ascii => encode_run(&mut Ascii, errors(), input),
        CodecRuntimeClass::Latin1 => encode_run(&mut Latin1, errors(), input),
        CodecRuntimeClass::UnicodeEscape => Ok(encode_unicode_escape(input)),
        CodecRuntimeClass::Utf16 => marked(&mut utf16(native_endian()), errors(), input),
        CodecRuntimeClass::Utf16LE => encode_run(&mut utf16(Endian::Little), errors(), input),
        CodecRuntimeClass::Utf16BE => encode_run(&mut utf16(Endian::Big), errors(), input),
        CodecRuntimeClass::Utf32 => marked(&mut utf32(native_endian()), errors(), input),
        CodecRuntimeClass::Utf32LE => encode_run(&mut utf32(Endian::Little), errors(), input),
        CodecRuntimeClass::Utf32BE => encode_run(&mut utf32(Endian::Big), errors(), input),
    }?;
    Ok(Cow::Owned(bytes))
}
