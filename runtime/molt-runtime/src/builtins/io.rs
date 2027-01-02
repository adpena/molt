use crate::BuiltinExc;
use crate::PyToken;
#[cfg(target_arch = "wasm32")]
use crate::libc_compat as libc;
#[cfg(windows)]
use crate::windows_abi::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, FILE_NAME_NORMALIZED, FILE_TYPE_CHAR,
    GetConsoleMode, GetCurrentProcess, GetFileType, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
};

// Re-export path/glob/os functions so that `io::*` includes them
#[allow(unused_imports)]
pub use super::io_path::*;
pub(crate) use super::io_path_utils::*;
use crate::object::{
    MoltFileBackend, MoltMemoryBackend, MoltTextBackend, NEWLINE_KIND_CR, NEWLINE_KIND_CRLF,
    NEWLINE_KIND_LF,
};
use crate::*;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read, Seek, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[path = "io/buffered.rs"]
mod buffered;
#[path = "io/stream_class.rs"]
mod stream_class;
pub(crate) use stream_class::StreamClass;
#[path = "io/buffered_reader.rs"]
mod buffered_reader;
#[path = "io/raw_base.rs"]
mod raw_base;
pub(crate) use raw_base::{
    raw_io_base_read, raw_io_base_readall, raw_io_base_readinto, raw_io_base_write,
};
#[path = "io/base_defaults.rs"]
mod base_defaults;
pub(crate) use base_defaults::{
    base_default, buffered_base_readinto, buffered_base_readinto1, buffered_base_write, declares,
    io_base_check_readable, io_base_check_seekable, io_base_check_writable, io_base_fileno,
    io_base_isatty, io_base_iter, io_base_next, io_base_readline, io_base_readlines, io_base_seek,
    io_base_tell, io_base_truncate, io_base_unable, io_base_writelines, stream_base_read,
    stream_base_read1, text_base_readline, text_base_write,
};

#[path = "io/buffered_writer.rs"]
mod buffered_writer;

#[path = "io/native_classes.rs"]
mod native_classes;
pub(crate) use native_classes::{io_detach_owned_edges, io_visit_owned_edges};
pub(crate) use native_classes::{
    newline_decoder_decode, newline_decoder_getstate, newline_decoder_init,
    newline_decoder_newlines, newline_decoder_reset, newline_decoder_setstate, rw_pair_close,
    rw_pair_closed, rw_pair_flush, rw_pair_init, rw_pair_isatty, rw_pair_peek, rw_pair_read,
    rw_pair_read1, rw_pair_readable, rw_pair_readinto, rw_pair_readinto1, rw_pair_writable,
    rw_pair_write,
};

