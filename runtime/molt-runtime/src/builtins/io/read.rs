use super::*;
use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;

/// Convert a size before its method reads the stream: the conversion can run
/// Python, and CPython reports a bad size before a closed stream. The inner
/// `None` is a negative size, which has no limit.
unsafe fn size_argument(
    py: &PyToken<'_>,
    stream: *mut u8,
    operation: crate::NameId,
    size: u64,
) -> Option<Option<usize>> {
    use crate::NameId;
    use crate::builtins::numbers::{index_ssize_from_obj, optional_index_ssize_from_obj};
    // An inline integer can still be over the `Py_ssize_t` of wasm32.
    let inline = obj_from_bits(size).as_int();
    if let Some(size) = inline.and_then(|size| isize::try_from(size).ok()) {
        return Some(usize::try_from(size).ok());
    }
    let class = unsafe { StreamClass::of_stream(py, stream) };
    let size = match (class, operation) {
        // These declare a plain `Py_ssize_t`, which refuses `None`.
        (Some(class), NameId::Read1 | NameId::Peek) if class.is_buffered() => {
            index_ssize_from_obj(py, size)
        }
        _ => optional_index_ssize_from_obj(py, size, -1)?,
    };
    (!exception_pending(py)).then(|| usize::try_from(size).ok())
}

/// A new `str` or `bytes` of a read.
fn new_text(py: &PyToken<'_>, text: &[u8]) -> u64 {
    let pointer = alloc_string(py, text);
    if pointer.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(pointer).bits()
}

fn new_bytes(py: &PyToken<'_>, bytes: &[u8]) -> u64 {
    let pointer = alloc_bytes(py, bytes);
    if pointer.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(pointer).bits()
}

pub(crate) fn molt_file_read_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle_obj = obj_from_bits(handle_bits);
        let Some(ptr) = handle_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_FILE_HANDLE {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
            }
            let handle_ptr = file_handle_ptr(ptr);
            if handle_ptr.is_null() {
                return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "file handle missing");
            }
            if (*handle_ptr).layer.is_some() {
                return layer::read(_py, ptr, size_bits).unwrap_or_else(|error| error);
            }
            if buffered::is_reader(_py, ptr) {
                return buffered_reader::read(_py, handle_bits, ptr, size_bits, false);
            }
            let Some(size) = size_argument(_py, ptr, crate::NameId::Read, size_bits) else {
                return MoltObject::none().bits();
            };
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Read);
            }
            if !handle.readable {
                return closed::refuse_direction(_py, ptr, closed::Direction::Read);
            }
            let served =
                |handle: &MoltFileHandle| size.is_some_and(|size| size <= unread_bytes(handle));
            let _operation = match buffered::Operation::enter_unless(_py, ptr, served) {
                Ok(operation) => operation,
                Err(error) => return error,
            };
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Read);
            };
            if let MoltFileBackend::Text(_) = backend {
                return match text_backend_read(_py, backend, size) {
                    Ok(text) => new_text(_py, text.as_bytes()),
                    Err(error) => error,
                };
            }
            if size == Some(0) {
                return new_bytes(_py, &[]);
            }
            match buffered_read_bytes(_py, handle, backend, size) {
                Ok(Some(bytes)) => new_bytes(_py, &bytes),
                Ok(None) => MoltObject::none().bits(),
                Err(error) => error,
            }
        }
    })
}

pub(crate) fn molt_file_read1_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle_obj = obj_from_bits(handle_bits);
        let Some(ptr) = handle_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_FILE_HANDLE {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
            }
            let handle_ptr = file_handle_ptr(ptr);
            if handle_ptr.is_null() {
                return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "file handle missing");
            }
            if buffered::is_reader(_py, ptr) {
                return buffered_reader::read(_py, handle_bits, ptr, size_bits, true);
            }
            let Some(size) = size_argument(_py, ptr, crate::NameId::Read1, size_bits) else {
                return MoltObject::none().bits();
            };
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Read1);
            }
            if !handle.readable {
                return closed::refuse_direction(_py, ptr, closed::Direction::Read);
            }
            let served = |handle: &MoltFileHandle| size == Some(0) || unread_bytes(handle) != 0;
            let _operation = match buffered::Operation::enter_unless(_py, ptr, served) {
                Ok(operation) => operation,
                Err(error) => return error,
            };
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Read1);
            };
            if size == Some(0) {
                return new_bytes(_py, &[]);
            }
            match file_read1_bytes(_py, handle, backend, size) {
                Ok(Some(bytes)) => new_bytes(_py, &bytes),
                Ok(None) => MoltObject::none().bits(),
                Err(error) => error,
            }
        }
    })
}

