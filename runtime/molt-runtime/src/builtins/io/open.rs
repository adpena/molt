use super::*;
use crate::BuiltinExc;
use crate::runtime_flags::{self, RuntimeFlag};
use molt_runtime_core::OwnedRuntimeValue;
#[cfg(not(windows))]
use std::io::IsTerminal;

/// What one open asks of its file.
#[derive(Clone, Copy, Default)]
struct Access {
    readable: bool,
    writable: bool,
    append: bool,
    create: bool,
    truncate: bool,
    create_new: bool,
}

const ONE_KIND: &str =
    "Must have exactly one of create/read/write/append mode and at most one plus";

impl Access {
    /// Add one of the letters `r`, `w`, `a` and `x`.
    fn select(&mut self, letter: char) {
        match letter {
            'r' => self.readable = true,
            'w' => self.truncate = true,
            'a' => self.append = true,
            _ => self.create_new = true,
        }
        if letter != 'r' {
            self.writable = true;
            self.create = true;
        }
    }

    fn update(&mut self) {
        self.readable = true;
        self.writable = true;
    }

    fn options(self) -> OpenOptions {
        let mut options = OpenOptions::new();
        options
            .read(self.readable)
            .write(self.writable)
            .append(self.append)
            .truncate(self.truncate)
            .create(self.create)
            .create_new(self.create_new);
        options
    }

    /// The flags that an opener gets.
    fn flags(self) -> i32 {
        let mut flags = match (self.readable, self.writable) {
            (true, false) => libc::O_RDONLY,
            (false, true) => libc::O_WRONLY,
            _ => libc::O_RDWR,
        };
        for (asked, flag) in [
            (self.append, libc::O_APPEND),
            (self.create, libc::O_CREAT),
            (self.truncate, libc::O_TRUNC),
            (self.create_new, libc::O_EXCL),
        ] {
            if asked {
                flags |= flag;
            }
        }
        #[cfg(unix)]
        {
            flags |= libc::O_CLOEXEC;
        }
        #[cfg(windows)]
        {
            flags |= libc::O_BINARY | libc::O_NOINHERIT;
        }
        flags
    }

    fn operation(self) -> crate::OperationId {
        match (self.readable, self.writable) {
            (true, true) => crate::OperationId::IoOpenReadwrite,
            (true, false) => crate::OperationId::IoOpenRead,
            _ => crate::OperationId::IoOpenWrite,
        }
    }
}

/// The mode of `open`, and whether it asks for a text stream.
fn parse_open_mode(mode: &str) -> Result<(Access, bool), String> {
    let invalid = || Err(format!("invalid mode: '{mode}'"));
    let mut access = Access::default();
    let mut kinds = 0;
    let [mut text, mut binary] = [false; 2];
    for (index, letter) in mode.char_indices() {
        match letter {
            'r' | 'w' | 'a' | 'x' => {
                access.select(letter);
                kinds += 1;
            }
            '+' => access.update(),
            't' => text = true,
            'b' => binary = true,
            _ => return invalid(),
        }
        if mode[index + letter.len_utf8()..].contains(letter) {
            return invalid();
        }
    }
    if text && binary {
        return Err("can't have text and binary mode at once".to_owned());
    }
    match kinds {
        0 => Err(ONE_KIND.to_owned()),
        1 => Ok((access, !binary)),
        _ => Err("must have exactly one of create/read/write/append mode".to_owned()),
    }
}

/// The mode of `FileIO.__init__`. Each run adds to what the stream can do, and
/// a refused mode keeps the letters before the error (Modules/_io/fileio.c).
fn parse_file_mode(handle: &mut MoltFileHandle, mode: &str) -> Result<Access, String> {
    let mut access = Access::default();
    let [mut kind, mut plus] = [false; 2];
    for letter in mode.chars() {
        match letter {
            'r' | 'w' | 'a' | 'x' => {
                if std::mem::replace(&mut kind, true) {
                    return Err(ONE_KIND.to_owned());
                }
                access.select(letter);
                if !handle.mode.contains(letter) {
                    handle.mode.push(letter);
                }
            }
            'b' => {}
            '+' => {
                if std::mem::replace(&mut plus, true) {
                    return Err(ONE_KIND.to_owned());
                }
                access.update();
            }
            _ => {
                let shown = &mode.as_bytes()[..mode.len().min(200)];
                return Err(format!("invalid mode: {}", String::from_utf8_lossy(shown)));
            }
        }
        handle.readable |= access.readable;
        handle.writable |= access.writable;
    }
    if !kind {
        return Err(ONE_KIND.to_owned());
    }
    access.readable = handle.readable;
    access.writable = handle.writable;
    Ok(access)
}

/// The `mode` argument of `callable`, as Argument Clinic converts it.
fn mode_argument(py: &PyToken<'_>, bits: u64, callable: &str) -> Result<String, u64> {
    let Some(mode) = string_obj_to_owned(obj_from_bits(bits)) else {
        let found = crate::object::ops::argument_type_name(py, bits);
        let message = format!("{callable}() argument 'mode' must be str, not {found}");
        return Err(raise_exception(py, BuiltinExc::TypeError, &message));
    };
    if mode.contains('\0') {
        let message = "embedded null character";
        return Err(raise_exception(py, BuiltinExc::ValueError, message));
    }
    Ok(mode)
}

