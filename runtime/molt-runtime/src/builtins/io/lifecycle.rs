//! The life of one stream object. CPython keeps `ok` and `detached` in each
//! stream, and a freed buffer for a closed one (Modules/_io/bufferedio.c and
//! textio.c). Here they are one state, and [`enter`] is its only writer:
//! `__init__`, `detach`, `close` and the release of the object all use it.
//!
//! A chain of native streams has no cycle. An initializer makes its stream
//! uninitialized first, and [`require_open`] refuses a chain that reaches an
//! uninitialized stream. So no stream can open above itself.
use super::*;
use crate::BuiltinExc;
use crate::object::{StreamBacking, StreamLifecycle};
use molt_runtime_core::OwnedRuntimeValue;

/// The references that a transition takes out of a stream. A release can run
/// Python, so the caller first gives up its borrow of the stream.
#[must_use]
pub(super) struct Released {
    /// The underlying stream that `detach` gives away.
    pub(super) stream: u64,
    /// The operating system refused to close the descriptor.
    pub(super) close_error: Option<PathIoError>,
    memory: u64,
}

impl Released {
    /// Release the memory and give the underlying stream to the caller.
    pub(super) fn into_stream(self, py: &PyToken<'_>) -> u64 {
        dec_ref_bits(py, self.memory);
        self.stream
    }

    pub(super) fn release(self, py: &PyToken<'_>) {
        dec_ref_bits(py, self.memory);
        dec_ref_bits(py, self.stream);
    }
}

/// Drop the data that waits in this stream, in both directions.
fn discard_pending(handle: &mut MoltFileHandle) {
    handle.read_buf = Vec::new();
    handle.read_pos = 0;
    handle.write_buf = Vec::new();
    handle.write_start = 0;
    handle.pending_byte = None;
    handle.text_pending_bytes = Vec::new();
    handle.text_pending_text = Vec::new();
}

/// Move a stream to another state. A stream that leaves `Open` keeps no data
/// that a later step could write, and no resource that it does not own. An
/// uninitialized stream keeps its underlying stream, as CPython does.
pub(super) fn enter(handle: &mut MoltFileHandle, to: StreamLifecycle) -> Released {
    let none = MoltObject::none().bits();
    let from = std::mem::replace(&mut handle.lifecycle, to);
    let mut released = Released {
        stream: none,
        close_error: None,
        memory: none,
    };
    match to {
        StreamLifecycle::Open => return released,
        StreamLifecycle::Closed => {
            handle.buffered_raw_position = None;
            if from != StreamLifecycle::Closed && handle.owns_fd {
                released.close_error = close_resource(handle);
            }
        }
        StreamLifecycle::Uninitialized | StreamLifecycle::Detached => {
            handle.backing = StreamBacking::None;
            handle.owns_fd = false;
            released.memory = std::mem::replace(&mut handle.mem_bits, 0);
            if to == StreamLifecycle::Detached {
                handle.buffered_raw_position = None;
                released.stream = std::mem::replace(&mut handle.buffer_bits, none);
            }
        }
    }
    discard_pending(handle);
    released
}

/// Close the resource of a stream that owns one. The descriptor is gone in
/// every case; the answer is the error of the operating system.
fn close_resource(handle: &MoltFileHandle) -> Option<PathIoError> {
    let StreamBacking::Owned(state) = &handle.backing else {
        return None;
    };
    let backend = state.backend.lock().unwrap().take();
    let had_backend = backend.is_some();
    if crate::runtime_flags::enabled(crate::runtime_flags::RuntimeFlag::MOLT_DEBUG_FILE_CLOSE) {
        eprintln!(
            "molt file_handle_close handle={handle:p} closefd={} had_backend={had_backend}",
            handle.closefd,
        );
    }
    let Some(MoltFileBackend::File(file)) = backend else {
        return None;
    };
    #[cfg(unix)]
    {
        use std::os::fd::IntoRawFd;
        if unsafe { libc::close(file.into_raw_fd()) } < 0 {
            return Some(PathIoError::from_native(std::io::Error::last_os_error()));
        }
    }
    #[cfg(windows)]
    {
        // The file has its own duplicate of the handle.
        drop(file);
        let descriptor = state.crt_fd.lock().unwrap().take();
        if let Some(descriptor) = descriptor
            && unsafe { libc::close(descriptor as libc::c_int) } < 0
        {
            return Some(PathIoError::canonical(
                unsafe { *crate::windows_abi::_errno() },
                "",
            ));
        }
    }
    #[cfg(not(any(unix, windows)))]
    drop(file);
    None
}