pub(crate) fn molt_file_readall_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle_obj = obj_from_bits(handle_bits);
        let Some(ptr) = handle_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_FILE_HANDLE {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
            }
            let handle_ptr = file_handle_ptr(ptr);
            if handle_ptr.is_null() {
                return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "file handle missing");
            }
            if buffered::is_reader(_py, ptr) {
                return buffered_reader::read(
                    _py,
                    handle_bits,
                    ptr,
                    MoltObject::from_int(-1).bits(),
                    false,
                );
            }
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Readall);
            }
            if !handle.readable {
                if crate::object::ops_sys::runtime_target_at_least(_py, 3, 15) {
                    return closed::refuse_direction(_py, ptr, closed::Direction::Read);
                }
                // Through 3.14 `readall` lets the system refuse.
                return PathIoError::canonical(libc::EBADF, "Bad file descriptor")
                    .raise_errno(_py, None);
            }
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Readall);
            };
            match buffered_read_bytes(_py, handle, backend, None) {
                Ok(Some(bytes)) => new_bytes(_py, &bytes),
                Ok(None) => MoltObject::none().bits(),
                Err(error) => error,
            }
        }
    })
}

/// One line of a binary stream: its `\n`, `limit` bytes or the end stops it.
unsafe fn read_line(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
    limit: Option<usize>,
) -> Result<Vec<u8>, u64> {
    if !handle.write_buf.is_empty() {
        unsafe { flush_write_buffer(py, handle, backend) }?;
    }
    let mut line = Vec::new();
    let mut rewound = false;
    loop {
        let room = limit.map_or(usize::MAX, |limit| limit - line.len());
        if room == 0 {
            return Ok(line);
        }
        if unread_bytes(handle) == 0 {
            if !rewound {
                unsafe { rewind_read_buffer(py, handle, backend) }?;
                rewound = true;
            }
            if unsafe { super::buffer::fill_read_buffer(py, handle, backend) }? == 0 {
                return Ok(line);
            }
        }
        let unread = &handle.read_buf[handle.read_pos..];
        let unread = &unread[..unread.len().min(room)];
        let end = memchr::memchr(b'\n', unread).map(|at| at + 1);
        line.extend_from_slice(&unread[..end.unwrap_or(unread.len())]);
        handle.read_pos += end.unwrap_or(unread.len());
        if handle.read_pos == handle.read_buf.len() {
            clear_read_buffer(handle);
        }
        if end.is_some() {
            return Ok(line);
        }
    }
}

/// Whether the unread data of a stream answers one `readline` by itself.
fn line_in_buffer(handle: &MoltFileHandle, limit: Option<usize>) -> bool {
    let unread = &handle.read_buf[handle.read_buf.len() - unread_bytes(handle)..];
    let limited = limit.is_some_and(|limit| limit <= unread.len());
    limited || unread.contains(&b'\n')
}

pub(crate) fn molt_file_readline_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle_obj = obj_from_bits(handle_bits);
        let Some(ptr) = handle_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_FILE_HANDLE {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
            }
            let handle_ptr = file_handle_ptr(ptr);
            if handle_ptr.is_null() {
                return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "file handle missing");
            }
            if (*handle_ptr).layer.is_some() {
                return layer::readline(_py, ptr, size_bits).unwrap_or_else(|error| error);
            }
            if buffered::is_reader(_py, ptr) {
                return buffered_reader::readline(_py, handle_bits, ptr, size_bits);
            }
            let Some(size) = size_argument(_py, ptr, crate::NameId::Readline, size_bits) else {
                return MoltObject::none().bits();
            };
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Readline);
            }
            if !handle.readable {
                return closed::refuse_direction(_py, ptr, closed::Direction::Read);
            }
            let served = |handle: &MoltFileHandle| line_in_buffer(handle, size);
            let _operation = match buffered::Operation::enter_unless(_py, ptr, served) {
                Ok(operation) => operation,
                Err(error) => return error,
            };
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Readline);
            };
            if let MoltFileBackend::Text(_) = backend {
                return match text_backend_readline(_py, backend, size) {
                    Ok(text) => new_text(_py, text.as_bytes()),
                    Err(error) => error,
                };
            }
            match read_line(_py, handle, backend, size) {
                Ok(line) => new_bytes(_py, &line),
                Err(error) => error,
            }
        }
    })
}

