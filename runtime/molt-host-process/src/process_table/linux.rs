use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::sync::OnceLock;

use super::{ProcessIdentity, ProcessRow, still_live};

fn from_proc(path: impl AsRef<Path>) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn proc_value<T: std::str::FromStr>(field: &[u8]) -> Option<T> {
    std::str::from_utf8(field).ok()?.parse().ok()
}

fn clock() -> (u64, u64) {
    static CLOCK: OnceLock<(u64, u64)> = OnceLock::new();
    *CLOCK.get_or_init(|| {
        // SAFETY: both sysconf commands take no additional parameters.
        unsafe {
            let ticks = libc::sysconf(libc::_SC_CLK_TCK);
            let page = libc::sysconf(libc::_SC_PAGESIZE);
            (ticks.max(0) as u64, page.max(0) as u64)
        }
    })
}

fn parse(pid: u32, stat: &[u8], ticks: u64, page_size: u64) -> Option<ProcessRow> {
    let command_start = stat.iter().position(|&byte| byte == b'(')? + 1;
    let command_end = stat.iter().rposition(|&byte| byte == b')')?;
    let command = OsString::from_vec(stat.get(command_start..command_end)?.to_vec());
    let mut fields = stat
        .get(command_end + 1..)?
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty());
    let exited = matches!(fields.next()?, b"Z" | b"X" | b"x");
    let parent = proc_value(fields.next()?)?;
    let group = proc_value(fields.next()?)?;
    let start_ticks: u64 = proc_value(fields.nth(16)?)?;
    let started_at_ns = (u128::from(start_ticks) * 1_000_000_000)
        .checked_div(u128::from(ticks))?
        .try_into()
        .ok()?;
    let pages: i64 = proc_value(fields.nth(1)?)?;
    Some(ProcessRow {
        pid,
        parent: Some(parent),
        group,
        identity: Some(ProcessIdentity { pid, started_at_ns }),
        exited,
        command,
        rss_bytes: Some((pages.max(0) as u64).saturating_mul(page_size)),
    })
}

pub(super) fn process(pid: u32) -> io::Result<Option<ProcessRow>> {
    let Some(stat) = from_proc(format!("/proc/{pid}/stat"))? else {
        return Ok(None);
    };
    let (ticks, page_size) = clock();
    parse(pid, &stat, ticks, page_size)
        .map(Some)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid proc stat for PID {pid}"),
            )
        })
}

pub(super) fn process_census() -> io::Result<BTreeMap<u32, ProcessRow>> {
    let mut rows = BTreeMap::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if let Some(pid) = proc_value(entry.file_name().as_encoded_bytes())
            && let Some(row) = process(pid)?
        {
            rows.insert(pid, row);
        }
    }
    Ok(rows)
}

pub(super) fn has_filtered_children() -> bool {
    static FILTERED_CHILDREN: OnceLock<bool> = OnceLock::new();
    *FILTERED_CHILDREN.get_or_init(|| Path::new("/proc/thread-self/children").is_file())
}

pub(super) fn children(pid: u32) -> io::Result<Vec<u32>> {
    let tasks = match fs::read_dir(format!("/proc/{pid}/task")) {
        Ok(tasks) => tasks,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut children = Vec::new();
    for task in tasks {
        if let Some(bytes) = from_proc(task?.path().join("children"))? {
            children.extend(
                bytes
                    .split(|byte| byte.is_ascii_whitespace())
                    .filter_map(proc_value::<u32>),
            );
        }
    }
    Ok(children)
}

pub(super) fn resident_bytes(identity: ProcessIdentity) -> io::Result<Option<u64>> {
    Ok(process(identity.pid)?
        .filter(|row| !row.exited && row.identity == Some(identity))
        .and_then(|row| row.rss_bytes))
}

pub(super) fn arguments(identity: ProcessIdentity) -> io::Result<Option<Vec<OsString>>> {
    if !still_live(identity)? {
        return Ok(None);
    }
    let Some(bytes) = from_proc(format!("/proc/{}/cmdline", identity.pid))? else {
        return Ok(None);
    };
    if !still_live(identity)? || !bytes.ends_with(b"\0") {
        return Ok(None);
    }
    Ok(Some(
        bytes[..bytes.len() - 1]
            .split(|&byte| byte == 0)
            .map(|arg| OsString::from_vec(arg.to_vec()))
            .collect(),
    ))
}
