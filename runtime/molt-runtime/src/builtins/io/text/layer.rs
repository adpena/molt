//! The state and the operations of `TextIOWrapper` (Modules/_io/textio.c).
//!
//! A text stream owns its decoded text, its snapshot, its pending bytes and the
//! states of its codec. It owns no position and no file: it calls the methods
//! of its buffer, and never the storage below it. So the two share one position
//! by construction. [`ask`] is the only door to the buffer.
//!
//! # The calls of each method
//!
//! Measured with a logging buffer on CPython 3.12.16, 3.13.18, 3.14.10 and
//! 3.15.2. `W` is `write(pending)`, and only occurs while bytes wait. `R(n)` is
//! `read1(n)`, or `read(n)` of a buffer without `read1`. Every method starts
//! with one look at `closed`, except `detach`.
//!
//! | Method | Calls on the buffer |
//! | --- | --- |
//! | `__init__` | `readable`, `writable`, `seekable`, and `tell` when it seeks and writes |
//! | `read(n)`, `readline`, `next` with enough decoded text | `W` |
//! | `read(n)` | `W`, `R(max(8192, n * bytes for one character))` until enough |
//! | `readline`, `next` | `W`, `R(8192)` until the line ends |
//! | `read()` | `W`, `read()` |
//! | `write`, less than 8192 bytes wait after it | none |
//! | `write` | `W` with the new bytes |
//! | `write` of 8192 bytes or more | `W`, then `write` of the new bytes |
//! | `write` of a line end, line buffering | `W`, `flush` |
//! | `flush`, `detach` | `W`, `flush` |
//! | `tell` | `W`, `flush`, `tell` |
//! | `seek(cookie)` | `W`, `flush`, `seek(start)`, and `read(n)` inside a character |
//! | `seek(0, 1)` | those of `tell`, then those of `seek(cookie)` |
//! | `seek(0, 2)` | `W`, `flush`, `seek(0, 2)` |
//! | `truncate(size)` | `W`, `flush`, `truncate(size)` |
//! | `close` | `W`, `flush`, `close`; first `_dealloc_warn(self)` from the finalizer |
//! | `reconfigure` | `W`, `flush`; for a codec or `newline` those of `__init__` without `seekable` |
//!
//! `tell`, `seek`, `truncate`, `close`, `detach` and `reconfigure` call the
//! method `flush` of the stream, which a subclass can replace. The versions
//! differ in one cell: 3.12 also hands an empty pending write to the buffer.
//! Each 8192 here is `_CHUNK_SIZE`, which a program can change.
use super::*;
use crate::builtins::numbers::{int_bits_from_bigint, optional_index_ssize_from_obj};
use crate::builtins::type_names::object_type_name;
use crate::object::StreamLifecycle;
use crate::object::buffer_exports::ScopedBuffer;
use crate::object::ops_string::utf8_codepoint_count_cached;
use crate::{BuiltinExc, NameId, TypeNameForm};
use molt_runtime_core::OwnedRuntimeValue;
use molt_stdlib_text::codec_registry::{CodecRuntimeClass, EncodingKind};
use num_bigint::{BigInt, Sign};

/// The `_CHUNK_SIZE` that every initializer gives a stream.
const CHUNK_SIZE: usize = 8192;

/// What an initializer chose.
pub(in crate::builtins::io) struct TextSettings {
    pub(in crate::builtins::io) kind: EncodingKind,
    /// The encoding as the program or the locale spelled it.
    pub(in crate::builtins::io) encoding: String,
    pub(in crate::builtins::io) errors: Arc<str>,
    pub(in crate::builtins::io) newline: Newline,
    pub(in crate::builtins::io) line_buffering: bool,
    pub(in crate::builtins::io) write_through: bool,
}

/// What the buffer of a new text stream can do.
pub(in crate::builtins::io) struct BufferFacts {
    pub(in crate::builtins::io) readable: bool,
    pub(in crate::builtins::io) writable: bool,
    pub(in crate::builtins::io) has_read1: bool,
    /// Whether it stands at 0. `None` is a buffer without positions.
    pub(in crate::builtins::io) starts: Option<bool>,
}

/// A place where the decoder held no bytes: its flags there, and the bytes that
/// came after it. They all stand before the position of the buffer.
#[derive(Clone)]
struct Snapshot {
    flags: i32,
    input: Vec<u8>,
}

/// The text that the decoder made and no read took. `present` is CPython's
/// `decoded_chars != NULL`: text that all went out is still present.
#[derive(Default)]
struct Decoded {
    text: Vec<u8>,
    used: usize,
    present: bool,
    ascii: bool,
}

impl Decoded {
    fn set(&mut self, text: Vec<u8>) {
        self.ascii = text.is_ascii();
        self.text = text;
        self.used = 0;
        self.present = true;
    }

    fn clear(&mut self) {
        self.text.clear();
        self.used = 0;
        self.present = false;
    }

    fn rest(&self) -> &[u8] {
        &self.text[self.used..]
    }

    fn count(&self, text: &[u8]) -> usize {
        if self.ascii {
            text.len()
        } else {
            characters(text)
        }
    }

    /// The end of the first `limit` characters of `text`, a part of this text.
    fn end_of(&self, text: &[u8], limit: usize) -> usize {
        if self.ascii {
            limit.min(text.len())
        } else {
            character_end(text, limit)
        }
    }
}

/// The number of characters of a string's storage.
fn characters(text: &[u8]) -> usize {
    text.iter().filter(|&&byte| byte & 0xC0 != 0x80).count()
}

/// The offset after the first `limit` characters, or the end.
fn character_end(text: &[u8], mut limit: usize) -> usize {
    let mut start = 0;
    for block in text.chunks(64) {
        let count = characters(block);
        if count > limit {
            break;
        }
        limit -= count;
        start += block.len();
    }
    text[start..]
        .iter()
        .enumerate()
        .filter(|&(_, &byte)| byte & 0xC0 != 0x80)
        .nth(limit)
        .map_or(text.len(), |(at, _)| start + at)
}

/// The state of one `TextIOWrapper`. It holds no Python object.
pub(crate) struct TextLayer {
    settings: Option<TextSettings>,
    decoder: Option<TextDecoder>,
    /// How many decoders this stream had. An error handler can install another
    /// one while a decode runs, and the count tells the two apart.
    decoders: u64,
    encoder: Option<TextEncoder>,
    has_read1: bool,
    /// CPython's `_CHUNK_SIZE`: the least that one read asks for, and the most
    /// that waits before a write. A program can change it.
    chunk_size: usize,
    seekable: bool,
    /// Whether reads keep the snapshot that `tell` needs. Iteration stops it.
    telling: bool,
    decoded: Decoded,
    snapshot: Option<Snapshot>,
    pending: Vec<u8>,
    /// CPython's `pending_bytes != NULL`: 3.12 also keeps an empty write.
    owes_write: bool,
    /// Bytes for one character in the last chunk.
    ratio: f64,
}

