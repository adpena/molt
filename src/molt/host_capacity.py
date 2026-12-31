"""How much work this machine can run (docs/design/host_capacity.md).

The one host capacity authority. A tool asks it how many workers of a
declared unit fit on this machine, never for a fixed number, so the same
command sizes itself on an 8 GB laptop, a 128 GB workstation and a CI runner.
"""

from __future__ import annotations

import os
import secrets
import sys
import threading
import time
from collections.abc import Callable, Generator, Mapping, Sequence
from contextlib import contextmanager, suppress
from dataclasses import dataclass, field, replace
from enum import StrEnum
from pathlib import Path
from typing import Any, BinaryIO, NamedTuple, Self, cast

from molt import lease_cgroup
from molt.host_process_policy import host_process_policy

_CGROUP_ROOT = Path("/sys/fs/cgroup")
_CGROUP_MEMBERSHIP = Path("/proc/self/cgroup")
# The memory a parent lets this process tree use: the memory guard exports
# the tree cap it enforces.
MEMORY_SLICE_ENV = "MOLT_HOST_MEMORY_SLICE_BYTES"
# The jobs that a harness runs at once inside that slice and on these CPUs. It
# sizes a compiler's workers. It never lowers a kill limit: a guard reads only
# the slice, so one job may exceed its part while the whole tree fits.
SHARED_JOBS_ENV = "MOLT_HOST_SHARED_JOBS"
# Ad hoc or unowned pytest targets use this unit; registered commands and
# local cohorts project their measured owning envelopes from the proof plan.
DEFAULT_PYTEST_WORKER_MEMORY_GB = 2.5
_GIB = 1024**3
# What the operating system and its supervisors keep of physical memory: a
# fraction, at least the minimum and at most the maximum.
RESERVE_FRACTION = 0.06
RESERVE_MIN_BYTES = 1 * _GIB
RESERVE_MAX_BYTES = 12 * _GIB


def cpu_count(
    *,
    cgroup_root: Path = _CGROUP_ROOT,
    membership_path: Path = _CGROUP_MEMBERSHIP,
) -> int:
    """CPUs this process may run on.

    The rule of Rust's ``available_parallelism``, which the backend daemon
    already uses: the process's CPU affinity, then the Linux cgroup CPU quota
    (quota divided by period, rounded down, at least 1). ``os.cpu_count``
    alone counts every CPU of the machine, including ones the process may
    not use.
    """
    count: int | None
    if hasattr(os, "process_cpu_count"):  # Python 3.13+: affinity everywhere
        count = os.process_cpu_count()
    elif hasattr(os, "sched_getaffinity"):
        count = len(os.sched_getaffinity(0))
    else:
        count = os.cpu_count()
    count = max(1, count or 1)
    if sys.platform.startswith("linux"):
        quota = cgroup_cpu_quota(
            cgroup_root=cgroup_root, membership_path=membership_path
        )
        if quota is not None:
            count = max(1, min(count, int(quota)))
    return count


def shared_jobs(environ: Mapping[str, str] | None = None) -> int:
    """The jobs that share this process's capacity, itself included."""
    source = os.environ if environ is None else environ
    raw = source.get(SHARED_JOBS_ENV, "").strip()
    if not raw:
        return 1
    if not raw.isdigit() or int(raw) <= 0:
        raise ValueError(f"{SHARED_JOBS_ENV} must be a positive integer, got {raw!r}")
    return int(raw)


