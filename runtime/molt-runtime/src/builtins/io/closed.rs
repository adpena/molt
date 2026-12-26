//! What a closed stream answers. CPython writes one of ten texts, and the
//! class that declares the method chooses it (Modules/_io/iobase.c, fileio.c,
//! bufferedio.c, textio.c, bytesio.c and stringio.c). This is the one place
//! that knows them.
//!
//! A buffered stream forwards some queries, and the text of those belongs to
//! its raw stream. So [`refuse`] calls the raw stream instead of naming a text.
use super::*;
use crate::{BuiltinExc, NameId};

/// The text of the class whose method refuses; `None` for the class is
/// `_IOBase`. No text is a query that a buffered stream forwards to its raw
/// stream.
const fn text(declarer: Option<StreamClass>, operation: NameId) -> Option<&'static str> {
    use StreamClass::*;
    Some(match declarer {
        None | Some(TextIOWrapper | BytesIO) => "I/O operation on closed file.",
        Some(FileIO | StringIO) => "I/O operation on closed file",
        Some(BufferedReader | BufferedWriter | BufferedRandom) => match operation {
            NameId::Read | NameId::Read1 => "read of closed file",
            NameId::Readinto | NameId::Readinto1 => "readinto of closed file",
            NameId::Readline => "readline of closed file",
            NameId::Peek => "peek of closed file",
            NameId::Write => "write to closed file",
            NameId::Seek => "seek of closed file",
            NameId::Truncate => "truncate of closed file",
            NameId::Flush => "flush of closed file",
            _ => return None,
        },
    })
}

#[cold]
fn raise(py: &PyToken<'_>, text: &str) -> u64 {
    raise_exception(py, BuiltinExc::ValueError, text)
}

/// `iobase_check_closed` and the inherited `flush`.
#[cold]
pub(super) fn refuse_base(py: &PyToken<'_>) -> u64 {
    raise(
        py,
        text(None, NameId::Closed).expect("_IOBase names its own text"),
    )
}

/// `CHECK_ATTACHED` and `CHECK_CLOSED` of Modules/_io/textio.c. An exact text
/// stream asks its buffer; a subclass answers with its own `closed` attribute.
/// That runs Python, so the caller holds no borrow of the stream.
pub(super) unsafe fn check_text(py: &PyToken<'_>, stream: *mut u8) -> Result<(), u64> {
    let class = unsafe { crate::object_class_bits(stream) };
    if StreamClass::exact(py, class).is_some()
        || StreamClass::of(py, class) != Some(StreamClass::TextIOWrapper)
    {
        return Ok(());
    }
    super::file_handle_require_attached(py, unsafe { &*super::file_handle_ptr(stream) })?;
    if buffered::closed(py, MoltObject::from_ptr(stream).bits())? {
        return Err(refuse_base(py));
    }
    Ok(())
}

/// The answer of a closed stream to one of its own methods. The caller holds no
/// borrow of the stream and no backend lock: a forwarded query runs Python.
#[cold]
pub(super) unsafe fn refuse(py: &PyToken<'_>, stream: *mut u8, operation: NameId) -> u64 {
    let declarer = unsafe { StreamClass::of_stream(py, stream) }.unwrap_or(StreamClass::FileIO);
    match text(Some(declarer), operation) {
        Some(text) => raise(py, text),
        None => unsafe {
            buffered::query(py, MoltObject::from_ptr(stream).bits(), stream, operation)
        },
    }
}

/// The answer of the raw stream that a buffered one reads directly, without a
/// call. The raw stream that `open` keeps inside a buffered one is a `FileIO`.
#[cold]
pub(super) unsafe fn refuse_raw(py: &PyToken<'_>, raw: *mut u8, operation: NameId) -> u64 {
    let declarer = unsafe { StreamClass::of_stream(py, raw) }
        .filter(|class| !class.is_buffered())
        .unwrap_or(StreamClass::FileIO);
    raise(
        py,
        text(Some(declarer), operation).expect("a raw stream names its own text"),
    )
}

pub(super) enum Direction {
    Read,
    Write,
}

/// The answer of an open stream that cannot read or cannot write.
#[cold]
pub(super) unsafe fn refuse_direction(
    py: &PyToken<'_>,
    stream: *mut u8,
    direction: Direction,
) -> u64 {
    let file = unsafe { StreamClass::of_stream(py, stream) } == Some(StreamClass::FileIO);
    let text = match (direction, file) {
        (Direction::Read, true) => "File not open for reading",
        (Direction::Read, false) => "not readable",
        (Direction::Write, true) => "File not open for writing",
        (Direction::Write, false) => "not writable",
    };
    raise_exception(py, BuiltinExc::UnsupportedOperation, text)
}
