use super::*;
use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::object::ops_sys::{HintFrame, PrintedSources, traceback_format_exception_only_line};
use molt_obj_model::exception_layout::{OSErrorArguments, OSErrorThird, UnicodeErrorArguments};

fn errno_is_shutdown(errno: i64) -> bool {
    #[cfg(all(not(windows), not(target_arch = "wasm32")))]
    {
        errno == libc::ESHUTDOWN as i64
    }
    #[cfg(windows)]
    {
        errno == crate::windows_abi::WSAESHUTDOWN as i64
    }
    #[cfg(all(not(windows), target_arch = "wasm32"))]
    {
        let _ = errno;
        false
    }
}

fn oserror_subclass_for_errno(errno: i64) -> Option<BuiltinExc> {
    if errno == libc::EAGAIN as i64
        || errno == libc::EALREADY as i64
        || errno == libc::EWOULDBLOCK as i64
        || errno == libc::EINPROGRESS as i64
    {
        return Some(BuiltinExc::BlockingIOError);
    }
    if errno == libc::ECHILD as i64 {
        return Some(BuiltinExc::ChildProcessError);
    }
    if errno == libc::EPIPE as i64 {
        return Some(BuiltinExc::BrokenPipeError);
    }
    if errno_is_shutdown(errno) {
        return Some(BuiltinExc::BrokenPipeError);
    }
    if errno == libc::ECONNABORTED as i64 {
        return Some(BuiltinExc::ConnectionAbortedError);
    }
    if errno == libc::ECONNREFUSED as i64 {
        return Some(BuiltinExc::ConnectionRefusedError);
    }
    if errno == libc::ECONNRESET as i64 {
        return Some(BuiltinExc::ConnectionResetError);
    }
    if errno == libc::EEXIST as i64 {
        return Some(BuiltinExc::FileExistsError);
    }
    if errno == libc::ENOENT as i64 {
        return Some(BuiltinExc::FileNotFoundError);
    }
    if errno == libc::EINTR as i64 {
        return Some(BuiltinExc::InterruptedError);
    }
    if errno == libc::EISDIR as i64 {
        return Some(BuiltinExc::IsADirectoryError);
    }
    if errno == libc::ENOTDIR as i64 {
        return Some(BuiltinExc::NotADirectoryError);
    }
    if errno == libc::EACCES as i64 || errno == libc::EPERM as i64 {
        return Some(BuiltinExc::PermissionError);
    }
    #[cfg(target_os = "freebsd")]
    if errno == libc::ENOTCAPABLE as i64 {
        return Some(BuiltinExc::PermissionError);
    }
    if errno == libc::ESRCH as i64 {
        return Some(BuiltinExc::ProcessLookupError);
    }
    if errno == libc::ETIMEDOUT as i64 {
        return Some(BuiltinExc::TimeoutError);
    }
    None
}

#[derive(Clone, Copy)]
pub(super) struct OSErrorFields {
    pub(super) errno_value: Option<i64>,
    pub(super) errno_bits: u64,
    pub(super) strerror_bits: u64,
    pub(super) filename_bits: u64,
    pub(super) filename2_bits: u64,
    #[cfg(windows)]
    pub(super) winerror_bits: u64,
    pub(super) characters_written_bits: Option<u64>,
}

fn oserror_integral_i64(_py: &PyToken<'_>, bits: u64) -> Option<i64> {
    if let Some(value) = obj_from_bits(bits).as_int() {
        return Some(value);
    }
    let int_type = builtin_classes(_py).int;
    (int_type != 0 && isinstance_bits(_py, bits, int_type))
        .then(|| to_i64(obj_from_bits(bits)))
        .flatten()
}

