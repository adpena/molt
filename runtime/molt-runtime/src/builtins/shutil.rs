// === FILE: runtime/molt-runtime/src/builtins/shutil.rs ===
use crate::BuiltinExc;
//
// shutil intrinsics: high-level file and directory operations.
//
// Existing coverage: molt_shutil_which, molt_shutil_copyfile (in functions.rs).
// This file adds: copy, copy2, copytree, rmtree, move, disk_usage,
//                 get_terminal_size, make_archive, unpack_archive, chown.
//
// Capability gates:
//   copy / copy2 / copytree / move: fs.read + fs.write
//   rmtree:                         fs.write
//   disk_usage / get_terminal_size: fs.read (no writes)
//   make_archive / unpack_archive:  fs.read + fs.write + process.exec (tar formats)
//   chown:                          fs.write  (Unix only)

#[cfg(target_arch = "wasm32")]
use crate::libc_compat as libc;

use crate::audit::{AuditArgs, audit_capability_decision};
use crate::*;
use std::fs;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Internal helpers (local scope)
// ---------------------------------------------------------------------------

#[inline]
fn shutil_err(_py: &PyToken<'_>, err: std::io::Error, ctx: &str) -> u64 {
    raise_os_error::<u64>(_py, err, ctx)
}

#[inline]
/// Try to extract a path string from NaN-boxed bits for audit enrichment.
/// Cheap and infallible — returns `AuditArgs::None` if bits don't decode.
fn audit_path_arg(bits: u64) -> AuditArgs {
    match string_obj_to_owned(obj_from_bits(bits)) {
        Some(s) => AuditArgs::Path(s),
        None => AuditArgs::None,
    }
}

/// Build a `Custom` audit arg recording both src and dst paths when available.
fn audit_src_dst_arg(src_bits: u64, dst_bits: u64) -> AuditArgs {
    match (
        string_obj_to_owned(obj_from_bits(src_bits)),
        string_obj_to_owned(obj_from_bits(dst_bits)),
    ) {
        (Some(src), Some(dst)) => AuditArgs::Custom(format!("{src} -> {dst}")),
        (Some(src), None) => AuditArgs::Path(src),
        (None, Some(dst)) => AuditArgs::Path(dst),
        (None, None) => AuditArgs::None,
    }
}

fn require_path_local(_py: &PyToken<'_>, bits: u64, _label: &str) -> Result<PathBuf, u64> {
    path_from_bits(_py, bits)
}

#[inline]
fn str_bits_local(_py: &PyToken<'_>, s: &str) -> u64 {
    let ptr = alloc_string(_py, s.as_bytes());
    if ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

// ---------------------------------------------------------------------------
// Recursive copy helpers (pure Rust; no GIL calls inside)
// ---------------------------------------------------------------------------

fn copy_file_data(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::copy(src, dst).map(|_| ())
}

fn copy_metadata(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = fs::metadata(src)?;
    let perms = meta.permissions();
    fs::set_permissions(dst, perms)?;
    // Timestamps: best-effort via std::fs; errors are silently ignored per
    // CPython's shutil.copy2 semantics.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let atime = libc::timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        };
        let mtime = libc::timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        };
        use std::os::unix::ffi::OsStrExt;
        let c_dst = std::ffi::CString::new(dst.as_os_str().as_bytes()).unwrap_or_default();
        unsafe {
            libc::utimensat(libc::AT_FDCWD, c_dst.as_ptr(), [atime, mtime].as_ptr(), 0);
        }
    }
    Ok(())
}

fn copy_permissions_with_follow(
    src: &Path,
    dst: &Path,
    follow_symlinks: bool,
) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let meta = if follow_symlinks {
            fs::metadata(src)?
        } else {
            fs::symlink_metadata(src)?
        };
        let mode = meta.permissions().mode() as libc::mode_t;
        use std::os::unix::ffi::OsStrExt;
        let c_dst = std::ffi::CString::new(dst.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "invalid path"))?;
        let flags = if follow_symlinks {
            0
        } else {
            libc::AT_SYMLINK_NOFOLLOW
        };
        let rc = unsafe { libc::fchmodat(libc::AT_FDCWD, c_dst.as_ptr(), mode, flags) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = follow_symlinks;
        let meta = fs::metadata(src)?;
        fs::set_permissions(dst, meta.permissions())
    }
}

fn copy_stat_with_follow(src: &Path, dst: &Path, follow_symlinks: bool) -> std::io::Result<()> {
    copy_permissions_with_follow(src, dst, follow_symlinks)?;
    #[cfg(unix)]
    {
        let meta = if follow_symlinks {
            fs::metadata(src)?
        } else {
            fs::symlink_metadata(src)?
        };
        let atime = libc::timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        };
        let mtime = libc::timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        };
        use std::os::unix::ffi::OsStrExt;
        let c_dst = std::ffi::CString::new(dst.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "invalid path"))?;
        let flags = if follow_symlinks {
            0
        } else {
            libc::AT_SYMLINK_NOFOLLOW
        };
        let rc = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                c_dst.as_ptr(),
                [atime, mtime].as_ptr(),
                flags,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

fn copytree_recursive(src: &Path, dst: &Path, dirs_exist_ok: bool) -> std::io::Result<()> {
    if dst.exists() {
        if !dirs_exist_ok {
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                format!("destination '{}' already exists", dst.display()),
            ));
        }
    } else {
        fs::create_dir_all(dst)?;
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copytree_recursive(&src_path, &dst_path, dirs_exist_ok)?;
        } else {
            copy_file_data(&src_path, &dst_path)?;
            // copy2 style: copy permissions and timestamps.
            let _ = copy_metadata(&src_path, &dst_path);
        }
    }
    Ok(())
}

