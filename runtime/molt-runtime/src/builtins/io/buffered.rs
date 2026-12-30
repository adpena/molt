//! Shared buffered-stream lifecycle and callback operation ownership.
//! Exact native raw streams retain their direct backend path. Python values
//! live only in the existing traced handle edges and scoped runtime owners.
//!
//! # The position of the raw stream
//!
//! `buffered_raw_position` is CPython's `abs_pos`: where the raw stream stood
//! after the last raw call of the buffered stream itself. It is 0 in a new
//! stream, and the initializer asks at once, so it always has a value. Another
//! user of the raw stream or of the descriptor does not change it. Only
//! `seek_in_buffer` reads it, and only while unread bytes exist.
//!
//! These raw calls of the three classes change it. `U` is the number of unread
//! bytes. A failed call leaves it as it was.
//!
//! | Method | Raw calls | Position after |
//! | --- | --- | --- |
//! | `__init__`, `open` | `tell` | the answer; unchanged after an error |
//! | `read(n)`, `read1`, `readinto`, `readline` from the buffer | none | same |
//! | the same past the buffer, reader | `readinto` | + count of each |
//! | the same past the buffer, random | write pending, `seek(0, 1)`, `readinto` | the answer, + count of each |
//! | `read()` with `readall` | as above, then `readall` | not counted |
//! | `read()` without `readall` | as above, then `read` until empty | + count of each |
//! | `peek`, reader | `readinto` when `U` is 0 | + count |
//! | `peek`, random | write pending, `seek(-U, 1)`, `readinto` | the answer, + count |
//! | `write` that fits | none | same |
//! | `write` that does not fit | `write` | + count of each |
//! | `flush`, reader | `flush` | same |
//! | `flush`, writer | `write` | + count of each |
//! | `flush`, random | `write`, `seek(-U, 1)` | the answer |
//! | `tell` | `tell` | the answer |
//! | `seek` inside the buffer | none | same |
//! | `seek` | `write`, `seek` | the answer |
//! | `truncate` | as `flush`, `truncate`, `tell` | the answer |
//! | `close`, `detach` | as the method `flush`, then `close` or none | as `flush` |
//!
//! Molt differs in three cells. A `BufferedRandom` has one buffer for each
//! direction, so a `write` after a read makes `seek(-U, 1)` at once. Its reads
//! and its full `write` use the storage below a raw stream object, not the
//! methods of the object (HF-1549 has both). `truncate` without a raw stream
//! object does not ask again, because no unread byte is left.
use super::lifecycle::{begin_initialization, enter, open_source, replace_underlying};
use super::*;
use crate::BuiltinExc;
use crate::builtins::type_names::object_type_name;
use crate::object::{BufferedOperation, StreamBacking, StreamLifecycle};
use molt_runtime_core::OwnedRuntimeValue;
use num_traits::ToPrimitive;

pub(super) unsafe fn applies(pointer: *mut u8) -> bool {
    let handle = unsafe { file_handle_ptr(pointer) };
    !handle.is_null() && unsafe { (*handle).buffered_operation.is_some() }
}

pub(super) unsafe fn is_reader(py: &PyToken<'_>, pointer: *mut u8) -> bool {
    (unsafe { StreamClass::of_stream(py, pointer) }) == Some(StreamClass::BufferedReader)
}

pub(super) unsafe fn is_writer(py: &PyToken<'_>, pointer: *mut u8) -> bool {
    (unsafe { StreamClass::of_stream(py, pointer) }) == Some(StreamClass::BufferedWriter)
}

pub(super) fn overrides(py: &PyToken<'_>, pointer: *mut u8, names: &[crate::NameId]) -> bool {
    unsafe {
        let Some(dictionary) = obj_from_bits(instance_dict_bits(pointer)).as_ptr() else {
            return false;
        };
        names.iter().any(|name| {
            !matches!(
                crate::dict_exact_string_lookup(
                    py,
                    dictionary,
                    name.as_str().as_bytes(),
                    crate::hash_string_bytes(py, name.as_str().as_bytes()) as u64
                ),
                crate::ExactStringLookup::Absent
            )
        })
    }
}

