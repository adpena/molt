use super::*;
use crate::BuiltinExc;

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

pub(crate) extern "C" fn buffered_writer_new_method(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = crate::builtins::native_arguments::NativeArguments::read(
            py,
            crate::NameId::DunderNew.as_str(),
            args,
            kwargs,
        ) else {
            return MoltObject::none().bits();
        };
        let Some((class, _)) = crate::builtins::type_ops::native_constructor_receiver(
            py,
            builtin_classes(py).buffered_writer,
            call.positional.first().copied(),
            "BufferedWriter",
        ) else {
            return MoltObject::none().bits();
        };
        buffered::new(py, class, false)
    })
}

pub(crate) extern "C" fn buffered_reader_new_method(__context: u64, args: u64, kwargs: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(call) = crate::builtins::native_arguments::NativeArguments::read(
            py,
            crate::NameId::DunderNew.as_str(),
            args,
            kwargs,
        ) else {
            return MoltObject::none().bits();
        };
        let Some((class, _)) = crate::builtins::type_ops::native_constructor_receiver(
            py,
            builtin_classes(py).buffered_reader,
            call.positional.first().copied(),
            "BufferedReader",
        ) else {
            return MoltObject::none().bits();
        };
        buffered::new(py, class, true)
    })
}

pub(crate) fn molt_buffered_new_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    raw_bits: u64,
    buffer_size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let builtins = builtin_classes(_py);
        let Some((_, class_ptr)) = crate::builtins::type_ops::native_constructor_receiver(
            _py,
            builtins.buffered_io_base,
            Some(cls_bits),
            "_BufferedIOBase",
        ) else {
            return MoltObject::none().bits();
        };
        // The first concrete buffered owner in the real MRO determines the
        // capability contract; subclasses retain their requested result class.
        let capabilities = unsafe { crate::class_mro_view(_py, class_ptr) }
            .iter()
            .find_map(|&base| {
                if base == builtins.buffered_reader {
                    Some((true, false))
                } else if base == builtins.buffered_writer {
                    Some((false, true))
                } else if base == builtins.buffered_random {
                    Some((true, true))
                } else {
                    None
                }
            });
        let Some((want_read, want_write)) = capabilities else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "expected a concrete buffered stream type",
            );
        };
        if want_write && !want_read {
            return buffered::new(_py, cls_bits, false);
        }
        if want_read && !want_write {
            return buffered::new(_py, cls_bits, true);
        }
        let raw_handle_ptr = match resolve_file_handle_ptr(_py, raw_bits) {
            Ok(ptr) => ptr,
            Err(bits) => return bits,
        };
        unsafe {
            let raw_handle = &mut *raw_handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, raw_handle) {
                return bits;
            }
            if file_handle_is_closed(raw_handle) {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "I/O operation on closed file",
                );
            }
            if raw_handle.text {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "raw stream must be binary",
                );
            }
            let size_obj = obj_from_bits(buffer_size_bits);
            let mut buffer_size = if size_obj.is_none() {
                default_buffer_size(_py)
            } else {
                match to_i64(size_obj) {
                    Some(val) => val,
                    None => {
                        let type_name = class_name_for_error(type_of_bits(_py, buffer_size_bits));
                        let msg =
                            format!("'{type_name}' object cannot be interpreted as an integer");
                        return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
                    }
                }
            };
            if buffer_size < 0 {
                buffer_size = default_buffer_size(_py);
            }
            if buffer_size == 0 {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "buffer size must be > 0",
                );
            }
            if want_read && !raw_handle.readable {
                return raise_exception::<_>(_py, BuiltinExc::UnsupportedOperation, "not readable");
            }
            if want_write && !raw_handle.writable {
                return raise_exception::<_>(_py, BuiltinExc::UnsupportedOperation, "not writable");
            }
            let owns_fd = raw_handle.owns_fd;
            let ptr = alloc_file_handle_with_state(
                _py,
                Some(Arc::clone(
                    match file_handle_physical_state(_py, raw_handle) {
                        Ok(state) => state,
                        Err(error) => return error,
                    },
                )),
                want_read,
                want_write,
                false,
                raw_handle.closefd,
                false,
                false,
                false,
                buffer_size,
                cls_bits,
                raw_handle.name_bits,
                raw_handle.mode.clone(),
                None,
                None,
                None,
                None,
                raw_bits,
                raw_handle.mem_bits,
            );
            if ptr.is_null() {
                MoltObject::none().bits()
            } else {
                (*file_handle_ptr(ptr)).owns_fd = owns_fd;
                MoltObject::from_ptr(ptr).bits()
            }
        }
    })
}

