use super::*;
use crate::BuiltinExc;
use crate::object::StreamLifecycle;
use num_traits::ToPrimitive;

pub(crate) extern "C" fn io_base_check_closed(__context: u64, object: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(name) = crate::NameId::Closed.owned_bits(py) else {
            return MoltObject::none().bits();
        };
        let _name = PtrDropGuard::new(py, obj_from_bits(name).as_ptr().unwrap());
        let value = match crate::builtins::platform::getattr_optional_bits(py, object, name) {
            Ok(value) => value,
            Err(error) => return error,
        };
        if let Some(value) = value {
            let is_closed = is_truthy(py, obj_from_bits(value));
            dec_ref_bits(py, value);
            if exception_pending(py) {
                return MoltObject::none().bits();
            }
            if is_closed {
                return closed::refuse_base(py);
            }
        }
        MoltObject::none().bits()
    })
}

pub(crate) extern "C" fn io_base_exit(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = crate::builtins::native_arguments::NativeArguments::read(
            py,
            crate::NameId::DunderExit.as_str(),
            args,
            kwargs,
        ) else {
            return MoltObject::none().bits();
        };
        if !call.keyword_view().is_empty() {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "__exit__() takes no keyword arguments",
            );
        }
        let Some(&object) = call.positional.first() else {
            return raise_exception::<_>(py, BuiltinExc::TypeError, "__exit__() needs an argument");
        };
        molt_file_exit_attached_body(py, object, MoltObject::none().bits())
    })
}

pub(crate) extern "C" fn io_base_finalize(__context: u64, object: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        // The generic finalizer owns once-only execution and resurrection.
        // This also preserves incoming errors on an explicit __del__ call.
        crate::builtins::exceptions::run_unraisable(py, object, None, || {
            let _exception_scope = crate::builtins::exceptions::ExceptionStackScope::push(py);
            let Some(name) = crate::NameId::Closed.owned_bits(py) else {
                clear_exception(py);
                return;
            };
            let _name = PtrDropGuard::new(py, obj_from_bits(name).as_ptr().unwrap());
            let value = crate::builtins::platform::getattr_optional_bits(py, object, name);
            let closed = match value {
                Ok(Some(value)) => {
                    let closed = is_truthy(py, obj_from_bits(value));
                    dec_ref_bits(py, value);
                    closed
                }
                Ok(None) | Err(_) => {
                    clear_exception(py);
                    return;
                }
            };
            if exception_pending(py) {
                clear_exception(py);
                return;
            }
            if closed {
                return;
            }
            if let Some(name) = crate::NameId::PrivateFinalizing.owned_bits(py) {
                let _name = PtrDropGuard::new(py, obj_from_bits(name).as_ptr().unwrap());
                molt_setattr_builtin_attached_body(
                    py,
                    object,
                    name,
                    MoltObject::from_bool(true).bits(),
                );
            }
            clear_exception(py);
            let result = io_call_noargs(py, object, crate::NameId::Close);
            dec_ref_bits(py, result);
            if exception_pending(py)
                && crate::object::ops_sys::env_flag_bool("PYTHONDEVMODE").unwrap_or(0) == 0
            {
                clear_exception(py);
            }
        });
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_file_detach_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let handle_obj = obj_from_bits(handle_bits);
        let Some(ptr) = handle_obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_FILE_HANDLE {
                let classes = builtin_classes(_py);
                let class = type_of_bits(_py, handle_bits);
                if issubclass_bits(class, classes.buffered_io_base)
                    || issubclass_bits(class, classes.text_io_base)
                {
                    return raise_exception::<_>(_py, BuiltinExc::UnsupportedOperation, "detach");
                }
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "expected file handle");
            }
            let handle_ptr = file_handle_ptr(ptr);
            if handle_ptr.is_null() {
                return raise_exception::<_>(_py, BuiltinExc::RuntimeError, "file handle missing");
            }
            if matches!(
                StreamClass::of_stream(_py, ptr),
                Some(StreamClass::BytesIO | StreamClass::StringIO)
            ) {
                return raise_exception::<_>(_py, BuiltinExc::UnsupportedOperation, "detach");
            }
            if let Err(error) = buffered::prepare(_py, ptr, &[crate::NameId::Write], true) {
                return error;
            }
            if buffered::is_reader(_py, ptr) || buffered::applies(ptr) {
                return buffered::detach(_py, handle_bits, ptr);
            }
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Flush);
            }
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Flush);
            };
            if !handle.write_buf.is_empty()
                && let Err(bits) = flush_write_buffer(_py, handle, backend)
            {
                return bits;
            }
            if handle.text {
                let buffer_bits = handle.buffer_bits;
                if buffer_bits == 0 {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::ValueError,
                        "underlying buffer has been detached",
                    );
                }
                let buffer_obj = obj_from_bits(buffer_bits);
                if let Some(buffer_ptr) = buffer_obj.as_ptr()
                    && object_type_id(buffer_ptr) == TYPE_ID_FILE_HANDLE
                {
                    let buffer_handle_ptr = file_handle_ptr(buffer_ptr);
                    if !buffer_handle_ptr.is_null() {
                        let buffer_handle = &mut *buffer_handle_ptr;
                        let mut prefix = Vec::new();
                        if let Some(pending) = handle.pending_byte.take() {
                            prefix.push(pending);
                        }
                        if !handle.text_pending_bytes.is_empty() {
                            prefix.extend_from_slice(&handle.text_pending_bytes);
                            handle.text_pending_bytes.clear();
                        }
                        handle.text_pending_text.clear();
                        buffer_handle.pending_byte = None;
                        buffer_handle.read_buf = std::mem::take(&mut handle.read_buf);
                        buffer_handle.read_pos = handle.read_pos;
                        handle.read_pos = 0;
                        prepend_read_buffer(buffer_handle, &prefix);
                    }
                }
                drop(guard);
                return lifecycle::enter(handle, StreamLifecycle::Detached).into_stream(_py);
            }
            // Buffered read-ahead belongs to this wrapper. CPython detach drops
            // those unread bytes rather than rewinding/copying them into raw.
            drop(guard);
            let _ = handle;
            let Some(raw) = file_handle_raw_bits(_py, ptr) else {
                return MoltObject::none().bits();
            };
            // The stream now holds this raw object itself.
            dec_ref_bits(_py, raw);
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            lifecycle::enter(&mut *handle_ptr, StreamLifecycle::Detached).into_stream(_py)
        }
    })
}