pub(super) unsafe fn oserror_fields_from_args(
    _py: &PyToken<'_>,
    class_bits: u64,
    args_bits: u64,
) -> OSErrorFields {
    let missing = exception_field_missing_bits();
    let mut fields = OSErrorFields {
        errno_value: None,
        errno_bits: missing,
        strerror_bits: missing,
        filename_bits: missing,
        filename2_bits: missing,
        #[cfg(windows)]
        winerror_bits: missing,
        characters_written_bits: None,
    };
    let Some(args_ptr) = obj_from_bits(args_bits).as_ptr() else {
        return fields;
    };
    let type_id = unsafe { object_type_id(args_ptr) };
    if type_id != TYPE_ID_TUPLE && type_id != TYPE_ID_LIST {
        return fields;
    }
    let blocking_type = exception_class_bits(_py, BuiltinExc::BlockingIOError);
    let exact_blocking = class_bits != 0 && class_bits == blocking_type;
    unsafe {
        crate::object::seq_access::with_borrowed(args_ptr, |elems| {
            let Some(args) = OSErrorArguments::from_positional(elems) else {
                return;
            };
            fields.errno_bits = args.errno;
            fields.errno_value = oserror_integral_i64(_py, args.errno);
            fields.strerror_bits = args.strerror;
            match args.third_field(
                exact_blocking,
                |bits| oserror_integral_i64(_py, bits).is_some(),
                |bits| obj_from_bits(bits).is_none(),
            ) {
                Some(OSErrorThird::CharactersWritten(third)) => {
                    fields.characters_written_bits = Some(third);
                }
                Some(OSErrorThird::Filename(third)) => fields.filename_bits = third,
                None => {}
            }
            #[cfg(windows)]
            if let Some(winerror) = args.winerror {
                fields.winerror_bits = winerror;
                if let Some(winerror_value) = oserror_integral_i64(_py, winerror) {
                    let errno = crate::windows_abi::winerror_to_errno(winerror_value as i32) as i64;
                    fields.errno_value = Some(errno);
                    fields.errno_bits = int_bits_from_i64(_py, errno);
                }
            }
            if !exception_field_is_missing(fields.filename_bits)
                && let Some(filename2) = args.filename2
                && !obj_from_bits(filename2).is_none()
            {
                fields.filename2_bits = filename2;
            }
        });
    }
    fields
}

/// Return one owned tuple containing the CPython-visible `OSError.args`.
/// Filename state lives only in the typed tail, while Windows replaces arg 0
/// with the canonical errno translated from arg 3.
pub(super) fn oserror_stored_args(
    _py: &PyToken<'_>,
    fields: OSErrorFields,
    args_bits: u64,
) -> Option<u64> {
    let args_ptr = obj_from_bits(args_bits).as_ptr()?;
    if unsafe { object_type_id(args_ptr) } != TYPE_ID_TUPLE {
        return None;
    }
    let none = MoltObject::none().bits();
    let mut stored = [none; 5];
    let (len, changed) = unsafe {
        crate::object::seq_access::with_immutable_tuple_slice(args_ptr, |args| {
            if OSErrorArguments::from_positional(args).is_none() {
                return (args.len(), false);
            }
            stored[..args.len()].copy_from_slice(args);
            #[cfg(windows)]
            {
                stored[0] = fields.errno_bits;
            }
            let truncate = !exception_field_is_missing(fields.filename_bits);
            let len = if truncate { 2 } else { args.len() };
            let changed = truncate || stored[0] != args[0];
            (len, changed)
        })
        .expect("type-checked OSError args tuple")
    };
    if !changed {
        inc_ref_bits(_py, args_bits);
        return Some(args_bits);
    }
    let ptr = alloc_tuple(_py, &stored[..len]);
    (!ptr.is_null()).then(|| MoltObject::from_ptr(ptr).bits())
}

pub(crate) fn raise_os_error_errno<T: ExceptionSentinel>(
    _py: &PyToken<'_>,
    errno: i64,
    message: &str,
) -> T {
    let class_bits = exception_class_bits(_py, BuiltinExc::OSError);
    raise_os_error_errno_with_class(_py, class_bits, errno, message)
}

pub(crate) fn raise_os_error_errno_with_class<T: ExceptionSentinel>(
    _py: &PyToken<'_>,
    class_bits: u64,
    errno: i64,
    message: &str,
) -> T {
    raise_os_error_fields(_py, class_bits, errno, message, None)
}

