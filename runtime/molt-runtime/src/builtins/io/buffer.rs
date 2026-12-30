use super::*;
use crate::BuiltinExc;

pub(super) unsafe fn memory_backend_ptr_from_bits(
    _py: &PyToken<'_>,
    mem_bits: u64,
) -> Result<*mut u8, u64> {
    unsafe {
        if mem_bits == 0 || obj_from_bits(mem_bits).is_none() {
            return Err(raise_exception::<_>(
                _py,
                BuiltinExc::RuntimeError,
                "memory backend missing",
            ));
        }
        let Some(ptr) = obj_from_bits(mem_bits).as_ptr() else {
            return Err(raise_exception::<_>(
                _py,
                BuiltinExc::RuntimeError,
                "memory backend missing",
            ));
        };
        if object_type_id(ptr) != TYPE_ID_BYTEARRAY {
            return Err(raise_exception::<_>(
                _py,
                BuiltinExc::RuntimeError,
                "memory backend is not bytearray",
            ));
        }
        Ok(ptr)
    }
}

pub(super) unsafe fn memory_backend_bytes_from_bits(
    py: &PyToken<'_>,
    mem_bits: u64,
) -> Result<&'static [u8], u64> {
    unsafe { memory_backend_ptr_from_bits(py, mem_bits).map(|ptr| bytearray_bytes(ptr)) }
}

pub(super) unsafe fn memory_backend_bytes(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
) -> Result<&'static [u8], u64> {
    unsafe { memory_backend_bytes_from_bits(py, memory_backend_bits(handle)) }
}

/// The memory of the stream at the end of the chain.
pub(super) unsafe fn memory_backend_bits(handle: &MoltFileHandle) -> u64 {
    super::lifecycle::leaf(handle).mem_bits
}

/// Copy into an admitted destination which may alias a memory backend. Callers
/// retain its allocation and must not hold Rust references to either byte span
/// during the copy. Only the OS-file branch creates a temporary mutable slice.
pub(super) enum BackendReadError {
    Pending(u64),
    Io(std::io::Error),
}
impl BackendReadError {
    pub(super) fn raise(self, py: &PyToken<'_>) -> u64 {
        match self {
            Self::Pending(error) => error,
            Self::Io(error) => PathIoError::from_native(error).raise_errno(py, None),
        }
    }
}

/// The raw stream now stands at `position`.
pub(super) fn raw_stands_at(handle: &mut MoltFileHandle, position: i64) {
    handle.buffered_raw_position = position;
}

/// The raw stream read or wrote `count` bytes.
pub(super) fn raw_moved(handle: &mut MoltFileHandle, count: usize) {
    handle.buffered_raw_position = handle.buffered_raw_position.saturating_add(count as i64);
}

/// One read of the raw stream.
unsafe fn raw_read_bytes(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
    destination: *mut u8,
    capacity: usize,
) -> Result<usize, u64> {
    let memory = unsafe { memory_backend_bits(handle) };
    let count = unsafe { backend_read_bytes(py, memory, backend, destination, capacity) }
        .map_err(|error| error.raise(py))?;
    raw_moved(handle, count);
    Ok(count)
}

/// Fill the empty read buffer with one read of the raw stream.
pub(super) unsafe fn fill_read_buffer(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
) -> Result<usize, u64> {
    debug_assert_eq!(unread_bytes(handle), 0);
    let memory = unsafe { memory_backend_bits(handle) };
    let size = handle.buffer_size.max(1) as usize;
    let size = unsafe { readable_size(py, memory, backend, size, false) }?;
    let mut buffer = std::mem::take(&mut handle.read_buf);
    extend_room(py, &mut buffer, size)?;
    let count = unsafe { raw_read_bytes(py, handle, backend, buffer.as_mut_ptr(), buffer.len()) };
    buffer.truncate(*count.as_ref().unwrap_or(&0));
    handle.read_buf = buffer;
    handle.read_pos = 0;
    count
}

