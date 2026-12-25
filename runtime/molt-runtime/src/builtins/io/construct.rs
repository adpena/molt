use super::*;
use crate::BuiltinExc;
use crate::object::StreamLifecycle;
use molt_runtime_core::OwnedRuntimeValue;

pub(crate) fn molt_io_default_buffer_size_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        MoltObject::from_int(default_buffer_size(py)).bits()
    })
}

/// `_io.text_encoding(encoding, stacklevel=2, /)`, as CPython's
/// Modules/_io/_iomodule.c defines it for every supported target: an explicit
/// encoding returns unchanged; otherwise an EncodingWarning under
/// `-X warn_default_encoding`, then "utf-8" in UTF-8 mode or "locale". The
/// startup flags and warning engine are the ones `open` and `TextIOWrapper`
/// use. The `_io` wrapper that carries the CPython signature is one Python
/// frame, so a CPython level of 0 or 1 (the caller) is level 2 here.
pub(crate) fn molt_io_text_encoding_attached_body(
    _py: &crate::PyToken<'_>,
    encoding_bits: u64,
    stacklevel_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // Argument Clinic converts `int stacklevel` before reading `encoding`.
        let Some(stacklevel) = crate::builtins::numbers::index_c_int_from_obj(_py, stacklevel_bits)
        else {
            return MoltObject::none().bits();
        };
        if !obj_from_bits(encoding_bits).is_none() {
            inc_ref_bits(_py, encoding_bits);
            return encoding_bits;
        }
        let (warn_default_encoding, utf8_mode) = {
            let startup = crate::builtins::platform::startup_encoding(_py);
            (startup.warn_default_encoding, startup.utf8_mode)
        };
        if warn_default_encoding {
            let category =
                crate::builtins::exceptions::exception_class_bits(_py, BuiltinExc::EncodingWarning);
            let message_ptr = alloc_string(_py, b"'encoding' argument not specified");
            if category == 0 || message_ptr.is_null() {
                return MoltObject::none().bits();
            }
            let message = crate::builtins::exceptions::ExceptionValue::adopt(
                _py,
                MoltObject::from_ptr(message_ptr).bits(),
            );
            let level = i64::from(stacklevel.max(1)) + 1;
            if !crate::builtins::warnings_ext::emit_warning_object(
                _py,
                message.bits(),
                category,
                level,
            ) {
                return MoltObject::none().bits();
            }
        }
        let selector: &[u8] = if utf8_mode { b"utf-8" } else { b"locale" };
        let ptr = alloc_string(_py, selector);
        if ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

pub(crate) fn molt_io_class_attached_body(_py: &crate::PyToken<'_>, name_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let name = match string_obj_to_owned(obj_from_bits(name_bits)) {
            Some(name) => name,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "io class name must be str",
                );
            }
        };
        let builtins = builtin_classes(_py);
        let bits = match name.as_str() {
            "_IOBase" => builtins.io_base,
            "_RawIOBase" => builtins.raw_io_base,
            "_BufferedIOBase" => builtins.buffered_io_base,
            "_TextIOBase" => builtins.text_io_base,
            "FileIO" => builtins.file_io,
            "BufferedReader" => builtins.buffered_reader,
            "BufferedWriter" => builtins.buffered_writer,
            "BufferedRandom" => builtins.buffered_random,
            "TextIOWrapper" => builtins.text_io_wrapper,
            "BytesIO" => builtins.bytes_io,
            "StringIO" => builtins.string_io,
            "BufferedRWPair" => native_classes::rw_pair_class(_py),
            "IncrementalNewlineDecoder" => native_classes::newline_decoder_class(_py),
            _ => {
                let msg = format!("unknown io class '{name}'");
                return raise_exception::<_>(_py, BuiltinExc::AttributeError, &msg);
            }
        };
        if bits == 0 {
            return MoltObject::none().bits();
        }
        inc_ref_bits(_py, bits);
        bits
    })
}

/// The stream that an initializer fills in. `admits` names its classes.
pub(super) fn stream_receiver(
    py: &PyToken<'_>,
    bits: u64,
    admits: fn(StreamClass) -> bool,
) -> Option<(*mut u8, StreamClass)> {
    let receiver = obj_from_bits(bits).as_ptr().filter(|&pointer| unsafe {
        object_type_id(pointer) == TYPE_ID_FILE_HANDLE && !file_handle_ptr(pointer).is_null()
    });
    receiver
        .and_then(|pointer| {
            let class = unsafe { StreamClass::of_stream(py, pointer) }?;
            admits(class).then_some((pointer, class))
        })
        .or_else(|| raise_exception(py, BuiltinExc::TypeError, "expected a stream of this class"))
}