/// `OSError(errno, message, filename)`.
pub(crate) fn raise_os_error_with_filename<T: ExceptionSentinel>(
    py: &PyToken<'_>,
    errno: i64,
    message: &str,
    filename: Option<u64>,
) -> T {
    let class_bits = exception_class_bits(py, BuiltinExc::OSError);
    raise_os_error_fields(py, class_bits, errno, message, filename)
}

fn raise_os_error_fields<T: ExceptionSentinel>(
    _py: &PyToken<'_>,
    class_bits: u64,
    errno: i64,
    message: &str,
    filename: Option<u64>,
) -> T {
    let errno_bits = MoltObject::from_int(errno).bits();
    let msg_ptr = alloc_string(_py, message.as_bytes());
    if msg_ptr.is_null() {
        return T::exception_sentinel();
    }
    let msg_bits = MoltObject::from_ptr(msg_ptr).bits();
    let fields = [errno_bits, msg_bits, filename.unwrap_or_default()];
    let fields = &fields[..2 + usize::from(filename.is_some())];
    let args_ptr = alloc_tuple(_py, fields);
    dec_ref_bits(_py, msg_bits);
    if args_ptr.is_null() {
        return T::exception_sentinel();
    }
    let args_bits = MoltObject::from_ptr(args_ptr).bits();
    let ptr = alloc_exception_from_class_bits(_py, class_bits, args_bits);
    dec_ref_bits(_py, args_bits);
    if !ptr.is_null() {
        record_exception_owned(_py, ptr);
    }
    T::exception_sentinel()
}

/// CPython `PyErr_SetFromErrno(class)` (Python/errors.c): raise
/// `class(errno, strerror(errno))`. An exact OSError class becomes its errno
/// subclass, as OSError's constructor maps it.
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub(crate) fn raise_errno_with_class<T: ExceptionSentinel>(
    py: &PyToken<'_>,
    class_bits: u64,
    errno: i32,
) -> T {
    raise_os_error_errno_with_class(py, class_bits, i64::from(errno), &strerror(errno))
}

