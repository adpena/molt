//! CPython-equal strict lookups: `os.path.realpath(path, strict=True)` and the
//! `stat` file type the build record's `resolved_probe` takes.
//!
//! The algorithm is CPython 3.12 `posixpath._joinrealpath` over bytes: each
//! component is `lstat`ed, links are read and resolved recursively, and a link
//! met again before it resolved is a loop (`ELOOP`). Any lookup error is the
//! probe's outcome; `ENOENT` and `ENOTDIR` mean absent. Component `lstat`s are
//! memoized within one check, so sibling probes share their parents' lookups.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;

/// What one strict lookup found (`ProbeKind` with its detail).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeOutcome {
    Absent,
    Failed(i32),
    Resolved { path: Vec<u8>, file_type: u32 },
}

const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;

/// One check's `lstat` results by path: the mode, or the error number.
#[derive(Default)]
pub struct LstatMemo {
    modes: HashMap<Vec<u8>, Result<u32, i32>>,
}

impl LstatMemo {
    fn lstat_mode(&mut self, path: &[u8]) -> Result<u32, i32> {
        if let Some(found) = self.modes.get(path) {
            return *found;
        }
        let found = fs::symlink_metadata(OsStr::from_bytes(path))
            .map(|metadata| metadata.mode())
            .map_err(|error| errno(&error));
        self.modes.insert(path.to_vec(), found);
        found
    }
}

fn errno(error: &io::Error) -> i32 {
    error.raw_os_error().unwrap_or(libc::EIO)
}

/// `posixpath.split`: the head without trailing slashes (unless all slashes).
fn split(path: &[u8]) -> (&[u8], &[u8]) {
    let cut = path
        .iter()
        .rposition(|&byte| byte == b'/')
        .map_or(0, |i| i + 1);
    let (mut head, tail) = path.split_at(cut);
    if !head.is_empty() && head.iter().any(|&byte| byte != b'/') {
        while head.last() == Some(&b'/') {
            head = &head[..head.len() - 1];
        }
    }
    (head, tail)
}

/// `posixpath.join` of two components.
fn join(path: &[u8], name: &[u8]) -> Vec<u8> {
    if name.first() == Some(&b'/') {
        return name.to_vec();
    }
    let mut joined = path.to_vec();
    if !joined.is_empty() && joined.last() != Some(&b'/') {
        joined.push(b'/');
    }
    joined.extend_from_slice(name);
    joined
}

fn join_realpath(
    mut path: Vec<u8>,
    rest: &[u8],
    seen: &mut HashMap<Vec<u8>, Option<Vec<u8>>>,
    memo: &mut LstatMemo,
) -> Result<Vec<u8>, i32> {
    let mut rest = rest;
    if rest.first() == Some(&b'/') {
        rest = &rest[1..];
        path = b"/".to_vec();
    }
    while !rest.is_empty() {
        let (name, remainder) = match rest.iter().position(|&byte| byte == b'/') {
            Some(at) => (&rest[..at], &rest[at + 1..]),
            None => (rest, &rest[rest.len()..]),
        };
        rest = remainder;
        if name.is_empty() || name == b"." {
            continue;
        }
        if name == b".." {
            if path.is_empty() {
                path = b"..".to_vec();
            } else {
                let (head, tail) = split(&path);
                path = if tail == b".." {
                    join(&join(head, b".."), b"..")
                } else {
                    head.to_vec()
                };
            }
            continue;
        }
        let parent_len = path.len();
        if !path.is_empty() && !path.ends_with(b"/") {
            path.push(b'/');
        }
        path.extend_from_slice(name);
        let mode = memo.lstat_mode(&path)?;
        if mode & S_IFMT != S_IFLNK {
            continue;
        }
        match seen.get(&path) {
            Some(Some(resolved)) => {
                path = resolved.clone();
                continue;
            }
            // A link met again before it resolved: CPython's os.stat raises.
            Some(None) => return Err(libc::ELOOP),
            None => {}
        }
        if seen.len() >= 128 {
            return Err(libc::EOVERFLOW);
        }
        let newpath = path.clone();
        seen.insert(newpath.clone(), None);
        let target = fs::read_link(OsStr::from_bytes(&newpath))
            .map_err(|error| errno(&error))?
            .into_os_string()
            .into_vec();
        path.truncate(parent_len);
        path = join_realpath(path, &target, seen, memo)?;
        seen.insert(newpath, Some(path.clone()));
    }
    Ok(path)
}

/// `posixpath.normpath` for an absolute byte path.
fn normpath(path: &[u8]) -> Vec<u8> {
    let initial = if path.starts_with(b"//") && !path.starts_with(b"///") {
        2
    } else if path.starts_with(b"/") {
        1
    } else {
        0
    };
    let mut parts: Vec<&[u8]> = Vec::new();
    for component in path.split(|&byte| byte == b'/') {
        if component.is_empty() || component == b"." {
            continue;
        }
        if component != b".."
            || (initial == 0 && parts.is_empty())
            || parts.last() == Some(&&b".."[..])
        {
            parts.push(component);
        } else if !parts.is_empty() {
            parts.pop();
        }
    }
    let mut normal = vec![b'/'; initial];
    normal.extend_from_slice(&parts.join(&b'/'));
    if normal.is_empty() {
        normal.push(b'.');
    }
    normal
}

/// `os.path.realpath(path, strict=True)`; the error number on failure.
pub fn realpath_strict(path: &[u8], cwd: &[u8], memo: &mut LstatMemo) -> Result<Vec<u8>, i32> {
    let resolved = join_realpath(Vec::new(), path, &mut HashMap::new(), memo)?;
    // posixpath.abspath
    Ok(if resolved.first() == Some(&b'/') {
        resolved
    } else {
        normpath(&join(cwd, &resolved))
    })
}

/// `molt.input_report.resolved_probe`: strict realpath, then `stat`'s type.
pub fn resolved_probe(path: &[u8], cwd: &[u8], memo: &mut LstatMemo) -> ProbeOutcome {
    let failure = |code: i32| {
        if code == libc::ENOENT || code == libc::ENOTDIR {
            ProbeOutcome::Absent
        } else {
            ProbeOutcome::Failed(code)
        }
    };
    let resolved = match realpath_strict(path, cwd, memo) {
        Ok(resolved) => resolved,
        Err(code) => return failure(code),
    };
    match fs::metadata(OsStr::from_bytes(&resolved)) {
        Ok(metadata) => ProbeOutcome::Resolved {
            path: resolved,
            file_type: metadata.mode() & S_IFMT,
        },
        Err(error) => failure(errno(&error)),
    }
}