pub(super) unsafe fn backend_read_bytes(
    _py: &PyToken<'_>,
    mem_bits: u64,
    backend: &mut MoltFileBackend,
    destination: *mut u8,
    capacity: usize,
) -> Result<usize, BackendReadError> {
    unsafe {
        match backend {
            MoltFileBackend::File(file) => file
                .read(std::slice::from_raw_parts_mut(destination, capacity))
                .map_err(BackendReadError::Io),
            MoltFileBackend::Memory(mem) => {
                let (data, len) = {
                    let bytes = memory_backend_bytes_from_bits(_py, mem_bits)
                        .map_err(BackendReadError::Pending)?;
                    let bytes = mem.content(bytes);
                    (bytes.as_ptr(), bytes.len())
                };
                if mem.pos >= len {
                    return Ok(0);
                }
                let n = (len - mem.pos).min(capacity);
                // BytesIO.readinto accepts its own exported buffer, including
                // overlapping slices. memmove semantics are required here.
                std::ptr::copy(data.add(mem.pos), destination, n);
                mem.pos = mem.pos.saturating_add(n);
                Ok(n)
            }
            MoltFileBackend::Text(_) => Err(BackendReadError::Pending(raise_exception::<_>(
                _py,
                BuiltinExc::UnsupportedOperation,
                "binary read on text backend",
            ))),
        }
    }
}

/// What a regular file holds after its position.
pub(super) fn file_remaining_bytes_hint(file: &mut std::fs::File) -> Option<usize> {
    let metadata = file.metadata().ok().filter(std::fs::Metadata::is_file)?;
    let pos = file.stream_position().ok()?;
    usize::try_from(metadata.len().saturating_sub(pos)).ok()
}

/// What a read may ask the allocator for on the word of its caller alone.
pub(super) const READ_STEP: usize = 1 << 17;

pub(super) fn no_memory(py: &PyToken<'_>) -> u64 {
    crate::builtins::exceptions::record_memory_error_without_allocation(py);
    MoltObject::none().bits()
}

/// CPython makes the `bytes` of its answer before it reads. So a size that no
/// object can have is an error, also when the stream holds less.
pub(super) fn require_size(py: &PyToken<'_>, size: usize) -> Result<(), u64> {
    // `PyBytesObject` holds four words and the final NUL beside the bytes.
    const LARGEST: usize = isize::MAX as usize - 4 * size_of::<usize>() - 1;
    // No process of a supported target has more addresses.
    const ADDRESS_BITS: u32 = 48;
    if size > LARGEST {
        let message = "byte string is too large";
        return Err(raise_exception(py, BuiltinExc::OverflowError, message));
    }
    if (size as u64) >> ADDRESS_BITS != 0 {
        return Err(no_memory(py));
    }
    Ok(())
}

/// Room for one read. The allocator gives fresh pages for a large size, and
/// they are zero already, so nothing here writes to them.
pub(super) fn read_room(py: &PyToken<'_>, size: usize) -> Result<Vec<u8>, u64> {
    if size == 0 {
        return Ok(Vec::new());
    }
    let layout = std::alloc::Layout::array::<u8>(size).map_err(|_| no_memory(py))?;
    let room = unsafe { std::alloc::alloc_zeroed(layout) };
    if room.is_null() {
        return Err(no_memory(py));
    }
    Ok(unsafe { Vec::from_raw_parts(room, size, size) })
}

/// Room for `size` bytes after `data`. A large room is always a new one, because
/// a second use of old room would have to fill it with zeros. An error leaves
/// `data` as it was.
pub(super) fn extend_room(py: &PyToken<'_>, data: &mut Vec<u8>, size: usize) -> Result<(), u64> {
    let start = data.len();
    let whole = start.checked_add(size).ok_or_else(|| no_memory(py))?;
    if size > READ_STEP {
        let mut room = read_room(py, whole)?;
        room[..start].copy_from_slice(data);
        *data = room;
        return Ok(());
    }
    data.try_reserve(size).map_err(|_| no_memory(py))?;
    data.resize(whole, 0);
    Ok(())
}

/// Add bytes to the answer of a read.
pub(super) fn append(py: &PyToken<'_>, output: &mut Vec<u8>, bytes: &[u8]) -> Result<(), u64> {
    output.try_reserve(bytes.len()).map_err(|_| no_memory(py))?;
    output.extend_from_slice(bytes);
    Ok(())
}