/// The `str or None` argument `name` of `callable`.
pub(super) fn optional_text_argument(
    py: &PyToken<'_>,
    bits: u64,
    callable: &str,
    name: &str,
) -> Option<String> {
    let obj = obj_from_bits(bits);
    if obj.is_none() {
        return None;
    }
    if let Some(text) = string_obj_to_owned(obj) {
        return Some(text);
    }
    let type_name = class_name_for_error(type_of_bits(py, bits));
    let msg = format!("{callable}() argument '{name}' must be str or None, not {type_name}");
    raise_exception::<_>(py, BuiltinExc::TypeError, &msg)
}

/// Whether `newline` names a line ending, or its ValueError.
pub(super) fn validate_newline(py: &PyToken<'_>, newline: Option<&str>) -> bool {
    match newline {
        None | Some("" | "\n" | "\r" | "\r\n") => true,
        Some(text) => {
            let msg = format!("illegal newline value: {text}");
            let _ = raise_exception::<u64>(py, BuiltinExc::ValueError, &msg);
            false
        }
    }
}

pub(super) fn newline_argument(py: &PyToken<'_>, bits: u64, callable: &str) -> Option<String> {
    let newline = optional_text_argument(py, bits, callable, "newline");
    validate_newline(py, newline.as_deref()).then_some(newline)?
}

#[cfg(unix)]
fn file_from_fd(fd: i64) -> Option<std::fs::File> {
    use std::os::fd::FromRawFd;
    let fd = libc::c_int::try_from(fd).ok()?;
    if fd < 0 {
        return None;
    }
    // `File::from_raw_fd` will happily wrap an invalid fd; validate upfront so
    // `open(fd)` matches CPython and raises immediately for EBADF.
    let rc = unsafe { libc::fcntl(fd as libc::c_int, libc::F_GETFD) };
    if rc < 0 {
        return None;
    }
    Some(unsafe { std::fs::File::from_raw_fd(fd) })
}

#[cfg(windows)]
fn file_from_fd(fd: i64) -> Option<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    let fd = libc::c_int::try_from(fd).ok()?;
    let handle = unsafe { libc::get_osfhandle(fd) };
    if handle == -1 {
        return None;
    }
    let dup = duplicate_handle(handle as *mut std::ffi::c_void)?;
    Some(unsafe { std::fs::File::from_raw_handle(dup as *mut _) })
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
fn file_from_fd(fd: i64) -> Option<std::fs::File> {
    use std::os::wasi::io::FromRawFd;
    let fd = std::os::wasi::io::RawFd::try_from(fd).ok()?;
    Some(unsafe { std::fs::File::from_raw_fd(fd) })
}

#[cfg(all(
    not(any(unix, windows)),
    not(all(target_arch = "wasm32", target_os = "wasi"))
))]
fn file_from_fd(_fd: i64) -> Option<std::fs::File> {
    None
}

/// Close `fd` on exec: PEP 446, no descriptor that Python code or the runtime
/// creates is inherited unless the program asks for it. Linux sets the flag
/// when it makes the descriptor.
#[cfg(unix)]
pub(crate) fn set_close_on_exec(fd: libc::c_int) -> std::io::Result<()> {
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// A duplicate that a child process does not inherit.
#[cfg(unix)]
pub(crate) fn dup_fd(fd: i64) -> Option<i64> {
    let fd = libc::c_int::try_from(fd).ok()?;
    if fd < 0 {
        return None;
    }
    let duped = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if duped < 0 { None } else { Some(duped as i64) }
}

#[cfg(windows)]
pub(crate) fn dup_fd(fd: i64) -> Option<i64> {
    let fd = libc::c_int::try_from(fd).ok()?;
    if fd < 0 {
        return None;
    }
    let duped = unsafe { libc::dup(fd) };
    if duped < 0 {
        return None;
    }
    if molt_runtime_platform::windows_abi::clear_descriptor_inheritance(duped).is_err() {
        unsafe { libc::close(duped) };
        return None;
    }
    Some(duped as i64)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn dup_fd(_fd: i64) -> Option<i64> {
    None
}

#[cfg(windows)]
pub(super) fn windows_handle_isatty(handle: *mut std::ffi::c_void) -> bool {
    if handle.is_null() || handle as isize == -1 {
        return false;
    }
    unsafe {
        let file_type = GetFileType(handle);
        if file_type != FILE_TYPE_CHAR {
            return false;
        }
        let mut mode: u32 = 0;
        GetConsoleMode(handle, &mut mode as *mut u32) != 0
    }
}

#[cfg(windows)]
fn duplicate_handle(handle: *mut std::ffi::c_void) -> Option<*mut std::ffi::c_void> {
    if handle.is_null() || handle as isize == -1 {
        return None;
    }
    unsafe {
        let process = GetCurrentProcess();
        let mut dup: *mut std::ffi::c_void = std::ptr::null_mut();
        let ok = DuplicateHandle(
            process,
            handle,
            process,
            &mut dup as *mut *mut std::ffi::c_void,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        );
        if ok == 0 { None } else { Some(dup) }
    }
}

#[cfg(windows)]
pub(crate) fn windows_path_from_handle(handle: *mut std::ffi::c_void) -> Option<String> {
    if handle.is_null() || handle as isize == -1 {
        return None;
    }
    let flags = FILE_NAME_NORMALIZED | VOLUME_NAME_DOS;
    let needed = unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, flags) };
    if needed == 0 {
        return None;
    }
    let mut buf: Vec<u16> = vec![0u16; needed as usize + 1];
    let wrote =
        unsafe { GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, flags) };
    if wrote == 0 {
        return None;
    }
    let mut text = String::from_utf16_lossy(&buf[..wrote as usize]);
    if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
        text = format!("\\\\{rest}");
    } else if let Some(rest) = text.strip_prefix("\\\\?\\") {
        text = rest.to_string();
    }
    Some(text)
}

