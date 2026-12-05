//! Current and peak resident memory of this process.

#[cfg(target_os = "linux")]
pub fn current_process_rss_bytes() -> Option<u64> {
    let contents = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages = contents
        .split_ascii_whitespace()
        .nth(1)?
        .parse::<u64>()
        .ok()?;
    // SAFETY: sysconf with _SC_PAGESIZE takes no additional arguments.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let bytes = pages.checked_mul(u64::try_from(page_size).ok()?)?;
    (bytes > 0).then_some(bytes)
}

#[cfg(target_os = "macos")]
pub fn current_process_rss_bytes() -> Option<u64> {
    // SAFETY: getpid only reads the current process's ID.
    pid_rss_bytes(unsafe { libc::getpid() })
}

#[cfg(target_os = "macos")]
pub(super) fn pid_rss_bytes(pid: libc::pid_t) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most size bytes into the matching struct.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // SAFETY: proc_pidinfo returned the full size of the record.
    Some(unsafe { info.assume_init() }.pti_resident_size)
}

#[cfg(windows)]
pub fn current_process_rss_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut info = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: the current process pseudo-handle and matching buffer live across the call.
    let read = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &raw mut info, info.cb) };
    (read != 0).then_some(info.WorkingSetSize as u64)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn current_process_rss_bytes() -> Option<u64> {
    None
}

/// The largest resident set this process has reached since its image started.
///
/// Linux reads the address space's own high-water mark: `VmHWM` restarts at
/// `execve`, while `getrusage`'s `ru_maxrss` keeps the spawning parent's peak
/// across a vfork-style spawn, so a small child would report a large parent.
#[cfg(target_os = "linux")]
pub fn current_process_peak_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse::<u64>()
        .ok()?;
    kib.checked_mul(1024).filter(|bytes| *bytes > 0)
}

/// Darwin spawns without sharing the parent's address space, so the process's
/// own `ru_maxrss` (bytes) is its peak.
#[cfg(target_os = "macos")]
pub fn current_process_peak_rss_bytes() -> Option<u64> {
    // SAFETY: an all-zero `rusage` is a valid value of the plain C struct.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: getrusage writes only into the struct it is handed.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        return None;
    }
    u64::try_from(usage.ru_maxrss)
        .ok()
        .filter(|bytes| *bytes > 0)
}

#[cfg(windows)]
pub fn current_process_peak_rss_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut info = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: the current process pseudo-handle and matching buffer live across the call.
    let read = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &raw mut info, info.cb) };
    (read != 0).then_some(info.PeakWorkingSetSize as u64)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn current_process_peak_rss_bytes() -> Option<u64> {
    None
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    /// A child of a large parent reports its own peak, not the parent's.
    #[test]
    fn a_spawned_child_reports_its_own_peak() {
        const CHILD: &str = "MOLT_TEST_PEAK_RSS_CHILD";
        const PARENT_BYTES: usize = 768 * 1024 * 1024;
        if std::env::var_os(CHILD).is_some() {
            let peak = super::current_process_peak_rss_bytes().expect("peak");
            println!("peak={peak}");
            return;
        }
        // Touch every page so the parent's resident peak is real.
        let ballast = vec![1u8; PARENT_BYTES];
        assert!(super::current_process_peak_rss_bytes().unwrap() >= PARENT_BYTES as u64);
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "resident::tests::a_spawned_child_reports_its_own_peak",
            ])
            .arg("--nocapture")
            .env(CHILD, "1")
            .output()
            .unwrap();
        std::hint::black_box(&ballast);
        assert!(child.status.success(), "{child:?}");
        let stdout = String::from_utf8_lossy(&child.stdout);
        let peak: u64 = stdout
            .lines()
            .find_map(|line| line.strip_prefix("peak="))
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or_else(|| panic!("no peak in {stdout}"));
        assert!(
            peak < (PARENT_BYTES / 2) as u64,
            "the child reported {peak} bytes, near its parent's {PARENT_BYTES}"
        );
    }
}
