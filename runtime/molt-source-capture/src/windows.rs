use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{MaybeUninit, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Component, Path};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT, NtOpenFile,
};
use windows_sys::Win32::Foundation::{
    OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ, FILE_TYPE_DISK,
    FileBasicInfo, GetFileInformationByHandleEx, GetFileType,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use crate::capture::{outside_root, rooted_components};

#[path = "../../build_support/windows_file_identity.rs"]
mod windows_file_identity;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FileGeneration {
    identity: windows_file_identity::FileIdentityFacts,
    attributes: u32,
    pub(super) size: u64,
    written: i64,
    changed: i64,
}

pub(super) fn file_generation(file: &File) -> io::Result<FileGeneration> {
    let identity = windows_file_identity::file_identity_facts(file)?;
    if identity.file_id == 0 {
        return Err(io::Error::other("source file identity is unavailable"));
    }
    let mut info = MaybeUninit::<FILE_BASIC_INFO>::uninit();
    // FileBasicInfo initializes exactly one FILE_BASIC_INFO on success.
    let result = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok(FileGeneration {
        identity,
        attributes: info.FileAttributes,
        size: file.metadata()?.file_size(),
        written: info.LastWriteTime,
        changed: info.ChangeTime,
    })
}

pub(super) fn path_generation(path: &Path, root: Option<&Path>) -> io::Result<FileGeneration> {
    let file = match root {
        Some(root) => open_rooted(root, path, false)?,
        None => open_regular_source(path)?,
    };
    file_generation(&file)
}

fn open_checked(path: &Path, rooted: bool, directory: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).share_mode(FILE_SHARE_READ);
    if rooted {
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    }
    checked_entry(options.open(path)?, rooted, directory)
}

fn checked_entry(file: File, rooted: bool, directory: bool) -> io::Result<File> {
    // GetFileType takes a borrowed handle. Device files and pipes cannot
    // supply compiler inputs even when the pathname has a normal spelling.
    let disk = unsafe { GetFileType(file.as_raw_handle()) } == FILE_TYPE_DISK;
    let metadata = file.metadata()?;
    let expected_type = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !disk
        || !expected_type
        || (rooted && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a direct source entry of the expected kind",
        ));
    }
    Ok(file)
}

pub fn open_regular_source(path: &Path) -> io::Result<File> {
    open_checked(path, false, false)
}

pub(super) fn open_rooted(root: &Path, path: &Path, directory: bool) -> io::Result<File> {
    let components = rooted_components(root, path)?;
    let mut relative = Vec::new();
    for component in components {
        let Component::Normal(name) = component else {
            return Err(outside_root());
        };
        if !relative.is_empty() {
            relative.push(u16::from(b'\\'));
        }
        for word in name.encode_wide() {
            if word == u16::from(b':') || word == 0 {
                return Err(outside_root());
            }
            relative.push(word);
        }
    }
    let root = open_checked(root, true, true)?;
    if relative.is_empty() {
        return if directory {
            Ok(root)
        } else {
            Err(outside_root())
        };
    }

    // Resolve once relative to the admitted directory handle. The kernel
    // refuses reparses in any component and never looks the root up by name
    // again, even if another process changes the original pathname.
    let length = u16::try_from(relative.len().saturating_mul(size_of::<u16>()))
        .map_err(|_| outside_root())?;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: relative.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let kind = if directory {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    let mut handle = null_mut();
    let mut status_block = MaybeUninit::<IO_STATUS_BLOCK>::uninit();
    // Each input and output stays live until this synchronous call returns.
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            FILE_GENERIC_READ,
            &attributes,
            status_block.as_mut_ptr(),
            FILE_SHARE_READ,
            kind | FILE_SYNCHRONOUS_IO_NONALERT,
        )
    };
    if status < 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    if handle.is_null() {
        return Err(io::Error::other("source handle is unavailable"));
    }
    // NtOpenFile transferred ownership of a successful, non-null handle.
    checked_entry(unsafe { File::from_raw_handle(handle) }, true, directory)
}