pub(crate) fn molt_file_reconfigure_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
    newline_bits: u64,
    line_buffering_bits: u64,
    write_through_bits: u64,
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
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Reconfigure);
            }
            if !handle.text {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::UnsupportedOperation,
                    "not a text file",
                );
            }
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Reconfigure);
            };
            if !handle.write_buf.is_empty()
                && let Err(bits) = flush_write_buffer(_py, handle, backend)
            {
                return bits;
            }
            if let Err(bits) = backend_flush(_py, backend) {
                return bits;
            }
            drop(guard);

            let missing = missing_bits(_py);
            let mut new_encoding = handle.encoding.clone();
            let mut new_encoding_original = handle.encoding_original.clone();
            if encoding_bits != missing
                && let Some(encoding) =
                    optional_text_argument(_py, encoding_bits, "reconfigure", "encoding")
            {
                let (label, display) = match selected_text_encoding(_py, Some(&encoding)) {
                    Ok(val) => val,
                    Err(msg) => return raise_exception::<_>(_py, BuiltinExc::LookupError, &msg),
                };
                new_encoding = Some(label);
                new_encoding_original = Some(display);
            }
            let mut new_errors = handle.errors.clone();
            if errors_bits != missing
                && let Some(errors) =
                    optional_text_argument(_py, errors_bits, "reconfigure", "errors")
            {
                new_errors = Some(errors);
            }
            let mut new_newline = handle.newline.clone();
            if newline_bits != missing {
                new_newline = newline_argument(_py, newline_bits, "reconfigure");
            }
            let mut new_line_buffering = handle.line_buffering;
            if line_buffering_bits != missing {
                let obj = obj_from_bits(line_buffering_bits);
                if !obj.is_none() {
                    let val = match to_i64(obj) {
                        Some(val) => val != 0,
                        None => {
                            let type_name =
                                class_name_for_error(type_of_bits(_py, line_buffering_bits));
                            let msg =
                                format!("'{type_name}' object cannot be interpreted as an integer");
                            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                        }
                    };
                    new_line_buffering = val;
                }
            }
            let mut new_write_through = handle.write_through;
            if write_through_bits != missing {
                let obj = obj_from_bits(write_through_bits);
                if !obj.is_none() {
                    let val = match to_i64(obj) {
                        Some(val) => val != 0,
                        None => {
                            let type_name =
                                class_name_for_error(type_of_bits(_py, write_through_bits));
                            let msg =
                                format!("'{type_name}' object cannot be interpreted as an integer");
                            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                        }
                    };
                    new_write_through = val;
                }
            }

            handle.encoding = new_encoding;
            handle.errors = new_errors;
            if encoding_bits != missing {
                handle.encoding_original = new_encoding_original;
                handle.text_bom_seen = false;
                handle.text_bom_written = super::handle::initial_text_bom_written(
                    match file_handle_physical_state(_py, handle) {
                        Ok(state) => state,
                        Err(error) => return error,
                    },
                    handle.buffer_bits,
                    handle.writable,
                    handle.encoding.as_deref(),
                );
            }
            if encoding_bits != missing || errors_bits != missing {
                handle.text_pending_bytes.clear();
                handle.pending_byte = None;
                handle.text_pending_text.clear();
            }
            if newline_bits != missing {
                handle.pending_byte = None;
                handle.text_pending_bytes.clear();
                handle.text_pending_text.clear();
                handle.newlines = 0;
            }
            handle.newline = new_newline;
            handle.line_buffering = new_line_buffering;
            handle.write_through = new_write_through;
            MoltObject::none().bits()
        }
    })
}

// FileIO append and text positioning use the platform's actual offset error
// domain. A pipe is unsupported text positioning; EBADF/EIO remain OSError.
fn require_seekable(
    py: &PyToken<'_>,
    state: &MoltFileState,
    backend: &mut MoltFileBackend,
    message: &str,
) -> Result<(), u64> {
    if let MoltFileBackend::File(file) = backend {
        return match super::buffer::file_seekable(state, file) {
            Ok(true) => Ok(()),
            Ok(false) => Err(raise_exception(
                py,
                BuiltinExc::UnsupportedOperation,
                message,
            )),
            Err(error) => Err(super::buffer::seek_error(error).raise_errno(py, None)),
        };
    }
    Ok(())
}

/// A `FileIO` whose first position request fails is not seekable, whatever the
/// error was. A buffered stream leaves that answer to its raw stream.
fn refuse_position(py: &PyToken<'_>, pointer: *mut u8, state: &MoltFileState) -> bool {
    if unsafe { StreamClass::of_stream(py, pointer) } == Some(StreamClass::FileIO) {
        let _ = state.seekable.set(false);
    }
    false
}

/// A stream that is attached and open, or CPython's error for `operation`.
unsafe fn require_usable(
    py: &PyToken<'_>,
    pointer: *mut u8,
    operation: crate::NameId,
) -> Result<(), u64> {
    let handle = unsafe { &*file_handle_ptr(pointer) };
    file_handle_require_attached(py, handle)?;
    if file_handle_is_closed(handle) {
        return Err(unsafe { closed::refuse(py, pointer, operation) });
    }
    Ok(())
}

