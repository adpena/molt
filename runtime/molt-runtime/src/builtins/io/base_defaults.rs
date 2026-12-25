//! The defaults that `_IOBase`, `_BufferedIOBase` and `_TextIOBase` give their
//! subclasses, over the public stream protocol alone. Pinned CPython
//! Modules/_io/iobase.c, bufferedio.c and textio.c own the call and error
//! order. No Rust storage borrow spans a Python callback.
use super::buffered::{Capability, call, owned, require, trap_eintr};
use super::*;
use crate::BuiltinExc;
use crate::NameId;
use crate::builtins::functions::RuntimeCallableRef;
use crate::builtins::functions::native_callable::{
    NativeCallableKind as Kind, NativeCallableSpec as Spec,
};
use crate::builtins::methods::{builtin_func_bits, builtin_func_bits_with_defaults_tuple};
use crate::builtins::numbers::{index_c_int_from_obj, optional_index_ssize_from_obj};
use molt_runtime_core::OwnedRuntimeValue;

/// The names `_IOBase`, `_BufferedIOBase` and `_TextIOBase` declare here.
/// `None` leaves the name to the file table.
pub(crate) fn base_default(py: &PyToken<'_>, owner: u64, name: NameId) -> Option<u64> {
    let classes = builtin_classes(py);
    let none = MoltObject::none().bits();
    let minus_one = MoltObject::from_int(-1).bits();
    let zero = MoltObject::from_int(0).bits();
    let declared = |rows: &[(NameId, RuntimeCallableRef, u64, Option<u64>)]| {
        let &(_, callable, arity, default) = rows.iter().find(|row| row.0 == name)?;
        let kind = if matches!(name, NameId::DunderIter | NameId::DunderNext) {
            Kind::WrapperDescriptor
        } else {
            Kind::MethodDescriptor
        };
        let spec = Spec::declared(kind, owner, name);
        Some(match default {
            Some(value) => {
                builtin_func_bits_with_defaults_tuple(py, spec, callable, arity, &[value])
            }
            None => builtin_func_bits(py, spec, callable, arity),
        })
    };
    if owner == classes.io_base {
        return declared(&[
            (NameId::Seek, fn_ref!(io_base_seek), 3, Some(zero)),
            (NameId::Tell, fn_ref!(io_base_tell), 1, None),
            (NameId::Truncate, fn_ref!(io_base_truncate), 2, Some(none)),
            (NameId::Fileno, fn_ref!(io_base_fileno), 1, None),
            (NameId::Seekable, fn_ref!(io_base_unable), 1, None),
            (NameId::Readable, fn_ref!(io_base_unable), 1, None),
            (NameId::Writable, fn_ref!(io_base_unable), 1, None),
            (
                NameId::PrivateCheckSeekable,
                fn_ref!(io_base_check_seekable),
                1,
                None,
            ),
            (
                NameId::PrivateCheckReadable,
                fn_ref!(io_base_check_readable),
                1,
                None,
            ),
            (
                NameId::PrivateCheckWritable,
                fn_ref!(io_base_check_writable),
                1,
                None,
            ),
            (NameId::Isatty, fn_ref!(io_base_isatty), 1, None),
            (NameId::DunderIter, fn_ref!(io_base_iter), 1, None),
            (NameId::DunderNext, fn_ref!(io_base_next), 1, None),
            (
                NameId::Readline,
                fn_ref!(io_base_readline),
                2,
                Some(minus_one),
            ),
            (
                NameId::Readlines,
                fn_ref!(io_base_readlines),
                2,
                Some(minus_one),
            ),
            (NameId::Writelines, fn_ref!(io_base_writelines), 2, None),
        ]);
    }
    if owner == classes.buffered_io_base {
        return declared(&[
            (NameId::Read, fn_ref!(stream_base_read), 2, Some(minus_one)),
            (
                NameId::Read1,
                fn_ref!(stream_base_read1),
                2,
                Some(minus_one),
            ),
            (NameId::Readinto, fn_ref!(buffered_base_readinto), 2, None),
            (NameId::Readinto1, fn_ref!(buffered_base_readinto1), 2, None),
            (NameId::Write, fn_ref!(buffered_base_write), 2, None),
        ]);
    }
    if owner == classes.text_io_base {
        return declared(&[
            (NameId::Read, fn_ref!(stream_base_read), 2, Some(minus_one)),
            (
                NameId::Readline,
                fn_ref!(text_base_readline),
                2,
                Some(minus_one),
            ),
            (NameId::Write, fn_ref!(text_base_write), 2, None),
        ]);
    }
    None
}