impl TextLayer {
    /// The state before the first `__init__`.
    pub(in crate::builtins::io) fn unready() -> Self {
        Self {
            settings: None,
            decoder: None,
            decoders: 0,
            encoder: None,
            has_read1: false,
            chunk_size: CHUNK_SIZE,
            seekable: false,
            telling: false,
            decoded: Decoded::default(),
            snapshot: None,
            pending: Vec::new(),
            owes_write: false,
            ratio: 0.0,
        }
    }

    /// The state above a buffer that already answered.
    pub(in crate::builtins::io) fn ready(settings: TextSettings, facts: BufferFacts) -> Self {
        let mut layer = Self::unready();
        if facts.readable {
            let errors = Arc::clone(&settings.errors);
            let translate = settings.newline.decoder();
            layer.install(TextDecoder::new(settings.kind, errors, translate));
        }
        if facts.writable {
            let errors = Arc::clone(&settings.errors);
            layer.encoder = Some(TextEncoder::new(settings.kind, errors, facts.starts));
        }
        layer.has_read1 = facts.has_read1;
        layer.seekable = facts.starts.is_some();
        layer.telling = layer.seekable;
        layer.settings = Some(settings);
        layer
    }

    fn install(&mut self, decoder: TextDecoder) {
        self.decoder = Some(decoder);
        self.decoders += 1;
    }

    pub(in crate::builtins::io) fn chunk_size(&self) -> usize {
        self.chunk_size
    }

    pub(in crate::builtins::io) fn set_chunk_size(&mut self, size: usize) {
        self.chunk_size = size;
    }

    /// Whether an initializer has run.
    pub(in crate::builtins::io) fn is_ready(&self) -> bool {
        self.settings.is_some()
    }

    pub(in crate::builtins::io) fn encoding(&self) -> Option<&str> {
        self.settings.as_ref().map(|settings| &*settings.encoding)
    }

    pub(in crate::builtins::io) fn errors(&self) -> Option<&str> {
        self.settings.as_ref().map(|settings| &*settings.errors)
    }

    pub(in crate::builtins::io) fn line_buffering(&self) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|settings| settings.line_buffering)
    }

    pub(in crate::builtins::io) fn write_through(&self) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|settings| settings.write_through)
    }

    /// The `NEWLINE_KIND_*` bits read so far.
    pub(in crate::builtins::io) fn newlines(&self) -> u8 {
        self.decoder.as_ref().map_or(0, TextDecoder::newlines)
    }

    /// Drop the text and the bytes that wait, in both directions.
    pub(in crate::builtins::io) fn discard(&mut self) {
        self.decoded = Decoded::default();
        self.snapshot = None;
        self.pending = Vec::new();
        self.owes_write = false;
    }
}

fn failed() -> u64 {
    MoltObject::none().bits()
}

/// The state of the text stream at `pointer`. No borrow of it spans a call of
/// the buffer, of the stream or of an error handler: those run Python.
unsafe fn layer<'a>(pointer: *mut u8) -> &'a mut TextLayer {
    unsafe { (*file_handle_ptr(pointer)).layer.as_deref_mut() }.expect("a text stream")
}

/// The settings of the text stream at `pointer`. A call of the buffer or of the
/// stream can run an `__init__` that fails, and then there are none.
unsafe fn settings<'a>(py: &PyToken<'_>, pointer: *mut u8) -> Result<&'a mut TextSettings, u64> {
    let settings = unsafe { layer(pointer) }.settings.as_mut();
    settings.ok_or_else(|| lifecycle::raise_not_open(py, unsafe { &*file_handle_ptr(pointer) }))
}

/// `CHECK_ATTACHED`.
unsafe fn require_attached(py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
    let handle = unsafe { &*file_handle_ptr(pointer) };
    match handle.lifecycle {
        StreamLifecycle::Uninitialized | StreamLifecycle::Detached => {
            Err(lifecycle::raise_not_open(py, handle))
        }
        StreamLifecycle::Open | StreamLifecycle::Closed => Ok(()),
    }
}

/// `CHECK_ATTACHED` and `CHECK_CLOSED`. An exact text stream asks its buffer; a
/// subclass answers with its own `closed` attribute.
unsafe fn require_open(py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
    unsafe { require_attached(py, pointer) }?;
    let class = unsafe { object_class_bits(pointer) };
    let is_closed = if class == StreamClass::TextIOWrapper.bits(py) {
        unsafe { buffer_closed(py, pointer) }?
    } else {
        buffered::closed(py, MoltObject::from_ptr(pointer).bits())?
    };
    if is_closed {
        return Err(closed::refuse_base(py));
    }
    Ok(())
}

unsafe fn buffer_closed(py: &PyToken<'_>, pointer: *mut u8) -> Result<bool, u64> {
    let bits = unsafe { (*file_handle_ptr(pointer)).buffer_bits };
    if let Some(answer) = closed::native(py, bits) {
        return Ok(answer);
    }
    let buffer = OwnedRuntimeValue::retain(py.core_token(), bits);
    buffered::closed(py, buffer.bits())
}

/// One call of a method of the buffer.
#[derive(Clone, Copy)]
enum Request {
    Read1(i64),
    /// `None` calls `read()` without a size.
    Read(Option<i64>),
    Write(u64),
    Flush,
    Tell,
    Seek(i64),
    SeekEnd,
    Truncate(u64),
}

impl Request {
    fn name(self) -> NameId {
        match self {
            Self::Read1(_) => NameId::Read1,
            Self::Read(_) => NameId::Read,
            Self::Write(_) => NameId::Write,
            Self::Flush => NameId::Flush,
            Self::Tell => NameId::Tell,
            Self::Seek(_) | Self::SeekEnd => NameId::Seek,
            Self::Truncate(_) => NameId::Truncate,
        }
    }
}