fn rmtree_recursive(path: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return fs::remove_file(path);
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            rmtree_recursive(&entry.path())?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

// ---------------------------------------------------------------------------
// Public intrinsics
// ---------------------------------------------------------------------------

/// `shutil.copy(src, dst)` → str
/// Copies file data and permissions but not metadata timestamps.
pub(crate) fn molt_shutil_copy_attached_body(
    _py: &crate::PyToken<'_>,
    src_bits: u64,
    dst_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(error) = require_operation(
            _py,
            OperationId::ShutilCopy,
            audit_src_dst_arg(src_bits, dst_bits),
        ) {
            return error;
        }
        let src = match require_path_local(_py, src_bits, "src") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        let mut dst = match require_path_local(_py, dst_bits, "dst") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        // If dst is an existing directory, place the file inside it.
        if dst.is_dir()
            && let Some(name) = src.file_name()
        {
            dst = dst.join(name);
        }
        if let Err(err) = copy_file_data(&src, &dst) {
            return shutil_err(_py, err, "copy");
        }
        // Copy permissions (ignore errors per CPython behaviour).
        if let Ok(meta) = fs::metadata(&src) {
            let _ = fs::set_permissions(&dst, meta.permissions());
        }
        str_bits_local(_py, &dst.to_string_lossy())
    })
}

/// `shutil.copy2(src, dst)` → str
/// Copies file data, permissions, and timestamps.
pub(crate) fn molt_shutil_copy2_attached_body(
    _py: &crate::PyToken<'_>,
    src_bits: u64,
    dst_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(error) = require_operation(
            _py,
            OperationId::ShutilCopy2,
            audit_src_dst_arg(src_bits, dst_bits),
        ) {
            return error;
        }
        let src = match require_path_local(_py, src_bits, "src") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        let mut dst = match require_path_local(_py, dst_bits, "dst") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        if dst.is_dir()
            && let Some(name) = src.file_name()
        {
            dst = dst.join(name);
        }
        if let Err(err) = copy_file_data(&src, &dst) {
            return shutil_err(_py, err, "copy2");
        }
        let _ = copy_metadata(&src, &dst);
        str_bits_local(_py, &dst.to_string_lossy())
    })
}

/// `shutil.copymode(src, dst, follow_symlinks=True)` → None
pub(crate) fn molt_shutil_copymode_attached_body(
    _py: &crate::PyToken<'_>,
    src_bits: u64,
    dst_bits: u64,
    follow_symlinks_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(error) = require_operation(
            _py,
            OperationId::ShutilCopymode,
            audit_src_dst_arg(src_bits, dst_bits),
        ) {
            return error;
        }
        let src = match require_path_local(_py, src_bits, "src") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        let dst = match require_path_local(_py, dst_bits, "dst") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        let follow_symlinks = is_truthy(_py, obj_from_bits(follow_symlinks_bits));
        match copy_permissions_with_follow(&src, &dst, follow_symlinks) {
            Ok(()) => MoltObject::none().bits(),
            Err(err) => shutil_err(_py, err, "copymode"),
        }
    })
}

/// `shutil.copystat(src, dst, follow_symlinks=True)` → None
pub(crate) fn molt_shutil_copystat_attached_body(
    _py: &crate::PyToken<'_>,
    src_bits: u64,
    dst_bits: u64,
    follow_symlinks_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(error) = require_operation(
            _py,
            OperationId::ShutilCopystat,
            audit_src_dst_arg(src_bits, dst_bits),
        ) {
            return error;
        }
        let src = match require_path_local(_py, src_bits, "src") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        let dst = match require_path_local(_py, dst_bits, "dst") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        let follow_symlinks = is_truthy(_py, obj_from_bits(follow_symlinks_bits));
        match copy_stat_with_follow(&src, &dst, follow_symlinks) {
            Ok(()) => MoltObject::none().bits(),
            Err(err) => shutil_err(_py, err, "copystat"),
        }
    })
}

/// `shutil.copytree(src, dst, dirs_exist_ok=False)` → str
pub(crate) fn molt_shutil_copytree_attached_body(
    _py: &crate::PyToken<'_>,
    src_bits: u64,
    dst_bits: u64,
    dirs_exist_ok_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(error) = require_operation(
            _py,
            OperationId::ShutilCopytree,
            audit_src_dst_arg(src_bits, dst_bits),
        ) {
            return error;
        }
        let src = match require_path_local(_py, src_bits, "src") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        let dst = match require_path_local(_py, dst_bits, "dst") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        let dirs_exist_ok = is_truthy(_py, obj_from_bits(dirs_exist_ok_bits));
        match copytree_recursive(&src, &dst, dirs_exist_ok) {
            Ok(()) => str_bits_local(_py, &dst.to_string_lossy()),
            Err(err) => shutil_err(_py, err, "copytree"),
        }
    })
}

/// `shutil.rmtree(path)` → None
pub(crate) fn molt_shutil_rmtree_attached_body(_py: &crate::PyToken<'_>, path_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsWrite);
        audit_capability_decision(
            "shutil.rmtree",
            "fs.write",
            audit_path_arg(path_bits),
            allowed,
        );
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.write capability",
            );
        }
        let path = match require_path_local(_py, path_bits, "path") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        match rmtree_recursive(&path) {
            Ok(()) => MoltObject::none().bits(),
            Err(err) => shutil_err(_py, err, "rmtree"),
        }
    })
}

