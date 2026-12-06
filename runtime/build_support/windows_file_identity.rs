use std::fs::File;
use std::io;
use std::mem::{MaybeUninit, size_of};
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx,
};

/// The identity facts of an open handle that CPython's
/// `_Py_attribute_data_to_stat` (`Python/fileutils.c`) reports as `st_dev`,
/// `st_ino` and `st_nlink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentityFacts {
    pub volume_serial: u64,
    pub file_id: u128,
    pub links: u32,
}

/// Read the identity facts in CPython's order (`win32_xstat_slow_impl`):
/// `BY_HANDLE_FILE_INFORMATION` always, for the link count, the 32-bit serial
/// and the 64-bit index; then `FILE_ID_INFO` where the file system has it, whose
/// 64-bit serial and 128-bit ID take precedence. A zero ID falls back to the
/// index, as CPython does.
pub fn file_identity_facts(file: &File) -> io::Result<FileIdentityFacts> {
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    let mut facts = FileIdentityFacts {
        volume_serial: u64::from(info.dwVolumeSerialNumber),
        file_id: 0,
        links: info.nNumberOfLinks,
    };
    let mut id = MaybeUninit::<FILE_ID_INFO>::uninit();
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            id.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if success != 0 {
        let id = unsafe { id.assume_init() };
        facts.volume_serial = id.VolumeSerialNumber;
        facts.file_id = u128::from_le_bytes(id.FileId.Identifier);
    }
    if facts.file_id == 0 {
        facts.file_id =
            u128::from((u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow));
    }
    Ok(facts)
}