pub(super) fn raw_callbacks(
    py: &PyToken<'_>,
    class: u64,
    raw: u64,
    methods: &[crate::NameId],
) -> bool {
    let classes = builtin_classes(py);
    let Some(pointer) = obj_from_bits(raw).as_ptr() else {
        return true;
    };
    unsafe {
        if ![classes.buffered_reader, classes.buffered_writer].contains(&class)
            || object_type_id(pointer) != TYPE_ID_FILE_HANDLE
        {
            return true;
        }
        let raw_class = object_class_bits(pointer);
        if ![classes.file_io, classes.bytes_io].contains(&raw_class)
            || !crate::object::class_is_immutable(py, obj_from_bits(raw_class).as_ptr().unwrap())
        {
            return true;
        }
        overrides(py, pointer, methods)
    }
}

/// Probe only this operation's raw methods. Native defaults require no owner
/// allocation; changed bindings promote the same handle without copying data.
pub(super) unsafe fn prepare(
    py: &PyToken<'_>,
    pointer: *mut u8,
    methods: &[crate::NameId],
    self_flush: bool,
) -> Result<(), u64> {
    unsafe {
        let handle = &*file_handle_ptr(pointer);
        let class = object_class_bits(pointer);
        let classes = builtin_classes(py);
        if handle.buffered_operation.is_some()
            || ![classes.buffered_reader, classes.buffered_writer].contains(&class)
            || matches!(
                handle.lifecycle,
                StreamLifecycle::Uninitialized | StreamLifecycle::Detached
            )
        {
            return Ok(());
        }
        let own_override = self_flush && overrides(py, pointer, &[crate::NameId::Flush]);
        if !own_override
            && (handle.buffer_bits == 0 || !raw_callbacks(py, class, handle.buffer_bits, methods))
        {
            return Ok(());
        }
        if handle.buffer_bits == 0 {
            let raw = super::handle::file_handle_raw_bits(py, pointer)
                .ok_or_else(|| MoltObject::none().bits())?;
            dec_ref_bits(py, raw);
            if exception_pending(py) {
                return Err(MoltObject::none().bits());
            }
        }
        guard(&mut *file_handle_ptr(pointer));
        Ok(())
    }
}

/// The one guard of a stream against calls that come back into it.
pub(super) fn guard(handle: &mut MoltFileHandle) -> &Arc<BufferedOperation> {
    handle.buffered_operation.get_or_insert_with(|| {
        Arc::new(BufferedOperation {
            owner: Mutex::new(Default::default()),
            ready: std::sync::Condvar::new(),
        })
    })
}

/// Index conversion may replace raw methods. Promote before invoking it so the
/// existing operation owner protects the post-conversion callback path.
pub(super) unsafe fn prepare_conversion(py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
    unsafe {
        if applies(pointer)
            || !StreamClass::of_stream(py, pointer).is_some_and(StreamClass::is_buffered)
        {
            return Ok(());
        }
        file_handle_require_attached(py, &*file_handle_ptr(pointer))?;
        if (*file_handle_ptr(pointer)).buffer_bits == 0 {
            let raw = super::handle::file_handle_raw_bits(py, pointer)
                .ok_or_else(|| MoltObject::none().bits())?;
            dec_ref_bits(py, raw);
            if exception_pending(py) {
                return Err(MoltObject::none().bits());
            }
        }
        guard(&mut *file_handle_ptr(pointer));
        Ok(())
    }
}

pub(super) fn owned<'a>(py: &'a PyToken<'_>, bits: u64) -> OwnedRuntimeValue<'a> {
    unsafe { OwnedRuntimeValue::from_owned_bits(py.core_token(), bits) }
}

pub(super) fn call(py: &PyToken<'_>, raw: u64, name: crate::NameId, argument: Option<u64>) -> u64 {
    let Some(key) = name.owned_bits(py) else {
        return MoltObject::none().bits();
    };
    let _key = owned(py, key);
    let function = molt_getattr_builtin_attached_body(py, raw, key, missing_bits(py));
    let _function = owned(py, function);
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    unsafe {
        match argument {
            Some(argument) => call_callable1(py, function, argument),
            None => call_callable0(py, function),
        }
    }
}

/// Whether the raw stream is the file that `open` opened, which has no object
/// of its own before a program asks for one.
unsafe fn implicit_raw(pointer: *mut u8, raw: u64) -> bool {
    raw == MoltObject::from_ptr(pointer).bits()
        && unsafe { (*file_handle_ptr(pointer)).buffer_bits == 0 }
}

