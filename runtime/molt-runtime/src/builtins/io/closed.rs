//! What a closed stream answers. CPython writes one of ten texts, and the
//! class that declares the method chooses it (Modules/_io/iobase.c, fileio.c,
//! bufferedio.c, textio.c, bytesio.c and stringio.c). This is the one place
//! that knows them.
//!
//! A buffered stream forwards some queries, and the text of those belongs to
//! its raw stream. So [`refuse`] calls the raw stream instead of naming a text.
use super::*;
use crate::{BuiltinExc, NameId};

/// The C type whose method refuses.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Declarer {
    IOBase,
    FileIO,
    Buffered,
    TextIOWrapper,
    BytesIO,
    StringIO,
}

/// `None` is a query that a buffered stream forwards to its raw stream.
const fn text(declarer: Declarer, operation: NameId) -> Option<&'static str> {
    Some(match declarer {
        Declarer::IOBase | Declarer::TextIOWrapper | Declarer::BytesIO => {
            "I/O operation on closed file."
        }
        Declarer::FileIO | Declarer::StringIO => "I/O operation on closed file",
        Declarer::Buffered => match operation {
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

/// The C type behind a stream class: the first concrete one in the real MRO.
pub(super) fn native_class(py: &PyToken<'_>, class: u64) -> Declarer {
    let classes = builtin_classes(py);
    let rows = [
        (classes.file_io, Declarer::FileIO),
        (classes.buffered_reader, Declarer::Buffered),
        (classes.buffered_writer, Declarer::Buffered),
        (classes.buffered_random, Declarer::Buffered),
        (classes.text_io_wrapper, Declarer::TextIOWrapper),
        (classes.bytes_io, Declarer::BytesIO),
        (classes.string_io, Declarer::StringIO),
    ];
    let row = |base: u64| rows.iter().find(|row| row.0 == base).map(|row| row.1);
    row(class)
        .or_else(|| {
            let class = obj_from_bits(class).as_ptr()?;
            unsafe { crate::class_mro_view(py, class) }
                .iter()
                .find_map(|&base| row(base))
        })
        .unwrap_or(Declarer::FileIO)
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
        text(Declarer::IOBase, NameId::Closed).expect("IOBase names its own text"),
    )
}

/// The answer of a closed stream to one of its own methods. The caller holds no
/// borrow of the stream and no backend lock: a forwarded query runs Python.
#[cold]
pub(super) unsafe fn refuse(py: &PyToken<'_>, stream: *mut u8, operation: NameId) -> u64 {
    let declarer = native_class(py, unsafe { object_class_bits(stream) });
    match text(declarer, operation) {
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
    let declarer = match native_class(py, unsafe { object_class_bits(raw) }) {
        Declarer::Buffered => Declarer::FileIO,
        own => own,
    };
    raise(
        py,
        text(declarer, operation).expect("a raw stream names its own text"),
    )
}
