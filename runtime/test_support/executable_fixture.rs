/// Install an executable fixture through a short child process. A copy or a
/// write made here would hold a write descriptor in this process; a sibling
/// test thread that forks before it closes hands that descriptor to its child,
/// and exec of the fixture fails with ETXTBSY until that child execs (Linux
/// deny_write_access). A hard link has no descriptor but bumps the shared
/// inode's ctime, which the launcher's build records bind.
pub fn install_executable(source: impl AsRef<std::path::Path>, destination: &std::path::Path) {
    #[cfg(unix)]
    {
        let status = std::process::Command::new("cp")
            .arg(source.as_ref())
            .arg(destination)
            .status()
            .expect("run cp");
        assert!(status.success(), "cp executable fixture: {status}");
    }
    #[cfg(not(unix))]
    std::fs::copy(source, destination).expect("copy executable fixture");
}