#[path = "io/buffer.rs"]
mod buffer;
#[cfg(test)]
use buffer::file_remaining_bytes_hint;
use buffer::{
    backend_flush, backend_seek, backend_tell, backend_truncate, backend_write_bytes,
    buffered_read_bytes, buffered_read_into, clear_read_buffer, clear_write_buffer,
    file_read1_bytes, flush_write_buffer, host_file_seek, memory_backend_bits,
    memory_backend_bytes, rewind_read_buffer, unread_bytes,
};
#[path = "io/handle.rs"]
mod handle;
use handle::{
    VfsWritebackEntry, alloc_stream, file_handle_mode, file_handle_raw_bits,
    vfs_writeback_register, vfs_writeback_take,
};
#[path = "io/closed.rs"]
mod closed;
#[path = "io/lifecycle.rs"]
mod lifecycle;
use lifecycle::physical_state as file_handle_physical_state;
pub(crate) use lifecycle::{
    file_handle_is_closed, file_handle_require_attached, prepare_retirement, retire,
};
#[path = "io/text.rs"]
mod text;
pub(crate) use text::layer::TextLayer;
use text::layer::{self, BufferFacts, TextSettings};
use text::*;
#[path = "io/open.rs"]
mod open;
pub(crate) use open::dup_fd;
#[cfg(all(unix, not(target_os = "linux"), molt_net))]
pub(crate) use open::set_close_on_exec;
#[cfg(windows)]
use open::windows_handle_isatty;
use open::{optional_text_argument, validate_newline};
#[cfg(windows)]
pub(crate) use open::{windows_crt_fd_from_handle, windows_path_from_handle};
pub use {
    open::molt_file_io_init, open::molt_file_open, open::molt_file_open_ex,
    open::molt_io_open_code, open::molt_open_builtin, open::molt_sys_stderr, open::molt_sys_stdin,
    open::molt_sys_stdout,
};
pub(crate) use {
    open::molt_sys_stderr_attached_body, open::molt_sys_stdin_attached_body,
    open::molt_sys_stdout_attached_body,
};
#[path = "io/construct.rs"]
mod construct;
#[cfg(test)]
pub(crate) use construct::{call_stream_class, molt_buffered_init_attached_body};
pub(crate) use construct::{io_stream_new, new_stream};
pub use {
    construct::molt_buffered_init, construct::molt_bytesio_init, construct::molt_io_class,
    construct::molt_io_default_buffer_size, construct::molt_io_text_encoding,
    construct::molt_stringio_init, construct::molt_text_io_wrapper_init,
};
#[path = "io/read.rs"]
mod read;
pub(crate) use read::molt_file_readline_attached_body;
#[cfg(test)]
pub(crate) use read::{
    molt_file_getbuffer_attached_body, molt_file_getvalue_attached_body,
    molt_file_readinto_attached_body,
};
pub use {
    read::molt_file_getbuffer, read::molt_file_getvalue, read::molt_file_peek,
    read::molt_file_read, read::molt_file_read1, read::molt_file_readall, read::molt_file_readinto,
    read::molt_file_readinto1, read::molt_file_readline, read::molt_file_readlines,
};
#[path = "io/write.rs"]
mod write;
#[cfg(test)]
pub(crate) use write::molt_file_close_attached_body;
pub(crate) use write::{io_base_close, io_base_flush};
pub use {
    write::molt_file_close, write::molt_file_flush, write::molt_file_write,
    write::molt_file_writelines,
};
pub(crate) use {write::molt_file_flush_attached_body, write::molt_file_write_attached_body};
#[path = "io/control.rs"]
mod control;
pub(crate) use control::{io_base_check_closed, io_base_exit, io_base_finalize};
#[cfg(test)]
pub(crate) use control::{
    molt_file_seek_attached_body, molt_file_tell_attached_body, molt_file_truncate_attached_body,
};
pub use {
    control::molt_file_detach, control::molt_file_enter, control::molt_file_exit,
    control::molt_file_exit_method, control::molt_file_fileno, control::molt_file_isatty,
    control::molt_file_iter, control::molt_file_next, control::molt_file_readable,
    control::molt_file_reconfigure, control::molt_file_seek, control::molt_file_seekable,
    control::molt_file_tell, control::molt_file_truncate, control::molt_file_writable,
};

#[path = "io/unclosed.rs"]
mod unclosed;
pub(crate) use unclosed::io_dealloc_warn;
#[path = "io/repr.rs"]
mod repr;
pub(crate) use repr::io_stream_repr;
#[path = "io/attributes.rs"]
mod attributes;
pub use attributes::molt_io_member_get;
pub(crate) use attributes::{io_member_delete, io_member_set, io_publish_members};

// IOBase's marker is an ordinary attribute: its presence, even with a false
// value, closes the base protocol independently of a concrete stream's backend.
fn io_base_is_closed(py: &PyToken<'_>, object: u64) -> Result<bool, u64> {
    let Some(name) = crate::NameId::PrivateIOBaseClosed.owned_bits(py) else {
        return Err(MoltObject::none().bits());
    };
    let _name = PtrDropGuard::new(py, obj_from_bits(name).as_ptr().unwrap());
    let value = crate::builtins::platform::getattr_optional_bits(py, object, name)?;
    if let Some(value) = value {
        dec_ref_bits(py, value);
        Ok(true)
    } else {
        Ok(false)
    }
}

