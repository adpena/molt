//! The release bootstrap admits the live environment before record replay.

use std::ffi::OsString;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::control_socket::{inherit_endpoint, read_frame};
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

pub(super) fn run_build(mut bootstrap: Command, root: &Path, args: &[OsString]) -> io::Result<i32> {
    const _: () = assert!(BUNDLE_ADMISSION_LENGTH_BYTES == 4);
    let (mut reader, writer) = UnixStream::pair()?;
    let descriptor = writer.as_raw_fd();
    bootstrap
        .arg(format!("{BUNDLE_ADMISSION_ENCODER}\n{ADMIT}"))
        .arg(BOOTSTRAP)
        .arg(descriptor.to_string())
        .arg(root)
        .args(args)
        .env_remove(HANDOFF_VARIABLE);
    inherit_endpoint(&mut bootstrap, &writer);
    let mut child = bootstrap.spawn()?;
    drop(writer);
    let payload = read_frame(
        &mut reader,
        &mut child,
        MAX_BUNDLE_ADMISSION_BYTES,
        "incomplete bundle bootstrap admission",
        "invalid bundle bootstrap admission",
        |_| Ok(()),
    );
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
