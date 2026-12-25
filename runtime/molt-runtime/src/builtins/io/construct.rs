use super::*;
use crate::BuiltinExc;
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

/// The stream that an initializer of the four wrapper classes fills in.
fn stream_receiver(py: &PyToken<'_>, bits: u64) -> Option<(*mut u8, u64)> {
    let receiver = obj_from_bits(bits).as_ptr().filter(|&pointer| unsafe {
        object_type_id(pointer) == TYPE_ID_FILE_HANDLE && !file_handle_ptr(pointer).is_null()
    });
    receiver
        .and_then(|pointer| {
            let class = unsafe { object_class_bits(pointer) };
            Some((pointer, buffered::initializer_class(py, class)?))
        })
        .or_else(|| raise_exception(py, BuiltinExc::TypeError, "expected a wrapper stream"))
}

pub(crate) fn molt_buffered_init_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    raw_bits: u64,
    buffer_size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some((pointer, owner)) = stream_receiver(py, self_bits) else {
            return MoltObject::none().bits();
        };
        let classes = builtin_classes(py);
        unsafe {
            if owner == classes.buffered_random {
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
                    owner == classes.buffered_reader,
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
    let (pointer, _) = stream_receiver(py, self_bits).ok_or_else(failed)?;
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

pub(crate) fn molt_bytesio_new_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    initial_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if crate::builtins::type_ops::native_constructor_receiver(
            _py,
            builtin_classes(_py).bytes_io,
            Some(cls_bits),
        )
        .is_none()
        {
            return MoltObject::none().bits();
        }
        // BytesIO requests the contiguous read-only role, including dimensions.
        // Keep the original exporter live until the owned backing copy exists.
        let input = if obj_from_bits(initial_bits).is_none() {
            None
        } else {
            match crate::object::buffer_exports::ScopedBuffer::with_flags(
                _py,
                initial_bits,
                molt_cpython_abi::abi_types::PyBUF_CONTIG_RO,
            ) {
                Ok(input) => Some(input),
                Err(error) => {
                    return error.raise(_py, "a bytes-like object is required");
                }
            }
        };
        let payload = match input.as_ref() {
            None => &[][..],
            Some(input) => {
                let len = match input.contiguous_len() {
                    Ok(len) => len,
                    Err(error) => return error.raise(_py, "a bytes-like object is required"),
                };
                unsafe {
                    std::slice::from_raw_parts(
                        if len == 0 {
                            std::ptr::NonNull::<u8>::dangling().as_ptr()
                        } else {
                            input.view().data
                        },
                        len,
                    )
                }
            }
        };
        let bytearray_ptr = alloc_bytearray(_py, payload);
        drop(input);
        if bytearray_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let mem_bits = MoltObject::from_ptr(bytearray_ptr).bits();
        let state = Arc::new(MoltFileState {
            backend: Mutex::new(Some(MoltFileBackend::Memory(MoltMemoryBackend { pos: 0 }))),
            #[cfg(windows)]
            crt_fd: Mutex::new(None),
            host_descriptor: false,
        });
        let ptr = alloc_file_handle_with_state(
            _py,
            Some(state),
            true,
            true,
            false,
            true,
            true,
            false,
            false,
            0,
            cls_bits,
            0,
            "rb+".to_string(),
            None,
            None,
            None,
            None,
            0,
            mem_bits,
        );
        dec_ref_bits(_py, mem_bits);
        if ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_bytesio_init_attached_body(
    _py: &crate::PyToken<'_>,
    _self_bits: u64,
    _initial_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { MoltObject::none().bits() })
}

pub(crate) fn molt_stringio_new_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    initial_bits: u64,
    newline_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if crate::builtins::type_ops::native_constructor_receiver(
            _py,
            builtin_classes(_py).string_io,
            Some(cls_bits),
        )
        .is_none()
        {
            return MoltObject::none().bits();
        }
        let Ok(newline) = stringio_newline(_py, newline_bits) else {
            return MoltObject::none().bits();
        };
        let initial = if obj_from_bits(initial_bits).is_none() {
            String::new()
        } else if let Some(text) = string_obj_to_owned(obj_from_bits(initial_bits)) {
            text
        } else {
            let type_name = class_name_for_error(type_of_bits(_py, initial_bits));
            let msg = format!("initial_value must be str or None, not {type_name}");
            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
        };
        let (stored, newlines) = stored_text(&initial, newline.as_deref());
        let state = Arc::new(MoltFileState {
            backend: Mutex::new(Some(MoltFileBackend::Text(MoltTextBackend {
                data: stored.chars().collect(),
                pos: 0,
            }))),
            #[cfg(windows)]
            crt_fd: Mutex::new(None),
            host_descriptor: false,
        });
        let ptr = alloc_file_handle_with_state(
            _py,
            Some(state),
            true,
            true,
            true,
            true,
            true,
            false,
            false,
            0,
            cls_bits,
            0,
            "r+".to_string(),
            None,
            None,
            None,
            newline,
            0,
            0,
        );
        if ptr.is_null() {
            MoltObject::none().bits()
        } else {
            unsafe { (*file_handle_ptr(ptr)).newlines = newlines };
            MoltObject::from_ptr(ptr).bits()
        }
    })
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

pub(crate) fn molt_stringio_init_attached_body(
    _py: &crate::PyToken<'_>,
    _self_bits: u64,
    _initial_bits: u64,
    _newline_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { MoltObject::none().bits() })
}

include!("../../attached_exports_generated/builtins/io/construct.rs");