// Ordinary attribute lookup deliberately honors instance and subclass overrides.
// The callable is owned, and no file backing borrow or lock crosses the call.
fn io_call_noargs(py: &PyToken<'_>, object: u64, name: crate::NameId) -> u64 {
    let Some(name) = name.owned_bits(py) else {
        return MoltObject::none().bits();
    };
    let _name = PtrDropGuard::new(py, obj_from_bits(name).as_ptr().unwrap());
    let callable = molt_getattr_builtin_attached_body(py, object, name, missing_bits(py));
    let _callable = obj_from_bits(callable)
        .as_ptr()
        .map(|__ptr| PtrDropGuard::new(py, __ptr));
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    unsafe { call_callable0(py, callable) }
}

// Close has two fallible phases. The second failure owns the raised indicator
// and chains the first; otherwise restore the first error after retirement.
fn io_chain_close_error(py: &PyToken<'_>, previous: crate::builtins::exceptions::RaisedSnapshot) {
    use crate::builtins::exceptions::{
        ExceptionFieldSlot, RaisedSnapshot, exception_replace_field_bits, resolve_raised,
        take_raised,
    };
    let prior = match previous {
        RaisedSnapshot::None => return,
        RaisedSnapshot::Thread(bits) | RaisedSnapshot::Task(_, bits) => bits,
    };
    let current = take_raised(py);
    match current {
        RaisedSnapshot::None => resolve_raised(py, &mut Some(previous)),
        RaisedSnapshot::Thread(bits) | RaisedSnapshot::Task(_, bits) => {
            // CPython's close chain retains even an explicitly repeated error
            // as its own context; both values are canonical raised owners.
            exception_replace_field_bits(py, bits, ExceptionFieldSlot::Context, prior)
                .expect("raised IO errors must admit exception context");
            resolve_raised(py, &mut Some(current));
            dec_ref_bits(py, prior);
        }
    }
}

// CPython Modules/_io/_iomodule.h increased this default in Python 3.14.
// Native constructors, open/stdio and both Python facades share this authority.
pub(crate) fn default_buffer_size(py: &PyToken<'_>) -> i64 {
    if crate::object::ops_sys::runtime_target_at_least(py, 3, 14) {
        128 * 1024
    } else {
        8 * 1024
    }
}

/// The buffer that `open` and the standard streams take without a size. It
/// follows the block size of the file (`FileIO._blksize`).
fn file_buffer_size(py: &PyToken<'_>, block: Option<i64>) -> i64 {
    let default = default_buffer_size(py);
    match block.filter(|&block| block > 1) {
        None => default,
        Some(block) if crate::object::ops_sys::runtime_target_at_least(py, 3, 14) => {
            block.min(8 * 1024 * 1024).max(default)
        }
        Some(block) => block,
    }
}

