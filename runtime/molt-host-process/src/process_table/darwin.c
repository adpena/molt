#include <errno.h>
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <mach/vm_statistics.h>
#include <sys/proc.h>
#include <sys/proc_info.h>
#include <sys/sysctl.h>

#define MOLT_ASSERT_VM(field, offset, bytes) \
    _Static_assert(offsetof(struct vm_statistics64, field) == (offset), #field " offset"); \
    _Static_assert(sizeof(((struct vm_statistics64 *)0)->field) == (bytes), #field " width")
#include "molt_darwin_abi.h"

_Static_assert(sizeof(struct kinfo_proc) == MOLT_KINFO_SIZE, "kinfo_proc width");
_Static_assert(offsetof(struct kinfo_proc, kp_proc.p_starttime.tv_sec) == MOLT_KINFO_START_SEC, "birth seconds");
_Static_assert(offsetof(struct kinfo_proc, kp_proc.p_starttime.tv_usec) == MOLT_KINFO_START_USEC, "birth microseconds");
_Static_assert(offsetof(struct kinfo_proc, kp_proc.p_stat) == MOLT_KINFO_STATUS, "process status");
_Static_assert(offsetof(struct kinfo_proc, kp_proc.p_pid) == MOLT_KINFO_PID, "process pid");
_Static_assert(offsetof(struct kinfo_proc, kp_proc.p_comm) == MOLT_KINFO_COMM, "process command");
_Static_assert(sizeof(((struct kinfo_proc *)0)->kp_proc.p_comm) == MOLT_KINFO_COMM_SIZE, "process command width");
_Static_assert(offsetof(struct kinfo_proc, kp_eproc.e_ppid) == MOLT_KINFO_PPID, "process parent");
_Static_assert(offsetof(struct kinfo_proc, kp_eproc.e_pgid) == MOLT_KINFO_PGID, "process group");
_Static_assert(offsetof(struct kinfo_proc, kp_eproc.e_ucred.cr_uid) == MOLT_KINFO_UID, "process uid");
_Static_assert(sizeof(struct proc_taskinfo) == MOLT_TASK_SIZE, "libproc task width");
_Static_assert(offsetof(struct proc_taskinfo, pti_resident_size) == MOLT_TASK_RESIDENT, "libproc RSS");
_Static_assert(offsetof(struct vm_statistics64, total_uncompressed_pages_in_compressor) + sizeof(uint64_t) == MOLT_VM_SIZE,
               "Darwin VM statistics prefix");

// Copy only fields from the SDK's kinfo_proc. The Rust consumer never reads
// raw offsets into a structure whose layout belongs to the kernel ABI.
struct molt_darwin_process {
    int64_t start_seconds;
    int32_t start_microseconds;
    int32_t pid;
    int32_t parent;
    int32_t group;
    uint32_t uid;
    uint8_t exited;
    char command[MAXCOMLEN + 1];
};

static struct molt_darwin_process project(const struct kinfo_proc *kernel) {
    const struct extern_proc *process = &kernel->kp_proc;
    struct molt_darwin_process row = {
        .start_seconds = process->p_starttime.tv_sec,
        .start_microseconds = process->p_starttime.tv_usec,
        .pid = process->p_pid,
        .parent = kernel->kp_eproc.e_ppid,
        .group = kernel->kp_eproc.e_pgid,
        .uid = kernel->kp_eproc.e_ucred.cr_uid,
        .exited = process->p_stat == SZOMB,
    };
    memcpy(row.command, process->p_comm, sizeof(row.command));
    return row;
}

int molt_darwin_process_read(int32_t pid, struct molt_darwin_process *output) {
    int mib[] = {CTL_KERN, KERN_PROC, KERN_PROC_PID, pid};
    struct kinfo_proc kernel;
    size_t size = sizeof(kernel);
    if (sysctl(mib, 4, &kernel, &size, NULL, 0) != 0) {
        return errno;
    }
    if (size == 0) {
        return ESRCH;
    }
    if (size != sizeof(kernel) || kernel.kp_proc.p_pid != pid) {
        return EIO;
    }
    *output = project(&kernel);
    return 0;
}

int molt_darwin_process_table(struct molt_darwin_process **output, size_t *length) {
    int mib[] = {CTL_KERN, KERN_PROC, KERN_PROC_ALL};
    for (unsigned int attempt = 0; attempt < 8; ++attempt) {
        size_t size;
        if (sysctl(mib, 3, NULL, &size, NULL, 0) != 0) {
            return errno;
        }
        size += size / 8 + 64 * sizeof(struct kinfo_proc);
        struct kinfo_proc *kernel = malloc(size);
        if (kernel == NULL) {
            return ENOMEM;
        }
        if (sysctl(mib, 3, kernel, &size, NULL, 0) == 0) {
            if (size == 0 || size % sizeof(*kernel) != 0) {
                free(kernel);
                return EIO;
            }
            size_t count = size / sizeof(*kernel);
            struct molt_darwin_process *rows = calloc(count, sizeof(*rows));
            if (rows == NULL) {
                free(kernel);
                return ENOMEM;
            }
            for (size_t index = 0; index < count; ++index) {
                rows[index] = project(&kernel[index]);
            }
            free(kernel);
            *output = rows;
            *length = count;
            return 0;
        }
        int error = errno;
        free(kernel);
        if (error != ENOMEM) {
            return error;
        }
    }
    return ENOMEM;
}
