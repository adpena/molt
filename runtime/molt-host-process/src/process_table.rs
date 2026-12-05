//! Birth-qualified observations for sampled host process custody.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io;

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
use darwin as platform;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// The platform's birth stamp, in the same clock as its custody markers.
    /// Linux uses boot-relative ticks and Darwin uses an epoch timestamp.
    pub started_at_ns: u64,
}

#[derive(Clone, Debug)]
pub struct ProcessRow {
    pub pid: u32,
    pub parent: Option<u32>,
    pub group: u32,
    /// Missing for a group member whose process details are withheld.
    pub identity: Option<ProcessIdentity>,
    pub exited: bool,
    pub command: OsString,
    rss_bytes: Option<u64>,
}

impl ProcessRow {
    /// An RSS observation bound to this process instance.
    pub fn resident_bytes(&self) -> io::Result<Option<u64>> {
        let Some(identity) = self.identity.filter(|_| !self.exited) else {
            return Ok(None);
        };
        if self.rss_bytes.is_some() {
            return Ok(self.rss_bytes);
        }
        platform::resident_bytes(identity)
    }

    /// A fresh argument observation, accepted only for the original birth.
    pub fn arguments(&self) -> io::Result<Option<Vec<OsString>>> {
        let Some(identity) = self.identity.filter(|_| !self.exited) else {
            return Ok(None);
        };
        platform::arguments(identity)
    }
}

/// Descendants of an isolated native guest. Once a process is admitted its
/// birth remains in custody across reparenting or process-group changes.
pub struct GuestProcessTree {
    root: ProcessIdentity,
    known: BTreeMap<u32, ProcessIdentity>,
}

impl GuestProcessTree {
    pub fn new(root: ProcessIdentity) -> Self {
        Self {
            root,
            known: BTreeMap::from([(root.pid, root)]),
        }
    }

    pub fn root_identity(&self) -> ProcessIdentity {
        self.root
    }

    fn admits_parent(&self, row: &ProcessRow, rows: &BTreeMap<u32, ProcessRow>) -> bool {
        let Some(parent) = row.parent.filter(|&parent| parent != row.pid) else {
            return false;
        };
        let (Some(row), Some(parent_row)) = (row.identity, rows.get(&parent)) else {
            return false;
        };
        parent_row.identity.is_some_and(|identity| {
            self.known.get(&parent) == Some(&identity)
                && identity.started_at_ns <= row.started_at_ns
        })
    }

    fn track(
        &mut self,
        rows: &BTreeMap<u32, ProcessRow>,
        reserved_root_group: bool,
    ) -> BTreeSet<u32> {
        // A reused numeric PID cannot gain descendants on the strength of an
        // earlier process. A withheld birth cannot revoke a previous one.
        self.known.retain(|pid, identity| {
            rows.get(pid)
                .and_then(|row| row.identity)
                .is_none_or(|observed| observed == *identity)
        });
        let mut unresolved = BTreeSet::new();
        loop {
            let before = self.known.len();
            for row in rows.values().filter(|row| !row.exited) {
                let reserved = reserved_root_group && row.group == self.root.pid;
                if !reserved && !self.admits_parent(row, rows) {
                    continue;
                }
                if let Some(identity) = row.identity {
                    if identity.started_at_ns >= self.root.started_at_ns {
                        self.known.insert(row.pid, identity);
                    }
                } else {
                    unresolved.insert(row.pid);
                }
            }
            if before == self.known.len() {
                break;
            }
        }
        unresolved
    }

    pub fn sample(&mut self) -> io::Result<GuestTreeSample> {
        let roots = self.known.keys().copied().collect();
        let rows = observe_trees(&roots, &BTreeSet::new())?;
        Ok(self.project(rows, false))
    }

    /// Close the observation while the child is still unreaped, which keeps
    /// its isolated group number reserved. This can admit members that
    /// outlived the root and thus have a different parent in the census.
    pub fn census_before_reap(&mut self) -> io::Result<GuestTreeSample> {
        let rows = process_census()?;
        if !rows
            .get(&self.root.pid)
            .is_some_and(|row| row.identity == Some(self.root) && row.group == self.root.pid)
        {
            return Err(io::Error::other(
                "native guest group lost its reserved root",
            ));
        }
        Ok(self.project(rows, true))
    }