def job_cpu_count(environ: Mapping[str, str] | None = None) -> int:
    """This job's part of the CPUs, for the workers of one compiler."""
    return max(1, cpu_count() // shared_jobs(environ))


# The macOS name of the core class a batch leaves to other host work. Apple
# names each performance level (``hw.perflevelN.name``): "Performance" and
# "Efficiency" through M4; "Super" and "Performance" on M5 Max, which has no
# efficiency cores.
_DARWIN_EFFICIENCY_LEVEL = "Efficiency"


def _darwin_execution_cores() -> int | None:
    """The physical cores of every macOS performance level but efficiency.

    None when the levels cannot be read; the caller keeps its count then.
    """
    levels = _darwin_sysctl_integer("hw.nperflevels")
    if levels is None:
        performance = _darwin_sysctl_integer("hw.perflevel0.physicalcpu")
        return performance if performance is not None and performance > 0 else None
    cores = 0
    for level in range(levels):
        name = _darwin_sysctl_string(f"hw.perflevel{level}.name")
        physical = _darwin_sysctl_integer(f"hw.perflevel{level}.physicalcpu")
        if name is None or physical is None:
            return None
        if name != _DARWIN_EFFICIENCY_LEVEL:
            cores += physical
    return cores or None


def execution_cpu_count() -> int:
    """One batch's CPU budget: every macOS core but the efficiency cores.

    Efficiency cores remain available to other host work. On 2026-11-13 the
    budget read only ``hw.perflevel0`` and gave an M5 Max (6 Super and 12
    Performance cores) 6 CPUs, so every batch ran its pytest gates at -n 3.
    Intel Macs and other platforms use the affinity/cgroup-bounded count. A
    fractional Linux quota retains cpu_count's one-execution floor.
    """
    count = cpu_count()
    if sys.platform == "darwin":
        cores = _darwin_execution_cores()
        if cores is not None:
            count = min(count, cores)
    return count


def cgroup_cpu_quota(
    *,
    cgroup_root: Path = _CGROUP_ROOT,
    membership_path: Path = _CGROUP_MEMBERSHIP,
) -> float | None:
    """The tightest CPU quota on this process's cgroup or its ancestors, in
    CPUs, or None when none is set (cgroup v2 ``cpu.max``, v1 CFS files)."""
    try:
        memberships = membership_path.read_text(encoding="utf-8").splitlines()
    except OSError:
        return None
    limits: list[float] = []
    for line in memberships:
        _hierarchy, separator, rest = line.partition(":")
        controllers, separator2, relative = rest.partition(":")
        if not separator or not separator2:
            continue
        if not controllers:
            base, reader = cgroup_root, _unified_quota
        elif "cpu" in controllers.split(","):
            base = cgroup_root / controllers
            if not base.is_dir():
                base = cgroup_root / "cpu"
            reader = _legacy_quota
        else:
            continue
        directory = base / relative.lstrip("/")
        # A quota on any ancestor bounds every cgroup beneath it.
        for candidate in (directory, *directory.parents):
            if candidate != base and base not in candidate.parents:
                break
            limit = reader(candidate)
            if limit is not None:
                limits.append(limit)
    return min(limits) if limits else None


def _unified_quota(directory: Path) -> float | None:
    try:
        quota, _, period = (
            (directory / "cpu.max").read_text(encoding="utf-8").partition(" ")
        )
    except OSError:
        return None
    return _ratio(quota.strip(), period.strip())


def _legacy_quota(directory: Path) -> float | None:
    try:
        quota = (directory / "cpu.cfs_quota_us").read_text(encoding="utf-8").strip()
        period = (directory / "cpu.cfs_period_us").read_text(encoding="utf-8").strip()
    except OSError:
        return None
    return _ratio(quota, period)


def _ratio(quota: str, period: str) -> float | None:
    # "max" (v2) or -1 (v1) is no quota.
    if not quota.isdigit() or not period.isdigit() or int(period) == 0:
        return None
    return int(quota) / int(period)


# --------------------------------------------------------------------------
# Memory
# --------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class MemoryCapacity:
    """One host observation and its separately delegated allocation ceiling."""

    total_bytes: int | None
    available_bytes: int | None
    tree_limit_bytes: int | None = None
    # Both readings are the grant that the kernel holds this tree to.
    kernel_held: bool = False
    # The jobs that share the allocation (``SHARED_JOBS_ENV``).
    jobs: int = 1

    @property
    def job_bytes(self) -> tuple[int | None, int | None]:
        """This job's part of ``bounded_bytes``, for the workers of one compiler."""
        total, available = self.bounded_bytes
        return (
            None if total is None else total // self.jobs,
            None if available is None else available // self.jobs,
        )

    @property
    def bounded_bytes(self) -> tuple[int | None, int | None]:
        """Capacity within the allocation, for worker scheduling."""
        limit = self.tree_limit_bytes
        if limit is None:
            return self.total_bytes, self.available_bytes
        return (
            limit if self.total_bytes is None else min(self.total_bytes, limit),
            limit if self.available_bytes is None else min(self.available_bytes, limit),
        )


def memory_capacity(environ: Mapping[str, str] | None = None) -> MemoryCapacity:
    """Raw total/live host memory and the parent's allocation, one snapshot.

    Linux bounds both by the active cgroup; macOS reads the Mach VM counters
    vm_stat prints; Windows asks GlobalMemoryStatusEx. Keep the exported tree
    limit separate: a nested guard must not reserve host memory again from it.
    """
    sample = _probe_memory_bytes()
    total, available = sample
    held = isinstance(sample, KernelGrant)
    source = os.environ if environ is None else environ
    jobs = shared_jobs(source)
    raw = source.get(MEMORY_SLICE_ENV, "").strip()
    if not raw:
        return MemoryCapacity(total, available, kernel_held=held, jobs=jobs)
    if not raw.isdigit() or int(raw) <= 0:
        raise ValueError(f"{MEMORY_SLICE_ENV} must be a positive integer, got {raw!r}")
    return MemoryCapacity(total, available, int(raw), held, jobs)


class KernelGrant(NamedTuple):
    """The memory sample inside a lease's cgroup.

    The kernel holds the tree to its grant and every other job to its own, so
    the host's live memory decides nothing here.
    """

    total_bytes: int
    available_bytes: int


def _probe_memory_bytes() -> tuple[int | None, int | None]:
    if os.name == "nt":
        return _windows_memory_bytes()
    if sys.platform.startswith("linux"):
        grant = lease_cgroup.held_grant(lease_cgroup.own_cgroup())
        if grant is not None:
            return KernelGrant(grant, grant)
        total, available = linux_memory_bytes()
        if total is not None or available is not None:
            return total, available
    if sys.platform == "darwin":
        parsed = darwin_vm_pages()
        available = None if parsed is None else darwin_available_bytes(*parsed)
        return _darwin_sysctl_integer("hw.memsize"), available
    try:
        page_size = os.sysconf("SC_PAGE_SIZE")
        total_pages = os.sysconf("SC_PHYS_PAGES")
        available_pages = os.sysconf("SC_AVPHYS_PAGES")
    except (ValueError, OSError, AttributeError):
        return None, None
    if page_size <= 0:
        return None, None
    total = int(page_size) * int(total_pages) if total_pages > 0 else None
    available = int(page_size) * int(available_pages) if available_pages > 0 else None
    return total, available


def headroom_bytes(capacity: MemoryCapacity) -> int:
    """Memory a unit of work must leave free in this process's context.

    The machine's reserve, unless a parent exported a memory slice: every
    slice (a guard's tree cap, an executor's per-command share) is cut from
    memory beyond that reserve, so it already holds it. So is a grant that
    the kernel holds.
    """
    if capacity.tree_limit_bytes is not None or capacity.kernel_held:
        return 0
    return reserve_bytes(capacity.total_bytes)


def reserve_bytes(total_bytes: int | None) -> int:
    """Memory no unit of work may claim on a machine with ``total_bytes``."""
    if total_bytes is None:
        return RESERVE_MIN_BYTES
    return int(
        min(RESERVE_MAX_BYTES, max(RESERVE_MIN_BYTES, total_bytes * RESERVE_FRACTION))
    )


def worker_count(
    *,
    bytes_per_worker: int,
    headroom_bytes: int,
    cpus: int | None = None,
) -> int:
    """Workers of ``bytes_per_worker`` that fit beside ``headroom_bytes``,
    bounded by this process's CPUs and live memory."""
    if bytes_per_worker <= 0 or headroom_bytes < 0:
        raise ValueError("worker memory policy must be positive")
    total_memory_bytes, available_memory_bytes = memory_capacity().bounded_bytes
    return worker_count_from_samples(
        bytes_per_worker=bytes_per_worker,
        headroom_bytes=headroom_bytes,
        total_memory_bytes=total_memory_bytes,
        available_memory_bytes=available_memory_bytes,
        cpus=cpus,
    )


def worker_count_from_samples(
    *,
    bytes_per_worker: int,
    headroom_bytes: int,
    total_memory_bytes: int | None,
    available_memory_bytes: int | None,
    cpus: int | None = None,
) -> int:
    """Compute a worker ceiling from one coherent resource snapshot."""

    if bytes_per_worker <= 0 or headroom_bytes < 0:
        raise ValueError("worker memory policy must be positive")
    cpus = max(1, cpus if cpus is not None else cpu_count())
    memory_samples = [
        sample
        for sample in (total_memory_bytes, available_memory_bytes)
        if sample is not None
    ]
    if not memory_samples:
        return cpus
    usable = max(0, min(memory_samples) - headroom_bytes)
    memory_workers = max(1, usable // bytes_per_worker)
    return max(1, min(cpus, memory_workers))


def _windows_memory_bytes() -> tuple[int | None, int | None]:
    if os.name != "nt":
        return None, None
    import ctypes

    class _MemoryStatusEx(ctypes.Structure):
        _fields_ = [
            ("dwLength", ctypes.c_ulong),
            ("dwMemoryLoad", ctypes.c_ulong),
            ("ullTotalPhys", ctypes.c_ulonglong),
            ("ullAvailPhys", ctypes.c_ulonglong),
            ("ullTotalPageFile", ctypes.c_ulonglong),
            ("ullAvailPageFile", ctypes.c_ulonglong),
            ("ullTotalVirtual", ctypes.c_ulonglong),
            ("ullAvailVirtual", ctypes.c_ulonglong),
            ("ullAvailExtendedVirtual", ctypes.c_ulonglong),
        ]

    status = _MemoryStatusEx()
    status.dwLength = ctypes.sizeof(_MemoryStatusEx)
    try:
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.GlobalMemoryStatusEx.restype = ctypes.c_int
        kernel32.GlobalMemoryStatusEx.argtypes = [ctypes.POINTER(_MemoryStatusEx)]
        if kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
            return int(status.ullTotalPhys), int(status.ullAvailPhys)
    except (OSError, AttributeError, ValueError):
        pass
    return None, None


def _read_memory_integer(path: Path, *, allow_zero: bool = False) -> int | None:
    try:
        raw = path.read_text(encoding="utf-8").strip()
    except OSError:
        return None
    if not raw.isdigit():
        return None
    value = int(raw)
    return value if value > 0 or (allow_zero and value == 0) else None


def _darwin_sysctl_bytes(name: str, *, limit: int) -> bytes | None:
    """Read a sysctl's raw value, at most ``limit`` bytes, without spawning
    the ``sysctl`` executable."""

    if sys.platform != "darwin":
        return None
    import ctypes

    try:
        libc = ctypes.CDLL(None, use_errno=True)
        sysctlbyname = libc.sysctlbyname
        sysctlbyname.restype = ctypes.c_int
        sysctlbyname.argtypes = [
            ctypes.c_char_p,
            ctypes.c_void_p,
            ctypes.POINTER(ctypes.c_size_t),
            ctypes.c_void_p,
            ctypes.c_size_t,
        ]
        encoded = name.encode("ascii")
        size = ctypes.c_size_t()
        if sysctlbyname(encoded, None, ctypes.byref(size), None, 0) != 0:
            return None
        if size.value <= 0 or size.value > limit:
            return None
        storage = ctypes.create_string_buffer(size.value)
        if sysctlbyname(encoded, storage, ctypes.byref(size), None, 0) != 0:
            return None
    except (AttributeError, OSError, ValueError):
        return None
    return storage.raw[: size.value]


def _darwin_sysctl_integer(name: str) -> int | None:
    """Read an integer sysctl."""
    import ctypes

    raw = _darwin_sysctl_bytes(name, limit=ctypes.sizeof(ctypes.c_uint64))
    return None if raw is None else int.from_bytes(raw, byteorder=sys.byteorder)


def _darwin_sysctl_string(name: str) -> str | None:
    """Read a NUL-terminated string sysctl."""
    raw = _darwin_sysctl_bytes(name, limit=256)
    if raw is None:
        return None
    return raw.split(b"\0", 1)[0].decode("ascii", errors="replace") or None


def _read_cgroup_inactive_file_bytes(path: Path) -> int:
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError:
        return 0
    for line in lines:
        name, separator, raw = line.partition(" ")
        if separator and name in {"inactive_file", "total_inactive_file"}:
            return int(raw) if raw.isdigit() else 0
    return 0


def _linux_cgroup_memory_directories(
    *,
    cgroup_root: Path,
    membership_path: Path,
) -> tuple[Path, Path]:
    unified_relative: Path | None = None
    legacy_relative: Path | None = None
    try:
        memberships = membership_path.read_text(encoding="utf-8").splitlines()
    except OSError:
        memberships = []
    for line in memberships:
        _hierarchy, separator, suffix = line.partition(":")
        controllers, separator2, relative = suffix.partition(":")
        if not separator or not separator2:
            continue
        candidate = Path(relative.lstrip("/"))
        if not controllers:
            unified_relative = candidate
        elif "memory" in controllers.split(","):
            legacy_relative = candidate
    unified = cgroup_root / (unified_relative or Path())
    if not (unified / "memory.max").exists():
        unified = cgroup_root
    legacy_base = cgroup_root / "memory"
    legacy = legacy_base / (legacy_relative or Path())
    if not (legacy / "memory.limit_in_bytes").exists():
        legacy = legacy_base
    return unified, legacy


def linux_memory_bytes(
    *,
    meminfo_path: Path = Path("/proc/meminfo"),
    cgroup_root: Path = Path("/sys/fs/cgroup"),
    cgroup_membership_path: Path = Path("/proc/self/cgroup"),
) -> tuple[int | None, int | None]:
    """Sample Linux host memory constrained by the active cgroup, if any."""

    fields: dict[str, int] = {}
    try:
        meminfo = meminfo_path.read_text(encoding="utf-8")
    except OSError:
        meminfo = ""
    for line in meminfo.splitlines():
        name, separator, value = line.partition(":")
        if not separator or name not in {"MemTotal", "MemAvailable"}:
            continue
        parts = value.split()
        if parts and parts[0].isdigit():
            fields[name] = int(parts[0]) * 1024

    total = fields.get("MemTotal")
    available = fields.get("MemAvailable")
    unified, legacy = _linux_cgroup_memory_directories(
        cgroup_root=cgroup_root,
        membership_path=cgroup_membership_path,
    )
    cgroup_limit = _read_memory_integer(unified / "memory.max")
    cgroup_usage = _read_memory_integer(unified / "memory.current", allow_zero=True)
    cgroup_inactive_file = _read_cgroup_inactive_file_bytes(unified / "memory.stat")
    if cgroup_limit is None:
        cgroup_limit = _read_memory_integer(legacy / "memory.limit_in_bytes")
        cgroup_usage = _read_memory_integer(
            legacy / "memory.usage_in_bytes", allow_zero=True
        )
        cgroup_inactive_file = _read_cgroup_inactive_file_bytes(legacy / "memory.stat")
    if cgroup_limit is not None:
        total = cgroup_limit if total is None else min(total, cgroup_limit)
        if cgroup_usage is not None:
            reclaimable = min(cgroup_usage, cgroup_inactive_file)
            cgroup_available = max(0, cgroup_limit - cgroup_usage + reclaimable)
            available = (
                cgroup_available
                if available is None
                else min(available, cgroup_available)
            )
    return total, available


# The vm_stat rows counted as available memory.
DARWIN_AVAILABLE_PAGE_ROWS = (
    "Pages free",
    "Pages inactive",
    "Pages speculative",
    "Pages purgeable",
)
# <mach/host_info.h> HOST_VM_INFO64 and its count of natural_t words.
_DARWIN_HOST_VM_INFO64 = 4
_DARWIN_VM_LAYOUT = host_process_policy()["darwin_abi"]["vm"]
_DARWIN_VM_STATISTICS64_SIZE = _DARWIN_VM_LAYOUT["size"]


@dataclass(frozen=True, slots=True)
class _DarwinHostVm:
    """One process-wide binding of the Mach host VM statistics call."""

    ctypes: Any
    host: int
    host_statistics64: Callable[..., int]
    page_size: int


def _load_darwin_host_vm() -> _DarwinHostVm:
    import ctypes

    libsystem = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    mach_host_self = libsystem.mach_host_self
    mach_host_self.argtypes = []
    mach_host_self.restype = ctypes.c_uint32
    host_page_size = libsystem.host_page_size
    host_page_size.argtypes = [ctypes.c_uint32, ctypes.POINTER(ctypes.c_size_t)]
    host_page_size.restype = ctypes.c_int
    host_statistics64 = libsystem.host_statistics64
    host_statistics64.argtypes = [
        ctypes.c_uint32,
        ctypes.c_int,
        ctypes.c_void_p,
        ctypes.POINTER(ctypes.c_uint32),
    ]
    host_statistics64.restype = ctypes.c_int
    # One send right for the life of the process: every mach_host_self call
    # adds a reference to the same port.
    host = int(mach_host_self())
    page_size = ctypes.c_size_t(0)
    if host_page_size(host, ctypes.byref(page_size)) != 0 or page_size.value <= 0:
        raise OSError("host_page_size failed")
    return _DarwinHostVm(
        ctypes=ctypes,
        host=host,
        host_statistics64=host_statistics64,
        page_size=int(page_size.value),
    )


_DARWIN_HOST_VM_UNSET = object()
_darwin_host_vm_cache: _DarwinHostVm | None | object = _DARWIN_HOST_VM_UNSET
_darwin_host_vm_lock = threading.Lock()


def _darwin_host_vm() -> _DarwinHostVm | None:
    """Return the one cached Mach binding, including cached unavailability."""

    global _darwin_host_vm_cache
    cached = _darwin_host_vm_cache
    if cached is _DARWIN_HOST_VM_UNSET:
        with _darwin_host_vm_lock:
            cached = _darwin_host_vm_cache
            if cached is _DARWIN_HOST_VM_UNSET:
                try:
                    cached = _load_darwin_host_vm()
                except (AttributeError, OSError, TypeError, ValueError):
                    cached = None
                _darwin_host_vm_cache = cached
    return None if cached is None else cast(_DarwinHostVm, cached)


def darwin_vm_pages() -> tuple[int, dict[str, int]] | None:
    """Return the kernel page size and vm_stat's page counts by row name.

    One ``host_statistics64(HOST_VM_INFO64)`` call reads the counters vm_stat
    prints, derived the way vm_stat derives them (its "Pages free" excludes
    the speculative pages the kernel counts as free), without a subprocess.
    The kernel rate-limits this call for non-platform binaries: in each
    one-second window a process gets 2-10 fresh reads, then the cached
    counters, so a caller sees memory at most about a second old.
    """

    binding = _darwin_host_vm()
    if binding is None:
        return None
    ctypes = binding.ctypes
    stats = ctypes.create_string_buffer(_DARWIN_VM_STATISTICS64_SIZE)
    count = ctypes.c_uint32(_DARWIN_VM_STATISTICS64_SIZE // 4)
    if (
        binding.host_statistics64(
            binding.host,
            _DARWIN_HOST_VM_INFO64,
            ctypes.byref(stats),
            ctypes.byref(count),
        )
        != 0
    ):
        return None
    raw = stats.raw
    pages = {
        field["label"]: int.from_bytes(
            raw[field["offset"] : field["offset"] + field["bytes"]], sys.byteorder
        )
        for field in _DARWIN_VM_LAYOUT["fields"].values()
    }
    pages["Pages free"] = max(0, pages["Pages free"] - pages["Pages speculative"])
    return binding.page_size, pages


def darwin_available_bytes(page_size: int, pages: Mapping[str, int]) -> int | None:
    """The bytes counted as available from vm_stat's page rows."""

    available_pages = sum(pages.get(name, 0) for name in DARWIN_AVAILABLE_PAGE_ROWS)
    if page_size <= 0 or available_pages <= 0:
        return None
    return available_pages * page_size


# --------------------------------------------------------------------------
# Host work admission
# --------------------------------------------------------------------------

# Each tool above sizes its own workers from the memory free when it starts,
# so two suites started together each claim the whole machine and both slow
# down past their budgets (HF-623). Heavy work therefore takes a slot first; a
# second heavy job of the same class waits instead of sharing the machine.
# Integration (landing batches) and development checks (consumer gates, lane
# try runs, postsubmit) hold separate slots, so at most one of each runs: a
# lane's checks never stop the landing queue, and a batch never stops a lane's
# checks (2026-11-13: a 96-file consumer gate held every landing for 19
# minutes behind the one shared slot; 2026-11-14: lane try runs waited 17 and
# 39 minutes for batches and for each other).
#
# Development work shares its class by capacity, not by count. A job that
# declares its demand (``Demand``: pytest workers and the memory of each)
# takes a lease of that many of the host's CPUs and that much memory, and
# runs beside other leases while their sum fits; pytest's -n then follows
# the lease. A job that declares none needs the whole class, as
# before. On 2026-11-15 a 13-file consumer gate held the one development slot
# for 69 minutes, and 110- and 191-file gates waited 30-36 minutes behind it
# and behind a 942-file gate.
HOST_WORK_DIRNAME = "host-work"


class HostWorkClass(StrEnum):
    """The slot a heavy job takes."""

    # A landing batch: it tests main plus queued lanes, then publishes.
    INTEGRATION = "integration"
    # A landing's try run: development work that queues ahead of the rest, so
    # postsubmit and consumer gates yield to a waiting landing between batches.
    TRY_RUN = "try-run"
    POSTSUBMIT = "postsubmit"
    DEVELOPMENT = "development"
    MEASUREMENT = "measurement"

    def conflicts_with(self, other: HostWorkClass | None) -> bool:
        """On a ``GUARD`` host a product can consume its entire launch limit
        after a sibling starts. A ``CGROUP`` host sums grants instead."""
        products = (HostWorkClass.DEVELOPMENT, HostWorkClass.MEASUREMENT)
        return (
            other is None
            or (self is HostWorkClass.TRY_RUN and other in products)
            or (self in products and other is HostWorkClass.TRY_RUN)
        )

    @property
    def queue_rank(self) -> int:
        """Head start in minutes for numbered slots and resource leases.

        On a ``GUARD`` host the start is finite: older work ages past it. On a
        ``CGROUP`` host a try also passes older waiting work (``try_passes``),
        so only its service's own limit ends the wait of that work.
        """
        return {
            HostWorkClass.INTEGRATION: 0,
            HostWorkClass.TRY_RUN: 0,
            HostWorkClass.POSTSUBMIT: 1,
            HostWorkClass.DEVELOPMENT: 2,
            HostWorkClass.MEASUREMENT: 3,
        }[self]


class MemoryEnforcement(StrEnum):
    """Who holds a job on this host to its grant."""

    # The kernel: each lease owns a cgroup. Admission sums the grants.
    CGROUP = "cgroup"
    # The memory guard's poll. A grant is all free memory at admission, so a
    # try and development work never share the host.
    GUARD = "guard"


_HEAVY_LOCK = "heavy.lock"
_DEVELOPMENT_LOCK = "development.lock"
# Held by a landing from the moment it queues for the slot until it releases
# it, so landings take the integration slot in arrival order.
LANDING_LOCK = "landing.lock"
_POLL_SECONDS = 5.0
_REPORT_SECONDS = 60.0
# The slot directory the current process tree already holds. The holder
# exports it for its body; its descendants inherit it.
HOST_WORK_HELD_ENV = "MOLT_HOST_WORK_SLOT_HELD"


def host_work_dir(repo_root: Path, env: Mapping[str, str] | None = None) -> Path:
    """This host's work-slot directory: disk control state every checkout of
    the install shares (``molt.dx.control_state_dir``), as a process with
    ``env`` (default: this one's) resolves it."""
    from molt.dx import control_state_dir

    return control_state_dir(repo_root, HOST_WORK_DIRNAME, env)


# The slots this process holds. A nested request in the same process is admitted
# at once; children learn of the hold through ``held_slot_environment``.
_HELD_SLOTS: set[str] = set()


@dataclass(frozen=True, slots=True)
class Demand:
    """What one job asks of the host: ``minimum_cpus`` to ``cpus`` workers
    (``None``: exactly ``cpus``), each with its declared peak memory
    (``--molt-worker-memory-gb``). Memory scales with the granted CPUs.

    ``declared_floor_bytes`` is the least memory that the job's own declaration
    lets it start with. The other sizes can come from a measured peak. 0: the
    demand names no such size, so it starts with nothing less than it asks."""

    cpus: int
    bytes_per_cpu: int
    minimum_cpus: int | None = None
    memory_floor_bytes: int = 0
    declared_floor_bytes: int = 0

    def __post_init__(self) -> None:
        if self.cpus < 1 or self.bytes_per_cpu < 1:
            raise ValueError("a host demand needs a CPU and a byte")
        if self.memory_floor_bytes < 0 or self.declared_floor_bytes < 0:
            raise ValueError("a host demand needs a nonnegative memory floor")
        if self.minimum_cpus is not None and not 1 <= self.minimum_cpus <= self.cpus:
            raise ValueError("a host demand's minimum must fit its CPUs")

    @property
    def memory_bytes(self) -> int:
        return self.memory_for(self.cpus)

    def memory_for(self, cpus: int) -> int:
        return max(cpus * self.bytes_per_cpu, self.memory_floor_bytes)

    def record(self) -> dict[str, int]:
        """The full demand, as a queue on disk and a farm placement state it.

        It drops ``minimum_cpus``: the room kept for a waiting try is the size
        it asked for, never the size it could shrink to.
        """
        return {
            "cpus": self.cpus,
            "bytes_per_cpu": self.bytes_per_cpu,
            "memory_floor_bytes": self.memory_floor_bytes,
            "declared_floor_bytes": self.declared_floor_bytes,
        }

    @classmethod
    def from_record(cls, record: Mapping[str, int]) -> Demand:
        return cls(
            record["cpus"],
            record["bytes_per_cpu"],
            memory_floor_bytes=record["memory_floor_bytes"],
            # A live claim of an older controller has no such size.
            declared_floor_bytes=record.get("declared_floor_bytes", 0),
        )


@dataclass(frozen=True, slots=True)
class Lease:
    """One admitted job's share of the host, fixed for its life.

    ``cpus`` and ``memory_bytes`` are the declared share: worker sizing counts
    them. ``limit_bytes`` is the job's kill limit, its grant. A job over its
    share runs on and is recorded (``share_overrun``); it stops only above its
    limit.

    On a ``CGROUP`` host the kernel holds the lease's ``cgroup`` to that limit
    and admission counts the limit whole, so grants never sum past the budget.
    ``used_bytes`` is what the job held when the lease was read. On a
    ``GUARD`` host the limit is all memory free at admission, admission counts
    shares, and jobs admitted later can commit the same memory (host_capacity.md,
    "Kernel-held grants").
    """

    cpus: int
    memory_bytes: int
    limit_bytes: int | None
    holder: str = ""
    work: HostWorkClass | None = HostWorkClass.DEVELOPMENT
    cgroup: str | None = None
    used_bytes: int = 0
    # The arrival of the queue place that the job holds, if it holds one.
    arrival_ns: int | None = None

    @classmethod
    def from_grant(cls, record: Mapping[str, object], used_bytes: int = 0) -> Lease:
        cpus, memory, label = record["workers"], record["memory_bytes"], record["label"]
        if (
            type(cpus) is not int
            or cpus < 1
            or type(memory) is not int
            or memory < 1
            or not isinstance(label, str)
        ):
            raise ValueError("invalid host work grant")
        # A grant may outlive the controller that published it. An unknown
        # holder cannot prove it is safe to share with a try run or build.
        work = HostWorkClass(record["work"]) if "work" in record else None
        arrival = record.get("arrival_ns")
        if arrival is not None and type(arrival) is not int:
            raise ValueError("invalid host work grant")
        cgroup, limit = record.get("cgroup"), record.get("limit_bytes")
        if cgroup is None:
            return cls(cpus, memory, None, label, work, arrival_ns=arrival)
        if not isinstance(cgroup, str) or type(limit) is not int or limit < 1:
            raise ValueError("invalid host work grant")
        return cls(cpus, memory, limit, label, work, cgroup, used_bytes, arrival)


@dataclass(frozen=True, slots=True)
class Refusal:
    """Why a demand waits: what is free, and the leases that hold the rest."""

    demand: Demand
    free_cpus: int
    free_memory_bytes: int | None
    held: tuple[Lease, ...]


class NeverFits(ValueError):
    """The least size of a demand is more than its class holds: no wait helps."""

    def __init__(self, floor_cpus: int, floor_bytes: int, budget: HostBudget) -> None:
        self.floor_bytes = floor_bytes
        self.class_bytes = budget.memory_bytes
        super().__init__(
            f"the host cannot ever admit this job: it needs at least {floor_cpus} "
            f"CPUs and {floor_bytes} bytes; its class holds {budget.cpus} CPUs and "
            f"{budget.memory_bytes} bytes"
        )


@dataclass(frozen=True, slots=True)
class HostWorkAdmission:
    """What admission cost (the seconds spent waiting) and, for a job that
    declared its demand, its lease."""

    waited_seconds: float
    lease: Lease | None = None
    cgroup: lease_cgroup.LeaseCgroup | None = None


@dataclass(frozen=True, slots=True)
class HostBudget:
    """What one class of host work may hold at once: this process's CPUs and
    physical memory less the reserve (``headroom_bytes``). ``available_bytes``
    is the one live sample admission reads; nothing re-reads it later."""

    cpus: int
    memory_bytes: int | None
    available_bytes: int | None = None
    enforcement: MemoryEnforcement = MemoryEnforcement.GUARD

    def uncommitted(self, held: Sequence[Lease]) -> int | None:
        """The budget less what the ``held`` leases commit."""
        budget = self.memory_bytes
        if budget is None:
            return None
        return budget - sum(self._committed(lease, budget) for lease in held)

    def free_memory(self, held: Sequence[Lease]) -> int | None:
        """What the ``held`` leases leave for one more, also in the live sample."""
        free = self.uncommitted(held)
        if self.available_bytes is None:
            return free
        # The live sample cannot see the part of a grant that is not used yet.
        available = self.available_bytes - sum(
            max(0, lease.limit_bytes - lease.used_bytes)
            for lease in held
            if lease.cgroup is not None and lease.limit_bytes is not None
        )
        return available if free is None else min(free, available)

    def _committed(self, lease: Lease, budget: int) -> int:
        if lease.cgroup is not None and lease.limit_bytes is not None:
            return lease.limit_bytes
        # Nothing holds this job: an older controller, or a run by hand.
        if self.enforcement is MemoryEnforcement.CGROUP:
            return budget
        return lease.memory_bytes

    def grant(self, cpus: int, share: int, free: int | None) -> int | None:
        """The kill limit of a job with ``cpus`` that declares ``share`` bytes.

        On a ``CGROUP`` host: the larger of its share and its part of the
        CPUs. The parts never sum past the host, and a job that takes every
        CPU keeps all of it (owner, 2026-12-30).
        """
        if self.enforcement is MemoryEnforcement.GUARD or self.memory_bytes is None:
            return free
        part = max(share, self.memory_bytes * cpus // self.cpus)
        return part if free is None else min(part, free)

    def most_cpus(self, demand: Demand) -> int:
        """The CPUs of ``demand`` on this host with nothing else on it."""
        most = min(demand.cpus, self.cpus)
        if self.memory_bytes is None:
            return most
        return max(1, min(most, self.memory_bytes // demand.bytes_per_cpu))

    def never_fits(self, demand: Demand) -> NeverFits | None:
        """Why this class can never hold ``demand``, or None. Live memory does
        not count: it changes, and a job can wait for it."""
        top = self.most_cpus(demand)
        floor = top if demand.minimum_cpus is None else demand.minimum_cpus
        needed = demand.memory_for(floor)
        if floor > top or (
            self.memory_bytes is not None and needed > self.memory_bytes
        ):
            return NeverFits(floor, needed, self)
        return None

    @classmethod
    def observe(cls) -> HostBudget:
        capacity = memory_capacity()
        total, available = capacity.bounded_bytes
        reserve = headroom_bytes(capacity)
        return cls(
            cpu_count(),
            None if total is None else max(0, total - reserve),
            None if available is None else max(0, available - reserve),
        )


def admit(
    budget: HostBudget,
    demand: Demand,
    held: Sequence[Lease],
    *,
    holder: str = "",
    work: HostWorkClass = HostWorkClass.DEVELOPMENT,
    reserved: Sequence[Demand] = (),
) -> Lease | Refusal:
    """A lease for ``demand`` beside the ``held`` leases, or why it waits.

    ``reserved`` is what waiting tries asked for: it must still fit. On a
    ``CGROUP`` host a try beside other work gets all that it asked for, or it
    waits. Its lease holds for a whole batch, so a try that took what other
    work left ran the batch at that size. Alone, or beside another try, it
    starts smaller, as any job does.

    The class caps a demand: a job asking for more CPUs or memory than the
    class holds gets the class. A demand whose minimum the class can never
    hold raises at once rather than wait without end.

    A demand for the whole class waits for every peer. Then it starts with
    what the live sample leaves, but never below its declared floor: an idle
    host never shows its whole budget free, so no longer wait gives it more.
    """
    if (refusal := budget.never_fits(demand)) is not None:
        raise refusal
    unit = demand.bytes_per_cpu
    top = budget.most_cpus(demand)
    floor = top if demand.minimum_cpus is None else demand.minimum_cpus
    free_cpus = budget.cpus - sum(lease.cpus for lease in held)
    free_memory = budget.free_memory(held)
    for waiting in reserved:
        most = budget.most_cpus(waiting)
        free_cpus -= most
        if free_memory is not None:
            share = waiting.memory_for(most)
            free_memory -= budget.grant(most, share, None) or share
    squeezed = False
    if (
        budget.enforcement is MemoryEnforcement.CGROUP
        and work is HostWorkClass.TRY_RUN
        and any(peer.work is not HostWorkClass.TRY_RUN for peer in held)
    ):
        floor = top
        whole = budget.grant(top, demand.memory_for(top), None)
        left = budget.uncommitted(held)
        # Memory that no lease owns is the live sample's: it can lower this
        # grant a little, as it does for a job alone.
        squeezed = whole is not None and left is not None and left < whole
    least = demand.memory_floor_bytes
    if (
        free_memory is not None
        and budget.memory_bytes is not None
        and not held
        and not reserved
        and demand.declared_floor_bytes
        and demand.memory_for(floor) >= budget.memory_bytes
    ):
        least = demand.declared_floor_bytes
        unit = min(unit, least)
    cpus = min(top, free_cpus)
    if free_memory is not None:
        cpus = min(cpus, free_memory // unit)
    if squeezed or cpus < floor or (free_memory is not None and free_memory < least):
        return Refusal(demand, free_cpus, free_memory, tuple(held))
    if budget.enforcement is MemoryEnforcement.GUARD and any(
        work.conflicts_with(peer.work) for peer in held
    ):
        return Refusal(demand, free_cpus, free_memory, tuple(held))
    share = demand.memory_for(cpus)
    if free_memory is not None:
        share = min(share, free_memory)
    return Lease(cpus, share, budget.grant(cpus, share, free_memory), holder, work)


def _try_exclusive(handle: BinaryIO) -> bool:
    """One non-blocking exclusive lock attempt on an open file."""
    if os.name == "nt":
        import msvcrt

        handle.seek(0)
        try:
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        except OSError:
            return False
        return True
    import fcntl

    try:
        fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return False
    return True


def _unlock(handle: BinaryIO) -> None:
    if os.name == "nt":
        import msvcrt

        handle.seek(0)
        msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        return
    import fcntl

    fcntl.flock(handle.fileno(), fcntl.LOCK_UN)


def _holder(lock: Path) -> str:
    """The lock holder's record, if the lock is held.

    The operating system releases a killed holder's lock but not its record,
    so the lock decides: a lock this probe can take has no holder, and its
    record is stale (2026-12-07: a dead consumer gate's record was named as
    the holder for hours).
    """
    record = lock.with_suffix(".holder")
    try:
        probe = open(lock, "a+b")  # noqa: SIM115 - closed below
    except OSError:
        return "an unrecorded holder"
    try:
        if _try_exclusive(probe):
            try:
                record.unlink(missing_ok=True)
            except OSError:
                pass  # a reader still has it open; the next probe removes it
            return "no holder (earlier waiters or host memory)"
    finally:
        probe.close()
    try:
        return record.read_text(encoding="utf-8").strip()
    except OSError:
        return "an unrecorded holder"


def _holders(lock: Path) -> str:
    """Every live share of ``lock``, else the holder of the whole class."""
    return ", ".join(lease.holder for lease in _live_grants(lock)) or _holder(lock)


def _claim(work: HostWorkClass, demand: Demand) -> bytes:
    """What a waiting job states beside its place: its class and full demand."""
    import json

    return json.dumps({"work": work, **demand.record()}).encode("utf-8")


def _read_claim(path: Path) -> tuple[HostWorkClass, Demand] | None:
    """The claim in a live ticket or place. A ticket with none states nothing:
    its job has no demand, or an older controller wrote it."""
    import json

    try:
        raw = path.read_bytes()
    except FileNotFoundError:
        return None  # its owner went on after the probe
    if not raw:
        return None
    record = json.loads(raw)
    return HostWorkClass(record["work"]), Demand.from_record(record)


def _take_ticket(
    queue: Path,
    rank: int,
    *,
    arrival_ns: int | None = None,
    cost_seconds: int = 0,
    claim: bytes = b"",
) -> tuple[Path, BinaryIO]:
    """Join the slot's queue: a ticket file this process holds locked.

    Each rank costs one minute. Expected work extends the finite window
    for shorter jobs to pass before the ticket ages ahead of all new work.
    The ticket appears under its final
    name only once locked (POSIX rename), so no waiter reads a newborn ticket
    as abandoned.
    """
    queue.mkdir(parents=True, exist_ok=True)
    arrival = time.time_ns() if arrival_ns is None else arrival_ns
    priority = arrival + (rank * 60 + cost_seconds) * 1_000_000_000
    name = f"{priority:020d}-{arrival:020d}-{os.getpid()}-{secrets.token_hex(4)}"
    ticket = queue / f"{name}.ticket"
    if os.name == "nt":
        handle = open(ticket, "a+b")  # noqa: SIM115 - held while queued
        while not _try_exclusive(handle):
            time.sleep(0.01)
        return ticket, handle
    return _publish_locked(ticket, claim)


def _publish_locked(ticket: Path, claim: bytes) -> tuple[Path, BinaryIO]:
    staging = ticket.with_suffix(".joining")
    handle = open(staging, "a+b")  # noqa: SIM115 - held while queued
    if not _try_exclusive(handle):
        raise OSError(f"host-work ticket {staging} is locked by another process")
    try:
        handle.write(claim)
        handle.flush()
        os.replace(staging, ticket)
    except BaseException:
        with suppress(OSError):  # closing repeats the write that failed
            handle.close()
        staging.unlink(missing_ok=True)
        raise
    return ticket, handle


def _drop_ticket(ticket: Path, handle: BinaryIO) -> None:
    handle.close()
    ticket.unlink(missing_ok=True)


@dataclass
class QueuePlace:
    """One job's place in the development queue, from its first grant to its last.

    A job that releases its grant between its parts keeps its first arrival
    time. It also queues for its next part before it releases the grant. So a
    ticket that the first part was ahead of stays behind every later part.
    With a new arrival for each part, a development run aged past a live try
    and held the host for 12 minutes between two of its gates (2026-12-30).

    ``arrival_ns`` is the arrival time of a job that began in another process.
    ``ends_at`` (``time.monotonic``) is its bound. The job checks ``expired``
    and stops its work there, also when the process that asked for it is gone.
    The job's process owns the place. Closing it, or the process's death,
    drops the ticket. A later arrival then takes its turn.
    """

    arrival_ns: int | None = None
    ends_at: float | None = None
    _joined: tuple[Path, HostWorkClass, Demand] | None = field(init=False, default=None)
    _reserved: tuple[Path, BinaryIO] | None = field(init=False, default=None)

    def expired(self) -> bool:
        return self.ends_at is not None and time.monotonic() >= self.ends_at

    def take(
        self, queue: Path, work: HostWorkClass, demand: Demand
    ) -> tuple[Path, BinaryIO]:
        """The reserved ticket, or a new one if none states this demand.

        The new ticket exists before the reserved one goes. If it cannot be
        written, the reserved one goes too: the job then has no ticket and no
        grant, and the queue moves on.
        """
        joined = queue, work, demand
        reserved = self._reserved
        if reserved is not None and self._joined == joined:
            self._reserved = None
            return reserved
        self._joined = joined
        if self.arrival_ns is None:
            self.arrival_ns = time.time_ns()
        try:
            return _take_ticket(
                queue,
                work.queue_rank,
                arrival_ns=self.arrival_ns,
                claim=_claim(work, demand),
            )
        finally:
            self.close()

    def reserve(self, demand: Demand | None) -> None:
        """Queue for the next part while the current grant is still live.

        ``demand`` is the next part's, or None if this job does not know it
        yet. The job calls this inside its slot, after the part's result is
        final and only when a part follows. An ``OSError`` is the handover's
        own, and leaves no ticket. A job that runs inside another job's grant
        has no queue and no ticket.
        """
        if self._reserved is None and self._joined is not None:
            queue, work, last = self._joined
            self._reserved = self.take(queue, work, demand or last)

    def close(self) -> None:
        reserved, self._reserved = self._reserved, None
        if reserved is not None:
            _drop_ticket(*reserved)

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()


def _first_in_line(
    queue: Path, ticket: Path, passes: Callable[[Path], bool] | None = None
) -> bool:
    return preceding_ticket(queue, ticket, passes) is None


def _yields_to_a_try(ticket: Path) -> bool:
    claim = _read_claim(ticket)
    return claim is not None and claim[0] is not HostWorkClass.TRY_RUN


def try_passes(
    enforcement: MemoryEnforcement, work: HostWorkClass
) -> Callable[[Path], bool] | None:
    """The waiters that ``work`` may pass.

    On a ``CGROUP`` host other work leaves room for each waiting try
    (``_waiting_tries``). A try that then waited behind that work would stop
    both, so it passes it.
    """
    if enforcement is MemoryEnforcement.CGROUP and work is HostWorkClass.TRY_RUN:
        return _yields_to_a_try
    return None


def preceding_ticket(
    queue: Path, ticket: Path, passes: Callable[[Path], bool] | None = None
) -> Path | None:
    """Return the first live waiter queued before ``ticket`` that it may not
    pass.

    A waiter is live while it holds its ticket's lock, which the operating
    system drops when the waiter dies, so an abandoned ticket never blocks
    the queue: the first waiter to find one unlocked removes it.
    """
    for earlier in sorted(queue.glob("*.ticket")):
        if earlier.name >= ticket.name:
            return None
        try:
            probe = open(earlier, "a+b")  # noqa: SIM115 - closed below
        except FileNotFoundError:
            continue
        try:
            if not _try_exclusive(probe):
                if passes is not None and passes(earlier):
                    continue
                return earlier
            if os.name != "nt":
                earlier.unlink(missing_ok=True)
        finally:
            probe.close()
        if os.name == "nt":
            try:
                earlier.unlink(missing_ok=True)
            except PermissionError:
                pass  # its owner reopened it; the next pass decides again
    return None


def _grants_dir(lock: Path) -> Path:
    return lock.with_suffix(".grants")


def try_places(state_dir: Path) -> Path:
    """Where the tries on a ``CGROUP`` host state that they live here."""
    return state_dir / "development.places"


def try_place(arrival_ns: int, demand: Demand) -> tuple[str, bytes]:
    """The file that keeps room for one try: its name without a suffix, and
    its content. Its owner writes it as ``.joining``, locks it and renames it
    to ``.place``. The lock ends with the owner."""
    name = f"{arrival_ns:020d}-{os.getpid()}-{secrets.token_hex(4)}"
    return name, _claim(HostWorkClass.TRY_RUN, demand)


@dataclass(slots=True)
class TryPlaceHold:
    """Keep room for a try while its run holds no lease and no ticket."""

    state_dir: Path
    arrival_ns: int
    demand: Demand
    _held: tuple[Path, BinaryIO] | None = field(init=False, default=None)

    def take(self) -> None:
        if self._held is not None:
            return
        places = try_places(self.state_dir)
        places.mkdir(parents=True, exist_ok=True)
        name, claim = try_place(self.arrival_ns, self.demand)
        self._held = _publish_locked(places / f"{name}.place", claim)

    def close(self) -> None:
        held, self._held = self._held, None
        if held is not None:
            _drop_ticket(*held)


def _live_claims(
    directory: Path, pattern: str
) -> Generator[tuple[int, HostWorkClass, Demand]]:
    """Each claim whose owner still holds its lock, with its arrival time."""
    for path in sorted(directory.glob(pattern)):
        try:
            probe = open(path, "a+b")  # noqa: SIM115 - closed below
        except FileNotFoundError:
            continue
        try:
            if _try_exclusive(probe):
                path.unlink(missing_ok=True)
                continue
        finally:
            probe.close()
        if (claim := _read_claim(path)) is not None:
            yield int(path.stem.split("-")[-3]), *claim


def tries_live(state_dir: Path) -> bool:
    """Whether a try lives on this ``CGROUP`` host."""
    return any(_live_claims(try_places(state_dir), "*.place"))


class WaitingTry(NamedTuple):
    arrival_ns: int
    demand: Demand


def _waiting_tries(lock: Path, grants: Sequence[Lease]) -> list[WaitingTry]:
    """The full demand of each try that lives here and holds no lease.

    A ticket states what its next part needs. A place covers the rest of the
    try: before its first part, between its parts and between its runs.
    The caller holds ``lock`` and read ``grants`` under it.
    """
    tickets = [
        WaitingTry(arrival, demand)
        for arrival, work, demand in _live_claims(
            lock.with_suffix(".queue"), "*.ticket"
        )
        if work is HostWorkClass.TRY_RUN
    ]
    present = {waiting.arrival_ns for waiting in tickets}
    present.update(lease.arrival_ns for lease in grants if lease.arrival_ns is not None)
    places = {
        arrival: WaitingTry(arrival, demand)
        for arrival, _, demand in _live_claims(try_places(lock.parent), "*.place")
        if arrival not in present
    }
    return [*tickets, *places.values()]


def _reserved(
    lock: Path,
    enforcement: MemoryEnforcement,
    work: HostWorkClass,
    grants: Sequence[Lease],
) -> list[WaitingTry]:
    """The room that ``work`` must leave: a try leaves none for another."""
    if enforcement is MemoryEnforcement.GUARD or work is HostWorkClass.TRY_RUN:
        return []
    return _waiting_tries(lock, grants)


def _kept_for(tries: Sequence[WaitingTry]) -> str:
    """What a wait line says of the room that ``work`` leaves."""
    if not tries:
        return ""
    since = ", ".join(
        f"{time.strftime('%H:%M:%S', time.localtime(waiting.arrival_ns / 1e9))} "
        f"({waiting.demand.cpus} CPUs)"
        for waiting in sorted(tries, key=lambda waiting: waiting.arrival_ns)
    )
    return f" and {len(tries)} waiting tries, here since {since}"


@contextmanager
def development_window(
    state_dir: Path,
    work: HostWorkClass,
    minimum: Demand,
    enforcement: MemoryEnforcement = MemoryEnforcement.GUARD,
    on_locked: Callable[[], None] = lambda: None,
) -> Generator[str | None]:
    """Check the first worker fits while serializing with live grant publication.

    Never wait under the development lock. The caller publishes its slot
    intent before releasing it. Each batch still obtains its own sized lease.
    ``on_locked`` runs under the lock, before the check.
    """
    state_dir.mkdir(parents=True, exist_ok=True)
    observed = replace(HostBudget.observe(), enforcement=enforcement)
    lock = state_dir / _DEVELOPMENT_LOCK
    with lock.open("a+b") as handle:
        if not _try_exclusive(handle):
            yield f"{lock} held by {_holder(lock)}"
            return
        on_locked()
        held = _live_grants(lock)
        reserved = _reserved(lock, enforcement, work, held)
        verdict = admit(
            observed,
            minimum,
            held,
            work=work,
            reserved=[waiting.demand for waiting in reserved],
        )
        if isinstance(verdict, Refusal):
            peers = ", ".join(peer.holder for peer in held) or "host pressure"
            peers += _kept_for(reserved)
            yield f"{lock.with_suffix('.queue')} blocked by {peers} ({verdict.free_cpus} CPUs, {verdict.free_memory_bytes} bytes free)"
            return
        yield None


def development_grants(state_dir: Path) -> Path:
    return _grants_dir(state_dir / _DEVELOPMENT_LOCK)


def _live_grants(lock: Path) -> list[Lease]:
    """The leases live holders hold.

    A holder keeps its grant file locked for its body; the operating system
    drops the lock when the holder dies, so the first reader to find a grant
    unlocked removes it, as an abandoned ticket is removed.
    """
    import json

    live: list[Lease] = []
    directory = _grants_dir(lock)
    for path in sorted(directory.glob("*.grant")) if directory.is_dir() else ():
        try:
            probe = open(path, "a+b")  # noqa: SIM115 - closed below
        except FileNotFoundError:
            continue
        try:
            if _try_exclusive(probe):
                probe.close()
                path.unlink(missing_ok=True)
                path.with_suffix(".json").unlink(missing_ok=True)
                continue
        finally:
            probe.close()
        # The record sits beside the locked file: Windows locks are mandatory,
        # so a holder's locked byte cannot also carry what readers read.
        try:
            record = json.loads(path.with_suffix(".json").read_text(encoding="utf-8"))
        except FileNotFoundError:
            continue  # its holder released it after the probe
        cgroup = record.get("cgroup")
        used = 0 if cgroup is None else lease_cgroup.used_bytes(Path(cgroup))
        live.append(Lease.from_grant(record, used))
    return live


def _publish_grant(lock: Path, lease: Lease) -> tuple[Path, BinaryIO]:
    """Hold a grant file locked for the body. Its record is published first,
    and the grant appears under its final name only once locked, so a reader
    never counts a grant without its record nor removes a newborn one."""
    import json

    directory = _grants_dir(lock)
    directory.mkdir(parents=True, exist_ok=True)
    name = f"{time.time_ns():020d}-{os.getpid()}-{secrets.token_hex(4)}"
    if lease.work is None:
        raise ValueError("a host work grant needs its work class")
    record: dict[str, object] = {
        "label": lease.holder,
        "work": lease.work,
        "workers": lease.cpus,
        "memory_bytes": lease.memory_bytes,
    }
    if lease.arrival_ns is not None:
        record["arrival_ns"] = lease.arrival_ns
    if lease.cgroup is not None:
        record.update(cgroup=lease.cgroup, limit_bytes=lease.limit_bytes)
    from molt.file_publication import atomic_write_bytes

    beside = directory / f"{name}.json"
    atomic_write_bytes(beside, json.dumps(record).encode("utf-8"))
    path = directory / f"{name}.grant"
    if os.name == "nt":
        handle = open(path, "a+b")  # noqa: SIM115 - held for the body
        while not _try_exclusive(handle):
            time.sleep(0.01)
        return path, handle
    staging = directory / f"{name}.joining"
    handle = open(staging, "a+b")  # noqa: SIM115 - held for the body
    try:
        if not _try_exclusive(handle):
            raise OSError(f"host-work grant {staging} is locked by another process")
        os.replace(staging, path)
    except BaseException:
        # Readers find a record only beside its grant, so this one has no reader.
        handle.close()
        staging.unlink(missing_ok=True)
        beside.unlink(missing_ok=True)
        raise
    return path, handle


def _hold(
    lock: Path,
    lease: Lease,
    place: QueuePlace | None,
    custody: lease_cgroup.WorkerCgroup | None,
) -> tuple[Lease, tuple[Path, BinaryIO], lease_cgroup.LeaseCgroup | None]:
    """Give an admitted lease its cgroup, then publish its grant."""
    if place is not None:
        lease = replace(lease, arrival_ns=place.arrival_ns)
    if custody is None:
        return lease, _publish_grant(lock, lease), None
    if lease.limit_bytes is None:
        raise ValueError("a kernel-held grant needs the host's memory")
    cgroup = custody.lease(f"{os.getpid()}-{secrets.token_hex(4)}", lease.limit_bytes)
    try:
        lease = replace(lease, cgroup=str(cgroup.path))
        return lease, _publish_grant(lock, lease), cgroup
    except BaseException:
        cgroup.close()
        raise


def _acquire_share(
    lock: Path,
    label: str,
    demand: Demand,
    observe_budget: Callable[[], HostBudget],
    say: Callable[[str], None],
    clock: Callable[[], float],
    work: HostWorkClass,
    check_wait: Callable[[], None] | None,
    on_wait: Callable[[str], None] | None,
    place: QueuePlace | None,
    custody: lease_cgroup.WorkerCgroup | None,
) -> tuple[Lease, tuple[Path, BinaryIO], lease_cgroup.LeaseCgroup | None]:
    """Acquire a fitting lease under the development-class lock.

    Waiters use the same ticket queue as slot holders. The head takes the
    class lock for an instant, reads the live leases and publishes its own
    when it is admitted, so two admissions never read the same free capacity.
    A job that holds the class lock for its body (no declared demand) keeps
    every other admission out, as the one slot did.
    """
    queue = lock.with_suffix(".queue")
    enforcement = (
        MemoryEnforcement.GUARD if custody is None else MemoryEnforcement.CGROUP
    )
    passes = try_passes(enforcement, work)
    ticket, ticket_handle = (
        _take_ticket(queue, work.queue_rank, claim=_claim(work, demand))
        if place is None
        else place.take(queue, work, demand)
    )
    try:
        started = reported = clock()
        first = True
        refusal: Refusal | None = None
        while True:
            if check_wait is not None:
                check_wait()
            if _first_in_line(queue, ticket, passes):
                # The queue head owns this attempt. Keep the host probe outside
                # the lock that serializes the lease ledger and publication.
                observed = replace(observe_budget(), enforcement=enforcement)
                handle = open(lock, "a+b")  # noqa: SIM115 - closed below
                try:
                    if _try_exclusive(handle):
                        # Read the grants before the queue. A holder with more
                        # parts reserves its ticket before it drops its grant
                        # (``QueuePlace``), so this order sees one or the other.
                        grants = _live_grants(lock)
                        if _first_in_line(queue, ticket, passes):
                            # The time of the admission, not of the request.
                            since = time.strftime("%H:%M:%S")
                            verdict = admit(
                                observed,
                                demand,
                                grants,
                                holder=f"{label} (pid {os.getpid()}, since {since})",
                                work=work,
                                reserved=[
                                    waiting.demand
                                    for waiting in _reserved(
                                        lock, enforcement, work, grants
                                    )
                                ],
                            )
                            if isinstance(verdict, Lease):
                                return _hold(lock, verdict, place, custody)
                            refusal = verdict
                finally:
                    handle.close()
            now = clock()
            if first or now - reported >= _REPORT_SECONDS:
                grants = _live_grants(lock)
                holders = _holders(lock) + _kept_for(
                    _reserved(lock, enforcement, work, grants)
                )
                if on_wait is not None:
                    on_wait(holders)
                free = (
                    ""
                    if refusal is None
                    else f"; {refusal.free_cpus} CPUs and "
                    f"{refusal.free_memory_bytes} bytes free"
                )
                say(
                    f"host-work: {label} ({demand.minimum_cpus or demand.cpus}-"
                    f"{demand.cpus} workers of {demand.bytes_per_cpu} bytes) waits "
                    f"for {holders} on {queue} ({now - started:.0f} s{free})"
                )
                reported, first = now, False
            time.sleep(_POLL_SECONDS)
    finally:
        _drop_ticket(ticket, ticket_handle)


def _acquire(
    lock: Path,
    label: str,
    say: Callable[[str], None],
    clock: Callable[[], float],
    rank: int,
    check_wait: Callable[[], None] | None = None,
    on_wait: Callable[[str], None] | None = None,
) -> BinaryIO:
    """Block until this process holds ``lock`` and no share of it is live.

    The head keeps its ticket, never the lock, while shares are live: a holder
    of the lock would keep out a waiter whose place is ahead of it. Waiters are admitted in arrival order (a ticket queue beside the lock):
    a polling flock alone admits whoever polls first, so a waiter could
    starve; on 2026-11-14 a try run that had waited 21 minutes longer lost
    the slot to a newer one.
    """
    handle = open(lock, "a+b")  # noqa: SIM115 - the caller owns its lifetime
    queue = lock.with_suffix(".queue")
    ticket, ticket_handle = _take_ticket(queue, rank)
    try:
        started = reported = clock()
        first = True
        while True:
            if _first_in_line(queue, ticket) and _try_exclusive(handle):
                # Grants before the queue, as in ``_acquire_share``.
                if not _live_grants(lock) and _first_in_line(queue, ticket):
                    break
                _unlock(handle)
            if check_wait is not None:
                check_wait()
            now = clock()
            if first or now - reported >= _REPORT_SECONDS:
                holder = _holders(lock)
                if on_wait is not None:
                    on_wait(holder)
                say(
                    f"host-work: {label} waits for {holder} on {queue} "
                    f"({now - started:.0f} s)"
                )
                reported, first = now, False
            time.sleep(_POLL_SECONDS)
    except BaseException:
        handle.close()
        raise
    finally:
        _drop_ticket(ticket, ticket_handle)
    lock.with_suffix(".holder").write_text(
        f"{label} (pid {os.getpid()}, since {time.strftime('%H:%M:%S')})\n",
        encoding="utf-8",
    )
    return handle


def _release(lock: Path, handle: BinaryIO) -> None:
    try:
        lock.with_suffix(".holder").unlink(missing_ok=True)
    finally:
        _unlock(handle)
        handle.close()


@contextmanager
def host_work_slot(
    state_dir: Path,
    *,
    label: str,
    work: HostWorkClass,
    say: Callable[[str], None],
    clock: Callable[[], float] = time.monotonic,
    demand: Demand | None = None,
    observe_budget: Callable[[], HostBudget] | None = None,
    check_wait: Callable[[], None] | None = None,
    on_wait: Callable[[str], None] | None = None,
    place: QueuePlace | None = None,
    custody: lease_cgroup.WorkerCgroup | None = None,
) -> Generator[HostWorkAdmission]:
    """Hold this host's heavy-work slot of the job's class for the body.

    A landing batch first holds the landing lock, then waits for the
    integration slot. Development work waits only for the development slot,
    so the two classes never wait for each other. Each lock admits its
    waiters in priority order. The operating system releases the locks when a
    holder dies, so a crashed job never leaves a slot taken.

    Work the holder starts is part of the holder's job: a nested request in
    this process is admitted at once, and a child started with
    ``held_slot_environment()`` carries ``MOLT_HOST_WORK_SLOT_HELD`` naming
    this slot, so its request is admitted at once too. Without that rule a
    landing's tests that run a consumer gate would wait for their own landing.

    Development work with a ``demand`` holds a share instead of the whole
    slot (``admit``); the admission names the lease, and the job sizes
    its workers to it and takes its kill limit from it. The head samples ``observe_budget`` on each attempt. Work
    without one waits until no share is live and holds the class alone.
    A caller with a deadline may raise from ``check_wait`` to leave the queue.
    ``on_wait`` receives the holder's identity each time ``say`` reports it.
    A job that takes several shares in turn passes the same ``place`` to each,
    and reserves the next one inside the body (``QueuePlace.reserve``).

    ``custody`` is the farm worker's cgroup on a ``CGROUP`` host. The admission
    then carries the lease's own cgroup, whose gates the holder starts inside
    it. The slot's end stops what is left there before it drops the grant.
    """
    if place is not None and demand is None:
        raise ValueError("a queue place needs a declared demand")
    state_dir.mkdir(parents=True, exist_ok=True)
    if holds_slot(state_dir):
        yield HostWorkAdmission(0.0)
        return
    slot = str(state_dir.resolve())
    integration = work is HostWorkClass.INTEGRATION
    heavy = state_dir / (_HEAVY_LOCK if integration else _DEVELOPMENT_LOCK)
    landing_lock = state_dir / LANDING_LOCK
    started = clock()
    held: list[tuple[Path, BinaryIO]] = []
    share: tuple[Path, BinaryIO] | None = None
    lease: Lease | None = None
    cgroup: lease_cgroup.LeaseCgroup | None = None
    try:
        rank = work.queue_rank
        if integration:
            held.append(
                (
                    landing_lock,
                    _acquire(
                        landing_lock, label, say, clock, rank, check_wait, on_wait
                    ),
                )
            )
        if integration or demand is None:
            held.append(
                (
                    heavy,
                    _acquire(heavy, label, say, clock, rank, check_wait, on_wait),
                )
            )
        else:
            lease, share, cgroup = _acquire_share(
                heavy,
                label,
                demand,
                observe_budget or HostBudget.observe,
                say,
                clock,
                work,
                check_wait,
                on_wait,
                place,
                custody,
            )
        _HELD_SLOTS.add(slot)
        yield HostWorkAdmission(clock() - started, lease, cgroup)
    finally:
        _HELD_SLOTS.discard(slot)
        try:
            if cgroup is not None:
                cgroup.close()
        finally:
            if share is not None:
                path, handle = share
                handle.close()
                path.unlink(missing_ok=True)
                path.with_suffix(".json").unlink(missing_ok=True)
            for lock, handle in reversed(held):
                _release(lock, handle)


def holds_slot(state_dir: Path) -> bool:
    """Whether this process belongs to a holder of the slot. Its requests are
    then admitted at once, and no class bounds them."""
    slot = str(state_dir.resolve())
    return slot in _HELD_SLOTS or os.environ.get(HOST_WORK_HELD_ENV) == slot


def held_slot_environment() -> dict[str, str]:
    """The mark a child of this process inherits while the process holds the
    slot: the child's own request for that slot is then admitted at once.

    The process environment is never written (CLI custody); every spawner of a
    slot holder's children adds this mark to the environment it builds.
    """
    return {HOST_WORK_HELD_ENV: slot for slot in sorted(_HELD_SLOTS)[:1]}