pub(crate) fn molt_file_readlines_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    hint_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle_obj = obj_from_bits(handle_bits);
        let Some(ptr) = handle_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_FILE_HANDLE {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
            }
            let handle_ptr = file_handle_ptr(ptr);
            if handle_ptr.is_null() {
                return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "file handle missing");
            }
            if buffered::is_reader(_py, ptr) || buffered::applies(ptr) {
                return io_base_readlines(_py.attached_context(), handle_bits, hint_bits);
            }
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Readlines);
            }
            if !handle.readable {
                return closed::refuse_direction(_py, ptr, closed::Direction::Read);
            }
            let hint_obj = obj_from_bits(hint_bits);
            // Only `BytesIO` gives a value of the caller here, and it asks no
            // `__index__`. Every other stream converted its hint before.
            let hint = if hint_obj.is_none() {
                None
            } else if crate::builtins::numbers::index_integral_payload_bits(hint_bits).is_none() {
                let found = object_type_name(_py, TypeNameForm::TpName, hint_bits);
                let message = format!("integer argument expected, got '{found}'");
                return raise_exception::<_>(_py, BuiltinExc::TypeError, &message);
            } else {
                let hint = crate::builtins::numbers::index_ssize_from_obj(_py, hint_bits);
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
                usize::try_from(hint).ok().filter(|&hint| hint > 0)
            };
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Readlines);
            };
            let text = matches!(backend, MoltFileBackend::Text(_));
            let mut lines: Vec<u64> = Vec::new();
            let mut total = 0usize;
            loop {
                let line = if text {
                    text_backend_readline(_py, backend, None)
                        .map(|line| (line.chars().count(), new_text(_py, line.as_bytes())))
                } else {
                    read_line(_py, handle, backend, None)
                        .map(|line| (line.len(), new_bytes(_py, &line)))
                };
                let (count, line) = match line {
                    Ok(line) => line,
                    Err(error) => {
                        lines.iter().for_each(|&line| dec_ref_bits(_py, line));
                        return error;
                    }
                };
                if count == 0 {
                    dec_ref_bits(_py, line);
                    break;
                }
                total = total.saturating_add(count);
                lines.push(line);
                if hint.is_some_and(|hint| total >= hint) {
                    break;
                }
            }
            let list = alloc_list(_py, &lines);
            lines.iter().for_each(|&line| dec_ref_bits(_py, line));
            if list.is_null() {
                return MoltObject::none().bits();
            }
            MoltObject::from_ptr(list).bits()
        }
    })
}

/// Clinic's `w*` converter for `readinto`, whose refusal replaces any exporter
/// failure.
pub(super) fn writable_buffer_argument<'a, 'py>(
    py: &'a PyToken<'py>,
    bits: u64,
    name: &str,
    argument: &str,
) -> Result<crate::object::buffer_exports::ScopedWritableBuffer<'a, 'py>, u64> {
    use crate::object::buffer_exports::{BufferAccessError, ScopedWritableBuffer};
    match ScopedWritableBuffer::new(py, bits) {
        Ok(buffer) => Ok(buffer),
        Err(BufferAccessError::Preparation) => Err(MoltObject::none().bits()),
        Err(_) => {
            // The ABI clear owns both raised channels.
            crate::object::foreign::retire_native_reference(|| {
                unsafe { molt_cpython_abi::api::errors::PyErr_Clear() };
            });
            let found = object_type_name(py, TypeNameForm::BadArgument, bits);
            let message =
                format!("{name}() {argument} must be read-write bytes-like object, not {found}");
            Err(raise_exception::<u64>(py, BuiltinExc::TypeError, &message))
        }
    }
}

