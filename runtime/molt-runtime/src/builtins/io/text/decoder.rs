//! The incremental decoder and encoder of a text stream: the state that the
//! classes of Lib/encodings keep between two chunks, one for each codec of the
//! runtime. The scanners themselves are in `object::text_codec`.
//!
//! | Codec | Bytes that wait | Flags of `getstate` |
//! | --- | --- | --- |
//! | ascii, latin-1, charmap | none | 0 |
//! | utf-8, utf-16-le/be, utf-32-le/be, unicode_escape | an incomplete tail | 0 |
//! | utf-8-sig | as utf-8, and up to two bytes of the mark | 1 before the mark |
//! | utf-16, utf-32 | an incomplete tail | 2 before the mark, 0 native, 1 swapped |
//!
//! With universal newlines `IncrementalNewlineDecoder` goes around the codec.
//! It shifts the flags left and adds one bit for a final `\r` that waits.
use super::*;
use crate::BuiltinExc;
use crate::object::ops_encoding::{CodecRuntimeClass, Endian, native_endian};
use crate::object::text_codec::{
    self, Ascii, Decoder, Held, Latin1, Pending, Unmarked, Utf8, Utf16, Utf32, utf16_mark,
    utf32_mark,
};
use molt_stdlib_text::charmap_codecs_generated::single_byte_charmap;
use molt_stdlib_text::codec_registry::EncodingKind;

const UTF8_MARK: &[u8] = b"\xef\xbb\xbf";

/// Where a codec with a byte order mark stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Expected,
    Passed(Endian),
}

/// One incremental decoder. It keeps the error mode that it began with, as the
/// classes of Lib/encodings do.
#[derive(Clone)]
pub(in crate::builtins::io) struct TextDecoder {
    kind: EncodingKind,
    errors: Arc<str>,
    waiting: Vec<u8>,
    mark: Mark,
    newlines: Option<NewlineState>,
}

/// What `getstate` answers.
#[derive(Clone, Copy)]
pub(in crate::builtins::io) struct DecoderState<'a> {
    pub(in crate::builtins::io) waiting: &'a [u8],
    pub(in crate::builtins::io) flags: i32,
}

impl TextDecoder {
    /// `translate` is `None` without universal newlines.
    pub(in crate::builtins::io) fn new(
        kind: EncodingKind,
        errors: Arc<str>,
        translate: Option<bool>,
    ) -> Self {
        Self {
            kind,
            errors,
            waiting: Vec::new(),
            mark: Mark::Expected,
            newlines: translate.map(NewlineState::new),
        }
    }

    /// The `NEWLINE_KIND_*` bits read so far.
    pub(in crate::builtins::io) fn newlines(&self) -> u8 {
        self.newlines.map_or(0, |newlines| newlines.seen)
    }

    pub(in crate::builtins::io) fn reset(&mut self) {
        self.waiting.clear();
        self.mark = Mark::Expected;
        if let Some(newlines) = &mut self.newlines {
            *newlines = NewlineState::new(newlines.translate);
        }
    }