#[cfg(windows)]
pub(crate) fn windows_crt_fd_from_handle(
    handle: *mut std::ffi::c_void,
    readable: bool,
    writable: bool,
    text: bool,
) -> Option<i64> {
    let dup = duplicate_handle(handle)?;
    let mut flags = if text { libc::O_TEXT } else { libc::O_BINARY };
    if readable && writable {
        flags |= libc::O_RDWR;
    } else if readable {
        flags |= libc::O_RDONLY;
    } else {
        flags |= libc::O_WRONLY;
    }
    let fd = unsafe { libc::open_osfhandle(dup as isize, flags) };
    if fd < 0 {
        unsafe {
            CloseHandle(dup);
        }
        None
    } else {
        Some(fd as i64)
    }
}

fn stdio_isatty(fd: i64) -> bool {
    #[cfg(unix)]
    {
        if fd < 0 {
            return false;
        }
        unsafe { libc::isatty(fd as libc::c_int) == 1 }
    }
    #[cfg(windows)]
    {
        if fd < 0 {
            return false;
        }
        unsafe { libc::isatty(fd as libc::c_int) == 1 }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = fd;
        false
    }
}

/// The file that an open names: a descriptor of the caller, or a path.
enum FileTarget {
    Descriptor(libc::c_int),
    Path(std::path::PathBuf),
}

impl FileTarget {
    /// `FileIO` takes any object that converts to a C int for a descriptor, and
    /// every other one for a path.
    fn read(py: &PyToken<'_>, file: u64) -> Result<Self, u64> {
        let failed = || MoltObject::none().bits();
        let object = obj_from_bits(file);
        if object.as_bool().is_some()
            && crate::object::ops_sys::runtime_target_at_least(py, 3, 13)
            && !crate::builtins::warnings_ext::emit_runtime_warning(
                py,
                "bool is used as a file descriptor",
                BuiltinExc::RuntimeWarning,
            )
        {
            return Err(failed());
        }
        let named = is_exact_name(py, file);
        if !named {
            match crate::builtins::numbers::index_c_int_from_obj(py, file) {
                Some(descriptor) if descriptor >= 0 => return Ok(Self::Descriptor(descriptor)),
                Some(_) => {
                    let message = "negative file descriptor";
                    return Err(raise_exception(py, BuiltinExc::ValueError, message));
                }
                None => clear_exception(py),
            }
        }
        let (path, name, _) = path_and_name_from_bits(py, file)?;
        dec_ref_bits(py, name);
        super::validate_metadata_path(py, &path)?;
        Ok(Self::Path(path))
    }
}

/// A `str` or `bytes` object that has no other conversion.
fn is_exact_name(py: &PyToken<'_>, file: u64) -> bool {
    let classes = builtin_classes(py);
    let class = type_of_bits(py, file);
    class == classes.str || class == classes.bytes
}

/// `PyNumber_Check`: `open` gives such a file to `FileIO` as it is.
fn is_number(py: &PyToken<'_>, bits: u64) -> Result<bool, u64> {
    use crate::NameId::{DunderFloat, DunderIndex, DunderInt};
    let object = obj_from_bits(bits);
    if object.as_ptr().is_none() {
        return Ok(!object.is_none());
    }
    if is_exact_name(py, bits) {
        return Ok(false);
    }
    let class = type_of_bits(py, bits);
    let Some(class) = obj_from_bits(class).as_ptr() else {
        return Ok(false);
    };
    for name in [DunderIndex, DunderInt, DunderFloat] {
        match unsafe { class_attr_lookup_raw_mro(py, class, name.bits(py)) } {
            Ok(None) => {}
            Ok(Some(_)) => return Ok(true),
            Err(_) => return Err(MoltObject::none().bits()),
        }
    }
    Ok(false)
}

/// The resource of a new stream, before a stream object owns it.
struct Opened<'a> {
    state: Arc<MoltFileState>,
    /// The bytes of a file of the virtual file system.
    memory: Option<OwnedRuntimeValue<'a>>,
    writeback: Option<VfsWritebackEntry>,
    /// The caller gave the descriptor, so a failed open leaves it open.
    of_caller: bool,
}