/// How many bytes one read of `size` can get. A file or a memory with an end
/// answers itself. A pipe or a device does not know: a read that repeats takes
/// one step, and a read that is the `whole` operation has to offer it all.
pub(super) unsafe fn readable_size(
    py: &PyToken<'_>,
    memory: u64,
    backend: &mut MoltFileBackend,
    size: usize,
    whole: bool,
) -> Result<usize, u64> {
    let rest = match backend {
        MoltFileBackend::Memory(cursor) => {
            let content = cursor.content(unsafe { memory_backend_bytes_from_bits(py, memory) }?);
            return Ok(size.min(content.len().saturating_sub(cursor.pos)));
        }
        _ if size <= READ_STEP => return Ok(size),
        MoltFileBackend::File(file) => file_remaining_bytes_hint(file),
        MoltFileBackend::Text(_) => None,
    };
    Ok(match rest {
        // The file can grow, and some files of the system claim to be empty.
        Some(rest) => size.min(rest.max(READ_STEP)),
        None if whole => size,
        None => READ_STEP,
    })
}

/// Preserve native errno until the consuming IO operation chooses its Clinic
/// outcome. In particular FileIO None and buffered BlockingIOError are distinct.
pub(super) enum BackendWriteError {
    Pending(u64),
    Io(std::io::Error),
}
impl BackendWriteError {
    pub(super) fn raise(self, py: &PyToken<'_>) -> u64 {
        match self {
            Self::Pending(error) => error,
            Self::Io(error) => PathIoError::from_native(error).raise_errno(py, None),
        }
    }
}

pub(super) unsafe fn backend_write_bytes(
    _py: &PyToken<'_>,
    mem_bits: u64,
    backend: &mut MoltFileBackend,
    bytes: &[u8],
) -> Result<usize, BackendWriteError> {
    unsafe {
        match backend {
            MoltFileBackend::File(file) => file.write(bytes).map_err(BackendWriteError::Io),
            MoltFileBackend::Memory(mem) => (|| -> Result<usize, u64> {
                let ptr = memory_backend_ptr_from_bits(_py, mem_bits)?;
                crate::object::buffer_exports::bytearray_require_unexported(_py, ptr)?;
                if mem.emptied {
                    drop_emptied(_py, mem, ptr)?;
                }
                let end = mem.pos.checked_add(bytes.len()).ok_or_else(|| {
                    raise_exception::<u64>(
                        _py,
                        BuiltinExc::OverflowError,
                        "write position exceeds the active address space",
                    )
                })?;
                let new_len = bytearray_len(ptr).max(end);
                crate::object::buffer_exports::bytearray_mutate(_py, ptr, new_len, |data| {
                    data.resize(new_len, 0);
                    data[mem.pos..end].copy_from_slice(bytes);
                })
                .ok_or_else(|| MoltObject::none().bits())?;
                mem.pos = end;
                Ok(bytes.len())
            })()
            .map_err(BackendWriteError::Pending),
            MoltFileBackend::Text(_) => Err(BackendWriteError::Pending(raise_exception::<_>(
                _py,
                BuiltinExc::UnsupportedOperation,
                "binary write on text backend",
            ))),
        }
    }
}

/// Empty the storage of a stream that lost its content. No view exports it.
#[cold]
pub(super) unsafe fn drop_emptied(
    py: &PyToken<'_>,
    memory: &mut MoltMemoryBackend,
    storage: *mut u8,
) -> Result<(), u64> {
    unsafe { crate::object::buffer_exports::bytearray_mutate(py, storage, 0, |data| data.clear()) }
        .ok_or_else(|| MoltObject::none().bits())?;
    memory.emptied = false;
    Ok(())
}

pub(super) unsafe fn backend_flush(
    _py: &PyToken<'_>,
    backend: &mut MoltFileBackend,
) -> Result<(), u64> {
    match backend {
        MoltFileBackend::File(file) => match file.flush() {
            Ok(()) => Ok(()),
            Err(error) => Err(PathIoError::from_native(error).raise_errno(_py, None)),
        },
        MoltFileBackend::Memory(_) | MoltFileBackend::Text(_) => Ok(()),
    }
}

/// Host file positions use errno-based offsets, including the owned CRT fd on
/// Windows. Do not reinterpret a Win32 last-error value as a CRT errno.
pub(super) fn host_file_seek(
    state: &MoltFileState,
    file: &mut std::fs::File,
    from: std::io::SeekFrom,
) -> std::io::Result<u64> {
    let position = host_file_move(state, file, from);
    note_seekable(state, position.as_ref().err());
    position
}

