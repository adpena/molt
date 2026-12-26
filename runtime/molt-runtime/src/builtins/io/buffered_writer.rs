//! The existing BufferedWriter's Python raw-stream operation path.
//! Physical raw streams keep the callback-free backend path. This state owns
//! only the existing bounded write_buf; callback views borrow operation scope.
use super::buffered::{
    Operation, call, checked_raw, current_raw, off_t, owned, pending_matches, raw_callbacks,
    raw_owner, trap_eintr,
};
use super::*;
use crate::BuiltinExc;
use crate::object::BufferedOperation;
use crate::object::buffer_exports::ScopedBuffer;
use molt_runtime_core::OwnedRuntimeValue;

// tell() is deliberately callable during raw.write(). Preserve its logical
// pending count while PendingWrite owns the Vec outside the Python payload.
struct PendingObservation {
    operation: Arc<BufferedOperation>,
    previous: Option<usize>,
}
impl PendingObservation {
    unsafe fn enter(pointer: *mut u8, count: usize) -> Self {
        let operation = unsafe {
            (*file_handle_ptr(pointer))
                .buffered_operation
                .as_ref()
                .unwrap()
                .clone()
        };
        let previous = operation
            .owner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending
            .replace(count);
        Self {
            operation,
            previous,
        }
    }
}
impl Drop for PendingObservation {
    fn drop(&mut self) {
        self.operation
            .owner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending = self.previous;
    }
}

unsafe fn check_signals(
    py: &PyToken<'_>,
    pointer: *mut u8,
    pending: usize,
    flushes: bool,
) -> Result<(), u64> {
    if !crate::builtins::signal_ext::signal_tripped() {
        return Ok(());
    }
    let operation = unsafe { Operation::callback(py, pointer) }?;
    if flushes {
        operation.accept_start();
    }
    let _pending = unsafe { PendingObservation::enter(pointer, pending) };
    if crate::builtins::signal_ext::signal_check_signals(py) < 0 {
        Err(MoltObject::none().bits())
    } else {
        Ok(())
    }
}

fn blocking(py: &PyToken<'_>, errno: i32, written: usize) -> u64 {
    let message = alloc_string(py, b"write could not complete without blocking");
    if message.is_null() {
        return MoltObject::none().bits();
    }
    let _message = owned(py, MoltObject::from_ptr(message).bits());
    let count = int_bits_from_i64(py, written as i64);
    let _count = owned(py, count);
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    let args = alloc_tuple(
        py,
        &[
            MoltObject::from_int(errno as i64).bits(),
            _message.bits(),
            count,
        ],
    );
    if args.is_null() {
        return MoltObject::none().bits();
    }
    let _args = owned(py, MoltObject::from_ptr(args).bits());
    let class = crate::builtins::exceptions::exception_class_bits(py, BuiltinExc::BlockingIOError);
    let exception = crate::builtins::exceptions::molt_exception_new_from_class_attached_body(
        py,
        class,
        _args.bits(),
    );
    let _exception = owned(py, exception);
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    crate::molt_raise_attached_body(py, exception)
}

// The existing C-API portability shim owns the target's errno cell.
unsafe extern "C" {
    fn molt_capi_errno() -> i32;
    fn molt_capi_set_errno(value: i32);
}
enum RawWrite {
    Written(usize),
    Blocked(i32),
}

/// Physical errors carry SDK errno; callback/C-API errors already carry the
/// public Python domain and never cross this adoption boundary.
pub(super) fn physical_blocked_errno(error: &std::io::Error) -> i32 {
    #[cfg(target_arch = "wasm32")]
    {
        molt_runtime_platform::synthetic_errno::from_io_error(error).code()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        error.raw_os_error().unwrap_or(libc::EAGAIN)
    }
}