/// Run `step` with the storage of an open stream locked. It runs no Python.
unsafe fn with_backend<T>(
    py: &PyToken<'_>,
    pointer: *mut u8,
    operation: crate::NameId,
    step: impl FnOnce(&mut MoltFileHandle, &MoltFileState, &mut MoltFileBackend) -> Result<T, u64>,
) -> Result<T, u64> {
    unsafe { require_usable(py, pointer, operation) }?;
    let handle = unsafe { &mut *file_handle_ptr(pointer) };
    let state = Arc::clone(file_handle_physical_state(py, handle)?);
    let mut guard = state.backend.lock().unwrap();
    match guard.as_mut() {
        Some(backend) => step(handle, &state, backend),
        None => {
            drop(guard);
            Err(unsafe { closed::refuse(py, pointer, operation) })
        }
    }
}

/// `PyLong_AsLong`, which `FileIO` uses for a position and a size.
fn file_offset(py: &PyToken<'_>, value: u64) -> Result<i64, u64> {
    if let Some(value) = crate::builtins::numbers::index_i64_integral_bits(value) {
        return Ok(value);
    }
    let not_an_integer = crate::builtins::numbers::not_an_integer(py, value);
    let value = index_bigint_from_obj(py, value, not_an_integer)
        .ok_or_else(|| MoltObject::none().bits())?;
    value.to_i64().ok_or_else(|| {
        let message = "Python int too large to convert to C long";
        raise_exception(py, BuiltinExc::OverflowError, message)
    })
}

/// The position or the size that a `FileIO` gives to the system. It looks at
/// its descriptor before the conversion, and not after it: the system refuses
/// the call when the conversion closed the stream.
unsafe fn descriptor_offset(py: &PyToken<'_>, pointer: *mut u8, value: u64) -> Result<i64, u64> {
    let offset = file_offset(py, value)?;
    if unsafe { (*file_handle_ptr(pointer)).lifecycle } == StreamLifecycle::Open {
        return Ok(offset);
    }
    Err(PathIoError::canonical(libc::EBADF, "Bad file descriptor").raise_errno(py, None))
}

/// The raw stream of a buffered one that has it as an object. A stream that
/// `open` made reads and writes the file itself until a program asks for `raw`.
fn raw_object<'a>(
    py: &'a PyToken<'_>,
    handle: &MoltFileHandle,
) -> Option<molt_runtime_core::OwnedRuntimeValue<'a>> {
    let raw = handle.buffer_bits;
    (raw != 0 && !obj_from_bits(raw).is_none())
        .then(|| molt_runtime_core::OwnedRuntimeValue::retain(py.core_token(), raw))
}

/// `BytesIO.seek` and `StringIO.seek`. Both arguments convert before the stream
/// is read. The two classes write their errors differently.
unsafe fn memory_seek(
    py: &PyToken<'_>,
    pointer: *mut u8,
    class: StreamClass,
    [offset, whence]: [u64; 2],
) -> Result<u64, u64> {
    let offset = crate::builtins::numbers::index_ssize_from_obj(py, offset);
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    let whence = crate::builtins::numbers::index_c_int_from_obj(py, whence)
        .ok_or_else(|| MoltObject::none().bits())?;
    let text = class == StreamClass::StringIO;
    let step = |handle: &mut MoltFileHandle, _: &MoltFileState, backend: &mut MoltFileBackend| {
        let value_error = |message: String| {
            Err::<u64, u64>(raise_exception(py, BuiltinExc::ValueError, &message))
        };
        let (position, end) = match &*backend {
            MoltFileBackend::Text(text) => (text.pos, text.data.len()),
            MoltFileBackend::Memory(memory) => {
                let stored = unsafe { super::buffer::memory_backend_bytes(py, handle) }?;
                let end = memory.content(stored).len();
                (memory.pos.saturating_sub(unread_bytes(handle)), end)
            }
            MoltFileBackend::File(_) => unreachable!("a memory stream has no descriptor"),
        };
        let target = match whence {
            0 if offset < 0 && text => {
                return value_error(format!("Negative seek position {offset}"));
            }
            0 if offset < 0 => return value_error(format!("negative seek value {offset}")),
            0 => i128::from(offset),
            1 | 2 if text && offset != 0 => {
                let message = "Can't do nonzero cur-relative seeks";
                return Err(raise_exception(py, BuiltinExc::OSError, message));
            }
            1 => position as i128 + i128::from(offset),
            2 => end as i128 + i128::from(offset),
            _ => {
                let word = if text { "Invalid" } else { "invalid" };
                return value_error(format!("{word} whence ({whence}, should be 0, 1 or 2)"));
            }
        };
        let target = isize::try_from(target.max(0)).map_err(|_| {
            raise_exception::<u64>(py, BuiltinExc::OverflowError, "new position too large")
        })?;
        match backend {
            MoltFileBackend::Text(text) => text.pos = target as usize,
            MoltFileBackend::Memory(memory) => memory.pos = target as usize,
            MoltFileBackend::File(_) => {}
        }
        clear_read_buffer(handle);
        Ok(int_bits_from_i64(py, target as i64))
    };
    unsafe { with_backend(py, pointer, crate::NameId::Seek, step) }
}

