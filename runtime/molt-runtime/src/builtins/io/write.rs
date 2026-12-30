use super::*;
use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::object::StreamLifecycle;

pub(crate) extern "C" fn io_base_flush(__context: u64, object: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        match io_base_is_closed(py, object) {
            Ok(false) => MoltObject::none().bits(),
            Ok(true) => closed::refuse_base(py),
            Err(error) => error,
        }
    })
}

pub(crate) extern "C" fn io_base_close(__context: u64, object: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        match io_base_is_closed(py, object) {
            Ok(true) => return MoltObject::none().bits(),
            Err(error) => return error,
            Ok(false) => {}
        }
        let _exception_scope = crate::builtins::exceptions::ExceptionStackScope::push(py);
        let result = io_call_noargs(py, object, crate::NameId::Flush);
        let error = crate::builtins::exceptions::take_raised(py);
        // Publish closed even after a failed flush. A user setter may itself
        // fail, in which case that error takes precedence and retains context.
        mark_base_closed(py, object);
        io_chain_close_error(py, error);
        dec_ref_bits(py, result);
        MoltObject::none().bits()
    })
}

/// The marker that the methods of `IOBase` read.
pub(super) fn mark_base_closed(py: &PyToken<'_>, object: u64) {
    if let Some(name) = crate::NameId::PrivateIOBaseClosed.owned_bits(py) {
        let _name = PtrDropGuard::new(py, obj_from_bits(name).as_ptr().unwrap());
        molt_setattr_builtin_attached_body(py, object, name, MoltObject::from_bool(true).bits());
    }
}

/// A text stream takes a `str`, and says so before it reads its own state.
#[cold]
fn refuse_text_argument(py: &PyToken<'_>, stream: *mut u8, data: u64) -> u64 {
    let string = unsafe { StreamClass::of_stream(py, stream) } == Some(StreamClass::StringIO);
    let message = if string {
        let found = object_type_name(py, TypeNameForm::TpName, data);
        format!("string argument expected, got '{found}'")
    } else {
        let found = object_type_name(py, TypeNameForm::BadArgument, data);
        format!("write() argument must be str, not {found}")
    };
    raise_exception(py, BuiltinExc::TypeError, &message)
}

// FileIO makes one successful write system call. EINTR retries only after
// releasing every backend/payload borrow; a signal may close or reinitialize it.
unsafe fn file_write_once(
    py: &PyToken<'_>,
    pointer: *mut u8,
    input: &crate::object::buffer_exports::ScopedBuffer<'_, '_>,
) -> u64 {
    loop {
        let result = unsafe {
            let handle = &*file_handle_ptr(pointer);
            if let Err(error) = file_handle_require_attached(py, handle) {
                return error;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(py, pointer, crate::NameId::Write);
            }
            if !handle.writable {
                return closed::refuse_direction(py, pointer, closed::Direction::Write);
            }
            let state = match file_handle_physical_state(py, handle) {
                Ok(state) => state.clone(),
                Err(error) => return error,
            };
            let mut guard = state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(py, pointer, crate::NameId::Write);
            };
            backend_write_bytes(py, memory_backend_bits(handle), backend, input.as_slice())
        };
        match result {
            Ok(count) => return int_bits_from_i64(py, count as i64),
            Err(super::buffer::BackendWriteError::Io(error))
                if error.kind() == ErrorKind::WouldBlock =>
            {
                return MoltObject::none().bits();
            }
            Err(super::buffer::BackendWriteError::Io(error))
                if error.kind() == ErrorKind::Interrupted =>
            {
                if crate::builtins::signal_ext::signal_check_signals(py) < 0 {
                    return MoltObject::none().bits();
                }
            }
            Err(error) => return error.raise(py),
        }
    }
}