/// `shutil.move(src, dst)` → str
/// Attempts rename first; falls back to copy+delete for cross-device moves.
pub(crate) fn molt_shutil_move_attached_body(
    _py: &crate::PyToken<'_>,
    src_bits: u64,
    dst_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(error) = require_operation(
            _py,
            OperationId::ShutilMove,
            audit_src_dst_arg(src_bits, dst_bits),
        ) {
            return error;
        }
        let src = match require_path_local(_py, src_bits, "src") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        let mut dst = match require_path_local(_py, dst_bits, "dst") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        // If dst is an existing directory, move src into it.
        if dst.is_dir()
            && let Some(name) = src.file_name()
        {
            dst = dst.join(name);
        }
        // Try atomic rename first.
        if fs::rename(&src, &dst).is_ok() {
            return str_bits_local(_py, &dst.to_string_lossy());
        }
        // Cross-device move: copy then delete.
        if src.is_dir() {
            if let Err(err) = copytree_recursive(&src, &dst, false) {
                return shutil_err(_py, err, "move");
            }
            if let Err(err) = rmtree_recursive(&src) {
                return shutil_err(_py, err, "move");
            }
        } else {
            if let Err(err) = copy_file_data(&src, &dst) {
                return shutil_err(_py, err, "move");
            }
            let _ = copy_metadata(&src, &dst);
            if let Err(err) = fs::remove_file(&src) {
                return shutil_err(_py, err, "move");
            }
        }
        str_bits_local(_py, &dst.to_string_lossy())
    })
}

/// `shutil.disk_usage(path)` → tuple[int, int, int]  (total, used, free)
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn molt_shutil_disk_usage_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "shutil.disk_usage",
            "fs.read",
            audit_path_arg(path_bits),
            allowed,
        );
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.read capability",
            );
        }
        let path = match require_path_local(_py, path_bits, "path") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let c_path = match std::ffi::CString::new(path.as_os_str().as_bytes()) {
                Ok(c) => c,
                Err(_) => {
                    return raise_exception::<_>(_py, BuiltinExc::ValueError, "invalid path");
                }
            };
            let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                return shutil_err(_py, err, "disk_usage");
            }
            let bsize = stat.f_frsize;
            let total = stat.f_blocks as u64 * bsize;
            let free = stat.f_bavail as u64 * bsize;
            let used = total.saturating_sub(stat.f_bfree as u64 * bsize);
            let elems = [
                MoltObject::from_int(total as i64).bits(),
                MoltObject::from_int(used as i64).bits(),
                MoltObject::from_int(free as i64).bits(),
            ];
            let ptr = alloc_tuple(_py, &elems);
            if ptr.is_null() {
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
            MoltObject::from_ptr(ptr).bits()
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::MAX_PATH;
            use windows_sys::Win32::Storage::FileSystem::{
                GetDiskFreeSpaceExW, GetVolumePathNameW,
            };

            let wide: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut vol_path = vec![0u16; MAX_PATH as usize + 1];
            let ok = unsafe {
                GetVolumePathNameW(wide.as_ptr(), vol_path.as_mut_ptr(), vol_path.len() as u32)
            };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                return shutil_err(_py, err, "disk_usage");
            }
            let mut free_bytes_caller: u64 = 0;
            let mut total_bytes: u64 = 0;
            let mut total_free: u64 = 0;
            let ok2 = unsafe {
                GetDiskFreeSpaceExW(
                    vol_path.as_ptr(),
                    &mut free_bytes_caller,
                    &mut total_bytes,
                    &mut total_free,
                )
            };
            if ok2 == 0 {
                let err = std::io::Error::last_os_error();
                return shutil_err(_py, err, "disk_usage");
            }
            let used = total_bytes.saturating_sub(total_free);
            let elems = [
                MoltObject::from_int(total_bytes as i64).bits(),
                MoltObject::from_int(used as i64).bits(),
                MoltObject::from_int(free_bytes_caller as i64).bits(),
            ];
            let ptr = alloc_tuple(_py, &elems);
            if ptr.is_null() {
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
            MoltObject::from_ptr(ptr).bits()
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            raise_os_error_errno::<u64>(_py, libc::ENOSYS as i64, "disk_usage")
        }
    })
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn molt_shutil_disk_usage_attached_body(
    _py: &crate::PyToken<'_>,
    _path_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        raise_os_error_errno::<u64>(_py, libc::ENOSYS as i64, "disk_usage")
    })
}

