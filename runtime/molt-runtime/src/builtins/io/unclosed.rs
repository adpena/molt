//! `_dealloc_warn`: what a stream says when it ends and nobody closed it.
//!
//! The finalizer sets `_finalizing` and calls `close`. That `close` then gives
//! the warning. Its source is the stream that ended, so a program that keeps the
//! record keeps that stream. A text stream and a buffered stream ask the stream
//! below, so a program can replace any answer. At the end of the chain a `FileIO`
//! warns about its descriptor. No answer fails: an error of a program is dropped,
//! as in CPython.
use super::*;
use crate::builtins::exceptions::run_unraisable_with_policy;
use crate::object::StreamLifecycle;
use crate::{BuiltinExc, NameId};
use molt_runtime_core::OwnedRuntimeValue;

/// Call `_dealloc_warn(source)` of `stream`, which can be any object.
pub(super) fn ask(py: &PyToken<'_>, stream: u64, source: u64) {
    let stream = OwnedRuntimeValue::retain(py.core_token(), stream);
    let answer = buffered::call(py, stream.bits(), NameId::PrivateDeallocWarn, Some(source));
    dec_ref_bits(py, answer);
    if exception_pending(py) {
        clear_exception(py);
    }
}

/// How the unraisable hook names a `file` that ended: the object of the report,
/// or its text from 3.14. A `repr` that fails leaves neither.
pub(super) fn finalizing(py: &PyToken<'_>, file: u64) -> (u64, Option<String>) {
    if !crate::object::ops_sys::runtime_target_at_least(py, 3, 14) {
        return (file, None);
    }
    let text = buffered::owned(py, crate::molt_repr_from_obj_attached_body(py, file));
    let message = if exception_pending(py) {
        clear_exception(py);
        None
    } else {
        string_obj_to_owned(obj_from_bits(text.bits()))
            .map(|file| format!("Exception ignored while finalizing file {file}"))
    };
    (MoltObject::none().bits(), message)
}

/// The body of `_dealloc_warn` of the binary stream at `pointer`. The caller
/// holds a reference to the stream and to `source`.
pub(super) unsafe fn warn(py: &PyToken<'_>, pointer: *mut u8, source: u64) {
    let handle = unsafe { &*file_handle_ptr(pointer) };
    if matches!(
        handle.lifecycle,
        StreamLifecycle::Uninitialized | StreamLifecycle::Detached
    ) {
        return;
    }
    if handle.buffer_bits != 0 && !obj_from_bits(handle.buffer_bits).is_none() {
        return ask(py, handle.buffer_bits, source);
    }
    // This is a `FileIO`, or the buffered stream of `open` with one inside it.
    if handle.closefd && !file_handle_is_closed(handle) {
        unsafe { warn_descriptor(py, pointer, source) };
    }
}

/// `fileio_dealloc_warn`. A filter can turn the warning into an exception, and
/// nobody is there to catch it.
#[cold]
unsafe fn warn_descriptor(py: &PyToken<'_>, pointer: *mut u8, source: u64) {
    // The report borrows the file, so its owner lives until the report ends.
    let owner = std::cell::OnceCell::new();
    run_unraisable_with_policy(
        py,
        || {
            // Only a buffered stream of `open` makes its raw stream here.
            let file = if unsafe { StreamClass::of_stream(py, pointer) }
                .is_some_and(StreamClass::is_buffered)
            {
                unsafe { file_handle_raw_bits(py, pointer) }.unwrap_or(MoltObject::none().bits())
            } else {
                let file = MoltObject::from_ptr(pointer).bits();
                inc_ref_bits(py, file);
                file
            };
            let _ = owner.set(buffered::owned(py, file));
            finalizing(py, file)
        },
        || {
            let mut message = b"unclosed file ".to_vec();
            message.extend(crate::object::ops_format::format_obj_bytes(
                py,
                obj_from_bits(source),
            ));
            if !exception_pending(py) {
                crate::builtins::warnings_ext::emit_resource_warning(py, source, message);
            }
            if exception_pending(py) && !buffered::pending_matches(py, BuiltinExc::Warning) {
                clear_exception(py);
            }
        },
    );
}

/// `FileIO._dealloc_warn` and that of the three buffered classes.
pub(crate) extern "C" fn io_dealloc_warn(context: u64, stream: u64, source: u64) -> u64 {
    let attached = unsafe { crate::PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(attached, py, {
        let Some(pointer) = obj_from_bits(stream)
            .as_ptr()
            .filter(|&pointer| unsafe { object_type_id(pointer) } == TYPE_ID_FILE_HANDLE)
        else {
            return raise_exception(py, BuiltinExc::TypeError, "expected file handle");
        };
        unsafe { warn(py, pointer, source) };
        MoltObject::none().bits()
    })
}