/// Call the buffer of the text stream at `pointer`. This is the one place that
/// decides how: the method `name` of a native binary stream that no program
/// replaced is a direct call of its body; every other one is a method call.
unsafe fn ask<'a>(
    py: &'a PyToken<'_>,
    pointer: *mut u8,
    request: Request,
) -> Result<OwnedRuntimeValue<'a>, u64> {
    unsafe { require_attached(py, pointer) }?;
    let buffer = OwnedRuntimeValue::retain(py.core_token(), unsafe {
        (*file_handle_ptr(pointer)).buffer_bits
    });
    let buffer = buffer.bits();
    let size = |size: i64| buffered::owned(py, int_bits_from_i64(py, size));
    let zero = MoltObject::from_int(0).bits();
    let end = MoltObject::from_int(2).bits();
    let answer = if calls_own_body(py, buffer, request.name()) {
        match request {
            Request::Read1(count) => {
                read::molt_file_read1_attached_body(py, buffer, size(count).bits())
            }
            Request::Read(count) => {
                read::molt_file_read_attached_body(py, buffer, size(count.unwrap_or(-1)).bits())
            }
            Request::Write(data) => write::molt_file_write_attached_body(py, buffer, data),
            Request::Flush => write::molt_file_flush_attached_body(py, buffer),
            Request::Tell => control::molt_file_tell_attached_body(py, buffer),
            Request::Seek(position) => {
                control::molt_file_seek_attached_body(py, buffer, size(position).bits(), zero)
            }
            Request::SeekEnd => control::molt_file_seek_attached_body(py, buffer, zero, end),
            Request::Truncate(size) => control::molt_file_truncate_attached_body(py, buffer, size),
        }
    } else {
        match request {
            Request::Read1(count) | Request::Read(Some(count)) | Request::Seek(count) => {
                buffered::call(py, buffer, request.name(), Some(size(count).bits()))
            }
            Request::Read(None) | Request::Flush | Request::Tell => {
                buffered::call(py, buffer, request.name(), None)
            }
            Request::Write(argument) | Request::Truncate(argument) => {
                buffered::call(py, buffer, request.name(), Some(argument))
            }
            Request::SeekEnd => {
                let name = buffered::owned(py, NameId::Seek.owned_bits(py).ok_or_else(failed)?);
                let missing = missing_bits(py);
                let method = molt_getattr_builtin_attached_body(py, buffer, name.bits(), missing);
                let method = buffered::owned(py, method);
                if exception_pending(py) {
                    return Err(failed());
                }
                unsafe { call_callable2(py, method.bits(), zero, end) }
            }
        }
    };
    let answer = buffered::owned(py, answer);
    if exception_pending(py) {
        return Err(failed());
    }
    Ok(answer)
}

/// Whether the attribute `name` of `buffer` is the method of its own native
/// class: an exact binary stream class that declares it, and an instance that
/// does not hide it.
fn calls_own_body(py: &PyToken<'_>, buffer: u64, name: NameId) -> bool {
    let Some(pointer) = closed::native_stream(py, buffer) else {
        return false;
    };
    let class = unsafe { object_class_bits(pointer) };
    let text = [StreamClass::TextIOWrapper, StreamClass::StringIO];
    !text.iter().any(|text| text.bits(py) == class)
        && declares(py, class, name)
        && !buffered::overrides(py, pointer, &[name])
}

/// `_textiowrapper_writeflush`: hand the pending bytes to the buffer. They are
/// gone after an error too, as in CPython.
unsafe fn write_pending(py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
    let layer = unsafe { layer(pointer) };
    if !layer.owes_write {
        return Ok(());
    }
    let data = alloc_bytes(py, &layer.pending);
    layer.pending.clear();
    layer.owes_write = false;
    if data.is_null() {
        return Err(failed());
    }
    let data = buffered::owned(py, MoltObject::from_ptr(data).bits());
    loop {
        match unsafe { ask(py, pointer, Request::Write(data.bits())) } {
            Ok(_) => return Ok(()),
            Err(_) if buffered::trap_eintr(py) => {}
            Err(error) => return Err(error),
        }
    }
}

/// Decode one input. The new state of the decoder stays, also after an error. An
/// error handler can read, seek or change the codec of this stream. So the codec
/// works on a copy, and only the decoder that it came from takes the result.
unsafe fn decode(
    py: &PyToken<'_>,
    pointer: *mut u8,
    input: &impl crate::object::text_codec::Held,
    last: bool,
) -> Result<Vec<u8>, u64> {
    let (decoder, turn) = {
        let layer = unsafe { layer(pointer) };
        (layer.decoder.clone(), layer.decoders)
    };
    let mut copy = decoder.ok_or_else(|| unsafe { closed::refuse_direction(py, pointer, READ) })?;
    let text = copy.decode(py, input, last);
    let layer = unsafe { layer(pointer) };
    let decoder = match &mut layer.decoder {
        Some(decoder) if layer.decoders == turn => {
            decoder.adopt(copy);
            decoder
        }
        _ => &mut copy,
    };
    let mut text = text.map_err(|_| failed())?;
    decoder.end_lines(&mut text, last);
    Ok(text)
}

const READ: closed::Direction = closed::Direction::Read;

/// `textiowrapper_read_chunk`. The answer is `false` at the end of the stream.
unsafe fn read_chunk(py: &PyToken<'_>, pointer: *mut u8, hint: usize) -> Result<bool, u64> {
    let (request, start) = {
        let layer = unsafe { layer(pointer) };
        let Some(decoder) = &layer.decoder else {
            return Err(unsafe { closed::refuse_direction(py, pointer, READ) });
        };
        let start = layer.telling.then(|| {
            let state = decoder.state();
            Snapshot {
                flags: state.flags,
                input: state.waiting.to_vec(),
            }
        });
        let wanted = (layer.ratio.max(1.0) * hint as f64) as usize;
        let size = i64::try_from(wanted.max(layer.chunk_size)).unwrap_or(i64::MAX);
        let request = if layer.has_read1 {
            Request::Read1(size)
        } else {
            Request::Read(Some(size))
        };
        (request, start)
    };
    let chunk = unsafe { ask(py, pointer, request) }?;
    let Ok(input) = ScopedBuffer::simple(py, chunk.bits()) else {
        clear_exception(py);
        let found = object_type_name(py, TypeNameForm::TpName200, chunk.bits());
        let method = request.name().as_str();
        let message = format!(
            "underlying {method}() should have returned a bytes-like object, not '{found}'"
        );
        return Err(raise_exception(py, BuiltinExc::TypeError, &message));
    };
    let bytes = input.as_slice().len();
    let text = unsafe { decode(py, pointer, &input, bytes == 0) }?;
    let layer = unsafe { layer(pointer) };
    layer.decoded.set(text);
    let count = layer.decoded.count(&layer.decoded.text);
    layer.ratio = if count == 0 {
        0.0
    } else {
        bytes as f64 / count as f64
    };
    if let Some(mut snapshot) = start {
        snapshot.input.extend_from_slice(input.as_slice());
        layer.snapshot = Some(snapshot);
    }
    Ok(bytes != 0 || count != 0)
}

/// [`read_chunk`] after a system call that a signal stopped starts again.
unsafe fn next_chunk(py: &PyToken<'_>, pointer: *mut u8, hint: usize) -> Result<bool, u64> {
    loop {
        match unsafe { read_chunk(py, pointer, hint) } {
            Err(_) if buffered::trap_eintr(py) => {}
            answer => return answer,
        }
    }
}

fn string(py: &PyToken<'_>, text: &[u8]) -> Result<u64, u64> {
    let pointer = alloc_string(py, text);
    if pointer.is_null() {
        return Err(failed());
    }
    Ok(MoltObject::from_ptr(pointer).bits())
}

