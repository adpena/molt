use super::*;
use crate::BuiltinExc;
use crate::object::native_instance::{self, NativePayload};
use crate::runtime_flags::{self, RuntimeFlag};
use molt_stdlib_text::codec_registry::{EncodingKind, normalize_encoding};

pub(super) type VfsWritebackEntry = (Arc<dyn crate::vfs::VfsBackend>, String);

pub(super) fn vfs_writeback_register(
    _py: &PyToken<'_>,
    state: &Arc<MoltFileState>,
    entry: VfsWritebackEntry,
) {
    let key = Arc::as_ptr(state) as usize;
    runtime_state(_py)
        .io
        .vfs_writebacks
        .lock()
        .unwrap()
        .insert(key, entry);
}

pub(super) fn vfs_writeback_take(
    _py: &PyToken<'_>,
    state: &Arc<MoltFileState>,
) -> Option<VfsWritebackEntry> {
    let key = Arc::as_ptr(state) as usize;
    runtime_state(_py)
        .io
        .vfs_writebacks
        .lock()
        .unwrap()
        .remove(&key)
}

pub(super) fn resolve_file_handle_ptr(
    _py: &PyToken<'_>,
    obj_bits: u64,
) -> Result<*mut MoltFileHandle, u64> {
    let obj = obj_from_bits(obj_bits);
    if let Some(ptr) = obj.as_ptr()
        && unsafe { object_type_id(ptr) } == TYPE_ID_FILE_HANDLE
    {
        let handle_ptr = unsafe { file_handle_ptr(ptr) };
        if handle_ptr.is_null() {
            return Err(raise_exception::<_>(
                _py,
                BuiltinExc::RuntimeError,
                "file handle missing",
            ));
        }
        return Ok(handle_ptr);
    }
    let name_bits = crate::NameId::PrivateHandle.bits(_py);
    let result = crate::lookup_attribute(_py, obj_bits, name_bits)
        .into_result()
        .map_err(|()| MoltObject::none().bits())?;
    if let Some(attr_bits) = result {
        let mut resolved = None;
        if let Some(attr_ptr) = obj_from_bits(attr_bits).as_ptr()
            && unsafe { object_type_id(attr_ptr) } == TYPE_ID_FILE_HANDLE
        {
            let handle_ptr = unsafe { file_handle_ptr(attr_ptr) };
            if !handle_ptr.is_null() {
                resolved = Some(handle_ptr);
            }
        }
        dec_ref_bits(_py, attr_bits);
        if let Some(handle_ptr) = resolved {
            return Ok(handle_ptr);
        }
    }
    Err(raise_exception::<_>(
        _py,
        BuiltinExc::TypeError,
        "expected file handle",
    ))
}

pub(super) fn initial_text_bom_written(
    state: &MoltFileState,
    buffer_bits: u64,
    writable: bool,
    encoding: Option<&str>,
) -> bool {
    // CPython initializes a seekable text encoder at the buffer's logical
    // position; nonseekable streams retain the initial encoder state. Only
    // BOM-bearing writable text needs this observation.
    if writable
        && matches!(
            encoding.and_then(normalize_encoding),
            Some(EncodingKind::Utf8Sig | EncodingKind::Utf16 | EncodingKind::Utf32)
        )
    {
        let position = match state.backend.lock().unwrap().as_mut() {
            Some(MoltFileBackend::File(file)) => {
                host_file_seek(state, file, std::io::SeekFrom::Current(0)).ok()
            }
            Some(MoltFileBackend::Memory(mem)) => Some(mem.pos as u64),
            Some(MoltFileBackend::Text(_)) | None => None,
        };
        position.is_some_and(|position| {
            let mut logical = i128::from(position);
            if let Some(buffer) = obj_from_bits(buffer_bits).as_ptr() {
                unsafe {
                    if object_type_id(buffer) == TYPE_ID_FILE_HANDLE {
                        let buffer = file_handle_ptr(buffer);
                        if !buffer.is_null() {
                            logical +=
                                (*buffer).write_buf.len() as i128 - unread_bytes(&*buffer) as i128;
                        }
                    }
                }
            }
            logical != 0
        })
    } else {
        false
    }
}

