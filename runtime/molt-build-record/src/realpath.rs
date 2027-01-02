//! CPython-equal strict lookups: `os.path.realpath(path, strict=True)` and the
//! `stat` file type the build record's `resolved_probe` takes.
//!
//! The algorithm is CPython 3.12 `posixpath._joinrealpath` over bytes: each
//! component is `lstat`ed, links are read and resolved recursively, and a link
//! met again before it resolved is a loop (`ELOOP`). Any lookup error is the
//! probe's outcome, and `molt_source_capture::host` says which one means absent.
//! Component `lstat`s are
//! memoized within one check, so sibling probes share their parents' lookups.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use molt_source_capture::host::{self, Host};

use super::schema_generated::{NO_PATH, PathNode};

/// What one strict lookup found (`ProbeKind` with its detail).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeOutcome<'a> {
    Absent,
    Failed(i32),
    Resolved { path: &'a [u8], file_type: u32 },
}

const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;

/// Why a lookup gives no file.
#[derive(Clone, Copy)]
enum Lost {
    Absent,
    /// The error number of the host.
    Failed(i32),
}

fn answer<T>(answer: Host<T>) -> Result<T, Lost> {
    match answer.found() {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Err(Lost::Absent),
        Err(fault) => Err(Lost::Failed(fault.errno().unwrap_or(libc::EIO))),
    }
}

fn path_of(path: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(path))
}

/// One check's `lstat` results by path.
#[derive(Default)]
struct LstatMemo {
    modes: HashMap<Vec<u8>, Result<u32, Lost>>,
}

impl LstatMemo {
    fn lstat_mode(&mut self, path: &[u8]) -> Result<u32, Lost> {
        if let Some(found) = self.modes.get(path) {
            return *found;
        }
        let found = answer(host::link_metadata(path_of(path))).map(|metadata| metadata.mode());
        self.modes.insert(path.to_vec(), found);
        found
    }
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
    path: &mut Vec<u8>,
    rest: &[u8],
    seen: &mut HashMap<Vec<u8>, Option<Vec<u8>>>,
    memo: &mut LstatMemo,
) -> Result<(), Lost> {
    let mut rest = rest;
    if rest.first() == Some(&b'/') {
        rest = &rest[1..];
        path.clear();
        path.push(b'/');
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
                path.extend_from_slice(b"..");
            } else {
                let (head, tail) = split(path);
                if tail == b".." {
                    path.extend_from_slice(b"/..");
                } else {
                    path.truncate(head.len());
                }
            }
            continue;
        }
        let parent_len = path.len();
        if !path.is_empty() && !path.ends_with(b"/") {
            path.push(b'/');
        }
        path.extend_from_slice(name);
        let mode = memo.lstat_mode(path)?;
        if mode & S_IFMT != S_IFLNK {
            continue;
        }
        match seen.get(path.as_slice()) {
            Some(Some(resolved)) => {
                path.clone_from(resolved);
                continue;
            }
            // A link met again before it resolved: CPython's os.stat raises.
            Some(None) => return Err(Lost::Failed(libc::ELOOP)),
            None => {}
        }
        if seen.len() >= 128 {
            return Err(Lost::Failed(libc::EOVERFLOW));
        }
        let newpath = path.clone();
        seen.insert(newpath.clone(), None);
        let target = answer(host::link_target(path_of(&newpath)))?
            .into_os_string()
            .into_vec();
        path.truncate(parent_len);
        join_realpath(path, &target, seen, memo)?;
        seen.insert(newpath, Some(path.clone()));
    }
    Ok(())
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

/// A worker can continue from a sibling's literal parent if every component
/// was already observed without following links or normalizing the spelling.
/// A link always gets a new loop check and readlink, even across siblings.
#[derive(Default)]
pub struct ProbeMemo {
    modes: LstatMemo,
    resolved: Vec<u8>,
    direct_parent: Option<(u32, usize)>,
}

impl ProbeMemo {
    fn realpath_strict(&mut self, node: &PathNode, path: &[u8], cwd: &[u8]) -> Result<&[u8], Lost> {
        let rest = match self.direct_parent.take() {
            Some((parent, len)) if parent == node.parent => {
                self.resolved.truncate(len);
                node.name.as_slice()
            }
            _ => {
                self.resolved.clear();
                path
            }
        };
        let mut seen = HashMap::new();
        let result = join_realpath(&mut self.resolved, rest, &mut seen, &mut self.modes);
        // A failed leaf still had a successful parent traversal. Refuse to
        // reuse a partial walk, a relative path or a path containing a link.
        if node.parent != NO_PATH
            && path.starts_with(b"/")
            && seen.is_empty()
            && self.resolved == path
        {
            let parent_len = path.len() - node.name.len() - 1;
            self.direct_parent = Some((node.parent, parent_len.max(1)));
        }
        result?;
        if !self.resolved.starts_with(b"/") {
            self.resolved = normpath(&join(cwd, &self.resolved));
        }
        Ok(&self.resolved)
    }
}

/// `molt.input_report.resolved_probe`: strict realpath, then `stat`'s type.
pub fn resolved_probe<'a>(
    node: &PathNode,
    path: &[u8],
    cwd: &[u8],
    memo: &'a mut ProbeMemo,
) -> ProbeOutcome<'a> {
    let found = memo.realpath_strict(node, path, cwd).and_then(|resolved| {
        let metadata = answer(host::metadata(path_of(resolved)))?;
        Ok((resolved, metadata.mode() & S_IFMT))
    });
    match found {
        Ok((path, file_type)) => ProbeOutcome::Resolved { path, file_type },
        Err(Lost::Absent) => ProbeOutcome::Absent,
        Err(Lost::Failed(errno)) => ProbeOutcome::Failed(errno),
    }
}
