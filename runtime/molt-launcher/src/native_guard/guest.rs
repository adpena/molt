//! The operating-system boundary for the ordinary sampled native guest.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use super::process_policy::{has_protected_lineage_executable, is_protected};
use molt_host_process::process_table::{
    self, GuestProcessTree, GuestTreeSample, ProcessIdentity, ProcessRow,
};
use molt_host_process::sampled_memory::RssLimits;

pub(super) fn isolate_child(command: &mut Command, rss_backstop: Option<u64>) {
    // SAFETY: the callback runs only async-signal-safe syscalls before exec.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            install_rss_backstop(rss_backstop);
            Ok(())
        });
    }
}

#[cfg(target_os = "linux")]
fn install_rss_backstop(_rss_backstop: Option<u64>) {
    // Linux's RLIMIT_RSS has no resident enforcement. RLIMIT_DATA bounds a
    // different resource and is used by compiler tools, outside this launch.
}

#[cfg(target_os = "macos")]
fn install_rss_backstop(rss_backstop: Option<u64>) {
    if let Some(bytes) = rss_backstop.filter(|&limit| limit != 0) {
        let mut limits = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: the structure matches both syscalls. As before, the sampled
        // guard enforces residency even if the kernel backstop is unavailable.
        unsafe {
            if libc::getrlimit(libc::RLIMIT_RSS, &mut limits) == 0 {
                limits.rlim_max = limits.rlim_max.min(bytes);
                limits.rlim_cur = limits.rlim_cur.min(limits.rlim_max);
                libc::setrlimit(libc::RLIMIT_RSS, &limits);
            }
        }
    }
}

/// A blocking observation without reaping lets a short guest wake the
/// sampler promptly and reserves its isolated group for the final census.
pub(super) fn child_exit_observer(child: &Child) -> io::Result<Receiver<io::Result<()>>> {
    let pid = child.id();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("molt-native-wait".into())
        .spawn(move || {
            let _ = send.send(observe_child_exit(pid));
        })?;
    Ok(receive)
}