/// The native state of one stream. It owns the name, buffer and memory edges.
#[allow(clippy::too_many_arguments)]
fn file_handle(
    _py: &PyToken<'_>,
    state: Option<Arc<MoltFileState>>,
    readable: bool,
    writable: bool,
    text: bool,
    closefd: bool,
    owns_fd: bool,
    line_buffering: bool,
    write_through: bool,
    buffer_size: i64,
    name_bits: u64,
    mode: String,
    encoding: Option<String>,
    encoding_original: Option<String>,
    errors: Option<String>,
    newline: Option<String>,
    buffer_bits: u64,
    mem_bits: u64,
) -> MoltFileHandle {
    let text_bom_written = text
        && state.as_ref().is_some_and(|state| {
            initial_text_bom_written(state, buffer_bits, writable, encoding.as_deref())
        });
    let attachment = if state.is_some() {
        crate::object::FileAttachment::Attached
    } else {
        crate::object::FileAttachment::Uninitialized
    };
    let handle = MoltFileHandle {
        buffered_operation: None,
        buffered_raw_position: None,
        dict_bits: 0,
        state,
        readable,
        writable,
        text,
        closefd,
        owns_fd,
        closed: false,
        attachment,
        line_buffering,
        write_through,
        buffer_size,
        name_bits,
        mode,
        encoding,
        encoding_original,
        text_bom_seen: false,
        text_bom_written,
        errors,
        newline,
        buffer_bits,
        pending_byte: None,
        text_pending_bytes: Vec::new(),
        text_pending_text: Vec::new(),
        mem_bits,
        read_buf: Vec::new(),
        read_pos: 0,
        write_buf: Vec::new(),
        write_start: 0,
        newlines: 0,
    };
    if name_bits != 0 {
        inc_ref_bits(_py, name_bits);
    }
    if buffer_bits != 0 {
        inc_ref_bits(_py, buffer_bits);
    }
    if mem_bits != 0 {
        inc_ref_bits(_py, mem_bits);
    }
    handle
}

#[allow(clippy::too_many_arguments)]
pub(super) fn alloc_file_handle_with_state(
    _py: &PyToken<'_>,
    state: Option<Arc<MoltFileState>>,
    readable: bool,
    writable: bool,
    text: bool,
    closefd: bool,
    owns_fd: bool,
    line_buffering: bool,
    write_through: bool,
    buffer_size: i64,
    class_bits: u64,
    name_bits: u64,
    mode: String,
    encoding: Option<String>,
    encoding_original: Option<String>,
    errors: Option<String>,
    newline: Option<String>,
    buffer_bits: u64,
    mem_bits: u64,
) -> *mut u8 {
    let ptr = unsafe {
        native_instance::alloc_unpublished(_py, class_bits, NativePayload::FileHandle, 0)
    };
    if ptr.is_null() {
        return ptr;
    }
    let initialized = state.is_some();
    let handle = Box::new(file_handle(
        _py,
        state,
        readable,
        writable,
        text,
        closefd,
        owns_fd,
        line_buffering,
        write_through,
        buffer_size,
        name_bits,
        mode,
        encoding,
        encoding_original,
        errors,
        newline,
        buffer_bits,
        mem_bits,
    ));
    let handle_ptr = Box::into_raw(handle);
    unsafe {
        *(ptr as *mut *mut MoltFileHandle) = handle_ptr;
        let ptr = native_instance::prepare_publication(_py, ptr, class_bits);
        if ptr.is_null() {
            return ptr;
        }
        // An initializer has yet to run on a stream with no state.
        if initialized && !super::attributes::io_initialize_dictionary_members(_py, ptr) {
            dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
            return std::ptr::null_mut();
        }
        crate::object::gc::gc_publish_initialized(_py, ptr);
    }
    ptr
}

/// The text layer of a `TextIOWrapper`.
pub(super) struct TextLayer {
    pub(super) encoding: String,
    pub(super) encoding_original: String,
    pub(super) errors: String,
    pub(super) newline: Option<String>,
    pub(super) line_buffering: bool,
    pub(super) write_through: bool,
}