    pub(in crate::builtins::io) fn state(&self) -> DecoderState<'_> {
        let codec = match (self.kind.runtime_class(), self.mark) {
            (CodecRuntimeClass::Utf8Sig, Mark::Expected) => 1,
            (CodecRuntimeClass::Utf16 | CodecRuntimeClass::Utf32, mark) => match mark {
                Mark::Expected => 2,
                Mark::Passed(order) => i32::from(order != native_endian()),
            },
            _ => 0,
        };
        DecoderState {
            waiting: &self.waiting,
            flags: match self.newlines {
                Some(newlines) => codec << 1 | i32::from(newlines.pending_cr),
                None => codec,
            },
        }
    }

    /// `_textiowrapper_decoder_setstate`: only the start of the stream is a
    /// reset, which also forgets the line ends seen so far.
    pub(in crate::builtins::io) fn place(&mut self, start: i64, flags: i32) {
        if start == 0 && flags == 0 {
            self.reset();
        } else {
            self.set_state(&[], flags);
        }
    }

    /// `setstate`. The line ends seen so far stay.
    pub(in crate::builtins::io) fn set_state(&mut self, waiting: &[u8], flags: i32) {
        self.waiting.clear();
        self.waiting.extend_from_slice(waiting);
        let codec = match &mut self.newlines {
            Some(newlines) => {
                newlines.pending_cr = flags & 1 != 0;
                flags >> 1
            }
            None => flags,
        };
        let swapped = match native_endian() {
            Endian::Little => Endian::Big,
            Endian::Big => Endian::Little,
        };
        self.mark = match (self.kind.runtime_class(), codec) {
            (CodecRuntimeClass::Utf8Sig, 0) => Mark::Passed(native_endian()),
            (CodecRuntimeClass::Utf16 | CodecRuntimeClass::Utf32, 0) => {
                Mark::Passed(native_endian())
            }
            (CodecRuntimeClass::Utf16 | CodecRuntimeClass::Utf32, 1) => Mark::Passed(swapped),
            _ => Mark::Expected,
        };
    }

    /// Take the state that the codec of a copy reached. The line ends are not
    /// part of it: a handler can have read more text with this decoder.
    pub(in crate::builtins::io) fn adopt(&mut self, copy: Self) {
        self.waiting = copy.waiting;
        self.mark = copy.mark;
    }

    /// The second half of a decode, after [`Self::decode`].
    pub(in crate::builtins::io) fn end_lines(&mut self, text: &mut Vec<u8>, last: bool) {
        if let Some(newlines) = &mut self.newlines {
            newlines.decode(text, last);
        }
    }

    /// Decode one chunk, without the line ends. `last` says that no byte
    /// follows. An error leaves the bytes that waited, as CPython's classes do.
    pub(in crate::builtins::io) fn decode(
        &mut self,
        py: &PyToken<'_>,
        input: &impl Held,
        last: bool,
    ) -> Result<Vec<u8>, Pending> {
        let errors = &*Arc::clone(&self.errors);
        let text = if self.waiting.is_empty() {
            let (text, consumed) = self.codec(py, errors, input, last)?;
            self.waiting.extend_from_slice(&input.held()[consumed..]);
            text
        } else {
            let mut joined = std::mem::take(&mut self.waiting);
            let waited = joined.len();
            joined.extend_from_slice(input.held());
            match self.codec(py, errors, &joined, last) {
                Ok((text, consumed)) => {
                    joined.drain(..consumed);
                    self.waiting = joined;
                    text
                }
                Err(Pending) => {
                    joined.truncate(waited);
                    self.waiting = joined;
                    return Err(Pending);
                }
            }
        };
        Ok(text)
    }

    /// The text of `input` and the number of bytes that it took.
    fn codec(
        &mut self,
        py: &PyToken<'_>,
        errors: &str,
        input: &impl Held,
        last: bool,
    ) -> Result<(Vec<u8>, usize), Pending> {
        let bytes = input.held();
        match self.kind.runtime_class() {
            // The ASCII bytes of these codecs are their own text.
            CodecRuntimeClass::Ascii | CodecRuntimeClass::Latin1 | CodecRuntimeClass::Charmap
                if bytes.is_ascii() =>
            {
                Ok((bytes.to_vec(), bytes.len()))
            }
            CodecRuntimeClass::Ascii => run(py, &mut Ascii, errors, input, last),
            CodecRuntimeClass::Latin1 => run(py, &mut Latin1, errors, input, last),
            CodecRuntimeClass::Charmap => {
                let mut table = single_byte_charmap(self.kind).expect("a charmap has a table");
                run(py, &mut table, errors, input, last)
            }
            CodecRuntimeClass::Utf8 => run(py, &mut Utf8, errors, input, last),
            CodecRuntimeClass::Utf8Sig => self.after_utf8_mark(py, errors, input, last),
            CodecRuntimeClass::UnicodeEscape => {
                crate::builtins::codecs::decode_unicode_escape(py, errors, input, last)
            }
            CodecRuntimeClass::Utf16 => {
                self.after_order_mark(py, errors, input, last, (2, "utf-16"), utf16_mark, Utf16)
            }
            CodecRuntimeClass::Utf32 => {
                self.after_order_mark(py, errors, input, last, (4, "utf-32"), utf32_mark, Utf32)
            }
            CodecRuntimeClass::Utf16LE => run(py, &mut Utf16(Endian::Little), errors, input, last),
            CodecRuntimeClass::Utf16BE => run(py, &mut Utf16(Endian::Big), errors, input, last),
            CodecRuntimeClass::Utf32LE => run(py, &mut Utf32(Endian::Little), errors, input, last),
            CodecRuntimeClass::Utf32BE => run(py, &mut Utf32(Endian::Big), errors, input, last),
        }
    }

    fn after_utf8_mark(
        &mut self,
        py: &PyToken<'_>,
        errors: &str,
        input: &impl Held,
        last: bool,
    ) -> Result<(Vec<u8>, usize), Pending> {
        if self.mark == Mark::Expected {
            let bytes = input.held();
            if bytes.len() < UTF8_MARK.len() && UTF8_MARK.starts_with(bytes) {
                return Ok((Vec::new(), 0));
            }
            let marked = bytes.starts_with(UTF8_MARK);
            self.mark = Mark::Passed(native_endian());
            if marked {
                let width = UTF8_MARK.len();
                let (text, consumed) = run(py, &mut Utf8, errors, &Unmarked(input, width), last)?;
                return Ok((text, consumed + width));
            }
        }
        run(py, &mut Utf8, errors, input, last)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the two marked codecs differ in these four facts"
    )]
    fn after_order_mark<D: Decoder>(
        &mut self,
        py: &PyToken<'_>,
        errors: &str,
        input: &impl Held,
        last: bool,
        (unit, name): (usize, &str),
        mark: fn(&[u8]) -> Option<(Endian, usize)>,
        decoder: fn(Endian) -> D,
    ) -> Result<(Vec<u8>, usize), Pending> {
        if let Mark::Passed(order) = self.mark {
            return run(py, &mut decoder(order), errors, input, last);
        }
        let mark = mark(input.held());
        let (order, start) = mark.unwrap_or((native_endian(), 0));
        let decoded = crate::builtins::codecs::decode_with(
            py,
            &mut decoder(order),
            errors,
            input,
            start,
            last,
        )?;
        if mark.is_some() {
            self.mark = Mark::Passed(order);
        } else if decoded.1 >= unit {
            return Err(refuse_unmarked(py, name, unit, input.held()));
        }
        Ok(decoded)
    }
}