/// Keep the first answer of the host about positions. An error other than
/// ESPIPE says nothing about the file.
fn note_seekable(state: &MoltFileState, error: Option<&std::io::Error>) {
    if state.seekable.get().is_none() && error.is_none_or(is_nonseekable) {
        let _ = state.seekable.set(error.is_none());
    }
}

/// Whether the file has a position. Only the first call asks the host.
pub(super) fn file_seekable(
    state: &MoltFileState,
    file: &mut std::fs::File,
) -> std::io::Result<bool> {
    if let Some(&answer) = state.seekable.get() {
        return Ok(answer);
    }
    match host_file_seek(state, file, std::io::SeekFrom::Current(0)) {
        Ok(_) => Ok(true),
        Err(error) if is_nonseekable(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Where a new stream stands. A stream without positions answers `None`.
pub(super) fn first_position(state: &MoltFileState) -> Option<u64> {
    match state.backend.lock().unwrap().as_mut()? {
        MoltFileBackend::File(file) => {
            host_file_seek(state, file, std::io::SeekFrom::Current(0)).ok()
        }
        MoltFileBackend::Memory(memory) => Some(memory.pos as u64),
        MoltFileBackend::Text(_) => None,
    }
}

fn host_file_move(
    _state: &MoltFileState,
    _file: &mut std::fs::File,
    from: std::io::SeekFrom,
) -> std::io::Result<u64> {
    #[cfg(windows)]
    {
        let (offset, origin) = match from {
            std::io::SeekFrom::Start(offset) => (
                i64::try_from(offset)
                    .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?,
                libc::SEEK_SET,
            ),
            std::io::SeekFrom::Current(offset) => (offset, libc::SEEK_CUR),
            std::io::SeekFrom::End(offset) => (offset, libc::SEEK_END),
        };
        let descriptor = _state
            .crt_fd
            .lock()
            .unwrap()
            .expect("file owns a CRT descriptor");
        let position = unsafe { libc::lseek64(descriptor as libc::c_int, offset, origin) };
        if position < 0 {
            Err(std::io::Error::from_raw_os_error(unsafe {
                *crate::windows_abi::_errno()
            }))
        } else {
            Ok(position as u64)
        }
    }
    #[cfg(not(windows))]
    {
        _file.seek(from)
    }
}

/// A pipe or another stream that has no position.
pub(super) fn is_nonseekable(error: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        error.raw_os_error() == Some(libc::ESPIPE)
    }
    #[cfg(not(windows))]
    {
        error.kind() == ErrorKind::NotSeekable
    }
}

/// The errno of a failed seek. Windows seeks through its C library, whose
/// errors are errno values already.
pub(super) fn seek_error(error: std::io::Error) -> PathIoError {
    #[cfg(windows)]
    if let Some(errno) = error.raw_os_error() {
        return PathIoError::canonical(errno, "");
    }
    PathIoError::from_native(error)
}

/// `lseek`. The operating system judges the origin and the position.
fn host_file_lseek(
    state: &MoltFileState,
    file: &mut std::fs::File,
    offset: i64,
    whence: libc::c_int,
) -> Result<u64, PathIoError> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let position = unsafe { libc::lseek(file.as_raw_fd(), offset as libc::off_t, whence) };
        let position = u64::try_from(position).map_err(|_| std::io::Error::last_os_error());
        note_seekable(state, position.as_ref().err());
        position.map_err(seek_error)
    }
    #[cfg(not(unix))]
    {
        use std::io::SeekFrom;
        let from = match whence {
            0 => u64::try_from(offset).ok().map(SeekFrom::Start),
            1 => Some(SeekFrom::Current(offset)),
            2 => Some(SeekFrom::End(offset)),
            _ => None,
        };
        let from = from.ok_or_else(|| PathIoError::canonical(libc::EINVAL, "Invalid argument"))?;
        host_file_seek(state, file, from).map_err(seek_error)
    }
}