/// `seek` of a `FileIO`, and of a buffered stream above the file that `open`
/// opened. The operating system judges the position.
unsafe fn binary_seek(
    py: &PyToken<'_>,
    pointer: *mut u8,
    buffered: bool,
    offset: u64,
    whence: libc::c_int,
) -> Result<u64, u64> {
    use crate::NameId::Seek;
    let offset = if buffered {
        file_handle_require_attached(py, unsafe { &*file_handle_ptr(pointer) })?;
        buffered::require_whence(py, whence)?;
        let message = "File or stream is not seekable.";
        let seekable = |_: &mut MoltFileHandle, state: &_, backend: &mut _| {
            require_seekable(py, state, backend, message)
        };
        unsafe { with_backend(py, pointer, Seek, seekable) }?;
        buffered::off_t(py, offset).ok_or_else(|| MoltObject::none().bits())?
    } else {
        unsafe { require_usable(py, pointer, Seek) }?;
        unsafe { descriptor_offset(py, pointer, offset) }?
    };
    // The conversion can close or detach the stream.
    let step =
        |handle: &mut MoltFileHandle, state: &MoltFileState, backend: &mut MoltFileBackend| {
            if !handle.write_buf.is_empty() {
                unsafe { flush_write_buffer(py, handle, backend) }?;
            }
            let offset = if whence == 1 {
                offset.saturating_sub(unread_bytes(handle) as i64)
            } else {
                offset
            };
            if let Some(raw) = raw_object(py, handle) {
                return Ok(Err((raw, offset)));
            }
            let position = unsafe { backend_seek(py, handle, backend, offset, whence) };
            let position = position.inspect_err(|_| {
                refuse_position(py, pointer, state);
            })?;
            clear_read_buffer(handle);
            Ok(Ok(position as i64))
        };
    let position = match unsafe { with_backend(py, pointer, Seek, step) }? {
        Ok(position) => position,
        Err((raw, offset)) => {
            let position = buffered::raw_seek(py, raw.bits(), offset, whence)?;
            clear_read_buffer(unsafe { &mut *file_handle_ptr(pointer) });
            position
        }
    };
    Ok(int_bits_from_i64(py, position))
}

/// Compare a cookie, which can be any object, with zero.
fn cookie_is(
    py: &PyToken<'_>,
    cookie: u64,
    compare: fn(&PyToken<'_>, u64, u64) -> u64,
) -> Result<bool, u64> {
    let answer = buffered::owned(py, compare(py, cookie, MoltObject::from_int(0).bits()));
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    let answer = is_truthy(py, obj_from_bits(answer.bits()));
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    Ok(answer)
}

/// `TextIOWrapper.seek`. A position is a cookie that `tell` made, and the
/// result of a seek from the start is the cookie itself.
unsafe fn text_seek(
    py: &PyToken<'_>,
    stream: u64,
    pointer: *mut u8,
    cookie: u64,
    whence: libc::c_int,
) -> Result<u64, u64> {
    use crate::NameId::Seek;
    let failed = || MoltObject::none().bits();
    let unsupported = |message: &str| {
        Err(raise_exception(
            py,
            BuiltinExc::UnsupportedOperation,
            message,
        ))
    };
    let value_error = |message: String| Err(raise_exception(py, BuiltinExc::ValueError, &message));
    let message = "underlying stream is not seekable";
    let seekable = |_: &mut MoltFileHandle, state: &_, backend: &mut _| {
        require_seekable(py, state, backend, message)
    };
    unsafe { with_backend(py, pointer, Seek, seekable) }?;
    match whence {
        0 if cookie_is(
            py,
            cookie,
            crate::object::ops_compare::molt_lt_attached_body,
        )? =>
        {
            let shown = crate::object::ops_format::format_obj_bytes(py, obj_from_bits(cookie));
            if exception_pending(py) {
                return Err(failed());
            }
            let shown = String::from_utf8_lossy(&shown);
            return value_error(format!("negative seek position {shown}"));
        }
        0 => {}
        1 | 2 => {
            if !cookie_is(
                py,
                cookie,
                crate::object::ops_compare::molt_eq_attached_body,
            )? {
                return unsupported(if whence == 1 {
                    "can't do nonzero cur-relative seeks"
                } else {
                    "can't do nonzero end-relative seeks"
                });
            }
        }
        _ => {
            return value_error(format!("invalid whence ({whence}, should be 0, 1 or 2)"));
        }
    }
    if whence == 1 {
        let cookie = buffered::owned(py, io_call_noargs(py, stream, crate::NameId::Tell));
        if exception_pending(py) {
            return Err(failed());
        }
        return unsafe { text_seek(py, stream, pointer, cookie.bits(), 0) };
    }
    // No borrow or lock may span the overridable flush call.
    let flushed = io_call_noargs(py, stream, crate::NameId::Flush);
    dec_ref_bits(py, flushed);
    if exception_pending(py) {
        return Err(failed());
    }
    if whence == 2 {
        let step = |handle: &mut MoltFileHandle, _: &_, backend: &mut MoltFileBackend| {
            if !handle.write_buf.is_empty() {
                unsafe { flush_write_buffer(py, handle, backend) }?;
            }
            let position = unsafe { backend_seek(py, handle, backend, 0, 2) }?;
            handle.pending_byte = None;
            handle.text_pending_bytes.clear();
            handle.text_pending_text.clear();
            clear_read_buffer(handle);
            reset_text_decoder(handle);
            handle.text_bom_written = position != 0;
            Ok(int_bits_from_i128(py, i128::from(position)))
        };
        return unsafe { with_backend(py, pointer, Seek, step) };
    }
    let number = match crate::builtins::numbers::index_bigint_integral_bits(cookie) {
        Some(number) => number,
        None => {
            let no_base = MoltObject::from_bool(false).bits();
            let number = buffered::owned(
                py,
                crate::molt_int_from_obj_attached_body(py, cookie, failed(), no_base),
            );
            if exception_pending(py) {
                return Err(failed());
            }
            crate::builtins::numbers::index_bigint_integral_bits(number.bits())
                .ok_or_else(failed)?
        }
    };
    let target = match text_cookie_decode_value(&number) {
        Ok(target) => target,
        Err(message) => return value_error(message),
    };
    let start = i64::try_from(target.pos).map_err(|_| {
        let message = "Python int too large to convert to C long";
        raise_exception::<u64>(py, BuiltinExc::OverflowError, message)
    })?;
    let step = |handle: &mut MoltFileHandle, _: &_, backend: &mut MoltFileBackend| {
        if !handle.write_buf.is_empty() {
            unsafe { flush_write_buffer(py, handle, backend) }?;
        }
        unsafe { backend_seek(py, handle, backend, start, 0) }?;
        text_cookie_restore_decoder(handle, &target);
        handle.pending_byte = target.pending_byte;
        handle.text_pending_bytes = target.pending_bytes;
        handle.text_pending_text = target.pending_text;
        clear_read_buffer(handle);
        clear_write_buffer(handle);
        Ok(())
    };
    unsafe { with_backend(py, pointer, Seek, step) }?;
    inc_ref_bits(py, cookie);
    Ok(cookie)
}

pub(crate) fn molt_file_seek_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    offset_bits: u64,
    whence_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        file_seek(_py, handle_bits, offset_bits, whence_bits)
    })
}