/// `shutil.get_terminal_size(fallback=(80, 24))` → tuple[int, int]  (columns, lines)
///
/// `fallback_bits` is a tuple[int, int] or None (default 80×24).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn molt_shutil_get_terminal_size_attached_body(
    _py: &crate::PyToken<'_>,
    fallback_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let (fb_cols, fb_lines) = if obj_from_bits(fallback_bits).is_none() {
            (80i64, 24i64)
        } else if let Some(ptr) = obj_from_bits(fallback_bits).as_ptr() {
            let type_id = unsafe { object_type_id(ptr) };
            if type_id == TYPE_ID_TUPLE || type_id == TYPE_ID_LIST {
                unsafe {
                    crate::object::seq_access::with_borrowed(ptr, |elems| {
                        if elems.len() >= 2 {
                            let c = to_i64(obj_from_bits(elems[0])).unwrap_or(80);
                            let l = to_i64(obj_from_bits(elems[1])).unwrap_or(24);
                            (c, l)
                        } else {
                            (80, 24)
                        }
                    })
                }
            } else {
                (80, 24)
            }
        } else {
            (80, 24)
        };

        // Try COLUMNS / LINES env vars first (CPython semantics).
        let cols = std::env::var("COLUMNS")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(-1);
        let lines = std::env::var("LINES")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(-1);
        if cols > 0 && lines > 0 {
            let elems = [
                MoltObject::from_int(cols).bits(),
                MoltObject::from_int(lines).bits(),
            ];
            let ptr = alloc_tuple(_py, &elems);
            if ptr.is_null() {
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
            return MoltObject::from_ptr(ptr).bits();
        }

        // Try ioctl on stdout (fd=1) then stdin (fd=0).
        #[cfg(unix)]
        {
            for fd in [1i32, 0i32] {
                let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
                if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0
                    && ws.ws_col > 0
                    && ws.ws_row > 0
                {
                    let final_cols = if cols > 0 { cols } else { ws.ws_col as i64 };
                    let final_lines = if lines > 0 { lines } else { ws.ws_row as i64 };
                    let elems = [
                        MoltObject::from_int(final_cols).bits(),
                        MoltObject::from_int(final_lines).bits(),
                    ];
                    let ptr = alloc_tuple(_py, &elems);
                    if ptr.is_null() {
                        return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel(
                        );
                    }
                    return MoltObject::from_ptr(ptr).bits();
                }
            }
        }

        // Fall back to the provided fallback tuple.
        let final_cols = if cols > 0 { cols } else { fb_cols };
        let final_lines = if lines > 0 { lines } else { fb_lines };
        let elems = [
            MoltObject::from_int(final_cols).bits(),
            MoltObject::from_int(final_lines).bits(),
        ];
        let ptr = alloc_tuple(_py, &elems);
        if ptr.is_null() {
            return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn molt_shutil_get_terminal_size_attached_body(
    _py: &crate::PyToken<'_>,
    fallback_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // On WASM return the fallback directly.
        let (fb_cols, fb_lines) = if obj_from_bits(fallback_bits).is_none() {
            (80i64, 24i64)
        } else if let Some(ptr) = obj_from_bits(fallback_bits).as_ptr() {
            let type_id = unsafe { object_type_id(ptr) };
            if type_id == TYPE_ID_TUPLE || type_id == TYPE_ID_LIST {
                unsafe {
                    crate::object::seq_access::with_borrowed(ptr, |elems| {
                        if elems.len() >= 2 {
                            let c = to_i64(obj_from_bits(elems[0])).unwrap_or(80);
                            let l = to_i64(obj_from_bits(elems[1])).unwrap_or(24);
                            (c, l)
                        } else {
                            (80, 24)
                        }
                    })
                }
            } else {
                (80, 24)
            }
        } else {
            (80, 24)
        };
        let elems = [
            MoltObject::from_int(fb_cols).bits(),
            MoltObject::from_int(fb_lines).bits(),
        ];
        let ptr = alloc_tuple(_py, &elems);
        if ptr.is_null() {
            return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

/// `shutil.make_archive(base_name, format, root_dir=None)` → str
///
/// Supported formats: "zip", "tar", "gztar", "bztar", "xztar".
/// Returns the path of the created archive.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn molt_shutil_make_archive_attached_body(
    _py: &crate::PyToken<'_>,
    base_name_bits: u64,
    format_bits: u64,
    root_dir_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let base_name = match string_obj_to_owned(obj_from_bits(base_name_bits)) {
            Some(s) => s,
            None => {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "base_name must be str");
            }
        };
        let format = match string_obj_to_owned(obj_from_bits(format_bits)) {
            Some(s) => s,
            None => return raise_exception::<_>(_py, BuiltinExc::TypeError, "format must be str"),
        };
        let (ext, operation) = match format.as_str() {
            // CPython registers zip only when its compression support exists;
            // without it, as unpack_archive here, zip is an unknown format.
            #[cfg(feature = "stdlib_archive")]
            "zip" => (".zip", OperationId::ShutilMakeArchive),
            "tar" => (".tar", OperationId::ShutilMakeArchiveExternal),
            "gztar" => (".tar.gz", OperationId::ShutilMakeArchiveExternal),
            "bztar" => (".tar.bz2", OperationId::ShutilMakeArchiveExternal),
            "xztar" => (".tar.xz", OperationId::ShutilMakeArchiveExternal),
            other => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::ValueError,
                    &format!("unknown archive format '{other}'"),
                );
            }
        };
        if let Err(error) = require_operation(_py, operation, audit_path_arg(base_name_bits)) {
            return error;
        }
        let root_dir = if obj_from_bits(root_dir_bits).is_none() {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        } else {
            match path_from_bits(_py, root_dir_bits) {
                Ok(p) => p,
                Err(error) => return error,
            }
        };

        let archive_path = format!("{base_name}{ext}");

        match format.as_str() {
            #[cfg(feature = "stdlib_archive")]
            "zip" => {
                let file = match fs::File::create(&archive_path) {
                    Ok(f) => f,
                    Err(err) => return shutil_err(_py, err, "make_archive"),
                };
                let mut zip = zip::ZipWriter::new(file);
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                if let Err(err) = zip_add_directory(&mut zip, &root_dir, &root_dir, options) {
                    return shutil_err(_py, err, "make_archive");
                }
                if let Err(err) = zip.finish() {
                    let io_err = std::io::Error::other(err.to_string());
                    return shutil_err(_py, io_err, "make_archive");
                }
            }
            "tar" | "gztar" | "bztar" | "xztar" => {
                // Use std::process to invoke tar(1) which is universally available.
                let compression_flag = match format.as_str() {
                    "gztar" => Some("-z"),
                    "bztar" => Some("-j"),
                    "xztar" => Some("-J"),
                    _ => None,
                };
                let mut cmd = std::process::Command::new("tar");
                cmd.arg("-c");
                if let Some(flag) = compression_flag {
                    cmd.arg(flag);
                }
                cmd.arg("-f").arg(&archive_path);
                cmd.arg("-C").arg(&root_dir);
                cmd.arg(".");
                if let Err(refusal) = crate::async_rt::process::self_spawn::admit_child(&mut cmd) {
                    return refusal.raise(_py, cmd.get_program());
                }
                match cmd.status() {
                    Ok(status) if status.success() => {}
                    Ok(_) => {
                        return raise_exception::<_>(
                            _py,
                            BuiltinExc::OSError,
                            "tar command failed",
                        );
                    }
                    Err(err) => return shutil_err(_py, err, "make_archive"),
                }
            }
            _ => unreachable!(),
        }

        str_bits_local(_py, &archive_path)
    })
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stdlib_archive"))]
fn zip_add_directory<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    base: &Path,
    dir: &Path,
    options: zip::write::SimpleFileOptions,
) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let relative = path.strip_prefix(base).unwrap_or(&path);
        let name = relative.to_string_lossy();
        if path.is_dir() {
            zip.add_directory(format!("{}/", name), options)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            zip_add_directory(zip, base, &path, options)?;
        } else {
            zip.start_file(name.as_ref(), options)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            let data = fs::read(&path)?;
            use std::io::Write;
            zip.write_all(&data)?;
        }
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn molt_shutil_make_archive_attached_body(
    _py: &crate::PyToken<'_>,
    _base_name_bits: u64,
    _format_bits: u64,
    _root_dir_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        raise_os_error_errno::<u64>(_py, libc::ENOSYS as i64, "make_archive")
    })
}

