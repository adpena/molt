//! Test-only Python transport stand-in. Release builds select `--bin molt`.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;

const BOOTSTRAP: &str = include_str!("../../../../packaging/bootstrap.py");

fn main() {
    let args: Vec<OsString> = env::args_os().collect();
    #[cfg(unix)]
    if args.get(5).and_then(|argument| argument.to_str()) == Some(BOOTSTRAP) {
        report_bundle_admission(&args);
        return;
    }
    let expected_guest = [
        OsString::from("literal [x] & y.py"),
        OsString::from("--output"),
        OsString::from("binary with spaces"),
        OsString::from("λ source"),
    ];
    if args.get(1).and_then(|arg| arg.to_str()) == Some("-P") {
        // Environment mode: the interpreter beside the launcher runs the CLI
        // module with the working directory kept off `sys.path`.
        assert_eq!(
            args.len(),
            4 + expected_guest.len(),
            "launcher argv: {args:?}"
        );
        assert_eq!(args[2].to_str(), Some("-m"));
        assert_eq!(args[3].to_str(), Some("molt.cli"));
        assert_eq!(&args[4..], &expected_guest);
        println!("environment-ok");
        std::process::exit(24);
    }
    assert_eq!(
        args.len(),
        6 + expected_guest.len(),
        "launcher argv: {args:?}"
    );
    assert_eq!(args[1].to_str(), Some("-I"));
    assert_eq!(args[2].to_str(), Some("-B"));
    assert_eq!(args[3].to_str(), Some("-c"));
    assert_eq!(args[4].to_str(), Some(BOOTSTRAP));
    assert_eq!(
        PathBuf::from(args[5].as_os_str()),
        PathBuf::from(env::var_os("MOLT_LAUNCHER_EXPECTED_ROOT").expect("expected root"))
    );
    assert_eq!(&args[6..], &expected_guest);
    assert_eq!(
        env::var_os("MOLT_PROJECT_ROOT"),
        env::var_os("MOLT_LAUNCHER_EXPECTED_PROJECT")
    );
    #[cfg(windows)]
    {
        assert!(
            !args[5].to_string_lossy().starts_with(r"\\?\"),
            "ordinary installed roots must be consumable by Win32 C toolchains"
        );
        assert_eq!(
            env::var("PYTHON_MANAGER_AUTOMATIC_INSTALL").as_deref(),
            Ok("false")
        );
        assert!(env::var_os("PYLAUNCHER_ALLOW_INSTALL").is_none());
        assert!(env::var_os("PYLAUNCHER_ALWAYS_INSTALL").is_none());
    }
    println!("transport-ok");
    std::process::exit(23);
}

#[cfg(unix)]
fn report_bundle_admission(args: &[OsString]) {
    use molt_launcher::schema_generated::{
        BUNDLE_ADMISSION_LENGTH_BYTES, BundleAdmission, EnvEntry, SCHEMA_DIGEST,
    };
    use serde_bytes::{ByteArray, ByteBuf};
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;

    let descriptor = args[6].to_str().expect("admission fd").parse().expect("fd");
    // SAFETY: the launcher passed the sole inherited writer for this test.
    let mut channel = unsafe { File::from_raw_fd(descriptor) };
    let frame = env::var("PROBE_ADMISSION_FRAME").ok();
    if frame.is_some() {
        // SAFETY: this single-threaded stand-in only polls and exits in the
        // forked child. It holds this process's descriptor copies until the
        // test closes stdin. The timeout also bounds a failed test's helper.
        let holder = unsafe { libc::fork() };
        assert!(holder >= 0, "fork descriptor holder");
        if holder == 0 {
            let mut release = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: release is a valid descriptor for this bounded poll.
            unsafe {
                libc::poll(&mut release, 1, 120_000);
                libc::_exit(0);
            }
        }
    }
    let interpreter = env::var_os("PROBE_FINAL_INTERPRETER").expect("compiler probe");
    let response = BundleAdmission {
        schema_digest: ByteArray::new(SCHEMA_DIGEST),
        bundle_generation: "a".repeat(64),
        interpreter: ByteBuf::from(interpreter.as_bytes().to_vec()),
        cwd: ByteBuf::from(
            env::current_dir()
                .expect("cwd")
                .as_os_str()
                .as_bytes()
                .to_vec(),
        ),
        argv: args[8..]
            .iter()
            .map(|argument| ByteBuf::from(argument.as_bytes().to_vec()))
            .collect(),
        compiler_args: args[8..]
            .iter()
            .map(|argument| ByteBuf::from(argument.as_bytes().to_vec()))
            .collect(),
        environment: env::vars_os()
            .map(|(name, value)| EnvEntry {
                name: ByteBuf::from(name.as_bytes().to_vec()),
                value: ByteBuf::from(value.as_bytes().to_vec()),
            })
            .collect(),
    };
    let mut payload = serde_json::to_vec(&response).expect("encode admission response");
    let length = u32::try_from(payload.len()).expect("response length");
    let header: [u8; BUNDLE_ADMISSION_LENGTH_BYTES as usize] = length.to_be_bytes();
    if frame.as_deref() == Some("short-header") {
        channel.write_all(&header[..2]).expect("partial header");
    } else {
        channel.write_all(&header).expect("write admission header");
        if frame.as_deref() == Some("short-body") {
            payload.truncate(payload.len() - 1);
        }
        channel.write_all(&payload).expect("write admission body");
    }
    if let Some(ready) = env::var_os("PROBE_ADMISSION_READY") {
        std::fs::write(ready, []).expect("publish admission frame readiness");
    }
    if frame.as_deref() != Some("short-header")
        && PathBuf::from(env::var_os("PROBE_ADMISSION_REFUSAL").expect("refusal sentinel")).exists()
    {
        std::process::exit(31);
    }
}