/// Run `step` on the storage of a raw stream whose method is CPython's own.
unsafe fn native_raw(
    py: &PyToken<'_>,
    raw: u64,
    operation: crate::NameId,
    step: impl FnOnce(&mut MoltFileHandle, &mut MoltFileBackend) -> Result<u64, u64>,
) -> Result<u64, u64> {
    let raw = obj_from_bits(raw).as_ptr().expect("a native raw stream");
    let handle = unsafe { &mut *file_handle_ptr(raw) };
    file_handle_require_attached(py, handle)?;
    let state = Arc::clone(file_handle_physical_state(py, handle)?);
    let mut backend = state.backend.lock().unwrap();
    match backend.as_mut() {
        Some(backend) => step(handle, backend),
        None => Err(unsafe { closed::refuse_raw(py, raw, operation) }),
    }
}

/// The position that a raw stream answered. The buffered stream keeps it.
unsafe fn admit_position(py: &PyToken<'_>, pointer: *mut u8, position: u64) -> Result<i64, u64> {
    let position = off_t(py, position).ok_or_else(|| MoltObject::none().bits())?;
    if position < 0 {
        let message = format!("Raw stream returned invalid position {position}");
        return Err(raise_exception(py, BuiltinExc::OSError, &message));
    }
    super::buffer::raw_stands_at(unsafe { &mut *file_handle_ptr(pointer) }, position);
    Ok(position)
}

/// `_buffered_raw_tell`: the raw stream says where it is.
pub(super) unsafe fn raw_tell(py: &PyToken<'_>, pointer: *mut u8, raw: u64) -> Result<i64, u64> {
    let class = builtin_classes(py).buffered_reader;
    let tell = crate::NameId::Tell;
    let answer = if unsafe { implicit_raw(pointer, raw) } || !raw_callbacks(py, class, raw, &[tell])
    {
        let ask = |handle: &mut _, backend: &mut _| unsafe { backend_tell(py, handle, backend) };
        let position = unsafe { native_raw(py, raw, tell, ask) }?;
        int_bits_from_i128(py, i128::from(position))
    } else {
        call(py, raw, tell, None)
    };
    let answer = owned(py, answer);
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    unsafe { admit_position(py, pointer, answer.bits()) }
}

/// `_buffered_init` asks for the position, and ignores a raw stream that has
/// none. The position is then the one before, which is 0 in a new stream.
unsafe fn first_raw_tell(py: &PyToken<'_>, pointer: *mut u8, raw: u64) {
    if unsafe { raw_tell(py, pointer, raw) }.is_err() {
        clear_exception(py);
    }
}

/// `_buffered_raw_seek`: the raw stream moves, and says where it is.
pub(super) unsafe fn raw_seek(
    py: &PyToken<'_>,
    pointer: *mut u8,
    raw: u64,
    offset: i64,
    whence: libc::c_int,
) -> Result<i64, u64> {
    if unsafe { implicit_raw(pointer, raw) } {
        let step = |handle: &mut _, backend: &mut _| unsafe {
            backend_seek(py, handle, backend, offset, whence)
        };
        return unsafe { native_raw(py, raw, crate::NameId::Seek, step) }
            .map(|position| position as i64);
    }
    let failed = || MoltObject::none().bits();
    let offset = owned(py, int_bits_from_i64(py, offset));
    let name = owned(py, crate::NameId::Seek.owned_bits(py).ok_or_else(failed)?);
    let method = owned(
        py,
        molt_getattr_builtin_attached_body(py, raw, name.bits(), missing_bits(py)),
    );
    if exception_pending(py) {
        return Err(failed());
    }
    let whence = MoltObject::from_int(i64::from(whence)).bits();
    let position = owned(py, unsafe {
        call_callable2(py, method.bits(), offset.bits(), whence)
    });
    if exception_pending(py) {
        return Err(failed());
    }
    unsafe { admit_position(py, pointer, position.bits()) }
}

pub(super) fn closed(py: &PyToken<'_>, raw: u64) -> Result<bool, u64> {
    if let Some(pointer) = obj_from_bits(raw).as_ptr() {
        unsafe {
            if object_type_id(pointer) == TYPE_ID_FILE_HANDLE {
                let class = object_class_bits(pointer);
                let classes = builtin_classes(py);
                let handle = &*file_handle_ptr(pointer);
                if matches!(handle.backing, StreamBacking::Owned(_))
                    && [classes.file_io, classes.bytes_io].contains(&class)
                    && crate::object::class_is_immutable(py, obj_from_bits(class).as_ptr().unwrap())
                {
                    return Ok(file_handle_is_closed(handle));
                }
            }
        }
    }
    let Some(key) = crate::NameId::Closed.owned_bits(py) else {
        return Err(MoltObject::none().bits());
    };
    let _key = owned(py, key);
    let value = molt_getattr_builtin_attached_body(py, raw, key, missing_bits(py));
    let _value = owned(py, value);
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    let result = is_truthy(py, obj_from_bits(value));
    if exception_pending(py) {
        Err(MoltObject::none().bits())
    } else {
        Ok(result)
    }
}