/// The position that `BytesIO.seek` moves to. A position before the start is
/// the start, except from the origin 0. The stream and a buffered layer above
/// it read the same rule.
pub(super) fn memory_target(
    py: &PyToken<'_>,
    position: usize,
    end: usize,
    offset: i64,
    whence: libc::c_int,
) -> Result<usize, u64> {
    let value_error = |message: String| Err(raise_exception(py, BuiltinExc::ValueError, &message));
    let target = match whence {
        0 if offset < 0 => return value_error(format!("negative seek value {offset}")),
        0 => i128::from(offset),
        1 => position as i128 + i128::from(offset),
        2 => end as i128 + i128::from(offset),
        _ => {
            return value_error(format!("invalid whence ({whence}, should be 0, 1 or 2)"));
        }
    };
    isize::try_from(target.max(0))
        .map(|target| target as usize)
        .map_err(|_| raise_exception(py, BuiltinExc::OverflowError, "new position too large"))
}

/// Move the position of a file of the host or of the virtual file system, or of
/// a memory stream. A buffered `handle` then knows where its raw stream stands.
pub(super) unsafe fn backend_seek(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
    offset: i64,
    whence: libc::c_int,
) -> Result<u64, u64> {
    let position = match backend {
        MoltFileBackend::File(file) => {
            let state = file_handle_physical_state(py, handle)?;
            host_file_lseek(state, file, offset, whence)
                .map_err(|error| error.raise_errno(py, None))?
        }
        MoltFileBackend::Memory(memory) => {
            let end = memory
                .content(unsafe { memory_backend_bytes(py, handle) }?)
                .len();
            memory.pos = memory_target(py, memory.pos, end, offset, whence)?;
            memory.pos as u64
        }
        MoltFileBackend::Text(_) => {
            let message = "seek on text backend";
            return Err(raise_exception(
                py,
                BuiltinExc::UnsupportedOperation,
                message,
            ));
        }
    };
    raw_stands_at(handle, position as i64);
    Ok(position)
}

/// Ask for the position. A buffered `handle` then knows where its raw stream
/// stands.
pub(super) unsafe fn backend_tell(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
) -> Result<u64, u64> {
    let position = match backend {
        MoltFileBackend::File(file) => {
            let state = file_handle_physical_state(py, handle)?;
            host_file_seek(state, file, std::io::SeekFrom::Current(0))
                .map_err(|error| seek_error(error).raise_errno(py, None))?
        }
        MoltFileBackend::Memory(memory) => memory.pos as u64,
        MoltFileBackend::Text(_) => {
            let message = "tell on text backend";
            return Err(raise_exception(
                py,
                BuiltinExc::UnsupportedOperation,
                message,
            ));
        }
    };
    raw_stands_at(handle, position as i64);
    Ok(position)
}

/// `BytesIO.truncate` to `size`. It never makes the stream longer. The stream
/// and a buffered layer above it read the same rule.
pub(super) unsafe fn memory_truncate_to(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    memory: &mut MoltMemoryBackend,
    size: i64,
) -> Result<(), u64> {
    let ptr = unsafe { memory_backend_ptr_from_bits(py, memory_backend_bits(handle)) }?;
    unsafe { crate::object::buffer_exports::bytearray_require_unexported(py, ptr) }?;
    let Ok(length) = usize::try_from(size) else {
        let message = format!("negative size value {size}");
        return Err(raise_exception(py, BuiltinExc::ValueError, &message));
    };
    if memory.emptied {
        unsafe { drop_emptied(py, memory, ptr) }?;
    }
    if length < unsafe { memory_backend_bytes(py, handle) }?.len() {
        unsafe {
            crate::object::buffer_exports::bytearray_mutate(py, ptr, length, |data| {
                data.resize(length, 0)
            })
        }
        .ok_or_else(|| MoltObject::none().bits())?;
    }
    Ok(())
}

pub(super) unsafe fn backend_truncate(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
    size: i64,
) -> Result<(), u64> {
    match backend {
        MoltFileBackend::File(file) => u64::try_from(size)
            .map_err(|_| PathIoError::canonical(libc::EINVAL, "Invalid argument"))
            .and_then(|size| file.set_len(size).map_err(PathIoError::from_native))
            .map_err(|error| error.raise_errno(py, None)),
        MoltFileBackend::Memory(memory) => unsafe { memory_truncate_to(py, handle, memory, size) },
        MoltFileBackend::Text(_) => Err(raise_exception::<_>(
            py,
            BuiltinExc::UnsupportedOperation,
            "truncate on text backend",
        )),
    }
}

pub(super) fn clear_read_buffer(handle: &mut MoltFileHandle) {
    handle.read_buf.clear();
    handle.read_pos = 0;
}