fn file_seek(_py: &PyToken<'_>, handle_bits: u64, offset_bits: u64, whence_bits: u64) -> u64 {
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
        let class = StreamClass::of_stream(_py, ptr);
        if let Some(memory @ (StreamClass::BytesIO | StreamClass::StringIO)) = class {
            return memory_seek(_py, ptr, memory, [offset_bits, whence_bits])
                .unwrap_or_else(|error| error);
        }
        // seek's Clinic whence conversion precedes readiness, including an
        // uninitialized writer whose __index__ callback initializes it.
        if buffered::is_reader(_py, ptr) {
            return buffered_reader::seek(_py, handle_bits, ptr, offset_bits, whence_bits);
        }
        if buffered::is_writer(_py, ptr)
            && matches!(
                (*handle_ptr).lifecycle,
                StreamLifecycle::Uninitialized | StreamLifecycle::Detached
            )
        {
            return buffered_writer::seek(_py, handle_bits, ptr, offset_bits, whence_bits);
        }
        if (crate::builtins::numbers::index_i64_integral_bits(offset_bits).is_none()
            || crate::builtins::numbers::index_i64_integral_bits(whence_bits).is_none())
            && let Err(error) = buffered::prepare_conversion(_py, ptr)
        {
            return error;
        }
        if let Err(error) = buffered::prepare(
            _py,
            ptr,
            &[
                crate::NameId::Seekable,
                crate::NameId::Write,
                crate::NameId::Seek,
            ],
            false,
        ) {
            return error;
        }
        if buffered::applies(ptr) {
            return buffered_writer::seek(_py, handle_bits, ptr, offset_bits, whence_bits);
        }
        // Index callbacks may close/detach the stream; no backing borrow or
        // mutex is retained across argument conversion.
        let Some(whence) = crate::builtins::numbers::index_c_int_from_obj(_py, whence_bits) else {
            return MoltObject::none().bits();
        };
        if class == Some(StreamClass::TextIOWrapper) {
            text_seek(_py, handle_bits, ptr, offset_bits, whence)
        } else {
            let buffered = class.is_some_and(StreamClass::is_buffered);
            binary_seek(_py, ptr, buffered, offset_bits, whence)
        }
        .unwrap_or_else(|error| error)
    }
}

pub(crate) fn molt_file_tell_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { file_tell(_py, handle_bits) })
}

fn file_tell(_py: &PyToken<'_>, handle_bits: u64) -> u64 {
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
        if let Err(error) = buffered::prepare(_py, ptr, &[crate::NameId::Tell], false) {
            return error;
        }
        if buffered::is_reader(_py, ptr) {
            return buffered_reader::tell(_py, handle_bits, ptr);
        }
        if buffered::applies(ptr) {
            return buffered_writer::tell(_py, handle_bits, ptr);
        }
        let flush_text = {
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Tell);
            }
            let state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Tell);
            };
            let flush_text = handle.text && !matches!(backend, MoltFileBackend::Text(_));
            if flush_text {
                // Refuse nonseekable text streams before flushing, as CPython
                // does. Binary buffered tell retains its nonflushing behavior.
                if let Err(bits) =
                    require_seekable(_py, &state, backend, "underlying stream is not seekable")
                {
                    return bits;
                }
                if let Err(bits) = flush_write_buffer(_py, handle, backend) {
                    return bits;
                }
            }
            flush_text
        };
        if flush_text {
            // No backing borrow or lock may span the overridable flush call.
            let result = io_call_noargs(_py, handle_bits, crate::NameId::Flush);
            dec_ref_bits(_py, result);
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
        }
        // A flush callback may close/detach the stream: revalidate its owner.
        let handle = &mut *handle_ptr;
        if let Err(bits) = file_handle_require_attached(_py, handle) {
            return bits;
        }
        if file_handle_is_closed(handle) {
            return closed::refuse(_py, ptr, crate::NameId::Tell);
        }
        let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
            Ok(state) => state,
            Err(error) => return error,
        });
        let mut guard = backend_state.backend.lock().unwrap();
        let Some(backend) = guard.as_mut() else {
            drop(guard);
            return closed::refuse(_py, ptr, crate::NameId::Tell);
        };
        if handle.text
            && let MoltFileBackend::Text(_) = backend
        {
            let pos = match text_backend_tell(_py, backend) {
                Ok(pos) => pos,
                Err(bits) => return bits,
            };
            return int_bits_from_i128(_py, i128::from(pos));
        }
        let pos = match backend_tell(_py, &backend_state, backend) {
            Ok(pos) => pos,
            Err(bits) => return bits,
        };
        let unread = unread_bytes(handle) as i128;
        let buffered_write = (handle.write_buf.len() - handle.write_start) as i128;
        let logical = i128::from(pos) - unread + buffered_write;
        if handle.text {
            if !(0..=i128::from(u64::MAX)).contains(&logical) {
                return raise_exception::<_>(_py, BuiltinExc::OSError, "tell failed");
            }
            match text_cookie_encode_bits(
                _py,
                logical as u64,
                handle.pending_byte,
                &handle.text_pending_bytes,
                &handle.text_pending_text,
                text_cookie_decoder(handle),
                handle.text_bom_seen,
            ) {
                Ok(bits) => bits,
                Err(msg) => raise_exception::<_>(_py, BuiltinExc::OSError, &msg),
            }
        } else {
            int_bits_from_i128(_py, logical)
        }
    }
}