pub(crate) fn molt_buffered_init_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    raw_bits: u64,
    buffer_size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(pointer) = obj_from_bits(self_bits).as_ptr() else {
            return raise_exception(py, BuiltinExc::TypeError, "expected buffered stream");
        };
        unsafe {
            if object_type_id(pointer) != TYPE_ID_FILE_HANDLE || file_handle_ptr(pointer).is_null()
            {
                return raise_exception(py, BuiltinExc::TypeError, "expected buffered stream");
            }
            let classes = builtin_classes(py);
            let class = obj_from_bits(object_class_bits(pointer)).as_ptr().unwrap();
            let owner = crate::class_mro_view(py, class)
                .iter()
                .copied()
                .find(|base| {
                    [
                        classes.buffered_reader,
                        classes.buffered_writer,
                        classes.buffered_random,
                    ]
                    .contains(base)
                });
            if owner == Some(classes.buffered_writer) || owner == Some(classes.buffered_reader) {
                return buffered::initialize(
                    py,
                    self_bits,
                    pointer,
                    raw_bits,
                    buffer_size_bits,
                    owner == Some(classes.buffered_reader),
                );
            }
        }
        MoltObject::none().bits()
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) fn molt_text_io_wrapper_new_attached_body(
    _py: &crate::PyToken<'_>,
    cls_bits: u64,
    buffer_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
    newline_bits: u64,
    line_buffering_bits: u64,
    write_through_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if crate::builtins::type_ops::native_constructor_receiver(
            _py,
            builtin_classes(_py).text_io_wrapper,
            Some(cls_bits),
            "TextIOWrapper",
        )
        .is_none()
        {
            return MoltObject::none().bits();
        }
        // Warning callbacks may close the supplied buffer. Complete them
        // before resolving/borrowing its native handle.
        if obj_from_bits(encoding_bits).is_none() && !warn_default_text_encoding(_py, None) {
            return MoltObject::none().bits();
        }
        let buffer_handle_ptr = match resolve_file_handle_ptr(_py, buffer_bits) {
            Ok(ptr) => ptr,
            Err(bits) => return bits,
        };
        unsafe {
            let buffer_handle = &mut *buffer_handle_ptr;
            if let Err(bits) = file_handle_require_attached(_py, buffer_handle) {
                return bits;
            }
            if file_handle_is_closed(buffer_handle) {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "I/O operation on closed file",
                );
            }
            if buffer_handle.text {
                return raise_exception::<_>(_py, BuiltinExc::ValueError, "buffer must be binary");
            }
            let encoding = if obj_from_bits(encoding_bits).is_none() {
                None
            } else {
                let encoding = reconfigure_arg_type(_py, encoding_bits, "encoding");
                if exception_pending(_py) {
                    return MoltObject::none().bits();
                }
                encoding
            };
            let (encoding, encoding_original) =
                match selected_text_encoding(_py, encoding.as_deref()) {
                    Ok((label, display)) => (Some(label), Some(display)),
                    Err(message) => {
                        return raise_exception::<u64>(_py, BuiltinExc::LookupError, &message);
                    }
                };
            let errors = if obj_from_bits(errors_bits).is_none() {
                Some("strict".to_string())
            } else {
                reconfigure_arg_type(_py, errors_bits, "errors")
            };
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            let newline = if obj_from_bits(newline_bits).is_none() {
                None
            } else {
                open_arg_newline(_py, newline_bits)
            };
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            let line_buffering = if obj_from_bits(line_buffering_bits).is_none() {
                false
            } else {
                is_truthy(_py, obj_from_bits(line_buffering_bits))
            };
            let write_through = if obj_from_bits(write_through_bits).is_none() {
                false
            } else {
                is_truthy(_py, obj_from_bits(write_through_bits))
            };
            let owns_fd = buffer_handle.owns_fd;
            let ptr = alloc_file_handle_with_state(
                _py,
                Some(Arc::clone(
                    match file_handle_physical_state(_py, buffer_handle) {
                        Ok(state) => state,
                        Err(error) => return error,
                    },
                )),
                buffer_handle.readable,
                buffer_handle.writable,
                true,
                buffer_handle.closefd,
                false,
                line_buffering,
                write_through,
                buffer_handle.buffer_size,
                cls_bits,
                buffer_handle.name_bits,
                buffer_handle.mode.clone(),
                encoding,
                encoding_original,
                errors,
                newline,
                buffer_bits,
                buffer_handle.mem_bits,
            );
            if ptr.is_null() {
                MoltObject::none().bits()
            } else {
                (*file_handle_ptr(ptr)).owns_fd = owns_fd;
                MoltObject::from_ptr(ptr).bits()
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
    _self_bits: u64,
    _buffer_bits: u64,
    _encoding_bits: u64,
    _errors_bits: u64,
    _newline_bits: u64,
    _line_buffering_bits: u64,
    _write_through_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { MoltObject::none().bits() })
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
            "BytesIO",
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
            "StringIO",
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