/// `st_blksize`, on the systems that have it.
fn block_size(metadata: &std::fs::Metadata) -> Option<i64> {
    #[cfg(unix)]
    {
        i64::try_from(std::os::unix::fs::MetadataExt::blksize(metadata)).ok()
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

pub(crate) struct IoRuntimeState {
    pub(crate) sys_stdin_handle_bits: AtomicU64,
    pub(crate) sys_stdout_handle_bits: AtomicU64,
    pub(crate) sys_stderr_handle_bits: AtomicU64,
    vfs_writebacks: Mutex<HashMap<usize, VfsWritebackEntry>>,
}

impl IoRuntimeState {
    pub(crate) fn new() -> Self {
        Self {
            sys_stdin_handle_bits: AtomicU64::new(0),
            sys_stdout_handle_bits: AtomicU64::new(0),
            sys_stderr_handle_bits: AtomicU64::new(0),
            vfs_writebacks: Mutex::new(HashMap::new()),
        }
    }

    fn stdio_slots(&self) -> [&AtomicU64; 3] {
        [
            &self.sys_stdin_handle_bits,
            &self.sys_stdout_handle_bits,
            &self.sys_stderr_handle_bits,
        ]
    }
}

pub(crate) fn io_clear_runtime_state(
    _py: &PyToken<'_>,
    state: &crate::state::RuntimeState,
) -> bool {
    crate::gil_assert();
    let handles = state
        .io
        .stdio_slots()
        .map(|slot| slot.swap(0, Ordering::AcqRel));
    let writebacks = {
        let mut registry = state.io.vfs_writebacks.lock().unwrap();
        std::mem::take(&mut *registry)
    };
    let changed = handles.iter().any(|&bits| bits != 0) || !writebacks.is_empty();
    // Detach the entire owner cohort before flush/decref or backend destruction
    // can publish a replacement for the next shutdown fixed-point pass.
    for bits in handles {
        if bits != 0 && !obj_from_bits(bits).is_none() {
            let _ = molt_file_flush_attached_body(_py, bits);
            if exception_pending(_py) {
                clear_exception(_py);
            }
            dec_ref_bits(_py, bits);
        }
    }
    drop(writebacks);
    changed
}

/// One selected mount route. A mounted miss never retries the host filesystem.
pub(crate) type VfsPathRoute = (String, Arc<dyn crate::vfs::VfsBackend>, String);

pub(crate) fn selected_vfs_route(
    py: &PyToken<'_>,
    path: &std::path::Path,
) -> Result<Option<VfsPathRoute>, u64> {
    let Some(vfs) = runtime_state(py).get_vfs() else {
        return Ok(None);
    };
    if let Some(path) = path.to_str() {
        return Ok(vfs.resolve(path));
    }
    // The VFS namespace is UTF-8, while native POSIX paths are arbitrary bytes.
    // Normalize in bytes before selecting a mount; never replace invalid bytes
    // with U+FFFD and accidentally select a different mounted filename.
    let raw = molt_runtime_platform::path_text::path_normpath_raw(
        path.as_os_str().as_encoded_bytes(),
        b'/',
    );
    match std::str::from_utf8(&raw) {
        Ok(path) => Ok(vfs.resolve(path)),
        Err(error) => {
            let prefix =
                std::str::from_utf8(&raw[..error.valid_up_to()]).expect("valid UTF-8 prefix");
            if vfs.resolve(prefix).is_some() {
                Err(raise_exception::<u64>(
                    py,
                    BuiltinExc::UnicodeError,
                    "mounted VFS paths must be valid UTF-8",
                ))
            } else {
                Ok(None)
            }
        }
    }
}

fn admit_metadata_routes(
    py: &PyToken<'_>,
    operation: OperationId,
    routes: [Option<&VfsPathRoute>; 2],
) -> Result<(), u64> {
    let mut requirements = [None, None];
    for (requirement, route) in requirements.iter_mut().zip(routes) {
        if let Some((prefix, _, _)) = route {
            *requirement = Some(
                crate::vfs::caps::mount_requirements(prefix, true, false).map_err(|error| {
                    raise_exception::<u64>(py, BuiltinExc::PermissionError, &error.to_string())
                })?,
            );
        }
    }
    let capabilities = requirements
        .into_iter()
        .flatten()
        .flat_map(crate::vfs::caps::MountRequirements::capabilities)
        .map(crate::async_rt::channels::CapabilityName::from_mount);
    crate::require_operation_with_capabilities(
        py,
        operation,
        crate::audit::AuditArgs::None,
        capabilities,
    )
}

/// Canonical POSIX errno after the host/VFS boundary. Native Windows errors
/// cross the existing Win32 mapping exactly once; VFS errors are already errno.
#[derive(Debug)]
pub(crate) struct PathIoError {
    pub errno: i32,
    message: String,
}
impl PathIoError {
    pub(crate) fn canonical(errno: i32, message: &str) -> Self {
        Self {
            errno,
            message: message.into(),
        }
    }
    pub(crate) fn from_native(error: std::io::Error) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let raw = error.raw_os_error();
        #[cfg(windows)]
        let errno = raw
            .map(crate::windows_abi::winerror_to_errno)
            .unwrap_or(libc::EIO);
        #[cfg(target_arch = "wasm32")]
        let errno = molt_runtime_platform::synthetic_errno::from_io_error(&error).code();
        #[cfg(all(not(windows), not(target_arch = "wasm32")))]
        let errno = raw.unwrap_or(libc::EIO);
        Self {
            errno,
            message: error.to_string(),
        }
    }
    /// `PyErr_SetFromErrnoWithFilenameObject(OSError, filename)`, and without a
    /// filename `PyErr_SetFromErrno(OSError)`.
    pub(crate) fn raise_errno(&self, py: &PyToken<'_>, filename: Option<u64>) -> u64 {
        crate::builtins::exceptions::raise_os_error_with_filename(
            py,
            i64::from(self.errno),
            &self.strerror(),
            filename,
        )
    }
    /// The C library's text for the errno. A WASM guest has the text of the
    /// error itself, without the number that Rust adds.
    fn strerror(&self) -> String {
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::builtins::exceptions::strerror(self.errno)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let text = self.message.split(" (os error ").next();
            text.unwrap_or_default().to_owned()
        }
    }
    pub(crate) fn raise(&self, py: &PyToken<'_>, operation: &str) -> u64 {
        raise_os_error_errno::<u64>(
            py,
            i64::from(self.errno),
            &format!("{operation}: {}", self.message),
        )
    }
}

