use super::*;
use crate::BuiltinExc;
use std::borrow::Cow;

pub(in crate::builtins::io) unsafe fn text_backend_read(
    _py: &PyToken<'_>,
    backend: &mut MoltFileBackend,
    size: Option<usize>,
) -> Result<String, u64> {
    let MoltFileBackend::Text(text_backend) = backend else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::UnsupportedOperation,
            "text backend missing",
        ));
    };
    let limit = size.unwrap_or(usize::MAX);
    let mut out = String::new();
    let mut count = 0usize;
    let mut idx = text_backend.pos;
    let len = text_backend.data.len();
    while idx < len && count < limit {
        let ch = text_backend.data[idx];
        out.push(ch);
        idx += 1;
        count += 1;
    }
    text_backend.pos = idx;
    Ok(out)
}

pub(in crate::builtins::io) unsafe fn text_backend_readline(
    _py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
    limit: Option<usize>,
) -> Result<String, u64> {
    let MoltFileBackend::Text(text_backend) = backend else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::UnsupportedOperation,
            "text backend missing",
        ));
    };
    let newline = handle.newline.as_deref();
    let max_len = limit.unwrap_or(usize::MAX);
    let mut out = String::new();
    let mut count = 0usize;
    let mut idx = text_backend.pos;
    let len = text_backend.data.len();
    while idx < len && count < max_len {
        let ch = text_backend.data[idx];
        match newline {
            Some("") => {
                if ch == '\r' {
                    if count >= max_len {
                        break;
                    }
                    out.push('\r');
                    count += 1;
                    if count >= max_len {
                        idx += 1;
                        break;
                    }
                    if idx + 1 < len && text_backend.data[idx + 1] == '\n' {
                        out.push('\n');
                        idx += 2;
                    } else {
                        idx += 1;
                    }
                    break;
                }
                out.push(ch);
                count += 1;
                idx += 1;
                if ch == '\n' {
                    break;
                }
            }
            // Universal text already holds only line feeds.
            None | Some("\n") => {
                out.push(ch);
                count += 1;
                idx += 1;
                if ch == '\n' {
                    break;
                }
            }
            Some("\r") => {
                out.push(ch);
                count += 1;
                idx += 1;
                if ch == '\r' {
                    break;
                }
            }
            Some("\r\n") => {
                if ch == '\r' && idx + 1 < len && text_backend.data[idx + 1] == '\n' {
                    if count >= max_len {
                        break;
                    }
                    out.push('\r');
                    count += 1;
                    if count >= max_len {
                        idx += 1;
                        break;
                    }
                    out.push('\n');
                    idx += 2;
                    break;
                }
                out.push(ch);
                count += 1;
                idx += 1;
            }
            Some(_) => {
                out.push(ch);
                count += 1;
                idx += 1;
                if ch == '\n' {
                    break;
                }
            }
        }
    }
    text_backend.pos = idx;
    Ok(out)
}

/// The text StringIO stores for `text`, and the newline kinds it saw. CPython
/// decodes universal newlines as they are written, each write on its own, and
/// never uses the platform's line separator.
pub(in crate::builtins::io) fn stored_text<'a>(
    text: &'a str,
    newline: Option<&str>,
) -> (Cow<'a, str>, u8) {
    match newline {
        None => {
            let kinds = newline_kinds(text.as_bytes());
            if kinds & !NEWLINE_KIND_LF == 0 {
                return (Cow::Borrowed(text), kinds);
            }
            let unified = text.replace("\r\n", "\n").replace('\r', "\n");
            (Cow::Owned(unified), kinds)
        }
        Some("") => (Cow::Borrowed(text), newline_kinds(text.as_bytes())),
        Some("\n") => (Cow::Borrowed(text), 0),
        Some(target) => (Cow::Owned(text.replace('\n', target)), 0),
    }
}

pub(in crate::builtins::io) unsafe fn text_backend_write(
    _py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
    text: &str,
) -> Result<usize, u64> {
    let MoltFileBackend::Text(text_backend) = backend else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::UnsupportedOperation,
            "text backend missing",
        ));
    };
    let (stored, kinds) = stored_text(text, handle.newline.as_deref());
    handle.newlines |= kinds;
    let chars: Vec<char> = stored.chars().collect();
    let pos = text_backend.pos;
    if pos > text_backend.data.len() {
        text_backend.data.resize(pos, '\0');
    }
    let end = pos.saturating_add(chars.len());
    if end > text_backend.data.len() {
        text_backend.data.resize(end, '\0');
    }
    text_backend.data[pos..end].copy_from_slice(&chars);
    text_backend.pos = end;
    // The caller's length, not the translated one.
    Ok(text.chars().count())
}

pub(in crate::builtins::io) unsafe fn text_backend_getvalue(
    _py: &PyToken<'_>,
    backend: &mut MoltFileBackend,
) -> Result<String, u64> {
    let MoltFileBackend::Text(text_backend) = backend else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::UnsupportedOperation,
            "text backend missing",
        ));
    };
    Ok(text_backend.data.iter().collect())
}

pub(in crate::builtins::io) unsafe fn text_backend_seek(
    _py: &PyToken<'_>,
    backend: &mut MoltFileBackend,
    offset: i64,
    whence: i64,
) -> Result<i64, u64> {
    let MoltFileBackend::Text(text_backend) = backend else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::UnsupportedOperation,
            "text backend missing",
        ));
    };
    let offset = isize::try_from(offset).map_err(|_| {
        raise_exception::<u64>(
            _py,
            BuiltinExc::OverflowError,
            "Python int too large to convert to C ssize_t",
        )
    })?;
    if !matches!(whence, 0..=2) {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::ValueError,
            "invalid whence",
        ));
    }
    if whence == 0 && offset < 0 {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::ValueError,
            "negative seek position",
        ));
    }
    if whence != 0 && offset != 0 {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::OSError,
            "Can't do nonzero cur-relative seeks",
        ));
    }
    let pos = match whence {
        0 => offset as usize,
        1 => text_backend.pos,
        2 => text_backend.data.len(),
        _ => unreachable!(),
    };
    text_backend.pos = pos;
    Ok(pos as i64)
}

pub(in crate::builtins::io) unsafe fn text_backend_truncate(
    _py: &PyToken<'_>,
    backend: &mut MoltFileBackend,
    size: usize,
) -> Result<(), u64> {
    let MoltFileBackend::Text(text_backend) = backend else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::UnsupportedOperation,
            "text backend missing",
        ));
    };
    if size < text_backend.data.len() {
        text_backend.data.truncate(size);
    } else if size > text_backend.data.len() {
        text_backend.data.resize(size, '\0');
    }
    if text_backend.pos > text_backend.data.len() {
        text_backend.pos = text_backend.data.len();
    }
    Ok(())
}

pub(in crate::builtins::io) unsafe fn text_backend_tell(
    _py: &PyToken<'_>,
    backend: &mut MoltFileBackend,
) -> Result<i64, u64> {
    let MoltFileBackend::Text(text_backend) = backend else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::UnsupportedOperation,
            "text backend missing",
        ));
    };
    Ok(text_backend.pos as i64)
}
