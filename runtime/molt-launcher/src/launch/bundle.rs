//! The release bootstrap admits the live environment before record replay.

use std::ffi::OsString;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use super::{BOOTSTRAP, HANDOFF_VARIABLE, Interpreter, check_record, exec};
use crate::schema_generated::{
    BUNDLE_ADMISSION_ENCODER, BUNDLE_ADMISSION_LENGTH_BYTES, BundleAdmission, LaunchMode,
    MAX_BUNDLE_ADMISSION_BYTES, SCHEMA_DIGEST,
};

const ADMIT: &str = r#"
import sys
bootstrap = {"__name__": "_molt_bundle_bootstrap"}
exec(compile(sys.argv.pop(1), "<molt-bootstrap>", "exec"), bootstrap)
bootstrap["main"]((int(sys.argv.pop(1)), encode_bundle_admission))
"#;

fn invalid_admission() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid bundle bootstrap admission",
    )
}

fn read_part(reader: &mut UnixStream, child: &mut Child, mut part: &mut [u8]) -> io::Result<()> {
    let incomplete = || {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete bundle bootstrap admission",
        )
    };
    let mut producer_exited = false;
    while !part.is_empty() {
        match reader.read(part) {
            Ok(0) => return Err(incomplete()),
            Ok(read) => part = &mut part[read..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if producer_exited {
                    return Err(incomplete());
                }
                // Recheck the socket after observing exit so a concurrent final
                // write can still satisfy the frame. A forked holder cannot
                // keep the launcher waiting for the rest of a truncated frame.
                producer_exited = child.try_wait()?.is_some();
                if !producer_exited {
                    let mut readiness = libc::pollfd {
                        fd: reader.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: readiness names one initialized poll descriptor.
                    if unsafe { libc::poll(&mut readiness, 1, 20) } < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::Interrupted {
                            return Err(error);
                        }
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn read_admission(mut reader: UnixStream, child: &mut Child) -> io::Result<Vec<u8>> {
    reader.set_nonblocking(true)?;
    let mut header = [0; BUNDLE_ADMISSION_LENGTH_BYTES as usize];
    read_part(&mut reader, child, &mut header)?;
    let length = u32::from_be_bytes(header);
    if length == 0 || length > MAX_BUNDLE_ADMISSION_BYTES {
        return Err(invalid_admission());
    }
    let mut payload = vec![0; length as usize];
    read_part(&mut reader, child, &mut payload)?;
    Ok(payload)
}

pub(super) fn run_build(mut bootstrap: Command, root: &Path, args: &[OsString]) -> io::Result<i32> {
    let (reader, writer) = UnixStream::pair()?;
    let descriptor = writer.as_raw_fd();
    bootstrap
        .arg(format!("{BUNDLE_ADMISSION_ENCODER}\n{ADMIT}"))
        .arg(BOOTSTRAP)
        .arg(descriptor.to_string())
        .arg(root)
        .args(args)
        .env_remove(HANDOFF_VARIABLE);
    // SAFETY: fcntl is async-signal-safe. Clear close-on-exec only in the child
    // for this endpoint. The bootstrap restores it before running uv.
    unsafe {
        bootstrap.pre_exec(move || {
            if libc::fcntl(descriptor, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = bootstrap.spawn()?;
    drop(writer);
    let payload = read_admission(reader, &mut child);
    let status = child.wait()?;
    if !status.success() {
        return Ok(status
            .code()
            .or_else(|| status.signal().map(|signal| 128 + signal))
            .unwrap_or(1));
    }
    let admitted: BundleAdmission =
        serde_json::from_slice(&payload?).map_err(|_| invalid_admission())?;
    let interpreter = Interpreter {
        program: OsString::from_vec(admitted.interpreter.into_vec()),
        py_launcher: false,
    };
    let cwd = PathBuf::from(OsString::from_vec(admitted.cwd.into_vec()));
    if *admitted.schema_digest != SCHEMA_DIGEST
        || !Path::new(&interpreter.program).is_absolute()
        || !cwd.is_absolute()
        || admitted.bundle_generation.len() != 64
        || !admitted
            .bundle_generation
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(invalid_admission());
    }
    let environment: Vec<_> = admitted
        .environment
        .into_iter()
        .map(|entry| {
            (
                OsString::from_vec(entry.name.into_vec()),
                OsString::from_vec(entry.value.into_vec()),
            )
        })
        .collect();
    let compiler_args: Vec<_> = admitted
        .compiler_args
        .into_iter()
        .map(|argument| OsString::from_vec(argument.into_vec()))
        .collect();
    let handoff = match check_record(
        &compiler_args,
        LaunchMode::Bundle,
        &interpreter,
        None,
        &environment,
        Some(&admitted.bundle_generation),
        Some(&cwd),
    ) {
        Ok(code) => return Ok(code),
        Err(miss) => miss.into_handoff(&compiler_args),
    };
    let mut command = Command::new(&interpreter.program);
    command
        .args(
            admitted
                .argv
                .into_iter()
                .map(|argument| OsString::from_vec(argument.into_vec())),
        )
        .env_clear()
        .envs(environment)
        .current_dir(cwd);
    exec(command, handoff)
}