impl Opened<'_> {
    fn memory_bits(&self) -> u64 {
        self.memory.as_ref().map_or(0, OwnedRuntimeValue::bits)
    }

    /// Whether the stream closes the descriptor. `closefd=False` borrows it.
    fn owns_descriptor(&self) -> bool {
        !self.state.host_descriptor
    }

    fn is_terminal(&self) -> bool {
        #[cfg(windows)]
        {
            self.state.crt_fd.lock().unwrap().is_some_and(stdio_isatty)
        }
        #[cfg(not(windows))]
        {
            let backend = self.state.backend.lock().unwrap();
            matches!(backend.as_ref(), Some(MoltFileBackend::File(file)) if file.is_terminal())
        }
    }

    /// CPython has no stream of a directory.
    fn refuse_directory(&self, py: &PyToken<'_>, file: u64) -> Result<(), u64> {
        let metadata = match self.state.backend.lock().unwrap().as_ref() {
            Some(MoltFileBackend::File(file)) => file.metadata(),
            _ => return Ok(()),
        };
        match metadata.map_err(PathIoError::from_native) {
            Ok(metadata) if metadata.is_dir() => {
                let error = PathIoError::canonical(libc::EISDIR, "Is a directory");
                Err(error.raise_errno(py, Some(file)))
            }
            // A file system can fail `fstat` for other reasons (bpo-25717).
            Err(error) if error.errno == libc::EBADF => Err(error.raise_errno(py, None)),
            _ => Ok(()),
        }
    }

    /// `O_APPEND` controls only the writes, so an appending stream starts at
    /// the end of its file. A pipe has no position.
    fn seek_to_end(&self, py: &PyToken<'_>) -> Result<(), u64> {
        let mut backend = self.state.backend.lock().unwrap();
        let error = match backend.as_mut() {
            Some(MoltFileBackend::File(file)) => {
                host_file_seek(&self.state, file, std::io::SeekFrom::End(0)).err()
            }
            Some(MoltFileBackend::Memory(memory)) => {
                let bytes = unsafe {
                    super::buffer::memory_backend_bytes_from_bits(py, self.memory_bits())
                }?;
                memory.pos = bytes.len();
                None
            }
            Some(MoltFileBackend::Text(_)) | None => None,
        };
        drop(backend);
        match error.filter(|error| !super::buffer::is_nonseekable(error)) {
            Some(error) => Err(super::buffer::seek_error(error).raise_errno(py, None)),
            None => Ok(()),
        }
    }

    /// Give the descriptor back to the caller after a failed open.
    fn disown(&self) {
        if !self.of_caller {
            return;
        }
        #[cfg(windows)]
        self.state.crt_fd.lock().unwrap().take();
        #[cfg(not(windows))]
        if let Some(MoltFileBackend::File(file)) = self.state.backend.lock().unwrap().take() {
            std::mem::forget(file);
        }
    }
}

/// Call the opener and take the descriptor that it opened. No child process
/// inherits it (PEP 446).
fn call_opener(py: &PyToken<'_>, opener: u64, file: u64, flags: i32) -> Result<libc::c_int, u64> {
    let failed = || MoltObject::none().bits();
    let flags = MoltObject::from_int(i64::from(flags)).bits();
    let answer = unsafe { call_callable2(py, opener, file, flags) };
    if exception_pending(py) {
        dec_ref_bits(py, answer);
        return Err(failed());
    }
    let answer = unsafe { OwnedRuntimeValue::from_owned_bits(py.core_token(), answer) };
    if crate::builtins::numbers::index_integral_payload_bits(answer.bits()).is_none() {
        let message = "expected integer from opener";
        return Err(raise_exception(py, BuiltinExc::TypeError, message));
    }
    let descriptor =
        crate::builtins::numbers::index_c_int_from_obj(py, answer.bits()).ok_or_else(failed)?;
    if descriptor < 0 {
        let message = format!("opener returned {descriptor}");
        return Err(raise_exception(py, BuiltinExc::ValueError, &message));
    }
    #[cfg(unix)]
    let private = set_close_on_exec(descriptor);
    #[cfg(windows)]
    let private = molt_runtime_platform::windows_abi::clear_descriptor_inheritance(descriptor);
    #[cfg(any(unix, windows))]
    if let Err(error) = private {
        unsafe { libc::close(descriptor) };
        return Err(PathIoError::from_native(error).raise_errno(py, None));
    }
    Ok(descriptor)
}

/// Require every capability of one open before the first access to the file.
fn admit_open(py: &PyToken<'_>, access: Access, route: Option<&VfsPathRoute>) -> Result<(), u64> {
    let mount = route
        .map(|(prefix, _, _)| {
            crate::vfs::caps::mount_requirements(prefix, access.readable, access.writable)
        })
        .transpose()
        .map_err(|error| {
            raise_exception::<u64>(py, BuiltinExc::PermissionError, &error.to_string())
        })?;
    crate::require_operation_with_capabilities::<u64>(
        py,
        access.operation(),
        crate::audit::AuditArgs::None,
        mount
            .into_iter()
            .flat_map(crate::vfs::caps::MountRequirements::capabilities)
            .map(crate::async_rt::channels::CapabilityName::from_mount),
    )?;
    if mount.is_some_and(|mount| mount.read_only) {
        let message = "Read-only file system";
        return Err(raise_exception(py, BuiltinExc::PermissionError, message));
    }
    Ok(())
}

/// Open a file of the virtual file system. Its bytes stay in memory, and a
/// writable stream publishes them when it closes.
fn open_mounted<'a>(
    py: &'a PyToken<'_>,
    (_, backend, path): VfsPathRoute,
    access: Access,
    file: u64,
) -> Result<Opened<'a>, u64> {
    use crate::vfs::VfsError;
    // The mode, not writability, selects the first contents: `r+` keeps them.
    let bytes = if access.truncate || access.create_new {
        match backend.stat(&path) {
            Ok(_) if access.create_new => Err(VfsError::AlreadyExists),
            Ok(stat) if stat.is_dir => Err(VfsError::IsDirectory),
            Ok(_) | Err(VfsError::NotFound) => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    } else if access.append && !access.readable {
        backend.append_seed(&path)
    } else {
        match backend.open_read(&path) {
            Err(VfsError::NotFound) if access.create => Ok(Vec::new()),
            result => result,
        }
    };
    let bytes = bytes.map_err(|error| metadata_vfs_error(error).raise_errno(py, Some(file)))?;
    let memory = alloc_bytearray(py, &bytes);
    if memory.is_null() {
        return Err(MoltObject::none().bits());
    }
    let memory = MoltObject::from_ptr(memory).bits();
    Ok(Opened {
        state: super::handle::memory_state(MoltFileBackend::Memory(MoltMemoryBackend::default())),
        memory: Some(unsafe { OwnedRuntimeValue::from_owned_bits(py.core_token(), memory) }),
        writeback: access.writable.then_some((backend, path)),
        of_caller: false,
    })
}

