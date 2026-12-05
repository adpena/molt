use std::mem::MaybeUninit;
use std::ptr;
use std::sync::OnceLock;

use super::Capacity;

fn physical_memory() -> Option<u64> {
    let mut value = 0u64;
    let mut size = size_of::<u64>();
    // SAFETY: this property writes the physical bytes into one uint64_t.
    let status = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut value).cast(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    (status == 0 && size == size_of::<u64>()).then_some(value)
}

fn available_memory() -> Option<u64> {
    static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
    // SAFETY: this adds one send right. Keep it for the life of the guard.
    let host = *HOST.get_or_init(|| unsafe { mach2::mach_init::mach_host_self() });
    let mut statistics = MaybeUninit::<libc::vm_statistics64>::zeroed();
    // The original vm_statistics64 prefix is accepted across Darwin SDK
    // versions and contains every counter used for the available-byte rule.
    let legacy_header = std::mem::offset_of!(
        libc::vm_statistics64,
        total_uncompressed_pages_in_compressor
    ) + size_of::<u64>();
    let mut count = (legacy_header / size_of::<libc::natural_t>()) as libc::mach_msg_type_number_t;
    // SAFETY: count is the initialized buffer's available natural_t length.
    let status = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            statistics.as_mut_ptr().cast(),
            &mut count,
        )
    };
    if status != libc::KERN_SUCCESS {
        return None;
    }
    // SAFETY: the allocation was initialized to zero before the kernel write.
    let statistics = unsafe { statistics.assume_init() };
    let pages = u64::from(
        statistics
            .free_count
            .saturating_sub(statistics.speculative_count),
    ) + u64::from(statistics.inactive_count)
        + u64::from(statistics.speculative_count)
        + u64::from(statistics.purgeable_count);
    // SAFETY: sysconf with _SC_PAGESIZE takes no further arguments.
    let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    (pages > 0 && page_size > 0).then(|| pages.saturating_mul(page_size))
}

pub(super) fn host_memory() -> Capacity {
    Capacity {
        physical: physical_memory(),
        available: available_memory(),
    }
}