/// Each attempt asks the stream for its raw stream, as CPython does: a signal
/// handler or the call before can have changed it.
unsafe fn raw_write<T: ?Sized>(
    py: &PyToken<'_>,
    writer: *mut u8,
    owner: &T,
    data: *mut u8,
    len: usize,
    pending: usize,
    flushes: bool,
) -> Result<RawWrite, u64> {
    loop {
        let raw = unsafe { current_raw(py, writer) };
        let raw = raw.bits();
        let implicit = unsafe { (*file_handle_ptr(writer)).buffer_bits == 0 };
        if !implicit
            && raw_callbacks(
                py,
                builtin_classes(py).buffered_writer,
                raw,
                &[crate::NameId::Write],
            )
        {
            break;
        }
        let pointer = obj_from_bits(raw).as_ptr().expect("proven physical raw");
        let result = unsafe {
            let handle = &*file_handle_ptr(pointer);
            file_handle_require_attached(py, handle)?;
            if file_handle_is_closed(handle) {
                return Err(closed::refuse_raw(py, pointer, crate::NameId::Write));
            }
            if !handle.writable {
                return Err(closed::refuse_direction(
                    py,
                    pointer,
                    closed::Direction::Write,
                ));
            }
            let state = file_handle_physical_state(py, handle)?.clone();
            let mem = memory_backend_bits(handle);
            let mut backend = state.backend.lock().unwrap();
            let Some(backend) = backend.as_mut() else {
                return Err(closed::refuse_raw(py, pointer, crate::NameId::Write));
            };
            let bytes = if len == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(data, len)
            };
            backend_write_bytes(py, mem, backend, bytes)
        };
        match result {
            Ok(count) => {
                super::buffer::raw_moved(unsafe { &mut *file_handle_ptr(writer) }, count);
                return Ok(RawWrite::Written(count));
            }
            Err(super::buffer::BackendWriteError::Io(error))
                if error.kind() == ErrorKind::WouldBlock =>
            {
                return Ok(RawWrite::Blocked(physical_blocked_errno(&error)));
            }
            Err(super::buffer::BackendWriteError::Io(error))
                if error.kind() == ErrorKind::Interrupted =>
            {
                unsafe { check_signals(py, writer, pending, flushes) }?;
            }
            Err(error) => return Err(error.raise(py)),
        }
    }
    let operation = unsafe { Operation::callback(py, writer) }?;
    if flushes {
        operation.accept_start();
    }
    let _pending = unsafe { PendingObservation::enter(writer, pending) };
    let scope = unsafe {
        crate::object::buffer_exports::CallbackMemoryView::borrow(
            py,
            owner,
            data,
            len,
            crate::object::buffer_exports::CallbackMemoryViewAccess::ReadOnly,
        )
    }?;
    let view = scope.bits();
    let (result, errno) = loop {
        unsafe { molt_capi_set_errno(0) };
        let raw = unsafe { current_raw(py, writer) };
        let result = call(py, raw.bits(), crate::NameId::Write, Some(view));
        let errno = unsafe { molt_capi_errno() };
        if !exception_pending(py) {
            break (result, errno);
        }
        dec_ref_bits(py, result);
        if !trap_eintr(py) {
            return Err(MoltObject::none().bits());
        }
    };
    drop(scope);
    let _result = owned(py, result);
    if obj_from_bits(result).is_none() {
        return Ok(RawWrite::Blocked(errno));
    }
    let converted = crate::builtins::numbers::index_ssize_from_obj(py, result);
    // CPython intentionally replaces failed result conversion with this OSError.
    let count = if exception_pending(py) {
        clear_exception(py);
        -1
    } else {
        converted
    };
    if count < 0 || count as usize > len {
        return Err(raise_exception(
            py,
            BuiltinExc::OSError,
            &format!(
                "raw write() returned invalid length {count} (should have been between 0 and {len})"
            ),
        ));
    }
    super::buffer::raw_moved(unsafe { &mut *file_handle_ptr(writer) }, count as usize);
    Ok(RawWrite::Written(count as usize))
}

unsafe fn pending(pointer: *mut u8) -> (usize, usize, usize) {
    let handle = unsafe { &*file_handle_ptr(pointer) };
    (
        handle.write_start,
        handle.write_buf.len(),
        handle.buffer_size.max(0) as usize,
    )
}

unsafe fn append(py: &PyToken<'_>, pointer: *mut u8, input: &[u8]) -> Result<(), u64> {
    let handle = unsafe { &mut *file_handle_ptr(pointer) };
    debug_assert!(input.len() <= handle.buffer_size as usize - handle.write_buf.len());
    if handle.write_buf.try_reserve(input.len()).is_err() {
        return Err(raise_exception(
            py,
            BuiltinExc::MemoryError,
            "cannot allocate buffered writer storage",
        ));
    }
    handle.write_buf.extend_from_slice(input);
    Ok(())
}

