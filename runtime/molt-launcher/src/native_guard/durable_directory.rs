//! The durable identity carried by the existing guard scratch owner record.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct DirectoryIdentity {
    kind: VolumeKind,
    volume: String,
    file_id: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum VolumeKind {
    AppleUuid,
    LinuxUuid,
    BootScoped,
}

pub(super) fn directory_identity(path: &Path) -> io::Result<DirectoryIdentity> {
    let held = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)?;
    let metadata = held.metadata()?;
    let (kind, volume) = volume_identity(&held, metadata.dev())?;
    let named = fs::symlink_metadata(path)?;
    if !named.is_dir()
        || named.ino() == 0
        || (metadata.dev(), metadata.ino()) != (named.dev(), named.ino())
    {
        return Err(io::Error::other(
            "scratch directory changed while capturing identity",
        ));
    }
    Ok(DirectoryIdentity {
        kind,
        volume,
        file_id: format!("{:032x}", metadata.ino()),
    })
}

#[cfg(target_os = "macos")]
fn volume_identity(directory: &File, device: u64) -> io::Result<(VolumeKind, String)> {
    use std::os::fd::AsRawFd;

    let common = libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_DEVID;
    let volume = libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID;
    // SAFETY: zero is a valid unset attrlist field; the fields required by
    // this request are assigned before passing the struct to the kernel.
    let mut attributes: libc::attrlist = unsafe { std::mem::zeroed() };
    attributes.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    attributes.commonattr = common;
    attributes.volattr = volume;
    let mut raw = [0u8; 44];
    // SAFETY: the buffer has exactly the space for the returned attrlist.
    let status = unsafe {
        libc::fgetattrlist(
            directory.as_raw_fd(),
            (&raw mut attributes).cast(),
            raw.as_mut_ptr().cast(),
            raw.len(),
            libc::FSOPT_RETURN_REALDEV,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    let field = |index: usize| u32::from_ne_bytes(raw[index..index + 4].try_into().unwrap());
    if field(0) != raw.len() as u32
        || field(4) != common
        || field(8) != libc::ATTR_VOL_UUID
        || raw[12..24].iter().any(|&byte| byte != 0)
        || u64::from(field(24)) != device
        || raw[28..].iter().all(|&byte| byte == 0)
    {
        return Err(io::Error::other(
            "scratch filesystem did not report its real volume UUID",
        ));
    }
    Ok((
        VolumeKind::AppleUuid,
        super::custody::hex_bytes(&raw[28..44]),
    ))
}