/// The mutex protects the operation owner, not a borrowed Python payload. Never
/// hold it while calling Python or reacquiring the GIL after a blocking wait.
pub(super) struct Operation(Option<Arc<BufferedOperation>>);
impl Operation {
    /// Enter, unless `served` says that the read buffer answers by itself. A
    /// stream that no Python code can come back into has no guard, and costs
    /// one test here.
    pub(super) unsafe fn enter_unless(
        py: &PyToken<'_>,
        pointer: *mut u8,
        served: impl FnOnce(&MoltFileHandle) -> bool,
    ) -> Result<Option<Self>, u64> {
        if !unsafe { applies(pointer) } || served(unsafe { &*file_handle_ptr(pointer) }) {
            return Ok(None);
        }
        unsafe { Self::enter(py, pointer, true) }.map(Some)
    }

    pub(super) unsafe fn enter(
        py: &PyToken<'_>,
        pointer: *mut u8,
        require_ready: bool,
    ) -> Result<Self, u64> {
        let current = crate::concurrency::current_thread_id();
        loop {
            if require_ready {
                unsafe { file_handle_require_attached(py, &*file_handle_ptr(pointer)) }?;
            }
            let Some(state) = (unsafe { (*file_handle_ptr(pointer)).buffered_operation.clone() })
            else {
                // A pre-lock conversion may have reinitialized the stream with an
                // exact physical raw stream, whose existing backend owns locking.
                return Ok(Self(None));
            };
            let mut owner = state
                .owner
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if owner.thread == 0 {
                owner.thread = current;
                drop(owner);
                return Ok(Self(Some(state)));
            }
            if owner.thread == current {
                drop(owner);
                let stream = MoltObject::from_ptr(pointer);
                let shown = crate::object::ops_format::format_obj_bytes(py, stream);
                if exception_pending(py) {
                    return Err(MoltObject::none().bits());
                }
                let shown = String::from_utf8_lossy(&shown);
                let message = format!("reentrant call inside {shown}");
                return Err(raise_exception(py, BuiltinExc::RuntimeError, &message));
            }
            let suspended = crate::concurrency::gil::GilReleaseGuard::suspend();
            owner = state
                .ready
                .wait(owner)
                .unwrap_or_else(|error| error.into_inner());
            drop(owner);
            drop(suspended);
        }
    }
}
impl Operation {
    /// An initializer waits for the operation of another thread. A stream that
    /// this thread works on starts again only inside its own flush. No lock
    /// stays, because the initializer runs Python.
    unsafe fn admit_start(py: &PyToken<'_>, pointer: *mut u8) -> Result<(), u64> {
        let Some(state) = (unsafe { (*file_handle_ptr(pointer)).buffered_operation.clone() })
        else {
            return Ok(());
        };
        // CPython 3.12 to 3.14 accept the start. 3.15 aborts the process there:
        // it has no result to copy, and a clean error is the safe answer.
        if !crate::object::ops_sys::runtime_target_at_least(py, 3, 15) {
            let owner = state
                .owner
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if owner.accepts_start && owner.thread == crate::concurrency::current_thread_id() {
                return Ok(());
            }
        }
        drop(unsafe { Self::enter(py, pointer, false) }?);
        Ok(())
    }

    /// Say that this operation is a flush, so its stream may start again.
    pub(super) fn accept_start(&self) {
        if let Some(state) = &self.0 {
            state
                .owner
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .accepts_start = true;
        }
    }

    /// Hold the guard that a new start gave the stream of this flush.
    pub(super) unsafe fn follow_start(
        &mut self,
        py: &PyToken<'_>,
        pointer: *mut u8,
    ) -> Result<(), u64> {
        *self = Self(None);
        *self = unsafe { Self::enter(py, pointer, false) }?;
        self.accept_start();
        Ok(())
    }