pub(crate) fn molt_buffered_init_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    raw_bits: u64,
    buffer_size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some((pointer, owner)) = stream_receiver(py, self_bits, StreamClass::is_buffered)
        else {
            return MoltObject::none().bits();
        };
        unsafe {
            if owner == StreamClass::BufferedRandom {
                buffered::initialize_random(py, self_bits, pointer, raw_bits, buffer_size_bits)
                    .err()
                    .unwrap_or_else(|| MoltObject::none().bits())
            } else {
                buffered::initialize(
                    py,
                    self_bits,
                    pointer,
                    raw_bits,
                    buffer_size_bits,
                    owner == StreamClass::BufferedReader,
                )
            }
        }
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) fn molt_text_io_wrapper_init_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    buffer_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
    newline_bits: u64,
    line_buffering_bits: u64,
    write_through_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        initialize_text(
            py,
            self_bits,
            buffer_bits,
            [encoding_bits, errors_bits, newline_bits],
            [line_buffering_bits, write_through_bits],
        )
        .err()
        .unwrap_or_else(|| MoltObject::none().bits())
    })
}

/// `TextIOWrapper.__init__`, in the order of Modules/_io/textio.c. A failure
/// before the codec lookup leaves the old buffer; a later one leaves the new.
fn initialize_text(
    py: &PyToken<'_>,
    self_bits: u64,
    buffer: u64,
    [encoding, errors, newline]: [u64; 3],
    flags: [u64; 2],
) -> Result<(), u64> {
    let failed = || MoltObject::none().bits();
    let (pointer, _) = stream_receiver(py, self_bits, |class| class == StreamClass::TextIOWrapper)
        .ok_or_else(failed)?;
    let _owner = OwnedRuntimeValue::retain(py.core_token(), self_bits);
    let _buffer = OwnedRuntimeValue::retain(py.core_token(), buffer);
    let text = |bits, name| {
        let value = optional_text_argument(py, bits, "TextIOWrapper", name);
        if exception_pending(py) {
            Err(failed())
        } else {
            Ok(value)
        }
    };
    let encoding = text(encoding, "encoding")?;
    let newline = text(newline, "newline")?;
    let mut switches = [false; 2];
    for (switch, bits) in switches.iter_mut().zip(flags) {
        *switch = is_truthy(py, obj_from_bits(bits));
        if exception_pending(py) {
            return Err(failed());
        }
    }
    let [line_buffering, write_through] = switches;
    unsafe { lifecycle::begin_initialization(py, pointer) }?;
    if !warn_default_text_encoding(py, encoding.as_deref()) {
        return Err(failed());
    }
    let errors = text(errors, "errors")?.unwrap_or_else(|| "strict".to_owned());
    if !validate_newline(py, newline.as_deref()) {
        return Err(failed());
    }
    unsafe {
        lifecycle::replace_underlying(py, pointer, 0);
        let handle = &mut *file_handle_ptr(pointer);
        handle.encoding = None;
        handle.encoding_original = None;
        handle.errors = None;
    }
    let (label, display) = selected_text_encoding(py, encoding.as_deref())
        .map_err(|message| raise_exception::<u64>(py, BuiltinExc::LookupError, &message))?;
    unsafe {
        let handle = &mut *file_handle_ptr(pointer);
        handle.encoding = Some(label.clone());
        handle.encoding_original = Some(display.clone());
        handle.errors = Some(errors.clone());
        handle.line_buffering = line_buffering;
        handle.write_through = write_through;
        lifecycle::replace_underlying(py, pointer, buffer);
    }
    // The buffer states what the decoder, the encoder and `seek` can use.
    let mut capabilities = [false; 3];
    for (slot, name) in capabilities.iter_mut().zip([
        crate::NameId::Readable,
        crate::NameId::Writable,
        crate::NameId::Seekable,
    ]) {
        let value = buffered::owned(py, buffered::call(py, buffer, name, None));
        if exception_pending(py) {
            return Err(failed());
        }
        *slot = is_truthy(py, obj_from_bits(value.bits()));
        if exception_pending(py) {
            return Err(failed());
        }
    }
    let [readable, writable, _] = capabilities;
    unsafe {
        let source = lifecycle::open_source(py, pointer, buffer)?;
        handle::bind_physical_stream(
            py,
            pointer,
            source,
            buffer,
            (*source).buffer_size,
            Some(handle::TextLayer {
                readable,
                writable,
                encoding: Some(label),
                encoding_original: Some(display),
                errors: Some(errors),
                newline,
                line_buffering,
                write_through,
            }),
        )
    }
}