/// The part of `FileIO.__init__` that makes the resource (Modules/_io/fileio.c).
/// `open` and `FileIO` share it, so their errors are equal.
fn open_resource<'a>(
    py: &'a PyToken<'_>,
    file: u64,
    target: FileTarget,
    access: Access,
    closefd: bool,
    opener: u64,
) -> Result<Opened<'a>, u64> {
    let opener = Some(opener).filter(|&opener| !obj_from_bits(opener).is_none());
    // No descriptor, opener, host file or mounted file is touched before the
    // one route is selected and admitted.
    let route = match &target {
        FileTarget::Path(_) if !closefd => {
            let message = "Cannot use closefd=False with file name";
            return Err(raise_exception(py, BuiltinExc::ValueError, message));
        }
        FileTarget::Path(path) if opener.is_none() => super::selected_vfs_route(py, path)?,
        _ => None,
    };
    admit_open(py, access, route.as_ref())?;
    if let Some(route) = route {
        return open_mounted(py, route, access, file);
    }
    let of_caller = matches!(target, FileTarget::Descriptor(_));
    let descriptor = match (&target, opener) {
        (&FileTarget::Descriptor(descriptor), _) => Some(descriptor),
        (_, Some(opener)) => Some(call_opener(py, opener, file, access.flags())?),
        _ => None,
    };
    let host = match (descriptor, target) {
        (Some(descriptor), _) => file_from_fd(i64::from(descriptor)).ok_or_else(|| {
            PathIoError::canonical(libc::EBADF, "Bad file descriptor").raise_errno(py, None)
        })?,
        (None, FileTarget::Path(path)) => access
            .options()
            .open(path)
            .map_err(|error| PathIoError::from_native(error).raise_errno(py, Some(file)))?,
        (None, FileTarget::Descriptor(_)) => unreachable!("a descriptor target has one"),
    };
    #[cfg(windows)]
    let crt_fd = match descriptor {
        Some(descriptor) => i64::from(descriptor),
        None => {
            use std::os::windows::io::AsRawHandle;
            windows_crt_fd_from_handle(
                host.as_raw_handle(),
                access.readable,
                access.writable,
                false,
            )
            .ok_or_else(|| {
                PathIoError::from_native(std::io::Error::last_os_error()).raise_errno(py, None)
            })?
        }
    };
    let opened = Opened {
        state: Arc::new(MoltFileState {
            backend: Mutex::new(Some(MoltFileBackend::File(host))),
            #[cfg(windows)]
            crt_fd: Mutex::new(Some(crt_fd)),
            host_descriptor: of_caller && !closefd,
            seekable: Default::default(),
        }),
        memory: None,
        writeback: None,
        of_caller,
    };
    if let Err(error) = opened.refuse_directory(py, file) {
        opened.disown();
        return Err(error);
    }
    Ok(opened)
}

/// The arguments of `open`.
struct OpenCall {
    file: u64,
    mode: u64,
    buffering: u64,
    encoding: u64,
    errors: u64,
    newline: u64,
    closefd: u64,
    opener: u64,
}

impl OpenCall {
    fn with_defaults(file: u64, mode: u64) -> Self {
        let none = MoltObject::none().bits();
        Self {
            file,
            mode,
            buffering: MoltObject::from_int(-1).bits(),
            encoding: none,
            errors: none,
            newline: none,
            closefd: MoltObject::from_bool(true).bits(),
            opener: none,
        }
    }
}

fn open_stream(py: &PyToken<'_>, call: OpenCall) -> u64 {
    open_impl(py, call).unwrap_or_else(|error| error)
}

