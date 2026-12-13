use super::{
    RUNTIME_HOOKS_ABI_MAGIC, RUNTIME_HOOKS_ABI_VERSION, RuntimeHookTableIdentity, RuntimeHooks,
    RuntimeHooksPrefix, molt_cpython_abi_register_hooks,
};

// An old producer may allocate only its ABI prefix. Rejection must never read
// beyond that allocation or construct function pointers from absent bytes.
fn reject_prefix(prefix: RuntimeHooksPrefix) {
    let pointer = std::ptr::addr_of!(prefix).cast::<RuntimeHooks>();
    assert_eq!(unsafe { molt_cpython_abi_register_hooks(pointer) }, -1);
}

#[test]
fn incompatible_hook_tables_are_rejected_before_reading_callbacks() {
    for version in [RUNTIME_HOOKS_ABI_VERSION - 1, RUNTIME_HOOKS_ABI_VERSION + 1] {
        // A changed signature can have the same table size. Version alone
        // must reject it before reading even one callback.
        for size in [
            std::mem::size_of::<RuntimeHooksPrefix>(),
            std::mem::size_of::<RuntimeHooks>(),
        ] {
            reject_prefix(RuntimeHooksPrefix {
                abi_magic: RUNTIME_HOOKS_ABI_MAGIC,
                abi_version: version,
                struct_size: size as u32,
            });
        }
    }
    reject_prefix(RuntimeHooksPrefix {
        abi_magic: RUNTIME_HOOKS_ABI_MAGIC,
        abi_version: RUNTIME_HOOKS_ABI_VERSION,
        struct_size: std::mem::size_of::<RuntimeHooksPrefix>() as u32,
    });
    reject_prefix(RuntimeHooksPrefix {
        abi_magic: 0,
        abi_version: RUNTIME_HOOKS_ABI_VERSION,
        struct_size: std::mem::size_of::<RuntimeHooks>() as u32,
    });
    assert_eq!(
        unsafe { molt_cpython_abi_register_hooks(std::ptr::null()) },
        -1
    );
}

#[test]
fn incompatible_unaligned_hook_prefix_is_rejected() {
    let mut storage = [0u8; 1 + std::mem::size_of::<RuntimeHooksPrefix>()];
    let pointer = unsafe { storage.as_mut_ptr().add(1) };
    // Byte construction avoids depending on the test struct's alignment or
    // padding while exercising the public entrypoint's unaligned contract.
    let prefix = RuntimeHooksPrefix {
        abi_magic: RUNTIME_HOOKS_ABI_MAGIC,
        abi_version: RUNTIME_HOOKS_ABI_VERSION,
        struct_size: std::mem::size_of::<RuntimeHooksPrefix>() as u32,
    };
    unsafe { pointer.cast::<RuntimeHooksPrefix>().write_unaligned(prefix) };
    assert_eq!(
        unsafe { molt_cpython_abi_register_hooks(pointer.cast()) },
        -1
    );
}

// A mapped stack prefix cannot distinguish header-first admission from a full
// vtable overread. Put its final byte against an inaccessible page instead.
#[cfg(any(unix, windows))]
#[test]
fn rejected_hook_prefix_does_not_cross_guard_page() {
    use std::ffi::c_void;

    struct GuardedPages {
        address: *mut c_void,
        page_size: usize,
    }

    impl GuardedPages {
        fn new() -> Self {
            #[cfg(unix)]
            unsafe {
                let size = libc::sysconf(libc::_SC_PAGESIZE);
                assert!(size > 0);
                let page_size = size as usize;
                let address = libc::mmap(
                    std::ptr::null_mut(),
                    2 * page_size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                );
                assert_ne!(address, libc::MAP_FAILED);
                let pages = Self { address, page_size };
                assert_eq!(
                    libc::mprotect(
                        address.cast::<u8>().add(page_size).cast(),
                        page_size,
                        libc::PROT_NONE
                    ),
                    0
                );
                pages
            }
            #[cfg(windows)]
            unsafe {
                use windows_sys::Win32::System::{
                    Memory::{
                        MEM_COMMIT, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
                        VirtualProtect,
                    },
                    SystemInformation::{GetSystemInfo, SYSTEM_INFO},
                };
                let mut info: SYSTEM_INFO = std::mem::zeroed();
                GetSystemInfo(&mut info);
                let page_size = info.dwPageSize as usize;
                assert!(page_size > 0);
                let address = VirtualAlloc(
                    std::ptr::null(),
                    2 * page_size,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                );
                assert!(!address.is_null());
                let pages = Self { address, page_size };
                let mut previous = 0;
                assert_ne!(
                    VirtualProtect(
                        address.cast::<u8>().add(page_size).cast(),
                        page_size,
                        PAGE_NOACCESS,
                        &mut previous
                    ),
                    0
                );
                pages
            }
        }
    }

    impl Drop for GuardedPages {
        fn drop(&mut self) {
            #[cfg(unix)]
            unsafe {
                libc::munmap(self.address, 2 * self.page_size);
            }
            #[cfg(windows)]
            unsafe {
                use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
                VirtualFree(self.address, 0, MEM_RELEASE);
            }
        }
    }

    let pages = GuardedPages::new();
    for unaligned in [false, true] {
        let length = std::mem::size_of::<RuntimeHooksPrefix>();
        let pointer = unsafe {
            pages
                .address
                .cast::<u8>()
                .add(pages.page_size - length - usize::from(unaligned))
        };
        for (version, size) in [
            (RUNTIME_HOOKS_ABI_VERSION, length),
            (
                RUNTIME_HOOKS_ABI_VERSION - 1,
                std::mem::size_of::<RuntimeHooks>(),
            ),
            (
                RUNTIME_HOOKS_ABI_VERSION + 1,
                std::mem::size_of::<RuntimeHooks>(),
            ),
        ] {
            let prefix = RuntimeHooksPrefix {
                abi_magic: RUNTIME_HOOKS_ABI_MAGIC,
                abi_version: version,
                struct_size: size as u32,
            };
            unsafe {
                pointer.cast::<RuntimeHooksPrefix>().write_unaligned(prefix);
            }
            assert_eq!(
                unsafe { molt_cpython_abi_register_hooks(pointer.cast()) },
                -1
            );
        }
    }

    // Current size and version with a different callback schema must still
    // be rejected before the registration path reads any callback address.
    let identity_offset = std::mem::offset_of!(RuntimeHooks, abi_identity);
    let readable = identity_offset + std::mem::size_of::<RuntimeHookTableIdentity>();
    let pointer = unsafe { pages.address.add(pages.page_size - readable) };
    unsafe {
        pointer
            .cast::<RuntimeHooksPrefix>()
            .write_unaligned(RuntimeHooksPrefix {
                abi_magic: RUNTIME_HOOKS_ABI_MAGIC,
                abi_version: RUNTIME_HOOKS_ABI_VERSION,
                struct_size: std::mem::size_of::<RuntimeHooks>() as u32,
            });
        pointer
            .add(identity_offset)
            .cast::<RuntimeHookTableIdentity>()
            .write_unaligned(RuntimeHookTableIdentity(
                RuntimeHookTableIdentity::CURRENT.0 ^ 1,
            ));
        assert_eq!(molt_cpython_abi_register_hooks(pointer.cast()), -1);
    }
}
