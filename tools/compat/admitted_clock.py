"""The time a differential item was given, without the time it was starved.

An item's deadline exists to stop a hung program. Wall time also counts the
time a runnable thread waited for a CPU that another job held, so a loaded
host could turn a slow pass into a timeout. ``AdmittedClock`` leaves that wait
out: it reads the run-queue delay that Linux keeps for each thread
(``/proc/<pid>/task/<tid>/schedstat``) over the calling process's tree.

Every tree still reaches its deadline. A blocked thread earns no credit. A
tree that runs is charged at least its CPU time divided by the host's CPUs,
so a guest that spins more threads than the host has cannot starve itself
past its bound.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
import os
from pathlib import Path
import sys
import threading
import time

from molt.host_capacity import cpu_count
from molt.process_model import _linux_proc_children, _linux_proc_children_supported

_PROC = Path("/proc")
# A read inside this window returns the last reading, which is never ahead of
# the true value. The clock then costs a tree walk at most four times a second.
_SAMPLE_SECONDS = 0.25

# Each thread's (CPU seconds, run-queue delay seconds) since it started.
ThreadTimes = Mapping[tuple[int, int], tuple[float, float]]


def starvation_reported() -> bool:
    """Whether this host says how long a runnable thread waited for a CPU."""
    return (
        sys.platform.startswith("linux")
        and _linux_proc_children_supported()
        and (_PROC / "self/schedstat").is_file()
    )


def _tree_thread_times(root: int) -> dict[tuple[int, int], tuple[float, float]]:
    times: dict[tuple[int, int], tuple[float, float]] = {}
    pending = [root]
    walked: set[int] = set()
    while pending:
        pid = pending.pop()
        if pid in walked:
            continue
        walked.add(pid)
        try:
            tasks = list((_PROC / str(pid) / "task").iterdir())
        except OSError:
            continue  # The process ended.
        for task in tasks:
            try:
                text = (task / "schedstat").read_text(encoding="ascii")
                cpu_ns, delay_ns, _slices = text.split()
            except (OSError, ValueError):
                continue  # The thread ended between the listing and the read.
            times[pid, int(task.name)] = (int(cpu_ns) / 1e9, int(delay_ns) / 1e9)
        pending.extend(_linux_proc_children(pid, _PROC))
    return times


class AdmittedClock:
    """Monotonic seconds of one process tree, less its CPU starvation."""

    def __init__(
        self,
        *,
        wall: Callable[[], float] = time.monotonic,
        sample: Callable[[], ThreadTimes] | None = None,
        cpus: int | None = None,
    ) -> None:
        root = os.getpid()
        self._wall = wall
        self._sample = sample or (lambda: _tree_thread_times(root))
        self._cpus = max(1, cpus or cpu_count())
        # The guard's enforcer thread and its loop read one clock.
        self._lock = threading.Lock()
        self._times = self._sample()
        self._at = self._now = wall()

    def __call__(self) -> float:
        with self._lock:
            wall = self._wall()
            elapsed = wall - self._at
            if elapsed < _SAMPLE_SECONDS:
                return self._now
            times = self._sample()
            ran = starved = 0.0
            for thread, (cpu, delay) in times.items():
                # A thread absent from the last sample started after it.
                cpu_before, delay_before = self._times.get(thread, (0.0, 0.0))
                ran += max(0.0, cpu - cpu_before)
                # The thread that waited longest bounds the tree's lost time:
                # summing threads would count one wait many times.
                starved = max(starved, delay - delay_before)
            charged = max(elapsed - starved, ran / self._cpus)
            self._now += min(elapsed, max(0.0, charged))
            self._at = wall
            self._times = times
            return self._now