/// Whether a concrete stream class declares a method of the file table in
/// Modules/_io. It inherits every other one, so an override of the method that
/// the default calls stays visible. The rows are equal from 3.12 through 3.15.
pub(crate) fn declares(py: &PyToken<'_>, owner: u64, name: NameId) -> bool {
    const FILE: u8 = 1;
    const READER: u8 = 1 << 1;
    const WRITER: u8 = 1 << 2;
    const RANDOM: u8 = 1 << 3;
    const TEXT: u8 = 1 << 4;
    const BYTES: u8 = 1 << 5;
    const STRING: u8 = 1 << 6;
    let c = builtin_classes(py);
    let class = match owner {
        _ if owner == c.file_io => FILE,
        _ if owner == c.buffered_reader => READER,
        _ if owner == c.buffered_writer => WRITER,
        _ if owner == c.buffered_random => RANDOM,
        _ if owner == c.text_io_wrapper => TEXT,
        _ if owner == c.bytes_io => BYTES,
        _ if owner == c.string_io => STRING,
        _ => return true,
    };
    let declaring = match name {
        NameId::Read | NameId::Readable => !WRITER,
        NameId::Readline | NameId::DunderNext => !(FILE | WRITER),
        NameId::Write | NameId::Writable => !READER,
        NameId::Readlines | NameId::Writelines | NameId::DunderIter | NameId::Getbuffer => BYTES,
        NameId::Read1 => READER | RANDOM | BYTES,
        NameId::Readinto => FILE | READER | RANDOM | BYTES,
        NameId::Readinto1 | NameId::Peek => READER | RANDOM,
        NameId::Flush => !(FILE | STRING),
        NameId::Detach => READER | WRITER | RANDOM | TEXT,
        NameId::Fileno => !(BYTES | STRING),
        NameId::Isatty => !STRING,
        NameId::Getvalue => BYTES | STRING,
        NameId::DunderRepr => !(BYTES | STRING),
        _ => return true,
    };
    declaring & class != 0
}

/// Whether the native methods `names` of an open builtin stream are the ones
/// that Python would call. A default then skips the calls between them.
fn unchanged(py: &PyToken<'_>, stream: u64, names: &[NameId]) -> bool {
    let Some(pointer) = obj_from_bits(stream)
        .as_ptr()
        .filter(|&pointer| unsafe { object_type_id(pointer) } == TYPE_ID_FILE_HANDLE)
    else {
        return false;
    };
    unsafe {
        let class = object_class_bits(pointer);
        obj_from_bits(class)
            .as_ptr()
            .is_some_and(|class| crate::object::class_is_immutable(py, class))
            && names.iter().all(|&name| declares(py, class, name))
            && !super::buffered::overrides(py, pointer, names)
            && !file_handle_is_closed(&*file_handle_ptr(pointer))
    }
}

fn unsupported(py: &PyToken<'_>, operation: &str) -> u64 {
    raise_exception(py, BuiltinExc::UnsupportedOperation, operation)
}

/// A default that only refuses: its unused `int` argument still converts first.
fn unsupported_after_int(py: &PyToken<'_>, size: u64, operation: &str) -> u64 {
    if index_c_int_from_obj(py, size).is_none() {
        return MoltObject::none().bits();
    }
    unsupported(py, operation)
}

macro_rules! entry {
    ($name:ident, $py:ident, ($($argument:ident),*), $body:expr) => {
        pub(crate) extern "C" fn $name(context: u64, $($argument: u64),*) -> u64 {
            let attached = unsafe { crate::PyToken::from_attached_context(context) };
            crate::with_attached_entry_nopanic!(attached, $py, { $body })
        }
    };
}

entry!(io_base_seek, py, (_stream, offset, whence), {
    if index_c_int_from_obj(py, offset).is_none() {
        return MoltObject::none().bits();
    }
    unsupported_after_int(py, whence, "seek")
});
entry!(io_base_truncate, py, (_stream, _size), {
    unsupported(py, "truncate")
});
entry!(io_base_fileno, py, (_stream), unsupported(py, "fileno"));
entry!(io_base_unable, _py, (_stream), {
    MoltObject::from_bool(false).bits()
});
entry!(stream_base_read, py, (_stream, size), {
    unsupported_after_int(py, size, "read")
});
entry!(stream_base_read1, py, (_stream, size), {
    unsupported_after_int(py, size, "read1")
});
entry!(text_base_readline, py, (_stream, size), {
    unsupported_after_int(py, size, "readline")
});
entry!(buffered_base_write, py, (_stream, _data), {
    unsupported(py, "write")
});
entry!(text_base_write, py, (_stream, text), {
    let is_str = obj_from_bits(text)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_STRING);
    if !is_str {
        let found = if obj_from_bits(text).is_none() {
            "None".to_owned()
        } else {
            class_name_for_error(type_of_bits(py, text))
        };
        let message = format!("write() argument 1 must be str, not {found}");
        return raise_exception(py, BuiltinExc::TypeError, &message);
    }
    unsupported(py, "write")
});