fn metadata_vfs_error(error: crate::vfs::VfsError) -> PathIoError {
    let message = error.to_string();
    let errno = match error {
        crate::vfs::VfsError::NotFound => libc::ENOENT,
        crate::vfs::VfsError::PermissionDenied => libc::EACCES,
        crate::vfs::VfsError::ReadOnly => libc::EROFS,
        crate::vfs::VfsError::NotDirectory => libc::ENOTDIR,
        crate::vfs::VfsError::IsDirectory => libc::EISDIR,
        crate::vfs::VfsError::AlreadyExists => libc::EEXIST,
        _ => libc::EIO,
    };
    PathIoError { errno, message }
}

fn metadata_on_route(
    path: &std::path::Path,
    route: Option<&VfsPathRoute>,
    follow: bool,
) -> Result<molt_runtime_platform::stat_support::PathMetadata, PathIoError> {
    use molt_runtime_platform::stat_support::PathMetadata;
    match route {
        Some((_, backend, relative)) => backend
            .stat(relative)
            .map(|value| {
                PathMetadata::from_virtual(
                    value.is_file,
                    value.is_dir,
                    value.readonly,
                    value.size,
                    value.mtime,
                )
            })
            .map_err(metadata_vfs_error),
        None => {
            #[cfg(windows)]
            {
                PathMetadata::from_windows_path(path, follow).map_err(PathIoError::from_native)
            }
            #[cfg(not(windows))]
            {
                if follow {
                    std::fs::metadata(path)
                } else {
                    std::fs::symlink_metadata(path)
                }
                .map(|metadata| PathMetadata::from_host(&metadata))
                .map_err(PathIoError::from_native)
            }
        }
    }
}

fn validate_metadata_path(py: &PyToken<'_>, path: &std::path::Path) -> Result<(), u64> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        Err(raise_exception::<u64>(
            py,
            BuiltinExc::ValueError,
            "embedded null byte",
        ))
    } else {
        Ok(())
    }
}

/// Admission errors remain outside the OS-result domain: predicate suppression
/// may consume a filesystem failure, never a missing capability.
pub(crate) fn path_metadata(
    py: &PyToken<'_>,
    path: &std::path::Path,
    follow: bool,
    operation: OperationId,
) -> Result<Result<molt_runtime_platform::stat_support::PathMetadata, PathIoError>, u64> {
    validate_metadata_path(py, path)?;
    let route = selected_vfs_route(py, path)?;
    admit_metadata_routes(py, operation, [route.as_ref(), None])?;
    Ok(metadata_on_route(path, route.as_ref(), follow))
}