/// The first step of every `__init__`, after its arguments converted. A stream
/// that `open` made has its raw stream inside it; the raw stream becomes an
/// object first, because it stays open and readable as `.raw`.
pub(super) unsafe fn begin_initialization(py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
    let implicit_raw = unsafe {
        let handle = &*file_handle_ptr(pointer);
        handle.buffer_bits == 0 && matches!(handle.backing, StreamBacking::Owned(_))
    };
    if implicit_raw {
        let raw = unsafe { file_handle_raw_bits(py, pointer) }
            .ok_or_else(|| MoltObject::none().bits())?;
        dec_ref_bits(py, raw);
        if exception_pending(py) {
            return Err(MoltObject::none().bits());
        }
    }
    let released = enter(
        unsafe { &mut *file_handle_ptr(pointer) },
        StreamLifecycle::Uninitialized,
    );
    released.release(py);
    Ok(())
}

/// Put `stream` under the stream at `pointer` and release the one before it.
pub(super) unsafe fn replace_underlying(py: &PyToken<'_>, pointer: *mut u8, stream: u64) {
    inc_ref_bits(py, stream);
    let previous =
        unsafe { std::mem::replace(&mut (*file_handle_ptr(pointer)).buffer_bits, stream) };
    dec_ref_bits(py, previous);
}

/// The native stream that holds the bytes of this one.
fn child(handle: &MoltFileHandle) -> Option<&MoltFileHandle> {
    if !matches!(handle.backing, StreamBacking::Child) {
        return None;
    }
    let object = obj_from_bits(handle.buffer_bits)
        .as_ptr()
        .filter(|&object| unsafe { object_type_id(object) == TYPE_ID_FILE_HANDLE })?;
    unsafe { file_handle_ptr(object).as_ref() }
}

/// The stream at the end of the chain. It owns the resource, if one is native.
pub(super) fn leaf(mut handle: &MoltFileHandle) -> &MoltFileHandle {
    while let Some(next) = child(handle) {
        handle = next;
    }
    handle
}

pub(super) fn leaf_state(handle: &MoltFileHandle) -> Option<&Arc<MoltFileState>> {
    match &leaf(handle).backing {
        StreamBacking::Owned(state) => Some(state),
        StreamBacking::None | StreamBacking::Child => None,
    }
}

/// A physical operation must not take the raw stream's Python state for storage.
pub(super) fn physical_state<'a>(
    py: &PyToken<'_>,
    handle: &'a MoltFileHandle,
) -> Result<&'a Arc<MoltFileState>, u64> {
    leaf_state(handle).ok_or_else(|| {
        raise_exception::<u64>(
            py,
            BuiltinExc::UnsupportedOperation,
            "operation requires a physical IO backend",
        )
    })
}

/// CPython's error for a stream that is not open for use.
pub(super) fn raise_not_open(py: &PyToken<'_>, handle: &MoltFileHandle) -> u64 {
    let message = match handle.lifecycle {
        StreamLifecycle::Detached if handle.text => "underlying buffer has been detached",
        StreamLifecycle::Detached => "raw stream has been detached",
        _ => "I/O operation on uninitialized object",
    };
    raise_exception(py, BuiltinExc::ValueError, message)
}

/// Require every native stream of the chain to be initialized and attached. A
/// closed one passes: [`file_handle_is_closed`] reports it.
pub(crate) fn file_handle_require_attached(
    py: &PyToken<'_>,
    mut handle: &MoltFileHandle,
) -> Result<(), u64> {
    loop {
        if matches!(
            handle.lifecycle,
            StreamLifecycle::Uninitialized | StreamLifecycle::Detached
        ) {
            return Err(raise_not_open(py, handle));
        }
        match child(handle) {
            Some(next) => handle = next,
            None => return Ok(()),
        }
    }
}

/// Whether this stream, or a native one below it, is closed. A stream above a
/// Python raw stream answers for itself; its caller asks the raw stream.
pub(crate) fn file_handle_is_closed(mut handle: &MoltFileHandle) -> bool {
    loop {
        if handle.lifecycle != StreamLifecycle::Open {
            return true;
        }
        match &handle.backing {
            StreamBacking::Owned(state) => return state.backend.lock().unwrap().is_none(),
            StreamBacking::None => return false,
            StreamBacking::Child => {}
        }
        let Some(next) = child(handle) else {
            return true;
        };
        handle = next;
    }
}