pub(in crate::builtins::io) unsafe fn read(
    py: &PyToken<'_>,
    pointer: *mut u8,
    size: u64,
) -> Result<u64, u64> {
    let size = optional_index_ssize_from_obj(py, size, -1).ok_or_else(failed)?;
    unsafe { require_open(py, pointer) }?;
    if unsafe { layer(pointer) }.decoder.is_none() {
        return Err(unsafe { closed::refuse_direction(py, pointer, READ) });
    }
    unsafe { write_pending(py, pointer) }?;
    let Ok(mut remaining) = usize::try_from(size) else {
        return unsafe { read_all(py, pointer) };
    };
    let mut out = Vec::new();
    loop {
        let decoded = &mut unsafe { layer(pointer) }.decoded;
        let rest = decoded.rest();
        let end = decoded.end_of(rest, remaining);
        let taken = &rest[..end];
        let count = decoded.count(taken);
        let done = count == remaining;
        if done && out.is_empty() {
            let answer = string(py, taken);
            decoded.used += end;
            return answer;
        }
        out.extend_from_slice(taken);
        decoded.used += end;
        remaining -= count;
        if done || !unsafe { next_chunk(py, pointer, remaining) }? {
            return string(py, &out);
        }
    }
}

/// `read()`: the rest of the decoded text, and all that the buffer has.
unsafe fn read_all(py: &PyToken<'_>, pointer: *mut u8) -> Result<u64, u64> {
    let data = unsafe { ask(py, pointer, Request::Read(None)) }?;
    if obj_from_bits(data.bits()).is_none()
        && crate::object::ops_sys::runtime_target_at_least(py, 3, 14)
    {
        let message = "Read returned None.";
        return Err(raise_exception(py, BuiltinExc::BlockingIOError, message));
    }
    let Ok(input) = ScopedBuffer::simple(py, data.bits()) else {
        clear_exception(py);
        let found = object_type_name(py, TypeNameForm::TpName200, data.bits());
        // The codecs that keep an incomplete tail add the input to it first.
        let class = unsafe { settings(py, pointer) }?.kind.runtime_class();
        let message = match class {
            CodecRuntimeClass::Ascii | CodecRuntimeClass::Latin1 | CodecRuntimeClass::Charmap => {
                format!("a bytes-like object is required, not '{found}'")
            }
            _ => format!("can't concat {found} to bytes"),
        };
        return Err(raise_exception(py, BuiltinExc::TypeError, &message));
    };
    let text = unsafe { decode(py, pointer, &input, true) }?;
    let layer = unsafe { layer(pointer) };
    let rest = layer.decoded.rest();
    let answer = if rest.is_empty() {
        string(py, &text)
    } else {
        string(py, &[rest, &text].concat())
    };
    layer.decoded.used = layer.decoded.text.len();
    if layer.snapshot.take().is_some() {
        layer.decoded.clear();
    }
    answer
}

pub(in crate::builtins::io) unsafe fn readline(
    py: &PyToken<'_>,
    pointer: *mut u8,
    size: u64,
) -> Result<u64, u64> {
    let size = crate::builtins::numbers::index_ssize_from_obj(py, size);
    if exception_pending(py) {
        return Err(failed());
    }
    unsafe { read_line(py, pointer, usize::try_from(size).ok()) }
}

/// `_textiowrapper_readline`. The answer is empty at the end of the stream.
unsafe fn read_line(
    py: &PyToken<'_>,
    pointer: *mut u8,
    mut limit: Option<usize>,
) -> Result<u64, u64> {
    unsafe { require_open(py, pointer) }?;
    unsafe { write_pending(py, pointer) }?;
    let newline = unsafe { settings(py, pointer) }?.newline;
    // The part of the line in earlier chunks. A `\r` at the end of a chunk
    // waits outside it, because the next chunk can complete a line end.
    let mut line: Vec<u8> = Vec::new();
    let mut waits = false;
    loop {
        while unsafe { layer(pointer) }.decoded.text.is_empty() {
            if !unsafe { next_chunk(py, pointer, 0) }? {
                let layer = unsafe { layer(pointer) };
                layer.decoded.clear();
                layer.snapshot = None;
                if waits {
                    line.push(b'\r');
                }
                return string(py, &line);
            }
        }
        let decoded = &mut unsafe { layer(pointer) }.decoded;
        let joined;
        let text = if waits {
            joined = [b"\r", decoded.rest()].concat();
            &joined
        } else {
            decoded.rest()
        };
        let (found, mut end) = match newline.line_end(text) {
            Ok(end) => (true, end),
            Err(end) => (false, end),
        };
        let mut done = found;
        if let Some(left) = &mut limit {
            let count = decoded.count(&text[..end]);
            if count >= *left {
                end = decoded.end_of(text, *left);
                done = true;
            }
            *left -= count.min(*left);
        }
        if done {
            let answer = if line.is_empty() {
                string(py, &text[..end])
            } else {
                line.extend_from_slice(&text[..end]);
                string(py, &line)
            };
            decoded.used += end - usize::from(waits);
            return answer;
        }
        line.extend_from_slice(&text[..end]);
        waits = end < text.len();
        decoded.clear();
    }
}

/// `textiowrapper_iternext`. An exact stream reads the line itself; a subclass
/// answers with its method. An empty line ends the iteration, and is `None`.
pub(in crate::builtins::io) unsafe fn next_line(
    py: &PyToken<'_>,
    pointer: *mut u8,
) -> Result<Option<u64>, u64> {
    unsafe { require_attached(py, pointer) }?;
    unsafe { layer(pointer) }.telling = false;
    let class = unsafe { object_class_bits(pointer) };
    let line = if class == StreamClass::TextIOWrapper.bits(py) {
        unsafe { read_line(py, pointer, None) }?
    } else {
        let stream = MoltObject::from_ptr(pointer).bits();
        control::line_of_method(py, stream, TYPE_ID_STRING, "str")?
    };
    let string = obj_from_bits(line).as_ptr().expect("a line is a string");
    if unsafe { string_len(string) } != 0 {
        return Ok(Some(line));
    }
    dec_ref_bits(py, line);
    let layer = unsafe { layer(pointer) };
    layer.snapshot = None;
    layer.telling = layer.seekable;
    Ok(None)
}