/// `shutil.unpack_archive(filename, extract_dir=None)` → None
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn molt_shutil_unpack_archive_attached_body(
    _py: &crate::PyToken<'_>,
    filename_bits: u64,
    extract_dir_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let filename = match path_from_bits(_py, filename_bits) {
            Ok(p) => p,
            Err(error) => return error,
        };
        let name_lower = filename.to_string_lossy().to_lowercase();
        let operation = if cfg!(feature = "stdlib_archive") && name_lower.ends_with(".zip") {
            OperationId::ShutilUnpackArchive
        } else if name_lower.ends_with(".tar")
            || name_lower.ends_with(".tar.gz")
            || name_lower.ends_with(".tgz")
            || name_lower.ends_with(".tar.bz2")
            || name_lower.ends_with(".tbz2")
            || name_lower.ends_with(".tar.xz")
            || name_lower.ends_with(".txz")
        {
            OperationId::ShutilUnpackArchiveExternal
        } else {
            return raise_exception::<u64>(_py, BuiltinExc::ValueError, "unknown archive format");
        };
        if let Err(error) = require_operation(
            _py,
            operation,
            AuditArgs::Path(filename.to_string_lossy().into_owned()),
        ) {
            return error;
        }
        let extract_dir = if obj_from_bits(extract_dir_bits).is_none() {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        } else {
            match path_from_bits(_py, extract_dir_bits) {
                Ok(p) => p,
                Err(error) => return error,
            }
        };

        #[cfg(feature = "stdlib_archive")]
        if name_lower.ends_with(".zip") {
            match unpack_zip(&filename, &extract_dir) {
                Ok(()) => return MoltObject::none().bits(),
                Err(err) => return shutil_err(_py, err, "unpack_archive"),
            }
        }
        // All remaining admitted formats use the external tar implementation.
        let mut cmd = std::process::Command::new("tar");
        cmd.arg("-xf").arg(&filename);
        cmd.arg("-C").arg(&extract_dir);
        if let Err(refusal) = crate::async_rt::process::self_spawn::admit_child(&mut cmd) {
            return refusal.raise(_py, cmd.get_program());
        }
        match cmd.status() {
            Ok(status) if status.success() => MoltObject::none().bits(),
            Ok(_) => raise_exception::<_>(_py, BuiltinExc::OSError, "tar extraction failed"),
            Err(err) => shutil_err(_py, err, "unpack_archive"),
        }
    })
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stdlib_archive"))]
fn unpack_zip(archive: &Path, dest: &Path) -> std::io::Result<()> {
    let file = fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e.to_string()))?;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e.to_string()))?;
        let out_path = dest.join(
            entry
                .enclosed_name()
                .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidData, "invalid path"))?,
        );
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = fs::File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out_file)?;
        }
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn molt_shutil_unpack_archive_attached_body(
    _py: &crate::PyToken<'_>,
    _filename_bits: u64,
    _extract_dir_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        raise_os_error_errno::<u64>(_py, libc::ENOSYS as i64, "unpack_archive")
    })
}