    pub(super) unsafe fn callback(py: &PyToken<'_>, pointer: *mut u8) -> Result<Self, u64> {
        unsafe {
            let handle = &mut *file_handle_ptr(pointer);
            let state = Arc::clone(guard(handle));
            if state
                .owner
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .thread
                == crate::concurrency::current_thread_id()
            {
                return Ok(Self(None));
            }
            Self::enter(py, pointer, true)
        }
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        if let Some(state) = &self.0 {
            *state
                .owner
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Default::default();
            // After a new start no later owner of this guard wakes the others.
            state.ready.notify_all();
        }
    }
}

pub(super) unsafe fn raw_owner<'a>(
    py: &'a PyToken<'_>,
    pointer: *mut u8,
) -> Result<OwnedRuntimeValue<'a>, u64> {
    let (raw, physical, callback) = unsafe {
        let handle = &*file_handle_ptr(pointer);
        file_handle_require_attached(py, handle)?;
        (
            handle.buffer_bits,
            matches!(handle.backing, StreamBacking::Owned(_)),
            handle.buffered_operation.is_some(),
        )
    };
    if raw == 0 && physical && callback {
        let raw = unsafe { super::handle::file_handle_raw_bits(py, pointer) }
            .ok_or_else(|| MoltObject::none().bits())?;
        return Ok(owned(py, raw));
    }
    Ok(OwnedRuntimeValue::retain(
        py.core_token(),
        if raw == 0 && physical {
            MoltObject::from_ptr(pointer).bits()
        } else {
            raw
        },
    ))
}

/// The raw stream of now. An uninitialized stream keeps the one it had, and the
/// file that `open` opened stands for itself.
pub(super) unsafe fn current_raw<'a>(
    py: &'a PyToken<'_>,
    pointer: *mut u8,
) -> OwnedRuntimeValue<'a> {
    let raw = match unsafe { (*file_handle_ptr(pointer)).buffer_bits } {
        0 => MoltObject::from_ptr(pointer).bits(),
        raw => raw,
    };
    OwnedRuntimeValue::retain(py.core_token(), raw)
}

pub(super) unsafe fn checked_raw<'a>(
    py: &'a PyToken<'_>,
    pointer: *mut u8,
    operation: crate::NameId,
) -> Result<OwnedRuntimeValue<'a>, u64> {
    let raw = unsafe { raw_owner(py, pointer) }?;
    let is_closed = unsafe { (*file_handle_ptr(pointer)).lifecycle } == StreamLifecycle::Closed
        || closed(py, raw.bits())?;
    // CPython's buffered closed check permits consuming existing read-ahead
    // after the raw stream closes. Refilling still observes the raw failure.
    let buffered_read = unsafe { unread_bytes(&*file_handle_ptr(pointer)) } != 0;
    if is_closed && !buffered_read {
        return Err(unsafe { closed::refuse(py, pointer, operation) });
    }
    // A descriptor getter may detach the wrapper while observing raw.closed.
    unsafe { file_handle_require_attached(py, &*file_handle_ptr(pointer)) }?;
    // It may also reinitialize the wrapper. Retain the current edge before
    // retiring the observed owner; do not invoke the descriptor a second time.
    let current = unsafe { raw_owner(py, pointer) }?;
    drop(raw);
    Ok(current)
}

/// What a stream may answer for itself.
#[derive(Clone, Copy)]
pub(super) enum Capability {
    Readable,
    Writable,
    Seekable,
}

impl Capability {
    /// The query method, and CPython's text for any answer but `True`.
    pub(super) const fn row(self) -> (crate::NameId, &'static str) {
        match self {
            Self::Readable => (crate::NameId::Readable, "File or stream is not readable."),
            Self::Writable => (crate::NameId::Writable, "File or stream is not writable."),
            Self::Seekable => (crate::NameId::Seekable, "File or stream is not seekable."),
        }
    }
}

/// CPython's `_PyIOBase_check_*`: only the object `True` admits the capability.
pub(super) fn require(py: &PyToken<'_>, raw: u64, capability: Capability) -> bool {
    let (query, error) = capability.row();
    let supported = owned(py, call(py, raw, query, None));
    if exception_pending(py) {
        return false;
    }
    if supported.bits() != MoltObject::from_bool(true).bits() {
        let _ = raise_exception::<u64>(py, BuiltinExc::UnsupportedOperation, error);
        return false;
    }
    true
}