pub(crate) fn molt_file_fileno_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { file_fileno(_py, handle_bits) })
}

pub(super) fn file_fileno(_py: &PyToken<'_>, handle_bits: u64) -> u64 {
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
        if let Some(answer) = lifecycle::text_delegate(_py, ptr, crate::NameId::Fileno) {
            return answer;
        }
        if let Err(error) = buffered::prepare(_py, ptr, &[crate::NameId::Fileno], false) {
            return error;
        }
        if buffered::is_writer(_py, ptr)
            || (buffered::is_reader(_py, ptr) && buffered::applies(ptr))
        {
            return buffered::query(_py, handle_bits, ptr, crate::NameId::Fileno);
        }
        let handle = &mut *handle_ptr;
        if let Err(bits) = file_handle_require_attached(_py, handle) {
            return bits;
        }
        if file_handle_is_closed(handle) {
            return closed::refuse(_py, ptr, crate::NameId::Fileno);
        }
        let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
            Ok(state) => state,
            Err(error) => return error,
        });
        let guard = backend_state.backend.lock().unwrap();
        let Some(backend) = guard.as_ref() else {
            drop(guard);
            return closed::refuse(_py, ptr, crate::NameId::Fileno);
        };
        match backend {
            #[cfg(unix)]
            MoltFileBackend::File(file) => {
                use std::os::fd::AsRawFd;
                MoltObject::from_int(file.as_raw_fd() as i64).bits()
            }
            #[cfg(windows)]
            MoltFileBackend::File(_) => {
                let fd_guard = backend_state.crt_fd.lock().unwrap();
                if let Some(fd) = *fd_guard {
                    MoltObject::from_int(fd).bits()
                } else {
                    raise_exception::<_>(_py, BuiltinExc::UnsupportedOperation, "fileno")
                }
            }
            #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
            MoltFileBackend::File(file) => {
                use std::os::wasi::io::AsRawFd;
                MoltObject::from_int(i64::from(file.as_raw_fd())).bits()
            }
            #[cfg(not(any(unix, windows, all(target_arch = "wasm32", target_os = "wasi"))))]
            MoltFileBackend::File(_) => raise_exception::<_>(
                _py,
                BuiltinExc::OSError,
                "fileno is unsupported on this platform",
            ),
            MoltFileBackend::Memory(_) | MoltFileBackend::Text(_) => {
                raise_exception::<_>(_py, BuiltinExc::UnsupportedOperation, "fileno")
            }
        }
    }
}

/// `BytesIO.truncate` and `StringIO.truncate`. The content only becomes
/// shorter, and the position stays. The size converts before the stream is read
/// until 3.14 in `BytesIO` and until 3.15 in `StringIO`.
unsafe fn memory_truncate(
    py: &PyToken<'_>,
    pointer: *mut u8,
    class: StreamClass,
    size: u64,
) -> Result<u64, u64> {
    use crate::NameId::Truncate;
    let text = class == StreamClass::StringIO;
    let state_first =
        crate::object::ops_sys::runtime_target_at_least(py, 3, if text { 15 } else { 14 });
    if state_first {
        let step = |handle: &mut MoltFileHandle, _: &_, _: &mut _| {
            if text {
                return Ok(());
            }
            let memory = unsafe { memory_backend_ptr(py, handle) }?;
            unsafe { crate::object::buffer_exports::bytearray_require_unexported(py, memory) }
        };
        unsafe { with_backend(py, pointer, Truncate, step) }?;
    }
    let given = if obj_from_bits(size).is_none() {
        None
    } else if state_first {
        Some(file_offset(py, size)?)
    } else {
        let size = crate::builtins::numbers::optional_index_ssize_from_obj(py, size, 0);
        Some(size.ok_or_else(|| MoltObject::none().bits())?)
    };
    // `StringIO` does not look again after the conversion, which can close it.
    if let Some(size) = given.filter(|&size| text && state_first && size >= 0)
        && file_handle_is_closed(unsafe { &*file_handle_ptr(pointer) })
    {
        return Ok(int_bits_from_i64(py, size));
    }
    let step = |handle: &mut MoltFileHandle, _: &_, backend: &mut MoltFileBackend| {
        let refuse = |size: i64| {
            let argument = match (text, state_first) {
                (true, true) => "negative pos",
                (true, false) => "Negative size",
                (false, _) => "negative size",
            };
            let message = format!("{argument} value {size}");
            Err::<u64, u64>(raise_exception(py, BuiltinExc::ValueError, &message))
        };
        match backend {
            MoltFileBackend::Text(text) => {
                let size = given.unwrap_or(text.pos as i64);
                let Ok(length) = usize::try_from(size) else {
                    return refuse(size);
                };
                text.data.truncate(length);
                Ok(int_bits_from_i64(py, size))
            }
            MoltFileBackend::Memory(position) => {
                let memory = unsafe { memory_backend_ptr(py, handle) }?;
                unsafe { crate::object::buffer_exports::bytearray_require_unexported(py, memory) }?;
                let size =
                    given.unwrap_or(position.pos.saturating_sub(unread_bytes(handle)) as i64);
                let Ok(length) = usize::try_from(size) else {
                    return refuse(size);
                };
                if position.emptied {
                    unsafe { super::buffer::drop_emptied(py, position, memory) }?;
                }
                if length < unsafe { super::buffer::memory_backend_bytes(py, handle) }?.len() {
                    unsafe {
                        crate::object::buffer_exports::bytearray_mutate(
                            py,
                            memory,
                            length,
                            |data| data.resize(length, 0),
                        )
                    }
                    .ok_or_else(|| MoltObject::none().bits())?;
                }
                Ok(int_bits_from_i64(py, size))
            }
            MoltFileBackend::File(_) => unreachable!("a memory stream has no descriptor"),
        }
    };
    unsafe { with_backend(py, pointer, Truncate, step) }
}