/// `shutil.chown(path, user=None, group=None)` → None  (Unix only)
///
/// `user_bits` / `group_bits` can be str (name) or int (uid/gid) or None.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn molt_shutil_chown_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
    user_bits: u64,
    group_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsWrite);
        audit_capability_decision(
            "shutil.chown",
            "fs.write",
            audit_path_arg(path_bits),
            allowed,
        );
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.write capability",
            );
        }
        let path = match require_path_local(_py, path_bits, "path") {
            Ok(p) => p,
            Err(bits) => return bits,
        };
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;

            let uid: libc::uid_t = if obj_from_bits(user_bits).is_none() {
                u32::MAX // signals "don't change"
            } else if let Some(n) = to_i64(obj_from_bits(user_bits)) {
                n as libc::uid_t
            } else if unsafe {
                crate::object::ops_format::with_string_bytes(obj_from_bits(user_bits), |_| ())
            }
            .is_some()
            {
                let name = match userdb_name(_py, user_bits) {
                    Ok(name) => name,
                    Err(error) => return error,
                };
                match lookup_uid(&name) {
                    Ok(Some(uid)) => uid,
                    Err(_) => return raise_exception::<_>(_py, BuiltinExc::MemoryError, ""),
                    Ok(None) => {
                        return userdb_missing_name(_py, user_bits, "user");
                    }
                }
            } else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "user must be str, int, or None",
                );
            };

            let gid: libc::gid_t = if obj_from_bits(group_bits).is_none() {
                u32::MAX
            } else if let Some(n) = to_i64(obj_from_bits(group_bits)) {
                n as libc::gid_t
            } else if unsafe {
                crate::object::ops_format::with_string_bytes(obj_from_bits(group_bits), |_| ())
            }
            .is_some()
            {
                let name = match userdb_name(_py, group_bits) {
                    Ok(name) => name,
                    Err(error) => return error,
                };
                match lookup_gid(&name) {
                    Ok(Some(gid)) => gid,
                    Err(_) => return raise_exception::<_>(_py, BuiltinExc::MemoryError, ""),
                    Ok(None) => {
                        return userdb_missing_name(_py, group_bits, "group");
                    }
                }
            } else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "group must be str, int, or None",
                );
            };

            let c_path = match std::ffi::CString::new(path.as_os_str().as_bytes()) {
                Ok(c) => c,
                Err(_) => return raise_exception::<_>(_py, BuiltinExc::ValueError, "invalid path"),
            };
            let rc = unsafe { libc::chown(c_path.as_ptr(), uid, gid) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                return shutil_err(_py, err, "chown");
            }
            MoltObject::none().bits()
        }
        #[cfg(not(unix))]
        {
            let _ = (path, user_bits, group_bits);
            raise_os_error_errno::<u64>(_py, libc::ENOSYS as i64, "chown")
        }
    })
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
fn userdb_missing_name(py: &PyToken<'_>, bits: u64, kind: &str) -> u64 {
    let representation = crate::molt_repr_from_obj_attached_body(py, bits);
    let owner = unsafe {
        molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), representation)
    };
    if exception_pending(py) {
        return MoltObject::none().bits();
    }
    let text = string_obj_to_owned(obj_from_bits(owner.bits())).expect("repr produces text");
    raise_exception::<u64>(
        py,
        BuiltinExc::LookupError,
        &format!("no such {kind}: {text}"),
    )
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
fn userdb_name(py: &PyToken<'_>, bits: u64) -> Result<std::ffi::CString, u64> {
    let value = unsafe {
        crate::object::ops_format::with_string_bytes(obj_from_bits(bits), |bytes| {
            crate::builtins::io_path_utils::os_string_from_text(py, bytes, Some(bits))
        })
    }
    .expect("string checked before conversion")?;
    let mut bytes = value.into_encoded_bytes();
    if bytes.contains(&0) {
        return Err(raise_exception::<u64>(
            py,
            BuiltinExc::ValueError,
            "embedded null byte",
        ));
    }
    if bytes.try_reserve(1).is_err() {
        return Err(raise_exception::<u64>(py, BuiltinExc::MemoryError, ""));
    }
    Ok(std::ffi::CString::new(bytes).expect("NUL checked before native query"))
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
fn lookup_uid(
    name: &std::ffi::CStr,
) -> Result<Option<libc::uid_t>, molt_runtime_platform::userdb::AllocationError> {
    let _release = molt_runtime_core::GilReleaseGuard::suspend();
    molt_runtime_platform::userdb::uid_by_name(name)
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
fn lookup_gid(
    name: &std::ffi::CStr,
) -> Result<Option<libc::gid_t>, molt_runtime_platform::userdb::AllocationError> {
    let _release = molt_runtime_core::GilReleaseGuard::suspend();
    molt_runtime_platform::userdb::gid_by_name(name)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn molt_shutil_chown_attached_body(
    _py: &crate::PyToken<'_>,
    _path_bits: u64,
    _user_bits: u64,
    _group_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        raise_os_error_errno::<u64>(_py, libc::ENOSYS as i64, "chown")
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod capability_tests {
    use super::*;
    use crate::test_support::RuntimeTestTransaction;
    use crate::test_support::cargo_test_artifacts;

    fn take_error(py: &PyToken<'_>) -> (String, String) {
        assert!(exception_pending(py), "operation must raise");
        let raised = crate::molt_exception_last_attached_body(py);
        crate::molt_exception_clear_attached_body(py);
        let kind =
            crate::builtins::type_names::object_type_name(py, crate::TypeNameForm::TpName, raised);
        let message_bits =
            crate::builtins::exceptions::molt_exception_message_attached_body(py, raised);
        assert!(!exception_pending(py));
        let message = string_obj_to_owned(obj_from_bits(message_bits)).unwrap();
        dec_ref_bits(py, message_bits);
        dec_ref_bits(py, raised);
        (kind, message)
    }

    fn assert_denied(py: &PyToken<'_>, operation: &str, missing: &str) {
        assert_eq!(
            take_error(py),
            (
                "PermissionError".to_string(),
                format!("missing [{missing}] capabilities for '{operation}'"),
            ),
        );
    }

    #[test]
    fn filesystem_operations_report_only_all_missing_grants_before_host_work() {
        use crate::builtins::{contextlib, functions};
        type BinaryOperation = fn(&PyToken<'_>, u64, u64) -> u64;
        let cases: &[(&str, BinaryOperation)] = &[
            ("contextlib.chdir_enter", |py, src, _| {
                contextlib::molt_contextlib_chdir_enter_attached_body(py, src)
            }),
            ("contextlib.chdir_exit", |py, src, _| {
                contextlib::molt_contextlib_chdir_exit_attached_body(py, src)
            }),
            ("shutil.copy", |py, src, dst| {
                molt_shutil_copy_attached_body(py, src, dst)
            }),
            ("shutil.copy2", |py, src, dst| {
                molt_shutil_copy2_attached_body(py, src, dst)
            }),
            ("shutil.copymode", |py, src, dst| {
                molt_shutil_copymode_attached_body(py, src, dst, MoltObject::from_bool(true).bits())
            }),
            ("shutil.copystat", |py, src, dst| {
                molt_shutil_copystat_attached_body(py, src, dst, MoltObject::from_bool(true).bits())
            }),
            ("shutil.copytree", |py, src, dst| {
                molt_shutil_copytree_attached_body(
                    py,
                    src,
                    dst,
                    MoltObject::from_bool(false).bits(),
                )
            }),
            ("shutil.move", |py, src, dst| {
                molt_shutil_move_attached_body(py, src, dst)
            }),
            ("shutil.copyfile", |py, src, dst| {
                functions::molt_shutil_copyfile_attached_body(py, src, dst)
            }),
            ("py.compile.compile", |py, src, dst| {
                functions::molt_py_compile_compile_attached_body(py, src, dst)
            }),
        ];
        for (grants, missing) in [
            ("", "fs.read, fs.write"),
            ("fs.read", "fs.write"),
            ("fs.write", "fs.read"),
        ] {
            RuntimeTestTransaction::with_explicit_capabilities(grants, |py| {
                let artifacts =
                    cargo_test_artifacts::CargoTestArtifacts::new("filesystem-capability-denial")
                        .unwrap();
                let source = artifacts.path().join("source");
                let destination = artifacts.path().join("destination");
                fs::write(&source, b"untouched").unwrap();
                let source_bits = str_bits_local(py, &source.to_string_lossy());
                let destination_bits = str_bits_local(py, &destination.to_string_lossy());
                let cwd = std::env::current_dir().unwrap();
                for &(operation, invoke) in cases {
                    let _ = invoke(py, source_bits, destination_bits);
                    assert_denied(py, operation, missing);
                    assert_eq!(fs::read(&source).unwrap(), b"untouched");
                    assert!(!destination.exists());
                    assert_eq!(std::env::current_dir().unwrap(), cwd);
                }
                dec_ref_bits(py, source_bits);
                dec_ref_bits(py, destination_bits);
            });
        }
    }

    #[test]
    fn external_archives_report_complete_branch_requirements_before_host_work() {
        for (grants, missing) in [
            ("", "fs.read, fs.write, process.exec"),
            ("fs.read", "fs.write, process.exec"),
            ("fs.write", "fs.read, process.exec"),
            ("process.exec", "fs.read, fs.write"),
            ("fs.read,fs.write", "process.exec"),
            ("fs.read,process.exec", "fs.write"),
            ("fs.write,process.exec", "fs.read"),
        ] {
            RuntimeTestTransaction::with_explicit_capabilities(grants, |py| {
                let artifacts =
                    cargo_test_artifacts::CargoTestArtifacts::new("archive-capability-denial")
                        .unwrap();
                let base = artifacts.path().join("new-archive");
                let base_bits = str_bits_local(py, &base.to_string_lossy());
                let format_bits = str_bits_local(py, "tar");
                let _ = molt_shutil_make_archive_attached_body(
                    py,
                    base_bits,
                    format_bits,
                    MoltObject::none().bits(),
                );
                assert_denied(py, "shutil.make_archive.external", missing);
                assert!(!base.with_extension("tar").exists());
                let archive_bits =
                    str_bits_local(py, &base.with_extension("tar").to_string_lossy());
                let _ = molt_shutil_unpack_archive_attached_body(
                    py,
                    archive_bits,
                    MoltObject::none().bits(),
                );
                assert_denied(py, "shutil.unpack_archive.external", missing);
                dec_ref_bits(py, archive_bits);
                dec_ref_bits(py, format_bits);
                dec_ref_bits(py, base_bits);
            });
        }
    }

    #[cfg(feature = "stdlib_archive")]
    #[test]
    fn zip_archive_roundtrip_needs_no_process_capability() {
        RuntimeTestTransaction::with_explicit_capabilities("fs.read,fs.write", |py| {
            let artifacts =
                cargo_test_artifacts::CargoTestArtifacts::new("zip-capability-roundtrip").unwrap();
            let source = artifacts.path().join("source");
            let destination = artifacts.path().join("destination");
            fs::create_dir(&source).unwrap();
            fs::create_dir(&destination).unwrap();
            fs::write(source.join("payload.txt"), b"zip without process authority").unwrap();
            let base_bits = str_bits_local(py, &artifacts.path().join("archive").to_string_lossy());
            let format_bits = str_bits_local(py, "zip");
            let source_bits = str_bits_local(py, &source.to_string_lossy());
            let destination_bits = str_bits_local(py, &destination.to_string_lossy());
            let archive_bits =
                molt_shutil_make_archive_attached_body(py, base_bits, format_bits, source_bits);
            assert!(!exception_pending(py));
            let _ = molt_shutil_unpack_archive_attached_body(py, archive_bits, destination_bits);
            assert!(!exception_pending(py));
            assert_eq!(
                fs::read(destination.join("payload.txt")).unwrap(),
                b"zip without process authority"
            );
            for bits in [
                base_bits,
                format_bits,
                source_bits,
                destination_bits,
                archive_bits,
            ] {
                dec_ref_bits(py, bits);
            }
        });
    }

    #[cfg(not(feature = "stdlib_archive"))]
    #[test]
    fn unavailable_zip_creation_is_an_unknown_format() {
        // CPython without zlib leaves zip unregistered:
        // shutil.make_archive(..., "zip") raises
        // ValueError: unknown archive format 'zip'.
        RuntimeTestTransaction::with_explicit_capabilities("fs.read,fs.write", |py| {
            let base_bits = str_bits_local(py, "unused-archive");
            let format_bits = str_bits_local(py, "zip");
            let _ = molt_shutil_make_archive_attached_body(
                py,
                base_bits,
                format_bits,
                MoltObject::none().bits(),
            );
            assert_eq!(
                take_error(py),
                (
                    "ValueError".to_string(),
                    "unknown archive format 'zip'".to_string(),
                )
            );
            dec_ref_bits(py, base_bits);
            dec_ref_bits(py, format_bits);
        });
    }

    #[test]
    fn executable_lookup_requires_fs_read_before_selected_input_conversion() {
        use crate::builtins::functions::molt_shutil_which_attached_body;
        for grants in ["", "env.read", "fs.read"] {
            RuntimeTestTransaction::with_explicit_capabilities(grants, |py| {
                let invalid = MoltObject::none().bits();
                let empty_ptr = alloc_tuple(py, &[]);
                assert!(!empty_ptr.is_null());
                let empty = MoltObject::from_ptr(empty_ptr).bits();
                // Exercise both invalid files and invalid directories. Admission
                // must precede conversion, even when no files could be searched.
                for files in [invalid, empty] {
                    let _ = molt_shutil_which_attached_body(py, files, invalid, invalid);
                    if grants == "fs.read" {
                        assert_eq!(
                            take_error(py),
                            (
                                "TypeError".to_string(),
                                "which search inputs must be lists or tuples".to_string(),
                            ),
                        );
                    } else {
                        assert_denied(py, "shutil.which.explicit_path", "fs.read");
                    }
                }
                dec_ref_bits(py, empty);
            });
        }
    }

    #[test]
    fn executable_lookup_searches_selected_inputs_with_fs_read_only() {
        use crate::builtins::functions::molt_shutil_which_attached_body;
        RuntimeTestTransaction::with_explicit_capabilities("fs.read", |py| {
            let artifacts =
                cargo_test_artifacts::CargoTestArtifacts::new("which-selected-inputs").unwrap();
            let first = artifacts.path().join("first");
            let second = artifacts.path().join("second");
            fs::create_dir(&first).unwrap();
            fs::create_dir(&second).unwrap();
            fs::create_dir(first.join("probe")).unwrap();
            fs::write(first.join("alternate"), b"first directory candidate").unwrap();
            fs::write(second.join("probe"), b"second directory candidate").unwrap();
            #[cfg(unix)]
            {
                fs::set_permissions(first.join("alternate"), fs::Permissions::from_mode(0o600))
                    .unwrap();
                fs::set_permissions(second.join("probe"), fs::Permissions::from_mode(0o700))
                    .unwrap();
            }
            let names = [
                str_bits_local(py, "missing"),
                str_bits_local(py, "probe"),
                str_bits_local(py, "alternate"),
            ];
            let paths = [
                str_bits_local(py, &first.to_string_lossy()),
                str_bits_local(py, &second.to_string_lossy()),
            ];
            let sequence = |elements: &[u64], tuple: bool| {
                let pointer = if tuple {
                    alloc_tuple(py, elements)
                } else {
                    alloc_list(py, elements)
                };
                assert!(!pointer.is_null());
                MoltObject::from_ptr(pointer).bits()
            };
            // Both supported sequence owners implement this actual raw boundary.
            for tuple_files in [false, true] {
                let files = sequence(&names, tuple_files);
                let directories = sequence(&paths, !tuple_files);
                let executable = {
                    #[cfg(unix)]
                    {
                        second.join("probe")
                    }
                    #[cfg(not(unix))]
                    {
                        // Windows X_OK does not impose a permission-bit filter.
                        first.join("alternate")
                    }
                };
                for (mode, expected) in [(0, first.join("alternate")), (1, executable)] {
                    let result = molt_shutil_which_attached_body(
                        py,
                        files,
                        directories,
                        MoltObject::from_int(mode).bits(),
                    );
                    assert!(!exception_pending(py));
                    // Directory order precedes file order; an existing directory
                    // named probe is never an executable result, even for F_OK.
                    assert_eq!(
                        string_obj_to_owned(obj_from_bits(result)),
                        Some(expected.to_string_lossy().into_owned()),
                    );
                    dec_ref_bits(py, result);
                }
                let missing_files = sequence(&names[..1], tuple_files);
                let result = molt_shutil_which_attached_body(
                    py,
                    missing_files,
                    directories,
                    MoltObject::from_int(0).bits(),
                );
                assert!(!exception_pending(py));
                assert!(obj_from_bits(result).is_none());
                for bits in [result, missing_files, directories, files] {
                    dec_ref_bits(py, bits);
                }
            }
            for bits in names.into_iter().chain(paths) {
                dec_ref_bits(py, bits);
            }
        });
    }
}

include!("../attached_exports_generated/builtins/shutil.rs");
