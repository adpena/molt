//! The seven concrete stream classes of Modules/_io. A stream object keeps the
//! C structure of one of them, and a subclass keeps it too. This is the one
//! list: the texts, the initializers, the members and the method tables all
//! ask it which class a stream has.
use crate::{PyToken, builtin_classes, obj_from_bits, object_class_bits};

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum StreamClass {
    FileIO,
    BufferedReader,
    BufferedWriter,
    BufferedRandom,
    TextIOWrapper,
    BytesIO,
    StringIO,
}

impl StreamClass {
    pub(crate) const ALL: [Self; 7] = [
        Self::FileIO,
        Self::BufferedReader,
        Self::BufferedWriter,
        Self::BufferedRandom,
        Self::TextIOWrapper,
        Self::BytesIO,
        Self::StringIO,
    ];

    pub(crate) fn bits(self, py: &PyToken<'_>) -> u64 {
        let classes = builtin_classes(py);
        match self {
            Self::FileIO => classes.file_io,
            Self::BufferedReader => classes.buffered_reader,
            Self::BufferedWriter => classes.buffered_writer,
            Self::BufferedRandom => classes.buffered_random,
            Self::TextIOWrapper => classes.text_io_wrapper,
            Self::BytesIO => classes.bytes_io,
            Self::StringIO => classes.string_io,
        }
    }

    /// The row of `class` itself. A subclass has none.
    pub(crate) fn exact(py: &PyToken<'_>, class: u64) -> Option<Self> {
        Self::ALL.into_iter().find(|row| row.bits(py) == class)
    }

    /// The row whose C structure `class` keeps: the first one in the real MRO.
    pub(crate) fn of(py: &PyToken<'_>, class: u64) -> Option<Self> {
        Self::exact(py, class).or_else(|| {
            let class = obj_from_bits(class).as_ptr()?;
            unsafe { crate::class_mro_view(py, class) }
                .iter()
                .find_map(|&base| Self::exact(py, base))
        })
    }

    /// The row of a stream object.
    pub(super) unsafe fn of_stream(py: &PyToken<'_>, stream: *mut u8) -> Option<Self> {
        Self::of(py, unsafe { object_class_bits(stream) })
    }

    pub(super) const fn is_buffered(self) -> bool {
        matches!(
            self,
            Self::BufferedReader | Self::BufferedWriter | Self::BufferedRandom
        )
    }

    /// Whether the class goes above another stream. `object.__new__` makes its
    /// instance, and only `__init__` reads arguments.
    pub(crate) const fn wraps_stream(self) -> bool {
        self.is_buffered() || matches!(self, Self::TextIOWrapper)
    }
}