unsafe fn compact(_py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
    let handle = unsafe { &mut *file_handle_ptr(pointer) };
    if handle.write_start != 0 {
        handle.write_buf.drain(..handle.write_start);
        handle.write_start = 0;
    }
    Ok(())
}

/// Temporarily own the existing pending Vec across raw callbacks. No payload
/// borrow crosses Python, and every outcome restores capacity and exact prefix.
struct PendingWrite {
    pointer: *mut u8,
    /// The view that a raw `write` gets shows these bytes. They stay valid and
    /// unchanged for the whole call, also when the call starts the stream again.
    /// CPython frees them there, so it has no defined result to copy.
    bytes: Vec<u8>,
    start: usize,
    /// The start of the stream that these bytes belong to.
    starts: u64,
}
impl PendingWrite {
    unsafe fn take(pointer: *mut u8) -> Self {
        let handle = unsafe { &mut *file_handle_ptr(pointer) };
        Self {
            pointer,
            bytes: std::mem::take(&mut handle.write_buf),
            start: std::mem::replace(&mut handle.write_start, 0),
            starts: handle.buffered_starts,
        }
    }

    fn is_stale(&self) -> bool {
        self.starts != unsafe { (*file_handle_ptr(self.pointer)).buffered_starts }
    }

    /// Read the state of the stream again after a call to Python. When the call
    /// started the stream again, the old bytes go and those of the new start
    /// take their place.
    unsafe fn reread(
        &mut self,
        py: &PyToken<'_>,
        flush: Option<&mut Operation>,
    ) -> Result<(), u64> {
        if self.is_stale() {
            if let Some(operation) = flush {
                unsafe { operation.follow_start(py, self.pointer) }?;
            }
            *self = unsafe { Self::take(self.pointer) };
        }
        Ok(())
    }
}
impl Drop for PendingWrite {
    fn drop(&mut self) {
        // The bytes of an earlier start never enter the new one.
        if self.is_stale() {
            return;
        }
        unsafe {
            let handle = &mut *file_handle_ptr(self.pointer);
            debug_assert!(handle.write_buf.is_empty());
            // A raw `write` that started the stream again can count more bytes
            // than the new start holds.
            if self.start >= self.bytes.len() {
                self.bytes.clear();
                self.start = 0;
            }
            handle.write_buf = std::mem::take(&mut self.bytes);
            handle.write_start = self.start;
        }
    }
}

/// `flush` is the operation of a flush, whose stream may start again meanwhile.
unsafe fn drain(
    py: &PyToken<'_>,
    pointer: *mut u8,
    mut flush: Option<&mut Operation>,
) -> Result<Option<i32>, u64> {
    let flushes = flush.is_some();
    let mut pending = unsafe { PendingWrite::take(pointer) };
    while pending.start < pending.bytes.len() {
        let data = unsafe { pending.bytes.as_ptr().add(pending.start).cast_mut() };
        let left = pending.bytes.len() - pending.start;
        let count = match unsafe { raw_write(py, pointer, &pending, data, left, left, flushes) }? {
            RawWrite::Written(count) => count,
            RawWrite::Blocked(errno) => return Ok(Some(errno)),
        };
        unsafe { pending.reread(py, flush.as_deref_mut()) }?;
        // CPython adds the count to the write position of now.
        pending.start += count;
        let left = pending.bytes.len().saturating_sub(pending.start);
        unsafe { check_signals(py, pointer, left, flushes) }?;
        unsafe { pending.reread(py, flush.as_deref_mut()) }?;
    }
    Ok(None)
}

/// Write the pending data. A stream that also reads then gives its unread data
/// back, so that the raw stream stands at the position of this one.
unsafe fn flush_and_rewind(
    py: &PyToken<'_>,
    pointer: *mut u8,
    flush: Option<&mut Operation>,
) -> Result<Option<i32>, u64> {
    let blocked = unsafe { drain(py, pointer, flush) }?;
    if blocked.is_some() || !unsafe { (*file_handle_ptr(pointer)).readable } {
        return Ok(blocked);
    }
    let raw = unsafe { current_raw(py, pointer) };
    let unread = unsafe { unread_bytes(&*file_handle_ptr(pointer)) };
    let rewound = unsafe { buffered::raw_seek(py, pointer, raw.bits(), -(unread as i64), 1) };
    clear_read_buffer(unsafe { &mut *file_handle_ptr(pointer) });
    rewound.map(|_| None)
}