entry!(io_base_tell, py, (stream), {
    let key = NameId::Seek.bits(py);
    if key == 0 {
        return MoltObject::none().bits();
    }
    let seek = owned(
        py,
        molt_getattr_builtin_attached_body(py, stream, key, missing_bits(py)),
    );
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    unsafe {
        call_callable2(
            py,
            seek.bits(),
            MoltObject::from_int(0).bits(),
            MoltObject::from_int(1).bits(),
        )
    }
});

fn check(py: &PyToken<'_>, stream: u64, capability: Capability) -> u64 {
    if require(py, stream, capability) {
        MoltObject::from_bool(true).bits()
    } else {
        MoltObject::none().bits()
    }
}

entry!(io_base_check_seekable, py, (stream), {
    check(py, stream, Capability::Seekable)
});
entry!(io_base_check_readable, py, (stream), {
    check(py, stream, Capability::Readable)
});
entry!(io_base_check_writable, py, (stream), {
    check(py, stream, Capability::Writable)
});

/// `iobase_check_closed`: the virtual `closed` attribute, not the base marker.
fn is_open(py: &PyToken<'_>, stream: u64) -> bool {
    io_base_check_closed(py.attached_context(), stream);
    !exception_pending(py)
}

entry!(io_base_isatty, py, (stream), {
    if !is_open(py, stream) {
        return MoltObject::none().bits();
    }
    MoltObject::from_bool(false).bits()
});
entry!(io_base_iter, py, (stream), {
    if !is_open(py, stream) {
        return MoltObject::none().bits();
    }
    inc_ref_bits(py, stream);
    stream
});
entry!(io_base_next, py, (stream), {
    let line = owned(py, call(py, stream, NameId::Readline, None));
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    match line_length(py, line.bits()) {
        None => MoltObject::none().bits(),
        Some(0) => raise_exception(py, BuiltinExc::StopIteration, ""),
        Some(_) => line.into_bits(),
    }
});

fn line_length(py: &PyToken<'_>, line: u64) -> Option<i64> {
    let length = owned(py, molt_len_attached_body(py, line));
    if exception_pending(py) {
        return None;
    }
    to_i64(obj_from_bits(length.bits()))
}

/// The bytes of a `peek` or `read` result, or CPython's OSError for another type.
fn chunk<'a>(py: &PyToken<'_>, value: &'a OwnedRuntimeValue<'_>, method: &str) -> Option<&'a [u8]> {
    let Some(pointer) = obj_from_bits(value.bits())
        .as_ptr()
        .filter(|&pointer| unsafe { object_type_id(pointer) == TYPE_ID_BYTES })
    else {
        let found = type_name(py, obj_from_bits(value.bits()));
        let message = format!("{method}() should have returned a bytes object, not '{found}'");
        let _ = raise_exception::<u64>(py, BuiltinExc::OSError, &message);
        return None;
    };
    // `value` owns the immutable object for as long as the slice lives.
    Some(unsafe { std::slice::from_raw_parts(bytes_data(pointer), bytes_len(pointer)) })
}

entry!(io_base_readline, py, (stream, size), {
    let none = MoltObject::none().bits();
    let Some(limit) = optional_index_ssize_from_obj(py, size, -1) else {
        return none;
    };
    let limit = usize::try_from(limit).ok();
    let key = NameId::Peek.bits(py);
    if key == 0 {
        return none;
    }
    let peek = match crate::builtins::platform::getattr_optional_bits(py, stream, key) {
        Ok(value) => value.map(|value| owned(py, value)),
        Err(error) => return error,
    };
    let mut line: Vec<u8> = Vec::new();
    while limit.is_none_or(|limit| line.len() < limit) {
        let mut ahead = 1;
        if let Some(peek) = &peek {
            let one = MoltObject::from_int(1).bits();
            let buffered = owned(py, unsafe { call_callable1(py, peek.bits(), one) });
            if exception_pending(py) {
                if trap_eintr(py) {
                    continue;
                }
                return none;
            }
            let Some(bytes) = chunk(py, &buffered, "peek") else {
                return none;
            };
            if !bytes.is_empty() {
                // Before 3.14 the limit ignored the bytes already read.
                let room = limit.map_or(bytes.len(), |limit| {
                    if crate::object::ops_sys::runtime_target_at_least(py, 3, 14) {
                        limit - line.len()
                    } else {
                        limit
                    }
                });
                let window = &bytes[..bytes.len().min(room)];
                ahead = window
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(window.len(), |index| index + 1);
            }
        }
        let count = MoltObject::from_int(ahead as i64).bits();
        let data = owned(py, call(py, stream, NameId::Read, Some(count)));
        if exception_pending(py) {
            if trap_eintr(py) {
                continue;
            }
            return none;
        }
        let Some(bytes) = chunk(py, &data, "read") else {
            return none;
        };
        if bytes.is_empty() {
            break;
        }
        if line.try_reserve(bytes.len()).is_err() {
            return raise_exception(py, BuiltinExc::MemoryError, "");
        }
        line.extend_from_slice(bytes);
        if line.last() == Some(&b'\n') {
            break;
        }
    }
    let pointer = alloc_bytes(py, &line);
    if pointer.is_null() {
        return none;
    }
    MoltObject::from_ptr(pointer).bits()
});