/// Attach the wrapper at `pointer` to the physical stream of `source`. The
/// instance dictionary stays; every other field starts anew, as each run of
/// the initializer does in CPython. Pending data is dropped, not flushed.
pub(super) unsafe fn bind_physical_stream(
    py: &PyToken<'_>,
    pointer: *mut u8,
    source: *mut MoltFileHandle,
    source_bits: u64,
    buffer_size: i64,
    text: Option<TextLayer>,
) -> Result<(), u64> {
    let mut fresh = {
        let source = unsafe { &*source };
        let state = Arc::clone(file_handle_physical_state(py, source)?);
        let is_text = text.is_some();
        let (encoding, encoding_original, errors, newline, line_buffering, write_through) =
            match text {
                Some(text) => (
                    Some(text.encoding),
                    Some(text.encoding_original),
                    Some(text.errors),
                    text.newline,
                    text.line_buffering,
                    text.write_through,
                ),
                None => (None, None, None, None, false, false),
            };
        file_handle(
            py,
            Some(state),
            source.readable,
            source.writable,
            is_text,
            source.closefd,
            source.owns_fd,
            line_buffering,
            write_through,
            buffer_size,
            source.name_bits,
            source.mode.clone(),
            encoding,
            encoding_original,
            errors,
            newline,
            source_bits,
            source.mem_bits,
        )
    };
    let previous = unsafe {
        let handle = &mut *file_handle_ptr(pointer);
        fresh.dict_bits = std::mem::take(&mut handle.dict_bits);
        std::mem::replace(handle, fresh)
    };
    for bits in [previous.name_bits, previous.buffer_bits, previous.mem_bits] {
        if bits != 0 {
            dec_ref_bits(py, bits);
        }
    }
    Ok(())
}

pub(super) fn file_handle_mode(handle: &MoltFileHandle) -> &str {
    if handle.text {
        return &handle.mode;
    }
    if handle.mode.contains('x') {
        if handle.readable { "xb+" } else { "xb" }
    } else if handle.mode.contains('a') {
        if handle.readable { "ab+" } else { "ab" }
    } else if handle.writable && handle.readable {
        "rb+"
    } else if handle.writable {
        "wb"
    } else {
        "rb"
    }
}

/// Return one owned reference to the buffered stream's actual raw owner.
/// Native opens materialize it only when Python observes it; explicit Buffered*
/// construction already retains the exact supplied raw object in buffer_bits.
pub(super) unsafe fn file_handle_raw_bits(py: &PyToken<'_>, object: *mut u8) -> Option<u64> {
    unsafe {
        let pointer = file_handle_ptr(object);
        if pointer.is_null() {
            return None;
        }
        let (state, readable, writable, closefd, name, mode, memory) = {
            let handle = &*pointer;
            if handle.attachment == crate::object::FileAttachment::Detached {
                return Some(MoltObject::none().bits());
            }
            if handle.buffer_bits != 0 && !obj_from_bits(handle.buffer_bits).is_none() {
                inc_ref_bits(py, handle.buffer_bits);
                return Some(handle.buffer_bits);
            }
            if handle.attachment == crate::object::FileAttachment::Uninitialized {
                return Some(MoltObject::none().bits());
            }
            (
                Arc::clone(match file_handle_physical_state(py, handle) {
                    Ok(state) => state,
                    Err(error) => return Some(error),
                }),
                handle.readable,
                handle.writable,
                handle.closefd,
                handle.name_bits,
                file_handle_mode(handle).to_owned(),
                handle.mem_bits,
            )
        };
        let raw = alloc_file_handle_with_state(
            py,
            Some(state),
            readable,
            writable,
            false,
            closefd,
            false,
            false,
            false,
            0,
            builtin_classes(py).file_io,
            name,
            mode,
            None,
            None,
            None,
            None,
            0,
            memory,
        );
        if raw.is_null() {
            return None;
        }
        let bits = MoltObject::from_ptr(raw).bits();
        // Allocation failure above retires only a non-owning projection and must
        // leave the live buffered owner usable. Publish before enabling close.
        let handle = &mut *pointer;
        if handle.buffer_bits != 0 && !obj_from_bits(handle.buffer_bits).is_none() {
            let existing = handle.buffer_bits;
            inc_ref_bits(py, existing);
            dec_ref_bits(py, bits);
            return Some(existing);
        }
        handle.buffer_bits = bits;
        (*file_handle_ptr(raw)).owns_fd = handle.owns_fd;
        inc_ref_bits(py, bits);
        Some(bits)
    }
}