/// The native handle of the stream that the one at `pointer` goes above. The
/// caller holds a reference to `source` for as long as it uses the handle. The
/// calls that asked `source` for its capabilities can have initialized the
/// stream at `pointer` again, so it goes back to uninitialized first. Then the
/// chain below must be open, and that refuses a cycle.
pub(super) unsafe fn open_source(
    py: &PyToken<'_>,
    pointer: *mut u8,
    source: u64,
) -> Result<*mut MoltFileHandle, u64> {
    let released = enter(
        unsafe { &mut *file_handle_ptr(pointer) },
        StreamLifecycle::Uninitialized,
    );
    released.release(py);
    let Some(handle) = obj_from_bits(source)
        .as_ptr()
        .filter(|&object| unsafe { object_type_id(object) == TYPE_ID_FILE_HANDLE })
        .map(|object| unsafe { file_handle_ptr(object) })
        .filter(|handle| !handle.is_null())
    else {
        return Err(raise_exception(
            py,
            BuiltinExc::UnsupportedOperation,
            "operation requires a physical IO backend",
        ));
    };
    let stream = unsafe { &*handle };
    file_handle_require_attached(py, stream)?;
    if file_handle_is_closed(stream) {
        // The capability queries of the initializer reach this answer first.
        let object = obj_from_bits(source).as_ptr().expect("a native stream");
        return Err(unsafe { closed::refuse(py, object, crate::NameId::Seekable) });
    }
    if stream.text {
        return Err(raise_exception(
            py,
            BuiltinExc::ValueError,
            "buffer must be binary",
        ));
    }
    physical_state(py, stream)?;
    Ok(handle)
}

/// The buffer answers `fileno`, `isatty` and the three capability queries of a
/// `TextIOWrapper`. Through 3.13 the text stream must be initialized; from 3.14
/// it needs only a buffer. `None` is a binary stream, or a text stream that has
/// its own storage.
pub(super) fn text_delegate(
    py: &PyToken<'_>,
    pointer: *mut u8,
    name: crate::NameId,
) -> Option<u64> {
    let handle = unsafe { &*file_handle_ptr(pointer) };
    if !handle.text || matches!(handle.backing, StreamBacking::Owned(_)) {
        return None;
    }
    let held = handle.buffer_bits != 0 && !obj_from_bits(handle.buffer_bits).is_none();
    let ready = held
        && (handle.lifecycle != StreamLifecycle::Uninitialized
            || crate::object::ops_sys::runtime_target_at_least(py, 3, 14));
    if !ready {
        return Some(raise_not_open(py, handle));
    }
    // An uninitialized stream can stand above itself, so this can recurse.
    let Some(_depth) = crate::state::recursion::RecursionGuard::enter(py) else {
        return Some(MoltObject::none().bits());
    };
    let buffer = OwnedRuntimeValue::retain(py.core_token(), handle.buffer_bits);
    Some(buffered::call(py, buffer.bits(), name, None))
}

/// Before the release of a stream object takes its references away. A stream
/// whose finalizer ran has nothing more to do, as in CPython. Otherwise the
/// stream keeps the resource of the chain until [`retire`] has written to it.
pub(crate) unsafe fn prepare_retirement(object: *mut u8) {
    unsafe {
        let handle = &mut *file_handle_ptr(object);
        if handle.lifecycle != StreamLifecycle::Open {
            return;
        }
        if crate::object::gc::gc_is_finalized(object) {
            discard_pending(handle);
        } else if matches!(handle.backing, StreamBacking::Child) {
            let state = leaf_state(handle).cloned();
            handle.backing = state.map_or(StreamBacking::None, StreamBacking::Owned);
        }
    }
}

/// The end of a stream object. Only an open stream still writes and closes.
pub(crate) fn retire(py: &PyToken<'_>, handle: &mut MoltFileHandle) {
    if handle.lifecycle != StreamLifecycle::Open {
        return;
    }
    if handle.write_start < handle.write_buf.len()
        && let StreamBacking::Owned(state) = &handle.backing
        && let Ok(mut backend) = state.backend.lock()
        && let Some(MoltFileBackend::File(file)) = backend.as_mut()
    {
        let _ = file.write_all(&handle.write_buf[handle.write_start..]);
        let _ = file.flush();
    }
    enter(handle, StreamLifecycle::Closed).release(py);
}