fn observe_child_exit(pid: u32) -> io::Result<()> {
    // SAFETY: waitid accepts a mutable, zeroed siginfo and P_PID uses a
    // positive child PID. WNOWAIT leaves the root for the main guard to reap.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        loop {
            if libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

pub(super) struct GuestExit {
    pub(super) status: ExitStatus,
    pub(super) user: Duration,
    pub(super) system: Duration,
    pub(super) peak_rss_bytes: u64,
}

/// Consume the root after the last pre-reap census. wait4 binds resource
/// observations to the same process which supplies the terminal status.
pub(super) fn reap_guest(child: Child) -> io::Result<GuestExit> {
    let pid = child.id() as libc::pid_t;
    let mut status = 0;
    // SAFETY: wait4 writes the matching C status and rusage structures.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    loop {
        if unsafe { libc::wait4(pid, &mut status, 0, &mut usage) } == pid {
            break;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    let elapsed = |time: libc::timeval| {
        Duration::from_secs(time.tv_sec.max(0) as u64)
            + Duration::from_micros(time.tv_usec.max(0) as u64)
    };
    let peak_rss_bytes = usage.ru_maxrss.max(0) as u64;
    #[cfg(target_os = "linux")]
    let peak_rss_bytes = peak_rss_bytes.saturating_mul(1024);
    Ok(GuestExit {
        status: ExitStatus::from_raw(status),
        user: elapsed(usage.ru_utime),
        system: elapsed(usage.ru_stime),
        peak_rss_bytes,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RssTrip {
    Process {
        pid: u32,
        resident_bytes: u64,
        limit: u64,
    },
    Tree {
        resident_bytes: u64,
        limit: u64,
    },
}

#[derive(Default)]
pub(super) struct RssObservation {
    process: Option<(u32, u64)>,
    pub(super) tree: u64,
}

impl RssObservation {
    pub(super) fn sample(view: &GuestTreeSample) -> io::Result<Self> {
        let mut observation = Self::default();
        for row in view.members.values() {
            if let Some(resident) = row.resident_bytes()? {
                observation.tree = observation.tree.saturating_add(resident);
                if observation
                    .process
                    .is_none_or(|(_, current)| resident > current)
                {
                    observation.process = Some((row.pid, resident));
                }
            }
        }
        Ok(observation)
    }

    pub(super) fn trip(&self, limits: RssLimits) -> Option<RssTrip> {
        if let Some((pid, resident_bytes)) =
            self.process.filter(|&(_, bytes)| bytes > limits.process)
        {
            Some(RssTrip::Process {
                pid,
                resident_bytes,
                limit: limits.process,
            })
        } else if self.tree > limits.tree {
            Some(RssTrip::Tree {
                resident_bytes: self.tree,
                limit: limits.tree,
            })
        } else {
            None
        }
    }

    pub(super) fn peak_process_rss(&self) -> u64 {
        self.process.map_or(0, |(_, resident)| resident)
    }

    pub(super) fn peak_pid(&self) -> Option<u32> {
        self.process.map(|(pid, _)| pid)
    }
}

/// The automatic repo scope and the termination path share the same group
/// ownership and host-protection fence. The census is needed only after a
/// sampled descendant qualifies under the repo command policy.
pub(super) fn eligible_repo_groups(
    view: &GuestTreeSample,
    mut groups: BTreeSet<u32>,
) -> io::Result<BTreeSet<u32>> {
    if groups.is_empty() {
        return Ok(groups);
    }
    let census = process_table::process_census()?;
    let authority = SignalAuthority::new(&census, view, &groups)?;
    groups.retain(|group| !authority.protected.contains(group));
    Ok(groups)
}

/// Signal only a current birth that still belongs to the observed group.
/// Guard ancestors, a protected argv or an inaccessible command are never
/// acted on. A group can still be reported as unclosed in that case.
fn signal_owned(identity: ProcessIdentity, group: u32, signal: libc::c_int) -> io::Result<()> {
    let Some(current) = process_table::process(identity.pid)? else {
        return Ok(());
    };
    if current.exited
        || current.identity != Some(identity)
        || current.group != group
        || is_protected(&current)?
    {
        return Ok(());
    }
    let Some(current) = process_table::process(identity.pid)? else {
        return Ok(());
    };
    if current.identity != Some(identity) || current.exited || current.group != group {
        return Ok(());
    }
    // SAFETY: the PID and signal represent scalars, and the current process
    // observation is fenced against the admitted birth immediately before use.
    if unsafe { libc::kill(identity.pid as libc::pid_t, signal) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

pub(super) fn terminate_owned(view: &GuestTreeSample, signal: libc::c_int) -> io::Result<()> {
    let census = process_table::process_census()?;
    let candidates: BTreeSet<_> = view.members.values().map(|row| row.group).collect();
    let authority = SignalAuthority::new(&census, view, &candidates)?;
    let mut failure = None;
    for row in view.members.values().rev() {
        if !authority.protected.contains(&row.group)
            && let Some(identity) = row.identity
            && let Err(error) = signal_owned(identity, row.group, signal)
        {
            failure.get_or_insert(error);
        }
    }
    failure.map_or(Ok(()), Err)
}

struct SignalAuthority {
    protected: BTreeSet<u32>,
}

fn ancestors(rows: &BTreeMap<u32, ProcessRow>, pid: u32) -> BTreeSet<u32> {
    let mut found = BTreeSet::new();
    let mut pending = Some(pid);
    while let Some(pid) = pending.filter(|&pid| pid != 0 && found.insert(pid)) {
        pending = rows.get(&pid).and_then(|row| row.parent);
    }
    found
}

impl SignalAuthority {
    fn new(
        census: &BTreeMap<u32, ProcessRow>,
        sample: &GuestTreeSample,
        candidates: &BTreeSet<u32>,
    ) -> io::Result<Self> {
        let guard_pid = std::process::id();
        // SAFETY: getpgrp only returns the current process's group.
        let guard_group = unsafe { libc::getpgrp() } as u32;
        let guard_lineage = ancestors(census, guard_pid);
        let mut protected = BTreeSet::from([0, guard_group]);
        for member in census
            .values()
            .filter(|row| !row.exited && candidates.contains(&row.group))
        {
            let current_owner = sample.members.get(&member.pid).is_some_and(|previous| {
                member.identity.is_some()
                    && member.identity == previous.identity
                    && member.group == previous.group
            });
            if !current_owner || guard_lineage.contains(&member.pid) || is_protected(member)? {
                protected.insert(member.group);
                continue;
            }
            let lineage = ancestors(census, member.pid);
            let mut host_ancestor = false;
            for ancestor in lineage.iter().filter(|&&pid| pid != member.pid && pid != 1) {
                if let Some(row) = census.get(ancestor)
                    && is_protected(row)?
                {
                    host_ancestor = true;
                    break;
                }
            }
            if host_ancestor
                && (!lineage.contains(&guard_pid) || has_protected_lineage_executable(member)?)
            {
                protected.insert(member.group);
            }
        }
        Ok(Self { protected })
    }
}

/// The host census is reserved for terminal closure. Keep the root unreaped
/// while revalidating lingering group members and tracked escaped children.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum GuestClosure {
    Closed { orphans: BTreeSet<u32> },
    Unproven { groups: BTreeSet<u32> },
}

pub(super) fn close_before_reap(
    tree: &mut GuestProcessTree,
    wait: Duration,
) -> io::Result<GuestClosure> {
    let deadline = Instant::now()
        .checked_add(wait)
        .ok_or_else(|| io::Error::other("invalid guard termination deadline"))?;
    let mut orphans = BTreeSet::new();
    loop {
        let current = tree.census_before_reap()?;
        if current.members.is_empty() && current.unresolved.is_empty() {
            return Ok(GuestClosure::Closed { orphans });
        }
        if !current.members.contains_key(&tree.root_identity().pid) {
            orphans.extend(current.members.values().map(|row| row.group));
        }
        terminate_owned(&current, libc::SIGKILL)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let mut unclosed: BTreeSet<_> = current.members.values().map(|row| row.group).collect();
            for pid in current.unresolved {
                if let Some(row) = process_table::process(pid)? {
                    unclosed.insert(row.group);
                }
            }
            return Ok(GuestClosure::Unproven { groups: unclosed });
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closes_a_child_that_outlives_the_unreaped_root() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "/bin/sleep 20 & exit 17"]);
        isolate_child(&mut command, None);
        let child = command.spawn().unwrap();
        let identity = process_table::process(child.id())
            .unwrap()
            .unwrap()
            .identity
            .unwrap();
        let mut tree = GuestProcessTree::new(identity);
        let exit = child_exit_observer(&child).unwrap();
        exit.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        let closed = close_before_reap(&mut tree, Duration::from_secs(2)).unwrap();
        let guest = reap_guest(child).unwrap();
        assert!(matches!(closed, GuestClosure::Closed { .. }));
        assert_eq!(guest.status.code(), Some(17));
        assert!(guest.user + guest.system < Duration::from_secs(20));
        assert!(guest.peak_rss_bytes > 0);
    }
}