/// The initializer is the only producer of ready reader/writer state.
/// Clinic conversion precedes self.ok=0; capability validation precedes raw owner
/// replacement and positive size validation. Old pending data is discarded on
/// reinitialization, never flushed. No Rust payload reference spans a callback.
pub(super) unsafe fn initialize(
    py: &PyToken<'_>,
    bits: u64,
    pointer: *mut u8,
    raw: u64,
    size_bits: u64,
    readable: bool,
) -> u64 {
    let _owner = OwnedRuntimeValue::retain(py.core_token(), bits);
    let _raw = OwnedRuntimeValue::retain(py.core_token(), raw);
    let size = crate::builtins::numbers::index_ssize_from_obj(py, size_bits);
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    if let Err(error) = unsafe { Operation::admit_start(py, pointer) } {
        return error;
    }
    if let Err(error) = unsafe { begin_initialization(py, pointer) } {
        return error;
    }
    let class = unsafe { object_class_bits(pointer) };
    let capability = if readable {
        Capability::Readable
    } else {
        Capability::Writable
    };
    let (query, refusal) = capability.row();
    let callback = raw_callbacks(py, class, raw, &[query, crate::NameId::Tell]);
    if callback {
        if !require(py, raw, capability) {
            return MoltObject::none().bits();
        }
    } else {
        let raw_pointer = obj_from_bits(raw).as_ptr().unwrap();
        let raw_handle = unsafe { &*file_handle_ptr(raw_pointer) };
        if let Err(error) = file_handle_require_attached(py, raw_handle) {
            return error;
        }
        if file_handle_is_closed(raw_handle) {
            return unsafe { closed::refuse_raw(py, raw_pointer, query) };
        }
        if !(if readable {
            raw_handle.readable
        } else {
            raw_handle.writable
        }) {
            return raise_exception(py, BuiltinExc::UnsupportedOperation, refusal);
        }
    }
    unsafe {
        replace_underlying(py, pointer, raw);
        (*file_handle_ptr(pointer)).buffer_size = size;
    }
    if size <= 0 {
        return raise_exception(
            py,
            BuiltinExc::ValueError,
            "buffer size must be strictly positive",
        );
    }
    // One existing Vec owns buffered bytes in both raw dispatches. Callback
    // views borrow only while the local pending-buffer owner is alive.
    let mut buffer = Vec::new();
    if (readable || callback) && buffer.try_reserve_exact(size as usize).is_err() {
        return raise_exception(
            py,
            BuiltinExc::MemoryError,
            if readable {
                "cannot allocate buffered reader storage"
            } else {
                "cannot allocate buffered writer storage"
            },
        );
    }
    let (closefd, owns_fd) = if callback {
        (false, false)
    } else {
        let handle = unsafe { &*file_handle_ptr(obj_from_bits(raw).as_ptr().unwrap()) };
        (handle.closefd, handle.owns_fd)
    };
    unsafe {
        let handle = &mut *file_handle_ptr(pointer);
        handle.backing = if callback {
            StreamBacking::None
        } else {
            StreamBacking::Child
        };
        handle.buffered_operation = None;
        handle.buffered_starts += 1;
        if callback {
            guard(handle);
        }
        handle.readable = readable;
        handle.writable = !readable;
        handle.closefd = closefd;
        handle.owns_fd = owns_fd;
        handle.read_pos = 0;
        if readable {
            handle.read_buf = buffer;
        } else {
            handle.write_buf = buffer;
        }
        handle.write_start = 0;
    }
    unsafe {
        first_raw_tell(py, pointer, raw);
        // That can have left the stream open, closed or detached.
        let handle = &mut *file_handle_ptr(pointer);
        if handle.lifecycle == StreamLifecycle::Uninitialized {
            enter(handle, StreamLifecycle::Open).release(py);
        }
    }
    MoltObject::none().bits()
}