/// `__new__` of a class of this family: the state before the first `__init__`.
/// A `FileIO` is closed, a `BytesIO` is open and empty, and the others refuse
/// every operation.
pub(crate) fn new_stream(py: &PyToken<'_>, class: u64) -> u64 {
    let failed = || MoltObject::none().bits();
    let kind = StreamClass::of(py, class).expect("the caller admits a stream class");
    let (readable, writable, mode) = match kind {
        StreamClass::FileIO => (false, false, ""),
        StreamClass::BufferedReader | StreamClass::TextIOWrapper => (true, false, "rb"),
        StreamClass::BufferedWriter => (false, true, "wb"),
        StreamClass::BufferedRandom | StreamClass::BytesIO => (true, true, "rb+"),
        StreamClass::StringIO => (true, true, "r+"),
    };
    let wraps = kind.wraps_stream();
    let memory = (kind == StreamClass::BytesIO).then(|| alloc_bytearray(py, &[]));
    if memory.is_some_and(|memory| memory.is_null()) {
        return failed();
    }
    let memory = memory.map_or(0, |memory| MoltObject::from_ptr(memory).bits());
    let state = (memory != 0)
        .then(|| handle::memory_state(MoltFileBackend::Memory(MoltMemoryBackend { pos: 0 })));
    let owns = state.is_some();
    let pointer = alloc_file_handle_with_state(
        py,
        state,
        readable,
        writable,
        matches!(kind, StreamClass::TextIOWrapper | StreamClass::StringIO),
        !wraps,
        owns,
        false,
        false,
        0,
        class,
        if wraps { failed() } else { 0 },
        mode.to_owned(),
        None,
        None,
        None,
        None,
        0,
        memory,
    );
    if memory != 0 {
        dec_ref_bits(py, memory);
    }
    if pointer.is_null() {
        return failed();
    }
    if kind == StreamClass::FileIO {
        let handle = unsafe { &mut *file_handle_ptr(pointer) };
        lifecycle::enter(handle, StreamLifecycle::Closed).release(py);
    }
    MoltObject::from_ptr(pointer).bits()
}

/// `__new__` of `FileIO`, `BytesIO` and `StringIO`. It ignores every argument;
/// `__init__` reads them.
pub(crate) extern "C" fn io_stream_new(
    __context: u64,
    declaring: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        crate::builtins::native_arguments::NativeArguments::read(py, "stream", args, kwargs)
            .and_then(|call| call.new_receiver(py, declaring))
            .map_or_else(|| MoltObject::none().bits(), |class| new_stream(py, class))
    })
}

pub(crate) fn molt_bytesio_init_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    initial_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        initialize_bytes(py, self_bits, initial_bits)
            .err()
            .unwrap_or_else(|| MoltObject::none().bits())
    })
}

/// `BytesIO.__init__`, in the order of Modules/_io/bytesio.c. An open stream
/// becomes empty first. An exact `bytes` object is the new content, and opens a
/// closed stream too; every other object goes through `write`, which refuses a
/// closed stream.
fn initialize_bytes(py: &PyToken<'_>, self_bits: u64, initial: u64) -> Result<(), u64> {
    let failed = || MoltObject::none().bits();
    let (pointer, _) =
        stream_receiver(py, self_bits, |class| class == StreamClass::BytesIO).ok_or_else(failed)?;
    let _owners = [self_bits, initial].map(|bits| OwnedRuntimeValue::retain(py.core_token(), bits));
    let handle = || unsafe { &mut *file_handle_ptr(pointer) };
    let content = obj_from_bits(initial)
        .as_ptr()
        .filter(|_| type_of_bits(py, initial) == builtin_classes(py).bytes)
        .map(|bytes| unsafe { std::slice::from_raw_parts(bytes_data(bytes), bytes_len(bytes)) });
    let open = handle().lifecycle == StreamLifecycle::Open;
    if open {
        let memory = unsafe { buffer::memory_backend_ptr_from_bits(py, handle().mem_bits) }?;
        if let Err(error) =
            unsafe { crate::object::buffer_exports::bytearray_require_unexported(py, memory) }
        {
            // Through 3.12 the stream lets its content go before it looks at
            // the exports. The exported buffer stays with its views.
            if !crate::object::ops_sys::runtime_target_at_least(py, 3, 13) {
                let empty = alloc_bytearray(py, &[]);
                if !empty.is_null() {
                    let empty = MoltObject::from_ptr(empty).bits();
                    let exported = std::mem::replace(&mut handle().mem_bits, empty);
                    rewind_memory(handle());
                    dec_ref_bits(py, exported);
                }
            }
            return Err(error);
        }
    }
    if open || content.is_some() {
        let content = content.unwrap_or_default();
        unsafe {
            let memory = buffer::memory_backend_ptr_from_bits(py, handle().mem_bits)?;
            crate::object::buffer_exports::bytearray_mutate(py, memory, content.len(), |data| {
                data.resize(content.len(), 0);
                data[..].copy_from_slice(content);
            })
            .ok_or_else(failed)?;
        }
        rewind_memory(handle());
        lifecycle::enter(handle(), StreamLifecycle::Open).release(py);
    }
    if content.is_none() && !obj_from_bits(initial).is_none() {
        let written = write::molt_file_write_attached_body(py, self_bits, initial);
        dec_ref_bits(py, written);
        if exception_pending(py) {
            return Err(failed());
        }
        rewind_memory(handle());
    }
    Ok(())
}