/// The bytes object of a `BytesIO`.
unsafe fn memory_backend_ptr(py: &PyToken<'_>, handle: &MoltFileHandle) -> Result<*mut u8, u64> {
    unsafe { super::buffer::memory_backend_ptr_from_bits(py, memory_backend_bits(handle)) }
}

/// `truncate` of a `FileIO`, and of a buffered stream above the file that
/// `open` opened.
unsafe fn binary_truncate(
    py: &PyToken<'_>,
    pointer: *mut u8,
    buffered: bool,
    size: u64,
) -> Result<u64, u64> {
    use crate::NameId::Truncate;
    unsafe { require_usable(py, pointer, Truncate) }?;
    if !unsafe { (*file_handle_ptr(pointer)).writable } {
        return Err(if buffered {
            raise_exception(py, BuiltinExc::UnsupportedOperation, "truncate")
        } else {
            unsafe { closed::refuse_direction(py, pointer, closed::Direction::Write) }
        });
    }
    let drain = |handle: &mut MoltFileHandle, _: &_, backend: &mut MoltFileBackend| {
        if !handle.write_buf.is_empty() {
            unsafe { flush_write_buffer(py, handle, backend) }?;
        }
        unsafe { super::buffer::rewind_read_buffer(py, handle, backend) }?;
        Ok(raw_object(py, handle))
    };
    if let Some(raw) = unsafe { with_backend(py, pointer, Truncate, drain) }? {
        return Ok(buffered::call(py, raw.bits(), Truncate, Some(size)));
    }
    let given = if obj_from_bits(size).is_none() {
        None
    } else {
        Some(unsafe { descriptor_offset(py, pointer, size) }?)
    };
    let step = |handle: &mut MoltFileHandle, state: &_, backend: &mut MoltFileBackend| {
        let size = match given {
            Some(size) => size,
            None => unsafe { backend_tell(py, state, backend) }? as i64,
        };
        let Ok(length) = u64::try_from(size) else {
            let error = PathIoError::canonical(libc::EINVAL, "Invalid argument");
            return Err(error.raise_errno(py, None));
        };
        unsafe { backend_truncate(py, handle, backend, length) }?;
        Ok(int_bits_from_i64(py, size))
    };
    unsafe { with_backend(py, pointer, Truncate, step) }
}

/// `TextIOWrapper.truncate` flushes itself and asks its buffer.
unsafe fn text_truncate(
    py: &PyToken<'_>,
    stream: u64,
    pointer: *mut u8,
    size: u64,
) -> Result<u64, u64> {
    let handle = || unsafe { &*file_handle_ptr(pointer) };
    file_handle_require_attached(py, handle())?;
    let flushed = io_call_noargs(py, stream, crate::NameId::Flush);
    dec_ref_bits(py, flushed);
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    file_handle_require_attached(py, handle())?;
    let buffer =
        molt_runtime_core::OwnedRuntimeValue::retain(py.core_token(), handle().buffer_bits);
    Ok(buffered::call(
        py,
        buffer.bits(),
        crate::NameId::Truncate,
        Some(size),
    ))
}

pub(crate) fn molt_file_truncate_attached_body(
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
            let class = StreamClass::of_stream(_py, ptr);
            if let Some(memory @ (StreamClass::BytesIO | StreamClass::StringIO)) = class {
                return memory_truncate(_py, ptr, memory, size_bits).unwrap_or_else(|error| error);
            }
            if class == Some(StreamClass::TextIOWrapper) {
                return text_truncate(_py, handle_bits, ptr, size_bits)
                    .unwrap_or_else(|error| error);
            }
            if buffered::is_reader(_py, ptr) {
                return match buffered::checked_raw(_py, ptr, crate::NameId::Truncate) {
                    Ok(_) => raise_exception(_py, BuiltinExc::UnsupportedOperation, "truncate"),
                    Err(error) => error,
                };
            }
            if !obj_from_bits(size_bits).is_none()
                && crate::builtins::numbers::index_i64_integral_bits(size_bits).is_none()
                && let Err(error) = buffered::prepare_conversion(_py, ptr)
            {
                return error;
            }
            if let Err(error) = buffered::prepare(
                _py,
                ptr,
                &[
                    crate::NameId::Write,
                    crate::NameId::Truncate,
                    crate::NameId::Tell,
                ],
                false,
            ) {
                return error;
            }
            if buffered::applies(ptr) {
                return buffered_writer::truncate(_py, handle_bits, ptr, size_bits);
            }
            let buffered = class.is_some_and(StreamClass::is_buffered);
            binary_truncate(_py, ptr, buffered, size_bits).unwrap_or_else(|error| error)
        }
    })
}

pub(crate) fn molt_file_readable_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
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
            if let Some(answer) = lifecycle::text_delegate(_py, ptr, crate::NameId::Readable) {
                return answer;
            }
            if buffered::is_reader(_py, ptr) {
                return buffered::query(_py, handle_bits, ptr, crate::NameId::Readable);
            }
            if buffered::is_writer(_py, ptr) {
                // BufferedWriter inherits IOBase.readable; it does not expose
                // _Buffered.readable's forwarding descriptor.
                return MoltObject::from_bool(false).bits();
            }
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Readable);
            }
            MoltObject::from_bool(handle.readable).bits()
        }
    })
}