fn file_readinto_impl(_py: &PyToken<'_>, handle_bits: u64, buffer_bits: u64, name: &str) -> u64 {
    let handle_obj = obj_from_bits(handle_bits);
    let Some(ptr) = handle_obj.as_ptr() else {
        return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
    };
    unsafe {
        if object_type_id(ptr) != TYPE_ID_FILE_HANDLE {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
        }
        let handle_ptr = file_handle_ptr(ptr);
        if handle_ptr.is_null() {
            return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "file handle missing");
        }
        inc_ref_bits(_py, handle_bits);
        let _owner = PtrDropGuard::new(_py, ptr);
        let argument = if (*handle_ptr).buffer_size == 0 && (*handle_ptr).mem_bits == 0 {
            "argument 1"
        } else {
            "argument"
        };
        let buffer = match writable_buffer_argument(_py, buffer_bits, name, argument) {
            Ok(buffer) => buffer,
            Err(error) => return error,
        };
        // Clinic acquires the writable argument before the binary operation's
        // closed/readable checks. Exporter callbacks run with no handle borrow
        // or backend lock, and the real native instance remains owned.
        if buffered::is_reader(_py, ptr) {
            return buffered_reader::readinto(_py, handle_bits, ptr, &buffer, name == "readinto1");
        }
        let handle = &mut *handle_ptr;
        if let Err(bits) = file_handle_require_attached(_py, handle) {
            return bits;
        }
        if file_handle_is_closed(handle) {
            return closed::refuse(_py, ptr, crate::NameId::Readinto);
        }
        if !handle.readable {
            return closed::refuse_direction(_py, ptr, closed::Direction::Read);
        }
        let served = |handle: &MoltFileHandle| {
            unread_bytes(handle) != 0 && buffer.len() <= unread_bytes(handle)
        };
        let _operation = match buffered::Operation::enter_unless(_py, ptr, served) {
            Ok(operation) => operation,
            Err(error) => return error,
        };
        if buffer.len() == 0 {
            return MoltObject::from_int(0).bits();
        }
        let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
            Ok(state) => state,
            Err(error) => return error,
        });
        let mut guard = backend_state.backend.lock().unwrap();
        let Some(backend) = guard.as_mut() else {
            drop(guard);
            return closed::refuse(_py, ptr, crate::NameId::Readinto);
        };
        let n = match buffered_read_into(_py, handle, backend, &buffer, name == "readinto1") {
            Ok(n) => n,
            Err(bits) => return bits,
        };
        drop(guard);
        int_bits_from_i64(_py, n as i64)
    }
}

pub(crate) fn molt_file_readinto_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    buffer_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        file_readinto_impl(_py, handle_bits, buffer_bits, "readinto")
    })
}

pub(crate) fn molt_file_readinto1_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    buffer_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        file_readinto_impl(_py, handle_bits, buffer_bits, "readinto1")
    })
}

pub(crate) fn molt_file_peek_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle_obj = obj_from_bits(handle_bits);
        let Some(ptr) = handle_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_FILE_HANDLE {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
            }
            let handle_ptr = file_handle_ptr(ptr);
            if handle_ptr.is_null() {
                return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "file handle missing");
            }
            if buffered::is_reader(_py, ptr) {
                return buffered_reader::peek(_py, handle_bits, ptr, size_bits);
            }
            let Some(_) = size_argument(_py, ptr, crate::NameId::Peek, size_bits) else {
                return MoltObject::none().bits();
            };
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Peek);
            }
            if !handle.readable {
                return closed::refuse_direction(_py, ptr, closed::Direction::Read);
            }
            if handle.buffer_size <= 0 {
                return raise_exception::<_>(_py, BuiltinExc::UnsupportedOperation, "peek");
            }
            let _operation = match buffered::Operation::enter_unless(_py, ptr, |_| false) {
                Ok(operation) => operation,
                Err(error) => return error,
            };
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Peek);
            };
            // CPython's `peek` of this class first flushes and rewinds, so it
            // reads the raw stream again, and it answers with the whole buffer.
            let filled = flush_write_buffer(_py, handle, backend)
                .and_then(|()| rewind_read_buffer(_py, handle, backend))
                .and_then(|()| super::buffer::fill_read_buffer(_py, handle, backend));
            if let Err(error) = filled {
                return error;
            }
            let out = handle.read_buf.clone();
            let out_ptr = alloc_bytes(_py, &out);
            if out_ptr.is_null() {
                MoltObject::none().bits()
            } else {
                MoltObject::from_ptr(out_ptr).bits()
            }
        }
    })
}