entry!(io_base_readlines, py, (stream, hint), {
    let none = MoltObject::none().bits();
    let _stream = OwnedRuntimeValue::retain(py.core_token(), stream);
    let Some(hint) = optional_index_ssize_from_obj(py, hint, -1) else {
        return none;
    };
    if is_text(stream) && unchanged(py, stream, &[NameId::Readline, NameId::DunderNext]) {
        // This default stops after `hint`; `BytesIO.readlines` stops at it.
        let hint = if hint <= 0 {
            hint
        } else {
            hint.saturating_add(1)
        };
        return super::read::molt_file_readlines_attached_body(
            py,
            stream,
            int_bits_from_i64(py, hint),
        );
    }
    if hint <= 0 {
        return unsafe { crate::object::ops::list_from_iter_bits(py, stream) }.unwrap_or(none);
    }
    let list = alloc_list(py, &[]);
    if list.is_null() {
        return none;
    }
    let result = owned(py, MoltObject::from_ptr(list).bits());
    let Some(mut lines) = crate::object::iterable::OwnedIterator::new(py, stream) else {
        return none;
    };
    let mut total = 0i64;
    loop {
        let line = match lines.next() {
            Ok(Some(line)) => owned(py, line),
            Ok(None) => return result.into_bits(),
            Err(_) => return none,
        };
        molt_list_append_attached_body(py, result.bits(), line.bits());
        if exception_pending(py) {
            return none;
        }
        let Some(length) = line_length(py, line.bits()) else {
            return none;
        };
        if length > hint - total {
            return result.into_bits();
        }
        total += length;
    }
});

fn is_text(stream: u64) -> bool {
    obj_from_bits(stream)
        .as_ptr()
        .is_some_and(|pointer| unsafe {
            object_type_id(pointer) == TYPE_ID_FILE_HANDLE && (*file_handle_ptr(pointer)).text
        })
}

entry!(io_base_writelines, py, (stream, lines), {
    let none = MoltObject::none().bits();
    if !is_open(py, stream) {
        return none;
    }
    let Some(mut lines) = crate::object::iterable::OwnedIterator::new(py, lines) else {
        return none;
    };
    loop {
        let line = match lines.next() {
            Ok(Some(line)) => owned(py, line),
            Ok(None) | Err(_) => return none,
        };
        // Producing the line can have changed the stream.
        let native = unchanged(py, stream, &[NameId::Write]);
        loop {
            let result = if native {
                molt_file_write_attached_body(py, stream, line.bits())
            } else {
                call(py, stream, NameId::Write, Some(line.bits()))
            };
            dec_ref_bits(py, result);
            if !exception_pending(py) {
                break;
            }
            if !trap_eintr(py) {
                return none;
            }
        }
    }
});

entry!(buffered_base_readinto, py, (stream, buffer), {
    readinto(py, stream, buffer, NameId::Readinto, NameId::Read)
});
entry!(buffered_base_readinto1, py, (stream, buffer), {
    readinto(py, stream, buffer, NameId::Readinto1, NameId::Read1)
});

fn readinto(py: &PyToken<'_>, stream: u64, buffer: u64, name: NameId, read: NameId) -> u64 {
    let none = MoltObject::none().bits();
    let buffer = match super::read::writable_buffer_argument(py, buffer, name.as_str(), "argument")
    {
        Ok(buffer) => buffer,
        Err(error) => return error,
    };
    let size = int_bits_from_i64(py, buffer.len() as i64);
    let data = owned(py, call(py, stream, read, Some(size)));
    if exception_pending(py) {
        return none;
    }
    let Some(pointer) = obj_from_bits(data.bits())
        .as_ptr()
        .filter(|&pointer| unsafe { object_type_id(pointer) == TYPE_ID_BYTES })
    else {
        return raise_exception(py, BuiltinExc::TypeError, "read() should return bytes");
    };
    let bytes = unsafe { std::slice::from_raw_parts(bytes_data(pointer), bytes_len(pointer)) };
    if bytes.len() > buffer.len() {
        let message = format!(
            "read() returned too much data: {} bytes requested, {} returned",
            buffer.len(),
            bytes.len()
        );
        return raise_exception(py, BuiltinExc::ValueError, &message);
    }
    // The export pins the buffer's address and length across the callback.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.as_mut_ptr(), bytes.len()) };
    int_bits_from_i64(py, bytes.len() as i64)
}
