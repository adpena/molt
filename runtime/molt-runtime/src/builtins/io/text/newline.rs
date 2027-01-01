use super::*;

/// The `newline` argument of a text stream.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::builtins::io) enum Newline {
    /// `None`: every line end reads as `\n`, and `\n` writes as the line end of
    /// the platform.
    Universal,
    /// `''`: every line end ends a line, and none is translated.
    Kept,
    Lf,
    Cr,
    CrLf,
}

impl Newline {
    /// `validate_newline` admitted the argument.
    pub(in crate::builtins::io) fn admitted(newline: Option<&str>) -> Self {
        match newline {
            None => Self::Universal,
            Some("") => Self::Kept,
            Some("\r") => Self::Cr,
            Some("\r\n") => Self::CrLf,
            Some(_) => Self::Lf,
        }
    }

    /// Whether the decoder translates; `None` without a newline decoder.
    pub(in crate::builtins::io) fn decoder(self) -> Option<bool> {
        match self {
            Self::Universal => Some(true),
            Self::Kept => Some(false),
            Self::Lf | Self::Cr | Self::CrLf => None,
        }
    }

    /// What a write puts in the place of `\n`.
    pub(in crate::builtins::io) fn written(self) -> Option<&'static [u8]> {
        match self {
            Self::Universal if cfg!(windows) => Some(b"\r\n"),
            Self::Cr => Some(b"\r"),
            Self::CrLf => Some(b"\r\n"),
            Self::Universal | Self::Kept | Self::Lf => None,
        }
    }

    /// `_PyIO_find_line_ending`: the end of the first line of `text`, or how
    /// much of `text` can not be part of a line end.
    pub(in crate::builtins::io) fn line_end(self, text: &[u8]) -> Result<usize, usize> {
        let one = |byte| {
            memchr::memchr(byte, text)
                .map(|at| at + 1)
                .ok_or(text.len())
        };
        match self {
            Self::Universal | Self::Lf => one(b'\n'),
            Self::Cr => one(b'\r'),
            Self::Kept => match memchr::memchr2(b'\r', b'\n', text) {
                Some(at) if text[at..].starts_with(b"\r\n") => Ok(at + 2),
                Some(at) => Ok(at + 1),
                None => Err(text.len()),
            },
            Self::CrLf => {
                let mut from = 0;
                while let Some(found) = memchr::memchr(b'\r', &text[from..]) {
                    let at = from + found;
                    match text.get(at + 1) {
                        Some(b'\n') => return Ok(at + 2),
                        Some(_) => from = at + 1,
                        None => return Err(at),
                    }
                }
                Err(text.len())
            }
        }
    }
}

/// `_io.IncrementalNewlineDecoder` without the decoder inside it.
#[derive(Clone, Copy)]
pub(in crate::builtins::io) struct NewlineState {
    pub(in crate::builtins::io) translate: bool,
    /// A final `\r` waits for the next chunk, which can start with `\n`.
    pub(in crate::builtins::io) pending_cr: bool,
    /// The `NEWLINE_KIND_*` bits so far.
    pub(in crate::builtins::io) seen: u8,
}

impl NewlineState {
    pub(in crate::builtins::io) const fn new(translate: bool) -> Self {
        Self {
            translate,
            pending_cr: false,
            seen: 0,
        }
    }

    /// Take one decoded chunk. The answer is whether `text` changed.
    pub(in crate::builtins::io) fn decode(&mut self, text: &mut Vec<u8>, last: bool) -> bool {
        let mut changed = false;
        if self.pending_cr && (last || !text.is_empty()) {
            text.insert(0, b'\r');
            self.pending_cr = false;
            changed = true;
        }
        // Hold back a final \r even without translation: a \r\n pair then
        // always leaves in one piece.
        if !last && text.last() == Some(&b'\r') {
            text.pop();
            self.pending_cr = true;
            changed = true;
        }
        if memchr::memchr(b'\r', text).is_none() {
            if self.seen & NEWLINE_KIND_LF == 0 && memchr::memchr(b'\n', text).is_some() {
                self.seen |= NEWLINE_KIND_LF;
            }
            return changed;
        }
        self.seen |= newline_kinds(text);
        if self.translate {
            *text = translate_universal_newlines(text);
            changed = true;
        }
        changed
    }
}

/// `text` with `end` in the place of every `\n`.
pub(in crate::builtins::io) fn translate_line_feeds(text: &[u8], end: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some(at) = memchr::memchr(b'\n', rest) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(end);
        rest = &rest[at + 1..];
    }
    out.extend_from_slice(rest);
    out
}

fn translate_universal_newlines(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0usize;
    while idx < bytes.len() {
        match bytes[idx] {
            b'\r' => {
                if idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
                    idx += 2;
                } else {
                    idx += 1;
                }
                out.push(b'\n');
            }
            byte => {
                out.push(byte);
                idx += 1;
            }
        }
    }
    out
}

/// The `NEWLINE_KIND_*` bits that occur in `text`, as UTF-8 bytes or chars.
pub(in crate::builtins::io) fn newline_kinds<T: Copy + PartialEq + From<u8>>(text: &[T]) -> u8 {
    let (cr, lf) = (T::from(b'\r'), T::from(b'\n'));
    let mut kinds = 0;
    let mut rest = text.iter().copied().peekable();
    while let Some(item) = rest.next() {
        if item == cr {
            kinds |= if rest.next_if_eq(&lf).is_some() {
                NEWLINE_KIND_CRLF
            } else {
                NEWLINE_KIND_CR
            };
        } else if item == lf {
            kinds |= NEWLINE_KIND_LF;
        }
    }
    kinds
}

/// CPython's `newlines` attribute: None, one string, or a tuple. The tuple
/// order is fixed and does not follow the order of the input.
pub(in crate::builtins::io) fn newlines_value(py: &PyToken<'_>, kinds: u8) -> Option<u64> {
    let mut values = Vec::with_capacity(3);
    for (kind, text) in [
        (NEWLINE_KIND_CR, b"\r".as_slice()),
        (NEWLINE_KIND_LF, b"\n"),
        (NEWLINE_KIND_CRLF, b"\r\n"),
    ] {
        if kinds & kind == 0 {
            continue;
        }
        let value = alloc_string(py, text);
        if value.is_null() {
            for value in values {
                dec_ref_bits(py, value);
            }
            return None;
        }
        values.push(MoltObject::from_ptr(value).bits());
    }
    match values[..] {
        [] => Some(MoltObject::none().bits()),
        [value] => Some(value),
        _ => {
            let result = alloc_tuple(py, &values);
            for value in values {
                dec_ref_bits(py, value);
            }
            (!result.is_null()).then(|| MoltObject::from_ptr(result).bits())
        }
    }
}