pub(crate) fn molt_file_getvalue_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle_obj = obj_from_bits(handle_bits);
        let Some(ptr) = handle_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_FILE_HANDLE {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
            }
            let handle_ptr = file_handle_ptr(ptr);
            if handle_ptr.is_null() {
                return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "file handle missing");
            }
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Getvalue);
            }
            let builtins = builtin_classes(_py);
            let class_bits = object_class_bits(ptr);
            let text =
                crate::object::class_layout::is_real_subtype(_py, class_bits, builtins.string_io);
            if !text
                && !crate::object::class_layout::is_real_subtype(_py, class_bits, builtins.bytes_io)
            {
                return raise_exception::<_>(_py, BuiltinExc::UnsupportedOperation, "getvalue");
            }
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Getvalue);
            };
            if !handle.write_buf.is_empty()
                && let Err(bits) = flush_write_buffer(_py, handle, backend)
            {
                return bits;
            }
            if text {
                let text = match text_backend_getvalue(_py, backend) {
                    Ok(text) => text,
                    Err(bits) => return bits,
                };
                let ptr = alloc_string(_py, text.as_bytes());
                if ptr.is_null() {
                    MoltObject::none().bits()
                } else {
                    MoltObject::from_ptr(ptr).bits()
                }
            } else {
                let data = match memory_backend_bytes(_py, handle) {
                    Ok(data) => data,
                    Err(bits) => return bits,
                };
                let data = match &*backend {
                    MoltFileBackend::Memory(memory) => memory.content(data),
                    MoltFileBackend::File(_) | MoltFileBackend::Text(_) => data,
                };
                let ptr = alloc_bytes(_py, data);
                if ptr.is_null() {
                    MoltObject::none().bits()
                } else {
                    MoltObject::from_ptr(ptr).bits()
                }
            }
        }
    })
}

pub(crate) fn molt_file_getbuffer_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle_obj = obj_from_bits(handle_bits);
        let Some(ptr) = handle_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_FILE_HANDLE {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
            }
            let handle_ptr = file_handle_ptr(ptr);
            if handle_ptr.is_null() {
                return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "file handle missing");
            }
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Getbuffer);
            }
            let builtins = builtin_classes(_py);
            if !crate::object::class_layout::is_real_subtype(
                _py,
                object_class_bits(ptr),
                builtins.bytes_io,
            ) {
                return raise_exception::<_>(_py, BuiltinExc::UnsupportedOperation, "getbuffer");
            }
            let mem_bits = handle.mem_bits;
            if mem_bits == 0 {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "memory backend missing",
                );
            }
            let emptied = match file_handle_physical_state(_py, handle) {
                Ok(state) => matches!(
                    state.backend.lock().unwrap().as_ref(),
                    Some(MoltFileBackend::Memory(memory)) if memory.emptied
                ),
                Err(error) => return error,
            };
            let view = molt_memoryview_new_attached_body(_py, mem_bits);
            if !emptied || obj_from_bits(view).is_none() {
                return view;
            }
            // The stream is empty, and its new view exports the storage too.
            let view = buffered::owned(_py, view);
            let none = MoltObject::none().bits();
            crate::object::memoryview::memoryview_slice(
                _py,
                obj_from_bits(view.bits()).as_ptr().expect("a memoryview"),
                none,
                MoltObject::from_int(0).bits(),
                none,
            )
        }
    })
}

include!("../../attached_exports_generated/builtins/io/read.rs");