/// Put the position of a `BytesIO` at the start, with its storage open.
fn rewind_memory(handle: &MoltFileHandle) {
    if let crate::object::StreamBacking::Owned(state) = &handle.backing {
        *state.backend.lock().unwrap() =
            Some(MoltFileBackend::Memory(MoltMemoryBackend { pos: 0 }));
    }
}

pub(crate) fn molt_stringio_init_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    initial_bits: u64,
    newline_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        initialize_string(py, self_bits, initial_bits, newline_bits)
            .err()
            .unwrap_or_else(|| MoltObject::none().bits())
    })
}

/// `StringIO.__init__`. A refused argument leaves the stream as it was;
/// otherwise the stream starts anew, open or closed before.
fn initialize_string(
    py: &PyToken<'_>,
    self_bits: u64,
    initial: u64,
    newline: u64,
) -> Result<(), u64> {
    let failed = || MoltObject::none().bits();
    let (pointer, _) = stream_receiver(py, self_bits, |class| class == StreamClass::StringIO)
        .ok_or_else(failed)?;
    let _owner = OwnedRuntimeValue::retain(py.core_token(), self_bits);
    let newline = stringio_newline(py, newline)?;
    let initial = if obj_from_bits(initial).is_none() {
        String::new()
    } else if let Some(text) = string_obj_to_owned(obj_from_bits(initial)) {
        text
    } else {
        let found = class_name_for_error(type_of_bits(py, initial));
        let message = format!("initial_value must be str or None, not {found}");
        return Err(raise_exception(py, BuiltinExc::TypeError, &message));
    };
    let (stored, newlines) = stored_text(&initial, newline.as_deref());
    let state = handle::memory_state(MoltFileBackend::Text(MoltTextBackend {
        data: stored.chars().collect(),
        pos: 0,
    }));
    let mut fresh = handle::file_handle(
        py,
        Some(state),
        true,
        true,
        true,
        true,
        true,
        false,
        false,
        0,
        0,
        "r+".to_owned(),
        None,
        None,
        None,
        newline,
        0,
        0,
    );
    fresh.newlines = newlines;
    unsafe { handle::replace(py, pointer, fresh) };
    Ok(())
}

/// StringIO's `newline`: an omitted one is a line feed, an explicit None is
/// universal translation.
fn stringio_newline(py: &PyToken<'_>, bits: u64) -> Result<Option<String>, u64> {
    if bits == missing_bits(py) {
        return Ok(Some("\n".to_owned()));
    }
    if obj_from_bits(bits).is_none() {
        return Ok(None);
    }
    let Some(text) = string_obj_to_owned(obj_from_bits(bits)) else {
        let found = class_name_for_error(type_of_bits(py, bits));
        let message = format!("newline must be str or None, not {found}");
        return Err(raise_exception(py, BuiltinExc::TypeError, &message));
    };
    if matches!(text.as_str(), "" | "\n" | "\r" | "\r\n") {
        return Ok(Some(text));
    }
    let shown = crate::format_obj(py, obj_from_bits(bits));
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    let message = format!("illegal newline value: {shown}");
    Err(raise_exception(py, BuiltinExc::ValueError, &message))
}

/// Call a stream class with positional arguments, as a program does.
#[cfg(test)]
pub(crate) fn call_stream_class(py: &PyToken<'_>, class: StreamClass, values: &[u64]) -> u64 {
    unsafe { crate::call::bind::call_bind_capi_vector(py, class.bits(py), values, &[], &[]) }
}

include!("../../attached_exports_generated/builtins/io/construct.rs");