pub(crate) fn molt_file_writable_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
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
            if let Some(answer) = lifecycle::text_delegate(_py, ptr, crate::NameId::Writable) {
                return answer;
            }
            if buffered::is_reader(_py, ptr) {
                return MoltObject::from_bool(false).bits();
            }
            if let Err(error) = buffered::prepare(_py, ptr, &[crate::NameId::Writable], false) {
                return error;
            }
            if buffered::is_writer(_py, ptr) {
                return buffered::query(_py, handle_bits, ptr, crate::NameId::Writable);
            }
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Writable);
            }
            MoltObject::from_bool(handle.writable).bits()
        }
    })
}

pub(crate) fn molt_file_seekable_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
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
            if let Some(answer) = lifecycle::text_delegate(_py, ptr, crate::NameId::Seekable) {
                return answer;
            }
            if let Err(error) = buffered::prepare(_py, ptr, &[crate::NameId::Seekable], false) {
                return error;
            }
            if buffered::is_writer(_py, ptr)
                || (buffered::is_reader(_py, ptr) && buffered::applies(ptr))
            {
                return buffered::query(_py, handle_bits, ptr, crate::NameId::Seekable);
            }
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Seekable);
            }
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Seekable);
            };
            let seekable = match backend {
                MoltFileBackend::File(file) => {
                    let answer = super::buffer::file_seekable(&backend_state, file);
                    answer.unwrap_or_else(|_| refuse_position(_py, ptr, &backend_state))
                }

                MoltFileBackend::Memory(_) | MoltFileBackend::Text(_) => true,
            };
            MoltObject::from_bool(seekable).bits()
        }
    })
}

pub(crate) fn molt_file_isatty_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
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
            if let Some(answer) = lifecycle::text_delegate(_py, ptr, crate::NameId::Isatty) {
                return answer;
            }
            if let Err(error) = buffered::prepare(_py, ptr, &[crate::NameId::Isatty], false) {
                return error;
            }
            if buffered::is_writer(_py, ptr)
                || (buffered::is_reader(_py, ptr) && buffered::applies(ptr))
            {
                return buffered::query(_py, handle_bits, ptr, crate::NameId::Isatty);
            }
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Isatty);
            }
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_ref() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Isatty);
            };
            match backend {
                MoltFileBackend::File(file) => {
                    #[cfg(unix)]
                    {
                        use std::os::fd::AsRawFd;
                        let isatty = libc::isatty(file.as_raw_fd()) == 1;
                        MoltObject::from_bool(isatty).bits()
                    }
                    #[cfg(windows)]
                    {
                        let fd_guard = backend_state.crt_fd.lock().unwrap();
                        if let Some(fd) = *fd_guard {
                            let isatty = libc::isatty(fd as libc::c_int) == 1;
                            return MoltObject::from_bool(isatty).bits();
                        }
                        use std::os::windows::io::AsRawHandle;
                        let handle = file.as_raw_handle();
                        let isatty = windows_handle_isatty(handle);
                        MoltObject::from_bool(isatty).bits()
                    }
                    #[cfg(not(any(unix, windows)))]
                    {
                        let _ = file;
                        MoltObject::from_bool(false).bits()
                    }
                }
                MoltFileBackend::Memory(_) | MoltFileBackend::Text(_) => {
                    MoltObject::from_bool(false).bits()
                }
            }
        }
    })
}

/// `BytesIO.__iter__` is the stream itself, also when it is closed.
pub(crate) fn molt_file_iter_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        inc_ref_bits(_py, handle_bits);
        handle_bits
    })
}

pub(crate) fn molt_file_next_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let reader = obj_from_bits(handle_bits)
            .as_ptr()
            .is_some_and(|pointer| unsafe {
                object_type_id(pointer) == TYPE_ID_FILE_HANDLE && buffered::is_reader(_py, pointer)
            });
        let virtual_reader = reader
            && unsafe {
                object_class_bits(obj_from_bits(handle_bits).as_ptr().unwrap())
                    != builtin_classes(_py).buffered_reader
            };
        let line_bits = if virtual_reader {
            io_call_noargs(_py, handle_bits, crate::NameId::Readline)
        } else {
            molt_file_readline_attached_body(_py, handle_bits, MoltObject::from_int(-1).bits())
        };
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let line_obj = obj_from_bits(line_bits);
        if reader
            && !line_obj
                .as_ptr()
                .is_some_and(|pointer| unsafe { object_type_id(pointer) == TYPE_ID_BYTES })
        {
            let message = format!(
                "readline() should have returned a bytes object, not '{}'",
                type_name(_py, line_obj)
            );
            dec_ref_bits(_py, line_bits);
            return raise_exception(_py, BuiltinExc::OSError, &message);
        }
        let empty = if let Some(ptr) = line_obj.as_ptr() {
            unsafe {
                match object_type_id(ptr) {
                    TYPE_ID_STRING => string_len(ptr) == 0,
                    TYPE_ID_BYTES | TYPE_ID_BYTEARRAY => bytes_len(ptr) == 0,
                    _ => false,
                }
            }
        } else {
            false
        };
        if empty {
            dec_ref_bits(_py, line_bits);
            return raise_exception::<_>(_py, BuiltinExc::StopIteration, "");
        }
        line_bits
    })
}

pub(crate) fn molt_file_enter_attached_body(_py: &crate::PyToken<'_>, object: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        io_base_check_closed(_py.attached_context(), object);
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        inc_ref_bits(py, object);
        object
    })
}

pub(crate) fn molt_file_exit_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    _exc_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        io_call_noargs(_py, handle_bits, crate::NameId::Close)
    })
}

pub(crate) fn molt_file_exit_method_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    _exc_type_bits: u64,
    exc_bits: u64,
    _tb_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        molt_file_exit_attached_body(_py, handle_bits, exc_bits)
    })
}

include!("../../attached_exports_generated/builtins/io/control.rs");