pub(super) unsafe fn write(
    py: &PyToken<'_>,
    _bits: u64,
    pointer: *mut u8,
    input: ScopedBuffer<'_, '_>,
    length: usize,
) -> u64 {
    // The shared entry owns the receiver and admitted input before choosing
    // the current raw implementation, including exporter-triggered reinit.
    let _operation = match unsafe { Operation::enter(py, pointer, true) } {
        Ok(owner) => owner,
        Err(error) => return error,
    };
    if let Err(error) = unsafe { checked_raw(py, pointer, crate::NameId::Write) } {
        return error;
    }
    let (_, end, capacity) = unsafe { pending(pointer) };
    let eager_full = crate::object::ops_sys::runtime_target_at_least(py, 3, 13);
    if length <= capacity - end && (!eager_full || length < capacity) {
        if let Err(error) = unsafe { append(py, pointer, input.as_slice()) } {
            return error;
        }
        return int_bits_from_i64(py, length as i64);
    }
    let drained = unsafe { drain(py, pointer, None) };
    let blocked_errno = match drained {
        Ok(Some(errno)) => errno,
        _ => unsafe { molt_capi_errno() },
    };
    match drained {
        Err(error) if !pending_matches(py, BuiltinExc::BlockingIOError) => return error,
        Err(_) | Ok(Some(_)) => {
            clear_exception(py);
            if let Err(error) = unsafe { compact(py, pointer) } {
                return error;
            }
            let (_, end, _) = unsafe { pending(pointer) };
            let accepted = length.min(capacity - end);
            if let Err(error) = unsafe { append(py, pointer, &input.as_slice()[..accepted]) } {
                return error;
            }
            if accepted == length {
                return int_bits_from_i64(py, length as i64);
            }
            return blocking(py, blocked_errno, accepted);
        }
        Ok(None) => {}
    }
    let mut accepted = 0usize;
    while length - accepted > capacity || (eager_full && length - accepted == capacity) {
        match unsafe {
            raw_write(
                py,
                pointer,
                &input,
                input.view().data.wrapping_add(accepted),
                length - accepted,
                0,
                false,
            )
        } {
            Err(error) => return error,
            Ok(RawWrite::Blocked(errno)) => {
                if let Err(error) = unsafe {
                    append(
                        py,
                        pointer,
                        &input.as_slice()[accepted..accepted + capacity],
                    )
                } {
                    return error;
                }
                return blocking(py, errno, accepted + capacity);
            }
            Ok(RawWrite::Written(count)) => accepted += count,
        }
        if let Err(error) = unsafe { check_signals(py, pointer, 0, false) } {
            return error;
        }
    }
    if let Err(error) = unsafe { append(py, pointer, &input.as_slice()[accepted..]) } {
        return error;
    }
    int_bits_from_i64(py, length as i64)
}

pub(super) unsafe fn flush(py: &PyToken<'_>, bits: u64, pointer: *mut u8) -> u64 {
    let _owner = OwnedRuntimeValue::retain(py.core_token(), bits);
    // `raw.closed` can be Python. As in CPython, it runs before the guard.
    if let Err(error) = unsafe { checked_raw(py, pointer, crate::NameId::Flush) } {
        return error;
    }
    let mut operation = match unsafe { Operation::enter(py, pointer, true) } {
        Ok(owner) => owner,
        Err(error) => return error,
    };
    operation.accept_start();
    match unsafe { flush_and_rewind(py, pointer, Some(&mut operation)) } {
        Ok(None) => MoltObject::none().bits(),
        Ok(Some(errno)) => blocking(py, errno, 0),
        Err(error) => error,
    }
}