/// `open`: one resource, and the two or three streams above it as one object.
fn open_impl(py: &PyToken<'_>, call: OpenCall) -> Result<u64, u64> {
    let failed = || MoltObject::none().bits();
    let checked = || {
        if exception_pending(py) {
            Err(failed())
        } else {
            Ok(())
        }
    };
    let value_error = |message: &str| raise_exception::<u64>(py, BuiltinExc::ValueError, message);
    // Every argument converts before the first one is used.
    let mode = mode_argument(py, call.mode, "open")?;
    let buffering =
        crate::builtins::numbers::index_c_int_from_obj(py, call.buffering).ok_or_else(failed)?;
    let mut encoding = optional_text_argument(py, call.encoding, "open", "encoding");
    checked()?;
    let mut errors = optional_text_argument(py, call.errors, "open", "errors");
    checked()?;
    let newline = optional_text_argument(py, call.newline, "open", "newline");
    checked()?;
    let closefd = is_truthy(py, obj_from_bits(call.closefd));
    checked()?;

    // The stream names the file by the result of `os.fspath`.
    let name = if is_number(py, call.file)? {
        OwnedRuntimeValue::retain(py.core_token(), call.file)
    } else {
        let (name, _) = fspath_bits_with_flavor(py, call.file)?;
        unsafe { OwnedRuntimeValue::from_owned_bits(py.core_token(), name) }
    };
    let (access, text) = parse_open_mode(&mode).map_err(|message| value_error(&message))?;
    if !text {
        for (argument, name) in [
            (&encoding, "an encoding"),
            (&errors, "an errors"),
            (&newline, "a newline"),
        ] {
            if argument.is_some() {
                let message = format!("binary mode doesn't take {name} argument");
                return Err(value_error(&message));
            }
        }
        if buffering == 1
            && !crate::builtins::warnings_ext::emit_runtime_warning(
                py,
                "line buffering (buffering=1) isn't supported in binary mode, \
                 the default buffer size will be used",
                BuiltinExc::RuntimeWarning,
            )
        {
            return Err(failed());
        }
    }
    let target = FileTarget::read(py, name.bits())?;
    let traced = matches!(target, FileTarget::Descriptor(0))
        && runtime_flags::enabled(RuntimeFlag::MOLT_DEBUG_OPEN_FD);
    let mut opened = open_resource(py, name.bits(), target, access, closefd, call.opener)?;
    if access.append
        && let Err(error) = opened.seek_to_end(py)
    {
        opened.disown();
        return Err(error);
    }
    let line_buffering = buffering == 1 || (buffering < 0 && opened.is_terminal());
    if buffering == 0 && text {
        return Err(value_error("can't have unbuffered text I/O"));
    }

    // CPython's buffered streams ask for the position when they start. The one
    // that reads and writes needs a file that has positions.
    let position = (buffering != 0).then(|| super::buffer::first_position(&opened.state));
    if position == Some(None) && access.readable && access.writable {
        let (_, message) = buffered::Capability::Seekable.row();
        return Err(raise_exception(
            py,
            BuiltinExc::UnsupportedOperation,
            message,
        ));
    }

    let mut display = None;
    if text {
        if !warn_default_text_encoding(py, encoding.as_deref()) {
            return Err(failed());
        }
        if !validate_newline(py, newline.as_deref()) {
            return Err(failed());
        }
        let (label, original) = selected_text_encoding(py, encoding.as_deref())
            .map_err(|message| raise_exception::<u64>(py, BuiltinExc::LookupError, &message))?;
        encoding = Some(label);
        display = Some(original);
        errors.get_or_insert_with(|| "strict".to_owned());
    }
    let binary_class = match (access.readable, access.writable) {
        _ if buffering == 0 => StreamClass::FileIO,
        (true, true) => StreamClass::BufferedRandom,
        (_, true) => StreamClass::BufferedWriter,
        _ => StreamClass::BufferedReader,
    };
    let buffer_size = if buffering < 0 || line_buffering {
        default_buffer_size(py)
    } else {
        i64::from(buffering)
    };
    let layer =
        |class: StreamClass, line_buffering, settings: [Option<String>; 4], buffer, memory| {
            let [encoding, display, errors, newline] = settings;
            let stream = alloc_file_handle_with_state(
                py,
                Some(Arc::clone(&opened.state)),
                access.readable,
                access.writable,
                class == StreamClass::TextIOWrapper,
                closefd,
                opened.owns_descriptor(),
                line_buffering,
                false,
                buffer_size,
                class.bits(py),
                name.bits(),
                mode.clone(),
                encoding,
                display,
                errors,
                newline,
                buffer,
                memory,
            );
            if traced {
                eprintln!(
                    "molt open(fd=0) -> file_handle_ptr=0x{:x} closefd={closefd}",
                    stream as usize
                );
            }
            if stream.is_null() {
                return Err(failed());
            }
            let stream = MoltObject::from_ptr(stream).bits();
            Ok(unsafe { OwnedRuntimeValue::from_owned_bits(py.core_token(), stream) })
        };
    let mut stream = layer(
        binary_class,
        false,
        [None, None, None, None],
        0,
        opened.memory_bits(),
    )?;
    unsafe { stand_at(stream.bits(), position.flatten()) };
    if text {
        let settings = [encoding, display, errors, newline];
        stream = layer(
            StreamClass::TextIOWrapper,
            line_buffering,
            settings,
            stream.bits(),
            0,
        )?;
    }
    // A refused codec or a failed allocation publishes nothing.
    if let Some(entry) = opened.writeback.take() {
        vfs_writeback_register(py, &opened.state, entry);
    }
    Ok(stream.into_bits())
}

