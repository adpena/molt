"""One cgroup v2 directory for each host lease (docs/design/host_capacity.md).

The systemd user manager delegates the memory controller to the farm worker's
service. The tree below the service is:

    <service>/worker            the worker and its executor
    <service>/lease-N           one lease: ``memory.max``, no swap
    <service>/lease-N/gate-M    one gate: the kernel stops it whole

The kernel holds each lease to its grant. No process here polls memory.
"""

from __future__ import annotations

import errno
import itertools
import os
import time
from collections.abc import Iterator
from dataclasses import dataclass, field
from enum import StrEnum
from pathlib import Path

_CGROUP_ROOT = Path("/sys/fs/cgroup")
_CGROUP_MEMBERSHIP = Path("/proc/self/cgroup")
_WORKER = "worker"
_LEASE = "lease-"
_GATE = "gate-"
# The kernel ends killed processes at once. A longer wait is a broken host.
_CLOSE_SECONDS = 30.0


class CustodyRefusal(StrEnum):
    """Why a host cannot say that its kernel holds each job to its grant."""

    NOT_LINUX = "only a Linux host has cgroups"
    UNLEASED_PURPOSE = "a run of this purpose takes no lease, so nothing holds it"
    UNIT = "the worker's service does not delegate memory or stops with one gate"
    UNDELEGATED = "the worker's cgroup does not hold the memory controller"
    UNPROVEN = "the kernel did not stop a tree over its grant"


class CustodyRefused(ValueError):
    """The refusal of a ``cgroup`` host, before any work runs there."""

    def __init__(self, reason: CustodyRefusal, detail: str) -> None:
        super().__init__(f"{reason}: {detail}")
        self.reason = reason


def own_cgroup(
    *, root: Path = _CGROUP_ROOT, membership: Path = _CGROUP_MEMBERSHIP
) -> Path | None:
    """This process's cgroup v2 directory, or None without a unified tree."""
    try:
        rows = membership.read_text(encoding="utf-8").splitlines()
    except OSError:
        return None
    for row in rows:
        if row.startswith("0::/"):
            return root / row.removeprefix("0::/")
    return None


def _fields(path: Path) -> dict[str, int]:
    """A flat-keyed cgroup file."""
    rows = path.read_text(encoding="utf-8").splitlines()
    return {name: int(value) for name, _, value in (row.partition(" ") for row in rows)}


def held_grant(own: Path | None) -> int | None:
    """The bytes the kernel holds a gate's tree to, or None outside a lease."""
    if own is None:
        return None
    for gate in (own, *own.parents):
        lease = gate.parent
        if gate.name.startswith(_GATE) and lease.name.startswith(_LEASE):
            limit = (lease / "memory.max").read_text(encoding="utf-8").strip()
            return int(limit)
    return None


def used_bytes(lease: Path) -> int:
    """What a lease holds that the kernel cannot drop at once.

    The host's available memory already counts clean file cache as free.
    """
    try:
        current = int((lease / "memory.current").read_text(encoding="utf-8"))
        stat = _fields(lease / "memory.stat")
    except OSError as exc:
        if exc.errno not in (errno.ENOENT, errno.ENODEV):
            raise
        return 0  # its holder released it after the grant was read
    cache = ("inactive_file", "active_file", "slab_reclaimable")
    return max(0, current - sum(stat[name] for name in cache))


@dataclass(frozen=True, slots=True)
class GateCgroup:
    """One process tree inside a lease. Its lease ends it."""

    path: Path

    def enter(self) -> None:
        """Move the calling process here: a child calls it before ``exec``."""
        fd = os.open(self.path / "cgroup.procs", os.O_WRONLY)
        try:
            os.write(fd, b"0")
        finally:
            os.close(fd)

    def memory_stop(self) -> int | None:
        """The tree's peak bytes if the kernel stopped it at the grant."""
        if not _fields(self.path / "memory.events")["oom_kill"]:
            return None
        return int((self.path / "memory.peak").read_text(encoding="utf-8"))


@dataclass(frozen=True, slots=True)
class LeaseCgroup:
    """One lease's memory, from its admission to its release."""

    path: Path
    limit_bytes: int
    _gates: Iterator[int] = field(default_factory=itertools.count, compare=False)

    def gate(self) -> GateCgroup:
        path = self.path / f"{_GATE}{next(self._gates)}"
        path.mkdir()
        # One victim ends its whole gate. The other gates of the lease run on.
        (path / "memory.oom.group").write_text("1", encoding="ascii")
        return GateCgroup(path)

    def close(self) -> None:
        """End every process of the lease, then its directories."""
        (self.path / "cgroup.kill").write_text("1", encoding="ascii")
        deadline = time.monotonic() + _CLOSE_SECONDS
        while _fields(self.path / "cgroup.events")["populated"]:
            if time.monotonic() >= deadline:
                raise RuntimeError(f"processes outlive their lease {self.path}")
            time.sleep(0.01)
        for path in self.path.iterdir():
            if path.is_dir():
                path.rmdir()
        self.path.rmdir()


@dataclass(frozen=True, slots=True)
class WorkerCgroup:
    """The delegated tree of one farm worker service."""

    path: Path

    @classmethod
    def enter(cls) -> WorkerCgroup:
        """Take the service's tree: called once, by its main process.

        A cgroup that hands controllers to its children holds no process, so
        the worker moves to a leaf first.
        """
        service = own_cgroup()
        if service is None:
            raise CustodyRefused(CustodyRefusal.UNDELEGATED, "no cgroup v2 tree")
        try:
            leaf = service / _WORKER
            leaf.mkdir()
            for pid in (service / "cgroup.procs").read_text(encoding="ascii").split():
                (leaf / "cgroup.procs").write_text(pid, encoding="ascii")
            _delegate_memory(service)
        except OSError as exc:
            raise CustodyRefused(
                CustodyRefusal.UNDELEGATED, f"{service}: {exc}"
            ) from exc
        return cls(service)

    @classmethod
    def current(cls) -> WorkerCgroup:
        """The tree that this process's worker entered."""
        own = own_cgroup()
        if own is None or own.name != _WORKER:
            raise ValueError(f"{own} is not a farm worker's cgroup")
        return cls(own.parent)

    def lease(self, name: str, limit_bytes: int) -> LeaseCgroup:
        path = self.path / f"{_LEASE}{name}"
        path.mkdir()
        try:
            (path / "memory.max").write_text(str(limit_bytes), encoding="ascii")
            # With swap, a job over its grant slows its neighbours.
            (path / "memory.swap.max").write_text("0", encoding="ascii")
            _delegate_memory(path)
        except BaseException:
            path.rmdir()
            raise
        return LeaseCgroup(path, limit_bytes)


def _delegate_memory(path: Path) -> None:
    (path / "cgroup.subtree_control").write_text("+memory", encoding="ascii")