pub(crate) fn molt_file_write_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    data_bits: u64,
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
            // BufferedReader inherits BufferedIOBase.write: the argument is
            // unused, so rejection precedes buffer acquisition and readiness.
            if buffered::is_reader(_py, ptr) {
                return raise_exception(_py, BuiltinExc::UnsupportedOperation, "write");
            }
            // An exporter can close or detach this stream. Retain the real
            // native instance and acquire before borrowing its payload or
            // locking the backend; state Arc custody alone is insufficient.
            inc_ref_bits(_py, handle_bits);
            let _owner = PtrDropGuard::new(_py, ptr);
            if (*handle_ptr).layer.is_some() {
                let string = obj_from_bits(data_bits)
                    .as_ptr()
                    .is_some_and(|data| object_type_id(data) == TYPE_ID_STRING);
                if !string {
                    return refuse_text_argument(_py, ptr, data_bits);
                }
                return layer::write(_py, ptr, data_bits).unwrap_or_else(|error| error);
            }
            let text = StreamClass::of_stream(_py, ptr) == Some(StreamClass::StringIO);
            if text
                && !obj_from_bits(data_bits)
                    .as_ptr()
                    .is_some_and(|data| object_type_id(data) == TYPE_ID_STRING)
            {
                // `StringIO.write` converts nothing before it reads its state.
                if let Err(error) = file_handle_require_attached(_py, &*handle_ptr) {
                    return error;
                }
                return refuse_text_argument(_py, ptr, data_bits);
            }
            let memory_stream =
                !text && (*handle_ptr).mem_bits != 0 && (*handle_ptr).buffer_bits == 0;
            if memory_stream && !crate::object::ops_sys::runtime_target_at_least(_py, 3, 13) {
                let handle = &*handle_ptr;
                if file_handle_is_closed(handle) {
                    return closed::refuse(_py, ptr, crate::NameId::Write);
                }
                let memory = match super::buffer::memory_backend_ptr_from_bits(
                    _py,
                    memory_backend_bits(handle),
                ) {
                    Ok(memory) => memory,
                    Err(error) => return error,
                };
                if let Err(error) =
                    crate::object::buffer_exports::bytearray_require_unexported(_py, memory)
                {
                    return error;
                }
            }
            let input = if text {
                None
            } else {
                let acquired = if memory_stream {
                    crate::object::buffer_exports::ScopedBuffer::with_flags(
                        _py,
                        data_bits,
                        molt_cpython_abi::abi_types::PyBUF_CONTIG_RO,
                    )
                } else {
                    crate::object::buffer_exports::ScopedBuffer::simple(_py, data_bits)
                };
                match acquired {
                    Ok(input) => Some(input),
                    Err(error) => return error.raise(_py, "a bytes-like object is required"),
                }
            };
            let input_len = match input.as_ref() {
                Some(input) => match input.contiguous_len() {
                    Ok(len) => len,
                    Err(error) => return error.raise(_py, "a bytes-like object is required"),
                },
                None => 0,
            };
            // The exporter may reinitialize a BufferedWriter and change its
            // raw implementation. Dispatch once after that callback, retaining
            // the already acquired input rather than exporting a second time.
            if buffered::is_writer(_py, ptr) {
                if let Err(error) = buffered::prepare(_py, ptr, &[crate::NameId::Write], false) {
                    return error;
                }
                return buffered_writer::write(_py, handle_bits, ptr, input.unwrap(), input_len);
            }
            if !text && (*handle_ptr).buffer_size == 0 && (*handle_ptr).mem_bits == 0 {
                return file_write_once(_py, ptr, input.as_ref().unwrap());
            }
            // CPython takes the lock before it looks whether the file is closed.
            let _operation = match buffered::Operation::enter_unless(_py, ptr, |_| false) {
                Ok(operation) => operation,
                Err(error) => return error,
            };
            let handle = &mut *handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Write);
            }
            if !handle.writable {
                return closed::refuse_direction(_py, ptr, closed::Direction::Write);
            }
            let backend_state = Arc::clone(match file_handle_physical_state(_py, handle) {
                Ok(state) => state,
                Err(error) => return error,
            });
            let mut guard = backend_state.backend.lock().unwrap();
            let Some(backend) = guard.as_mut() else {
                drop(guard);
                return closed::refuse(_py, ptr, crate::NameId::Write);
            };
            if let MoltFileBackend::Text(_) = backend {
                let Some(text) = string_obj_to_owned(obj_from_bits(data_bits)) else {
                    return refuse_text_argument(_py, ptr, data_bits);
                };
                let written = match text_backend_write(_py, backend, &text) {
                    Ok(count) => count,
                    Err(bits) => return bits,
                };
                drop(guard);
                return int_bits_from_i64(_py, written as i64);
            }
            if unread_bytes(handle) > 0
                && let Err(bits) = rewind_read_buffer(_py, handle, backend)
            {
                return bits;
            }
            let data = if input_len == 0 {
                std::ptr::NonNull::<u8>::dangling().as_ptr()
            } else {
                input.as_ref().unwrap().view().data
            };
            let bytes = std::slice::from_raw_parts(data, input_len);
            if handle.buffer_size == 0 {
                if matches!(backend, MoltFileBackend::Memory(_)) {
                    let ptr = super::buffer::memory_backend_ptr_from_bits(
                        _py,
                        memory_backend_bits(handle),
                    );
                    match ptr.and_then(|ptr| {
                        crate::object::buffer_exports::bytearray_require_unexported(_py, ptr)
                    }) {
                        Ok(()) => {}
                        Err(bits) => return bits,
                    }
                }
                let mut written = 0usize;
                while written < bytes.len() {
                    let n = match backend_write_bytes(
                        _py,
                        memory_backend_bits(handle),
                        backend,
                        &bytes[written..],
                    ) {
                        Ok(n) => n,
                        Err(error) => return error.raise(_py),
                    };
                    if n == 0 {
                        return raise_exception::<_>(_py, BuiltinExc::OSError, "write failed");
                    }
                    written += n;
                }
            } else {
                handle.write_buf.extend_from_slice(bytes);
                if handle.write_buf.len() >= handle.buffer_size as usize
                    && let Err(bits) = flush_write_buffer(_py, handle, backend)
                {
                    return bits;
                }
            }
            drop(guard);
            // BytesIO's write_bytes retires its export before constructing the
            // count; FileIO and buffered Clinic wrappers construct it first.
            if memory_stream {
                drop(input);
            }
            int_bits_from_i64(_py, input_len as i64)
        }
    })
}