/// `FileIO.__init__`, in the order of Modules/_io/fileio.c. A later run closes
/// the descriptor that the stream owns and opens again. After a failure the
/// stream is closed, and a descriptor that the caller gave stays open.
fn initialize_file(
    py: &PyToken<'_>,
    self_bits: u64,
    file: u64,
    [mode, closefd, opener]: [u64; 3],
) -> Result<(), u64> {
    let failed = || MoltObject::none().bits();
    let (pointer, _) =
        super::construct::stream_receiver(py, self_bits, |class| class == StreamClass::FileIO)
            .ok_or_else(failed)?;
    let _owners =
        [self_bits, file, opener].map(|bits| OwnedRuntimeValue::retain(py.core_token(), bits));
    // The internal missing singleton tells an omitted mode from None.
    let mode = if mode == missing_bits(py) {
        "r".to_owned()
    } else {
        mode_argument(py, mode, "FileIO")?
    };
    let closefd = is_truthy(py, obj_from_bits(closefd));
    if exception_pending(py) {
        return Err(failed());
    }
    let handle = || unsafe { &mut *file_handle_ptr(pointer) };
    unsafe { super::write::close_file(py, pointer) }?;
    let target = FileTarget::read(py, file)?;
    let access = parse_file_mode(handle(), &mode)
        .map_err(|message| raise_exception::<u64>(py, BuiltinExc::ValueError, &message))?;
    handle().closefd = closefd || matches!(target, FileTarget::Path(_));
    let mut opened = open_resource(py, file, target, access, closefd, opener)?;
    // The opener can have initialized this stream too.
    unsafe { super::write::close_file(py, pointer) }?;
    unsafe {
        super::handle::replace(
            py,
            pointer,
            super::handle::file_handle(
                py,
                Some(Arc::clone(&opened.state)),
                handle().readable,
                handle().writable,
                false,
                closefd,
                opened.owns_descriptor(),
                false,
                false,
                0,
                file,
                handle().mode.clone(),
                None,
                None,
                None,
                None,
                0,
                opened.memory_bits(),
            ),
        );
    }
    if let Some(entry) = opened.writeback.take() {
        vfs_writeback_register(py, &opened.state, entry);
    }
    let published = (|| {
        let name = crate::NameId::Name.owned_bits(py).ok_or_else(failed)?;
        let _name = unsafe { OwnedRuntimeValue::from_owned_bits(py.core_token(), name) };
        dec_ref_bits(
            py,
            molt_setattr_builtin_attached_body(py, self_bits, name, file),
        );
        if exception_pending(py) {
            return Err(failed());
        }
        if handle().mode.contains('a') {
            opened.seek_to_end(py)?;
        }
        Ok(())
    })();
    if published.is_err() {
        opened.disown();
        let error = crate::builtins::exceptions::take_raised(py);
        let _ = unsafe { super::write::close_file(py, pointer) };
        super::io_chain_close_error(py, error);
    }
    published
}

/// Tell a new buffered stream where its raw stream stands.
unsafe fn stand_at(stream: u64, position: Option<u64>) {
    let stream = obj_from_bits(stream).as_ptr().expect("a new stream");
    let handle = unsafe { &mut *file_handle_ptr(stream) };
    super::buffer::raw_stands_at(handle, position.unwrap_or(0) as i64);
}

fn alloc_stdio_handle(
    _py: &PyToken<'_>,
    fd: i64,
    readable: bool,
    writable: bool,
    name: &str,
    errors: &str,
    write_through: bool,
) -> u64 {
    let trace_stdio = runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_STDIO_BUILD);
    // Native hosts give each stream a private duplicate that the handle owns
    // and closes. WASI has no `dup`: the stream borrows the host descriptor and
    // must never close it, or host output after runtime teardown is lost.
    let borrows_host_fd = cfg!(target_arch = "wasm32");
    let effective_fd = if borrows_host_fd {
        fd
    } else {
        match dup_fd(fd) {
            Some(val) => val,
            None => return MoltObject::none().bits(),
        }
    };
    let Some(file) = file_from_fd(effective_fd) else {
        #[cfg(windows)]
        unsafe {
            libc::close(effective_fd as libc::c_int);
        }
        return MoltObject::none().bits();
    };
    let mode = if readable && writable {
        "r+"
    } else if readable {
        "r"
    } else {
        "w"
    };
    let (access, text) = parse_open_mode(mode).expect("a mode of this function");
    let buffering = -1;
    let line_buffering = if writable { stdio_isatty(fd) } else { false };
    let buffer_size = if buffering == 0 {
        0
    } else if line_buffering || buffering < 0 {
        default_buffer_size(_py)
    } else {
        buffering
    };

    let state = Arc::new(MoltFileState {
        backend: Mutex::new(Some(MoltFileBackend::File(file))),
        #[cfg(windows)]
        crt_fd: Mutex::new(Some(effective_fd)),
        host_descriptor: borrows_host_fd,
        seekable: Default::default(),
    });
    let builtins = builtin_classes(_py);
    let buffered_class_bits = if access.readable && access.writable {
        builtins.buffered_random
    } else if access.writable {
        builtins.buffered_writer
    } else {
        builtins.buffered_reader
    };
    let binary_class_bits = if buffering == 0 {
        builtins.file_io
    } else {
        buffered_class_bits
    };
    let handle_class_bits = if text {
        builtins.text_io_wrapper
    } else {
        binary_class_bits
    };
    let buffer_class_bits = if text { buffered_class_bits } else { 0 };
    let name_ptr = alloc_string(_py, name.as_bytes());
    if name_ptr.is_null() {
        return MoltObject::none().bits();
    }
    let name_bits = MoltObject::from_ptr(name_ptr).bits();
    let mode_string = mode.to_string();
    let buffer_bits = if text {
        let buffer_ptr = alloc_file_handle_with_state(
            _py,
            Some(Arc::clone(&state)),
            access.readable,
            access.writable,
            false,
            false,
            !borrows_host_fd,
            false,
            false,
            buffer_size,
            buffer_class_bits,
            name_bits,
            mode_string.clone(),
            None,
            None,
            None,
            None,
            0,
            0,
        );
        if buffer_ptr.is_null() {
            dec_ref_bits(_py, name_bits);
            return MoltObject::none().bits();
        }
        if trace_stdio
            && let Some((kind, _message)) =
                crate::builtins::exceptions::pending_exception_diagnostic(_py)
        {
            eprintln!("stdio build pending after buffer alloc fd={fd}: {kind}");
        }
        let buffer = MoltObject::from_ptr(buffer_ptr).bits();
        unsafe { stand_at(buffer, super::buffer::first_position(&state)) };
        buffer
    } else {
        0
    };
    let ptr = alloc_file_handle_with_state(
        _py,
        Some(state),
        access.readable,
        access.writable,
        text,
        false, // closefd: closing a standard stream never closes its fd
        !borrows_host_fd,
        line_buffering,
        write_through,
        buffer_size,
        handle_class_bits,
        name_bits,
        mode_string,
        Some(
            normalize_text_encoding(
                &crate::builtins::platform::startup_encoding(_py).stdio_encoding,
            )
            .expect("startup validates the stdio codec")
            .0,
        ),
        Some(
            crate::builtins::platform::startup_encoding(_py)
                .stdio_encoding
                .clone(),
        ),
        Some(errors.to_string()),
        None,
        buffer_bits,
        0,
    );
    if buffer_bits != 0 {
        dec_ref_bits(_py, buffer_bits);
    }
    if trace_stdio
        && let Some((kind, _message)) =
            crate::builtins::exceptions::pending_exception_diagnostic(_py)
    {
        eprintln!("stdio build pending after wrapper alloc fd={fd}: {kind}");
    }
    dec_ref_bits(_py, name_bits);
    if ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

