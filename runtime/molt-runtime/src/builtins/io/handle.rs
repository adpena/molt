use super::*;
use crate::object::native_instance::{self, NativePayload};
use crate::object::{StreamBacking, StreamLifecycle};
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

/// The storage of a stream that has no descriptor.
pub(super) fn memory_state(backend: MoltFileBackend) -> Arc<MoltFileState> {
    Arc::new(MoltFileState {
        backend: Mutex::new(Some(backend)),
        #[cfg(windows)]
        crt_fd: Mutex::new(None),
        host_descriptor: false,
        seekable: Default::default(),
    })
}

/// The native state of one stream. It owns the name, buffer and memory edges.
#[allow(clippy::too_many_arguments)]
pub(super) fn file_handle(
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
    let opened = state.is_some();
    // A stream above a native one has no second owner of the resource.
    let above_native = obj_from_bits(buffer_bits)
        .as_ptr()
        .is_some_and(|stream| unsafe { object_type_id(stream) == TYPE_ID_FILE_HANDLE });
    let backing = match state {
        None => StreamBacking::None,
        Some(_) if above_native => StreamBacking::Child,
        Some(state) => StreamBacking::Owned(state),
    };
    let mut handle = MoltFileHandle {
        buffered_operation: None,
        buffered_raw_position: None,
        dict_bits: 0,
        backing,
        readable,
        writable,
        text,
        closefd,
        owns_fd,
        lifecycle: StreamLifecycle::Uninitialized,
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
    if opened {
        super::lifecycle::enter(&mut handle, StreamLifecycle::Open).release(_py);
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

/// The text layer of a `TextIOWrapper`. Its buffer states what it can do.
pub(super) struct TextLayer {
    pub(super) readable: bool,
    pub(super) writable: bool,
    pub(super) encoding: Option<String>,
    pub(super) encoding_original: Option<String>,
    pub(super) errors: Option<String>,
    pub(super) newline: Option<String>,
    pub(super) line_buffering: bool,
    pub(super) write_through: bool,
}

/// Give the stream at `pointer` a new state. The instance dictionary stays;
/// every other field starts anew, as each run of an initializer does in
/// CPython. Pending data is dropped, not flushed.
pub(super) unsafe fn replace(py: &PyToken<'_>, pointer: *mut u8, mut fresh: MoltFileHandle) {
    let previous = unsafe {
        let handle = &mut *file_handle_ptr(pointer);
        fresh.dict_bits = std::mem::take(&mut handle.dict_bits);
        std::mem::replace(handle, fresh)
    };
    if let (StreamBacking::Owned(before), StreamBacking::Owned(state)) =
        (&previous.backing, unsafe {
            &(*file_handle_ptr(pointer)).backing
        })
        && let Some(&answer) = before.seekable.get()
    {
        let _ = state.seekable.set(answer);
    }
    for bits in [previous.name_bits, previous.buffer_bits, previous.mem_bits] {
        if bits != 0 {
            dec_ref_bits(py, bits);
        }
    }
}

/// Open the wrapper at `pointer` above the physical stream of `source`.
pub(super) unsafe fn bind_physical_stream(
    py: &PyToken<'_>,
    pointer: *mut u8,
    source: *mut MoltFileHandle,
    source_bits: u64,
    buffer_size: i64,
    text: Option<TextLayer>,
) -> Result<(), u64> {
    let fresh = {
        let source = unsafe { &*source };
        let state = Arc::clone(file_handle_physical_state(py, source)?);
        let is_text = text.is_some();
        let text = text.unwrap_or(TextLayer {
            readable: source.readable,
            writable: source.writable,
            encoding: None,
            encoding_original: None,
            errors: None,
            newline: None,
            line_buffering: false,
            write_through: false,
        });
        file_handle(
            py,
            Some(state),
            text.readable,
            text.writable,
            is_text,
            source.closefd,
            source.owns_fd,
            text.line_buffering,
            text.write_through,
            buffer_size,
            source.name_bits,
            source.mode.clone(),
            text.encoding,
            text.encoding_original,
            text.errors,
            text.newline,
            source_bits,
            0,
        )
    };
    unsafe { replace(py, pointer, fresh) };
    Ok(())
}

pub(super) fn file_handle_mode<'a>(py: &PyToken<'_>, handle: &'a MoltFileHandle) -> &'a str {
    if handle.text {
        return &handle.mode;
    }
    if handle.mode.contains('x') {
        if handle.readable { "xb+" } else { "xb" }
    } else if handle.mode.contains('a') {
        if handle.readable { "ab+" } else { "ab" }
    } else if handle.writable && handle.readable {
        // From 3.15 a stream remembers that it truncated its file.
        if handle.mode.contains('w') && crate::object::ops_sys::runtime_target_at_least(py, 3, 15) {
            "wb+"
        } else {
            "rb+"
        }
    } else if handle.readable {
        "rb"
    } else {
        "wb"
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
            if handle.buffer_bits != 0 && !obj_from_bits(handle.buffer_bits).is_none() {
                inc_ref_bits(py, handle.buffer_bits);
                return Some(handle.buffer_bits);
            }
            if matches!(
                handle.lifecycle,
                StreamLifecycle::Uninitialized | StreamLifecycle::Detached
            ) {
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
                file_handle_mode(py, handle).to_owned(),
                handle.mem_bits,
            )
        };
        // CPython asks for the position when `open` puts a buffer above a raw
        // stream. This one asks before a program can move the raw stream.
        if let Some(MoltFileBackend::File(file)) = state.backend.lock().unwrap().as_mut() {
            let _ = super::buffer::file_seekable(&state, file);
        }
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
        // The raw stream is the one owner of the resource from here.
        handle.backing = StreamBacking::Child;
        let memory = std::mem::replace(&mut handle.mem_bits, 0);
        (*file_handle_ptr(raw)).owns_fd = handle.owns_fd;
        // A program can now put its own methods on the raw stream.
        if StreamClass::of_stream(py, object) == Some(StreamClass::BufferedRandom) {
            buffered::guard(handle);
        }
        let closed = handle.lifecycle == StreamLifecycle::Closed;
        inc_ref_bits(py, bits);
        dec_ref_bits(py, memory);
        if closed {
            super::write::mark_base_closed(py, bits);
        }
        Some(bits)
    }
}