pub(crate) fn molt_file_writelines_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
    lines_bits: u64,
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
            if let Err(error) = file_handle_require_attached(_py, handle) {
                return error;
            }
            if file_handle_is_closed(handle) {
                return closed::refuse(_py, ptr, crate::NameId::Writelines);
            }
            if !handle.writable {
                return closed::refuse_direction(_py, ptr, closed::Direction::Write);
            }
        }
        let Some(mut iterator) = crate::object::iterable::OwnedIterator::new(_py, lines_bits)
        else {
            return MoltObject::none().bits();
        };
        loop {
            let line = match iterator.next() {
                Ok(Some(value)) => value,
                Ok(None) => break,
                Err(_) => return MoltObject::none().bits(),
            };
            let result = molt_file_write_attached_body(_py, handle_bits, line);
            dec_ref_bits(_py, line);
            dec_ref_bits(_py, result);
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_file_flush_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { file_flush(py, handle_bits) })
}

pub(super) fn file_flush(_py: &PyToken<'_>, handle_bits: u64) -> u64 {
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
            return layer::flush(_py, ptr).unwrap_or_else(|error| error);
        }
        let reader = buffered::is_reader(_py, ptr);
        let methods: &[crate::NameId] = if reader {
            &[crate::NameId::Flush]
        } else {
            &[crate::NameId::Write]
        };
        if let Err(error) = buffered::prepare(_py, ptr, methods, false) {
            return error;
        }
        if reader {
            return buffered_reader::flush(_py, handle_bits, ptr);
        }
        if StreamClass::of_stream(_py, ptr).is_some_and(StreamClass::is_buffered) {
            return buffered_writer::flush(_py, handle_bits, ptr);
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
        // `BytesIO` and `StringIO` have nothing to write.
        if let Err(error) = backend_flush(_py, backend) {
            return error;
        }
    }
    MoltObject::none().bits()
}

/// Close a stream that holds its own resource. A writable file of the virtual
/// file system gets its bytes first, once. A failure leaves no open resource.
pub(super) unsafe fn close_storage(py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
    let handle = || unsafe { &mut *file_handle_ptr(pointer) };
    let entry = vfs_writeback_take(py, file_handle_physical_state(py, handle())?);
    let published = entry
        .map(|(backend, path)| -> Result<_, u64> {
            let memory = unsafe { memory_backend_bits(handle()) };
            let data = unsafe { super::buffer::memory_backend_bytes_from_bits(py, memory) }?;
            Ok(backend
                .open_write(&path, data)
                .err()
                .map(|error| (error, path)))
        })
        .transpose();
    let mut released = lifecycle::enter(handle(), StreamLifecycle::Closed);
    let close_error = released.close_error.take();
    released.release(py);
    if let Some((error, path)) = published?.flatten() {
        return Err(raise_vfs_error(py, error, &path));
    }
    match close_error {
        Some(error) => Err(error.raise_errno(py, None)),
        None => Ok(()),
    }
}

/// The close that `FileIO.__init__` makes before it opens again.
pub(super) unsafe fn close_file(py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
    if unsafe { (*file_handle_ptr(pointer)).lifecycle } != StreamLifecycle::Open {
        return Ok(());
    }
    unsafe { close_storage(py, pointer) }
}