pub(crate) fn path_read_link(
    py: &PyToken<'_>,
    path: &std::path::Path,
    operation: OperationId,
) -> Result<Result<std::path::PathBuf, PathIoError>, u64> {
    validate_metadata_path(py, path)?;
    let route = selected_vfs_route(py, path)?;
    admit_metadata_routes(py, operation, [route.as_ref(), None])?;
    Ok(match route {
        Some((_, backend, relative)) => match backend.stat(&relative) {
            Ok(_) => Err(PathIoError {
                errno: libc::EINVAL,
                message: "not a symbolic link".into(),
            }),
            Err(error) => Err(metadata_vfs_error(error)),
        },
        None => std::fs::read_link(path).map_err(PathIoError::from_native),
    })
}

#[cfg(target_os = "wasi")]
fn wasi_file_identity(path: &std::path::Path) -> Result<(u64, u64), PathIoError> {
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|error| PathIoError::from_native(error.into()))?;
    let mut stat = std::mem::MaybeUninit::<::libc::stat>::uninit();
    if unsafe { ::libc::stat(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(PathIoError::from_native(std::io::Error::last_os_error()));
    }
    let stat = unsafe { stat.assume_init() };
    if stat.st_ino == 0 {
        // The host gives no identity, so no two paths are proved the same.
        return Err(PathIoError::canonical(libc::ENOTSUP, "file identity"));
    }
    Ok((stat.st_ino, stat.st_dev))
}

pub(crate) fn paths_same_file(
    py: &PyToken<'_>,
    left: &std::path::Path,
    right: &std::path::Path,
    operation: OperationId,
) -> Result<Result<bool, PathIoError>, u64> {
    validate_metadata_path(py, left)?;
    validate_metadata_path(py, right)?;
    let left_route = selected_vfs_route(py, left)?;
    let right_route = selected_vfs_route(py, right)?;
    admit_metadata_routes(py, operation, [left_route.as_ref(), right_route.as_ref()])?;
    let compare = || {
        let left_metadata = metadata_on_route(left, left_route.as_ref(), true)?;
        let right_metadata = metadata_on_route(right, right_route.as_ref(), true)?;
        match (&left_route, &right_route) {
            (Some((_, left_backend, left_name)), Some((_, right_backend, right_name))) => {
                Ok(Arc::ptr_eq(left_backend, right_backend) && left_name == right_name)
            }
            (None, None) => {
                // CPython's samestat: the same (st_ino, st_dev) pair.
                #[cfg(any(unix, windows))]
                {
                    Ok(left_metadata.fields[1..3] == right_metadata.fields[1..3])
                }
                // The same pair. `std` does not give it, nor a canonical path.
                #[cfg(target_os = "wasi")]
                {
                    let _ = (left_metadata, right_metadata);
                    Ok(wasi_file_identity(left)? == wasi_file_identity(right)?)
                }
                #[cfg(not(any(unix, windows, target_os = "wasi")))]
                {
                    let _ = (left_metadata, right_metadata);
                    Ok(
                        std::fs::canonicalize(left).map_err(PathIoError::from_native)?
                            == std::fs::canonicalize(right).map_err(PathIoError::from_native)?,
                    )
                }
            }
            _ => Ok(false),
        }
    };
    Ok(compare())
}

fn raise_vfs_error(py: &PyToken<'_>, error: crate::vfs::VfsError, path: &str) -> u64 {
    let message = format!("{error}: '{path}'");
    let kind = match error {
        crate::vfs::VfsError::NotFound => BuiltinExc::FileNotFoundError,
        crate::vfs::VfsError::AlreadyExists => BuiltinExc::FileExistsError,
        crate::vfs::VfsError::PermissionDenied | crate::vfs::VfsError::ReadOnly => {
            BuiltinExc::PermissionError
        }
        crate::vfs::VfsError::IsDirectory => BuiltinExc::IsADirectoryError,
        _ => BuiltinExc::OSError,
    };
    raise_exception::<u64>(py, kind, &message)
}

#[cfg(test)]
#[path = "io/tests.rs"]
mod tests;
