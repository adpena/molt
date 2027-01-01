use super::*;
use crate::object::native_instance::{self, NativePayload};
use crate::object::{StreamBacking, StreamLifecycle};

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
    closefd: bool,
    owns_fd: bool,
    buffer_size: i64,
    name_bits: u64,
    mode: String,
    buffer_bits: u64,
    mem_bits: u64,
) -> MoltFileHandle {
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
        buffered_raw_position: 0,
        buffered_starts: 0,
        dict_bits: 0,
        backing,
        readable,
        writable,
        closefd,
        owns_fd,
        lifecycle: StreamLifecycle::Uninitialized,
        finalizing: false,
        buffer_size,
        name_bits,
        mode,
        buffer_bits,
        layer: None,
        mem_bits,
        read_buf: Vec::new(),
        read_pos: 0,
        write_buf: Vec::new(),
        write_start: 0,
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

/// The state of a `TextIOWrapper` above `buffer_bits`. It has no storage. Its
/// initializer has run when the layer has its settings.
pub(super) fn text_handle(
    py: &PyToken<'_>,
    layer: TextLayer,
    mode: String,
    buffer_bits: u64,
) -> MoltFileHandle {
    let ready = layer.is_ready();
    let none = MoltObject::none().bits();
    let mut handle = file_handle(
        py,
        None,
        false,
        false,
        false,
        false,
        0,
        none,
        mode,
        buffer_bits,
        0,
    );
    handle.layer = Some(Box::new(layer));
    if ready {
        super::lifecycle::enter(&mut handle, StreamLifecycle::Open).release(py);
    }
    handle
}

/// A new stream object of `class_bits` with the state that `make` gives.
pub(super) fn alloc_stream(
    _py: &PyToken<'_>,
    class_bits: u64,
    make: impl FnOnce() -> MoltFileHandle,
) -> *mut u8 {
    let ptr = unsafe {
        native_instance::alloc_unpublished(_py, class_bits, NativePayload::FileHandle, 0)
    };
    if ptr.is_null() {
        return ptr;
    }
    let handle = Box::new(make());
    // An initializer has yet to run on a stream with no state.
    let initialized = handle.lifecycle == StreamLifecycle::Open;
    let handle_ptr = Box::into_raw(handle);
    unsafe {
        *(ptr as *mut *mut MoltFileHandle) = handle_ptr;
        let ptr = native_instance::prepare_publication(_py, ptr, class_bits);
        if ptr.is_null() {
            return ptr;
        }
        if initialized && !super::attributes::io_initialize_dictionary_members(_py, ptr) {
            dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
            return std::ptr::null_mut();
        }
        crate::object::gc::gc_publish_initialized(_py, ptr);
    }
    ptr
}

/// Give the stream at `pointer` a new state. The instance dictionary, the
/// position of the raw stream, the count of starts and `_finalizing` stay. Every
/// other field starts anew, as each run of an initializer does in CPython. Pending data is dropped, not flushed.
pub(super) unsafe fn replace(py: &PyToken<'_>, pointer: *mut u8, mut fresh: MoltFileHandle) {
    let previous = unsafe {
        let handle = &mut *file_handle_ptr(pointer);
        fresh.dict_bits = std::mem::take(&mut handle.dict_bits);
        fresh.buffered_raw_position = handle.buffered_raw_position;
        fresh.buffered_starts = handle.buffered_starts;
        fresh.finalizing = handle.finalizing;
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
) -> Result<(), u64> {
    let fresh = {
        let source = unsafe { &*source };
        let state = Arc::clone(file_handle_physical_state(py, source)?);
        file_handle(
            py,
            Some(state),
            source.readable,
            source.writable,
            source.closefd,
            source.owns_fd,
            buffer_size,
            source.name_bits,
            source.mode.clone(),
            source_bits,
            0,
        )
    };
    unsafe { replace(py, pointer, fresh) };
    Ok(())
}

pub(super) fn file_handle_mode<'a>(py: &PyToken<'_>, handle: &'a MoltFileHandle) -> &'a str {
    if handle.layer.is_some() {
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
        let raw = alloc_stream(py, builtin_classes(py).file_io, || {
            file_handle(
                py,
                Some(state),
                readable,
                writable,
                closefd,
                false,
                0,
                name,
                mode,
                0,
                memory,
            )
        });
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