    fn project(&mut self, mut rows: BTreeMap<u32, ProcessRow>, reserved: bool) -> GuestTreeSample {
        let mut unresolved = self.track(&rows, reserved);
        rows.retain(|pid, row| {
            let Some(known) = self.known.get(pid) else {
                return false;
            };
            if row.identity.is_none() && !row.exited {
                unresolved.insert(*pid);
            }
            row.identity == Some(*known) && !row.exited
        });
        GuestTreeSample {
            members: rows,
            unresolved,
        }
    }
}

pub struct GuestTreeSample {
    pub members: BTreeMap<u32, ProcessRow>,
    pub unresolved: BTreeSet<u32>,
}

/// Query one PID. An exited child stays visible until it is reaped.
pub fn process(pid: u32) -> io::Result<Option<ProcessRow>> {
    platform::process(pid)
}

/// A host census used to prove a process group's membership or absence.
pub fn process_census() -> io::Result<BTreeMap<u32, ProcessRow>> {
    platform::process_census()
}

/// Walk only the requested trees and named extra PIDs if the kernel offers
/// filtered child queries. A reused PID must still name the observed parent.
pub fn observe_trees(
    roots: &BTreeSet<u32>,
    additional: &BTreeSet<u32>,
) -> io::Result<BTreeMap<u32, ProcessRow>> {
    if !platform::has_filtered_children() {
        return process_census();
    }
    let mut rows = BTreeMap::new();
    for &pid in roots.union(additional) {
        if let Some(row) = process(pid)? {
            rows.insert(pid, row);
        }
    }
    let mut pending: Vec<_> = roots.iter().copied().collect();
    let mut walked = BTreeSet::new();
    while let Some(parent) = pending.pop() {
        if !rows.contains_key(&parent) || !walked.insert(parent) {
            continue;
        }
        for child in platform::children(parent)? {
            if let Some(row) = rows.get(&child) {
                if row.parent == Some(parent) {
                    pending.push(child);
                }
            } else if let Some(row) = process(child)?.filter(|row| row.parent == Some(parent)) {
                rows.insert(child, row);
                pending.push(child);
            }
        }
    }
    Ok(rows)
}

fn still_live(identity: ProcessIdentity) -> io::Result<bool> {
    process(identity.pid)
        .map(|row| row.is_some_and(|row| !row.exited && row.identity == Some(identity)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn observes_the_same_child_in_the_targeted_and_host_tables() {
        let mut child = Command::new("/bin/sleep").arg("20").spawn().unwrap();
        let parent = std::process::id();
        let pid = child.id();
        let targeted = observe_trees(&BTreeSet::from([parent]), &BTreeSet::new());
        let census = process_census();
        let observed = process(pid);
        child.kill().unwrap();
        child.wait().unwrap();

        let targeted = targeted.unwrap();
        let census = census.unwrap();
        let observed = observed.unwrap().unwrap();
        assert!(observed.identity.is_some());
        assert_eq!(observed.parent, Some(parent));
        assert_eq!(observed.identity, targeted[&pid].identity);
        assert_eq!(observed.identity, census[&pid].identity);
        assert!(!still_live(observed.identity.unwrap()).unwrap());
    }

    #[test]
    fn reparenting_preserves_admitted_birth_but_reuse_does_not_extend_custody() {
        let row = |pid, parent, started_at_ns| ProcessRow {
            pid,
            parent: Some(parent),
            group: 1,
            identity: Some(ProcessIdentity { pid, started_at_ns }),
            exited: false,
            command: OsString::new(),
            rss_bytes: Some(1),
        };
        let root = row(1, 0, 10);
        let mut tree = GuestProcessTree::new(root.identity.unwrap());
        let first = tree.project(BTreeMap::from([(1, root), (2, row(2, 1, 20))]), false);
        assert_eq!(first.members.len(), 2);

        let reparented = tree.project(BTreeMap::from([(2, row(2, 9, 20))]), false);
        assert_eq!(reparented.members.len(), 1);

        let reused = tree.project(
            BTreeMap::from([(2, row(2, 9, 30)), (3, row(3, 2, 40))]),
            false,
        );
        assert!(reused.members.is_empty());
        assert!(reused.unresolved.is_empty());
    }
}
