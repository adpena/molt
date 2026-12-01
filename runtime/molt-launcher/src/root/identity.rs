//! Descriptor-based observations of the durable directory identity in a DX binding.

use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde::Deserialize;

use crate::selection_generated::VolumeKind;

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct DirectoryIdentity {
    kind: VolumeKind,
    volume: String,
    file_id: String,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unverifiable directory identity",
    )
}

fn capture(kind: VolumeKind, volume: String, inode: u64) -> io::Result<DirectoryIdentity> {
    if inode == 0 {
        return Err(invalid());
    }
    Ok(DirectoryIdentity {
        kind,
        volume,
        file_id: format!("{inode:032x}"),
    })
}

pub(super) fn same_directory(left: &Metadata, right: &Metadata) -> bool {
    left.is_dir()
        && right.is_dir()
        && left.ino() == right.ino()
        && left.dev() == right.dev()
        && left.mode() == right.mode()
}

#[cfg(target_os = "macos")]
mod apple {
    use std::ffi::{CStr, CString};
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    use super::*;

    fn attributes<const SIZE: usize>(
        parent: &File,
        leaf: Option<&CStr>,
        common: u32,
        volume: u32,
    ) -> io::Result<[u8; SIZE]> {
        // The ABI describes the returned vnode attributes with one bitmap per group.
        let mut attrs: libc::attrlist = unsafe { std::mem::zeroed() };
        attrs.bitmapcount = 5;
        attrs.commonattr = common;
        attrs.volattr = volume;
        let attrs = (&mut attrs as *mut libc::attrlist).cast();
        let mut buffer = [0; SIZE];
        let data = buffer.as_mut_ptr().cast();
        // SAFETY: the held descriptor, attrlist, NUL-terminated name and result storage
        // remain live for the query. SIZE is the buffer extent passed to the kernel.
        let status = unsafe {
            let flags = libc::FSOPT_RETURN_REALDEV;
            match leaf {
                Some(leaf) => libc::getattrlistat(
                    parent.as_raw_fd(),
                    leaf.as_ptr(),
                    attrs,
                    data,
                    SIZE,
                    (flags | libc::FSOPT_NOFOLLOW).into(),
                ),
                None => libc::fgetattrlist(parent.as_raw_fd(), attrs, data, SIZE, flags),
            }
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
        let word = |offset| u32::from_ne_bytes(buffer[offset..offset + 4].try_into().unwrap());
        if word(0) as usize != SIZE
            || word(4) != common
            || word(8) != volume & !libc::ATTR_VOL_INFO
            || buffer[12..24] != [0; 12]
        {
            return Err(invalid());
        }
        Ok(buffer)
    }

    pub(super) fn directory(path: &Path, expected: &Metadata) -> io::Result<DirectoryIdentity> {
        let parent_path = path.parent().ok_or_else(invalid)?;
        let leaf = CString::new(path.file_name().ok_or_else(invalid)?.as_bytes())?;
        let parent = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_SEARCH)
            .open(parent_path)?;
        let held_parent = parent.metadata()?;
        let read_leaf = || {
            attributes::<36>(
                &parent,
                Some(&leaf),
                libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_DEVID | libc::ATTR_CMN_FILEID,
                0,
            )
        };
        let first = read_leaf()?;
        let volume = attributes::<44>(
            &parent,
            None,
            libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_DEVID,
            libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        )?;
        let inode = u64::from_ne_bytes(first[28..36].try_into().unwrap());
        let uuid = &volume[28..44];
        if first != read_leaf()?
            || first[24..28] != volume[24..28]
            || inode != expected.ino()
            || !same_directory(&held_parent, &fs::metadata(parent_path)?)
            || !same_directory(expected, &fs::symlink_metadata(path)?)
            || uuid == [0; 16]
        {
            return Err(invalid());
        }
        let uuid = u128::from_be_bytes(uuid.try_into().unwrap());
        capture(VolumeKind::AppleUuid, format!("{uuid:032x}"), inode)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};

    use super::*;

    // Linux RAMFS_MAGIC is defined by linux/magic.h. libc exposes TMPFS_MAGIC.
    const RAMFS_MAGIC: u32 = 0x8584_58f6;

    fn boot_volume(file: &File) -> io::Result<String> {
        // SAFETY: statx initializes the valid output buffer. AT_EMPTY_PATH queries the held fd.
        let mut observation: libc::statx = unsafe { std::mem::zeroed() };
        let status = unsafe {
            libc::statx(
                file.as_raw_fd(),
                c"".as_ptr(),
                libc::AT_EMPTY_PATH,
                libc::STATX_MNT_ID_UNIQUE,
                &mut observation,
            )
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
        if observation.stx_mask & libc::STATX_MNT_ID_UNIQUE == 0 || observation.stx_mnt_id == 0 {
            return Err(invalid());
        }
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        let parts: Vec<_> = boot.trim().split('-').collect();
        if parts.len() != 5
            || parts
                .iter()
                .zip([8, 4, 4, 4, 12])
                .any(|(part, size)| part.len() != size || !part.bytes().all(lower_hex))
        {
            return Err(invalid());
        }
        let boot = parts.concat();
        if boot.bytes().all(|byte| byte == b'0') {
            return Err(invalid());
        }
        Ok(format!("{boot}.mnt-{:016x}", observation.stx_mnt_id))
    }

    fn lower_hex(byte: u8) -> bool {
        byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
    }

    fn filesystem_uuid(device: u64) -> io::Result<String> {
        let mut uuid = None;
        for entry in fs::read_dir("/dev/disk/by-uuid")? {
            let entry = entry?;
            let info = match fs::metadata(entry.path()) {
                Ok(info) => info,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if !info.file_type().is_block_device() || info.rdev() != device {
                continue;
            }
            let name = entry.file_name().into_string().map_err(|_| invalid())?;
            if uuid.is_some()
                || name.is_empty()
                || name.len() > 128
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            {
                return Err(invalid());
            }
            uuid = Some(name);
        }
        uuid.ok_or_else(invalid)
    }

    pub(super) fn directory(path: &Path, expected: &Metadata) -> io::Result<DirectoryIdentity> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(path)?;
        let opened = file.metadata()?;
        if !same_directory(expected, &opened) {
            return Err(invalid());
        }
        // SAFETY: fstatfs initializes the valid output buffer for the held descriptor.
        let mut filesystem: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatfs(file.as_raw_fd(), &mut filesystem) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let filesystem_type = filesystem.f_type as u32;
        let (kind, volume) =
            if filesystem_type == libc::TMPFS_MAGIC as u32 || filesystem_type == RAMFS_MAGIC {
                (VolumeKind::BootScoped, boot_volume(&file)?)
            } else {
                (VolumeKind::LinuxUuid, filesystem_uuid(opened.dev())?)
            };
        if !same_directory(&opened, &fs::symlink_metadata(path)?) {
            return Err(invalid());
        }
        capture(kind, volume, opened.ino())
    }
}

pub(super) fn directory(path: &Path, expected: &Metadata) -> io::Result<DirectoryIdentity> {
    #[cfg(target_os = "macos")]
    return apple::directory(path, expected);
    #[cfg(target_os = "linux")]
    return linux::directory(path, expected);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (path, expected);
        Err(invalid())
    }
}
