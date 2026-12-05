use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStringExt;
use std::ptr;

use super::{ProcessIdentity, ProcessRow, still_live};

#[repr(C)]
struct KernelRow {
    start_seconds: i64,
    start_microseconds: i32,
    pid: i32,
    parent: i32,
    group: i32,
    uid: u32,
    exited: u8,
    command: [u8; libc::MAXCOMLEN + 1],
}

unsafe extern "C" {
    fn molt_darwin_process_read(pid: i32, output: *mut KernelRow) -> libc::c_int;
    fn molt_darwin_process_table(output: *mut *mut KernelRow, length: *mut usize) -> libc::c_int;
}

impl KernelRow {
    fn project(&self, viewer: u32) -> Option<ProcessRow> {
        let pid = u32::try_from(self.pid).ok().filter(|&pid| pid != 0)?;
        let started_at_ns = u64::try_from(self.start_seconds)
            .ok()?
            .checked_mul(1_000_000_000)?
            .checked_add(
                u64::try_from(self.start_microseconds)
                    .ok()?
                    .checked_mul(1_000)?,
            )?;
        if started_at_ns == 0 {
            return None;
        }
        let details_visible = viewer == 0 || self.uid == viewer;
        let command = self
            .command
            .split(|&byte| byte == 0)
            .next()
            .unwrap_or_default();
        Some(ProcessRow {
            pid,
            parent: details_visible.then(|| self.parent.max(0) as u32),
            group: self.group.max(0) as u32,
            identity: details_visible.then_some(ProcessIdentity { pid, started_at_ns }),
            exited: self.exited != 0,
            command: OsString::from_vec(command.to_vec()),
            rss_bytes: None,
        })
    }
}

pub(super) fn process(pid: u32) -> io::Result<Option<ProcessRow>> {
    let Ok(pid) = i32::try_from(pid) else {
        return Ok(None);
    };
    let mut row = MaybeUninit::<KernelRow>::uninit();
    // SAFETY: the C function writes to the matching ABI row on success.
    let status = unsafe { molt_darwin_process_read(pid, row.as_mut_ptr()) };
    match status {
        // SAFETY: a successful read supplied a complete row, and geteuid
        // only reads the viewer's effective UID.
        0 => Ok(unsafe { row.assume_init().project(libc::geteuid()) }),
        libc::ESRCH => Ok(None),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

pub(super) fn process_census() -> io::Result<BTreeMap<u32, ProcessRow>> {
    let mut rows = ptr::null_mut();
    let mut length = 0;
    // SAFETY: both out-pointers name initialized stack slots. On success
    // C allocated an array of exactly length initialized ABI rows.
    let status = unsafe { molt_darwin_process_table(&mut rows, &mut length) };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    // SAFETY: successful calls return a nonempty malloc allocation. Process
    // rows own their projected fields and retain no reference to that memory.
    let result = unsafe {
        let viewer = libc::geteuid();
        let result = std::slice::from_raw_parts(rows, length)
            .iter()
            .filter_map(|row| row.project(viewer))
            .map(|row| (row.pid, row))
            .collect();
        libc::free(rows.cast());
        result
    };
    Ok(result)
}

pub(super) fn has_filtered_children() -> bool {
    true
}

pub(super) fn children(pid: u32) -> io::Result<Vec<u32>> {
    const PROC_PPID_ONLY: u32 = 6;
    let pid_size = size_of::<libc::pid_t>();
    for _ in 0..8 {
        // SAFETY: a null buffer requests the byte count for this query.
        let needed = unsafe { libc::proc_listpids(PROC_PPID_ONLY, pid, ptr::null_mut(), 0) };
        let needed = usize::try_from(needed).map_err(|_| io::Error::last_os_error())?;
        let mut children = vec![0i32; needed / pid_size + 16];
        let buffer_size = i32::try_from(children.len() * pid_size).map_err(io::Error::other)?;
        // SAFETY: the capacity describes the whole allocated pid_t array.
        let filled = unsafe {
            libc::proc_listpids(
                PROC_PPID_ONLY,
                pid,
                children.as_mut_ptr().cast(),
                buffer_size,
            )
        };
        let filled = usize::try_from(filled).map_err(|_| io::Error::last_os_error())?;
        if filled < buffer_size as usize {
            children.truncate(filled / pid_size);
            return Ok(children
                .into_iter()
                .filter_map(|child| u32::try_from(child).ok())
                .filter(|&child| child != 0)
                .collect());
        }
    }
    Err(io::Error::other(
        "Darwin child process list kept outgrowing its buffer",
    ))
}

pub(super) fn resident_bytes(identity: ProcessIdentity) -> io::Result<Option<u64>> {
    if !still_live(identity)? {
        return Ok(None);
    }
    let rss = crate::resident::pid_rss_bytes(identity.pid as libc::pid_t);
    if rss.is_some() && still_live(identity)? {
        Ok(rss)
    } else {
        Ok(None)
    }
}

pub(super) fn arguments(identity: ProcessIdentity) -> io::Result<Option<Vec<OsString>>> {
    if !still_live(identity)? {
        return Ok(None);
    }
    let mut size = 0;
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROCARGS2,
        identity.pid as libc::c_int,
    ];
    // SAFETY: a null output pointer selects the size query. The live MIB
    // describes the selected process's arguments.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            ptr::null_mut(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Ok(None);
    }
    let mut bytes = vec![0; size];
    // SAFETY: the output buffer has exactly the space described by size.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            bytes.as_mut_ptr().cast(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    } != 0
        || !still_live(identity)?
    {
        return Ok(None);
    }
    let Some(bytes) = bytes.get(..size) else {
        return Ok(None);
    };
    Ok(decode_arguments(bytes))
}

fn decode_arguments(bytes: &[u8]) -> Option<Vec<OsString>> {
    let (argument_count, rest) = bytes.split_first_chunk::<4>()?;
    let argument_count = usize::try_from(i32::from_ne_bytes(*argument_count)).ok()?;
    let executable_end = rest.iter().position(|&byte| byte == 0)?;
    let rest = rest.get(executable_end + 1..)?;
    let argv_start = rest.iter().position(|&byte| byte != 0)?;
    let arguments: Vec<_> = rest
        .get(argv_start..)?
        .split_inclusive(|&byte| byte == 0)
        .take(argument_count)
        .filter_map(|argument| argument.strip_suffix(b"\0"))
        .map(|argument| OsString::from_vec(argument.to_vec()))
        .collect();
    (arguments.len() == argument_count && argument_count > 0).then_some(arguments)
}