/// `BufferedRandom.__init__`: one physical stream that reads, writes and seeks.
pub(super) unsafe fn initialize_random(
    py: &PyToken<'_>,
    bits: u64,
    pointer: *mut u8,
    raw: u64,
    size_bits: u64,
) -> Result<(), u64> {
    let _owner = OwnedRuntimeValue::retain(py.core_token(), bits);
    let _raw = OwnedRuntimeValue::retain(py.core_token(), raw);
    let size = crate::builtins::numbers::index_ssize_from_obj(py, size_bits);
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    unsafe { Operation::admit_start(py, pointer) }?;
    unsafe { begin_initialization(py, pointer) }?;
    for capability in [
        Capability::Seekable,
        Capability::Readable,
        Capability::Writable,
    ] {
        if !require(py, raw, capability) {
            return Err(MoltObject::none().bits());
        }
    }
    unsafe { replace_underlying(py, pointer, raw) };
    if size <= 0 {
        return Err(raise_exception(
            py,
            BuiltinExc::ValueError,
            "buffer size must be strictly positive",
        ));
    }
    unsafe {
        let source = open_source(py, pointer, raw)?;
        super::handle::bind_physical_stream(py, pointer, source, raw, size, None)?;
        let handle = &mut *file_handle_ptr(pointer);
        handle.buffered_starts += 1;
        guard(handle);
        first_raw_tell(py, pointer, raw);
    }
    Ok(())
}

/// A seek that stays inside the read buffer. The raw stream does not move, and
/// nothing asks it where it is.
pub(super) fn seek_in_buffer(
    handle: &mut MoltFileHandle,
    offset: i64,
    whence: libc::c_int,
) -> Option<i64> {
    let available = unread_bytes(handle) as i128;
    let logical = i128::from(handle.buffered_raw_position) - available;
    let delta = match whence {
        0 => i128::from(offset) - logical,
        1 => i128::from(offset),
        _ => return None,
    };
    if available == 0 || delta < -(handle.read_pos as i128) || delta > available {
        return None;
    }
    handle.read_pos = (handle.read_pos as i128 + delta) as usize;
    Some((logical + delta).max(0) as i64)
}

/// `whence` as `_io._Buffered.seek` admits it, before it reads its stream.
pub(super) fn require_whence(py: &PyToken<'_>, whence: i32) -> Result<(), u64> {
    let supported = (0..=2).contains(&whence);
    #[cfg(unix)]
    let supported = supported || whence == libc::SEEK_HOLE || whence == libc::SEEK_DATA;
    if supported {
        return Ok(());
    }
    Err(raise_exception(
        py,
        BuiltinExc::ValueError,
        &format!("whence value {whence} unsupported"),
    ))
}

pub(super) fn off_t(py: &PyToken<'_>, bits: u64) -> Option<i64> {
    use crate::builtins::numbers::{
        index_bigint_from_obj, index_i64_integral_bits, not_an_integer,
    };
    if let Some(value) = index_i64_integral_bits(bits) {
        return Some(value);
    }
    let value = index_bigint_from_obj(py, bits, not_an_integer(py, bits))?;
    match value.to_i64() {
        Some(value) => Some(value),
        None => {
            raise_exception::<u64>(
                py,
                BuiltinExc::ValueError,
                &format!(
                    "cannot fit '{}' into an offset-sized integer",
                    object_type_name(py, TypeNameForm::TpName200, bits)
                ),
            );
            None
        }
    }
}

pub(super) fn pending_matches(py: &PyToken<'_>, kind: crate::BuiltinExc) -> bool {
    crate::builtins::exceptions::exception_last_bits_noinc(py)
        .is_some_and(|bits| crate::builtins::exceptions::exception_matches_kind(py, bits, kind))
}

/// Read the existing typed OSError errno field, never a user __getattribute__.
pub(super) fn trap_eintr(py: &PyToken<'_>) -> bool {
    if !pending_matches(py, BuiltinExc::OSError) {
        return false;
    }
    let Some(bits) = crate::builtins::exceptions::exception_last_bits_noinc(py) else {
        return false;
    };
    let Some(storage) = crate::builtins::exceptions::ExceptionStorage::for_exception(py, bits)
    else {
        return false;
    };
    let Some(errno) = storage.typed_field(py, molt_obj_model::ExceptionTypedField::OSErrorErrno)
    else {
        return false;
    };
    if to_i64(obj_from_bits(errno.bits())) != Some(libc::EINTR as i64) {
        return false;
    }
    clear_exception(py);
    true
}