/// The C library's message for `errno`, which CPython's OSError carries as
/// `strerror` (Rust's `io::Error` text appends " (os error N)").
#[cfg(windows)]
pub(crate) fn strerror(errno: i32) -> String {
    unsafe { std::ffi::CStr::from_ptr(libc::strerror(errno)) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
pub(crate) fn strerror(errno: i32) -> String {
    let mut buffer = [0 as libc::c_char; 256];
    // XSI strerror_r (the libc crate binds glibc's __xpg_strerror_r). For an
    // unknown errno it still writes the C library's "Unknown error" text and
    // returns EINVAL, so the buffer is the answer either way; 256 bytes hold
    // every message, and the zeroed tail keeps it NUL-terminated.
    unsafe { libc::strerror_r(errno, buffer.as_mut_ptr(), buffer.len() - 1) };
    unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn raise_os_error<T: ExceptionSentinel>(
    _py: &PyToken<'_>,
    err: std::io::Error,
    context: &str,
) -> T {
    #[cfg(target_arch = "wasm32")]
    let errno = molt_runtime_platform::synthetic_errno::from_io_error(&err).code() as i64;
    #[cfg(not(target_arch = "wasm32"))]
    let errno = err
        .raw_os_error()
        .map(|val| val as i64)
        .unwrap_or(libc::EIO as i64);
    let msg = if context.is_empty() {
        err.to_string()
    } else {
        format!("{context}: {}", err)
    };
    let msg = if msg.contains("Errno") {
        msg
    } else {
        format!("[Errno {errno}] {msg}")
    };
    raise_os_error_errno(_py, errno, &msg)
}

#[derive(Clone, Copy)]
pub(super) struct UnicodeErrorFields {
    encoding_bits: u64,
    object_bits: u64,
    start_bits: u64,
    end_bits: u64,
    reason_bits: u64,
    owned_object: bool,
}

impl UnicodeErrorFields {
    pub(super) fn write(self, py: &PyToken<'_>, exception_bits: u64) -> Result<(), &'static str> {
        let result = exception_typed_fields_replace_internal(
            py,
            exception_bits,
            &[
                (ExceptionTypedField::UnicodeEncoding, self.encoding_bits),
                (ExceptionTypedField::UnicodeObject, self.object_bits),
                (ExceptionTypedField::UnicodeStart, self.start_bits),
                (ExceptionTypedField::UnicodeEnd, self.end_bits),
                (ExceptionTypedField::UnicodeReason, self.reason_bits),
            ],
        );
        self.release_owned(py);
        result
    }

    fn release_owned(self, _py: &PyToken<'_>) {
        if self.owned_object {
            dec_ref_bits(_py, self.object_bits);
        }
        // Start and end are always converted ints this parse owns.
        dec_ref_bits(_py, self.start_bits);
        dec_ref_bits(_py, self.end_bits);
    }
}

/// CPython parses Unicode error positions with the `n` format: any
/// `__index__` object, converted to `Py_ssize_t`. Its refusals differ from the
/// attribute setter's ("an integer is required"). The result is an owned int.
fn unicode_error_position_arg(_py: &PyToken<'_>, bits: u64) -> Result<u64, ()> {
    let value = obj_from_bits(bits);
    if value
        .as_int()
        .is_some_and(|integer| isize::try_from(integer).is_ok())
    {
        return Ok(bits);
    }
    let message = crate::builtins::numbers::not_an_integer(_py, bits);
    let value = crate::builtins::numbers::index_bigint_from_obj(_py, bits, message).ok_or(())?;
    let Some(value) = value.to_isize() else {
        let _ = raise_exception::<u64>(
            _py,
            BuiltinExc::OverflowError,
            "Python int too large to convert to C ssize_t",
        );
        return Err(());
    };
    Ok(crate::builtins::numbers::int_bits_from_i64(
        _py,
        value as i64,
    ))
}

pub(super) fn unicode_error_fields_from_args(
    _py: &PyToken<'_>,
    kind: UnicodeErrorConstructor,
    args_bits: u64,
) -> Result<UnicodeErrorFields, ()> {
    let args_obj = obj_from_bits(args_bits);
    let Some(args_ptr) = args_obj.as_ptr() else {
        return Err(());
    };
    unsafe {
        if object_type_id(args_ptr) != TYPE_ID_TUPLE {
            return Err(());
        }
        let elems = crate::object::seq_access::pin_tuple(_py, args_ptr)
            .expect("type-checked UnicodeError args tuple must remain live");
        let Some(UnicodeErrorArguments {
            encoding,
            object: mut object_bits,
            start: start_bits,
            end: end_bits,
            reason: reason_bits,
        }) = kind.arguments(&elems)
        else {
            let expected = kind.positional_count();
            let msg = format!(
                "function takes exactly {expected} arguments ({} given)",
                elems.len()
            );
            let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &msg);
            return Err(());
        };
        // CPython's argument order: encode and translate parse `U U n n U`
        // (encoding, object as str, start, end, reason); decode parses
        // `U O n n U` and checks the object's buffer after the whole tuple.
        let builtins = builtin_classes(_py);
        if let Some(encoding_bits) = encoding
            && !isinstance_bits(_py, encoding_bits, builtins.str)
        {
            let msg = format!(
                "argument 1 must be str, not {}",
                object_type_name(_py, TypeNameForm::BadArgument, encoding_bits)
            );
            let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &msg);
            return Err(());
        }
        if kind != UnicodeErrorConstructor::Decode
            && !isinstance_bits(_py, object_bits, builtins.str)
        {
            let object_idx = kind.object_index() + 1;
            let msg = format!(
                "argument {object_idx} must be str, not {}",
                object_type_name(_py, TypeNameForm::BadArgument, object_bits)
            );
            let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &msg);
            return Err(());
        }
        let start_bits = unicode_error_position_arg(_py, start_bits)?;
        let end_bits = match unicode_error_position_arg(_py, end_bits) {
            Ok(bits) => bits,
            Err(()) => {
                dec_ref_bits(_py, start_bits);
                return Err(());
            }
        };
        let refuse = |message: String| {
            dec_ref_bits(_py, start_bits);
            dec_ref_bits(_py, end_bits);
            let _ = raise_exception::<u64>(_py, BuiltinExc::TypeError, &message);
            Err(())
        };
        if !isinstance_bits(_py, reason_bits, builtins.str) {
            let arg_index = kind.positional_count();
            return refuse(format!(
                "argument {arg_index} must be str, not {}",
                object_type_name(_py, TypeNameForm::BadArgument, reason_bits)
            ));
        }
        let mut owned_object = false;
        if matches!(kind, UnicodeErrorConstructor::Decode) {
            let not_bytes = || {
                format!(
                    "a bytes-like object is required, not '{}'",
                    object_type_name(_py, TypeNameForm::TpName100, object_bits)
                )
            };
            let Some(object_ptr) = obj_from_bits(object_bits).as_ptr() else {
                return refuse(not_bytes());
            };
            let Some(bytes) = bytes_like_slice(object_ptr) else {
                return refuse(not_bytes());
            };
            if object_type_id(object_ptr) != crate::TYPE_ID_BYTES {
                let bytes_ptr = alloc_bytes(_py, bytes);
                if bytes_ptr.is_null() {
                    dec_ref_bits(_py, start_bits);
                    dec_ref_bits(_py, end_bits);
                    return Err(());
                }
                object_bits = MoltObject::from_ptr(bytes_ptr).bits();
                owned_object = true;
            }
        }
        Ok(UnicodeErrorFields {
            encoding_bits: encoding.unwrap_or_else(exception_field_missing_bits),
            object_bits,
            start_bits,
            end_bits,
            reason_bits,
            owned_object,
        })
    }
}

/// The instance that the `__new__` body `slot` makes, before any `__init__`.
/// A member that the body does not fill keeps its empty value. A failed query
/// can leave an error on a complete object, so the instance ends here: the
/// caller gets the instance or the error.
pub(crate) fn alloc_exception_by_new(
    py: &PyToken<'_>,
    slot: molt_obj_model::ExceptionNewSlot,
    class: u64,
    args: u64,
) -> *mut u8 {
    let pointer = alloc_exception_by_slot(py, slot, class, args);
    if !pointer.is_null() && exception_pending(py) {
        dec_ref_bits(py, MoltObject::from_ptr(pointer).bits());
        return std::ptr::null_mut();
    }
    pointer
}

fn alloc_exception_by_slot(
    py: &PyToken<'_>,
    slot: molt_obj_model::ExceptionNewSlot,
    class: u64,
    args: u64,
) -> *mut u8 {
    use molt_obj_model::ExceptionNewStores;
    let keeps_args = match slot.stores() {
        ExceptionNewStores::All => return alloc_exception_from_class_bits(py, class, args),
        ExceptionNewStores::AllUnlessPythonInit => match init_reads_call(py, class) {
            Ok(false) => return alloc_exception_from_class_bits(py, class, args),
            Ok(true) => false,
            Err(()) => return std::ptr::null_mut(),
        },
        ExceptionNewStores::Args => true,
        ExceptionNewStores::ArgsOfSubclass => {
            !obj_from_bits(class).as_ptr().is_some_and(|class| unsafe {
                crate::object::class_storage::class_builtin_exception_kind(class)
                    .is_some_and(|kind| kind.spec().declared_new_slot() == Some(slot))
            })
        }
    };
    let args = if keeps_args {
        exception_normalize_args(py, args)
    } else {
        let empty = alloc_tuple(py, &[]);
        if empty.is_null() {
            return empty;
        }
        MoltObject::from_ptr(empty).bits()
    };
    if exception_pending(py) || obj_from_bits(args).is_none() {
        return std::ptr::null_mut();
    }
    let missing = exception_field_missing_bits();
    let pointer = alloc_exception_obj(py, class, missing, args, MoltObject::none().bits());
    dec_ref_bits(py, args);
    pointer
}

/// The instance after `__new__` and the builtin `__init__`, in one step.
pub(crate) fn alloc_exception_from_class_bits(
    _py: &PyToken<'_>,
    class_bits: u64,
    args_bits: u64,
) -> *mut u8 {
    let class_obj = obj_from_bits(class_bits);
    let Some(class_ptr) = class_obj.as_ptr() else {
        return std::ptr::null_mut();
    };
    unsafe {
        if object_type_id(class_ptr) != TYPE_ID_TYPE {
            return std::ptr::null_mut();
        }
        let mut class_bits = class_bits;
        let args_bits = exception_normalize_args(_py, args_bits);
        if obj_from_bits(args_bits).is_none() {
            return std::ptr::null_mut();
        }
        // A class's layout root is fixed when the class is created and is
        // inherited, so it answers "is a BaseExceptionGroup / OSError
        // subclass" with one load instead of an MRO walk.
        let layout = exception_layout_kind_for_class(_py, class_bits);
        if layout == ExceptionLayoutKind::Group {
            return alloc_exception_group_from_class_bits(_py, class_bits, args_bits);
        }
        let oserror_layout = layout == ExceptionLayoutKind::OSError;
        let stored_args_bits = if oserror_layout {
            let mut fields = oserror_fields_from_args(_py, class_bits, args_bits);
            // CPython promotes errno only for the canonical exact OSError.
            // Aliases already share that identity; names on subclasses are mutable.
            if class_bits == exception_class_bits(_py, BuiltinExc::OSError)
                && let Some(errno_val) = fields.errno_value
                && let Some(subclass) = oserror_subclass_for_errno(errno_val)
            {
                let mapped_bits = exception_class_bits(_py, subclass);
                if mapped_bits != 0 && obj_from_bits(mapped_bits).as_ptr().is_some() {
                    class_bits = mapped_bits;
                    // Field parsing depends on the class (exact BlockingIOError).
                    fields = oserror_fields_from_args(_py, class_bits, args_bits);
                }
            }
            let Some(stored) = oserror_stored_args(_py, fields, args_bits) else {
                dec_ref_bits(_py, args_bits);
                return std::ptr::null_mut();
            };
            stored
        } else {
            inc_ref_bits(_py, args_bits);
            args_bits
        };
        let msg_bits = exception_message_for_storage(_py, class_bits, stored_args_bits);
        let none_bits = MoltObject::none().bits();
        let mut ptr = alloc_exception_obj(_py, class_bits, msg_bits, stored_args_bits, none_bits);
        if !ptr.is_null()
            && exception_initialize_typed_fields_from_args(_py, ptr, args_bits).is_err()
        {
            dec_ref_bits(_py, MoltObject::from_ptr(ptr).bits());
            ptr = std::ptr::null_mut();
        }
        dec_ref_bits(_py, args_bits);
        dec_ref_bits(_py, stored_args_bits);
        dec_ref_bits(_py, msg_bits);
        ptr
    }
}

pub(crate) fn format_exception_with_traceback(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    sources: &mut PrintedSources,
) -> String {
    let mut rendered = String::new();
    let ok = with_saved_raised_exception(_py, || {
        let Some(chain) = crate::object::ops_sys::traceback_exception_chain(
            _py,
            MoltObject::from_ptr(ptr).bits(),
        ) else {
            return false;
        };
        for index in (0..chain.len()).rev() {
            if index + 1 < chain.len() {
                rendered.push('\n');
                rendered.push_str(chain[index + 1].separator.expect("linked exception"));
            }
            let ptr = obj_from_bits(chain[index].value.bits())
                .as_ptr()
                .expect("admitted exception");
            rendered.push_str(&format_single_exception(_py, ptr, sources));
            if exception_pending(_py) {
                return false;
            }
        }
        true
    });
    if ok { rendered } else { String::new() }
}

fn format_single_exception(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    sources: &mut PrintedSources,
) -> String {
    let mut out = String::new();
    let trace = match format_traceback(_py, ptr, sources) {
        Ok(trace) => trace,
        Err(_) => return out,
    };
    if let Some(trace) = trace {
        out.push_str(&trace);
    } else {
        // No traceback object attached — emit a minimal CPython-compatible
        // header from the frame stack.  Most module-level exceptions in
        // AOT-compiled code lack traceback objects because they're raised
        // by runtime intrinsics, not Python-level raise statements.
        out.push_str("Traceback (most recent call last):\n");
        if let Some((file, line, name, col, end_col)) = frame_stack_top_info(_py) {
            let source = sources.line(_py, file.as_bytes(), line);
            let frame = crate::object::ops_sys::TracebackPayloadFrame {
                filename: file.into_bytes(),
                lineno: line,
                end_lineno: line,
                colno: col,
                end_colno: end_col,
                name: name.into_bytes(),
                line: source,
            };
            let rendered = match crate::object::ops_sys::traceback_payload_format_frame(_py, &frame)
            {
                Ok(rendered) => rendered,
                Err(_) => return String::new(),
            };
            out.push_str(&String::from_utf8_lossy(&rendered));
        }
    }
    let bits = MoltObject::from_ptr(ptr).bits();
    if ExceptionStorage::for_exception(_py, bits).is_none() {
        return String::new();
    }
    // One exception-line authority with the traceback module. The raw slot
    // keeps a lazy payload lazy (reading `__traceback__` would materialize it
    // and drop its positions); an exception with no traceback reads the
    // executing frame.
    let trace_bits = unsafe { crate::exception_trace_bits(ptr) };
    let hint = if exception_field_is_missing(trace_bits) || obj_from_bits(trace_bits).is_none() {
        HintFrame::Executing
    } else {
        HintFrame::Traceback(trace_bits)
    };
    let mut line = traceback_format_exception_only_line(_py, 0, bits, Some(hint));
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    out.push_str(&String::from_utf8_lossy(&line));
    out
}

/// Diagnostics may render while the same exception is pending. The existing
/// raised-state transaction clears that input during dispatch and restores its
/// exact owner on success; a callback failure remains the new pending error.
pub(crate) fn format_exception_message(py: &PyToken<'_>, ptr: *mut u8) -> String {
    String::from_utf8_lossy(&format_exception_message_bytes(py, ptr)).into_owned()
}

pub(crate) fn format_exception_message_bytes(py: &PyToken<'_>, ptr: *mut u8) -> Vec<u8> {
    let mut rendered = Vec::new();
    with_saved_raised_exception(py, || {
        let bits = molt_exception_message_attached_body(py, MoltObject::from_ptr(ptr).bits());
        if exception_pending(py) {
            dec_ref_bits(py, bits);
            return false;
        }
        rendered =
            crate::object::ops_format::string_obj_bytes(obj_from_bits(bits)).unwrap_or_default();
        dec_ref_bits(py, bits);
        !exception_pending(py)
    });
    rendered
}

fn format_traceback(
    _py: &PyToken<'_>,
    ptr: *mut u8,
    sources: &mut PrintedSources,
) -> Result<Option<String>, u64> {
    let trace = exception_field(
        _py,
        MoltObject::from_ptr(ptr).bits(),
        ExceptionFieldSlot::Traceback,
    )
    .ok_or_else(|| MoltObject::none().bits())?;
    let trace_bits = trace.bits();
    if obj_from_bits(trace_bits).is_none() {
        return Ok(None);
    }
    let was_lazy = traceback_payload_is_lazy(trace_bits);
    let mut payload =
        crate::object::ops_sys::traceback_payload_from_source(_py, trace_bits, None, sources);
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    if !was_lazy {
        // The synthetic molt_main wrapper is not a Python traceback frame.
        payload.retain(|frame| !(frame.filename == b"<module>" && frame.name == b"<module>"));
    }
    if payload.is_empty() {
        return Ok(None);
    }
    let mut out = String::from("Traceback (most recent call last):\n");
    for entry in crate::object::ops_sys::traceback_payload_to_formatted_entries(_py, &payload)? {
        out.push_str(&String::from_utf8_lossy(&entry));
    }
    Ok(Some(out))
}