pub(crate) fn file_handle_close_ptr(ptr: *mut u8) -> bool {
    if ptr.is_null() {
        return false;
    }
    unsafe {
        let handle_ptr = file_handle_ptr(ptr);
        file_handle_close_detached(handle_ptr, ptr as usize)
    }
}

pub(crate) unsafe fn file_handle_close_detached(
    handle_ptr: *mut crate::object::MoltFileHandle,
    identity: usize,
) -> bool {
    unsafe {
        let debug_close = runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_FILE_CLOSE);
        let Some(handle) = handle_ptr.as_mut() else {
            return false;
        };
        if handle.closed {
            return false;
        }
        handle.closed = true;
        if !handle.owns_fd {
            return false;
        }
        let Some(backend_state) = handle.state.as_ref().cloned() else {
            return false;
        };
        let mut guard = backend_state.backend.lock().unwrap();
        let had_backend = guard.take().is_some();
        if debug_close {
            eprintln!(
                "molt file_handle_close ptr=0x{:x} closefd={} owns_fd={} had_backend={}",
                identity, handle.closefd, handle.owns_fd, had_backend
            );
        }
        #[cfg(windows)]
        if had_backend {
            let mut fd_guard = backend_state.crt_fd.lock().unwrap();
            if let Some(fd) = fd_guard.take() {
                libc::close(fd as libc::c_int);
            }
        }
        had_backend
    }
}

pub(crate) fn file_handle_detached_message(handle: &MoltFileHandle) -> &'static str {
    if handle.text {
        "underlying buffer has been detached"
    } else {
        "raw stream has been detached"
    }
}

pub(crate) fn file_handle_require_attached(
    _py: &PyToken<'_>,
    handle: &MoltFileHandle,
) -> Result<(), u64> {
    if handle.attachment == crate::object::FileAttachment::Uninitialized {
        return Err(raise_exception::<u64>(
            _py,
            BuiltinExc::ValueError,
            "I/O operation on uninitialized object",
        ));
    }
    if handle.attachment == crate::object::FileAttachment::Detached {
        Err(raise_exception::<u64>(
            _py,
            BuiltinExc::ValueError,
            file_handle_detached_message(handle),
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn file_handle_is_closed(mut handle: &MoltFileHandle) -> bool {
    // Fresh wrapper and lazy-raw publication form an acyclic native owner
    // chain; detach only removes an edge. A host-owned leaf can close logically
    // while its shared backend stays alive. Read that existing owner directly
    // rather than cache a second closed fact in every enclosing wrapper.
    loop {
        if handle.closed {
            return true;
        }
        let child = obj_from_bits(handle.buffer_bits).as_ptr();
        let Some(child) =
            child.filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_FILE_HANDLE })
        else {
            break;
        };
        let child = unsafe { file_handle_ptr(child) };
        if child.is_null() {
            break;
        }
        handle = unsafe { &*child };
    }
    handle
        .state
        .as_ref()
        .is_none_or(|state| state.backend.lock().unwrap().is_none())
}

/// A physical operation must not reinterpret Python raw-stream state as storage.
pub(super) fn file_handle_physical_state<'a>(
    py: &PyToken<'_>,
    handle: &'a MoltFileHandle,
) -> Result<&'a Arc<MoltFileState>, u64> {
    handle.state.as_ref().ok_or_else(|| {
        raise_exception::<u64>(
            py,
            BuiltinExc::UnsupportedOperation,
            "operation requires a physical IO backend",
        )
    })
}
