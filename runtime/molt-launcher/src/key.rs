//! The request key: the SHA-256 of `KeyMaterial` (runtime/build_record_schema.toml).
//!
//! The key is a function of the arguments, the working directory, the filtered
//! environment, the launch mode, the interpreter as selected and the host only
//! (invariant I3). Every other fact that shapes the build is a recorded input.
//! Python never computes it.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use serde_bytes::{ByteArray, ByteBuf};
use sha2::{Digest, Sha256};

use crate::launch::HANDOFF_VARIABLE;
use crate::schema_generated::{EnvEntry, KeyMaterial, LaunchMode, SCHEMA_DIGEST};
use crate::selection_generated::{OUTPUT_NEUTRAL_NAMES, SESSION_NAMES, TRUE_VALUES};

fn bytes(value: &OsStr) -> ByteBuf {
    ByteBuf::from(value.as_bytes().to_vec())
}

/// `dx.generated_session_id`: the session id is a routing label, not a choice.
fn generated_session_id(environment: &[(OsString, OsString)]) -> bool {
    environment.iter().any(|(name, value)| {
        name.as_bytes() == b"MOLT_SESSION_ID_GENERATED"
            && value
                .to_str()
                .is_some_and(|text| TRUE_VALUES.contains(&text.trim().to_lowercase().as_str()))
    })
}

/// The keyed environment: sorted by name bytes, without terminal-session
/// names, output-neutral registry names and the launcher's own handoff.
pub fn keyed_environment(environment: &[(OsString, OsString)]) -> Vec<EnvEntry> {
    let generated = generated_session_id(environment);
    let mut entries: Vec<EnvEntry> = environment
        .iter()
        .filter(|(name, _)| {
            let Some(name) = name.to_str() else {
                return true;
            };
            name != HANDOFF_VARIABLE
                && SESSION_NAMES.binary_search(&name).is_err()
                && !(name.starts_with("MOLT_") && OUTPUT_NEUTRAL_NAMES.binary_search(&name).is_ok())
                && !(generated && name == "MOLT_SESSION_ID")
        })
        .map(|(name, value)| EnvEntry {
            name: bytes(name),
            value: bytes(value),
        })
        .collect();
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    entries
}

/// uname and the CPU identity: a record never crosses hosts that would
/// compile differently.
pub fn host_identity() -> Vec<ByteBuf> {
    let mut identity = Vec::new();
    // SAFETY: uname fills a zeroed utsname; each field is NUL-terminated.
    unsafe {
        let mut name: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut name) == 0 {
            for field in [&name.sysname[..], &name.release[..], &name.machine[..]] {
                let text = std::ffi::CStr::from_ptr(field.as_ptr());
                identity.push(ByteBuf::from(text.to_bytes().to_vec()));
            }
        }
    }
    identity.push(ByteBuf::from(cpu_identity()));
    identity
}

#[cfg(target_os = "macos")]
fn cpu_identity() -> Vec<u8> {
    let mut buffer = [0u8; 256];
    let mut size = buffer.len();
    let name = c"machdep.cpu.brand_string";
    // SAFETY: sysctlbyname writes at most `size` bytes into `buffer`.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return b"unknown-darwin-cpu".to_vec();
    }
    let end = buffer[..size]
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(size);
    buffer[..end].to_vec()
}

#[cfg(target_os = "linux")]
fn cpu_identity() -> Vec<u8> {
    // SAFETY: getauxval reads the process's auxiliary vector.
    let (hwcap, hwcap2) = unsafe {
        (
            libc::getauxval(libc::AT_HWCAP),
            libc::getauxval(libc::AT_HWCAP2),
        )
    };
    let mut identity = format!("hwcap={hwcap:x} hwcap2={hwcap2:x}").into_bytes();
    #[cfg(target_arch = "x86_64")]
    {
        // cpuid is available on every x86-64 processor.
        let brand: Vec<u8> = (0x8000_0002u32..=0x8000_0004)
            .flat_map(|leaf| {
                let result = std::arch::x86_64::__cpuid(leaf);
                [result.eax, result.ebx, result.ecx, result.edx]
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
            })
            .collect();
        identity.extend_from_slice(b" brand=");
        identity.extend(brand.into_iter().take_while(|&byte| byte != 0));
    }
    identity
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn cpu_identity() -> Vec<u8> {
    b"unknown-cpu".to_vec()
}

/// The SHA-256 of the key material's MessagePack encoding.
pub fn request_key(
    argv: &[OsString],
    cwd: &Path,
    environment: &[(OsString, OsString)],
    mode: LaunchMode,
    interpreter: &OsStr,
    host: Vec<ByteBuf>,
) -> Option<[u8; 32]> {
    let material = KeyMaterial {
        schema_digest: ByteArray::new(SCHEMA_DIGEST),
        argv: argv.iter().map(|arg| bytes(arg)).collect(),
        cwd: bytes(cwd.as_os_str()),
        environment: keyed_environment(environment),
        mode,
        interpreter: bytes(interpreter),
        host,
    };
    let encoded = rmp_serde::to_vec(&material).ok()?;
    Some(Sha256::digest(&encoded).into())
}