fn run<D: Decoder>(
    py: &PyToken<'_>,
    decoder: &mut D,
    errors: &str,
    input: &impl Held,
    last: bool,
) -> Result<(Vec<u8>, usize), Pending> {
    crate::builtins::codecs::decode_with(py, decoder, errors, input, 0, last)
}

/// A stream of utf-16 or utf-32 must start with its mark. 3.13 gave the error
/// its span.
#[cold]
fn refuse_unmarked(py: &PyToken<'_>, name: &str, unit: usize, input: &[u8]) -> Pending {
    if crate::object::ops_sys::runtime_target_at_least(py, 3, 13) {
        let object = alloc_bytes(py, input);
        if !object.is_null() {
            let object = buffered::owned(py, MoltObject::from_ptr(object).bits());
            let reason = "Stream does not start with BOM";
            crate::raise_unicode_decode_error::<()>(py, name, object.bits(), 0, unit, reason, None);
        }
        return Pending;
    }
    let message = format!("{} stream does not start with BOM", name.to_uppercase());
    raise_exception::<()>(py, BuiltinExc::UnicodeError, &message);
    Pending
}

/// The encoder of a text stream. The mark of utf-8-sig, utf-16 and utf-32 goes
/// before the first text at the start of the stream only.
pub(in crate::builtins::io) struct TextEncoder {
    kind: EncodingKind,
    pub(in crate::builtins::io) errors: Arc<str>,
    pub(in crate::builtins::io) at_start: bool,
}

impl TextEncoder {
    /// `starts` is whether the buffer stands at 0; a buffer without positions
    /// answers `None`. There only the encoder of utf-8-sig writes its mark: the
    /// function that writes utf-16 and utf-32 asks for the start of a stream.
    pub(in crate::builtins::io) fn new(
        kind: EncodingKind,
        errors: Arc<str>,
        starts: Option<bool>,
    ) -> Self {
        let at_start = starts.unwrap_or(kind == EncodingKind::Utf8Sig);
        Self {
            kind,
            errors,
            at_start,
        }
    }

    /// The codec of the next text.
    pub(in crate::builtins::io) fn next_kind(&self) -> EncodingKind {
        let little = native_endian() == Endian::Little;
        match self.kind {
            kind if self.at_start => kind,
            EncodingKind::Utf8Sig => EncodingKind::Utf8,
            EncodingKind::Utf16 if little => EncodingKind::Utf16LE,
            EncodingKind::Utf16 => EncodingKind::Utf16BE,
            EncodingKind::Utf32 if little => EncodingKind::Utf32LE,
            EncodingKind::Utf32 => EncodingKind::Utf32BE,
            kind => kind,
        }
    }
}

/// Encode `text`, the contents of the string `object`.
pub(in crate::builtins::io) fn encode<'b>(
    py: &PyToken<'_>,
    kind: EncodingKind,
    errors: &str,
    object: u64,
    text: &'b [u8],
) -> Result<std::borrow::Cow<'b, [u8]>, u64> {
    text_codec::encode_kind(py, kind, errors, object, text).map_err(|error| error.raise(py, object))
}