/// `readlines(hint)` of a stream whose iteration is its own.
pub(in crate::builtins::io) unsafe fn read_lines(
    py: &PyToken<'_>,
    pointer: *mut u8,
    hint: i64,
) -> Result<u64, u64> {
    // `iter(stream)` looks at `closed`, and so does each line.
    unsafe { require_open(py, pointer) }?;
    let mut lines = Vec::new();
    let mut total = 0;
    while let Some(line) = unsafe { next_line(py, pointer) }? {
        let string = obj_from_bits(line).as_ptr().expect("a line is a string");
        lines.push(buffered::owned(py, line));
        if hint > 0 {
            let text =
                unsafe { std::slice::from_raw_parts(string_bytes(string), string_len(string)) };
            let count = utf8_codepoint_count_cached(py, text, None);
            if count > hint - total {
                break;
            }
            total += count;
        }
    }
    let bits: Vec<u64> = lines.iter().map(OwnedRuntimeValue::bits).collect();
    let list = alloc_list(py, &bits);
    if list.is_null() {
        return Err(failed());
    }
    Ok(MoltObject::from_ptr(list).bits())
}

/// `write` of `text`, which is a `str`.
pub(in crate::builtins::io) unsafe fn write(
    py: &PyToken<'_>,
    pointer: *mut u8,
    text: u64,
) -> Result<u64, u64> {
    unsafe { require_open(py, pointer) }?;
    let object = obj_from_bits(text).as_ptr().expect("the text is a string");
    let source = unsafe { std::slice::from_raw_parts(string_bytes(object), string_len(object)) };
    // 3.14 alone asks a second time, between a translation of the line ends and
    // the encoder. A refusal there leaves the encoder as it was.
    if crate::object::ops_sys::runtime_target_at_least(py, 3, 14)
        && !crate::object::ops_sys::runtime_target_at_least(py, 3, 15)
        && unsafe { layer(pointer) }.encoder.is_some()
        && unsafe { settings(py, pointer) }?
            .newline
            .written()
            .is_some()
        && memchr::memchr(b'\n', source).is_some()
    {
        unsafe { require_open(py, pointer) }?;
    }
    let (kind, errors, newline, needs_flush, write_through) = {
        let layer = unsafe { layer(pointer) };
        let Some(encoder) = &mut layer.encoder else {
            let write = closed::Direction::Write;
            return Err(unsafe { closed::refuse_direction(py, pointer, write) });
        };
        let kind = encoder.next_kind();
        // The encoder passes its mark with this text, also when it refuses it.
        encoder.at_start = false;
        let errors = Arc::clone(&encoder.errors);
        let settings = unsafe { settings(py, pointer) }?;
        let ends_line = settings.line_buffering && memchr::memchr2(b'\n', b'\r', source).is_some();
        (
            kind,
            errors,
            settings.newline,
            ends_line,
            settings.write_through,
        )
    };
    let translated = newline
        .written()
        .filter(|_| memchr::memchr(b'\n', source).is_some())
        .map(|end| translate_line_feeds(source, end));
    let bytes = match &translated {
        None => encode(py, kind, &errors, text, source)?,
        Some(translated) => {
            // An error shows the text that the encoder read.
            let object = buffered::owned(py, string(py, translated)?);
            encode(py, kind, &errors, object.bits(), translated)?
        }
    };
    if bytes.len() >= unsafe { layer(pointer) }.chunk_size {
        // The buffer can run Python that writes to this stream again.
        while unsafe { layer(pointer) }.owes_write {
            unsafe { write_pending(py, pointer) }?;
        }
    }
    let layer = unsafe { layer(pointer) };
    layer.pending.extend_from_slice(&bytes);
    layer.owes_write = !layer.pending.is_empty()
        || layer.owes_write
        || !crate::object::ops_sys::runtime_target_at_least(py, 3, 13);
    if layer.pending.len() >= layer.chunk_size || needs_flush || write_through {
        unsafe { write_pending(py, pointer) }?;
    }
    if needs_flush {
        unsafe { ask(py, pointer, Request::Flush) }?;
    }
    let layer = unsafe { self::layer(pointer) };
    if layer.snapshot.take().is_some() {
        layer.decoded.clear();
    }
    if let Some(decoder) = &mut layer.decoder {
        decoder.reset();
    }
    let count = utf8_codepoint_count_cached(py, source, Some(object as usize));
    Ok(int_bits_from_i64(py, count))
}

pub(in crate::builtins::io) unsafe fn flush(
    py: &PyToken<'_>,
    pointer: *mut u8,
) -> Result<u64, u64> {
    unsafe { require_open(py, pointer) }?;
    let layer = unsafe { layer(pointer) };
    layer.telling = layer.seekable;
    unsafe { write_pending(py, pointer) }?;
    unsafe { ask(py, pointer, Request::Flush) }.map(OwnedRuntimeValue::into_bits)
}

/// Call the method `flush` of the stream, which can be a program's own.
unsafe fn flush_method(py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
    let stream = MoltObject::from_ptr(pointer).bits();
    let flushed = io_call_noargs(py, stream, NameId::Flush);
    dec_ref_bits(py, flushed);
    if exception_pending(py) {
        return Err(failed());
    }
    Ok(())
}

pub(in crate::builtins::io) unsafe fn truncate(
    py: &PyToken<'_>,
    pointer: *mut u8,
    size: u64,
) -> Result<u64, u64> {
    unsafe { require_attached(py, pointer) }?;
    unsafe { flush_method(py, pointer) }?;
    unsafe { ask(py, pointer, Request::Truncate(size)) }.map(OwnedRuntimeValue::into_bits)
}

pub(in crate::builtins::io) unsafe fn detach(
    py: &PyToken<'_>,
    pointer: *mut u8,
) -> Result<u64, u64> {
    unsafe { require_attached(py, pointer) }?;
    unsafe { flush_method(py, pointer) }?;
    unsafe { require_attached(py, pointer) }?;
    let handle = unsafe { &mut *file_handle_ptr(pointer) };
    Ok(lifecycle::enter(handle, StreamLifecycle::Detached).into_stream(py))
}

/// A text stream is closed exactly while its buffer is, so nothing is recorded.
pub(in crate::builtins::io) unsafe fn close(
    py: &PyToken<'_>,
    pointer: *mut u8,
) -> Result<u64, u64> {
    unsafe { require_attached(py, pointer) }?;
    if unsafe { buffer_closed(py, pointer) }? {
        return Ok(failed());
    }
    let handle = unsafe { &*file_handle_ptr(pointer) };
    if handle.finalizing {
        let stream = MoltObject::from_ptr(pointer).bits();
        unclosed::ask(py, handle.buffer_bits, stream);
    }
    let _exception_scope = crate::builtins::exceptions::ExceptionStackScope::push(py);
    let _ = unsafe { flush_method(py, pointer) };
    let flush_error = crate::builtins::exceptions::take_raised(py);
    // The flush of a program can have detached the stream.
    let result = unsafe { require_attached(py, pointer) }.and_then(|()| {
        let bits = unsafe { (*file_handle_ptr(pointer)).buffer_bits };
        let buffer = OwnedRuntimeValue::retain(py.core_token(), bits);
        let result = buffered::owned(py, io_call_noargs(py, buffer.bits(), NameId::Close));
        if exception_pending(py) {
            Err(failed())
        } else {
            Ok(result)
        }
    });
    io_chain_close_error(py, flush_error);
    if exception_pending(py) {
        return Err(failed());
    }
    result.map(OwnedRuntimeValue::into_bits)
}