pub(super) fn clear_write_buffer(handle: &mut MoltFileHandle) {
    handle.write_buf.clear();
    handle.write_start = 0;
}

pub(super) fn unread_bytes(handle: &MoltFileHandle) -> usize {
    handle.read_buf.len().saturating_sub(handle.read_pos)
}

/// Give the unread bytes back, so that the raw stream stands at the position of
/// `handle`. A stream that reads and writes does this before each read of its
/// raw stream, also without unread bytes: that is how CPython's one learns that
/// a program moved the raw stream. A stream that only reads never asks.
pub(super) unsafe fn rewind_read_buffer(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
) -> Result<(), u64> {
    let unread = unread_bytes(handle);
    clear_read_buffer(handle);
    if unread == 0 && !(handle.readable && handle.writable && handle.buffer_size > 0) {
        return Ok(());
    }
    if let MoltFileBackend::Memory(memory) = backend {
        memory.pos = memory.pos.saturating_sub(unread);
        raw_stands_at(handle, memory.pos as i64);
        return Ok(());
    }
    unsafe { backend_seek(py, handle, backend, -(unread as i64), 1) }.map(|_| ())
}

pub(super) unsafe fn flush_write_buffer(
    _py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
) -> Result<(), u64> {
    unsafe {
        if handle.write_start == handle.write_buf.len() {
            clear_write_buffer(handle);
            return Ok(());
        }
        // Move the existing allocation, never clone pending bytes. Failed
        // partial writes preserve an offset instead of shifting on each retry.
        let mut bytes = std::mem::take(&mut handle.write_buf);
        let mut written = handle.write_start;
        let mut result = Ok(());
        while written < bytes.len() {
            match backend_write_bytes(_py, memory_backend_bits(handle), backend, &bytes[written..])
            {
                Ok(0) => {
                    result = Err(raise_exception::<u64>(
                        _py,
                        BuiltinExc::OSError,
                        "write failed",
                    ));
                    break;
                }
                Ok(count) => {
                    raw_moved(handle, count);
                    written += count;
                }
                Err(error) => {
                    result = Err(error.raise(_py));
                    break;
                }
            }
        }
        if written == bytes.len() {
            bytes.clear();
            written = 0;
        }
        handle.write_buf = bytes;
        handle.write_start = written;
        result?;
        backend_flush(_py, backend)
    }
}

/// The answer of a read; `None` is a raw file that has no data now.
pub(super) type ReadAnswer = Result<Option<Vec<u8>>, u64>;

/// `readall` of the file, after the bytes that the stream already holds.
fn read_to_end(py: &PyToken<'_>, file: &mut std::fs::File, mut output: Vec<u8>) -> ReadAnswer {
    match file.read_to_end(&mut output) {
        Ok(_) => Ok(Some(output)),
        Err(error) if error.kind() == ErrorKind::OutOfMemory => Err(no_memory(py)),
        Err(error) if error.kind() == ErrorKind::WouldBlock => {
            Ok((!output.is_empty()).then_some(output))
        }
        Err(error) => Err(BackendReadError::Io(error).raise(py)),
    }
}

/// `read` of a stream without a buffer, a `FileIO` or a `BytesIO`: one read.
unsafe fn unbuffered_read_bytes(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
    size: Option<usize>,
) -> ReadAnswer {
    let memory = unsafe { memory_backend_bits(handle) };
    let size = match (&mut *backend, size) {
        (MoltFileBackend::File(file), None) => return read_to_end(py, file, Vec::new()),
        (MoltFileBackend::File(_), Some(size)) => {
            // `_PY_READ_MAX`: the most that one system call takes there.
            if cfg!(any(windows, target_vendor = "apple")) {
                size.min(i32::MAX as usize)
            } else {
                require_size(py, size)?;
                size
            }
        }
        (_, size) => size.unwrap_or(usize::MAX),
    };
    let size = unsafe { readable_size(py, memory, backend, size, true) }?;
    let mut output = read_room(py, size)?;
    match unsafe { backend_read_bytes(py, memory, backend, output.as_mut_ptr(), size) } {
        Ok(count) => {
            raw_moved(handle, count);
            output.truncate(count);
            Ok(Some(output))
        }
        Err(BackendReadError::Io(error)) if error.kind() == ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error.raise(py)),
    }
}

