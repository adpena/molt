use std::fs;
use std::path::{Component, Path, PathBuf};

use super::Capacity;

fn member_path(value: &str) -> Option<&Path> {
    let path = Path::new(value.trim_start_matches('/'));
    path.components()
        .all(|part| matches!(part, Component::Normal(_)))
        .then_some(path)
}

fn cgroup_directories() -> (PathBuf, PathBuf) {
    let root = Path::new("/sys/fs/cgroup");
    let legacy_root = root.join("memory");
    let membership = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let mut unified = root.to_path_buf();
    let mut legacy = legacy_root.clone();
    for line in membership.lines() {
        let mut fields = line.splitn(3, ':');
        let [Some(_), Some(controllers), Some(relative)] =
            [fields.next(), fields.next(), fields.next()]
        else {
            continue;
        };
        let Some(relative) = member_path(relative) else {
            continue;
        };
        if controllers.is_empty() {
            let candidate = root.join(relative);
            if candidate.join("memory.max").is_file() {
                unified = candidate;
            }
        } else if controllers
            .split(',')
            .any(|controller| controller == "memory")
        {
            let candidate = legacy_root.join(relative);
            if candidate.join("memory.limit_in_bytes").is_file() {
                legacy = candidate;
            }
        }
    }
    (unified, legacy)
}

fn read_bytes(path: &Path, name: &str) -> Option<u64> {
    fs::read_to_string(path.join(name))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn cgroup_memory() -> Capacity {
    let (unified, legacy) = cgroup_directories();
    let unified_limit = read_bytes(&unified, "memory.max").filter(|&limit| limit != 0);
    let (path, limit, current) = if unified_limit.is_some() {
        (&unified, unified_limit, "memory.current")
    } else {
        (
            &legacy,
            read_bytes(&legacy, "memory.limit_in_bytes").filter(|&limit| limit != 0),
            "memory.usage_in_bytes",
        )
    };
    let available = limit.and_then(|limit| {
        let usage = read_bytes(path, current)?;
        let stats = fs::read_to_string(path.join("memory.stat")).unwrap_or_default();
        let reclaimable = stats
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(' ')?;
                matches!(name, "inactive_file" | "total_inactive_file")
                    .then(|| value.parse::<u64>().unwrap_or_default())
            })
            .unwrap_or_default();
        Some(limit.saturating_sub(usage - reclaimable.min(usage)))
    });
    Capacity {
        physical: limit,
        available,
    }
}

fn bound(machine: Option<u64>, cgroup: Option<u64>) -> Option<u64> {
    match (machine, cgroup) {
        (Some(machine), Some(cgroup)) => Some(machine.min(cgroup)),
        (machine, cgroup) => machine.or(cgroup),
    }
}

pub(super) fn host_memory() -> Capacity {
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mut physical = None;
    let mut available = None;
    for line in meminfo.lines() {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let dst = match name {
            "MemTotal" => &mut physical,
            "MemAvailable" => &mut available,
            _ => continue,
        };
        *dst = rest
            .split_ascii_whitespace()
            .next()
            .and_then(|value| value.parse::<u64>().ok())
            .map(|kib| kib.saturating_mul(1024));
    }
    let cgroup = cgroup_memory();
    let physical = bound(physical, cgroup.physical);
    let available = bound(available, cgroup.available);
    if physical.is_some() || available.is_some() {
        return Capacity {
            physical,
            available,
        };
    }
    // SAFETY: these sysconf selectors take no extra arguments.
    let (page, pages) = unsafe {
        (
            libc::sysconf(libc::_SC_PAGESIZE),
            libc::sysconf(libc::_SC_AVPHYS_PAGES),
        )
    };
    Capacity {
        physical: crate::detect_physical_memory_bytes(),
        available: (page > 0 && pages > 0).then(|| (page as u64).saturating_mul(pages as u64)),
    }
}