fn cached_stdio_handle(
    _py: &PyToken<'_>,
    slot: &AtomicU64,
    make_handle: impl FnOnce() -> u64,
) -> u64 {
    let trace_stdio = runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_STDIO_BUILD);
    let cached_bits = slot.load(Ordering::Acquire);
    if cached_bits != 0 && !obj_from_bits(cached_bits).is_none() {
        inc_ref_bits(_py, cached_bits);
        return cached_bits;
    }

    let handle_bits = make_handle();
    if obj_from_bits(handle_bits).is_none() {
        return handle_bits;
    }
    if trace_stdio
        && let Some((kind, _message)) =
            crate::builtins::exceptions::pending_exception_diagnostic(_py)
    {
        eprintln!("stdio build pending after make_handle: {kind}");
    }

    // Keep one pinned reference so repeated sys stdio lookups share the same
    // handle object instead of allocating/closing duplicate descriptors.
    inc_ref_bits(_py, handle_bits);
    let prev = slot.swap(handle_bits, Ordering::AcqRel);
    if prev != 0 && prev != handle_bits && !obj_from_bits(prev).is_none() {
        dec_ref_bits(_py, prev);
    }
    handle_bits
}

pub(crate) fn molt_sys_stdin_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        cached_stdio_handle(_py, &runtime_state(_py).io.sys_stdin_handle_bits, || {
            alloc_stdio_handle(
                _py,
                0,
                true,
                false,
                "<stdin>",
                &crate::builtins::platform::startup_encoding(_py).stdio_errors,
                false,
            )
        })
    })
}

pub(crate) fn molt_sys_stdout_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        cached_stdio_handle(_py, &runtime_state(_py).io.sys_stdout_handle_bits, || {
            alloc_stdio_handle(
                _py,
                1,
                false,
                true,
                "<stdout>",
                &crate::builtins::platform::startup_encoding(_py).stdio_errors,
                false,
            )
        })
    })
}

pub(crate) fn molt_sys_stderr_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        cached_stdio_handle(_py, &runtime_state(_py).io.sys_stderr_handle_bits, || {
            alloc_stdio_handle(_py, 2, false, true, "<stderr>", "backslashreplace", true)
        })
    })
}

pub(crate) fn molt_file_open_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
    mode_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        open_stream(_py, OpenCall::with_defaults(path_bits, mode_bits))
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) fn molt_file_open_ex_attached_body(
    _py: &crate::PyToken<'_>,
    file_bits: u64,
    mode_bits: u64,
    buffering_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
    newline_bits: u64,
    closefd_bits: u64,
    opener_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        open_stream(
            _py,
            OpenCall {
                file: file_bits,
                mode: mode_bits,
                buffering: buffering_bits,
                encoding: encoding_bits,
                errors: errors_bits,
                newline: newline_bits,
                closefd: closefd_bits,
                opener: opener_bits,
            },
        )
    })
}

pub(crate) fn molt_file_io_init_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    name_bits: u64,
    mode_bits: u64,
    closefd_bits: u64,
    opener_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        initialize_file(
            py,
            self_bits,
            name_bits,
            [mode_bits, closefd_bits, opener_bits],
        )
        .err()
        .unwrap_or_else(|| MoltObject::none().bits())
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) fn molt_open_builtin_attached_body(
    _py: &crate::PyToken<'_>,
    file_bits: u64,
    mode_bits: u64,
    buffering_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
    newline_bits: u64,
    closefd_bits: u64,
    opener_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        open_stream(
            _py,
            OpenCall {
                file: file_bits,
                mode: mode_bits,
                buffering: buffering_bits,
                encoding: encoding_bits,
                errors: errors_bits,
                newline: newline_bits,
                closefd: closefd_bits,
                opener: opener_bits,
            },
        )
    })
}

/// CPython's `open_code` without an embedder's hook: `open(path, "rb")` on a str.
pub(crate) fn molt_io_open_code_attached_body(py: &crate::PyToken<'_>, path: u64) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        let is_str = obj_from_bits(path)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_STRING);
        if !is_str {
            let found = crate::object::ops::argument_type_name(py, path);
            let message = format!("open_code() argument 'path' must be str, not {found}");
            return raise_exception(py, BuiltinExc::TypeError, &message);
        }
        let mode = alloc_string(py, b"rb");
        if mode.is_null() {
            return MoltObject::none().bits();
        }
        let mode = MoltObject::from_ptr(mode).bits();
        let file = open_stream(py, OpenCall::with_defaults(path, mode));
        dec_ref_bits(py, mode);
        file
    })
}

include!("../../attached_exports_generated/builtins/io/open.rs");