pub(super) unsafe fn close(py: &PyToken<'_>, bits: u64, pointer: *mut u8) -> u64 {
    let _owner = OwnedRuntimeValue::retain(py.core_token(), bits);
    {
        let _operation = match unsafe { Operation::enter(py, pointer, true) } {
            Ok(owner) => owner,
            Err(error) => return error,
        };
        let mut raw = match unsafe { raw_owner(py, pointer) } {
            Ok(raw) => raw,
            Err(error) => return error,
        };
        if raw.bits() == bits && unsafe { (*file_handle_ptr(pointer)).buffer_bits == 0 } {
            raw = match unsafe { super::handle::file_handle_raw_bits(py, pointer) } {
                Some(raw) => owned(py, raw),
                None => return MoltObject::none().bits(),
            };
        }
        match closed(py, raw.bits()) {
            Ok(true) => return MoltObject::none().bits(),
            Err(error) => return error,
            Ok(false) => {}
        }
    }
    let _scope = crate::builtins::exceptions::ExceptionStackScope::push(py);
    let result = io_call_noargs(py, bits, crate::NameId::Flush);
    let flush_error = crate::builtins::exceptions::take_raised(py);
    dec_ref_bits(py, result);
    let _operation = match unsafe { Operation::enter(py, pointer, true) } {
        Ok(owner) => owner,
        Err(error) => {
            io_chain_close_error(py, flush_error);
            return error;
        }
    };
    let raw = match unsafe { raw_owner(py, pointer) } {
        Ok(raw) => raw,
        Err(error) => {
            io_chain_close_error(py, flush_error);
            return error;
        }
    };
    let result = call(py, raw.bits(), crate::NameId::Close, None);
    // As in CPython, a raw `close` that detached this stream leaves it so.
    let handle = unsafe { &mut *file_handle_ptr(pointer) };
    if handle.lifecycle == StreamLifecycle::Open {
        enter(handle, StreamLifecycle::Closed).release(py);
    }
    io_chain_close_error(py, flush_error);
    if exception_pending(py) {
        dec_ref_bits(py, result);
        MoltObject::none().bits()
    } else {
        result
    }
}

pub(super) unsafe fn detach(py: &PyToken<'_>, bits: u64, pointer: *mut u8) -> u64 {
    let _owner = OwnedRuntimeValue::retain(py.core_token(), bits);
    let raw = match unsafe { raw_owner(py, pointer) } {
        Ok(raw) => raw,
        Err(error) => return error,
    };
    // Detach returns the real raw object, including an implicit native raw
    // that has not previously needed its public projection.
    if raw.bits() == bits && unsafe { (*file_handle_ptr(pointer)).buffer_bits == 0 } {
        let Some(raw) = (unsafe { super::handle::file_handle_raw_bits(py, pointer) }) else {
            return MoltObject::none().bits();
        };
        dec_ref_bits(py, raw);
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
    }
    drop(raw);
    let result = io_call_noargs(py, bits, crate::NameId::Flush);
    dec_ref_bits(py, result);
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    let handle = unsafe { &mut *file_handle_ptr(pointer) };
    if let Err(error) = file_handle_require_attached(py, handle) {
        return error;
    }
    enter(handle, StreamLifecycle::Detached).into_stream(py)
}

pub(super) unsafe fn query(
    py: &PyToken<'_>,
    bits: u64,
    pointer: *mut u8,
    name: crate::NameId,
) -> u64 {
    let _owner = OwnedRuntimeValue::retain(py.core_token(), bits);
    let raw = match unsafe { raw_owner(py, pointer) } {
        Ok(raw) => raw,
        Err(error) => return error,
    };
    let implicit = raw.bits() == bits && unsafe { (*file_handle_ptr(pointer)).buffer_bits == 0 };
    // A closed raw stream answers for itself.
    if [crate::NameId::Readable, crate::NameId::Writable].contains(&name)
        && !unsafe { file_handle_is_closed(&*file_handle_ptr(pointer)) }
        && (implicit
            || !raw_callbacks(
                py,
                unsafe { object_class_bits(pointer) },
                raw.bits(),
                &[name],
            ))
    {
        let handle = unsafe { &*file_handle_ptr(obj_from_bits(raw.bits()).as_ptr().unwrap()) };
        if let Err(error) = file_handle_require_attached(py, handle) {
            return error;
        }
        return MoltObject::from_bool(if name == crate::NameId::Readable {
            handle.readable
        } else {
            handle.writable
        })
        .bits();
    }
    // Other raw observations reuse the existing lazy native projection; they
    // never reinterpret the buffered wrapper's own capabilities as its raw's.
    let raw = if implicit {
        match unsafe { super::handle::file_handle_raw_bits(py, pointer) } {
            Some(raw) => owned(py, raw),
            None => return MoltObject::none().bits(),
        }
    } else {
        raw
    };
    call(py, raw.bits(), name, None)
}