pub(crate) fn molt_file_close_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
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
                return layer::close(_py, ptr).unwrap_or_else(|error| error);
            }
            let reader = buffered::is_reader(_py, ptr);
            let methods: &[crate::NameId] = if reader {
                &[crate::NameId::Close]
            } else {
                &[crate::NameId::Write, crate::NameId::Close]
            };
            if let Err(error) = buffered::prepare(_py, ptr, methods, true) {
                return error;
            }
            if reader || buffered::applies(ptr) {
                return buffered::close(_py, handle_bits, ptr);
            }
            let handle = &*handle_ptr;
            if handle.lifecycle == StreamLifecycle::Uninitialized
                && StreamClass::of_stream(_py, ptr) == Some(StreamClass::StringIO)
            {
                // `StringIO.close` has no text to let go, and stays silent.
                return MoltObject::none().bits();
            }
            if let Err(bits) = file_handle_require_attached(_py, handle) {
                return bits;
            }
            let mem_bits = memory_backend_bits(handle);
            if mem_bits != 0 && !obj_from_bits(mem_bits).is_none() {
                let mem_ptr = match super::buffer::memory_backend_ptr_from_bits(_py, mem_bits) {
                    Ok(ptr) => ptr,
                    Err(bits) => return bits,
                };
                if let Err(bits) =
                    crate::object::buffer_exports::bytearray_require_unexported(_py, mem_ptr)
                {
                    return bits;
                }
            }
        }
        // A buffered close observes the retained raw stream's public
        // closed attribute, not an override of this wrapper's own property.
        // The shared member authority also preserves its exact getter error.
        let closed = unsafe {
            super::attributes::io_member_value(
                _py,
                ptr,
                object_class_bits(ptr),
                molt_codegen_abi::IoOperation::Closed,
            )
        };
        let Some(closed) = closed else {
            return MoltObject::none().bits();
        };
        let is_closed = is_truthy(_py, obj_from_bits(closed));
        dec_ref_bits(_py, closed);
        if exception_pending(_py) || is_closed {
            return MoltObject::none().bits();
        }
        let classes = builtin_classes(_py);
        let class = unsafe { object_class_bits(ptr) };
        let raw =
            unsafe { crate::object::class_layout::is_real_subtype(_py, class, classes.file_io) };
        let memory = [classes.bytes_io, classes.string_io]
            .iter()
            .any(|&base| unsafe { crate::object::class_layout::is_real_subtype(_py, class, base) });
        // FileIO closes the base protocol and then retires its descriptor even
        // if flush failed. Buffered streams call their virtual flush;
        // BytesIO/StringIO close their storage directly without calling flush.
        let _exception_scope = crate::builtins::exceptions::ExceptionStackScope::push(_py);
        let finalizing = unsafe { (*file_handle_ptr(ptr)).finalizing };
        if finalizing && !raw && !memory {
            unsafe { unclosed::warn(_py, ptr, handle_bits) };
        }
        let result = if raw {
            io_base_close(_py.attached_context(), handle_bits)
        } else if memory {
            MoltObject::none().bits()
        } else {
            io_call_noargs(_py, handle_bits, crate::NameId::Flush)
        };
        let flush_error = crate::builtins::exceptions::take_raised(_py);
        dec_ref_bits(_py, result);
        if finalizing && raw {
            unsafe { unclosed::warn(_py, ptr, handle_bits) };
        }

        let result = (|| {
            // A flush override may detach or replace the child. Read and retain
            // the current owner after that callback, without holding backing
            // references across its dynamic close.
            let child = unsafe {
                let handle = &*file_handle_ptr(ptr);
                if let Err(error) = file_handle_require_attached(_py, handle) {
                    return error;
                }
                let child = handle.buffer_bits;
                if child != 0 && !obj_from_bits(child).is_none() {
                    inc_ref_bits(_py, child);
                    Some(child)
                } else {
                    None
                }
            };
            if let Some(child) = child {
                let _child = obj_from_bits(child)
                    .as_ptr()
                    .map(|__ptr| PtrDropGuard::new(_py, __ptr));
                let result = io_call_noargs(_py, child, crate::NameId::Close);
                unsafe {
                    let handle = &mut *file_handle_ptr(ptr);
                    clear_read_buffer(handle);
                    clear_write_buffer(handle);
                    // A buffered stream frees its buffer, so it stays closed.
                    if handle.lifecycle == StreamLifecycle::Open {
                        lifecycle::enter(handle, StreamLifecycle::Closed).release(_py);
                    }
                }
                return result;
            }

            // The leaf of a native chain owns both the publication and the
            // physical close.
            match unsafe { close_storage(_py, ptr) } {
                Ok(()) => MoltObject::none().bits(),
                Err(error) => error,
            }
        })();
        io_chain_close_error(_py, flush_error);
        if exception_pending(_py) {
            dec_ref_bits(_py, result);
            MoltObject::none().bits()
        } else {
            result
        }
    })
}

include!("../../attached_exports_generated/builtins/io/write.rs");