/// A position of `tell`: where `seek` puts the buffer, the flags of the decoder
/// there, and what the decoder then reads and skips. Inside a character that
/// several bytes made there is no simpler position.
#[cfg_attr(test, derive(Debug, PartialEq))]
#[derive(Default)]
pub(in crate::builtins::io) struct Cookie {
    pub(in crate::builtins::io) start: i64,
    pub(in crate::builtins::io) flags: i32,
    pub(in crate::builtins::io) feed: i32,
    pub(in crate::builtins::io) skip: i32,
    pub(in crate::builtins::io) at_end: bool,
}

impl Cookie {
    const BYTES: usize = 21;

    pub(in crate::builtins::io) fn build(&self, py: &PyToken<'_>) -> u64 {
        let mut bytes = [0u8; Self::BYTES];
        bytes[..8].copy_from_slice(&self.start.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.flags.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.feed.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.skip.to_le_bytes());
        bytes[20] = u8::from(self.at_end);
        int_bits_from_bigint(py, BigInt::from_bytes_le(Sign::Plus, &bytes))
    }

    pub(in crate::builtins::io) fn parse(py: &PyToken<'_>, position: u64) -> Result<Self, u64> {
        let number = match crate::builtins::numbers::index_bigint_integral_bits(position) {
            Some(number) => number,
            None => {
                let no_base = MoltObject::from_bool(false).bits();
                let number =
                    crate::molt_int_from_obj_attached_body(py, position, failed(), no_base);
                let number = buffered::owned(py, number);
                if exception_pending(py) {
                    return Err(failed());
                }
                crate::builtins::numbers::index_bigint_integral_bits(number.bits())
                    .ok_or_else(failed)?
            }
        };
        let (sign, digits) = number.to_bytes_le();
        let refused = match sign {
            Sign::Minus => Some("can't convert negative int to unsigned"),
            _ if digits.len() > Self::BYTES => Some("int too big to convert"),
            _ => None,
        };
        if let Some(message) = refused {
            return Err(raise_exception(py, BuiltinExc::OverflowError, message));
        }
        let mut bytes = [0u8; Self::BYTES];
        bytes[..digits.len()].copy_from_slice(&digits);
        let word =
            |at: usize| i32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
        Ok(Self {
            start: i64::from_le_bytes(bytes[..8].try_into().expect("eight bytes")),
            flags: word(8),
            feed: word(12),
            skip: word(16),
            at_end: bytes[20] != 0,
        })
    }
}

fn refuse_position(py: &PyToken<'_>) -> u64 {
    let message = "underlying stream is not seekable";
    raise_exception(py, BuiltinExc::UnsupportedOperation, message)
}

pub(in crate::builtins::io) unsafe fn tell(py: &PyToken<'_>, pointer: *mut u8) -> Result<u64, u64> {
    unsafe { require_open(py, pointer) }?;
    let layer = || unsafe { self::layer(pointer) };
    if !layer().seekable {
        return Err(refuse_position(py));
    }
    if !layer().telling {
        let message = "telling position disabled by next() call";
        return Err(raise_exception(py, BuiltinExc::OSError, message));
    }
    unsafe { write_pending(py, pointer) }?;
    unsafe { flush_method(py, pointer) }?;
    let position = unsafe { ask(py, pointer, Request::Tell) }?;
    let (Some(state), Some(snapshot)) = (
        layer().decoder.as_ref().map(|decoder| {
            let state = decoder.state();
            (state.waiting.to_vec(), state.flags)
        }),
        layer().snapshot.clone(),
    ) else {
        return Ok(position.into_bits());
    };
    let position = control::file_offset(py, position.bits())?;
    let mut cookie = Cookie {
        start: position.wrapping_sub(snapshot.input.len() as i64),
        flags: snapshot.flags,
        ..Cookie::default()
    };
    let read = {
        let decoded = &layer().decoded;
        decoded.count(&decoded.text[..decoded.used])
    };
    if read != 0 {
        let search = Search { py, pointer };
        let found = unsafe { search.find(&mut cookie, &snapshot.input, read, layer().ratio) };
        if let Some(decoder) = &mut layer().decoder {
            decoder.set_state(&state.0, state.1);
        }
        found?;
    }
    Ok(cookie.build(py))
}

/// The search of `tell` for the last safe start before the position: a place
/// where the decoder holds no byte. It uses the decoder of the stream, as
/// CPython's does, so `newlines` then knows the line ends that the search met.
struct Search<'a, 'py> {
    py: &'a PyToken<'py>,
    pointer: *mut u8,
}

impl Search<'_, '_> {
    /// The number of characters that `input` makes.
    unsafe fn decode(&self, input: &[u8], last: bool) -> Result<usize, u64> {
        let text = unsafe { decode(self.py, self.pointer, &input.to_vec(), last) }?;
        Ok(characters(&text))
    }

    /// The flags of the decoder, and the number of bytes that wait in it.
    unsafe fn state(&self) -> (i32, usize) {
        let decoder = unsafe { layer(self.pointer) }.decoder.as_ref();
        decoder.map_or((0, 0), |decoder| {
            let state = decoder.state();
            (state.flags, state.waiting.len())
        })
    }

    unsafe fn place(&self, cookie: &Cookie) {
        if let Some(decoder) = &mut unsafe { layer(self.pointer) }.decoder {
            decoder.place(cookie.start, cookie.flags);
        }
    }

    unsafe fn find(
        &self,
        cookie: &mut Cookie,
        input: &[u8],
        mut skip: usize,
        ratio: f64,
    ) -> Result<(), u64> {
        // First a start close to the position, from the size of the chunk.
        let mut start = ((ratio * skip as f64) as usize).min(input.len());
        let mut back = 1;
        while start > 0 {
            unsafe { self.place(cookie) };
            let count = unsafe { self.decode(&input[..start], false) }?;
            if count <= skip {
                let (flags, waiting) = unsafe { self.state() };
                if waiting == 0 {
                    cookie.flags = flags;
                    skip -= count;
                    break;
                }
                start -= waiting.min(start);
                back = 1;
            } else {
                start = start.saturating_sub(back);
                back *= 2;
            }
        }
        if start == 0 {
            unsafe { self.place(cookie) };
        }
        cookie.start = cookie.start.wrapping_add(start as i64);
        // Then one byte at a time, and each safe start becomes the new one.
        let mut count = 0;
        let mut rest = input[start..].chunks(1);
        while skip != 0 {
            let Some(byte) = rest.next() else {
                // The end of the stream can still make characters.
                count += unsafe { self.decode(&[], true) }?;
                cookie.at_end = true;
                if count < skip {
                    let message = "can't reconstruct logical file position";
                    return Err(raise_exception(self.py, BuiltinExc::OSError, message));
                }
                break;
            };
            count += unsafe { self.decode(byte, false) }?;
            cookie.feed += 1;
            let (flags, waiting) = unsafe { self.state() };
            if waiting == 0 && count <= skip {
                cookie.start = cookie.start.wrapping_add(i64::from(cookie.feed));
                cookie.flags = flags;
                cookie.feed = 0;
                skip -= count;
                count = 0;
            }
            if count >= skip {
                break;
            }
        }
        cookie.skip = skip as i32;
        Ok(())
    }
}