pub(super) unsafe fn buffered_read_bytes(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
    size: Option<usize>,
) -> ReadAnswer {
    if handle.buffer_size == 0 {
        return unsafe { unbuffered_read_bytes(py, handle, backend, size) };
    }
    if let Some(size) = size.filter(|&size| size > unread_bytes(handle)) {
        require_size(py, size)?;
    }
    if !handle.write_buf.is_empty() {
        unsafe { flush_write_buffer(py, handle, backend) }?;
    }
    let mut output = Vec::new();
    let limit = size.unwrap_or(usize::MAX);
    let mut rewound = false;
    while output.len() < limit {
        let unread = unread_bytes(handle);
        if unread > 0 {
            let start = handle.read_pos;
            let end = start + unread.min(limit - output.len());
            append(py, &mut output, &handle.read_buf[start..end])?;
            handle.read_pos = end;
            if end == handle.read_buf.len() {
                clear_read_buffer(handle);
            }
            continue;
        }
        if !rewound {
            unsafe { rewind_read_buffer(py, handle, backend) }?;
            rewound = true;
        }
        if size.is_none()
            && let MoltFileBackend::File(file) = backend
        {
            // CPython calls `raw.readall()` here, and does not count it.
            return read_to_end(py, file, output);
        }
        if unsafe { fill_read_buffer(py, handle, backend) }? == 0 {
            break;
        }
    }
    Ok(Some(output))
}

/// `_buffered_readinto_generic`, and the one read of a stream with no buffer.
/// `once` stops after one read of the raw stream.
pub(super) unsafe fn buffered_read_into(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
    target: &crate::object::buffer_exports::ScopedWritableBuffer<'_, '_>,
    once: bool,
) -> Result<usize, u64> {
    unsafe {
        if !handle.write_buf.is_empty() {
            flush_write_buffer(py, handle, backend)?;
        }
        let take = |handle: &mut MoltFileHandle, written: usize| {
            let count = unread_bytes(handle).min(target.len() - written);
            let source = handle.read_buf.as_ptr().add(handle.read_pos);
            std::ptr::copy(source, target.as_mut_ptr().add(written), count);
            handle.read_pos += count;
            count
        };
        let mut written = take(handle, 0);
        if written == target.len() {
            return Ok(written);
        }
        rewind_read_buffer(py, handle, backend)?;
        let size = handle.buffer_size.max(0) as usize;
        while written < target.len() {
            let remaining = target.len() - written;
            let count = if remaining > size {
                let destination = target.as_mut_ptr().add(written);
                raw_read_bytes(py, handle, backend, destination, remaining)?
            } else if once && written != 0 {
                break;
            } else {
                fill_read_buffer(py, handle, backend)?;
                take(handle, written)
            };
            written += count;
            if count == 0 || once || size == 0 {
                break;
            }
        }
        Ok(written)
    }
}

pub(super) unsafe fn file_read1_bytes(
    py: &PyToken<'_>,
    handle: &mut MoltFileHandle,
    backend: &mut MoltFileBackend,
    size: Option<usize>,
) -> ReadAnswer {
    if handle.buffer_size == 0 {
        return unsafe { unbuffered_read_bytes(py, handle, backend, size) };
    }
    let size = size.unwrap_or(handle.buffer_size as usize);
    let unread = unread_bytes(handle);
    if unread == 0 {
        require_size(py, size)?;
    }
    if !handle.write_buf.is_empty() {
        unsafe { flush_write_buffer(py, handle, backend) }?;
    }
    if unread > 0 {
        let start = handle.read_pos;
        let end = start + size.min(unread);
        let mut output = Vec::new();
        append(py, &mut output, &handle.read_buf[start..end])?;
        handle.read_pos = end;
        if end == handle.read_buf.len() {
            clear_read_buffer(handle);
        }
        return Ok(Some(output));
    }
    unsafe { rewind_read_buffer(py, handle, backend) }?;
    let memory = unsafe { memory_backend_bits(handle) };
    let size = unsafe { readable_size(py, memory, backend, size, true) }?;
    let mut output = read_room(py, size)?;
    let count = unsafe { raw_read_bytes(py, handle, backend, output.as_mut_ptr(), size) }?;
    output.truncate(count);
    Ok(Some(output))
}