pub(super) unsafe fn tell(py: &PyToken<'_>, bits: u64, pointer: *mut u8) -> u64 {
    let _owner = OwnedRuntimeValue::retain(py.core_token(), bits);
    let raw = match unsafe { raw_owner(py, pointer) } {
        Ok(raw) => raw,
        Err(error) => return error,
    };
    let position = match unsafe { buffered::raw_tell(py, pointer, raw.bits()) } {
        Ok(position) => position,
        Err(error) => return error,
    };
    let (start, end, _) = unsafe { pending(pointer) };
    let count = unsafe { (*file_handle_ptr(pointer)).buffered_operation.as_ref() }
        .and_then(|operation| {
            operation
                .owner
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .pending
        })
        .unwrap_or(end - start);
    let unread = unsafe { unread_bytes(&*file_handle_ptr(pointer)) };
    if unread != 0 {
        return int_bits_from_i64(py, position.saturating_sub(unread as i64).max(0));
    }
    match position.checked_add(count as i64) {
        Some(position) => int_bits_from_i64(py, position),
        None => raise_exception(
            py,
            BuiltinExc::OverflowError,
            "buffered position exceeds file offset range",
        ),
    }
}

pub(super) unsafe fn seek(
    py: &PyToken<'_>,
    bits: u64,
    pointer: *mut u8,
    offset: u64,
    whence: u64,
) -> u64 {
    let _owner = OwnedRuntimeValue::retain(py.core_token(), bits);
    let Some(whence) = crate::builtins::numbers::index_c_int_from_obj(py, whence) else {
        return MoltObject::none().bits();
    };
    if let Err(error) = unsafe { raw_owner(py, pointer) } {
        return error;
    }
    if let Err(error) = buffered::require_whence(py, whence) {
        return error;
    }
    let raw = match unsafe { checked_raw(py, pointer, crate::NameId::Seek) } {
        Ok(raw) => raw,
        Err(error) => return error,
    };
    let seekable = call(py, raw.bits(), crate::NameId::Seekable, None);
    let _seekable = owned(py, seekable);
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    if seekable != MoltObject::from_bool(true).bits() {
        return raise_exception(
            py,
            BuiltinExc::UnsupportedOperation,
            "File or stream is not seekable.",
        );
    }
    let Some(offset) = off_t(py, offset) else {
        return MoltObject::none().bits();
    };
    // This path takes no lock. Unread data means that no written data waits.
    if matches!(whence, 0 | 1) {
        let handle = unsafe { &mut *file_handle_ptr(pointer) };
        if let Some(position) = buffered::seek_in_buffer(handle, offset, whence) {
            return int_bits_from_i64(py, position);
        }
    }
    let _operation = match unsafe { Operation::enter(py, pointer, true) } {
        Ok(owner) => owner,
        Err(error) => return error,
    };
    let raw = match unsafe { raw_owner(py, pointer) } {
        Ok(raw) => raw,
        Err(error) => return error,
    };
    match unsafe { drain(py, pointer, None) } {
        Ok(None) => {}
        Ok(Some(errno)) => return blocking(py, errno, 0),
        Err(error) => return error,
    }
    let unread = unsafe { unread_bytes(&*file_handle_ptr(pointer)) } as i64;
    let offset = if whence == 1 {
        offset.saturating_sub(unread)
    } else {
        offset
    };
    match unsafe { buffered::raw_seek(py, pointer, raw.bits(), offset, whence) } {
        Ok(position) => {
            clear_read_buffer(unsafe { &mut *file_handle_ptr(pointer) });
            int_bits_from_i64(py, position)
        }
        Err(error) => error,
    }
}

pub(super) unsafe fn truncate(py: &PyToken<'_>, bits: u64, pointer: *mut u8, size: u64) -> u64 {
    let _owner = OwnedRuntimeValue::retain(py.core_token(), bits);
    let _checked_raw = match unsafe { checked_raw(py, pointer, crate::NameId::Truncate) } {
        Ok(raw) => raw,
        Err(error) => return error,
    };
    let _operation = match unsafe { Operation::enter(py, pointer, true) } {
        Ok(owner) => owner,
        Err(error) => return error,
    };
    let raw = match unsafe { raw_owner(py, pointer) } {
        Ok(raw) => raw,
        Err(error) => return error,
    };
    match unsafe { flush_and_rewind(py, pointer, None) } {
        Ok(None) => {}
        Ok(Some(errno)) => return blocking(py, errno, 0),
        Err(error) => return error,
    }
    let result = call(py, raw.bits(), crate::NameId::Truncate, Some(size));
    let result = owned(py, result);
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    if unsafe { buffered::raw_tell(py, pointer, raw.bits()) }.is_err() {
        clear_exception(py);
    }
    result.into_bits()
}