/// Compare a position, which can be any object, with zero.
fn compares(
    py: &PyToken<'_>,
    position: u64,
    compare: fn(&PyToken<'_>, u64, u64) -> u64,
) -> Result<bool, u64> {
    let answer = buffered::owned(py, compare(py, position, MoltObject::from_int(0).bits()));
    if exception_pending(py) {
        return Err(failed());
    }
    let answer = is_truthy(py, obj_from_bits(answer.bits()));
    if exception_pending(py) {
        return Err(failed());
    }
    Ok(answer)
}

use crate::object::ops_compare::{molt_eq_attached_body as equal, molt_lt_attached_body as less};

/// `seek(position, whence)`. The answer of a seek from the start is `position`
/// itself.
pub(in crate::builtins::io) unsafe fn seek(
    py: &PyToken<'_>,
    pointer: *mut u8,
    position: u64,
    whence: u64,
) -> Result<u64, u64> {
    let whence = crate::builtins::numbers::index_c_int_from_obj(py, whence).ok_or_else(failed)?;
    unsafe { require_open(py, pointer) }?;
    if !unsafe { layer(pointer) }.seekable {
        return Err(refuse_position(py));
    }
    let relative = match whence {
        0 => return unsafe { seek_to(py, pointer, position) },
        1 => "can't do nonzero cur-relative seeks",
        2 => "can't do nonzero end-relative seeks",
        _ => {
            let message = format!("invalid whence ({whence}, should be 0, 1 or 2)");
            return Err(raise_exception(py, BuiltinExc::ValueError, &message));
        }
    };
    if !compares(py, position, equal)? {
        return Err(raise_exception(
            py,
            BuiltinExc::UnsupportedOperation,
            relative,
        ));
    }
    if whence == 1 {
        let stream = MoltObject::from_ptr(pointer).bits();
        let position = buffered::owned(py, io_call_noargs(py, stream, NameId::Tell));
        if exception_pending(py) {
            return Err(failed());
        }
        return unsafe { seek_to(py, pointer, position.bits()) };
    }
    unsafe { flush_method(py, pointer) }?;
    {
        let layer = unsafe { layer(pointer) };
        layer.decoded.clear();
        layer.snapshot = None;
        if let Some(decoder) = &mut layer.decoder {
            decoder.reset();
        }
    }
    let end = unsafe { ask(py, pointer, Request::SeekEnd) }?;
    if unsafe { layer(pointer) }.encoder.is_some() {
        let empty = compares(py, end.bits(), equal)?;
        unsafe { layer(pointer) }.stand(empty);
    }
    Ok(end.into_bits())
}

unsafe fn seek_to(py: &PyToken<'_>, pointer: *mut u8, position: u64) -> Result<u64, u64> {
    if compares(py, position, less)? {
        let shown = crate::object::ops_format::format_obj_bytes(py, obj_from_bits(position));
        if exception_pending(py) {
            return Err(failed());
        }
        let shown = String::from_utf8_lossy(&shown);
        let message = format!("negative seek position {shown}");
        return Err(raise_exception(py, BuiltinExc::ValueError, &message));
    }
    unsafe { flush_method(py, pointer) }?;
    let cookie = Cookie::parse(py, position)?;
    unsafe { ask(py, pointer, Request::Seek(cookie.start)) }?;
    {
        let layer = unsafe { layer(pointer) };
        layer.decoded.clear();
        layer.snapshot = Some(Snapshot {
            flags: cookie.flags,
            input: Vec::new(),
        });
        if let Some(decoder) = &mut layer.decoder {
            decoder.place(cookie.start, cookie.flags);
        }
    }
    if cookie.skip != 0 {
        unsafe { replay(py, pointer, &cookie) }?;
    }
    unsafe { layer(pointer) }.stand(cookie.start == 0 && cookie.flags == 0);
    inc_ref_bits(py, position);
    Ok(position)
}

/// Feed the decoder from the safe start, as the read before `tell` did.
unsafe fn replay(py: &PyToken<'_>, pointer: *mut u8, cookie: &Cookie) -> Result<(), u64> {
    let request = Request::Read(Some(i64::from(cookie.feed)));
    let chunk = unsafe { ask(py, pointer, request) }?;
    let bytes = obj_from_bits(chunk.bits())
        .as_ptr()
        .filter(|&chunk| unsafe { object_type_id(chunk) } == TYPE_ID_BYTES);
    let Some(bytes) = bytes else {
        let found = object_type_name(py, TypeNameForm::TpName200, chunk.bits());
        let message =
            format!("underlying read() should have returned a bytes object, not '{found}'");
        return Err(raise_exception(py, BuiltinExc::TypeError, &message));
    };
    let input = unsafe { std::slice::from_raw_parts(bytes_data(bytes), bytes_len(bytes)) }.to_vec();
    unsafe { layer(pointer) }.snapshot = Some(Snapshot {
        flags: cookie.flags,
        input: input.clone(),
    });
    let text = unsafe { decode(py, pointer, &input, cookie.at_end) }?;
    let decoded = &mut unsafe { layer(pointer) }.decoded;
    decoded.set(text);
    let skip = usize::try_from(cookie.skip).unwrap_or(0);
    if decoded.count(&decoded.text) < skip {
        let message = "can't restore logical file position";
        return Err(raise_exception(py, BuiltinExc::OSError, message));
    }
    decoded.used = decoded.end_of(&decoded.text, skip);
    Ok(())
}

impl TextLayer {
    /// The buffer now stands at the start of the stream, or after it.
    fn stand(&mut self, at_start: bool) {
        if let Some(encoder) = &mut self.encoder {
            encoder.at_start = at_start;
        }
    }
}

/// Ask the buffer whether it can do `name`.
unsafe fn supports(py: &PyToken<'_>, pointer: *mut u8, name: NameId) -> Result<bool, u64> {
    let bits = unsafe { (*file_handle_ptr(pointer)).buffer_bits };
    let buffer = OwnedRuntimeValue::retain(py.core_token(), bits);
    let answer = buffered::owned(py, buffered::call(py, buffer.bits(), name, None));
    if exception_pending(py) {
        return Err(failed());
    }
    let answer = is_truthy(py, obj_from_bits(answer.bits()));
    if exception_pending(py) {
        return Err(failed());
    }
    Ok(answer)
}

/// Make the decoder and the encoder. The settings name the codec only after both
/// exist: a buffer that raises here leaves the old names, as in CPython.
unsafe fn start_codec(
    py: &PyToken<'_>,
    pointer: *mut u8,
    kind: EncodingKind,
    errors: &Arc<str>,
) -> Result<(), u64> {
    if unsafe { supports(py, pointer, NameId::Readable) }? {
        let translate = unsafe { settings(py, pointer) }?.newline.decoder();
        let decoder = TextDecoder::new(kind, Arc::clone(errors), translate);
        unsafe { layer(pointer) }.install(decoder);
    }
    if unsafe { supports(py, pointer, NameId::Writable) }? {
        let encoder = TextEncoder::new(kind, Arc::clone(errors), None);
        unsafe { layer(pointer) }.encoder = Some(encoder);
    }
    Ok(())
}

/// `_textiowrapper_fix_encoder_state`: a mark goes only to the start.
unsafe fn place_encoder(py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
    let layer = || unsafe { self::layer(pointer) };
    if !layer().seekable || layer().encoder.is_none() {
        return Ok(());
    }
    let bits = unsafe { (*file_handle_ptr(pointer)).buffer_bits };
    let buffer = OwnedRuntimeValue::retain(py.core_token(), bits);
    let position = buffered::call(py, buffer.bits(), NameId::Tell, None);
    let position = buffered::owned(py, position);
    if exception_pending(py) {
        return Err(failed());
    }
    let at_start = compares(py, position.bits(), equal)?;
    layer().stand(at_start);
    Ok(())
}

/// The part of `__init__` after the arguments are good: `settings` is `Err`
/// when the codec is unknown, and the stream then has no buffer.
pub(in crate::builtins::io) unsafe fn initialize(
    py: &PyToken<'_>,
    pointer: *mut u8,
    buffer: u64,
    settings: Result<TextSettings, String>,
) -> Result<(), u64> {
    unsafe {
        let decoders = layer(pointer).decoders;
        *layer(pointer) = TextLayer {
            decoders,
            ..TextLayer::unready()
        };
        lifecycle::replace_underlying(py, pointer, 0);
    }
    let settings = settings
        .map_err(|message| raise_exception::<u64>(py, BuiltinExc::LookupError, &message))?;
    let (kind, errors) = (settings.kind, Arc::clone(&settings.errors));
    unsafe {
        layer(pointer).settings = Some(settings);
        lifecycle::replace_underlying(py, pointer, buffer);
        start_codec(py, pointer, kind, &errors)?;
    }
    let seekable = unsafe { supports(py, pointer, NameId::Seekable) }?;
    let name = buffered::owned(py, NameId::Read1.owned_bits(py).ok_or_else(failed)?);
    let read1 = crate::builtins::platform::getattr_optional_bits(py, buffer, name.bits())?;
    if let Some(read1) = read1 {
        dec_ref_bits(py, read1);
    }
    {
        let layer = unsafe { layer(pointer) };
        layer.seekable = seekable;
        layer.telling = seekable;
        layer.has_read1 = read1.is_some();
    }
    unsafe { place_encoder(py, pointer) }?;
    let handle = unsafe { &mut *file_handle_ptr(pointer) };
    if handle.lifecycle == StreamLifecycle::Uninitialized {
        lifecycle::enter(handle, StreamLifecycle::Open).release(py);
    }
    Ok(())
}

/// `reconfigure(encoding, errors, newline, line_buffering, write_through)`.
pub(in crate::builtins::io) unsafe fn reconfigure(
    py: &PyToken<'_>,
    pointer: *mut u8,
    texts: [u64; 3],
    flags: [u64; 2],
) -> Result<(), u64> {
    let missing = missing_bits(py);
    let mut found = [None, None, None];
    for ((slot, name), bits) in found
        .iter_mut()
        .zip(["encoding", "errors", "newline"])
        .zip(texts)
    {
        if bits == missing || obj_from_bits(bits).is_none() {
            continue;
        }
        *slot = string_obj_to_owned(obj_from_bits(bits));
        if slot.is_none() {
            let kind = object_type_name(py, TypeNameForm::TpName, bits);
            let message =
                format!("reconfigure() argument '{name}' must be str or None, not {kind}");
            return Err(raise_exception(py, BuiltinExc::TypeError, &message));
        }
    }
    let [encoding, errors, newline] = found;
    let newline_given = texts[2] != missing;
    let codec_changes = encoding.is_some() || errors.is_some() || newline_given;
    if codec_changes && unsafe { layer(pointer) }.decoded.present {
        let message = "It is not possible to set the encoding or newline \
                       of stream after the first read";
        return Err(raise_exception(
            py,
            BuiltinExc::UnsupportedOperation,
            message,
        ));
    }
    if !validate_newline(py, newline.as_deref()) {
        return Err(failed());
    }
    let mut switches = {
        let layer = unsafe { layer(pointer) };
        [layer.line_buffering(), layer.write_through()]
    };
    for (switch, bits) in switches.iter_mut().zip(flags) {
        if bits != missing && !obj_from_bits(bits).is_none() {
            *switch = control::file_offset(py, bits)? != 0;
        }
    }
    // The method decides about a closed, detached or uninitialized stream.
    unsafe { flush_method(py, pointer) }?;
    unsafe { require_attached(py, pointer) }?;
    let layer = || unsafe { self::layer(pointer) };
    layer().ratio = 0.0;
    if codec_changes {
        let present = unsafe { settings(py, pointer) }?;
        if newline_given {
            present.newline = Newline::admitted(newline.as_deref());
        }
        let errors = errors.map(Arc::from);
        let (kind, encoding, errors) = match encoding {
            Some(encoding) => {
                let (kind, encoding) =
                    selected_text_encoding(py, Some(&encoding)).map_err(|message| {
                        raise_exception::<u64>(py, BuiltinExc::LookupError, &message)
                    })?;
                (
                    kind,
                    encoding,
                    errors.unwrap_or_else(|| Arc::from("strict")),
                )
            }
            None => (
                present.kind,
                present.encoding.clone(),
                errors.unwrap_or_else(|| Arc::clone(&present.errors)),
            ),
        };
        unsafe { start_codec(py, pointer, kind, &errors) }?;
        let present = unsafe { settings(py, pointer) }?;
        present.kind = kind;
        present.encoding = encoding;
        present.errors = errors;
        unsafe { place_encoder(py, pointer) }?;
    }
    if let Some(settings) = &mut layer().settings {
        [settings.line_buffering, settings.write_through] = switches;
    }
    Ok(())
}
